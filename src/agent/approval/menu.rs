//! 前台控制终端的单次选择。保持 ISIG，让作业控制和任务取消沿用原信号路径。
use super::*;
use nix::sys::termios::{SetArg, Termios, tcsetattr};
use std::time::Instant;

struct Restore<'a>(&'a File, Option<&'a Termios>);
impl Restore<'_> {
    fn finish(&mut self) -> nix::Result<()> {
        while let Some(saved) = self.1 {
            match tcsetattr(self.0, SetArg::TCSAFLUSH, saved) {
                Err(nix::errno::Errno::EINTR) => continue,
                Err(e) => return Err(e),
                Ok(()) => self.1 = None,
            }
        }
        Ok(())
    }
}
impl Drop for Restore<'_> {
    fn drop(&mut self) {
        let _ = self.finish();
    }
}

pub(in crate::agent) fn choose<'a>(
    title: &str,
    choices: &[&'a str],
    suffix: &str,
    control: Option<&Control<'_>>,
    fresh: impl Fn() -> bool,
) -> Option<&'a str> {
    let tty = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags((OFlag::O_NOCTTY | OFlag::O_NONBLOCK).bits())
        .open("/dev/tty")
        .ok()?;
    let mut io = &tty;
    let enhanced = std::env::var_os("TERM").is_some_and(|v| v != "dumb" && !v.is_empty());
    let now = || control.map_or_else(Instant::now, |c| (c.now)());
    let mut prompt = String::from("\n");
    for line in title.split('\n') {
        for ch in line.chars() {
            if ch.is_control() || ch.escape_debug().nth(1) == Some('u') {
                prompt.extend(ch.escape_debug());
            } else {
                prompt.push(ch);
            }
        }
        prompt.push('\n');
    }
    prompt.push_str("回车默认取消，y 允许，n 拒绝。可选 ");
    prompt.push_str(&choices.join(" / "));
    if enhanced {
        prompt.push_str("，↑↓ 选择，Enter 确认，Esc 取消  \x1b[7mcancel\x1b[0m");
    }
    prompt.push('\n');
    prompt.push_str(suffix);
    'resume: loop {
        let epoch = GENERATION.load(Ordering::Relaxed);
        if control.is_some_and(|c| c.stopped().is_some()) {
            return None;
        }
        if !foreground(&tty).ok()? {
            if epoch == 0 {
                return None;
            }
            nix::sys::signal::raise(nix::sys::signal::Signal::SIGTTIN).ok()?;
            // 孤儿进程组可能忽略停止信号，不得空转。
            if GENERATION.load(Ordering::Relaxed) == epoch {
                return None;
            }
            continue;
        }
        if !fresh() {
            return None;
        }
        let start = now();
        let original = tcgetattr(&tty).ok()?;
        let mut mode = original.clone();
        mode.local_flags
            .remove(LocalFlags::ICANON | LocalFlags::ECHO | LocalFlags::ECHONL);
        tcsetattr(&tty, SetArg::TCSAFLUSH, &mode).ok()?;
        let mut restore = Restore(&tty, Some(&original));
        let mut output = prompt.as_bytes();
        let mut selected: usize = 0;
        let mut input = Vec::new();
        let mut last = now();
        let mut done = false;
        loop {
            let elapsed = now().duration_since(start);
            if GENERATION.load(Ordering::Relaxed) != epoch {
                while tcgetpgrp(&tty).ok()? != getpgrp() {
                    let before = GENERATION.load(Ordering::Relaxed);
                    nix::sys::signal::raise(nix::sys::signal::Signal::SIGTTIN).ok()?;
                    if GENERATION.load(Ordering::Relaxed) == before {
                        return None;
                    }
                }
                continue 'resume;
            }
            if tcgetpgrp(&tty).ok()? != getpgrp() {
                return None;
            }
            if let Some(c) = control {
                if c.approval_expired(elapsed) {
                    return None;
                }
            } else if crate::terminal::interrupt_pending() || elapsed >= Duration::from_secs(30) {
                return None;
            }
            let mut buf = [0; 128];
            let result = if output.is_empty() {
                io.read(&mut buf)
            } else {
                match io.write(output) {
                    Ok(0) => return None,
                    Ok(n) => {
                        output = &output[n..];
                        continue;
                    }
                    Err(e) => Err(e),
                }
            };
            match result {
                Ok(0) => return None,
                Ok(n) => {
                    last = now();
                    for &byte in &buf[..n] {
                        if done || byte == 4 || input.len() > 16 {
                            return None;
                        }
                        if matches!(byte, 10 | 13) {
                            done = true;
                            continue;
                        }
                        input.push(byte);
                        if enhanced && matches!(input.as_slice(), b"\x1b[A" | b"\x1b[B") {
                            selected = if byte == b'A' {
                                selected.saturating_sub(1usize)
                            } else {
                                (selected + 1).min(choices.len() - 1)
                            };
                            input.clear();
                            write!(io, "\r\x1b[2K\x1b[7m{}\x1b[0m", choices[selected]).ok()?;
                        }
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    // 等待同一粘贴或连发的尾部，整批拒绝。
                    if now().duration_since(last) >= Duration::from_millis(40) {
                        if input.starts_with(&[27]) {
                            return None;
                        }
                        if done {
                            if GENERATION.load(Ordering::Relaxed) != epoch {
                                continue 'resume;
                            }
                            writeln!(io).ok()?;
                            restore.finish().ok()?;
                            if GENERATION.load(Ordering::Relaxed) != epoch {
                                continue 'resume;
                            }
                            let value = std::str::from_utf8(&input).ok()?;
                            return match value {
                                "" => choices.get(selected).copied(),
                                "y" => Some("yes"),
                                _ => choices.iter().copied().find(|v| *v == value),
                            };
                        }
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => return None,
            }
        }
    }
}
