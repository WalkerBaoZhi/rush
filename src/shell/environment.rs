use std::collections::BTreeMap;
use std::env;
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt;

#[derive(Clone, Default)]
struct Variable {
    // 待导出变量尚无值，不能把它传成 NAME=。
    value: Option<OsString>,
    exported: bool,
    parameter: bool,
}

// 显式克隆用于暂存整组修改和命令前缀。避免派生 Debug 泄露继承值。
#[derive(Clone)]
pub(crate) struct Environment {
    vars: BTreeMap<OsString, Variable>,
    // $$ 始终指向父 Shell，子进程不能提交父会话变更。
    pub(crate) main_pid: u32,
}

impl Default for Environment {
    fn default() -> Self {
        let mut vars: BTreeMap<_, _> = env::vars_os()
            .map(|(key, value)| {
                (
                    key,
                    Variable {
                        value: Some(value),
                        exported: true,
                        parameter: false,
                    },
                )
            })
            .collect();
        // 继承的 PWD 可能不可信。保留导出属性，按实际 cwd 动态取值。
        vars.insert(
            "PWD".into(),
            Variable {
                value: None,
                exported: true,
                parameter: false,
            },
        );
        Self {
            vars,
            main_pid: std::process::id(),
        }
    }
}

pub(crate) fn valid_name(name: &[u8]) -> bool {
    matches!(name, [b'a'..=b'z' | b'A'..=b'Z' | b'_', rest @ ..]
        if rest.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'_'))
}

fn check(name: &OsStr) -> Result<(), &'static str> {
    if valid_name(name.as_bytes()) {
        Ok(())
    } else {
        Err("变量名无效")
    }
}

impl Environment {
    pub(crate) fn parameter(&self, key: &[u8]) -> bool {
        self.vars
            .get(OsStr::from_bytes(key))
            .is_some_and(|v| v.parameter)
    }
    pub(super) fn bind(&mut self, key: &str, value: OsString) {
        self.vars.insert(
            key.into(),
            Variable {
                value: Some(value),
                exported: false,
                parameter: true,
            },
        );
    }
    pub(super) fn restore(&mut self, key: OsString, old: &Self) {
        if let Some(v) = old.vars.get(&key) {
            self.vars.insert(key, v.clone());
        } else {
            self.vars.remove(&key);
        }
    }
    pub(crate) fn get(&self, key: &OsStr) -> Option<OsString> {
        if key == "PWD" {
            return env::current_dir().ok().map(|p| p.into_os_string());
        }
        self.vars.get(key)?.value.clone()
    }

    pub(super) fn remember_directory(&mut self, old: OsString) {
        self.vars.entry("OLDPWD".into()).or_default().value = Some(old);
    }

    pub(crate) fn set(
        &mut self,
        name: &OsStr,
        value: OsString,
        export: bool,
    ) -> Result<(), &'static str> {
        check(name)?;
        if name == "PWD" || name == "OLDPWD" {
            return Err("目录变量不可赋值");
        }
        if value.as_bytes().contains(&0) {
            return Err("变量值不能包含 NUL");
        }
        let var = self.vars.entry(name.into()).or_default();
        var.value = Some(value);
        var.exported |= export;
        Ok(())
    }

    pub(crate) fn export(&mut self, name: &OsStr) -> Result<(), &'static str> {
        check(name)?;
        self.vars.entry(name.into()).or_default().exported = true;
        Ok(())
    }

    pub(crate) fn unset(&mut self, name: &OsStr) -> Result<(), &'static str> {
        check(name)?;
        if name == "PWD" {
            return Err("PWD 不可删除");
        }
        self.vars.remove(name);
        Ok(())
    }

    pub(super) fn exported(&self, name: &str) -> Option<&OsStr> {
        self.vars
            .get(OsStr::new(name))
            .filter(|var| var.exported)?
            .value
            .as_deref()
    }

    pub(crate) fn path(&self) -> OsString {
        self.get(OsStr::new("PATH"))
            .unwrap_or_else(|| "/bin:/usr/bin".into())
    }

    pub(crate) fn envp(&self) -> Vec<(OsString, OsString)> {
        self.vars
            .iter()
            .filter(|(_, var)| var.exported)
            .filter_map(|(key, _)| Some((key.clone(), self.get(key)?)))
            .collect()
    }

    pub(crate) fn names(&self) -> Vec<OsString> {
        self.vars
            .iter()
            .filter(|(_, var)| var.exported)
            .map(|(key, _)| key.clone())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_empty_local_and_overlay() {
        let mut vars = Environment {
            vars: BTreeMap::new(),
            main_pid: std::process::id(),
        };
        let key = OsStr::new("A");
        vars.export(key).unwrap();
        assert_eq!(vars.names(), [key]);
        assert!(vars.envp().is_empty());
        vars.set(key, "".into(), false).unwrap();
        assert_eq!(vars.envp(), [(key.to_owned(), OsString::new())]);
        vars.unset(key).unwrap();
        vars.set(key, "local".into(), false).unwrap();
        assert!(vars.envp().is_empty());
        let mut overlay = vars.clone();
        let bytes = OsStr::from_bytes(&[255]);
        overlay.set(key, bytes.into(), true).unwrap();
        assert_eq!(overlay.envp(), [(key.to_owned(), bytes.to_owned())]);
        assert_eq!(vars.get(key), Some("local".into()));
    }

    #[test]
    fn protected_names_and_path_fallback() {
        let mut vars = Environment {
            vars: BTreeMap::new(),
            main_pid: std::process::id(),
        };
        for key in ["", "1A", "a-b", "中文", "?", "$", "PWD", "OLDPWD"] {
            assert!(vars.set(OsStr::new(key), "x".into(), true).is_err());
        }
        assert!(vars.names().is_empty());
        assert!(vars.unset(OsStr::new("PWD")).is_err());
        vars.unset(OsStr::new("OLDPWD")).unwrap();
        assert_eq!(vars.path(), "/bin:/usr/bin");
        vars.set(OsStr::new("PATH"), "".into(), false).unwrap();
        assert!(vars.path().is_empty());
    }
}
