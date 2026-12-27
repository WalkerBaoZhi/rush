# 参与 Rush 开发

## 分支规则

只保留两条长期分支。GitHub 默认展示 `main`，开发时请显式选择 `dev`。

| 分支 | 用途 | 合入方式 |
| --- | --- | --- |
| `dev` | 集成开发改动，保持 CI 通过 | 短期分支提 PR，使用 Squash merge，一个 PR 一个提交 |
| `main` | 保存发布节点 | 仅接受本仓库 `dev` 的发布 PR，使用 Merge commit |

- 从最新 `dev` 创建 `feat/<slug>`、`fix`、`docs/<slug>` 或 `chore/<slug>`，所有 DEBUG 修复统一在新建的 `fix` 分支进行。主仓库目录保持干净 `dev` 仅做 `--ff-only` 快进同步，所有开发与修复在独立持久化 worktree（`../rush-wt/<slug>`，避免放在 `/tmp`）进行；一个 PR 解决一个问题。短期分支目标在三天内合并，超期每天同步 `dev`，合并后立即清理对应 worktree 和短期分支。
- 协作者在自己的 fork 开发，向主库 `dev` 提 PR。维护者可在主库开分支。禁止直推两个长期分支，禁止删除或强推 `dev` 和 `main`。
- 发布后通过受审查的同步 PR 将 `main` 的合并历史带回 `dev`，仅此同步采用 Merge commit 保留祖先关系。禁止用强推同步。

维护者使用主库远程 `origin`，协作者将下面的 `fetch` 来源和分支起点替换为主库 `upstream` 和 `upstream/dev`，推送目标仍为自己的 `origin`。

```sh
git fetch origin dev
git switch --no-track -c fix origin/dev
# 修改、验证、提交后
git push -u origin fix
```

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

一次提交围绕一个可独立审查和回退的改动。修复作业控制时，把修复、回归测试和相关文档一起提交。无关的编辑器重构另开 PR。PR 标题概括整体效果，开发 PR 使用 Squash merge 时，沿用该标题作为合并提交标题。

## 提交前检查

1. 用 `git status --short --branch` 核对分支和改动。按文件或用 `git add -p` 暂存相关内容，保留其他工作。
2. 按下节验证代码改动，并按[文档同步清单](AGENTS.md#6-同一变更内同步更新)更新相关说明。仅改文档时校对内容、链接、章节引用和命令即可。
3. 用 `git diff --cached` 逐项检查暂存内容，包括新增文件，排除凭据、私有配置、构建产物和无关改动。运行 `git diff --check` 和 `git diff --cached --check`。

## 本地验证

使用 Linux、稳定版 Rust、C 编译器和归档工具（Debian 可安装 `build-essential`）。B6 测试还需 Python 的 os.memfd_create。B5 命令测试需要 close_range(CLOEXEC)、waitid 和子进程托管支持。B3/B4 文件测试要求内核允许 openat2 和 flistxattr 并可访问 /proc/self/fd 和 /dev/null。集成测试依赖 PTY、procfs、Python 3、OpenSSL、回环随机端口、/bin/sh 和 GNU coreutils，详见 [环境检查](AGENTS.md#4-按环境选择命令)。先复现缺陷，再补回归测试。

```sh
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
cargo build --locked --workspace --release
```

测试只用临时目录、模拟端点和替身程序。不要修改登录 Shell、真实系统配置或提交凭据。

## 审查与返修

所有 PR（含草稿、纯文档、外部贡献和发布）一律执行 [CodeArts 独立审查](REVIEW.md)。当前执行或编排 Agent（如 Antigravity 或 Codex）在可信 WSL 中自动发起审查并返修，外部贡献由维护者组织审查。记录结论、误报反证和剩余风险，未完成时由维护者裁决。两个长期分支均强制 Rush Linux，CodeArts 状态仅供参考。禁止伪造结果。

按分支规则选择目标，填写验证证据与风险。CI 覆盖两个长期分支的推送和 PR，并在发布 PR 中核对来源仓库和分支。团队 PR 每次推送都会触发 Codex 复审。外部贡献由维护者审阅。绿色构建不能证明 AI 已审完。

按最新提交核对检查结果和审查线程。确认缺陷后在原分支修复并复测，误报附上依据。未收到审查结果时由维护者检查设置，必要时评论 `@codex review`。至少一名维护者审查、CI 全部通过且阻塞问题解决后，由维护者手动合并。
