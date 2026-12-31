//! 设置只使用配置快照，不解析凭据内容。
use super::*;

pub(crate) const KEYS: [&str; 5] = [
    "language",
    "theme",
    "show_model",
    "show_provider",
    "credentials.store",
];
pub(crate) fn values(key: &str) -> &'static [&'static str] {
    match key {
        "language" => &["auto", "zh-CN", "en"],
        "theme" => &["default", "plain"],
        "show_model" | "show_provider" => &["true", "false"],
        "credentials.store" => &["auto", "env", "keyring", "file", "session"],
        _ => &[],
    }
}
fn path(key: &str) -> (&str, &str) {
    key.split_once('.').unwrap_or(("ui", key))
}
fn boolean(key: &str) -> bool {
    matches!(key, "show_model" | "show_provider")
}

pub(crate) fn validate(table: &Table) -> std::result::Result<(), &'static str> {
    for section in ["ui", "credentials"] {
        let Some(t) = table.get(section) else {
            continue;
        };
        for (name, v) in t.as_table().ok_or("偏好设置须为表")? {
            let key = KEYS
                .into_iter()
                .find(|k| path(k) == (section, name.as_str()))
                .ok_or("未知偏好设置")?;
            let valid = if boolean(key) {
                v.is_bool()
            } else {
                v.as_str().is_some_and(|s| values(key).contains(&s))
            };
            if !valid {
                return Err("偏好设置值无效");
            }
        }
    }
    Ok(())
}

fn locale_language(mut locales: impl Iterator<Item = String>) -> &'static str {
    if locales
        .find(|s| !s.is_empty())
        .is_some_and(|s| s.get(..2).is_some_and(|p| p.eq_ignore_ascii_case("en")))
    {
        "en"
    } else {
        "zh-CN"
    }
}

pub(crate) struct Ui {
    pub en: bool,
    locale: &'static str,
    pub color: bool,
    pub model: bool,
    pub provider: bool,
    items: [&'static str; 5],
}
impl Ui {
    pub fn load() -> Self {
        Self::from_snapshot(Snapshot::load().ok().as_ref())
    }
    fn from_snapshot(snapshot: Option<&Snapshot>) -> Self {
        let items = KEYS.map(|key| {
            let (section, name) = path(key);
            let v = snapshot?.draft.get(section)?.get(name)?;
            if let Some(b) = v.as_bool() {
                Some(if b { "true" } else { "false" })
            } else {
                values(key).iter().copied().find(|s| Some(*s) == v.as_str())
            }
        });
        let items = std::array::from_fn(|i| items[i].unwrap_or(values(KEYS[i])[0]));
        let [language, theme, model, provider, _] = items;
        // 只显示归一化语言，禁止将环境变量原文写入终端。
        let locale = locale_language(
            ["LC_ALL", "LC_MESSAGES", "LANG"]
                .into_iter()
                .filter_map(crate::paths::lookup),
        );
        Self {
            locale,
            en: language == "en" || (language == "auto" && locale == "en"),
            color: theme == "default" && crate::paths::var_os("NO_COLOR").is_none(),
            model: model == "true",
            provider: provider == "true",
            items,
        }
    }
    pub fn tr<'a>(&self, zh: &'a str, en: &'a str) -> &'a str {
        if self.en { en } else { zh }
    }
    fn show(&self, enhanced: bool) -> Result<()> {
        let [lang, theme, model, provider, store] = self.items;
        let color = enhanced && self.color && crate::history::Settings::load().highlight;
        writeln!(
            io::stdout(),
            "{}\nlanguage = {lang} ({} {}, Locale={})\ntheme = {theme} ({} {color}, NO_COLOR={})\nshow_model = {model}\nshow_provider = {provider}\ncredentials.store = {store}",
            self.tr("本地设置", "Local settings"),
            self.tr("生效语言", "effective language"),
            if self.en { "en" } else { "zh-CN" },
            self.locale,
            self.tr("颜色", "color"),
            if crate::paths::var_os("NO_COLOR").is_some() {
                self.tr("强制禁用", "forced off")
            } else {
                self.tr("未设置", "unset")
            }
        )?;
        Ok(())
    }
}
impl Session {
    pub(crate) fn settings(&mut self, cmd: &[u8], enhanced: bool) -> u8 {
        let mut snapshot = Snapshot::load().ok();
        let ui = Ui::from_snapshot(snapshot.as_ref());
        let mut wizard = Wizard {
            session: self,
            enhanced,
            onboarding: true,
        };
        match wizard.preferences(cmd, &ui, &mut snapshot) {
            Ok(()) => 0,
            Err(Stop::Status(code)) => code,
            Err(Stop::Error(e)) => {
                if ui.en {
                    eprintln!(
                        "rush: Cannot change settings. Check foreground terminal and configuration (@@onboard / @@connect), then retry."
                    )
                } else {
                    eprintln!("rush: {e}")
                }
                1
            }
        }
    }
}
impl Wizard<'_> {
    fn preferences(&mut self, cmd: &[u8], ui: &Ui, snapshot: &mut Option<Snapshot>) -> Result<()> {
        let words = std::str::from_utf8(cmd)
            .unwrap_or_default()
            .splitn(5, ' ')
            .collect::<Vec<_>>();
        let tr = |zh, en| ui.tr(zh, en);
        let change = match words.as_slice() {
            ["@@settings" | "@@config"] if self.enhanced => {
                let mut options = vec![tr("查看设置", "Show settings")];
                options.extend(KEYS);
                options.extend([tr("重置默认", "Reset defaults"), tr("返回取消", "Cancel")]);
                match self.choose(tr("设置", "Settings"), &options)? {
                    0 => return ui.show(true),
                    i @ 1..=5 => {
                        let key = KEYS[i - 1];
                        let choices = values(key);
                        Some((key, choices[self.choose(key, choices)?]))
                    }
                    6 => None,
                    _ => return Ok(()),
                }
            }
            ["@@settings" | "@@config"] | ["@@settings" | "@@config", "show"] => {
                return ui.show(self.enhanced);
            }
            ["@@settings" | "@@config", "reset"] => None,
            ["@@settings" | "@@config", "set", key, value] if values(key).contains(value) => {
                Some((*key, *value))
            }
            _ => {
                eprintln!(
                    "rush: {}",
                    tr(
                        "设置参数无效，请查看 @@help",
                        "Invalid settings arguments. See @@help"
                    )
                );
                return Err(Stop::Status(2));
            }
        };
        foreground()?;
        let s = snapshot
            .as_mut()
            .ok_or("配置不可用，请先运行 @@onboard 或 @@connect")?;
        self.session.refresh_selection()?;
        if self
            .session
            .selection
            .as_ref()
            .is_some_and(|v| v.stamp != s.stamp())
        {
            return Err(selection::RETRY.into());
        }
        let mut diff = Vec::new();
        for (key, old) in KEYS.into_iter().zip(ui.items) {
            let new = match change {
                Some((k, v)) if k == key => v,
                Some(_) => continue,
                None => values(key)[0],
            };
            if old == new {
                continue;
            }
            diff.push(format!("{key}: {old} -> {new}"));
            let (section, name) = path(key);
            let value = if boolean(key) {
                Value::Boolean(new == "true")
            } else {
                Value::from(new)
            };
            s.draft
                .entry(section)
                .or_insert_with(|| Value::Table(Table::new()))
                .as_table_mut()
                .ok_or(INVALID)?
                .insert(name.into(), value);
        }
        if diff.is_empty() {
            println!("{}", tr("设置未变化", "Settings unchanged"));
            return Ok(());
        }
        let mut tty = std::fs::OpenOptions::new().write(true).open("/dev/tty")?;
        let title = format!(
            "{}\n{}",
            diff.join("\n"),
            tr("保存设置？", "Save settings?")
        );
        match timed_line(&title, "yes/N", None, &mut tty) {
            Ok(answer) if answer == "yes" => (),
            Ok(_) => return Ok(()),
            Err(Stop::Error(e)) if e.kind() == io::ErrorKind::InvalidInput => return Ok(()),
            Err(e) => return Err(e),
        }
        foreground()?;
        s.save()?;
        let previous = self.session.selection.take();
        self.session.saved_default();
        if let Some(mut view) = previous {
            view.stamp = s.connection_stamp(true)?;
            self.session.selection = Some(view);
        }
        let updated = Ui::from_snapshot(Some(s));
        println!("{}", updated.tr("已保存设置", "Settings saved"));
        Ok(())
    }
}

#[test]
fn locale_priority() {
    for (list, expected) in [
        (["", "EN_US", "zh"], "en"),
        (["C", "en", "en"], "zh-CN"),
        (["", "", "en"], "en"),
        (["zh-CN", "en", ""], "zh-CN"),
        (["POSIX", "", "en"], "zh-CN"),
        (["", "", ""], "zh-CN"),
    ] {
        assert_eq!(
            locale_language(list.into_iter().map(String::from)),
            expected
        )
    }
}

#[test]
fn typed_fields() {
    for invalid in [
        r#"ui.show_model="true""#,
        "ui.show_provider=1",
        r#"ui.theme="dark""#,
        "ui.unknown=true",
        "credentials.language='en'",
    ] {
        assert!(validate(&invalid.parse().unwrap()).is_err());
    }
}
