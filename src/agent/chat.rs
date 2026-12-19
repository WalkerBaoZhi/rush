//! 仅独立的 -a 进程创建运行时。该路径不会再进入 Shell 的 fork 执行器。
use super::{Event, Provider, config::Config, sse::Decoder};
use reqwest::{Client, ClientBuilder, StatusCode, header};
use std::io::{self, Write};
use std::time::Duration;
use tokio::runtime::{Builder, Runtime};
use tokio::signal::unix::{Signal, SignalKind, signal};

pub(super) struct Limits {
    pub connect: Duration,
    pub idle: Duration,
    pub total: Duration,
}

pub(super) const LIMITS: Limits = Limits {
    connect: Duration::from_secs(10),
    idle: Duration::from_secs(30),
    total: Duration::from_secs(180),
};

pub(super) struct Chat {
    config: Config,
    client: Client,
    runtime: Option<Runtime>,
    interrupt: Signal,
}

fn network(error: reqwest::Error) -> io::Error {
    if error.is_timeout() {
        io::ErrorKind::TimedOut.into()
    } else {
        io::ErrorKind::Other.into()
    }
}

impl Chat {
    pub(super) fn new(config: Config, builder: ClientBuilder, limits: &Limits) -> io::Result<Self> {
        let runtime = Builder::new_current_thread().enable_all().build()?;
        let guard = runtime.enter();
        let interrupt = signal(SignalKind::interrupt())?;
        let client = builder
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(limits.connect)
            .read_timeout(limits.idle)
            .timeout(limits.total)
            .build()
            .map_err(network)?;
        drop(guard);
        Ok(Self {
            config,
            client,
            runtime: Some(runtime),
            interrupt,
        })
    }

    fn wait<T>(&mut self, request: impl Future<Output = reqwest::Result<T>>) -> io::Result<T> {
        self.runtime
            .as_ref()
            .ok_or(io::ErrorKind::BrokenPipe)?
            .block_on(async {
                tokio::select! {
                    biased;
                    _ = self.interrupt.recv() => Err(io::ErrorKind::Interrupted.into()),
                    result = request => result.map_err(network),
                }
            })
    }

    fn url(&self) -> io::Result<reqwest::Url> {
        let base = self.config.base_url.to_string();
        let base = base.trim_end_matches('/');
        let suffix = "/chat/completions";
        let raw = format!("{}{suffix}", base.strip_suffix(suffix).unwrap_or(base));
        let url = reqwest::Url::parse(&raw).map_err(|_| io::ErrorKind::InvalidInput)?;
        // 两种 URL 解析器对非常规数字主机名的解释可能不同。
        let host = self
            .config
            .base_url
            .host()
            .ok_or(io::ErrorKind::InvalidInput)?;
        // 方括号内的 IPv6 已在配置层验证，URL 会规范化零段。
        if !host.starts_with('[') && !url.host_str().is_some_and(|h| h.eq_ignore_ascii_case(host)) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Ok(url)
    }
}

impl Drop for Chat {
    fn drop(&mut self) {
        // 系统 DNS 在阻塞线程上执行，取消后不等待解析器返回。
        // 当前任务是此进程的唯一入口，退出后不会复用这些线程。
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

impl Provider for Chat {
    fn stream(
        &mut self,
        task: &str,
    ) -> io::Result<Box<dyn Iterator<Item = io::Result<Event>> + '_>> {
        let url = self.url()?;
        writeln!(
            std::io::stderr(),
            "rush: 请求模型端点 {}",
            url.origin().ascii_serialization()
        )?;
        let mut request = self
            .client
            .post(url)
            .header(header::ACCEPT, "text/event-stream")
            .json(&serde_json::json!({
                "model": self.config.model, "stream": true,
                "messages": [{"role": "user", "content": task}]
            }));
        if let Some(key) = &self.config.api_key {
            request = request.bearer_auth(key);
        }
        // send 创建超时计时器，必须在运行时内调用。
        let mut response = self.wait(async { request.send().await })?;
        let mime = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|h| h.to_str().ok())
            .and_then(|s| s.split(';').next());
        if response.status() != StatusCode::OK
            || !mime.is_some_and(|s| s.trim().eq_ignore_ascii_case("text/event-stream"))
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut decoder = Decoder::default();
        let mut bytes = None;
        Ok(Box::new(std::iter::from_fn(move || {
            loop {
                if let Some(chunk) = &mut bytes {
                    for byte in chunk {
                        match decoder.push(byte) {
                            Ok(None) => {}
                            other => return other.transpose(),
                        }
                    }
                }
                match self.wait(response.chunk()) {
                    Ok(Some(chunk)) => bytes = Some(chunk.into_iter()),
                    Ok(None) => return None,
                    Err(e) => return Some(Err(e)),
                }
            }
        })))
    }
}
