//! 前缀用于查找和执行。普通参数和重定向始终读取原环境。
use super::*;
use crate::parser::Redirect;
use std::os::unix::ffi::OsStringExt;

#[derive(Default)]
pub(super) struct Command {
    pub analysis: Option<String>,
    pub function: Option<crate::functions::Definition>,
    pub prefixes: Vec<OsString>,
    pub block: Option<Box<parser::Pipeline>>,
    pub assignment_status: u8,
    pub argv: Vec<OsString>,
    pub redirects: Vec<Redirect<(OsString, bool)>>,
    pub overlay: Option<Environment>,
    pub hidden_program: bool,
    pub hidden_args: bool,
}

impl Command {
    pub fn prepare(
        cmd: SimpleCommand,
        status: u8,
        original: &Environment,
    ) -> Result<Self, crate::word::glob::Error> {
        let function = cmd
            .words
            .first()
            .and_then(|w| w.bare())
            .and_then(crate::functions::lookup);
        let mut prefixes = Vec::new();
        let mut argv = Vec::<OsString>::new();
        let mut hidden_program = false;
        let mut hidden_args = false;
        for word in cmd.words {
            if cmd.agent_pipe && argv.is_empty() {
                // 任务首词中的问号等标点不能触发文件名展开。
                argv.push(OsString::from_vec(word.pipe_name().ok_or("无效任务")?));
                continue;
            }
            if argv.is_empty() {
                if word.assigns_special() {
                    return Err("特殊变量不可赋值".into());
                }
                hidden_program |= word.expanded();
            }
            hidden_args |= word.expanded();
            if argv.first().is_some_and(|name| name == "export") && word.assignment().is_some() {
                argv.push(word.assignment_value(status, original)?);
            } else {
                for field in word.fields(status, original)? {
                    if field.as_bytes().contains(&b'=') {
                        if argv.first().is_some_and(|name| name == "export") {
                            return Err("export 赋值须使用源码中的合法名称和等号".into());
                        }
                        hidden_program |= argv.is_empty();
                    }
                    argv.push(field);
                }
            }
        }
        let mut overlay = None;
        for assignment in cmd.assignments {
            let env = overlay.get_or_insert_with(|| original.clone());
            let bytes = assignment.assignment_value(status, env)?.into_vec();
            let (name, value) = split_assignment(&bytes).ok_or("无效赋值")?;
            prefixes.push(name.to_owned());
            env.set(name, value, !argv.is_empty())?;
        }
        if let Some((program, args)) = argv.split_first()
            && (program == "export" || program == "unset")
            && !args.is_empty()
        {
            let mut check = original.clone();
            apply_variables(&mut check, program == "export", args)?;
        }
        let mut redirects = Vec::new();
        for redirect in cmd.redirects {
            redirects.push(match redirect {
                Redirect::Read(path) => Redirect::Read(path.target(status, original)?),
                Redirect::Write {
                    stderr,
                    append,
                    path,
                } => Redirect::Write {
                    stderr,
                    append,
                    path: path.target(status, original)?,
                },
                Redirect::Duplicate {
                    stderr,
                    source_stderr,
                } => Redirect::Duplicate {
                    stderr,
                    source_stderr,
                },
            });
        }
        Ok(Self {
            analysis: None,
            function,
            prefixes,
            block: cmd.block,
            assignment_status: 0,
            argv,
            redirects,
            overlay,
            hidden_program,
            hidden_args,
        })
    }

    pub fn builtin(&self) -> bool {
        self.argv.first().is_none_or(|p| builtin_name(p.as_bytes()))
    }
}

pub(crate) fn builtin_name(name: &[u8]) -> bool {
    matches!(
        name,
        b"true"
            | b"break"
            | b"continue"
            | b"false"
            | b":"
            | b"cd"
            | b"pwd"
            | b"exit"
            | b"jobs"
            | b"fg"
            | b"bg"
            | b"export"
            | b"unset"
            | b"alias"
            | b"unalias"
    )
}

pub(super) fn split_assignment(bytes: &[u8]) -> Option<(&OsStr, OsString)> {
    let index = bytes.iter().position(|&b| b == b'=')?;
    Some((
        OsStr::from_bytes(&bytes[..index]),
        OsString::from_vec(bytes[index + 1..].to_vec()),
    ))
}

impl Session {
    // 这里只更新内存。配置和凭据检查延迟到显式入口。
    pub(super) fn commit_environment(&mut self, next: Environment) {
        // 临时绑定全部恢复后才判断导出环境是否改变，避免误清 Agent 会话。
        if self.function_depth > 0 {
            self.environment = next;
            return;
        }
        if self.environment.main_pid != std::process::id() {
            if self.capturing || self.nested {
                self.environment = next;
            }
            return;
        }
        self.history_stale |= ["HOME", "XDG_STATE_HOME", "XDG_CONFIG_HOME"]
            .iter()
            .any(|name| self.environment.exported(name) != next.exported(name));
        if self.environment.envp() != next.envp() {
            crate::paths::install(&next);
            self.invalidate_agent();
        }
        self.environment = next;
    }

    pub(super) fn change_variables(
        &mut self,
        export: bool,
        args: &[OsString],
        overlay: Option<&Environment>,
        streams: &mut Streams,
    ) -> u8 {
        if export && args.is_empty() {
            for name in overlay.unwrap_or(&self.environment).names() {
                if writeln!(streams.output, "{}", name.as_bytes().escape_ascii()).is_err() {
                    let _ = writeln!(streams.error, "rush: export: 输出失败");
                    return 1;
                }
            }
            return 0;
        }
        let mut next = self.environment.clone();
        if let Err(message) = apply_variables(&mut next, export, args) {
            let _ = writeln!(streams.error, "rush: {message}");
            return 2;
        }
        self.commit_environment(next);
        0
    }
}
fn apply_variables(
    next: &mut Environment,
    export: bool,
    args: &[OsString],
) -> Result<(), &'static str> {
    for arg in args {
        let result = if !export {
            next.unset(arg)
        } else if let Some((name, value)) = split_assignment(arg.as_bytes()) {
            next.set(name, value, true)
        } else {
            // export NAME 只改变属性，不从前缀恢复已被显式赋值覆盖的值。
            next.export(arg)
        };
        result?;
    }
    Ok(())
}
