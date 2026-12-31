use crate::{
    agent::Mode,
    history::{History, Settings},
    shell::Session,
    terminal,
};
use nix::poll::{PollFd, PollFlags, poll};
use nix::sys::termios::{self, LocalFlags, SetArg, SpecialCharacterIndices as C, Termios};
use std::io::{Read, Write};
use std::os::fd::AsFd;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::{env, fs, io};
use unicode_width::UnicodeWidthChar;

mod completion;
pub(crate) mod hidden;
pub(crate) mod menu;

pub(crate) struct Editing {
    saved: Option<Termios>,
    action: SetArg,
}

impl Editing {
    pub(crate) fn begin() -> io::Result<Self> {
        let saved = termios::tcgetattr(io::stdin())?;
        let mut mode = saved.clone();
        // 保留 ISIG，让控制终端继续发送 Ctrl+C。执行前恢复原属性。
        mode.local_flags
            .remove(LocalFlags::ECHO | LocalFlags::ICANON);
        mode.control_chars[C::VMIN as usize] = 1;
        mode.control_chars[C::VTIME as usize] = 0;
        Self::apply(saved, &mode, SetArg::TCSANOW)
    }

    pub(crate) fn question() -> io::Result<Self> {
        let mut editing = Self::begin()?;
        editing.action = SetArg::TCSAFLUSH;
        termios::tcflush(io::stdin(), termios::FlushArg::TCIFLUSH)?;
        Ok(editing)
    }

    fn apply(saved: Termios, mode: &Termios, action: SetArg) -> io::Result<Self> {
        let guard = Self {
            saved: Some(saved),
            action,
        };
        termios::tcsetattr(io::stdin(), action, mode)?;
        Ok(guard)
    }

    pub(crate) fn finish(&mut self) -> io::Result<()> {
        if let Some(saved) = &self.saved {
            loop {
                match termios::tcsetattr(io::stdin(), self.action, saved) {
                    Err(nix::errno::Errno::EINTR) => continue,
                    result => {
                        result?;
                        break;
                    }
                }
            }
            self.saved = None;
        }
        Ok(())
    }
}
impl Drop for Editing {
    fn drop(&mut self) {
        if let Err(e) = self.finish() {
            eprintln!("rush: 退出编辑模式: {e}");
        }
    }
}

pub struct Editor {
    settings: Settings,
    pub theme_color: bool,
    pub history: History,
}

pub enum Input {
    Line(Vec<u8>),
    Agent(Vec<u8>, Mode),
    Config(Vec<u8>),
    Cancel,
    Dismiss,
    CtrlD,
    Eof,
}

#[derive(Clone, Copy, PartialEq)]
enum Prefix {
    Shell,
    Config,
    Agent(Mode),
}

impl Prefix {
    fn classify(line: &[u8], previous: Self) -> Self {
        match line {
            [b'@', b'@', ..] => Self::Config,
            [b'@', ..] => match previous {
                Self::Agent(_) => previous,
                _ => Self::Agent(Mode::Auto),
            },
            _ => Self::Shell,
        }
    }

    fn submit(self, line: Vec<u8>) -> Input {
        match self {
            Self::Agent(mode) => Input::Agent(line[1..].to_vec(), mode),
            Self::Config => Input::Config(line),
            Self::Shell => Input::Line(line),
        }
    }
}

pub fn primary_input(line: Vec<u8>) -> Input {
    Prefix::classify(&line, Prefix::Shell).submit(line)
}

// 在输入行下方保留一行，光标回到输入行。先换行以便在屏幕底部滚动。
fn indicator(out: &mut impl Write, mode: Prefix, model: &str, color: bool) -> io::Result<()> {
    let (text, style) = match mode {
        Prefix::Config => ("CONFIG MODE", 35),
        Prefix::Shell => ("SHELL MODE", 90),
        Prefix::Agent(Mode::Auto) => ("AUTO MODE", 34),
        Prefix::Agent(Mode::Ask) => ("ASK MODE", 33),
        Prefix::Agent(Mode::Full) => ("FULL MODE", 31),
    };
    write!(out, "\r\n\x1b[2K")?;
    if color {
        write!(out, "\x1b[{style}m")?;
    }
    let suffix = if !model.is_empty() && matches!(mode, Prefix::Agent(_)) {
        " - "
    } else {
        ""
    };
    let mut remaining = columns().saturating_sub(1);
    for c in text.chars().chain(suffix.chars()).chain(model.chars()) {
        let Some(rest) = remaining.checked_sub(c.width().unwrap_or(1)) else {
            break;
        };
        write!(out, "{c}")?;
        remaining = rest;
    }
    if color {
        write!(out, "\x1b[0m")?;
    }
    write!(out, "\x1b[1A\r")
}

impl Editor {
    pub fn new() -> Self {
        let mut settings = Settings::load();
        settings.highlight &= crate::paths::var_os("NO_COLOR").is_none();
        let history = History::new(&settings);
        Self {
            settings,
            history,
            theme_color: true,
        }
    }

    pub fn read(
        &self,
        reader: &mut impl Read,
        session: &mut Session,
        prompt: &str,
    ) -> io::Result<Input> {
        let shell_color = self.settings.highlight && self.theme_color;
        let mut color = shell_color;
        let mut editing = Editing::begin()?;
        let mut out = io::stderr().lock();
        let primary = prompt == "rush> ";
        let mut mode = Prefix::Shell;
        let mut model = String::new();
        let mut previewed = false;
        if primary {
            indicator(&mut out, mode, &model, color)?;
        }
        write!(out, "{prompt}")?;
        let lines = &self.history.lines;
        let mut index = lines.len();
        let mut draft = Vec::new();
        let mut line = Vec::new();
        let mut pos = 0;
        let mut escape = Vec::new();
        let stdin = io::stdin();
        loop {
            if terminal::closing() {
                return Ok(Input::Eof);
            }
            session.jobs.refresh();
            if terminal::interrupted() {
                writeln!(out, "^C")?;
                if primary {
                    write!(out, "\x1b[2K")?;
                }
                return Ok(Input::Cancel);
            }
            let mut fds = [PollFd::new(stdin.as_fd(), PollFlags::POLLIN)];
            match poll(&mut fds, 100u16) {
                Ok(0) => {
                    escape.clear();
                    continue;
                }
                Err(nix::errno::Errno::EINTR) => continue,
                Err(e) => return Err(e.into()),
                _ => {}
            }
            let mut key = [0u8];
            if reader.read(&mut key)? == 0 {
                return Ok(Input::Eof);
            }
            let byte = key[0];
            if !escape.is_empty() {
                escape.push(byte);
                if matches!(escape.as_slice(), b"\x1b[" | b"\x1bO")
                    || (byte.is_ascii_digit() || byte == b';') && escape.len() < 12
                {
                    continue;
                }
            }
            let backtab = escape == b"\x1b[Z";
            let code = match escape.as_slice() {
                b"\x1b[A" => 16,
                b"\x1b[B" => 14,
                b"\x1b[D" => 2,
                b"\x1b[C" => 6,
                b"\x1b[H" | b"\x1bOH" => 1,
                b"\x1b[F" | b"\x1bOF" => 5,
                b"\x1b[3~" => 4,
                [] => byte,
                _ => 0,
            };
            escape.clear();
            let previous = mode;
            match code {
                _ if backtab && matches!(mode, Prefix::Agent(_)) => {
                    mode = match mode {
                        Prefix::Agent(Mode::Auto) => Prefix::Agent(Mode::Ask),
                        Prefix::Agent(Mode::Ask) => Prefix::Agent(Mode::Full),
                        _ => Prefix::Agent(Mode::Auto),
                    }
                }
                27 => {
                    escape.push(code);
                    continue;
                }
                10 | 13 => {
                    if primary {
                        write!(out, "\x1b[1B\r\x1b[2K\x1b[1A")?;
                    }
                    writeln!(out)?;
                    if primary && line == b"@@" {
                        let ui = crate::agent::settings::Ui::load();
                        let choice = menu::management(
                            reader,
                            &mut out,
                            self.settings.highlight && ui.color,
                            ui.en,
                            &mut session.jobs,
                        );
                        editing.finish()?;
                        return choice;
                    }
                    return Ok(mode.submit(line));
                }
                4 if line.is_empty() => {
                    if primary {
                        write!(out, "\x1b[1B\r\x1b[2K\x1b[1A")?;
                    }
                    writeln!(out)?;
                    return Ok(Input::CtrlD);
                }
                1 => pos = 0,
                5 => pos = line.len(),
                2 => pos = left(&line, pos),
                6 => pos = right(&line, pos),
                8 | 127 => {
                    let start = left(&line, pos);
                    line.drain(start..pos);
                    pos = start;
                }
                4 => {
                    line.drain(pos..right(&line, pos));
                }
                21 => {
                    line.drain(..pos);
                    pos = 0;
                }
                11 => line.truncate(pos),
                16 | 14 if mode == Prefix::Shell => {
                    if index == lines.len() {
                        draft.clone_from(&line);
                    }
                    index = if code == 16 {
                        index.saturating_sub(1)
                    } else {
                        (index + 1).min(lines.len())
                    };
                    line = lines
                        .get(index)
                        .map_or_else(|| draft.clone(), |s| s.as_bytes().to_vec());
                    pos = line.len();
                }
                9 if !matches!(mode, Prefix::Agent(_))
                    && self.settings.completion
                    && pos == line.len() =>
                {
                    if let Ok(text) = std::str::from_utf8(&line) {
                        let matches = if primary && mode == Prefix::Config {
                            if !text.starts_with("@@f") && text.contains(' ') {
                                session.observe_config();
                            }
                            completion::candidates(text, session)
                        } else {
                            candidates(text, session)
                        };
                        if let [suffix] = matches.as_slice() {
                            line.extend_from_slice(suffix.as_bytes());
                            pos = line.len();
                        } else if !matches.is_empty() {
                            writeln!(out, "\n\x1b[2K{}", matches.join("  "))?;
                            if primary {
                                indicator(&mut out, mode, &model, color)?;
                            }
                        }
                    }
                }
                32..=255 => {
                    line.insert(pos, code);
                    pos += 1;
                }
                _ => continue,
            }
            if primary {
                mode = Prefix::classify(&line, mode);
                if matches!(mode, Prefix::Agent(_))
                    && session.selection.as_ref().is_some_and(|v| v.ask)
                {
                    mode = Prefix::Agent(Mode::Ask);
                }
                // 单个 @ 仍可能变成离线 @@ 命令，不能预读 Agent 配置。
                let preview_needed = matches!(mode, Prefix::Agent(_))
                    && !previewed
                    && (line.len() > 1 || previous == Prefix::Config || backtab);
                if previous != mode || preview_needed {
                    if !matches!(mode, Prefix::Agent(_)) {
                        model.clear();
                        session.preview = None;
                        previewed = false;
                        color = mode == Prefix::Shell && shell_color;
                    } else if preview_needed {
                        previewed = true;
                        session.observe_config();
                        let ui = crate::agent::settings::Ui::load();
                        color = self.settings.highlight && ui.color;
                        let preview = session.preview_model();
                        model = if !ui.model {
                            String::new()
                        } else {
                            preview.map_or_else(
                                || "Not configured".into(),
                                |cfg| {
                                    if ui.provider {
                                        format!(
                                            "{} / {}",
                                            cfg.model,
                                            cfg.instance.unwrap_or_default()
                                        )
                                    } else {
                                        cfg.model
                                    }
                                },
                            )
                        };
                    }
                    if matches!(mode, Prefix::Agent(_)) && !previewed {
                        color = false;
                    }
                    if backtab && !preview_needed && previewed {
                        session.observe_config();
                    }
                    indicator(&mut out, mode, &model, color)?;
                }
            }
            // 显示替换字符时仍按原始字节提交，避免无效 UTF-8 隐藏后续输入。
            let text = String::from_utf8_lossy(&line);
            let display_pos = if matches!(text, std::borrow::Cow::Borrowed(_)) {
                pos
            } else {
                String::from_utf8_lossy(&line[..pos]).len()
            };
            redraw(
                &mut out,
                &text,
                display_pos,
                color && mode == Prefix::Shell,
                prompt,
            )?;
        }
    }
}

fn left(line: &[u8], pos: usize) -> usize {
    let mut start = pos.saturating_sub(1);
    while start > 0 && matches!(line.get(start), Some(128..=191)) {
        start -= 1;
    }
    start
}
fn right(line: &[u8], pos: usize) -> usize {
    let mut end = (pos + 1).min(line.len());
    while matches!(line.get(end), Some(128..=191)) {
        end += 1;
    }
    end
}

fn columns() -> usize {
    dimensions().0
}

pub(crate) fn dimensions() -> (usize, usize) {
    let mut size = nix::libc::winsize {
        ws_row: 0,
        ws_col: 0,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: TIOCGWINSZ 只写入有效的 winsize，fd 2 是当前终端输出。
    if unsafe { nix::libc::ioctl(2, nix::libc::TIOCGWINSZ, &mut size) } == 0 {
        (
            if size.ws_col == 0 {
                80
            } else {
                size.ws_col.into()
            },
            if size.ws_row == 0 {
                24
            } else {
                size.ws_row.into()
            },
        )
    } else {
        (80, 24)
    }
}

fn redraw(
    out: &mut impl Write,
    text: &str,
    pos: usize,
    color: bool,
    prompt: &str,
) -> io::Result<()> {
    let width = columns().saturating_sub(8);
    let mut start = pos;
    let mut cursor = 0;
    for (i, c) in text.get(..pos).unwrap_or_default().char_indices().rev() {
        let w = c.width().unwrap_or(1);
        if cursor + w > width {
            break;
        }
        start = i;
        cursor += w;
    }
    let mut render = format!("\r\x1b[2K{prompt}");
    let mut quote = None;
    let mut escaped = false;
    let mut command = true;
    let mut in_word = false;
    let mut used = 0;
    let mut style = 0;
    for (i, c) in text.char_indices() {
        let next = if escaped {
            escaped = false;
            command = false;
            32
        } else if c == '\\' && quote != Some('\'') {
            escaped = true;
            32
        } else if quote.is_some() {
            if quote == Some(c) {
                quote = None;
            }
            32
        } else if matches!(c, '\'' | '"') {
            quote = Some(c);
            32
        } else if "|&<>".contains(c) {
            command = matches!(c, '|' | '&');
            35
        } else if c == '$' {
            33
        } else if c == ' ' {
            if in_word {
                command = false
            }
            0
        } else if command {
            36
        } else {
            0
        };
        in_word = quote.is_some() || !" |&<>".contains(c);
        if i < start {
            continue;
        }
        used += c.width().unwrap_or(1);
        if used > width {
            break;
        }
        if color && style != next {
            render.push_str(&format!("\x1b[{next}m"));
        }
        style = next;
        render.push(if c == '\n' {
            '↵'
        } else if c.is_control() {
            '�'
        } else {
            c
        });
    }
    if color && style != 0 {
        render.push_str("\x1b[0m");
    }
    render.push_str(&format!("\r\x1b[{}C", prompt.len() + cursor));
    out.write_all(render.as_bytes())
}

#[test]
fn empty_redraw_writes_prompt_and_cursor_together() {
    #[derive(Default)]
    struct Writes(Vec<Vec<u8>>);

    impl Write for Writes {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.push(buf.to_vec());
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let mut out = Writes::default();
    redraw(&mut out, "", 0, false, "rush> ").unwrap();
    assert!(!out.0.iter().any(|part| part.ends_with(b"rush> ")));
    assert_eq!(out.0, [b"\r\x1b[2Krush> \r\x1b[6C"]);
}

fn candidates(text: &str, session: &Session) -> Vec<String> {
    let token = text
        .rsplit([' ', ';', '|', '&', '<', '>'])
        .next()
        .unwrap_or_default();
    if token.is_empty() || token.contains(['\\', '\'', '"', '$']) {
        return Vec::new();
    }
    let prefix = text.strip_suffix(token).unwrap_or_default().trim_end();
    let command = (prefix.is_empty() || prefix.ends_with([';', '|', '&'])) && !token.contains('/');
    let mut options = std::collections::BTreeSet::new();
    let (dir, base) = token.rsplit_once('/').map_or((".", token), |(d, b)| {
        (if d.is_empty() { "/" } else { d }, b)
    });
    let dirs = if command {
        options.extend(
            crate::functions::names()
                .into_iter()
                .filter(|n| n.starts_with(base)),
        );
        for name in session
            .aliases
            .names()
            .filter(|n| n.starts_with(base) && !n.chars().any(char::is_control))
        {
            options.insert(name.to_owned());
        }
        for name in [
            "cd", "pwd", "exit", "jobs", "fg", "bg", "alias", "unalias", "export", "unset", "true",
            "false", ":",
        ] {
            if name.starts_with(base) {
                options.insert(name.to_string());
            }
        }
        env::split_paths(&session.environment.path())
            .map(|dir| {
                if dir.as_os_str().is_empty() {
                    ".".into()
                } else {
                    dir
                }
            })
            .collect::<Vec<_>>()
    } else {
        vec![Path::new(dir).to_owned()]
    };
    for path in dirs {
        let Ok(entries) = fs::read_dir(path) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(mut name) = entry.file_name().into_string() else {
                continue;
            };
            if !name.starts_with(base) || name.chars().any(char::is_control) {
                continue;
            }
            let Ok(meta) = entry.path().metadata() else {
                continue;
            };
            if command && (!meta.is_file() || meta.permissions().mode() & 0o111 == 0) {
                continue;
            }
            if meta.is_dir() {
                name.push('/');
            }
            options.insert(name);
        }
    }
    if options.len() != 1 {
        return options.into_iter().take(30).collect();
    }
    let mut suffix = String::new();
    if let Some(rest) = options.first().and_then(|s| s.strip_prefix(base)) {
        for c in rest.chars() {
            if !c.is_alphanumeric() && !"._-/".contains(c) {
                suffix.push('\\');
            }
            suffix.push(c);
        }
        if !rest.ends_with('/') {
            suffix.push(' ');
        }
    }
    vec![suffix]
}
