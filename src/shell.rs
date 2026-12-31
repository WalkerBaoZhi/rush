mod command;
mod directory;
pub(crate) mod environment;
mod function;
mod substitution;
use command::Command;
pub(crate) use command::builtin_name;
use environment::Environment;
mod recent;
use crate::agent::models::{Listing, Query, valid_id};
use crate::agent::selection::{RETRY, Switch, View};
use crate::executor::Streams;
use crate::jobs::{Job, Jobs};
use crate::parser::{self, Condition, SimpleCommand};
use crate::terminal;
use nix::unistd::{ForkResult, Pid, fork, setpgid};
use std::env;
use std::ffi::{OsStr, OsString};
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;

pub enum Outcome {
    Continue,
    Jump { levels: usize, again: bool },
    Interrupted,
    Stopped,
    SyntaxError,
    Exit,
}

#[derive(Default)]
pub struct Session {
    generation: u64,
    pub context: crate::context::Context,
    function_depth: usize,
    depth: usize,
    nested: bool,
    capturing: bool,
    fatal: Option<u8>,
    pub aliases: crate::alias::Aliases,
    pub environment: Environment,
    observed: Option<View>,
    pub history_stale: bool,
    pub private_pipe: bool,
    records: recent::Records,
    pub status: u8,
    listing: Option<(View, Listing)>,
    pub jobs: Jobs,
    pub selection: Option<View>,
    pub preview: Option<View>,
    pub vault: crate::agent::credentials::Vault,
}

enum Stage<'a> {
    Wizard(Box<dyn FnOnce() -> io::Result<u8> + 'a>),
    Switch(&'a Switch, io::PipeWriter),
    Command(Command),
    Models(&'a View, Query<'a>),
    Agent(Command, bool),
}

impl Session {
    fn invalidate_agent(&mut self) {
        self.context = Default::default();
        self.jobs.expire_internal();
        self.preview = None;
        self.selection = None;
        self.listing = None;
        self.records = Default::default();
        self.vault = Default::default();
        self.observed = None;
        crate::agent::credentials::invalidate();
    }

    pub fn observe_config(&mut self) {
        let current = View::current();
        if self.observed.as_ref().is_some_and(|old| old != &current) {
            self.invalidate_agent();
        }
        self.observed = Some(current);
    }

    pub(crate) fn wizard_job(&mut self, run: impl FnOnce() -> io::Result<u8>) -> io::Result<u8> {
        self.jobs.interruption = None;
        self.launch(std::iter::once(Stage::Wizard(Box::new(run))), false)?;
        Ok(self.status)
    }
    pub(crate) fn saved_default(&mut self) {
        self.jobs.expire_internal();
        self.observed = Some(View::current());
        self.preview = None;
        self.selection = None;
        self.listing = None;
    }

    pub(crate) fn completion_data(&self, target: Option<&str>) -> Option<(Vec<String>, &[String])> {
        crate::agent::selection::completion_data(
            self.selection.as_ref(),
            self.listing.as_ref(),
            target,
        )
    }

    pub fn preview_model(&mut self) -> Option<crate::agent::Summary> {
        self.preview = Some(self.selection.clone().unwrap_or_else(View::current));
        crate::agent::summary(self.preview.as_ref())
    }
    pub fn refresh_selection(&mut self) -> io::Result<()> {
        if self.selection.as_ref().is_some_and(|v| !v.fresh()) {
            self.jobs.expire_internal();
            self.selection = None;
            self.preview = None;
            return Err(io::Error::other(RETRY));
        }
        Ok(())
    }
    #[cfg(test)]
    pub(crate) fn switch(&mut self, target: Option<(String, String)>) -> io::Result<()> {
        self.refresh_selection()?;
        let plan = Switch::new(target, self.selection.as_ref()).map_err(io::Error::other)?;
        self.apply_switch(plan)
    }
    pub(crate) fn apply_switch(&mut self, plan: Switch) -> io::Result<()> {
        let (reader, writer) = io::pipe()?;
        self.jobs.interruption = None;
        self.launch(std::iter::once(Stage::Switch(&plan, writer)), false)?;
        if self.status != 0 {
            return Err(io::Error::other("切换未完成"));
        }
        self.selection = plan.validate(reader).map_err(io::Error::other)?;
        self.jobs.expire_internal();
        self.observed = Some(View::current());
        self.remember();
        self.preview = None;
        Ok(())
    }

    pub(crate) fn verify_model(&mut self, plan: &Switch) -> io::Result<()> {
        self.launch(
            std::iter::once(Stage::Models(plan.candidate(), Query::Verify)),
            false,
        )?;
        Ok(())
    }

    pub fn doctor(&mut self, full: bool) -> io::Result<u8> {
        self.jobs.interruption = None;
        let view = self.selection.clone().unwrap_or_else(View::current);
        self.launch(
            std::iter::once(Stage::Models(&view, Query::Doctor { full })),
            false,
        )?;
        Ok(self.status)
    }

    pub fn manage_models(
        &mut self,
        id: Option<&str>,
        temporary: bool,
        enhanced: bool,
    ) -> io::Result<u8> {
        use nix::sys::memfd::{MFdFlags, memfd_create};
        self.jobs.interruption = None;
        self.status = 1;
        let view = self.selection.clone().unwrap_or_else(View::current);
        let ((provider, model), plan) = if let Some(id) = id {
            let listed = self
                .listing
                .as_ref()
                .filter(|(_, l)| l.ids.iter().any(|m| m == id))
                .map(|(v, _)| v);
            let target = view.resolve(id, listed).map_err(io::Error::other)?;
            if !valid_id(&target.1) {
                eprintln!("rush: 模型 ID 无效");
                return Ok(2);
            }
            let plan = Switch::new(Some(target.clone()), Some(&view)).map_err(io::Error::other)?;
            self.verify_model(&plan)?;
            if self.status != 0 {
                return Ok(self.status);
            }
            (target, plan)
        } else {
            // 列表可能大于管道容量。匿名文件只传过滤后的 ID，父进程在子进程退出后限长读取。
            let recent = self.recent_ids(&view);
            let file = std::fs::File::from(memfd_create("rush-models", MFdFlags::MFD_CLOEXEC)?);
            self.launch(
                std::iter::once(Stage::Models(
                    &view,
                    Query::List {
                        file: &file,
                        recent: &recent,
                        enhanced,
                    },
                )),
                false,
            )?;
            if self.status != 0 {
                return Ok(self.status);
            }
            if !view.fresh() {
                return Err(io::Error::other(RETRY));
            }
            // Esc 在写入列表之前返回，保留原缓存。
            if file.metadata()?.len() == 0 {
                return Ok(0);
            }
            let page = Listing::receive(file)?;
            let (_, page) = self.listing.insert((view.clone(), page));
            if !enhanced || page.ids.is_empty() {
                return Ok(0);
            }
            let cfg = crate::agent::summary(Some(&view)).ok_or_else(|| io::Error::other(RETRY))?;
            let Some(model) =
                crate::editor::menu::model(&cfg.model, page, &recent, &mut self.jobs)?
            else {
                return Ok(if self.jobs.interruption.is_some() {
                    130
                } else {
                    0
                });
            };
            let target = (cfg.instance.ok_or_else(|| io::Error::other(RETRY))?, model);
            let plan = Switch::new(Some(target.clone()), Some(&view)).map_err(io::Error::other)?;
            (target, plan)
        };
        let plan = if temporary { plan } else { plan.persist() };
        if let Err(e) = self.apply_switch(plan) {
            if self.status == 130 {
                return Ok(130);
            }
            return Err(e);
        }
        println!("已切换到 {provider} / {model}");
        Ok(0)
    }

    // 以独立前台作业运行同一二进制，沿用终端交接和信号处理。任务不经 Shell 解析。
    pub fn agent(&mut self, task: &[u8], mode: crate::agent::Mode) {
        use crate::agent::Mode;
        if !std::str::from_utf8(task).is_ok_and(|s| !s.trim().is_empty() && !s.contains('\0')) {
            eprintln!("rush: @ 后需要非空的 UTF-8 任务");
            self.status = 2;
            return;
        }
        let permission = match mode {
            Mode::Ask => "ask",
            Mode::Auto => "auto",
            Mode::Full => "full",
        };
        let command = Command {
            argv: [
                b"/proc/self/exe".as_slice(),
                b"--permissions",
                permission.as_bytes(),
                b"-a",
                task,
            ]
            .into_iter()
            .map(|b| OsStr::from_bytes(b).to_owned())
            .collect(),
            ..Default::default()
        };
        self.jobs.interruption = None;
        if let Err(error) = self.launch(
            std::iter::once(Stage::Agent(command, mode == Mode::Full)),
            false,
        ) {
            eprintln!("rush: 启动 Agent 失败，{error}");
            self.status = 1;
        }
        eprintln!();
    }

    pub fn execute(&mut self, unit: parser::Unit) -> Outcome {
        self.jobs.refresh();
        let list = match unit {
            Ok(list) => list,
            Err(message) => {
                eprintln!("rush: {message}");
                self.status = 2;
                return Outcome::SyntaxError;
            }
        };
        for mut pipeline in list {
            if terminal::interrupted() {
                self.status = 130;
                return Outcome::Interrupted;
            }
            match pipeline.condition {
                Condition::Success if self.status != 0 => continue,
                Condition::Failure if self.status == 0 => continue,
                _ => {}
            }
            self.jobs.interruption = None;
            // 只有独立前台块在本会话展开并恢复标准流。
            let tail = if !pipeline.background
                && let [cmd] = pipeline.commands.as_mut_slice()
                && let Some(block) = cmd.block.take()
            {
                pipeline.iteration = block.iteration;
                pipeline.branches = block.branches;
                pipeline
                    .commands
                    .pop()
                    .filter(|cmd| !cmd.redirects.is_empty())
            } else {
                None
            };
            let _restore = if let Some(mut tail) = tail {
                match self.block_streams(&mut tail) {
                    Ok(saved) => Some(saved),
                    Err(e) => {
                        let outcome = self.expansion_error(e);
                        if !matches!(outcome, Outcome::Continue) || self.fatal.is_some() {
                            return outcome;
                        }
                        if pipeline.negate {
                            self.status = 0;
                        }
                        continue;
                    }
                }
            } else {
                None
            };
            let result = if let Some((header, body)) = pipeline.iteration {
                self.depth += 1;
                let result = self.iterate(header, body);
                self.depth -= 1;
                Ok(result)
            } else if pipeline.branches.is_empty() {
                self.pipeline(pipeline.commands, pipeline.background)
            } else {
                let mut selected = Vec::new();
                for (test, body) in pipeline.branches {
                    if !test.is_empty() {
                        let control = self.execute(Ok(test));
                        if !matches!(control, Outcome::Continue) || self.fatal.is_some() {
                            return control;
                        }
                        if self.status != 0 {
                            continue;
                        }
                    }
                    selected = body;
                    break;
                }
                if selected.is_empty() {
                    self.status = 0;
                }
                Ok(self.execute(Ok(selected)))
            };
            match result {
                Ok(Outcome::Continue) => {
                    if self.fatal.is_some() {
                        return Outcome::Continue;
                    }
                    if let Some(reason) = self.jobs.interruption.take() {
                        return reason;
                    }
                }
                Ok(control) => return control,
                Err(error) => {
                    eprintln!("rush: 启动作业: {error}");
                    self.status = 1;
                }
            }
            if pipeline.negate {
                self.status = u8::from(self.status == 0);
            }
        }
        Outcome::Continue
    }

    fn block_streams(
        &mut self,
        tail: &mut SimpleCommand,
    ) -> Result<crate::executor::Restore, crate::word::glob::Error> {
        use crate::word::glob::Error;
        self.substitute(tail, &mut 0)?;
        let cmd = Command::prepare(std::mem::take(tail), self.status, &self.environment)?;
        let failure = |e: io::Error| Error(1, format!("块重定向: {e}"));
        let mut streams = Streams::stage(&mut None, true).map_err(failure)?;
        for redirect in cmd.redirects {
            let result = streams.redirect(redirect);
            if terminal::interrupted() {
                return Err(Error(130, String::new()));
            }
            result.map_err(|e| Error(1, e))?;
        }
        streams.install().map_err(failure)
    }

    fn iterate(&mut self, header: parser::Loop, body: Vec<parser::Pipeline>) -> Outcome {
        use parser::Loop;
        let mut values = Vec::new().into_iter();
        let mut test = Vec::new();
        let mut until = false;
        let mut variable = None;
        match header {
            Loop::For(name, words) => {
                variable = Some(name);
                values = match self.values(words) {
                    Ok(v) => v.into_iter(),
                    Err(e) => return self.expansion_error(e),
                };
            }
            Loop::While(list, invert) => {
                test = list;
                until = invert;
            }
        }
        let mut last = 0;
        loop {
            if terminal::interrupted() {
                self.status = 130;
                return Outcome::Interrupted;
            }
            if let Some(name) = &variable {
                let Some(value) = values.next() else { break };
                let mut next = self.environment.clone();
                if let Err(e) = next.set(name, value, false) {
                    eprintln!("rush: {e}");
                    self.status = 2;
                    return Outcome::SyntaxError;
                }
                self.commit_environment(next);
            }
            let mut result = self.execute(Ok(test.clone()));
            if matches!(result, Outcome::Continue) && self.fatal.is_none() {
                if variable.is_none() && (self.status == 0) == until {
                    break;
                }
                result = self.execute(Ok(body.clone()));
            }
            match result {
                Outcome::Continue if self.fatal.is_none() => last = self.status,
                Outcome::Jump {
                    levels: 1,
                    again: true,
                } => continue,
                Outcome::Jump {
                    levels: 1,
                    again: false,
                } => break,
                Outcome::Jump { levels, again } => {
                    return Outcome::Jump {
                        levels: levels - 1,
                        again,
                    };
                }
                other => return other,
            }
        }
        self.status = last;
        Outcome::Continue
    }

    fn expansion_error(&mut self, e: crate::word::glob::Error) -> Outcome {
        self.status = e.0;
        if self.capturing {
            self.fatal = Some(e.0)
        }
        match e.0 {
            130 => Outcome::Interrupted,
            n if n == 128 + nix::libc::SIGTSTP as u8 => Outcome::Stopped,
            _ => {
                eprintln!("rush: {}", e.1);
                Outcome::Continue
            }
        }
    }

    fn pipeline(
        &mut self,
        mut commands: Vec<SimpleCommand>,
        background: bool,
    ) -> io::Result<Outcome> {
        let mut found = false;
        for cmd in commands.iter_mut().filter(|c| c.agent_pipe) {
            let Some(raw) = cmd.words.first().and_then(crate::word::Word::pipe_name) else {
                return Ok(self.expansion_error("无效任务".into()));
            };
            let name = OsStr::from_bytes(&raw);
            if env::split_paths(&self.environment.path()).any(|dir| {
                let path = dir.join(name);
                match std::fs::metadata(&path) {
                    Ok(m) => !m.is_dir(),
                    Err(e) => {
                        !matches!(
                            e.raw_os_error(),
                            Some(nix::libc::ENOENT | nix::libc::ENOTDIR | nix::libc::ENAMETOOLONG)
                        ) || path.symlink_metadata().is_ok()
                    }
                }
            }) {
                cmd.agent_pipe = false;
                continue;
            }
            // 在实际 PATH 分发后标记整行，审批拒绝也不写历史。
            self.private_pipe = true;
            if found
                || background
                || !cmd.assignments.is_empty()
                || name.to_str().is_none()
                || (raw == b"@" && cmd.words.len() == 1)
                || cmd
                    .redirects
                    .iter()
                    .any(|r| matches!(r, parser::Redirect::Read(_)))
            {
                return Ok(self.expansion_error("无效 Agent 管道".into()));
            }
            found = true;
        }
        if found && !self.jobs.tty {
            eprintln!("rush: 管道审批需要前台控制终端");
            self.status = 1;
            return Ok(Outcome::Continue);
        }
        let mut stages = Vec::with_capacity(commands.len());
        let mut total = 0;
        for mut command in commands {
            let analysis = command.agent_pipe;
            let prepared = self.substitute(&mut command, &mut total).and_then(|last| {
                let mut result = Command::prepare(command, self.status, &self.environment)?;
                if analysis {
                    let words = result
                        .argv
                        .iter()
                        .map(|w| w.to_str().ok_or("任务需要 UTF-8"))
                        .collect::<Result<Vec<_>, _>>()?;
                    let joined = words.join(" ");
                    let task = joined.strip_prefix('@').ok_or("无效任务")?.trim();
                    if task.is_empty() {
                        return Err("空任务".into());
                    }
                    result.analysis = Some(task.to_owned());
                    result.hidden_program = true;
                }
                result.assignment_status = last;
                Ok(result)
            });
            if terminal::interrupted() {
                self.status = 130;
                return Ok(Outcome::Interrupted);
            }
            match prepared {
                Ok(cmd) => stages.push(Stage::Command(cmd)),
                Err(e) => return Ok(self.expansion_error(e)),
            }
        }
        self.launch(stages.into_iter(), background)
    }

    fn launch<'a>(
        &mut self,
        commands: impl ExactSizeIterator<Item = Stage<'a>>,
        background: bool,
    ) -> io::Result<Outcome> {
        let count = commands.len();
        let mut input = None;
        let mut job = Job::default();
        job.capture = self.capturing;
        job.nested = self.nested;
        let grouped = !self.capturing && (self.jobs.tty || background);
        // 所有子进程等待读到 EOF，父进程建好进程组并交出终端后才关闭写端。
        let (mut gate, release) = io::pipe()?;
        // 收齐子进程的就绪通知再交出终端，避免首次 Ctrl+C 被继承的处理器吞掉。
        let (mut ready, mut preparing) = io::pipe()?;
        let mut report = None;
        for (index, stage) in commands.enumerate() {
            // 内部作业只能由管理入口构造，Shell argv 无法触发。
            let analysis = matches!(&stage, Stage::Command(c) if c.analysis.is_some());
            let agent = matches!(stage, Stage::Agent(..));
            if agent {
                job.agent = crate::agent::selection::JobConfig::current();
            }
            job.internal |= analysis || !matches!(stage, Stage::Command(_));
            let mut wizard = None;
            let mut query = None;
            let mut review = None;
            let mut channel = None;
            let mut delivery = None;
            if analysis {
                // 前段仍在启动屏障后等待，准备失败也必须回收。
                let prepared = (|| -> io::Result<_> {
                    self.refresh_selection()?;
                    let view = self.selection.clone().unwrap_or_else(View::current);
                    if !view.fresh() {
                        return Err(io::Error::other(RETRY));
                    }
                    Ok((self.vault.prepare_for(&view)?, view.pipe()?))
                })();
                match prepared {
                    Ok((key, pipe)) => {
                        delivery = key;
                        channel = Some(pipe)
                    }
                    Err(e) => {
                        job.terminate();
                        return Err(e);
                    }
                }
            } else if matches!(stage, Stage::Agent(..) | Stage::Models(..)) {
                self.refresh_selection()?;
                let view = if let Stage::Models(v, list) = &stage {
                    query = Some(*list);
                    Some((*v).clone())
                } else {
                    self.preview.take()
                }
                .or_else(|| self.selection.clone())
                .unwrap_or_else(View::current);
                if !view.fresh()
                    || self
                        .observed
                        .as_ref()
                        .is_some_and(|old| !old.same_snapshot(&view))
                {
                    return Err(io::Error::other(RETRY));
                }
                if matches!(
                    stage,
                    Stage::Agent(..) | Stage::Models(_, Query::Doctor { full: true })
                ) {
                    report = Some(recent::Report::new(view.clone(), query.is_some())?);
                }
                delivery = self.vault.prepare_for(&view)?;
                channel = Some(view.pipe()?);
            }
            let context = if let Stage::Agent(_, full) = &stage
                && let Some((parent, channel)) =
                    crate::relocation::Channel::pair(self.generation, *full)?
            {
                job.directory = Some(parent);
                Some(crate::relocation::Interactive {
                    snapshot: self.context.clone(),
                    grants: self.jobs.grants.clone(),
                    channel,
                })
            } else {
                None
            };
            let cmd = match stage {
                Stage::Command(cmd) | Stage::Agent(cmd, _) => cmd,
                Stage::Wizard(run) => {
                    wizard = Some(run);
                    Command::default()
                }
                Stage::Models(..) => Command::default(),
                Stage::Switch(plan, pipe) => {
                    review = Some((plan, pipe));
                    Command::default()
                }
            };
            let mut streams = match Streams::stage(&mut input, index + 1 == count) {
                Ok(streams) => streams,
                Err(e) => {
                    job.terminate();
                    return Err(e);
                }
            };
            if wizard.is_some() {
                job.name = "@@onboard".into();
            } else if review.is_some() {
                job.name = "模型授权复核".into();
            } else if query.is_some() {
                job.name = "@@models".into();
            } else if (cmd.builtin() || cmd.function.is_some()) && count == 1 && !background {
                let (code, exit) = self.run_stage(streams, cmd, true);
                self.status = code;
                return Ok(if exit {
                    Outcome::Exit
                } else {
                    Outcome::Continue
                });
            }
            if background && !self.jobs.tty && index == 0 {
                streams.detach_input()?;
            }
            if agent {
                job.name = "@agent".into();
            } else if let Some(block) = &cmd.block {
                if !job.name.is_empty() {
                    job.name.push_str(" | ");
                }
                job.name.push_str(match &block.iteration {
                    None => "if … fi",
                    Some((parser::Loop::For(..), _)) => "for … done",
                    Some((parser::Loop::While(_, until), _)) => {
                        if *until {
                            "until … done"
                        } else {
                            "while … done"
                        }
                    }
                });
            } else if let Some(name) = cmd.argv.first() {
                if !job.name.is_empty() {
                    job.name.push_str(" | ");
                }
                if cmd.hidden_program {
                    job.name.push_str("<命令>");
                } else {
                    job.name
                        .push_str(&name.as_bytes().escape_ascii().to_string());
                }
            }
            // SAFETY: Rush 在此路径严格单线程，无启动线程或持有的锁。
            // 子进程独立打开重定向（包括 FIFO），随后 exec 或 _exit，不运行父会话析构。
            match unsafe { fork() } {
                Ok(ForkResult::Child) => {
                    drop(job.directory.take());
                    drop(release);
                    drop(ready);
                    drop(input);
                    let result = (|| -> io::Result<u8> {
                        terminal::signals(true)?;
                        if grouped
                            && let Err(e) =
                                setpgid(Pid::from_raw(0), job.group.unwrap_or(Pid::from_raw(0)))
                        {
                            preparing.write_all(&[1])?;
                            return Err(e.into());
                        }
                        drop(preparing);
                        if gate.read(&mut [0])? != 0 {
                            return Err(io::Error::other("作业启动同步失败"));
                        }
                        drop(gate);
                        if let Some(run) = wizard {
                            return run();
                        }
                        if let Some((plan, pipe)) = review {
                            plan.review(pipe).map_err(io::Error::other)?;
                            return Ok(0);
                        }
                        if let Some(pipe) = channel {
                            let view = View::receive(pipe)?;
                            // Vault 交付已逐一核对实例槽位与端点。仅切换视图不改变该绑定。
                            if delivery.is_none() && view.alternate_provider() {
                                crate::agent::credentials::invalidate();
                            }
                            if let Some(query) = query {
                                return crate::agent::models(delivery, &view, query);
                            }
                            if let Some(task) = cmd.analysis {
                                for redirect in cmd.redirects {
                                    streams.redirect(redirect).map_err(io::Error::other)?;
                                }
                                streams.connect()?;
                                return crate::agent::pipe::run(&task, delivery, &view);
                            }
                            let args = cmd.argv.get(1..).ok_or(io::ErrorKind::InvalidInput)?;
                            return crate::run(args, |task, mode| {
                                crate::agent::foreground(task, mode, delivery, Some(view), context)
                            });
                        }
                        Ok(self.run_stage(streams, cmd, false).0)
                    })();
                    let code = result.unwrap_or_else(|e| {
                        eprintln!("rush: 子进程: {e}");
                        1
                    });
                    if let Some(r) = &report {
                        r.send()
                    } // SAFETY: 仅在 fork 子进程退出，跳过继承的作业表和缓冲区清理。
                    unsafe { nix::libc::_exit(code.into()) }
                }
                Ok(ForkResult::Parent { child }) => {
                    if analysis {
                        job.mark_analysis(child);
                    }
                    job.add(child);
                    if grouped {
                        let group = *job.group.get_or_insert(child);
                        if let Err(e) = setpgid(child, group) {
                            job.terminate();
                            return Err(e.into());
                        }
                    }
                }
                Err(e) => {
                    job.terminate();
                    return Err(e.into());
                }
            }
        }
        drop(gate);
        drop(preparing);
        if let Err(e) = ready.read(&mut [0]).and_then(|n| {
            if n == 0 {
                Ok(())
            } else {
                Err(io::Error::other("子进程建组失败"))
            }
        }) {
            job.terminate();
            return Err(e);
        }
        drop(ready);
        self.status = self.jobs.launch(job, background, release);
        self.apply_directory(&mut io::stderr());
        if let Some(r) = report {
            r.receive(self)
        }
        Ok(Outcome::Continue)
    }

    fn run_stage(&mut self, mut streams: Streams, mut cmd: Command, parent: bool) -> (u8, bool) {
        for redirect in std::mem::take(&mut cmd.redirects) {
            if let Err(error) = streams.redirect(redirect) {
                if parent && terminal::interrupted() {
                    self.jobs.interruption = Some(Outcome::Interrupted);
                    eprintln!();
                    return (130, false);
                }
                let _ = writeln!(streams.error, "rush: {error}");
                return (1, false);
            }
        }
        if let Some(function) = cmd.function.take() {
            return self
                .call_function(function, cmd, streams, parent)
                .unwrap_or_else(|e| {
                    eprintln!("rush: 函数: {e}");
                    (1, false)
                });
        }
        if let Some(block) = cmd.block {
            if let Err(e) = streams.connect() {
                eprintln!("rush: 管道: {e}");
                return (1, false);
            }
            if let Err(e) = terminal::subreaper() {
                let _ = writeln!(io::stderr(), "rush: subreaper: {e}");
                return (1, false);
            }
            self.nested = true;
            self.depth = 0;
            // 跳过继承的 Jobs 析构，避免挂断父会话作业。
            std::mem::forget(std::mem::take(&mut self.jobs));
            self.execute(Ok(vec![*block]));
            return (self.fatal.unwrap_or(self.status), false);
        }
        let Some((program, args)) = cmd.argv.split_first() else {
            if let Some(next) = cmd.overlay {
                self.commit_environment(next);
            }
            return (cmd.assignment_status, false);
        };
        let effective = cmd.overlay.as_ref().unwrap_or(&self.environment);
        match program.as_bytes() {
            name @ (b"alias" | b"unalias") => (
                self.aliases
                    .run(name == b"unalias", args, &mut streams)
                    .unwrap_or_else(|err| {
                        if writeln!(streams.error, "rush: alias: {err}").is_err() {
                            return 1;
                        }
                        1
                    }),
                false,
            ),
            name @ (b"export" | b"unset") => (
                self.change_variables(name == b"export", args, cmd.overlay.as_ref(), &mut streams),
                false,
            ),
            name @ (b"break" | b"continue") => {
                let levels = match args {
                    [] => Some(1),
                    [n] if n.as_bytes().iter().all(u8::is_ascii_digit) => {
                        n.to_str().and_then(|s| s.parse::<usize>().ok())
                    }
                    _ => None,
                };
                if let Some(levels) = levels.filter(|n| parent && (1..=self.depth).contains(n)) {
                    self.jobs.interruption = Some(Outcome::Jump {
                        levels,
                        again: name == b"continue",
                    });
                    (0, false)
                } else {
                    if writeln!(streams.error, "rush: 无效循环跳转").is_err() {
                        return (2, false);
                    }
                    (2, false)
                }
            }
            b"true" | b":" => (0, false),
            b"false" => (1, false),
            b"cd" if args.len() <= 1 => {
                let target = directory::target(args, effective);
                let result = target.and_then(|(path, print)| {
                    self.cd(
                        path,
                        print,
                        cmd.hidden_args || args.is_empty(),
                        &mut streams,
                    )
                });
                if let Err(message) = result {
                    let _ = writeln!(streams.error, "rush: cd: {message}");
                    return (1, false);
                }
                (0, false)
            }
            b"cd" | b"pwd" | b"exit" => run_builtin(
                program,
                args,
                self.status,
                &mut streams.output,
                &mut streams.error,
            ),
            b"jobs" if !parent && args.is_empty() => (
                self.jobs.list(&mut streams.output, &mut streams.error),
                false,
            ),
            b"jobs"
                if args.first().is_some_and(|a| a == "--cancel")
                    && (!parent || self.nested || self.capturing) =>
            {
                let _ = writeln!(streams.error, "rush: jobs --cancel 只能在父会话中使用");
                (1, false)
            }
            b"fg" | b"bg" if !parent || self.nested || self.capturing => {
                let _ = writeln!(streams.error, "rush: fg/bg 只能在父会话中使用");
                (1, false)
            }
            name @ (b"jobs" | b"fg" | b"bg") => {
                let code = self.jobs.builtin(
                    name,
                    args,
                    self.function_depth > 0,
                    &mut streams.output,
                    &mut streams.error,
                );
                self.apply_directory(&mut streams.error);
                (code, false)
            }
            _ => (
                streams.exec(program, args, effective, cmd.hidden_program),
                false,
            ),
        }
    }
}
fn run_builtin(
    program: &OsStr,
    args: &[OsString],
    previous: u8,
    mut output: impl Write,
    mut error: impl Write,
) -> (u8, bool) {
    let result = match (program.as_bytes(), args) {
        (b"exit", []) => return (previous, true),
        (b"exit", [arg]) if let Some(code) = arg.to_str().and_then(|s| s.parse::<u8>().ok()) => {
            return (code, true);
        }
        (b"exit", _) => {
            let _ = writeln!(error, "rush: 用法: exit [0-255]");
            return (2, false);
        }
        (b"pwd", []) => env::current_dir()
            .and_then(|path| {
                output.write_all(path.as_os_str().as_bytes())?;
                output.write_all(b"\n")
            })
            .map_err(|e| format!("pwd: {e}")),
        _ => {
            let _ = writeln!(error, "rush: {program:?}: 内置命令或参数错误");
            return (2, false);
        }
    };
    match result {
        Ok(()) => (0, false),
        Err(message) => {
            let _ = writeln!(error, "rush: {message}");
            (1, false)
        }
    }
}

#[test]
fn block_exit_restores_streams() -> io::Result<()> {
    const CHILD: &str = "RUSH_TEST_BLOCK_EXIT";
    if env::var_os(CHILD).is_none() {
        let status = std::process::Command::new("/usr/bin/timeout")
            .arg("5")
            .arg(env::current_exe()?)
            .args([
                "--exact",
                "shell::block_exit_restores_streams",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .status()?;
        assert!(status.success());
        return Ok(());
    }
    let streams = || [0, 1, 2].map(|fd| std::fs::read_link(format!("/proc/self/fd/{fd}")).unwrap());
    let before = streams();
    let mut session = Session::default();
    assert!(matches!(
        session.execute(parser::parse(
            b"if true; then exit 9; fi </dev/null >/dev/null 2>&1"
        )),
        Outcome::Exit
    ));
    assert_eq!(session.status, 9);
    assert_eq!(before, streams());
    Ok(())
}

#[test]
fn export_invalidates_pending_and_completed_context() {
    let mut session = Session::default();
    session.jobs.grants.push("fixture".into());
    session.context.begin(b"false");
    session.context.finish(1);
    assert_eq!(
        session.context.history(5, |_| false).unwrap()["recent_commands"][0]["status"],
        1
    );
    session.context.begin(b"true");
    let mut next = session.environment.clone();
    next.set(OsStr::new("RUSH_TEST_EXPORT_R2"), "updated".into(), true)
        .unwrap();
    session.commit_environment(next);
    assert!(session.jobs.grants.is_empty());
    session.context.finish(0);
    assert_eq!(
        session.context.history(5, |_| false).unwrap()["recent_commands"],
        serde_json::json!([])
    );
}
