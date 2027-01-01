//! 连接操作只在确认后验证新认证。解除认证只解析引用。
use super::super::{address, valid_instance};
use super::*;

impl Session {
    pub(crate) fn connection(&mut self, cmd: &[u8], enhanced: bool) -> u8 {
        let mut words = cmd.split(|b| *b == b' ');
        let disconnect = matches!(words.next(), Some(b"@@disconnect" | b"@@logout"));
        let target = match words.next() {
            None => None,
            Some(raw) => match std::str::from_utf8(raw) {
                Ok(name)
                    if !name.starts_with('-') && valid_instance(name) && words.next().is_none() =>
                {
                    Some(name)
                }
                _ => {
                    eprintln!("rush: 参数无效，请查看 @@help");
                    return 2;
                }
            },
        };
        match (Wizard {
            session: self,
            enhanced,
            onboarding: true,
        })
        .connection(target, disconnect)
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

impl Wizard<'_> {
    fn connection(&mut self, target: Option<&str>, disconnect: bool) -> Result<()> {
        foreground()?;
        self.session.refresh_selection()?;
        let mut snapshot = Snapshot::begin()?;
        if self
            .session
            .selection
            .as_ref()
            .is_some_and(|v| v.stamp != snapshot.stamp())
        {
            return Err(selection::RETRY.into());
        }
        let providers = snapshot
            .draft
            .get("providers")
            .and_then(Value::as_table)
            .ok_or(INVALID)?;
        let names: Vec<_> = providers.keys().map(String::as_str).collect();
        let name = if let Some(name) = target {
            if !providers.contains_key(name) {
                return Err("提供商实例不存在".into());
            }
            Some(name)
        } else if !disconnect
            && (names.is_empty()
                || self.choose(
                    "连接操作",
                    &["新建连接并设为默认", "更新或轮换已有实例认证"],
                )? == 0)
        {
            None
        } else {
            if names.is_empty() {
                return Err("尚未配置，请先 @@connect".into());
            }
            let index = if disconnect && names.len() == 1 {
                0
            } else {
                self.choose("选择提供商", &names)?
            };
            Some(*names.get(index).ok_or(INVALID)?)
        }
        .map(str::to_owned);
        if disconnect {
            return self.disconnect(&mut snapshot, name.as_deref().ok_or(INVALID)?);
        }
        let draft = &mut snapshot.draft;
        selection::freeze(draft)?;
        let updating = name.is_some();
        let (name, pending) = if let Some(name) = name {
            let provider = draft
                .get_mut("providers")
                .and_then(|p| p.get_mut(&name))
                .and_then(Value::as_table_mut)
                .ok_or(INVALID)?;
            let url = provider
                .get("base_url")
                .and_then(Value::as_str)
                .ok_or(INVALID)?
                .to_owned();
            eprintln!("更新 {name} 的认证，协议和地址保持不变");
            let (replacement, pending) = self.auth(&name, provider.clone(), url, false, false)?;
            *provider = replacement;
            (name, pending)
        } else {
            self.provider(draft, true)?
        };
        selection::forget(draft, &name);
        let list = self.verify(&snapshot, &name, pending.as_ref())?;
        // 非默认实例没有持久模型。仅复用本次列表仍包含的最近目标。
        let previous = self.session.last_listed(&name, &list.ids);
        let draft = &mut snapshot.draft;
        if !updating {
            let model = self.model(list)?;
            draft.insert(
                "agent".into(),
                Table::from_iter([
                    ("provider".into(), Value::from(name.clone())),
                    ("model".into(), Value::from(model)),
                ])
                .into(),
            );
        } else {
            let (default, _) = select(draft)?;
            let current = default.permissions.instance == name;
            if list.partial || list.ids.is_empty() {
                eprintln!("模型列表为空或不完整，无法完整验证");
                confirm(&format!(
                    "确认继续更新认证并保留默认模型？{name} / {:?}",
                    default.model
                ))?;
            } else if current && !list.ids.contains(&default.model) {
                eprintln!("原默认模型不在列表中，请重新选择");
                let model = self.model(list)?;
                draft
                    .get_mut("agent")
                    .and_then(Value::as_table_mut)
                    .ok_or(INVALID)?
                    .insert("model".into(), model.into());
            }
        }
        let (cfg, source) = select(draft)?;
        eprintln!(
            "保存 {name} 的 openai-chat 认证，持久默认 {} / {}",
            cfg.permissions.instance, cfg.model
        );
        if cfg.permissions.instance == name {
            self.review(draft, &cfg, &source)?;
        }
        confirm(&format!(
            "保存 {name} 的认证并撤销其旧信任。默认 {} / {:?}。确认保存配置？",
            cfg.permissions.instance, cfg.model
        ))?;
        foreground()?;
        let warning = snapshot.publish_draft(
            &name,
            pending.as_ref().map(Page::bytes),
            &mut self.session.vault,
            &System,
            |f, b| f.write_all(b),
        )?;
        self.finish_connection(&snapshot, &name, warning, true)?;
        let stamp = snapshot.connection_stamp(true)?;
        let target = if cfg.permissions.instance == name {
            None
        } else {
            previous
        };
        if cfg.permissions.instance == name || target.is_some() {
            self.session.remember_view(Some(selection::View {
                stamp,
                target,
                ask: false,
            }));
        }
        println!("配置已保存");
        Ok(())
    }

    fn disconnect(&mut self, snapshot: &mut Snapshot, name: &str) -> Result<()> {
        let provider = snapshot
            .draft
            .get("providers")
            .and_then(|p| p.get(name))
            .and_then(Value::as_table)
            .ok_or(INVALID)?;
        let (uri, local) = address(provider)?;
        let source = Source::parse(provider, name, local)?;
        eprintln!(
            "提供商 {name}，目标 {}://{}，认证 {}",
            uri.scheme_str().ok_or(INVALID)?,
            uri.authority().ok_or(INVALID)?,
            source.label()
        );
        match source {
            Source::Anonymous => {
                println!("该实例本来无认证");
                return Ok(());
            }
            Source::Env(_) if !local => {
                return Err("远程实例不能解除环境变量引用，请使用 @@providers remove 或在外部终端取消该环境变量".into());
            }
            Source::Env(_) => eprintln!("仅移除引用，回环实例将无认证访问，宿主环境变量保持不变"),
            _ => eprintln!("将删除受管凭据并保留失效引用，需 @@connect 重新绑定"),
        }
        confirm(&format!(
            "确认解除认证？{name} / {uri:?} / {}",
            source.label()
        ))?;
        foreground()?;
        let warning = snapshot.disconnect(name, &mut self.session.vault, &System)?;
        self.finish_connection(snapshot, name, warning, matches!(source, Source::Env(_)))?;
        println!("已解除 {name} 的认证");
        Ok(())
    }

    fn finish_connection(
        &mut self,
        snapshot: &Snapshot,
        name: &str,
        warning: Option<&'static str>,
        rewritten: bool,
    ) -> Result<()> {
        let keep = self
            .session
            .selection
            .take()
            .filter(|v| v.target.as_ref().is_some_and(|t| t.0 != name));
        self.session.saved_default();
        self.session.prune(Some(name));
        if let Some(e) = warning {
            eprintln!("rush: {e}");
        }
        if let Some(mut view) = keep {
            view.stamp = snapshot.connection_stamp(rewritten)?;
            self.session.selection = Some(view);
        }
        if warning.is_some() {
            return Err(Stop::Status(1));
        }
        Ok(())
    }
}
