---
title: "HTTP：收件箱、Webhook 与回调"
summary: 管理 Agent Event Inbox、收件箱 Webhook、MCP 订阅及 Webhook 或回调唤醒的 HTTP 端点。
order: 20.4
---

# HTTP：收件箱、Webhook 与回调

读取并确认 Event Inbox 投递、配置或轮换收件箱 Webhook 能力、管理 MCP 收件箱订阅，以及处理外部 Webhook 或旧版回调唤醒。

返回 [HTTP 控制平面](./http-control-plane.md) 查看认证方式、入口信任边界与发现端点。

## 收件箱与收件箱 Webhook

收件箱控制路由要求标准控制平面认证，路径指定目标，调用方声明不改变归属。Webhook 管理路由还要求目标 Agent 具备 `ExternalTrigger` 能力。

**`GET /api/control/agents/:id/inbox/status`** — 收件箱水位线与健康状态

返回 `head_position`、`retained_floor_position`、`eligible_wake_position`、
`discharged_position`、唤醒重试诊断、未读总量（`unread_count`、`unread_bytes`、
`oldest_unread_at`）以及 `bindings` 健康状态。

**`GET /api/control/agents/:id/inbox/entries`** — 分页读取收件箱条目

返回有界分页（`limit` 为 1–200，默认 50），支持可选的 `after_position`
（排他游标；省略时默认从 `retained_floor_position` 开始，显式游标低于
`retained_floor_position` 时返回 `409 gap_detected`）、`binding_id`、
`group_key`、`group_by_key` 与 `include_acked`。

**`GET /api/control/agents/:id/inbox/entries/:entry_id`** — 读取单条收件箱条目详情

返回条目元数据及解码后的载荷（`payload_json`、`payload_text` 或 `payload_base64`），
响应头附带 `Cache-Control: no-store`。

**`GET /api/control/agents/:id/inbox/context`** — 读取锚定的收件箱上下文窗口

必需查询参数 `position`；可选 `before` 与 `after`（`0–50`，默认 `10`）。返回
`anchor_position`、`scope`（`same_conversation` 或 `anchor_only_no_reliable_key`）、
`before`（`more`、`retention_truncated`、`natural_end` 或 `uncertain`）与 `after`
（`more`、`natural_end` 或 `uncertain`）、按位置升序排列的 `entries` 以及
`retained_floor_position`，并附带 `Cache-Control: no-store`。该接口不会确认条目。
`position` 处没有已保留条目时返回 `404`。

**`GET /api/control/agents/:id/inbox/lookup`** — 按业务键查找收件箱投递

必须且只能提供 `entity_key` 或 `operation_key` 之一：这是一个 `v1:` 前缀的结构化键，
编码后最多 `512` 字节；格式非法时返回 `400`。可选 `after_position`（排他游标，默认
`retained_floor_position`；低于保留下限时返回 `409 gap_detected`）与 `limit`
（`1–200`，默认 `50`）。按位置升序返回只读投递元数据，包括已确认投递（`entries`、
`next_after_position`、`has_more` 与 `retained_floor_position`）。查找未命中并不证明
操作从未发生。

**`POST /api/control/agents/:id/inbox/ack`** — 确认收件箱条目

接收 `{"entry_ids": ["..."]}` 或 `{"through_position": N, "read_next": {...}}`。返回
`ok`、`agent_id`、`acked_count` 及可选的 `page`。在 `read_next` 中，省略
`after_position` 时默认取 `through_position`，显式游标低于 `retained_floor_position`
时返回 `409 gap_detected`。若 `through_position` 超过 `head_position`，返回
`409 position_beyond_head`。

**`GET /api/control/agents/:id/inbox/webhooks`** — 列出收件箱 Webhook 绑定

列出脱敏后的 Webhook 绑定元数据（`binding_id`、`webhook_name`、`status`、
`generation`、`notify_policy`、`quiet_window_ms`、`max_hold_ms`、
`token_fingerprint`、`callback_base_url_is_loopback`，以及可选的 UTC RFC 3339
绑定时间戳 `created_at` 与 `updated_at`），不会返回明文 token。`created_at` 与
`updated_at` 表示绑定的真实创建时间与最近更新时间，不代表 token 签发时间。

**`POST /api/control/agents/:id/inbox/webhooks/ensure`** — 创建或更新收件箱 Webhook URL

幂等创建或更新指定名称的 Webhook 绑定（`name` 默认 `"default"`，`policy` 默认
`"coalesced"`，可选 `"coalesced"` 或 `"quiet"`，`quiet_window_ms` 与 `max_hold_ms`
默认 `0`）。提交已存在的活跃名称会更新其配置并复用现有 token（`rotated: false`），
不能当作只读查询；首次创建或重新启用已吊销绑定时会签发新 token（`rotated: true`）。可传可选的 `filters` 对象，其中 `receive`（保留）与 `wake`（主动唤醒）
各自是一条可选规则。每条规则可包含可选的 `include` 与 `exclude` 匹配对象，匹配对象可含
`group_key` 与 `event_name` 字符串数组。匹配为精确匹配，区分大小写且不做裁剪：同一字段
内的多个值按 OR 组合，匹配对象中出现的字段按 AND 组合，指定字段只有在事件携带对应元数据
时才匹配，`{}` 匹配所有事件，空数组不匹配任何事件。`exclude` 优先；省略 `include` 时
允许任何未被排除的事件。省略 `filters` 会清除已有规则。返回 `webhook_url` 与
`token_fingerprint`，附带 `Cache-Control: no-store`。

**`POST /api/control/agents/:id/inbox/webhooks/rotate`** — 轮换收件箱 Webhook token

轮换指定名称绑定（`name` 默认 `"default"`）的 token 并返回新的 `webhook_url`，附带 `Cache-Control: no-store`。

**`POST /api/control/agents/:id/inbox/webhooks/revoke`** — 吊销收件箱 Webhook 绑定

吊销指定名称的 Webhook 绑定（`name` 默认 `"default"`）。

**`POST /api/inbox/webhooks/:webhook_token`** — 公开收件箱 Webhook 入口

接收持 capability token 的 Webhook 请求（HTTP 请求体上限 `256 KB`），在不触发冷
Agent 同步启动的前提下将事件写入收件箱，并触发异步唤醒桥。返回 `202 Accepted` 及
`ok`、`binding_id`、`disposition`（`inserted`、`duplicate` 或 `coalesced_ping`）、
`entry_id` 与 `position`。同一外部事件 ID 搭配相同载荷时返回 `202 Accepted`，
其中 `disposition: duplicate`；搭配不同载荷时返回 `409`，其中
`code: external_event_id_conflict` 和 `retryable: false`。两种响应都返回首次接收时的
`entry_id` 与 `position`。载荷超限时返回 `413 payload_too_large`；达到未读上限
（`10,000` 条或 `64 MiB`）时返回 `429 inbox_backpressure`。

## MCP 订阅

订阅与[调用连接器工具](./http-control-plane-connectors.md)都要求控制平面认证。运行时检查目标 Agent 对连接器的访问权限，不借用调用方的授权。

**`GET /api/control/agents/:id/inbox/subscriptions`** — 列出 MCP 收件箱订阅

返回 `{ "ok": true, "agent_id": "...", "items": [...] }`，包含该 Agent 的 MCP 事件订阅
绑定（`binding_id`、`connector_id`、`event_name`、`arguments`、`delivery_mode`、
`status`、`generation`、`notify_policy`、`quiet_window_ms`、`max_hold_ms`、
`retire_on_terminal`、`expires_at`、`remote_checkpoint`、`gap_detected`、`last_error`、
`created_at`、`updated_at`）。

传入 `view=diagnosis` 时只返回健康字段（`binding_id`、`generation`、`status`、
`has_checkpoint`、`gap_detected` 与 `diagnosis`），不返回标准订阅表示，也绝不包含
订阅参数、checkpoint token 或 worker 原始错误信息。

**`POST /api/control/agents/:id/inbox/subscriptions`** — 添加或恢复 MCP 收件箱订阅

校验操作者 grant，连接 MCP 服务器核验 `io.modelcontextprotocol/events` 及事件的
`inputSchema`，并幂等地开启或恢复订阅绑定。请求体字段与 `holon inbox sub add` 对应：

```json
{
  "event_name": "example.events",
  "connector_id": "team-events",
  "arguments": { "repo": "example/project" },
  "policy": "coalesced",
  "quiet_window_ms": 0,
  "max_hold_ms": 0,
  "delivery": "auto",
  "retire_on_terminal": true,
  "ttl_ms": 1800000
}
```

仅 `event_name` 为必填；`connector_id`、`arguments`、`policy`（`coalesced` 或
`quiet`）、`quiet_window_ms`、`max_hold_ms`、`delivery`（`auto`、`poll` 或 `stream`）、
`retire_on_terminal`（默认 `true`）、`ttl_ms`（正毫秒数）与 `filters`（`receive`/`wake`
结构与省略即清除的语义同 `POST .../webhooks/ensure`）均为可选。返回 `ok`、
`agent_id`、`binding_id`、`connector_id`、`event_name`、`delivery_mode`、`status`、
`generation`、`start_position` 与 `created`。

**`GET /api/control/agents/:id/inbox/subscriptions/:binding_id`** — 获取 MCP 订阅状态

返回 `{ "ok": true, "subscription": { ... } }`（字段与列表条目一致），不存在时返回
`404 subscription_not_found`。传入 `view=diagnosis` 时只返回上述健康字段，不返回标准
订阅表示。

**`DELETE /api/control/agents/:id/inbox/subscriptions/:binding_id`** — 移除 MCP 订阅

递增绑定的 `generation`、取消已就绪的等待声明、将绑定标记为 `revoked` 并停止其后台
worker。返回 `ok`、`binding_id`、`owner_agent_id`、`status` 与 `generation`，不存在时
返回 `404 subscription_not_found`。

MCP 订阅端点与连接器工具端点的常见错误响应：`400 mcp_invalid_arguments`（或
`mcp_configuration_error`）、`403 mcp_grant_denied`、
`404 source_unavailable`、`404 subscription_not_found`、`409 ambiguous_source`（包含
`event_name` 与 `candidates`）、`422 mcp_unsupported_capability`、
`502 mcp_authentication_failed`（或 `mcp_transport_error`）以及 `504 mcp_timeout`。

## Webhook 与回调

**`POST /api/callbacks/wake/:callback_token`** — 回调 wake（已废弃兼容别名）

已废弃的兼容别名（返回 `Deprecation: true` 与 `202 Accepted`），统一经由 Event Inbox 投递：
直接接受收件箱 Webhook token，或回退解析活跃的旧版 `wake_hint` 外部触发器并写入独立的
create-if-absent 兼容绑定（`legacy-callback:{agent_id}`）。唤醒经由 `inbox_wake_bridge`
以 agent 级别投递，不再自动解开旧版 `WaitFor(wake="external")` 等待条件；被唤醒的 agent 需检查
收件箱条目后显式调用 `PickWorkItem(clear_blocker=true, reason=...)` 恢复等待中的 WorkItem。
新集成请改用 `POST /api/inbox/webhooks/:webhook_token`。旧版 `POST /api/webhooks/generic/:agent_id`
与 `POST /api/callbacks/enqueue/:callback_token` 已下线移除。

## 旧版外部触发器

**`POST /api/control/agents/:id/external-triggers/ensure`** — 获取或按需创建默认外部触发器

返回该 Agent 当前活跃的默认 `wake_hint` 能力凭据；若尚无有效默认凭据，则按需创建
（返回 `ok`、`agent_id`、`external_trigger_id`、`trigger_url`、`delivery_mode`、
`status` 与 `created`），并带 `Cache-Control: no-store`。目标 Agent 必须具备 `ExternalTrigger` 能力。

**`POST /api/control/agents/:id/external-triggers/revoke`** — 吊销外部触发器

吊销当前活跃的默认外部触发器；若传入请求体 `{"external_trigger_id": "..."}`，则吊销指定触发器。
返回 `ok`、`agent_id` 与 `revoked` 元数据（显式指定的 `external_trigger_id` 不存在时返回 `404`）。
目标 Agent 必须具备 `ExternalTrigger` 能力。

**`POST /api/control/agents/:id/reset-callback`** — 轮换默认外部触发器

吊销当前默认凭据并颁发新凭据（返回 `ok`、`agent_id`、`external_trigger_id`、
`trigger_url`、`delivery_mode` 与 `status`）。
目标 Agent 必须具备 `ExternalTrigger` 能力。

**`GET /api/control/agents/:id/external-triggers`** — 列出外部触发器

只读诊断接口，列出目标 Agent 保留的活跃及已吊销外部触发器元数据。支持游标分页
（`limit` 1–100，默认 20；`cursor`）以及可选的 16 位小写十六进制 `fingerprint`
精确筛选。响应仅包含元数据、`token_fingerprint` 与 `callback_base_url_is_loopback`，
不返回明文 token、完整哈希或回调 URL。目标 Agent 必须具备 `ExternalTrigger` 能力。

**`POST /api/control/agents/:id/external-triggers/:external_trigger_id/reveal`** — 查看活跃外部触发器的 Token

读取单个活跃外部触发器存储的明文回调 token 与 `trigger_url`。与 `ensure` 一样，
允许通过普通控制面准入的受信任本地连接和受支持的会话，无需额外的静态 control token。
响应带有 `Cache-Control: no-store`；目标 Agent 或触发器不存在时返回 `404`，
已吊销返回 `409 trigger_not_active`，无可用或无法校验的存储 token 返回 `409 token_unavailable`。
