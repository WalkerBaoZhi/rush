//! 显式 Agent 与只读模型发现。模型事件不能回到 Shell 解析器。
mod permissions;
pub(crate) mod pipe;
mod reviewer;
pub(crate) use permissions::Mode;
mod chat;
pub(crate) mod models;
pub(crate) use models::{current_model, models};
mod config;
pub(crate) use config::{Summary, credentials, selection, settings, summary};
mod output;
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

use std::cell::Cell;

struct Budget {
    network: chat::Limits,
    requests: Cell<usize>,
    tools: Cell<usize>,
    command: std::time::Duration,
    approval: std::time::Duration,
    expired: Cell<bool>,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            network: chat::LIMITS,
            requests: Cell::new(7),
            tools: Cell::new(turns::CALLS),
            command: std::time::Duration::from_secs(3),
            approval: std::time::Duration::from_secs(60),
            expired: Cell::new(false),
        }
    }
}

struct Control<'a> {
    budget: Budget,
    cancelled: &'a dyn Fn() -> bool,
    now: &'a dyn Fn() -> Instant,
    deadline: Option<Instant>,
}

impl Control<'_> {
    fn charge(&self, remaining: &Cell<usize>) -> Result<(), End> {
        if let Some(end) = self.stopped() {
            return Err(end);
        }
        remaining.set(remaining.get().checked_sub(1).ok_or(End::OverBudget)?);
        Ok(())
    }

    fn approval_expired(&self, elapsed: std::time::Duration) -> bool {
        if elapsed >= self.budget.approval {
            self.budget.expired.set(true);
        }
        self.stopped().is_some()
    }

    fn stopped(&self) -> Option<End> {
        if (self.cancelled)() {
            Some(End::Cancelled)
        } else if output::closed() {
            Some(End::OutputClosed)
        } else if self.budget.expired.get()
            || self.deadline.is_some_and(|limit| (self.now)() >= limit)
        {
            Some(End::TimedOut)
        } else {
            None
        }
    }
}

#[derive(Debug, PartialEq)]
enum End {
    OutputClosed,
    Complete,
    OverBudget,
    Failed,
    Incomplete,
    ToolRejected,
    Unverified,
    Cancelled,
    TimedOut,
}

impl End {
    fn report(self, stderr: io::Result<impl Write>) -> u8 {
        let (code, message) = match self {
            Self::OutputClosed => (1, "输出管道已关闭"),
            Self::Complete => return 0,
            Self::OverBudget => (1, "任务超出请求、工具或上下文预算"),
            Self::Failed => (1, "模型请求失败"),
            Self::Incomplete => (1, "模型响应未完整结束"),
            Self::ToolRejected => (
                1,
                "工具请求被拒绝，检查任务中的路径、工具参数和前台终端授权",
            ),
            Self::Unverified => (1, "工具结果未通过本地验证"),
            Self::Cancelled => (130, "任务已取消"),
            Self::TimedOut => (124, "任务超时"),
        };
        // 任务结果已确定。诊断目标可能已关闭或写满，不能再向同一目标报告错误。
        if let Ok(mut writer) = stderr {
            let _ = writer.write_all(format!("rush: {message}\n").as_bytes());
        }
        code
    }
}

fn runtime() -> io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
}

pub fn start(task: &str, mode: Option<Mode>) -> io::Result<u8> {
    foreground(task, mode, None, None, None)
}

// 只在独立的交互 Agent 子进程中设置，命令行和管道不参与。
static JOB_CONFIG: std::sync::OnceLock<selection::JobConfig> = std::sync::OnceLock::new();

fn stale_job() -> bool {
    JOB_CONFIG.get().is_some_and(|config| config.stale())
}

pub(crate) fn foreground(
    task: &str,
    mode: Option<Mode>,
    delivery: Option<credentials::Delivery>,
    view: Option<selection::View>,
    context: Option<crate::relocation::Interactive>,
) -> io::Result<u8> {
    if view.is_some() {
        if let Some(config) = selection::JobConfig::current() {
            JOB_CONFIG
                .set(config)
                .map_err(|_| io::Error::other("重复启动交互任务"))?;
        }
        approval::enable_job_control()?;
    }
    let mut config = match config::load(delivery, view.as_ref()) {
        Ok(config) => config,
        Err(error) => {
            writeln!(io::stderr(), "rush: 模型不可用，{error}")?;
            return Ok(1);
        }
    };
    if let Some(mode) = mode {
        config.permissions.mode = if view.is_some_and(|v| v.ask) {
            Mode::Ask
        } else {
            mode
        };
        config.permissions.consent = None;
    }
    run_task(task, config, Budget::default(), context, None)
}

fn run_task(
    task: &str,
    mut config: config::Config,
    budget: Budget,
    context: Option<crate::relocation::Interactive>,
    input: Option<pipe::Input>,
) -> io::Result<u8> {
    let deadline = Instant::now() + budget.network.total;
    let runtime = runtime()?;
    // Tokio 只在轮询运行时时派发信号。同步审批、文件复核和子进程等待也需要立即看到 Ctrl+C。
    use std::sync::atomic::{AtomicBool, Ordering};
    static CANCELLED: AtomicBool = AtomicBool::new(false);
    // SAFETY: -a 独占当前进程。信号回调只写静态原子标志，不分配、不加锁。
    let handler = unsafe {
        signal_hook_registry::register(nix::libc::SIGINT, || {
            CANCELLED.store(true, Ordering::Relaxed)
        })?
    };
    let result = (|| {
        let mut permissions = std::mem::take(&mut config.permissions);
        if let Some(v) = &mut permissions.auto.reviewer {
            // 已经通过主目标的 S3 校验。独立端点仅用此值做泄露检查。
            v.primary_key.clone_from(&config.api_key);
            if v.extended {
                v.goal = task.into();
            }
        }
        let model = config.model.clone();
        let Ok(mut provider) = chat::Chat::new(
            &runtime,
            config,
            reqwest::Client::builder(),
            &budget.network,
        ) else {
            return Ok(End::Failed);
        };
        let control = Control {
            budget,
            cancelled: &|| CANCELLED.load(Ordering::Relaxed) || stale_job(),
            now: &Instant::now,
            deadline: Some(deadline),
        };
        provider.deadline = Some(deadline);
        let mut stdout = output::stdout(&runtime, deadline)?;
        if task.chars().any(unsafe_control)
            || provider.contains_key(task)
            || provider.contains_key(&model)
            || provider.contains_key(&permissions.raw_endpoint)
            || provider.contains_key(&permissions.instance)
            || permissions.auto.reviewer.as_ref().is_some_and(|r| {
                [&r.model, &r.endpoint, &r.policy]
                    .iter()
                    .any(|s| provider.contains_key(s))
            })
        {
            return Ok(End::ToolRejected);
        }
        if let Some(input) = input {
            let prompt = input.prompt(task);
            if permissions.auto.deny.iter().any(|x| x == "send_results")
                || provider.contains_key(&prompt)
                || !input.approve(&control, task, &permissions, &model, &provider.endpoint()?)
            {
                return Ok(if CANCELLED.load(Ordering::Relaxed) {
                    End::Cancelled
                } else {
                    End::ToolRejected
                });
            }
            return execute(&prompt, &mut provider, &control, stdout);
        }
        if let Err(end) = permissions.enter(&control, &provider.endpoint()?, &model) {
            return Ok(control.stopped().unwrap_or(end));
        }
        let context =
            context.filter(|_| std::env::current_dir().is_ok_and(|p| p.to_str().is_some()));
        let mut facts = files::Facts::default();
        let result = match files::run(
            task,
            &mut provider,
            &control,
            permissions,
            &mut facts,
            context.as_ref(),
        ) {
            Ok((text, mut gate)) => match write_text(&mut stdout, &text) {
                // Publish after output and the last cancellation check. Our own
                // atomic config replacement invalidates the job's old stamp.
                Ok(()) => Ok(match gate.finish(context.as_ref(), &control) {
                    Ok(()) => End::Complete,
                    Err(end) => end,
                }),
                Err(e) => Ok(failure(&control, e)),
            },
            Err(end) => Ok(control.stopped().unwrap_or(end)),
        };
        if !matches!(result, Ok(End::Complete)) {
            facts.report();
        }
        result
    })();
    signal_hook_registry::unregister(handler);
    // -a 是独立进程，取消后不等待阻塞线程上的系统 DNS 解析。
    runtime.shutdown_background();
    match result? {
        End::Complete => Ok(0),
        end => Ok(end.report(output::stderr())),
    }
}

fn unsafe_control(ch: char) -> bool {
    ch.is_control() && !matches!(ch, '\n' | '\t' | '\r')
}

fn write_text(stdout: &mut impl Write, text: &str) -> io::Result<()> {
    let mut start = 0;
    for (offset, ch) in text.char_indices() {
        if ch.is_control() && !matches!(ch, '\n' | '\t') {
            stdout.write_all(&text.as_bytes()[start..offset])?;
            write!(stdout, "{}", ch.escape_default())?;
            start = offset + ch.len_utf8();
        }
    }
    stdout.write_all(&text.as_bytes()[start..])?;
    stdout.flush()
}
// 不把可能含鉴权信息的底层错误直接打印给用户。
fn failure(control: &Control<'_>, error: io::Error) -> End {
    control.stopped().unwrap_or(match error.kind() {
        io::ErrorKind::BrokenPipe => End::OutputClosed,
        io::ErrorKind::Interrupted => End::Cancelled,
        io::ErrorKind::TimedOut => End::TimedOut,
        _ => End::Failed,
    })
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
    let mut events = match provider.stream(task) {
        Ok(events) => events,
        Err(error) => return Ok(failure(control, error)),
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
                if let Err(error) = write_text(&mut stdout, &text) {
                    match error.kind() {
                        io::ErrorKind::BrokenPipe
                        | io::ErrorKind::Interrupted
                        | io::ErrorKind::TimedOut => {
                            return Ok(failure(control, error));
                        }
                        _ => return Err(error),
                    }
                }
            }
            Some(Ok(Event::Done)) => return Ok(End::Complete),
            Some(Ok(Event::ToolCall)) => return Ok(End::ToolRejected),
            Some(Err(error)) => return Ok(failure(control, error)),
            None => return Ok(End::Incomplete),
        }
    }
}

#[cfg(test)]
mod tests;

mod approval;
mod files;
mod turns;
mod wire;

// 前台子进程专用。位序对应聊天、流式、工具、多轮、视觉、推理。
// 确定性错误单独编码，低位为维度下标，不能与成功证据合并。
pub(crate) const STREAMED: u8 = 0b000011;
pub(crate) const TOOL_LOOP: u8 = 0b001100;
pub(crate) const REASONED: u8 = 0b100000;
pub(crate) const UNSUPPORTED: u8 = 0b1000000;
thread_local! {
 pub(crate) static OBSERVED: std::cell::Cell<u8> = const {std::cell::Cell::new(0)};
}
pub(super) fn observe(bits: u8) {
    OBSERVED.set(OBSERVED.get() | bits)
}
