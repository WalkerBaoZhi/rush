use crate::executor::{self, Streams};
use crate::parser::{self, Condition, SimpleCommand};
use std::env;
use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::process::Child;

pub enum Outcome {
    Continue,
    SyntaxError,
    Exit,
}

#[derive(Default)]
pub struct Session {
    pub status: u8,
}

impl Session {
    pub fn execute(&mut self, line: &[u8]) -> Outcome {
        let list = match parser::parse(line) {
            Ok(list) => list,
            Err(message) => {
                eprintln!("rush: {message}");
                self.status = 2;
                return Outcome::SyntaxError;
            }
        };
        for pipeline in list {
            match pipeline.condition {
                Condition::Success if self.status != 0 => continue,
                Condition::Failure if self.status == 0 => continue,
                _ => {}
            }
            if let Outcome::Exit = self.pipeline(pipeline.commands) {
                return Outcome::Exit;
            }
        }
        Outcome::Continue
    }

    fn pipeline(&mut self, commands: Vec<SimpleCommand>) -> Outcome {
        let count = commands.len();
        let mut children = Vec::new();
        let mut launchers = Vec::new();
        let mut input = None;
        let mut result = 0;
        let mut abort = false;
        let previous = self.status;

        for (index, cmd) in commands.into_iter().enumerate() {
            let last = index + 1 == count;
            let streams = match Streams::stage(&mut input, last) {
                Ok(streams) => streams,
                Err(error) => {
                    eprintln!("rush: 创建管道或标准流: {error}");
                    abort = true;
                    break;
                }
            };
            // 打开 FIFO 可能等待后续段。让带重定向的前置段独立打开并启动，
            // 不预查文件类型，避免检查与打开之间目标被替换。
            if !last && !cmd.redirects.is_empty() {
                match std::thread::Builder::new()
                    .spawn(move || start(cmd, streams, previous, false))
                {
                    Ok(handle) => launchers.push(handle),
                    Err(error) => {
                        eprintln!("rush: 创建管道启动线程: {error}");
                        abort = true;
                        break;
                    }
                }
                continue;
            }
            match start(cmd, streams, previous, count == 1) {
                Stage::Child(child) => children.push((child, last)),
                Stage::Done(status) => result = status,
                Stage::Exit(status) => {
                    self.status = status;
                    return Outcome::Exit;
                }
            }
        }
        drop(input);
        // 先收齐启动结果，再回收子进程。线程完成次序不能覆盖末段状态。
        for launcher in launchers {
            match launcher.join() {
                Ok(Stage::Child(child)) => children.push((child, false)),
                Ok(Stage::Done(_) | Stage::Exit(_)) => {}
                Err(_) => {
                    eprintln!("rush: 管道启动线程异常退出");
                    abort = true;
                }
            }
        }
        if abort {
            for (child, _) in &mut children {
                if let Err(e) = child.kill() {
                    eprintln!("rush: 终止进程 {}: {e}", child.id());
                }
            }
        }
        for (child, last) in children {
            let status = executor::wait(child);
            if last {
                result = status;
            }
        }
        self.status = if abort { 1 } else { result };
        Outcome::Continue
    }
}

enum Stage {
    Child(Child),
    Done(u8),
    Exit(u8),
}

fn start(cmd: SimpleCommand, mut streams: Streams, previous: u8, standalone: bool) -> Stage {
    for redirect in cmd.redirects {
        if let Err(error) = streams.redirect(redirect, previous) {
            let _ = writeln!(streams.error, "rush: {error}");
            return Stage::Done(1);
        }
    }
    let argv: Vec<_> = cmd
        .words
        .into_iter()
        .flat_map(|w| w.fields(previous))
        .collect();
    let Some((program, args)) = argv.split_first() else {
        return Stage::Done(0);
    };
    let builtin = matches!(program.as_bytes(), b"cd" | b"pwd" | b"exit");
    if builtin && standalone {
        let (status, exit) = run_builtin(
            program,
            args,
            previous,
            &mut streams.output,
            &mut streams.error,
        );
        return if exit {
            Stage::Exit(status)
        } else {
            Stage::Done(status)
        };
    }
    match streams.spawn(program, args, builtin.then_some(previous)) {
        Ok(child) => Stage::Child(child),
        Err(status) => Stage::Done(status),
    }
}

pub fn run_builtin(
    program: &OsStr,
    args: &[OsString],
    previous: u8,
    mut output: impl Write,
    mut error: impl Write,
) -> (u8, bool) {
    let result = match (program.as_bytes(), args) {
        (b"exit", []) => return (previous, true),
        (b"exit", [arg]) if let Some(code) = arg.to_str().and_then(|s| s.parse::<u8>().ok()) => {
            return (code, true);
        }
        (b"exit", _) => {
            let _ = writeln!(error, "rush: 用法: exit [0-255]");
            return (2, false);
        }
        (b"pwd", []) => env::current_dir()
            .and_then(|path| {
                output.write_all(path.as_os_str().as_bytes())?;
                output.write_all(b"\n")
            })
            .map_err(|e| format!("pwd: {e}")),
        (b"cd", _) if args.len() <= 1 => args
            .first()
            .cloned()
            .or_else(|| env::var_os("HOME"))
            .ok_or_else(|| "cd: 未设置 HOME".to_string())
            .and_then(|path| env::set_current_dir(&path).map_err(|e| format!("cd: {path:?}: {e}"))),
        _ => {
            let _ = writeln!(error, "rush: {program:?}: 内置命令或参数错误");
            return (2, false);
        }
    };
    match result {
        Ok(()) => (0, false),
        Err(message) => {
            let _ = writeln!(error, "rush: {message}");
            (1, false)
        }
    }
}
