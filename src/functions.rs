//! 仅按用户导出的配置根目录查找，不回退到工作目录。
mod review;
use crate::{context, parser, paths, shell::environment::valid_name, word};
use nix::{
    fcntl::{OFlag, openat, renameat},
    sys::stat::{Mode, fchmod},
    unistd::{UnlinkatFlags, geteuid, unlinkat},
};
pub use review::manage;
use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, Read, Write},
    os::unix::fs::MetadataExt,
    path::PathBuf,
};

const FILE: &str = "functions.toml";
const MAX: usize = 65536;
const INVALID: &str = "functions.toml 格式、容量或函数定义无效";
type Functions = BTreeMap<String, Definition>;

#[derive(serde::Deserialize, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Definition {
    description: String,
    pub params: Vec<String>,
    pub body: String,
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    version: u8,
    #[serde(default)]
    functions: Functions,
}
fn valid(name: &str) -> bool {
    name.len() <= 64
        && !name.starts_with('-')
        && valid_name(name.replace('-', "_").as_bytes())
        && !word::reserved(name.as_bytes())
        && !crate::shell::builtin_name(name.as_bytes())
        && !matches!(name, "function" | "time" | "select" | "coproc")
}
pub fn safe_body(body: &str) -> bool {
    body.len() <= 4096
        && !context::sensitive(&body.replace(['\n', '\t'], " "))
        && !body.to_ascii_lowercase().contains("private_key")
        && parser::parse(body.as_bytes()).is_ok_and(|list| !list.is_empty())
}
impl Definition {
    fn valid(&self) -> bool {
        self.params.len() <= 8
            && self.params.iter().enumerate().all(|(i, p)| {
                valid_name(p.as_bytes())
                    && !matches!(p.as_str(), "PWD" | "OLDPWD")
                    && !self.params[..i].contains(p)
            })
            && self.description.len() <= 256
            && !self.description.chars().any(char::is_control)
            && safe_body(&self.body)
    }
}
fn decode(text: &str) -> io::Result<Functions> {
    if text.len() > MAX {
        return Err(io::Error::other(INVALID));
    }
    let doc: Document = toml::from_str(text).map_err(|_| io::Error::other(INVALID))?;
    if doc.version != 1
        || doc.functions.len() > 64
        || !doc.functions.iter().all(|(n, f)| valid(n) && f.valid())
    {
        return Err(io::Error::other(INVALID));
    }
    Ok(doc.functions)
}
fn encode(items: &Functions) -> io::Result<String> {
    let mut text = String::from("version = 1\n");
    for (name, f) in items {
        // 已校验字段只需 TOML 和 JSON 共有的字符串转义。
        text.push_str(&format!(
            "\n[functions.{name}]\ndescription = {}\nparams = {}\nbody = {}\n",
            serde_json::to_string(&f.description)?,
            serde_json::to_string(&f.params)?,
            serde_json::to_string(&f.body)?
        ));
    }
    if decode(&text)? != *items {
        return Err(io::Error::other(INVALID));
    }
    Ok(text)
}

#[derive(PartialEq)]
struct Original {
    stamp: (u64, u64, i64, i64),
    text: String,
}
fn read(dir: &File) -> io::Result<Option<Original>> {
    // 先用 O_PATH 固定并检查类型，避免打开 FIFO 或设备。
    use std::os::fd::AsRawFd;
    let pin = match openat(
        dir,
        FILE,
        OFlag::O_PATH | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC,
        Mode::empty(),
    ) {
        Err(nix::errno::Errno::ENOENT) => return Ok(None),
        result => File::from(result?),
    };
    let m = pin.metadata()?;
    if !m.is_file()
        || m.uid() != geteuid().as_raw()
        || m.nlink() != 1
        || m.mode() & 0o7777 != 0o600
        || m.len() > MAX as u64
    {
        return Err(io::Error::other("functions.toml 权限、类型或大小不安全"));
    }
    let mut text = String::new();
    File::open(format!("/proc/self/fd/{}", pin.as_raw_fd()))?
        .take(MAX as u64 + 1)
        .read_to_string(&mut text)?;
    Ok(Some(Original {
        stamp: (m.dev(), m.ino(), m.ctime(), m.ctime_nsec()),
        text,
    }))
}
struct Snapshot {
    path: PathBuf,
    original: Option<Original>,
    items: Functions,
}
impl Snapshot {
    fn load() -> io::Result<Self> {
        Self::open(
            paths::location("XDG_CONFIG_HOME", ".config", FILE)
                .ok_or_else(|| io::Error::other("配置目录不可用"))?,
        )
    }
    fn open(path: PathBuf) -> io::Result<Self> {
        let original = match paths::walk(&path, false) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            dir => read(&dir?)?,
        };
        let items = original
            .as_ref()
            .map(|o| decode(&o.text))
            .transpose()?
            .unwrap_or_default();
        Ok(Self {
            path,
            original,
            items,
        })
    }
    fn save(&self) -> io::Result<()> {
        let text = encode(&self.items)?;
        let dir = File::from(openat(
            paths::walk(&self.path, true)?,
            ".",
            OFlag::O_DIRECTORY | OFlag::O_CLOEXEC,
            Mode::empty(),
        )?);
        dir.try_lock().map_err(io::Error::other)?;
        let check = || -> io::Result<()> {
            if read(&dir)? != self.original {
                return Err(io::Error::other("functions.toml 并发冲突，请重新审核"));
            }
            Ok(())
        };
        check()?;
        let pid = std::process::id();
        let mut sequence = 1u64;
        let (tmp, mut out) = loop {
            let tmp = format!(".functions.{pid}.{sequence}.tmp");
            match openat(
                &dir,
                tmp.as_str(),
                OFlag::O_WRONLY | OFlag::O_CREAT | OFlag::O_EXCL | OFlag::O_CLOEXEC,
                Mode::S_IRUSR | Mode::S_IWUSR,
            ) {
                Ok(fd) => break (tmp, File::from(fd)),
                Err(nix::errno::Errno::EEXIST) => sequence += 1,
                Err(err) => return Err(err.into()),
            }
        };
        let result = (|| -> io::Result<()> {
            fchmod(&out, Mode::S_IRUSR | Mode::S_IWUSR)?;
            out.write_all(text.as_bytes())?;
            out.sync_all()?;
            check()?;
            renameat(&dir, tmp.as_str(), &dir, FILE)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = unlinkat(&dir, tmp.as_str(), UnlinkatFlags::NoRemoveDir);
        }
        result?;
        dir.sync_all()
    }
}
pub fn lookup(name: &[u8]) -> Option<Definition> {
    let name = std::str::from_utf8(name).ok()?;
    if !valid(name) {
        return None;
    }
    Snapshot::load().ok()?.items.remove(name)
}
pub fn names() -> Vec<String> {
    Snapshot::load()
        .map(|s| s.items.into_keys().collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests;
