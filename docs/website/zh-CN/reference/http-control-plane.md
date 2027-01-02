---
title: HTTP 控制平面
summary: 按任务查找 HTTP 端点，核对认证要求与信任边界。
order: 20
---
<!-- maintenance: hand-written; verify endpoints against `openapi.json` and the Axum route tree when routes change. Check the topic pages as well. -->

# HTTP 控制平面

Holon 在设计上是无头的。HTTP 和事件驱动的集成接口应当保留与 CLI 相同的运行时概念：origin、trust、priority、工作项、任务、队列、唤醒以及面向用户的交付。

当前生成的 OpenAPI 基线已检入到
[`openapi.json`](/reference/openapi.json)。它是针对当前路由接口的一份保守 schema；在第二阶段的路由/类型元数据和 DTO 契约稳定之前，部分请求和响应 schema 会有意保持宽泛。

| 任务 | 参考页 |
|---|---|
| 查询 Agent、订阅事件流，或创建、修复与删除 Agent | [Agent](./http-control-plane-agents.md) |
| 提交外部消息、发送提示词、调用本地或跨节点 Agent、管理队列或配置操作者绑定 | [消息、队列与操作者绑定](./http-control-plane-messages.md) |
| 运行后台命令任务、管理工作项或调度定时器 | [任务、工作项与定时器](./http-control-plane-tasks.md) |
| 读取 Event Inbox、管理收件箱 Webhook 与订阅，或投递回调唤醒 | [收件箱、Webhook 与回调](./http-control-plane-inbox.md) |
| 管理连接器与包、完成 OAuth 授权或调用连接器工具 | [连接器与授权](./http-control-plane-connectors.md) |
| 附加或切换工作区、管理 Git 工作树或使用桌面集成 | [工作区、工作树与桌面集成](./http-control-plane-workspace.md) |
| 管理运行时配置与健康检查、查询模型、控制 ACP 或托管 Local Apps | [运行时、模型、ACP 与 Local Apps](./http-control-plane-runtime.md) |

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

### 控制平面（已认证）

bearer 模式下，所有 `/api/control/*` 路由都要求 control token。

### 按章节查找

- <a id="agent"></a>[Agent](./http-control-plane-agents.md#agent)
- <a id="enqueue公共入口"></a>[Enqueue（公共入口）](./http-control-plane-messages.md#enqueue公共入口)
- <a id="消息结构"></a>[消息结构](./http-control-plane-messages.md#消息结构)
- <a id="messagekind"></a>[MessageKind](./http-control-plane-messages.md#messagekind)
- <a id="priority"></a>[Priority](./http-control-plane-messages.md#priority)
- <a id="trustlevel"></a>[TrustLevel](./http-control-plane-messages.md#trustlevel)
- <a id="messageorigin"></a>[MessageOrigin](./http-control-plane-messages.md#messageorigin)
- <a id="messagebody"></a>[MessageBody](./http-control-plane-messages.md#messagebody)
- <a id="operator-transport-binding"></a>[Operator transport binding](./http-control-plane-messages.md#operator-transport-binding)
- <a id="收件箱与收件箱-webhook"></a>[收件箱与收件箱 Webhook](./http-control-plane-inbox.md#收件箱与收件箱-webhook)
- <a id="webhook-与回调"></a>[Webhook 与回调](./http-control-plane-inbox.md#webhook-与回调)
- <a id="连接器connector"></a>[连接器（Connector）](./http-control-plane-connectors.md#连接器connector)
- <a id="工作区与桌面集成"></a>[工作区与桌面集成](./http-control-plane-workspace.md#工作区与桌面集成)
- <a id="local-app"></a>[Local App](./http-control-plane-runtime.md#local-app)
- <a id="运行时管理"></a>[运行时管理](./http-control-plane-runtime.md#运行时管理)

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
