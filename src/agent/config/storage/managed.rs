use super::super::credentials::{self, BAD, CHOOSE, Keyring, Source, Vault};
use super::*;
use ring::rand::{SecureRandom, SystemRandom};
use std::os::fd::AsRawFd;

pub(crate) enum Store {
    Auto,
    Keyring,
    File,
    Session,
}

fn checked(dir: &File, slot: &str) -> Result<File, &'static str> {
    let handle = File::from(
        openat(
            dir,
            slot,
            OFlag::O_PATH | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC,
            Mode::empty(),
        )
        .map_err(|_| BAD)?,
    );
    let meta = handle.metadata().map_err(|_| BAD)?;
    if !meta.is_file()
        || meta.uid() != nix::unistd::geteuid().as_raw()
        || meta.mode() & 0o7777 != 0o600
        || meta.nlink() != 1
        || meta.len() > credentials::LIMIT as u64
    {
        return Err(BAD);
    }
    Ok(handle)
}

pub(in crate::agent::config) fn read_value(
    path: &Path,
    slot: &str,
) -> Result<credentials::Value, &'static str> {
    let dir = directory(path).map_err(|_| BAD)?;
    let file = checked(&dir, slot)?;
    let input = File::open(format!("/proc/self/fd/{}", file.as_raw_fd())).map_err(|_| BAD)?;
    credentials::read_value(input)
}

fn publish(dir: &File, slot: &str, data: &[u8]) -> Result<(), &'static str> {
    let mut temp = Temporary::create(dir).map_err(|_| BAD)?;
    temp.file
        .write_all(data)
        .and_then(|_| temp.file.sync_all())
        .map_err(|_| BAD)?;
    temp.verify()?;
    // 新版本使用独立文件，禁止覆盖现有版本或链接。
    nix::fcntl::renameat2(
        dir,
        temp.name.as_str(),
        dir,
        slot,
        nix::fcntl::RenameFlags::RENAME_NOREPLACE,
    )
    .map_err(|_| BAD)?;
    temp.published = true;
    Ok(())
}

fn erase(
    source: &Source,
    dir: &File,
    vault: &mut Vault,
    ring: &dyn Keyring,
) -> Result<(), &'static str> {
    match source {
        Source::File(slot) => {
            let _handle = checked(dir, slot)?;
            unlinkat(dir, slot.as_str(), UnlinkatFlags::NoRemoveDir).map_err(|_| BAD)?;
            if !matches!(
                fstatat(dir, slot.as_str(), AtFlags::AT_SYMLINK_NOFOLLOW),
                Err(nix::errno::Errno::ENOENT)
            ) {
                return Err(BAD);
            }
            dir.sync_all().map_err(|_| BAD)
        }
        Source::Session(slot) => vault.remove(slot),
        Source::Keyring(slot) => ring.remove(slot),
        Source::Anonymous | Source::Env(_) => Ok(()),
    }
}

impl Snapshot {
    // D6/D11 的调用方持有会话，值仅借用隐藏输入的有效区间。
    #[cfg(test)]
    pub(crate) fn rotate(
        self,
        store: Store,
        data: &[u8],
        vault: &mut Vault,
        ring: &dyn Keyring,
    ) -> Result<(), &'static str> {
        self.rotate_with(store, data, vault, ring, |f, b| f.write_all(b))
    }

    #[cfg(test)]
    pub(super) fn rotate_with(
        mut self,
        store: Store,
        data: &[u8],
        vault: &mut Vault,
        ring: &dyn Keyring,
        write: impl FnOnce(&mut File, &[u8]) -> io::Result<()>,
    ) -> Result<(), &'static str> {
        if !credentials::valid(data) {
            return Err(BAD);
        }
        let reference = reference(store, ring)?;
        let name = self
            .draft
            .get("agent")
            .and_then(|v| v.get("provider"))
            .and_then(Value::as_str)
            .ok_or(INVALID)?
            .to_owned();
        let provider = self
            .draft
            .get_mut("providers")
            .and_then(|v| v.get_mut(&name))
            .and_then(Value::as_table_mut)
            .ok_or(INVALID)?;
        provider.remove("api_key_env");
        provider.insert("credential".into(), reference.into());
        self.publish_draft(Some(data), vault, ring, write)
    }
    pub(in crate::agent::config) fn publish_draft(
        self,
        data: Option<&[u8]>,
        vault: &mut Vault,
        ring: &dyn Keyring,
        write: impl FnOnce(&mut File, &[u8]) -> io::Result<()>,
    ) -> Result<(), &'static str> {
        // 即使草稿来自内部调用，也要先校验实例名才能构造文件名。
        let (cfg, source) = select(&self.draft)?;
        let name = &cfg.permissions.instance;
        if self.metadata.is_none() {
            super::super::walk(&self.path, true).map_err(|_| FAILED)?;
        }
        let dir = lock(&self.path)?;
        self.verify(&dir)?;
        // 草稿可能已切换默认实例，旧引用必须从原文中按目标实例名查找。
        let original = if self.metadata.is_none() {
            Table::new()
        } else {
            Self::normalize(&self.original)?.0
        };
        let old = original
            .get("providers")
            .and_then(|v| v.get(name))
            .and_then(Value::as_table)
            .map(|provider| Source::parse(provider, name, true))
            .transpose()?;
        // 待提交的会话值独立持有。失败时随临时 Vault 释放，原会话不变。
        let mut pending = Vault::default();
        if let Some(data) = data {
            if !credentials::valid(data) {
                return Err(BAD);
            }
            match &source {
                Source::File(slot) => publish(&dir, slot, data)?,
                Source::Keyring(slot) => ring.put(slot, data)?,
                Source::Session(slot) => {
                    pending.insert(slot, &cfg.permissions.raw_endpoint, data)?
                }
                _ => return Err(BAD),
            }
        }
        let mut published = false;
        let saved = (|| {
            match (&source, data) {
                (Source::File(_), Some(_)) => dir.sync_all().map_err(|_| BAD)?,
                (Source::Keyring(slot), Some(data))
                    if !ring.get(slot)?.is_some_and(|v| v.0.as_bytes() == data) =>
                {
                    return Err(BAD);
                }
                _ => {}
            }
            self.commit(&dir, write, &mut published)
        })();
        if !published && data.is_some() {
            erase(&source, &dir, &mut pending, ring).map_err(|_| "配置未替换，新凭据清理失败")?;
        } else if published {
            vault.adopt(pending);
            if saved.is_ok()
                && let Some(old) = old
                && old != source
            {
                erase(&old, &dir, vault, ring).map_err(|_| "配置已替换，旧凭据清理失败")?;
            }
        }
        saved
    }

    pub(in crate::agent::config) fn remove_provider(
        &mut self,
        name: &str,
        vault: &mut Vault,
        ring: &dyn Keyring,
        write: impl FnOnce(&mut File, &[u8]) -> io::Result<()>,
    ) -> Result<Option<&'static str>, &'static str> {
        let dir = lock(&self.path)?;
        self.verify(&dir)?;
        let (mut draft, _) = Self::normalize(&self.original)?;
        let provider = draft
            .get_mut("providers")
            .and_then(Value::as_table_mut)
            .and_then(|providers| providers.remove(name))
            .ok_or(INVALID)?;
        let old = Source::parse(provider.as_table().ok_or(INVALID)?, name, true)?;
        super::super::selection::forget(&mut draft, name);
        self.draft = draft;
        let mut published = false;
        let saved = self.commit(&dir, write, &mut published);
        // 已提交时即使清理失败，调用方仍要更新会话。
        if !published {
            return saved.map(|_| None);
        }
        let cleanup = erase(&old, &dir, vault, ring);
        Ok(match (saved, cleanup) {
            (Err(_), Err(_)) => Some("配置已替换，目录同步和旧凭据清理失败"),
            (_, Err(_)) => Some("配置已替换，旧凭据清理失败"),
            (result, Ok(())) => result.err(),
        })
    }

    // 只撤销原快照选中的实例。远程实例保留失效引用，不能退化为匿名请求。
    #[cfg(test)]
    pub(crate) fn disconnect(
        mut self,
        vault: &mut Vault,
        ring: &dyn Keyring,
    ) -> Result<(), &'static str> {
        let dir = lock(&self.path)?;
        self.verify(&dir)?;
        let original = document(&self.original)?;
        let (_, source) = select(&original)?;
        if matches!(source, Source::Env(_)) {
            let name = original
                .get("agent")
                .and_then(|v| v.get("provider"))
                .and_then(Value::as_str)
                .unwrap_or("default");
            if let Some(provider) = self
                .draft
                .get_mut("providers")
                .and_then(|v| v.get_mut(name))
                .and_then(Value::as_table_mut)
            {
                if !super::super::address(provider)?.1 {
                    return Err("远程实例不能匿名访问，请先在草稿中移除此实例并选择其他提供商");
                }
                provider.remove("api_key_env");
            }
            return self.commit(&dir, |f, b| f.write_all(b), &mut false);
        }
        erase(&source, &dir, vault, ring)
    }
}

pub(in crate::agent::config) fn reference(
    store: Store,
    ring: &dyn Keyring,
) -> Result<String, &'static str> {
    let kind = match store {
        Store::File => "file",
        Store::Session => "session",
        Store::Keyring | Store::Auto if ring.available() => "keyring",
        _ => return Err(CHOOSE),
    };
    let mut random = [0; 16];
    SystemRandom::new().fill(&mut random).map_err(|_| BAD)?;
    let reference = format!("{kind}:{:032x}", u128::from_ne_bytes(random));
    Ok(reference)
}
