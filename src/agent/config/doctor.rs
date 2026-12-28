//! 整次诊断在同一前台子进程中完成。确认后不重读配置或凭据。
use super::{Config, Delivery, Inspection, inspect, location, origin, selection};
use crate::agent::{
    Event, Provider, chat,
    models::{self, Failure},
};
use crate::editor::Editing;
use nix::unistd::{getpgrp, tcgetpgrp};
use std::{
    fs::OpenOptions,
    io::{self, Read, Write},
    time::Instant,
};

fn checked(
    view: &selection::View,
    delivery: Option<Delivery>,
) -> Result<(Config, &'static str), String> {
    let path = location("XDG_CONFIG_HOME", ".config", "config.toml").ok_or("配置路径无效")?;
    let Inspection {
        mut cfg,
        source,
        mode,
        ..
    } = inspect(&path, Some(view))?;
    if !models::visible(&cfg.model) || chat::endpoint_url(&cfg, chat::Endpoint::Models).is_err() {
        return Err("端点或模型 ID 无效".into());
    }
    println!("本地配置与安全检查通过（openai-chat）");
    let auth = source.label();
    if let Some(value) = source
        .resolve(
            &path,
            &cfg.permissions.raw_endpoint,
            &cfg.model,
            crate::paths::lookup,
            delivery,
        )
        .map_err(|e| format!("凭据检查失败（{auth}），{e}"))?
    {
        cfg.api_key.replace(value);
    }
    if cfg.api_key.as_ref().is_some_and(|k| {
        [
            &cfg.model,
            &cfg.permissions.instance,
            &cfg.permissions.raw_endpoint,
        ]
        .iter()
        .any(|s| s.contains(k))
    }) {
        return Err("目标含凭据，拒绝诊断".into());
    }
    println!("凭据检查通过（{auth}）");
    println!(
        "提供商 {} / {}（{}），默认权限 {:?}，无自审冲突",
        cfg.permissions.instance,
        cfg.model,
        origin(&cfg, Some(view)),
        mode
    );
    if cfg.permissions.needs_review() {
        println!("自动审批规则未绑定当前目标，仅人工审批");
    }
    Ok((cfg, auth))
}

pub(in crate::agent) fn run(
    delivery: Option<Delivery>,
    view: &selection::View,
    full: bool,
) -> io::Result<u8> {
    let (cfg, auth) = checked(view, delivery)
        .map_err(|e| io::Error::other(format!("本地配置或凭据诊断失败，{e}")))?;
    if !view.fresh() {
        return Err(io::Error::other(selection::RETRY));
    }
    models::foreground(|rt| diagnose(rt, cfg, auth, full))
}

fn diagnose(rt: &tokio::runtime::Runtime, cfg: Config, auth: &str, full: bool) -> io::Result<u8> {
    // 保持子进程默认 SIGINT 处置，父 Shell 统一回收和还原终端。
    let result = rt.block_on(async {
        tokio::select! {
            biased;
            key = models::escape() => key.map(|_| None),
            result = tokio::time::timeout(models::LIMITS.total, models::fetch(&cfg)) =>
                Ok(Some(result.unwrap_or(Err(Failure::Timeout)))),
        }
    })?;
    let Some(result) = result else { return Ok(0) };
    match result {
        Ok(page) if page.partial || page.ids.is_empty() => {
            println!(
                "警告：列表不完整、截断或为空，无法核实当前模型，可用 @@doctor --full 验证推理"
            );
            if !full {
                return Ok(1);
            }
        }
        Ok(page) => {
            if !page.ids.contains(&cfg.model) {
                println!(
                    "完整列表共 {} 个模型，未命中当前模型，请使用 @@models 切换",
                    page.ids.len()
                );
                return Ok(1);
            }
            println!("完整列表共 {} 个模型，命中当前模型", page.ids.len());
            if !full {
                return Ok(0);
            }
        }
        Err(Failure::Unsupported(code)) => {
            println!("HTTP {code}，不支持模型列表接口，可用 @@doctor --full 验证推理");
            if !full {
                return Ok(1);
            }
        }
        Err(Failure::Timeout) => {
            eprintln!("模型列表请求超时");
            return Ok(124);
        }
        Err(Failure::Cancelled) => return Ok(130),
        Err(Failure::Error(e)) => {
            eprintln!("模型列表检查失败，{e}");
            return Ok(1);
        }
    }
    if !confirm(&cfg, auth)? {
        println!("已取消推理验证");
        return Ok(0);
    }
    let mut chat = chat::Chat::new(rt, cfg, reqwest::Client::builder(), &models::LIMITS)?;
    chat.escape = chat::Escape::Listening(Box::pin(models::escape()));
    match probe(&mut chat) {
        Err(_) if matches!(chat.escape, chat::Escape::Cancelled) => Ok(0),
        Ok(()) => {
            crate::agent::OBSERVED.set(crate::agent::STREAMED);
            println!("合成推理流完整结束");
            Ok(0)
        }
        Err(e) if e.kind() == io::ErrorKind::TimedOut => {
            eprintln!("推理请求超时");
            Ok(124)
        }
        Err(e) if e.kind() == io::ErrorKind::Interrupted => Ok(130),
        Err(_) => {
            eprintln!("推理请求失败或流未完整结束");
            Ok(1)
        }
    }
}

fn confirm(cfg: &Config, auth: &str) -> io::Result<bool> {
    let check = || {
        if tcgetpgrp(io::stdin()) != Ok(getpgrp()) {
            return Err(io::Error::other("推理验证需要前台控制终端"));
        }
        Ok(())
    };
    check()?;
    let mut tty = OpenOptions::new().read(true).write(true).open("/dev/tty")?;
    let url = chat::endpoint_url(cfg, chat::Endpoint::Chat)?;
    let mut editing = Editing::question()?;
    write!(
        tty,
        "提供商 {} / openai-chat\n端点 {}\n模型 {:?}，认证 {auth}\n将发送极简合成推理请求，可能产生少量费用，不上传仓库文件、环境变量、命令历史或私有数据。输入 yes 确认 [yes/N] > ",
        cfg.permissions.instance,
        url.as_str().escape_debug(),
        cfg.model
    )?;
    let mut answer = b"yes".iter();
    let mut valid = true;
    loop {
        check()?;
        let mut byte = [0];
        if tty.read(&mut byte)? == 0 || matches!(byte[0], 4 | 27) {
            valid = false;
            break;
        }
        if matches!(byte[0], 10 | 13) {
            break;
        }
        valid &= answer.next() == Some(&byte[0]);
    }
    writeln!(tty)?;
    editing.finish()?;
    check()?;
    Ok(valid && answer.next().is_none())
}

pub(in crate::agent) fn probe(provider: &mut impl Provider) -> io::Result<()> {
    let deadline = Instant::now() + models::LIMITS.total;
    for event in provider.stream("Reply OK.")? {
        if Instant::now() >= deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
        match event? {
            Event::Done => return Ok(()),
            Event::Text(text)
                if !text
                    .chars()
                    .any(|c| c.is_control() || c.escape_debug().nth(1) == Some('u')) =>
            {
                continue;
            }
            _ => break,
        }
    }
    Err(io::ErrorKind::InvalidData.into())
}
