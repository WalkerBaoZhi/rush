//! 管道背压不能阻止独立 Agent 处理 SIGINT 和任务截止时间。
use std::io::{self, Write};
use std::os::unix::fs::{FileTypeExt, OpenOptionsExt};
use std::time::Instant;
use tokio::io::AsyncWriteExt;
use tokio::net::unix::pipe::{OpenOptions, Sender};
use tokio::runtime::Runtime;
use tokio::signal::unix::{Signal, SignalKind, signal};

// 2>&1 时，报告取消或超时也不能重新阻塞在已满的输出管道。
pub(super) fn stderr() -> io::Result<Box<dyn Write>> {
    let path = "/proc/self/fd/2";
    if !std::fs::metadata(path)?.file_type().is_fifo() {
        return Ok(Box::new(io::stderr()));
    }
    Ok(Box::new(
        std::fs::OpenOptions::new()
            .write(true)
            .custom_flags(nix::libc::O_NONBLOCK)
            .open(path)?,
    ))
}

pub(super) fn stdout(runtime: &Runtime, deadline: Instant) -> io::Result<Box<dyn Write + '_>> {
    let path = "/proc/self/fd/1";
    if !std::fs::metadata(path)?.file_type().is_fifo() {
        return Ok(Box::new(io::stdout()));
    }
    // dup 共享文件状态标志。重新打开管道，避免给父进程或其他写端设置 O_NONBLOCK。
    let _guard = runtime.enter();
    Ok(Box::new(Pipe {
        runtime,
        fd: OpenOptions::new().open_sender(path)?,
        interrupt: signal(SignalKind::interrupt())?,
        deadline,
        pending: Vec::new(),
    }))
}

struct Pipe<'a> {
    runtime: &'a Runtime,
    fd: Sender,
    interrupt: Signal,
    deadline: Instant,
    pending: Vec<u8>,
}

impl Write for Pipe<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        // execute 在每个有界文本事件结束时立即 flush。
        self.pending.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.runtime.block_on(async {
            // 写入 future 持有短写进度，只在任务终止时放弃剩余字节。
            tokio::select! {
                biased;
                _ = self.interrupt.recv() => return Err(io::ErrorKind::Interrupted.into()),
                _ = tokio::time::sleep_until(self.deadline.into()) => return Err(io::ErrorKind::TimedOut.into()),
                result = self.fd.write_all(&self.pending) => result?,
            }
            self.pending.clear();
            Ok(())
        })
    }
}
