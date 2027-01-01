//! 会话选择只保存目标及配置指纹。任何需要认证的路径都从同一次安全读取解析并校验。
use super::{
    Config, Source, document, location, read, select,
    storage::{self, Snapshot},
};
use crate::agent::{Control, Mode, approval, models};
use serde::{Deserialize, Serialize};
use std::{
    fs::Metadata,
    io::{self, Read, Write},
    os::unix::fs::MetadataExt,
    time::{Duration, Instant},
};
use toml::{Table, Value};

pub(crate) const RETRY: &str = "配置已变更，请核对当前模型后重试";
const INVALID: &str = "会话选择无效";
const LIMIT: usize = 4096;

// 与 stamp 的元数据部分一致。作业表轮询只做 stat，不打开配置或凭据。
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct JobConfig(u64, u64, i64, i64);

impl JobConfig {
    pub(crate) fn current() -> Option<Self> {
        let path = location("XDG_CONFIG_HOME", ".config", "config.toml")?;
        let m = path.symlink_metadata().ok()?;
        Some(Self(m.dev(), m.ino(), m.ctime(), m.ctime_nsec()))
    }

    pub(crate) fn stale(self) -> bool {
        Some(self) != Self::current()
    }
}

fn hash(data: &str) -> String {
    ring::digest::digest(&ring::digest::SHA256, data.as_bytes())
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
pub(super) fn stamp(text: &str, m: &Metadata) -> String {
    hash(&format!(
        "{}:{}:{}:{}:{}",
        m.dev(),
        m.ino(),
        m.ctime(),
        m.ctime_nsec(),
        text
    ))
}

// 规范化序列化沿用保存事务。provider 表只含协议、原始端点及认证引用。
pub(super) fn binding(
    instance: &str,
    provider: &Table,
    model: &str,
    rules: Option<&Value>,
) -> Result<(String, String), &'static str> {
    let auto = rules
        .and_then(|v| v.get("auto"))
        .and_then(Value::as_table)
        .ok_or("信任记录需要 auto 规则")?;
    let mut identity = String::new();
    storage::section(provider, "", &mut identity)?;
    let target = hash(&format!("{instance}\0{identity}\0{model}"));
    let mut scope = target.clone();
    storage::section(auto, "", &mut scope)?;
    Ok((format!("{target}{}", hash(instance)), hash(&scope)))
}

// D9 旧键只有目标摘要，无法枚举其模型。删除后禁止同名实例再匹配旧键。
pub(super) fn revoked(instance: &str) -> String {
    format!("{}{}", "0".repeat(64), hash(instance))
}

pub(super) fn forget(table: &mut Table, instance: &str) {
    if let Some(records) = table
        .get_mut("permissions")
        .and_then(|p| p.get_mut("trust"))
        .and_then(Value::as_table_mut)
    {
        let owner = hash(instance);
        records.retain(|key, _| key.len() == 64 || !key.ends_with(&owner));
        if records.keys().any(|key| key.len() == 64) {
            records.insert(revoked(instance), "0".repeat(64).into());
        }
    }
}

pub(super) fn trusted(
    records: &std::collections::BTreeMap<String, String>,
    instance: &str,
    target: &str,
    scope: &String,
) -> bool {
    records.get(target) == Some(scope)
        || (!records.contains_key(&revoked(instance))
            && target.get(..64).and_then(|key| records.get(key)) == Some(scope))
}

#[derive(Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct View {
    pub(super) stamp: String,
    pub(super) target: Option<(String, String)>,
    pub(crate) ask: bool,
}

pub(super) fn effective(
    mut table: Table,
    view: Option<&View>,
) -> Result<(Config, Source), &'static str> {
    let (default, source) = select(&table)?;
    let Some(View {
        target: Some((provider, model)),
        ask,
        ..
    }) = view
    else {
        return Ok((default, source));
    };
    let same = default.permissions.instance == *provider && default.model == *model;
    if table.contains_key("version") {
        let agent = table
            .get_mut("agent")
            .and_then(Value::as_table_mut)
            .ok_or(INVALID)?;
        agent.insert("provider".into(), provider.clone().into());
        agent.insert("model".into(), model.clone().into());
    } else if provider == "default" {
        table.insert("model".into(), model.clone().into());
    } else {
        return Err(INVALID);
    }
    let (mut cfg, source) = select(&table)?;
    if !same && cfg.permissions.trust.is_none() {
        cfg.permissions.bound = false;
    }
    if *ask {
        cfg.permissions.mode = Mode::Ask;
    }
    Ok((cfg, source))
}

pub(in crate::agent) fn local(view: Option<&View>) -> Result<(Config, Source), &'static str> {
    let path = location("XDG_CONFIG_HOME", ".config", "config.toml").ok_or(INVALID)?;
    let (text, meta) = read(&path).map_err(|_| "配置读取失败")?;
    if let Some(v) = view
        && v.stamp != stamp(&text, &meta)
    {
        return Err(RETRY);
    }
    effective(document(&text)?, view)
}

// 名称和列表归属必须取自同一份只读快照。旧配置已规范化为 default。
pub(crate) fn completion_data<'a>(
    selection: Option<&View>,
    listing: Option<&'a (View, models::Listing)>,
    target: Option<&str>,
) -> Option<(Vec<String>, &'a [String])> {
    let snapshot = Snapshot::load().ok()?;
    let providers = snapshot.draft.get("providers")?.as_table()?;
    let default = snapshot.draft.get("agent")?.get("provider")?.as_str()?;
    let ids = listing.and_then(|(previous, page)| {
        let stamp = snapshot.stamp();
        if previous.stamp != stamp {
            return None;
        }
        let wanted = match (target, selection) {
            (Some(name), _) => name,
            (None, Some(view)) if view.stamp != stamp => return None,
            (None, Some(view)) => view.instance(default),
            (None, None) => default,
        };
        (previous.instance(default) == wanted && providers.contains_key(wanted))
            .then_some(page.ids.as_slice())
    });
    Some((providers.keys().cloned().collect(), ids.unwrap_or_default()))
}

impl View {
    fn instance<'a>(&'a self, default: &'a str) -> &'a str {
        self.target.as_ref().map_or(default, |t| t.0.as_str())
    }

    pub(crate) fn resolve(
        &self,
        id: &str,
        listed: Option<&Self>,
    ) -> Result<(String, String), &'static str> {
        let snapshot = Snapshot::load()?;
        if snapshot.stamp() != self.stamp {
            return Err(RETRY);
        }
        let (cfg, _) = effective(snapshot.draft.clone(), Some(self))?;
        // 仅用同一配置、同一实例的发现结果消歧，切换仍须重新在线校验。
        let listed = listed.is_some_and(|previous| {
            let instance = previous
                .target
                .as_ref()
                .map(|t| t.0.as_str())
                .or_else(|| snapshot.draft.get("agent")?.get("provider")?.as_str());
            previous.stamp == self.stamp && instance == Some(cfg.permissions.instance.as_str())
        });
        if !listed
            && id != cfg.model
            && let Some((name, model)) = id.split_once('/')
            && snapshot
                .draft
                .get("providers")
                .and_then(|v| v.get(name))
                .is_some()
        {
            return Ok((name.into(), model.into()));
        }
        Ok((cfg.permissions.instance.clone(), id.into()))
    }

    pub(crate) fn current() -> Self {
        let stamp = location("XDG_CONFIG_HOME", ".config", "config.toml")
            .and_then(|p| read(&p).ok())
            .map(|(s, m)| stamp(&s, &m))
            .unwrap_or_default();
        Self {
            stamp,
            ..Self::default()
        }
    }
    pub(crate) fn same_snapshot(&self, other: &Self) -> bool {
        self.stamp == other.stamp
    }

    pub(crate) fn alternate_provider(&self) -> bool {
        self.target
            .as_ref()
            .is_some_and(|(name, _)| target(None).is_none_or(|default| default.instance != *name))
    }

    pub(crate) fn fresh(&self) -> bool {
        self.stamp == Self::current().stamp
    }
    pub(crate) fn pipe(&self) -> io::Result<io::PipeReader> {
        let (r, mut w) = io::pipe()?;
        self.send(&mut w)?;
        Ok(r)
    }
    fn send(&self, w: &mut impl Write) -> io::Result<()> {
        let data = serde_json::to_vec(self)?;
        if data.len() > LIMIT {
            return Err(io::Error::other(INVALID));
        }
        w.write_all(&data)
    }
    pub(crate) fn receive(r: impl Read) -> io::Result<Self> {
        let mut data = Vec::new();
        r.take(LIMIT as u64 + 1).read_to_end(&mut data)?;
        if data.len() > LIMIT {
            return Err(io::Error::other(INVALID));
        }
        let v: Self = serde_json::from_slice(&data).map_err(|_| io::Error::other(INVALID))?;
        v.check().map_err(io::Error::other)?;
        Ok(v)
    }
    fn check(&self) -> Result<(), &'static str> {
        if (!self.stamp.is_empty()
            && (self.stamp.len() != 64 || !self.stamp.bytes().all(|c| c.is_ascii_hexdigit())))
            || self.target.as_ref().map_or(self.ask, |(p, m)| {
                !(1..=64).contains(&p.len())
                    || !p
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
                    || m.len() > 512
                    || !models::visible(m)
            })
        {
            return Err(INVALID);
        }
        Ok(())
    }
}

// 各字段独立限长，避免大规则遮住后续权限。先转义，再按 UTF-8 边界截断。
fn preview_field(value: impl std::fmt::Debug) -> String {
    // 11 个动态字段连同省略标记、实例名和固定提示须放入 16 KiB。
    const MAX: usize = 1400;
    let mut text = format!("{value:?}");
    if text.len() > MAX {
        text.truncate(text.floor_char_boundary(MAX));
        text.push_str("…（其余内容已省略）");
    }
    text
}

// D7/D6 的内部管理作业。父进程限定候选目标，子进程仅在控制终端复核。
pub(crate) struct Switch {
    before: Snapshot,
    candidate: View,
    persistent: bool,
}
impl Switch {
    pub(crate) fn new(
        target: Option<(String, String)>,
        previous: Option<&View>,
    ) -> Result<Self, &'static str> {
        let before = Snapshot::load()?;
        let stamp = before.stamp();
        if previous.is_some_and(|v| v.stamp != stamp) {
            return Err(RETRY);
        }
        let candidate = View {
            stamp,
            target,
            ask: false,
        };
        candidate.check()?;
        effective(before.draft.clone(), Some(&candidate))?;
        Ok(Self {
            before,
            candidate,
            persistent: false,
        })
    }
    pub(crate) fn candidate(&self) -> &View {
        &self.candidate
    }

    pub(crate) fn persist(mut self) -> Self {
        self.persistent = true;
        self
    }

    fn grants(&self, remember: bool) -> Result<Table, &'static str> {
        let mut table = self.before.draft.clone();
        let (cfg, _) = effective(table.clone(), Some(&self.candidate))?;
        grants(&mut table, remember.then_some(&cfg))?;
        Ok(table)
    }
    // 父子进程分别重建预期配置。旧单目标授权只留给原目标。
    fn draft(&self, remember: bool) -> Result<Table, &'static str> {
        let mut table = if remember
            || (self.persistent
                && self
                    .before
                    .draft
                    .get("permissions")
                    .and_then(|p| p.get("auto"))
                    .is_some())
        {
            self.grants(remember)?
        } else {
            self.before.draft.clone()
        };
        if self.persistent {
            let (name, model) = self.candidate.target.as_ref().ok_or(INVALID)?;
            let agent = table
                .get_mut("agent")
                .and_then(Value::as_table_mut)
                .ok_or(INVALID)?;
            agent.insert("provider".into(), name.clone().into());
            agent.insert("model".into(), model.clone().into());
        }
        Ok(table)
    }

    pub(crate) fn review(&self, mut reply: io::PipeWriter) -> Result<(), &'static str> {
        let mut candidate = self.candidate.clone();
        if !candidate.fresh() {
            return Err(RETRY);
        }
        let (cfg, source) = effective(self.before.draft.clone(), Some(&self.candidate))?;
        let mut remember = false;

        if self.candidate.target.is_some() && cfg.permissions.needs_review() {
            match ask(&self.before.draft, &cfg, &source)? {
                Some(approval::Answer::Yes) => remember = true,
                Some(approval::Answer::Ask) => candidate.ask = true,
                _ => return Err("已取消切换"),
            }
        }
        if remember || self.persistent {
            let mut pending = Snapshot::load()?;
            if pending.stamp() != candidate.stamp {
                return Err(RETRY);
            }
            pending.draft = self.draft(remember)?;
            pending.save()?;
            let saved = Snapshot::load()?;
            if saved.draft != pending.draft {
                return Err(RETRY);
            }
            candidate.stamp = saved.stamp();
        }
        candidate.send(&mut reply).map_err(|_| INVALID)
    }
    pub(crate) fn validate(&self, reply: io::PipeReader) -> Result<Option<View>, &'static str> {
        let v = View::receive(reply).map_err(|_| INVALID)?;
        if v.target != self.candidate.target {
            return Err(INVALID);
        }
        let current = Snapshot::load()?;
        if current.stamp() != v.stamp {
            return Err(RETRY);
        }
        let (cfg, _) = effective(current.draft.clone(), Some(&v))?;
        if self.persistent {
            let (original, _) = effective(self.before.draft.clone(), Some(&self.candidate))?;
            let review = original.permissions.needs_review();
            if v.stamp == self.candidate.stamp
                || (v.ask && !review)
                || current.draft != self.draft(review && !v.ask)?
            {
                return Err(RETRY);
            }
            return Ok(None);
        }
        if v.stamp != self.candidate.stamp
            && (v.ask
                || v.target.is_none()
                || !cfg.permissions.bound
                || current.draft != self.grants(true)?)
        {
            return Err(RETRY);
        }
        if v.target.is_some() && !v.ask && cfg.permissions.needs_review() {
            return Err(INVALID);
        }
        Ok(v.target.is_some().then_some(v))
    }
}

// 在改变实例之前将旧绑定显式化。记住新目标时仅追加对应规则摘要。
pub(super) fn freeze(draft: &mut Table) -> Result<(), &'static str> {
    if draft
        .get("permissions")
        .and_then(|v| v.get("auto"))
        .is_some()
        && draft
            .get("permissions")
            .and_then(|v| v.get("trust"))
            .is_none()
    {
        grants(draft, None)?;
    }
    Ok(())
}

pub(super) fn grants(table: &mut Table, remember: Option<&Config>) -> Result<(), &'static str> {
    let (default, _) = select(table)?;

    let record = |c: &Config| {
        let name = &c.permissions.instance;
        let provider = table
            .get("providers")
            .and_then(|v| v.get(name))
            .and_then(Value::as_table)
            .ok_or(INVALID)?;
        binding(name, provider, &c.model, table.get("permissions"))
    };
    let mut records = Table::new();
    if let Some(existing) = &default.permissions.trust {
        for (k, v) in existing {
            records.insert(k.clone(), v.clone().into());
        }
    } else if default.permissions.bound {
        let (k, v) = record(&default)?;
        records.insert(k, v.into());
    }
    if let Some(cfg) = remember {
        let (k, v) = record(cfg)?;
        records.insert(k, v.into());
    }
    table
        .get_mut("permissions")
        .and_then(Value::as_table_mut)
        .ok_or(INVALID)?
        .insert("trust".into(), records.into());
    Ok(())
}

pub(super) fn ask(
    table: &Table,
    cfg: &Config,
    source: &Source,
) -> Result<Option<approval::Answer>, &'static str> {
    let r = &cfg.permissions.auto;
    let name = &cfg.permissions.instance;
    let provider = table
        .get("providers")
        .and_then(|v| v.get(name))
        .and_then(Value::as_table)
        .ok_or(INVALID)?;
    let endpoint = provider
        .get("base_url")
        .and_then(Value::as_str)
        .ok_or(INVALID)?;
    let (id, _) = binding(name, provider, &cfg.model, table.get("permissions"))?;
    let reviewer = r.reviewer.as_ref().map_or_else(
        || "无".into(),
        |v| {
            format!(
                "端点 {} 模型 {} 动作 {} 策略 {} 扩展材料与元数据核查 {} 继承凭据 {}",
                preview_field(&v.endpoint),
                preview_field(&v.model),
                preview_field(&v.actions),
                preview_field(&v.policy),
                v.extended,
                v.inherit
            )
        },
    );
    let preview = format!(
        "提供商 {name} 端点 {} 模型 {} 认证 {} 目标摘要 {:.16}\n工作区 {} 本地读写 {} 命令 {} 结果外发 {} 拒绝 {} 回退 {} 独立审查 {reviewer}",
        preview_field(endpoint),
        preview_field(&cfg.model),
        source.label(),
        id,
        preview_field(&r.workspace),
        preview_field(&r.allow),
        preview_field(&r.commands),
        preview_field(&r.send_results),
        preview_field(&r.deny),
        if r.fallback == crate::agent::permissions::Fallback::Ask {
            "ask"
        } else {
            "deny"
        }
    );
    let ctl = Control {
        budget: Default::default(),
        cancelled: &|| false,
        now: &Instant::now,
        deadline: Some(Instant::now() + Duration::from_secs(60)),
    };
    Ok(approval::challenge(&ctl, 0, &preview, true))
}

#[cfg(test)]
mod tests;

#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct Target {
    pub instance: String,
    pub model: String,
    pub(crate) identity: String,
}
fn identity(snapshot: &Snapshot, name: &str) -> Option<String> {
    let mut encoded = String::new();
    storage::section(
        snapshot.draft.get("providers")?.get(name)?.as_table()?,
        "",
        &mut encoded,
    )
    .ok()?;
    Some(hash(&encoded))
}
pub(crate) fn target(view: Option<&View>) -> Option<Target> {
    let snapshot = Snapshot::load().ok()?;
    if view.is_some_and(|v| v.stamp != snapshot.stamp()) {
        return None;
    }
    let agent = snapshot.draft.get("agent")?;
    let (instance, model) = view.and_then(|v| v.target.clone()).unwrap_or((
        agent.get("provider")?.as_str()?.into(),
        agent.get("model")?.as_str()?.into(),
    ));
    if !models::visible(&model) {
        return None;
    }
    Some(Target {
        identity: identity(&snapshot, &instance)?,
        instance,
        model,
    })
}
pub(crate) fn valid_targets() -> impl Fn(&Target) -> bool {
    let snapshot = Snapshot::load().ok();
    move |t| {
        snapshot
            .as_ref()
            .and_then(|s| identity(s, &t.instance))
            .as_ref()
            == Some(&t.identity)
    }
}
