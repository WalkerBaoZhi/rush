use std::ffi::{OsStr, OsString};
use std::io::ErrorKind;
use std::os::unix::process::ExitStatusExt;
use std::process::Command;

pub fn external(program: &OsStr, args: &[OsString]) -> u8 {
    let mut command = Command::new(program);
    // 只更新子进程的 PWD。目录被删除时仍允许启动程序，避免传递过期路径。
    match std::env::current_dir() {
        Ok(path) => command.env("PWD", path),
        Err(_) => command.env_remove("PWD"),
    };
    match command.args(args).status() {
        Ok(status) => match status.signal() {
            Some(signal) => 128 + signal as u8,
            None => status.code().unwrap_or(1) as u8,
        },
        Err(error) => {
            eprintln!("rush: {program:?}: {error}");
            if error.kind() == ErrorKind::NotFound {
                127
            } else {
                126
            }
        }
    }
}
