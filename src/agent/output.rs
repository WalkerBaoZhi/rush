//! 显式 Agent 的可等待输出。不能更改父进程共享的文件状态标志或终端属性。
use nix::libc;
use socket2::Socket;
use std::fs::{File, OpenOptions};
use std::io::{self, IsTerminal, Write};
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
use std::time::{Duration, Instant};
use tokio::runtime::Runtime;
use tokio::signal::unix::{Signal, SignalKind, signal};

enum Stream {
    Device(File),
    Socket(Socket),
}

impl Stream {
    async fn send_all(&mut self, mut bytes: &[u8]) -> io::Result<()> {
        // PTY 的可写通知不保证下一次写入成功。仅在实际背压时短暂退避，
        // 让运行时继续处理信号与截止时间，不改共享 fd 的状态或启动阻塞线程。
        let mut delay = Duration::from_millis(1);
        while !bytes.is_empty() {
            match self.write(bytes) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(n) => {
                    bytes = &bytes[n..];
                    delay = Duration::from_millis(1);
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    tokio::time::sleep(delay).await;
                    delay = (delay * 2).min(Duration::from_millis(16));
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => tokio::task::yield_now().await,
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    fn open(stdio: &impl AsFd) -> io::Result<Option<Self>> {
        let fd = stdio.as_fd();
        let path = format!("/proc/self/fd/{}", fd.as_raw_fd());
        let meta = std::fs::metadata(&path)?;
        if meta.file_type().is_socket() {
            // socket 不能通过 procfs 重新打开。只在每次 send 时指定非阻塞。
            return Ok(Some(Self::Socket(Socket::from(fd.try_clone_to_owned()?))));
        }
        if !meta.file_type().is_fifo() && !fd.is_terminal() {
            return Ok(None);
        }
        // 重新打开 ptmx 会分配另一对 PTY，不能把输出送到错误的终端。
        if meta.rdev() == libc::makedev(5, 2) {
            return Err(io::Error::other("不支持向 PTY 主端输出"));
        }
        let file = OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
            .open(path)?;
        Ok(Some(Self::Device(file)))
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Device(file) => file.write(buf),
            Self::Socket(socket) => {
                socket.send_with_flags(buf, libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL)
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

// 2>&1 时最终诊断同样不能阻塞。
pub(super) fn stderr() -> io::Result<Box<dyn Write>> {
    match Stream::open(&io::stderr())? {
        Some(stream) => Ok(Box::new(stream)),
        None => Ok(Box::new(io::stderr())),
    }
}

pub(super) fn stdout(runtime: &Runtime, deadline: Instant) -> io::Result<Box<dyn Write + '_>> {
    let Some(stream) = Stream::open(&io::stdout())? else {
        return Ok(Box::new(io::stdout()));
    };
    let _guard = runtime.enter();
    Ok(Box::new(Output {
        runtime,
        stream,
        interrupt: signal(SignalKind::interrupt())?,
        deadline,
        pending: Vec::new(),
    }))
}

struct Output<'a> {
    runtime: &'a Runtime,
    stream: Stream,
    interrupt: Signal,
    deadline: Instant,
    pending: Vec<u8>,
}

impl Write for Output<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        // execute 在每个有界文本事件结束时立即 flush。
        self.pending.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.runtime.block_on(async {
            tokio::select! {
                biased;
                _ = self.interrupt.recv() => return Err(io::ErrorKind::Interrupted.into()),
                _ = tokio::time::sleep_until(self.deadline.into()) => return Err(io::ErrorKind::TimedOut.into()),
                result = self.stream.send_all(&self.pending) => result?,
            }
            self.pending.clear();
            Ok(())
        })
    }
}

// 工具轮次可能一直没有输出。零超时探测可在下一次副作用之前发现读端消失。
pub(super) fn closed() -> bool {
    use nix::poll::{PollFd, PollFlags, poll};
    let out = io::stdout();
    let mut fds = [PollFd::new(out.as_fd(), PollFlags::empty())];
    poll(&mut fds, 0u8).is_ok_and(|n| n > 0)
}

pub(super) async fn wait_closed() {
    while !closed() {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}
