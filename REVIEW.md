# Rush 开发阶段独立审查

所有 PR（含草稿、文档、外部贡献、发布与同步）均执行开发阶段审查。当前执行或编排 Agent（如 Antigravity 或 Codex）在提交前、每次独立复核及每轮返修复审时均调用只读 CodeArts，按下述流程验证意见并返修。外部贡献由维护者在可信环境中发起。GitHub 不会自动启动本机 WSL。

合并到 `dev` 或 `main` 必须通过最新提交的 Rush Linux，保持分支最新，解决审查线程，经维护者复核后手动合并。CodeArts 状态仅供参考。若 CodeArts 审查失败、报告格式无效、超时或出现上游异常，必须重新发送审查直至获得正常审查结果（clean 或 findings）并向维护者展示审查结果，不得跳过；仅在缺少凭据、疑似凭据拦截或上游服务持续不可用时停止并向维护者报告。已确认的阻塞缺陷须先修复，尤其是越权或泄露风险。

## 维护者操作

在可信 WSL 环境中，由当前执行或编排 Agent（如 Antigravity 或 Codex）在提交前运行。需要 Python 3.11+、Git、已授权的 GitHub CLI 和本机隔离入口 `~/.local/bin/codearts-review`。只有审查需要这些工具，Rush 本身不依赖它们。入口使用 CodeArts CLI 26.12.5、单独的 auditor、禁用工具、临时 HOME 和 bwrap 隔离。不要在 PR 工作流、仓库文件或日志中放入凭据。用受信任版本的脚本审外部 PR，不执行贡献者的代码或配置来取得审查凭据。

1. 核对任务与回退方法。先本地验证，再将本次任务文件明确加入暂存区。同步基线，选择一个在该 PR 全程唯一且不变的任务名。用私有临时文件记录目标、涉及的调用方、风险、测试命令与结果、盲区和上轮 ID 的处置。文件内容纳入外发预览。
2. 在仓库根目录预览全部分片。已有授权覆盖目标与材料时直接继续，禁止发送真实凭据和无关私有内容。获准向 CodeArts 发送相应材料后，按顺序提供预览摘要。预览退出 0 仅代表预览成功。仅发送模式的 0 表示各片通过，1 要求核实缺陷，2 或其他错误表示审查未完成。审查器应把报告按任务写入 `~/.local/state/codearts-review/<任务>.jsonl`，每行包含 round、packet（材料 SHA-256）、request（请求 SHA-256）、verdict、reason 和 findings。每片包含基线与候选树的标识、说明及本片差异。已通过且完全相同的分片用 `skip` 占位。超限、二进制、缺少上下文或疑似凭据时停止，先拆分、移除敏感内容或补证据。
3. CodeArts 只提意见，由执行 Agent（如 Antigravity 分诊后交 Codex，或 Codex 直接）逐条复现。先写能在错误版失败的测试，再修全部相关根因、复测。误报给出可复核的反证。使用同一任务更新说明，复核前次 ID、修复增量与直接回归，保留完整候选差异防止遗漏。最多三轮，超限或争议由维护者裁决。已证伪的意见由执行或编排 Agent 记录反证，无需等待模型改判。服务异常不得记为通过。将真实漏审及正确对照转成脱敏评估样例，跟踪误报、轮次和合入后回退。
4. 提交推送后在 PR 写明受审版本、轮次、结论、处置与盲区。更新后核对最新差异并复审。仅在全部分片均有匹配的 clean 记录且需要展示时才用 `--publish`，其他情况直接保留书面记录。原始报告留在本机。审查已提交的 HEAD 时省略 `--staged`。

```sh
git fetch origin dev
python3 -I scripts/review.py dev example "$brief" --staged
python3 -I scripts/review.py dev example "$brief" --staged --send "$digest"
# 可选，仅为完整通过的报告发布参考状态
python3 -I scripts/review.py dev example "$brief" --publish "$pr"
gh pr checks "$pr" --required
```

GitHub 规则集在仓库设置中独立管理。两个长期分支只要求 Rush Linux 状态。可选状态由拥有写权限的维护者发布，核对 PR 编号、目标、提交与摘要。旧报告不能覆盖新差异。

## 分片与补充材料

差异每片最多 24 KiB。小差异保持 Git 顺序，大差异优先把同名 Rust 模块和测试、Python 脚本和测试放在一起。单文件超限时按完整 hunk 拆分并重复文件头。单个 hunk 或文件头仍超限时，先拆小变更，禁止截断。基线前缀、说明与辅助上下文另占最多 16 KiB，同一差异补充说明不会移动分片边界。候选树变化后逐片核对范围和上轮 ID，不能通过重新分片重置审查次数。

首轮先在 brief 中说明关键调用契约。需补充定义时可重复传入 `--context src/main.rs:1-8` 这类参数，行号两端均包含。只从候选树的 src 或 tests 下读取指定 Rust 普通文件，所有分片共享这些行。预览、发送与可选发布须用相同参数。逐行核对外发范围，禁止把模型给出的路径直接拼入命令。缺少证据时一次补齐必要定义并重新预览。同一任务两次 incomplete 后交维护者评估。

本机 auditor-v2 入口将最终请求限制为 96 KiB。保留默认推理设置，变更推理参数需要重新预览。查看本机任务的 `.attempts.jsonl` 区分 length、超时、格式异常和启动失败。截断先减小负载，异常报告不得通过。正式审查只用已验证的设置。回退时配套恢复仓库脚本与可信本机入口，并重新预览。

## 多 Agent 协作分工

采用“编排 Agent（Antigravity）→ 实现 Agent（Codex）→ 只读审查（CodeArts）”闭环时，按以下边界执行：

1. **Antigravity（总指挥）**：主仓保持干净 `dev` 仅快进同步，开发/修复在独立 worktree（`../rush-wt/<slug>`）进行。先与用户对齐需求并打磨无猜测、无废话、无歧义的文字任务书（目标、功能与行为范围、边界条件、接口契约、安全红线、验收标准与不改项），**不替 Codex 指定代码内具体修改的文件、函数或实现细节**；**首次实现须等用户明确说“下派”后**才调用 `codex exec --approve-for-me -C <worktree>`（`codex-cli 0.179.0` 中该参数已内置 `workspace-write` 沙箱并与 `-s` 互斥）。完成后核对 `git status` 与差异，调用 `scripts/review.py` 触发 CodeArts 审查，最终提交、推送及更新 PR，合并后清理 worktree 与旧分支。
2. **Codex（实现与自测）**：根据已确认任务书**自行阅读源码、判断需修改的代码范围与实现方案**，完成代码修改、补齐能区分新旧行为的回归测试并运行本地 `cargo fmt` / `clippy` / `test`，不做 Git 提交或推送。
3. **CodeArts 审查、核实分诊与超限仲裁**：用户在对话中启动多 Agent 任务即视为授权本次任务脱敏分片外发给 CodeArts（最多 3 轮），自动执行预览后的 `--send`；若遇疑似凭据、二进制或异常，必须立即停止。若 CodeArts 审查失败、报告格式无效或上游异常（退出码 2），必须重新发送审查直至拿到正常审查结果（clean 或 findings），并向用户展示完整审查结果。每轮发现问题（退出码 1）时，先由 Antigravity 或 Claude 核实分诊，**每轮均须在聊天中向用户完整打印该轮查出的全部真缺陷与误报（附反证），并按威胁程度（critical / high / medium）分类**；随后**对确认的 critical / high / medium 级真缺陷**均整理成纯文字返修任务书（写清问题、触发条件、预期行为与回归要求，不替 Codex 指定代码改法），**自动打回 Codex 修复并重复 CodeArts 审查（先补失败测试再修，最多 3 轮）**。超过 3 轮仍有问题或存在争议时，可交由 Claude 做只读仲裁参考并在 PR 记录结论与盲区，最终交由维护者裁决合并。

## 审查标准

- 结合调用契约检查设计、失败路径和测试是否能区分新旧行为。检查 argv 字节、退出码、管道、子进程、信号、终端恢复，重点排查普通命令联网、凭据泄露和越权。单独复核 CI、权限、发布和架构风险。
- 只报本次引入且有证据的实质缺陷。逐项给出 ID、严重度、文件行号、触发条件、证据、影响及回归断言。合并同类问题，区分失败样例和对照组，不重复无关历史问题。零发现也说明盲区。
- 回退工具变更时保留 Linux CI，使用上一可信审查入口。无法验证时记录缺口并交维护者判断。恢复后先用脱敏正反例复测。

依据包括 [Anthropic 的分层审查与收敛](https://claude.dev/blog/solving-code-review-at-anthropic/)、[Google 的测试质量检查](https://google.github.io/eng-practices/review/reviewer/looking-for.html) 和 [Chromium 的模块责任制](https://chromium.googlesource.com/chromium/src/+/main/docs/code_reviews.md)。
