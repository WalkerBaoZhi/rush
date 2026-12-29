use crate::{
    executor::Streams,
    parser::Pipeline,
    word::{Word, next_word},
};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    io::{self, Write},
    os::unix::ffi::OsStrExt,
};

struct Definition {
    source: Vec<u8>,
    words: Vec<Word>,
}
#[derive(Default)]
pub struct Aliases(BTreeMap<Vec<u8>, Definition>);

fn definition(source: &[u8]) -> Option<Definition> {
    if source.iter().any(|b| b"\r\n\0".contains(b)) {
        return None;
    }
    let mut input = source.iter().copied().peekable();
    let mut words = Vec::new();
    loop {
        while input.next_if(|b| b" \t".contains(b)).is_some() {}
        match input.peek() {
            None => break,
            Some(b'#') => return None,
            _ => {}
        }
        let word = next_word(&mut input).ok()??;
        if word.has_substitution() {
            return None;
        }
        if words.is_empty() {
            word.validate_program().ok()?;
            if word.assignment().is_some() || word.assigns_special() {
                return None;
            }
        }
        word.validate_pattern().ok()?;
        words.push(word);
    }
    (!words.is_empty()).then(|| Definition {
        source: source.to_vec(),
        words,
    })
}

fn valid(name: &[u8]) -> bool {
    !name.is_empty()
        && !name.starts_with(b"@")
        && !name.starts_with(b"-")
        && !name
            .iter()
            .any(|b| b"/= ".contains(b) || b.is_ascii_control())
        && !crate::word::reserved(name)
}

fn show(streams: &mut Streams, name: &[u8], value: &Definition) -> io::Result<()> {
    writeln!(
        streams.output,
        "alias {}='{}'",
        name.escape_ascii(),
        value.source.escape_ascii()
    )
}

impl Aliases {
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.0.keys().filter_map(|n| std::str::from_utf8(n).ok())
    }
    pub fn run(
        &mut self,
        remove: bool,
        args: &[OsString],
        streams: &mut Streams,
    ) -> io::Result<u8> {
        if remove && matches!(args,[flag] if flag=="-a") {
            self.0.clear();
            return Ok(0);
        }
        if !remove && args.is_empty() {
            for (name, value) in &self.0 {
                show(streams, name, value)?
            }
            return Ok(0);
        }
        // 先验证整组，再按参数顺序执行，缺项不撤销其他有效操作。
        let actions = args
            .iter()
            .map(|arg| {
                let bytes = arg.as_bytes();
                if !remove && let Some(i) = bytes.iter().position(|&b| b == b'=') {
                    let name = &bytes[..i];
                    if !valid(name) {
                        return None;
                    }
                    return Some((name, Some(definition(&bytes[i + 1..])?)));
                }
                valid(bytes).then_some((bytes, None))
            })
            .collect::<Option<Vec<_>>>();
        let Some(actions) = actions.filter(|v| !v.is_empty()) else {
            writeln!(
                streams.error,
                "rush: {}: 参数或别名定义无效",
                if remove { "unalias" } else { "alias" }
            )?;
            return Ok(2);
        };
        let mut status = 0;
        for (name, value) in actions {
            if let Some(value) = value {
                self.0.insert(name.to_vec(), value);
                continue;
            }
            if remove {
                if self.0.remove(name).is_some() {
                    continue;
                }
            } else if let Some(value) = self.0.get(name) {
                show(streams, name, value)?;
                continue;
            }
            writeln!(
                streams.error,
                "rush: {}: 未定义 {}",
                if remove { "unalias" } else { "alias" },
                name.escape_ascii()
            )?;
            status = 1;
        }
        Ok(status)
    }

    // 整单元借用同一张只读表。先检查预算再复制词，任何错误都在执行前返回。
    pub fn expand(&self, list: &mut [Pipeline]) -> Result<(), &'static str> {
        let (mut tokens, mut bytes) = (0, 0);
        let mut stack = vec![list];
        while let Some(group) = stack.pop() {
            for pipeline in group {
                if let Some((header, body)) = &mut pipeline.iteration {
                    use crate::parser::Loop;
                    stack.push(body);
                    match header {
                        Loop::While(test, _) => stack.push(test),
                        Loop::For(_, words) => {
                            for word in words {
                                word.collect_lists(&mut stack);
                            }
                        }
                    }
                }
                for (test, body) in &mut pipeline.branches {
                    stack.push(test);
                    stack.push(body);
                }
                for cmd in &mut pipeline.commands {
                    use crate::parser::Redirect::*;
                    if let Some(block) = cmd.block.as_deref_mut() {
                        stack.push(std::slice::from_mut(block));
                    }
                    self.expand_command(&mut cmd.words, &mut tokens, &mut bytes)?;
                    for word in cmd.words.iter_mut().chain(&mut cmd.assignments) {
                        word.collect_lists(&mut stack);
                    }
                    for redirect in &mut cmd.redirects {
                        if let Read(path) | Write { path, .. } = redirect {
                            path.collect_lists(&mut stack);
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn expand_command(
        &self,
        words: &mut Vec<Word>,
        tokens: &mut usize,
        bytes: &mut usize,
    ) -> Result<(), &'static str> {
        let mut chain = Vec::new();
        while let Some(name) = words.first().and_then(Word::bare) {
            let Some((key, value)) = self.0.get_key_value(name) else {
                break;
            };
            if chain.contains(&key) {
                break;
            }
            chain.push(key);
            *tokens += value.words.len();
            *bytes += value.source.len();
            if chain.len() > 32 || *tokens > 4096 || *bytes > 65536 {
                return Err("别名展开超限");
            }
            words.splice(..1, value.words.iter().cloned());
        }
        Ok(())
    }
}
