use super::{Action, Answer, Control, End, Gate, scoped_challenge};
use crate::agent::config::storage::Snapshot;
use crate::agent::permissions::MAX_GRANTS;
use std::{fs, os::unix::fs::MetadataExt};
use toml::{Table, Value};

#[derive(Default)]
pub(super) struct Grants {
    pub task: Vec<String>,
    pub session: Option<Vec<String>>,
    pub pending: Vec<String>,
    monitor: Option<std::os::unix::net::UnixDatagram>,
    raw: String,
    paths: Vec<String>,
}

fn identity(path: &str) -> Option<String> {
    let m = fs::metadata(path).ok()?;
    Some(format!(
        "{:?}",
        (
            fs::canonicalize(path).ok()?,
            m.dev(),
            m.ino(),
            m.len(),
            m.ctime(),
            m.ctime_nsec(),
            m.mtime(),
            m.mtime_nsec()
        )
    ))
}

impl Gate {
    pub(in crate::agent) fn begin(
        &mut self,
        ctx: Option<&crate::relocation::Interactive>,
    ) -> Result<(), End> {
        self.grants.session = ctx.map(|c| c.grants.clone());
        self.grants.monitor = ctx
            .map(|c| c.channel.monitor())
            .transpose()
            .map_err(|_| End::Failed)?;
        Ok(())
    }
    pub(super) fn active(&self) -> bool {
        self.grants
            .monitor
            .as_ref()
            .is_none_or(crate::relocation::Channel::active)
    }
    pub(in crate::agent) fn bind(&mut self, raw: &str, paths: Vec<String>) {
        self.grants.raw = raw.into();
        self.grants.paths = paths;
    }
    pub(super) fn key(&self, action: Action<'_>) -> Option<String> {
        let g = &self.grants;
        if g.raw.is_empty()
            || matches!(self.tool.as_str(), "session_last" | "session_history")
            || matches!(action, Action::LocalRead | Action::Blocked)
        {
            return None;
        }
        let cwd = std::env::current_dir().ok()?;
        let dir = fs::metadata(".").ok()?;
        let targets = g
            .paths
            .iter()
            .map(|p| identity(p))
            .collect::<Option<Vec<_>>>()?;
        // Call ids and already authorized message counts change every round.
        let detail = match action {
            Action::Send {
                endpoint, delta, ..
            } => format!("send {endpoint:?} {delta:?}"),
            _ => action.preview(),
        };
        let p = &self.permissions;
        let bytes = serde_json::to_vec(&(
            "rush-e3",
            cwd,
            dir.dev(),
            dir.ino(),
            &p.instance,
            &p.raw_endpoint,
            &p.recipient,
            &self.tool,
            &g.raw,
            targets,
            detail,
        ))
        .ok()?;
        Some(
            ring::digest::digest(&ring::digest::SHA256, &bytes)
                .as_ref()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect(),
        )
    }
    pub(super) fn granted(&self, a: Action<'_>) -> bool {
        let g = &self.grants;
        self.key(a).is_some_and(|k| {
            (g.task.contains(&k)
                || g.session.as_ref().is_some_and(|v| v.contains(&k))
                || g.pending.contains(&k)
                || self.permissions.grants.contains(&k))
                && self.permissions.fresh()
        })
    }
    pub(super) fn request(
        &mut self,
        ctl: &Control<'_>,
        n: usize,
        a: Action<'_>,
        key: String,
    ) -> bool {
        // Only the recipient and scope instructions may use the extra terminal budget.
        let action = a.preview();
        if action.len() > super::ACTION_LIMIT {
            return false;
        }
        let session = self.grants.session.is_some();
        let configured = !self.permissions.stamp.is_empty();
        let persistent = configured
            && merged(
                self.permissions
                    .grants
                    .iter()
                    .chain(&self.grants.pending)
                    .chain([&key]),
            )
            .is_some();
        let preview = format!(
            "{action}\n接收端 {:?} 模型 {:?}\nyes 仅本次，task 到任务结束{}{}，取消任务停止任务内复用",
            self.permissions.raw_endpoint,
            self.permissions.recipient,
            if session {
                "，session 到退出或 @@permissions clear-session"
            } else {
                ""
            },
            if persistent {
                "，remember 到 @@permissions forget-workspace"
            } else if configured {
                "，工作区许可已达上限，请先用 @@permissions forget-workspace 清理"
            } else {
                ""
            }
        );
        let answer = scoped_challenge(ctl, n, &preview, false, Some((session, persistent)), || {
            self.permissions.fresh() && self.key(a).as_ref() == Some(&key)
        });
        if ctl.stopped().is_some()
            || !self.permissions.fresh()
            || self.key(a).as_ref() != Some(&key)
        {
            return false;
        }
        let dest = match answer {
            Some(Answer::Yes) => return true,
            Some(Answer::Task) => &mut self.grants.task,
            Some(Answer::Session) if session => match &mut self.grants.session {
                Some(v) => v,
                None => return false,
            },
            Some(Answer::Remember) if persistent => &mut self.grants.pending,
            _ => return false,
        };
        if dest.contains(&key) {
            return true;
        }
        if dest.len() >= 128 {
            return false;
        }
        dest.push(key);
        true
    }
    pub(in crate::agent) fn finish(
        &mut self,
        ctx: Option<&crate::relocation::Interactive>,
        ctl: &Control<'_>,
    ) -> Result<(), End> {
        if let Some(end) = ctl.stopped() {
            return Err(end);
        }
        let g = &mut self.grants;
        if (!g.pending.is_empty() || g.session.as_ref().is_some_and(|v| !v.is_empty()))
            && g.monitor
                .as_ref()
                .is_some_and(|m| !crate::relocation::Channel::active(m))
        {
            return Err(End::ToolRejected);
        }
        if !g.pending.is_empty() {
            let tty = fs::File::open("/dev/tty").map_err(|_| End::ToolRejected)?;
            let mut s = Snapshot::load().map_err(|_| End::Failed)?;
            if s.stamp() != self.permissions.stamp {
                eprintln!("rush: 配置并发冲突，未保存工作区许可");
                return Err(End::Failed);
            }
            remember(&mut s.draft, &self.permissions.grants, &g.pending)?;
            if let Some(end) = ctl.stopped() {
                return Err(end);
            }
            if super::foreground(&tty) != Ok(true) {
                return Err(End::ToolRejected);
            }
            s.save().map_err(|e| {
                eprintln!("rush: {e}");
                End::Failed
            })?;
        }
        if let (Some(ctx), Some(v)) = (ctx, &g.session)
            && v != &ctx.grants
        {
            ctx.channel.publish(v).map_err(|_| End::Failed)?
        }
        Ok(())
    }
}

#[test]
fn exact_grant_matrix() {
    use super::{Mode, Policy};
    let ctl = Control {
        budget: Default::default(),
        cancelled: &|| false,
        now: &std::time::Instant::now,
        deadline: None,
    };
    let mut gate = Gate::default();
    gate.select("session_history");
    gate.bind("history limit=2", vec![]);
    let send = Action::Send {
        endpoint: "https://example.invalid",
        source: "history",
        delta: "row",
        resend: "",
    };
    assert!(gate.key(send).is_none());
    gate.select("session_last");
    assert!(gate.key(send).is_none());
    gate.select("session_context");
    gate.bind("directory", vec![]);
    let send = Action::Send {
        endpoint: "https://example.invalid",
        source: "directory",
        delta: "cwd",
        resend: "",
    };
    let key = gate.key(send).unwrap();
    for mode in [Mode::Ask, Mode::Auto, Mode::Full] {
        gate.permissions.mode = mode;
        assert_eq!(gate.decide(send, &ctl), Policy::Ask);
        gate.grants.task.push(key.clone());
        assert_eq!(gate.decide(send, &ctl), Policy::Allow);
        gate.permissions.auto.deny.push("send_results".into());
        assert_eq!(gate.decide(send, &ctl), Policy::Deny);
        gate.permissions.auto.deny.clear();
        gate.permissions.recipient = "different".into();
        assert_eq!(gate.decide(send, &ctl), Policy::Ask);
        gate.permissions.recipient.clear();
        gate.grants.task.clear();
    }
    gate.permissions.mode = Mode::Ask;
    gate.select("run_command");
    gate.bind("command", vec!["/usr/bin/wc".into()]);
    let cmd = Action::Command {
        isolation: "test",
        root: ".",
        program: "/usr/bin/wc",
        args: &["-c"],
        input: None,
    };
    gate.grants.task.push(gate.key(cmd).unwrap());
    for (program, args) in [
        ("/usr/bin/wc", &["-c", "extra"][..]),
        ("/bin/sh", &["-c"][..]),
        ("/usr/bin/python3", &["-c"][..]),
    ] {
        assert!(!gate.granted(Action::Command {
            isolation: "test",
            root: ".",
            program,
            args,
            input: None
        }));
    }
}

#[test]
fn target_replacement_and_diff_invalidate_grant() {
    let path = std::env::temp_dir().join(format!("rush-e3-{}", std::process::id()));
    let file = fs::File::create_new(&path).unwrap();
    let mut gate = Gate::default();
    gate.select("replace_text");
    gate.bind("edit", vec![path.to_str().unwrap().into()]);
    let edit = |after| Action::Replace {
        root: "/",
        path: "file",
        before: "",
        after,
    };
    gate.grants.task.push(gate.key(edit("a")).unwrap());
    assert!(gate.granted(edit("a")));
    assert!(!gate.granted(edit("b")));
    fs::remove_file(&path).unwrap();
    fs::File::create_new(&path).unwrap();
    assert!(!gate.granted(edit("a")));
    drop(file);
    fs::remove_file(path).unwrap();
}

fn merged<'a>(keys: impl Iterator<Item = &'a String>) -> Option<Vec<String>> {
    let mut unique = Vec::new();
    for key in keys {
        if !unique.contains(key) {
            if unique.len() == MAX_GRANTS {
                return None;
            }
            unique.push(key.clone());
        }
    }
    Some(unique)
}

fn remember(draft: &mut Table, existing: &[String], pending: &[String]) -> Result<(), End> {
    let keys = merged(existing.iter().chain(pending)).ok_or_else(|| {
        eprintln!("rush: 工作区许可超过 {MAX_GRANTS} 条，未保存，请先用 @@permissions forget-workspace 清理");
        End::Failed
    })?;
    draft
        .entry("permissions")
        .or_insert_with(|| Table::new().into())
        .as_table_mut()
        .ok_or(End::Failed)?
        .insert(
            "grants".into(),
            Value::Array(keys.into_iter().map(Value::String).collect()),
        );
    Ok(())
}

#[test]
fn remember_limits() {
    use crate::agent::permissions::Permissions;
    let mut failures = vec![];
    for (count, pending, expected) in [
        (128, vec![128], None),
        (120, (120..129).collect(), None),
        (127, vec![127], Some(128)),
        (128, vec![42], Some(128)),
        (127, vec![127, 127], Some(128)),
        (128, vec![128, 128], Some(128)),
    ] {
        let mut keys: Vec<_> = (0..count).map(|i| format!("{i:064x}")).collect();
        if pending == [128, 128] {
            keys[127] = keys[0].clone();
        }
        let mut draft: Table = format!("[permissions]\ngrants = {keys:?}").parse().unwrap();
        let load =
            |t: &Table| Permissions::parse(t.get("permissions"), "", "").map(|p| p.grants.len());
        assert_eq!(load(&draft), Ok(count));
        let original = draft.clone();
        let new: Vec<_> = pending.iter().map(|i| format!("{i:064x}")).collect();
        let saved = remember(&mut draft, &keys, &new).is_ok();
        if saved != expected.is_some()
            || load(&draft) != Ok(expected.unwrap_or(count))
            || (!saved && draft != original)
        {
            failures.push(format!(
                "{count}+{pending:?}: saved={saved}, len={}, reload={:?}",
                draft["permissions"]["grants"].as_array().unwrap().len(),
                load(&draft)
            ));
        }
    }
    assert!(failures.is_empty(), "{failures:?}");
}
