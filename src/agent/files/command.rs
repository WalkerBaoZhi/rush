//! B5 受限命令。只有 run_command 接受工具请求，不进入 Shell、Jobs 或模型历史。
pub(super) mod sandbox;
use super::{Action, Control, End, Gate, Workspace, permitted, replace::Snapshot};
use nix::fcntl::{FcntlArg, OFlag, fcntl};
use nix::sys::{
    signal::{Signal, killpg},
    wait::{Id, WaitPidFlag, WaitStatus, waitid},
};
use nix::{errno::Errno, libc, unistd::Pid};
use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{self, Read, Seek};
use std::os::{
    fd::{AsFd, AsRawFd},
    unix::process::CommandExt,
};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

pub(super) struct Request<'a> {
    pub(super) program: &'a str,
    pub(super) args: &'a [&'a str],
    pub(super) stdin_file: Option<&'a str>,
}

#[derive(Debug, PartialEq)]
pub(super) enum Failure {
    Denied,
    Changed,
    Stopped(End),
    Spawn(io::ErrorKind),
    Monitor(io::ErrorKind),
}

#[derive(Debug)]
pub(super) struct Report {
    status: ExitStatus,
    stopped: Option<End>,
    stdout: Capture,
    stderr: Capture,
}

// 每个流独立保留首尾。计数仅覆盖实际排空的字节。
const EDGE: usize = 1024;
#[derive(Debug, Default)]
struct Capture {
    head: Vec<u8>,
    tail: VecDeque<u8>,
    omitted: u64,
    eof: bool,
}

impl Capture {
    fn pump(&mut self, reader: &mut impl Read) -> io::Result<bool> {
        if self.eof {
            return Ok(false);
        }
        // 每轮每路只读一块，持续输出不能饿死另一路或掩盖取消。
        let mut buf = [0; 16384];
        let n = match reader.read(&mut buf) {
            Ok(0) => {
                self.eof = true;
                return Ok(false);
            }
            Ok(n) => n,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                return Ok(false);
            }
            Err(e) => return Err(e),
        };
        let keep = n.min(EDGE - self.head.len());
        self.head.extend_from_slice(&buf[..keep]);
        let rest = &buf[keep..n];
        let skip = (self.tail.len() + rest.len()).saturating_sub(EDGE);
        self.omitted += skip as u64;
        let discard = skip.min(self.tail.len());
        self.tail.drain(..discard);
        self.tail.extend(&rest[skip - discard..]);
        Ok(true)
    }
}

pub(super) fn run_command(
    ws: &Workspace<'_>,
    gate: &mut Gate,
    control: &Control<'_>,
    request: Request<'_>,
    ask: impl FnOnce(usize, &str) -> bool,
) -> Result<Report, Failure> {
    let Request {
        program,
        args,
        stdin_file,
    } = request;
    let full = gate.full();
    if !std::path::Path::new(program).is_absolute() || (!full && !sandbox::valid(program, args)) {
        return Err(Failure::Denied);
    }
    if let Some(end) = control.stopped() {
        return Err(Failure::Stopped(end));
    }
    let directory = File::open(".").map_err(|_| Failure::Denied)?;
    let command_root = if full { &directory } else { &ws.root };
    let cwd = format!("/proc/self/fd/{}", command_root.as_raw_fd());
    let root = fs::read_link(&cwd).map_err(|_| Failure::Denied)?;
    let git_status = program == "/usr/bin/git"
        && matches!(
            args,
            ["status"] | ["status", "--short"] | ["status", "--porcelain"]
        );
    let plan = if full {
        None
    } else {
        sandbox::probe(&root, command_root, control, git_status)
    };
    if let Some(end) = control.stopped() {
        return Err(Failure::Stopped(end));
    }
    let isolation = if full {
        "full"
    } else if plan.is_some() {
        "隔离执行 /work 可读写，断网，注入工具路径和临时缓存"
    } else {
        eprintln!("rush: 工作区沙箱不可用，降级到受限清单");
        if !crate::agent::permissions::supported(program, args) {
            return Err(Failure::Denied);
        }
        "受限清单降级（无隔离）"
    };
    let input = match stdin_file {
        Some(path) if permitted(path) && (ws.full || ws.readable.contains(&path)) => Some((
            path,
            Snapshot::capture(ws, path).map_err(|_| Failure::Denied)?,
        )),
        Some(_) => return Err(Failure::Denied),
        None => None,
    };
    let action = Action::Command {
        isolation,
        root: root.to_str().ok_or(Failure::Denied)?,
        program,
        args,
        input: stdin_file,
    };
    let launch = || {
        let stdin = if let Some((path, snapshot)) = input {
            let mut file = snapshot.unchanged(ws, path).map_err(|_| Failure::Changed)?;
            file.rewind().map_err(|_| Failure::Changed)?;
            Stdio::from(file)
        } else {
            Stdio::null()
        };
        if fs::read_link(&cwd).map_err(|_| Failure::Changed)? != root {
            return Err(Failure::Changed);
        }
        let mut argv = Vec::new();
        let (program, args) = if let Some(plan) = &plan {
            if sandbox::mounts(&root, git_status).as_ref() != Some(plan) {
                return Err(Failure::Changed);
            }
            argv.extend(plan.iter().map(String::as_str));
            argv.push(program);
            argv.extend_from_slice(args);
            (sandbox::BWRAP, argv.as_slice())
        } else {
            (program, args)
        };
        execute(
            program,
            args,
            command_root,
            stdin,
            control,
            control.budget.command,
        )
    };
    gate.perform(control, action, ask, |_| Ok(launch()))
        .map_err(Failure::Stopped)?
}

fn nonblocking(fd: &impl AsFd) -> io::Result<()> {
    let flags = OFlag::from_bits_retain(fcntl(fd, FcntlArg::F_GETFL)?);
    fcntl(fd, FcntlArg::F_SETFL(flags | OFlag::O_NONBLOCK))?;
    Ok(())
}

fn signal(group: Pid, sig: Signal) -> io::Result<()> {
    match killpg(group, sig) {
        Ok(()) | Err(Errno::ESRCH) => Ok(()),
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
thread_local! {
    static STARTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn execute(
    program: &str,
    args: &[&str],
    root: &File,
    stdin: Stdio,
    control: &Control<'_>,
    limit: Duration,
) -> Result<Report, Failure> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .env_clear()
        .process_group(0)
        .current_dir(format!("/proc/self/fd/{}", root.as_raw_fd()))
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // SAFETY: fork 到 exec 之间只发起无指针的系统调用。保留 Rust 的
    // exec 错误管道直至 exec 成功，不分配、不加锁、不调用 Shell。
    unsafe {
        cmd.pre_exec(|| {
            if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
                return Err(io::Error::last_os_error());
            }
            if libc::syscall(
                libc::SYS_close_range,
                3u32,
                u32::MAX,
                libc::CLOSE_RANGE_CLOEXEC,
            ) == -1
            {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    if let Some(end) = control.stopped() {
        return Err(Failure::Stopped(end));
    }
    let start = (control.now)();
    let mut child = cmd.spawn().map_err(|e| Failure::Spawn(e.kind()))?;
    #[cfg(test)]
    if program != sandbox::BWRAP || !args.ends_with(&["--", "/usr/bin/true"]) {
        STARTS.set(STARTS.get() + 1);
    }
    let group = Pid::from_raw(child.id() as i32);
    let result = monitor(&mut child, group, control, start, limit);
    // 在最后一次发信号后才回收组长，防止 PID 被重用。只等待自己启动的进程。
    let cleanup = if result.is_err() {
        signal(group, Signal::SIGKILL)
    } else {
        Ok(())
    };
    let status = child.wait().map_err(|e| Failure::Monitor(e.kind()))?;
    cleanup.map_err(|e| Failure::Monitor(e.kind()))?;
    let (stdout, stderr, stopped) = result.map_err(|e| Failure::Monitor(e.kind()))?;
    Ok(Report {
        status,
        stdout,
        stderr,
        stopped,
    })
}

fn monitor(
    child: &mut Child,
    group: Pid,
    control: &Control<'_>,
    start: Instant,
    limit: Duration,
) -> io::Result<(Capture, Capture, Option<End>)> {
    let mut out = child.stdout.take().ok_or(io::ErrorKind::BrokenPipe)?;
    let mut err = child.stderr.take().ok_or(io::ErrorKind::BrokenPipe)?;
    nonblocking(&out)?;
    nonblocking(&err)?;
    let (mut stdout, mut stderr) = (Capture::default(), Capture::default());
    let mut stopped = None;
    let mut term = None;
    let mut killed = None;
    loop {
        let progress = stdout.pump(&mut out)? | stderr.pump(&mut err)?;
        let exited = match waitid(
            Id::Pid(group),
            WaitPidFlag::WEXITED | WaitPidFlag::WNOHANG | WaitPidFlag::WNOWAIT,
        ) {
            Ok(WaitStatus::StillAlive) | Err(Errno::EINTR) => false,
            Ok(_) => true,
            Err(e) => return Err(e.into()),
        };
        if stopped.is_none() {
            stopped = control.stopped().or_else(|| {
                ((control.now)().duration_since(start) >= limit).then_some(End::TimedOut)
            });
        }
        let done = exited && stdout.eof && stderr.eof;
        if term.is_none() && (stopped.is_some() || exited) {
            signal(group, Signal::SIGTERM)?;
            term = Some(Instant::now());
        }
        if killed.is_none()
            && (done || term.is_some_and(|at: Instant| at.elapsed() >= Duration::from_millis(100)))
        {
            signal(group, Signal::SIGKILL)?;
            killed = Some(Instant::now());
        }
        if done || killed.is_some_and(|at: Instant| at.elapsed() >= Duration::from_millis(100)) {
            break;
        }
        if !progress {
            std::thread::sleep(Duration::from_millis(3))
        }
    }
    Ok((stdout, stderr, stopped))
}

impl Report {
    pub(super) fn result(self) -> Result<(bool, String), End> {
        if let Some(end) = self.stopped {
            return Err(end);
        }
        if !self.stdout.eof || !self.stderr.eof {
            return Err(End::Unverified);
        }
        if self.stdout.omitted != 0 || self.stderr.omitted != 0 {
            return Ok((self.status.success(), "[truncated]".into()));
        }
        let decode = |mut stream: Capture| {
            stream.head.extend(stream.tail);
            let text = String::from_utf8(stream.head).map_err(|_| End::ToolRejected)?;
            if text.chars().any(crate::agent::unsafe_control) {
                return Err(End::ToolRejected);
            }
            Ok(text)
        };
        let stdout = decode(self.stdout)?;
        let stderr = decode(self.stderr)?;
        let result = if stdout.lines().count() + stderr.lines().count() > super::live::MAX_LINES {
            "[truncated]".into()
        } else {
            serde_json::json!({"exit":self.status.code(),"stdout":stdout,"stderr":stderr})
                .to_string()
        };
        Ok((self.status.success(), result))
    }

    pub(super) fn count(self) -> Result<Option<usize>, End> {
        if let Some(end) = self.stopped {
            return Err(end);
        }
        let Ok(text) = std::str::from_utf8(&self.stdout.head) else {
            return Ok(None);
        };
        let Some(n) = text.trim().parse::<usize>().ok() else {
            return Ok(None);
        };
        Ok(self
            .verified_stdout(format!("{n}\n").as_bytes())
            .then_some(n))
    }

    #[cfg(test)]
    pub(super) fn simulate_nonzero(&mut self) {
        use std::os::unix::process::ExitStatusExt;
        self.status = ExitStatus::from_raw(1 << 8);
    }

    pub(super) fn verified_stdout(&self, expected: &[u8]) -> bool {
        self.status.success()
            && self.stopped.is_none()
            && self.stdout.eof
            && self.stdout.head == expected
            && self.stdout.tail.is_empty()
            && self.stderr.eof
            && self.stderr.head.is_empty()
            && self.stderr.tail.is_empty()
    }
}
#[cfg(test)]
mod tests;
