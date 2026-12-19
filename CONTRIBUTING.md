# 参与 Rush 开发

从最新 main 创建独立分支。一个 PR 解决一个问题，提交信息采用 Conventional Commits 和简体中文描述，例如 `fix(shell): 恢复中断后的终端状态`。不直接推送 main。

## 本地验证

使用 Linux 和稳定版 Rust。集成测试依赖 PTY、procfs、Python 3、/bin/sh 和 GNU coreutils，详见 [环境检查](AGENTS.md#4-按环境选择命令)。先复现缺陷，再补回归测试。

```sh
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
cargo build --locked --workspace --release
```

测试只用临时目录、模拟端点和替身程序。不要修改登录 Shell、真实系统配置或提交凭据。

## 审查与返修

向 main 发起 PR，填写验证证据与风险。团队 PR 每次推送都会触发 Codex 复审。外部贡献由维护者审阅。绿色构建不能证明 AI 已审完。

按最新提交核对检查结果和审查线程。确认缺陷后在原分支修复并复测，误报附上依据。未收到审查结果时由维护者检查设置，必要时评论 `@codex review`。阻塞问题解决后由维护者手动合并。
