---
title: 事件、等待与唤醒
summary: 消息、任务结果、定时器、Inbox 事件与等待如何让 Agent 暂停并恢复已授权的工作。
order: 70
aliases:
  - /zh-CN/concepts/external-triggers
  - /zh-CN/concepts/external-triggers.md
---

<a id="external-triggers"></a>
<a id="the-trigger-model"></a>

# 事件、等待与唤醒

事件为运行时提供待处理的输入；等待记录 Agent 在继续工作前预期的外部条件；唤醒则让运行时重新评估或恢复工作。这三者是同一异步工作流中相互独立的环节。

例如，负责修复构建的 Agent 触发了 CI，登记了一个针对该 CI 运行的等待记录，随后暂停执行。通过 Inbox 送达的 CI 事件能够将其唤醒。唤醒后，Agent 仍需核实该次构建的真实状态，以判断最初的目标是否已经达成。

## 工作来源与事实依据

操作者发送的消息可以启动或调整工作；命令执行的结果可以唤醒正在等待测试的工作；定时器到期可以触发周期性检查；外部事件则可以通过 MCP 订阅、内置 Inbox Webhook 或兼容回调通知 Holon 外部发生的状态变动。此外，Agent 也可以自行将后续跟进事项入队。

这些输入会完整保留各自的来源信息。定时器到期不等于人类提出的新需求；Inbox 条目或 Webhook 触发也不能扩大操作者最初设定的范围。调度的紧急程度与指令的授权权威始终相互独立。

## 外部事件接入路径

Holon 通过四类路径接收外部事件：

| 接入路径 | 事件如何进入 Holon | 适用场景 |
|---|---|---|
| MCP 事件订阅 | 运行时宿主针对已绑定的 MCP 连接器（需声明 `io.modelcontextprotocol/events`）运行后台 `stream` 或 `poll` worker，并将事件与远端 checkpoint 原子写入 Agent 的 Inbox。 | 当官方目录包或 MCP 服务器提供结构化事件流、可重放游标及配套工具时的默认选择。 |
| 内置 Inbox Webhook | 外部服务向 Agent 的命名 capability-token Inbox Webhook URL 发送 POST 请求；Holon 持久化缓冲载荷、按投递 ID 去重并按窗口合并唤醒。 | CI 系统、监控告警或自定义服务直接发 HTTP Webhook、且没有 MCP 服务器时的默认选择。 |
| 直接回调（已废弃） | 兼容唤醒路由会转发至 Event Inbox 账本与异步唤醒桥；旧版直接入队与通用 Webhook 路由已下线。 | 仅用于既有集成迁移过渡；新建 HTTP Webhook 集成请改用内置 Inbox Webhook。 |
| 旧版外部 Agent Inbox 服务（`@holon-run/agentinbox`） | 由独立的 Node.js 守护进程托管共享事件源，并向 Holon 发送唤醒信号。 | 仅用于既有外部服务部署；新配置默认使用 Holon 内置 Inbox 配合 MCP 连接器或 Inbox Webhook。 |

MCP 事件订阅依赖操作者注册的连接器实例及显式 Agent 绑定，详见[连接器与访问控制](./connectors-and-access.md)。绑定只授予订阅权限，在显式建立订阅前不会自动投递事件。MCP 订阅和内置 Inbox Webhook 都支持可选的 `receive` 与 `wake` 过滤规则，以及 `coalesced` 或 `quiet` 通知策略。任务级 MCP 订阅还可以按终态生命周期事件或 TTL 到期自动退役，已持久化的活跃订阅会在守护进程重启后自动恢复。

具体配置步骤见[接入 MCP 事件源与工具](../guides/connect-mcp-event-sources.md)、[官方连接器目录](/zh-CN/connectors/)、[连接外部事件](../guides/connect-external-events.md)和[用外部 Agent Inbox 服务收口通知与异步事件（旧版）](../guides/connect-event-inbox.md)。

<a id="the-agents-waitfor-cycle"></a>

## 登记等待记录

Agent 通过等待操作（`WaitFor`）声明其所期望的条件：任务结果、定时器、外部对象或操作者输入。对于任务和定时器等待，资源标识即为实际的运行时句柄；对于外部等待，资源标识指向外部系统中的具体对象（例如 Pull Request 或 CI 运行记录）。

登记等待本身并不会自动订阅外部服务、开通 Webhook、启动定时器或触发任务执行，这些资源需要独立就绪。登记等待也不代表 Agent 必须立即让出执行权：如果请求的任务结果已经就绪，运行时会直接返回该结果，供当前轮次继续使用。

即便工作项当前仍存在独立的业务阻塞，明确的等待记录在匹配到唤醒条件时依然可以恢复对应的后续流程。但这种恢复既不会清除业务阻塞，也不会授权执行无关操作。如果发生取消、停止或已完成标记，旧的后续执行同样会失效。

## 收件箱消费、唤醒与 WaitFor

通过 Event Inbox 接入外部事件时，持久化存储、Agent 唤醒与工作项等待相互解耦：

| 机制 | 职责 |
|---|---|
| Inbox 提交、`read` 与 `ack` | 即使 Agent 已挂起，Holon 也会保存通过过滤的事件。读取不会自动确认。用 `ack --id` 逐条确认；`ack --through` 会确认截至该位置的**全部条目**，包括其他来源的条目。 |
| 异步 `wake` | 事件提交后，Inbox 唤醒桥依据绑定的通知策略（`coalesced` 或 `quiet`）、`wake` 过滤规则及建议性唤醒级别提示（`immediate`、`windowed` 或 `record_only`）决定是否唤醒 Agent。`quiet` 策略会抑制所有非主动请求的唤醒，上游提示无法覆盖它。 |
| 显式 `WaitFor` | 记录某个具体工作项为何暂停，让当前轮次干净让出执行权。它不会创建 MCP 订阅、开通 Webhook 或配置外部发送方。 |

对于常驻型收口工作流，满足唤醒条件的 Inbox 事件会自动激活 Agent，无需额外登记 `WaitFor`。对于因 `WaitFor(wake="external")` 暂停的工作项，由于 Inbox 唤醒是 Agent 级别的，它只会唤醒 Agent，不会自动解除该工作项上的等待阻塞。Agent 醒来后，需要读取 Inbox、将证据与等待中的工作项对应、在需要时核实外部权威状态，确认条件满足后再显式解除工作项阻塞并确认已处理的 Inbox 条目。

<a id="delivery-modes"></a>
<a id="callback-endpoints"></a>
<a id="example-wake-callback"></a>
<a id="example-enqueue-callback"></a>

## 唤醒提示与消息传递

在运行时唤醒模型中，外部通知区分两种概念上的交付模式：

| 模式 | Agent 接收到的内容 |
|---|---|
| `wake_hint` | 重新检查外部状态或查看已缓冲 Inbox 条目的唤醒信号。原始回调载荷不会作为模型可见的对话消息直接送入。 |
| `enqueue_message` | 携带外部内容并保留来源元数据的排队消息（定义于唤醒规格中；直接 HTTP 入队回调路由已下线，载荷由内置 Event Inbox 持久化缓冲）。 |

当外部真实状态可直接主动查询时（如 CI 构建状态），使用唤醒信号即可；当后续推进需要载荷细节时，通过 MCP 订阅或内置 Inbox Webhook 将其缓冲进 Event Inbox 再显式读取，而不是把原始 HTTP 请求体直接注入对话队列。无论哪种方式，收到通知仅证明消息已送达，并不代表外部业务操作已顺利完成。

关于 Webhook 与回调端点的配置，请参阅[连接外部事件](../guides/connect-external-events.md)和[事件与定时器参考](../reference/events-and-timers.md)。

<a id="default-ingress-capability"></a>

Agent 的命名 Inbox Webhook 或默认外部接入能力可以在多个目标之间复用。各个工作项各自管理自身的等待记录，无需在每个常规等待周期中反复创建和吊销 Webhook 或回调。

<a id="scheduled-timers"></a>

## 定时器与回退检查

定时器用于安排未来的唤醒；创建定时器不会暂停当前轮次。如果当前工作必须等待定时器触发，Agent 会显式登记一个定时器等待。周期性重复的定时器在被显式取消前，会持续承担调度触发的责任。
取消活跃定时器时，依赖它的等待也会一并释放；所属工作项会保持阻塞，直到出现新的等待或操作者操作。

除相对延迟与固定间隔外，定时器还支持基于标准五段式 cron 表达式与 IANA 时区的日历调度。日历调度按指定时区计算，并正确处理夏令时切换。

等待记录中附带的回退检查时限（fallback recheck deadline）具有不同用途：它是在预期唤醒信号未到达时，对该次特定等待进行重新评估的保障机制，不能替代独立管理的周期性定时调度。

<a id="integration-patterns"></a>
<a id="cicd-pipeline"></a>
<a id="github-webhooks"></a>

## 完整的 CI 异步流转实例

操作者指示 Agent 修复构建并等待 CI 验证。Agent 在工作项中记录目标并触发构建，确认事件接入路径已就绪（例如针对该 PR 的 MCP 订阅或仓库的内置 Inbox Webhook），再登记带回退时限的外部等待。唤醒到达后，Agent 读取 Inbox，通过工具校验对应的构建运行记录与代码版本，并确认（`ack`）已审阅的 Inbox 条目。构建结束后，Agent 解除等待阻塞：若 CI 失败，在授权范围内排查原因；若 CI 成功，在标记完成前核对剩余的验收标准。

整个过程中，只要守护进程持续运行，操作者无需保持客户端界面常开。如果守护进程停止或进程意外中断，则属于独立的恢复流程；详见[上下文连续性](./context-continuity.md)。

<a id="security-model"></a>
<a id="reset-callback-token"></a>
<a id="cancelling-triggers"></a>

## 访问控制与授权安全

Inbox Webhook URL 与旧版回调 URL 均包含能力凭证机密。拥有该 URL 即可向对应端点投递事件或触发唤醒，因此绝不能将其放入公开报告、聊天记录或提交到源码仓库中。该 URL 并不赋予发送者操作者级别的权威，所有 Inbox 条目与插件提示也始终属于不可信外部证据（`integration_signal`）。只有在确实需要终止外部访问时才轮换或吊销 Webhook 或回调 URL，不要将吊销凭证当作常规清理等待状态的手段。

<a id="agent-stop-auto-revocation"></a>

停止 Agent 会自动吊销其旧版外部触发器；重新接入旧版集成前，应检查当前状态并替换已失效的 URL。删除 Agent 会取消其活跃的 MCP 订阅 worker，解除连接器访问权限则会停止依赖该连接器的订阅。关于 Webhook 与触发器的生命周期管理，参见[连接外部事件](../guides/connect-external-events.md)和[事件与定时器参考](../reference/events-and-timers.md)。

<a id="see-also"></a>

## 下一步

- [连接器与访问控制](./connectors-and-access.md)
- [官方连接器目录](/zh-CN/connectors/)
- [接入 MCP 事件源与工具](../guides/connect-mcp-event-sources.md)
- [连接外部事件](../guides/connect-external-events.md)
- [用外部 Agent Inbox 服务收口通知与异步事件（旧版）](../guides/connect-event-inbox.md)
- [调度一次性或周期性工作](../guides/schedule-agent-work.md)
- [事件与定时器参考](../reference/events-and-timers.md)
- [HTTP 控制平面参考](../reference/http-control-plane.md)
- [唤醒与后续执行规格](../spec/wake-and-continuation.md)
