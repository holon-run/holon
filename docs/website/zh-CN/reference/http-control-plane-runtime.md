---
title: "HTTP：运行时、模型、ACP 与 Local Apps"
summary: 管理运行时健康检查、配置与诊断、模型目录与覆盖、ACP 控制以及 Local Apps 的 HTTP 端点。
order: 20.7
---

# HTTP：运行时、模型、ACP 与 Local Apps

检查运行时健康状态、读取或更新运行时配置、收集指标与追踪、查询或覆盖模型、管理 ACP 模型选择与交互，以及托管 Local Apps。

返回 [HTTP 控制平面](./http-control-plane.md) 查看认证方式、入口信任边界与发现端点。

## 运行时管理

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

## Tailscale Serve

**`GET /api/control/network/tailscale/serve`** — Tailscale Serve 状态

返回当前 Tailscale Serve 的运行状态、本地目标端口以及激活的 tailnet 域名。`control_authentication_available` 表示有效的 TCP 控制认证，不暴露凭据；禁用认证不算可用。

**`POST /api/control/network/tailscale/serve/enable`** — 启用 Tailscale Serve

启用 Tailscale Serve，通过 Tailscale 内网为当前 HTTP 控制平面提供安全的 HTTPS 访问。改写规则前要求有效控制认证及包含 loopback 的监听；不要求打开 LAN access。

**`POST /api/control/network/tailscale/serve/disable`** — 禁用 Tailscale Serve

停止 Tailscale Serve 共享。

## 模型发现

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

## Agent 模型

**`GET /api/agents/:id/model`** — Agent 模型读取状态

返回该 Agent 的模型状态（`source`、运行时默认值、生效/请求/活跃路由、回退链、
覆盖配置、service tier 与解析后的策略），无需构建完整或紧凑的 Agent 摘要。
未加载的 Agent 仅读取持久化的模型元数据，不会拉起 Agent 运行时。

**`POST /api/control/agents/:id/model`** — 设置 agent 模型

```json
{ "model": "claude-sonnet-4-20250514" }
```

**`POST /api/control/agents/:id/model/clear`** — 清除模型覆盖

恢复到默认模型。接受一个可选请求体：

```json
{ "authority_class": "operator_instruction" }
```

## ACP 模型与交互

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

## Local App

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
