# Rush

[![Version: 1.0.0](https://img.shields.io/badge/version-1.0.0-blue.svg)](CHANGELOG.md)
[![License: GPL v3](https://img.shields.io/badge/license-GPL--3.0--only-blue.svg)](LICENSE)
[![Platform: Linux](https://img.shields.io/badge/platform-Linux-lightgrey.svg)](docs/guide.md#从源码构建与测试)

> **Rush** is a standalone Linux shell written in Rust that lets standard Unix commands and an explicit, multi-step AI Agent share one prompt. Ordinary commands always work offline with zero model calls and zero credential loading.
>
> - **Independent Shell**: Raw argv execution, quoting, variables, pipelines, redirects, job control (`jobs`/`fg`/`bg`), line editing, history, highlighting, and Tab completion.
> - **Local CLI routing**: A single natural-language argument can start the Agent. Use `rush -- PROGRAM` to force program execution.
> - **Explicit Agent & Permissions**: Invoke via `@task` (interactive) or `rush -a TASK` (CLI) with three permission modes (`ask`, `auto`, `full`), independent outbound approval, unified budgets, bounded context trimming, and commit-point recovery reporting.
> - **Foreground analysis (v0.10 P2)**: At the interactive prompt, use `cmd 2>&1 | @summarize | wc -l`. Rush checks up to 32 KiB and 512 lines, then requires terminal approval before sending. No tools are enabled. See [管道分析](docs/guide.md#前台管道分析).
> - **Built-in `@@` Config TUI**: Interactive provider onboarding (`@@onboard`), switching (`@@models`), diagnostics (`@@doctor`), permissions (`@@permissions`), settings/i18n (`@@settings`), and session-isolated capability badges.
>
> ```sh
> cargo build --release --locked
> ./target/release/rush
> ```
>
> Full documentation is maintained in Simplified Chinese below and in the [User Reference Guide](docs/guide.md).

---

Rush 是用 Rust 编写的独立 Linux Shell，让传统 Unix 命令与受控的多步 AI Agent 共用同一个提示符。**断网、无密钥或模型故障时，普通命令始终独立运行，零模型请求、不读取凭据。**

[快速开始](#快速开始) · [核心特性](#核心特性) · [安全与权限](#安全与权限) · [常用命令速查](#常用命令速查) · [用户参考手册](docs/guide.md) · [更新日志](CHANGELOG.md)

## 核心特性

- **参数展开** 支持 `${VAR:-word}` 取默认值、`${VAR:+word}` 在非空时取替代值、`${#VAR}` 计算字节数。例如 `rush -c 'X=你好; /bin/echo "${X:-空}" "${#X}"'` 输出 `你好 6`。未选分支中的命令不会执行。
- **独立 Linux Shell**：原样透传 argv（保留空格、空参数与非 UTF-8 字节），支持引号与转义、会话变量、临时环境、`export`、`unset`、重定向、并发管道、`&&`/`||` 短路逻辑、作业控制（`&`、`jobs`、`fg`、`bg`）、交互行编辑、高亮、历史与 `Tab` 补全。
- **交互 Agent 作业**：行首 `@任务` 用 Ctrl+Z 暂停，`jobs` 显示 `@agent`。用 `bg` 继续，等待审批时用 `fg` 回到前台，或用 `jobs --cancel %1` 取消 1 号作业。末尾 `&` 属于任务正文。
- **显式 Agent 双入口**：交互主提示符输入行首 `@任务`，或 CLI 执行 `rush -a '任务'`；普通命令、拼写错误、`-c`、脚本与续行绝不自动转给模型。
- **三种隔离权限模式**：支持 `ask`（默认逐项确认）、`auto`（精确规则 + 可选独立审查器）、`full`（显式风险确认后放行）；本地执行与结果外发独立授权。
- **内建 `@@` 管理与配置 TUI**：支持 DeepSeek 预设与自定义 OpenAI Chat Completions 兼容端点，提供多提供商管理、多后端凭据（环境变量 / 系统密钥环 / `0600` 文件 / 会话临时值）、离线状态查看、连接诊断、权限审核、最近使用与六维模型能力展示（中英文跟随 Locale）。
- **可控预算与可信报告**：统一管理总时长/网络/审批/命令/请求/工具预算与 `128 KiB` 有界上下文裁剪；写入按提交点报告状态，异常结束或输出管道关闭（`EPIPE`）时向 `stderr` 输出脱敏的六类动作事实清单。

## 登录与脚本边界

`rush -l`、`rush --login` 或带前导减号的 argv[0]（如 `-rush`）从终端进入交互模式，重定向时读取 stdin。登录不自动加载 /etc/profile、~/.profile 或 ~/.bashrc。需要的环境变量由调用方提供。可用 `rush -l -c 'echo ok'` 验证命令入口。SSH 风格的 `rush -c COMMAND` 只执行 Shell 文本，无提示符或模型请求。登录参数还允许 `-- PROGRAM [ARG...]`，例如 `rush -- -l` 强制执行名为 -l 的程序。

支持引号与转义、变量和受控参数展开、重定向、管道、短路、分号、注释、作业控制、有限 glob、别名、命令替换、if、带 in 的 for、while、until、复合作业及离线本地函数。仅覆盖部分 POSIX 语法。位置参数（`$1`、`$@`、`$*`、`$#`）、省略 in 的 for、原生函数、子 Shell、命令组、case、here-doc、算术展开、反引号、独立 `**`、花括号展开、eval、source 和点命令均不支持。

配置异常时可直接输入 `/bin/sh`，用 `exit` 返回。启动前设置 `TERM=dumb` 可关闭增强编辑。保留原登录 Shell 和备用终端。真实账户登录与远程 sshd 仍待复核，见[离线验收报告](docs/v10-readiness-verification-2026-12-31.md)。

## 快速开始

### 环境与构建

需要 Linux、稳定版 Rust（2024 edition）、C 编译器与归档工具（Debian/Ubuntu 可安装 `build-essential`）：

```sh
cargo build --release --locked
./target/release/rush
```

### 1. 日常 Shell 命令（无需配置模型）

前台支持 if、显式 for in、while、until、break/continue 与块尾重定向。复合块作为管道段或在后台运行时，块内 cd 等变更仅影响子会话；独立前台块仍在父会话执行。

```text
rush> printf '%s\n' 'hello world' '你好' | wc -l
2
rush> echo $?
0
rush> for i in a b; do echo "$i"; done >out
```

也可直接传参（`rush -- printf '<%s>\n' 'a b' '' '$HOME'`）、执行命令文本（`rush -c 'false; echo $?'`）或从标准输入读取。完整换行划分执行单元，分号连接同一单元内的逻辑链。

### 2. 配置模型提供商（可选）

在交互提示符输入 `@@onboard`，按引导选择 **DeepSeek** 预设或自定义 OpenAI Chat Completions 兼容服务、绑定凭据引用（推荐环境变量引用）、验证一次模型列表并保存为 v2 配置（详情见[多提供商配置](docs/guide.md#多提供商配置)）：

```text
rush> @@onboard
rush> @@doctor --full
```

### 3. 调用 Agent

开发版 R1 支持 `rush '帮我添加清华的软件源'`。单参数先查本地同名程序，明确的自然语言会发送到配置端点。歧义输入在前台终端询问，无交互条件时返回 2。需要确保只运行程序时用 `rush -- '修一下'`。详见[单参数分发](docs/guide.md#单参数分发)。

开发版 R2 在交互提示符支持只读 [`session_context`](docs/guide.md#会话上下文)。例如执行 `cd sub`、`false` 后输入 `@修一下`，模型可申请查看当前目录、退出码和最近至多 5 条过滤后的命令。首轮不附快照，不采集终端输出，读取快照不会改变目录。

开发版 R3 支持 `@帮我进入 sub`。模型通过 [`change_directory`](docs/guide.md#父会话目录切换) 申请切换，`ask` 分别确认目标和结果外发，`auto` 需分别配置 `allow` 与 `send_results`。前台任务成功后父 Shell 才复核并切换。用 `pwd` 检查，`cd -` 返回。后台完成、挂起期间用户已切换目录或目标被替换时均不应用。v0.9 R1–R4 离线融合与 DeepSeek 合成真机验收见[验收报告](docs/v09-fusion-verification-2026-12-30.md)。

```sh
# 命令行入口（默认使用用户配置模式，未指定时为 ask）
./target/release/rush -a '阅读 ./greeting.txt，把 helo 替换为 hello 并用 /usr/bin/wc -c 统计字节数'

# 单次覆盖权限模式
./target/release/rush --permissions ask -a '运行 /usr/bin/uname -s'
```

在交互主提示符输入行首 `@` 即可进入 Agent（默认 `AUTO MODE`，输入期间按 `Shift+Tab` 循环切换 `AUTO / ASK / FULL`，删除 `@` 返回 `SHELL MODE`）：

```text
rush> @阅读 ./test.in
AUTO MODE - deepseek-flash / deepseek
```

## 安全与权限

| 模式 | 确认时机 | 执行与外发边界 |
| --- | --- | --- |
| `ask`（默认） | 写入、执行命令与结果外发均逐项输入随机挑战码确认 | 启动目录内点名文件与固定安全命令 |
| `auto` | 按用户 TOML 规则匹配放行，未命中仍询问，拒绝优先 | 与 `ask` 相同；本地操作与外发独立授权 |
| `full` | 经风险确认后任务内不再逐项询问 | 当前账户可达的跨目录文件、任意绝对路径程序、联网与外发 |

- **普通命令零外发**：无 `@` 前缀、`-c`、脚本、续行、未知 `@@` 命令以及所有离线查看入口均零模型请求、零凭据打开。
- **执行与隐私边界**：模型文本不会直接交给 Shell 执行；敏感路径与凭据不会写入历史或日志；任务异常结束或取消时，`stderr` 分类列出动作事实，且**取消不会回滚已提交的文件修改**。

完整限额、审批挑战与提交点说明见[权限与安全边界](docs/guide.md#权限与安全边界)。

## 离线本地函数

开发版 v0.10 P1 可在主提示符输入 `@@fn save size`，依次填写参数 `file`、说明 `统计字节数`、正文 `/usr/bin/wc -c < "$file"`。核对路径与完整定义后输入 `yes`。随后运行 `size '中文 file'` 或 `rush -c 'size README.md'`。保存和调用均不需要模型或密钥。直接 `rush size` 仍执行外部程序。详见[本地函数](docs/guide.md#本地函数)。

## 常用命令速查

### `@@` 管理命令（仅交互主提示符，不入历史）

| 命令 | 作用 |
| --- | --- |
| `@@` / `@@help` | 打开管理菜单（增强终端）或显示本地帮助 |
| `@@fn` / `@@functions` | `list` 列表、`show NAME` 查看、`save NAME [--from-last]` 审核保存、`remove NAME` 确认删除 |
| `@@status` | 离线查看脱敏配置摘要与当前目标六维能力状态 |
| `@@onboard` | 初始化或编辑提供商，验证模型列表并保存 |
| `@@models` / `@@model` | 联网刷新并切换模型；支持 `--current`、`--recent`、`--capabilities`、`--session`、`--reset`、`--refresh` |
| `@@providers` / `@@provider` | 本地浏览、`show` 详情、`use` 切换默认、`remove` 删除实例 |
| `@@connect` / `@@disconnect` | 添加或轮换认证（别名 `@@login`），以及离线解除认证（别名 `@@logout`） |
| `@@doctor` / `@@doctor --full` | 联网检查列表；加 `--full` 经 `yes` 确认后验证合成流式推理 |
| `@@permissions` | 离线审核规则、切换默认模式、撤销信任与清理 `full` 确认标记 |
| `@@settings` / `@@config` | 离线设置语言、主题、状态栏开关与默认凭据存储偏好 |

### 常用快捷键

| 按键 | 作用 |
| --- | --- |
| `Shift+Tab` | 在行首 `@` 任务中切换本次权限（`AUTO / ASK / FULL`） |
| `Tab` | 行尾补全命令/路径，或在 `@@` 模式本地补全命令、实例与已发现模型 |
| `↑` / `↓` | 浏览历史（`@` 与 `@@` 输入不入历史） |
| `Esc` / `Ctrl+D` | 取消菜单、向导或前台等待（`Esc` 返回 `0`） |
| `Ctrl+C` / `Ctrl+Z` | 中断前台作业或输入（返回 `130`）/ 挂起前台作业 |

完整参数与选项参考见[用户参考手册](docs/guide.md#交互管理命令)。

## 适用范围与当前限制

- **平台与登录 Shell**：目前已在 Linux（含 Debian WSL2）完成验证；**建议作为普通交互 Shell 使用，暂不建议设为系统默认登录 Shell**（物理登录与 SSH 非交互环境尚未完成独立验收）。
- **[会话环境](docs/guide.md#会话环境)**：导出值对外部程序可见。持久导出环境改变后，下一次显式操作重新核验配置，使用凭据前须重新授权。
- **Shell 兼容边界**：支持受限通配符与 `$(...)` 命令替换，尚未实现完整 POSIX 脚本。
- **Agent 入口与协议**：CLI 支持单参数分发与显式 `rush -a`，交互任务仍需行首 `@`；模型协议目前支持 OpenAI Chat Completions 兼容端点（真机重点实测 DeepSeek 官方端点，其余兼容服务通过离线回环验证）。
- **凭据与会话**：尚未提供磁盘模型列表缓存及跨会话对话持久化；Linux 内核桌面密钥环需目标环境支持。

更多设计细节与长期演进见 [PLAN.MD](PLAN.MD)。

## 文档导航

- [用户参考手册](docs/guide.md) — 完整配置格式、凭据后端、权限规则与管理命令参考
- [更新日志](CHANGELOG.md) — 各版本正式发版说明
- [配置样例](examples/config.toml) — 带 50 组安全命令规则的 `auto` 权限示例
- [文档索引](docs/README.md) — 验证报告与技术文档目录
- [参与开发](CONTRIBUTING.md) · [开发指南](AGENTS.md) · [项目计划](PLAN.MD)

## 许可证

Rush 采用 [GNU 通用公共许可证第 3 版](LICENSE)（SPDX 标识符 `GPL-3.0-only`），第三方依赖按各自许可证授权。
