//! Build a fixed mount plan before approval. Never retry the payload outside bwrap.
use super::*;
use std::{os::unix::fs::MetadataExt, path::Path};

pub(super) const BWRAP: &str = "/usr/bin/bwrap";

pub(in crate::agent::files) fn valid(program: &str, args: &[&str]) -> bool {
    let path = Path::new(program);
    path.is_absolute()
        && !program.contains(char::is_control)
        && !args.iter().any(|arg| arg.contains(char::is_control))
        && !super::super::live::auth_program(program)
        && !matches!(
            path.file_name().and_then(|n| n.to_str()),
            Some(
                "sh" | "bash"
                    | "dash"
                    | "zsh"
                    | "fish"
                    | "ksh"
                    | "setpriv"
                    | "newgrp"
                    | "sg"
                    | "sudoedit"
                    | "chroot"
                    | "nsenter"
            )
        )
}

pub(super) fn mounts(root: &Path, git_status: bool) -> Option<Vec<String>> {
    if root.parent()?.parent().is_none()
        || root.starts_with("/proc")
        || root.starts_with("/sys")
        || root.starts_with("/dev")
    {
        return None;
    }
    for key in [
        "XDG_CONFIG_HOME",
        "XDG_STATE_HOME",
        "XDG_DATA_HOME",
        "XDG_CACHE_HOME",
    ] {
        if let Some(dir) = std::env::var_os(key) {
            let rush = Path::new(&dir).join("rush");
            if root.starts_with(&rush) || rush.starts_with(root) {
                return None;
            }
        }
    }
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    if home.as_ref().is_some_and(|h| h.starts_with(root))
        || root
            .components()
            .any(|c| protected(c.as_os_str().to_str().unwrap_or("")))
    {
        return None;
    }
    let mut v: Vec<String> = "--unshare-all --unshare-user --disable-userns --die-with-parent --new-session --cap-drop ALL
        --symlink /usr/bin/gcc /etc/alternatives/cc --proc /proc --dev /dev --tmpfs /tmp --dir /tmp/home --dir /tmp/cache
        --setenv HOME /tmp/home --setenv XDG_CACHE_HOME /tmp/cache
        --setenv CARGO_HOME /tmp/cache/cargo --setenv CARGO_TARGET_DIR /tmp/cache/target --setenv GIT_OPTIONAL_LOCKS 0
        --setenv PATH /opt/rust/bin:/opt/node/bin:/usr/local/bin:/usr/bin:/bin
        --symlink usr/bin /bin --symlink usr/lib /lib --symlink usr/lib64 /lib64"
        .split_whitespace().map(String::from).collect();
    for dir in [
        "/usr/bin",
        "/usr/lib",
        "/usr/lib64",
        "/usr/include",
        "/usr/share",
        "/usr/libexec",
        "/usr/local/bin",
        "/usr/local/lib",
        "/usr/local/share",
    ] {
        v.extend(["--ro-bind-try".into(), dir.into(), dir.into()]);
    }
    if let Some(h) = home {
        for (base, dest) in [
            (".rustup/toolchains", "/opt/rust"),
            (".nvm/versions/node", "/opt/node"),
        ] {
            let base = h.join(base);
            if let Ok(entries) = fs::read_dir(&base) {
                let mut paths = entries
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.canonicalize().is_ok_and(|q| q == *p) && p.is_dir())
                    .collect::<Vec<_>>();
                paths.sort();
                if let Some(p) = paths.last() {
                    v.extend(["--ro-bind".into(), p.to_str()?.into(), dest.into()]);
                }
            }
        }
    }
    v.extend([
        "--bind".into(),
        ".".into(),
        "/work".into(),
        "--chdir".into(),
        "/work".into(),
    ]);
    // Reject special files, host hard links and foreign devices before sharing the tree.
    let dev = root.metadata().ok()?.dev();
    let mut pending = vec![root.to_owned()];
    let mut left = 100_000usize;
    while let Some(dir) = pending.pop() {
        for e in dir.read_dir().ok()? {
            left = left.checked_sub(1)?;
            let e = e.ok()?;
            let p = e.path();
            let m = e.metadata().ok()?;
            if m.dev() != dev {
                return None;
            }
            let name = e.file_name();
            let name = name.to_str()?;
            if protected(name) {
                let dst = Path::new("/work").join(p.strip_prefix(root).ok()?);
                let dst = dst.to_str()?;
                if m.is_dir() {
                    v.extend(["--tmpfs".into(), dst.into()]);
                    // Only the exact status query sees repository data. Never mount config or hooks.
                    if git_status && dst == "/work/.git" {
                        for item in ["HEAD", "index", "refs", "objects", "packed-refs"] {
                            let source = p.join(item);
                            if source.try_exists().ok()? {
                                if source.canonicalize().ok()? != source {
                                    return None;
                                }
                                v.extend([
                                    "--ro-bind".into(),
                                    source.to_str()?.into(),
                                    format!("{dst}/{item}"),
                                ]);
                            }
                        }
                    }
                    v.extend(["--remount-ro".into(), dst.into()]);
                } else if m.is_file() {
                    v.extend(["--ro-bind".into(), "/dev/null".into(), dst.into()]);
                } else {
                    return None;
                }
            } else if m.is_dir() {
                pending.push(p)
            } else if !(m.is_symlink() || m.is_file() && m.nlink() == 1) {
                return None;
            }
        }
    }
    v.extend(["--remount-ro".into(), "/".into(), "--".into()]);
    Some(v)
}

fn protected(name: &str) -> bool {
    matches!(
        name,
        ".git"
            | ".hg"
            | ".svn"
            | ".ssh"
            | ".gnupg"
            | ".aws"
            | ".config"
            | ".local"
            | ".rush"
            | ".netrc"
            | ".npmrc"
            | ".docker"
            | ".kube"
            | ".git-credentials"
            | "credentials.toml"
            | "id_rsa"
            | "id_ed25519"
    ) || name.starts_with(".env")
        || name.ends_with(".pem")
        || name.ends_with(".key")
}

#[cfg(test)]
thread_local! {pub(super) static DISABLED:std::cell::Cell<bool>=const{std::cell::Cell::new(false)};}

pub(super) fn probe(
    root: &Path,
    fd: &File,
    ctl: &Control<'_>,
    git_status: bool,
) -> Option<Vec<String>> {
    #[cfg(test)]
    if DISABLED.get() {
        return None;
    }
    let plan = mounts(root, git_status)?;
    let mut args = plan.iter().map(String::as_str).collect::<Vec<_>>();
    args.push("/usr/bin/true");
    let r = execute(BWRAP, &args, fd, Stdio::null(), ctl, Duration::from_secs(2)).ok()?;
    (r.status.success() && r.stopped.is_none()).then_some(plan)
}
