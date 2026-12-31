//! 配置保存事务。快照不持锁，不解析任何环境变量引用。
use super::{MAX_BYTES, directory, document, read, read_at, select};
use crate::paths::location;
use nix::fcntl::{AtFlags, OFlag, openat, renameat};
use nix::sys::stat::{Mode, fchmod, fstatat};
use nix::unistd::{UnlinkatFlags, unlinkat};
use std::fs::{File, Metadata};
use std::io::{self, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use toml::{Table, Value};

pub(crate) mod managed;
pub(super) use managed::read_value;

pub(crate) struct Snapshot {
    pub(super) path: PathBuf,
    original: String,
    metadata: Option<Metadata>,
    pub(super) legacy: bool,
    pub(crate) draft: Table,
}

const CONFLICT: &str = "配置并发冲突，请重新加载";
const INVALID: &str = "新配置无法等价保存为合法 v2";
const FAILED: &str = "配置写入失败，原文件未替换";

impl Snapshot {
    pub(crate) fn load() -> Result<Self, &'static str> {
        Self::open(location("XDG_CONFIG_HOME", ".config", "config.toml").ok_or("配置目录不可用")?)
    }

    pub(super) fn begin() -> Result<Self, &'static str> {
        let path = location("XDG_CONFIG_HOME", ".config", "config.toml").ok_or(INVALID)?;
        match directory(&path) {
            Ok(dir) => match fstatat(&dir, "config.toml", AtFlags::AT_SYMLINK_NOFOLLOW) {
                Err(nix::errno::Errno::ENOENT) => {}
                _ => return Self::open(path),
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(_) => return Err("配置目录不安全或不可访问"),
        }
        let draft = Table::from_iter([
            ("version".into(), 2.into()),
            ("providers".into(), Table::new().into()),
        ]);
        Ok(Self {
            path,
            original: String::new(),
            metadata: None,
            legacy: false,
            draft,
        })
    }
    fn open(path: PathBuf) -> Result<Self, &'static str> {
        let (original, metadata) = read(&path).map_err(|_| "无法安全读取配置")?;
        let (draft, legacy) = Self::normalize(&original)?;
        Ok(Self {
            path,
            original,
            metadata: Some(metadata),
            legacy,
            draft,
        })
    }
    fn normalize(original: &str) -> Result<(Table, bool), &'static str> {
        let mut draft = document(original)?;
        select(&draft)?;
        let legacy = !draft.contains_key("version");
        if legacy {
            let protocol = draft.remove("provider").ok_or(INVALID)?;
            let model = draft.remove("model").ok_or(INVALID)?;
            let rules = draft.remove("permissions");
            draft.insert("protocol".into(), protocol);
            let agent = Table::from_iter([
                ("provider".into(), Value::from("default")),
                ("model".into(), model),
            ]);
            let providers = Table::from_iter([("default".into(), Value::Table(draft))]);
            draft = Table::from_iter([
                ("version".into(), Value::Integer(2)),
                ("agent".into(), agent.into()),
                ("providers".into(), providers.into()),
            ]);
            if let Some(rules) = rules {
                draft.insert("permissions".into(), rules);
            }
        }
        Ok((draft, legacy))
    }

    // 旧单目标规则没有凭据标识。内部事务改变目标或范围时禁止退回旧匹配逻辑。
    fn encoded(&self) -> Result<String, &'static str> {
        let Some(rules) = self.draft.get("permissions") else {
            return encode(&self.draft);
        };
        if rules.get("auto").is_none() || rules.get("trust").is_some() {
            return encode(&self.draft);
        }
        let (old, _) = Self::normalize(&self.original)?;
        let identity = |t: &Table| {
            let agent = t.get("agent")?;
            let name = agent.get("provider")?.as_str()?;
            let provider = t.get("providers")?.get(name)?;
            Some((
                agent.clone(),
                provider.clone(),
                t.get("permissions")?.get("auto")?.clone(),
            ))
        };
        if identity(&old) == identity(&self.draft)
            && old
                .get("permissions")
                .and_then(|p| p.get("trust"))
                .is_none()
        {
            return encode(&self.draft);
        }
        let mut draft = self.draft.clone();
        draft
            .get_mut("permissions")
            .and_then(Value::as_table_mut)
            .ok_or(INVALID)?
            .insert("trust".into(), Table::new().into());
        encode(&draft)
    }

    pub(super) fn connection_stamp(&self, rewritten: bool) -> Result<String, &'static str> {
        // 提交编码可能补入空信任表。仅删除受管凭据时，配置指纹应保持不变。
        let (text, metadata) = read(&self.path).map_err(|_| super::selection::RETRY)?;
        let stamp = super::selection::stamp(&text, &metadata);
        let matches = if rewritten {
            text == self.encoded()?
        } else {
            stamp == self.stamp()
        };
        if !matches {
            return Err(super::selection::RETRY);
        }
        Ok(stamp)
    }

    pub(super) fn new_file(&self) -> bool {
        self.metadata.is_none()
    }
    pub(in crate::agent) fn stamp(&self) -> String {
        self.metadata
            .as_ref()
            .map(|m| super::selection::stamp(&self.original, m))
            .unwrap_or_default()
    }
    pub(crate) fn save(&self) -> Result<(), &'static str> {
        self.persist(|file, data| file.write_all(data))
    }

    fn persist(
        &self,
        write: impl FnOnce(&mut File, &[u8]) -> io::Result<()>,
    ) -> Result<(), &'static str> {
        let dir = lock(&self.path)?;
        self.commit(&dir, write, &mut false)
    }

    fn commit(
        &self,
        dir: &File,
        write: impl FnOnce(&mut File, &[u8]) -> io::Result<()>,
        published: &mut bool,
    ) -> Result<(), &'static str> {
        let data = self.encoded()?;

        self.verify(dir)?;
        let mut temp = Temporary::create(dir).map_err(|_| FAILED)?;
        write(&mut temp.file, data.as_bytes())
            .and_then(|_| temp.file.sync_all())
            .map_err(|_| FAILED)?;
        let backup = if self.legacy {
            let mut backup = Temporary::create(dir).map_err(|_| FAILED)?;
            backup
                .file
                .write_all(self.original.as_bytes())
                .and_then(|_| backup.file.sync_all())
                .map_err(|_| FAILED)?;
            // 与首次建档一样禁止覆盖。提交前仍由 Temporary 负责撤销备份。
            backup.verify()?;
            let name = format!("config.toml.v1{}.bak", backup.name);
            nix::fcntl::renameat2(
                dir,
                backup.name.as_str(),
                dir,
                name.as_str(),
                nix::fcntl::RenameFlags::RENAME_NOREPLACE,
            )
            .map_err(|_| FAILED)?;
            backup.name = name;
            dir.sync_all().map_err(|_| FAILED)?;
            Some(backup)
        } else {
            None
        };
        temp.verify()?;
        self.verify(dir)?;
        if self.metadata.is_some() {
            renameat(dir, temp.name.as_str(), dir, "config.toml").map_err(|_| FAILED)?;
        } else {
            nix::fcntl::renameat2(
                dir,
                temp.name.as_str(),
                dir,
                "config.toml",
                nix::fcntl::RenameFlags::RENAME_NOREPLACE,
            )
            .map_err(|_| CONFLICT)?;
        }
        if let Some(mut backup) = backup {
            backup.published = true;
        }
        temp.published = true;
        *published = true;
        // rename 是提交点，此后的故障不能报告为原文件仍在。
        dir.sync_all()
            .map_err(|_| "配置已替换，目录同步失败，持久性未知")
    }

    fn verify(&self, dir: &File) -> Result<(), &'static str> {
        let current = directory(&self.path)
            .and_then(|d| d.metadata())
            .map_err(|_| CONFLICT)?;
        let locked = dir.metadata().map_err(|_| CONFLICT)?;
        if (current.dev(), current.ino()) != (locked.dev(), locked.ino()) {
            return Err(CONFLICT);
        }
        let Some(original) = &self.metadata else {
            return match fstatat(dir, "config.toml", AtFlags::AT_SYMLINK_NOFOLLOW) {
                Err(nix::errno::Errno::ENOENT) => Ok(()),
                _ => Err(CONFLICT),
            };
        };
        let (text, meta) = read_at(dir).map_err(|_| CONFLICT)?;
        let stamp = |m: &Metadata| {
            (
                m.dev(),
                m.ino(),
                m.mtime(),
                m.mtime_nsec(),
                m.ctime(),
                m.ctime_nsec(),
            )
        };
        if stamp(&meta) != stamp(original) || text != self.original {
            return Err(CONFLICT);
        }
        Ok(())
    }
}

struct DirectoryLock(File);
impl std::ops::Deref for DirectoryLock {
    type Target = File;
    fn deref(&self) -> &File {
        &self.0
    }
}
impl Drop for DirectoryLock {
    fn drop(&mut self) {
        // fork 后直到 exec，子进程可短暂持有同一打开文件描述。显式解锁避免延长事务。
        let _ = self.0.unlock();
    }
}

fn lock(path: &Path) -> Result<DirectoryLock, &'static str> {
    let handle = directory(path).map_err(|_| "配置目录不安全或不可用")?;
    let dir = openat(
        &handle,
        ".",
        OFlag::O_DIRECTORY | OFlag::O_CLOEXEC,
        Mode::empty(),
    )
    .map(File::from)
    .map_err(|_| FAILED)?;
    dir.try_lock().map_err(|_| "配置目录锁冲突或不可用")?;
    Ok(DirectoryLock(dir))
}

struct Temporary<'a> {
    dir: &'a File,
    name: String,
    file: File,
    published: bool,
}

impl<'a> Temporary<'a> {
    fn verify(&self) -> Result<(), &'static str> {
        let meta = self.file.metadata().map_err(|_| FAILED)?;
        let entry = fstatat(self.dir, self.name.as_str(), AtFlags::AT_SYMLINK_NOFOLLOW)
            .map_err(|_| FAILED)?;
        if meta.ino() != entry.st_ino
            || meta.dev() != entry.st_dev
            || meta.nlink() != 1
            || meta.uid() != nix::unistd::geteuid().as_raw()
            || meta.mode() & 0o7777 != 0o600
        {
            return Err(CONFLICT);
        }
        Ok(())
    }

    fn create(dir: &'a File) -> io::Result<Self> {
        use ring::rand::{SecureRandom, SystemRandom};
        let mut bytes = [0; 16];
        SystemRandom::new()
            .fill(&mut bytes)
            .map_err(|_| io::Error::other(FAILED))?;
        let name = format!(".rush-{:032x}", u128::from_ne_bytes(bytes));
        let flags =
            OFlag::O_EXCL | OFlag::O_CREAT | OFlag::O_WRONLY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC;
        let mode = Mode::S_IRUSR | Mode::S_IWUSR;
        let file = File::from(openat(dir, name.as_str(), flags, mode)?);
        let temp = Self {
            dir,
            name,
            file,
            published: false,
        };
        fchmod(&temp.file, mode)?;
        Ok(temp)
    }
}

impl Drop for Temporary<'_> {
    fn drop(&mut self) {
        if !self.published {
            let _ = unlinkat(self.dir, self.name.as_str(), UnlinkatFlags::NoRemoveDir);
        }
    }
}

// toml 仅启用 parse。只编码已验证的配置类型，字符串用两种格式共有的转义。
fn encode(table: &Table) -> Result<String, &'static str> {
    if !table.contains_key("version") {
        return Err(INVALID);
    }
    select(table)?;
    let mut out = String::new();
    section(table, "", &mut out)?;
    if out.len() as u64 > MAX_BYTES || document(&out)? != *table {
        return Err(INVALID);
    }
    Ok(out)
}

pub(super) fn section(table: &Table, path: &str, out: &mut String) -> Result<(), &'static str> {
    for (key, value) in table {
        if !value.is_table() {
            out.push_str(key);
            out.push_str(" = ");
            scalar(value, out)?;
            out.push('\n');
        }
    }
    for (key, value) in table {
        if let Some(child) = value.as_table() {
            let name = if path.is_empty() {
                key.clone()
            } else {
                format!("{path}.{key}")
            };
            out.push_str(&format!("\n[{name}]\n"));
            section(child, &name, out)?;
        }
    }
    Ok(())
}

fn scalar(value: &Value, out: &mut String) -> Result<(), &'static str> {
    match value {
        Value::String(s) => out.push_str(
            &serde_json::to_string(s)
                .map_err(|_| INVALID)?
                .replace('\u{7f}', "\\u007f"),
        ),
        Value::Boolean(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Integer(n) => out.push_str(&n.to_string()),
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                scalar(item, out)?;
            }
            out.push(']');
        }
        _ => return Err(INVALID),
    }
    Ok(())
}

// 只枚举 Rush 生成的精确名称。显示与删除之间也要检测同名文件替换。
#[derive(PartialEq)]
struct Marker {
    device: u64,
    inode: u64,
    changed: (i64, i64),
    safe: bool,
}

#[derive(PartialEq)]
pub(super) struct Markers(std::collections::BTreeMap<String, Marker>);

impl Markers {
    fn scan(dir: &File) -> Result<Self, &'static str> {
        use std::os::fd::AsRawFd;
        const ERROR: &str = "无法检查完全权限确认标记";
        let mut entries = std::collections::BTreeMap::new();
        for entry in
            std::fs::read_dir(format!("/proc/self/fd/{}", dir.as_raw_fd())).map_err(|_| ERROR)?
        {
            let Ok(name) = entry.map_err(|_| ERROR)?.file_name().into_string() else {
                continue;
            };
            let Some(id) = name.strip_prefix(".full-") else {
                continue;
            };
            if id.len() != 64
                || !id
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            {
                continue;
            }
            let m = fstatat(dir, name.as_str(), AtFlags::AT_SYMLINK_NOFOLLOW).map_err(|_| ERROR)?;
            let safe = m.st_mode & (nix::libc::S_IFMT | 0o7777) == nix::libc::S_IFREG | 0o600
                && m.st_uid == nix::unistd::geteuid().as_raw()
                && m.st_nlink == 1;
            entries.insert(
                name,
                Marker {
                    device: m.st_dev,
                    inode: m.st_ino,
                    changed: (m.st_ctime, m.st_ctime_nsec),
                    safe,
                },
            );
        }
        Ok(Self(entries))
    }
    pub(super) fn summary(&self, stamp: &str) -> String {
        let current = self.0.get(&format!(".full-{stamp}"));
        let state = match current {
            None => "无",
            Some(m) if m.safe => "有效",
            _ => "异常",
        };
        format!(
            "持久完全权限确认标记：当前 {state}，历史 {}，异常 {}",
            self.0.len() - usize::from(current.is_some()),
            self.0.values().filter(|m| !m.safe).count()
        )
    }
    pub(super) fn count(&self) -> usize {
        self.0.len()
    }
}
impl Snapshot {
    pub(super) fn markers(&self) -> Result<Markers, &'static str> {
        let dir = directory(&self.path).map_err(|_| CONFLICT)?;
        self.verify(&dir)?;
        Markers::scan(&dir)
    }
    pub(super) fn reset_markers(&self, expected: Markers) -> Result<(), &'static str> {
        let dir = lock(&self.path)?;
        self.verify(&dir)?;
        let current = Markers::scan(&dir)?;
        if current.0.values().any(|m| !m.safe) {
            return Err("警告：存在不安全的完全权限确认标记，拒绝删除");
        }
        if current != expected {
            return Err(CONFLICT);
        }
        for name in current.0.keys() {
            unlinkat(&*dir, name.as_str(), UnlinkatFlags::NoRemoveDir)
                .map_err(|_| "删除确认标记失败，请重新审核")?;
        }
        dir.sync_all().map_err(|_| "同步确认标记目录失败")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};

    const OLD: &str = r#"# migration fixture
provider="openai-chat"
base_url="http://127.0.0.1/v1"
model="测试"
api_key_env="FIXTURE"
[permissions]
mode="full"
[permissions.auto]
workspace="/tmp"
endpoint="http://127.0.0.1/v1"
model="测试"
allow=["read_file"]
commands=[["/usr/bin/wc","-c"]]
deny=["replace_text"]
send_results=["read_file"]
fallback="deny"
[permissions.auto.reviewer]
model="independent"
endpoint="https://review.invalid"
api_key_env="REVIEW"
actions=["run_command"]
policy='''"check \"quotes\"\nline two"'''
"#;

    pub(super) struct Fixture(pub(super) PathBuf);
    impl Drop for Fixture {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }
    impl Fixture {
        pub(super) fn new() -> Self {
            let dir = std::env::temp_dir().join(format!(
                "rush-d3-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            fs::create_dir(&dir).unwrap();
            let fixture = Self(dir);
            fs::write(fixture.path(), OLD).unwrap();
            fixture
        }
        pub(super) fn path(&self) -> PathBuf {
            self.0.join("config.toml")
        }
        pub(super) fn snapshot(&self) -> Snapshot {
            Snapshot::open(self.path()).unwrap()
        }
        pub(super) fn clean(&self) {
            assert!(fs::read_dir(&self.0).unwrap().all(|item| {
                !item
                    .unwrap()
                    .file_name()
                    .as_encoded_bytes()
                    .starts_with(b".rush-")
            }));
        }
    }

    #[test]
    fn reset_rechecks_markers_and_config() {
        let f = Fixture::new();
        let s = f.snapshot();
        let marker = f.0.join(format!(".full-{}", s.stamp()));
        File::create(&marker).unwrap();
        fs::set_permissions(&marker, fs::Permissions::from_mode(0o600)).unwrap();
        let before = s.markers().unwrap();
        fs::rename(&marker, f.0.join("saved")).unwrap();
        fs::copy(f.0.join("saved"), &marker).unwrap();
        assert_eq!(s.reset_markers(before), Err(CONFLICT));
        let before = s.markers().unwrap();
        fs::write(f.path(), format!("{OLD}# concurrent")).unwrap();
        assert_eq!(s.reset_markers(before), Err(CONFLICT));
        assert!(marker.exists());
    }

    #[test]
    fn migrate_and_update() {
        let f = Fixture::new();
        let marker = || {
            super::super::load_at(&f.path(), |_| Some("fixture".into()), None)
                .unwrap()
                .permissions
                .consent
                .clone()
                .unwrap()
        };
        let old = marker();
        fs::write(&old, b"").unwrap();
        let snapshot = f.snapshot();
        snapshot.save().unwrap();
        assert!(!marker().exists());
        let backup = fs::read_dir(&f.0)
            .unwrap()
            .map(|item| item.unwrap().path())
            .find(|path| path.extension().is_some_and(|ext| ext == "bak"))
            .unwrap();
        assert!(fs::read(&backup).unwrap() == OLD.as_bytes());
        for file in [&backup, &f.path()] {
            assert_eq!(file.metadata().unwrap().mode() & 0o777, 0o600);
        }
        let mut updated = f.snapshot();
        assert!(!updated.legacy && updated.draft == snapshot.draft);
        assert!(updated.draft.get("permissions") == document(OLD).unwrap().get("permissions"));
        let (cfg, key) = select(&updated.draft).unwrap();
        assert!(
            cfg.model == "测试"
                && cfg.base_url == "http://127.0.0.1/v1"
                && matches!(key,super::super::Source::Env(name) if name=="FIXTURE")
        );
        assert_eq!(snapshot.save(), Err(CONFLICT));
        updated.draft.insert(
            "ui".into(),
            Value::Table(Table::from_iter([("language".into(), Value::from("en"))])),
        );
        updated.save().unwrap();
        assert!(updated.draft == f.snapshot().draft);
        fs::write(f.path(), format!("{OLD}# another")).unwrap();
        f.snapshot().save().unwrap();
        assert!(fs::read(&backup).unwrap() == OLD.as_bytes());
        f.clean();
    }

    #[test]
    fn connection_checks_committed_permissions_and_rejects_later_edits() {
        let f = Fixture::new();
        let mut pending = f.snapshot();
        pending.draft["providers"]["default"]
            .as_table_mut()
            .unwrap()
            .remove("api_key_env");
        pending.save().unwrap();
        let saved = f.snapshot();
        assert_eq!(
            saved.draft["permissions"]["trust"]
                .as_table()
                .unwrap()
                .len(),
            0
        );
        assert_eq!(pending.connection_stamp(true), Ok(saved.stamp()));

        fs::write(f.path(), format!("{}# concurrent edit\n", saved.original)).unwrap();
        assert_eq!(
            pending.connection_stamp(true),
            Err(super::super::selection::RETRY)
        );
        assert_eq!(
            saved.connection_stamp(false),
            Err(super::super::selection::RETRY)
        );
    }

    #[test]
    fn refuse_stale_or_locked() {
        let f = Fixture::new();
        let snap = f.snapshot();
        let guard = lock(&f.path()).unwrap();
        assert!(snap.save().is_err());
        let inherited = guard.try_clone().unwrap();
        drop(guard);
        assert!(lock(&f.path()).is_ok());
        drop(inherited);
        let external = format!("{OLD}# newer");
        fs::write(f.path(), &external).unwrap();
        assert_eq!(snap.save(), Err(CONFLICT));
        assert!(fs::read_to_string(f.path()).unwrap() == external);
        let snap = f.snapshot();
        let other = f.0.join("other");
        fs::write(&other, &external).unwrap();
        fs::rename(other, f.path()).unwrap();
        assert_eq!(snap.save(), Err(CONFLICT));
        assert!(fs::read_to_string(f.path()).unwrap() == external);
        f.clean();
    }

    #[test]
    fn recheck_after_writing_v2_temp() {
        let f = Fixture::new();
        f.snapshot().save().unwrap();
        let snapshot = f.snapshot();
        let outside = format!("{}# external edit", snapshot.original);
        let result = snapshot.persist(|file, data| {
            file.write_all(data)?;
            fs::write(f.path(), &outside)
        });
        assert_eq!(result, Err(CONFLICT));
        assert!(fs::read_to_string(f.path()).unwrap() == outside);
        f.clean();
    }

    #[test]
    fn failed_saves_leave_original() {
        let f = Fixture::new();
        let mut snap = f.snapshot();
        assert_eq!(
            snap.persist(|file, data| {
                file.write_all(&data[..5])?;
                Err(io::ErrorKind::StorageFull.into())
            }),
            Err(FAILED)
        );
        snap.draft.insert("unexpected".into(), true.into());
        assert!(snap.save().is_err());
        let mut snap = f.snapshot();
        snap.draft["agent"]["model"] = "a".repeat(MAX_BYTES as usize).into();
        assert!(snap.save().is_err());
        let snap = f.snapshot();
        fs::set_permissions(&f.0, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(snap.save().is_err());
        fs::set_permissions(&f.0, fs::Permissions::from_mode(0o700)).unwrap();
        let other = f.0.join("other");
        fs::rename(f.path(), &other).unwrap();
        symlink(other, f.path()).unwrap();
        assert!(snap.save().is_err());
        assert!(f.path().is_symlink() && fs::read_to_string(f.path()).unwrap() == OLD);
        f.clean();
    }
}

#[cfg(test)]
mod credential_tests;
