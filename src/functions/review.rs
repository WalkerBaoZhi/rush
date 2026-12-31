use super::*;
use crate::{editor::Editing, terminal};
use nix::{
    poll::{PollFd, PollFlags, poll},
    unistd::{getpgrp, tcgetpgrp},
};
use std::os::fd::AsFd;

enum Stop {
    Status(u8),
    Error(io::Error),
}
impl From<io::Error> for Stop {
    fn from(e: io::Error) -> Self {
        Self::Error(e)
    }
}
fn foreground(tty: &File) -> Result<(), Stop> {
    if terminal::interrupted() {
        return Err(Stop::Status(130));
    }
    if tcgetpgrp(tty) != Ok(getpgrp()) || tcgetpgrp(io::stdin()) != Ok(getpgrp()) {
        return Err(io::Error::other("需要前台控制终端").into());
    }
    Ok(())
}
fn ask(tty: &mut File, title: &str) -> Result<String, Stop> {
    foreground(tty)?;
    let mut edit = Editing::question()?;
    write!(tty, "{title} > ")?;
    let mut line = Vec::new();
    loop {
        foreground(tty)?;
        match poll(&mut [PollFd::new(tty.as_fd(), PollFlags::POLLIN)], 80u16) {
            Ok(0) | Err(nix::errno::Errno::EINTR) => continue,
            Err(e) => return Err(io::Error::from(e).into()),
            _ => {}
        }
        let mut byte = [0];
        match tty.read(&mut byte) {
            Ok(0) => return Err(Stop::Status(0)),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            result => {
                result?;
            }
        }
        match byte[0] {
            3 => return Err(Stop::Status(130)),
            4 | 27 => return Err(Stop::Status(0)),
            10 | 13 => break,
            8 | 127 => {
                if let Some(c) = std::str::from_utf8(&line)
                    .ok()
                    .and_then(|s| s.chars().next_back())
                {
                    line.truncate(line.len() - c.len_utf8());
                    for _ in 0..unicode_width::UnicodeWidthChar::width(c).unwrap_or(1) {
                        tty.write_all(b"\x08 \x08")?
                    }
                }
            }
            b if (b < 32 && b != 9) || line.len() >= 4096 => return Err(Stop::Status(2)),
            b => {
                line.push(b);
                tty.write_all(&byte)?
            }
        }
    }
    edit.finish()?;
    writeln!(tty)?;
    String::from_utf8(line).map_err(|_| Stop::Status(2))
}
fn show(out: &mut impl Write, name: &str, item: &Definition) -> io::Result<()> {
    writeln!(
        out,
        "函数 {name}\nparams = {:?}\ndescription = {:?}\nbody = {:?}",
        item.params, item.description, item.body
    )
}
pub fn manage(line: &[u8], last: Option<&str>) -> u8 {
    let Ok(line) = std::str::from_utf8(line) else {
        return 2;
    };
    let args: Vec<_> = line.split_ascii_whitespace().skip(1).collect();
    match run(&args, last) {
        Ok(code) => code,
        Err(Stop::Status(code)) => {
            eprintln!();
            code
        }
        Err(Stop::Error(e)) => {
            eprintln!("rush: @@fn: {e}");
            1
        }
    }
}
fn run(args: &[&str], last: Option<&str>) -> Result<u8, Stop> {
    let name = match args {
        [] | ["list"] => {
            let snapshot = Snapshot::load()?;
            if snapshot.items.is_empty() {
                writeln!(io::stdout(), "暂无本地函数")?
            }
            for (name, f) in snapshot.items {
                let desc = if context::sensitive(&f.description) {
                    "<已隐藏>"
                } else {
                    &f.description
                };
                writeln!(io::stdout(), "{name}({}) {desc:?}", f.params.join(", "))?;
            }
            return Ok(0);
        }
        ["save" | "show" | "remove", name] | ["save", name, "--from-last"] if valid(name) => *name,
        _ => {
            eprintln!("rush: @@fn list | show NAME | save NAME [--from-last] | remove NAME");
            return Ok(2);
        }
    };
    let mut snapshot = Snapshot::load()?;
    let old = snapshot.items.get(name);
    let missing = || io::Error::other("本地函数不存在");
    if args.first() == Some(&"show") {
        show(&mut io::stdout(), name, old.ok_or_else(missing)?)?;
        return Ok(0);
    }
    let mut tty = File::options()
        .read(true)
        .write(true)
        .open("/dev/tty")
        .map_err(|_| io::Error::other("需要前台控制终端"))?;
    foreground(&tty)?;
    let (action, item) = if args.first() == Some(&"remove") {
        ("删除", snapshot.items.remove(name).ok_or_else(missing)?)
    } else {
        let preset = if args.len() == 3 {
            Some(last.ok_or_else(|| io::Error::other("无可用的最近命令"))?)
        } else {
            None
        };
        let params = ask(&mut tty, "参数名（空格分隔，可留空）")?
            .split_ascii_whitespace()
            .map(String::from)
            .collect();
        let description = ask(&mut tty, "简短说明（可留空）")?;
        let body = match preset {
            Some(s) => s.into(),
            None => ask(&mut tty, "命令正文")?,
        };
        let item = Definition {
            params,
            description,
            body,
        };
        if !item.valid() {
            eprintln!("rush: 参数、说明或命令正文无效，禁止敏感内容");
            return Ok(2);
        }
        let action = if old.is_some() { "覆盖" } else { "新建" };
        snapshot.items.insert(name.into(), item.clone());
        (action, item)
    };
    encode(&snapshot.items)?;
    writeln!(tty, "{action} {:?}", snapshot.path)?;
    show(&mut tty, name, &item)?;
    let answer = match ask(&mut tty, "输入 yes 确认") {
        Err(Stop::Status(2)) => return Ok(0),
        other => other?,
    };
    if answer == "yes" {
        foreground(&tty)?;
        snapshot.save()?;
        writeln!(tty, "已{action} {name}")?;
    }
    Ok(0)
}
