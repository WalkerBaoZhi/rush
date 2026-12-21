//! B6 限定单候选、每轮最多一个工具。仅合成任务，未知参数不得进入执行层。
use super::*;
use crate::agent::turns::{self, Delta};
use serde::Deserialize;
use std::collections::HashSet;

#[derive(Deserialize)]
struct Chunk {
    choices: Vec<Choice>,
    error: Option<Value>,
    usage: Option<Value>,
}
#[derive(Deserialize)]
struct Choice {
    index: u32,
    delta: Part,
    finish_reason: Option<String>,
}
#[derive(Deserialize)]
struct Part {
    role: Option<String>,
    content: Option<String>,
    tool_calls: Option<Vec<Fragment>>,
    function_call: Option<Value>,
    refusal: Option<Value>,
}
#[derive(Deserialize)]
struct Fragment {
    index: usize,
    id: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    function: Function,
}
#[derive(Deserialize)]
struct Function {
    name: Option<String>,
    arguments: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadArgs {
    path: String,
    range: [usize; 2],
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WriteArgs {
    path: String,
    old: String,
    new: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CountArgs {
    program: String,
    args: Vec<String>,
    stdin_file: String,
}

fn parse(name: &str, raw: &str) -> Result<Step, End> {
    match name {
        "read_file"
            if serde_json::from_str::<ReadArgs>(raw)
                .is_ok_and(|a| a.path == FILE && a.range == [1, 1]) =>
        {
            Ok(Step::Read)
        }
        "replace_text"
            if serde_json::from_str::<WriteArgs>(raw)
                .is_ok_and(|a| a.path == FILE && a.old == "helo" && a.new == "hello") =>
        {
            Ok(Step::Write)
        }
        "run_command"
            if serde_json::from_str::<CountArgs>(raw)
                .is_ok_and(|a| a.program == WC && a.args == ["-c"] && a.stdin_file == FILE) =>
        {
            Ok(Step::Count)
        }
        _ => Err(End::ToolRejected),
    }
}

pub(super) fn decode(
    bytes: &[u8],
    seen: &mut HashSet<String>,
    control: &Control<'_>,
) -> Result<Turn<Step>, End> {
    let body = std::str::from_utf8(bytes)
        .map_err(|_| End::Failed)?
        .replace("\r\n", "\n");
    let mut frames = Vec::new();
    let mut done = false;
    for event in body.split("\n\n") {
        if event.trim().is_empty() || event.lines().all(|l| l.starts_with(':')) {
            continue;
        }
        if done || event.len() > 65536 || event.contains('\n') {
            return Err(End::Failed);
        }
        let data = event.strip_prefix("data:").ok_or(End::Failed)?.trim_start();
        if data == "[DONE]" {
            done = true;
            continue;
        }
        let frame: Chunk = serde_json::from_str(data).map_err(|_| End::Failed)?;
        frames.push(frame);
    }
    if !done || !body.ends_with("\n\n") {
        return Err(End::Incomplete);
    }
    let mut events = Vec::new();
    let mut usage = false;
    for frame in &frames {
        if frame.error.is_some() || usage {
            return Err(End::Failed);
        }
        if frame.choices.is_empty()
            && frame.usage.as_ref().is_some_and(Value::is_object)
            && matches!(events.last(), Some(Delta::Tools | Delta::Stop))
        {
            usage = true;
            continue;
        }
        let [choice] = frame.choices.as_slice() else {
            return Err(End::Failed);
        };
        let part = &choice.delta;
        if choice.index != 0
            || part.function_call.is_some()
            || part.refusal.is_some()
            || part.role.as_deref().is_some_and(|r| r != "assistant")
        {
            return Err(End::Failed);
        }
        if let Some(text) = &part.content {
            events.push(Delta::Text(text))
        }
        for f in part.tool_calls.iter().flatten() {
            if f.kind.as_deref().is_some_and(|k| k != "function") {
                return Err(End::Failed);
            }
            match (&f.id, &f.function.name) {
                (Some(id), Some(name))
                    if f.kind.is_some()
                        && id.len() <= 128
                        && id
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b)) =>
                {
                    events.push(Delta::Start(f.index, id, name))
                }
                (None, None) => {}
                _ => return Err(End::Failed),
            }
            if let Some(args) = &f.function.arguments {
                events.push(Delta::Arguments(f.index, args))
            }
        }
        match choice.finish_reason.as_deref() {
            Some("stop") => events.push(Delta::Stop),
            Some("tool_calls") => events.push(Delta::Tools),
            None => {}
            _ => return Err(End::Failed),
        }
    }
    events.push(Delta::Done);
    turns::decode(events.into_iter(), seen, 1, control, parse)
}

#[derive(Deserialize)]
pub(super) struct Endpoint {
    pub(super) base: String,
    pub(super) model: String,
    key: String,
    cert: Option<String>,
}

impl Endpoint {
    pub(super) async fn request(&self, messages: &[Value]) -> Result<Vec<u8>, End> {
        let mut builder = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(20))
            .timeout(Duration::from_secs(70));
        if let Some(cert) = &self.cert {
            if !self.base.starts_with("https://") {
                return Err(End::Failed);
            }
            builder = builder.tls_built_in_root_certs(false).add_root_certificate(
                reqwest::Certificate::from_pem(cert.as_bytes()).map_err(|_| End::Failed)?,
            );
        } else if !self.base.starts_with("http://127.0.0.1:") || self.key != "fake-secret" {
            return Err(End::Failed);
        }
        let client = builder.build().map_err(|_| End::Failed)?;
        let body = json!({"model":self.model,"stream":true,"messages":messages,"tools":tools(),
            "temperature":0,"max_tokens":1024});
        let mut response = client
            .post(format!("{}/chat/completions", self.base))
            .bearer_auth(&self.key)
            .json(&body)
            .send()
            .await
            .map_err(network)?;
        if response.status() != 200
            || response
                .headers()
                .get("content-type")
                .and_then(|h| h.to_str().ok())
                .and_then(|h| h.split(';').next())
                != Some("text/event-stream")
        {
            eprintln!("HTTP {}", response.status().as_u16());
            return Err(End::Failed);
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(network)? {
            if body.len() + chunk.len() > 512 * 1024 {
                return Err(End::Failed);
            }
            body.extend_from_slice(&chunk)
        }
        Ok(body)
    }
}

fn network(e: reqwest::Error) -> End {
    if e.is_timeout() {
        End::TimedOut
    } else {
        End::Failed
    }
}
