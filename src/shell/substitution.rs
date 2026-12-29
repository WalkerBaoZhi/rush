//! 最外层拥有进程组。嵌套解释器留在组内，取消时一次覆盖整棵受管子树。
use super::*;
use crate::{parser::Redirect, word::glob::Error};
use nix::{
    errno::Errno,
    fcntl::{FcntlArg, OFlag, fcntl},
    poll::{PollFd, PollFlags, poll},
    sys::{
        signal::{Signal::*, kill, killpg},
        wait::{Id, WaitPidFlag as F, WaitStatus as W, waitid, waitpid},
    },
    unistd::{dup2_stdin, dup2_stdout},
};
use std::{
    io::IsTerminal,
    os::fd::AsFd,
    os::unix::ffi::OsStringExt,
    time::{Duration, Instant},
};

const LIMIT: usize = 4 * 1024 * 1024;
fn failure(e: impl std::fmt::Display) -> Error {
    Error(1, format!("命令替换: {e}"))
}

impl Session {
    pub(super) fn substitute(
        &mut self,
        cmd: &mut SimpleCommand,
        total: &mut usize,
    ) -> Result<u8, Error> {
        if cmd.words.first().and_then(crate::word::Word::bare) == Some(b"alias")
            && cmd.words.iter().any(crate::word::Word::has_substitution)
        {
            return Err("别名定义不支持命令替换".into());
        }
        let mut last = 0;
        let paths = cmd.redirects.iter_mut().filter_map(|r| match r {
            Redirect::Read(path) | Redirect::Write { path, .. } => Some(path),
            _ => None,
        });
        let status = self.status;
        let mut overlay = None;
        let count = cmd.assignments.len();
        for (i, word) in cmd
            .assignments
            .iter_mut()
            .chain(&mut cmd.words)
            .chain(paths)
            .enumerate()
        {
            if i == count {
                overlay = None;
            }
            word.select(status, overlay.as_ref().unwrap_or(&self.environment));
            word.substitute(|list| {
                let (data, code) = self.capture(list, total, overlay.as_ref())?;
                last = code;
                Ok(OsString::from_vec(data))
            })?;
            // 只有后续前缀赋值可见临时值，普通参数和重定向使用原环境。
            if i + 1 < count {
                let env = overlay.get_or_insert_with(|| self.environment.clone());
                let bytes = word.clone().assignment_value(status, env)?;
                let (name, value) =
                    command::split_assignment(bytes.as_bytes()).ok_or("无效赋值")?;
                env.set(name, value, false)?;
            }
        }
        Ok(last)
    }

    pub(super) fn values(
        &mut self,
        mut words: Vec<crate::word::Word>,
    ) -> Result<Vec<OsString>, Error> {
        let mut total = 0;
        let mut values = Vec::new();
        for word in &mut words {
            word.select(self.status, &self.environment);
            word.substitute(|list| {
                self.capture(list, &mut total, None)
                    .map(|(data, _)| OsString::from_vec(data))
            })?;
        }
        for word in words {
            values.extend(word.fields(self.status, &self.environment)?);
        }
        Ok(values)
    }
    fn capture(
        &mut self,
        list: Vec<parser::Pipeline>,
        total: &mut usize,
        overlay: Option<&Environment>,
    ) -> Result<(Vec<u8>, u8), Error> {
        let owner = !self.capturing;
        let _tty = if self.jobs.tty {
            Some(terminal::Foreground::save().map_err(failure)?)
        } else {
            None
        };
        let _signals = terminal::CaptureSignals::install(self.nested && owner).map_err(failure)?;
        let (mut reader, writer) = io::pipe().map_err(failure)?;
        let (mut report, mut notify) = io::pipe().map_err(failure)?;
        for fd in [&reader, &report] {
            fcntl(fd, FcntlArg::F_SETFL(OFlag::O_NONBLOCK)).map_err(failure)?;
        }
        // SAFETY: 与普通管道相同的单线程 fork 前提，子进程只通过 _exit 退出。
        let pid = match unsafe { fork() }.map_err(failure)? {
            ForkResult::Parent { child } => child,
            ForkResult::Child => {
                drop(reader);
                drop(report);
                let run = (|| -> io::Result<u8> {
                    if owner {
                        setpgid(Pid::from_raw(0), Pid::from_raw(0))?;
                    }
                    terminal::signals(true)?;
                    if io::stdin().is_terminal() {
                        dup2_stdin(std::fs::File::open("/dev/null")?)?;
                    }
                    dup2_stdout(&writer)?;
                    drop(writer);
                    if let Some(env) = overlay {
                        self.environment = env.clone();
                    }
                    self.capturing = true;
                    self.depth = 0;
                    // 继承的 Jobs 析构会向父 Shell 的作业发送 HUP，必须跳过。
                    std::mem::forget(std::mem::take(&mut self.jobs));
                    let outcome = self.execute(Ok(list));
                    Ok(self.fatal.unwrap_or(match outcome {
                        Outcome::Interrupted | Outcome::Stopped => self.status,
                        Outcome::SyntaxError => 2,
                        _ => 0,
                    }))
                })();
                let fatal = run.unwrap_or_else(|e| {
                    eprintln!("rush: 命令替换: {e}");
                    1
                });
                // 独立通道区分主动 exit 130 与信号取消。
                if let Err(e) = notify.write_all(&[fatal]) {
                    eprintln!("rush: 替换状态: {e}");
                }
                // SAFETY: 不运行继承的父会话析构。
                unsafe { nix::libc::_exit(self.status.into()) }
            }
        };
        drop(writer);
        drop(notify);
        let mut grouped = false;
        let result = (|| {
            if owner {
                setpgid(pid, pid).map_err(failure)?;
                grouped = true;
            }
            let (data, status) = collect(pid, &mut reader, total)?;
            let mut code = [0];
            match report.read(&mut code).map_err(failure)? {
                1 if code[0] == 0 => Ok((data, status)),
                1 => Err(Error(code[0], "命令替换中止".into())),
                _ => Err(failure("缺少退出状态")),
            }
        })();
        drop(reader);
        // waitid(WNOWAIT) 保留组长，最后一次发信号后才允许复用 PID。
        if result.is_err() {
            let send = |sig| {
                let sent = if grouped {
                    killpg(pid, sig)
                } else {
                    kill(pid, sig)
                };
                if let Err(e) = sent
                    && e != Errno::ESRCH
                {
                    eprintln!("rush: 清理替换: {e}")
                }
            };
            send(SIGTERM);
            send(SIGCONT);
            std::thread::sleep(Duration::from_millis(80));
            send(SIGKILL);
        }
        loop {
            match waitpid(pid, None) {
                Err(Errno::EINTR) => continue,
                Err(e) => {
                    if result.is_ok() {
                        return Err(failure(e));
                    }
                    eprintln!("rush: 回收替换: {e}");
                    break;
                }
                Ok(_) => break,
            }
        }
        if grouped && result.is_err() {
            // 组长退出后，同组后代由最近的子收割器接管。
            while matches!(
                waitpid(Pid::from_raw(-pid.as_raw()), None),
                Ok(_) | Err(Errno::EINTR)
            ) {}
        }
        result
    }
}

fn collect(
    pid: Pid,
    reader: &mut io::PipeReader,
    total: &mut usize,
) -> Result<(Vec<u8>, u8), Error> {
    let mut data = Vec::new();
    let mut eof = false;
    let mut exited = None;
    let mut buf = [0; 16384];
    loop {
        if terminal::interrupted() {
            return Err(Error(130, String::new()));
        }
        if terminal::stopped() {
            return Err(Error(128 + SIGTSTP as u8, String::new()));
        }
        let flags = F::WEXITED | F::WSTOPPED | F::WNOHANG | F::WNOWAIT;
        match waitid(Id::Pid(pid), flags) {
            Ok(W::Exited(_, status)) => {
                if eof {
                    while data.last() == Some(&b'\n') {
                        data.pop();
                    }
                    return Ok((data, status as u8));
                }
                if exited.get_or_insert_with(Instant::now).elapsed() > Duration::from_millis(150) {
                    return Err(failure("组长退出后仍有写端"));
                }
            }
            Ok(W::Signaled(_, sig, _)) => {
                return Err(Error(128 + sig as u8, format!("命令替换收到 {sig}")));
            }
            Ok(W::Stopped(..)) => return Err(failure("组长停止")),
            Err(Errno::EINTR) => continue,
            Err(e) => return Err(failure(e)),
            _ => {}
        }
        if !eof {
            match reader.read(&mut buf) {
                Ok(0) => {
                    eof = true;
                    continue;
                }
                Ok(n) => {
                    *total += n;
                    if data.len() + n > LIMIT || *total > 2 * LIMIT {
                        return Err(failure("超过单次 4 MiB 或累计 8 MiB"));
                    }
                    if buf[..n].contains(&0) {
                        return Err(failure("输出含 NUL"));
                    }
                    data.extend_from_slice(&buf[..n]);
                    continue;
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(failure(e)),
            }
        }
        let mut fds = [PollFd::new(reader.as_fd(), PollFlags::POLLIN)];
        match poll(if eof { &mut [] } else { &mut fds[..] }, 10u16) {
            Ok(_) | Err(Errno::EINTR) => {}
            Err(e) => return Err(failure(e)),
        }
    }
}
