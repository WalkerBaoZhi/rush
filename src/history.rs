use crate::paths::location;
use nix::libc::{O_NOFOLLOW, O_NONBLOCK};
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::{fs, io};

const LIMIT: usize = 500;
const MAX_LINE: usize = 4096;

#[derive(Default, PartialEq)]
enum Mode {
    Off,
    #[default]
    Memory,
    File,
}

pub struct Settings {
    mode: Mode,
    pub highlight: bool,
    pub completion: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            mode: Mode::Memory,
            highlight: true,
            completion: true,
        }
    }
}

fn read(path: &Path, max: u64, private: bool) -> io::Result<String> {
    let parent = match crate::paths::walk(path, false) {
        Ok(dir) => dir,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(String::new()),
        Err(e) => return Err(e),
    };
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::other("文件名无效"))?;
    read_pinned(
        &PathBuf::from(format!("/proc/self/fd/{}", parent.as_raw_fd())).join(name),
        max,
        private,
    )
}

fn read_pinned(path: &Path, max: u64, private: bool) -> io::Result<String> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(O_NOFOLLOW | O_NONBLOCK)
        .open(path)
    {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(String::new()),
        r => r?,
    };
    let meta = file.metadata()?;
    if !meta.is_file()
        || meta.uid() != nix::unistd::geteuid().as_raw()
        || meta.mode() & 0o022 != 0
        || (private && (meta.mode() & 0o7777 != 0o600 || meta.nlink() != 1))
    {
        return Err(io::Error::other("需要普通文件，历史文件权限须为 0600"));
    }
    let mut text = String::new();
    file.take(max + 1).read_to_string(&mut text)?;
    if text.len() as u64 > max {
        return Err(io::Error::other("文件过大"));
    }
    Ok(text)
}

impl Settings {
    pub fn load() -> Self {
        let Some(path) = location("XDG_CONFIG_HOME", ".config", "config") else {
            return Self::default();
        };
        match read(&path, 65536, false).and_then(|text| Self::parse(&text)) {
            Ok(settings) => settings,
            Err(e) => {
                eprintln!("rush: {path:?}: {e}，使用默认设置");
                Self::default()
            }
        }
    }

    fn parse(text: &str) -> io::Result<Self> {
        let mut settings = Self::default();
        for (n, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let pair = line.split_once('=').map(|(k, v)| (k.trim(), v.trim()));
            match pair {
                Some(("history", "off")) => settings.mode = Mode::Off,
                Some(("history", "memory")) => settings.mode = Mode::Memory,
                Some(("history", "file")) => settings.mode = Mode::File,
                Some(("highlight", value @ ("true" | "false"))) => {
                    settings.highlight = value == "true"
                }
                Some(("completion", value @ ("true" | "false"))) => {
                    settings.completion = value == "true"
                }
                _ => return Err(io::Error::other(format!("第 {} 行配置无效", n + 1))),
            }
        }
        Ok(settings)
    }
}

#[derive(Default)]
pub struct History {
    pub lines: Vec<String>,
    path: Option<PathBuf>,
    disabled: bool,
}

pub(crate) fn keep(line: &str) -> bool {
    if line.is_empty()
        || line.starts_with('@')
        || line.contains('=')
        || line.contains("alias")
        || line.len() > MAX_LINE
        || line.starts_with(char::is_whitespace)
        || line.chars().any(|c| c.is_control() && c != '\n')
        || matches!(line, "exit" | "jobs")
        || line.starts_with("exit ")
    {
        return false;
    }
    let lower = line.to_ascii_lowercase();
    ![
        "password",
        "passwd",
        "token",
        "secret",
        "api_key",
        "api-key",
        "apikey",
        "authorization",
        "bearer ",
        "private_key",
        " --key",
        " -p ",
    ]
    .iter()
    .any(|s| lower.contains(s))
}

fn load_lines(path: &Path) -> io::Result<Vec<String>> {
    let text = read(path, ((MAX_LINE + 1) * LIMIT) as u64, true)?;
    Ok(decode(&text))
}

fn decode(text: &str) -> Vec<String> {
    let mut lines: Vec<_> = text
        .lines()
        .rev()
        // 旧格式不接受控制字符，使用 RS 在单条记录中编码引用内的换行。
        .map(|s| s.replace('\x1e', "\n"))
        .filter(|s| keep(s))
        .take(LIMIT)
        .collect();
    lines.reverse();
    lines
}

fn push(lines: &mut Vec<String>, line: &str) {
    if lines.last().is_none_or(|s| s != line) {
        if lines.len() >= LIMIT {
            lines.remove(0);
        }
        lines.push(line.to_owned());
    }
}

impl History {
    pub fn new(settings: &Settings) -> Self {
        let mut history = Self {
            disabled: settings.mode == Mode::Off,
            ..Self::default()
        };
        if settings.mode == Mode::File {
            if let Some(path) = location("XDG_STATE_HOME", ".local/state", "history") {
                match load_lines(&path) {
                    Ok(lines) => {
                        history.lines = lines;
                        history.path = Some(path);
                    }
                    Err(e) => eprintln!("rush: {path:?}: {e}，历史仅保留在内存"),
                }
            } else {
                eprintln!("rush: 未找到历史目录，历史仅保留在内存");
            }
        }
        history
    }

    pub fn detach(&mut self) {
        self.path = None;
    }

    pub fn record(&mut self, line: &str) {
        if self.disabled || !keep(line) {
            return;
        }
        push(&mut self.lines, line);
        if let Some(path) = &self.path
            && let Err(e) = save(path, line)
        {
            eprintln!("rush: 保存 {path:?}: {e}，历史仅保留在内存");
            self.path = None;
        }
    }
}

// 在同一目录加锁后重读，避免两个会话分别用旧副本覆盖对方的记录。
fn save(path: &Path, line: &str) -> io::Result<()> {
    use nix::fcntl::{Flock, FlockArg};
    let pinned = crate::paths::walk(path, true)?;
    let dir = PathBuf::from(format!("/proc/self/fd/{}", pinned.as_raw_fd()));
    let path = dir.join("history");
    let _lock = Flock::lock(File::open(&dir)?, FlockArg::LockExclusiveNonblock)
        .map_err(|(_, e)| io::Error::from(e))?;
    let mut lines = decode(&read_pinned(&path, ((MAX_LINE + 1) * LIMIT) as u64, true)?);
    push(&mut lines, line);
    let temp = dir.join(format!(".history-{}", std::process::id()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)?;
    let result = (|| {
        for entry in lines {
            writeln!(file, "{}", entry.replace('\n', "\x1e"))?;
        }
        fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}
