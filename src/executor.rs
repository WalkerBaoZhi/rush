use crate::parser::Redirect;
use crate::shell::environment::Environment;
use nix::errno::Errno;
use nix::fcntl::{OFlag, open};
use nix::sys::stat::Mode;
use nix::unistd::{dup2_stderr, dup2_stdin, dup2_stdout, execve};
use std::env;
use std::ffi::{CString, OsStr, OsString};
use std::fs::File;
use std::io::{self, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::ExitStatusExt;
use std::process::{Command, ExitStatus};

fn code(status: ExitStatus) -> u8 {
    match status.signal() {
        Some(signal) => 128 + signal as u8,
        None => status.code().unwrap_or(1) as u8,
    }
}

fn command(program: &OsStr, args: &[OsString]) -> Command {
    let mut command = Command::new(program);
    match std::env::current_dir() {
        Ok(path) => command.env("PWD", path),
        Err(_) => command.env_remove("PWD"),
    };
    command.args(args);
    command
}

fn failure(program: &OsStr, error: io::Error, mut stderr: impl Write) -> u8 {
    let detail = if error.raw_os_error() == Some(nix::libc::E2BIG) {
        "execve E2BIG 参数或环境过长: "
    } else {
        ""
    };
    let _ = writeln!(stderr, "rush: {program:?}: {detail}{error}");
    if error.kind() == io::ErrorKind::NotFound {
        127
    } else {
        126
    }
}

pub fn external(program: &OsStr, args: &[OsString]) -> u8 {
    // execvp 会把空 PATH 当成当前目录。直接 argv 只在非空 PATH 的空段搜索当前目录。
    if !program.as_bytes().contains(&b'/') && env::var_os("PATH").is_some_and(|p| p.is_empty()) {
        return failure(program, Errno::ENOENT.into(), io::stderr());
    }
    match command(program, args).status() {
        Ok(status) => code(status),
        Err(error) => failure(program, error, io::stderr()),
    }
}

pub struct Streams {
    input: File,
    pub output: File,
    pub error: File,
}

fn duplicate(stream: impl AsFd) -> io::Result<File> {
    stream.as_fd().try_clone_to_owned().map(File::from)
}

// 安装前先建立守卫，部分 dup2 成功也必须逐个还原。
pub struct Restore(Streams);

impl Drop for Restore {
    fn drop(&mut self) {
        for (dup, fd) in [
            (
                dup2_stdin::<&File> as fn(_) -> nix::Result<()>,
                &self.0.input,
            ),
            (dup2_stdout, &self.0.output),
            (dup2_stderr, &self.0.error),
        ] {
            let mut result = dup(fd);
            while result == Err(Errno::EINTR) {
                result = dup(fd);
            }
            if let Err(e) = result {
                eprintln!("rush: 恢复标准流: {e}");
            }
        }
    }
}

impl Streams {
    pub fn install(self) -> io::Result<Restore> {
        let saved = Restore(Self::stage(&mut None, true)?);
        self.connect()?;
        Ok(saved)
    }

    pub fn connect(self) -> io::Result<()> {
        dup2_stdin(&self.input)?;
        dup2_stdout(&self.output)?;
        dup2_stderr(&self.error)?;
        Ok(())
    }

    pub fn stage(next: &mut Option<io::PipeReader>, last: bool) -> io::Result<Self> {
        let input = next.take();
        let output = if last {
            None
        } else {
            let (reader, writer) = io::pipe()?;
            *next = Some(reader);
            Some(writer)
        };
        Ok(Self {
            input: match input {
                Some(pipe) => OwnedFd::from(pipe).into(),
                None => duplicate(io::stdin())?,
            },
            output: match output {
                Some(pipe) => OwnedFd::from(pipe).into(),
                None => duplicate(io::stdout())?,
            },
            error: duplicate(io::stderr())?,
        })
    }

    // 每次复制都使用这一刻的目标，后续重定向不会改变已复制的描述符。
    pub fn redirect(&mut self, redirect: Redirect<(OsString, bool)>) -> Result<(), String> {
        let (stderr, file) = match redirect {
            Redirect::Read((path, hidden)) => {
                // 保留 EINTR，避免 Ctrl+C 后自动重试阻塞的 FIFO 打开操作。
                self.input = open(
                    path.as_os_str(),
                    OFlag::O_RDONLY | OFlag::O_CLOEXEC,
                    Mode::empty(),
                )
                .map_err(|e| {
                    if hidden {
                        format!("打开重定向目标: {e}")
                    } else {
                        format!("打开 {path:?}: {e}")
                    }
                })?
                .into();
                return Ok(());
            }
            Redirect::Write {
                stderr,
                append,
                path,
            } => {
                let (path, hidden) = path;
                let flags = OFlag::O_WRONLY
                    | OFlag::O_CREAT
                    | OFlag::O_CLOEXEC
                    | if append {
                        OFlag::O_APPEND
                    } else {
                        OFlag::O_TRUNC
                    };
                let file = open(path.as_os_str(), flags, Mode::from_bits_truncate(0o666)).map_err(
                    |e| {
                        if hidden {
                            format!("写入重定向目标: {e}")
                        } else {
                            format!("写入 {path:?}: {e}")
                        }
                    },
                )?;
                (stderr, file.into())
            }
            Redirect::Duplicate {
                stderr,
                source_stderr,
            } => {
                let source = if source_stderr {
                    &self.error
                } else {
                    &self.output
                };
                (
                    stderr,
                    source.try_clone().map_err(|e| format!("复制标准流: {e}"))?,
                )
            }
        };
        if stderr {
            self.error = file;
        } else {
            self.output = file;
        }
        Ok(())
    }

    pub fn detach_input(&mut self) -> io::Result<()> {
        self.input = File::open("/dev/null")?;
        Ok(())
    }

    pub fn exec(self, program: &OsStr, args: &[OsString], env: &Environment, hidden: bool) -> u8 {
        let error = dup2_stdin(&self.input)
            .and_then(|_| dup2_stdout(&self.output))
            .and_then(|_| dup2_stderr(&self.error))
            .and_then(|_| exec_program(program, args, env));
        match error {
            Ok(never) => match never {},
            Err(e) => failure(
                if hidden {
                    OsStr::new("<命令>")
                } else {
                    program
                },
                e.into(),
                self.error,
            ),
        }
    }
}

fn c_string(value: &OsStr) -> nix::Result<CString> {
    CString::new(value.as_bytes()).map_err(|_| Errno::EINVAL)
}

// execvp 在 ENOEXEC 时可能隐式启动 /bin/sh。逐个尝试 PATH 候选，交给内核判断格式。
fn exec_program(
    program: &OsStr,
    args: &[OsString],
    env: &Environment,
) -> nix::Result<std::convert::Infallible> {
    if program.is_empty() {
        return Err(Errno::ENOENT);
    }
    let argv = std::iter::once(program)
        .chain(args.iter().map(OsString::as_os_str))
        .map(c_string)
        .collect::<nix::Result<Vec<_>>>()?;
    let mut environment = Vec::new();
    for (mut key, value) in env.envp() {
        key.push("=");
        key.push(value);
        environment.push(c_string(&key)?);
    }
    if program.as_bytes().contains(&b'/') {
        return execve(&c_string(program)?, &argv, &environment);
    }
    let path = env.path();
    let mut error = Errno::ENOENT;
    for dir in env::split_paths(&path) {
        let file = c_string(dir.join(program).as_os_str())?;
        match execve(&file, &argv, &environment) {
            Err(Errno::ENOENT | Errno::ENOTDIR) => continue,
            Err(Errno::EACCES) => error = Errno::EACCES,
            result => return result,
        }
    }
    Err(error)
}
