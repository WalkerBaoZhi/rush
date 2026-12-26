//! 只读列表发现。联网路径仅在已接管终端的 fork 子进程中运行。
use super::{
    chat,
    config::{self, Config},
    output, runtime,
};
use serde::{
    Deserialize, Deserializer,
    de::{IgnoredAny, SeqAccess, Visitor},
};
use std::collections::HashSet;
use std::io::{self, Write};
use std::time::{Duration, Instant};
use unicode_width::UnicodeWidthChar;

const LIMITS: chat::Limits = chat::Limits {
    connect: Duration::from_secs(3),
    idle: Duration::from_secs(3),
    total: Duration::from_secs(6),
};
const MAX_BYTES: usize = 1024 * 1024;
const MAX_ITEMS: usize = 1024;
const INVALID: &str = "模型列表格式无效";
const LARGE: &str = "模型列表响应过大（上限 1 MiB）";

pub(super) fn visible(id: &str) -> bool {
    !id.trim().is_empty()
        && id.chars().all(|c| {
            (c == ' ' || !c.is_whitespace())
                && !matches!(
                    c,
                    '\u{115f}' | '\u{1160}' | '\u{2800}' | '\u{3164}' | '\u{ffa0}'
                )
                && c.width().unwrap_or_default() > 0
                && c.escape_debug().nth(1) != Some('u')
        })
        && !id.to_ascii_lowercase().contains("authorization:")
        && !id.trim_start().to_ascii_lowercase().starts_with("bearer ")
}

fn current(cfg: &Config) -> Result<String, String> {
    if !visible(&cfg.model)
        || cfg
            .api_key
            .as_ref()
            .is_some_and(|key| cfg.model.contains(key))
    {
        return Err("配置中的模型名无法安全显示".into());
    }
    Ok(format!("当前模型：{}\n", cfg.model))
}

pub(crate) fn current_model(view: Option<&config::selection::View>) -> io::Result<u8> {
    match config::selection::local(view)
        .map_err(|e| format!("配置无效，{e}"))
        .and_then(|(cfg, _)| {
            Ok(format!(
                "{}提供商 {}\n",
                current(&cfg)?,
                cfg.permissions.instance
            ))
        }) {
        Ok(line) => {
            write!(io::stdout(), "{line}")?;
            Ok(0)
        }
        Err(e) => {
            writeln!(io::stderr(), "rush: {e}")?;
            Ok(1)
        }
    }
}

#[derive(Deserialize)]
struct Page {
    #[serde(default)]
    has_more: bool,
    #[serde(deserialize_with = "read_items")]
    data: Items,
}

#[derive(Default)]
struct Items {
    ids: Vec<String>,
    partial: bool,
}

// 一次只解析一个条目。超限后仍校验剩余 JSON，但不再构造对象树。
fn read_items<'de, D: Deserializer<'de>>(d: D) -> Result<Items, D::Error> {
    struct Entries;
    impl<'de> Visitor<'de> for Entries {
        type Value = Items;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("模型数组")
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Items, A::Error> {
            let mut items = Items::default();
            for _ in 0..MAX_ITEMS {
                let Some(item) = seq.next_element::<serde_json::Value>()? else {
                    return Ok(items);
                };
                match item.get("id").and_then(|v| v.as_str()) {
                    Some(id) => items.ids.push(id.to_owned()),
                    None => items.partial = true,
                }
            }
            while seq.next_element::<IgnoredAny>()?.is_some() {
                items.partial = true;
            }
            Ok(items)
        }
    }
    d.deserialize_seq(Entries)
}

fn render(body: &[u8], cfg: &Config) -> Result<String, String> {
    let text = std::str::from_utf8(body).map_err(|_| INVALID)?;
    if !text.trim_start().starts_with('{') {
        return Err(INVALID.into());
    }
    let page: Page = serde_json::from_str(text).map_err(|_| INVALID)?;
    let mut partial = page.has_more || page.data.partial;
    let mut seen = HashSet::new();
    let mut result = current(cfg)?;
    for id in &page.data.ids {
        let id = id.as_str();
        if !visible(id) || cfg.api_key.as_ref().is_some_and(|key| id.contains(key)) {
            partial = true;
            continue;
        }
        if seen.insert(id) && id != cfg.model {
            result.push_str("  ");
            result.push_str(id);
            result.push('\n');
        }
    }
    if seen.is_empty() {
        result.push_str("可用模型列表为空\n");
    } else if !seen.contains(cfg.model.as_str()) {
        result.push_str("当前模型未出现在返回列表中\n");
    }
    if partial {
        result.push_str("列表不完整，存在分页、截断或无效条目\n");
    }
    Ok(result)
}

enum Failure {
    Timeout,
    Cancelled,
    Error(String),
}

fn network(e: reqwest::Error) -> Failure {
    if e.is_timeout() {
        return Failure::Timeout;
    }
    // 仅检查错误链，不将底层消息、地址或响应体传给终端。
    let mut source = std::error::Error::source(&e);
    while let Some(err) = source {
        // hyper-rustls 用 io::Error::other 包装握手错误。source() 会跳过内层 io::Error。
        if let Some(io) = err.downcast_ref::<io::Error>() {
            if e.is_connect() && io.kind() == io::ErrorKind::InvalidData {
                return Failure::Error("TLS 握手失败，请检查证书信任".into());
            }
            if let Some(inner) = io.get_ref() {
                source = Some(inner);
                continue;
            }
        }
        source = err.source();
    }
    Failure::Error("模型列表连接或传输失败，请检查端点".into())
}

async fn fetch(cfg: &Config) -> Result<String, Failure> {
    let client = chat::client(reqwest::Client::builder(), &LIMITS)
        .map_err(|_| Failure::Error("无法初始化网络客户端".into()))?;
    let url = chat::endpoint_url(cfg, chat::Endpoint::Models)
        .map_err(|_| Failure::Error("配置端点无效".into()))?;
    let mut req = client
        .get(url)
        .header(reqwest::header::ACCEPT, "application/json");
    if let Some(key) = &cfg.api_key {
        req = req.bearer_auth(key);
    }
    let mut response = req.send().await.map_err(network)?;
    let code = response.status().as_u16();
    if code != 200 {
        let reason = match code {
            300..=399 => "拒绝重定向",
            401 | 403 => "认证或权限失败，请检查凭据",
            429 => "请求限流，请稍后重试",
            404 | 405 | 501 => "提供商不支持模型列表接口",
            _ => "模型列表请求失败",
        };
        return Err(Failure::Error(format!("HTTP {code}，{reason}")));
    }
    if response
        .content_length()
        .is_some_and(|n| n > MAX_BYTES as u64)
    {
        return Err(Failure::Error(LARGE.into()));
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(network)? {
        if chunk.len() > MAX_BYTES - body.len() {
            return Err(Failure::Error(LARGE.into()));
        }
        body.extend_from_slice(&chunk);
    }
    render(&body, cfg).map_err(Failure::Error)
}

pub(crate) fn models(
    delivery: Option<config::credentials::Delivery>,
    view: &config::selection::View,
) -> io::Result<u8> {
    let cfg = match config::load(delivery, Some(view)) {
        Ok(cfg) => cfg,
        Err(e) => {
            writeln!(output::stderr()?, "rush: 配置不可用，{e}")?;
            return Ok(1);
        }
    };
    let deadline = Instant::now() + LIMITS.total;
    let rt = runtime()?;
    let mut out = output::stdout(&rt, deadline)?;
    let result = rt
        .block_on(async {
            tokio::select! {
                biased;
                _ = tokio::signal::ctrl_c() => Err(Failure::Cancelled),
                _ = tokio::time::sleep_until(deadline.into()) => Err(Failure::Timeout),
                result = fetch(&cfg) => result,
            }
        })
        .and_then(|text| {
            out.write_all(text.as_bytes())
                .and_then(|_| out.flush())
                .map_err(|e| match e.kind() {
                    io::ErrorKind::TimedOut => Failure::Timeout,
                    io::ErrorKind::Interrupted => Failure::Cancelled,
                    _ => Failure::Error("模型列表输出失败".into()),
                })
        });
    drop(out);
    rt.shutdown_background();
    let (code, message) = match result {
        Ok(()) => return Ok(0),
        Err(Failure::Timeout) => (124, "模型列表请求超时".into()),
        Err(Failure::Cancelled) => (130, "模型列表查询已取消".into()),
        Err(Failure::Error(e)) => (1, e),
    };
    let _ = writeln!(output::stderr()?, "rush: {message}");
    Ok(code)
}
