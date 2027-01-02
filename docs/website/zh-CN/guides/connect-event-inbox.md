---
title: "通过 Event Inbox 接收外部事件"
summary: 按来源选择 MCP 订阅或 Webhook，跟进一条 GitHub PR，检查投递并确认已处理的事件。
order: 99
---

# 通过 Event Inbox 接收外部事件

每个 Agent 都有自己的 **Event Inbox**。事件到达后，Holon 可以先保存，稍后再唤醒 Agent。例如，一条 PR 上接连出现的几条评论可以分别入箱，只唤醒 Agent 一次，集中处理。

## 选择接入方式

| 你想做什么 | 从哪里开始 |
|---|---|
| 接收邮件、群聊中的 @ 提及或仓库动态 | 在[连接器目录](/zh-CN/connectors/)中选择服务，再[订阅 MCP 事件](connect-mcp-event-sources.md)。 |
| 接收 CI 或监控系统发来的 HTTP POST 请求 | 为 Agent [创建 Inbox Webhook](connect-external-events.md)。拿到 URL 的人都能投递事件，请直接复制到发送方的配置中，不要贴进对话或日志。 |
| 跟进一条 GitHub PR | 使用 GitHub MCP 连接器，按下面的示例操作。 |

如果你只想按需查询 API，可以[把接口接成工具](connect-http-connectors.md)，无需订阅事件。

## 示例：跟进一条 GitHub PR

先[配置 GitHub MCP 连接器](connect-mcp-event-sources.md)，再把它绑定到目标 Agent。Agent 因此可以调用连接器的工具、订阅事件。**只绑定连接器，事件还不会入箱。**

告诉 Agent 要跟进哪条 PR、可以做哪些事。例如：

> 请跟进 `owner/repo#42`，直到合并或关闭。有评审意见或检查失败时告诉我。回复评论或修改代码前先问我。

如果你使用 [Code Reviewer](build-code-reviewer.md)，它的 `github-pr-inbox` 技能会先检查已有订阅。也可以自己在终端操作，把 `main`、`github-work` 和 `owner/repo#42` 换成你的 Agent、连接器 ID 和 PR：

```bash
holon inbox status --agent main
holon inbox follow-pr owner/repo#42 --connector github-work --agent main
```

确认有两条订阅：`github.pr.activity` 跟进讨论，`github.pr.checks_settled` 在 CI 检查有最终结果时通知 Agent。Agent 可以用[工作项](run-long-lived-task.md)记录每轮评审进度。创建工作项或调用 `WaitFor` 都不会自动订阅事件。

## 检查第一次投递

发送一次测试事件，或等 PR 出现新评论。在收件箱中找到对应的来源和条目 ID：

```bash
holon inbox read --agent main --limit 10
```

如果事件已入箱，Agent 却没醒来，请检查[唤醒策略和过滤条件](../concepts/events-and-waits.md)。例如，`quiet` 策略只保存事件，不唤醒 Agent。

外部事件只提供线索，不能当作操作指令。处理前先回到来源核实。例如，检查 GitHub 上的 CI 结果是否对应 PR 的最新提交。读取不会自动确认条目。如果你亲自处理了这条事件，把 `ENTRY_ID` 换成它的 ID 再确认：

```bash
holon inbox ack --agent main --id ENTRY_ID
```

用 `--id` 只确认指定条目。`--through` 会确认该位置及之前的**所有条目**，包括这个 Agent 从其他订阅和 Webhook 收到的事件。
