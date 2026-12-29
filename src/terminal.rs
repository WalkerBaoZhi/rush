use nix::errno::Errno;
use nix::sys::signal::{self, SaFlags, SigAction, SigHandler, SigSet, Signal::*};
use nix::sys::termios::{SetArg::TCSANOW, Termios, tcgetattr, tcsetattr};
use nix::unistd::{Pid, getpgrp, getpid, setpgid, tcgetpgrp, tcsetpgrp};
use std::io::stdin;
use std::sync::atomic::{AtomicBool, Ordering};

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

extern "C" fn interrupt(_: i32) {
    INTERRUPTED.store(true, Ordering::Relaxed);
}

pub fn interrupted() -> bool {
    INTERRUPTED.swap(false, Ordering::Relaxed)
}

pub fn catch_interrupt() -> nix::Result<()> {
    let action = SigAction::new(
        SigHandler::Handler(interrupt),
        SaFlags::empty(),
        SigSet::empty(),
    );
    // SAFETY: 处理函数只写原子标志。
    unsafe {
        signal::sigaction(SIGINT, &action)?;
    }
    Ok(())
}

pub fn signals(child: bool) -> nix::Result<()> {
    for sig in [SIGINT, SIGQUIT, SIGTSTP, SIGTTIN, SIGTTOU, SIGPIPE] {
        let handler = if child {
            SigHandler::SigDfl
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
    signals(false)?;
    if getpgrp() != getpid() {
        setpgid(getpid(), getpid())?;
        tcsetpgrp(stdin(), getpgrp())?;
    }
    Ok(true)
}

// 从交出终端起，正常返回和所有错误路径都必须恢复 Shell 的前台组和终端模式。
pub struct Foreground(Termios);

impl Foreground {
    pub fn save() -> nix::Result<Self> {
        tcgetattr(stdin()).map(Self)
    }

    pub fn give(group: Pid, modes: Option<&Termios>) -> nix::Result<Self> {
        let saved = Self::save()?;
        tcsetpgrp(stdin(), group)?;
        if let Some(modes) = modes {
            tcsetattr(stdin(), TCSANOW, modes)?;
        }
        Ok(saved)
    }
}

impl Drop for Foreground {
    fn drop(&mut self) {
        if let Err(e) = tcsetpgrp(stdin(), getpgrp()) {
            eprintln!("rush: 恢复前台进程组: {e}");
        }
        if let Err(e) = tcsetattr(stdin(), TCSANOW, &self.0) {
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
    pub fn install() -> nix::Result<Self> {
        let mut guard = Self(Vec::new());
        stopped();
        for (sig, handler) in [
            (SIGINT, interrupt as extern "C" fn(i32)),
            (SIGTSTP, stop_capture),
        ] {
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
