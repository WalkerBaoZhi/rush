//! B2 前台审批。动作由本地构造，模型不能指定策略或审批号。
mod grants;
use super::{
    Control, End, Mode,
    permissions::{Fallback, Permissions},
};
use nix::fcntl::OFlag;
use nix::sys::termios::{LocalFlags, tcgetattr};
use nix::unistd::{getpgrp, tcgetpgrp};
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::time::Duration;

#[derive(Clone, Copy)]
pub(super) enum Action<'a> {
    #[cfg(test)]
    LocalSummary,
    LocalRead,
    Directory {
        from: &'a str,
        to: &'a str,
    },
    Command {
        root: &'a str,
        program: &'a str,
        args: &'a [&'a str],
        input: Option<&'a str>,
    },
    Replace {
        root: &'a str,
        path: &'a str,
        before: &'a str,
        after: &'a str,
    },
    #[cfg(test)]
    Echo(&'a str),
    // 只接收本地已筛选的数据。敏感或未知动作一律构造为 Blocked。
    Send {
        endpoint: &'a str,
        source: &'a str,
        delta: &'a str,
        resend: &'a str,
    },
    Blocked,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Policy {
    Allow,
    Ask,
    Deny,
}

impl Action<'_> {
    fn policy(self) -> Policy {
        match self {
            #[cfg(test)]
            Self::LocalSummary => Policy::Allow,
            #[cfg(test)]
            Self::Echo(_) => Policy::Ask,
            Self::LocalRead => Policy::Allow,
            Self::Directory { .. }
            | Self::Command { .. }
            | Self::Replace { .. }
            | Self::Send { .. } => Policy::Ask,
            Self::Blocked => Policy::Deny,
        }
    }

    fn preview(self) -> String {
        let quote = |s: &str| format!("\"{}\"", s.escape_debug());
        match self {
            Self::Directory { from, to } => format!(
                "登记切目录 原目录={} 目标物理目录={}",
                quote(from),
                quote(to)
            ),
            Self::Command {
                root,
                program,
                args,
                input,
            } => format!(
                "执行 程序={} 参数=[{}] 目录={} 标准输入={} 环境=空 标准输入只读，结果外发需另行授权",
                quote(program),
                args.iter()
                    .map(|arg| quote(arg))
                    .collect::<Vec<_>>()
                    .join(", "),
                quote(root),
                input.map(quote).unwrap_or_else(|| "空".into())
            ),
            Self::Replace {
                root,
                path,
                before,
                after,
            } => format!(
                "替换 目录={} 文件={}\n- {}\n+ {}\n提交后回读并逐字节核对",
                quote(root),
                quote(path),
                quote(before),
                quote(after)
            ),
            #[cfg(test)]
            Self::Echo(text) => format!("echo {}", quote(text)),
            Self::Send {
                endpoint,
                source,
                delta,
                resend,
            } => format!(
                "外发 目标={} 来源={} 新增={} 重发={}",
                quote(endpoint),
                quote(source),
                quote(delta),
                quote(resend)
            ),
            _ => String::new(),
        }
    }
}

#[derive(Default)]
pub(super) struct Gate {
    grants: grants::Grants,
    // 只保留本地编号（位置从 1 开始）、策略和授权结果，不留参数或正文。
    log: Vec<(Policy, bool)>,
    permissions: Permissions,
    tool: String,
    completed: Vec<(String, bool)>,
}

impl Gate {
    pub(super) fn configured(permissions: Permissions) -> Self {
        Self {
            permissions,
            ..Self::default()
        }
    }
    pub(super) fn disable_reviewer(&mut self) {
        self.permissions.auto.reviewer = None;
    }
    pub(super) fn full(&self) -> bool {
        self.permissions.mode == Mode::Full
    }
    pub(super) fn select(&mut self, tool: &str) {
        self.tool = tool.to_owned()
    }
    pub(super) fn denied(&self, tool: &str) -> bool {
        self.permissions.auto.deny.iter().any(|x| x == tool)
    }
    fn blocked(&self, action: Action<'_>) -> bool {
        action.policy() == Policy::Deny
            || self.denied(&self.tool)
            || (matches!(action, Action::Send { .. }) && self.denied("send_results"))
    }
    fn decide(&self, action: Action<'_>, ctl: &Control<'_>) -> Policy {
        let initial = action.policy();
        if self.blocked(action) {
            return Policy::Deny;
        }
        let sensitive_send = matches!(action, Action::Send { .. })
            && matches!(
                self.tool.as_str(),
                "session_context" | "session_last" | "session_history"
            );
        if self.full() && !sensitive_send {
            return Policy::Allow;
        }
        if self.permissions.mode == Mode::Ask || self.full() {
            if self.granted(action) {
                return Policy::Allow;
            }
            return initial;
        }
        let r = &self.permissions.auto;
        let matched = self.permissions.matches_scope();
        if initial == Policy::Allow {
            // ask 允许本地只读。严格回退时仍要求明确匹配读取规则。
            return if r.fallback == Fallback::Ask || (matched && r.allow.contains(&self.tool)) {
                Policy::Allow
            } else {
                Policy::Deny
            };
        }
        let (name, allowed) = match action {
            Action::Directory { .. } => ("change_directory", r.allow.contains(&self.tool)),
            Action::Replace { .. } => ("replace_text", r.allow.contains(&self.tool)),
            Action::Command { program, args, .. } => (
                "run_command",
                r.commands.iter().any(|line| {
                    line.iter()
                        .map(String::as_str)
                        .eq(std::iter::once(program).chain(args.iter().copied()))
                }),
            ),
            Action::Send { .. } => ("send_results", r.send_results.contains(&self.tool)),
            _ => return initial,
        };
        if self.denied(name) {
            return Policy::Deny;
        }
        if (matched && allowed) || self.granted(action) {
            return Policy::Allow;
        }
        self.dispatch(
            action,
            ctl,
            name,
            matched && !sensitive_send && self.tool != "change_directory",
        )
    }

    // Only auto reaches this point. The reviewer has no authority to extend
    // the execution boundary or grant access to session context.
    fn dispatch(
        &self,
        action: Action<'_>,
        ctl: &Control<'_>,
        name: &str,
        reviewable: bool,
    ) -> Policy {
        let r = &self.permissions.auto;
        if reviewable
            && let Some(reviewer) = &r.reviewer
            && reviewer.actions.iter().any(|s| s == name)
        {
            let preview = action.preview();
            let target = match action {
                Action::Replace { path, .. } => Some(path),
                Action::Command { input, .. } => input,
                _ => None,
            };
            let decision = if preview.len() <= ACTION_LIMIT {
                reviewer.review(
                    ctl,
                    &preview,
                    target,
                    &self.completed,
                    matches!(action, Action::Send { .. }),
                )
            } else {
                super::reviewer::Decision::Fault
            };
            use super::reviewer::Decision;
            match decision.report() {
                Decision::Allow => return Policy::Allow,
                Decision::Deny => return Policy::Deny,
                Decision::Ask | Decision::Fault => {}
            }
        }
        if r.fallback == Fallback::Deny {
            Policy::Deny
        } else {
            Policy::Ask
        }
    }

    pub(super) fn perform<'a, T>(
        &mut self,
        control: &Control<'_>,
        action: Action<'a>,
        ask: impl FnOnce(usize, &str) -> bool,
        execute: impl FnOnce(Action<'a>) -> Result<T, End>,
    ) -> Result<T, End> {
        if let Some(end) = control.stopped() {
            return Err(end);
        }
        if !self.active() {
            return Err(End::ToolRejected);
        }
        let snapshot = if self.blocked(action) {
            None
        } else {
            self.key(action)
        };
        let policy = self.decide(action, control);
        let number = self.log.len() + 1;
        self.log.push((policy, false));
        if let Some(end) = control.stopped() {
            return Err(end);
        }
        let allowed = match policy {
            Policy::Allow => true,
            Policy::Deny => false,
            Policy::Ask => match snapshot.clone() {
                Some(key) => self.request(control, number, action, key),
                None => ask(number, &action.preview()),
            },
        };
        if let Some(end) = control.stopped() {
            return Err(end);
        }
        if self.permissions.mode != Mode::Ask
            && let Ok(mut out) = super::output::stderr()
        {
            let kind = if matches!(action, Action::Send { .. }) {
                "send_results"
            } else {
                &self.tool
            };
            let _ = writeln!(out, "rush: #{number} {kind} {policy:?} approved={allowed}");
        }
        if !allowed || !self.active() || snapshot != self.key(action) {
            return Err(End::ToolRejected);
        }
        self.log[number - 1].1 = true;
        // 复用也只执行本次重新构造的不可变动作。
        let result = execute(action);
        if self
            .permissions
            .auto
            .reviewer
            .as_ref()
            .is_some_and(|v| v.extended)
            && !self.tool.starts_with("session_")
            && self.tool != "change_directory"
        {
            let kind = if matches!(action, Action::Send { .. }) {
                "send_results"
            } else {
                &self.tool
            };
            self.completed.push((kind.to_owned(), result.is_ok()));
        }
        result
    }
}

use std::sync::atomic::{AtomicUsize, Ordering};

// 仅由交互 @ 的独立子进程启用。每次继续都使已展示的挑战失效。
static GENERATION: AtomicUsize = AtomicUsize::new(0);
pub(super) fn enable_job_control() -> std::io::Result<()> {
    // SAFETY: 信号回调只更新无锁原子计数，子进程随本次任务退出。
    unsafe {
        signal_hook_registry::register(nix::libc::SIGCONT, || {
            GENERATION.fetch_add(1, Ordering::Relaxed);
        })?;
    }
    GENERATION.store(1, Ordering::Relaxed);
    Ok(())
}

fn foreground(tty: &File) -> nix::Result<bool> {
    if tcgetpgrp(tty)? != getpgrp() {
        return Ok(false);
    }
    if !tcgetattr(tty)?.local_flags.contains(LocalFlags::ICANON) {
        return Err(nix::errno::Errno::EINVAL);
    }
    Ok(true)
}

// 只读取控制终端。随机挑战防止预输入、跨任务重播和模型猜测下一动作号。
#[derive(PartialEq)]
pub(super) enum Answer {
    Task,
    Session,
    Remember,
    Yes,
    Ask,
    Cancel,
}
const ACTION_LIMIT: usize = 2048;

pub(super) fn confirm(control: &Control<'_>, number: usize, preview: &str) -> Option<bool> {
    challenge(control, number, preview, false).map(|s| s == Answer::Yes)
}

pub(super) fn challenge(
    control: &Control<'_>,
    number: usize,
    preview: &str,
    switch: bool,
) -> Option<Answer> {
    scoped_challenge(control, number, preview, switch, false)
}
fn scoped_challenge(
    control: &Control<'_>,
    number: usize,
    preview: &str,
    switch: bool,
    scoped: bool,
) -> Option<Answer> {
    let limit = if switch || scoped {
        16 * 1024
    } else {
        ACTION_LIMIT
    };
    if preview.len() > limit || control.deadline.is_none() {
        return None;
    }
    let mut tty = loop {
        if control.stopped().is_some() {
            return None;
        }
        match OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags((OFlag::O_NOCTTY | OFlag::O_NONBLOCK).bits())
            .open("/dev/tty")
        {
            Ok(file) => break file,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return None,
        }
    };
    'resume: loop {
        let epoch = GENERATION.load(Ordering::Relaxed);
        if control.stopped().is_some() {
            return None;
        }
        let start = (control.now)();
        let mut random = [0; 4];
        File::open("/dev/urandom")
            .ok()?
            .read_exact(&mut random)
            .ok()?;
        let answer = format!("yes {number} {:08x}\n", u32::from_ne_bytes(random));
        let manual = answer.replacen("yes", "ask", 1);
        let prompt = if switch {
            format!(
                "\n{preview}\n取消请输入 cancel（默认取消）\n仅人工审批请输入 {manual}信任并记住请输入 {answer}"
            )
        } else {
            format!("\n动作 #{number} {preview}\n默认拒绝，确认请输入 {answer}")
        };
        let mut pending = prompt.as_bytes();
        let mut line = [0; 128];
        let mut received = None;
        loop {
            if control.stopped().is_some() {
                return None;
            }
            let state = foreground(&tty);
            // 先采样时钟再核对代数，跨暂停的旧样本不能写入永久超时标志。
            let elapsed = (control.now)().duration_since(start);
            if GENERATION.load(Ordering::Relaxed) != epoch {
                continue 'resume;
            }
            match state {
                Ok(false) if epoch != 0 => {
                    nix::sys::signal::raise(nix::sys::signal::Signal::SIGTTIN).ok()?;
                    continue 'resume;
                }
                Err(nix::errno::Errno::EINTR) => continue,
                Ok(true) => (),
                _ => return None,
            }
            if control.approval_expired(elapsed) {
                return None;
            }
            if GENERATION.load(Ordering::Relaxed) != epoch {
                continue 'resume;
            }
            if let Some(n) = received {
                return Some(if line.get(..n) == Some(answer.as_bytes()) {
                    Answer::Yes
                } else if scoped
                    && line.get(..n) == Some(answer.replacen("yes", "task", 1).as_bytes())
                {
                    Answer::Task
                } else if scoped
                    && line.get(..n) == Some(answer.replacen("yes", "session", 1).as_bytes())
                {
                    Answer::Session
                } else if scoped
                    && line.get(..n) == Some(answer.replacen("yes", "remember", 1).as_bytes())
                {
                    Answer::Remember
                } else if switch && line.get(..n) == Some(manual.as_bytes()) {
                    Answer::Ask
                } else {
                    Answer::Cancel
                });
            }
            let result = if pending.is_empty() {
                tty.read(&mut line).map(|n| received = Some(n))
            } else {
                tty.write(pending).and_then(|n| {
                    if n == 0 {
                        return Err(std::io::ErrorKind::WriteZero.into());
                    }
                    pending = &pending[n..];
                    Ok(())
                })
            };
            if GENERATION.load(Ordering::Relaxed) != epoch {
                continue 'resume;
            }
            match result {
                Ok(()) => (),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10))
                }
                Err(_) => return None,
            }
        }
    }
}

#[test]
fn policy_and_one_shot_preview() {
    let control = Control {
        budget: Default::default(),
        now: &std::time::Instant::now,
        cancelled: &|| false,
        deadline: None,
    };
    let mut gate = Gate::default();
    let action = Action::Send {
        endpoint: "fixture",
        source: "test",
        delta: "\n\x1b[2J\u{202e}yes 1",
        resend: "old",
    };
    assert_eq!(
        gate.perform(&control, Action::Blocked, |_, _| panic!(), |_| panic!()),
        Err::<(), _>(End::ToolRejected)
    );
    gate.perform(&control, Action::LocalSummary, |_, _| panic!(), |_| Ok(()))
        .unwrap();
    gate.perform(
        &control,
        action,
        |id, preview| {
            assert_eq!(id, 3);
            assert_eq!(
                preview,
                r#"外发 目标="fixture" 来源="test" 新增="\n\u{1b}[2J\u{202e}yes 1" 重发="old""#
            );
            true
        },
        |_| Ok(()),
    )
    .unwrap();
    assert_eq!(
        gate.perform(&control, action, |id, _| id == 3, |_| panic!()),
        Err::<(), _>(End::ToolRejected)
    );
    assert_eq!(
        gate.log,
        [
            (Policy::Deny, false),
            (Policy::Allow, true),
            (Policy::Ask, true),
            (Policy::Ask, false)
        ]
    );
}

#[test]
fn controlling_terminal() {
    use std::{process::Command, time::Instant};
    if let Ok(case) = std::env::var("RUSH_B2_CHILD") {
        if matches!(case.as_str(), "resume" | "expired" | "bg") {
            use nix::sys::signal::{SigSet, Signal};
            std::io::stdin().read_exact(&mut [0]).unwrap();
            enable_job_control().unwrap();
            let mut signals = SigSet::empty();
            signals.add(Signal::SIGCONT);
            signals.thread_unblock().unwrap();
        }
        let start = Instant::now();
        let control = Control {
            budget: super::Budget {
                approval: Duration::from_millis(if matches!(case.as_str(), "short" | "resume") {
                    200
                } else {
                    3000
                }),
                ..Default::default()
            },
            now: &Instant::now,
            cancelled: &|| case == "cancel" && start.elapsed() >= Duration::from_millis(300),
            deadline: Some(
                start
                    + Duration::from_millis(if matches!(case.as_str(), "timeout" | "expired") {
                        300
                    } else {
                        2000
                    }),
            ),
        };
        let mut gate = Gate::default();
        let result = gate.perform(
            &control,
            Action::Echo("fake\nyes 1"),
            |id, p| confirm(&control, id, p) == Some(true),
            |_| Ok(()),
        );
        assert_eq!(
            result,
            match case.as_str() {
                "accept" | "resume" | "bg" => Ok(()),
                "cancel" => Err(End::Cancelled),
                "short" | "timeout" | "expired" => Err(End::TimedOut),
                _ => Err(End::ToolRejected),
            }
        );
        return;
    }
    assert!(
        Command::new("/usr/bin/timeout")
            .args(["20s", "/usr/bin/python3"])
            .args(["-I", "-c", include_str!("../../tests/approval.py")])
            .arg(std::env::current_exe().unwrap())
            .status()
            .unwrap()
            .success()
    );
}

#[test]
fn d9_deny_precedes_all_modes() {
    let ctl = Control {
        budget: Default::default(),
        cancelled: &|| false,
        now: &std::time::Instant::now,
        deadline: None,
    };
    for mode in [Mode::Auto, Mode::Ask, Mode::Full] {
        let mut gate = Gate::default();
        gate.permissions.mode = mode;
        gate.permissions.bound = true;
        gate.permissions.auto.deny = vec!["send_results".into(), "replace_text".into()];
        gate.permissions.auto.send_results.push("read_file".into());
        gate.select("read_file");
        assert_eq!(
            gate.decide(
                Action::Send {
                    endpoint: "local",
                    source: "file",
                    delta: "data",
                    resend: ""
                },
                &ctl
            ),
            Policy::Deny
        );
        gate.select("replace_text");
        assert_eq!(
            gate.decide(
                Action::Replace {
                    root: "/",
                    path: "demo",
                    before: "a",
                    after: "b"
                },
                &ctl
            ),
            Policy::Deny
        );
    }
}

#[test]
fn session_result_requires_explicit_grant() {
    let ctl = Control {
        budget: Default::default(),
        cancelled: &|| false,
        now: &std::time::Instant::now,
        deadline: None,
    };
    let send = Action::Send {
        endpoint: "local",
        source: "session_context",
        delta: "{}",
        resend: "",
    };
    let mut gate = Gate::default();
    gate.select("session_context");
    gate.permissions.mode = Mode::Auto;
    gate.permissions.bound = true;
    gate.permissions.auto.workspace = std::env::current_dir().unwrap();
    assert_eq!(gate.decide(send, &ctl), Policy::Ask);
    gate.permissions.auto.allow.push("session_context".into());
    gate.permissions.auto.fallback = Fallback::Deny;
    assert_eq!(gate.decide(send, &ctl), Policy::Deny);
    gate.permissions
        .auto
        .send_results
        .push("session_context".into());
    assert_eq!(gate.decide(send, &ctl), Policy::Allow);
    gate.permissions.bound = false;
    assert_eq!(gate.decide(send, &ctl), Policy::Deny);
    gate.permissions.mode = Mode::Full;
    assert_eq!(gate.decide(send, &ctl), Policy::Ask);
    for deny in ["session_context", "send_results"] {
        gate.permissions.auto.deny = vec![deny.into()];
        assert_eq!(gate.decide(send, &ctl), Policy::Deny);
    }
}

#[test]
fn directory_requires_separate_grants() {
    let ctl = Control {
        budget: Default::default(),
        cancelled: &|| false,
        now: &std::time::Instant::now,
        deadline: None,
    };
    let mut gate = Gate::default();
    let name = "change_directory";
    gate.select(name);
    let action = Action::Directory { from: "a", to: "b" };
    let send = Action::Send {
        endpoint: "local",
        source: name,
        delta: "{}",
        resend: "",
    };
    gate.permissions.mode = Mode::Auto;
    gate.permissions.bound = true;
    gate.permissions.auto.workspace = std::env::current_dir().unwrap();
    assert_eq!(gate.decide(action, &ctl), Policy::Ask);
    gate.permissions.auto.fallback = Fallback::Deny;
    assert_eq!(gate.decide(action, &ctl), Policy::Deny);
    gate.permissions.auto.allow.push(name.into());
    assert_eq!(gate.decide(action, &ctl), Policy::Allow);
    assert_eq!(gate.decide(send, &ctl), Policy::Deny);
    gate.permissions.auto.send_results.push(name.into());
    assert_eq!(gate.decide(send, &ctl), Policy::Allow);
    gate.permissions.bound = false;
    assert_eq!(gate.decide(action, &ctl), Policy::Deny);
    gate.permissions.mode = Mode::Full;
    assert_eq!(gate.decide(action, &ctl), Policy::Allow);
    gate.permissions.auto.deny.push(name.into());
    assert_eq!(gate.decide(action, &ctl), Policy::Deny);
}
