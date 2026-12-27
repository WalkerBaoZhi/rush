//! B4 仅用于可信、无并发写入的临时目录。rename 不是按旧内容比较交换。
use super::{Action, Control, End, Error, Gate, Workspace, permitted};
use nix::fcntl::{OFlag, OpenHow, ResolveFlag, openat2};
use std::fs::{self, File, Metadata, OpenOptions, Permissions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::PathBuf;

#[derive(Debug, PartialEq)]
pub(super) enum Failure {
    Input(Error),
    Changed,
    Io,
    Cleanup,
    // rename 已成功，调用者不能把后续失败当作未修改或自动重试。
    Committed {
        verified: bool,
        stopped: Option<End>,
    },
}

impl From<io::Error> for Failure {
    fn from(_: io::Error) -> Self {
        Self::Io
    }
}
impl From<Error> for Failure {
    fn from(e: Error) -> Self {
        Self::Input(e)
    }
}

type Result<T> = std::result::Result<T, Failure>;

fn check(control: &Control<'_>) -> Result<()> {
    match control.stopped() {
        Some(end) => Err(Error::Stopped(end).into()),
        None => Ok(()),
    }
}

fn identity(m: &Metadata) -> (u64, u64) {
    (m.dev(), m.ino())
}
fn attributes(m: &Metadata) -> (u32, u32, u32) {
    (m.uid(), m.gid(), m.mode())
}

// 不复制 ACL、安全标签或其他扩展属性，发现此类文件或无法检查时拒绝。
fn plain(file: &File) -> Result<Metadata> {
    let meta = file.metadata()?;
    // SAFETY: fd 由 file 持有。size=0 只查询长度，不写入缓冲区。
    let size = unsafe { nix::libc::flistxattr(file.as_raw_fd(), std::ptr::null_mut(), 0) };
    if size != 0
        || meta.uid() != nix::unistd::geteuid().as_raw()
        || !matches!(meta.mode() & 0o7777, 0o600 | 0o640 | 0o644)
        || meta.nlink() != 1
        || !meta.is_file()
    {
        return Err(Error::Denied.into());
    }
    Ok(meta)
}

fn fd_path(file: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()))
}

pub(super) struct Snapshot {
    root: String,
    parent: File,
    // 持有原 inode，防止删除后 inode 号被复用。
    original: File,
    meta: Metadata,
    text: String,
}

impl Snapshot {
    pub(super) fn capture(ws: &Workspace<'_>, path: &str) -> Result<Self> {
        let root = fs::read_link(fd_path(&ws.root))?
            .into_os_string()
            .into_string()
            .map_err(|_| Error::Denied)?;
        let directory = path.rsplit_once('/').map_or(".", |(dir, _)| dir);
        let how = OpenHow::new()
            .flags(OFlag::O_PATH | OFlag::O_DIRECTORY | OFlag::O_CLOEXEC)
            .resolve(
                ResolveFlag::RESOLVE_BENEATH
                    | ResolveFlag::RESOLVE_NO_SYMLINKS
                    | if ws.full {
                        ResolveFlag::empty()
                    } else {
                        ResolveFlag::RESOLVE_NO_XDEV
                    },
            );
        let parent = File::from(openat2(&ws.root, directory, how).map_err(|_| Error::Unavailable)?);
        let original = ws.open(path)?;
        let meta = plain(&original)?;
        let text = ws.text(&original)?;
        Ok(Self {
            root,
            parent,
            original,
            meta,
            text,
        })
    }

    pub(super) fn unchanged(&self, ws: &Workspace<'_>, path: &str) -> Result<File> {
        let now = Self::capture(ws, path).map_err(|_| Failure::Changed)?;
        let stamp = |m: &Metadata| {
            (
                identity(m),
                attributes(m),
                m.ctime(),
                m.ctime_nsec(),
                m.mtime(),
                m.mtime_nsec(),
            )
        };
        if self.root != now.root
            || identity(&self.parent.metadata()?) != identity(&now.parent.metadata()?)
            || stamp(&self.meta) != stamp(&now.meta)
            || now.text != self.text
        {
            return Err(Failure::Changed);
        }
        Ok(now.original)
    }
}

pub(super) struct Edit<'a> {
    pub(super) path: &'a str,
    pub(super) old: &'a str,
    pub(super) new: &'a str,
}

impl Edit<'_> {
    fn apply(&self, before: &str, ws: &Workspace<'_>) -> Result<String> {
        if self.old.is_empty() || self.old == self.new || self.new.contains('\0') {
            return Err(Error::InvalidQuery.into());
        }
        let Some(start) = before.find(self.old) else {
            return Err(Error::InvalidQuery.into());
        };
        // rfind 也能发现 aaa 中两个重叠的 aa。
        if before.rfind(self.old) != Some(start) {
            return Err(Error::InvalidQuery.into());
        }
        if self.new.len() > ws.max_bytes as usize - (before.len() - self.old.len()) {
            return Err(Error::Limit.into());
        }
        let after = before.replacen(self.old, self.new, 1);
        if (ws.reject)(&after) {
            return Err(Error::Denied.into());
        }
        if after.lines().count() > ws.max_lines {
            return Err(Error::Limit.into());
        }
        Ok(after)
    }
}

pub(super) struct Editor<'a> {
    pub(super) ws: &'a Workspace<'a>,
    pub(super) writable: &'a [&'a str],
}

impl Editor<'_> {
    pub(super) fn replace_text(
        &self,
        gate: &mut Gate,
        control: &Control<'_>,
        edit: Edit<'_>,
        ask: impl FnOnce(usize, &str) -> bool,
    ) -> Result<String> {
        let path = edit.path;
        check(control)?;
        if !permitted(path)
            || (!self.ws.full && !self.ws.readable.contains(&path))
            || !self.writable.contains(&path)
        {
            return Err(Error::Denied.into());
        }
        let snap = Snapshot::capture(self.ws, path)?;
        let after = edit.apply(&snap.text, self.ws)?;
        let action = Action::Replace {
            root: &snap.root,
            path,
            before: &snap.text,
            after: &after,
        };
        gate.perform(control, action, ask, |_| {
            Ok(self.commit(
                &snap,
                path,
                &after,
                control,
                #[cfg(test)]
                File::sync_all,
                |file, data| file.write_all(data),
            ))
        })
        .map_err(Error::Stopped)??;
        Ok(after)
    }

    fn commit(
        &self,
        snap: &Snapshot,
        path: &str,
        after: &str,
        control: &Control<'_>,
        #[cfg(test)] sync_parent: impl Fn(&File) -> io::Result<()>,
        write: impl FnOnce(&mut File, &[u8]) -> io::Result<()>,
    ) -> Result<()> {
        snap.unchanged(self.ws, path)?;
        check(control)?;
        let dir = fd_path(&snap.parent);
        let target = dir.join(path.rsplit('/').next().ok_or(Error::InvalidQuery)?);
        let mut random = [0; 16];
        File::open("/dev/urandom")?.read_exact(&mut random)?;
        let temp = dir.join(format!(".rush-{:032x}", u128::from_ne_bytes(random)));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)?;
        // 所有提交前错误走同一清理路径，清理失败必须报告。
        let prepared = (|| -> Result<Metadata> {
            // 恢复组读位之前验证属组，避免临时文件向其他组暴露内容。
            if plain(&file)?.gid() != snap.meta.gid() {
                return Err(Error::Denied.into());
            }
            write(&mut file, after.as_bytes())?;
            check(control)?;
            file.set_permissions(Permissions::from_mode(snap.meta.mode() & 0o777))?;
            file.sync_all()?;
            let staged = plain(&file)?;
            if attributes(&staged) != attributes(&snap.meta)
                || identity(&fs::symlink_metadata(&temp)?) != identity(&staged)
            {
                return Err(Failure::Changed);
            }
            snap.unchanged(self.ws, path)?;
            check(control)?;
            fs::rename(&temp, &target)?;
            Ok(staged)
        })();
        let staged = match prepared {
            Ok(meta) => meta,
            Err(e) => {
                fs::remove_file(&temp).map_err(|_| Failure::Cleanup)?;
                return Err(e);
            }
        };
        // O_PATH 不能直接 fsync，通过固定目录句柄重新打开。
        #[cfg(not(test))]
        let sync_parent = File::sync_all;
        let synced = File::open(dir)
            .and_then(|parent| sync_parent(&parent))
            .is_ok();
        let verified = Snapshot::capture(self.ws, path).is_ok_and(|now| {
            identity(&now.meta) == identity(&staged)
                && attributes(&now.meta) == attributes(&staged)
                && now.text == after
                && synced
        });
        let stopped = control.stopped();
        if !verified || stopped.is_some() {
            return Err(Failure::Committed { verified, stopped });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Temp, control};
    use super::*;
    use std::{cell::Cell, os::unix::fs::symlink, path::Path};

    fn setup() -> (Temp, Workspace<'static>) {
        let temp = Temp::new();
        let ws = temp.workspace(&["a", "dir/a"]);
        fs::write(temp.0.join("a"), "helo\n").unwrap();
        fs::set_permissions(temp.0.join("a"), Permissions::from_mode(0o640)).unwrap();
        (temp, ws)
    }
    fn editor<'a>(ws: &'a Workspace<'a>) -> Editor<'a> {
        Editor {
            ws,
            writable: &["a", "dir/a"],
        }
    }
    fn edit() -> Edit<'static> {
        Edit {
            path: "a",
            old: "helo",
            new: "hello",
        }
    }
    fn only(dir: &Path, text: &str) {
        assert_eq!(fs::read_dir(dir).unwrap().count(), 1);
        assert_eq!(fs::read_to_string(dir.join("a")).unwrap(), text);
    }

    #[test]
    fn full_preview_and_fresh_approval_preserve_mode() {
        let (temp, ws) = setup();
        let editor = editor(&ws);
        let mut gate = Gate::default();
        let control = control();
        assert_eq!(
            editor.replace_text(&mut gate, &control, edit(), |n, p| {
                assert_eq!(n, 1);
                assert!(p.contains(temp.0.to_str().unwrap()));
                assert!(p.contains(r#"文件="a""#));
                assert!(p.contains(r#"- "helo\n""#) && p.contains(r#"+ "hello\n""#));
                false
            }),
            Err(Failure::Input(Error::Stopped(End::ToolRejected)))
        );
        only(&temp.0, "helo\n");
        editor
            .replace_text(&mut gate, &control, edit(), |n, _| n == 2)
            .unwrap();
        only(&temp.0, "hello\n");
        assert_eq!(temp.0.join("a").metadata().unwrap().mode() & 0o7777, 0o640);
        let next = Edit {
            old: "hello",
            new: "\x1b[2J",
            ..edit()
        };
        assert!(
            editor
                .replace_text(&mut gate, &control, next, |n, p| {
                    assert_eq!(n, 3);
                    assert!(p.contains(r"\u{1b}") && !p.contains('\x1b'));
                    false
                })
                .is_err()
        );
        only(&temp.0, "hello\n");
    }

    #[test]
    fn rejects_ambiguous_edits_and_unsupported_targets_before_asking() {
        let (temp, ws) = setup();
        let editor = editor(&ws);
        let run = |e: &Editor<'_>, change| {
            e.replace_text(&mut Gate::default(), &control(), change, |_, _| {
                panic!("asked")
            })
        };
        assert!(
            run(
                &Editor {
                    ws: &ws,
                    writable: &[]
                },
                edit()
            )
            .is_err()
        );
        for (old, new) in [
            ("", "x"),
            ("helo", "helo"),
            ("missing", "x"),
            ("h", "\0"),
            ("h", "a\nb\nc\nd"),
            ("h", "12345678901234567890123456789012"),
        ] {
            assert!(run(&editor, Edit { old, new, ..edit() }).is_err());
            only(&temp.0, "helo\n");
        }
        let path = temp.0.join("a");
        for text in ["aaaa", "aaa"] {
            fs::write(&path, text).unwrap();
            assert_eq!(
                run(
                    &editor,
                    Edit {
                        old: "aa",
                        ..edit()
                    }
                ),
                Err(Failure::Input(Error::InvalidQuery))
            );
            only(&temp.0, text);
        }
        fs::write(&path, "helo\n").unwrap();
        fs::set_permissions(&path, Permissions::from_mode(0o444)).unwrap();
        assert_eq!(run(&editor, edit()), Err(Failure::Input(Error::Denied)));
        only(&temp.0, "helo\n");
    }

    #[test]
    fn stale_approval_never_overwrites_changed_target() {
        for change in ["bytes", "link", "mode", "inode", "directory"] {
            let (temp, ws) = setup();
            let dir = temp.0.join("dir");
            fs::create_dir(&dir).unwrap();
            let file = dir.join("a");
            fs::rename(temp.0.join("a"), &file).unwrap();
            let result = editor(&ws).replace_text(
                &mut Gate::default(),
                &control(),
                Edit {
                    path: "dir/a",
                    ..edit()
                },
                |_, _| {
                    match change {
                        "bytes" => fs::write(&file, "user\n").unwrap(),
                        "mode" => {
                            fs::set_permissions(&file, Permissions::from_mode(0o600)).unwrap()
                        }
                        "directory" => {
                            let moved = temp.0.join("moved");
                            fs::rename(&dir, &moved).unwrap();
                            fs::create_dir(&dir).unwrap();
                            fs::rename(moved.join("a"), &file).unwrap();
                        }
                        "inode" => {
                            fs::remove_file(&file).unwrap();
                            fs::write(&file, "helo\n").unwrap();
                        }
                        _ => {
                            fs::rename(&file, temp.0.join("other")).unwrap();
                            symlink("../other", &file).unwrap();
                        }
                    }
                    true
                },
            );
            assert_eq!(result, Err(Failure::Changed), "{change}");
            only(
                &dir,
                if change == "bytes" {
                    "user\n"
                } else {
                    "helo\n"
                },
            );
            if change == "link" {
                assert!(file.is_symlink());
            }
        }
    }

    #[test]
    fn failed_staging_cleans_up_and_rechecks_before_rename() {
        for fault in ["write", "cancel", "changed"] {
            let (temp, ws) = setup();
            let snap = Snapshot::capture(&ws, "a").unwrap();
            let cancelled = Cell::new(false);
            let control = Control {
                cancelled: &|| cancelled.get(),
                ..control()
            };
            let result = editor(&ws).commit(
                &snap,
                "a",
                "hello\n",
                &control,
                File::sync_all,
                |file, data| {
                    file.write_all(&data[..2])?;
                    if fault == "write" {
                        return Err(io::Error::from_raw_os_error(nix::libc::ENOSPC));
                    }
                    file.write_all(&data[2..])?;
                    if fault == "cancel" {
                        cancelled.set(true)
                    } else {
                        fs::write(temp.0.join("a"), "user\n")?
                    }
                    Ok(())
                },
            );
            assert_eq!(
                result,
                Err(match fault {
                    "write" => Failure::Io,
                    "cancel" => Failure::Input(Error::Stopped(End::Cancelled)),
                    _ => Failure::Changed,
                })
            );
            only(
                &temp.0,
                if fault == "changed" {
                    "user\n"
                } else {
                    "helo\n"
                },
            );
        }
    }

    #[test]
    fn parent_sync_failure_reports_committed_without_retry() {
        let (temp, ws) = setup();
        let snap = Snapshot::capture(&ws, "a").unwrap();
        let staged = std::cell::Cell::new(None);
        let syncs = std::cell::Cell::new(0);
        let result = editor(&ws).commit(
            &snap,
            "a",
            "hello\n",
            &control(),
            |parent| {
                assert_eq!(
                    identity(&parent.metadata()?),
                    identity(&fs::metadata(&temp.0)?)
                );
                only(&temp.0, "hello\n");
                assert_eq!(
                    Some(identity(&fs::metadata(temp.0.join("a"))?)),
                    staged.get()
                );
                syncs.set(syncs.get() + 1);
                Err(io::Error::from_raw_os_error(nix::libc::EIO))
            },
            |file, data| {
                assert!(staged.replace(Some(identity(&file.metadata()?))).is_none());
                file.write_all(data)
            },
        );
        assert_eq!(
            result,
            Err(Failure::Committed {
                verified: false,
                stopped: None
            })
        );
        assert_eq!(syncs.get(), 1);
        only(&temp.0, "hello\n");
        assert_eq!(
            Some(identity(&fs::metadata(temp.0.join("a")).unwrap())),
            staged.get()
        );
    }

    #[test]
    fn readback_failure_reports_changed_disk_without_retry() {
        let (temp, ws) = setup();
        let snap = Snapshot::capture(&ws, "a").unwrap();
        // 模拟存储层报告成功，但读回等长的错误内容。
        let result = editor(&ws).commit(
            &snap,
            "a",
            "hello\n",
            &control(),
            File::sync_all,
            |file, _| file.write_all(b"other\n"),
        );
        assert_eq!(
            result,
            Err(Failure::Committed {
                verified: false,
                stopped: None
            })
        );
        only(&temp.0, "other\n");
    }

    #[test]
    fn cancellation_after_rename_reports_committed() {
        let (temp, ws) = setup();
        let control = Control {
            cancelled: &|| fs::read(temp.0.join("a")).unwrap() == b"hello\n",
            ..control()
        };
        assert_eq!(
            editor(&ws).replace_text(&mut Gate::default(), &control, edit(), |_, _| true),
            Err(Failure::Committed {
                verified: true,
                stopped: Some(End::Cancelled)
            })
        );
        only(&temp.0, "hello\n");
    }
}
