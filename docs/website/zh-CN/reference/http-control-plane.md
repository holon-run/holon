---
title: HTTP 控制平面
summary: 如何理解 Holon 的无头集成接口。
order: 20
---
<!-- maintenance: hand-written; verify endpoints against `openapi.json` and the Axum route tree when routes change. Last reviewed against v0.61.0. -->

# HTTP 控制平面

Holon 在设计上是无头的。HTTP 和事件驱动的集成接口应当保留与 CLI 相同的运行时概念：origin、trust、priority、工作项、任务、队列、唤醒以及面向用户的交付。

当前生成的 OpenAPI 基线已检入到
[`openapi.json`](/reference/openapi.json)。它是针对当前路由接口的一份保守 schema；在第二阶段的路由/类型元数据和 DTO 契约稳定之前，部分请求和响应 schema 会有意保持宽泛。

## 认证

配置了 control token 后（例如 `--token`、`--token-file`，或
`control_token` 配置键），HTTP 服务端进入 **bearer 模式**。
所有 `/api/control/*` 路由都要求 `Authorization: Bearer <token>` 头，
只读路由（agent 状态、事件、任务）在远程访问时也要求该头。没有 control token
时，服务端运行在 **local 模式**，信任本地进程边界。

daemon 的启动意图独立保存在 `HOLON_HOME/daemon/serve_profile.json`，
不是 HTTP 监听配置的热更新接口。显式 CLI 优先于明确的启动环境输入，
然后是 profile 与默认值（有效旧 metadata 仅用于迁移）。
启动日志说明这些来源，不输出 token 值。profile 仅存 token-file 路径
或 `external_required` 标记，不存凭据。保存的认证依赖无法满足时，
即使监听 loopback 也拒绝启动，绝不静默降级为无认证 local 模式。
stop 和运行文件清理保留该意图；reset、失败保存与降级限制见
[CLI 参数参考](cli.md#holon-serve-参数)。

从 v0.36.0 开始，Holon 支持**优先 Session（Session-first）**的认证架构。除 Bearer Token 外，浏览器和 Web UI 客户端还支持通过 HTTP-only Session Cookie 进行认证：

- **`GET /api/auth/method`** — 返回当前认证模式（`"local"` 或 `"oidc"`），以及独立的 CLI OIDC 登录能力布尔值 `native_oidc_loopback` 与 `device_login`（当 `auth.mode="oidc"` 且配置了 `redirect_uri` 时均为 `true`，否则为 `false`）。
- **`POST /api/auth/session/exchange`** — 使用有效 Token 换取 HTTP-only Session Cookie（主要供 Web/浏览器客户端使用）。
- **`POST /api/auth/session/exchange/native`** — 使用静态或引导凭证换取原生 Session 响应与可撤销凭证（供 Android 等原生客户端及 CLI OIDC 回环登录使用；客户端保留返回的 JSON `credential`，并通过 `Authorization: Bearer <credential>` 发起后续请求）。
- **`GET /api/auth/session/me`** — 查询当前已认证用户的身份与认证方式。
- **`POST /api/auth/session/logout`** — 注销当前 Session 并清除 Session Cookie。
- **`GET /api/auth/oidc/start`** 与 **`GET /api/auth/oidc/callback`** — 当 `auth.mode="oidc"` 时发起并完成 OpenID Connect PKCE 授权码流程。
- **`POST /api/auth/device/start`** — 发起跨设备 CLI OIDC 登录事务（`client_name` 可选；返回 `<origin>/device` 处的 `verification_uri`、`user_code`、`device_code`、`expires_in` 与 `interval`，带 `Cache-Control: no-store`）。
- **`POST /api/auth/device/poll`** — 按 `device_code` 轮询待处理的设备登录事务（返回 `pending`/`slow_down`；批准后返回 `200` 与可撤销的原生会话凭证；拒绝返回 `403`；过期或已取消返回 `410`；无效或已消费返回 `401`；带 `Cache-Control: no-store`）。
- **`POST /api/auth/device/cancel`** — 按 `device_code` 取消待处理的设备登录事务（带 `Cache-Control: no-store`）。
- **`POST /api/auth/device/lookup`** — 已认证的 OIDC 浏览器按 `user_code` 查询待处理事务（CSRF 防护；返回 `confirmation_token`、`node_origin`、用户身份、`client_label` 与 `expires_at`，带 `Cache-Control: no-store`）。
- **`POST /api/auth/device/decision`** — 已认证的 OIDC 浏览器批准或拒绝登录请求（`user_code`、`confirmation_token` 与 `decision: "approve" | "deny"`；CSRF 防护，`Cache-Control: no-store`）。
- **`POST /api/auth/:provider/device/start`** — 发起 OAuth 设备授权码流程（如 OpenAI Codex）。
- **`POST /api/auth/pairing/issue`** — 签发有效期 2 分钟的一次性配对票据，用于浏览器与移动端快速配对。本地模式需 control token 或有效 session；OIDC 模式拒绝签发。
- **`POST /api/auth/pairing/redeem`** — 浏览器兑换配对票据，换取 HttpOnly session cookie。
- **`POST /api/auth/pairing/redeem/native`** — 移动端（如 Android）兑换配对票据，换取可撤销的原生 session credential。

有关 IdP 注册与会话配置的逐步指南，请参阅[配置 OIDC 身份认证](/zh-CN/guides/configure-oidc-authentication.md)。

```
GET /api/handshake → { "auth": { "mode": "bearer" | "local", "required": bool } }
GET /api/auth/method → { "mode": "local" | "oidc", "native_oidc_loopback": bool, "device_login": bool }
```

## 入口信任与认证边界

Holon 把认证、消息来源、信任级别、优先级和权威当作彼此独立的运行时事实。HTTP
入口处理器可以认证调用方，但仍会显式构造消息的来源信息，而不是信任调用方提供的来源字段。

| 入口类别 | 路由 | 认证边界 | 来源/信任/权威 | 优先级 | 支持的状态 |
|---------------|--------|---------------|------------------------|----------|-------------------|
| 公共 enqueue | `POST /api/enqueue`、`POST /api/agents/:id/enqueue` | bearer 模式下用 Bearer token；local 模式下用本地进程边界。 | 调用方只能提供 channel 或 webhook 来源。调用方提供的 `trust` 会被拒绝。channel 来源成为不可信的外部证据；webhook 来源成为集成信号。`system_tick`、`callback_event` 等运行时自有类型会被拒绝。 | `next`、`normal` 或 `background`；`interject` 会被拒绝。 | 面向非 operator 证据的候选稳定外部入口。 |
| 收件箱 Webhook 能力 | `POST /api/inbox/webhooks/:webhook_token`（以及已废弃兼容别名 `POST /api/callbacks/wake/:callback_token`） | URL 路径中的 capability token 解析为活跃的收件箱 Webhook（或兼容别名下的活跃旧版 `wake_hint` 外部触发器）。不要记录、重复或发布完整的 Webhook URL。 | 投递作为集成信号提交至 Agent 的 Event Inbox，并由 `inbox_wake_bridge` 异步调度唤醒；载荷始终属于供 agent 检查的不可信外部证据。 | 调用方不选择队列优先级。 | 面向需要投递 Webhook 事件或唤醒 agent 的持久外部系统的能力接口。 |
| Operator 传输绑定 | `POST /api/control/agents/:id/operator-bindings` | 控制平面认证。投递凭据存储在绑定上，并从审计事件中脱敏。 | 创建或更新绑定，该绑定随后授权远程 operator 入口。 | 不适用。 | 实验性的 operator 适配器设置接口。 |
| Operator 传输入口 | `POST /api/control/agents/:id/operator-ingress` | 控制平面认证，外加活跃绑定、匹配的目标 agent、匹配的 operator 参与者，以及（在提供时）匹配的 provider。 | 入队一条 `trusted_operator` 的 `operator_prompt`，带有 `operator_instruction` 权威和远程 operator 传输元数据。 | 始终为 `interject`。 | 实验性的已认证 operator 适配器入口。 |

## 端点参考

### 发现

**`GET /api/`** — 根

返回默认 agent ID。

```json
{ "ok": true, "default_agent": "main" }
```

**`GET /api/handshake`** — 协议握手

返回认证模式、能力和运行时信息。

```json
{
  "ok": true,
  "protocol": { "name": "holon-control", "version": 1 },
  "auth": { "mode": "bearer", "required": true },
  "capabilities": ["agents.list", "agents.state", "agents.events", "agents.control", "tui.remote"],
  "runtime": {
    "default_agent": "main",
    "workspace_dir": "/path/to/workspace",
    "home_dir": "/path/to/holon/home",
    "listen": "127.0.0.1:7878",
    "advertise_url": null
  }
}
```

**`GET /api/models`** — 可用模型

返回缓存的模型目录和运行时可用性，不联系 provider。

**`POST /api/models/refresh`** — 刷新可用模型

即使发现缓存仍在有效期内，也会重新探测你已启用的 provider，然后返回与
`GET /api/models` 相同的目录结构。以下任一情况即视为已启用：在 `config.json`
中声明了 `providers.<id>`、被已配置的模型路由引用，或被当前会话中之前的刷新
指定过。已启用的免凭据、支持匿名访问的内置 provider（如 `ollama`、`vllm`、
`magpie`）无需修改 `config.json`，即可在当前会话中提供已发现的模型。某个
provider 发现失败不会阻止其他可用模型被返回。

```json
{
  "available_models": [
    { "id": "claude-sonnet-4-20250514", "display_name": "Claude Sonnet 4", … }
  ],
  "model_availability": { "claude-sonnet-4-20250514": true, … }
}
```

**`GET /api/models/providers`** — 列出已解析的模型提供商

返回经过解析的提供商投影（`providers`）及其背后的发现缓存状态（`model_discovery_cache`），
与 `holon config model-providers list` 及 `ListModelProviders` 同源。

- `operation`（可选查询参数）：`view_image` 或 `generate_image`。仅保留至少有一个可调用模型的提供商；当 `include_unavailable=true` 时忽略。
- `include_unavailable`（可选查询参数，默认 `false`）：诊断视图，跳过可用性与 `operation` 过滤。

**`GET /api/models/providers/:provider/models`** — 列出单个提供商的已解析模型

按 `GET /api/models/providers` 返回的提供商 ID 获取解析后的 `ProviderModelEntry` 列表，
支持按 `model_ref` 游标分页，与 `holon config models list` 及 `ListProviderModels` 同源。

- `operation`（可选查询参数）：`view_image` 或 `generate_image`（当 `include_unavailable=true` 时忽略）。
- `include_unavailable`（可选查询参数，默认 `false`）：诊断视图，跳过可用性与 `operation` 过滤。
- `limit`（可选查询参数，默认 `100`，范围 `1..=500`）：每页返回的最大模型数，超出范围的值会被钳制。
- `cursor`（可选查询参数）：上一页 `next_cursor` 返回的不透明 `model_ref` 游标。

响应包含 `{ provider, models, limit, returned, next_cursor }`。若提供商 ID 不存在，
返回 `404` 与错误码 `unknown_provider`；若游标无法匹配筛选后的模型序列，返回 `400`
与 `invalid_cursor`。

### Agent

**`GET /api/agents/list`** — 列出 agent 条目

返回轻量的公共 agent 条目，供选择和导航使用，不加载每个 agent 完整的运行时摘要。
可选查询参数 `parent` 按直接父 agent ID 筛选；结果仍仅包含公共 agent 条目。

**`GET /api/agents/:id/status`** — 单个 agent 状态

默认返回 compact 的公开 agent 状态投影。传入 `detail=full` 时返回完整的
`AgentSummary` 读模型。`detail=full` 已弃用（#5336）：弃用期内仍按原样返回，
将在后续允许破坏兼容的版本中移除；请改用 compact 加
[Full status 弃用](./full-status-deprecation.md)中列出的专用查询。
`GET /api/agents/:id` 与默认代理别名 `GET /api/status` 同样适用。

**`GET /api/agents/:id/state`** — 轻量 agent 状态引导

返回一个有界引导页：agent 摘要、会话信息（当前 run、待处理数量）、活跃任务摘要、近期 timer、
精简工作项、等待意图、外部触发器和 workspace 占用情况。Operator 通知、执行详情、
任务详情和完整工作项记录可从事件或专用路由获取。

**`GET /api/agents/:id/model`** — Agent 模型读取状态

返回该 Agent 的模型状态（`source`、运行时默认值、生效/请求/活跃路由、回退链、
覆盖配置、service tier 与解析后的策略），无需构建完整或紧凑的 Agent 摘要。
未加载的 Agent 仅读取持久化的模型元数据，不会拉起 Agent 运行时。

**`GET /api/agents/:id/briefs`** — 近期简报

返回该 agent 的近期简报（确认和结果）。

**`GET /api/agents/brief-read-states`** — 所有 Agent 的简报已读状态

返回当前调用者主体和可见性作用域下所有可见 Agent 的权威 Brief 已读游标与精确未读数。
Web 端与移动客户端借此保持跨端未读标记与角标同步。

**`GET /api/agents/:id/brief-read-state`** — 单个 Agent 的简报已读状态

返回指定 Agent 的权威已读游标（`read_through_event_seq`）、事件日志头位置（`event_head_seq`）与未读数。

**`POST /api/agents/:id/brief-read-cursor`** — 推进简报已读游标

单调递增推进当前调用者针对该 Agent 的已读游标。若请求的序列号超过已提交事件日志头，服务端会自动安全夹断至日志头。请求体：

```json
{ "read_through_event_seq": 42 }
```

返回 `MarkBriefReadResult`，包含更新后的 `BriefReadState` 和实际应用的 `applied_read_through_event_seq`。

**`GET /api/agents/:id/tasks`** — 活跃任务

返回带状态、类型和计时元数据的活跃及近期任务。

**`GET /api/agents/:id/tasks/:task_id`** — 任务状态

返回某个受管任务的结构化任务生命周期快照。

**`GET /api/agents/:id/tasks/:task_id/output`** — 任务输出

返回有界的任务输出结果。查询参数：

| 参数 | 说明 |
|-------|-------------|
| `block` | 是否在返回前等待输出/完成 |
| `timeout_ms` | `block=true` 时可选的、有界的等待时长 |

**`GET /api/agents/:id/timers`** — 近期 timer

返回近期 timer 记录。

**`GET /api/agents/:id/conversation`** — 对话读模型概要

返回对话总览、当前轮次状态与可见历史消息。

**`GET /api/agents/:id/conversation/stream`** — 对话流式更新

用于监听活跃对话轮次、流式文本输出与模型思考过程的 Server-Sent Events 流。

**`GET /api/agents/:id/turns/:turn_id/activities`** — 轮次活动详情

返回特定对话轮次中细粒度的工具调用与内部活动。

**`GET /api/agents/:id/timers/:timer_id`** — Timer 详情

按 id 返回单个 timer 记录；当目标 agent 下找不到该 timer 时，返回共享的错误信封。

**`GET /api/agents/:id/events`** — 事件日志

返回近期运行时事件（turn 条目、系统事件）。查询参数：

| 参数 | 说明 |
|-------|-------------|
| `before_seq` | 返回持久 `event_seq` 低于该值的事件 |
| `after_seq` | 返回持久 `event_seq` 高于该值的事件 |
| `limit` | 最多返回的事件数（默认 128） |
| `order` | `asc` 或 `desc`（默认） |
| `event_kind` | 可选的事件类型精确纳入过滤 |

JSON 响应是一个 `EventsPageResponse`：

| 字段 | 契约 |
|-------|----------|
| `events` | 匹配可选 `event_kind` 过滤的完整 payload `StreamEventEnvelope` 记录数组 |
| `oldest_seq` / `newest_seq` | 返回页中最低/最高的持久 `event_seq`；空页时为 `null` |
| `next_before_seq` / `next_after_seq` | 排他扫描续页游标：分别用于降序/升序，指向最后已消费候选；仅对应的 `has_older` / `has_newer` 为 true 且扫描已推进时非空，否则为 `null` |
| `cursor_seq` | 在服务该页时捕获的原始事件日志高水位；客户端可在此游标之后开始原始流 |
| `has_older` / `has_newer` | 页面之前/之后是否还有记录；扫描方向受预算限制时可能保守地表示还有候选 |
| `order` | 回显所请求的 order |
| `limit` | 服务端钳制后的有效 limit |

`before_seq` 和 `after_seq` 是排他游标。两者都提供时，页面包含满足
`after_seq < event_seq < before_seq` 的事件。事件页从持久事件日志加载，因此未知游标
可能得到空页，而不是游标错误。

扫描和 payload 预算可能使短页或空页仍带有非空续页游标。`order=desc` 时使用
`before_seq=next_before_seq` 续页；`order=asc` 时使用 `after_seq=next_after_seq`。
保持过滤条件、排序及另一侧边界不变。这些游标表示已消费的候选，不是返回事件的边界，
也不包含未消费的前瞻候选。不要仅因 `events` 为空就停止，也不要用 `oldest_seq`、
`newest_seq` 或 SSE 的 `cursor_seq` 替代；游标不推进时应报错，避免循环。
非扫描方向的续页游标始终为 `null`，但不代表该方向的 `has_*` 为 false。
扫描方向耗尽时续页游标为 `null`。旧版本响应可能省略这两个新增的可空字段。

安全 kind 筛选后，每页最多消费 **256 条候选**及 **8 MiB** canonical JSON 原始
UTF-8 输入字节；在 hash、JSON 节点遍历和解码前准入，等于 8 MiB 可接纳。
legacy 或 normalized/canonical 不一致的候选仍须验证，即使不匹配也计入预算。
下一候选放不进剩余预算时不消费；至多一条未消费前瞻不推进续页水位。
这些预算不是总内存或墙钟硬上限。

若首条候选本身超过整页 8 MiB 预算，请求沿现有错误 envelope 返回 **HTTP 500**、
`code=event_page_resource_exhausted`、`domain=runtime`、`retryable=false`，
不携带事件正文或成功页续页游标。客户端不得自动重试同一游标。
先前页面可成功，但该超大记录当前无法经此接口读取；不会跳过、截断或放宽预算。

**`GET /api/agents/:id/events/stream`** — 服务端发送事件

原始 agent 事件的 SSE 流。支持 `after_seq` 和 `limit` 查询参数。
SSE 的 `id` 字段是每个 agent 的持久 `event_seq`，SSE 的 `event` 字段被设为
原始审计事件类型（例如 `turn_entry`、`wake_requested`、`task_create_requested`），
而不是一小组固定名称。

每个 SSE `data` 帧是一个 JSON `StreamEventEnvelope`，包含以下稳定字段：

| 字段 | 契约 |
|-------|----------|
| `id` | 审计事件 id。它不是 SSE 帧 id。 |
| `event_seq` | 每个 agent 的持久序列号；等于 SSE 的 `id` 字段 |
| `ts` | RFC 3339 时间戳 |
| `agent_id` | 拥有该事件日志的 agent |
| `type` | 原始审计事件类型；等于 SSE 的 `event` 字段 |
| `provenance` | 在原始 payload 中存在时，从中提取的稳定来源字段 |
| `payload` | 完整事件 payload |

省略 `after_seq` 时，流从当前尾部之后开始，只发出未来事件。`after_seq=0` 时，
从当前重放窗口的开头重放。对于非零 `after_seq`，游标必须仍在重放窗口内；否则在打开
SSE 流之前，路由返回 `404`，带 `code: cursor_not_found` 以及
`after_seq`/`event_seq` 扩展字段。如果已经打开的流落后于重放窗口，服务端会关闭该流。
客户端必须把 EOF 视为可能的缺口信号：在最后一个连续的 SSE `id` 之后拉取持久事件页，
然后从恢复的高水位重新打开流。

**`GET /api/events/stream`** 是一个跨公共 agent 的仅实时流。它没有全局持久游标，
也没有历史重放。如果它的接收方滞后，服务端会关闭该流；客户端必须在重新打开全局流之前，
从每个受影响 agent 最后一个连续的 `event_seq` 回填该 agent。

过滤行为：

- 事件 payload 始终完整包含。
- `/api/agents/:id/events` 可以用 `event_kind` 选择一种原始事件类型。
- 分页和流都不应用 operator 展示级别；客户端在本地过滤。

迁移说明：

- 这是相对早期投影契约的一次破坏性事件 API 变更。请移除 `projection=operator`
  和 `projection=local_debug` 查询参数。
- `StreamEventEnvelope.projection` 不再存在。检查过
  `projection.raw_payload_included` 的客户端应把所有事件信封视为
  完整 payload 信封。
- 移除服务端展示级别查询参数；不提供兼容期，不支持的查询参数会被拒绝。
- 要复现面向 operator 的页面密度，请对分页和
  `/api/agents/:id/events/stream` 在本地应用展示层过滤。

**`GET /api/agents/:id/transcript`** — Turn 记录

返回当前 turn 的记录条目。

**`GET /api/agents/:id/worktree-summary`** — Worktree 摘要

返回该 agent workspace 的受管 worktree 条目。

### Enqueue（公共入口）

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

### 控制平面（已认证）

bearer 模式下，所有 `/api/control/*` 路由都要求 control token。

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

**`POST /api/control/agents/:id/control`** — 控制动作

发送一个控制动作。请求体：

```json
{ "action": "stop", "authority_class": "operator_instruction" }
```

**`POST /api/control/agents/:id/current-run/abort`** — 中止当前 run

中止当前 agent 运行循环。新调用方应使用
`mode: "stop_after_abort"`。旧的 `pause_after_abort` 值作为兼容别名被接受，
并按 `stop_after_abort` 处理。

```json
{ "mode": "stop_after_abort" }
```

**`POST /api/control/agents/:id/create`** — 创建 agent

创建一个由宿主管理的 agent。agent id 来自 URL 路径。

```json
{ "template": null, "authority_class": "operator_instruction" }
```

可选字段 `initial_response_language`（BCP-47 标签或 POSIX locale）是针对新 Agent
首次默认引导回复语言的一次性提示。该端点始终通过默认引导轮次创建 Agent 且拒绝未知请求字段，
因此不接受显式 `initial_message`，该提示会直接作用于首次回复。它作为运行时自有的引导元数据
保存，不会成为 Agent 偏好、身份字段或持久化沟通指引；无法映射的值会被直接忽略，不会导致请求失败。

创建某个删除任务已完全完成的 id 会开启一个新化身
（`identity.incarnation` 递增；旧状态绝不会被复活）。当删除仍在进行中或已失败时，
请求会以 `409` / `deletion_incomplete` 失败。

**`GET /api/control/agents/tree`** — Agent 层次结构树

返回完整的 Agent 树，包括公开自属 Agent、受监督子 Agent 及其血统关系。

**`GET /api/control/agents/:id/detail`** — 规范 Agent 详情

返回 Agent 的完整规范投影：身份、显示名称、化身代际、配置、模型覆盖、状态与血统。

**`PATCH /api/control/agents/:id/name`** — 重命名 Agent 显示名称

更新公开自属 Agent 的显示名称。规范 `agent_id` 保持不变。

```json
{ "name": "Lead Reviewer" }
```

**`POST /api/control/agents/:id/repair`** — 修复 Agent 引导步骤

重试创建后未完成的引导步骤（模板文件、工作区绑定、初始消息），无需重新创建 Agent 身份。

**`POST /api/control/agents/:id/quarantine/retry`** — 重试构造阶段被隔离的 Agent

对在构造阶段因 provider recovery 证据无法验证而被隔离的 Agent incarnation，重新执行正常的构造与引导校验。该请求不修复、也不绕过证据；如果校验仍然失败，Agent 会保持隔离。调用需要可信本地控制或经过认证的 operator 控制；仅当当前 incarnation 处于构造隔离状态时才允许重试，否则返回 `agent_not_constructor_quarantined`。

响应：

```json
{ "status": "recovered", "agent_id": "main", "incarnation": 1 }
```

**`DELETE /api/control/agents/:id`** — 永久删除 Agent

围栏化 Agent，并创建或返回其持久化删除作业（`AgentDeletionResponse`）。在请求体中传入
`cascade_supervised_children: true`（兼容旧别名 `cascade_private_children`）可级联删除
受监督依附的子 Agent（匹配 `Active | CleanupRequired` 监督关系与 `SupervisionAttached`
生命周期，不会误删保留血缘但已独立的 Agent），传入 `archive: true` 可在清理前导出私有
历史与 AgentHome。未加 `force` 时传入 `expected_incarnation` 会走与 `DeleteAgent` 工具
统一的代际围栏安全清理路径，并可能返回提示性的 `caller_supervision_warning`。

传入 `force: true` 可通过控制面准入指定任意非默认 Agent；配置的默认 Agent 及
默认类型目标仍被禁止：

- **预览**（`"force": true, "dry_run": true`，可选 `expected_incarnation`、
  `cascade_supervised_children` 与 `no_archive`）：执行只读影响预览，零副作用，返回
  `ForceDeletePreviewResponse`，其中包含绑定范围的 `confirmation_token`。
- **执行**（`"force": true, "confirm": true, "expected_incarnation": <N>, "reason": "..."`
  以及可选的 `confirmation_token`、`cascade_supervised_children` 与 `no_archive`）：默认
  归档用户交付物（`no_archive: true` 可跳过；不能与 `archive` 同用），并记录一条持久化
  `agent_force_delete_requested` 审计。在终止任何活跃轮次之前，运行时会校验目标资格、
  级联要求、已有作业的策略冲突、确认范围以及不可中止的活跃阻塞项，因此被拒绝的请求不会
  停止工作。对已停止或卡住的作业（`needs_attention`、`quarantined`、`retryable_failed`）
  或孤立的 `Deleting`/`Deleted` 状态，`force: true` 会在原 `deletion_id` 上原地接管该
  作业并记录 `force_delete_takeover`；它仍会拒绝策略不同的运行中作业、已停止且启用归档的
  `Archive` 作业，以及针对启用归档作业的 `no_archive`。冲突的 Workspace 根注册会被隔离
  为保留资源；包含已关联 Git 检出目录的 AgentHome 会被保留；若释放 ID 重建时该目录仍
  存在，运行时会先把它移入 Agent 隔离目录再引导新 incarnation。

**`GET /api/control/agents/:id/delete-status`** — 查询删除作业状态

返回当前 `identity` 与删除 `job`（`pending`、`running`、`retryable_failed`、
`needs_attention`、`quarantined`、`completed` 或 `abandoned`）。`needs_attention`
表示删除已停止，等待操作者做出归属或清理决策；`quarantined` 表示强制删除作业已到达
逻辑终态（身份不再被准入，并从常规名册中隐藏），但物理清理无法证明，且持久化的阻塞
证据仍保留供操作者恢复。当作业停在 `needs_attention` 或 `quarantined` 时，可查看
`job.required_input`（处于隔离状态时还有 `job.quarantine`）了解需要操作者
做出的决策。

**`POST /api/control/agents/:id/deletion/resolve`** — 处理已暂停的删除作业

处理停在 `needs_attention` 或 `quarantined` 的 Agent 删除作业（针对 `quarantine_worktree`
还可处理删除完成后的残留）。在阻塞阶段有效的前提下，既有决策对两种停住状态都适用。
对已停止的作业，也可用
`DELETE /api/control/agents/:id`（`force: true`）原地接管；
`force_delete_takeover` 会记录这次转换，策略不同的运行中作业仍会被互斥拒绝。支持的
`decision` 取值：

- `"abandon"`：放弃本次删除，将作业标记为 `abandoned`，把 Agent 身份恢复为 `Active`，
  并返回仍需手动清理的 `cleanup` 范围。仅在**跨越不可逆清理边界之前**有效。一旦作业
  越过 `index`（进入 `home` 或 `finalize`），或运行时在作业阶段仍为 `index` 时已观察到
  私有历史清除证明，`"abandon"` 会被以 `409 Conflict`（`irreversible_cleanup_started`）
  拒绝，且身份永远不能恢复为 `Active`。越过该边界后，`job.required_input` 会在因
  `retry_budget_exhausted` 停止时报告 `retry_quarantined`，在因 `terminal_invariant`
  停止时报告 `repair_reconcile`（请使用 `decision.retry_quarantined` 或
  `/api/control/agents/:id/deletion/repair`）。
- `{"quarantine_worktree": {"execution_root_id": "..."}}`：保留检出，解决某个确切的阻塞
  注册，不改动文件或分支，并继续 Workspace 归属停止或释放删除完成后的残留。
- `{"resume_workspace": {"incarnation": <N>, "deletion_id": "...", "execution_root_id": "..."}}`：
  保留未归属的注册，并在确认磁盘与 Git 中均不存在检出后只继续指定的删除作业。
- `{"retain_conflicting_root": {"incarnation": <N>, "deletion_id": "...", "execution_root_id": "..."}}`：
  将冲突的根注册隔离为保留资源且不做改动，不改动 Git 或磁盘，只释放已证实属于已停止目标的
  引用，使原作业可以继续。
- `{"reverify_workspace": {"incarnation": <N>, "deletion_id": "..."}}`：对原作业重新核验
  已停止的 Workspace 占用冲突或旧版 `released_at` 格式误报，不跳过阶段，也不重置重试预算。
- `{"retry_archive": {"incarnation": <N>, "deletion_id": "..."}}`：重试原作业中失败的归档
  阶段，不改变已封存的归档目标。
- `{"retry_quarantined": {"incarnation": <N>, "deletion_id": "..."}}`：显式重试停在
  `quarantined` 的强制删除作业。
- `{"migrate_handoff_policy": {"incarnation": <N>, "deletion_id": "...", "expected_from_policy_version": 1, "target_policy_version": 2, "reason": "...", "confirmation_token": "..."}}`：
  在完成只读预检确认后，将暂停的移交前 Workspace 删除作业从 `policy_version` 1 迁移到 2，
  不跳过 Workspace。

```json
{ "decision": "abandon" }
```

**`GET /api/control/agents/:id/deletion/repair`** — 检查删除修复状态

仅限操作者，用于只读检查（`Cache-Control: no-store`）处于历史删除悬置、已停止或进行中
删除状态的 Agent。它不会改动身份、删除、审计、队列、任务或工作区状态。

返回 `AgentDeletionRepairResponse`（`applied: false`、`dry_run: true`、
`idempotent: false`、`agent_id`、`diagnostic`、`before`、`after`；`GET` 不包含
`audit_id`）。`diagnostic` 对象包含应用修复所需的证据快照：`expected_incarnation`、
`deletion_id`、`observed_phase`、`identity_revision`、`job_revision`、
`evidence_revision` 与 `evidence_hash`。它还会报告 `safe_to_repair`、
`irreversible_cleanup_started`、`verdict`（`repair_required`、`manual_intervention`
或 `blocked_workspace_handoff`）、`next_action`（`repair_reconcile`、
`inspect_only`、`retry_quarantined` 或 `manual_intervention`）、`blockers`，以及
`confirmation_token`（仅当 `safe_to_repair` 为 `true` 时出现）。如果该 Agent 没有
可检查的历史悬置、已停止或进行中的删除状态，则返回 `409 Conflict`
（`deletion_repair_blocked`，`blockers: ["not_in_historical_limbo"]`）。

**`POST /api/control/agents/:id/deletion/repair`** — 试运行或应用删除修复

仅限操作者的修复/协调端点，接收 `AgentDeletionRepairRequest`。`apply` 默认是 `false`
（试运行）。试运行和应用请求都会写入一条 `agent_deletion_repair` 审计记录，并返回
`audit_id`。将 `apply` 设为 `true` 时，必须提供来自检查的精确证据快照以及
`confirmation_token`：

```json
{
  "apply": true,
  "expected_incarnation": 1,
  "deletion_id": "del-abc123",
  "observed_phase": "index",
  "identity_revision": 4,
  "job_revision": 1734912000000000000,
  "evidence_revision": 9876543210,
  "evidence_hash": "a1b2c3...",
  "confirmation_token": "repair:agent-a:del-abc123:a1b2c3..."
}
```

`observed_phase` 接受 `fence`、`quiesce`、`ingress`、`scheduler`、`workspace`、
`archive`、`index`、`home` 或 `finalize`。应用修复会把身份改为 `Deleting`，把作业以
观察到的阶段改为 `pending`，不会让阶段后退；它会通知删除协调器，且永远不会恢复
`Active` 或绕过 Workspace 移交。返回包含 `applied`、`dry_run`、`idempotent`、
`agent_id`、`diagnostic`、`before`、`after` 与 `audit_id` 的
`AgentDeletionRepairResponse`。在运行时存在状态不变的前提下，使用相同证据和令牌重放
已应用的请求会返回原响应，且 `idempotent: true`。以下情况按 fail-closed 拒绝：

- `409 Conflict`（`stale_repair_evidence`）：任一证据字段、`confirmation_token` 或
  运行时存在状态发生变化；请重新执行 `GET` 检查，并用当前证据应用。
- `409 Conflict`（`deletion_repair_blocked`，存在阻塞项时附带 `blockers`）：活跃运行时、
  未结算的 Workspace 移交、残留任务或队列条目、缺失删除作业或不可修复状态会阻止应用。

**`GET /api/control/agents/:id/deletion/migrate-policy-preflight`** — 预检移交策略迁移

对暂停的移交前 Workspace 删除作业从 `policy_version` 1 迁移到 2 进行只读预检。查询参数：
必填 `expected_incarnation` 与 `deletion_id`，可选 `target_policy_version`（默认 `2`）。
返回是否具备资格、原因码，以及 `decision.migrate_handoff_policy` 所需的基于证据的
`confirmation_token`。

**`GET /api/control/agent-deletions`** — 列出需要处理的删除作业

列出停在 `needs_attention` 或 `quarantined` 的删除作业及其诊断信息（`deletion_id`、
`agent_id`、`phase`、`attempts`、`failure_kind`、`last_error`、`workspace_conflict`）。
查询参数 `status` 接受 `needs_attention` 或 `quarantined`，其他值以 `400 Bad Request`
拒绝；省略 `status` 时同时返回 `needs_attention` 与 `quarantined` 作业。

**`GET /api/control/agent-deletions/{deletion_id}`** — 读取持久化删除记录

返回持久化删除记录（`AgentDeletionRecordResponse`），包括 `agent_force_delete_requested`
审计、移交策略与迁移元数据、最终身份状态、恢复决策与资源计数。在 AgentHome 移除、运行时
历史 GC 与同名重建之后仍可查询。

**`GET /api/control/agent-deletions/resources`** — 列出删除资源

仅限已认证操作员。默认列出身份删除完成后的未结删除资源。查询参数：

- `deletion_id` 与 `incarnation`（需同时提供）：返回该删除作业的历史资源，包括已结算的根。
- `include_incomplete=true`：将只读视图扩大到身份删除完成前的已移交记录（身份删除完成前
  仍禁止处置）。
- `execution_root_id`：可选，按单个执行根精确过滤。

**`POST /api/control/agent-deletions/resources`** — 重试一个保留的根

仅限已认证操作员。对身份删除完成后符合条件且可重试的保留根接受一次带版本的重试：

```json
{
  "deletion_id": "del-abc123",
  "incarnation": 1,
  "execution_root_id": "git_worktree_root:ws_1:/repo/path",
  "expected_version": 2
}
```

返回 `202 Accepted` 与 `{"accepted": true}`，版本过期或资源不符合条件时返回 `409 Conflict`。
永不强制移除，也不会重新打开身份删除。

**`POST /api/control/agents/:id/timers`** — 创建定时器

为该 Agent 创建持久的延时或周期性定时器。

```json
{ "duration_ms": 60000, "interval_ms": null, "title": "心跳", "instruction": "执行心跳检查" }
```

**`POST /api/control/agents/:id/timers/:timer_id/pause`** — 暂停定时器

按 id 暂停活跃定时器，保留调度配置与等待条件。

**`POST /api/control/agents/:id/timers/:timer_id/resume`** — 恢复定时器

按 id 恢复已暂停的定时器。

**`POST /api/control/agents/:id/timers/:timer_id/cancel`** — 取消定时器

按 id 取消活跃的定时器。

**`POST /api/control/agents/:id/tasks`** — 创建命令任务

为该 agent 启动一个后台命令任务。

```json
{
  "summary": "Build project",
  "cmd": "cargo build",
  "workdir": null,
  "shell": null,
  "login": false
}
```

**`POST /api/control/agents/:id/tasks/:task_id/input`** — 发送任务输入

以可信 operator 权威向受管任务投递文本输入。命令任务在创建时启用了交互输入的情况下
接收 stdin 或 TTY 文本；受监督的子 agent 任务接收一条后续输入。

```json
{ "text": "continue\n", "authority_class": "operator_instruction" }
```

**`POST /api/control/agents/:id/tasks/:task_id/stop`** — 停止任务

为受管任务请求取消，并返回结构化的任务停止回执。

```json
{ "authority_class": "operator_instruction" }
```

**`POST /api/control/agents/:id/work-items`** — 创建工作项

为该 agent 创建一个持久工作项。

```json
{
  "objective": "Fix the build",
  "authority_class": "operator_instruction"
}
```

**`POST /api/control/agents/:id/work-items/:work_item_id/pick`** — 选定工作项

把一个已有的打开工作项设为该 agent 的当前焦点。响应会返回先前焦点、当前焦点、
当前工作项 id 以及记录下来的焦点转换。

```json
{ "reason": "external scheduler selected next work", "authority_class": "integration_signal" }
```

**`PATCH /api/control/agents/:id/work-items/:work_item_id`** — 更新工作项

修改一个或多个 WorkItem 字段。空更新会被拒绝。`blocked_by` 仅作说明备注
（字符串设置说明，`null` 清除，省略则保持不变），不会暂停或恢复调度。传入
`recheck_after`（包括 `null`）会被 `400 Bad Request` 拒绝；请改用带 `recheck_after_ms` 的 `WaitFor`。

```json
{
  "objective": "Fix the build and update docs",
  "plan_status": "ready",
  "todo_list": [{ "text": "Run cargo check", "state": "completed" }],
  "blocked_by": "waiting for CI",
  "authority_class": "operator_instruction"
}
```

**`POST /api/control/agents/:id/work-items/:work_item_id/complete`** — 完成工作项

对于一个打开的工作项，原子性地把所提供的报告持久化为规范结果简报，绑定完成意图，
应用完成调度的副作用，并返回处于 `completed` 状态的 `WorkItemRecord`。同一端点也会
终结一个已有的旧版 `completing` 记录。空报告、取消、未完成关闭和删除都刻意不在该
生命周期接口的范围内。

```json
{
  "report_text": "Build fixed and all checks passed.",
  "authority_class": "operator_instruction"
}
```

**`POST /api/control/agents/:id/timers`** — 创建 timer

创建一个会向 agent 投递 `TimerTick` 的 timer。

```json
{
  "duration_ms": 60000,
  "interval_ms": null,
  "title": "心跳",
  "instruction": "reminder",
  "authority_class": "operator_instruction"
}
```

`summary` 仍作为 `instruction` 的旧别名被接受（切勿同时发送两者）。

**`PATCH /api/control/agents/:id/timers/:timer_id`** — 编辑定时器标题或触发指令

对活跃或已暂停的定时器局部更新 `title` 与/或 `instruction`（兼容旧别名 `summary`；传 `null` 清除），
不改变调度计划，也不影响已入队的唤醒。

**`POST /api/control/agents/:id/timers/:timer_id/pause`** — 暂停 timer

暂停活跃 timer 并返回更新后的 `TimerRecord`（`status: "paused"`、`next_fire_at: null`，非日历 timer 会把剩余延迟冻结在 `paused_remaining_ms`）。对已暂停的 timer 调用幂等；找不到 timer 返回 `404`；已完成或已取消的 timer 返回 `409 Conflict`。暂停不会撤回已入队或已领取的唤醒。

**`POST /api/control/agents/:id/timers/:timer_id/resume`** — 恢复 timer

恢复已暂停 timer 并返回更新后的 `TimerRecord`（`status: "active"`）。日历 timer 会选取恢复时刻之后的下一个有效匹配时间，相对/间隔 timer 则按 `paused_remaining_ms` 继续倒计时；暂停期间错过的触发不会补跑。对已活跃的 timer 调用幂等；已完成或已取消的 timer 返回 `409 Conflict`。

**`POST /api/control/agents/:id/timers/:timer_id/cancel`** — 取消 timer

取消一个活跃或已暂停的 timer 并返回更新后的 `TimerRecord`。对已取消的 timer，取消是幂等的。
找不到 timer 时返回共享的 404 错误信封；已完成的 timer 返回共享的 400 生命周期错误，
因为它已经触发过。取消会立即更新 timer 列表/详情投影，并发出 `timer_cancelled`。

```json
{ "authority_class": "operator_instruction" }
```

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

**`POST /api/control/agents/:id/workspace/attach`** — 附加 workspace

```json
{ "path": "/path/to/workspace" }
```

**`POST /api/control/agents/:id/workspace/exit`** — 退出当前 workspace

返回 agent home workspace。接受一个可选请求体：

```json
{ "authority_class": "operator_instruction" }
```

**`POST /api/control/agents/:id/workspace/detach`** — 分离 workspace

移除一个 workspace 注册而不切换。请求体：

```json
{ "workspace_id": "ws-abc123", "authority_class": "operator_instruction" }
```

**`GET /api/control/agents/:id/workspace/state`** — workspace 状态

读取目标 Agent 的活动 Workspace、执行根、cwd、已附加 Workspace、已登记
Worktree 与占用情况。返回与内置工具 `GetWorkspaceState` 一致的
`WorkspaceStateResult` 载荷；该工具不会被移除。
可选查询参数控制 tombstone、实时 Git 检查与缓存刷新：
`include_removed=true` 纳入历史上已软删除（`removed`）的执行根 tombstone
（Agent 可见的活动投影 tombstone 始终保留）；`include_git_status=true` 对可用
的链接 Worktree 执行逐 Worktree 的实时 `git status` 检查，而不是只返回持久化
的历史 `last_cleanup` 证据；`refresh=true` 绕过宿主短生命周期的只读 Git 展示
缓存。单独使用 `refresh=true` 时只刷新 Worktree 清单与标记扫描，不运行
`git status`。

**`POST /api/control/agents/:id/workspace/switch`** — 切换 workspace

以 `SwitchWorkspace` 工具的运行时校验激活已附加 Workspace、已登记执行根或
其内部路径。要求恰好一个选择器：

```json
{ "workspace_id": "ws-abc123" }
```

选择器也可换为 `execution_root_id` 或 `path`；可选 `cwd` 收窄工作目录。

**`POST /api/control/agents/:id/worktrees`** — 创建 worktree

复刻 `CreateWorktree` 内置工具：

```json
{
  "workspace_id": "ws-abc123",
  "branch": "fix-issue",
  "base_ref": "origin/main",
  "label": "可选标签",
  "path": "/绝对/可选/路径",
  "activate": true,
  "on_existing": "reuse"
}
```

`activate` 默认为 `true`；`on_existing` 为 `reuse`（默认）或 `error`。

**`POST /api/control/agents/:id/worktrees/remove`** — 移除 worktree

复刻 `RemoveWorktree` 内置工具。`execution_root_id` 与 `path` 恰好提供
一个：

```json
{ "execution_root_id": "git_worktree_root:ws-abc123:/repo/path" }
```

可选 `return_to`（移除活动根时必填）、`branch_policy`（默认 `keep`，或
`delete_if_merged`）与 `merged_into`。登记校验、占用检查与未合并分支保护
保持不变。

工作区控制面的客户端错误按域分类：未知的 workspace 或执行根选择器返回 404
（`workspace_not_found`、`execution_root_not_found`）；未附加 workspace 等状态
不匹配返回 409（`workspace_not_attached`）；无法解析的 `base_ref` 等非法参数
返回 400。仅非预期内部错误才返回 500 `runtime_error`。

**`POST /api/control/agents/:id/model`** — 设置 agent 模型

```json
{ "model": "claude-sonnet-4-20250514" }
```

**`POST /api/control/agents/:id/model/clear`** — 清除模型覆盖

恢复到默认模型。接受一个可选请求体：

```json
{ "authority_class": "operator_instruction" }
```

**`POST /api/control/agents/:id/acp-model`** — 设置或清除 ACP 模型或思考级别请求

为 `acp` 驱动的 Agent 保存或清除持久化的 Agent 级 harness 模型和/或思考级别请求，不会
激活处于休眠状态的 Agent，也不会联系 harness。`200` 响应仅表示已保存。需要标准控制平面
认证。对非 ACP Agent 调用、模型 ID 或思考级别格式错误时返回 `400 Bad Request`。

请求体（`set` 至少需要 `model_id` 或 `thinking_level` 之一；省略的字段保留现有覆盖）：

```json
{ "action": "set", "model_id": "claude-sonnet-4-6", "thinking_level": "high" }
```

`clear` 时 `target` 接受 `"all"`、`"model"` 或 `"thinking_level"`，省略时默认为 `"model"`
（因此 `{"action": "clear"}` 只清除模型覆盖，保持向后兼容）：

```json
{ "action": "clear", "target": "all" }
```

响应：

```json
{ "ok": true, "agent_id": "main" }
```

**`POST /api/control/agents/:id/acp-model/refresh`** — 刷新 ACP 模型与思考级别可选值

在隔离的只读进程中探测该 Agent 配置的 ACP harness profile，刷新缓存的模型与思考级别
可选值，不激活该 Agent，也不改动其会话状态。需要标准控制平面认证。非 ACP Agent 返回
`400 Bad Request`，Agent 不存在返回 `404 Not Found`，harness 探测失败返回
`502 Bad Gateway`。

响应：

```json
{
  "ok": true,
  "agent_id": "main",
  "profile": "antigravity",
  "choices": [ ... ],
  "thinking_choices": [ ... ]
}
```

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

**`GET /api/control/agents/:id/acp-interactions`** — 列出待处理的 ACP 交互请求

列出已加载的 `acp` 驱动 Agent 当前等待操作者处理的权限审批与表单输入请求（返回 `agent_id`
与 `interactions` 数组）。已加载但没有待处理交互的 Agent 返回空数组；该请求不会唤醒处于休眠状态的 Agent。

**`POST /api/control/agents/:id/acp-interactions/:interaction_id`** — 响应待处理的 ACP 交互请求

提交对单条待处理 ACP 权限审批或表单请求的裁决结果。

- 权限审批使用 `decision`（`allow_once`、`allow_always`、`reject_once` 或 `reject_always`）：

```json
{ "decision": "allow_once" }
```

- 表单输入（elicitation）使用 `action`（`accept`、`decline` 或 `cancel`）；选择 `accept` 时可附带 `content` 表单数据：

```json
{ "action": "accept", "content": { "answer": "yes" } }
```

成功返回 `200` 及 `{"agent_id": "...", "interaction_id": "...", "resolved": true}`。
请求体格式无效时返回 `400`，目标 Agent 或交互 ID 不存在时返回 `404`；若交互已被结算，返回 `409`
并附带 `settled_reason`（`timed_out`、`cancelled` 或 `resolved`）。超时回退后补发的答复不会授予任何权限。

### 收件箱与收件箱 Webhook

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

以下 MCP 订阅与宿主代理的 MCP 工具路由均要求标准控制平面认证，仅使用目标 Agent 的绑定，不借用调用方的权限。访问还受 `$HOLON_HOME/config.json` 中的操作者 grant
约束（fail-closed）。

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

**`GET /api/control/network/tailscale/serve`** — Tailscale Serve 状态

返回当前 Tailscale Serve 的运行状态、本地目标端口以及激活的 tailnet 域名。`control_authentication_available` 表示有效的 TCP 控制认证，不暴露凭据；禁用认证不算可用。

**`POST /api/control/network/tailscale/serve/enable`** — 启用 Tailscale Serve

启用 Tailscale Serve，通过 Tailscale 内网为当前 HTTP 控制平面提供安全的 HTTPS 访问。改写规则前要求有效控制认证及包含 loopback 的监听；不要求打开 LAN access。

**`POST /api/control/network/tailscale/serve/disable`** — 禁用 Tailscale Serve

停止 Tailscale Serve 共享。

### 连接器（Connector）

连接器实例由 operator 注册，并通过 binding 关联到 Agent，与 CLI 的
`holon connector` 和 `holon config connector` 遵循同一边界。此前带 `mcp`
前缀的 per-agent 路由均返回 `404`，不提供兼容别名；客户端必须在同一
版本内迁移到下方路径。

连接器读取与 per-agent 操作采用通用控制平面准入。共享管理写——实例注册、
删除、启用/禁用与共享目录同步——要求受信 Unix socket、有效 control token
（Local 模式）或已认证 session；未经认证的回环 TCP 连接不满足要求。
caller 身份头（`x-holon-caller-agent-id` / `HOLON_CALLER_*`）
仅用于审计，不是鉴权，也不会扩大访问。

连接器配置写在请求被接受时同步提交。不存在离线或延迟写模式：daemon
不可达时请求立即失败，不会缓存等待下次启动重放。

**`GET /api/control/connectors`** — 列出连接器实例

在 `instances` 中返回已注册实例的脱敏元数据，包括 `connector_id`、
`transport`、`enabled` 与 `credential_profile` 引用。不会返回原始 URL
或凭据值。

**`GET /api/control/connectors/:connector_id`** — 获取连接器实例

返回脱敏的 `instance` 及其 `bindings`，不存在时返回 `404 connector_not_found`。

**`PUT /api/control/connectors/:connector_id`** — 注册或更新连接器实例

创建或更新一个连接器实例的注册，并返回其脱敏视图。请求体包含 transport
及其专用设置、可选凭据 profile 名称及启用状态。对于已启用的手动 MCP `stdio`
连接器，daemon 在提交前会校验 `program` 是否存在且为可执行文件，不可用时返回
`400 connector_command_unavailable` 且不落盘（`enabled: false` 允许先保存
待安装命令的配置）。写入同步提交，响应不回显端点、环境变量值或凭据。

**`DELETE /api/control/connectors/:connector_id`** — 删除连接器实例

在同一配置事务中删除一个连接器实例注册及其引用它的全部 agent binding。
返回 `connector_id`、`removed` 与 `removed_bindings`。不会删除该实例引用
的凭据 profile。

**`PUT /api/control/connectors/:connector_id/enabled`** — 设置连接器实例启用状态

启用或禁用一个连接器实例。禁用会停止新的分发与订阅，但不会删除注册
或其凭据。启用手动 MCP `stdio` 连接器时，daemon 会在提交前校验 `program`
是否存在且可执行，不可用时返回 `400 connector_command_unavailable` 且保持
禁用状态。这是共享管理写，要求与其他实例写相同的准入。请求体：

```json
{ "enabled": false }
```

**`PUT /api/control/connectors/:connector_id/launch-approval`** — 批准或撤销 MCP 包命令启动

显式批准或撤销启动 MCP 包连接器实例声明的 stdio 命令。请求体：

```json
{ "allow_launch": true }
```

批准时会校验本地包 lock、manifest 命令与参数、必需的带类型配置以及兼容的非
HTTP 绑定凭据 profile，且不会启动子进程。撤销（`allow_launch: false`）会清除
批准并驱逐活跃的池化会话与订阅 worker。

**`POST /api/control/connectors`** — 同步连接器目录

在 daemon 中刷新目录，并返回 HTTP `200` 及 `instances` 逐目标结果。发送 `{}`
同步所有已启用实例，或在 JSON 请求体中设置 `connector_id` 同步一个已启用实例。
每项结果包含 `connector_id`、`synced`、适用时的 `skipped_operations`，以及在
`synced` 为 `false` 时附带的脱敏 `error: { code, message }`。批量同步按目标独立
执行，成功项不会回滚。要同步特定 Agent 已绑定的连接器，请使用 per-agent 同步路由。
共享同步与实例写入要求相同的受信管理准入。

以下连接器包路由使用标准控制平面准入。安装、卸载、升级与回滚包会写入
`connector_package_write` 审计事件。

**`GET /api/control/connector-packages/catalog`** — 列出连接器目录

从内置目录源发现连接器包，不修改本地包仓库。传入 `?id=<package_id>` 可筛选单个连接器包。返回 `{ origin, connectors }`，每个连接器条目包含 `id`、`name`、`summary`、`latest_version`、`protocol` 与 `versions`（每项包含 `version`、`protocol`、`base_url`、`auth_type`、`capabilities` 与 `operations`，MCP stdio 包在 `protocol` 为 `"mcp"` 时还包含 `command`、`args`、`config`、`credentials` 与 `permissions`）。目录源不可达时返回 `502 catalog_unavailable`。

每个连接器条目还包含 `icon_url`（`/control/connector-packages/catalog/<id>/icon`），
指向需控制平面准入的目录级 logo 路由。

**`GET /api/control/connector-packages/catalog/{id}/icon`** — 获取连接器 logo

返回目录级 PNG logo（`connectors/icons/<id>.png`），响应类型为 `image/png` 并使用 `private` 缓存；该连接器没有合法 logo 时返回 `404 connector_icon_not_found`。缺失或损坏的图标不会影响目录发现，客户端会回退到协议图标。

**`POST /api/control/connector-packages/install`** — 安装连接器包

下载并校验一个目录包到本地包仓库。请求体：

```json
{ "id": "billing", "version": "1.0.0" }
```

`version` 可省略，默认使用目录中的最新版本。返回已安装包的摘要（`source`、`id`、`version`、`name`、`summary`、`protocol`、`base_url`、`auth_type`、`capabilities`、`files`、`installed_at`）以及 `outcome`（`installed` 或 `already_present`）。安装包不会授予任何权限；注册实例、配置凭据与绑定 Agent 是独立步骤。

**`POST /api/control/connector-packages/import`** — 导入自定义连接器包

从宿主本地文件路径（`file`）、粘贴的文档文本（`document`）或匿名 HTTPS（或回环 HTTP）URL（`url`）将自定义 OpenAPI 3 文档导入自定义包仓库。文档会被校验为单份 OpenAPI 3 文件、仅含文内引用且认证为 `none` 或 `bearer`，并按逐文件摘要保存。URL 拉取绝不跟随重定向、不发送凭据，也不持久化 URL 参数。相同内容重复导入是幂等的（`already_present`）；同版本不同内容会被拒绝。导入不会授予任何权限。

```json
{
  "id": "billing-custom",
  "version": "1.0.0",
  "baseUrl": "https://api.billing.example.com",
  "authType": "bearer",
  "name": "Billing Custom",
  "summary": "Partner billing API",
  "document": "openapi: 3.0.3\n..."
}
```

必填字段为 `id`、`version`、`baseUrl` 以及 `file`、`document`、`url` 三者之一。`authType` 默认为 `"none"`；`name` 与 `summary` 可选。

**`GET /api/control/connector-packages`** — 列出已安装的连接器包

仅从本地包仓库返回 `{ packages }`，不访问网络。

**`GET /api/control/connector-packages/:source/:id/:version/export`** — 导出连接器包文件

按记录的摘要重新校验已安装包，并返回不含密钥的声明式文件（`source`、`id`、`version` 以及含 `path` 与 base64 编码 `bytes` 的 `files`）。绝不会返回凭据 profile、授权、绑定或 lock 文件。

**`DELETE /api/control/connector-packages/:source/:id/:version`** — 卸载连接器包

从本地仓库移除一个已安装包，并返回 `{ source, id, version, removed }`。只要有连接器实例仍引用该精确版本，就以 `409 package_in_use` 失败。绝不会删除凭据 profile。

**`GET /api/control/connector-packages/:source/:id/:version/oauth/authorization-code`** — 检查 OAuth 授权码（PKCE）支持

**Beta**（自 `v0.66.0-beta.20270101` 起）：针对已安装的 `auth: oauth` 包（不含 MCP stdio 包）的只读能力探测。返回 `{ supported, provider_supported, callback_configured, callback_base_url_is_loopback, redirect_uri?, unavailable_code?, unavailable_reason?, issuer?, scopes_supported? }`。仅当授权服务器支持 Authorization Code + PKCE（`S256`）及公开动态客户端注册，且宿主机配置了非 loopback 的 HTTPS `callback_base_url` 时，`supported` 才为 `true`。不会注册客户端、不会写入会话或凭据，也不会信任浏览器 `Host`/`Origin` 请求头。

**`POST /api/control/connector-packages/:source/:id/:version/oauth/authorization-code/start`** — 发起 OAuth 授权码（PKCE）登录

**Beta**（自 `v0.66.0-beta.20270101` 起）：使用仅由宿主机受控非 loopback HTTPS `callback_base_url` 与固定路径 `/oauth/callback` 组成的固定 `redirect_uri`，在共享 `$HOLON_HOME/oauth_sessions` 目录中创建 15 分钟有效的一次性 PKCE（`S256`）会话。请求体：

```json
{
  "profile": "membase-oauth",
  "scopes": ["read", "write"]
}
```

请求体拒绝未知字段（如 `redirect_uri`，返回 `422 invalid_json`）。宿主机 `callback_base_url` 为 loopback 时返回 `400 oauth_callback_base_url_loopback`，未配置或非 HTTPS 时返回 `400 oauth_callback_base_url_https_required`，凭据配置已存在时返回 `409 credential_profile_exists`。成功返回 `200`（`Cache-Control: no-store`）与 `{ ok, session_id, profile, authorization_url, redirect_uri, scopes, expires_at }`。

**`POST /api/control/connector-packages/:source/:id/:version/oauth/authorization-code/complete`** — 完成 OAuth 授权码（PKCE）登录

**Beta**（自 `v0.66.0-beta.20270101` 起）：使用从浏览器粘贴的完整回调 URL（或原始授权码）完成待处理的一次性 PKCE 会话。请求体：

```json
{
  "session_id": "<32-hex-session-id>",
  "profile": "membase-oauth",
  "authorization_response": "https://holon.example.com/oauth/callback?code=...&state=..."
}
```

复用 CLI 共享的 `CredentialStoreLock`、`oauth_sessions` 目录、15 分钟 TTL、redirect URI / `state` / `iss` / 拒绝授权校验，以及在 token 交换前执行的一次性消费（即使交换失败也消费）。负例映射为稳定可诊断错误码（`oauth_session_not_found`、`oauth_session_expired`、`oauth_session_profile_mismatch`、`oauth_session_resource_mismatch`、`oauth_redirect_uri_mismatch`、`oauth_state_mismatch`、`oauth_issuer_mismatch`、`oauth_authorization_denied`、`oauth_invalid_authorization_response`、`oauth_token_exchange_failed`、`credential_profile_exists`），且不回显 token、verifier 或上游错误体。成功返回 `200`（`Cache-Control: no-store`）与 `{ ok, profile, kind, configured, scopes, expires_at?, reload_generation }`。

**`GET /api/control/connector-packages/:source/:id/:version/oauth/device`** — 检查 OAuth Device Code 支持

检查已安装的 `auth: oauth` 包（不包含 MCP stdio 包）是否支持 OAuth Device Code 登录：优先使用授权服务器发现到的合法 `device_authorization_endpoint`；仅在其缺失、发现成功且已验证 issuer 与官方远程 MCP OAuth 包声明的 `auth.deviceCode.issuer` 精确一致且元数据未排除 `device_code` 时，才允许使用包声明的补缺设备端点。该路由只读，返回 `{ supported, issuer?, scopes_supported?, default_scopes?, default_registration_redirect_uri? }`，不会注册客户端、不会向补缺端点发请求、不会创建凭据，也不会修改连接器配置。`default_scopes` 与 `default_registration_redirect_uri` 仅针对匹配 `auth.deviceCode` 的已校验官方包返回。

**`POST /api/control/connector-packages/:source/:id/:version/oauth/device/start`** — 发起 OAuth Device Code 登录

为已安装的 `auth: oauth` 包发起 Device Code 登录。请求体：

```json
{
  "profile": "weibo-mcp",
  "scopes": ["mcp:read"],
  "registration_redirect_uri": "https://example.invalid/callback"
}
```

`profile` 必填，且必须是尚未存在的 OAuth 凭据配置 ID。`scopes` 与 `registration_redirect_uri` 可选；`registration_redirect_uri` 仅在动态客户端注册时使用，不会启动回调监听。仅当存在有效的 `registration_redirect_uri` 且发现到的 `response_types_supported` 明确包含 `"code"` 时，Device Code 动态注册才发送 `response_types: ["code"]`（其他情况保持 `[]`），同时保留公开客户端与 `device_code` + `refresh_token` grant。宿主会重新校验包完整性、OAuth 元数据发现及官方 `auth.deviceCode` 补缺规则（对补缺端点执行公开 HTTPS、连接时非内网 IP 固定与禁止重定向校验），仅对匹配的 `auth.deviceCode` 包在缺省时补齐受限默认值，执行单次动态客户端注册并申请设备码，然后返回 `202` 及 `ok`、`login_id`、`profile`、`verification_uri`、可选的 `verification_uri_complete`、`user_code`、`interval`、`expires_at` 与后台 `job`。凭据配置已存在时返回 `409 credential_profile_exists`，同一配置已有登录在途时返回 `409 device_login_in_progress`。通过 `GET /api/jobs/:job_id` 查询状态。后台任务只在授权成功后把 OAuth 凭据配置写入 `$HOLON_HOME/credentials.json` 并调度配置重载。响应使用 `Cache-Control: no-store`。

**`POST /api/control/connector-packages/oauth/device/:job_id/cancel`** — 取消 OAuth Device Code 登录

在凭据写入前取消进行中的连接器包 Device Code 登录，并立即释放该配置 ID 以便重试。返回 `{ ok, cancelled, job }`；如果任务已经开始写入凭据或已进入终态，`cancelled` 为 `false`。取消成功后，任务状态为 `failed`、阶段为 `cancelled`，不会写入 OAuth 凭据配置。未知任务或非设备码登录任务返回 `404 job_not_found`。响应使用 `Cache-Control: no-store`。

**`POST /api/control/connectors/:connector_id/upgrade`** 与 **`POST /api/control/connectors/:connector_id/rollback`** — 升级或回滚基于包的连接器实例

使用 `ConnectorPackageSwitchRequest` 请求体，把基于包的连接器实例切换到另一个包版本：

```json
{
  "to": "2.0.0",
  "latest": false,
  "confirm": false,
  "credential": "billing-prod",
  "allow_operations": ["createInvoice"]
}
```

- 升级时传入 `to`，或设置 `latest: true`，从目录暂存并校验目标版本。
- 回滚时 `to` 必填（该版本必须已安装在本地；`latest: true` 会被拒绝），且无需访问目录。
- 不带 `confirm: true` 时，端点只暂存并校验目标，返回 `committed: false`、切换差异与 `confirmations_required`，不改变状态。`confirmations_required` 可能包含 `target`、`auth`、`credential`、`allow_operations`，对于 MCP 包还可能包含 `command`（需要 `confirm_command` 与 `confirm_args`）、`permissions`（`confirm_permissions`）、`credentials`（`confirm_credentials`）与 `bindings`（`confirm_bindings`，列出受影响的 `agent_id`）。
- 对于 HTTP 包，仅目标 URL 或请求头映射变化不会要求额外确认或替换凭据 profile，同一个凭据 profile ID 可以跨目标复用。`confirm_target` 与 `confirm_auth` 仍可作为可选的断言传入；仅当目标版本需要认证且实例缺少兼容 profile（或主动替换 profile）时才需要 `credential`。
- 对于 MCP 包，请求体还接受可选的 `config` 映射（更新后的带类型配置字符串）以及 MCP 确认字段（`confirm_command`、`confirm_args`、`confirm_permissions`、`confirm_credentials` 与 `confirm_bindings`）。切换 MCP 包版本时，如果命令、参数、config、凭据映射或 profile、权限发生变化，会重置启动审批，直到通过 `PUT /api/control/connectors/:connector_id/launch-approval` 重新批准。
- 带 `confirm: true` 且提供全部所需确认时，切换会原子提交（`committed: true`）。被拒绝或失败的切换会保留旧版本继续生效，旧包也会保留以便回滚。

以下连接器 MCP 会话路由使用标准控制平面准入。

**`GET /api/control/connectors/:connector_id/sessions`** — 列出活跃的池化 MCP 会话

列出 `:connector_id` 当前活跃的池化 MCP 工具会话（可传可选查询参数 `agent_id` 过滤到单个 Agent）。返回 `{ ok, connector_id, agent_id?, items }`，每项包含 `session_key`、`connector_id`、`scope`、`transport`、`idle`、`in_flight`、`idle_ttl_secs`、`idle_for_secs`、`last_activity_at`、`reuse_count`，以及可选的 `agent_id`、`child_pid` 与 `exclusive_keys`。

**`POST /api/control/connectors/:connector_id/sessions/kill`** — 终止一个池化 MCP 会话

请求体：

```json
{ "session_key": "..." }
```

终止匹配的活跃会话，并返回 `{ ok, connector_id, session_key, child_pid?, killed }`。如果会话键不匹配任何活跃会话，返回 `404 session_not_found`。

**`POST /api/control/connectors/:connector_id/sessions/restart`** — 重启连接器会话与订阅 worker

驱逐 `:connector_id` 的全部池化 MCP 工具会话，并取消、重建其活跃订阅 worker，同时保留绑定 generation、远端 checkpoint 与连接器配置。返回 `{ ok, connector_id, evicted_pooled_sessions, stopped_subscription_workers, restarted_subscription_workers }`。

**`GET /api/control/agents/:id/connectors`** — 列出 Agent 连接器

返回目标 Agent 至少拥有一项事件或工具暴露的已启用连接器实例（`ok`、
`agent_id` 及 `items`，每项包含 `connector_id`、`transport`、
`has_credential_profile`、`granted_events` 与 `granted_tools`）。绝不返回
原始 URL 或凭据。响应结构保持不变。

**`PUT /api/control/agents/:id/connectors/:connector_id/binding`** — 注册或更新 Agent 连接器 binding

向目标 Agent 与已注册实例之间的 binding 添加授权。发送 `tools` 和 `events`
数组；两者均为空时授予全部工具，仅指定事件时不会增加工具授权。返回
`agent_id`、`connector_id` 与 `bound`。实例不存在时返回
`404 connector_not_found`。

**`DELETE /api/control/agents/:id/connectors/:connector_id/binding`** — 移除 Agent 连接器 binding

从目标 Agent 的精确 binding 移除选定授权。发送包含名称的 `tools` 和
`events` 数组；`tools` 中的 `"*"` 清除工具授权，两个数组均为空时移除整条
binding。返回 `agent_id`、`connector_id` 与 `unbound`。

**`POST /api/control/agents/:id/connectors/:connector_id/sync`** — 同步单个 Agent 连接器

刷新一个已绑定到目标 Agent 且已启用的连接器目录，并在 `instances` 中
返回一条结果。该路由不会注册实例或创建 binding；未绑定时返回
`403 grant_denied`。采用通用控制平面准入。

**`GET /api/control/agents/:id/connectors/:connector_id/tools`** — 列出 Agent 连接器工具

通过宿主连接已绑定的连接器实例，发现可用工具，并只返回该 Agent 的
binding 所允许的工具（`ok`、`agent_id`、`connector_id` 及 `tools`，每项
包含 `name`、`title`、`description`、`input_schema` 与 `output_schema`）。

**`POST /api/control/agents/:id/connectors/:connector_id/tools/call`** — 调用 Agent 连接器工具

使用该实例绑定的凭据 profile，通过宿主代理执行一次已授权的工具调用。
请求体：

```json
{
  "tool_name": "lookup_item",
  "arguments": { "repo": "example/project", "id": 42 }
}
```

`arguments` 为可选，提供时必须为 JSON 对象。返回 `ok`、`agent_id`、
`connector_id`、`tool_name`、`is_error`、`content`，以及可选的
`structured_content` 与 `meta`。连接器工具错误沿用收件箱订阅端点列出的
MCP 错误码；注册与 binding 路由额外返回 `404 connector_not_found`。

### Local App

Holon 支持托管由 Agent 自主拥有的静态 HTML/JS 应用。这些应用存放于 Agent 的 `agent_home/apps/<app-id>/` 目录下，并通过逻辑 `/apps` 路径访问，无需暴露本地文件系统绝对路径。

**`GET /apps/:agent_id`** — 发现 Agent 拥有的 Local App

以 `apps` 数组形式返回指定 Agent 拥有的有效应用列表（同时包含 `agent_id`）。每个条目包含其清单元数据及访问路径 `url`。每个应用目录下必须包含合法的 `manifest.json`。

**`GET /apps/:agent_id/:app_id`** 或 **`GET /apps/:agent_id/:app_id/`** — 获取 App 入口 HTML 文档

返回 `manifest.json` 中声明的入口 HTML 文件。响应带 `Cache-Control: no-store`、`X-Content-Type-Options: nosniff` 以及严格的 Content Security Policy（CSP）。

**`GET /apps/:agent_id/:app_id/context`** — App SDK 上下文

返回当前托管应用的运行时元数据：

```json
{
  "sdk_version": "1",
  "agent_id": "main",
  "app_id": "dashboard",
  "session": { "authenticated": true }
}
```

**`POST /apps/:agent_id/:app_id/request`** — 发送 App 请求

向 Agent 消息队列提交结构化的 App 请求：

```json
{
  "version": "1",
  "request_type": "refresh_data",
  "payload": { "force": true },
  "request_id": "req-123"
}
```

**`GET /apps/:agent_id/:app_id/events`** — 订阅 App 事件流

通过 Server-Sent Events（SSE）订阅由 App 发起的相关生命周期事件。

**`GET /apps/:agent_id/:app_id/holon.js`** — 浏览器 App SDK 脚本

返回预构建的 `@holon/app-sdk` 浏览器脚本，在前端暴露 `window.Holon` 全局对象。

**`GET /apps/:agent_id/:app_id/:asset_path`** — 获取静态资源

返回应用目录下的静态资源文件（JS、CSS、图片、字体等）。服务内置路径安全检查，拒绝任何路径穿越或符号链接越界访问。

### 运行时管理

**`GET /health`** — 免认证存活与启动探针

daemon 在存储准备完成后立即绑定监听（listen-first 启动），直接返回 `200 OK`，包含
`ok`、`healthy`、`startup`（`phase`：`starting`、`reconciling`、
`preparing_default_agent` 或 `ready`，以及耗时与恢复计数）和 `disk_monitor`。
启动恢复期间，`/api/control/runtime/status` 与 `/api/control/runtime/readiness`
同样返回结构化的 `Starting` 状态，未匹配的业务路由则返回 `503 Service Unavailable`
并附带 `Retry-After: 1`，直到启动完成。

**`GET /api/control/runtime/status`** — 运行时状态

返回 daemon 和运行时健康信息，包括已配置的模型、control token 状态和活动标记。

**`GET /api/control/runtime/config`** — 运行时配置

返回 `config_file_path`、daemon 当前生效的 `runtime_surface`、实时重载 `reload`
的 generation 状态以及 `setup` 就绪状态。`runtime_surface` 包含
`available_acp_harness_profiles`（运行时支持的内置 ACP profile ID，不代表本地已
安装或已认证）以及已配置时出现的 `default_acp_harness_profile`。

**`PATCH /api/control/runtime/config`** — 更新运行时配置

整批校验并持久化可变运行时配置更新（每项传 `"key"`，配合 `"value"` 或
`"unset": true`）。只要其中任一项不受支持、仅限启动期或格式无效，或者更新后的
整体配置未通过校验，整批更新都会被拒绝（`"changed": false`，所有条目均标记为
`rejected`，`config.json` 保持不变）。

校验通过的更新会写入 `config.json`，调度一次实时配置重载，并返回
`accepted_reload_scheduled`（`runtime.db_readers.*` 键则返回
`accepted_requires_restart`）。响应中的 `runtime_surface` 仍是重载前的快照；可轮询
`GET /api/control/runtime/config`，直到 `reload.completed_generation` 追上
`reload.requested_generation`。

如需通过该接口声明新的自定义提供商，可在同一批更新中（任意顺序）同时传入
`providers.<id>.transport` 和有效的 `providers.<id>.base_url`，其中 `<id>` 既不在
`config.json` 中，也不是内置提供商。缺少 `base_url` 会导致整批被拒绝；对于未知
ID，单独传入其他 `providers.<id>.*` 键仍会失败。

```json
{
  "updates": [
    { "key": "model.default", "value": "openai@default/gpt-5.4" }
  ]
}
```

```json
{
  "ok": true,
  "changed": true,
  "config_file_path": "/path/to/holon-home/config.json",
  "results": [
    {
      "key": "model.default",
      "effect": "accepted_reload_scheduled",
      "reason": "persisted in config.json; reload generation 1 scheduled"
    }
  ],
  "runtime_surface": { "...": "..." },
  "reload": { "requested_generation": 1, "completed_generation": 0, "state": "applying" },
  "setup": { "status": "blocked", "default_model": "openai@default/gpt-5.4", "provider": "openai", "actions": [] }
}
```

**`POST /api/control/runtime/shutdown`** — 优雅关闭

优雅地关闭运行时和 daemon。

**`GET /api/control/runtime/metrics`** — 性能诊断快照

以标准 OpenMetrics 文本格式（`application/openmetrics-text; version=1.0.0; charset=utf-8`）返回运行时性能指标。适用于 Prometheus 抓取和运维监控。

**`GET /api/control/runtime/traces`** — 近期链路摘要

返回近期运行时 Trace 活动和 Span 摘要，便于延迟诊断。

### 工作区与桌面集成

**`POST /api/file-references/resolve`** — 批量解析文件引用

批量将最多 64 个文件引用（`workspace_uri`、`absolute_path` 或相对于已知基准文件的 `relative_path`）解析为规范的工作区文件定位与元数据。需远程访问授权。

请求体示例：

```json
{
  "references": [
    {
      "type": "workspace_uri",
      "workspace_uri": "workspace://ws_f375c191f64f3dd/src/main.rs"
    },
    {
      "type": "absolute_path",
      "absolute_path": "/home/user/project/README.md"
    }
  ]
}
```

响应体示例：

```json
{
  "results": [
    {
      "status": "resolved",
      "location": {
        "workspace_id": "ws_f375c191f64f3dd",
        "execution_root_id": "root_c8010df5",
        "path": "src/main.rs",
        "absolute_path": "/home/user/project/src/main.rs",
        "kind": "file",
        "root_kind": "canonical"
      }
    },
    {
      "status": "unresolved",
      "reason": "unknown_workspace",
      "message": "workspace not found"
    }
  ]
}
```

**`GET /api/desktop/capabilities`** — 桌面集成能力查询

返回 daemon 主机是否支持桌面集成（如 macOS Finder 定位展示）。需服务端显式开启 `--desktop-integration` 且运行在 macOS 上，与 LAN/Serve 或调用者是否同机无关。Web 仅在 localhost/loopback 入口显示操作，这是 UX 策略，不是 API 权限边界。

```json
{
  "reveal_in_finder": true
}
```

**`POST /api/desktop/reveal`** — 在桌面文件管理器中展示文件

在 **daemon 主机** 的 macOS Finder 中高亮选定文件或目录，不操作调用者设备。启用桌面集成后，已授权远程调用也可执行，但必须通过 desktop Origin/跨站校验，且目标路径严格受限于注册的工作区执行根内。

```json
{
  "workspace_id": "ws_f375c191f64f3dd",
  "execution_root_id": "root_c8010df5",
  "path": "src/main.rs"
}
```

### Webhook 与回调

**`POST /api/inbox/webhooks/:webhook_token`** — 收件箱 Webhook 入口

接受来自已配置收件箱 Webhook 绑定的任意请求载荷，写入目标 Agent 的 Event Inbox
（`202 Accepted`）并经由 `inbox_wake_bridge` 异步调度唤醒。执行已挂载的收件箱载荷上限（默认 256 KB）。

**`POST /api/callbacks/wake/:callback_token`** — 回调 wake（已废弃兼容别名）

已废弃的兼容别名（返回 `Deprecation: true` 与 `202 Accepted`），统一经由 Event Inbox 投递：
直接接受收件箱 Webhook token，或回退解析活跃的旧版 `wake_hint` 外部触发器并写入独立的
create-if-absent 兼容绑定（`legacy-callback:{agent_id}`）。唤醒经由 `inbox_wake_bridge`
以 agent 级别投递，不再自动解开旧版 `WaitFor(wake="external")` 等待条件；被唤醒的 agent 需检查
收件箱条目后显式调用 `PickWorkItem(clear_blocker=true, reason=...)` 恢复等待中的 WorkItem。
新集成请改用 `POST /api/inbox/webhooks/:webhook_token`。旧版 `POST /api/webhooks/generic/:agent_id`
与 `POST /api/callbacks/enqueue/:callback_token` 已下线移除。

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

## 设计目标

- 把传输细节排除在核心运行时模型之外。
- 为入站消息和外部事件保留来源信息。
- 返回结构化的生命周期状态，而不只是流式文本。
- 让 wake、sleep、enqueue 和任务监督对集成可见。
- 让面向用户的输出与内部追踪保持分离。

## 集成姿态

把 HTTP 接口当作运行时状态的控制平面，而不是仅用于聊天的端点。好的集成应当能够回答：

- 哪些工作处于活跃状态？
- 哪些任务正在运行或等待？
- 是什么事件唤醒了 agent？
- 哪些输出可以安全地展示给用户？
- 哪些证据是内部运行时细节？

### 尚未文档化的路由

以下路由存在于 [`crates/holon-http-api/src/http/mod.rs`](../../../../crates/holon-http-api/src/http/mod.rs)，但尚未在本参考页完整记录：

- `GET /api/agents/:id/skills`
- `POST /api/control/agents/:id/skills/install`
- `POST /api/control/agents/:id/skills/uninstall`
- 默认 agent 别名：`/api/status`、`/api/briefs`、`/api/state`、`/api/transcript`、
  `/api/worktree-summary`

随着接口稳定，这些内容会陆续补充。

## 常用 curl 示例

```bash
# 检查服务端健康状态
curl http://127.0.0.1:7878/api/handshake

# 列出 agent
curl http://127.0.0.1:7878/api/agents/list

# 获取 agent 状态
curl http://127.0.0.1:7878/api/agents/main/state

# 发送提示词（需要 control token）
curl -X POST http://127.0.0.1:7878/api/control/agents/main/prompt \
  -H "Authorization: Bearer $HOLON_CONTROL_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"text": "Run cargo check"}'

# 通过已配置的收件箱 webhook 投递事件
curl -X POST "http://127.0.0.1:7878/api/inbox/webhooks/$WEBHOOK_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"event": "ci-complete", "status": "success"}'

# 流式获取 agent 事件
curl -N http://127.0.0.1:7878/api/agents/main/events/stream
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
