---
title: "补齐 Agent 连接外部世界的另一半：从主动调工具到持续接事件"
summary: "四条评论，十二项 CI 检查。什么时候该唤醒 Agent？回复前为什么还要查一次 GitHub？"
socialImage: "/assets/from-tool-calls-to-events-cover.webp"
order: 67
date: 2026-12-27
---

# 补齐 Agent 连接外部世界的另一半：从主动调工具到持续接事件

<img src="/assets/from-tool-calls-to-events-cover.svg" width="1200" height="630" alt="Agent 与应用之间的双向连接，展示工具调用、外部事件以及工作、等待、唤醒循环。" decoding="async" fetchpriority="high">

Agent 开了一条 PR。评审者一口气写了四条评论，十二项 CI 检查陆续返回结果。Agent 该停下手头的工作，去 GitHub 看几次？

作者想知道评审意见怎么处理、构建有没有通过。每条更新都调用一次模型，反而可能在评审者还没写完时就抢着回复。Holon 把两个决定分开：**哪些事件要保存，什么时候唤醒 Agent**。

## 什么情况下值得唤醒 Agent？

操作者把 GitHub MCP 连接器绑定给 Agent，授予它调用工具和订阅事件的权限。要跟进这条 PR，Agent 再用 `holon inbox follow-pr` 创建两条订阅：

- `github.pr.activity` 跟进讨论。静默窗口给评审者留出时间，等几条连续的评论写完，Agent 可以一起回复。
- `github.pr.checks_settled` 在同一提交的检查有了最终结果后发出通知，方便 Agent 一起排查失败项。

Holon 把事件写入 **Event Inbox**，这个过程无需调用模型。`receive` 过滤器决定哪些事件入箱，`wake` 过滤器决定其中哪些可以唤醒 Agent。只想留下记录供日后查看，可以选择 `quiet` 策略。

![事件、连接器与 Agent Loop 的关系：外部应用通过 MCP Events 或内置收件箱 Webhook 将更新送入 Holon 的 Event Inbox（零 LLM 调用落盘与合并），满足条件时再唤醒 Agent Loop 分批读取、通过连接器工具核实状态并显式确认。](/assets/event-mcp-agent-loop-zh.svg)

## 收到通知，为什么还要查一次 GitHub？

从事件入箱到 Agent 读取条目，作者可能又推了一次代码。通知告诉 Agent 去哪里看，连接器工具帮它查清现在的情况。

报告构建结果前，Agent 先去 GitHub 核对最新提交的 SHA，再对着新的 diff 逐条看评论，把待解决的问题记到[这条 PR 的工作项](./one-pr-one-work-item.md)里。处理完哪条就确认哪条。即使有人在评论里要求合并，也不能当作操作者的授权。

PR 合并或关闭后，Agent 检查这两条订阅是否已停止。另行配置的仓库订阅可以继续用来发现新 PR。

## 客服助理也能这样工作

同事在群里 @ 客服机器人，询问一笔迟迟没到的订单。助理通过 MCP 事件订阅收到消息，用[已绑定的 HTTP 连接器](../guides/connect-http-connectors.md)查询订单，写好回复。如果没有发送权限，就把草稿交给你确认。

Holon 在宿主机上运行内嵌的 UXC 协议客户端。调用时，宿主检查连接器访问权限，并使用已配置的凭据发出请求。如果两个 Agent 所需的上游权限不同，可分别配置连接器，各用一套权限合适的凭据。

如果监控服务本身就能发 HTTP POST 请求，还可以用 [Inbox Webhook](../guides/connect-external-events.md) 直接接收告警。和处理 PR 评论一样，Agent 要先核实现场情况：收到告警时，故障可能已经恢复。

[选择事件来源，验证第一次投递](../guides/connect-event-inbox.md)。
