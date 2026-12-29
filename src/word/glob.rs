//! 逐字节保留语法资格，匹配结果直接进入 argv。
use super::*;
use std::{fs, io};

const MATCHES: usize = 4096;
const BYTES: usize = 262144;
const DEPTH: usize = 64;

pub(crate) struct Error(pub u8, pub String);
impl From<&'static str> for Error {
    fn from(s: &'static str) -> Self {
        Self(2, s.into())
    }
}
fn failure(s: &str) -> Error {
    Error(1, s.into())
}
fn checkpoint() -> Result<(), Error> {
    if crate::terminal::interrupted() {
        Err(Error(130, String::new()))
    } else {
        Ok(())
    }
}

// S6 可在这里区分经校验的别名文本。当前只有 Bare 能提供模式语法。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Origin {
    Bare,
    Literal,
    Home,
    Variable { quoted: bool },
}
use Origin::Bare;
type Byte = (u8, Origin);
#[derive(Default)]
pub(super) struct Field(Vec<Byte>);
impl Field {
    pub(super) fn validate(&self) -> Result<(), Error> {
        let mut braces = Vec::new();
        for (i, &byte) in self.0.iter().enumerate() {
            match byte {
                (b'{', Bare) => {
                    if let Some((_, _, nested)) = braces.last_mut() {
                        *nested = true
                    }
                    braces.push((i, false, false))
                }
                (b',', Bare) => {
                    if let Some((_, choice, _)) = braces.last_mut() {
                        *choice = true
                    }
                }
                (b'}', Bare) => {
                    if let Some((start, choice, nested)) = braces.pop()
                        && (choice || !nested && sequence(&self.0[start + 1..i]))
                    {
                        return Err("暂不支持花括号展开".into());
                    }
                }
                _ => {}
            }
        }
        if self
            .0
            .split(|b| b.0 == b'/')
            .any(|part| part == [(b'*', Bare); 2])
        {
            return Err("暂不支持递归 **".into());
        }
        Ok(())
    }
    pub(super) fn push(&mut self, data: &[u8], origin: Origin) {
        self.0.extend(data.iter().map(|&b| (b, origin)));
    }
    pub(super) fn expand(self, out: &mut Vec<OsString>) -> Result<(), Error> {
        if !self
            .0
            .iter()
            .any(|&(b, source)| source == Bare && b"*?[{".contains(&b))
        {
            out.push(OsString::from_vec(
                self.0.into_iter().map(|b| b.0).collect(),
            ));
            return Ok(());
        }
        self.validate()?;
        let mut segments = Vec::new();
        let mut depth = 0;
        for part in self.0.split_inclusive(|b| b.0 == b'/') {
            let slash = part.last().is_some_and(|b| b.0 == b'/');
            let name = &part[..part.len() - usize::from(slash)];
            depth += usize::from(!name.is_empty());
            segments.push(Segment {
                raw: name,
                tokens: compile(name),
                slash,
            });
        }
        if segments.iter().all(|s| s.tokens.is_empty()) {
            out.push(OsString::from_vec(
                self.0.into_iter().map(|b| b.0).collect(),
            ));
            return Ok(());
        }
        if depth > DEPTH {
            return Err(failure("路径段数超限"));
        }
        let mut results = Results::default();
        results.walk(&segments, OsString::new())?;
        if results.paths.is_empty() {
            return Err(failure("路径模式无匹配"));
        }
        results.paths.sort_unstable();
        out.extend(results.paths);
        Ok(())
    }
}

fn sequence(bytes: &[Byte]) -> bool {
    if bytes.iter().any(|b| b.1 != Bare) {
        return false;
    }
    let text: String = bytes.iter().map(|b| char::from(b.0)).collect();
    let parts: Vec<_> = text.split("..").collect();
    let number = |s: &str| {
        let n = s.strip_prefix('-').unwrap_or(s);
        !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())
    };
    matches!(parts.len(), 2 | 3)
        && parts.get(2).is_none_or(|s| number(s))
        && (parts[..2].iter().all(|s| number(s))
            || parts[..2]
                .iter()
                .all(|s| s.len() == 1 && s.as_bytes()[0].is_ascii_alphabetic()))
}

enum Token {
    Star,
    Any,
    Literal(u8),
    Class(Box<[bool; 256]>),
}
struct Segment<'a> {
    raw: &'a [Byte],
    tokens: Vec<Token>,
    slash: bool,
}

fn compile(mut input: &[Byte]) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut active = false;
    let mut closed = true;
    while let Some((&b, rest)) = input.split_first() {
        input = rest;
        let token = match b {
            (b'*', Bare) => Token::Star,
            (b'?', Bare) => Token::Any,
            (b'[', Bare) if closed => {
                let negative = matches!(rest.first(), Some((b'!' | b'^', Bare)));
                let body = &rest[usize::from(negative)..];
                if let Some(end) = body
                    .iter()
                    .enumerate()
                    .skip(1)
                    .find_map(|(i, b)| (*b == (b']', Bare)).then_some(i))
                {
                    let mut table = Box::new([negative; 256]);
                    let mut items = &body[..end];
                    while let Some((&first, tail)) = items.split_first() {
                        if let [(b'-', Bare), last, more @ ..] = tail
                            && first.1 == Bare
                            && last.1 == Bare
                        {
                            for n in first.0..=last.0 {
                                table[n as usize] = !negative
                            }
                            items = more;
                        } else {
                            table[first.0 as usize] = !negative;
                            items = tail
                        }
                    }
                    input = &body[end + 1..];
                    Token::Class(table)
                } else {
                    closed = false;
                    Token::Literal(b'[')
                }
            }
            _ => Token::Literal(b.0),
        };
        active |= !matches!(token, Token::Literal(_));
        tokens.push(token);
    }
    if active { tokens } else { Vec::new() }
}

// 只重试最近一颗星，每次重试至少多消费一个字节，最坏 O(模式长 × 文件名长)。
fn matches_name(pattern: &[Token], name: &[u8]) -> bool {
    if name.starts_with(b".") && !matches!(pattern.first(), Some(Token::Literal(b'.'))) {
        return false;
    }
    let (mut i, mut j) = (0, 0);
    let mut retry = None;
    while let Some(&b) = name.get(j) {
        match pattern.get(i) {
            Some(Token::Star) => {
                i += 1;
                retry = Some((i, j));
                continue;
            }
            Some(Token::Any) => {}
            Some(Token::Literal(c)) if *c == b => {}
            Some(Token::Class(t)) if t[b as usize] => {}
            _ => {
                let Some((p, k)) = retry else { return false };
                i = p;
                j = k + 1;
                retry = Some((i, j));
                continue;
            }
        }
        i += 1;
        j += 1;
    }
    pattern[i..].iter().all(|t| matches!(t, Token::Star))
}

#[derive(Default)]
struct Results {
    paths: Vec<OsString>,
    bytes: usize,
}
fn missing(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}
fn access(e: io::Error) -> Error {
    Error(1, format!("路径展开访问失败: {e}"))
}
impl Results {
    fn walk(&mut self, mut segments: &[Segment<'_>], mut path: OsString) -> Result<(), Error> {
        checkpoint()?;
        // 连续斜杠及字面段迭代处理，递归深度只由模式段决定。
        while let Some((segment, rest)) = segments.split_first() {
            if segment.tokens.is_empty() {
                path.push(OsString::from_vec(
                    segment.raw.iter().map(|b| b.0).collect(),
                ));
                if segment.slash {
                    path.push("/")
                }
                segments = rest;
                continue;
            }
            let dir = if path.is_empty() {
                OsStr::new(".")
            } else {
                path.as_os_str()
            };
            let entries = match fs::read_dir(dir) {
                Ok(entries) => entries,
                Err(e) if missing(&e) => return Ok(()),
                Err(e) => return Err(access(e)),
            };

            for entry in entries {
                checkpoint()?;
                let name = entry.map_err(access)?.file_name();
                if matches_name(&segment.tokens, name.as_bytes()) {
                    let mut child = path.clone();
                    child.push(name);
                    if segment.slash {
                        child.push("/")
                    }
                    self.walk(rest, child)?;
                }
            }
            return Ok(());
        }
        match fs::symlink_metadata(&*path) {
            Err(e) if missing(&e) => return Ok(()),
            Err(e) => return Err(access(e)),
            Ok(_) => {}
        }
        self.bytes += path.len();
        if self.paths.len() >= MATCHES || self.bytes > BYTES {
            return Err(failure("路径展开匹配数或字节数超限"));
        }
        self.paths.push(path);
        Ok(())
    }
}
