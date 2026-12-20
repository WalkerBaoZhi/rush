# Rush 强制独立审查

所有 PR 都需要 CodeArts 审查，包括草稿、纯文档、外部贡献、发布和同步。只允许向 `dev` 和 `main` 合并。
每次更新都核对提交、基线和报告。开发到 `dev` 要求 `Rush CodeArts / dev`，发布到 `main` 要求 `Rush CodeArts / main`。两者都要求 Rush Linux、解决审查线程和维护者手动合并。缺项即停止。禁止用自批、标签、截图或预览代替有效报告。

## 维护者操作

在可信 WSL 环境中，由 Codex 在提交前运行。需要 Python 3.11+、Git、已授权的 GitHub CLI 和本机隔离入口 `~/.local/bin/codearts-review`。只有审查需要这些工具，Rush 本身不依赖它们。入口使用 CodeArts CLI 26.12.5、单独的 auditor、禁用工具、临时 HOME 和 bwrap 隔离。不要在 PR 工作流、仓库文件或日志中放入凭据。用受信任版本的脚本审外部 PR，不执行贡献者的代码或配置来取得审查凭据。

1. 核对任务与回退方法。先本地验证，再将本次任务文件明确加入暂存区。同步基线，选择一个在该 PR 全程唯一且不变的任务名。用私有临时文件记录目标、涉及的调用方、风险、测试命令与结果、盲区和上轮 ID 的处置。文件内容纳入外发预览。
2. 在仓库根目录预览全部分片。获准向 CodeArts 发送相应材料后，按顺序提供预览摘要。预览退出 0 仅代表预览成功。仅发送模式的 0 表示各片通过，1 要求核实缺陷，2 或其他错误阻塞。审查器应把报告按任务写入 `~/.local/state/codearts-review/<任务>.jsonl`，每行包含 round、packet（材料 SHA-256）、request（请求 SHA-256）、verdict、reason 和 findings。脚本按文件拆分，每片含目标基线、整棵候选树与说明。已通过且完全相同的分片用 `skip` 占位。超限、二进制、缺少上下文或疑似凭据时停止，先拆分、移除敏感内容或补证据。
3. CodeArts 只提意见，Codex 逐条复现。先写能在错误版失败的测试，再修全部相关根因、复测。误报给出可复核的反证。使用同一任务更新说明，复核前次 ID、修复增量与直接回归，保留完整候选差异防止遗漏。最多三轮，超限或争议由维护者裁决。服务异常不会放行。将真实漏审及正确对照转成脱敏评估样例，跟踪误报、轮次和合入后回退。
4. 审查通过后提交推送，开 PR 或更新原 PR。用同一份说明核验所有最新记录，确认无待处理问题后发布。只发布提交状态、PR 链接及摘要，原始报告留在本地。PR 已存在时也可以直接审已提交的 HEAD，省略两处 `--staged`。

```sh
git fetch origin dev
python3 -I scripts/review.py dev example "$brief" --staged
python3 -I scripts/review.py dev example "$brief" --staged --send "$digest"
# 提交、推送并创建 PR 后，使用实际编号
python3 -I scripts/review.py dev example "$brief" --publish "$pr"
gh pr checks "$pr" --required
```

GitHub 规则集单独配置在仓库设置中。每个目标分支强制相应状态并要求分支最新，无绕过名单。状态按提交和目标分支生效。绑定材料的是内容树，提交前后树必须一致。换基线或改树就重新审查。即使同一 SHA 另开 PR 复用了 GitHub 状态，仍须核对该 PR 的范围并重新履行审查。状态由可信维护者通过 gh 发布，拥有状态写权限的主体也能写同名状态。维护者须核对发布者、编号与摘要。此机制没有独立 GitHub App 身份证明，也不自动唤醒 WSL。任何失败都不得手填成功。

## 审查标准

- 结合调用契约检查设计、失败路径和测试是否能区分新旧行为。检查 argv 字节、退出码、管道、子进程、信号、终端恢复，重点排查普通命令联网、凭据泄露和越权。单独复核 CI、权限、发布和架构风险。
- 只报本次引入且有证据的实质缺陷。逐项给出 ID、严重度、文件行号、触发条件、证据、影响及回归断言。合并同类问题，区分失败样例和对照组，不重复无关历史问题。零发现也说明盲区。
- 回退工具变更时保留必需检查，使用上一可信审查入口。无法验证则暂停合并。恢复后先用脱敏正反例复测。

依据包括 [Anthropic 的分层审查与收敛](https://claude.dev/blog/solving-code-review-at-anthropic/)、[Google 的测试质量检查](https://google.github.io/eng-practices/review/reviewer/looking-for.html) 和 [Chromium 的模块责任制](https://chromium.googlesource.com/chromium/src/+/main/docs/code_reviews.md)。
