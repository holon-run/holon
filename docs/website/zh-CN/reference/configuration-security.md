---
title: 配置：安全与 HTTP
summary: 控制平面 API 的身份认证、会话生命周期、CORS 与来源保护，以及 HTTP 寻址。
order: 15.3
---

# 配置：安全与 HTTP

本页说明如何配置控制平面 API 的 HTTP 寻址、本地或 OIDC 认证、会话有效期，以及 CORS 与 Cookie 来源校验等浏览器安全规则。

返回[配置参考](./configuration.md)。

## 认证与 Session 设置

Holon 控制平面支持基于 Cookie 的 Session 认证（适用于浏览器和 Web UI 客户端）以及 Bearer Token 认证。

| 键 | 类型 | 默认值 | 说明 |
|-----|------|---------|-------------|
| `auth.mode` | string (`"local"` \| `"oidc"`) | `"local"` | 认证模式。`"local"` 支持 Bearer Token 与本地 Cookie Session；`"oidc"` 启用 OpenID Connect 登录流程。变更需重启 daemon 生效。 |
| `auth.oidc.issuer_url` | string | unset | OIDC Issuer 发现 URL（如 `https://auth.example.com/realms/holon`） |
| `auth.oidc.client_id` | string | unset | 向 Issuer 注册的 OIDC 客户端 ID |
| `auth.oidc.client_secret_env` | string | unset | 包含 OIDC 客户端密钥的环境变量名 |
| `auth.oidc.redirect_uri` | string | unset | 回调重定向 URI（如 `http://localhost:7878/api/auth/oidc/callback`） |
| `auth.session.absolute_ttl_seconds` | positive_integer_or_null | unset (`null`) | 绝对 Session 生命周期（秒，`null` 表示无绝对上限） |
| `auth.session.idle_ttl_seconds` | positive_integer | `604800`（7天） | 空闲超时时间（秒），无交互超过该时长后 Session 失效；未显式设置时收敛到更短的显式绝对 TTL |

有关从 IdP 注册到会话验证的完整步骤，请参阅[配置 OIDC 身份认证](/zh-CN/guides/configure-oidc-authentication.md)。

> **Session 生命周期约束：**
> - 配置 `auth.session.absolute_ttl_seconds` 时，其数值必须大于或等于 `auth.session.idle_ttl_seconds`。
> - 将 `auth.session.absolute_ttl_seconds` 设为 `null`（或不设置）表示不限制绝对超时，活跃会话将持续有效。为保持兼容性，配置中的 `0` 会被自动归一化为 `null`。
> - 生产环境下 Issuer URL 与回调地址必须使用 HTTPS（仅本地测试允许 `localhost` 或 loopback IP 字面量 `127.0.0.1` / `[::1]` 使用 HTTP）。
> - 变更 `auth.mode` 或 OIDC 参数后需要重启 daemon 生效。
> - 每次写入都会先整体校验再持久化。`local` → `oidc` 的切换**不能**用多条
>   `config set auth.*` 命令完成：中间状态既不是合法 `local` 也不是合法
>   `oidc`，会被拒绝且不写入任何内容。请用
>   `holon config set auth --file <path>` 原子替换整个 auth 段。

```bash
# 先把完整的 auth 段写入文件，再一次性原子替换。
# 替换前会对整段做校验，非法内容会被拒绝且不落盘。
cat > auth-section.json <<'JSON'
{
  "mode": "oidc",
  "oidc": {
    "issuer_url": "https://auth.example.com/realms/holon",
    "client_id": "holon-client",
    "client_secret_env": "HOLON_OIDC_CLIENT_SECRET",
    "redirect_uri": "https://holon.example.com/api/auth/oidc/callback"
  },
  "session": {
    "idle_ttl_seconds": 43200
  }
}
JSON

holon config set auth --file auth-section.json
```

`holon config set auth --file <path>` 是唯一接受 `--file` 的 `config set`
形式。它读取一个描述完整 `auth` 段（`mode`、`oidc` 及可选 `session`）的
JSON 对象，整体校验后一次性替换 `config.auth`。当整段合法时，
`holon config set auth.session.idle_ttl_seconds 43200` 这类单键写入仍然可用。

如果磁盘上已持久化的 auth 段非法，`holon config get`、`holon config set`、
`holon config unset` 仍然可用：它们读取原始配置并给出诊断，而不是直接失败，
因此仍能用 `--file` 完成修复。`holon serve` 保持 fail-closed 并提示使用
`holon config set auth --file`。

## HTTP API CORS

CORS 默认对任意端口的 localhost/loopback 浏览器来源启用：
`http://localhost:<port>`、`https://localhost:<port>`、
`http://127.0.0.1:<port>` 和 `http://[::1]:<port>`。这样本地 Web UI 在提供所需的
`Authorization: Bearer <token>` 请求头时，就能调用本地或远程的 Holon HTTP/控制 API。

配置 `api.cors.allowed_origins` 可以添加非本地的浏览器来源，例如局域网托管的 Web UI。
这些来源会追加到内置的 localhost/loopback 白名单。局域网访问还要求 API 绑定到可达的
地址，例如 `0.0.0.0:7878` 或特定的局域网 IP；绑定到 `127.0.0.1` 时其他设备无法访问。
设置 `api.cors.enabled=false` 可完全禁用 CORS。

```bash
holon config set api.cors.allowed_origins '["http://192.168.1.10:5173"]'
holon config set api.cors.allowed_methods '["GET","POST","PATCH","DELETE","OPTIONS"]'
holon config set api.cors.allowed_headers '["content-type","authorization"]'
holon config set api.cors.allow_credentials false
holon config set api.cors.max_age_seconds 600
```

不要同时设置 `api.cors.allow_credentials=true` 和
`api.cors.allowed_origins=["*"]`；Holon 会拒绝这个不安全的组合。

## HTTP 寻址

Holon 把**监听地址**和**通告地址**分开：

| 键 | 类型 | 默认值 | 说明 |
|-----|------|---------|-------------|
| `http_addr` | string | `127.0.0.1:7878` | HTTP/控制 API 的 TCP 监听地址 |
| `advertise_url` | string | unset | 向客户端通告的公网可达 URL（例如 `https://holon.example.com`） |
| `callback_base_url` | string | derived | 同主机 webhook 回调与 Web GUI OAuth 回调使用的基础 URL |

`advertise_url` 是远程客户端（CLI、Web GUI）用来访问 daemon 的 URL。当 daemon 位于
反向代理、隧道之后，或使用的网络接口不是默认 localhost 地址时，需要设置它。

`callback_base_url` 始终由监听端口推导为 `http://127.0.0.1:<port>`，除非通过
`HOLON_CALLBACK_BASE_URL` 环境变量覆盖。这样即便 `advertise_url` 指向远程地址，同主机
webhook 回调仍可正常工作。

**Beta**（自 `v0.66.0-beta.20270101` 起）：Web GUI 的 OAuth 授权码 + PKCE 登录也使用 `<callback_base_url>/oauth/callback` 作为固定回调地址。该回调必须能被浏览器访问并识别，因此请把 `HOLON_CALLBACK_BASE_URL` 设置为部署者配置的非 loopback HTTPS URL，并向 OAuth 提供方预注册 `<HOLON_CALLBACK_BASE_URL>/oauth/callback`。当 `callback_base_url` 仅为 loopback 或不是 HTTPS 时，Web GUI 会报告原因，并引导你配置 HTTPS 回调基础 URL，或在 Holon 宿主机上运行 `holon config credentials oauth login`。

## 身份认证与 API 安全

Holon 对 HTTP 端点实施会话超时控制与可选的 CSRF 跨站请求防护：

| 配置键 | 类型 | 默认值 | 说明 |
| --- | --- | --- | --- |
| `auth.session.idle_ttl_seconds` | positive_integer | `604800`（7 天） | 会话空闲超时时间（秒），超时后需要重新认证 |
| `auth.session.absolute_ttl_seconds` | positive_integer 或 null | `null` | 会话绝对生命周期（秒）；为 null 时仅按空闲超时过期 |
| `api.csrf.trusted_origins` | string_list | `[]` | 允许执行带 Cookie 认证修改请求的 HTTP Origin 列表。为空时禁用 Origin 守卫；同源请求始终受信任；不支持通配符 |

### 会话空闲策略

经认证的 Web GUI 与原生客户端会话默认在无活动 7 天后过期。每次有效请求都会重置空闲计时器，直至达到可选的 `auth.session.absolute_ttl_seconds` 上限。

### Cookie Origin 守卫

若你的部署涉及跨域 Cookie 认证访问，可在 `api.csrf.trusted_origins` 中配置受信任的完整 Origin（例如 `["https://app.example.com"]`）。带有会话 Cookie 的不安全变更请求（`POST`、`PUT`、`DELETE`、`PATCH`）必须附带匹配的 `Origin` 请求头；若缺少 Origin 或不在列表中，请求会被拒绝并返回 HTTP 403。
