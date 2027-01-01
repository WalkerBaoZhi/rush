//! 草稿和受保护的待发布凭据留在父会话。联网、授权确认分别交给前台作业。
use super::{
    credentials::{self, Keyring, Page, Source, System},
    select, selection,
    storage::{
        Snapshot,
        managed::{Store, reference},
    },
};
use crate::{
    agent::{
        approval::Answer,
        chat,
        models::{self, Listing, Query},
    },
    editor::{Editing, hidden, menu},
    shell::Session,
    terminal,
};
use nix::{
    poll::{PollFd, PollFlags, poll},
    sys::memfd::{MFdFlags, memfd_create},
    unistd::{getpgrp, tcgetpgrp},
};
use std::{
    fs::File,
    io::{self, Read, Write},
    os::fd::AsFd,
};
use toml::{Table, Value};

mod connection;
mod permissions;
mod providers;
pub(crate) mod settings;

enum Stop {
    Status(u8),
    Error(io::Error),
}
impl From<io::Error> for Stop {
    fn from(e: io::Error) -> Self {
        Self::Error(e)
    }
}
impl From<&'static str> for Stop {
    fn from(e: &'static str) -> Self {
        Self::Error(io::Error::other(e))
    }
}
type Result<T> = std::result::Result<T, Stop>;
const INVALID: &str = "配置草稿无效";

fn foreground() -> Result<()> {
    if tcgetpgrp(io::stdin()) != Ok(getpgrp()) {
        return Err("配置操作需要前台控制终端".into());
    }
    if terminal::interrupted() {
        return Err(Stop::Status(130));
    }
    Ok(())
}

fn line(title: &str, default: &str) -> Result<String> {
    let out = &mut io::stderr().lock();
    let invalid =
        |message: &'static str| Stop::Error(io::Error::new(io::ErrorKind::InvalidInput, message));
    foreground()?;
    let mut tty = File::open("/dev/tty")?;
    let mut edit = Editing::question()?;
    write!(out, "{title} [{default}] > ")?;
    let mut input = Vec::new();
    loop {
        foreground()?;
        match poll(&mut [PollFd::new(tty.as_fd(), PollFlags::POLLIN)], 80u16) {
            Ok(0) | Err(nix::errno::Errno::EINTR) => continue,
            Err(e) => return Err(io::Error::from(e).into()),
            _ => {}
        }
        let mut b = [0];
        match tty.read(&mut b) {
            Ok(0) => return Err(Stop::Status(0)),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        match b[0] {
            3 => return Err(Stop::Status(130)),
            4 | 27 => return Err(Stop::Status(0)),
            10 | 13 => break,
            8 | 127 => {
                if let Some(c) = std::str::from_utf8(&input)
                    .ok()
                    .and_then(|s| s.chars().next_back())
                {
                    input.truncate(input.len() - c.len_utf8());
                    for _ in 0..unicode_width::UnicodeWidthChar::width(c).unwrap_or(1) {
                        write!(out, "\x08 \x08")?
                    }
                } else {
                    input.clear()
                }
            }
            0..=31 => return Err(invalid("不支持控制字符")),
            _ if input.len() >= 4096 => return Err(invalid("输入过长")),
            c => {
                input.push(c);
                if c.is_ascii() {
                    out.write_all(&b)?
                } else if let Ok(s) = std::str::from_utf8(&input)
                    && let Some(ch) = s.chars().next_back()
                {
                    write!(out, "{}", ch.escape_debug())?
                }
            }
        }
    }
    writeln!(out)?;
    edit.finish()?;
    if input.is_empty() {
        return Ok(default.to_owned());
    }
    String::from_utf8(input).map_err(|_| invalid("输入编码无效"))
}

fn authorize_control(now: std::time::Instant) -> crate::agent::Control<'static> {
    crate::agent::Control {
        budget: crate::agent::Budget::default(),
        cancelled: &terminal::interrupt_pending,
        now: &std::time::Instant::now,
        deadline: Some(now + std::time::Duration::from_secs(60)),
    }
}

pub(super) fn authorize(title: &str) -> std::result::Result<(), &'static str> {
    let denied = "凭据未获授权，已拒绝请求";
    foreground().map_err(|_| denied)?;
    let ctl = authorize_control(std::time::Instant::now());
    let answer = crate::agent::approval::menu::choose(
        title,
        &["cancel", "yes"],
        "[yes/N] > ",
        Some(&ctl),
        || true,
    );
    foreground().map_err(|_| denied)?;
    if answer == Some("yes") {
        Ok(())
    } else {
        Err(denied)
    }
}

#[test]
fn authorize_keeps_sixty_second_deadline() {
    use std::time::{Duration, Instant};
    let ctl = authorize_control(Instant::now());
    assert!(!ctl.approval_expired(Duration::from_secs(45)));
    assert!(ctl.approval_expired(Duration::from_secs(60)));
}

fn choice<'a>(title: &str, choices: &[&'a str]) -> Result<&'a str> {
    foreground()?;
    let answer = crate::agent::approval::menu::choose(title, choices, "[yes/N] > ", None, || true);
    foreground()?;
    Ok(answer.unwrap_or("cancel"))
}

fn confirm(title: &str) -> Result<()> {
    if choice(title, &["cancel", "yes"])? == "yes" {
        Ok(())
    } else {
        Err(Stop::Status(0))
    }
}

struct Wizard<'a> {
    session: &'a mut Session,
    enhanced: bool,
    onboarding: bool,
}
impl Session {
    pub(crate) fn onboard(&mut self, enhanced: bool) -> u8 {
        match (Wizard {
            session: self,
            enhanced,
            onboarding: true,
        })
        .run()
        {
            Ok(()) => {
                println!("配置已保存");
                0
            }
            Err(Stop::Status(code)) => {
                if code == 0 || code == 130 {
                    eprintln!("已取消初始化")
                }
                code
            }
            Err(Stop::Error(e)) => {
                eprintln!("rush: 初始化失败，{e}");
                1
            }
        }
    }
}

impl Wizard<'_> {
    fn choose(&mut self, title: &str, items: &[&str]) -> Result<usize> {
        foreground()?;
        if self.enhanced {
            let options: Vec<_> = items.iter().map(|s| (*s, "")).collect();
            let mut editing = Editing::question()?;
            let result = menu::select(
                &mut File::open("/dev/tty")?,
                &mut io::stderr().lock(),
                title,
                &options,
                false,
                self.onboarding,
                &mut self.session.jobs,
            )?;
            editing.finish()?;
            return match result {
                menu::Choice::Item(i) if i < items.len() => Ok(i),
                menu::Choice::Interrupt => Err(Stop::Status(130)),
                _ => Err(Stop::Status(0)),
            };
        }
        eprintln!("{title}");
        for (i, item) in items.iter().enumerate() {
            eprintln!("{}. {item}", i + 1)
        }
        let value = line("编号（0 取消）", "0")?;
        if value == "0" {
            return Err(Stop::Status(0));
        }
        value
            .parse::<usize>()
            .ok()
            .and_then(|n| n.checked_sub(1))
            .filter(|&i| i < items.len())
            .or_else(|| items.iter().position(|s| *s == value))
            .ok_or("选择无效".into())
    }

    fn provider(&mut self, draft: &mut Table, new_only: bool) -> Result<(String, Option<Page>)> {
        let providers = draft
            .get_mut("providers")
            .and_then(Value::as_table_mut)
            .ok_or(INVALID)?;
        let names: Vec<_> = providers.keys().cloned().collect();
        let labels: Vec<_> = names.iter().map(|name| format!("编辑 {name}")).collect();
        let mut options = vec!["DeepSeek", "自定义 OpenAI Chat Completions"];
        if !new_only {
            options.extend(labels.iter().map(String::as_str));
        }
        let title = if new_only {
            "新建提供商"
        } else {
            "新建提供商或编辑已有实例"
        };
        let choice = self.choose(title, &options)?;
        let existing = choice.checked_sub(2).and_then(|i| names.get(i));
        let name = match existing {
            Some(id) => id.clone(),
            None => {
                let id = line("实例名", if choice == 0 { "deepseek" } else { "" })?;
                if providers.contains_key(&id) {
                    return Err("实例已存在，请选择编辑".into());
                }
                id
            }
        };
        if new_only && (!super::valid_instance(&name) || name.starts_with('-')) {
            eprintln!("rush: 提供商实例名无效");
            return Err(Stop::Status(2));
        }
        if !super::valid_instance(&name) {
            return Err("提供商实例名无效".into());
        }
        let provider = providers
            .get(&name)
            .and_then(Value::as_table)
            .cloned()
            .unwrap_or_default();
        let old = provider.get("base_url").and_then(Value::as_str);
        let url = line(
            "base_url",
            old.unwrap_or(if choice == 0 {
                "https://api.deepseek.com"
            } else {
                ""
            }),
        )?;
        let (provider, pending) =
            self.auth(&name, provider, url, existing.is_some(), choice == 0)?;
        providers.insert(name.clone(), provider.into());
        Ok((name, pending))
    }

    fn auth(
        &mut self,
        name: &str,
        mut provider: Table,
        url: String,
        allow_keep: bool,
        preset: bool,
    ) -> Result<(Table, Option<Page>)> {
        let old = provider.get("base_url").and_then(Value::as_str);
        let old_env = provider.get("api_key_env").cloned();
        let (_, local) =
            super::endpoint(&url).ok_or("端点无效，须为 HTTPS 或字面回环 IP 的 HTTP 地址")?;
        enum Auth {
            Environment,
            Managed(Store),
            Anonymous,
            Keep,
        }
        let mut auth = vec![
            ("环境变量", Auth::Environment),
            ("auto", Auth::Managed(Store::Auto)),
            ("系统密钥环", Auth::Managed(Store::Keyring)),
            ("独立 0600 文件", Auth::Managed(Store::File)),
            ("会话临时", Auth::Managed(Store::Session)),
        ];
        if local {
            auth.push(("无认证", Auth::Anonymous))
        }
        if allow_keep
            && let Ok(source) = Source::parse(&provider, name, local)
            && (!matches!(source, Source::Session(_)) || old == Some(&url))
        {
            auth.push(("保留原凭据引用", Auth::Keep))
        }
        let labels: Vec<_> = auth.iter().map(|(label, _)| *label).collect();
        let method = loop {
            let i = self.choose("认证方式", &labels)?;
            if matches!(
                auth.get(i),
                Some((_, Auth::Managed(Store::Auto | Store::Keyring)))
            ) && !System.available()
            {
                eprintln!("{}", credentials::CHOOSE);
                continue;
            }
            break auth.into_iter().nth(i).ok_or(INVALID)?.1;
        };
        provider.insert("protocol".into(), "openai-chat".into());
        provider.insert("base_url".into(), url.into());
        if !matches!(method, Auth::Keep) {
            provider.remove("credential");
            provider.remove("api_key_env");
        }
        let pending = match method {
            Auth::Environment => {
                let key = line(
                    "环境变量名（勿输入密钥）",
                    if preset { "DEEPSEEK_API_KEY" } else { "" },
                )?;
                if !super::valid_name(&key) {
                    return Err("环境变量名无效".into());
                }
                provider.insert("api_key_env".into(), key.into());
                None
            }
            Auth::Keep | Auth::Anonymous => None,
            Auth::Managed(store) => {
                provider.insert("credential".into(), reference(store, &System)?.into());
                let result = hidden::ask("API Key（隐藏输入，1–1024 字节可见 ASCII） > ")?;
                eprintln!();
                match result {
                    hidden::Outcome::Submitted(secret) => Some(Page::new(secret.expose())?),
                    hidden::Outcome::Interrupted => return Err(Stop::Status(130)),
                    _ => return Err(Stop::Status(0)),
                }
            }
        };
        if old_env.is_some() && old_env.as_ref() == provider.get("api_key_env") {
            eprintln!("保留同名环境变量，本地无法感知变量值变化");
        }
        Ok((provider, pending))
    }

    fn verify(&mut self, snapshot: &Snapshot, name: &str, page: Option<&Page>) -> Result<Listing> {
        let provider = snapshot
            .draft
            .get("providers")
            .and_then(|v| v.get(name))
            .and_then(Value::as_table)
            .ok_or(INVALID)?;
        let (mut cfg, source) = super::resolve(name, provider, Some("pending"), None)?;
        if self.onboarding {
            let target = chat::endpoint_url(&cfg, chat::Endpoint::Models)?;
            confirm(&format!(
                "提供商 {name}，认证 {}，目标 GET {target}\n确认向上述目标发送请求和所选凭据？",
                source.label()
            ))?;
        } else if selection::View::current().stamp != snapshot.stamp() {
            return Err(selection::RETRY.into());
        }
        foreground()?;
        let delivery = if page.is_none()
            && let Source::Session(slot) = &source
        {
            self.session
                .vault
                .deliver(slot.clone(), &cfg.permissions.raw_endpoint)?
        } else {
            None
        };
        let input = if let Some(page) = page {
            let (reader, mut writer) = io::pipe()?;
            writer.write_all(page.bytes())?;
            Some(reader)
        } else {
            None
        };
        let file = File::from(
            memfd_create("rush-onboard", MFdFlags::MFD_CLOEXEC).map_err(io::Error::from)?,
        );
        let output = &file;
        let path = &snapshot.path;
        let existing = !self.onboarding;
        let status = self.session.wizard_job(move || {
            if selection::View::current().stamp != snapshot.stamp() {
                return Err(io::Error::other(selection::RETRY));
            }
            if existing && selection::target(None).is_none_or(|default| default.instance != name) {
                credentials::invalidate();
            }
            if let Some(reader) = input {
                let mut value = credentials::read_value(reader).map_err(io::Error::other)?;
                cfg.api_key.replace(std::mem::take(&mut value.0));
            } else if let Some(value) = source
                .resolve(
                    path,
                    &cfg.permissions.raw_endpoint,
                    &cfg.model,
                    crate::paths::lookup,
                    delivery,
                )
                .map_err(io::Error::other)?
            {
                cfg.api_key.replace(value);
            }
            if selection::View::current().stamp != snapshot.stamp() {
                return Err(io::Error::other(selection::RETRY));
            }
            models::discover(cfg, Query::Onboard(output))
        })?;
        match status {
            0 => Ok(Listing::receive(file)?),
            code => Err(Stop::Status(code)),
        }
    }

    fn model(&mut self, page: Listing) -> Result<String> {
        if page.partial || page.ids.is_empty() {
            eprintln!("列表为空或不完整，手填模型无法在线完整校验")
        }
        if !page.ids.is_empty() {
            let mut options: Vec<_> = page.ids.iter().map(String::as_str).collect();
            if page.partial {
                options.push("手动输入模型 ID")
            }
            let i = self.choose("选择默认模型", &options)?;
            if let Some(m) = page.ids.get(i) {
                return Ok(m.clone());
            }
        }
        let id = line("模型 ID", "")?;
        if !models::valid_id(&id) {
            return Err("模型 ID 无效".into());
        }
        confirm(&format!("确认使用未验证的模型 ID？{id:?}"))?;
        Ok(id)
    }

    fn run(&mut self) -> Result<()> {
        foreground()?;
        let mut snapshot = Snapshot::begin()?;
        eprintln!("初始化提供商 · Esc 或 Ctrl+D 取消 · 仅在隐藏提示中输入密钥");
        let fresh = snapshot.new_file();
        let draft = &mut snapshot.draft;
        selection::freeze(draft)?;
        let (name, pending) = self.provider(draft, false)?;
        let list = self.verify(&snapshot, &name, pending.as_ref())?;
        let model = self.model(list)?;
        let draft = &mut snapshot.draft;
        draft.insert(
            "agent".into(),
            Table::from_iter([
                ("provider".into(), Value::from(name.clone())),
                ("model".into(), Value::from(model)),
            ])
            .into(),
        );
        let (cfg, source) = select(draft)?;
        let summary = format!(
            "目标 {:?}，v1 原文备份 {}\n提供商 {} / openai-chat\n端点 {}\n认证 {}\n默认模型 {}",
            snapshot.path,
            if snapshot.legacy {
                "是（0600）"
            } else {
                "否"
            },
            cfg.permissions.instance,
            cfg.permissions.raw_endpoint,
            source.label(),
            cfg.model
        );
        self.review(draft, &cfg, &source)?;
        if fresh {
            let choice = choice(
                &format!(
                    "{summary}\n确认保存配置？auto（推荐，受限工具，未授权时转人工）输入 yes 或 auto；ask（受限工具，人工审批）输入 ask；full（账户权限，另需风险确认）输入 full"
                ),
                &["cancel", "yes", "ask", "full", "auto"],
            )?;
            let mode = match choice.to_ascii_lowercase().as_str() {
                "yes" | "auto" => "auto",
                "ask" => "ask",
                "full" => "full",
                _ => return Err(Stop::Status(0)),
            };
            if mode == "full" {
                permissions::full_challenge(&cfg)?;
            }
            draft.insert(
                "permissions".into(),
                Table::from_iter([("mode".into(), Value::from(mode))]).into(),
            );
        } else {
            confirm(&format!("{summary}\n确认保存配置？"))?;
        }
        foreground()?;
        let warning = snapshot.publish_draft(
            &name,
            pending.as_ref().map(Page::bytes),
            &mut self.session.vault,
            &System,
            |f, b| f.write_all(b),
        )?;
        self.session.saved_default();
        self.session.prune(Some(&name));
        if let Some(e) = warning {
            return Err(e.into());
        }
        self.session.remember_view(Some(selection::View {
            stamp: snapshot.connection_stamp(true)?,
            target: None,
            ask: false,
        }));
        Ok(())
    }
    fn review(&mut self, draft: &mut Table, cfg: &super::Config, source: &Source) -> Result<()> {
        if cfg.permissions.needs_review() {
            let code = self.session.wizard_job(|| {
                Ok(
                    match selection::ask(draft, cfg, source).map_err(io::Error::other)? {
                        Some(Answer::Yes) => 0,
                        Some(Answer::Ask) => 10,
                        _ => 11,
                    },
                )
            })?;
            match code {
                0 => selection::grants(draft, Some(cfg))?,
                10 => {}
                11 => return Err(Stop::Status(0)),
                _ => return Err(Stop::Status(code)),
            }
        }
        Ok(())
    }
}
