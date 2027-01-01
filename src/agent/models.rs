//! 列表发现与目标校验。联网路径仅在已接管终端的 fork 子进程中运行。
use super::{
    Control, approval, chat,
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

pub(super) const LIMITS: chat::Limits = chat::Limits {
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
    Ok(format!(
        "{}{}\n",
        super::settings::Ui::load().tr("当前模型：", "Current model: "),
        cfg.model
    ))
}

pub(crate) fn current_model(view: Option<&config::selection::View>) -> io::Result<u8> {
    match config::selection::local(view)
        .map_err(|e| format!("配置无效，{e}，可使用 @@onboard"))
        .and_then(|(cfg, _)| {
            let ui = super::settings::Ui::load();
            if ui.en {
                return Ok(format!(
                    "{}Provider {} ({}{})\n",
                    current(&cfg)?,
                    cfg.permissions.instance,
                    if view.is_some() {
                        "session override"
                    } else {
                        "persistent default"
                    },
                    if view.is_some_and(|v| v.ask) || cfg.permissions.needs_review() {
                        ", manual approval only"
                    } else {
                        ""
                    }
                ));
            }
            Ok(format!(
                "{}提供商 {}（{}{}）\n",
                current(&cfg)?,
                cfg.permissions.instance,
                if view.is_some() {
                    "会话临时覆盖"
                } else {
                    "持久默认"
                },
                if view.is_some_and(|v| v.ask) || cfg.permissions.needs_review() {
                    "，仅人工审批"
                } else {
                    ""
                }
            ))
        }) {
        Ok(line) => {
            for row in line.lines() {
                writeln!(
                    io::stdout(),
                    "{}",
                    crate::editor::menu::clip(row, crate::editor::dimensions().0)
                )?;
            }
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

pub(crate) fn valid_id(id: &str) -> bool {
    id.len() <= 512 && visible(id) && !id.contains(char::is_whitespace)
}

#[derive(serde::Serialize, Deserialize)]
pub(crate) struct Listing {
    pub ids: Vec<String>,
    pub partial: bool,
}

fn parse(body: &[u8], cfg: &Config) -> Result<Listing, String> {
    let text = std::str::from_utf8(body).map_err(|_| INVALID)?;
    if !text.trim_start().starts_with('{') {
        return Err(INVALID.into());
    }
    let page: Page = serde_json::from_str(text).map_err(|_| INVALID)?;
    let mut partial = page.has_more || page.data.partial;
    let mut seen = HashSet::new();
    let mut ids = Vec::new();
    for id in page.data.ids {
        if !valid_id(&id) || cfg.api_key.as_ref().is_some_and(|key| id.contains(key)) {
            partial = true;
        } else if seen.insert(id.clone()) {
            ids.push(id);
        }
    }
    Ok(Listing { ids, partial })
}

impl Listing {
    fn render(&self, cfg: &Config, recent: &[String]) -> Result<String, String> {
        let mut result = current(cfg)?;
        let ui = super::settings::Ui::load();
        for id in &self.ids {
            if id != &cfg.model {
                let label = if recent.contains(id) {
                    ui.tr(" 最近使用", " Recent")
                } else {
                    ""
                };
                result.push_str(&format!("  {id}{label}\n"));
            }
        }
        if self.ids.is_empty() {
            result.push_str(ui.tr("可用模型列表为空\n", "Empty model list\n"));
        } else if !self.ids.contains(&cfg.model) {
            result.push_str(ui.tr(
                "当前模型未出现在返回列表中\n",
                "Current model missing from list\n",
            ));
        }
        if self.partial {
            result.push_str(ui.tr(
                "列表不完整，存在分页、截断或无效条目\n",
                "Incomplete list (pagination, truncation or invalid entries)\n",
            ));
        }
        Ok(result)
    }

    pub(crate) fn receive(mut file: std::fs::File) -> io::Result<Self> {
        use std::io::{Read, Seek};
        file.rewind()?;
        let mut bytes = Vec::new();
        file.take((MAX_BYTES + 1) as u64).read_to_end(&mut bytes)?;
        let list: Self = serde_json::from_slice(&bytes)?;
        if bytes.len() > MAX_BYTES
            || list.ids.len() > MAX_ITEMS
            || !list.ids.iter().all(|id| valid_id(id))
        {
            return Err(io::Error::other(INVALID));
        }
        Ok(list)
    }
}

fn confirm(cfg: &Config, reason: &str) -> bool {
    let ctl = Control {
        budget: Default::default(),
        cancelled: &|| false,
        now: &Instant::now,
        deadline: Some(Instant::now() + Duration::from_secs(60)),
    };
    let preview = format!(
        "{reason}，无法在线校验模型是否存在，仍切换到 {} / {:?} / {:?}？",
        cfg.permissions.instance, cfg.permissions.raw_endpoint, cfg.model
    );
    approval::confirm(&ctl, 0, &preview) == Some(true)
}

pub(super) enum Failure {
    Unsupported(u16),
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

pub(super) async fn fetch(cfg: &Config) -> Result<Listing, Failure> {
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
            404 | 405 | 501 => return Err(Failure::Unsupported(code)),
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
    parse(&body, cfg).map_err(Failure::Error)
}

#[derive(Clone, Copy)]
pub(crate) enum Query<'a> {
    Doctor {
        full: bool,
    },
    Onboard(&'a std::fs::File),
    Verify,
    List {
        file: &'a std::fs::File,
        recent: &'a [String],
        enhanced: bool,
    },
}

pub(crate) fn models(
    delivery: Option<config::credentials::Delivery>,
    view: &config::selection::View,
    query: Query<'_>,
) -> io::Result<u8> {
    if let Query::Doctor { full } = query {
        return config::doctor::run(delivery, view, full);
    }
    let cfg = match config::load(delivery, Some(view)) {
        Ok(cfg) => cfg,
        Err(e) => {
            writeln!(output::stderr()?, "rush: 配置不可用，{e}")?;
            return Ok(1);
        }
    };
    discover(cfg, query)
}
fn retry<T>(mut operation: impl FnMut() -> nix::Result<T>) -> nix::Result<T> {
    loop {
        match operation() {
            Err(nix::errno::Errno::EINTR) => continue,
            result => return result,
        }
    }
}

// Some(true) 为独立 Esc，Some(false) 为 EOF。一次读取整批已到达的序列字节。
fn escape_input(since: &mut Option<Instant>, now: Instant, bytes: Option<&[u8]>) -> Option<bool> {
    match bytes {
        Some([]) => return Some(false),
        Some(data) => {
            for &byte in data {
                *since = (byte == 27).then_some(now);
            }
        }
        None if since
            .is_some_and(|start| now.duration_since(start) >= Duration::from_millis(80)) =>
        {
            return Some(true);
        }
        None => {}
    }
    None
}

// 仅管理命令在前台监听 Esc，普通 Agent 和非终端输入不参与。
pub(super) async fn escape() -> io::Result<()> {
    use nix::poll::{PollFd, PollFlags, poll};
    use nix::unistd::{getpgrp, tcgetpgrp};
    use std::os::fd::AsFd;
    let stdin = io::stdin();
    if retry(|| tcgetpgrp(&stdin)) != Ok(getpgrp()) {
        return std::future::pending().await;
    }
    let mut editing = crate::editor::Editing::begin()?;
    let mut since = None;
    loop {
        let mut fds = [PollFd::new(stdin.as_fd(), PollFlags::POLLIN)];
        let mut buf = [0; 256];
        let bytes = if retry(|| poll(&mut fds, 0u16))? != 0 {
            let n = retry(|| nix::unistd::read(&stdin, &mut buf))?;
            Some(&buf[..n])
        } else {
            None
        };
        if let Some(cancel) = escape_input(&mut since, Instant::now(), bytes) {
            editing.finish()?;
            if cancel {
                return Ok(());
            }
            return std::future::pending().await;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

#[test]
fn foreground_input() {
    let mut attempts = 0;
    assert_eq!(
        retry(|| {
            attempts += 1;
            if attempts < 3 {
                Err(nix::errno::Errno::EINTR)
            } else {
                Ok(0)
            }
        }),
        Ok(0)
    );
    let mut since = None;
    let start = Instant::now();
    let later = start + Duration::from_millis(80);
    for tail in [b"[A".as_slice(), b"OP", b"x"] {
        assert_eq!(escape_input(&mut since, start, Some(b"\x1b")), None);
        assert_eq!(escape_input(&mut since, start, Some(tail)), None);
        assert_eq!(escape_input(&mut since, later, None), None);
    }
    assert_eq!(escape_input(&mut since, start, Some(b"\x1b")), None);
    assert_eq!(escape_input(&mut since, start, None), None);
    assert_eq!(escape_input(&mut since, later, None), Some(true));
    assert_eq!(escape_input(&mut since, later, Some(b"")), Some(false));
}

// 先释放操作持有的输出及终端句柄，再关闭运行时，避免等待阻塞的系统 DNS。
pub(super) fn foreground(
    operation: impl FnOnce(&tokio::runtime::Runtime) -> io::Result<u8>,
) -> io::Result<u8> {
    let rt = runtime()?;
    let result = operation(&rt);
    rt.shutdown_background();
    crate::terminal::signals(true)?;
    result
}

pub(super) fn discover(cfg: Config, query: Query<'_>) -> io::Result<u8> {
    if !matches!(query, Query::Onboard(_)) {
        current(&cfg).map_err(io::Error::other)?;
    }
    if cfg
        .api_key
        .as_ref()
        .is_some_and(|key| cfg.permissions.instance.contains(key))
    {
        return Err(io::Error::other("提供商名称无法安全显示"));
    }
    let deadline = Instant::now() + LIMITS.total;
    foreground(|rt| discover_on(rt, cfg, query, deadline))
}

fn discover_on(
    rt: &tokio::runtime::Runtime,
    cfg: Config,
    query: Query<'_>,
    deadline: Instant,
) -> io::Result<u8> {
    let mut out = output::stdout(rt, deadline)?;
    let result = rt.block_on(async {
        tokio::select! {
            biased;
            _ = tokio::signal::ctrl_c() => Ok(Some(Err(Failure::Cancelled))),
            key = escape(), if matches!(query, Query::List { .. }) => key.map(|_| None),
            _ = tokio::time::sleep_until(deadline.into()) => Ok(Some(Err(Failure::Timeout))),
            result = fetch(&cfg) => Ok(Some(result)),
        }
    })?;
    let Some(result) = result else { return Ok(0) };
    let result = result.and_then(|mut page| {
        let recent = if let Query::List { recent, .. } = query {
            page.ids
                .sort_by_key(|id| recent.iter().position(|m| m == id).unwrap_or(usize::MAX));
            recent
        } else {
            &[]
        };
        let (file, render) = match query {
            Query::Onboard(file) => (file, false),
            Query::List { file, enhanced, .. } => (file, !enhanced || page.ids.is_empty()),
            Query::Verify | Query::Doctor { .. } => return Ok(page),
        };
        serde_json::to_writer(file, &page)
            .map_err(|_| Failure::Error("无法传递模型列表".into()))?;
        if !render {
            return Ok(page);
        }
        let text = page.render(&cfg, recent).map_err(Failure::Error)?;
        out.write_all(text.as_bytes())
            .and_then(|_| out.flush())
            .map_err(|e| match e.kind() {
                io::ErrorKind::TimedOut => Failure::Timeout,
                io::ErrorKind::Interrupted => Failure::Cancelled,
                _ => Failure::Error("模型列表输出失败".into()),
            })?;
        Ok(page)
    });
    drop(out);
    let reason = match result {
        Ok(page)
            if matches!(query, Query::List { .. } | Query::Onboard(_))
                || page.ids.contains(&cfg.model) =>
        {
            return Ok(0);
        }
        Ok(page) if page.partial => "列表不完整".to_string(),
        Ok(page) => {
            let query = cfg.model.to_lowercase();
            let near = page
                .ids
                .iter()
                .filter(|id| {
                    id.to_lowercase().contains(&query) || query.contains(&id.to_lowercase())
                })
                .take(3)
                .cloned()
                .collect::<Vec<_>>();
            let hint = if near.is_empty() {
                String::new()
            } else {
                format!("，近似项 {}", near.join("、"))
            };
            return Err(io::Error::other(format!("没有此模型{hint}")));
        }
        Err(Failure::Unsupported(code)) if let Query::Onboard(file) = query => {
            eprintln!("HTTP {code}，提供商不支持模型列表接口");
            serde_json::to_writer(
                file,
                &Listing {
                    ids: Vec::new(),
                    partial: true,
                },
            )?;
            return Ok(0);
        }
        Err(Failure::Unsupported(code)) => format!("HTTP {code}，提供商不支持模型列表接口"),
        Err(Failure::Timeout) => {
            writeln!(output::stderr()?, "rush: 模型列表请求超时")?;
            return Ok(124);
        }
        Err(Failure::Cancelled) => {
            writeln!(output::stderr()?, "rush: 模型列表查询已取消")?;
            return Ok(130);
        }
        Err(Failure::Error(e)) => {
            writeln!(output::stderr()?, "rush: {e}")?;
            return Ok(1);
        }
    };
    if matches!(query, Query::Verify) {
        if confirm(&cfg, &reason) {
            return Ok(0);
        }
        writeln!(output::stderr()?, "rush: {reason}，未确认，已取消切换")?;
    } else {
        writeln!(output::stderr()?, "rush: {reason}")?;
    }
    Ok(1)
}
