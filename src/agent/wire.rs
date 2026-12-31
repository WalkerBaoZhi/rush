//! 单候选工具流。先校验整轮，再向执行层交付已配对的调用。
use super::{
    Control, End,
    turns::{self, Delta, Turn},
};
use serde::Deserialize;
use serde_json::Value;
use std::{
    borrow::Cow,
    collections::{BTreeMap, HashSet},
};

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
    reasoning_content: Option<String>,
    reasoning_details: Option<Vec<Payload>>,
    content: Option<String>,
    tool_calls: Option<Vec<Fragment>>,
    function_call: Option<Value>,
    refusal: Option<Value>,
}
#[derive(Deserialize)]
struct Fragment {
    index: usize,
    extra_content: Option<Payload>,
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

// Value 默认保留同名键的最后一个值。签名和思考详情不能接受这种有歧义的回传。
struct Payload(Value);

impl<'de> Deserialize<'de> for Payload {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(PayloadVisitor)
    }
}

struct PayloadVisitor;
impl<'de> serde::de::Visitor<'de> for PayloadVisitor {
    type Value = Payload;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("JSON with unique object keys")
    }
    fn visit_map<M: serde::de::MapAccess<'de>>(self, mut map: M) -> Result<Payload, M::Error> {
        let mut fields = serde_json::Map::new();
        while let Some((key, Payload(value))) = map.next_entry::<String, Payload>()? {
            if fields.insert(key, value).is_some() {
                return Err(serde::de::Error::custom("duplicate key"));
            }
        }
        Ok(Payload(Value::Object(fields)))
    }
    fn visit_seq<S: serde::de::SeqAccess<'de>>(self, mut seq: S) -> Result<Payload, S::Error> {
        let mut items = Vec::new();
        while let Some(Payload(value)) = seq.next_element()? {
            items.push(value);
        }
        Ok(Payload(Value::Array(items)))
    }
    fn visit_unit<E>(self) -> Result<Payload, E> {
        Ok(Payload(Value::Null))
    }
    fn visit_str<E>(self, v: &str) -> Result<Payload, E> {
        Ok(Payload(v.into()))
    }
    fn visit_bool<E>(self, v: bool) -> Result<Payload, E> {
        Ok(Payload(v.into()))
    }
    fn visit_u64<E>(self, v: u64) -> Result<Payload, E> {
        Ok(Payload(v.into()))
    }
    fn visit_i64<E>(self, v: i64) -> Result<Payload, E> {
        Ok(Payload(v.into()))
    }
    fn visit_f64<E>(self, v: f64) -> Result<Payload, E> {
        Ok(Payload(v.into()))
    }
}

const THINK: usize = 128 * 1024;
pub(super) const TOTAL: usize = 2 * 1024 * 1024;

#[derive(Default, Clone)]
pub(super) struct Round {
    pub(super) has_body: bool,
    text: String,
    calls: BTreeMap<usize, (String, String, String)>,
    pub(super) reasoning: Option<String>,
    pub(super) details: Vec<Value>,
    pub(super) extras: BTreeMap<usize, Value>,
}

impl Round {
    pub(super) fn call_names(&self) -> impl Iterator<Item = &str> {
        self.calls.values().map(|(_, name, _)| name.as_str())
    }
}

pub(super) fn has_reasoning_detail(value: &Value) -> bool {
    value.as_object().is_some_and(|detail| {
        ["text", "summary", "data"].iter().any(|key| {
            detail
                .get(*key)
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
        })
    })
}

#[derive(Default)]
pub(super) struct Decoder {
    frames: super::sse::Frames,
    total: usize,
    round: Round,
    detail_bytes: usize,
    finished: bool,
    usage: bool,
    done: bool,
}

fn append(dst: &mut String, s: &str, limit: usize) -> Result<(), End> {
    if dst.len() + s.len() > limit {
        return Err(End::Failed);
    }
    dst.push_str(s);
    Ok(())
}

impl Decoder {
    pub(super) fn push(&mut self, bytes: &[u8]) -> Result<(), End> {
        if bytes.len() > TOTAL - self.total {
            return Err(End::Failed);
        }
        self.total += bytes.len();
        for &byte in bytes {
            let Some(data) = self.frames.push(byte).map_err(|_| End::Failed)? else {
                continue;
            };
            if self.done {
                return Err(End::Failed);
            }
            if data == b"[DONE]" {
                if !self.finished {
                    return Err(End::Failed);
                }
                self.done = true;
            } else {
                self.frame(serde_json::from_slice(&data).map_err(|_| End::Failed)?)?;
            }
        }
        Ok(())
    }

    pub(super) fn streaming_text(&mut self) -> Option<&mut String> {
        self.round.calls.is_empty().then_some(&mut self.round.text)
    }
    pub(super) fn text_done(&self) -> bool {
        self.done && self.round.calls.is_empty()
    }

    pub(super) fn finish(self) -> Result<Round, End> {
        if !self.done || !self.frames.complete() {
            return Err(End::Incomplete);
        }
        Ok(self.round)
    }

    fn frame(&mut self, frame: Chunk) -> Result<(), End> {
        if frame.error.is_some() || self.usage {
            return Err(End::Failed);
        }
        if self.finished
            && frame.choices.is_empty()
            && frame.usage.as_ref().is_some_and(Value::is_object)
        {
            self.usage = true;
            return Ok(());
        }
        let [choice]: [Choice; 1] = frame.choices.try_into().map_err(|_| End::Failed)?;
        let part = choice.delta;
        if self.finished
            || choice.index != 0
            || part.function_call.is_some()
            || part.refusal.is_some()
            || part.role.as_deref().is_some_and(|r| r != "assistant")
        {
            return Err(End::Failed);
        }
        let round = &mut self.round;
        if let Some(text) = part.content {
            // 流式发送后 text 只保留待检查的凭据前缀。
            round.has_body |= !text.trim().is_empty();
            append(&mut round.text, &text, 512 * 1024)?;
        }
        if let Some(text) = part.reasoning_content {
            append(round.reasoning.get_or_insert_default(), &text, THINK)?;
        }
        for Payload(detail) in part.reasoning_details.into_iter().flatten() {
            // 每项计一个分隔符，另留一个字节给闭合括号。
            self.detail_bytes += detail.to_string().len() + 1;
            if self.detail_bytes >= THINK || round.details.len() >= 1024 {
                return Err(End::Failed);
            }
            round.details.push(detail);
        }
        for f in part.tool_calls.into_iter().flatten() {
            round.fragment(f)?;
        }
        self.finished = match choice.finish_reason.as_deref() {
            Some("stop") if round.calls.is_empty() => true,
            Some("tool_calls") if !round.calls.is_empty() => true,
            None => false,
            _ => return Err(End::Failed),
        };
        Ok(())
    }
}

impl Round {
    fn fragment(&mut self, f: Fragment) -> Result<(), End> {
        use std::collections::btree_map::Entry;
        let id = f.id.unwrap_or_default();
        let name = f.function.name.unwrap_or_default();
        let kind = f.kind.as_deref().unwrap_or("function");
        if f.index >= turns::CALLS {
            return Err(End::Failed);
        }
        let call = match self.calls.entry(f.index) {
            Entry::Vacant(v) => {
                if kind != "function"
                    || name.is_empty()
                    || id.is_empty()
                    || id.len() > 128
                    || !id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_-.:".contains(&b))
                {
                    return Err(End::Failed);
                }
                v.insert((id, name, String::new()))
            }
            Entry::Occupied(v) => {
                let c = v.into_mut();
                if (!id.is_empty() && id != c.0)
                    || (!name.is_empty() && name != c.1)
                    || !matches!(kind, "" | "function")
                {
                    return Err(End::Failed);
                }
                c
            }
        };
        if let Some(Payload(extra)) = f.extra_content {
            if extra.to_string().len() > 32 * 1024
                || self.extras.get(&f.index).is_some_and(|old| old != &extra)
            {
                return Err(End::Failed);
            }
            self.extras.insert(f.index, extra);
        }
        append(&mut call.2, &f.function.arguments.unwrap_or_default(), 8192)
    }
}

// B6 离线夹具仍直接提供原始字节。
pub(super) trait Source {
    fn parsed(&self) -> Result<Cow<'_, Round>, End>;
}
impl Source for Round {
    fn parsed(&self) -> Result<Cow<'_, Round>, End> {
        Ok(Cow::Borrowed(self))
    }
}
#[cfg(test)]
impl Source for [u8] {
    fn parsed(&self) -> Result<Cow<'_, Round>, End> {
        let mut decoder = Decoder::default();
        decoder.push(self)?;
        decoder.finish().map(Cow::Owned)
    }
}

pub(super) fn decode<T>(
    source: &(impl Source + ?Sized),
    seen: &mut HashSet<String>,
    control: &Control<'_>,
    remaining: usize,
    parse: impl Fn(&str, &str) -> Result<T, End>,
) -> Result<Turn<T>, End> {
    let round = source.parsed()?;
    if round.calls.len() > remaining {
        return Err(End::OverBudget);
    }
    let calls = round
        .calls
        .iter()
        .flat_map(|(&i, (id, name, args))| [Delta::Start(i, id, name), Delta::Arguments(i, args)]);
    let finish = if round.calls.is_empty() {
        Delta::Stop
    } else {
        Delta::Tools
    };
    turns::decode(
        std::iter::once(Delta::Text(&round.text))
            .chain(calls)
            .chain([finish, Delta::Done]),
        seen,
        remaining,
        control,
        parse,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream(input: &str) -> Result<Round, End> {
        let mut decoder = Decoder::default();
        for byte in input.as_bytes() {
            decoder.push(std::slice::from_ref(byte))?;
        }
        decoder.finish()
    }

    #[test]
    fn fragmented_tool_stream() {
        let input = concat!(
            "\u{feff}: ping\r\nevent: message\r\nid: 1\r\ndata: {\"choices\":\r\n",
            r#"data: [{"index":0,"delta":{"content":"好","reasoning_content":"","tool_calls":[]}}]}"#,
            "\r\n\r\n",
            r#"data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"a:b","function":{"name":"echo","arguments":"{"},"extra_content":{"x":1}}]}}]}"#,
            "\n\n",
            r#"data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"","type":"","function":{"name":"","arguments":"}"},"extra_content":{"x":1}}]},"finish_reason":"tool_calls"}]}"#,
            "\n\n",
            "data: {\"choices\":[],\"usage\":{}}\n\ndata: [DONE]\n\n"
        );
        let round = stream(input).unwrap();
        assert_eq!(round.reasoning.as_deref(), Some(""));
        assert_eq!(round.text, "好");
        assert_eq!(round.calls[&0], ("a:b".into(), "echo".into(), "{}".into()));
        for bad in [
            input.replace(r#""x":1"#, r#""x":0,"x":1"#),
            input.replacen("a:b", "a b", 1),
            input.replacen("\"x\":1", "\"x\":2", 1),
            input.replace("\"id\":\"\"", "\"id\":\"other\""),
            input.replace("\"name\":\"\"", "\"name\":\"other\""),
            input.replace("\"type\":\"\"", "\"type\":\"other\""),
            input.replace("id: 1", "\u{feff}id: 1"),
            input.replace("\"index\":0", "\"index\":0,\"index\":0"),
            input.replace("data: [DONE]\n\n", ""),
            input.replace("\"x\":1", &format!("\"x\":\"{}\"", "x".repeat(32768))),
        ] {
            assert!(stream(&bad).is_err());
        }
    }

    #[test]
    fn bounded_details_and_raw_stream() {
        let mut decoder = Decoder::default();
        for _ in 0..TOTAL / 2 {
            decoder.push(b"\n\n").unwrap();
        }
        assert_eq!(decoder.push(b"x"), Err(End::Failed));
        for details in [vec!["x"; 1025], vec![&"x".repeat(45000)]] {
            let frame = format!(
                "data: {}\n\n",
                serde_json::json!({"choices":[{"index":0,"delta":{"reasoning_details":details}}]})
            );
            assert!(matches!(stream(&frame.repeat(3)), Err(End::Failed)));
        }
    }
}
