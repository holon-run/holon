---
title: "HTTP：连接器与授权"
summary: 管理连接器包与实例、OAuth 授权流程、MCP 会话池以及 Agent 连接器绑定的 HTTP 端点。
order: 20.5
---

# HTTP：连接器与授权

安装并配置连接器包与实例、完成 OAuth 授权码或设备码流程、管理连接池中的 MCP 会话，以及为 Agent 授予连接器访问权限或调用工具。

返回 [HTTP 控制平面](./http-control-plane.md) 查看认证方式、入口信任边界与发现端点。

## 连接器（Connector）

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

## 连接器包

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

## 授权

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

## 升级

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

## MCP 会话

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

## Agent 授权与工具调用

**`GET /api/control/agents/:id/connectors`** — 列出 Agent 连接器

列出目标 Agent 可访问且已启用的连接器实例。每项包含 `connector_id`、`transport`、
`has_credential_profile`、`granted_tools`（`["*"]`）和 `granted_events`
（支持事件的传输方式返回 `["*"]`，否则为 `[]`）。查看 `access_scope` 可区分直接授权与继承授权。
响应不含原始 URL 或凭据。

**`PUT /api/control/agents/:id/connectors/:connector_id/binding`** — 注册或更新 Agent 连接器 binding

发送 `{"tools":[],"events":[]}` 授予目标 Agent 对**整个连接器实例**的访问权限。
旧字段 `tools` 和 `events` 不限制授权范围，即使只指定事件，Agent 也能调用工具。
要接收事件，还需[创建收件箱订阅](./http-control-plane-inbox.md)。返回
`agent_id`、`connector_id` 与 `bound`。实例不存在时返回
`404 connector_not_found`。

**`DELETE /api/control/agents/:id/connectors/:connector_id/binding`** — 移除 Agent 连接器 binding

发送 `{"tools":[],"events":[]}` 撤销直接授权。任一数组非空即视为部分撤销，返回 `400`。
如果通配符授权仍覆盖该 Agent，请求会失败，配置不变。成功时返回 `agent_id`、`connector_id` 与 `unbound`。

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
