# 参与 Rush 开发

从最新 `main` 创建独立分支，例如 `codex/restore-terminal`。一个 PR 解决一个问题，向 `main` 提交审查，不直接推送 `main`。

## 提交规范

提交标题和 PR 标题统一采用 Conventional Commits 格式 `<type>(<scope>): <简体中文描述>`。范围可省略，冒号后留一个空格。

| 类型 | 用途 |
| --- | --- |
| `feat` / `fix` | 新增功能 / 修复缺陷 |
| `refactor` / `perf` | 保持行为不变的重构 / 性能优化 |
| `docs` / `test` / `style` | 仅改文档 / 仅改测试 / 仅调整代码格式 |
| `build` / `ci` / `chore` | 构建或依赖 / 持续集成 / 其他维护 |
| `revert` | 撤销已有提交，正文注明原提交哈希和原因 |

范围用小写英文标明受影响的模块，如 `parser`、`executor`、`jobs`、`editor`、`shell`、`agent`。跨模块且没有明确主范围时可省略。描述写清改了什么、影响什么行为，避免“更新代码”“修复 bug”等笼统表述。

```text
feat(agent): 增加 -a 显式任务入口
fix(jobs): 前台作业中断后将终端控制权交还给 Shell
test(parser): 覆盖引号内的管道符
docs: 统一提交和 PR 标题格式
```

一次提交围绕一个可独立审查和回退的改动。修复作业控制时，把修复、回归测试和相关文档一起提交。无关的编辑器重构另开 PR。PR 标题概括整体效果，若使用 Squash merge，沿用该标题作为合并提交标题。

## 提交前检查

1. 用 `git status --short --branch` 核对分支和改动。按文件或用 `git add -p` 暂存相关内容，保留其他工作。
2. 按下节验证代码改动，并按[文档同步清单](AGENTS.md#6-同一变更内同步更新)更新相关说明。仅改文档时校对内容、链接、章节引用和命令即可。
3. 用 `git diff --cached` 逐项检查暂存内容，包括新增文件，排除凭据、私有配置、构建产物和无关改动。运行 `git diff --check` 和 `git diff --cached --check`。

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
