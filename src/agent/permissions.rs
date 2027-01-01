//! 权限快照只由用户配置和显式 CLI 构造。模型不能选择模式或修改规则。
use super::{Control, End, approval::confirm_checked, output};
use serde::Deserialize;
use std::{
    io::Write,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, Copy, Default, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Mode {
    #[default]
    Ask,
    Auto,
    Full,
}

impl Mode {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::Auto => "auto",
            Self::Full => "full",
        }
    }

    pub(crate) fn parse(s: &str) -> Option<Self> {
        match s {
            "ask" => Some(Self::Ask),
            "auto" => Some(Self::Auto),
            "full" => Some(Self::Full),
            _ => None,
        }
    }
}

pub(super) const COMMANDS: &str = include_str!("commands.txt");
pub(super) fn supported(program: &str, args: &[&str]) -> bool {
    COMMANDS.lines().any(|line| {
        line.split_ascii_whitespace()
            .eq(std::iter::once(program).chain(args.iter().copied()))
    })
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Permissions {
    pub mode: Mode,
    pub grants: Vec<String>,
    #[serde(skip)]
    pub recipient: String,
    #[serde(skip)]
    pub stamp: String,
    pub auto: Rules,
    pub trust: Option<std::collections::BTreeMap<String, String>>,
    #[serde(skip)]
    pub instance: String,
    #[serde(skip)]
    pub raw_endpoint: String,
    #[serde(skip)]
    pub consent: Option<PathBuf>,
    #[serde(skip)]
    // 仅表示目标与规则绑定。执行动作时仍须核对当前工作区。
    pub bound: bool,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Rules {
    pub workspace: PathBuf,
    endpoint: String,
    model: String,
    pub allow: Vec<String>,
    pub commands: Vec<Vec<String>>,
    pub send_results: Vec<String>,
    pub deny: Vec<String>,
    pub fallback: Fallback,
    pub reviewer: Option<Reviewer>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Reviewer {
    #[serde(default)]
    pub extended: bool,
    #[serde(skip)]
    pub legacy: bool,
    #[serde(skip)]
    pub inherit: bool,
    #[serde(skip)]
    pub primary_key: Option<String>,
    #[serde(skip)]
    pub goal: String,
    #[serde(default)]
    pub endpoint: String,
    #[serde(default)]
    pub model: String,
    pub api_key_env: Option<String>,
    pub actions: Vec<String>,
    pub policy: String,
}

#[derive(Default, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub(super) enum Fallback {
    #[default]
    Ask,
    Deny,
}

pub(super) const MAX_GRANTS: usize = 128;

impl Permissions {
    pub fn parse(
        value: Option<&toml::Value>,
        base: &str,
        model: &str,
    ) -> Result<Self, &'static str> {
        let Some(value) = value else {
            return Ok(Self {
                recipient: model.into(),
                raw_endpoint: base.into(),
                ..Self::default()
            });
        };
        let mut p: Self = value
            .clone()
            .try_into()
            .map_err(|_| "权限配置格式、模式或字段无效")?;
        if let Some(records) = &p.trust
            && records.iter().any(|(k, v)| {
                !matches!(k.len(), 64 | 128)
                    || v.len() != 64
                    || [k, v].iter().any(|s| {
                        !s.bytes()
                            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
                    })
            })
        {
            return Err("信任记录摘要无效");
        }
        if let Some(v) = &mut p.auto.reviewer {
            let table = value
                .get("auto")
                .and_then(|a| a.get("reviewer"))
                .ok_or("缺少审查配置")?;
            v.legacy = table.get("endpoint").is_some()
                && table.get("model").is_some()
                && table.get("extended").is_none()
                && v.model.trim() != model.trim();
            if table.get("endpoint").is_none() {
                v.endpoint = base.into();
                v.inherit = v.api_key_env.is_none();
            }
            if table.get("model").is_none() {
                v.model = model.into();
            }
        }
        let r = &p.auto;
        let known = |s: &String| {
            matches!(
                s.as_str(),
                "change_directory"
                    | "session_context"
                    | "session_last"
                    | "session_history"
                    | "read_file"
                    | "search_text"
                    | "replace_text"
                    | "run_command"
            )
        };
        if r.allow.iter().any(|s| !known(s) || s == "run_command")
            || r.send_results.iter().any(|s| !known(s))
            || r.deny
                .iter()
                .any(|s| !known(s) && s != "delete_file" && s != "send_results")
            || r.commands.iter().any(|cmd| {
                !cmd.split_first().is_some_and(|(exe, args)| {
                    supported(exe, &args.iter().map(String::as_str).collect::<Vec<_>>())
                })
            })
        {
            return Err("权限规则含未知动作或不支持的命令参数");
        }
        if let Some(v) = &r.reviewer
            && (v.model.trim().is_empty()
                || v.model.contains(char::is_control)
                || v.policy.trim().is_empty()
                || v.actions.is_empty()
                || v.actions.iter().any(|a| {
                    !matches!(a.as_str(), "replace_text" | "run_command" | "send_results")
                })
                || super::config::endpoint(&v.endpoint).is_none()
                || v.api_key_env
                    .as_ref()
                    .is_some_and(|k| !super::config::valid_name(k)))
        {
            return Err("独立审查器须配置有效端点、策略和允许送审的动作");
        }
        if value.get("auto").is_some()
            && (!r.workspace.is_absolute()
                || r.endpoint.is_empty()
                || r.model.trim().is_empty()
                || super::config::endpoint(&r.endpoint).is_none())
        {
            return Err("自动审批须绑定绝对工作区、模型和端点");
        }
        if p.grants.len() > MAX_GRANTS
            || p.grants
                .iter()
                .any(|s| s.len() != 64 || !s.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return Err("工作区许可摘要无效");
        }
        p.recipient = model.into();
        p.raw_endpoint = base.into();
        p.bound = r.endpoint == base && r.model == model;
        Ok(p)
    }

    pub fn matches_scope(&self) -> bool {
        self.bound && self.auto.matches_workspace()
    }

    pub fn needs_review(&self) -> bool {
        let r = &self.auto;
        !self.bound
            && (!r.allow.is_empty()
                || !r.commands.is_empty()
                || !r.send_results.is_empty()
                || r.reviewer.is_some())
    }

    pub(super) fn fresh(&self) -> bool {
        self.stamp.is_empty()
            || super::config::storage::Snapshot::load().is_ok_and(|s| s.stamp() == self.stamp)
    }

    pub fn enter(&self, control: &Control<'_>, endpoint: &str, model: &str) -> Result<(), End> {
        let mode = match self.mode {
            Mode::Ask => "ask 待我审批",
            Mode::Auto if self.matches_scope() => "auto 自动审批",
            Mode::Auto => "auto 未匹配授权范围",
            Mode::Full => "full 完全权限",
        };
        writeln!(
            output::stderr().map_err(|_| End::Failed)?,
            "rush: 权限 {mode}，模型 {:?}",
            model
        )
        .map_err(|_| End::Failed)?;
        if self.mode == Mode::Auto
            && self
                .auto
                .reviewer
                .as_ref()
                .is_some_and(|v| v.model.trim() == model.trim())
        {
            writeln!(
                output::stderr().map_err(|_| End::Failed)?,
                "rush: 同模型独立审查存在共同误判风险"
            )
            .map_err(|_| End::Failed)?;
        }
        if self.mode != Mode::Full {
            return Ok(());
        }
        let warning = format!(
            "提供商 {:?}，模型 {:?}，完全权限可跨目录读写、执行任意程序、联网及外发结果到 {:?}。可能造成数据丢失。{}",
            self.instance,
            model,
            endpoint,
            if self.consent.is_some() {
                "本次确认将对当前配置持续生效，可用 @@permissions reset-full 撤销。"
            } else {
                "仅本任务生效。"
            }
        );
        if let Some(path) = &self.consent
            && trusted(path)
        {
            writeln!(
                output::stderr().map_err(|_| End::Failed)?,
                "rush: {warning}"
            )
            .map_err(|_| End::Failed)?;
            return Ok(());
        }
        if confirm_checked(control, 0, &warning, || self.fresh()) != Some(true) {
            return Err(control.stopped().unwrap_or(End::ToolRejected));
        }
        if let Some(path) = &self.consent {
            use std::os::unix::fs::OpenOptionsExt;
            if let Err(error) = std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(path)
            {
                if error.kind() != std::io::ErrorKind::AlreadyExists {
                    return Err(End::Failed);
                }
                if !trusted(path)
                    && let Ok(mut err) = output::stderr()
                {
                    let _ = writeln!(
                        err,
                        "rush: 警告：同名确认文件不可信，本次确认不会持久化，下次仍会询问。"
                    );
                }
            }
        }
        Ok(())
    }
}

fn trusted(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    path.symlink_metadata().is_ok_and(|m| {
        m.is_file()
            && m.uid() == nix::unistd::geteuid().as_raw()
            && m.mode() & 0o7777 == 0o600
            && m.nlink() == 1
    })
}

impl Rules {
    pub fn matches_workspace(&self) -> bool {
        std::env::current_dir().is_ok_and(|cwd| cwd == self.workspace)
    }
}

#[test]
fn example_covers_all_templates_and_rejects_extra_arguments() {
    let sample: toml::Table = include_str!("../../examples/config.toml").parse().unwrap();
    let p = Permissions::parse(
        sample.get("permissions"),
        "http://127.0.0.1:18080/v1",
        "fixture",
    )
    .unwrap();
    assert_eq!(p.mode, Mode::Ask);
    assert!(p.auto.send_results.is_empty());
    assert_eq!(
        p.auto
            .commands
            .iter()
            .map(|cmd| cmd.join(" "))
            .collect::<Vec<_>>(),
        COMMANDS.lines().collect::<Vec<_>>()
    );
    assert!(!supported("/usr/bin/cat", &["other.txt"]));
    assert!(!supported("/usr/bin/git", &["--version", "status"]));
    assert!(!supported("/usr/bin/python3", &["-c", "pass"]));
}
