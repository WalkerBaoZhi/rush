# Rush

[![License: GPL v3](https://img.shields.io/badge/license-GPL--3.0--only-blue.svg)](LICENSE)

Rush 是用 Rust 编写的独立 Linux Shell。它的长期目标是让 Unix 命令和多步 AI Agent 共用一个提示符。无论是否联网、是否配置模型密钥，普通命令都应能独立执行。

**已完成 v0.5 Shell 和 v0.6 的显式入口、模型配置和流式文本适配（A1–A5）。** 你可以直接运行外部程序，也可以让 Rush 解析管道、重定向和逻辑运算。v0.7 已在 [显式 Agent](#显式请求-agent) 接通受控文件工具和字节统计。普通命令不会自动转给模型。

[快速开始](#快速开始) · [交互编辑](#交互编辑) · [作业控制](#作业控制) · [开发路线](#开发路线) · [进度与测试记录](docs/progress.md)

## 快速开始

在 Linux 上准备稳定版 Rust、Cargo 和系统链接器。项目使用 Rust 2024 edition，已在 Debian WSL2 上验证。首次构建时，Cargo 需要下载本地尚未缓存的依赖。

在仓库根目录执行以下命令，启动独立的 Rush 会话。

```sh
cargo build --locked
./target/debug/rush
```

看到 `rush>` 后，试着统计两行文本，再查看管道的退出状态。

```text
rush> printf '%s\n' 'hello world' '你好' | wc -l
2
rush> echo $?
0
rush> exit
```

使用 `exit` 或在空行按 Ctrl+D 返回原来的 Shell。登录和 SSH 兼容性尚未验证，建议先作为普通程序运行，保留现有登录 Shell。

## 选择命令入口

以下示例在原来的 Shell 中执行。关键区别是**由谁解析命令**。

### 直接传参

```sh
./target/debug/rush -- printf '<%s>\n' 'a b' '' '*' '$HOME'
```

外层 Shell 先处理引号。Rush 把收到的参数原样交给外部程序，保留空参数、空格和非 UTF-8 字节。上例会逐行输出 `<a b>`、`<>`、`<*>` 和 `<$HOME>`。程序名以短横线开头时，用 `--` 结束选项解析。

### 让 Rush 解析一行命令

```sh
./target/debug/rush -c 'pwd | wc -l && echo "状态 $?"'
```

外层单引号将整行交给 Rush。若写成 `./target/debug/rush pwd | wc -l`，则由外层 Shell 建立管道。`cd`、`pwd`、`exit` 等内置命令可以在 `-c`、交互会话和标准输入中使用。

### 从标准输入逐行执行

```sh
printf '%s\n' 'cd src' 'pwd' 'cd ..' 'pwd' | ./target/debug/rush
```

两次 `pwd` 会依次输出源码目录和仓库根目录的绝对路径。重定向标准输入时不显示提示符。语法错误会阻止整行执行，非交互模式停止读取，交互模式返回提示符。

### 在交互提示符中使用 @

在 Rush 中输入普通命令时，输入行下方显示 `SHELL MODE`。在第一个字符位置输入 `@` 即可开始自然语言任务，无需空格。

```text
rush> ls -alh
SHELL MODE

rush> @给我列出此目录的文件
AUTO MODE
```

- 输入期间按 Shift+Tab 循环切换 `AUTO MODE → ASK MODE → FULL MODE → AUTO MODE`。删除开头的 `@` 或取消输入就会恢复 Shell。选中 FULL 后提交仍须确认风险。
- 回车后把第一个 `@` 后的文本原样作为单次任务发送给配置的模型。默认使用单次 auto 覆盖。命令及读取结果能否自动外发由 auto 规则决定。任务不写入 Shell 历史，任务参数可能在系统进程列表中可见，请勿输入密钥。
- 仅主提示符识别前缀。空任务或无效 UTF-8 返回 2。续行、脚本、`-c`、普通参数中的 `@` 保持 Shell 语义。执行以 `@` 开头的程序可输入 `./@程序` 或引用程序名。基础终端支持前缀，实时模式行与快捷键需要启用交互编辑器。

### 显式请求 Agent

```sh
./target/debug/rush -a '解释管道'
```

任务必须是一个非空白 UTF-8 参数。空格和 Shell 操作符按收到的文本保留，标准输入不会追加到任务中。缺参、多参或无效任务返回 2。

**合法的 `-a TASK` 会把任务原文发送给配置的模型端点。** 请勿在任务中填写密钥。Rush 在 stderr 的请求提示中只显示目标协议。普通文本问答逐段写入 stdout，工具任务缓冲每轮响应，只输出最终回答。模型文本不会交给 Shell 执行。

在可信、无并发写入的目录中，准备一份不含私密信息的 UTF-8 普通文件。用空格或标点隔开路径，无扩展名请加 `./`，含空格请在任务内加双引号。例如有一个内容为 `helo` 加换行的文件时，可以分别试用下面的任务。

```sh
./target/debug/rush -a '阅读 ./greeting.txt'
./target/debug/rush -a '用 search_text 在 greeting.txt 中搜索 helo，告诉我行号'
./target/debug/rush -a '先读取 greeting.txt，再把 helo 替换成 hello，最后用 /usr/bin/wc -c 统计该文件的字节数'
```

### Agent 权限

| 单次选择 | 行为 |
| --- | --- |
| `rush --permissions ask -a '阅读 ./test.in'` | 默认。写入、运行命令和外发结果逐项确认 |
| `rush --permissions auto -a '运行 /usr/bin/uname -s'` | 按用户配置匹配工作区、模型、端点和完整参数。执行和结果外发独立授权 |
| `rush --permissions full -a '阅读 /tmp/test.in'` | 先确认风险，任务内允许跨目录、任意程序、联网和外发。程序拥有当前账户权限，可能删除数据或访问私密文件 |

单次参数优先于用户配置。参考[配置样例](examples/config.toml)和[权限规则与验收](PLAN.MD#6-三种权限模式)。旧版不识别权限表。切回旧程序前请恢复旧配置。

- ask 和 auto 只处理任务中点名的启动目录内文件。支持相对路径、目录内绝对路径和 `阅读/绝对路径`。拒绝隐藏路径、上级目录、链接、跨挂载点、特殊文件及已识别的敏感数据。文件上限 8192 字节、256 行。搜索区分大小写。修改仅支持读取后替换唯一匹配，须本人所有且满足[文件权限限制](PLAN.MD#v07-b4-文本替换验收)。
- ask 每次修改、执行命令 和每项工具结果外发均独立询问。检查完整差异、命令或外发内容，按提示输入本次的 `yes 动作号 随机码`。回车默认拒绝。只从前台控制终端读取答复。预览超过 2048 字节时拒绝，可缩小读取范围。过滤不能识别所有秘密，请仔细核对。获准内容会在同一任务的后续请求中重发。
- 工具调用最多 6 次，模型请求最多 7 次。拒绝或取消后停止，之前已提交的修改会保留。字节统计只允许固定程序和参数，文件由 `stdin_file` 指定，不读取用户的标准输入。受限模式支持[固定命令](src/agent/commands.txt)，full 支持结构化绝对路径和参数。
- 正常完成返回 0，配置、请求、协议、工具或验证失败及拒绝返回 1，超时返回 124，Ctrl+C 取消返回 130。退出码不能证明任意自然语言答案正确。运行名为 `-a` 的程序请用 `rush -- -a`。

### 模型配置

使用 `$XDG_CONFIG_HOME/rush/config.toml`。若变量未设置或不是绝对路径，则用 `$HOME/.config/rush/config.toml`。不会搜索当前项目或读取编辑器的 `config`。以下示例需要你在对应端口运行可信的 Chat Completions 流式服务。

```toml
provider = "openai-chat"
model = "fixture"
base_url = "http://127.0.0.1:18080/v1"
# api_key_env = "RUSH_TEST_KEY"
```

- 请求路径在 `base_url` 末尾补齐一次 `/chat/completions`。使用单候选 SSE 流，要求 `stop` 或工具轮的 `tool_calls` 及 `[DONE]`。工具任务需要支持 Chat Completions 函数调用。不跟随重定向，不自动重试，不使用环境代理。HTTPS 使用内置 WebPKI 根证书。
- 暂定连接时限 10 秒、空闲读取 30 秒、总时限 180 秒。等待 stdout 管道、流式套接字或终端输出也计入总时限，仍可用 Ctrl+C 取消。任务结束后，若 stderr 已满或读端关闭，诊断可能无法显示，退出码保留。
- 在 Linux 上通过 procfs 判断输出类型，管道和终端需要重新打开描述符的权限。PTY 作为输出时请连接从端。直接向 PTY 主端输出不受支持。
- 纯文本 SSE 只忽略流首的一个 UTF-8 BOM。单个事件的非空行连同行尾最多 64 KiB，CRLF 按两个字节计，分隔事件的空行不计。
- 无版本号的 v1 支持上述四个字段和可选的 `[permissions]` 表，provider 限 `openai-chat`。模型名必须非空白且不含控制字符。
- 只有显式回环 IP（如 `127.0.0.1` 或 `[::1]`）允许 HTTP 和省略密钥。其他地址要求 HTTPS 和有效的凭据引用。v1 使用 `api_key_env`。地址不能包含凭据、查询或片段。
- `api_key_env` 填环境变量名。指定后必须能读到非空且只含可见 ASCII 字符的值。请勿把密钥写入 TOML 或任务文本。
- 使用不超过 64 KiB 的 UTF-8 普通文件。配置文件及其所在的 `rush` 目录须归当前用户所有，且不允许组或其他用户写入。路径逐层检查，拒绝符号链接及 `..`。

#### 多提供商配置

同一路径也接受 v2。使用下例时，将整个 v1 配置替换为 v2，并在末尾保留已有的 `[permissions]` 表及子表。普通读取不会改写文件。

```toml
version = 2

[agent]
provider = "local"
model = "fixture"

[providers.local]
protocol = "openai-chat"
base_url = "http://127.0.0.1:18080/v1"

[providers.remote]
protocol = "openai-chat"
base_url = "https://example.invalid/v1"
api_key_env = "RUSH_REMOTE_KEY"
```

实例名限 1–64 个 ASCII 字母、数字、下划线或连字符。每个实例都要通过协议、地址及凭据引用校验。只在发起请求时读取选中实例的凭据。`@@status` 可离线查看实例名、模型、端点类型、认证来源和默认权限。可选的 `[credentials]` 和 `[ui]` 当前只校验并保留[策略字段](PLAN.MD#d3-配置格式与迁移)。

v2 可用 `credential` 代替 `api_key_env`，两者互斥。引用由后端名、冒号和 32 位小写十六进制编号组成。编号由保存接口随机生成，不能填入密钥。管理命令尚未开放，现有环境变量配置可继续使用。

- `file` 仅供显式选择。明文文件与 config.toml 同目录，名为 `credential-实例名-编号`，须由当前用户持有且权限为 0600。内容为 1–1024 字节可见 ASCII，不含换行。
- `keyring` 使用 Linux 内核用户密钥环，重启后需要重新配置。无桌面环境或内核拒绝访问时，`auto` 提示另选存储方式，不写明文文件。
- `session` 只在创建它的 Shell 会话中有效。前台任务通过专用匿名管道读取。另行启动的 Rush 无法访问该会话的凭据。

## 交互编辑

在有控制终端的交互会话中，标准错误也连接终端且 `TERM` 已设置、非空并且不是 `dumb` 时，Rush 启用单行编辑器。其他环境保留基础输入模式。直接执行、`-c` 和重定向标准输入均不会读写编辑器配置和历史。

| 按键 | 操作 |
| --- | --- |
| Shift+Tab | 在行首 @ 任务中切换本次权限 |
| ↑ / ↓ | 浏览历史，回到最新位置时恢复草稿 |
| ← / →、Home / End | 移动光标，Ctrl+A / Ctrl+E 跳到行首或行尾 |
| Backspace / Delete | 删除光标前或光标处的字符 |
| Ctrl+U / Ctrl+K | 删除光标前或光标后的内容 |
| Tab | 在行尾补全内置命令、PATH 中的程序或路径。唯一匹配自动补齐，多项匹配最多列出 30 个 |

例如在仓库根目录输入 `cd sr` 后按 Tab，可补成 `cd src/`。补全适用于简单的未引用前缀，自动转义补入的空格。命令名、引号内容和操作符使用不同颜色，设置 `NO_COLOR` 可以关闭颜色。

### 可选配置

默认无需配置。可在 `$XDG_CONFIG_HOME/rush/config`（默认 `~/.config/rush/config`）按行填写以下默认值。配置在新会话启动时读取，格式错误会给出提示并使用默认值。

```ini
history=memory
completion=true
highlight=true
```

- `history=memory` 仅在当前会话保留历史，`off` 关闭历史，`file` 启用跨会话保存。
- 已提交的语法错误命令按相同配置和过滤规则保存，可按 ↑ 调出修改。交互输入未闭合单、双引号时显示 `> `，引号内保留换行。单引号外未转义的行尾反斜杠在变量解析前拼接下一行，此时空行按 Ctrl+D 保留待拼接内容并继续等待，尾随 `|`、`&&`、`||` 时等待下一条命令。Ctrl+C 取消整条输入。多行命令保存为一条历史，召回时用 ↵ 显示换行。
- 文件模式在 `$XDG_STATE_HOME/rush/history`（默认 `~/.local/state/rush/history`）保存最近 500 条记录，新文件权限为 `0600`。文件损坏或权限过宽时回退到内存。
- **含敏感内容的命令请在行首加空格**，或关闭历史。Rush 会跳过以空白开头的行并过滤部分常见敏感字段，但无法识别所有密钥或口令。历史文件为明文。

## 作业控制

在连接控制终端的 Rush 会话中输入 `sleep 60`，按 Ctrl+Z 挂起它。接下来可以逐条尝试以下操作。

| 操作 | 效果 |
| --- | --- |
| `jobs` | 查看作业编号、程序名和状态 |
| `bg %1` | 让 1 号作业在后台继续运行 |
| `fg %1` | 将 1 号作业切回前台 |
| Ctrl+C | 中断前台作业，或清空正在输入的命令 |
| `sleep 30 &` | 直接在后台启动新作业 |

请按 `jobs` 输出替换编号。省略编号时，`fg` 和 `bg` 选择编号最大的活动作业。当前仅支持在单条命令或管道末尾加 `&`。**退出 Rush 会终止仍由该会话管理的作业**，包括 `-c` 启动的后台作业。

## 支持范围

- **参数与变量** 支持单引号、双引号、反斜杠转义和相邻片段拼接。可读取 `$NAME`、`${NAME}`、`$PWD`、`$?` 和 `$$`。单引号内保留字面值。
- **管道与逻辑运算** 管道各段并发启动，状态取最后一段。`|` 优先于 `&&` 和 `||`。短路跳过的分支不会打开重定向文件。
- **重定向** 支持 `<`、`>`、`>>`、`2>`、`2>>`、`2>&1` 和 `1>&2`。先接管道，再从左到右处理重定向。
- **退出状态** 用法或语法错误返回 `2`，无法执行返回 `126`，找不到程序返回 `127`。无参数的 `exit` 返回上一条状态。

尚不支持变量赋值、命令替换、通配符、分号分隔的命令和跨行语法。完整脚本兼容性未验证。更多细节见[输入契约](PLAN.MD#3-输入契约)。

## 构建与验证

构建需要 C 编译器和归档工具（TLS 依赖 `ring` 需要编译原生代码，Debian 可安装 `build-essential`）。依赖缓存后可离线构建。B6 测试还需 Python 的 os.memfd_create。B5 命令测试需要 close_range(CLOEXEC)、waitid 和子进程托管支持。B3/B4 文件测试要求内核允许 openat2 和 flistxattr 并可访问 /proc/self/fd 和 /dev/null。集成测试需要 Linux procfs、伪终端（PTY）、Python 3、OpenSSL、回环随机端口、`/bin/sh` 和 GNU coreutils，具体路径见[环境检查](AGENTS.md#4-按环境选择命令)。

```sh
cargo build --locked --offline
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --locked --offline
```

[集成测试](tests/shell.rs)运行真实的 Rush 二进制，在临时目录中核对参数、输出流、退出状态和工作目录。[控制终端测试](tests/job_control.py)验证前台进程组、信号、终端回显恢复和子进程回收。

## 开发路线

| 版本 | 状态 | 范围 |
| --- | --- | --- |
| v0.1–v0.4 | 已通过首轮验收 | 命令执行、解析、变量展开、重定向、管道和作业控制 |
| v0.5 | 已通过首轮验收 | 历史记录、补全、高亮和配置文件 |
| v0.6–v0.8 | 开发中 | 已验证 `-a` 入口、模型配置、回环文本流和控制终端中断，已通过正式入口的历史多步工具复验。新一轮采用 [DeepSeek 测试基线](PLAN.MD#8-agent-配置-tui) |
| v0.9–v1.0 | 计划中 | 本地意图识别、共享会话、上下文管理和登录兼容性验证 |

[文档索引](docs/README.md) · [项目计划](PLAN.MD) · [进度与待办](docs/progress.md) · [开发指南](AGENTS.md)

## 许可证

Rush 采用 [GNU 通用公共许可证第 3 版](LICENSE)（SPDX 标识符 `GPL-3.0-only`），仅适用第 3 版。第三方依赖按各自的许可证授权。
