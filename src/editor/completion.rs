//! CONFIG MODE 不回退到 Shell 补全。单项返回插入后缀，多项返回展示词。
use crate::{agent::models, shell::Session};

const COMMANDS: &[&str] = &[
    "@@settings",
    "@@config",
    "@@permissions",
    "@@help",
    "@@fn",
    "@@functions",
    "@@status",
    "@@doctor",
    "@@onboard",
    "@@models",
    "@@model",
    "@@providers",
    "@@provider",
    "@@connect",
    "@@login",
    "@@disconnect",
    "@@logout",
];
const OPTIONS: &[&str] = &[
    "--current",
    "--refresh",
    "--session",
    "--reset",
    "--recent",
    "--capabilities",
];

fn safe(word: &str) -> bool {
    !word.contains(['>', '<', '|', ';', '&', '$', '`', '\\', '"', '\'', '(', ')'])
        && !word.contains(char::is_control)
}

pub(super) fn candidates(text: &str, session: &Session) -> Vec<String> {
    if !safe(text) {
        return vec![];
    }
    let words: Vec<_> = text.splitn(5, ' ').collect();
    let Some((&prefix, args)) = words.split_last() else {
        return vec![];
    };
    let mut items = Vec::new();
    let mut add = |values: &[&str]| items.extend(values.iter().map(|s| s.to_string()));
    match args {
        [] => add(COMMANDS),
        ["@@fn" | "@@functions"] => add(&["list", "show", "save", "remove"]),
        ["@@fn" | "@@functions", "show" | "remove" | "save"] => items = crate::functions::names(),
        ["@@fn" | "@@functions", "save", n] if !n.is_empty() => add(&["--from-last"]),
        ["@@settings" | "@@config"] => add(&["show", "set", "reset"]),
        ["@@settings" | "@@config", "set"] => add(&crate::agent::settings::KEYS),
        ["@@settings" | "@@config", "set", key] => add(crate::agent::settings::values(key)),
        ["@@permissions"] => add(&["show", "mode", "revoke", "reset-full"]),
        ["@@permissions", "mode"] => add(&["ask", "auto", "full"]),
        ["@@permissions", "revoke"] => {
            add(&["all"]);
            if let Some((names, _)) = session.completion_data(None) {
                items.extend(names);
            }
        }
        ["@@doctor"] => add(&["--full"]),
        ["@@providers" | "@@provider"] => add(&["show", "use", "remove"]),
        ["@@connect" | "@@login" | "@@disconnect" | "@@logout"]
        | ["@@providers" | "@@provider", "show" | "use" | "remove"] => {
            if let Some((names, _)) = session.completion_data(None) {
                items = names;
            }
        }
        ["@@model" | "@@models"]
        | ["@@model" | "@@models", "--session"]
        | ["@@provider" | "@@providers", "use", _] => {
            if args.len() == 1 {
                add(OPTIONS);
            }
            let target = args.get(2).copied();
            if let Some((names, ids)) = session.completion_data(target) {
                if target.is_none() {
                    items.extend(names.into_iter().map(|n| format!("{n}/")));
                }
                items.extend(
                    ids.iter()
                        .filter(|id| {
                            models::valid_id(id)
                                && safe(id)
                                && !id.starts_with('-')
                                && !id.contains("://")
                        })
                        .cloned(),
                );
            }
        }
        _ => return vec![],
    }
    finish(prefix, items)
}

fn finish(prefix: &str, mut items: Vec<String>) -> Vec<String> {
    items.retain(|s| s.starts_with(prefix));
    items.sort_unstable();
    items.dedup();
    if let (Some(first), Some(last)) = (items.first(), items.last()) {
        // 截断展示前比较首尾，按字符边界截取公共前缀。
        let common: String = first
            .chars()
            .zip(last.chars())
            .take_while(|(a, b)| a == b)
            .map(|(a, _)| a)
            .collect();
        if common.len() > prefix.len() || first == last {
            return vec![common[prefix.len()..].to_owned()];
        }
    }
    items.truncate(30);
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grammar() {
        let session = Session::default();
        let complete = |s: &str| candidates(s, &session);
        assert_eq!(complete("@@").len(), 17);
        assert_eq!(complete("@@per"), ["missions"]);
        assert_eq!(
            complete("@@permissions "),
            ["mode", "reset-full", "revoke", "show"]
        );
        assert_eq!(complete("@@permissions mode "), ["ask", "auto", "full"]);
        assert_eq!(complete("@@se"), ["ttings"]);
        assert_eq!(complete("@@conf"), ["ig"]);
        for cmd in ["@@settings", "@@config"] {
            assert_eq!(complete(&format!("{cmd} ")), ["reset", "set", "show"]);
            assert_eq!(complete(&format!("{cmd} set ")).len(), 5);
            for key in crate::agent::settings::KEYS {
                let mut expected = crate::agent::settings::values(key).to_vec();
                expected.sort();
                assert_eq!(complete(&format!("{cmd} set {key} ")), expected);
            }
            for sub in ["show", "reset"] {
                assert!(complete(&format!("{cmd} {sub} ")).is_empty())
            }
        }
        assert_eq!(complete("@@doc"), ["tor"]);
        assert_eq!(complete("@@doctor "), ["--full"]);
        assert_eq!(complete("@@doctor --"), ["full"]);
        assert_eq!(complete("@@st"), ["atus"]);
        assert_eq!(complete("@@log"), ["@@login", "@@logout"]);
        assert_eq!(complete("@@pro"), ["vider"]);
        for cmd in ["@@provider", "@@providers"] {
            assert_eq!(complete(&format!("{cmd} ")), ["remove", "show", "use"]);
        }
        for line in [
            "@@doctor --full ",
            "@@help ",
            "@@status ",
            "@@onboard ",
            "@@model  ",
            "@@model --current ",
            "@@providers remove a ",
            "@@provider use a b ",
        ] {
            assert!(complete(line).is_empty());
        }
        for c in "$><|;&'\"\\\n\x1b\u{85}".chars() {
            assert!(complete(&format!("@@models {c}")).is_empty());
        }
    }

    #[test]
    fn common_prefix_before_display_limit() {
        assert_eq!(finish("a", vec!["a中文".into(), "a中国".into()]), ["中"]);
        let mut items: Vec<_> = (0..35).rev().map(|i| format!("a{i:02}")).collect();
        items.push("b".into());
        let shown = finish("", items);
        assert_eq!(shown.len(), 30);
        assert_eq!(shown[0], "a00");
        assert_eq!(shown[29], "a29");
    }
}
