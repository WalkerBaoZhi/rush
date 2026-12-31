# Rush 1.0.0 离线验收 · 2026-12-31

Debian WSL2，Linux 6.18.58.1-microsoft-standard-WSL2 x86_64，Rust/Cargo 1.100.1。基线 `16711ca` 的 debug 二进制执行 `rush -l -c 'echo ok'` 报选项错误，状态 2。修改后只输出 ok，状态 0。以下数据来自本地工作区。

## V1-1 启动与资源

在仓库根执行，需 Linux、Python 3.11+、Bash、控制 PTY、procfs、inotify 和本机回环。

```sh
cargo build --offline --locked --workspace --release
timeout 120 /usr/bin/python3 -u tests/readiness.py target/release/rush
```

[验收脚本](../tests/readiness.py)逐组运行 30 次，以 perf_counter_ns 测量从创建进程到回收的墙钟时间，包含 Python 调度、管道或 PTY 开销。单位 ms，未清空系统缓存，无跨机器性能承诺。

| 入口 | 最小 | 中位 | 最大 |
| --- | ---: | ---: | ---: |
| `-- /bin/true` | 0.732 | 0.797 | 0.933 |
| `-c ':'` | 0.489 | 0.594 | 0.734 |
| `-c 'echo ok'` | 0.974 | 1.046 | 1.201 |
| TERM=dumb 控制 PTY 首提示后 Ctrl+D | 1.348 | 1.483 | 1.865 |
| 损坏 config.toml，`-- /bin/true` | 0.701 | 0.797 | 1.259 |

同一个登录 PTY 内循环 200 次。每轮运行 true、变量赋值、参数默认值展开、if、本地函数管道、命令替换、错误语法及状态 2 恢复、后台 true 和 jobs。首提示与循环结束时 /proc/PID/fd 均为 5。每轮回收后 /proc/PID/task/PID/children 为空，无残留僵尸。VmRSS 从 3828 增至 4584 kB（+756 kB）。两个采样点无法区分分配器留存与持续增长，也未测数日运行。

## 脚本边界矩阵

| 范围 | 离线结果与证据 |
| --- | --- |
| 引号、转义、变量、参数、顺序重定向、管道、短路、分号与注释 | [Shell 测试](../tests/shell.rs) 中 dash 对照与固定输出断言通过 |
| 前后台作业、挂起恢复、if、显式 in 的 for、while、until、复合管道与后台块 | controlling_terminal_and_jobs、loop_control、background_blocks 及 PTY 压测通过 |
| 有界 glob、受限 alias、命令替换、离线函数 | [glob](../tests/glob/mod.rs)、alias_snapshot、[替换](../tests/substitution.py)、[本地函数](../tests/local_functions.py) 通过 |
| `$1`、`$@`、`$*`、`$#`、省略 in 的 for、`f(){ :; }`、子 Shell、命令组、case、here-doc | login_and_script_boundaries 逐项返回 2，有诊断，无 stdout，前置重定向未创建 marker |
| 算术展开、反引号、独立 ** 段、花括号展开、裸命令 eval、source、点命令 | 同一回归逐项通过。旧版 eval/source 返回 127，点命令 126，递归 glob 和花括号可能在前置命令执行后才失败 |

语法检查以完整解析单元为界。已完成的前一行不会回滚。仅覆盖所列 POSIX 子集，动态生成的程序名仍按命令查找处理。

## V1-2 隔离登录与恢复

- 临时 HOME、XDG 配置与状态目录，PATH 限为 /bin。控制 PTY 经 Bash 禁用启动脚本后执行 `exec -a -rush`。用户 .profile 和 .bashrc 标记均未触发。代码未增加任何系统 profile 加载路径。
- 模拟 sshd 设置 argv[0] 为 rush、-rush、-/usr/local/bin/rush，各自搭配无选项、-l、--login。stdin 正常退出，-c 精确得到 stdout 的 out、stderr 的 err（各一行）和状态 37，无提示符。非法组合及强制执行名为 -l 的程序见集成测试。
- 无控制终端、缺 HOME、不可遍历 HOME、损坏 config.toml、functions.toml 和编辑器 config，及 xterm、缺 TERM 的控制 PTY 分组测试。普通与登录入口均可 cd、调用 /bin/sh、退出。未提供真实密钥。只读 bwrap 挂载根目录、清空环境、仅设置 PATH、隔离网络后 `rush -l -c 'echo ok'` 通过。
- 合成配置与文件凭据分别监听 IN_OPEN 和 IN_ACCESS，单独扣除夹具写配置的打开事件。普通流程无事件，回环监听无连接。显式 -a 正对照观察到两文件访问、带假凭据的请求，模拟 HTTP 400，输出未见假凭据。
- 沙箱内 socket 返回 EPERM，首次单测 5 项失败。沙箱外离线锁定全测通过（114 单元、87 集成、4 忽略），审查脚本 9 项、fmt、Clippy 拒绝警告、release 构建通过。

## V1-3 发布范围

历史证据见 [C5 真机](c5-live-verification-2026-12-27.md)、[R1–R4 融合与真机](v09-fusion-verification-2026-12-30.md)。本轮未访问真实模型或外网，未执行 chsh、真实隔离账户登录、PAM 或 sshd 远程连接。维护者可在目标机保留救援终端，用专用账户复核登录、远程命令和回退后再判断部署。版本与[更新日志](../CHANGELOG.md)仅作准备，未发布。
