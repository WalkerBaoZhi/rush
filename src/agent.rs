//! 仅由显式 -a 入口调用。模型事件不能回到 Shell 解析器。
mod config;

use std::io::{self, Write};
use std::time::Instant;

// A2 只有测试适配器产生事件。接入真实端点时移除此标注。
#[cfg_attr(not(test), expect(dead_code))]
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
    Unavailable,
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
            Self::Unavailable => (1, "模型不可用，配置校验通过，此构建尚未接入模型"),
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
    // A4 将从配置快照构造 Provider，当前仅做本地校验。
    let _config = match config::load() {
        Ok(config) => config,
        Err(error) => {
            writeln!(io::stderr(), "rush: 模型不可用，{error}")?;
            return Ok(1);
        }
    };
    let control = Control {
        cancelled: &|| false,
        now: &Instant::now,
        deadline: None,
    };
    execute(task, None, &control, io::stdout())?.report(io::stderr())
}

fn execute(
    task: &str,
    provider: Option<&mut dyn Provider>,
    control: &Control<'_>,
    mut stdout: impl Write,
) -> io::Result<End> {
    let Some(provider) = provider else {
        return Ok(End::Unavailable);
    };
    if let Some(end) = control.stopped() {
        return Ok(end);
    }
    // 不把可能含鉴权信息的底层错误直接打印给用户。
    let Ok(mut events) = provider.stream(task) else {
        return Ok(control.stopped().unwrap_or(End::Failed));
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
            Some(Err(_)) => return Ok(End::Failed),
            None => return Ok(End::Incomplete),
        }
    }
}

#[cfg(test)]
mod tests;
