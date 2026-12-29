//! Only the interactive parent records input. No history, environment or output capture.
use serde_json::{Value, json};
use std::collections::VecDeque;

#[derive(Default)]
pub struct Context {
    recent: VecDeque<Value>,
    pending: Option<(String, String)>,
}

pub fn sensitive(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    text.chars().any(char::is_control)
        || [
            "password",
            "passwd",
            "secret",
            "token",
            "api_key",
            "api-key",
            "apikey",
            "authorization",
            "bearer",
            "private key",
            "ghp_",
            "github_pat_",
            "akia",
            "sk-proj-",
        ]
        .iter()
        .any(|s| lower.contains(s))
}

fn bounded(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.into();
    }
    format!(
        "{}…",
        &text[..text.floor_char_boundary(limit - '…'.len_utf8())]
    )
}

fn cwd() -> Option<String> {
    let path = std::env::current_dir().ok()?;
    let path = path.to_str()?;
    (!sensitive(path)).then(|| bounded(path, 512))
}

impl Context {
    pub fn begin(&mut self, line: &[u8]) {
        self.pending = None;
        let Ok(s) = std::str::from_utf8(line) else {
            return;
        };
        if s.is_empty()
            || s.starts_with(char::is_whitespace)
            || s.starts_with(['@', '#'])
            || sensitive(s)
            || s.contains(['=', '`'])
            || s.contains("$(")
            || s.split(|c: char| !c.is_alphanumeric() && c != '_')
                .any(|w| {
                    ["export", "unset", "alias", "unalias"]
                        .iter()
                        .any(|name| w.eq_ignore_ascii_case(name))
                })
        {
            return;
        }
        self.pending = cwd().map(|dir| (bounded(s, 256), dir));
    }
    pub fn finish(&mut self, status: u8) {
        if let Some((command, cwd)) = self.pending.take() {
            if self.recent.len() == 5 {
                self.recent.pop_front();
            }
            self.recent
                .push_back(json!({ "command":command,"cwd":cwd,"status":status }));
        }
    }
    pub fn snapshot(&self, status: u8) -> Value {
        let Ok(path) = std::env::current_dir() else {
            return Value::Null;
        };
        let Some(dir) = path.to_str() else {
            return Value::Null;
        };
        let dir = bounded(dir, 512);
        let mut recent = self.recent.clone();
        loop {
            let value = json!({"cwd":dir,"last_status":status,"recent_commands":recent});
            if value.to_string().len() <= 2048 {
                return value;
            }
            if recent.pop_front().is_none() {
                return Value::Null;
            }
        }
    }
}

#[test]
fn bounded_private_history() {
    let mut c = Context::default();
    for line in [
        b" echo".as_slice(),
        b"foo=bar",
        b"export X",
        b"unset X",
        b"alias a",
        b"unalias a",
        b"echo ToKen",
        b"echo private key",
        b"echo \x1b",
        b"echo \xff",
        b"@@status",
    ] {
        c.begin(line);
        c.finish(1);
    }
    assert!(c.recent.is_empty());
    for n in 0..6 {
        c.begin(format!("echo {n}").as_bytes());
        c.finish(n)
    }
    assert_eq!(c.recent.len(), 5);
    assert_eq!(c.recent[0]["status"], 1);
    c.begin("测".repeat(100).as_bytes());
    c.finish(7);
    let cmd = c.recent[4]["command"].as_str().unwrap();
    assert!(cmd.ends_with('…') && cmd.len() <= 256);
    for item in &mut c.recent {
        item["cwd"] = json!("x".repeat(512))
    }
    let v = c.snapshot(9);
    assert!(v.to_string().len() <= 2048);
    let entries = v["recent_commands"].as_array().unwrap();
    assert!(entries.len() < 5);
    assert_eq!(entries.last().unwrap()["status"], 7);
}
