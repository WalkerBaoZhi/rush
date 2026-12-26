//! 前台控制终端专用。调用前由 Rush 安装 SIGINT 处理器。
//! 输入直接读入固定分配，避免经过标准输入的共享缓冲或扩容复制。
use crate::terminal;
use nix::poll::{PollFd, PollFlags, poll};
use nix::sys::termios::{self, LocalFlags, SetArg};
use nix::unistd::{getpgrp, read, tcgetpgrp};
use std::io::{self, stdin};
use std::os::fd::AsFd;

const LIMIT: usize = 1024;

pub(crate) struct Secret {
    bytes: Box<[u8; LIMIT + 1]>,
    len: usize,
}

fn wipe(bytes: &mut [u8]) {
    for byte in bytes {
        // SAFETY: 独占有效的字节，以易失写防止最后一次清零被优化掉。
        unsafe { std::ptr::write_volatile(byte, 0) }
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        wipe(&mut self.bytes[..]);
    }
}

impl Secret {
    pub(crate) fn expose(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
    fn backspace(&mut self) {
        if let Ok(s) = std::str::from_utf8(self.expose())
            && let Some(c) = s.chars().next_back()
        {
            self.len -= c.len_utf8();
            wipe(&mut self.bytes[self.len..]);
        }
    }
}

pub(crate) enum Outcome {
    Submitted(Secret),
    Cancelled,
    Interrupted,
    Eof,
}

#[cfg(test)]
pub(crate) fn prompt() -> io::Result<Outcome> {
    ask("")
}
pub(crate) fn ask(message: &str) -> io::Result<Outcome> {
    if tcgetpgrp(stdin()) != Ok(getpgrp()) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "秘密输入需要前台控制终端",
        ));
    }
    let saved = termios::tcgetattr(stdin())?;
    let mut mode = saved.clone();
    termios::cfmakeraw(&mut mode);
    // 进入和恢复时都丢弃排队的输入，防止粘贴的剩余内容进入下一条命令。
    let mut restore = super::Editing::apply(saved, &mode, SetArg::TCSAFLUSH)?;
    let result = verify_mode(termios::tcgetattr(stdin())?.local_flags).and_then(|()| {
        use io::Write;
        write!(io::stderr(), "{message}")?;
        collect()
    });
    restore.finish()?;
    result
}

fn verify_mode(flags: LocalFlags) -> io::Result<()> {
    if flags
        .intersects(LocalFlags::ECHO | LocalFlags::ECHONL | LocalFlags::ICANON | LocalFlags::ISIG)
    {
        return Err(io::Error::other("无法启用无回显输入"));
    }
    Ok(())
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "秘密须为 1 至 1024 字节的单行 UTF-8 文本，不可含控制字符",
    )
}

fn collect() -> io::Result<Outcome> {
    let mut buf = Secret {
        bytes: Box::new([0; LIMIT + 1]),
        len: 0,
    };
    let input = stdin();
    let mut fds = [PollFd::new(input.as_fd(), PollFlags::POLLIN)];
    loop {
        if terminal::interrupted() {
            return Ok(Outcome::Interrupted);
        }
        match poll(&mut fds, 80u16) {
            Ok(0) | Err(nix::errno::Errno::EINTR) => continue,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        let i = buf.len;
        match read(&input, &mut buf.bytes[i..=i]) {
            Ok(0) => return Ok(Outcome::Eof),
            Err(nix::errno::Errno::EINTR) => continue,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        match buf.bytes[i] {
            3 => return Ok(Outcome::Interrupted),
            4 => return Ok(Outcome::Eof),
            27 => return Ok(Outcome::Cancelled),
            8 | 127 => buf.backspace(),
            10 | 13 => {
                // 回车以外的排队数据意味着可能粘贴了多行。
                if i == 0
                    || poll(&mut fds, 0u16)? != 0
                    || std::str::from_utf8(buf.expose()).is_err()
                {
                    return Err(invalid());
                }
                buf.bytes[i] = 0;
                return Ok(Outcome::Submitted(buf));
            }
            0..=31 => return Err(invalid()),
            _ if i == LIMIT => return Err(invalid()),
            _ => {
                buf.len += 1;
                match std::str::from_utf8(buf.expose()) {
                    Ok(s)
                        if s.ends_with(['\u{2028}', '\u{2029}'])
                            || s.ends_with(char::is_control) =>
                    {
                        return Err(invalid());
                    }
                    Err(e) if e.error_len().is_some() => return Err(invalid()),
                    _ => {}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn reject_unsafe_mode() {
        for flag in [
            LocalFlags::ECHO,
            LocalFlags::ECHONL,
            LocalFlags::ICANON,
            LocalFlags::ISIG,
        ] {
            assert!(verify_mode(flag).is_err());
        }
    }

    #[test]
    fn erased_character() {
        let mut s = Secret {
            bytes: Box::new([0; LIMIT + 1]),
            len: 3,
        };
        s.bytes[..3].copy_from_slice("字".as_bytes());
        s.backspace();
        assert!(s.expose().is_empty() && s.bytes.iter().all(|b| *b == 0));
    }

    #[test]
    #[ignore = "由隔离 PTY 测试启动"]
    fn driver() {
        terminal::signals(false).unwrap();
        let result = match prompt() {
            Ok(Outcome::Submitted(s)) if s.expose() == "QXZ对".as_bytes() => "exact",
            Ok(Outcome::Submitted(s)) if s.expose() == [b'X'; LIMIT] => "limit",
            Ok(Outcome::Submitted(_)) => "unexpected",
            Ok(Outcome::Cancelled) => "cancel",
            Ok(Outcome::Interrupted) => "interrupt",
            Ok(Outcome::Eof) => "eof",
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => "refused",
            Err(e) if e.kind() == io::ErrorKind::InvalidInput => "invalid",
            Err(_) => "error",
        };
        eprint!("{result}");
    }

    #[test]
    fn isolated_pty() {
        assert!(
            Command::new("/usr/bin/python3")
                .env_clear()
                .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/secret.py"))
                .arg(std::env::current_exe().unwrap())
                .status()
                .unwrap()
                .success()
        );
    }
}
