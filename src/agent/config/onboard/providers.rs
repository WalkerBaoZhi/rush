//! 浏览只解析认证引用。选模与删除都绑定到展示时的配置快照。
use super::super::{address, valid_instance};
use super::*;
use selection::{RETRY, Switch, View};

enum Action<'a> {
    Browse,
    Show(&'a str),
    Use(&'a str, Option<&'a str>),
    Remove(&'a str),
}

fn parse(cmd: &[u8]) -> Option<Action<'_>> {
    let words = std::str::from_utf8(cmd)
        .ok()?
        .splitn(5, ' ')
        .collect::<Vec<_>>();
    let ["@@provider" | "@@providers", args @ ..] = words.as_slice() else {
        return None;
    };
    if args.get(1).is_some_and(|name| !valid_instance(name)) {
        return None;
    }
    match args {
        [] => Some(Action::Browse),
        ["show", name] => Some(Action::Show(name)),
        ["remove", name] => Some(Action::Remove(name)),
        ["use", name] => Some(Action::Use(name, None)),
        ["use", name, id]
            if models::valid_id(id)
                && !id.starts_with('-')
                && !id.contains(['>', '<', '|', ';', '&', '$', '`', '\\', '"', '\'', '(', ')']) =>
        {
            Some(Action::Use(name, Some(id)))
        }
        _ => None,
    }
}

impl Session {
    pub(crate) fn providers(&mut self, cmd: &[u8], enhanced: bool) -> u8 {
        let Some(action) = parse(cmd) else {
            eprintln!("rush: @@providers 参数无效，请查看 @@help");
            return 2;
        };
        if let Err(e) = self.refresh_selection() {
            eprintln!("rush: {e}");
            return 1;
        }
        match (Wizard {
            session: self,
            enhanced,
            onboarding: false,
        })
        .manage(action)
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
    fn manage(&mut self, action: Action<'_>) -> Result<()> {
        if matches!(action, Action::Remove(_)) {
            foreground()?;
        }
        let mut snapshot =
            Snapshot::load().map_err(|_| "配置不可用，请检查配置或使用 @@onboard 初始化")?;
        let (default, _) = select(&snapshot.draft)?;
        let providers = snapshot
            .draft
            .get("providers")
            .and_then(Value::as_table)
            .ok_or(INVALID)?;
        let view = self.session.selection.clone().unwrap_or_else(|| View {
            stamp: snapshot.stamp(),
            ..View::default()
        });
        if view.stamp != snapshot.stamp() {
            return Err(RETRY.into());
        }
        let persistent = &default.permissions.instance;
        let describe = |name: &str, detail: bool| -> Result<String> {
            let p = providers
                .get(name)
                .and_then(Value::as_table)
                .ok_or("提供商实例不存在")?;
            let (uri, local) = address(p)?;
            let auth = Source::parse(p, name, local)?.label();
            let endpoint = if detail {
                p.get("base_url")
                    .and_then(Value::as_str)
                    .ok_or(INVALID)?
                    .escape_debug()
                    .to_string()
            } else if uri.scheme_str() == Some("http") {
                "HTTP (loopback)".into()
            } else {
                "HTTPS".into()
            };
            let saved = name == persistent;
            let active = view.target.as_ref().is_some_and(|t| t.0 == name);
            let flags = match (saved, active) {
                (true, true) => "持久默认、会话临时覆盖",
                (true, false) => "持久默认",
                (false, true) => "会话临时覆盖",
                _ => "未选用",
            };
            Ok(format!("{name}  {flags}  openai-chat  {endpoint}  {auth}"))
        };
        let action = match action {
            Action::Browse => {
                let rows = providers
                    .keys()
                    .map(|n| describe(n, false))
                    .collect::<Result<Vec<_>>>()?;
                if !self.enhanced {
                    for row in rows {
                        println!("{row}");
                    }
                    return Ok(());
                }
                let options = rows.iter().map(String::as_str).collect::<Vec<_>>();
                let i = self.choose("选择提供商", &options)?;
                let name = providers.keys().nth(i).ok_or(INVALID)?;
                eprintln!("{}", describe(name, true)?);
                match self.choose(
                    "提供商操作",
                    &["设为默认提供商", "删除该提供商", "返回取消"],
                )? {
                    0 => Action::Use(name, None),
                    1 => Action::Remove(name),
                    _ => return Ok(()),
                }
            }
            other => other,
        };
        match action {
            Action::Show(name) => println!("{}", describe(name, true)?),
            Action::Use(name, id) => {
                if !providers.contains_key(name) {
                    return Err("提供商实例不存在".into());
                }
                if persistent == name && id.is_none_or(|id| id == default.model) {
                    if !view.fresh() {
                        return Err(RETRY.into());
                    }
                    if self.session.selection.take().is_some() {
                        self.session.jobs.expire_internal();
                        println!("已清除会话临时覆盖，恢复持久默认 {name}");
                    } else {
                        println!("{name} 已是持久默认提供商");
                    }
                    self.session.preview = None;
                    self.session.remember();
                    return Ok(());
                }
                self.switch_provider(&snapshot, &view, name, id)?;
            }
            Action::Remove(name) => {
                let detail = describe(name, true)?;
                if providers.len() == 1 {
                    return Err("不能删除唯一提供商".into());
                }
                if persistent == name {
                    return Err("不能直接删除持久默认提供商，请先切换到其他默认提供商".into());
                }
                let name = name.to_owned();
                self.remove_provider(&mut snapshot, view, &name, &detail)?;
            }
            Action::Browse => return Err(INVALID.into()),
        }
        Ok(())
    }

    fn switch_provider(
        &mut self,
        snapshot: &Snapshot,
        view: &View,
        name: &str,
        id: Option<&str>,
    ) -> Result<()> {
        let model = if let Some(id) = id {
            id.to_owned()
        } else {
            let page = self.verify(snapshot, name, None)?;
            self.model(page)?
        };
        let plan = Switch::new(Some((name.into(), model.clone())), Some(view))?.persist();
        if id.is_some() {
            self.session.verify_model(&plan)?;
            if self.session.status != 0 {
                return Err(Stop::Status(self.session.status));
            }
        }
        if let Err(e) = self.session.apply_switch(plan) {
            if self.session.status == 130 {
                return Err(Stop::Status(130));
            }
            return Err(e.into());
        }
        self.session.saved_default();
        println!("已切换到 {name} / {model}");
        Ok(())
    }

    fn remove_provider(
        &mut self,
        snapshot: &mut Snapshot,
        view: View,
        name: &str,
        detail: &str,
    ) -> Result<()> {
        confirm(&format!(
            "将删除提供商 {detail}\n确认删除此提供商及其受管凭据？"
        ))?;
        foreground()?;
        let keep = view.target.as_ref().is_some_and(|t| t.0 != name);
        let warning =
            snapshot.remove_provider(name, &mut self.session.vault, &System, |f, b| {
                f.write_all(b)
            })?;
        self.session.saved_default();
        self.session.prune(Some(name));
        if keep {
            let saved = Snapshot::load()?;
            if saved.draft != snapshot.draft {
                return Err(RETRY.into());
            }
            self.session.selection = Some(View {
                stamp: saved.stamp(),
                ..view
            });
        }
        if let Some(warning) = warning {
            return Err(warning.into());
        }
        println!("已删除提供商 {name}");
        Ok(())
    }
}
