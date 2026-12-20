//! 先解析整行，执行到相应管道时再展开变量和打开文件。
use crate::word::{Input, Word, next_word};

pub enum Condition {
    Always,
    Success,
    Failure,
}

pub struct Pipeline {
    pub background: bool,
    pub condition: Condition,
    pub commands: Vec<SimpleCommand>,
}

#[derive(Default)]
pub struct SimpleCommand {
    pub words: Vec<Word>,
    pub redirects: Vec<Redirect>,
}

pub enum Redirect {
    Read(Word),
    Write {
        stderr: bool,
        append: bool,
        path: Word,
    },
    Duplicate {
        stderr: bool,
        source_stderr: bool,
    },
}

const TRAILING: &str = "操作符后缺少命令";

#[derive(PartialEq, Eq)]
pub enum Continuation {
    Complete,
    Join,
    More,
}

// 先去掉未引用的反斜杠和物理换行，变量名等词法单元可能跨行。
fn joins_next_line(line: &[u8]) -> bool {
    if !line.ends_with(b"\\") {
        return false;
    }
    let mut quote = None;
    let mut bytes = line.iter().copied();
    while let Some(byte) = bytes.next() {
        match byte {
            b'\\' if quote != Some(b'\'') => {
                if bytes.next().is_none() {
                    return true;
                }
            }
            b'\'' | b'"' if quote == Some(byte) => quote = None,
            b'\'' | b'"' if quote.is_none() => quote = Some(byte),
            _ => {}
        }
    }
    false
}

pub fn continue_line(line: &mut Vec<u8>) -> Continuation {
    use crate::word::{DOUBLE, SINGLE};
    if joins_next_line(line) {
        line.pop();
        return Continuation::Join;
    }
    match parse(line, true) {
        Err(SINGLE | DOUBLE) => line.push(b'\n'),
        Err(TRAILING) => line.push(b' '),
        _ => return Continuation::Complete,
    }
    Continuation::More
}

pub fn parse(line: &[u8], interactive: bool) -> Result<Vec<Pipeline>, &'static str> {
    if line
        .iter()
        .any(|b| matches!(b, 0 | b'\r') || (!interactive && *b == b'\n'))
    {
        return Err("命令不能包含 NUL 或换行");
    }
    let mut input = line.iter().copied().peekable();
    let mut list = Vec::new();
    let mut pipeline = Pipeline {
        background: false,
        condition: Condition::Always,
        commands: Vec::new(),
    };
    loop {
        skip_spaces(&mut input);
        if input.peek().is_none() && list.is_empty() && pipeline.commands.is_empty() {
            return Ok(list);
        }
        if input.peek().is_none() && interactive {
            return Err(TRAILING);
        }
        pipeline.commands.push(command(&mut input)?);
        let condition = match input.next() {
            None => {
                list.push(pipeline);
                return Ok(list);
            }
            Some(b'|') if input.next_if_eq(&b'|').is_some() => Condition::Failure,
            Some(b'|') => continue,
            Some(b'&') if input.next_if_eq(&b'&').is_some() => Condition::Success,
            Some(b'&') => {
                skip_spaces(&mut input);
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
        pipeline = Pipeline {
            background: false,
            condition,
            commands: Vec::new(),
        };
    }
}

fn skip_spaces(input: &mut Input<'_>) {
    while input.next_if(|b| matches!(b, b' ' | b'\t')).is_some() {}
}

fn command(input: &mut Input<'_>) -> Result<SimpleCommand, &'static str> {
    let mut cmd = SimpleCommand::default();
    loop {
        skip_spaces(input);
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
                if cmd.words.is_empty() {
                    word.validate_program()?;
                }
                cmd.words.push(word);
                continue;
            }
        }
        if !matches!(input.peek(), Some(b'<' | b'>')) {
            break;
        }
        cmd.redirects.push(redirect(input, fd)?);
    }
    if cmd.words.is_empty() {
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
    skip_spaces(input);
    let path = next_word(input)?.ok_or("缺少重定向目标或操作符不受支持")?;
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
