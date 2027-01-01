use nix::errno::Errno;
use nix::sys::signal::{self, SaFlags, SigAction, SigHandler, SigSet, Signal::*};
use nix::sys::termios::{SetArg::TCSANOW, Termios, tcgetattr, tcsetattr};
use nix::unistd::{Pid, getpgrp, getpid, setpgid, tcgetpgrp, tcsetpgrp};
use std::io::stdin;
use std::os::fd::{AsFd, OwnedFd};
use std::sync::OnceLock;

// 块内 stdin 可被替换，作业控制始终使用原终端。
static TTY: OnceLock<OwnedFd> = OnceLock::new();
pub fn tty() -> nix::Result<&'static OwnedFd> {
    TTY.get().ok_or(Errno::ENOTTY)
}

use std::sync::atomic::{AtomicBool, Ordering};

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

extern "C" fn interrupt(_: i32) {
    INTERRUPTED.store(true, Ordering::Relaxed);
}

static CLOSING: AtomicBool = AtomicBool::new(false);
extern "C" fn close_session(_: i32) {
    CLOSING.store(true, Ordering::Relaxed);
}
pub fn closing() -> bool {
    CLOSING.load(Ordering::Relaxed)
}

pub fn subreaper() -> nix::Result<()> {
    tolerate(nix::sys::prctl::set_child_subreaper(true))
}

fn tolerate(result: nix::Result<()>) -> nix::Result<()> {
    match result {
        Err(Errno::EPERM | Errno::EINVAL | Errno::ENOSYS | Errno::EACCES) => Ok(()),
        other => other,
    }
}

#[test]
fn restricted_subreaper() {
    use Errno::*;
    for e in [EPERM, EINVAL, ENOSYS, EACCES] {
        assert_eq!(tolerate(Err(e)), Ok(()));
    }
    assert_eq!(tolerate(Err(EIO)), Err(EIO));
}

pub fn interrupt_pending() -> bool {
    closing() || INTERRUPTED.load(Ordering::Relaxed)
}

pub fn interrupted() -> bool {
    closing() || INTERRUPTED.swap(false, Ordering::Relaxed)
}

pub fn catch_interrupt() -> nix::Result<SigAction> {
    let action = SigAction::new(
        SigHandler::Handler(interrupt),
        SaFlags::empty(),
        SigSet::empty(),
    );
    // SAFETY: 处理函数只写原子标志。
    unsafe { signal::sigaction(SIGINT, &action) }
}

pub fn signals(child: bool) -> nix::Result<()> {
    for sig in [
        SIGINT, SIGQUIT, SIGTSTP, SIGTTIN, SIGTTOU, SIGPIPE, SIGHUP, SIGTERM,
    ] {
        let handler = if child {
            SigHandler::SigDfl
        } else if matches!(sig, SIGHUP | SIGTERM) {
            SigHandler::Handler(close_session)
        } else if sig == SIGINT {
            SigHandler::Handler(interrupt)
        } else {
            SigHandler::SigIgn
        };
        let action = SigAction::new(handler, SaFlags::empty(), SigSet::empty());
        // SAFETY: 唯一的处理函数只写无锁原子标志，不分配内存或调用 I/O。
        unsafe {
            signal::sigaction(sig, &action)?;
        }
    }
    Ok(())
}

pub fn init() -> nix::Result<bool> {
    match tcgetpgrp(stdin()) {
        Err(Errno::ENOTTY) => return Ok(false),
        Err(e) => return Err(e),
        Ok(group) if group != getpgrp() => return Err(Errno::EPERM),
        _ => {}
    }
    subreaper()?;
    signals(false)?;
    if getpgrp() != getpid() {
        setpgid(getpid(), getpid())?;
        tcsetpgrp(stdin(), getpgrp())?;
    }
    let fd = stdin()
        .as_fd()
        .try_clone_to_owned()
        .map_err(|e| Errno::from_raw(e.raw_os_error().unwrap_or(nix::libc::EIO)))?;
    TTY.set(fd).map_err(|_| Errno::EALREADY)?;
    Ok(true)
}

// 从交出终端起，正常返回和所有错误路径都必须恢复 Shell 的前台组和终端模式。
pub struct Foreground(Termios, &'static OwnedFd);

impl Foreground {
    pub fn save() -> nix::Result<Self> {
        let fd = tty()?;
        Ok(Self(tcgetattr(fd)?, fd))
    }

    pub fn give(group: Pid, modes: Option<&Termios>) -> nix::Result<Self> {
        let saved = Self::save()?;
        tcsetpgrp(saved.1, group)?;
        if let Some(modes) = modes {
            tcsetattr(saved.1, TCSANOW, modes)?;
        }
        Ok(saved)
    }
}

impl Drop for Foreground {
    fn drop(&mut self) {
        if let Err(e) = tcsetpgrp(self.1, getpgrp()) {
            eprintln!("rush: 恢复前台进程组: {e}");
        }
        if let Err(e) = tcsetattr(self.1, TCSANOW, &self.0) {
            eprintln!("rush: 恢复终端属性: {e}");
        }
    }
}

static STOP: AtomicBool = AtomicBool::new(false);
extern "C" fn stop_capture(_: i32) {
    STOP.store(true, Ordering::Relaxed);
}
pub fn stopped() -> bool {
    STOP.swap(false, Ordering::Relaxed)
}

pub struct CaptureSignals(Vec<(signal::Signal, SigAction)>);
impl CaptureSignals {
    pub fn install(nested: bool) -> nix::Result<Self> {
        let mut guard = Self(Vec::new());
        stopped();
        for (sig, handler) in [
            (SIGINT, interrupt as extern "C" fn(i32)),
            (SIGTSTP, stop_capture),
            (SIGHUP, interrupt),
            (SIGTERM, interrupt),
        ] {
            if !nested && matches!(sig, SIGHUP | SIGTERM) {
                continue;
            }
            let action = SigAction::new(
                SigHandler::Handler(handler),
                SaFlags::empty(),
                SigSet::empty(),
            );
            // SAFETY: 单线程安装，仅写原子标志。
            guard
                .0
                .push((sig, unsafe { signal::sigaction(sig, &action)? }));
        }
        Ok(guard)
    }
}
impl Drop for CaptureSignals {
    fn drop(&mut self) {
        for (sig, action) in &self.0 {
            // SAFETY: 恢复同一信号先前的处理方式。
            if let Err(e) = unsafe { signal::sigaction(*sig, action) } {
                eprintln!("rush: 恢复信号: {e}")
            }
        }
    }
}
