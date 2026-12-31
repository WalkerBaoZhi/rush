use super::*;
use nix::fcntl::{OFlag, open};
use nix::sys::stat::Mode;
use nix::unistd::fchdir;
use std::path::PathBuf;

pub(super) fn target(args: &[OsString], env: &Environment) -> Result<(OsString, bool), String> {
    let key = match args.first() {
        None => "HOME",
        Some(arg) if arg == "-" => "OLDPWD",
        Some(arg) => return Ok((arg.clone(), false)),
    };
    env.get(OsStr::new(key))
        .filter(|p| !p.is_empty())
        .map(|p| (p, key == "OLDPWD"))
        .ok_or_else(|| format!("未设置 {key} 或值为空"))
}

impl Session {
    pub(super) fn apply_directory(&mut self, err: &mut impl Write) {
        let Some(channel) = self.jobs.completed.take() else {
            return;
        };
        channel.collect(self.generation, &mut self.jobs.grants);
        let result = channel
            .receive(self.generation)
            .map_err(String::from)
            .and_then(|request| {
                if let Some((file, path)) = request {
                    self.change(Some(&path), || fchdir(file).map_err(|e| e.to_string()))?;
                }
                Ok(())
            });
        if let Err(e) = result {
            let _ = writeln!(err, "rush: {e}");
        }
    }
    pub(super) fn cd(
        &mut self,
        path: OsString,
        print: bool,
        hidden: bool,
        streams: &mut Streams,
    ) -> Result<(), String> {
        let new = self.change(None, || {
            env::set_current_dir(&path).map_err(|e| {
                if hidden || print {
                    e.to_string()
                } else {
                    format!("{path:?}: {e}")
                }
            })
        })?;
        self.print_directory(new, print, streams)
    }
    fn change(
        &mut self,
        expected: Option<&str>,
        enter: impl FnOnce() -> Result<(), String>,
    ) -> Result<PathBuf, String> {
        let fd = open(
            ".",
            OFlag::O_PATH | OFlag::O_DIRECTORY | OFlag::O_CLOEXEC,
            Mode::empty(),
        )
        .map_err(|e| format!("保存原目录失败: {e}"))?;
        let old = env::current_dir().ok();
        enter()?;
        let checked = env::current_dir().and_then(|p| {
            if expected.is_some_and(|s| p.as_os_str() != s) {
                Err(io::Error::other("目标已改变"))
            } else {
                Ok(p)
            }
        });
        let current = resolve(checked, || fchdir(fd), env::current_dir);
        if current.changed {
            self.generation += 1;
            self.jobs.invalidate_directory();
            if let Some(old) = old {
                self.environment.remember_directory(old.into_os_string());
            }
            if self.function_depth == 0 && self.environment.main_pid == std::process::id() {
                crate::paths::install(&self.environment);
            }
        }
        current.path
    }
    fn print_directory(
        &self,
        new: PathBuf,
        print: bool,
        streams: &mut Streams,
    ) -> Result<(), String> {
        if print {
            if self.environment.main_pid != std::process::id() {
                use nix::sys::signal::{SigHandler, Signal, signal};
                // SAFETY: 单线程 fork 子进程仅安装忽略动作，输出后直接退出。
                unsafe { signal(Signal::SIGPIPE, SigHandler::SigIgn) }
                    .map_err(|e| format!("目录已改变，但设置输出信号失败: {e}"))?;
            }
            streams
                .output
                .write_all(new.as_os_str().as_bytes())
                .and_then(|_| streams.output.write_all(b"\n"))
                .map_err(|e| format!("目录已改变，但输出失败: {e}"))?;
        }
        Ok(())
    }
}

struct Directory {
    changed: bool,
    path: Result<PathBuf, String>,
}
fn resolve(
    path: io::Result<PathBuf>,
    restore: impl FnOnce() -> nix::Result<()>,
    recheck: impl FnOnce() -> io::Result<PathBuf>,
) -> Directory {
    match path {
        Ok(path) => Directory {
            changed: true,
            path: Ok(path),
        },
        Err(e) => match restore() {
            Ok(()) => Directory {
                changed: false,
                path: Err(format!("读取新目录失败: {e}，已恢复原目录")),
            },
            Err(r) => {
                let state = match recheck() {
                    Ok(_) => "已重新确认当前目录".to_string(),
                    Err(err) => format!("重新读取当前目录失败: {err}"),
                };
                Directory {
                    changed: true,
                    path: Err(format!("读取新目录失败: {e}，恢复原目录失败: {r}，{state}")),
                }
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deleted_target() {
        // cwd 是进程共享状态，仅在单独的测试进程中切换。
        if env::var_os("RUSH_S4_CHILD").is_none() {
            let root = env::temp_dir().join(format!("rush-s4-{}", std::process::id()));
            std::fs::create_dir(&root).unwrap();
            let out = std::process::Command::new("/usr/bin/timeout")
                .arg("5s")
                .arg(env::current_exe().unwrap())
                .args(["--exact", "shell::directory::tests::deleted_target"])
                .env_clear()
                .env("RUSH_S4_CHILD", "1")
                .current_dir(&root)
                .output()
                .unwrap();
            std::fs::remove_dir_all(root).unwrap();
            assert!(out.status.success(), "{out:?}");
            assert!(String::from_utf8_lossy(&out.stdout).contains("1 passed"));
            return;
        }
        let old = env::current_dir().unwrap();
        let fd = open(
            ".",
            OFlag::O_PATH | OFlag::O_DIRECTORY | OFlag::O_CLOEXEC,
            Mode::empty(),
        )
        .unwrap();
        let target = old.join("gone");
        std::fs::create_dir(&target).unwrap();
        env::set_current_dir(&target).unwrap();
        std::fs::remove_dir(target).unwrap();
        let result = resolve(env::current_dir(), || fchdir(fd), env::current_dir);
        assert!(!result.changed);
        assert!(result.path.unwrap_err().contains("已恢复原目录"));
        assert_eq!(env::current_dir().unwrap(), old);
    }

    #[test]
    fn failed_restore_rechecks_directory() {
        let result = resolve(
            Err(io::ErrorKind::NotFound.into()),
            || Err(nix::errno::Errno::EBADF),
            || Err(io::ErrorKind::PermissionDenied.into()),
        );
        assert!(result.changed);
        let message = result.path.unwrap_err();
        assert!(message.contains("恢复原目录失败") && message.contains("重新读取当前目录失败"));
    }
}
