use crate::{executor, parser};
use std::env;
use std::ffi::OsString;
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;

pub enum Outcome {
    Continue,
    SyntaxError,
    Exit,
}

#[derive(Default)]
pub struct Session {
    // 工作目录由 Rush 进程持有，外部命令通过继承获得同一目录。
    pub status: u8,
}

impl Session {
    pub fn execute(&mut self, line: &[u8]) -> Outcome {
        let command = match parser::parse(line) {
            Ok(Some(command)) => command,
            Ok(None) => return Outcome::Continue,
            Err(message) => {
                eprintln!("rush: {message}");
                self.status = 2;
                return Outcome::SyntaxError;
            }
        };
        let program = command.program.into_os_string();
        let args: Vec<_> = command
            .args
            .into_iter()
            .map(parser::Word::into_os_string)
            .collect();
        let args = args.as_slice();
        self.status = match program.as_bytes() {
            b"cd" if args.len() <= 1 => cd(args.first()),
            b"pwd" if args.is_empty() => pwd(),
            b"exit" if args.is_empty() => return Outcome::Exit,
            b"exit" => {
                if let [arg] = args
                    && let Some(code) = arg.to_str().and_then(|s| s.parse::<u8>().ok())
                {
                    self.status = code;
                    return Outcome::Exit;
                }
                eprintln!("rush: 用法: exit [0-255]");
                2
            }
            b"pwd" | b"cd" => {
                eprintln!("rush: {program:?}: 参数过多");
                2
            }
            _ => executor::external(&program, args),
        };
        Outcome::Continue
    }
}

fn cd(arg: Option<&OsString>) -> u8 {
    let Some(path) = arg.cloned().or_else(|| env::var_os("HOME")) else {
        eprintln!("rush: cd: 未设置 HOME");
        return 1;
    };
    if let Err(error) = env::set_current_dir(&path) {
        eprintln!("rush: cd: {path:?}: {error}");
        return 1;
    }
    0
}

fn pwd() -> u8 {
    let result = env::current_dir().and_then(|path| {
        let mut out = io::stdout().lock();
        out.write_all(path.as_os_str().as_bytes())?;
        out.write_all(b"\n")
    });
    match result {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("rush: pwd: {error}");
            1
        }
    }
}
