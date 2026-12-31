use super::*;
use crate::functions::Definition;

fn next_depth(depth: usize) -> Option<usize> {
    (depth < 16).then(|| depth + 1)
}

#[test]
fn depth_limit() {
    let mut depth = 0;
    for _ in 0..16 {
        depth = next_depth(depth).unwrap();
    }
    assert_eq!(next_depth(depth), None);
}

impl Session {
    pub(super) fn call_function(
        &mut self,
        f: Definition,
        cmd: Command,
        mut streams: Streams,
        parent: bool,
    ) -> io::Result<(u8, bool)> {
        let args = cmd.argv.get(1..).unwrap_or_default();
        if args.len() != f.params.len() {
            writeln!(
                streams.error,
                "rush: 期望 {} 个参数 ({})，收到 {}",
                f.params.len(),
                f.params.join(", "),
                args.len()
            )?;
            return Ok((2, false));
        }
        let Some(call_depth) = next_depth(self.function_depth) else {
            writeln!(streams.error, "rush: 函数调用深度超过 16")?;
            return Ok((1, false));
        };
        let _restore = if parent {
            Some(streams.install()?)
        } else {
            streams.connect()?;
            terminal::subreaper()?;
            self.nested = true;
            // 同复合块子进程，不能析构继承的父作业表。
            std::mem::forget(std::mem::take(&mut self.jobs));
            None
        };
        let mut local = cmd.overlay.unwrap_or_else(|| self.environment.clone());
        for (key, value) in f.params.iter().zip(args) {
            local.bind(key, value.clone());
        }
        let old = std::mem::replace(&mut self.environment, local);
        let depth = std::mem::take(&mut self.depth);
        self.function_depth = call_depth;
        let unit = parser::parse(f.body.as_bytes()).and_then(|mut list| {
            self.aliases.expand(&mut list)?;
            Ok(list)
        });
        let outcome = self.execute(unit);
        self.function_depth -= 1;
        self.depth = depth;
        let mut next = self.environment.clone();
        for key in cmd
            .prefixes
            .into_iter()
            .chain(f.params.into_iter().map(OsString::from))
        {
            next.restore(key, &old);
        }
        self.environment = old;
        self.commit_environment(next);
        // cd 可能改变动态 PWD。最外层返回后才能发布去掉临时绑定的快照。
        if self.function_depth == 0 && self.environment.main_pid == std::process::id() {
            crate::paths::install(&self.environment);
        }
        let exit = matches!(outcome, Outcome::Exit);
        if !matches!(outcome, Outcome::Continue | Outcome::Exit) {
            self.jobs.interruption = Some(outcome)
        }
        Ok((self.fatal.unwrap_or(self.status), exit))
    }
}
