# Rush 进度与待办

更新于 2026-12-20（北京时间）。**第一阶段通过首轮验收，v0.6 A5 已通过回环测试。已补测控制终端中断与恢复，真实服务兼容性待验证。**

## 已完成

- 2026-12-20 [E5 真实模型联调](e5-agent-2026-12-20.md)已用 WSL 独立客户端验证双栈列表和 IPv4 流式回复。Rush A5 暂无自定义证书入口，待验证原生直连。交接记录编写时尚未提交或推送。

| 阶段 | 证据与结论 |
| --- | --- |
| 立项 | [项目计划](project-plan-2026-12-18.md)记录双入口、版本范围、架构和首轮验收用例。[开发指南](../AGENTS.md)列出工作规则和交付检查 |
| 工程初始化 | 2026-12-18 在 Debian WSL 的 Rush 根目录运行 `cargo init --bin --vcs none .`，生成 [rush 二进制包](../Cargo.toml)（Rust 2024）。`cargo run --offline` 输出 `Hello, world!` |
| 路线调整 | 2026-12-18 按[三阶段路线](project-plan-2026-12-18.md#2-三阶段路线)重排计划。第二阶段通过 `-a` 实现 Agent，第三阶段再接入自动分发与共享会话。调整路线时尚未实现 Shell 或 Agent 功能 |
| v0.1 实现 | 2026-12-18 完成 [CLI 与 REPL](../src/main.rs)、[外部程序执行](../src/executor.rs)、[简单命令与内置命令](../src/shell.rs)。无新增 Rust 依赖 |
| v0.1 验收 | Debian WSL2 下 [12 项集成测试](../tests/shell.rs) 全部通过。隔离 PATH 中假 sudo 仅记录 apt、update。已核对原始字节、双输出流、126/127/42、整行拒绝、目录与 PWD、共享 stdin、退出与 EOF。真实 sudo 和 APT 未运行 |
| PTY 手动检查 | 用 Python pty.openpty 连接 stdin，分别捕获 stdout 和 stderr。切目录后两次 pwd 一致，cd 失败后可继续，Ctrl+D 保留失败状态 1，语法错误后可 exit 7。未验证作业控制 |
| v0.2 实现 | 2026-12-18 新增[按字节解析的简单命令语法树](../src/parser.rs)，支持单引号、双引号、转义、空参数和相邻片段。直接 argv 入口不走解析器。Cargo 包版本更新为 0.2.0 |
| v0.2 验收 | Debian WSL2 下 16 项集成测试通过。与 /bin/sh（dash）对照 6 组输入及 1000 种三段拼接，参数逐字节一致。未闭合引号和悬空转义在启动前被拒绝 |
| v0.2 PTY 手动检查 | Python pty.openpty 连接 stdin，未闭合单引号后继续接受输入，成功切换至 my project，pwd 输出正确，exit 返回 0 |
| v0.3 实现 | 2026-12-18 [变量与引号](../src/word.rs)、[管道与短路解析](../src/parser.rs)、[标准流与进程](../src/executor.rs)、[会话执行](../src/shell.rs)。版本 0.3.0，无新增 Rust 依赖 |
| v0.3 验收 | Debian WSL2 下 23 项集成测试通过。与 dash 对照变量、短路、退出码和重定向顺序。4 MiB 三段管道、下游提前退出、启动与重定向失败、内置命令隔离和子进程回收通过 |
| v0.3 PTY 手动检查 | Python pty.openpty 连接 stdin，循环 60 轮正常及失败管道。每次返回提示符后查 /proc，Rush 子进程列表为空，文件描述符数保持 4。未测试终端信号与前台进程组 |
| v0.3 限制复测 | 2026-12-18 在 Debian WSL2 验证 8 种赋值、命令替换和后台语法，均返回 2 且未创建标记文件。原实现中 FIFO 读端或写端在前均超时，dash 返回 0。已在[会话执行](../src/shell.rs)并发启动带重定向的前置段，5 组 FIFO 对照通过，集成测试共 25 项 |
| FIFO 修复后 PTY | 普通管道和 FIFO 管道各运行 60 轮。每轮回到提示符后无残留子进程，文件描述符数保持 4，FIFO 用例检查线程数回到 1。单独测试无对端的读、写操作，Rush 与 dash 都等到外部 timeout 终止 |
| v0.4 实现 | 2026-12-18 [进程与会话](../src/shell.rs)、[作业表](../src/jobs.rs)、[终端控制](../src/terminal.rs)支持管道进程组、末尾 &、jobs/fg/bg 和退出回收。版本 0.4.0，新增 nix 0.32 |
| v0.4 验收 | Debian WSL2 下 29 项集成测试通过。旧版 PTY 未交出前台组，修复后[控制终端测试](../tests/job_control.py)连续通过 30 轮，覆盖 Ctrl+C、Ctrl+Z、恢复回显、后台读终端、作业切换与回收 |
| v0.4 调试 | 复现并修复等待 FIFO 的内置命令无法中断，以及执行格式错误时意外转交解释器。分别回归验证 130 和 126。保留 v0.3 管道与 FIFO 对照测试 |
| v0.5 实现 | 2026-12-18 [单行编辑器](../src/editor.rs)、[配置与历史](../src/history.rs)加入行内编辑、命令与路径补全、语法高亮和可选跨会话历史。默认内存模式，新增 unicode-width 0.2.3 |
| v0.5 验收 | Debian WSL2 下 31 项集成测试通过。旧版将 Tab 和方向键当成命令文本。新增[编辑器控制终端测试](../tests/editor.py)连续通过 20 轮，验证中文编辑、含空格路径、历史、配置损坏、权限回退和作业控制。非交互入口忽略编辑器配置 |

- 2026-12-18 采用 [GNU GPL 第 3 版](../LICENSE)（`GPL-3.0-only`），同步 Cargo 包元数据、项目首页和项目计划。

## v0.6 A1–A2 · 2026-12-19

- [入口](../src/main.rs#L55-L86)校验显式任务。[文本流循环](../src/agent.rs)支持注入 Provider、时钟和取消源。当前二进制未接入模型，合法任务返回 1，无效参数返回 2。未新增依赖或线程。
- 在 Debian WSL2 复现旧版合法任务返回 2、用法和帮助缺失。发现默认构建缓存指向旧打包目录，清理 Rush 的开发构建产物后确认依赖路径回到工作区源码。
- [验收矩阵](project-plan-2026-12-18.md#v06-a1a2-验收矩阵)覆盖普通路径零调用、分段刷新、错误、拒绝工具、取消与超时。8 项单元测试、33 项集成测试通过，包括 Shell 作业与编辑器 PTY。格式、Clippy 和离线构建通过。
- 模型流、时限和取消仅由测试注入。真实端点、阻塞网络取消、Agent PTY 及工具执行未验证。离线 A3 无阻塞。
- 代码与验收矩阵已在 `44218cf` 提交并推送至 `origin/main`。从该提交用 `git archive` 导出到临时空目录，重新执行格式检查、Clippy、锁定依赖的离线构建与测试，全部通过（8 项单元测试、33 项集成测试）。

## v0.6 A3 · 2026-12-19

- [模型配置](../src/agent/config.rs)仅供合法 `-a` 任务读取。与编辑器共用 XDG 路径选择，分开解析各自文件。校验文件、端点和环境密钥，保留单次任务快照，当前仍不发网络请求。
- 旧版在三组新增集成测试中只返回统一错误。Debian WSL2 下[配置验收](project-plan-2026-12-18.md#v06-a3-验收矩阵)通过，12 项单元测试、36 项集成测试全部通过，包含原有 Shell PTY 回归。格式、Clippy、锁定依赖获取、离线构建通过。
- 假密钥和合成配置只在临时目录与测试进程中使用。无真实端点、TLS 或网络取消验证。A4 回环实验无需真实密钥。
- 提交前从 Git 索引导出到临时目录，离线复跑 48 项测试和 README 示例，核对 70 处本地链接。另在工作区通过锁定依赖的 release 构建。
- A3 代码提交 `976c6af` 直推 main 时被 GitHub GH013 拒绝，要求 PR 和 `Rush Linux` 检查。已推送至 `origin/codex/agent-a3-config` 并核对远端哈希。记录时 `origin/main` 仍为 `c0baf2e`，未合并，远端 CI 尚未验证。

## v0.6 A4 · 2026-12-19

- 在 `dev` 的 `44ce614` 基线上接入显式任务的单次 Chat Completions 文本流。[回环实验](a4-loopback-2026-12-19.md)覆盖流式输出、错误与拒绝、TLS、超时、取消和普通命令零请求。Debian WSL 下 16 项单元测试和 37 项集成测试通过。
- 仅使用合成任务和临时证书。初测未覆盖真实端点、真实 DNS 等待取消及 Agent 的控制终端中断。当前不执行工具。

### PR #6 首轮返修 · 2026-12-19

- `addebb3` 已推送至 `feat/agent-provider`，目标为 `dev`。先在该提交复现满管道阻塞、首段 BOM 丢失和 CRLF 漏计，再修复。见[回归证据](a4-loopback-2026-12-19.md#审查回归)。
- Debian WSL 下 21 项单元测试、37 项集成测试和 10 轮发布版回环测试通过，包含控制 PTY 的 Ctrl+C、前台进程组、终端属性和后续命令。仅验证合成响应。返修在原分支交付，等待复审与人工合并。

### PR #6 第二轮返修 · 2026-12-19

- 首轮修复 `2a28343` 已推送至 `feat/agent-provider`，CI 通过。第二轮先复现套接字与 PTY 输出阻塞、stderr 读端关闭导致退出码 101，再修复两项问题，见[回归记录](a4-loopback-2026-12-19.md#第二轮审查回归)。
- Debian WSL 回环验证通过 22 项单元测试、37 项集成测试，保留首轮全部用例。诊断失败不覆盖退出码，恢复读取无丢失或重复。真实服务和非终端阻塞设备未测。2026-12-20 同步 dev 并解决进度文档冲突，记录时修复待提交推送及最新提交复审。

## 独立审查 · 2026-12-20

- 为 dev 和 main 启用独立的必需 CodeArts 状态，保留 Linux CI 和人工合并。见[审查规范](../REVIEW.md)。本地通过 `python3 scripts/test_review.py`，覆盖报告匹配、分片和发布校验。
- WSL 在 2a28343 的未提交增量上通过 22 个单元与 37 个集成测试。CodeArts 首轮认为 PTY 主端不会进入拒绝分支，实测 openpty 主端 isatty 为真，真实 Rush 退出 1 并报告拒绝。第二轮接受反证。仅覆盖该快照，不能替代远端 PR 的状态。
- 记录时本次规范改动尚未提交推送。下一步核验最新 PR 的 CodeArts 状态、CI 与审查线程。大材料可能超时，缺少可信报告时暂停合并。

### 审查流程调整 · 2026-12-20

- GitHub 已移除 dev 的必需 CodeArts 检查并停用 main 的单独 CodeArts 规则。两分支仍要求 Rush Linux、PR 和线程解决。PR #6 的 `1ef96e2` 已显示 CLEAN 和 MERGEABLE，未执行合并。
- [开发阶段审查](../REVIEW.md)保留自动调用与最多三轮返修。服务异常和误报交维护者处理。记录时规范改动尚未提交推送，下一步检查规范 PR 的 CI 并由维护者手动合并。

## v0.6 A5 · 2026-12-20

- 基于 dev 的 a6e9e7d，在 feat/agent-a5 完成离线验收，记录时尚未提交推送。WSL 下 fmt、Clippy、3 项审查脚本测试、22 项单测和 37 项集成测试通过。
- [HTTP 回环测试](../tests/agent_http.py)先读完整请求，避免 TCP 分段影响断连判断。服务端在发末段前确认首字已输出。控制 PTY 中按 Ctrl+C 后服务端读到 EOF，父 Shell 恢复前台和终端属性，下一条 echo 输出 130 restored。
- cargo tree 核对生产依赖和 Tokio 特性。仅显式 -a 分支启动 current_thread 运行时，DNS 仍可能使用辅助线程。PTY 在流式响应期间与取消后两次观察父 Shell 均只有主线程，不能排除采样间隔内的短暂线程。未验证真实服务或 DNS 阻塞。

## 当前环境与限制

- 稳定版 rustc 和 Cargo 均为 1.100.1，rustfmt 1.11.0，Clippy 0.1.100。由 rustup 管理，常用工具已链接到 `~/.local/bin`。
- `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 均正常退出。另通过 `cargo build --offline`。集成测试使用 Python 3 控制 PTY、/bin/sh、Linux procfs 和 GNU coreutils，见[环境检查](../AGENTS.md#4-按环境选择命令)。
- 开发以 `dev` 为基线，发布走 `dev` 到 `main` 的 PR，见[分支规则](../CONTRIBUTING.md#分支规则)。初始化时分支为 `main`，`origin` 指向 [WalkerBaoZhi/rush](https://github.com/WalkerBaoZhi/rush) 私有仓库。SSH 域名解析失败，改用 HTTPS 和仓库级 GitHub CLI 凭据助手。初始化时 `git ls-remote origin` 成功，远端为空。首次提交包含工程骨架和项目文档，本地提交为 `9107447`，当时未推送。v0.1–v0.2 已在 `fc86e31` 提交并推送至 `origin/main`。v0.3 与 FIFO 修复已在 `bc0e9ba` 提交并推送。v0.4 作业控制与[项目首页](../README.md)已在 `351650a` 提交并推送。v0.5 已在 `766cf04` 提交并推送。许可证变更单独提交，推送目标为 `origin/main`。

## 待办

1. 继续[第二阶段](project-plan-2026-12-18.md#第二阶段-实现-agent)，下一步规划 v0.7 工具调用与授权测试。获准后补测真实端点。保留[交互编辑验收](project-plan-2026-12-18.md#v05-验收矩阵)。
2. 当前支持简单未引用前缀的行尾补全。历史过滤无法识别全部敏感内容，文件持久化默认关闭。未验证隔离账户登录、SSH、完整脚本兼容性、真实端点或通用命令隔离。

[文档索引](README.md) · [开发指南](../AGENTS.md)
