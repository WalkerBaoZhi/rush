use crate::shell::environment::Environment;
use nix::{
    fcntl::{OFlag, openat},
    sys::stat::Mode,
    unistd::geteuid,
};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::ffi::OsString;
use std::fs::File;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path};

// REPL 单线程。只读快照随 fork 继承，不修改进程环境，也不传给外部辅助程序。
// 直接 -a 未进入 REPL，继续从启动环境取值。已安装快照中不存在的名称绝不回退。
thread_local! {
    static EXPORTED: RefCell<Option<BTreeMap<OsString, OsString>>> = const { RefCell::new(None) };
}

pub(crate) fn install(snapshot: &Environment) {
    EXPORTED.set(Some(snapshot.envp().into_iter().collect()));
}

pub(crate) fn var_os(name: &str) -> Option<OsString> {
    EXPORTED.with_borrow(|snapshot| match snapshot {
        Some(env) => env.get(OsStr::new(name)).cloned(),
        None => std::env::var_os(name),
    })
}

pub(crate) fn lookup(name: &str) -> Option<String> {
    var_os(name)?.into_string().ok()
}

use std::path::PathBuf;

pub(crate) fn location(key: &str, fallback: &str, name: &str) -> Option<PathBuf> {
    var_os(key)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            var_os("HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .map(|p| p.join(fallback))
        })
        .map(|p| p.join("rush").join(name))
}

pub(crate) fn walk(path: &Path, create: bool) -> io::Result<File> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("配置路径无效"))?;
    let user = geteuid().as_raw();
    let mut dir = File::open("/")?;
    let root_owner = dir.metadata()?.uid();
    let flags = OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC;
    // 逐层持有目录描述符，避免检查过的路径被替换为链接。
    let mut components = parent.components().peekable();
    while let Some(component) = components.next() {
        let name = match component {
            Component::RootDir => continue,
            Component::Normal(name) => name,
            _ => return Err(io::Error::other("配置目录路径不可包含 ..")),
        };
        let open = || {
            openat(
                &dir,
                name,
                flags | OFlag::O_PATH | OFlag::O_DIRECTORY,
                Mode::empty(),
            )
        };
        dir = match open() {
            Err(nix::errno::Errno::ENOENT) if create => {
                match nix::sys::stat::mkdirat(&dir, name, Mode::S_IRWXU) {
                    Ok(()) | Err(nix::errno::Errno::EEXIST) => {}
                    Err(e) => return Err(e.into()),
                }
                open()?
            }
            other => other.map_err(|e| {
                io::Error::new(
                    io::Error::from(e).kind(),
                    format!("请检查配置目录是否存在且不含符号链接（{e}）"),
                )
            })?,
        }
        .into();
        let meta = dir.metadata()?;
        let owner = meta.uid();
        // 容器中根目录属主可能映射为其他 UID。允许带 sticky 位的系统临时目录。
        let system = components.peek().is_some() && owner == root_owner;
        if (owner != user && !system)
            || (meta.mode() & 0o022 != 0 && !(system && meta.mode() & 0o1000 != 0))
        {
            return Err(io::Error::other(
                "配置目录属主或权限不安全，请检查目录写权限",
            ));
        }
    }
    Ok(dir)
}
