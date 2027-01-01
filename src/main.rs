mod agent;
mod alias;
mod context;
mod relocation;
// PTY 断开后 stderr 可返回 EIO，尤其不能在恢复终端的 Drop 中 panic。
macro_rules! eprintln {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stderr(), $($arg)*);
    }};
}

mod editor;
mod executor;
mod functions;
mod history;
mod jobs;
mod parser;
mod paths;
mod router;
mod shell;
mod terminal;
mod word;

use nix::poll::{PollFd, PollFlags, poll};
use parser::Continuation;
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
  rush -l 或 rush --login  登录模式，可接 -c COMMAND。argv[0] 前导 - 同效，不加载 profile 或 rc。
  rush PROGRAM ARG...   多参数原样执行外部程序
  rush -- PROGRAM [ARG...]  强制执行外部程序
  rush TASK             单参数本地判断，同名程序优先，明确自然语言发送给 Agent
                        歧义时在前台终端选择 a/p，否则返回 2
  rush -c COMMAND       按完整换行执行 Shell 单元
  rush -a TASK          显式 Agent 入口，TASK 为一个非空白 UTF-8 参数
  rush --permissions ask|auto|full -a TASK  单次选择待我审批、自动审批或完全权限
  rush -h, --help       显示帮助

例如 rush -a '解释管道'。仅合法任务读取 $XDG_CONFIG_HOME/rush/config.toml
（默认 ~/.config/rush/config.toml）。任务会发送给配置端点，勿填写密钥。
主提示符 @任务、-a 和已路由到 Agent 的单参数任务均提供文件与命令工具。仅有效交互快照提供父会话工具。
携带工具时整轮核验通过后输出最终正文（每轮最多 512 KiB）。前台 Agent 管道保持无工具纯文本流式输出。
例如 rush -a '看看这里有什么' 可用 /usr/bin/ls -1。ask 和 auto 在断网 Bubblewrap 沙箱内读写工作区，隔离不可用时只允许清单内命令及参数。
例如 rush -a '阅读 ./test.in'。在可信工作目录中点名文件，可读取、搜索、替换和用 /usr/bin/wc -c 统计。
默认 ask 逐次确认，auto 依用户配置，full 允许跨目录、任意程序和联网，谨慎启用。工具失败或拒绝返回 1。
模型失败返回 1，超时返回 124，Ctrl+C 取消返回 130。等待管道、流式套接字或终端输出也计入总时限。
输出管道关闭时停止任务并返回 1。异常结束时向 stderr 列出已有工具动作，取消不会回滚已提交的修改。
运行名为 -a 的程序请用 rush -- -a。
命令文本支持单引号、双引号和反斜杠转义，例如 cd 'my project'。
支持 $NAME、${NAME}、$?、$$，单引号内不展开。管道 | 优先于 && 和 ||。
支持 <、>、>>、2>、2>>、2>&1 和 1>&2，按从左到右的顺序重定向。
例如 pwd | /usr/bin/wc -l && pwd >path.txt
前台支持 !、if/elif/else/fi、for 名称 in 词表、while、until、break/continue。
fi 或 done 后可整体重定向。管道段和后台块在子会话运行，仅顶层可用 fg/bg。
单条管道末尾加 & 在后台运行，例如 sleep 30 &。jobs 列出作业。
jobs --cancel [%编号] 取消普通或 @agent 作业。@任务 用 Ctrl+Z 挂起，后台等待审批时用 fg 重新确认。
fg [%编号] 转前台，bg [%编号] 在后台继续，默认选择编号最大的活动作业。
控制终端中 Ctrl+C 中断，Ctrl+Z 挂起。退出 Rush 会终止仍在管理的作业。
未引用、未转义的词首 # 注释到行末。用分号 ; 顺序执行逻辑链，例如 false; echo $?。
完整换行结束单元。先检查整个单元的语法，出错返回 2。中断或挂起跳过本单元剩余命令。
未闭合引号、行尾反斜杠及 |、&&、|| 后可续行。反斜杠续行时空行 Ctrl+D 保留输入，Ctrl+C 取消。\nNAME=值 设置会话变量，NAME=值 命令 仅临时覆盖。export [名称或赋值...] 导出，unset [名称...] 删除。
export 仅列名称。导出值可被外部程序读取。持久导出环境改变后，Agent 重新核验配置，使用凭据前须重新授权。
${VAR:-word} 在未设置或为空时使用 word，${VAR:+word} 在非空时使用 word，其余情况分别返回原值或空。
${#VAR} 按字节计长。最多嵌套 32 层，未选 word 只检查语法。
命令文本中未引用的 *、?、[a-z] 按路径段匹配，变量值和赋值右侧不作模式。
每模式最多 4096 项、262144 字节、64 个非空路径段。无匹配、超限或重定向目标非单一字段时整条管道返回 1。
$(...) 最多 16 层，去掉尾部换行，未引用时拆字段。原始输出单次 4 MiB、每管道累计 8 MiB，超限或含 NUL 返回 1。
仅支持部分 POSIX 语法。故障时可输入 /bin/sh 回退。
不支持 $1、$@、$*、$#、省略 in 的 for、原生函数、子 Shell、命令组、case、here-doc、eval、source 和 .。
暂不支持独立 ** 段、花括号展开、反引号和算术展开。
遇到不支持的语法，交互模式继续提示，非交互模式停止读取。
未引用词首和赋值开头支持 ~ 与 ~/。cd - 返回上一目录并打印物理路径。
alias [名称[=简单命令] ...] 查询或定义会话别名，下一解析单元生效。unalias 名称... 或 unalias -a 删除。
内置命令: true、false、:、cd [目录]、pwd、exit [0-255]。EOF 或无参数 exit 返回上一条状态。
@@connect [实例]（@@login）添加连接或轮换认证，@@disconnect [实例]（@@logout）本地解除认证。
@@providers（别名 @@provider）本地浏览，show 实例 查看详情，use 实例 [模型ID] 切换默认，remove 实例 确认删除。
交互主提示符 @@onboard 初始化或编辑提供商，确认后联网验证并保存。
增强终端 @@ 打开管理菜单（输入过滤，方向键选择，Enter 确认，Esc 返回）。
增强终端 CONFIG MODE 行尾按 Tab 本地补全命令、实例和已缓存模型，不联网。completion=false 可关闭。
@@settings / @@config [show | set 键 值 | reset]  本地设置语言、主题、状态栏与凭据存储偏好。
@@fn / @@functions list | show NAME | save NAME [--from-last] | remove NAME  离线本地函数
基础终端 @@ 或任意交互终端 @@help 查看本地帮助，@@status 查看脱敏配置。
前台审批默认取消，输入 y 后回车确认。增强终端用 ↑↓ 选择，Enter 确认，Esc 取消。\n@@permissions [show]  离线审核权限，mode ask|auto|full 切换默认模式，revoke [all|实例] 撤销信任，reset-full 清除完全权限确认，clear-session 清空会话许可，forget-workspace 撤销全部工作区许可。
@@doctor 检查连接和模型列表（不推理），@@doctor --full 经前台确认后验证推理（可能收费）。
@@models（别名 @@model）联网选模型。
@@models --recent 本地查看最近使用，选择其他目标将联网验证并保存。
@@models --capabilities 离线查看六项能力，列表可见不代表工具可用。
@@models ID 持久切换，--session ID 临时切换，--reset 恢复默认，--current 查看当前模型，--refresh 刷新列表。
交互主提示符 cmd 2>&1 | @分析报错 | wc -l 只读分析，最多 32 KiB / 512 行，终端逐次确认。
交互行首 @任务 进入 AUTO MODE，Shift+Tab 切换 ASK / FULL / AUTO，删除 @ 返回 SHELL MODE。
交互编辑: ↑↓ 历史、←→ 移动、Tab 补全。默认仅在内存保留历史。
配置: $XDG_CONFIG_HOME/rush/config（默认 ~/.config/rush/config）。
用法或语法错误返回 2，无法执行返回 126，找不到程序返回 127。";

fn main() -> ExitCode {
    let mut argv = env::args_os();
    let login = argv
        .next()
        .is_some_and(|name| name.as_bytes().starts_with(b"-"));
    let args: Vec<_> = argv.collect();
    let (login, args) = match args.as_slice() {
        [flag, rest @ ..] if flag == "-l" || flag == "--login" => (true, rest),
        rest => (login, rest),
    };
    // 登录入口不能把意外参数路由到 Agent。
    if login
        && !args.is_empty()
        && !matches!(args, [flag, _] if flag == "-c")
        && !matches!(args, [flag, _, ..] if flag == "--")
    {
        eprintln!("rush: 登录用法 rush -l [-c COMMAND]");
        return ExitCode::from(2);
    }
    match run(args, agent::start) {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            let _ = writeln!(io::stderr(), "rush: 标准输入输出错误: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run(
    args: &[OsString],
    start_agent: impl FnOnce(&str, Option<agent::Mode>) -> io::Result<u8>,
) -> io::Result<u8> {
    Ok(match args {
        [] => return read_commands(None),
        [flag] if flag == "-h" || flag == "--help" => {
            writeln!(io::stdout(), "{HELP}")?;
            0
        }
        [flag, line] if flag == "-c" => return read_commands(Some(line.as_bytes())),
        [flag, program, rest @ ..] if flag == "--" => executor::external(program, rest),
        [opt, mode, flag, task] if opt == "--permissions" && flag == "-a" => {
            if let Some(mode) = mode.to_str().and_then(agent::Mode::parse)
                && let Some(text) = task.to_str().filter(|s| !s.trim().is_empty())
            {
                return start_agent(text, Some(mode));
            }
            eprintln!("rush: 用法 rush --permissions ask|auto|full -a TASK");
            2
        }
        [flag, rest @ ..] if flag == "-a" => {
            if let [task] = rest
                && let Some(text) = task.to_str()
                && !text.trim().is_empty()
            {
                return start_agent(text, None);
            }
            writeln!(
                io::stderr(),
                "rush: 用法 rush -a TASK，需要一个非空白 UTF-8 参数"
            )?;
            2
        }
        [flag, ..] if flag.as_bytes().starts_with(b"-") => {
            eprintln!("rush: 选项或参数错误 {flag:?}，请查看 rush --help");
            2
        }
        [arg] => match router::resolve(arg)? {
            router::Route::Program => executor::external(arg, &[]),
            router::Route::Agent(task) => return start_agent(task, None),
            router::Route::Stop(code) => code,
        },
        [program, rest @ ..] => executor::external(program, rest),
    })
}

fn read_commands(script: Option<&[u8]>) -> io::Result<u8> {
    let stdin = io::stdin();
    let interactive = script.is_none() && stdin.is_terminal();
    // 不预读下一行，子进程可能需要从同一个 stdin 读取数据。
    let mut reader: Box<dyn BufRead + '_> = match script {
        Some(data) => Box::new(data),
        None => Box::new(BufReader::with_capacity(
            1,
            File::from(stdin.as_fd().try_clone_to_owned()?),
        )),
    };
    let mut session = Session::default();
    paths::install(&session.environment);
    if interactive {
        session.jobs.tty = terminal::init()?;
    }
    if !session.jobs.tty {
        terminal::catch_interrupt()?;
    }
    let mut editor = (interactive
        && session.jobs.tty
        && io::stderr().is_terminal()
        && env::var_os("TERM").is_some_and(|term| term != "dumb" && !term.is_empty()))
    .then(editor::Editor::new);
    let mut last = None::<String>;
    let mut pending = Vec::new();
    let mut continuation = Continuation::Complete;
    'repl: while !terminal::closing() {
        let prompt = if continuation == Continuation::Complete {
            "rush> "
        } else {
            "> "
        };
        if session.history_stale
            && let Some(editor) = &mut editor
        {
            *editor = editor::Editor::new();
            session.history_stale = false;
        }
        session.preview = None;
        let input = if let Some(editor) = &editor {
            editor.read(&mut reader, &mut session, prompt)?
        } else {
            let mut hung_up = false;
            if interactive {
                write!(io::stderr(), "{prompt}")?;
                io::stderr().flush()?;
                loop {
                    if terminal::closing() {
                        break 'repl;
                    }
                    session.jobs.refresh();
                    if terminal::interrupted() {
                        session.status = 130;
                        pending.clear();
                        continuation = Continuation::Complete;
                        eprintln!();
                        continue 'repl;
                    }
                    let mut fds = [PollFd::new(stdin.as_fd(), PollFlags::POLLIN)];
                    match poll(&mut fds, 100u16) {
                        Ok(0) | Err(nix::errno::Errno::EINTR) => continue,
                        Ok(_) => {
                            hung_up = fds[0].revents().is_some_and(|flags| {
                                flags.intersects(PollFlags::POLLHUP | PollFlags::POLLERR)
                            });
                            break;
                        }
                        Err(e) => return Err(e.into()),
                    }
                }
            }
            let mut line = Vec::new();
            if reader.read_until(b'\n', &mut line)? == 0 {
                if interactive && !hung_up {
                    editor::Input::CtrlD
                } else {
                    editor::Input::Eof
                }
            } else {
                if line.last() == Some(&b'\n') {
                    line.pop();
                }
                if interactive && continuation == Continuation::Complete {
                    editor::primary_input(line)
                } else {
                    editor::Input::Line(line)
                }
            }
        };
        match input {
            editor::Input::Config(line) => {
                if matches!(
                    line.split(u8::is_ascii_whitespace).next(),
                    Some(b"@@fn" | b"@@functions")
                ) {
                    session.status = functions::manage(&line, last.as_deref());
                    continue;
                }
                session.observe_config();
                session.prune(None);
                if matches!(
                    line.as_slice(),
                    b"@@model --recent"
                        | b"@@models --recent"
                        | b"@@models --capabilities"
                        | b"@@model --capabilities"
                ) && session.selection.as_ref().is_some_and(|v| !v.fresh())
                {
                    session.jobs.expire_internal();
                    session.selection = None;
                    session.preview = None;
                }
                if !line.starts_with(b"@@settings")
                    && !line.starts_with(b"@@config")
                    && !line.starts_with(b"@@help")
                    && line != b"@@"
                    && !line.starts_with(b"@@permissions")
                    && !line.starts_with(b"@@doctor")
                    && !line.starts_with(b"@@status")
                    && !line.starts_with(b"@@onboard")
                    && !line.starts_with(b"@@provider")
                    && !matches!(line.as_slice(), b"@@models --reset" | b"@@model --reset")
                    && let Err(e) = session.refresh_selection()
                {
                    eprintln!("rush: {e}");
                    session.status = 1;
                    continue;
                }
                session.status = management(&line, &mut session, editor.is_some())?;
                if let Some(editor) = &mut editor {
                    editor.theme_color = agent::settings::Ui::load().color;
                }
                continue;
            }
            editor::Input::Agent(task, mode) => {
                session.observe_config();
                // 增强编辑器进入 Agent 时已有预览，切换权限模式或提交时可能使它失效。
                if !task.is_empty()
                    && editor.is_some()
                    && session.preview.as_ref().is_none_or(|view| !view.fresh())
                {
                    eprintln!("rush: {}", agent::selection::RETRY);
                    session.status = 1;
                    continue;
                }
                session.prune(None);
                session.agent(&task, mode);
                continue;
            }
            editor::Input::Dismiss => {
                session.status = 0;
                continue;
            }
            editor::Input::Cancel => {
                pending.clear();
                continuation = Continuation::Complete;
                session.status = 130;
                continue;
            }
            editor::Input::CtrlD if continuation == Continuation::Join => {
                if editor.is_none() {
                    eprintln!();
                }
                continue;
            }
            editor::Input::CtrlD | editor::Input::Eof => {
                match continuation {
                    Continuation::Complete => break,
                    Continuation::More(message) => eprintln!("rush: {message}"),
                    Continuation::Join => eprintln!("rush: 行尾反斜杠缺少续行"),
                }
                session.status = 2;
                if matches!(input, editor::Input::Eof) {
                    break;
                }
                pending.clear();
                continuation = Continuation::Complete;
                continue;
            }
            editor::Input::Line(line) => pending.extend(line),
        }
        let unit = match parser::read_unit(
            &mut pending,
            &session.aliases,
            interactive && continuation == Continuation::Complete,
        ) {
            Ok(unit) => unit,
            Err(reason) => {
                continuation = reason;
                continue;
            }
        };
        continuation = Continuation::Complete;
        session.private_pipe = false;
        let record = interactive
            && unit.as_ref().is_ok_and(|list| {
                let [pipeline] = list.as_slice() else {
                    return false;
                };
                let [cmd] = pipeline.commands.as_slice() else {
                    return false;
                };
                !pipeline.background
                    && !pipeline.negate
                    && pipeline.iteration.is_none()
                    && pipeline.branches.is_empty()
                    && cmd.block.is_none()
                    && cmd.assignments.is_empty()
                    && !cmd.words.is_empty()
                    && !cmd.words.iter().any(word::Word::has_substitution)
            });
        if record {
            if let Ok(s) = std::str::from_utf8(&pending)
                && history::keep(s)
                && functions::safe_body(s)
            {
                last = Some(s.to_owned());
            }
            session.context.begin(&pending)
        }
        let outcome = session.execute(unit);
        if record && matches!(outcome, Outcome::Continue) {
            session.context.finish(session.status)
        }
        match outcome {
            Outcome::Exit | Outcome::Jump { .. } => break,
            Outcome::SyntaxError if !interactive => break,
            Outcome::Interrupted | Outcome::Stopped | Outcome::SyntaxError | Outcome::Continue => {
                if let Some(editor) = &mut editor
                    && let Ok(text) = std::str::from_utf8(&pending)
                {
                    if session.history_stale {
                        editor.history.detach();
                    } else if !session.private_pipe {
                        editor.history.record(text);
                    }
                }
            }
        }
        pending.clear();
    }
    Ok(session.status)
}

const HELP_EN: &str = "@@ / @@help  Local help.
cmd | @summarize  Read-only foreground analysis, up to 32 KiB or 512 lines, requires terminal approval.
Ctrl+Z suspends @agent. Use jobs, bg, fg for approval, or jobs --cancel [%id].
@@fn / @@functions list | show NAME | save NAME [--from-last] | remove NAME  Offline local functions. Tab completes commands in CONFIG MODE.
@@settings / @@config [show | set KEY VALUE | reset]  Local settings: language, theme, show_model, show_provider, credentials.store
@@status  Local configuration summary
Approvals default to cancel. Press y then Enter, or use Up/Down and Enter. Esc cancels.
@@permissions [show | mode ask|auto|full | revoke [all|instance] | reset-full]  Manage permissions offline
@@onboard  Configure providers
@@connect (@@login)  Connect or rotate credentials
@@disconnect (@@logout)  Disconnect locally
@@providers (@@provider) [show | use | remove]  Manage providers
@@doctor [--full]  Check connection online. Full inference may incur charges after confirmation.
@@models --recent  Browse recent models offline. Selecting another model verifies it online and saves it.
@@models --capabilities  Local capability evidence. Listing a model does not guarantee tool support.
@@models (@@model) [--current | --refresh | ID | --session ID | --reset]  List models online or change selection";

fn management(line: &[u8], session: &mut shell::Session, enhanced: bool) -> io::Result<u8> {
    match line {
        cmd if cmd.starts_with(b"@@settings") || cmd.starts_with(b"@@config") => {
            return Ok(session.settings(cmd, enhanced));
        }
        b"@@" | b"@@help" if agent::settings::Ui::load().en => writeln!(io::stdout(), "{HELP_EN}")?,
        b"@@" | b"@@help" => writeln!(
            io::stdout(),
            "@@ / @@help  本地帮助\n@任务 用 Ctrl+Z 挂起，jobs 查看，bg 继续，fg 回前台审批，jobs --cancel [%编号] 取消\ncmd | @总结  前台只读分析，最多 32 KiB、512 行，须逐次确认\n@@fn / @@functions list | show 名称 | save 名称 [--from-last] | remove 名称  离线本地函数\n@@settings / @@config [show | set 键 值 | reset]  本地设置 language、theme、show_model、show_provider、credentials.store\n增强终端 CONFIG MODE 行尾按 Tab 本地补全命令、实例和已缓存模型，不联网。completion=false 可关闭。\n@@connect [实例]（@@login）  添加连接或轮换认证，确认后联网验证\n@@disconnect [实例]（@@logout）  本地解除认证，保留实例\n@@providers  本地浏览（别名 @@provider）\n@@providers show 实例  查看详情\n@@providers use 实例 [模型ID]  联网选模并设为默认\n@@providers remove 实例  确认删除非默认提供商\n@@onboard    初始化或编辑提供商，确认后联网验证并保存\n@@status     查看本地配置摘要（不验证密钥）\n前台审批默认取消，输入 y 后回车确认。增强终端用 ↑↓ 选择，Enter 确认，Esc 取消。\n@@permissions [show]  离线审核权限，mode ask|auto|full 切换默认模式，revoke [all|实例] 撤销信任，reset-full 清除完全权限确认，clear-session 清空会话许可，forget-workspace 撤销全部工作区许可\n@@doctor     联网检查连接和模型列表，不推理\n@@doctor --full  另经前台确认后发送合成推理请求，可能收费\n@@models     联网查看模型列表（@@model 为别名）\n@@models --recent  本地查看最近使用，选择其他目标将联网验证并保存\n@@models --capabilities  本地查看模型能力，列表可见不代表工具可用\n@@models --current  本地查看当前模型\n@@models --refresh  联网刷新列表，增强终端可选择保存\n@@models ID  持久切换（可用 实例/ID）\n@@models --session ID  会话临时切换\n@@models --reset  本地恢复持久默认"
        )?,
        cmd if cmd.starts_with(b"@@permissions") => return Ok(session.permissions(cmd, enhanced)),
        cmd if cmd.starts_with(b"@@provider") => return Ok(session.providers(cmd, enhanced)),
        cmd if matches!(
            cmd.split(|b| *b == b' ').next(),
            Some(b"@@connect" | b"@@login" | b"@@disconnect" | b"@@logout")
        ) =>
        {
            return Ok(session.connection(cmd, enhanced));
        }
        b"@@onboard" => return Ok(session.onboard(enhanced)),
        cmd if cmd.starts_with(b"@@model") => {
            let words = std::str::from_utf8(cmd)
                .unwrap_or_default()
                .splitn(4, ' ')
                .collect::<Vec<_>>();
            let ["@@models" | "@@model", args @ ..] = words.as_slice() else {
                eprintln!(
                    "rush: {}",
                    agent::settings::Ui::load().tr(
                        "不支持此管理命令或参数，请查看 @@help",
                        "Unsupported command or arguments. See @@help"
                    )
                );
                return Ok(2);
            };
            let valid = |id: &str| {
                agent::models::valid_id(id)
                    && !id.starts_with('-')
                    && !id.contains(['>', '<', '|', ';', '&', '$'])
            };
            let (id, temporary) = match args {
                [] | ["--refresh"] => (None, false),
                ["--recent"] => {
                    return Ok(session.recent(enhanced).unwrap_or_else(|e| {
                        eprintln!("rush: {e}");
                        1
                    }));
                }
                ["--capabilities"] => {
                    session.capabilities();
                    return Ok(0);
                }
                ["--current"] => {
                    let code = agent::current_model(session.selection.as_ref())?;
                    if code == 0 {
                        session.capabilities()
                    }
                    return Ok(code);
                }
                ["--reset"] => {
                    if session.selection.take().is_some() {
                        session.jobs.expire_internal();
                        session.remember();
                        println!(
                            "{}",
                            agent::settings::Ui::load().tr(
                                "已清除会话临时覆盖，恢复持久默认",
                                "Session override cleared. Using persistent default."
                            )
                        )
                    } else {
                        println!(
                            "{}",
                            agent::settings::Ui::load()
                                .tr("没有会话临时覆盖", "No session override")
                        )
                    }
                    session.preview = None;
                    return Ok(0);
                }
                [id] if valid(id) => (Some(*id), false),
                ["--session", id] if valid(id) => (Some(*id), true),
                _ => {
                    eprintln!(
                        "rush: {}",
                        agent::settings::Ui::load().tr(
                            "@@models 参数无效，请查看 @@help（--current 查看当前模型）",
                            "Invalid @@models arguments. See @@help or use --current."
                        )
                    );
                    return Ok(2);
                }
            };
            return Ok(session
                .manage_models(id, temporary, enhanced)
                .unwrap_or_else(|e| {
                    eprintln!("rush: {e}");
                    1
                }));
        }
        b"@@doctor" | b"@@doctor --full" => {
            return Ok(session
                .doctor(line == b"@@doctor --full")
                .unwrap_or_else(|e| {
                    eprintln!("rush: 诊断启动失败，{e}");
                    1
                }));
        }
        b"@@status" => {
            let active = session.selection.as_ref().filter(|view| view.fresh());
            let ui = agent::settings::Ui::load();
            let mut status = Vec::new();
            match agent::summary(active) {
                Some(cfg) if ui.en => writeln!(
                    status,
                    "Configured (credentials unverified)\nProvider {} ({}), {} providers\nProtocol openai-chat\nModel {}\nEndpoint source config.toml / {}\nDefault permissions {:?}\nAuthentication {}\n@@doctor checks connectivity. @@doctor --full may incur charges.",
                    cfg.instance.unwrap_or_default(),
                    cfg.origin_en,
                    cfg.count,
                    cfg.model,
                    cfg.endpoint,
                    cfg.mode,
                    cfg.auth_en
                )?,
                None if ui.en => writeln!(
                    status,
                    "Not configured. Run @@onboard or @@connect or check rush/config.toml and its permissions."
                )?,
                Some(cfg) => writeln!(
                    status,
                    "配置可用（未验证密钥）{}（{}），共 {} 个提供商\n协议 openai-chat\n模型 {}\n端点来源 config.toml / {}\n默认权限 {:?}\n认证 {}\n@@doctor 检查连接和列表，@@doctor --full 验证推理（可能收费）",
                    cfg.instance
                        .map(|name| format!("\n提供商 {name}"))
                        .unwrap_or_default(),
                    cfg.origin,
                    cfg.count,
                    cfg.model,
                    cfg.endpoint,
                    cfg.mode,
                    cfg.auth
                )?,
                None => writeln!(
                    status,
                    "Not configured：使用 @@onboard 初始化或 @@connect 添加连接，或检查用户 rush/config.toml 是否存在、格式正确、无符号链接且目录与文件不可由组或其他用户写入"
                )?,
            }
            let width = editor::dimensions().0;
            for row in String::from_utf8_lossy(&status).lines() {
                writeln!(io::stdout(), "{}", editor::menu::clip(row, width))?;
            }
            session.capabilities();
        }
        _ => {
            writeln!(
                io::stderr(),
                "rush: {}",
                agent::settings::Ui::load().tr(
                    "不支持此管理命令或参数，请查看 @@help",
                    "Unsupported command or arguments. See @@help"
                )
            )?;
            return Ok(2);
        }
    }
    Ok(0)
}
