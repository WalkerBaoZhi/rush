//! 仅由显式 -a 入口调用。模型事件不能回到 Shell 解析器。
mod chat;
mod config;
mod sse;

use std::io::{self, Write};
use std::time::Instant;

enum Event {
    Text(String),
    ToolCall,
    Done,
}

trait Provider {
    fn stream(
        &mut self,
        task: &str,
    ) -> io::Result<Box<dyn Iterator<Item = io::Result<Event>> + '_>>;
}

struct Control<'a> {
    cancelled: &'a dyn Fn() -> bool,
    now: &'a dyn Fn() -> Instant,
    deadline: Option<Instant>,
}

impl Control<'_> {
    fn stopped(&self) -> Option<End> {
        if (self.cancelled)() {
            Some(End::Cancelled)
        } else if self.deadline.is_some_and(|limit| (self.now)() >= limit) {
            Some(End::TimedOut)
        } else {
            None
        }
    }
}

#[derive(Debug, PartialEq)]
enum End {
    Complete,
    Failed,
    Incomplete,
    ToolRejected,
    Cancelled,
    TimedOut,
}

impl End {
    fn report(self, mut stderr: impl Write) -> io::Result<u8> {
        let (code, message) = match self {
            Self::Complete => return Ok(0),
            Self::Failed => (1, "模型请求失败"),
            Self::Incomplete => (1, "模型响应未完整结束"),
            Self::ToolRejected => (1, "当前版本仅支持文本，已拒绝工具调用"),
            Self::Cancelled => (130, "任务已取消"),
            Self::TimedOut => (124, "任务超时"),
        };
        writeln!(stderr, "rush: {message}")?;
        Ok(code)
    }
}

pub fn start(task: &str) -> io::Result<u8> {
    let config = match config::load() {
        Ok(config) => config,
        Err(error) => {
            writeln!(io::stderr(), "rush: 模型不可用，{error}")?;
            return Ok(1);
        }
    };
    let Ok(mut provider) = chat::Chat::new(config, reqwest::Client::builder(), &chat::LIMITS)
    else {
        return End::Failed.report(io::stderr());
    };
    let control = Control {
        cancelled: &|| false,
        now: &Instant::now,
        deadline: Instant::now().checked_add(chat::LIMITS.total),
    };
    execute(task, &mut provider, &control, io::stdout())?.report(io::stderr())
}

fn execute(
    task: &str,
    provider: &mut dyn Provider,
    control: &Control<'_>,
    mut stdout: impl Write,
) -> io::Result<End> {
    if let Some(end) = control.stopped() {
        return Ok(end);
    }
    // 不把可能含鉴权信息的底层错误直接打印给用户。
    let failure = |error: io::Error| {
        control.stopped().unwrap_or(match error.kind() {
            io::ErrorKind::Interrupted => End::Cancelled,
            io::ErrorKind::TimedOut => End::TimedOut,
            _ => End::Failed,
        })
    };
    let mut events = match provider.stream(task) {
        Ok(events) => events,
        Err(error) => return Ok(failure(error)),
    };
    loop {
        // 协作式取消只覆盖事件边界。网络适配器还须能中断等待中的 I/O。
        if let Some(end) = control.stopped() {
            return Ok(end);
        }
        let event = events.next();
        if let Some(end) = control.stopped() {
            return Ok(end);
        }
        match event {
            Some(Ok(Event::Text(text))) => {
                let mut start = 0;
                for (offset, ch) in text.char_indices() {
                    if ch.is_control() && !matches!(ch, '\n' | '\t') {
                        stdout.write_all(&text.as_bytes()[start..offset])?;
                        write!(stdout, "{}", ch.escape_default())?;
                        start = offset + ch.len_utf8();
                    }
                }
                stdout.write_all(&text.as_bytes()[start..])?;
                stdout.flush()?;
            }
            Some(Ok(Event::Done)) => return Ok(End::Complete),
            Some(Ok(Event::ToolCall)) => return Ok(End::ToolRejected),
            Some(Err(error)) => return Ok(failure(error)),
            None => return Ok(End::Incomplete),
        }
    }
}

#[cfg(test)]
mod tests;
