use crate::terminal;
use nix::poll::{PollFd, PollFlags, poll};
use nix::sys::signal::{Signal::SIGINT, sigaction};
use nix::unistd::{AccessFlags, access, getpgrp, tcgetpgrp};
use std::{
    env,
    ffi::OsStr,
    fs,
    io::{self, IsTerminal, Read, Write},
    os::{fd::AsFd, unix::fs::OpenOptionsExt},
};

#[derive(Debug, PartialEq)]
pub enum Route<'a> {
    Program,
    Agent(&'a str),
    Stop(u8),
}
use Route::*;

fn local(name: &str, path: &OsStr, executable: bool) -> bool {
    if name.contains('/') {
        return if executable {
            fs::metadata(name).is_ok_and(|m| m.is_file() && access(name, AccessFlags::X_OK).is_ok())
        } else {
            fs::symlink_metadata(name).is_ok()
        };
    }
    const SHELL_NAMES: &str = "cd pwd exit jobs fg bg export unset true false : alias unalias if then elif else fi for while until do done in case esac ! { }";
    if SHELL_NAMES.split_whitespace().any(|s| s == name) {
        return true;
    }
    !path.is_empty()
        && env::split_paths(path).any(|dir| {
            let file = dir.join(name);
            match fs::metadata(&file) {
                Ok(m) => {
                    !m.is_dir()
                        && (!executable
                            || (m.is_file() && access(&file, AccessFlags::X_OK).is_ok()))
                }
                Err(_) => !executable && fs::symlink_metadata(file).is_ok(),
            }
        })
}

// None 只表示歧义。保留原文供已确认的 Agent 使用。
fn classify<'a>(arg: &'a OsStr, path: &OsStr) -> Option<Route<'a>> {
    let Some(s) = arg.to_str() else {
        return Some(Program);
    };
    let t = s.trim();
    if t.is_empty() || s.contains('\0') || local(s, path, false) {
        return Some(Program);
    }
    let space = s.contains(char::is_whitespace);
    if !space && (s.contains('/') || s.starts_with('~') || s.is_ascii()) {
        return Some(Program);
    }
    if s.is_ascii() {
        let mut words = s.split_whitespace();
        let first = words.next()?;
        let count = 1 + words.clone().count();
        if s.contains(['|', '&', ';', '<', '>'])
            || s.split_whitespace().any(|w| w.starts_with('-'))
            || count == 2
            || local(first, path, true)
        {
            return Some(Program);
        }
        if count >= 3
            && (t.ends_with('?')
                || "please help explain how what why can could would summarize analyze describe"
                    .split_whitespace()
                    .any(|w| w.eq_ignore_ascii_case(first)))
        {
            return Some(Agent(s));
        }
    } else if !["/", "./", "../", "~"].iter().any(|p| t.starts_with(p))
        && s.chars().any(|c| matches!(c,'㐀'..='䶿'|'一'..='鿿'))
        && (space
            || t.chars().count() >= 3
            || s.contains(['，', '。', '！', '？', '；', '：', '、']))
    {
        return Some(Agent(s));
    }
    None
}

pub fn resolve(arg: &OsStr) -> io::Result<Route<'_>> {
    let path = env::var_os("PATH").unwrap_or_else(|| "/bin:/usr/bin".into());
    if let Some(route) = classify(arg, &path) {
        return Ok(route);
    }
    let Some(task) = arg.to_str() else {
        return Ok(Program);
    };
    let Some(mut file) = foreground_tty() else {
        eprintln!("rush: 输入有歧义，请使用 rush -a '...' 或 rush -- '...'");
        return Ok(Stop(2));
    };
    let previous = terminal::catch_interrupt()?;
    let result = choose(&mut file, task);
    // SAFETY: 单线程 CLI 在启动程序或 Agent 之前原样恢复旧处理器。
    unsafe { sigaction(SIGINT, &previous) }?;
    if terminal::interrupted() {
        return Ok(Stop(130));
    }
    result
}

fn foreground_tty() -> Option<fs::File> {
    if !io::stdin().is_terminal() || !io::stderr().is_terminal() {
        return None;
    }
    let tty = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(nix::libc::O_NONBLOCK)
        .open("/dev/tty")
        .ok()?;
    (tcgetpgrp(&tty) == Ok(getpgrp())).then_some(tty)
}

fn choose<'a>(tty: &mut fs::File, task: &'a str) -> io::Result<Route<'a>> {
    // 只展示每个词的开头，限制总长度。Debug 转义控制字符。
    let mut preview = String::new();
    let mut hidden = false;
    for (i, c) in task.chars().enumerate() {
        if i == 32 {
            preview.push('…');
            break;
        }
        if c.is_control() || c.is_whitespace() {
            preview.push(c);
            hidden = false;
        } else if !hidden {
            preview.push(c);
            hidden = true;
        } else if !preview.ends_with('…') {
            preview.push('…');
        }
    }
    write!(
        tty,
        "输入有歧义 {preview:?}，发送给 Agent [a/agent]，执行程序 [p/program]，回车取消 > "
    )?;
    let mut line = [0; 4096];
    loop {
        if terminal::interrupted() {
            return Ok(Stop(130));
        }
        if tcgetpgrp(&*tty) != Ok(getpgrp()) {
            return Ok(Stop(1));
        }
        let mut fds = [PollFd::new(tty.as_fd(), PollFlags::POLLIN)];
        match poll(&mut fds, 100u16) {
            Ok(0) | Err(nix::errno::Errno::EINTR) => continue,
            Err(e) => return Err(e.into()),
            Ok(_) => {}
        }
        match tty.read(&mut line) {
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                continue;
            }
            Err(e) => return Err(e),
            Ok(n) => {
                let answer = std::str::from_utf8(&line[..n]).unwrap_or_default();
                if !answer.ends_with('\n') {
                    return Ok(Stop(1));
                }
                return Ok(match answer.trim().to_ascii_lowercase().as_str() {
                    "a" | "agent" => Agent(task),
                    "p" | "program" => Program,
                    _ => Stop(1),
                });
            }
        }
    }
}

#[test]
fn local_rules() {
    let path = OsStr::new("/bin");
    for s in [
        "",
        " ",
        "a\0中文",
        "./missing",
        "~/中文",
        "foo/bar",
        "gti",
        "gti status",
        "ls -la",
        "echo a | wc -l",
        "echo hello world",
        "if x y?",
        "阅读/test.in",
    ] {
        assert_eq!(classify(s.as_ref(), path), Some(Program), "{s}");
    }
    for s in [
        "帮我添加清华的软件源",
        "修一下",
        "阅读 ./test.in",
        "㐀！",
        "PLease check disk",
        "is this ok?",
    ] {
        assert_eq!(classify(s.as_ref(), path), Some(Agent(s)), "{s}");
    }
    for s in [
        "中文",
        "测试",
        "disk usage summary",
        "école",
        "./missing 中文",
    ] {
        assert_eq!(classify(s.as_ref(), path), None, "{s}");
    }
    use std::os::unix::ffi::OsStrExt;
    assert_eq!(classify(OsStr::from_bytes(b"\xff"), path), Some(Program));
}

#[test]
fn local_file_precedes_language() {
    let dir = env::temp_dir().join(format!("rush-router-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let name = "帮我 检查";
    let file = dir.join(name);
    fs::write(&file, []).unwrap();
    assert_eq!(classify(name.as_ref(), dir.as_os_str()), Some(Program));
    assert_eq!(classify(file.as_os_str(), OsStr::new("")), Some(Program));
    fs::remove_file(file).unwrap();
    fs::remove_dir(&dir).unwrap();
    assert_eq!(classify(name.as_ref(), dir.as_os_str()), Some(Agent(name)));
}
