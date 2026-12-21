//! 单候选工具流。先校验整轮，再向执行层交付已配对的调用。
use super::{
    Control, End,
    turns::{self, Delta, Turn},
};
use serde::Deserialize;
use serde_json::Value;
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

pub(super) fn decode<T>(
    bytes: &[u8],
    seen: &mut HashSet<String>,
    control: &Control<'_>,
    remaining: usize,
    parse: impl Fn(&str, &str) -> Result<T, End>,
) -> Result<Turn<T>, End> {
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
        if matches!(events.last(), Some(Delta::Tools | Delta::Stop))
            || choice.index != 0
            || part.function_call.is_some()
            || part.refusal.is_some()
            || part.role.as_deref().is_some_and(|r| r != "assistant")
        {
            return Err(End::Failed);
        }
        if part.tool_calls.as_ref().is_some_and(Vec::is_empty) {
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
    turns::decode(events.into_iter(), seen, remaining, control, parse)
}
