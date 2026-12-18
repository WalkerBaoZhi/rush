mod executor;
mod parser;
mod shell;
mod word;

use shell::{Outcome, Session};
use std::env;
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, BufRead, BufReader, IsTerminal, Write};
use std::os::fd::AsFd;
use std::os::unix::ffi::OsStrExt;
use std::process::ExitCode;

const HELP: &str = "用法:
  rush                  终端进入交互模式，否则逐行读取 stdin
  rush [--] PROGRAM [ARG...]  原样传参，执行外部程序
  rush -c COMMAND       执行一行 Shell 命令
  rush -h, --help       显示帮助

命令文本支持单引号、双引号和反斜杠转义，例如 cd 'my project'。
支持 $NAME、${NAME}、$?、$$，单引号内不展开。管道 | 优先于 && 和 ||。
支持 <、>、>>、2>、2>>、2>&1 和 1>&2，按从左到右的顺序重定向。
例如 pwd | /usr/bin/wc -l && pwd >path.txt
暂不支持变量赋值、命令替换、通配符、后台执行和多行命令。
遇到不支持的语法，交互模式继续提示，非交互模式停止读取。
内置命令: cd [目录]、pwd、exit [0-255]。EOF 或无参数 exit 返回上一条状态。
用法或语法错误返回 2，无法执行返回 126，找不到程序返回 127。";

fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().skip(1).collect();
    match run(&args) {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            eprintln!("rush: 标准输入输出错误: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &[OsString]) -> io::Result<u8> {
    Ok(match args {
        [] => return read_commands(),
        [flag, previous, program, args @ ..] if flag == "--rush-builtin" => {
            let Some(status) = previous.to_str().and_then(|s| s.parse::<u8>().ok()) else {
                return Ok(2);
            };
            shell::run_builtin(program, args, status, io::stdout(), io::stderr()).0
        }
        [flag] if flag == "-h" || flag == "--help" => {
            writeln!(io::stdout(), "{HELP}")?;
            0
        }
        [flag, line] if flag == "-c" => {
            let mut session = Session::default();
            let _ = session.execute(line.as_bytes());
            session.status
        }
        [flag, program, rest @ ..] if flag == "--" => executor::external(program, rest),
        [flag, ..] if flag == "-a" => {
            eprintln!("rush: 当前版本暂不支持 -a");
            2
        }
        [flag, ..] if flag.as_bytes().starts_with(b"-") => {
            eprintln!("rush: 选项或参数错误 {flag:?}，请查看 rush --help");
            2
        }
        [program, rest @ ..] => executor::external(program, rest),
    })
}

fn read_commands() -> io::Result<u8> {
    let stdin = io::stdin();
    let interactive = stdin.is_terminal();
    // 不预读下一行，子进程可能需要从同一个 stdin 读取数据。
    let file = File::from(stdin.as_fd().try_clone_to_owned()?);
    let mut reader = BufReader::with_capacity(1, file);
    let mut session = Session::default();
    let mut line = Vec::new();
    loop {
        if interactive {
            write!(io::stderr(), "rush> ")?;
            io::stderr().flush()?;
        }
        line.clear();
        if reader.read_until(b'\n', &mut line)? == 0 {
            break;
        }
        let line = line.strip_suffix(b"\n").unwrap_or(&line);
        match session.execute(line) {
            Outcome::Exit => break,
            Outcome::SyntaxError if !interactive => break,
            Outcome::SyntaxError | Outcome::Continue => {}
        }
    }
    Ok(session.status)
}
