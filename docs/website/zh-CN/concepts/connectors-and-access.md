---
title: 连接器与访问控制
summary: 连接器包、实例和凭据如何配合，以及为什么授权后还需要单独订阅事件。
order: 45
---

# 连接器与访问控制

连接器（Connector）是由操作者管理的外部服务定义。通过连接器，运行时宿主可以代为转发按需工具调用，并在 MCP 服务器支持时托管入站事件订阅，把外部事件写入 Agent 的内置收件箱（Inbox）。

Holon 支持两类连接器：

| 连接器类型 | 传输协议 | 提供的能力 |
|---|---|---|
| MCP 连接器 | `stdio`（本地可执行程序）、`streamable_http`（远程 HTTP） | 按需工具调用；当服务器声明 `io.modelcontextprotocol/events` 扩展时，还支持入站事件订阅 |
| 基于 Schema 的 HTTP 连接器 | OpenAPI、GraphQL、JSON-RPC | 仅提供按需工具调用；不支持入站事件订阅 |

[Skill](./skills-and-tools.md) 说明如何完成一项任务。连接器让 Agent 可以在外部服务上执行这些步骤。

## 官方目录包与手动实例

连接器包描述如何连接服务。从[官方目录](/zh-CN/connectors/)安装时，Holon 会校验摘要并固定版本，不会执行包内程序，也不会授权 Agent。注册**实例**时，为这套配置指定本地名称，按需关联凭据。

对于官方 MCP `stdio` 包，操作者需要先核对命令、参数、权限和凭据映射，再批准启动。子进程只使用精简的基础环境和声明的映射。升级或回滚时，请检查这些设置有何变化。

目录外的服务可以手动注册。手动配置的 `stdio` 命令可能继承宿主环境，而且不经过官方包的启动审批。请只配置你信任的命令。

## 运行时凭据与上游权限

需要认证时，实例可以引用宿主机上的凭据配置。宿主负责向请求附加凭据，或将凭据交给连接器进程。Agent 无需把令牌复制到自己的 shell 中。

运行时访问控制与上游权限分属两道边界。Holon 连接器访问控制决定哪些 Agent 可以通过运行时宿主调用某个连接器实例或订阅其事件；上游权限则归属于外部服务以及凭据 profile 对应的账号或 token，例如 GitHub token 可以读写哪些仓库，或 OAuth 授权包含哪些 scope。

把 Agent 绑定到连接器，不会扩大上游 token 的权限范围。解除 Agent 绑定会立刻阻止该 Agent 通过 Holon 访问该连接器，但不会在上游服务侧吊销该 token 或撤销 OAuth 授权。反过来，如果一个权限较宽的上游 token 被某个连接器使用并同时绑定给多个 Agent，这些 Agent 都能通过该连接器的工具触及该 token 覆盖的全部上游资源。因此应尽量缩小上游 token 的权限范围；当不同 Agent 需要不同的上游权限级别时，应分别创建独立的连接器实例与凭据 profile。

## Agent 绑定与访问范围

操作者按 `(agent, connector)` 对显式授予访问权限；只有在明确需要全局开放时，才使用通配符 `*`。

在规范的 `connectors.access` 模型下，绑定授予的是连接器级（connector-wide）访问权限，允许该 Agent 调用该连接器实例声明的全部工具并订阅其声明的事件。访问控制默认拒绝（fail-closed）：未绑定的 Agent 在提示词目录中看不到该连接器，调用工具或发起订阅也会被拒绝。

仅当 `connectors.access` 不存在时，Holon 才会在内存中把旧版 `connectors.bindings` 转换为连接器级授权。旧配置中的工具和事件列表不能限制权限。只要 `connectors.access` 存在，即使是空列表，也以它为准。

撤销授权会停止该 Agent 的相关订阅，并阻止新的调用。禁用实例则影响所有 Agent。

## 工具与事件

工具和事件承担两个相反方向的交互。

工具是按需拉取和执行的。Agent 在当前轮次中主动调用已绑定的工具，用来查询外部最新状态或执行已授权的操作，例如查看 Pull Request 差异或查询接口记录。MCP 连接器和基于 Schema 的 HTTP 连接器都提供工具。

事件是入站通知，由声明了 `io.modelcontextprotocol/events` 扩展的 MCP 服务器通过推送或轮询送达。运行时宿主监管后台的 `stream` 或 `poll` worker，并将到达的事件写入目标 Agent 的持久化收件箱（Inbox）账本。基于 Schema 的 HTTP 连接器仅提供工具，当前远程 MCP 目录包也仅声明工具，不提供事件订阅。

Schema 同步会把公开的工具与事件定义缓存在宿主机上，使已绑定的 Agent 仅在提示词中看到自己有权访问的连接器目录。

## 访问授权、订阅、Inbox 与唤醒

连接器访问权限代表“允许使用”，事件订阅才决定“开始投递”。仅授予访问权限绝不会自动开启事件投递。

以一个 Pull Request 为例：假设操作者用仓库级 token 注册了一个 GitHub MCP 连接器，并将其绑定给 Agent `main`。此时 `main` 可以调用 GitHub 工具查看 PR `#42`，也获准订阅 GitHub 事件，但它的 Inbox 里并不会自动收到任何消息。新建 PR、创建工作项，或登记 `WaitFor`，都不会自动创建订阅。只有针对 PR `#42` 显式建立事件订阅（例如跟踪该 PR 的活动与 checks 结算）后，匹配的事件才会开始进入该 Agent 的 Inbox。

订阅激活后，宿主会把匹配事件连同远端 checkpoint 原子地提交到该 Agent 的持久化 Inbox 账本中。可选的 `receive` 和 `wake` 过滤规则分别决定保留哪些事件、哪些已保留事件可以触发唤醒；绑定的通知策略（`coalesced` 或 `quiet`）则决定在事件突发时合并唤醒，还是完全静默。

进入 Inbox 的条目以及服务器附带的元数据提示，始终属于不可信外部证据（`integration_signal`），绝不是操作者指令。Agent 被唤醒后，会读取 Inbox、在需要时调用已绑定工具核实上游权威状态、只确认（`ack`）已处理的条目，并在已授权范围内继续推进工作。

关于 MCP 订阅、内置 Inbox Webhook、`read` 与 `ack`、唤醒、定时器及 `WaitFor` 如何配合，请参阅[事件、等待与唤醒](./events-and-waits.md)。

## 下一步

- [官方连接器目录](/zh-CN/connectors/)
- [事件、等待与唤醒](./events-and-waits.md)
- [接入 MCP 事件源与工具](../guides/connect-mcp-event-sources.md)
- [将 HTTP API 接入为 Agent 工具](../guides/connect-http-connectors.md)
- [信任边界](./trust-boundaries.md)
- [连接器配置参考](../reference/configuration.md#mcp-plugin-host)
