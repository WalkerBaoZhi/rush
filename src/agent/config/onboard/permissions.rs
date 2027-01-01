//! 离线权限管理。仅解析配置引用，确认期间不持有目录锁。
use super::super::valid_instance;
use super::*;
use crate::agent::{Mode, permissions::Fallback};
use std::time::{Duration, Instant};

enum Action<'a> {
    Clear,
    Forget,
    Menu,
    Show,
    Mode(Mode),
    Revoke(Option<&'a str>),
    Reset,
}

fn parse(cmd: &[u8]) -> Option<Action<'_>> {
    let words = std::str::from_utf8(cmd)
        .ok()?
        .splitn(4, ' ')
        .collect::<Vec<_>>();
    match words.as_slice() {
        ["@@permissions", "clear-session"] => Some(Action::Clear),
        ["@@permissions", "forget-workspace"] => Some(Action::Forget),
        ["@@permissions"] => Some(Action::Menu),
        ["@@permissions", "show"] => Some(Action::Show),
        ["@@permissions", "mode", m] => Mode::parse(m).map(Action::Mode),
        ["@@permissions", "revoke"] => Some(Action::Revoke(None)),
        ["@@permissions", "revoke", n] if valid_instance(n) => Some(Action::Revoke(Some(n))),
        ["@@permissions", "reset-full"] => Some(Action::Reset),
        _ => None,
    }
}

impl Session {
    pub(crate) fn permissions(&mut self, cmd: &[u8], enhanced: bool) -> u8 {
        let Some(action) = parse(cmd) else {
            eprintln!("rush: @@permissions 参数无效，请查看 @@help");
            return 2;
        };
        match (Wizard {
            session: self,
            enhanced,
            onboarding: true,
        })
        .permissions(action)
        {
            Ok(()) => 0,
            Err(Stop::Status(code)) => code,
            Err(Stop::Error(e)) => {
                eprintln!("rush: {e}");
                1
            }
        }
    }
}

fn tty_output() -> Result<File> {
    Ok(std::fs::OpenOptions::new().write(true).open("/dev/tty")?)
}

fn confirm(title: &str) -> Result<()> {
    if timed_line(title, "yes/N", None, &mut tty_output()?)? == "yes" {
        Ok(())
    } else {
        Err(Stop::Status(0))
    }
}

fn full_challenge(default: &super::super::Config) -> Result<()> {
    let mut bytes = [0; 4];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    let answer = format!("yes 0 {:08x}", u32::from_ne_bytes(bytes));
    let deadline = Instant::now() + Duration::from_secs(30);
    let input = timed_line(
        &format!(
            "警告：默认目标 {} / {:?}，full 允许跨目录读写、执行任意程序、联网和外发结果。下次任务仍需独立确认。30 秒内确认请输入 {answer}",
            default.permissions.instance, default.model
        ),
        "",
        Some(deadline),
        &mut tty_output()?,
    )?;
    foreground()?;
    if Instant::now() >= deadline {
        return Err("确认超时".into());
    }
    if input != answer {
        return Err(Stop::Status(0));
    }
    Ok(())
}

fn report(s: &Snapshot, view: Option<&selection::View>, out: &mut impl Write) -> Result<()> {
    let (default, _) = select(&s.draft)?;
    let (cfg, _) = selection::effective(s.draft.clone(), view)?;
    let p = &cfg.permissions;
    let r = &p.auto;
    let yes = |v| if v { "是" } else { "否" };
    let source = if view.is_some_and(|v| v.target.is_some()) {
        "会话临时覆盖"
    } else {
        "持久默认"
    };
    let markers = s.markers()?;
    writeln!(
        out,
        "默认权限模式 {}，默认目标 {} / {:?}\n当前目标 {} / {:?}（{source}），仅人工审批限制：{}",
        default.permissions.mode.name(),
        default.permissions.instance,
        default.model,
        p.instance,
        cfg.model,
        yes(view.is_some_and(|v| v.ask))
    )?;
    writeln!(
        out,
        "当前有效模式 {}，行首 @ 初始 auto（强制人工时 ask）",
        p.mode.name()
    )?;
    if r.workspace.as_os_str().is_empty() {
        writeln!(out, "未配置自动审批规则")?;
    } else {
        writeln!(
            out,
            "自动审批工作区 {:?}，当前目录匹配：{}\n本地读写允许 {:?}\n命令 {} 条（最多预览 5 条）",
            r.workspace,
            yes(r.matches_workspace()),
            r.allow,
            r.commands.len()
        )?;
        for cmd in r.commands.iter().take(5) {
            writeln!(out, "  {}", cmd.join(" "))?;
        }
        writeln!(
            out,
            "外发允许 {:?}，拒绝 {:?}，回退 {}",
            r.send_results,
            r.deny,
            if r.fallback == Fallback::Ask {
                "ask"
            } else {
                "deny"
            }
        )?;
        if let Some(v) = &r.reviewer {
            writeln!(
                out,
                "独立审查器：已配置，动作 {:?}，扩展材料与元数据核查 {}，继承凭据 {}，端点、模型与策略已隐藏",
                v.actions,
                yes(v.extended),
                yes(v.inherit)
            )?;
        } else {
            writeln!(out, "独立审查器：无")?;
        }
    }
    writeln!(out, "当前目标已信任：{}", yes(p.bound))?;
    if let Some(records) = &p.trust {
        let prefix = "0".repeat(64);
        let revoked = records
            .keys()
            .filter(|k| k.len() == 128 && k.starts_with(&prefix))
            .count();
        writeln!(
            out,
            "信任表 {} 条，撤销标记 {}，当前实例旧键已屏蔽：{}，全部撤销：{}",
            records.len() - revoked,
            revoked,
            yes(records.contains_key(&selection::revoked(&p.instance))),
            yes(records.is_empty())
        )?;
    } else {
        writeln!(out, "无显式信任表（旧单目标匹配）")?;
    }
    writeln!(out, "{}", markers.summary(&s.stamp()))?;
    Ok(())
}

fn permissions_table(s: &mut Snapshot) -> Result<&mut Table> {
    s.draft
        .entry("permissions")
        .or_insert_with(|| Table::new().into())
        .as_table_mut()
        .ok_or(INVALID.into())
}

impl Wizard<'_> {
    fn permissions(&mut self, action: Action<'_>) -> Result<()> {
        if matches!(action, Action::Clear) {
            foreground()?;
            self.session.jobs.expire_internal();
            println!("已清空会话许可");
            return Ok(());
        }
        let mut s =
            Snapshot::load().map_err(|_| "配置不可用，请检查配置或使用 @@onboard 初始化")?;
        self.session.refresh_selection()?;
        let view = self.session.selection.as_ref();
        if view.is_some_and(|v| v.stamp != s.stamp()) {
            return Err(selection::RETRY.into());
        }
        let action = match action {
            Action::Menu if !self.enhanced => Action::Show,
            Action::Menu => match self.choose(
                "权限管理",
                &[
                    "查看详细审核",
                    "切换默认模式",
                    "撤销自动审批信任",
                    "撤销持久完全权限确认标记",
                    "返回取消",
                ],
            )? {
                0 => Action::Show,
                1 => {
                    let modes = [Mode::Ask, Mode::Auto, Mode::Full];
                    Action::Mode(modes[self.choose("默认权限模式", &modes.map(Mode::name))?])
                }
                2 => Action::Revoke(None),
                3 => Action::Reset,
                _ => return Ok(()),
            },
            a => a,
        };
        let view = self.session.selection.as_ref();
        if matches!(action, Action::Show) {
            println!(
                "会话许可 {:?}（clear-session） 工作区许可 {:?}（forget-workspace）",
                self.session.jobs.grants,
                select(&s.draft)?.0.permissions.grants
            );
            return report(&s, view, &mut io::stdout().lock());
        }
        foreground()?;
        let (default, _) = select(&s.draft)?;
        let mut keep = false;
        match action {
            Action::Forget => {
                confirm("确认撤销全部工作区许可？")?;
                permissions_table(&mut s)?.remove("grants");
            }
            Action::Mode(mode) => {
                let m = mode.name();
                if mode == Mode::Auto && default.permissions.auto.workspace.as_os_str().is_empty() {
                    return Err("未配置自动审批规则，拒绝切换 auto".into());
                }
                if mode != Mode::Full && mode == default.permissions.mode {
                    println!("默认模式已是 {m}");
                    return Ok(());
                }
                if mode == Mode::Full {
                    full_challenge(&default)?
                } else {
                    if mode == Mode::Auto {
                        report(&s, None, &mut tty_output()?)?;
                    }
                    confirm(&format!("确认切换默认模式为 {m}？"))?;
                }
                permissions_table(&mut s)?.insert("mode".into(), m.into());
            }
            Action::Revoke(target) => {
                let providers = s
                    .draft
                    .get("providers")
                    .and_then(Value::as_table)
                    .ok_or(INVALID)?;
                let name = match target {
                    Some("all") => None,
                    Some(n) if providers.contains_key(n) => Some(n),
                    Some(_) => return Err("提供商实例不存在".into()),
                    None => {
                        let mut items = vec!["全部实例"];
                        items.extend(providers.keys().map(String::as_str));
                        let index = self.choose("撤销自动审批信任", &items)?;
                        (index != 0).then(|| items[index])
                    }
                };
                let name = name.map(str::to_owned);
                confirm(&format!(
                    "确认撤销 {} 的自动审批信任？",
                    name.as_deref().unwrap_or("全部实例")
                ))?;
                if let Some(n) = &name {
                    keep = self
                        .session
                        .selection
                        .as_ref()
                        .and_then(|v| v.target.as_ref())
                        .is_some_and(|t| t.0 != *n);
                    selection::forget(&mut s.draft, n);
                }
                if name.is_none()
                    || (default.permissions.trust.is_none()
                        && name.as_ref() == Some(&default.permissions.instance))
                {
                    permissions_table(&mut s)?.insert("trust".into(), Table::new().into());
                }
            }
            Action::Reset => {
                let markers = s.markers()?;
                if markers.count() == 0 {
                    println!("无持久完全权限确认标记");
                    return Ok(());
                }
                confirm(&format!(
                    "确认撤销 {} 个持久完全权限确认标记？",
                    markers.count()
                ))?;
                foreground()?;
                s.reset_markers(markers)?;
                println!("已撤销持久完全权限确认标记");
                return Ok(());
            }
            _ => return Err(INVALID.into()),
        }
        foreground()?;
        s.save()?;
        let previous = self.session.selection.take();
        self.session.saved_default();
        if keep && let Some(mut v) = previous {
            v.stamp = s.connection_stamp(true)?;
            self.session.selection = Some(v);
        }
        println!("已保存权限配置");
        Ok(())
    }
}
