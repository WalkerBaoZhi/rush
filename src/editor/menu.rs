use super::{Input, dimensions};
use crate::{jobs::Jobs, terminal};
use nix::poll::{PollFd, PollFlags, poll};
use std::io::{self, Read, Write};
use std::os::fd::AsFd;
use unicode_width::UnicodeWidthChar;

const COMMANDS: &[(&str, &str, &str)] = &[
    ("@@help", "本地帮助", "Local help"),
    (
        "@@status",
        "查看本地配置摘要",
        "Local configuration summary",
    ),
    (
        "@@models",
        "联网选择，ID 持久切换，--session ID 临时切换，--reset 恢复默认",
        "Choose model online or switch by ID",
    ),
    (
        "@@providers",
        "浏览、切换或删除提供商",
        "Browse, switch or remove providers",
    ),
    ("@@onboard", "初始化或编辑提供商", "Configure providers"),
    (
        "@@connect",
        "添加连接或轮换认证（@@login）",
        "Connect or rotate credentials",
    ),
    (
        "@@disconnect",
        "本地解除认证（@@logout）",
        "Disconnect locally",
    ),
    (
        "@@doctor",
        "检查连接和模型列表，不推理",
        "Check connection and models",
    ),
    (
        "@@doctor --full",
        "确认费用后验证推理",
        "Confirm paid inference test",
    ),
    ("@@settings", "设置与本地化", "Settings and language"),
    (
        "@@permissions",
        "离线审核与撤销权限",
        "Review or revoke permissions",
    ),
    ("@@fn", "离线本地函数", "Offline local functions"),
    ("@@models --recent", "最近使用", "Recent models"),
    ("@@models --capabilities", "模型能力", "Model capabilities"),
    (
        "@@models --current",
        "本地查看当前模型",
        "Show current model",
    ),
    (
        "@@models --refresh",
        "联网刷新模型列表",
        "Refresh models online",
    ),
];
pub(super) fn management(
    reader: &mut impl Read,
    out: &mut impl Write,
    color: bool,
    english: bool,
    jobs: &mut Jobs,
) -> io::Result<Input> {
    let items: Vec<_> = COMMANDS
        .iter()
        .map(|&(cmd, zh, en)| (cmd, if english { en } else { zh }))
        .collect();
    Ok(
        match select(reader, out, "CONFIG MODE", &items, color, false, jobs)? {
            Choice::Item(i) => Input::Config(COMMANDS[i].0.as_bytes().to_vec()),
            Choice::Dismiss => Input::Dismiss,
            Choice::Interrupt => Input::Cancel,
        },
    )
}

pub(crate) fn model(
    current: &str,
    page: &crate::agent::models::Listing,
    recent: &[String],
    jobs: &mut Jobs,
) -> io::Result<Option<String>> {
    let ui = crate::agent::settings::Ui::load();
    let mut items = vec![(current, ui.tr("当前模型", "Current model"))];
    items.extend(page.ids.iter().filter(|m| *m != current).map(|m| {
        (
            m.as_str(),
            if recent.contains(m) {
                ui.tr("最近使用", "Recent")
            } else {
                ""
            },
        )
    }));
    let title = if page.partial {
        ui.tr(
            "列表不完整 · 选择持久模型",
            "Incomplete list · Select persistent model",
        )
    } else {
        ui.tr("选择持久模型", "Select persistent model")
    };
    let mut editing = super::Editing::begin()?;
    let choice = select(
        &mut std::fs::File::open("/dev/tty")?,
        &mut io::stderr().lock(),
        title,
        &items,
        false,
        false,
        jobs,
    )?;
    editing.finish()?;
    match choice {
        Choice::Item(i) if i != 0 => Ok(items.get(i).map(|(m, _)| m.to_string())),
        Choice::Interrupt => {
            jobs.interruption = Some(crate::shell::Outcome::Interrupted);
            Ok(None)
        }
        _ => Ok(None),
    }
}

pub(crate) enum Choice {
    Item(usize),
    Dismiss,
    Interrupt,
}

fn printable(c: char) -> bool {
    (c == ' ' || !c.is_whitespace())
        && c.width().unwrap_or_default() > 0
        && c.escape_debug().nth(1) != Some('u')
        && !matches!(
            c,
            '\u{115f}' | '\u{1160}' | '\u{2800}' | '\u{3164}' | '\u{ffa0}'
        )
}

pub(crate) fn clip(text: &str, mut width: usize) -> String {
    text.chars()
        .filter(|&c| printable(c))
        .take_while(|c| {
            if let Some(rest) = width.checked_sub(c.width().unwrap_or(1)) {
                width = rest;
                true
            } else {
                false
            }
        })
        .collect()
}

#[derive(Default)]
struct List {
    filter: String,
    matches: Vec<usize>,
    selected: usize,
    top: usize,
}

impl List {
    fn search(&mut self, items: &[(&str, &str)]) {
        let query = self.filter.to_lowercase();
        self.matches = items
            .iter()
            .enumerate()
            .filter_map(|(i, (name, description))| {
                (name.to_lowercase().contains(&query)
                    || description.to_lowercase().contains(&query))
                .then_some(i)
            })
            .collect();
        self.selected = 0;
        self.top = 0;
    }

    fn draw(
        &mut self,
        out: &mut impl Write,
        title: &str,
        items: &[(&str, &str)],
        color: bool,
        (cols, rows): (usize, usize),
    ) -> io::Result<usize> {
        let width = cols.saturating_sub(1);
        let page = rows.saturating_sub(3).max(1);
        self.top = self
            .top
            .min(self.selected)
            .min(self.matches.len().saturating_sub(page))
            .max((self.selected + 1).saturating_sub(page));
        let mut lines = Vec::new();
        if rows >= 3 {
            let heading = clip(title, width);
            lines.push(if color {
                format!("\x1b[35m{heading}\x1b[0m")
            } else {
                heading
            });
        }
        if rows >= 4 {
            lines.push(clip(&format!("/ {}", self.filter), width));
        }
        if self.matches.is_empty() {
            lines.push(clip(
                crate::agent::settings::Ui::load().tr("无匹配项", "No matches"),
                width,
            ));
        }
        for (offset, &i) in self.matches.iter().skip(self.top).take(page).enumerate() {
            let (name, description) = items[i];
            let mark = if self.top + offset == self.selected {
                '>'
            } else {
                ' '
            };
            lines.push(clip(&format!("{mark} {name}  {description}"), width));
        }
        if rows >= 2 {
            lines.push(clip(
                if width >= 46 {
                    "↑↓ Tab/Shift+Tab Home End PgUp/PgDn Enter Esc"
                } else {
                    "↑↓ Tab Enter Esc"
                },
                width,
            ));
        }
        write!(out, "{}", lines.join("\r\n"))?;
        out.flush()?;
        Ok(lines.len())
    }
}

fn clear(out: &mut impl Write, height: usize) -> io::Result<()> {
    for _ in 1..height {
        write!(out, "\r\x1b[2K\x1b[A")?;
    }
    write!(out, "\r\x1b[2K")?;
    out.flush()
}

// 调用者持有编辑模式。轮询窗口尺寸，避免安装进程级信号处理器。
pub(crate) fn select(
    reader: &mut impl Read,
    out: &mut impl Write,
    title: &str,
    items: &[(&str, &str)],
    color: bool,
    eof_cancels: bool,
    jobs: &mut Jobs,
) -> io::Result<Choice> {
    let mut list = List::default();
    list.search(items);
    let mut size = dimensions();
    let mut height = list.draw(out, title, items, color, size)?;
    let mut key = Vec::new();
    let stdin = io::stdin();
    let result = (|| loop {
        jobs.refresh();
        if terminal::interrupted() {
            break Ok(Choice::Interrupt);
        }
        let next = dimensions();
        if next != size {
            clear(out, height)?;
            size = next;
            height = list.draw(out, title, items, color, size)?;
        }
        match poll(&mut [PollFd::new(stdin.as_fd(), PollFlags::POLLIN)], 80u16) {
            Ok(0) if key == [27] => break Ok(Choice::Dismiss),
            Ok(0) => {
                if key.first() == Some(&27) {
                    key.clear()
                }
                continue;
            }
            Err(nix::errno::Errno::EINTR) => continue,
            Err(e) => break Err(e.into()),
            _ => {}
        }
        let mut byte = [0];
        match reader.read(&mut byte) {
            Ok(0) => break Ok(Choice::Dismiss),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => break Err(e),
            _ => {}
        }
        if byte[0].is_ascii() && key.first().is_some_and(|b: &u8| !b.is_ascii()) {
            key.clear();
        }
        key.push(byte[0]);
        let last = list.matches.len().saturating_sub(1);
        let page = size.1.saturating_sub(3).max(1);
        let pos = list.selected;
        match key.as_slice() {
            b"\x1b" | b"\x1b[" | b"\x1bO" => continue,
            [27, b'[', rest @ ..] if rest.len() < 12 && byte[0].is_ascii_digit() => continue,
            b"\x1b[A" | b"\x1bOA" => list.selected = pos.saturating_sub(1),
            b"\x1b[B" | b"\x1bOB" => list.selected = (pos + 1).min(last),
            b"\x1b[H" | b"\x1bOH" | b"\x1b[1~" => list.selected = 0,
            b"\x1b[F" | b"\x1bOF" | b"\x1b[4~" => list.selected = last,
            b"\x1b[5~" => list.selected = pos.saturating_sub(page),
            b"\x1b[6~" => list.selected = (pos + page).min(last),
            b"\t" => list.selected = if pos == last { 0 } else { pos + 1 },
            b"\x1b[Z" => list.selected = if pos == 0 { last } else { pos - 1 },
            [27, ..] => {}
            [3] => break Ok(Choice::Interrupt),
            [4] if list.filter.is_empty() || eof_cancels => break Ok(Choice::Dismiss),
            [10 | 13] => {
                if let Some(&i) = list.matches.get(pos) {
                    break Ok(Choice::Item(i));
                }
            }
            [8 | 127] => {
                list.filter.pop();
                list.search(items);
            }
            _ => match std::str::from_utf8(&key) {
                Ok(s) if list.filter.len() + s.len() <= 1024 && s.chars().all(printable) => {
                    list.filter.push_str(s);
                    list.search(items);
                }
                Err(e) if e.error_len().is_none() => continue,
                _ => {}
            },
        }
        key.clear();
        clear(out, height)?;
        height = list.draw(out, title, items, color, size)?;
    })();
    clear(out, height)?;
    result
}

#[test]
pub(crate) fn clipped_text() {
    assert_eq!(clip("中\x1b\u{202e}文a", 4), "中文");
    assert_eq!(clip("中文", 3), "中");
}
