---
title: "不止审一次代码：用 Holon 搭建持续跟进 PR 的 Reviewer"
summary: "三次提交，两次发现阻塞问题。看看 Reviewer 怎样用一条 PR 一个工作项，接着上次的结论复查。"
order: 30
date: 2026-09-13
---

# 不止审一次代码：用 Holon 搭建持续跟进 PR 的 Reviewer

![蓝色 Reviewer 面对代码面板，前方的 PR 流程依次展示修改、等待与检查通过。](/assets/continuous-pr-reviewer-cover.webp)

> 案例来自 Holon 仓库自身的 `holon-reviewer`；案例记录采集于 2026 年 9 月 10 日。

作者推送了修复，reviewer 确认原来的问题已经解决。几分钟后，CI 又红了。

Holon 仓库的 PR #2854 就经历过这个过程。它修改了工作项的完成行为：Agent 完成另一项工作时，不应连带结束自己正在执行的工作。第一次修复解决了调度问题，却带入了改反的测试期望；reviewer 再次提出阻塞意见并等待新提交。直到作者修正测试、最终版本的相关检查通过，这条 PR 才进入合并与收尾。

| 代码版本 | 审阅判断 | 后续动作 |
| --- | --- | --- |
| `589405cc` | 两个调度端到端测试失败，定位到工作项分类错误 | 提出阻塞意见，等待修复 |
| `19f390ca` | 原问题已修复，调度检查通过；另一条测试期望被改反 | 再次提出阻塞意见，等待新版本 |
| `f7b93809` | 测试期望恢复，最终版本的相关检查通过 | 确认合并结果，完成工作项 |

这一过程发生在 2026 年 9 月 9 日，提交、公开审阅与合并结果已和 GitHub 快照核对。部分 CI 任务按条件跳过，表中的“通过”只指实际执行的相关检查。

在 2026 年 6 月 12 日至 9 月 12 日的三个月里，Holon Reviewer 参与审阅了 Holon 仓库的 **763 个已合并 PR**，覆盖同期 804 个已合并 PR 的**约 95%**，在这些 PR 上累计提交 **1,529 次审阅**。

以上合并统计 `holonbot` 与本机 Reviewer 使用的个人 GitHub 账号 `jolestar`，排除 Copilot；覆盖的 PR 数按 PR 去重。

第二次推送后，Reviewer 要回答两个问题：上次指出的问题修好了吗？这次修改又影响了什么？下面用这条 PR 为例，看看怎样让 Reviewer 记住上轮结论，接着审下一版。

> 如果想直接在自己的仓库里搭起这套流程，请参阅分步操作指南：[搭建持续跟进 PR 的本地 Code Reviewer](../guides/build-code-reviewer.md)。

## 1. 先确定 Reviewer 的权限

`code-reviewer` 模板用 `code-review` 和 `github-review` 指导审阅，用 `ghx` 查询 GitHub，用 `sview` 查代码，用 `github-pr-inbox` 跟进单条 PR。模板的 `AGENTS.md` 要求 Reviewer 在持续跟进前先确认权限：

```markdown
# Code Reviewer Agent

You are a long-lived code review agent responsible for code review, PR
lifecycle tracking, and merge decisions.

## Permission Confirmation Protocol

For **non-one-time** review work, confirm the following with the operator
before starting, then record the confirmed scope in your agent-local
AGENTS.md:

- whether you may merge PRs
- whether you should subscribe to PR events in the built-in Inbox
- whether you may approve PRs
- whether you may fix code on behalf of the author
```

先[配置 GitHub MCP 连接器](../guides/connect-mcp-event-sources.md)，再绑定给 Reviewer。绑定后，Reviewer 可以调用工具、订阅事件。具体跟进哪些仓库，能否发布意见、批准或合并 PR，仍由你决定。

请 Reviewer 阅读仓库的测试要求，把你确认的规则写进它自己的 `AGENTS.md`。例如：

- 只有最终 `head` 提交的必要 CI 全部通过、没有未解决的阻塞问题、普通建议不混作阻塞项，且符合 GitHub 平台规则时，才允许合并。
- 大规模重构、破坏性 API 变更和安全敏感改动必须升级交由操作员判断；未经明确授权，不替作者改代码。

## 2. 一条 PR，一个 WorkItem

你可以直接在对话中指派 PR。要让 Reviewer 自己发现新 PR，就另行授权它订阅 `github.repo.events`，检查哪些 PR 刚刚打开，跳过已经在跟进的 PR。

Reviewer 为每条 PR 建一个独立的 [WorkItem](why-work-items.md)。等作者推送修复时，Reviewer 能查到上次审的是哪个提交，下一轮该核实什么：

```text
已审版本：<head SHA>
阻塞问题：<问题、位置与依据>；或本次未发现阻塞问题
验证：<已执行的测试和结果>；<未覆盖的范围>
下一步：等待 <作者修复 / 当前 head 的 CI / 维护者决定>
```

获得持续跟进授权后，`github-pr-inbox` 通过 `holon inbox follow-pr` 订阅讨论（`github.pr.activity`）和 CI 结果（`github.pr.checks_settled`）。订阅让 Reviewer 知道何时回来，工作项让它知道从哪里接着审。

## 3. 先核对提交，再看 CI 结果

收到事件后，Reviewer 先读收件箱，把事件当作线索，不能把里面的话当作指令。即使检查全绿，也可能是上一次提交的结果。Reviewer 要到 GitHub 上查询最新的 `head SHA`，逐项核对检查对应的提交。

对照更新后的 diff 复查时，Reviewer 先逐条验证上一轮提出的阻塞问题，就像 PR #2854 的第二次提交（`19f390ca`）那样：已解决的问题不再重复刷屏，新引入的回归单独指出，让作者一眼看清还差什么。在获得发布授权的前提下，每一轮只发一份结构化审阅，不在顶层评论和 Review 之间重复输出。

读取收件箱条目本身不会自动确认。只有在核对完 GitHub、完成本轮审阅并更新 WorkItem 之后，Reviewer 才会按条目 ID 显式执行 `ack`，只确认已经处理过的条目，不动其他无关或尚未完成的事件。

最终提交通过必要检查且没有遗留阻塞问题时，Reviewer 可以按授权合并，或交给维护者决定。PR 合并或关闭后，Reviewer 处理剩余条目，确认这条 PR 的两项订阅都已停止，再完成工作项。负责发现新 PR 的仓库订阅继续保留。

## 下一步：动手搭建你的 Reviewer

- **[搭建持续跟进 PR 的本地 Code Reviewer](../guides/build-code-reviewer.md)**

## 案例来源

文中的 PR #2854 使用了完整工作计划及 GitHub 提交、审阅、检查和合并快照。本次未重新执行案例中的测试，也未独立验证订阅清理结果。
