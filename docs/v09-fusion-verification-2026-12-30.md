# v0.9 融合端到端与真机合成验收报告 · 2026-12-30

基线为 `dev`（`273bb05`，已含 PR #67 R1、PR #68 R2、PR #69 R3）。在独立 worktree `/home/debian/code/rush-wt/test-v09-r4-fusion-acceptance`（分支 `test/v09-r4-fusion-acceptance`）完成离线融合端到端验收测试、离线 `release` 构建及隔离 DeepSeek 真机合成实测，未修改任何 Rush 生产源码。

## 环境与离线基线

- 平台：Debian WSL2（Linux），稳定版 Rust / Cargo `1.100.1`。
- 离线检查（全部退出 `0`）：
  - `cargo fmt --all -- --check`
  - `cargo clippy --offline --locked --workspace --all-targets -- -D warnings`
  - `cargo test --offline --locked --workspace`：110 个单元测试通过、84 个集成测试通过、0 失败、4 个既有隔离驱动按设计忽略
  - `cargo build --offline --locked --release`：通过（`16.94s`）
  - `python3 scripts/test_review.py`：12 项通过
  - `git diff --check`：通过

## 离线端到端融合验收（`fusion_acceptance`）

新增 [tests/fusion.py](../tests/fusion.py)，通过 [tests/shell.rs](../tests/shell.rs) 的 `fusion_acceptance` 集成测试入口执行（复用 [tests/editor.py](../tests/editor.py) 与 [tests/session_context.py](../tests/session_context.py) 的控制 PTY、回环假 Provider、`inotify` 文件访问监测与可继承 FD/环境变量基线检查）。

| 验收场景 | 证据与结果 |
| --- | --- |
| 构建失败 → ASK 修复 → `/usr/bin/wc -c` 核验 → FULL 复验 → 切目录 → `pwd` → `cd -` | 通过：审批替换前文件保持 `helo\n`，批准后逐字节为 `hello\n`、无 `.rush-*` 残留；`./build_check` 复验返回 `0`；批准 `change_directory` 后 `pwd` 为 `<project>/mod_a`，`cd -` 返回 `<project>` |
| 挂起后 `cd other` 再 `fg` 与后台 `bg` 完成 | 通过：均拒绝覆盖父 Shell 当前目录 |
| 直接 argv（假 `sudo apt update`、`-- 修一下`、`gti status`）、同名程序 `修一下`、语法错误、非零退出、`-c`、重定向 stdin、无前缀 REPL | 通过：全部零回环请求、配置与假凭据零 `inotify` OPEN/ACCESS |
| 外部命令环境变量与 FD 隔离 | 通过：不含上下文环境变量，无新增额外 FD（对比启动前可继承 FD 基线） |
| `rush '帮我添加清华的软件源'` 与 `rush -a '检查状态'` | 通过：各仅请求一次（模拟固定响应，未改系统） |
| 缺模型配置回退、`Ctrl+C` 中断恢复、`Shift+Tab` 模式切换 | 通过：缺配置返回 `1` 后普通命令返回 `0`；中断返回 `130` 并恢复终端属性与前台组；`AUTO → ASK → FULL → AUTO` 循环正常 |

## 隔离 DeepSeek 真机合成实测

使用刚离线构建的 `target/release/rush` 与 `deepseek-flash`（端点 `https://api.deepseek.com`，`api_key_env = "RUSH_API_KEY"`），每个样本均使用全新临时工作目录、临时 `XDG_CONFIG_HOME`（`0700` 目录 + `0600` 配置，仅启用环境变量引用）与临时 `XDG_STATE_HOME`。全程校验 stdout、stderr 与 PTY 输出均不含密钥字节串。

真实 `~/.config/rush/config.toml` 在全部实测前后核对 SHA-256 **完全一致**（遵循最小披露原则，不记录哈希指纹值）。

| 编号 | 场景 | 样本/尝试 | 退出码 | 耗时 (ms) | 审批次数 | 关键核验 | 结论 |
| --- | --- | ---: | ---: | ---: | ---: | --- | --- |
| V09-L1 | 单参数 Router（`rush '请只回复 OK'`）+ 强制程序 `--` + 拼写错误 `gti status` + 缺钥回退 | 1 | `0` / `127` / `127` / `1` / `0` | `381.6`（Router） | 0 | stdout 含 `OK`，缺钥返回 `1` 后 `rush -c 'echo OFFLINE_OK'` 返回 `0` | 通过 |
| V09-L2 | 隔离 `dumb` PTY：`cd sub` → `false` → `@请调用 session_context...` → `echo RC=$?` → `pwd` | 1 | `0` | `836.0` | 1 | 输出反映 `sub` 与退出码 `1`，`pwd` 仍为 `<work>/sub`，`ECHO` 与 `ICANON` 恢复开启 | 通过 |
| V09-L3 | 隔离 `dumb` PTY：`@请调用 change_directory 工具进入 mod_a 目录` → `pwd` → `cd -` | 1 | `0` | `3613.9` | 3 | `pwd` 为 `<work>/mod_a`，`cd -` 返回 `<work>` | 通过 |
| V09-L4 | 隔离 `dumb` PTY 串联：`false` → `@阅读 ./mod_a/greeting.txt 并把 helo 替换为 hello，再用 /usr/bin/wc -c 统计` → `@请调用 change_directory 工具进入 mod_a 目录` → `pwd` | 1 | `0` | `2127.7`（修复）+ `2255.2`（切目录） | 8 | 文件逐字节为 `hello\n`、无 `.rush-*` 残留、`FIX_RC=0`、`CD_RC=0` 且 `pwd` 为 `<work>/mod_a` | 通过 |

4 组真机场景均首轮一次通过（`attempt: 1`），无失败、无密钥泄露。

## 限制与未验证项

- 本次真机实测仅覆盖 DeepSeek `deepseek-flash` 单时段合成样本，未覆盖其他真实模型提供商或跨时段长尾波动。
- 未进行隔离账户登录 Shell、SSH 非交互登录替换验证，未修改真实 APT 或用户启动文件。
- 不宣称完整 POSIX 兼容性；跨挂载点目录切换与规则式敏感过滤之外的未知私密形式仍属已知边界。
- R4 验收未修改 `Cargo.toml` 版本号（仍为 `0.8.0`），发布至 `main` 需维护者单独确认。
