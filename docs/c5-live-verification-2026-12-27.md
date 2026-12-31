# C5 真机预算与恢复实测报告 · 2026-12-27

基线为 `dev`（`6475821`，已含 PR #46）。在独立 worktree 上重新离线构建最新 `target/release/rush`（Rust/Cargo `1.100.1`，Debian WSL2），未改动任何 Rust 源码或默认预算常量。保留原[离线验收报告](c1-c5-verification-2026-12-27.md)。

## 隔离与安全核验

- 每个样本均使用全新临时工作目录、临时 `XDG_CONFIG_HOME`（`0700` 目录 + `0600` 配置，仅含可信端点 `https://api.deepseek.com` 与 `api_key_env = "RUSH_API_KEY"`，关闭其他凭据回退）与临时 `XDG_STATE_HOME`。
- 仅使用极小合成文件 `greeting.txt`（内容 `helo\n`）及纯合成文本编号任务，未上传本仓库任何文件。
- 凭据仅从进程环境 `RUSH_API_KEY` 读取，脚本全程校验 stdout、stderr 与 PTY 输出均不含该密钥字节串，未打印、未落盘、未写入报告或命令行参数。
- 用户真实 `~/.config/rush/config.toml` 在实测前后核对 SHA-256 完全一致（遵循最小披露原则，不记录哈希指纹值）。
- 本次真机测试全部在 2026-12-27 21:39–21:41（北京时间）同一时段采集；受单时段限制，不以 5 个样本估算高分位。

## 离线基线与构建检查

以下命令在独立 worktree 全部退出 `0`：

- `cargo fmt --all -- --check`
- `cargo clippy --offline --locked --workspace --all-targets -- -D warnings`
- `cargo build --offline --locked --release`
- `cargo test --offline --locked --workspace`：92 个单元测试通过、0 失败、4 忽略（由隔离 PTY 启动的专用驱动）；43 个集成测试通过、0 失败
- `python3 scripts/test_review.py`：8 项通过

## C5-1 至 C5-7 真机与缺钥对照结果

`ru_maxrss` 取 Linux `wait4` 返回值，测量主体为直接等待的 `rush` 子进程（C5-2 为交互 Shell 进程），不是全部进程内存之和。

### 汇总分布（C5-1 / C5-4 / C5-5，各 5 个成功样本）

| 场景 | 指标 | 样本数 | 最小值 | 中位数 | 最大值 | 候选参考 |
| --- | --- | ---: | ---: | ---: | ---: | --- |
| C5-1 `deepseek-flash` 长流式 | TTFB (ms) | 5 | 903.60 | 1084.20 | 1293.58 | 连接 10 s / 空闲 30 s |
| C5-1 `deepseek-flash` 长流式 | 块间最大空闲 (ms) | 5 | 36.88 | 109.08 | 277.16 | 流空闲 30 s |
| C5-1 `deepseek-flash` 长流式 | 总时长 (ms) | 5 | 1514.99 | 1674.89 | 2375.55 | 任务总计 180 s |
| C5-1 `deepseek-flash` 长流式 | `ru_maxrss` (KiB) | 5 | 12248 | 12276 | 12280 | — |
| C5-4 `deepseek-flash` `ask` 闭环 | 总时长 (ms) | 5 | 2089.90 | 2745.28 | 3358.94 | 目标 ≤ 126 s / 上限 180 s |
| C5-4 `deepseek-flash` `ask` 闭环 | 模拟审批耗时 (ms) | 5 | 0.17 | 0.18 | 0.22 | 单次人工审批 60 s |
| C5-4 `deepseek-flash` `ask` 闭环 | `ru_maxrss` (KiB) | 5 | 12736 | 12776 | 12796 | — |
| C5-5 `deepseek-v4-pro` 思考 `auto` 闭环 | 总时长 (ms) | 5 | 8083.23 | 8988.75 | 13763.25 | 目标 ≤ 126 s / 上限 180 s |
| C5-5 `deepseek-v4-pro` 思考 `auto` 闭环 | `ru_maxrss` (KiB) | 5 | 12804 | 12808 | 12816 | — |

注：C5-1、C5-4、C5-5 的样本 1 为冷启动，样本 2–5 为暖序。所有 15 个样本均退出 `0`、无失败。

- **C5-1**：5 个样本均完整输出 `ITEM-001` 至 `ITEM-080`（均 719 B），退出 `0`，无密钥泄露。
- **C5-4**：5 个样本均完成 5 次随机挑战码确认（读取/替换/命令与外发），stdout 含 `6`，`greeting.txt` 回读逐字节为 `hello\n`，无 `.rush-*` 残留，退出 `0`。
- **C5-5**：5 个样本均 0 次人工审批、验证思考模式多轮回传正常，stdout 含 `6`，`greeting.txt` 回读逐字节为 `hello\n`，无 `.rush-*` 残留，退出 `0`。

### 单次恢复与故障对照（C5-2 / C5-3 / C5-6a / C5-6b / C5-7）

| 编号 | 场景与模型 | 关键观测 | 退出码 | 结论 |
| --- | --- | --- | ---: | --- |
| C5-2 | 交互 `@` 流式首字后 `Ctrl+C`（`deepseek-flash`，`TERM=dumb` PTY） | 取消至回到 `rush> ` 耗时 `0.76 ms`（目标 ≤ 1 s）；`ECHO=True`、`ICANON=True`、`fg_pgrp == shell_pid`、子进程列表为空、`echo $?` 为 `130`、后续 `echo AFTER_OK` 正常 | `130` / Shell `0` | 通过 |
| C5-3 | 下游管道读 36 B 后关闭（`deepseek-flash`） | **单独采集 Rush 自身退出码**为 `1`；关管后 `27.05 ms` 结束（总耗时 `972.60 ms`），stderr 提示输出管道已关闭，`ru_maxrss` `12296 KiB` | `1` | 通过 |
| C5-6a | `ask` 批准读取外发后拒绝 `replace_text`（`deepseek-flash`） | 审批 2 次，`greeting.txt` 保持 `helo\n`，无 `.rush-*` 残留，stderr 含脱敏 `动作事实`、`拒绝` 与 `原文件未改` | `1` | 通过 |
| C5-6b | `ask` 首次审批挑战时 `Ctrl+C`（`deepseek-flash`） | 取消至退出耗时 `11.09 ms`（目标 ≤ 1 s），`greeting.txt` 保持 `helo\n`，无 `.rush-*` 残留，stderr 含 `动作事实` 与 `取消` | `130` | 通过 |
| C5-7 | 缺失 `RUSH_API_KEY` 对照（`env -u RUSH_API_KEY`） | `rush -a` 返回 `1` 且 stdout 为空；紧接 `rush -c "echo OFFLINE_OK"` 返回 `0` 且输出 `OFFLINE_OK\n` | `1` / `0` | 通过 |

说明：首次运行脚本时，C5-2 误把提示词自身回显中的 `STREAM-001` 当作模型首个流式块，且增强编辑器等待输入时自身处于 raw mode；修正为跳过提示词回显行并在 `TERM=dumb` 下直接核验 `ECHO`/`ICANON` 后复测通过（另用 `xterm-256color` 确认外部子进程 `/bin/stty -a` 看到 `echo` 与 `icanon` 均开启）。该问题属于实测脚本断言修正，非 Rush 缺陷。

## C5-8 至 C5-15 确定性补验逐项核对

C5-11 与 C5-13 于同日在 `db5ed08` 上离线补验，未新增真机样本。按 `PLAN.MD §11`“缺测不得写通过”原则逐项映射本次实跑通过的测试证据：

| 编号 | 要求 | 当前基线证据 | 状态 |
| --- | --- | --- | --- |
| C5-8 | 连接、响应头、流空闲、命令及总期限分别耗尽 | `agent::tests::stalled_handshake_headers_and_total_time_are_bounded`、`agent::tests::full_pipe_deadline`、`agent::tests::timeout_or_prior_cancellation_never_opens_a_stream`、`agent::files::command::tests::timeout_and_cancellation_stop_the_group` | 已通过 |
| C5-9 | 审批超时和总期限先到 | `agent::tests::task_budget_charges_before_work_and_prioritizes_cancel`、`agent::approval::controlling_terminal`（`tests/approval.py` 含 `timeout` / `cancel`） | 已通过 |
| C5-10 | `messages` 在 128 KiB 边界及超界（含转义与推理元数据） | `agent::files::live::result_limits_and_pinned_context`、`tests/agent_tools.py`（`trim` / `pinned`） | 已通过 |
| C5-11 | 7 请求、6 工具耗尽及审批模型争用 | `tests/agent_tools.py` 的 `reserved` 在 5 次读取后请求 wc，回退人工一次，主模型 7 次、审查 0 次。`review_shared` 为主模型 6 次、审查 1 次，末轮正常回答。`review_spent` 末轮提议替换，文件不变，无第 8 请求。沿用 `review_deny`、`exact`、`exhausted` 验证拒绝与工具上限 | 已通过 |
| C5-12 | 替换前等长改写、换链接 | `agent::files::replace::tests::stale_approval_never_overwrites_changed_target`、`failed_staging_cleans_up_and_rechecks_before_rename`、`tests/agent_tools.py`（`stale` / `late`）；保留“最终检查至 `rename` 间存在竞争窗口、仅限可信无并发写入目录”前提 | 已通过 |
| C5-13 | rename 前后取消、目录同步失败、回读不一致 | `agent::files::replace::tests` 中 `parent_sync_failure_reports_committed_without_retry` 在 rename 后注入 EIO，断言已提交、核验未通过、同步一次、新文件 inode 与内容保留、无残留。复跑 `failed_staging_cleans_up_and_rechecks_before_rename`、`cancellation_after_rename_reports_committed`、`readback_failure_reports_changed_disk_without_retry` 和回环 `late` | 已通过 |
| C5-14 | SSE 事件和整轮刚好达限、超限、截断、损坏 | `agent::sse::tests::raw_event_limit_counts_line_endings_but_excludes_empty_separator`、`crlf_comments_cannot_bypass_event_limit`、`reject_bad_order_invalid_frames_and_oversize_comments`、`agent::wire::tests::bounded_details_and_raw_stream`、`tests/agent_tools.py`（`truncated` 等） | 已通过 |
| C5-15 | 取消、超时、`EPIPE` 交错 | `agent::tests::epipe_stops_before_next_event`、`broken_output_stops_the_stream`、`closed_diagnostic_writer_keeps_task_status`、`tests/agent_http.py`（`full_pipe` / `closed_stderr` / `controlling_terminal`）、`tests/agent_tools.py`（`pipe` / `interrupt`） | 已通过 |

## 逐项预算结论（未改动默认值）

| 预算项 | 当前默认值 | 本次实测峰值 / 余量 | 结论 |
| --- | --- | --- | --- |
| 连接超时 | `10 s` | C5-1 TTFB 含建连与首字推理最大 `1.29 s`（余量 ≥ 7×） | 保留当前默认，单时段真机健康 |
| 流式空闲超时 | `30 s` | C5-1 块间最大空闲 `0.28 s`（余量 > 100×） | 保留当前默认，单时段真机健康 |
| 单次人工审批时限 | `60 s` | 自动化审批 `0.22 ms`（未测真实人工阅读停顿分布） | 保留候选默认值，待真实人工审批样本 |
| 任务总时限 | `180 s` | C5-4 最大 `3.36 s`，C5-5 最大 `13.76 s`（远低于 `126 s` 候选目标与 `180 s` 上限） | 保留当前默认，单时段真机健康（待跨时段复测） |
| 模型请求 / 工具上限 | `7` / `6` | C5-4/C5-5 正常闭环与 C5-11 回环争用均通过 | 保留候选默认值 |
| 单 SSE 事件 / 整轮 SSE | `64 KiB` / `2 MiB` | C5-1 完整输出 `719 B`；离线已测 1 MiB 长流与超限拒绝 | 保留当前默认，离线与真机均健康 |
| 单工具结果 | `8192 B` / `256` 行 | 合成文件 `6 B`；离线已测边界截断 | 保留当前默认 |
| 外发 `messages` 上限 | `128 KiB` | 离线已测 `trim` / `pinned` 边界裁剪 | 保留当前默认 |
| 单命令超时 | `3 s` | `/usr/bin/wc -c` 均瞬时完成；离线已测 `timeout` 回收 | 保留当前默认 |

## 已知限制与后续建议

1. 本次真机数据为同一时段 5 样本采集（`deepseek-flash` 与 `deepseek-v4-pro`），未覆盖网络高峰时段波动、其他 OpenAI 兼容提供商与真实人工审批停顿分布。
2. 检错对照中，移除末轮保留触发 `reserved` 的意外审查请求，去掉审查扣费触发 `review_spent` 的第 8 请求，忽略目录同步结果使故障用例错误返回成功。恢复保护后均通过。故障注入仅验证错误处理，未模拟断电。
3. 2026-12-28 维护者接受本次单时段结果，保留现有候选预算和默认值。后续跨时段复测，并补充真实人工审批停顿样本。
