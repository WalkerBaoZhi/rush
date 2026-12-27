//! 只从用户配置目录加载。错误中不包含 TOML 原文、端点或密钥值。
use crate::paths::location;
use http::Uri;
use nix::fcntl::{OFlag, openat};
use nix::sys::stat::Mode;
use nix::unistd::geteuid;
use std::env;
use std::fs::File;
use std::io::{self, Read};
use std::net::{Ipv4Addr, Ipv6Addr};
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path};

// 与编辑器的配置读取上限一致。即使文件在读取期间增长也要限制读取量。
const MAX_BYTES: u64 = 65536;

// 快照含密钥，不派生 Debug 或序列化。
pub(super) struct Config {
    pub(super) permissions: super::permissions::Permissions,
    pub(super) model: String,
    pub(super) base_url: Uri,
    pub(super) api_key: Option<String>,
}

pub(super) mod doctor;
mod onboard;
pub(crate) use onboard::settings;
pub(crate) mod selection;
pub(super) fn load(
    delivery: Option<Delivery>,
    view: Option<&selection::View>,
) -> Result<Config, String> {
    let path = location("XDG_CONFIG_HOME", ".config", "config.toml")
        .ok_or("请设置绝对路径 XDG_CONFIG_HOME 或 HOME")?;
    load_checked(&path, |name| env::var(name).ok(), delivery, view)
}

#[cfg(test)]
fn load_at(
    path: &Path,
    lookup: impl FnOnce(&str) -> Option<String>,
    delivery: Option<Delivery>,
) -> Result<Config, String> {
    load_checked(path, lookup, delivery, None)
}
fn load_checked(
    path: &Path,
    lookup: impl FnOnce(&str) -> Option<String>,
    delivery: Option<Delivery>,
    view: Option<&selection::View>,
) -> Result<Config, String> {
    let (text, meta) = read(path).map_err(|error| format!("读取 {path:?} 失败，{error}"))?;
    let name = selection::stamp(&text, &meta);
    if let Some(v) = view
        && v.stamp != name
    {
        return Err(selection::RETRY.into());
    }
    let (mut cfg, source) = selection::effective(document(&text)?, view)?;
    if let Some(value) = source.resolve(path, &cfg.permissions.raw_endpoint, lookup, delivery)? {
        cfg.api_key.replace(value);
    }
    if cfg.permissions.mode == super::Mode::Full && view.is_none() {
        cfg.permissions.consent = Some(path.with_file_name(format!(".full-{name}")));
    }
    Ok(cfg)
}

fn read(path: &Path) -> io::Result<(String, std::fs::Metadata)> {
    read_at(&directory(path)?)
}

fn directory(path: &Path) -> io::Result<File> {
    walk(path, false)
}
fn walk(path: &Path, create: bool) -> io::Result<File> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("配置路径无效"))?;
    let user = geteuid().as_raw();
    let mut dir = File::open("/")?;
    let root_owner = dir.metadata()?.uid();
    let flags = OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC;
    // 逐层持有目录描述符，避免检查过的路径被替换为链接。
    let mut components = parent.components().peekable();
    while let Some(component) = components.next() {
        let name = match component {
            Component::RootDir => continue,
            Component::Normal(name) => name,
            _ => return Err(io::Error::other("配置目录路径不可包含 ..")),
        };
        let open = || {
            openat(
                &dir,
                name,
                flags | OFlag::O_PATH | OFlag::O_DIRECTORY,
                Mode::empty(),
            )
        };
        dir = match open() {
            Err(nix::errno::Errno::ENOENT) if create => {
                match nix::sys::stat::mkdirat(&dir, name, Mode::S_IRWXU) {
                    Ok(()) | Err(nix::errno::Errno::EEXIST) => {}
                    Err(e) => return Err(e.into()),
                }
                open()?
            }
            other => other.map_err(|e| {
                io::Error::new(
                    io::Error::from(e).kind(),
                    format!("请检查配置目录是否存在且不含符号链接（{e}）"),
                )
            })?,
        }
        .into();
        let meta = dir.metadata()?;
        let owner = meta.uid();
        // 容器中根目录属主可能映射为其他 UID。允许带 sticky 位的系统临时目录。
        let system = components.peek().is_some() && owner == root_owner;
        if (owner != user && !system)
            || (meta.mode() & 0o022 != 0 && !(system && meta.mode() & 0o1000 != 0))
        {
            return Err(io::Error::other(
                "配置目录属主或权限不安全，请检查目录写权限",
            ));
        }
    }
    Ok(dir)
}

fn read_at(dir: &File) -> io::Result<(String, std::fs::Metadata)> {
    let user = geteuid().as_raw();
    let flags = OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC;
    let file = openat(
        dir,
        "config.toml",
        flags | OFlag::O_RDONLY | OFlag::O_NONBLOCK | OFlag::O_NOCTTY,
        Mode::empty(),
    )
    .map(File::from)
    .map_err(|e| io::Error::other(format!("请提供普通文件，禁止符号链接（{e}）")))?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::other("配置必须是普通文件"));
    }
    if meta.uid() != user || meta.mode() & 0o022 != 0 {
        return Err(io::Error::other(
            "请使用当前用户拥有的配置文件并取消组和其他用户的写权限",
        ));
    }
    let mut data = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut data)?;
    if data.len() as u64 > MAX_BYTES {
        return Err(io::Error::other("配置文件过大，请限制在 64 KiB 内"));
    }
    String::from_utf8(data)
        .map(|s| (s, meta))
        .map_err(|_| io::Error::other("请使用 UTF-8 编码"))
}

pub(crate) mod credentials;
use credentials::{Delivery, Source};

impl Drop for Config {
    fn drop(&mut self) {
        if let Some(value) = &mut self.api_key {
            credentials::wipe(value);
        }
    }
}

#[cfg(test)]
fn parse(text: &str, lookup: impl FnOnce(&str) -> Option<String>) -> Result<Config, &'static str> {
    authenticate(text, Path::new("/unused"), lookup, None)
}

#[cfg(test)]
fn authenticate(
    text: &str,
    path: &Path,
    lookup: impl FnOnce(&str) -> Option<String>,
    delivery: Option<Delivery>,
) -> Result<Config, &'static str> {
    let (mut config, source) = fields(text)?;
    if let Some(value) = source.resolve(path, &config.permissions.raw_endpoint, lookup, delivery)? {
        config.api_key.replace(value);
    }
    Ok(config)
}

// 摘要和诊断共用同一次安全读取。会话 ask 限制不改变持久默认模式。
struct Inspection {
    cfg: Config,
    source: Source,
    count: usize,
    mode: super::Mode,
}

fn inspect(path: &Path, view: Option<&selection::View>) -> Result<Inspection, String> {
    let (text, meta) = read(path).map_err(|e| format!("配置读取失败，{e}"))?;
    if view.is_some_and(|v| v.stamp != selection::stamp(&text, &meta)) {
        return Err(selection::RETRY.into());
    }
    let table = document(&text)?;
    let count = table
        .get("providers")
        .and_then(toml::Value::as_table)
        .map_or(1, toml::Table::len);
    let mode = table
        .get("permissions")
        .and_then(|p| p.get("mode"))
        .and_then(toml::Value::as_str)
        .and_then(super::Mode::parse)
        .unwrap_or_default();
    let (cfg, source) = selection::effective(table, view)?;
    Ok(Inspection {
        cfg,
        source,
        count,
        mode,
    })
}

pub(crate) struct Summary {
    pub count: usize,
    pub origin: &'static str,
    pub auth: &'static str,
    pub auth_en: &'static str,
    pub origin_en: &'static str,
    pub instance: Option<String>,
    pub model: String,
    pub endpoint: &'static str,
    pub mode: super::Mode,
}

pub(crate) fn summary(view: Option<&selection::View>) -> Option<Summary> {
    use unicode_width::UnicodeWidthChar;
    let path = location("XDG_CONFIG_HOME", ".config", "config.toml")?;
    let Inspection {
        cfg,
        source,
        count,
        mode,
    } = inspect(&path, view).ok()?;
    // escape_debug 也识别 Unicode 格式控制符，保留普通引号与反斜杠。
    let model = cfg
        .model
        .chars()
        .map(|c| {
            if c.width().unwrap_or_default() == 0 || c.escape_debug().nth(1) == Some('u') {
                '�'
            } else {
                c
            }
        })
        .collect();
    Some(Summary {
        count,
        origin: origin(&cfg, view),
        auth: source.label(),
        auth_en: match source {
            Source::Anonymous => "none",
            Source::Env(_) => "environment",
            Source::File(_) => "0600 file",
            Source::Keyring(_) => "system keyring",
            Source::Session(_) => "session",
        },
        origin_en: match (
            view.is_some_and(|v| v.target.is_some()),
            view.is_some_and(|v| v.ask) || cfg.permissions.needs_review(),
        ) {
            (true, true) => "session override, manual approval only",
            (true, false) => "session override",
            (false, true) => "persistent default, manual approval only",
            (false, false) => "persistent default",
        },
        instance: Some(cfg.permissions.instance.clone()),
        model,
        endpoint: if cfg.base_url.scheme_str() == Some("http") {
            "HTTP (loopback)"
        } else {
            "HTTPS"
        },
        mode,
    })
}

fn origin(cfg: &Config, view: Option<&selection::View>) -> &'static str {
    let manual = view.is_some_and(|v| v.ask) || cfg.permissions.needs_review();
    match (view.is_some_and(|v| v.target.is_some()), manual) {
        (true, true) => "会话临时覆盖，仅人工审批",
        (true, false) => "会话临时覆盖",
        (false, true) => "持久默认，仅人工审批",
        (false, false) => "持久默认",
    }
}

fn document(text: &str) -> Result<toml::Table, &'static str> {
    text.parse()
        .map_err(|_| "TOML 格式无效，请检查引号和重复字段")
}

#[cfg(test)]
fn fields(text: &str) -> Result<(Config, Source), &'static str> {
    select(&document(text)?)
}

fn select(table: &toml::Table) -> Result<(Config, Source), &'static str> {
    let Some(version) = table.get("version") else {
        return legacy(table);
    };
    if version.as_integer() != Some(2) {
        return Err("仅支持整数版本 2");
    }
    allowed(
        table,
        &[
            "version",
            "agent",
            "providers",
            "credentials",
            "ui",
            "permissions",
        ],
    )?;
    settings::validate(table)?;
    let agent = table
        .get("agent")
        .and_then(toml::Value::as_table)
        .ok_or("缺少 agent 表")?;
    allowed(agent, &["provider", "model"])?;
    let selected = agent
        .get("provider")
        .and_then(toml::Value::as_str)
        .ok_or("缺少默认提供商")?;
    let providers = table
        .get("providers")
        .and_then(toml::Value::as_table)
        .ok_or("缺少 providers 表")?;
    let mut selected_table = None;
    for (name, value) in providers {
        if !valid_instance(name) {
            return Err("提供商实例名无效");
        }
        let provider = value.as_table().ok_or("提供商实例须为表")?;
        allowed(
            provider,
            &["protocol", "base_url", "api_key_env", "credential"],
        )?;
        if provider.get("protocol").and_then(toml::Value::as_str) != Some("openai-chat") {
            return Err("仅支持 openai-chat 协议");
        }
        if name == selected {
            selected_table = Some(provider);
        } else {
            let (_, local) = address(provider)?;
            Source::parse(provider, name, local)?;
        }
    }
    resolve(
        selected,
        selected_table.ok_or("默认提供商实例不存在")?,
        agent.get("model").and_then(toml::Value::as_str),
        table.get("permissions"),
    )
}

fn allowed(table: &toml::Table, keys: &[&str]) -> Result<(), &'static str> {
    if table.keys().any(|k| !keys.contains(&k.as_str())) {
        return Err("配置含未知字段，请勿写入明文密钥");
    }
    Ok(())
}

fn legacy(table: &toml::Table) -> Result<(Config, Source), &'static str> {
    if table
        .get("permissions")
        .and_then(|v| v.get("trust"))
        .is_some()
    {
        return Err("信任记录需要 v2");
    }
    if table.keys().any(|k| {
        !matches!(
            k.as_str(),
            "provider" | "model" | "base_url" | "api_key_env" | "permissions"
        )
    }) {
        return Err("仅允许 provider、model、base_url、api_key_env、permissions，请勿写入明文密钥");
    }
    let field = |name: &str| table.get(name).and_then(toml::Value::as_str);
    if field("provider") != Some("openai-chat") {
        return Err("请设置 provider = \"openai-chat\"");
    }
    resolve("default", table, field("model"), table.get("permissions"))
}

fn resolve(
    instance: &str,
    table: &toml::Table,
    model: Option<&str>,
    rules: Option<&toml::Value>,
) -> Result<(Config, Source), &'static str> {
    let model = model
        .filter(|v| !v.trim().is_empty() && !v.contains(char::is_control))
        .ok_or("model 必须是非空白且不含控制字符的字符串")?;
    let (base_url, local) = address(table)?;
    let mut permissions = super::permissions::Permissions::parse(
        rules,
        table
            .get("base_url")
            .and_then(toml::Value::as_str)
            .ok_or("缺少端点")?,
        model,
    )?;
    let key_name = Source::parse(table, instance, local)?;
    permissions.instance = instance.into();
    if let Some(records) = &permissions.trust {
        if records.is_empty() {
            permissions.bound = false;
        } else {
            let (target, scope) = selection::binding(instance, table, model, rules)?;
            permissions.bound = selection::trusted(records, instance, &target, &scope);
        }
    }
    Ok((
        Config {
            permissions,
            model: model.to_owned(),
            base_url,
            api_key: None,
        },
        key_name,
    ))
}

fn address(table: &toml::Table) -> Result<(Uri, bool), &'static str> {
    table
        .get("base_url")
        .and_then(toml::Value::as_str)
        .and_then(endpoint)
        .ok_or("base_url 须为 HTTPS 或显式回环 IP 的 HTTP 地址，禁止凭据、查询和片段")
}

fn valid_instance(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}

pub(super) fn valid_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|c| c == b'_' || c.is_ascii_alphabetic())
        && bytes.all(|c| c == b'_' || c.is_ascii_alphanumeric())
}

pub(super) fn endpoint(text: &str) -> Option<(Uri, bool)> {
    if text.contains(['?', '#', '\\']) {
        return None;
    }
    let uri = text.parse::<Uri>().ok()?;
    let authority = uri.authority()?;
    if authority.as_str().contains('@') {
        return None;
    }
    let host = authority.host();
    let suffix = authority.as_str().strip_prefix(host)?;
    if !suffix.is_empty() {
        let port = suffix.strip_prefix(':')?;
        if !port.bytes().all(|b| b.is_ascii_digit()) || port.parse::<u16>().ok()? == 0 {
            return None;
        }
    }
    // 仅按字面 IP 判断回环，不依赖 DNS、localhost 或数字缩写。
    let local = if let Some(ip) = host.strip_prefix('[') {
        ip.strip_suffix(']')?
            .parse::<Ipv6Addr>()
            .ok()?
            .is_loopback()
    } else if let Ok(ip) = host.parse::<Ipv4Addr>() {
        ip.is_loopback()
    } else {
        if host.bytes().all(|c| c.is_ascii_digit() || c == b'.')
            || !host.split('.').all(|label| {
                !label.is_empty()
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
        {
            return None;
        }
        false
    };
    match uri.scheme_str()? {
        "https" => Some((uri, local)),
        "http" if local => Some((uri, true)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(url: &str) -> String {
        format!("provider = 'openai-chat'\nmodel = '测试'\nbase_url = '{url}'\n")
    }

    #[test]
    fn literal_loopback_can_omit_credentials() {
        for url in [
            "http://127.0.0.1:8080/v1",
            "http://127.1.2.3",
            "http://[::1]:8000",
            "https://[::1]/v1",
        ] {
            let cfg = parse(&input(url), |_| panic!("unexpected key lookup")).unwrap();
            assert_eq!(cfg.model, "测试");
            assert_eq!(cfg.base_url, url.parse::<Uri>().unwrap());
            assert!(cfg.api_key.is_none());
        }
    }

    #[test]
    fn remote_requires_https_and_reads_only_the_selected_key() {
        let url = "https://example.invalid:443/v1";
        let mut text = input(url);
        assert!(parse(&text, |_| None).is_err());
        text.push_str("api_key_env = '_PROVIDER_KEY_2'");
        let cfg = parse(&text, |key| {
            assert_eq!(key, "_PROVIDER_KEY_2");
            Some("fake-key".into())
        })
        .unwrap();
        text.clear();
        assert_eq!(cfg.model, "测试");
        assert_eq!(cfg.base_url, url.parse::<Uri>().unwrap());
        assert_eq!(cfg.api_key.as_deref(), Some("fake-key"));
    }

    #[test]
    fn invalid_endpoints_never_read_credentials() {
        for url in [
            "http://localhost",
            "http://127.1",
            "http://2130706433",
            "http://[::ffff:127.0.0.1]",
            "http://127.0.0.1.example.invalid",
            "http://192.168.1.1",
            "ftp://127.0.0.1",
            "https://",
            "/v1",
            "https://example.invalid:65536",
            "https://127.0.0.999",
            "https://example.invalid:0",
            "https://example.invalid:",
            "https://[::1]x",
            "https://@example.invalid",
            "https://example.invalid?token=secret",
            "https://example.invalid/#secret",
            "https://example.invalid\\path",
            "https://invalid..name",
            "https://127.0.0.1:80@other.invalid",
        ] {
            let text = input(url) + "api_key_env = 'KEY'";
            assert!(
                parse(&text, |_| panic!("unexpected lookup for {url}")).is_err(),
                "{url}"
            );
        }
    }

    #[test]
    fn reject_bad_fields_before_key_lookup() {
        let text = input("http://127.0.0.1");
        for invalid in [
            text.replace("openai-chat", "unknown"),
            text.replace("测试", "   "),
            text.replace("'测试'", "false"),
            text.replace("'测试'", "\"a\\nb\""),
            format!("{text}model='duplicate'"),
            format!("{text}api_key_env=123"),
            format!("{text}api_key_env='9bad'"),
            format!("{text}api_key_env='bad-name'"),
            format!("{text}[extra]"),
        ] {
            assert!(parse(&invalid, |_| panic!("unexpected key lookup")).is_err());
        }
        assert!(
            matches!(parse(&(text + "api_key_env='MISSING'"), |_| None), Err(msg) if msg.contains("环境变量名") && !msg.contains("MISSING"))
        );
    }
}

#[cfg(test)]
mod version_tests;

pub(in crate::agent) mod storage;
