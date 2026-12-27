# D17–D22 Agent 配置 TUI 验收与 DeepSeek 实测 · 2026-12-27

在 Debian WSL2 上，基于 `dev`（`daa62af`）的 `target/release/rush` 完成 **D17 DeepSeek 真机联调**，并汇总已合入 `dev` 的 **D18–D21 离线综合验收**（PR #39）与 **D22 文档核对**。未发送仓库文件，未记录任何密钥、认证头或私有输出。

## D17 DeepSeek 真机实测

经用户确认，Part A 直接使用其现有 `~/.config/rush/config.toml`（v1、`openai-chat`、`api.deepseek.com`、环境变量引用 `RUSH_API_KEY`、`permissions.mode` 为 `auto`）配合全新临时工作目录与合成文件 `test.in`（仅含合成编号），并将 `XDG_STATE_HOME` 重定向至临时目录隔离历史。Part B 使用独立临时 `XDG_CONFIG_HOME` 与配置副本验证写操作及失败回退。全部 15 项场景均通过，无密钥泄露，且用户真实 `~/.config/rush/config.toml` 在 Part A 前后 SHA-256 完全未变。

| 场景 | 模型 | 耗时 | 退出码 | 结果与证据 |
| --- | --- | ---: | ---: | --- |
| A1 `@@status` | `deepseek-flash` | 0.00s | 0 | 脱敏显示配置可用（未验证密钥） |
| A2 `@@models --current` | `deepseek-flash` | 0.00s | 0 | 正确显示当前默认模型 |
| A3 `@@models --capabilities`（初始） | `deepseek-flash` | 0.00s | 0 | 六项能力均为 `未知` |
| A4 `@@models`（`GET /models`） | — | 0.16s | 0 | 返回 `deepseek-flash`、`deepseek-v4-pro` |
| A5 `@@doctor` | `deepseek-flash` | 0.22s | 0 | 列表检查通过，六项能力仍为 `未知` |
| A6 `@@doctor --full` | `deepseek-flash` | 0.85s | 0 | 确认 `yes` 后合成流式推理结束，仅 `聊天`、`流式` 变为 `已验证`，其余 4 项仍为 `未知` |
| A7 `@@models --session deepseek-v4-pro` 与 `--recent` | `deepseek-v4-pro` | 0.47s | 0 | 真实触发 D9 多目标授权复核，回复 `ask` 后临时切换成功，能力严格隔离为 6 项 `未知` |
| A8 `@@models --reset` | `deepseek-flash` | 0.00s | 0 | 恢复默认模型 |
| A9a 交互 `@` 读合成文件（拒绝外发） | `deepseek-flash` | 0.65s | 1 | 外发确认回复 `no` 后中止，无后续外发请求 |
| A9b 交互 `@` 读合成文件（允许外发） | `deepseek-flash` | 1.37s | 0 | 经 1 次外发确认读出合成编号；能力更新为 `聊天`、`流式`、`工具`、`多轮`、`推理` `已验证`，`视觉` 保持 `未知` |
| A10 返回主提示符首条普通命令 `echo AFTER_OK` | — | 0.00s | 0 | 提示符与普通命令恢复正常 |
| B1 `@@onboard`（DeepSeek 预设） | `deepseek-flash` | 0.18s | 0 | 隔离目录保存为 v2，无明文密钥，`@@doctor` 通过 |
| B2a `@@models nonexistent-model-d17` | `deepseek-flash` | 0.18s | 1 | 拒绝未命中模型，未自动切换 |
| B2b `@@models deepseek-v4-pro`（副本迁移） | `deepseek-v4-pro` | 0.20s | 0 | 生成 `0600` 的 v1 备份，原子保存为 v2 并生效 |
| B3 缺失 `RUSH_API_KEY` 回退 | — | 0.00s | 1 | `@@doctor` 失败退出，普通命令 `echo OFFLINE_OK` 退出 `0` |

## D18–D21 离线综合验收汇总（PR #39）

- **D18（双端点同名模型隔离）**：双本机回环端点与不同凭据（文件、环境变量、会话）下，同名模型的授权、六维能力、列表、会话选择与临时凭据互不串用；换端点或凭据引用后旧记录失效；同名切换仍触发 D9 授权复核与自审拒绝。
- **D19（双终端对照与取消恢复）**：覆盖中文宽字符过滤、窄宽缩放、菜单/秘密输入/发现/推理/确认中的 `Esc`（`0`）与 `Ctrl+C`（`130`）、终端属性/前台进程组/`SigIgn`/`SigCgt` 恢复及首条普通命令。
- **D20（故障注入与防泄漏）**：覆盖 401/403、连接拒绝、301/302 禁跟随、损坏/未知字段/权限过宽/符号链接配置、`EINTR`/`ENOSPC` 写入中断与并发冲突，测试假密钥未出现在屏幕、子进程参数、外部命令环境、诊断、工具输出或历史中。
- **D21（可计数端点零请求）**：普通命令、管道、重定向、失败命令、`sudo` 替身、`-c`、脚本、续行（含 `@`/`@@`）、未知/非法管理命令、本地只读查看/菜单/`Tab` 补全请求计数严格为 `0` 且凭据文件 `atime` 不变。
- PR #39 同时修复前台等待 `@@models` / `@@doctor` / `@@doctor --full` 时 `Esc` 取消（统一释放句柄、后台关闭运行时、恢复信号，80ms 窗口区分独立 `Esc` 与转义序列，`EINTR` 重试，`EOF` 恢复终端后停止监听）。

## D22 帮助与文档核对

已逐项核对 `target/release/rush --help`、基础终端 `@@help`、[README.md](../README.md)、[PLAN.MD](../PLAN.MD#8-agent-配置-tui) 与 [进度与待办](progress.md)，以下已开放入口全部一致：`@@`、`@@help`、`@@status`、`@@onboard`、`@@providers`/`@@provider`、`@@connect`/`@@login`、`@@disconnect`/`@@logout`、`@@doctor`/`@@doctor --full`、`@@models`/`@@model`（含 `--recent`、`--capabilities`、`--current`、`--refresh`、`--session`、`--reset`）、`@@permissions`、`@@settings`/`@@config` 及 `Tab` 补全。

## 限制与未验证项

- 本次真机实测仅覆盖 DeepSeek 官方端点（`deepseek-flash` 与 `deepseek-v4-pro`）；Gemini、OpenRouter、Qwen、Kimi、GLM 及自托管 vLLM 仅通过离线回环模拟验证。
- 尚未验证真实桌面内核密钥环、物理登录 Shell/SSH 环境、系统 DNS 长期挂起与多轮视觉输入。
- 未引入尚未排期的 `usage`、`context`、`clear`、`resume` 或磁盘模型列表缓存。
