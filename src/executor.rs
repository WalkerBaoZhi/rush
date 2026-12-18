use crate::parser::Redirect;
use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::process::ExitStatusExt;
use std::process::{Child, Command, ExitStatus};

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
    let _ = writeln!(stderr, "rush: {program:?}: {error}");
    if error.kind() == io::ErrorKind::NotFound {
        127
    } else {
        126
    }
}

pub fn external(program: &OsStr, args: &[OsString]) -> u8 {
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

impl Streams {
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
    pub fn redirect(&mut self, redirect: Redirect, status: u8) -> Result<(), String> {
        let (stderr, file) = match redirect {
            Redirect::Read(word) => {
                let path = word.path(status);
                self.input = File::open(&path).map_err(|e| format!("打开 {path:?}: {e}"))?;
                return Ok(());
            }
            Redirect::Write {
                stderr,
                append,
                path,
            } => {
                let path = path.path(status);
                let file = OpenOptions::new()
                    .create(true)
                    .write(true)
                    .append(append)
                    .truncate(!append)
                    .open(&path)
                    .map_err(|e| format!("写入 {path:?}: {e}"))?;
                (stderr, file)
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

    pub fn spawn(
        self,
        program: &OsStr,
        args: &[OsString],
        builtin_status: Option<u8>,
    ) -> Result<Child, u8> {
        let mut child = if let Some(status) = builtin_status {
            // 管道内置命令在独立 Rush 进程执行，直接传递已展开的参数。
            let mut child = Command::new("/proc/self/exe");
            child
                .arg("--rush-builtin")
                .arg(status.to_string())
                .arg(program)
                .args(args);
            child
        } else {
            command(program, args)
        };
        let stderr = self.error.try_clone().map_err(|e| {
            eprintln!("rush: 复制标准错误: {e}");
            1
        })?;
        child
            .stdin(self.input)
            .stdout(self.output)
            .stderr(stderr)
            .spawn()
            .map_err(|e| failure(program, e, self.error))
    }
}

pub fn wait(mut child: Child) -> u8 {
    match child.wait() {
        Ok(status) => code(status),
        Err(error) => {
            eprintln!("rush: 等待进程 {}: {error}", child.id());
            1
        }
    }
}
