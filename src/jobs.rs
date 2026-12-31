use crate::terminal::Foreground;
use nix::errno::Errno;
use nix::sys::signal::{Signal, Signal::*, kill, killpg};
use nix::sys::termios::{Termios, tcgetattr};
use nix::sys::wait::{WaitPidFlag as Flag, WaitStatus as Event, waitpid};
use nix::unistd::Pid;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{self, Write};

#[derive(Default)]
pub struct Job {
    pub directory: Option<crate::relocation::Channel>,
    pub group: Option<Pid>,
    pub name: String,
    analysis: Option<Pid>,
    upstream: Vec<Pid>,
    pub internal: bool,
    pub capture: bool,
    pub nested: bool,
    live: BTreeMap<Pid, Option<Signal>>,
    last: Option<Pid>,
    status: u8,
    interrupted: Option<Signal>,
    modes: Option<Termios>,
}

impl Job {
    pub fn add(&mut self, pid: Pid) {
        self.live.insert(pid, None);
        self.last = Some(pid);
    }

    pub fn mark_analysis(&mut self, pid: Pid) {
        // 父进程按管道顺序登记，此时 live 中只有上游。
        self.upstream.extend(self.live.keys().copied());
        self.analysis = Some(pid);
    }

    fn stopped(&self) -> Option<Signal> {
        if self.capture || self.live.values().all(Option::is_some) {
            self.live.values().find_map(|s| *s)
        } else {
            None
        }
    }

    fn update(&mut self, event: Event) -> bool {
        let Some(pid) = event.pid() else { return false };
        let Some(state) = self.live.get_mut(&pid) else {
            return false;
        };
        let code = match event {
            Event::Stopped(_, sig) => {
                *state = Some(sig);
                return true;
            }
            Event::Continued(_) => {
                *state = None;
                return true;
            }
            Event::Exited(_, code) => code as u8,
            Event::Signaled(_, sig, _) => {
                if sig == SIGINT || (sig == SIGQUIT && self.interrupted.is_none()) {
                    self.interrupted = Some(sig);
                }
                128 + sig as u8
            }
            _ => return true,
        };
        self.live.remove(&pid);
        if self.analysis == Some(pid) && code != 0 {
            if code == 130 {
                self.interrupted = Some(SIGINT);
            } else if self.last == self.analysis {
                self.terminate();
            } else {
                // 下游与上游共享进程组。只终止仍在运行的上游，由前台循环统一回收。
                for upstream in &self.upstream {
                    if self.live.contains_key(upstream) {
                        let _ = kill(*upstream, SIGKILL);
                    }
                }
            }
        }
        if self.last == Some(pid) {
            self.status = code;
        }
        true
    }

    fn resume(&mut self) -> nix::Result<()> {
        killpg(self.group.ok_or(Errno::ESRCH)?, SIGCONT)?;
        for state in self.live.values_mut() {
            *state = None;
        }
        Ok(())
    }

    fn show(&self, id: u32, mut out: impl Write) -> io::Result<()> {
        let state = if self.live.is_empty() {
            "Done"
        } else if self.stopped().is_some() {
            "Stopped"
        } else {
            "Running"
        };
        writeln!(out, "[{id}] {state} {}", self.name)
    }

    pub fn terminate(&mut self) {
        if self.live.is_empty() {
            return;
        }
        if let Some(group) = self.group {
            let _ = killpg(group, SIGKILL);
        }
        for pid in self.live.keys().copied() {
            let _ = kill(pid, SIGKILL);
            loop {
                match waitpid(pid, None) {
                    Err(Errno::EINTR) => continue,
                    Err(e) => eprintln!("rush: 回收 {pid}: {e}"),
                    Ok(_) => {}
                }
                break;
            }
        }
        self.live.clear();
    }
}

#[derive(Default)]
pub struct Jobs {
    pub completed: Option<crate::relocation::Channel>,
    pub tty: bool,
    pub interruption: Option<crate::shell::Outcome>,
    next: u32,
    entries: BTreeMap<u32, Job>,
}

impl Jobs {
    // 已停止或转入后台的内部作业仍持有 fork 时的配置、授权和私有描述符。
    pub fn expire_internal(&mut self) {
        self.refresh();
        self.entries.retain(|_, job| {
            if job.internal {
                job.terminate();
            }
            !job.internal
        });
    }

    fn record(&mut self, event: Event) {
        for job in self.entries.values_mut() {
            if job.update(event) {
                // 后台退出只保留 jobs 状态，不接收目录请求。
                if job.live.is_empty() {
                    job.directory = None;
                }
                break;
            }
        }
    }

    pub fn refresh(&mut self) {
        if self.entries.is_empty() {
            return;
        }
        loop {
            match waitpid(
                None,
                Some(Flag::WUNTRACED | Flag::WCONTINUED | Flag::WNOHANG),
            ) {
                Ok(Event::StillAlive) | Err(Errno::ECHILD) => break,
                Ok(event) => self.record(event),
                Err(Errno::EINTR) => continue,
                Err(e) => {
                    eprintln!("rush: 检查作业: {e}");
                    break;
                }
            }
        }
    }

    fn remember(&mut self, id: Option<u32>, job: Job, error: &mut impl Write) {
        self.entries.retain(|_, old| !old.live.is_empty());
        let id = id.unwrap_or_else(|| {
            self.next += 1;
            self.next
        });
        let _ = job.show(id, error);
        self.entries.insert(id, job);
    }

    pub fn launch(&mut self, job: Job, background: bool, gate: io::PipeWriter) -> u8 {
        if background {
            self.remember(None, job, &mut io::stderr());
            drop(gate);
            0
        } else {
            self.foreground(job, None, Some(gate), &mut io::stderr())
        }
    }

    fn foreground(
        &mut self,
        mut job: Job,
        id: Option<u32>,
        gate: Option<io::PipeWriter>,
        err: &mut impl Write,
    ) -> u8 {
        let result = (|| -> nix::Result<u8> {
            let _terminal = if self.tty {
                Some(Foreground::give(
                    job.group.ok_or(Errno::ESRCH)?,
                    job.modes.as_ref(),
                )?)
            } else {
                None
            };
            if id.is_some() {
                job.resume()?;
            }
            drop(gate);
            while !job.live.is_empty() {
                if self.tty && crate::terminal::closing() {
                    return Ok(129);
                }
                if job.analysis.is_some()
                    && (job.interrupted.is_some() || job.live.values().any(Option::is_some))
                {
                    job.terminate();
                    return Ok(job.interrupted.map_or(1, |s| 128 + s as u8));
                }
                if let Some(sig) = job.stopped() {
                    if self.tty {
                        job.modes = Some(tcgetattr(crate::terminal::tty()?)?);
                    }
                    return Ok(128 + sig as u8);
                }
                if job.capture
                    && let Some(sig) = job.interrupted
                {
                    job.terminate();
                    return Ok(128 + sig as u8);
                }
                // 组内执行器恢复后继续等退出，跳过 Ctrl+Z 留下的停止事件。
                let flags = if self.tty {
                    Flag::WUNTRACED | Flag::WCONTINUED | Flag::WNOHANG
                } else if !job.nested || job.capture {
                    Flag::WUNTRACED | Flag::WCONTINUED
                } else {
                    Flag::empty()
                };
                match waitpid(None, Some(flags)) {
                    Ok(Event::StillAlive) => {
                        std::thread::sleep(std::time::Duration::from_millis(2))
                    }
                    Ok(event) => {
                        if !job.update(event) {
                            self.record(event);
                        }
                    }
                    Err(Errno::EINTR) => continue,
                    Err(e) => return Err(e),
                }
            }
            Ok(job.interrupted.map_or(job.status, |sig| 128 + sig as u8))
        })();
        match result {
            Ok(status) => {
                self.interruption = if crate::terminal::closing() {
                    Some(crate::shell::Outcome::Interrupted)
                } else if job.stopped().is_some() {
                    Some(crate::shell::Outcome::Stopped)
                } else {
                    job.interrupted.map(|_| crate::shell::Outcome::Interrupted)
                };
                if status == 0 && job.live.is_empty() && self.interruption.is_none() {
                    self.completed = job.directory.take();
                }
                if !job.live.is_empty() {
                    if job.group.is_some() {
                        self.remember(id, job, err);
                    } else {
                        job.terminate();
                    }
                }
                status
            }
            Err(e) => {
                let _ = writeln!(err, "rush: 前台作业: {e}");
                job.terminate();
                1
            }
        }
    }

    pub fn builtin(
        &mut self,
        name: &[u8],
        args: &[OsString],
        local_only: bool,
        out: &mut impl Write,
        err: &mut impl Write,
    ) -> u8 {
        self.refresh();
        if name == b"jobs" && args.is_empty() {
            for (id, job) in &self.entries {
                if let Err(e) = job.show(*id, &mut *out) {
                    let _ = writeln!(err, "rush: jobs: {e}");
                    return 1;
                }
            }
            self.entries.retain(|_, job| !job.live.is_empty());
            return 0;
        }
        self.entries.retain(|_, job| !job.live.is_empty());
        let id = match args {
            [] => self.entries.keys().next_back().copied(),
            [arg] => arg
                .to_str()
                .and_then(|s| s.strip_prefix('%').unwrap_or(s).parse().ok()),
            _ => None,
        };
        if name == b"jobs" || args.len() > 1 || (!args.is_empty() && id.is_none()) {
            let _ = writeln!(err, "rush: 用法: jobs / fg [%编号] / bg [%编号]");
            return 2;
        }
        let Some((id, mut job)) = id.and_then(|id| self.entries.remove(&id).map(|job| (id, job)))
        else {
            let _ = writeln!(err, "rush: 找不到作业");
            return 1;
        };
        if local_only && job.internal {
            self.entries.insert(id, job);
            let _ = writeln!(err, "rush: 本地函数不能恢复 Agent 或配置作业");
            return 1;
        }
        if name == b"fg" {
            return self.foreground(job, Some(id), None, err);
        }
        let status = match job.resume() {
            Ok(()) => 0,
            Err(e) => {
                let _ = writeln!(err, "rush: bg: {e}");
                1
            }
        };
        self.remember(Some(id), job, err);
        status
    }
}

impl Drop for Jobs {
    fn drop(&mut self) {
        self.refresh();
        // 先给作业处理挂断和自行清理的机会，挂起的作业需先恢复才能处理信号。
        let mut groups: Vec<_> = self
            .entries
            .values()
            .filter(|job| !job.live.is_empty())
            .filter_map(|job| job.group)
            .collect();
        for &group in &groups {
            for signal in [SIGHUP, SIGCONT] {
                if let Err(e) = killpg(group, signal)
                    && e != Errno::ESRCH
                {
                    eprintln!("rush: 通知进程组 {group}: {e}");
                }
            }
        }
        for _ in 0..40 {
            self.refresh();
            groups.retain(|&g| killpg(g, None) != Err(Errno::ESRCH));
            if groups.is_empty() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        for group in groups {
            let _ = killpg(group, SIGKILL);
            while matches!(
                waitpid(Pid::from_raw(-group.as_raw()), None),
                Ok(_) | Err(Errno::EINTR)
            ) {}
        }
    }
}
