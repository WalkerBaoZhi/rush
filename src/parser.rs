//! v0.2 的语法树只包含一条简单命令。直接 argv 路径不经过这里。
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;

pub struct SimpleCommand {
    pub program: Word,
    pub args: Vec<Word>,
}

#[derive(Default)]
pub struct Word {
    parts: Vec<Part>,
}

enum Part {
    Bare(Vec<u8>),
    Single(Vec<u8>),
    Double(Vec<u8>),
    Escaped(u8),
}

impl Word {
    pub fn into_os_string(self) -> OsString {
        let mut bytes = Vec::new();
        for part in self.parts {
            match part {
                Part::Bare(text) | Part::Single(text) | Part::Double(text) => bytes.extend(text),
                Part::Escaped(byte) => bytes.push(byte),
            }
        }
        OsString::from_vec(bytes)
    }
}

pub fn parse(line: &[u8]) -> Result<Option<SimpleCommand>, &'static str> {
    if line.iter().any(|b| matches!(b, 0 | b'\r' | b'\n')) {
        return Err("命令不能包含 NUL 或换行");
    }
    let mut input = line.iter().copied();
    let Some(program) = next_word(&mut input)? else {
        return Ok(None);
    };
    if let Some(Part::Bare(first)) = program.parts.first() {
        if first.contains(&b'=') {
            return Err("暂不支持变量赋值");
        }
        if program.parts.len() == 1
            && matches!(
                first.as_slice(),
                b"!" | b"if"
                    | b"then"
                    | b"elif"
                    | b"else"
                    | b"fi"
                    | b"for"
                    | b"while"
                    | b"until"
                    | b"case"
                    | b"esac"
                    | b"do"
                    | b"done"
                    | b"in"
            )
        {
            return Err("暂不支持复合命令");
        }
    }
    let mut args = Vec::new();
    while let Some(word) = next_word(&mut input)? {
        args.push(word);
    }
    Ok(Some(SimpleCommand { program, args }))
}

fn next_word(input: &mut impl Iterator<Item = u8>) -> Result<Option<Word>, &'static str> {
    let mut word = Word::default();
    while let Some(byte) = input.next() {
        match byte {
            b' ' | b'\t' if word.parts.is_empty() => continue,
            b' ' | b'\t' => break,
            b'#' | b'~' if word.parts.is_empty() => return Err("暂不支持注释或波浪号展开"),
            b'\'' => {
                let mut text = Vec::new();
                loop {
                    match input.next() {
                        Some(b'\'') => break,
                        Some(b) => text.push(b),
                        None => return Err("单引号未闭合"),
                    }
                }
                // 空引号也构成一个词，不能按字节长度判断是否已开始。
                word.parts.push(Part::Single(text));
            }
            b'"' => word.parts.push(Part::Double(double_quoted(input)?)),
            b'\\' => word
                .parts
                .push(Part::Escaped(input.next().ok_or("行尾反斜杠缺少转义字符")?)),
            b if b"|&;<>$`()*?[]{}".contains(&b) => return Err("暂不支持该操作符或展开语法"),
            b => match word.parts.last_mut() {
                Some(Part::Bare(bytes)) => bytes.push(b),
                _ => word.parts.push(Part::Bare(vec![b])),
            },
        }
    }
    Ok((!word.parts.is_empty()).then_some(word))
}

fn double_quoted(input: &mut impl Iterator<Item = u8>) -> Result<Vec<u8>, &'static str> {
    let mut text = Vec::new();
    while let Some(byte) = input.next() {
        match byte {
            b'"' => return Ok(text),
            b'$' | b'`' => return Err("双引号内暂不支持展开，请转义或使用单引号"),
            // 双引号中的反斜杠只对特定字符生效，其他情况原样保留。
            b'\\' => {
                let escaped = input.next().ok_or("双引号内行尾反斜杠缺少转义字符")?;
                if !matches!(escaped, b'"' | b'\\' | b'$' | b'`') {
                    text.push(b'\\');
                }
                text.push(escaped);
            }
            b => text.push(b),
        }
    }
    Err("双引号未闭合")
}
