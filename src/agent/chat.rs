//! 仅独立前台进程创建运行时。该路径不会再进入 Shell 的 fork 执行器。
use super::{Event, Provider, config::Config, sse::Decoder};
use reqwest::{Client, ClientBuilder, StatusCode, header};
use std::io::{self, Write};
use std::time::Duration;
use tokio::runtime::Runtime;
use tokio::signal::unix::{Signal, SignalKind, signal};

pub(super) const CONTEXT: usize = 128 * 1024;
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

pub(super) enum Escape {
    Disabled,
    // 跨响应头和各流式分块保留 Esc 判定窗口与 EOF 状态。
    Listening(std::pin::Pin<Box<dyn Future<Output = io::Result<()>>>>),
    Cancelled,
}

pub(super) struct Chat<'a> {
    config: Config,
    client: Client,
    runtime: &'a Runtime,
    pub(super) deadline: Option<std::time::Instant>,
    interrupt: Signal,
    pub(super) escape: Escape,
}

fn network(error: reqwest::Error) -> io::Error {
    if error.is_timeout() {
        io::ErrorKind::TimedOut.into()
    } else {
        io::ErrorKind::Other.into()
    }
}

pub(super) fn client(builder: ClientBuilder, limits: &Limits) -> io::Result<Client> {
    builder
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(limits.connect)
        .read_timeout(limits.idle)
        .timeout(limits.total)
        .build()
        .map_err(network)
}

pub(super) enum Endpoint {
    Chat,
    Models,
}

pub(super) fn endpoint_url(config: &Config, endpoint: Endpoint) -> io::Result<reqwest::Url> {
    let base = config.base_url.to_string();
    let base = base.trim_end_matches('/');
    let base = base.strip_suffix("/chat/completions").unwrap_or(base);
    let raw = match endpoint {
        Endpoint::Models => format!("{}/models", base.strip_suffix("/models").unwrap_or(base)),
        Endpoint::Chat => format!("{base}/chat/completions"),
    };
    let url = reqwest::Url::parse(&raw).map_err(|_| io::ErrorKind::InvalidInput)?;
    // 两种 URL 解析器对非常规数字主机名的解释可能不同。
    let host = config.base_url.host().ok_or(io::ErrorKind::InvalidInput)?;
    // 方括号内的 IPv6 已在配置层验证，URL 会规范化零段。
    if !host.starts_with('[') && !url.host_str().is_some_and(|h| h.eq_ignore_ascii_case(host)) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(url)
}

impl<'a> Chat<'a> {
    pub(super) fn new(
        runtime: &'a Runtime,
        config: Config,
        builder: ClientBuilder,
        limits: &Limits,
    ) -> io::Result<Self> {
        let guard = runtime.enter();
        let interrupt = signal(SignalKind::interrupt())?;
        let client = client(builder, limits)?;
        drop(guard);
        Ok(Self {
            config,
            client,
            runtime,
            deadline: None,
            interrupt,
            escape: Escape::Disabled,
        })
    }

    fn wait<T>(&mut self, request: impl Future<Output = reqwest::Result<T>>) -> io::Result<T> {
        self.runtime.block_on(async {
            tokio::select! {
                biased;
                _ = self.interrupt.recv() => Err(io::ErrorKind::Interrupted.into()),
                key = async {
                    match &mut self.escape {
                        Escape::Listening(listener) => listener.await,
                        _ => std::future::pending().await,
                    }
                } => {
                    key?;
                    self.escape = Escape::Cancelled;
                    Err(io::ErrorKind::Interrupted.into())
                },
                _ = super::output::wait_closed() => Err(io::ErrorKind::BrokenPipe.into()),
                result = request => result.map_err(network),
            }
        })
    }

    fn send(
        &mut self,
        body: serde_json::Value,
        deadline: Option<std::time::Instant>,
    ) -> io::Result<reqwest::Response> {
        if serde_json::to_vec(&body["messages"])?.len() > CONTEXT
            || self.contains_key(&body.to_string())
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let url = endpoint_url(&self.config, Endpoint::Chat)?;
        writeln!(
            super::output::stderr()?,
            "rush: 请求模型端点 {}",
            url.scheme()
        )?;
        let mut request = self
            .client
            .post(url)
            .header(header::ACCEPT, "text/event-stream")
            .json(&body);
        if let Some(key) = &self.config.api_key {
            request = request.bearer_auth(key);
        }
        if let Some(limit) = deadline.or(self.deadline) {
            let left = limit
                .checked_duration_since(std::time::Instant::now())
                .filter(|d| !d.is_zero())
                .ok_or(io::ErrorKind::TimedOut)?;
            request = request.timeout(left);
        }
        if super::stale_job() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        // send 创建超时计时器，必须在运行时内调用。
        let mut response = self.wait(async { request.send().await })?;
        if matches!(response.status().as_u16(), 400 | 422) {
            // Only structured, feature-specific protocol errors count. Never inspect prose.
            let mut bytes = Vec::new();
            while let Some(chunk) = self.wait(response.chunk())? {
                if chunk.len() > 8192 - bytes.len() {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                bytes.extend_from_slice(&chunk);
            }
            if let Some(index) = unsupported(&bytes) {
                super::OBSERVED.set(super::UNSUPPORTED + index)
            }
            return Err(io::ErrorKind::InvalidData.into());
        }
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
        Ok(response)
    }

    pub(super) fn endpoint(&self) -> io::Result<String> {
        Ok(endpoint_url(&self.config, Endpoint::Chat)?.to_string())
    }

    pub(super) fn contains_key(&self, text: &str) -> bool {
        self.config
            .api_key
            .as_ref()
            .is_some_and(|key| text.contains(key))
    }

    pub(super) fn round(
        &mut self,
        messages: &[serde_json::Value],
        tools: &serde_json::Value,
        deadline: std::time::Instant,
        stdout: Option<&mut dyn io::Write>,
    ) -> io::Result<super::wire::Round> {
        let mut body =
            serde_json::json!({"model":self.config.model,"messages":messages,"stream":true});
        if !tools.is_null() {
            body["tools"] = tools.clone();
        }
        let mut response = self.send(body, Some(deadline))?;
        let mut decoder = super::wire::Decoder::default();
        // 工具调用可能晚于正文，只有无工具请求允许逐事件写出。
        let mut stdout = stdout.filter(|_| tools.is_null());
        while let Some(chunk) = self.wait(response.chunk())? {
            if std::time::Instant::now() >= deadline {
                return Err(io::ErrorKind::TimedOut.into());
            }
            for line in chunk.split_inclusive(|b| *b == b'\n') {
                decoder.push(line).map_err(|_| io::ErrorKind::InvalidData)?;
                if let (Some(out), Some(text)) = (stdout.as_mut(), decoder.streaming_text())
                    && !text.is_empty()
                {
                    if self.contains_key(text) {
                        return Err(io::ErrorKind::InvalidData.into());
                    }
                    let end = text.len() - self.key_tail(text);
                    super::write_text(out, &text[..end])?;
                    text.drain(..end);
                }
            }
            if (stdout.is_some() || !tools.is_null()) && decoder.text_done() {
                break;
            }
        }
        // 正常结束后由调用方输出剩余尾部，失败时丢弃。
        decoder
            .finish()
            .map_err(|_| io::ErrorKind::InvalidData.into())
    }

    fn key_tail(&self, pending: &str) -> usize {
        let key = self
            .config
            .api_key
            .as_deref()
            .unwrap_or_default()
            .as_bytes();
        (1..=key.len().min(pending.len()))
            .rev()
            .find(|&n| pending.as_bytes().ends_with(&key[..n]))
            .unwrap_or(0)
    }
}

impl Provider for Chat<'_> {
    fn stream(
        &mut self,
        task: &str,
    ) -> io::Result<Box<dyn Iterator<Item = io::Result<Event>> + '_>> {
        let response = self.send(
            serde_json::json!({
                "model":self.config.model,"stream":true,
                "messages":[{"role":"user","content":task}]
            }),
            None,
        )?;
        Ok(Box::new(self.events(response)))
    }
}

impl Chat<'_> {
    pub(super) fn events(
        &mut self,
        mut response: reqwest::Response,
    ) -> impl Iterator<Item = io::Result<Event>> + '_ {
        let mut decoder = Decoder::default();
        let mut remaining = super::wire::TOTAL;
        let mut bytes = None;
        // SSE 事件可在凭据的任意位置分段。只暂存与凭据前缀匹配的尾部。
        let mut pending = String::new();
        enum State {
            Reading,
            PendingDone,
            Finished,
        }
        let mut state = State::Reading;
        std::iter::from_fn(move || {
            loop {
                match state {
                    State::Finished => return None,
                    State::PendingDone => {
                        state = State::Finished;
                        return Some(Ok(Event::Done));
                    }
                    State::Reading => {}
                }
                if let Some(chunk) = &mut bytes {
                    for byte in chunk {
                        match decoder.push(byte) {
                            Ok(None) => {}
                            Ok(Some(Event::Text(text))) if self.config.api_key.is_some() => {
                                pending.push_str(&text);
                                if self.contains_key(&pending) {
                                    return Some(Err(io::ErrorKind::InvalidData.into()));
                                }
                                let keep = self.key_tail(&pending);
                                let tail = pending.split_off(pending.len() - keep);
                                let output = std::mem::replace(&mut pending, tail);
                                if !output.is_empty() {
                                    return Some(Ok(Event::Text(output)));
                                }
                            }
                            Ok(Some(Event::Done)) => {
                                if pending.is_empty() {
                                    state = State::Finished;
                                    return Some(Ok(Event::Done));
                                }
                                state = State::PendingDone;
                                return Some(Ok(Event::Text(std::mem::take(&mut pending))));
                            }
                            other => return other.transpose(),
                        }
                    }
                }
                match self.wait(response.chunk()) {
                    Ok(Some(chunk)) => {
                        if chunk.len() > remaining {
                            return Some(Err(io::ErrorKind::InvalidData.into()));
                        }
                        remaining -= chunk.len();
                        bytes = Some(chunk.into_iter())
                    }
                    Ok(None) => return None,
                    Err(e) => return Some(Err(e)),
                }
            }
        })
    }
}

fn unsupported(body: &[u8]) -> Option<u8> {
    #[derive(serde::Deserialize)]
    struct Response {
        error: ProtocolError,
    }
    #[derive(serde::Deserialize)]
    struct ProtocolError {
        code: String,
        param: Option<String>,
    }
    let Response { error } = serde_json::from_slice(body).ok()?;
    let code = error.code.as_str();
    let feature = match code {
        "unsupported_parameter" | "unsupported_feature" | "unsupported_capability" => {
            error.param.as_deref()?
        }
        _ => code
            .strip_prefix("unsupported_")
            .or_else(|| code.strip_suffix("_not_supported"))?,
    };
    Some(match feature {
        "chat" => 0,
        "stream" | "streaming" => 1,
        "tools" | "tool_calls" | "tool_calling" => 2,
        "multi_turn" => 3,
        "vision" => 4,
        "reasoning" => 5,
        _ => return None,
    })
}
#[test]
fn only_explicit_capability_errors() {
    assert_eq!(
        unsupported(br#"{"error":{"code":"unsupported_parameter","param":"tools"}}"#),
        Some(2)
    );
    for body in [
        r#"{"error":{"message":"tools not supported"}}"#,
        r#"{"error":{"code":"unsupported_value","param":"stream"}}"#,
        r#"{"error":{"code":"unsupported_parameter","param":"stream_options"}}"#,
    ] {
        assert_eq!(unsupported(body.as_bytes()), None)
    }
}
