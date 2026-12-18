# Rush 进度与待办

更新于 2026-12-18（北京时间）。**第一阶段 · 实现 Shell。v0.2 引号与转义验收通过，下一步为 v0.3。** 继续开发时从待办第一项接续。

## 已完成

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

## 当前环境与限制

- 稳定版 rustc 和 Cargo 均为 1.100.1，rustfmt 1.11.0，Clippy 0.1.100。由 rustup 管理，常用工具已链接到 `~/.local/bin`。
- `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 均正常退出。另通过 `cargo build --offline`。集成测试使用 GNU coreutils 的 /usr/bin/timeout 和 /usr/bin/printenv。
- 本地 Git 分支为 `main`，`origin` 指向 [WalkerBaoZhi/rush](https://github.com/WalkerBaoZhi/rush) 私有仓库。SSH 域名解析失败，改用 HTTPS 和仓库级 GitHub CLI 凭据助手。初始化时 `git ls-remote origin` 成功，远端为空。首次提交包含工程骨架和项目文档，本地提交为 `9107447`，当时未推送。v0.1–v0.2 的代码、测试和文档合并为一次提交，推送目标为 `origin/main`。推送前查询远端尚无 main 分支。同步状态可用 `git fetch origin` 和 `git status --short --branch` 核对。

## 待办

1. v0.3 在[引号与转义验收](project-plan-2026-12-18.md#v02-验收矩阵)基础上实现变量展开、重定向、并发管道和逻辑运算。区分双引号内的转义美元符号和变量引用，保留直接 argv 回归测试。
2. 暂无已知开发阻塞。管道、重定向和变量展开留到 v0.3。未测试隔离账户登录、完整脚本兼容性、假模型或真实端点。

[文档索引](README.md) · [开发指南](../AGENTS.md)
