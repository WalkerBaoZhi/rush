pub(crate) mod glob;
use crate::shell::environment::{Environment, valid_name};
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::{OsStrExt, OsStringExt};

pub type Input<'a> = std::iter::Peekable<std::iter::Copied<std::slice::Iter<'a, u8>>>;

#[derive(Default, Clone)]
pub struct Word {
    parts: Vec<Part>,
}

#[derive(Clone)]
enum Part {
    Bare(Vec<u8>),
    Literal(Vec<u8>),
    Home(Vec<u8>),
    Substitution {
        list: Vec<crate::parser::Pipeline>,
        quoted: bool,
    },
    Data {
        value: OsString,
        quoted: bool,
    },
    Variable {
        name: Vec<u8>,
        quoted: bool,
    },
}

impl Word {
    pub fn collect_lists<'a>(&'a mut self, stack: &mut Vec<&'a mut [crate::parser::Pipeline]>) {
        for part in &mut self.parts {
            if let Part::Substitution { list, .. } = part {
                stack.push(list);
            }
        }
    }

    pub fn has_substitution(&self) -> bool {
        self.parts
            .iter()
            .any(|part| matches!(part, Part::Substitution { .. }))
    }

    pub fn substitute(
        &mut self,
        mut capture: impl FnMut(Vec<crate::parser::Pipeline>) -> Result<OsString, glob::Error>,
    ) -> Result<(), glob::Error> {
        for part in &mut self.parts {
            if let Part::Substitution { list, quoted } = part {
                *part = Part::Data {
                    value: capture(std::mem::take(list))?,
                    quoted: *quoted,
                };
            }
        }
        Ok(())
    }

    pub fn bare(&self) -> Option<&[u8]> {
        match self.parts.as_slice() {
            [Part::Bare(text)] => Some(text),
            _ => None,
        }
    }

    // 只检查源码首个未引用片段。展开、引用或转义产生的等号不构成前缀。
    pub fn assignment(&self) -> Option<&OsStr> {
        let Part::Bare(first) = self.parts.first()? else {
            return None;
        };
        let name = &first[..first.iter().position(|&b| b == b'=')?];
        valid_name(name).then(|| OsStr::from_bytes(name))
    }

    pub fn assigns_special(&self) -> bool {
        matches!(self.parts.as_slice(),
            [Part::Variable { name, quoted: false }, Part::Bare(text), ..]
            if matches!(name.as_slice(), b"?" | b"$") && text.starts_with(b"="))
    }

    fn tilde(&self, offset: usize) -> bool {
        let Some(Part::Bare(first)) = self.parts.first() else {
            return false;
        };
        matches!(first.get(offset..), Some(b"~")) && self.parts.len() == 1
            || first.get(offset..).is_some_and(|s| s.starts_with(b"~/"))
    }

    // 在拆字段之前把 HOME 放入字面片段，后续不再解析其中的字节。
    fn expand_home(&mut self, offset: usize, env: &Environment) {
        if self.tilde(offset)
            && let Some(home) = env.get(OsStr::new("HOME")).filter(|h| !h.is_empty())
            && let Some(Part::Bare(first)) = self.parts.first_mut()
        {
            let suffix = first.split_off(offset + 1);
            first.truncate(offset);
            self.parts.insert(1, Part::Home(home.into_vec()));
            self.parts.insert(2, Part::Bare(suffix));
        }
    }

    pub fn assignment_value(
        mut self,
        status: u8,
        env: &Environment,
    ) -> Result<OsString, glob::Error> {
        if let Some(name) = self.assignment() {
            self.expand_home(name.len() + 1, env);
        }
        self.join(status, env)
    }

    pub fn expanded(&self) -> bool {
        self.tilde(0)
            || self.parts.iter().any(|p| {
                matches!(
                    p,
                    Part::Variable { .. } | Part::Data { .. } | Part::Substitution { .. }
                ) || matches!(p,Part::Bare(b) if b.iter().any(|c|b"*?[".contains(c)))
            })
    }

    pub fn validate_program(&self) -> Result<(), &'static str> {
        if self.bare().is_some_and(reserved) {
            return Err("暂不支持复合命令");
        }
        Ok(())
    }

    pub fn validate_pattern(&self) -> Result<(), glob::Error> {
        let mut field = glob::Field::default();
        for part in &self.parts {
            match part {
                Part::Bare(b) => field.push(b, glob::Origin::Bare),
                Part::Literal(b) | Part::Home(b) => field.push(b, glob::Origin::Literal),
                Part::Variable { .. } | Part::Data { .. } | Part::Substitution { .. } => {
                    field.push(b"x", glob::Origin::Literal)
                }
            }
        }
        field.validate()
    }
    pub fn fields(mut self, status: u8, env: &Environment) -> Result<Vec<OsString>, glob::Error> {
        self.expand_home(0, env);
        let mut fields = Vec::new();
        use glob::Origin;
        let mut current = None::<glob::Field>;
        for part in self.parts {
            match part {
                Part::Bare(text) => current.get_or_insert_default().push(&text, Origin::Bare),
                Part::Literal(text) => current.get_or_insert_default().push(&text, Origin::Literal),
                Part::Home(text) => current.get_or_insert_default().push(&text, Origin::Home),
                Part::Substitution { .. } => return Err("命令替换未展开".into()),
                expanded => {
                    let (value, quoted) = match expanded {
                        Part::Variable { name, quoted } => (variable(&name, status, env), quoted),
                        Part::Data { value, quoted } => (value, quoted),
                        _ => return Err("展开错误".into()),
                    };
                    if quoted {
                        current
                            .get_or_insert_default()
                            .push(value.as_bytes(), Origin::Variable { quoted });
                        continue;
                    }
                    // 只拆分未引用的展开结果，字面空参数也必须保留。
                    for chunk in value.as_bytes().chunk_by(|a, b| space(*a) == space(*b)) {
                        if chunk.first().is_some_and(|b| space(*b)) {
                            if let Some(field) = current.take() {
                                field.expand(&mut fields)?;
                            }
                        } else {
                            current
                                .get_or_insert_default()
                                .push(chunk, Origin::Variable { quoted });
                        }
                    }
                }
            }
        }
        if let Some(field) = current {
            field.expand(&mut fields)?;
        }
        Ok(fields)
    }

    pub fn target(self, status: u8, env: &Environment) -> Result<(OsString, bool), glob::Error> {
        let hidden = self.expanded();
        let mut paths = self.fields(status, env)?.into_iter();
        match (paths.next(), paths.next()) {
            (Some(path), None) => Ok((path, hidden)),
            _ => Err(glob::Error(1, "重定向目标必须恰好一个字段".into())),
        }
    }

    fn join(self, status: u8, env: &Environment) -> Result<OsString, glob::Error> {
        let mut path = OsString::new();
        for part in self.parts {
            path.push(match part {
                Part::Bare(text) | Part::Literal(text) | Part::Home(text) => {
                    OsString::from_vec(text)
                }
                Part::Data { value, .. } => value,
                Part::Substitution { .. } => return Err("命令替换未展开".into()),
                Part::Variable { name, .. } => variable(&name, status, env),
            });
        }
        Ok(path)
    }
}

fn space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n')
}

fn variable(name: &[u8], status: u8, env: &Environment) -> OsString {
    match name {
        b"?" => status.to_string().into(),
        b"$" => env.main_pid.to_string().into(),
        _ => env.get(OsStr::from_bytes(name)).unwrap_or_default(),
    }
}

fn parameter(input: &mut Input<'_>, quoted: bool) -> Result<Part, &'static str> {
    if input.next_if_eq(&b'(').is_some() {
        if input.peek() == Some(&b'(') {
            return Err("不支持算术展开");
        }
        let before = input.clone();
        crate::parser::scan(input, 1)?;
        let source: Vec<_> = before
            .clone()
            .take(before.len() - input.len() - 1)
            .collect();
        let list = match crate::parser::parse(&source) {
            Err(crate::parser::BLOCK | crate::parser::TRAILING) => {
                return Err("命令替换内语法不完整");
            }
            result => result?,
        };
        return Ok(Part::Substitution { list, quoted });
    }
    let braced = input.next_if_eq(&b'{').is_some();
    let mut name = Vec::new();
    match input.peek().copied() {
        Some(b'?' | b'$') => name.extend(input.next()),
        Some(b'a'..=b'z' | b'A'..=b'Z' | b'_') => {
            while let Some(b) = input.next_if(|b| b.is_ascii_alphanumeric() || *b == b'_') {
                name.push(b);
            }
        }
        Some(b'0'..=b'9' | b'(' | b'@' | b'*' | b'#' | b'!' | b'-') => {
            return Err("暂不支持该参数或命令替换");
        }
        Some(b'\'' | b'"') if !quoted => return Err("暂不支持美元符号引号语法"),
        _ if !braced => return Ok(Part::Literal(vec![b'$'])),
        _ => return Err("无效变量名"),
    }
    if braced && input.next_if_eq(&b'}').is_none() {
        return Err("变量缺少右花括号或展开语法不受支持");
    }
    Ok(Part::Variable { name, quoted })
}

pub const SINGLE: &str = "单引号未闭合";
pub const DOUBLE: &str = "双引号未闭合";
const ESCAPE: &str = "行尾反斜杠缺少转义字符";
const DOUBLE_ESCAPE: &str = "双引号内行尾反斜杠缺少转义字符";

pub fn next_word(input: &mut Input<'_>) -> Result<Option<Word>, &'static str> {
    let mut word = Word::default();
    while let Some(byte) = input.next_if(|b| !b" \t\n;|&<>".contains(b)) {
        match byte {
            b'\'' => {
                let mut text = Vec::new();
                loop {
                    match input.next() {
                        Some(b'\'') => break,
                        Some(b) => text.push(b),
                        None => return Err(SINGLE),
                    }
                }
                word.parts.push(Part::Literal(text));
            }
            b'"' => double_quoted(input, &mut word.parts)?,
            b'$' => word.parts.push(parameter(input, false)?),
            b'\\' => {
                let escaped = input.next().ok_or(ESCAPE)?;
                let mut literal = vec![escaped];
                if escaped == b'$' && input.next_if_eq(&b'(').is_some() {
                    literal.push(b'(');
                    let before = input.clone();
                    crate::parser::scan(input, 1)?;
                    let count = before.len() - input.len();
                    literal.extend(before.take(count));
                }
                word.parts.push(Part::Literal(literal));
            }
            b if b"`()".contains(&b) => return Err("暂不支持该操作符或展开语法"),
            b => match word.parts.last_mut() {
                Some(Part::Bare(bytes)) => bytes.push(b),
                _ => word.parts.push(Part::Bare(vec![b])),
            },
        }
    }
    Ok((!word.parts.is_empty()).then_some(word))
}

fn double_quoted(input: &mut Input<'_>, parts: &mut Vec<Part>) -> Result<(), &'static str> {
    let mut text = Vec::new();
    while let Some(byte) = input.next() {
        match byte {
            b'"' => {
                parts.push(Part::Literal(text));
                return Ok(());
            }
            b'$' => {
                if !text.is_empty() {
                    parts.push(Part::Literal(std::mem::take(&mut text)));
                }
                parts.push(parameter(input, true)?);
            }
            b'`' => return Err("暂不支持命令替换"),
            b'\\' => {
                let escaped = input.next().ok_or(DOUBLE_ESCAPE)?;
                if !matches!(escaped, b'"' | b'\\' | b'$' | b'`') {
                    text.push(b'\\');
                }
                text.push(escaped);
            }
            b => text.push(b),
        }
    }
    Err(DOUBLE)
}

pub fn reserved(name: &[u8]) -> bool {
    matches!(
        name,
        b"{" | b"}"
            | b"!"
            | b"if"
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
}
