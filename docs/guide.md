# Rush 用户参考手册

本文档提供 Rush `0.8.0` 的完整配置格式、凭据后端、权限边界、交互管理命令、编辑快捷键与构建验证说明。产品概览与快速上手见[项目首页](../README.md)。

## 模型配置

默认读取 `$XDG_CONFIG_HOME/rush/config.toml`。若 `XDG_CONFIG_HOME` 未设置或不是绝对路径，则回退为 `$HOME/.config/rush/config.toml`。Rush 不会搜索当前项目目录，也不会读取编辑器配置。

配置文件必须是 **不超过 64 KiB 的 UTF-8 普通文件**，且配置文件及所在 `rush` 目录必须归当前用户所有，不允许组或其他用户写入；路径逐层检查，拒绝符号链接与 `..`。

### v1 单提供商配置

无版本号的 v1 支持以下四个字段及可选的 `[permissions]` 表，`provider` 仅限 `openai-chat`：

```toml
provider = "openai-chat"
model = "deepseek-flash"
base_url = "https://api.deepseek.com"
api_key_env = "DEEPSEEK_API_KEY"
```

- 请求路径在 `base_url` 末尾补齐一次 `/chat/completions`，使用单候选 SSE 流，要求正常 `stop` 或工具轮 `tool_calls` 及 `[DONE]`。
- 工具任务需要支持 OpenAI Chat Completions 函数调用。不跟随重定向、不自动重试、不使用环境代理；HTTPS 使用内置 WebPKI 根证书。
- 只有显式字面回环 IP（如 `127.0.0.1` 或 `[::1]`）允许 HTTP 和省略密钥；其他地址强制 HTTPS 与有效凭据引用。地址不得含凭据、查询或片段。
- `api_key_env` 填写环境变量名，指定后必须能读取到非空且仅含可见 ASCII 字符的值。切勿把明文密钥写入 TOML 或任务文本。

### 多提供商配置

同一路径支持 `version = 2`。使用 v2 时请替换整个 v1 配置并在末尾保留已有 `[permissions]` 表及子表（普通只读操作不会自动改写文件；首次通过 `@@onboard`、`@@models` 等写入旧配置时会生成 `0600` 权限的 `config.toml.v1.*.bak` 原文备份）。

```toml
version = 2

[agent]
provider = "deepseek"
model = "deepseek-flash"

[providers.deepseek]
protocol = "openai-chat"
base_url = "https://api.deepseek.com"
api_key_env = "DEEPSEEK_API_KEY"

[providers.local]
protocol = "openai-chat"
base_url = "http://127.0.0.1:18080/v1"
```

实例名限 1–64 个 ASCII 字母、数字、下划线或连字符，每个实例均须通过协议、地址与凭据引用校验；仅在发起请求时读取选中实例的凭据。

v2 可用 `credential` 代替 `api_key_env`（两者互斥）。引用格式为 `后端名:32位小写十六进制编号`，编号由保存向导随机生成，切勿手动填入密钥：

- `file`：仅供显式选择。明文文件与 `config.toml` 同目录，名为 `credential-实例名-编号`，须归当前用户所有且权限为 `0600`，内容为 1–1024 字节可见 ASCII，不含换行。
- `keyring`：使用 Linux 内核用户密钥环，重启后须重新配置。无桌面会话或内核拒绝访问时，`auto` 提示另选存储方式，绝不自动降级为明文文件。
- `session`：仅在创建它的 Shell 会话内存中有效（`mlock` / `MADV_DONTDUMP` / `MADV_WIPEONFORK`），前台任务经专用匿名管道读取。另行启动的 Rush 无法访问。

## 权限与安全边界

| 模式 | 行为 | 适用范围 |
| --- | --- | --- |
| `ask`（默认） | 写入、运行命令与工具结果外发均逐项人工确认 | 启动目录内点名文件与固定安全命令 |
| `auto` | 按用户配置匹配工作区、端点、模型、命令与外发范围 | 精确规则内自动放行，未命中项仍询问，拒绝优先 |
| `full` | 经风险确认后任务内不再逐项询问 | 当前系统账户可达的跨目录文件、任意绝对路径程序、联网与外发 |

- 命令行单次覆盖（如 `rush --permissions ask -a '阅读 ./test.in'`）优先于用户配置；交互行首 `@` 默认从 `auto` 开始，可用 `Shift+Tab` 轮换本次模式。配置样例见 [examples/config.toml](../examples/config.toml)，完整规则见 [PLAN.MD §6](../PLAN.MD#6-三种权限模式)。
- 受限模式（`ask` / `auto`）拒绝隐藏路径、上级目录、符号链接、硬链接、跨挂载点、特殊文件与已识别敏感数据。单文件上限 `8192` 字节、`256` 行；文本替换仅在读取后替换唯一匹配。
- 人工审批仅从前台控制终端读取，按提示输入 `yes 动作号 随机码`，直接回车默认拒绝，预览上限 `2048` 字节。获准内容会在同一任务后续请求中重发。
- **预算与上下文上限**：每个显式任务总时限 `180s`，连接 `10s`、空闲 `30s`、单条受控命令 `3s`、单次人工审批 `60s`；审批计入总时长，各步骤受剩余总时长约束。单次最多 `6` 次工具调用、`7` 次模型请求（含独立审查模型）。
- **流与上下文保护**：单 SSE 事件最多 `64 KiB`，整轮响应最多 `2 MiB`；单次工具结果最多 `8192` 字节、`256` 行；命令 `stdout`/`stderr` 各保留至多 `2048` 字节（超限以 `[truncated]` 代替）。每次发送的 `messages` 最多 `128 KiB`，保留系统指令、任务、最新调用组及涉及写入/命令的组，从最旧只读组开始整组淘汰；仍超限则停止且不发送请求。
- **提交点与异常报告**：输出管道关闭（`EPIPE`）时停止任务并返回 `1`。非正常结束时向 `stderr` 输出简洁脱敏的六类动作事实清单（提议、拒绝、已执行、已验证、未验证、失败），区分“原文件未改 / 已替换 / 已替换但核验未通过或持久性未知”。**取消不会回滚已提交的文件修改。**
- **退出码**：正常完成 `0`，配置/请求/协议/工具/验证/拒绝/超预算 `1`，用法或语法错误 `2`，超时 `124`，无法执行 `126`，找不到程序 `127`，`Ctrl+C` 中断 `130`。

## 交互管理命令

所有 `@@` 管理命令仅在交互主提示符精确识别，不展开变量/重定向，不写入命令历史，且不影响普通 Shell 命令零模型调用。

### 初始化或编辑提供商

输入 `@@onboard`（增强终端也可从裸 `@@` 菜单进入）。Esc / Ctrl+D 取消返回 `0`，Ctrl+C 中断返回 `130`。

1. 选择 DeepSeek 预设、自定义 OpenAI Chat Completions 服务或编辑已有实例（DeepSeek 默认 `https://api.deepseek.com`）。
2. 选择环境变量引用、`auto`、系统密钥环、独立 `0600` 文件或会话临时凭据。编辑时可保留原引用；会话凭据绑定端点。
3. 核对目标后输入 `yes` 发起一次 `GET /models` 列表发现（不推理），选择默认模型（空/不完整/接口不支持时可手填并确认）。
4. 若存在自动审批规则则按提示复核新目标，最后输入 `yes` 保存并清除本会话临时模型覆盖。

### 设置与本地化

输入 `@@settings` 或别名 `@@config`。基础终端显示摘要，增强终端打开菜单；`@@settings show` 在两种终端均显示当前值、生效语言、Locale 与颜色状态。

| 命令示例 | 可选值（首项为默认） |
| --- | --- |
| `@@settings set language en` | `auto`、`zh-CN`、`en` |
| `@@config set theme plain` | `default`、`plain` |
| `@@settings set show_model false` | `true`、`false` |
| `@@settings set show_provider false` | `true`、`false` |
| `@@settings set credentials.store env` | `auto`、`env`、`keyring`、`file`、`session` |

`auto` 语言依次读取 `LC_ALL`、`LC_MESSAGES`、`LANG` 中首个非空值（`en` 开头使用英文，其余使用简体中文；模式名固定英文）。`plain` 或 `NO_COLOR` 关闭颜色。`@@settings reset` 恢复五项默认值；写入需前台控制终端与小写 `yes` 确认，全程离线完成。

### 离线审核与撤销权限

输入 `@@permissions`（全程离线，不读取凭据或探测密钥环）：

| 命令 | 行为 |
| --- | --- |
| `@@permissions show` | 查看默认模式、当前目标及来源、工作区匹配、允许/拒绝项、审查器摘要、信任记录与 `full` 确认标记 |
| `@@permissions mode ask` | 将持久默认改为人工审批 |
| `@@permissions mode auto` | 展示已有规则后切换；缺少规则时拒绝，不新增信任 |
| `@@permissions mode full` | 须在 30 秒内输入完整随机挑战码；下次默认模式执行仍须独立确认 |
| `@@permissions revoke [all\|实例名]` | 撤销自动审批信任记录（保留规则；单实例撤销保留其他实例授权与覆盖） |
| `@@permissions reset-full` | 清除持久 `full` 确认标记，保留默认模式 |

### 检查当前连接

| 命令 | 行为 |
| --- | --- |
| `@@status` | 离线显示配置摘要、来源、人工审批限制、提供商数量与当前目标六维能力状态（配置不可用仍返回 `0`） |
| `@@doctor` | 联网检查配置、凭据与一次 `GET /models`（不推理，不将能力标为已验证） |
| `@@doctor --full` | 另经小写 `yes` 确认费用后发送一次无工具合成流式推理（验证聊天与流式两项） |

前台等待 `@@models` 列表、`@@doctor` 或 `@@doctor --full` 时，按 `Esc` 取消等待并返回 `0`（已发请求仍可能计费），按 `Ctrl+C` 中断返回 `130`。

### 连接与解除认证

- `@@connect [实例]`（别名 `@@login`）：新增连接并设为默认，或轮换已有实例认证（固定原地址与协议，重连时复核适用的自动审批规则）。
- `@@disconnect [实例]`（别名 `@@logout`）：全程离线。确认后删除受管凭据值并保留失效引用以阻止后续请求；环境变量始终保留，远程地址拒绝移除环境变量引用。

### 管理已有提供商

- `@@providers`（别名 `@@provider`）：本地浏览实例（不读取凭据）。
- `@@providers show 实例`：本地查看协议、端点、认证方式及默认/覆盖标记。
- `@@providers use 实例 [模型ID]`：联网校验并设为默认（指定 `vendor/model` 时按完整模型 ID 精确校验）。
- `@@providers remove 实例`：前台确认后删除非默认、非唯一实例，并清理其受管凭据与该实例信任记录。

### 在主提示符切换模型

`@@model` 与 `@@models` 完全等价：

| 输入 | 效果 |
| --- | --- |
| `@@models` / `@@models --refresh` | 联网刷新。置顶当前模型，其次显示当前提供商最近使用模型，其余按返回顺序去重。增强终端可过滤选择保存 |
| `@@models remote/fixture` | 精确校验并持久切换，清除临时覆盖；首次迁移 v1 自动生成 `0600` 备份 |
| `@@models --session fixture` | 仅覆盖当前 Shell 会话的后续 `@` 任务 |
| `@@models --current` | 离线查看生效提供商、模型、临时覆盖、人工审批限制与能力概览 |
| `@@models --recent` | 离线查看本会话最近 10 个不同目标；增强终端选其他目标时仍走单次在线校验与 D9 授权复核 |
| `@@models --capabilities` | 离线查看当前目标的六项能力（聊天、流式、工具、多轮、视觉、推理：`已验证` / `不支持` / `未知`） |
| `@@models --reset` | 离线清除临时覆盖 |

**列表可见不代表工具可用。** 能力默认全未知，仅在当前会话获实测证据后更新，且按“实例 + 协议 + 端点原文 + 认证引用 + 模型 ID”严格隔离不串用，不落盘、不入历史。

## 交互编辑

当交互输入有控制终端、`stderr` 为终端且 `TERM` 非空并非 `dumb` 时启用单行编辑器：

| 按键 | 操作 |
| --- | --- |
| `Shift+Tab` | 在行首 `@` 任务中循环切换 `AUTO → ASK → FULL → AUTO` |
| `↑` / `↓` | 浏览历史，回到最新位置时恢复草稿 |
| `←` / `→`、`Home` / `End` | 移动光标，`Ctrl+A` / `Ctrl+E` 跳至行首或行尾 |
| `Backspace` / `Delete` | 删除光标前或光标处的字符 |
| `Ctrl+U` / `Ctrl+K` | 删除光标前或光标后的内容 |
| `Tab` | 行尾补全命令、路径，或在 `@@` 管理模式本地补全命令/子命令/实例与会话内已发现模型（零联网、不读凭据） |

可选配置文件 `$XDG_CONFIG_HOME/rush/config`（默认 `~/.config/rush/config`）：

```ini
history=memory
completion=true
highlight=true
```

- `history` 可选 `memory`（默认）、`off` 或 `file`（私有 `0600` 明文文件 `$XDG_STATE_HOME/rush/history`，上限 500 条）。
- 含敏感内容的命令请在行首加空格（跳过历史记录）；`@` 与 `@@` 输入不会写入历史。
- `completion=false` 可同时关闭 Shell 与 `@@` 管理命令补全；`NO_COLOR` 关闭终端颜色。

## 作业控制

- `sleep 30 &`：单条命令或管道末尾加 `&` 启动后台作业。
- `jobs`：查看编号、程序名与状态（`Running` / `Stopped` / `Done`）。
- `fg [%编号]` / `bg [%编号]`：切回前台或后台继续，省略编号选最大活动作业。
- `Ctrl+C` 中断前台作业或清空输入，`Ctrl+Z` 挂起前台作业。
- 退出 Rush（含 `-c`）时会终止仍由该会话管理的作业。

## 支持的 Shell 语法

交互输入、重定向 stdin 和 `-c` 都在完整换行处执行。引号未闭合、反斜杠续行或末尾的 `|`、`&&`、`||` 会等待下一行。未完成就遇到 EOF 返回 2。词首未引用且未转义的 `#` 注释到物理行末，`a#b` 保留原样。

分号的优先级最低，可在末尾使用一次。`rush -c 'false; echo $?'` 先运行内置 false，再通过 PATH 查找 echo。整单元先校验，`pwd >out; ; pwd` 返回 2，既不创建也不截断 out。先前完成的单元保留结果。语法错误后交互模式重新提示，非交互模式停止。

续行时 Ctrl+C 丢弃整个单元。前台作业因 SIGINT 中断时状态为 130，主动退出 130 仍按普通状态参与短路。中断或停止跳过本单元剩余命令，停止作业可用 `jobs` 查看。仅交互主提示符首行识别 `@@` 和 `@`。为避免普通命令读取 Agent 配置，增强提示符启动时使用 Shell 高亮设置，进入 Agent 时读取主题，管理操作后更新提示符主题。

- **参数与变量**：单引号、双引号、反斜杠转义与相邻片段拼接；支持 `$NAME`、`${NAME}`、`$PWD`、`$?` 和 `$$`（单引号内不展开）。
- **管道与逻辑**：`|` 优先于左结合的 `&&` 与 `||`，管道状态取末段，短路跳过分支不打开重定向。
- **重定向**：`<`、`>`、`>>`、`2>`、`2>>`、`2>&1`、`1>&2`，先接管道再从左到右应用。
- **内置命令**：`cd [目录]`、`cd -`、`true`、`false`、`:`、`pwd`、`exit [0-255]`、`jobs`、`fg`、`bg`、`export`、`unset`。
- **暂不支持**：命令替换、通配符、here-document 与完整脚本兼容性。

## 会话环境

未引用的 `~` 和 `~/` 可用于词首、重定向目标和赋值开头，包括 `export DIR=~/work`。HOME 中的空格、换行和星号都保留在同一字段中。HOME 为空或缺失时保留原文。引号、转义、`~user` 和 `PATH=~/bin:~/tools` 中第二个波浪号均不展开。

`cd` 读取 HOME，`cd -` 读取 OLDPWD 并输出新物理路径。对应变量缺失或为空时返回 1。普通 `cd` 成功后刷新导出快照，保留 Agent 会话状态和凭据授权。若原目录已删除或无法读取其物理路径，仍可切到有效目录，OLDPWD 保持原值。能读取原路径时，OLDPWD 记录原物理目录，可用 `export OLDPWD` 让外部程序读取。重定向打开失败时不会切换。若切换后输出失败，目录仍已改变，命令返回 1 并给出诊断。

`true` 和 `:` 返回 0，`false` 返回 1。三者忽略展开后的普通参数，照常处理前缀赋值和重定向，PATH 为空也可用。

在提示符、stdin 或 `-c` 中输入 `A=one B=$A`，两个会话变量的值都是 one。赋值从左到右展开，右侧不拆字段。`A=` 保留空值，`unset A` 同时删除值与导出标记。名称仅允许 ASCII 字母、数字和下划线，首字符不能是数字。PWD 为实际物理目录，不可更改或删除。OLDPWD 可删除，不能赋值。

`export A` 只标记导出，未赋值时外部程序看不到 A。`export B="two words"` 同时赋值和导出。赋值的名称和等号要直接写在源码中。`export` 单独使用按字节序列出名称，不显示值。非法名称和只读操作返回 2，整组变量修改不生效。

`A=old; A=new /usr/bin/printenv A; /bin/echo "$A"` 依次输出 new 和 old。前缀只供本次命令查找、内置读取和外部环境使用。普通参数与重定向目标读取旧值。`HOME=/tmp cd` 改变目录但保留原 HOME。管道与后台内置不修改父会话。命令补全和查找使用会话 PATH，缺失时使用 `/bin:/usr/bin`，空段代表当前目录。直接 argv 不解析赋值。

**导出的值和临时覆盖对用户启动的程序可见。** 请勿把私有凭据写入命令行。含等号或 alias 字样的整个单元跳过历史。导出的 HOME、XDG_CONFIG_HOME 或 XDG_STATE_HOME 改变后，停止写入原历史文件，不把旧记录迁移到新目录。

持久导出值发生变化时，Rush 清除旧授权、临时凭据、模型选择和最近记录，终止仍在作业表中的内部任务。即使改回原值也不会恢复这些状态。历史路径改变后，下一次提示符使用新目录的历史，旧记录不会写入新目录。局部变量和命令前缀不会改变会话配置。

普通赋值不读取 Agent 配置。下一次显式操作按导出快照重新核验，配置无效时拒绝使用旧值。出于保守考虑，即使改变的是无关导出值，此后每次使用凭据也会检查授权。主模型和审批模型分别确认，请核对脱敏目标。主模型确认限时 60 秒，无审批通道或拒绝时不会向目标发送凭据。

## 从源码构建与测试

构建需 Linux、稳定版 Rust（2024 edition）、C 编译器与归档工具（Debian 可安装 `build-essential`）。依赖缓存后可追加 `--offline` 离线构建与测试：

```sh
cargo build --locked --release
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
```

集成测试依赖 Linux `procfs`、伪终端（PTY）、Python 3.11+、OpenSSL、回环随机端口、`/bin/sh`、`openat2`、`flistxattr`、`close_range(CLOEXEC)`、`waitid`、`memfd_create` 与 GNU coreutils，详见 [AGENTS.md §4](../AGENTS.md#4-按环境选择命令)。
