---
title: "HTTP：消息、队列与操作者绑定"
summary: 公共入队、prompt、send、invoke、跨节点投递、队列操作、消息结构与操作者传输绑定的 HTTP 端点。
order: 20.2
---

# HTTP：消息、队列与操作者绑定

通过公共入口提交外部消息、发送操作者提示词、向本地或跨节点 Agent 发送消息与发起调用、管理待处理队列与死信，以及配置操作者传输绑定。本页同时说明规范的消息结构。

返回 [HTTP 控制平面](./http-control-plane.md) 查看认证方式、入口信任边界与发现端点。

## Enqueue（公共入口）

**`POST /api/agents/:id/enqueue`** — 入队一条消息

在公共 HTTP 接口上接受外部调用方。当服务端处于 **bearer 模式**时，
该路由会调用 `authorize_remote_access`，并像只读路由一样要求 control token。
在 **local 模式**下不需要认证头。

运行时对来源、信任和优先级进行分类；公共调用方不得覆盖 trust 或使用
`interject` 优先级。
请求结构：

```json
{
  "kind": "channel_event | webhook_event",
  "priority": "next | normal | background",
  "text": "plain text body",
  "json": { "structured": "body" },
  "body": { "type": "text", "text": "…" },
  "origin": {
    "kind": "channel",
    "channel_id": "slack-general",
    "sender_id": "U123"
  },
  "metadata": {},
  "correlation_id": "optional-correlation",
  "causation_id": "optional-causation"
}
```

响应：

```json
{ "ok": true, "agent_id": "main", "message_id": "msg-abc123" }
```

**`POST /api/enqueue`**（路径中无 agent）— 入队到默认 agent。

## 提示词、消息与调用

**`POST /api/control/agents/:id/prompt`** — 发送 operator 提示词

发送一个以 `trusted_operator` 分类进入 agent 队列的 operator 消息。`200` 回执在
消息与其可恢复调度意图持久提交后立即返回，不等待激活、bootstrap 或 provider，
受理不代表已执行：激活与回合处理异步继续，激活失败在后台收敛，入队消息保持
可恢复。

```json
{ "text": "What is the current status?" }
```

可选字段包括 `client_request_id`、`expected_incarnation`、`work_item_id` 与
`attachments`。响应严格按本次请求的类型化提交事实分类：

- `200 OK`：消息已持久接收（提供 `client_request_id` 时返回
  `disposition: "accepted"` 或 `"duplicate"`）。若本次同代请求已在 SQL 权威
  提交并取得 `Accepted` 回执、仅可恢复的派生投影/发布步骤失败，仍返回 `200` 与原
  `message_id`，记录一条脱敏 `WARN` 并唤醒对账，确保恢复后仅消费一次、不重投。
- `409 Conflict`：已证实本次未提交的瞬态 owner 冲突（`agent_mutation_busy`、
  `agent_mutation_owner_replaced`）返回 `retryable: true`；身份冲突
  （`agent_incarnation_mismatch`）与幂等冲突（`idempotency_conflict`）保持
  `retryable: false`。
- `503 Service Unavailable`：前序可恢复对账（`agent_reconciliation_pending`）或
  隔离状态（`agent_quarantined`）在提交前阻止本次请求（`retryable: true`，附
  `Retry-After: 1`）。
- `500 Internal Server Error`：提交结果未知（`runtime_db_outcome_unknown`、
  `runtime_commit_outcome_unknown`）或提交后不变量损坏
  （`runtime_invariant_violation`），返回 `retryable: false` 并保留
  `context.commit_state`。

所有 HTTP 响应都会返回 `x-request-id` 关联头；统一响应层为每个 `5xx` 输出一条
脱敏结构化 `ERROR` 日志（记录路由模板与安全原因/提交状态，不打印原始 URI、
正文、凭据、附件内容或未过滤错误链）。

**`POST /api/control/agents/:id/send-message`** — 发送 Agent 消息

以路径中的 Agent 身份，通过共享的 Agent 消息服务与调用方权限上下文发送一条
直接的 Agent 间消息（契约与 `SendAgentMessage` 相同）。保留 Agent 身份，它不是
operator 提示词。幂等冲突返回 `409 idempotency_conflict`。

```json
{
  "target_agent_id": "reviewer",
  "message": "Please check PR #42",
  "forward": false,
  "reply_context_id": null,
  "correlation_id": null,
  "idempotency_key": "req-42"
}
```

必填字段为 `target_agent_id` 与 `message`；可选字段为 `forward`、`reply_context_id`、
`correlation_id`、`idempotency_key`、`authority_class` 与 `invocation_context`。

**`POST /api/control/agents/:id/invoke`** — 调用 Agent

以路径中的 Agent 身份调用一个现有 Agent，或创建并调用一个受监管子 Agent，返回
可跟踪的调用 task handle（契约与 `InvokeAgent` 相同）。

```json
{
  "target": {
    "kind": "existing_agent",
    "agent_id": "reviewer",
    "reply_timeout_ms": 60000
  },
  "initial_message": "Audit the latest diff"
}
```

`target` 为 `{ "kind": "existing_agent", "agent_id": "...", "reply_timeout_ms": ... }`
或 `{ "kind": "new_subagent", ... }`，后者可选 `template`、`name`、
`workspace_mode`（`"inherit"` 或 `"worktree"`）、`model` 与 `execution_driver`。
顶层可选字段为 `authority_class` 与 `invocation_context`。

## 跨节点消息

**`POST /api/control/remote-messages`** — 发送绑定主体的跨节点消息或调用

以已认证的 operator 主体向一个已有 Agent 投递一条消息。随请求携带的本地调用方
声明（`HOLON_CALLER_AGENT_ID`）只作为溯源元数据，绝不用于认证，也不会改变主体
身份。

```json
{
  "target_agent_id": "worker",
  "message": "Record this update",
  "invoke": false
}
```

三个字段均必填。消息携带 `RuntimeInstruction`，并单独记录 operator 主体以用于
审计和回复授权。`target_agent_id` 必须是除 `self` 之外的已有 Agent，`message`
不能为空；目标不可用或不被允许时返回 `404`。

响应包含扁平化的 `AgentMessageDeliveryReceipt`（`delivery_id`、`target_agent_id`、
`outcome`、`state` 等字段）。当 `invoke` 为 `true` 时，响应还会包含
`invocation_id`，可通过 `GET /api/control/remote-invocations/:id` 查询回复。
该接口不接受 peer 路由、关联或幂等字段。

**`GET /api/control/remote-invocations/:id`** — 查询绑定主体的跨节点调用

返回由 `POST /api/control/remote-messages`（`invoke: true`）创建的绑定主体调用的
回复句柄。只有同一已认证 operator 主体、且目标仍在原 incarnation 上活跃并允许
operator 控制路由时才能读取；未知句柄、其他主体的句柄以及已删除或重建的目标都会
返回 `404`。

```json
{
  "invocation_id": "...",
  "target_agent_id": "worker",
  "message_id": "...",
  "status": "pending",
  "reply": null
}
```

`status` 取值为 `pending`、`replied` 或 `failed`。`reply` 在收到回复后包含 Agent
的回复文本。状态为 `replied` 只表示 Agent 作出了回复，不代表所请求的工作已经完成。
读取句柄没有副作用：绝不会重发或取消该调用。

## 内部跟进与唤醒

**`POST /api/control/agents/:id/enqueue`** — 入队内部后续消息

按照 `Enqueue` 工具契约入队一条内部后续消息，受 self-enqueue 权限上限约束。

```json
{
  "text": "Verify follow-up checks",
  "priority": "next"
}
```

`text` 必填；可选字段为 `priority`（`"interject"`、`"next"`、`"normal"` 或
`"background"`）、`authority_class` 与 `invocation_context`。

**`POST /api/control/agents/:id/wake`** — 显式唤醒

用控制平面唤醒提示唤醒一个休眠中的 agent。

```json
{ "reason": "manual-wake", "source": "operator" }
```

响应：

```json
{ "ok": true, "agent_id": "main", "disposition": "woken" }
```

## 调试与消息撤回

**`POST /api/control/agents/:id/debug-prompt`** — 调试提示词

发送一个调试模式提示词（运行时内部分类）。请求体：

```json
{ "text": "debug instruction", "authority_class": "operator_instruction" }
```

**`GET /api/agents/:id/turns/:turn_id/deletion-preview`** — 预览轮次内容删除范围

在删除某个轮次已记录的对话内容前返回影响范围预览。

**`DELETE /api/agents/:id/turns/:turn_id/content`** — 删除轮次内容

删除已结算轮次存储的对话内容（可选通过 `?expected_revision=<N>` 做版本校验）。被删除的轮次内容会从 transcript、事件与导出读取中屏蔽。

**`POST /api/agents/:id/messages/:message_id/withdraw`** — 撤回未执行的输入消息

在操作者提交的排队消息尚未被认领执行前将其撤回。已被认领或非操作者提交的消息会返回 `409 Conflict`。

## 队列与死信

**`GET /api/agents/:id/queue/messages`** — 列出待处理队列消息

按派发顺序返回该 Agent 的待处理队列条目（`agent_id`、`total`、`entries`、
`next_cursor`），需控制面授权。视图仅含元数据（优先级、状态、类型、
origin 类型、权限类别、`waiting_ms`、`position_in_priority`）；绝不返回
消息正文。支持可选查询参数 `priority`（`interject`、`next`、`normal`、
`background`）、`origin_kind`、`created_before`（RFC 3339）、`cursor`
（偏移）与 `limit`。

**`GET /api/agents/:id/queue/messages/:message_id`** — 查看待处理队列消息

返回一条待处理队列条目的无正文诊断信息：摘要元数据、持久化的派发顺序
提示（`message_seq`）、`available_actions`（`promote`、`inject`、
`discard`）、待处理的 `injection_request`（`turn_id`、`requested_at`、
`state`：`requested` 或 `received`）以及阻塞说明。消息不在该 Agent 的待
处理集合中时返回 `404 message_not_found`。

**`POST /api/agents/:id/queue/messages/:message_id/promote`** — 提升待处理队列消息

持久化改写派发顺序提示，把 `normal` 或 `background` 条目移到 `next` 类
队首，并触发一次调度对账。幂等（返回 `promoted`、`previous_priority`、
`at_head` 与 `still_pending`）。`interject` 条目返回
`409 interject_not_promotable`，认领竞争返回 `409 already_claimed`。绝不
打断运行中的回合。

**`POST /api/agents/:id/queue/messages/:message_id/inject`** — 请求安全点注入

为当前打开的回合记录一条持久化的安全点注入请求（可选
`expected_turn_id`）。该请求由队列准入恰好消费一次，且绝不跨回合重定
目标。

```json
{ "expected_turn_id": "turn-abc123" }
```

返回 `agent_id`、`message_id`、`turn_id`、`state` 与 `first_request`。
拒绝时以稳定错误码返回 `409 Conflict`：`no_active_turn`、`turn_changed`
或 `not_injectable`。

**`POST /api/agents/:id/queue/messages/:message_id/discard`** — 丢弃待处理队列消息

丢弃一条未被认领的待处理队列条目。要求非空 `reason`，记录进不含正文的
审计轨迹。

```json
{ "reason": "operator cancelled", "confirm": true }
```

- operator 提交的输入沿用撤回契约：要求 `confirm: true`，删除消息正文，
  返回 `status: "withdrawn"`（冲突时返回 `409 confirm_required` 或
  `409 already_claimed`）。
- 其他未认领条目转入 `status: "dropped"`，正文保留供审计。
- 屏障条目以 `409 Conflict` 与稳定错误码拒绝：`timer_wake`、
  `task_result_barrier` 或 `recovery_barrier`。

**`GET /api/control/agents/:id/queue/dispositions`** — 列出已结算队列处置

列出该 Agent 已结算的 `degraded` 或 `dead-lettered` 队列处置记录。支持
可选查询参数 `disposition`、`include_acknowledged`、`cursor` 与 `limit`。

**`POST /api/control/agents/:id/queue/dead-letters/:message_id/ack`** — 确认死信

为指定 Agent incarnation 确认一条死信条目
（`{ "identity_incarnation": 1 }`），返回 `204 No Content`；找不到时返回
`404`。

## 操作者入口

**`POST /api/control/agents/:id/operator-bindings`** — 创建 operator 传输绑定

为 operator 通知设置回调 URL 或传输绑定。
请求体：

```json
{
  "binding_id": "my-binding",
  "transport": "http-callback",
  "operator_actor_id": "operator-1",
  "default_route_id": "default",
  "delivery_callback_url": "https://example.com/callback",
  "delivery_auth": { "type": "bearer", "token": "secret" },
  "capabilities": { "send_prompt": true },
  "provider": "anthropic",
  "provider_identity_ref": "user-123",
  "metadata": {}
}
```

**`POST /api/control/agents/:id/operator-ingress`** — Operator 入口

通过控制平面为 operator 来源消息提供的直接入口路径。
请求体：

```json
{
  "text": "operator message",
  "actor_id": "operator-1",
  "binding_id": "my-binding",
  "reply_route_id": "route-1",
  "provider": "anthropic",
  "correlation_id": "corr-123"
}
```

## Operator transport binding

持久集成渠道可以注册 operator transport binding：

```bash
curl -X POST http://localhost:8787/api/control/agents/my-agent/operator-bindings \
  -H "Content-Type: application/json" \
  -d '{
    "transport": "http_callback",
    "operator_actor_id": "slack-bot-01",
    "default_route_id": "slack-channel-general",
    "delivery_callback_url": "https://my-service.example.com/holon-delivery",
    "delivery_auth": {
      "kind": "bearer",
      "bearer_token": "my-delivery-token"
    },
    "capabilities": {
      "text": true,
      "markdown": true
    }
  }'
```

绑定后，用 operator ingress 端点转发消息：

```bash
curl -X POST http://localhost:8787/api/control/agents/my-agent/operator-ingress \
  -H "Content-Type: application/json" \
  -d '{
    "text": "User asked: can you explain the build error?",
    "actor_id": "slack-bot-01",
    "binding_id": "binding-abc"
  }'
```

## 消息结构

### MessageKind

外部调用方有效的 enqueue 类型：`channel_event`、`webhook_event`。
策略只允许带 operator 来源的 `operator_prompt`；公共
enqueue 会拒绝它。运行时自有类型（`system_tick`、`task_result`、
`task_status`、`control`、`internal_followup`）会被外部 enqueue 拒绝。

### Priority

| 值 | 行为 |
|-------|----------|
| `interject` | 抢占普通队列；仅限控制平面 |
| `next` | 在当前 turn 之后、已排队内容之前 |
| `normal` | 标准队列位置 |
| `background` | 低优先级，空闲时处理 |

### TrustLevel

| 值 | 默认来源 | 含义 |
|-------|----------------|---------|
| `trusted_operator` | `operator` | 直接的 operator 操作 |
| `trusted_system` | `system`、`task`、`timer` | 运行时内部操作 |
| `trusted_integration` | `webhook`、`callback` | 带显式信任的已知集成 |
| `untrusted_external` | `channel` | 公共 channel / 未认证调用方 |

### MessageOrigin

| 类型 | 字段 |
|------|--------|
| `operator` | `actor_id`（可选） |
| `channel` | `channel_id`、`sender_id`（可选） |
| `webhook` | `source`、`event_type`（可选） |
| `callback` | `descriptor_id`、`source`（可选） |
| `timer` | `timer_id` |
| `system` | `subsystem` |
| `task` | `task_id` |

### MessageBody

| 类型 | 字段 |
|------|--------|
| `text` | `text: string` |
| `json` | `value: object` |
| `brief` | `title`、`text`、`attachments` |
