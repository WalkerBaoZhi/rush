//! Chat Completions 的单候选文本子集。HTTP 分片与字符、行、事件都不对齐。
use super::Event;
use serde_json::Value;
use std::io;

const MAX_EVENT: usize = 64 * 1024;

#[derive(Default)]
pub(super) struct Decoder {
    frames: Frames,
    stopped: bool,
    usage: bool,
}

#[derive(Default)]
pub(super) struct Frames {
    line: Vec<u8>,
    data: Vec<u8>,
    size: usize,
    after_cr: bool,
    started: bool,
}

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

impl Frames {
    pub(super) fn complete(&self) -> bool {
        self.size == 0
    }
    pub(super) fn push(&mut self, byte: u8) -> io::Result<Option<Vec<u8>>> {
        let lf_after_cr = std::mem::replace(&mut self.after_cr, byte == b'\r') && byte == b'\n';
        let newline = matches!(byte, b'\r' | b'\n');
        // 计入每个非空行的原始换行字节。空行分隔符（含 CR 后的 LF）不占额度。
        let separator = if lf_after_cr {
            self.size == 0
        } else {
            newline && self.line.is_empty()
        };
        if !separator {
            self.size += 1;
            if self.size > MAX_EVENT {
                return Err(invalid());
            }
        }
        if lf_after_cr {
            return Ok(None);
        }
        if !newline {
            self.line.push(byte);
            return Ok(None);
        }
        let mut line = std::str::from_utf8(&self.line).map_err(|_| invalid())?;
        if !self.started {
            self.started = true;
            line = line.strip_prefix('\u{feff}').unwrap_or(line);
        }
        // 中途的字段前缀不能悄悄遮蔽 data（尤其是工具调用）。
        if line.starts_with('\u{feff}') {
            return Err(invalid());
        }
        if !line.is_empty() {
            let (field, value) = line.split_once(':').unwrap_or((line, ""));
            let value = value.strip_prefix(' ').unwrap_or(value);
            match field {
                "data" => {
                    self.data.extend_from_slice(value.as_bytes());
                    self.data.push(b'\n');
                }
                "event" if value != "message" => return Err(invalid()),
                _ => {}
            }
            self.line.clear();
            return Ok(None);
        }
        self.line.clear();
        self.size = 0;
        if self.data.pop().is_none() {
            return Ok(None);
        }
        Ok(Some(std::mem::take(&mut self.data)))
    }
}

impl Decoder {
    pub(super) fn push(&mut self, byte: u8) -> io::Result<Option<Event>> {
        let Some(data) = self.frames.push(byte)? else {
            return Ok(None);
        };
        if data == b"[DONE]" {
            return self
                .stopped
                .then_some(Some(Event::Done))
                .ok_or_else(invalid);
        }
        let chunk: Value = serde_json::from_slice(&data).map_err(|_| invalid())?;
        if chunk.get("error").is_some() {
            return Err(invalid());
        }
        let choices = chunk["choices"].as_array().ok_or_else(invalid)?;
        if self.stopped && !self.usage && choices.is_empty() && chunk["usage"].is_object() {
            self.usage = true;
            return Ok(None);
        }
        let [choice] = choices.as_slice() else {
            return Err(invalid());
        };
        let delta = &choice["delta"];
        if self.stopped || choice["index"] != 0 || !delta.is_object() {
            return Err(invalid());
        }
        if (!delta["tool_calls"].is_null()
            && !delta["tool_calls"].as_array().is_some_and(Vec::is_empty))
            || !delta["function_call"].is_null()
        {
            return Ok(Some(Event::ToolCall));
        }
        if !delta["refusal"].is_null() || (!delta["role"].is_null() && delta["role"] != "assistant")
        {
            return Err(invalid());
        }
        if delta["reasoning_content"]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty())
            || delta["reasoning_details"]
                .as_array()
                .is_some_and(|items| items.iter().any(super::wire::has_reasoning_detail))
        {
            super::observe(super::REASONED)
        }
        match &choice["finish_reason"] {
            Value::Null => {}
            reason if reason == "stop" => self.stopped = true,
            _ => return Err(invalid()),
        }
        match &delta["content"] {
            Value::Null => Ok(None),
            Value::String(text) => Ok(Some(Event::Text(text.clone()))),
            _ => Err(invalid()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STOP: &str =
        "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n";
    const DONE: &str = "data: [DONE]\n\n";

    fn decode(input: &str) -> io::Result<Vec<Event>> {
        let mut decoder = Decoder::default();
        input
            .bytes()
            .filter_map(|b| decoder.push(b).transpose())
            .collect()
    }

    #[test]
    fn empty_calls_are_text() {
        let input = STOP.replace(
            "{}",
            r#"{"tool_calls":[],"reasoning_content":"hidden","content":"ok"}"#,
        );
        assert!(matches!(decode(&input).unwrap().as_slice(), [Event::Text(s)] if s=="ok"));
    }

    #[test]
    fn utf8_crlf_multiline_and_usage() {
        let input = format!(
            ": hello\r\n\r\ndata: {{\"choices\":\r\ndata: [{{\"index\":0,\"delta\":{{\"content\":\"好\"}}}}]}}\r\n\r\n{STOP}data: {{\"choices\":[],\"usage\":{{}}}}\n\n{DONE}"
        );
        assert!(
            matches!(decode(&input).unwrap().as_slice(), [Event::Text(s),Event::Done] if s=="好")
        );
    }

    #[test]
    fn reject_bad_order_invalid_frames_and_oversize_comments() {
        for input in [
            DONE.to_owned(),
            format!("{STOP}{STOP}"),
            STOP.replace("stop", "length"),
            STOP.replace(":0", ":1"),
            "data: {\n\n".into(),
            format!(":{}", "x".repeat(MAX_EVENT)),
        ] {
            assert!(decode(&input).is_err());
        }
        assert!(decode(&format!("{STOP}data: [DONE]\n")).unwrap().is_empty());
    }

    #[test]
    fn bom_at_start_preserves_first_text_and_first_tool() {
        // decode 每次只传入一个字节，BOM、中文和 CRLF 都跨越调用边界。
        let first = STOP
            .replace("{}", r#"{"content":"首"}"#)
            .replace("\"stop\"", "null");
        let second = first.replace("首", "次");
        let input = format!("\u{feff}{first}{second}{STOP}{DONE}");
        assert!(matches!(decode(&input).unwrap().as_slice(),
            [Event::Text(a), Event::Text(b), Event::Done] if a == "首" && b == "次"));
        let tool = first.replace(r#""content":"首""#, r#""tool_calls":[{"index":0}]"#);
        assert!(matches!(
            decode(&format!("\u{feff}{tool}")).unwrap().as_slice(),
            [Event::ToolCall]
        ));
    }

    #[test]
    fn bom_is_not_a_new_prefix_in_the_middle() {
        let text = STOP.replace("{}", r#"{"content":"a\uFEFFb"}"#);
        assert!(matches!(decode(&text).unwrap().as_slice(), [Event::Text(s)] if s == "a\u{feff}b"));
        for prefix in ["\u{feff}", ": ping\n\n", "\r\n"] {
            assert!(decode(&format!("{prefix}\u{feff}{STOP}{DONE}")).is_err());
        }
    }

    #[test]
    fn raw_event_limit_counts_line_endings_but_excludes_empty_separator() {
        for eol in ["\n", "\r", "\r\n"] {
            let exact = format!(":{}{eol}", "x".repeat(MAX_EVENT - 1 - eol.len()));
            assert_eq!(exact.len(), 65536);
            assert!(decode(&format!("{exact}{eol}{STOP}{DONE}")).is_ok());
            assert!(decode(&format!(":{exact}{eol}")).is_err());
        }
    }

    #[test]
    fn crlf_comments_cannot_bypass_event_limit() {
        assert!(decode(&format!("{}\r\n{STOP}{DONE}", ":\r\n".repeat(22_000))).is_err());
    }
}
