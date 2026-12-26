use super::*;

const MULTI: &str = r#"version = 2
[agent]
provider = "work-2"
model = "fixture"
[providers.other]
protocol = "openai-chat"
base_url = "https://unused.invalid"
api_key_env = "UNUSED"
[providers.work-2]
protocol = "openai-chat"
base_url = "http://127.0.0.1/v1"
api_key_env = "SELECTED"
[credentials]
store = "auto"
[ui]
language = "zh-CN"
"#;

#[test]
fn selected_instance_only() {
    let cfg = parse(MULTI, |name| {
        assert!(name == "SELECTED");
        Some("fixture".into())
    })
    .unwrap();
    assert!(cfg.model == "fixture" && cfg.base_url == "http://127.0.0.1/v1");
}

#[test]
fn reject_invalid_instance_characters_before_lookup() {
    for name in ["bad/name", "bad.name"] {
        let invalid = MULTI
            .replace("[providers.work-2]", r#"[providers."work-2"]"#)
            .replace("work-2", name);
        let result = parse(&invalid, |_| panic!("unexpected lookup for {name}"));
        assert_eq!(result.err(), Some("提供商实例名无效"), "{name}");
    }
}

#[test]
fn reject_invalid_before_lookup() {
    for invalid in [
        MULTI.replace("= 2", "= 3"),
        MULTI.replace("= 2", "= 2.0"),
        MULTI.replace("= 2", "= '2'"),
        MULTI.replace("version = 2", ""),
        MULTI.replace("[agent]", "[agent]\nextra=1"),
        MULTI.replace("provider = \"work-2\"", ""),
        MULTI.replace("providers.work-2", "providers.absent"),
        MULTI.replace("work-2", &"a".repeat(65)),
        MULTI.replace("fixture", " "),
        MULTI.replace("fixture", r"bad\n"),
        MULTI.replacen("openai-chat", "other", 1),
        MULTI.replace("https:", "http:"),
        MULTI.replace("unused.invalid", "user@unused.invalid"),
        MULTI.replace("unused.invalid", "unused.invalid?q"),
        MULTI.replace("unused.invalid", "unused.invalid#fragment"),
        MULTI.replace("api_key_env = \"UNUSED\"", ""),
        MULTI.replace("UNUSED", "9INVALID"),
        MULTI.replace("api_key_env", &["api", "key"].join("_")),
        MULTI.replace("store =", "extra ="),
        MULTI.replace("auto", "invalid"),
        MULTI.replace("language =", "extra ="),
        MULTI.replace("\"zh-CN\"", "true"),
        format!("provider='openai-chat'\n{MULTI}"),
        format!("model='bad'\n{MULTI}"),
        format!("unknown='bad'\n{MULTI}"),
        format!("{MULTI}[permissions]\nunknown=true"),
        format!("{MULTI}[permissions.auto.reviewer]\nextra=true"),
    ] {
        let Err(msg) = parse(&invalid, |_| panic!("unexpected lookup")) else {
            panic!("invalid config accepted")
        };
        assert!(!msg.contains("unused.invalid") && !msg.contains("SELECTED"));
    }
}

#[test]
fn v2_file_checks_precede_authentication() {
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};
    let dir = std::env::temp_dir().join(format!("rush-v2-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let path = dir.join("config.toml");
    let rejected = |reason: &str| {
        let Err(error) = load_at(&path, |_| panic!("unexpected lookup"), None) else {
            panic!("unsafe config accepted")
        };
        assert!(
            error.contains(reason)
                && !error.contains("unused.invalid")
                && !error.contains("SELECTED")
        );
    };
    fs::write(&path, format!("{MULTI}#{}", "a".repeat(MAX_BYTES as usize))).unwrap();
    rejected("过大");
    fs::write(&path, [MULTI.as_bytes(), b"\xff"].concat()).unwrap();
    rejected("UTF-8");
    fs::write(&path, MULTI).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o666)).unwrap();
    rejected("权限");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    fs::rename(&path, dir.join("original")).unwrap();
    symlink("original", &path).unwrap();
    rejected("符号链接");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn managed_reference() {
    let reference = "credential = 'file:0123456789abcdef0123456789abcdef'";
    let text = MULTI.replace("api_key_env = \"SELECTED\"", reference);
    assert!(fields(&text).is_ok());
    assert!(
        fields(&text.replace(reference, &format!("{reference}\napi_key_env='OTHER'"))).is_err()
    );
    for invalid in ["file:../x", "auto:123", "session:", "file:", "env:BAD-NAME"] {
        assert!(fields(&text.replace(reference, &format!("credential='{invalid}'"))).is_err());
    }
}
