//! 先解析完整单元，执行到相应管道时再展开变量和打开文件。
use crate::word::{Input, Word, next_word};

#[derive(Clone)]
pub enum Condition {
    Always,
    Success,
    Failure,
}

#[derive(Clone)]
pub struct Pipeline {
    pub negate: bool,
    pub iteration: Option<(Loop, Vec<Pipeline>)>,
    pub branches: Vec<Branch>,
    pub background: bool,
    pub condition: Condition,
    pub commands: Vec<SimpleCommand>,
}

#[derive(Default, Clone)]
pub struct SimpleCommand {
    pub agent_pipe: bool,
    pub block: Option<Box<Pipeline>>,
    pub assignments: Vec<Word>,
    pub words: Vec<Word>,
    pub redirects: Vec<Redirect>,
}

#[derive(Clone)]
pub enum Redirect<T = Word> {
    Read(T),
    Write { stderr: bool, append: bool, path: T },
    Duplicate { stderr: bool, source_stderr: bool },
}

pub const TRAILING: &str = "操作符后缺少命令";

#[derive(PartialEq, Eq)]
pub enum Continuation {
    Complete,
    Join,
    More(&'static str),
}

// 先去掉未引用的反斜杠和物理换行，变量名等词法单元可能跨行。
fn joins_next_line(line: &[u8]) -> bool {
    if !line.ends_with(b"\\") {
        return false;
    }
    matches!(scan(&mut line.iter().copied().peekable(), 0), Err(JOIN))
}

const JOIN: &str = "需要续行";
pub const OPEN: &str = "命令替换未闭合";

// 每层单独维护引用和词首状态，物理行续接和右括号查找共用规则。
pub fn scan(input: &mut Input<'_>, depth: usize) -> Result<(), &'static str> {
    scan_nested(input, depth, 0, None)
}

// 在寻找命令替换的右括号时，参数 word 有独立的引号和注释规则。
fn scan_nested(
    input: &mut Input<'_>,
    depth: usize,
    braces: usize,
    operand: Option<bool>,
) -> Result<(), &'static str> {
    if braces > 32 {
        return Err("参数展开超过 32 层");
    }
    if depth > 16 {
        return Err("命令替换超过 16 层");
    }
    let mut quote = None;
    let mut start = true;
    while let Some(c) = input.next() {
        if operand.is_none() && quote.is_none() && start && c == b'#' {
            while input.next_if(|b| *b != b'\n').is_some() {}
            continue;
        }
        start = quote.is_none() && b" \t\n;|&<>".contains(&c);
        match c {
            b'}' if operand.is_some() && quote.is_none() => return Ok(()),
            b'\'' if operand == Some(true) => {}
            b'\\' if quote != Some(b'\'') => {
                if input.next().ok_or(JOIN)? == b'$'
                    && quote.is_none()
                    && input.next_if_eq(&b'(').is_some()
                {
                    scan_nested(input, depth + 1, braces, None)?;
                }
            }
            b'\'' | b'"' if quote == Some(c) => quote = None,
            b'\'' | b'"' if quote.is_none() => quote = Some(c),
            b'$' if quote != Some(b'\'') => {
                if input.next_if_eq(&b'(').is_some() {
                    if input.peek() == Some(&b'(') {
                        return Err("不支持算术展开");
                    }
                    scan_nested(input, depth + 1, braces, None)?;
                } else if input.next_if_eq(&b'{').is_some() {
                    scan_nested(
                        input,
                        depth,
                        braces + 1,
                        Some(operand == Some(true) || quote.is_some()),
                    )?;
                } else {
                    input.next_if_eq(&b'$');
                }
            }
            b')' if operand.is_none() && quote.is_none() && depth > 0 => return Ok(()),
            _ => {}
        }
    }
    Err(OPEN)
}

pub type Unit = Result<Vec<Pipeline>, &'static str>;

pub fn read_unit(
    line: &mut Vec<u8>,
    aliases: &crate::alias::Aliases,
    primary: bool,
) -> Result<Unit, Continuation> {
    use crate::word::{DOUBLE, SINGLE};
    if joins_next_line(line) {
        line.pop();
        return Err(Continuation::Join);
    }
    match parse(line) {
        Err(reason @ (crate::word::BRACE | SINGLE | DOUBLE | OPEN | TRAILING | BLOCK)) => {
            line.push(b'\n');
            Err(Continuation::More(reason))
        }
        unit => Ok(unit.and_then(|mut list| {
            if primary {
                for pipeline in &mut list {
                    for cmd in pipeline.commands.iter_mut().skip(1) {
                        cmd.agent_pipe =
                            cmd.words
                                .first()
                                .and_then(Word::pipe_name)
                                .is_some_and(|name| {
                                    !aliases.names().any(|alias| alias.as_bytes() == name)
                                });
                    }
                }
            }
            aliases.expand(&mut list)?;
            Ok(list)
        })),
    }
}

pub fn parse(line: &[u8]) -> Unit {
    if line.iter().any(|b| matches!(b, 0 | b'\r')) {
        return Err("命令不能包含 NUL 或回车");
    }
    sequence(&mut line.iter().copied().peekable(), 0)
}

pub const BLOCK: &str = "复合命令未闭合";

#[derive(Clone)]
pub enum Loop {
    For(std::ffi::OsString, Vec<Word>),
    While(Vec<Pipeline>, bool),
}

fn for_header(input: &mut Input<'_>) -> Result<Loop, &'static str> {
    use std::os::unix::ffi::OsStrExt;
    skip_layout(input);
    let word = next_word(input)?.ok_or(if input.peek().is_none() {
        BLOCK
    } else {
        "缺少循环变量"
    })?;
    let name = word
        .bare()
        .filter(|n| crate::shell::environment::valid_name(n) && !matches!(*n, b"PWD" | b"OLDPWD"))
        .ok_or("无效循环变量")?;
    skip_layout(input);
    if input.peek().is_none() {
        return Err(BLOCK);
    }
    if !keyword(input, b"in") {
        return Err("for 缺少 in");
    }
    let mut words = Vec::new();
    loop {
        skip_space(input);
        if let Some(w) = next_word(input)? {
            w.validate_pattern()?;
            words.push(w)
        } else {
            break;
        }
    }
    if !matches!(input.next().ok_or(BLOCK)?, b';' | b'\n') {
        return Err("for 词表缺少分隔符");
    }
    skip_layout(input);
    Ok(Loop::For(std::ffi::OsStr::from_bytes(name).into(), words))
}

// 只匹配完整的原始字节词，避免预读时重复解析命令替换。
fn keyword(input: &mut Input<'_>, name: &[u8]) -> bool {
    let mut rest = input.clone();
    if rest.by_ref().take(name.len()).eq(name.iter().copied())
        && rest.peek().is_none_or(|c| b" \t\n;|&<>".contains(c))
    {
        *input = rest;
        true
    } else {
        false
    }
}

fn branches(input: &mut Input<'_>, depth: usize) -> Result<Vec<Branch>, &'static str> {
    let mut arms = Vec::new();
    loop {
        let test = sequence(input, depth)?;
        if !keyword(input, b"then") {
            return Err("if 缺少 then");
        }
        arms.push((test, sequence(input, depth)?));
        if !keyword(input, b"elif") {
            break;
        }
    }
    if keyword(input, b"else") {
        arms.push((Vec::new(), sequence(input, depth)?));
    }
    if !keyword(input, b"fi") {
        return Err("需要 fi");
    }
    Ok(arms)
}

type Branch = (Vec<Pipeline>, Vec<Pipeline>);

fn segment(input: &mut Input<'_>, depth: usize) -> Result<SimpleCommand, &'static str> {
    if input.peek().is_none() {
        return Err(TRAILING);
    }
    if let Some(kind) = [b"if".as_slice(), b"for", b"while", b"until"]
        .into_iter()
        .find(|k| keyword(input, k))
    {
        let mut pipeline = Pipeline {
            background: false,
            condition: Condition::Always,
            negate: false,
            iteration: None,
            branches: Vec::new(),
            commands: Vec::new(),
        };
        if depth >= 32 {
            return Err("复合命令超过 32 层");
        }
        let inner = depth + 1;
        if kind == b"if" {
            pipeline.branches = branches(input, inner)?
        } else {
            let header = if kind == b"for" {
                for_header(input)?
            } else {
                Loop::While(sequence(input, inner)?, kind == b"until")
            };
            if input.peek().is_none() {
                return Err(BLOCK);
            }
            if !keyword(input, b"do") {
                return Err("循环缺少 do");
            }
            let body = sequence(input, inner)?;
            if !keyword(input, b"done") {
                return Err("循环缺少 done");
            }
            pipeline.iteration = Some((header, body));
        }
        let tail = command(input, true)?;
        Ok(SimpleCommand {
            block: Some(Box::new(pipeline)),
            ..tail
        })
    } else {
        command(input, false)
    }
}

fn sequence(input: &mut Input<'_>, depth: usize) -> Unit {
    let mut list = Vec::new();
    let mut condition = Condition::Always;
    loop {
        skip_layout(input);
        if input.peek().is_none() {
            if depth > 0 {
                return Err(BLOCK);
            }
            if matches!(condition, Condition::Always) {
                return Ok(list);
            }
            return Err(TRAILING);
        }
        if depth > 0
            && matches!(condition, Condition::Always)
            && [b"then".as_slice(), b"elif", b"else", b"fi", b"do", b"done"]
                .iter()
                .any(|k| keyword(&mut input.clone(), k))
        {
            return if list.is_empty() {
                Err("复合命令列表为空")
            } else {
                Ok(list)
            };
        }
        let negate = keyword(input, b"!");
        skip_layout(input);
        let mut pipeline = Pipeline {
            background: false,
            condition,
            negate,
            iteration: None,
            branches: Vec::new(),
            commands: Vec::new(),
        };
        loop {
            pipeline.commands.push(segment(input, depth)?);
            let mut op = input.clone();
            if op.next() != Some(b'|') || op.peek() == Some(&b'|') {
                break;
            }
            *input = op;
            skip_layout(input);
        }

        condition = match input.next() {
            None if depth > 0 => return Err(BLOCK),
            None => {
                list.push(pipeline);
                return Ok(list);
            }
            Some(b';' | b'\n') => Condition::Always,
            Some(b'|') if input.next_if_eq(&b'|').is_some() => Condition::Failure,
            Some(b'&') if input.next_if_eq(&b'&').is_some() => Condition::Success,
            Some(b'&') if depth == 0 && !pipeline.commands.is_empty() && !negate => {
                skip_layout(input);
                if input.peek().is_some() || !list.is_empty() {
                    return Err("仅支持在单条管道末尾使用 &");
                }
                pipeline.background = true;
                list.push(pipeline);
                return Ok(list);
            }
            _ => return Err("不支持的操作符"),
        };
        list.push(pipeline);
    }
}

fn skip_layout(input: &mut Input<'_>) {
    loop {
        while input.next_if(|b| b" \t\n".contains(b)).is_some() {}
        if input.next_if_eq(&b'#').is_none() {
            break;
        }
        while input.next_if(|b| *b != b'\n').is_some() {}
    }
}

fn skip_space(input: &mut Input<'_>) {
    while input.next_if(|b| b" \t".contains(b)).is_some() {}
    if input.peek() == Some(&b'#') {
        while input.next_if(|b| *b != b'\n').is_some() {}
    }
}
fn command(input: &mut Input<'_>, tail: bool) -> Result<SimpleCommand, &'static str> {
    let mut cmd = SimpleCommand::default();
    loop {
        skip_space(input);
        let mut fd = None;
        if let Some(word) = next_word(input)? {
            // 只有紧贴重定向符的未引用数字才是文件描述符。
            if matches!(input.peek(), Some(b'<' | b'>'))
                && let Some(number) = word.bare().filter(|s| s.iter().all(u8::is_ascii_digit))
            {
                fd = Some(match number {
                    b"0" => 0,
                    b"1" => 1,
                    b"2" => 2,
                    _ => return Err("仅支持标准流重定向"),
                });
            } else {
                if tail {
                    return Err("块尾仅允许重定向");
                }
                if cmd.words.is_empty() {
                    if word.assignment().is_some() {
                        cmd.assignments.push(word);
                        continue;
                    }
                    word.validate_program()?;
                }
                word.validate_pattern()?;
                cmd.words.push(word);
                continue;
            }
        }
        if !matches!(input.peek(), Some(b'<' | b'>')) {
            break;
        }
        cmd.redirects.push(redirect(input, fd)?);
    }
    if !tail && cmd.words.is_empty() && cmd.assignments.is_empty() {
        return Err("缺少命令");
    }
    Ok(cmd)
}

fn redirect(input: &mut Input<'_>, fd: Option<u8>) -> Result<Redirect, &'static str> {
    let read = input.next() == Some(b'<');
    if (read && fd.is_some_and(|n| n != 0)) || (!read && fd == Some(0)) {
        return Err("不支持该重定向方向");
    }
    let stderr = fd == Some(2);
    let append = !read && input.next_if_eq(&b'>').is_some();
    let duplicate = !read && !append && input.next_if_eq(&b'&').is_some();
    skip_layout(input);
    let path = next_word(input)?.ok_or("缺少重定向目标或操作符不受支持")?;
    path.validate_pattern()?;
    if duplicate {
        let source_stderr = match path.bare() {
            Some(b"1") => false,
            Some(b"2") => true,
            _ => return Err("仅支持复制标准输出或标准错误"),
        };
        Ok(Redirect::Duplicate {
            stderr,
            source_stderr,
        })
    } else if read {
        Ok(Redirect::Read(path))
    } else {
        Ok(Redirect::Write {
            stderr,
            append,
            path,
        })
    }
}
