//! Only the interactive parent records input. No history, environment or output capture.
use serde_json::{Value, json};
use std::collections::VecDeque;

#[derive(Default, Clone)]
pub struct Context {
    recent: std::sync::Arc<VecDeque<Value>>,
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
    (!sensitive(path)).then(|| path.to_owned())
}

impl Context {
    pub fn begin(&mut self, line: &[u8]) {
        self.pending = None;
        let Ok(s) = std::str::from_utf8(line) else {
            return;
        };
        if s.len() > 8192
            || s.is_empty()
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
        self.pending = cwd().map(|dir| (s.to_owned(), dir));
    }
    pub fn finish(&mut self, status: u8) {
        if let Some((command, cwd)) = self.pending.take() {
            let recent = std::sync::Arc::make_mut(&mut self.recent);
            if recent.len() == 5 {
                recent.pop_front();
            }
            recent.push_back(json!({ "command":command,"cwd":cwd,"status":status }));
        }
    }
    // Check the original fields before shortening them for the wire.
    pub fn history(&self, limit: usize, reject: impl Fn(&str) -> bool) -> Option<Value> {
        let mut entries = VecDeque::new();
        for row in self.recent.iter().rev().take(limit) {
            let command = row["command"].as_str()?;
            let dir = row["cwd"].as_str()?;
            if reject(command) || reject(dir) {
                return None;
            }
            entries.push_front(json!({"command":bounded(command,256),"cwd":bounded(dir,512),"status":row["status"]}));
        }
        if limit == 1 {
            return Some(
                json!({"last":entries.pop_back(),"stderr":null,"gap":"No reliable terminal capture. A null last means no eligible command."}),
            );
        }
        loop {
            let value = json!({"recent_commands":entries});
            if value.to_string().len() <= 2048 {
                return Some(value);
            }
            entries.pop_front()?;
        }
    }
}

pub fn directory(path: &str) -> Value {
    json!({"cwd":bounded(path,512)})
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
    let last = c.history(1, |_| false).unwrap();
    let cmd = last["last"]["command"].as_str().unwrap();
    assert!(cmd.ends_with('…') && cmd.len() <= 256);
    for item in std::sync::Arc::make_mut(&mut c.recent) {
        item["cwd"] = json!("x".repeat(512))
    }
    let v = c.history(5, |_| false).unwrap();
    assert!(v.to_string().len() <= 2048);
    let entries = v["recent_commands"].as_array().unwrap();
    assert!(entries.len() < 5);
    assert_eq!(entries.last().unwrap()["status"], 7);
}

#[test]
fn sensitive_history_rejects_the_entire_batch() {
    for command in ["echo password", "echo private key"] {
        let mut context = Context::default();
        for line in [command, "false"] {
            context.pending = Some((line.into(), "/tmp".into()));
            context.finish(1);
        }
        assert!(context.history(2, sensitive).is_none());
    }
}
