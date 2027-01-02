---
title: 配置
summary: Holon 的配置文件、配置键、凭据、环境变量与诊断。
order: 15
---
<!-- maintenance: hand-written; verify against `holon config schema` and `holon config list` when config keys change. Last verified against v0.61.0. -->

# 配置参考

关于配置与验证步骤，请参阅[配置模型、凭据与回退](/zh-CN/guides/configure-models.md)与[配置咨询决策](/zh-CN/guides/configure-decision-subsystem.md)。关于路由心智模型，请参阅[模型、提供商与路由](/zh-CN/concepts/models-and-providers.md)。

Holon 把运行时配置保存在 `~/.holon/` 下的 JSON 文件中：

| 文件 | 用途 |
|------|------|
| `~/.holon/config.json` | 提供商、默认模型、TUI、Web 与运行时设置 |
| `~/.holon/credentials.json` | 受权限保护的凭据存储（通过 `config credentials` 管理） |

## 配置键

用 `holon config get/set/unset/list` 读写配置键。这些命令优先走本地 daemon 的运行时配置
API，仅在 daemon 缺席时回退到离线配置存储。鉴权失败或超时不会触发离线写入。`set` 和 `unset` 会在
stderr 打印 `applied_via=daemon_api` 或 `applied_via=offline_store`，stdout 仍是脚本
使用的 JSON 值或状态。不被支持的 daemon 更新会失败，并给出 daemon 返回的拒绝原因。被
接受的 daemon 更新会持久化到 `config.json`；在支持重启或重载之前，运行中的 daemon 可能
继续使用当前生效的配置，CLI 会在 stderr 上提示这一点。

显式设置 `HOLON_HOME` 后，配置命令优先使用该 home 的 Unix socket（默认为
`$HOLON_HOME/run/holon.sock`，可用 `HOLON_SOCKET_PATH` 覆盖）。socket 不存在或平台不支持
Unix socket 时，只有显式设置了 `HOLON_HTTP_ADDR` 才会尝试 TCP。如果 daemon 仅监听 TCP，
请显式设置该变量；否则命令将使用所选 home 的离线存储，不会探测默认的 `127.0.0.1:7878`。
这些设置只用于选择端点，不验证 daemon 使用的是哪个 home。

用 `holon config schema` 查看所有可用的键及其类型、默认值和说明。

### 运行时数据库读池

| 键 | 类型 | 默认值 | 说明 |
|-----|------|--------|------|
| `runtime.db_readers.ordinary_max_connections` | 正整数 | `16` | 普通读池的连接上限 |
| `runtime.db_readers.preparation_max_connections` | 正整数 | `8` | 准备阶段保留读池的连接上限 |

两项都必须为正整数，合计不超过 **64**。当省略
`runtime.db_readers.preparation_max_connections` 且 `ordinary_max_connections`
设为 `57`–`60` 时，缺省解析沿用旧默认值 `4` 以兼容既有持久化配置并保持总上限不超
64；显式配置合计超过 64（或省略准备池且普通池大于 60）仍会被拒绝。一个 Host 内的所有 Agent 共享这两个池，
不会按 Agent 分别分配。连接按需增长，空闲后保留复用；专用写队列仍串行执行。
更大的上限允许更多 SQL 并发，也可能增加内存、文件描述符和磁盘负载，不能代替慢查询
或写锁问题的修复。

```bash
holon config set runtime.db_readers.ordinary_max_connections 16
holon config set runtime.db_readers.preparation_max_connections 8
```

配置立即持久化，在 **daemon 重启后生效**；运行时配置或模型重载保留现有池及其生效
上限。`unset` 恢复对应默认值；恢复后总量超过 64 时会拒绝修改。内部读取等待可用容量，
显式请求截止时间与取消仍然有效；这两个配置不会增加短暂的 checkout 超时。

### 模型与提供商设置

| 键 | 类型 | 说明 |
|-----|------|-------------|
| `vision.default` | model_route_ref_or_auto | ViewImage 视觉观测的路由引用。未设置时自动发现支持图像的提供商 |
| `image_generation.default` | model_route_ref_or_auto | GenerateImage 请求的路由引用。未设置时选择第一个支持图像生成的轮次模型 |
| `model.default` | model_route_ref | 默认可执行路由，例如 `"anthropic@default/claude-sonnet-4-6"` |
| `model.fallbacks` | model_route_ref_list_or_auto | 有序的可执行回退路由；条目也可以是 `auto`。未设置或为空时默认为 `auto`，即每个已认证提供商展开一个首选路由 |
| `runtime.disable_provider_fallback` | boolean | 禁用提供商/模型回退，要求确定性的单提供商执行 |

提供商链是主模型（agent 覆盖，未设置覆盖时为 `model.default`）后跟 `model.fallbacks`。
`model.default` 不会作为隐式回退加入链中；如需兜底，请在 `model.fallbacks` 中显式列出，
或依赖 `auto` 默认值。

```bash
# 设置默认模型
holon config set model.default "deepseek-anthropic@default/deepseek-v4-pro"

# 添加回退模型（JSON 数组）
holon config set model.fallbacks '["anthropic@default/claude-sonnet-4-6","minimax@default/MiniMax-M2.7"]'

# 使用 auto 默认值（每个已认证提供商一个首选路由）
holon config set model.fallbacks '["auto"]'

# 读取当前默认值
holon config get model.default

# 查看全部当前配置
holon config list

# 删除配置键（恢复默认值）
holon config unset model.fallbacks
```

### 按模型策略

`models.catalog` 键用于覆盖特定提供商/模型引用的运行时元数据。`model.unknown_fallback.*`
下的键控制缺少内置元数据的模型的策略。

模型元数据与可执行选择使用不同的身份：

- `provider/model` 是逻辑模型引用，供 `models.catalog` 使用。
- `provider@endpoint/model` 是模型路由引用，供默认值、回退、视觉与图像生成选择以及
  Agent 覆盖使用。

#### 模型编目覆盖（`models.catalog`）

`models.catalog` 接收一个 JSON 对象，将逻辑模型引用（`provider/model`）映射到元数据覆盖对象。常见覆盖字段包括：

| 字段 | 类型 | 说明 |
|------|------|------|
| `capabilities.agent_turn` | 布尔值 | 模型是否可承载主要的 Agent 对话轮次 |
| `capabilities.decision` | 布尔值 | 是否允许模型参与咨询决策（Advisory Decisions） |
| `capabilities.image_input` | 布尔值 | 声明多模态视觉输入能力 |
| `capabilities.image_generation` | 布尔值 | 声明图像生成能力 |
| `capabilities.supports_reasoning` | 布尔值 | 是否启用推理强度（Reasoning Effort）调节 |
| `decision_protocol` | 枚举 | 决策模型的通信协议：`jev`、`cloudflare_clef`、`openai_decisions` 或 `openai_compatible` |
| `context_window_tokens` | 整数 | 模型上下文窗口总 Token 数 |
| `prompt_budget_estimated_tokens` | 整数 | 自动压缩触发前的预留 Prompt 预算 |
| `display_name` | 字符串 | 模型的用户界面显示名称 |

```bash
# 在模型编目中注册具备决策能力与通信协议的自定义模型
holon config set models.catalog '{"cloudflare/clef-flash":{"decision_protocol":"cloudflare_clef","capabilities":{"decision":true}}}'
```

旧的 `provider/model` 选择值仍被接受，但所有新的写入都会带上 endpoint。用以下命令检查
或显式重写现有配置与 Agent 状态：

```bash
holon config migrate-model-routes          # 试运行
holon config migrate-model-routes --write  # 经校验的规范化重写
```

写入会创建一次性配置备份，并在一个 SQLite 事务中更新所有 Agent 状态。无效或有歧义的
引用会阻止部分写入。

#### 精确路由缓存覆盖（`models.routes`）

`models.routes` 将精确的 `provider@endpoint/model` 引用映射到端点／模型政策。
与 `models.catalog` 不同，必须明确写出 endpoint。例如，仅关闭一条路由的
Anthropic 显式缓存断点，不影响同端点的其他模型：

```json
{
  "models": {
    "routes": {
      "dashscope@token-plan/deepseek-v4.1-flash": {
        "cache_capabilities": { "cache_control": false }
      }
    }
  }
}
```

这是手动覆盖示例，不是对该路由服务端缓存支持的断言。缺省／null 继承；优先级为：
用户精确路由 > 用户显式 provider 配置 > 内置精确路由 > 端点默认 > 兼容默认
（`true`）。显式 `true` 和 `false` 都可覆盖较宽配置；非 Anthropic transport
不消费此政策。

通过 `holon config get/set/unset models.routes` 查看、替换或移除整个对象；
设置时保留无关条目。非法字段、格式错误的路由和冲突别名会报错；移除覆盖后恢复继承。
关闭显式控制也会关闭依赖缓存的 Claude Code 请求伪装，但不关闭服务端隐式缓存，
也不保证降低费用。每轮 `provider_request_diagnostics.anthropic_cache` 分别记录
实际开关、来源、精确路由与 wire 断点数；服务端缓存 usage 仍单独记录在
`provider_cache_usage`。旧记录缺失的新字段表示未知。

### 认证与 Session 设置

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

### HTTP API CORS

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

### Prompt 附件

| 键 | 类型 | 默认值 | 说明 |
|-----|------|---------|-------------|
| `api.prompt.attachment_max_bytes` | integer | `67108864` | 每个图片或文件附件解码后的最大字节数（64 MiB） |

Prompt HTTP 请求体上限由
`max(32 MiB, 2 × api.prompt.attachment_max_bytes)` 派生（默认 128 MiB），
为 Base64 和 JSON 预留空间。运行时重载后，修改对新请求生效；
处理中请求继续使用同一份配置快照校验请求体和单附件上限。

### Projection Gate

| 键 | 类型 | 默认值 | 说明 |
|-----|------|---------|-------------|
| `api.projection.max_leaders` | integer | `16` | 并发 projection 构建的上限；在 leader 释放前，更多不同 key 会得到 `429 projection_busy` |
| `api.projection.cache_ttl_ms` | integer | `500` | 已完成的 projection 构建被缓存并复用的毫秒数 |

### 调度器

规范调度器始终启用。`runtime.scheduler` 不再是可配置的键。为兼容一个次版本，已有的
持久化值 `runtime.scheduler=canonical` 或环境变量值 `HOLON_SCHEDULER=canonical` 会被
接受，并给出弃用警告。`legacy` 及其他所有值都会导致启动失败。请从部署配置中移除这个
过时的选择器。

迁移 40 把 rollout 表标记为已废弃的兼容数据。后续清理迁移会在恢复到达固定点后删除这些
表。它们不参与启动、常规调度器事务或类型化修复中的权限判定。

当存在未结束的规范执行、在途的执行工作项或已出队的队列条目时，后续清理迁移会失败关闭。
错误信息会列出受影响的 Agent ID。停止 Holon，运行
`holon debug scheduler-recovery --agent <agent>` 进行报告、应用类型化恢复，然后再次
报告。该命令可以在不触发清理的情况下打开紧邻的前一个 schema；当前二进制的其他命令做
不到。

对于仍需要旧调度器的部署，Holon v0.31.1 是回滚版本。仅在拥有迁移前数据库备份时使用它；
经后续 schema 清理迁移过的数据库不支持降级。

### Decision 子系统配置

| 键 | 类型 | 默认值 | 说明 |
|-----|------|---------|-------------|
| `decision.enabled` | boolean | `false` | 启用可选的 Decision 提供者子系统 |
| `decision.model` | model_route_ref | unset | Decision 使用的共享提供者模型路由；所选模型必须显式声明 Decision 能力 |
| `decision.local_onnx.enabled` | boolean | `false` | 启用嵌入式本地 ONNX 决策提供者 |
| `decision.local_onnx.preset` | string | `jev-selector-q4f16` | 内置本地 ONNX 模型预设名称 |
| `decision.local_onnx.model_dir` | string | unset | 包含 ONNX 模型文件和 manifest 的本地目录 |
| `decision.local_onnx.variant` | string | `q4f16` | 模型量化或变体标识 |
| `decision.local_onnx.num_threads` | integer | `1` | 本地 ONNX 推理使用的 CPU 线程数 |
| `decision.local_onnx.checksum` | string | unset | 模型目录的可选 SHA-256 校验和 |
| `decision.timeout_ms` | integer | unset | 提供者请求超时时间（毫秒） |
| `decision.max_tokens` | integer | unset | Decision 响应的最大输出 Token 数 |
| `decision.concurrency` | integer | unset | 最大并发 Decision 请求数 |
| `decision.queue_capacity` | integer | unset | 最大排队 Decision 请求数 |
| `decision.tools.enabled` | boolean | `false` | 向 Agent 暴露非权威决策工具（`AdvisoryDecision`） |
| `decision.tools.max_calls_per_turn` | integer | unset | 单轮对话允许的最大咨询工具调用次数（未设置表示不限） |
| `decision.tools.timeout_ms` | integer | unset | 咨询工具超时时间（毫秒） |
| `decision.tools.min_confidence` | float | unset | 最小置信度阈值（0.0 至 1.0）；低于该阈值时显式弃权（abstain） |

```bash
# 启用 Decision 子系统与咨询工具
holon config set decision.enabled true
holon config set decision.tools.enabled true

# 将决策路由至专用模型
holon config set decision.model "typesafe@default/typesafe-ai/jev"

# 或启用零外发的本地 ONNX 决策提供者
holon config set decision.local_onnx.enabled true
holon config set decision.local_onnx.preset "jev-selector-q4f16"

# 设置安全防护上限
holon config set decision.tools.max_calls_per_turn 3
holon config set decision.tools.min_confidence 0.65
```

## 凭据管理

凭据安全存储在 `~/.holon/credentials.json`。使用 `config credentials` 子命令，**不要直接编辑这个文件**。

### 设置凭据

```bash
# 推荐：用 --stdin 避免 shell 历史泄露
holon config credentials set --kind api_key --stdin deepseek
# 粘贴 API key 后回车（Ctrl+D 结束）

# 备选：--material（会出现在 shell 历史中，不推荐）
holon config credentials set --kind api_key --material "sk-..." deepseek
```

`<PROFILE>` 参数是你自选的标签（例如 `deepseek`、`bigmodel`、`openai`）。

### 导入凭据

`holon config credentials import <PROFILE> --from gh [--hostname github.com]`
会运行 `gh auth token --hostname <host>`，并把结果存储为 `bearer_token`
profile。这是一次显式导入，要求 `gh` 已针对该主机完成认证。

### OAuth 凭据

使用 `holon config credentials oauth` 存储和维护 OAuth 凭据 profile（例如通过
`holon config connector add ... --credential <PROFILE>` 绑定到某个连接器实例）：

- **桌面 / 交互式登录（`oauth login`）**：
  `holon config credentials oauth login <PROFILE> --endpoint <MCP_RESOURCE_URL>`
  会从 `--endpoint` 发现 OAuth protected-resource 与授权服务器元数据，并在服务器支持时动态注册客户端。默认的 `authorization_code` 流程会在 `127.0.0.1` 上打开临时回环回调（随机端口），打印授权 URL 并尝试打开浏览器；传 `--redirect-uri` 会跳过回环监听，改为提示粘贴完整回调 URL。也可以使用 `--flow device_code` 和 `--flow client_credentials`（两者都不接受 `--redirect-uri`），以及 `--scope`（省略时，`oauth login` 与 `oauth start` 默认请求 protected-resource metadata 声明的 `scopes_supported`，未声明时回退到授权服务器元数据的 `scopes_supported`，两处都未声明时不发送 `scope` 参数；显式传入 `--scope` 时仅请求指定的 scope，不与元数据 scope 合并；共享授权服务器可能列出超出目标资源所需的权限，尤其是无交互式确认的 `client_credentials` 流程，建议按需显式指定 `--scope`）、`--client-id`、`--client-secret-stdin`（从重定向的标准输入读取；拒绝交互式终端）、`--registration-redirect-uri`（当服务商的 device_code 动态注册要求 redirect URI 时，补充一条仅用于注册的 `redirect_uris`；不会打开回调监听）和发现覆盖项（`--issuer`、`--authorization-endpoint`、`--token-endpoint`、`--registration-endpoint`、`--resource-metadata-url`、`--device-authorization-endpoint`）。
- **无头 PKCE 登录（`oauth start` + `oauth complete`）**：
  `holon config credentials oauth start <PROFILE> --endpoint <URL> --redirect-uri <REGISTERED_URI>`
  会启动一个 15 分钟后过期的一次性会话，并输出
  `{profile, kind, session_id, authorization_url, scopes, expires_at}`。随后用
  `holon config credentials oauth complete <PROFILE> --session-id <ID> [--authorization-response <CALLBACK_URL_OR_CODE>]`
  完成（省略 `--authorization-response` 时从标准输入读取；优先使用完整回调 URL，以便执行 `state` 与 issuer 校验）。
- **刷新与登出**：
  `holon config credentials oauth refresh <PROFILE>` 强制刷新 token（需要 refresh token）。`holon config credentials oauth logout <PROFILE>` 删除本地 OAuth profile 与待完成的登录会话，但不会在提供方撤销授权。

端到端的 MCP 凭据与绑定流程见[接入 MCP 事件源与工具](/zh-CN/guides/connect-mcp-event-sources.md)。

### 列出与删除

```bash
holon config credentials list
holon config credentials remove deepseek
```

### 环境变量

作为凭据存储的替代方案，Holon 从环境变量读取 API key：

| 提供商 | 环境变量 |
|----------|---------------------|
| Anthropic | `ANTHROPIC_AUTH_TOKEN` |
| DeepSeek | `DEEPSEEK_API_KEY` |
| OpenAI | `OPENAI_API_KEY` |
| BigModel (Zhipu) | `BIGMODEL_API_KEY` |
| MiniMax | `MINIMAX_API_KEY` |
| Xiaomi MiMo | `XIAOMI_API_KEY` |
| OpenRouter | `OPENROUTER_API_KEY` |
| Fireworks | `FIREWORKS_API_KEY` |
| Together | `TOGETHER_API_KEY` |
| TrustedRouter | `TRUSTEDROUTER_API_KEY` |
| AI API (aiapi.network) | `AIAPI_NETWORK_API_KEY` |
| Mistral | `MISTRAL_API_KEY` |
| xAI | `XAI_API_KEY` |
| Moonshot | `MOONSHOT_API_KEY` |
| NEAR AI Cloud（TEE 推理） | `NEARAI_API_KEY` |
| Volcengine | `VOLCENGINE_API_KEY` 或 `ARK_API_KEY` |
| StepFun | `STEPFUN_API_KEY` |
| Qwen | `QWEN_API_KEY` 或 `DASHSCOPE_API_KEY` |
| HuggingFace | `HUGGINGFACE_API_KEY` 或 `HF_TOKEN` |
| Venice | `VENICE_API_KEY` |
| Chutes | `CHUTES_API_KEY` |
| NVIDIA | `NVIDIA_API_KEY` |

完整且最新的列表请运行 `holon config providers list`。

### 凭据来源

| 来源 | 说明 |
|--------|-------------|
| `none` | 不需要凭据（仅本地提供商） |
| `env` | 从环境变量读取凭据 |
| `credential_profile` | 按 profile 名从 `~/.holon/credentials.json` 读取凭据 |
| `external_cli` | 运行外部 CLI（例如 `codex`）获取凭据 |

## 提供商配置

Holon 内置 40+ 个提供商的定义。你可以在 `config.json` 中添加或覆盖提供商。

### 列出已注册提供商

```bash
holon config providers list
```

每个提供商条目会显示它的 transport 协议（`anthropic_messages`、`openai_chat_completions`
等）、base URL 和凭据要求。

### Ollama（本地）

Holon 内置 [`ollama`](/zh-CN/reference/models.md) 提供商，用于通过
[Ollama](https://ollama.com) 在本地运行模型。它不需要 API key，通过 Anthropic Messages
transport 连接本地 Ollama 服务器 `http://127.0.0.1:11434`。

1. 安装并启动 Ollama，然后拉取模型，例如 `ollama pull qwen3.8:latest`。
2. 在 `holon onboard` 中选择 Ollama，或直接设置：

```bash
holon config set model.default "ollama/qwen3.8:latest"
```

Holon 启动时不会自动探测未配置的免凭据提供商。只有在你主动启用后，系统才会发现并加载本地
Ollama（或 `vllm`）模型——例如在模型路由中引用该提供商（`model.default`、
`model.fallbacks`、`vision.default`、`vision.candidates`、`image_generation.default`
或 `models.catalog`），在 `config.json` 中声明 `providers.ollama`，或手动执行一次模型
刷新。

### 添加自定义提供商

`holon config providers set <provider> [options]` 用于创建或更新提供商。

选项：
- `--transport`：协议，取值为 `anthropic_messages`、`openai_chat_completions` 或 `openai_responses`
- `--base-url`：API 端点基础 URL
- `--credential-source`：`none`、`env`、`credential_profile` 或 `external_cli`
- `--credential-kind`：`none`、`api_key` 或 `session_token`
- `--credential-env`：环境变量名（当 source 为 `env` 时）
- `--credential-profile`：凭据存储 profile（当 source 为 `credential_profile` 时）
- `--credential-external`：外部凭据命令（当 source 为 `external_cli` 时）

通过 HTTP 控制面（`PATCH /api/control/runtime/config`）或 Web GUI 设置页，也可以在
同一批更新中为一个新的提供商 ID 同时声明 `providers.<id>.transport` 和有效的
`providers.<id>.base_url` 来创建自定义提供商。

### 提供商 HTTP 超时

自定义提供商与持久化提供商接受可选的 `timeouts` 对象，包含键
`connect_secs`、`request_secs`、`text_headers_secs`、`body_secs`、`idle_ms`
和 `total_secs`。所有字段均为可选的正整数；`0`、未知字段与超范围取值都会被视为配置错误。

| 键 | 含义 | 全局默认值 |
|-----|---------|----------------|
| `connect_secs` | 连接超时（秒） | `30` |
| `request_secs` | 请求超时（秒） | `300` |
| `text_headers_secs` | 文本响应头超时（秒） | `90` |
| `body_secs` | 响应体超时（秒） | `300` |
| `idle_ms` | 流式空闲超时（毫秒） | `300000` |
| `total_secs` | 总截止时间（秒） | 未设置（无总截止时间） |

解析优先级为 环境变量 > 端点 > 提供商 > 内置 > 全局默认值，未设置的字段继承下一层的取值。唯一覆盖默认值的内置提供商是 `llamacpp`（`text_headers_secs`：`600`）。

### 提供商端点与 Plan

提供商配置把提供商账号与其具体端点分开。旧版提供商键仍用于配置默认端点：

```bash
holon config set providers.openai.transport openai_responses
holon config set providers.openai.base_url "https://api.openai.com/v1"
```

它们是 `providers.openai.endpoints.default.transport` 和
`providers.openai.endpoints.default.base_url` 的快捷方式。当同一提供商账号需要另一个
transport、base URL 或凭据策略时，使用端点键：

```bash
holon config set providers.volcengine.endpoints.image-openai.transport openai_chat_completions
holon config set providers.volcengine.endpoints.image-openai.base_url "https://ark.cn-beijing.volces.com/api/plan/v3"
holon config set providers.volcengine.plans.image-openai.endpoint image-openai
```

plan 把稳定的提供商别名（例如 `volcengine-image-openai`）映射到具名端点。规范化选择会
显式持久化该路由，例如 `volcengine@image-openai/model-id`。已有的内置别名和更旧的
`provider/model` 引用继续作为兼容输入可用。

同一提供商的协议子端点共用同一个提供商账号，因此会继承主入口配置的凭据。为
`opencode-go` 配置 credential profile 后，其 `@messages` 路由同样可用；为
`tencent-tokenhub` 配置后，其 `@messages` 与 `@responses` 路由同样可用：

```bash
holon config set providers.opencode-go.auth.source credential_profile
holon config set providers.opencode-go.auth.kind api_key
holon config set providers.opencode-go.auth.profile "opencode-go:default"
```

- 继承只发生在同一提供商的 `(provider, endpoint)` 组合之间，不跨提供商复用凭据。
- 只有共用提供商账号的子端点才会继承：自带独立密钥的 plan 端点（`dashscope-token-plan`、`stepfun-plan`、`byteplus-coding`）保留自己的密钥，不会回落到主账号。
- 子端点显式配置的凭据优先：`providers.<子端点 id>.auth` 或 `providers.<provider>.endpoints.<endpoint_id>.auth` 均优先于继承。
- 主入口没有配置凭据时，子端点保留内置默认值，不会凭空获得凭据。

### 提供商模型发现（Provider Discovery）

模型发现与推理 `transport` 分开配置，因此支持多种协议的网关可以共用同一份模型列表：

```bash
holon config set providers.my-gateway.discovery.kind openai_models
holon config set providers.my-gateway.discovery.path /models
holon config set providers.my-gateway.discovery.decoder magpie
holon config set providers.my-gateway.endpoints.anthropic.discovery.path /v1/models
```

- `providers.<id>.discovery` 是提供商级默认配置；`providers.<id>.endpoints.<endpoint_id>.discovery` 可按端点覆盖。
- `kind`：`openai_models` 或 `disabled`。`disabled` 会关闭包括 `openai_chat_completions` 默认 `/v1/models` 回退在内的自动发现。
- `path`：相对于生效端点的 `base_url`。配置加载时会拒绝绝对 URL、`..` 路径段、查询串、片段和百分号转义，拼接后的 URL 不会离开端点所在源。
- `decoder`：可选，指定如何解析模型列表响应。默认为 `openai_compatible`。内置 `magpie` 提供商已默认启用 `magpie` 解码器；若自定义网关返回带 `display_name`/`owned_by`/`context_window`/`kind` 的 Magpie 形态列表，也可显式设为 `magpie`。支持的解码器包括 `openai_compatible`、`magpie`、`aiapi_network`、`martllm`、`hugging_face`、`kilo`、`near_ai`、`open_code_go`、`open_router`、`synthetic`、`tencent_token_hub`、`trusted_router`、`venice`、`vercel_ai_gateway`、`arcee`；`ollama` 由专用路径处理，不可配置。设置 `decoder` 时必须同时配置 `kind`，且 `disabled` 不能搭配 `decoder`；未知值或 `disabled` + `decoder` 属于配置错误。
- 未配置 `discovery` 时保持原有行为。未知 `kind` 值与未知字段会直接报配置错误，不会静默回退。
- 发现缓存按 `provider@endpoint` 隔离；修改某端点的 `base_url` 或 `discovery.path` 只会让该端点的缓存失效。

### 删除提供商

```bash
holon config providers remove my-proxy
```

## 提供商 OAuth 与登录流程

部分提供商使用 OAuth 或浏览器登录，而不是静态 API key。Holon 支持两种 OAuth 风格流程：

### OpenAI Codex OAuth

Codex 支持两种 OAuth 流程：

- **设备 OAuth（推荐）**：Holon 请求设备码，打印验证 URL 和用户码。在任意浏览器中打开
  该 URL 并输入用户码，daemon 会自动轮询完成状态。整个流程作为后台任务运行（见 Web GUI
  的任务监控）。
- **浏览器 OAuth**：`codex` CLI 打开浏览器进行 OAuth 登录，并把凭据存储在本地。Holon
  通过 `external_cli` 读取它。

浏览器 OAuth 使用 `credential_source: external_cli` 和 `credential_kind: oauth`；设备
OAuth 则通过引导向导完成。

如果凭据过期，再次运行 `holon onboard`：向导会检测到过期并引导你重新认证。

### Vercel AI Gateway OIDC

Vercel AI Gateway 使用 OpenID Connect（OIDC）进行认证。当选择 Vercel 作为提供商时，
引导向导支持这一流程。

对于 OAuth 和 OIDC 流程，推荐的设置路径是：

```bash
holon onboard
```

向导会处理整个 OAuth 流程并安全存储凭据。除非你在编写无头部署脚本，否则不要尝试在
`config.json` 中手动配置 OAuth 提供商。

## 列出可用模型

```bash
holon config models list
```

默认仅列出已就绪、可选的模型。加 `--all` 可包含不可用模型及其诊断原因（等价于
`include_unavailable=true`），并可用 `--provider <provider>` 或
`--operation <view_image|generate_image>` 进一步收窄。每条记录包含规范
`model_ref`、可用性、可选标记、凭据状态、媒体能力与策略（上下文窗口、最大输出
token 数、能力）。

`holon config providers list` 仍是配置平面清单：列出全部内置与已配置提供商，不含
可用性与媒体聚合。若需要运行时解析后的投影（可用性、transport、凭据状态、按媒体
操作的可选模型计数），使用 `holon config model-providers list`，它与
`GET /api/models/providers` 同源：

```bash
holon config model-providers list                        # 可达的提供商
holon config model-providers list --operation generate_image
holon config model-providers list --all                  # 包含不可用提供商
```

## Agent 级模型覆盖

每个 Agent 都可以覆盖默认模型：

```bash
holon agent model set "anthropic@default/claude-sonnet-4-6" reviewer
```

该覆盖存储在 Agent 自己的配置中，而不是全局的 `model.default`。

## 诊断

```bash
# 完整系统健康检查，包括模型可用性
holon config doctor

# 列出所有配置键及其类型和默认值
holon config schema
```

`config doctor` 报告：默认模型、回退模型、逐模型可用性、提供商设置和重试策略。

## 配置文件位置

Holon 按以下顺序解析配置目录：

1. `$HOLON_HOME/config.json`（设置了 `HOLON_HOME` 时）
2. `~/.holon/config.json`（回退）

凭据遵循同样的规则，使用 `credentials.json`。

## TUI 设置

| 键 | 取值 | 默认值 | 说明 |
|-----|--------|---------|-------------|
| `tui.alternate_screen` | `auto`、`always`、`never` | `auto` | 备用屏幕缓冲区行为 |

TUI 调试探针由环境变量控制：

| 环境变量 | 取值 | 默认值 | 说明 |
|----------------------|--------|---------|-------------|
| `HOLON_TUI_PRESENTATION_LOG` | `1`、`true`、`yes`、`on`、`debug` | unset | 为流驱动的呈现决策启用 `<HOLON_HOME>/logs/tui/presentation.jsonl` 调试日志 |
| `HOLON_TUI_PRESENTATION_LOG_MAX_BYTES` | 正整数，单位字节 | `5242880` | 当呈现调试日志达到该大小时轮转 |

## 运行时可观测性

OTLP trace 导出是可选的，默认关闭。控制 API 运行时，OpenMetrics 通过受保护的
`/api/control/runtime/metrics` 端点暴露。

| 键 | 类型 | 默认值 | 说明 |
|-----|------|---------|-------------|
| `runtime.observability.otlp.enabled` | boolean | `false` | 启用有界的 OTLP/HTTP JSON trace 导出器 |
| `runtime.observability.otlp.endpoint` | string | unset | 完整的 HTTP 或 HTTPS OTLP trace 端点，通常以 `/v1/traces` 结尾 |
| `runtime.observability.otlp.headers` | json_object | `{}` | 静态的非机密请求头 |
| `runtime.observability.otlp.credential_profile` | string | unset | 作为 bearer authorization 头注入的凭据 profile |
| `runtime.observability.otlp.queue_capacity` | positive integer | `1024` | 非阻塞导出器队列中等待的最大 span 数 |
| `runtime.observability.otlp.batch_size` | positive integer | `128` | 单个导出请求中的最大 span 数 |
| `runtime.observability.otlp.batch_interval_ms` | positive integer | `1000` | 最大批处理延迟 |
| `runtime.observability.otlp.timeout_ms` | positive integer | `5000` | 每个请求的导出超时 |

OTLP 设置在 daemon 启动时生效。Collector、Prometheus、Grafana、告警和故障排查示例见
[运行时可观测性指南](/zh-CN/reference/observability)。

## Web 抓取/搜索设置

| 键 | 类型 | 默认值 | 说明 |
|-----|------|---------|-------------|
| `web.fetch.enabled` | boolean | `true` | 启用 WebFetch 工具 |
| `web.fetch.max_chars` | integer | `20000` | 返回给模型的最大字符数 |
| `web.fetch.max_response_bytes` | integer | `750000` | 截断前的最大响应字节数 |
| `web.fetch.timeout_seconds` | integer | `20` | 每个请求的超时 |
| `web.fetch.max_redirects` | integer | `5` | 最大重定向跳数 |
| `web.fetch.allowed_hosts` | string_list | `[]` | 允许的主机（为空表示全部） |
| `web.fetch.denied_hosts` | string_list | `[]` | 被屏蔽的主机 |
| `web.search.enabled` | boolean | `true` | 启用 WebSearch 工具 |
| `web.search.builtin_provider.enabled` | boolean | `true` | 当活跃模型提供商支持时，默认启用提供商声明的内置网页搜索 |
| `web.search.provider` | string | `"auto"` | 默认搜索提供商，或 `auto` |
| `web.search.native_default` | string | `"auto"` | 派生独立原生搜索条目的覆盖键：`auto`（默认）为每个具备可独立派发原生搜索能力的已认证模型提供商派生一个原生条目，`off` 关闭派生，填具体模型提供商 id 则只派生该提供商；显式 `web.providers` 条目始终优先 |
| `web.search.mode` | enum | `"fallback"` | 默认路由模式：`single`、`fallback` 或 `aggregate` |
| `web.search.providers` | string_list | `[]` | auto 模式下显式的提供商尝试顺序 |
| `web.search.max_results` | integer | `5` | 返回的最大结果数 |
| `web.search.max_provider_attempts` | integer | `3` | fallback/aggregate 路由尝试的最大提供商数 |
| `x_search.enabled` | boolean | `true` | 有 xAI 凭据时自动启用 `XSearch`；设为 `false` 可隐藏它 |
| `x_search.model` | model_ref | — | 用于隔离 `XSearch` 请求的可选 xAI 模型路由 |
| `x_search.timeout_seconds` | integer | `60` | 隔离 xAI `XSearch` 请求的超时 |
| `web.providers.<name>.kind` | string | required | 提供商类型：`duck_duck_go`、`searxng`、`brave`、`google`、`deepseek`、`zai`、`bigmodel`、`tencent_cloud_wsa`、`bocha`、`tavily`、`keenable`、`exa`、`searchapi`、`tapline`、`perplexity`、`firecrawl`、`open_ai_native`、`anthropic_native`、`gemini_native` 或 `command` |
| `web.providers.<name>.base_url` | string | unset | 自定义提供商端点 |
| `web.providers.<name>.credential_profile` | string | unset | API 型提供商的凭据 profile |
| `web.providers.<name>.engine_id` | string | `google` 必填 | 引擎选择项。`kind=google` 时是 Programmable Search 引擎 ID（`cx`）；在 programmablesearchengine.google.com 创建引擎并启用“搜索整个网络”，即可查询整个网络而非受限站点索引。`kind=zai` 时选择 Z.AI 引擎（`search-prime`，默认值）。`kind=bigmodel` 时选择 BigModel 引擎（`search_std`、`search_pro`、`search_pro_sogou`、`search_pro_quark`，默认 `search_pro`）。其他类型不接受 `engine_id` |
| `web.providers.<name>.model_route` | model_route_ref | unset | 仅 native 类型：绑定一条具体模型路由（例如 `openai@default/gpt-5.4`），由该路由的传输、端点和凭据执行独立的服务端搜索 |
| `web.providers.<name>.capabilities` | json_object | derived | `holon config get` 和路由诊断暴露的只读能力元数据 |
| `web.providers.<name>.command.argv` | string_list | unset | `kind=command` WebSearch 提供商的命令参数模板（支持 `{{query}}` 和 `{{max_results}}`） |
| `web.providers.<name>.output.format` | enum | `"json"` | 命令提供商 stdout 格式 |
| `web.providers.<name>.output.mapping.title` | string | unset | 用于映射结果标题的 JSON 路径 |
| `web.providers.<name>.output.mapping.url` | string | unset | 用于映射结果 URL 的 JSON 路径 |
| `web.providers.<name>.output.mapping.snippet` | string | unset | 用于映射结果摘要的可选 JSON 路径 |
| `web.providers.<name>.output.mapping.published_at` | string | unset | 用于映射发布时间戳的可选 JSON 路径 |
| `web.providers.<name>.limits.timeout_ms` | integer | `10000` | 命令提供商执行超时（毫秒） |
| `web.providers.<name>.limits.max_output_bytes` | integer | `200000` | 命令提供商 stdout 字节数上限 |

省略 `WebSearch.provider` 时沿用配置的提供商与模式。传入 `"auto"` 时按自动候选顺序和配置模式路由；传入 `"aggregate"` 时仅在本次调用中按相同顺序串行聚合，按规范化 URL 去重，达到 `max_results` 或尝试次数上限即停止。指定具体 ID 则只查询该提供商，失败不回退。若已注册名为 `auto` 或 `aggregate` 的提供商，显式传入同名值会报错；请改名或省略该参数。此规则不改变配置中的提供商 ID 或 `WebFetch` 的行为。

未配置任何提供商时，自动顺序为内置的免 key 回退链 Firecrawl -> Keenable -> DuckDuckGo；显式配置的提供商始终优先于该链。

即使默认模式为 `single`，显式聚合也可能把同一查询发送给多家提供商，增加外发、费用或延迟。如需每次最多尝试一家，请将 `web.search.max_provider_attempts` 设为 `1`。这不是提供商白名单，也不限制多次独立调用。

原生服务端搜索提供商（如 `open_ai_native` 与 `gemini_native` 这类 native `web.providers` 类型，含经 Codex 传输绑定的路由）仅在显式点名时运行。具备可用凭证且声明可独立派发原生搜索能力的模型提供商（目前为 `openai`、`openai-codex` 与 `gemini`）还会零配置自动派生一个原生条目，绑定模型目录 preferred route；`web.search.native_default` 可固定单个提供商、用 `off` 关闭派生或用 `auto` 恢复默认，同 id 的显式 `web.providers` 条目优先于派生条目。派生条目保持显式点名边界：省略 `WebSearch.provider`、传入 `auto`/`aggregate` 或配置 `web.search.providers` 都不会触发它们；只有以 `provider` 显式传入其 ID 才会执行，且绑定的 `model_route` 必须可解析并声明 builtin web search。独立请求只携带查询与必要的搜索参数——不含对话历史、工作区数据或其他工具。结果仅取厂商结构化引用来源，按 URL 去重后最多返回 `max_results` 条；已执行搜索但无可映射来源时返回空结果列表，未执行搜索的纯回答则显式失败。任何失败对本次调用都是终态：native 派发绝不回退到其他提供商或路由。

DeepSeek、Z.AI 与 BigModel 的独立搜索服务同样支持零配置发现。全局独立搜索开启且存在绑定在官方 DeepSeek（`api.deepseek.com`）、Z.AI（`api.z.ai`）或 BigModel（`open.bigmodel.cn`）站点的已认证模型提供商时，Holon 会用该官方 key 派生一个仅显式点名可用的 `deepseek`、`zai` 或 `bigmodel` 条目；绑定多个站点则各派生一次。第三方代理或仅兼容协议的端点不会派生，key 也不会跨站借用。显式 `web.providers` 条目优先且不会被重复列出。派生条目不会进入默认、`auto` 或 `aggregate` 候选链，只有把其 ID 作为 `WebSearch.provider` 传入才会运行。列举不发起请求，也不探测权限或额度；发现不代表账号已具备搜索权限，实际搜索请求可能计费。

## 运行时数据库保留策略（Retention）

为 SQLite 运行时事件、对话记录和工具执行配置自动保留清理：

| 键 | 类型 | 默认值 | 说明 |
|-----|------|---------|-------------|
| `runtime.retention.enabled` | boolean | `false` | 启用有界运行时 SQLite 保留清理。默认关闭，仅在显式配置时启用。 |
| `runtime.retention.interval_hours` | positive integer | `6` | 启用保留时，daemon 执行保留清理轮次的间隔小时数。 |
| `runtime.retention.audit_events_days` | positive integer | `30` | 审计事件保留的天数窗口。 |
| `runtime.retention.audit_events_min_rows_per_scope` | positive integer | `4096` | 每个 Agent 或 host scope 独立保留的最小审计事件行数。 |
| `runtime.retention.transcript_entries_days` | positive integer | `90` | 对话记录保留的天数窗口。 |
| `runtime.retention.transcript_entries_min_rows` | positive integer | `20000` | 全局保留的最小对话记录行数。 |
| `runtime.retention.tool_executions_days` | positive integer | `90` | 工具执行保留的天数窗口。 |
| `runtime.retention.tool_executions_min_rows` | positive integer | `15000` | 全局保留的最小工具执行行数。 |
| `runtime.retention.usage_attempts_days` | positive integer | `400` | attempt 级用量账本保留的天数窗口，与 trace 保留窗口相互独立。 |
| `runtime.retention.usage_attempts_min_rows` | positive integer | `20000` | 全局保留的最小 usage attempt 行数。 |
| `runtime.retention.incremental_vacuum_pages` | positive integer | `256` | 保留清理后向 SQLite 增量 vacuum 请求的最大页数。 |

## 命令任务输出安全

为后台命令任务配置磁盘输出上限与执行配额。文件系统剩余空间监控已移至
daemon 磁盘监控（见下文）；旧水位键仅作为该监控的兼容输入继续接受：

| 键 | 类型 | 默认值 | 说明 |
|-----|------|---------|-------------|
| `runtime.command_task_output_retention_bytes` | integer bytes | `8388608` (8 MiB) | 单个命令任务在磁盘上保留的最大 stdout/stderr 合并字节数。超出后保留有界的头部和尾部，并插入显式截断标记。最小 4096 字节。 |
| `runtime.command_task_output_quota_bytes` | integer bytes | `67108864` (64 MiB) | 命令任务 stdout/stderr 累计输出的总字节数硬性执行配额。超出此配额将终止该命令任务以防失控。必须 $\ge$ 保留字节数。 |
| `runtime.command_task_min_free_disk_bytes` | integer bytes | 未设置 | 旧版磁盘空闲字节水位。仅作为 `runtime.daemon_disk_warn_free_bytes` 的兼容输入接受；不再限制命令输出。 |
| `runtime.command_task_min_free_disk_percent` | integer (0-100) | 未设置 | 旧版磁盘空闲百分比水位。仅作为 `runtime.daemon_disk_warn_free_percent` 的兼容输入接受；不再限制命令输出。 |

### 环境变量

每个命令任务输出安全配置均可通过环境变量覆盖：

| 环境变量 | 说明 |
|----------|------|
| `HOLON_COMMAND_TASK_OUTPUT_RETENTION_BYTES` | 覆盖 `runtime.command_task_output_retention_bytes` |
| `HOLON_COMMAND_TASK_OUTPUT_QUOTA_BYTES` | 覆盖 `runtime.command_task_output_quota_bytes` |
| `HOLON_COMMAND_TASK_MIN_FREE_DISK_BYTES` | 覆盖 daemon 磁盘监控的旧版兼容输入 `runtime.command_task_min_free_disk_bytes` |
| `HOLON_COMMAND_TASK_MIN_FREE_DISK_PERCENT` | 覆盖 daemon 磁盘监控的旧版兼容输入 `runtime.command_task_min_free_disk_percent` |

## Daemon 磁盘监控

daemon 独立于命令活动，对承载运行时状态存储与命令输出产物根目录的文件系统
采样剩余空间，并通过 daemon health/status 以及向默认 agent 的尽力通知报告
低空间与恢复转换。这些配置支持运行时变更：配置 reload 直接作用于监控，
无需重启 daemon。

| 键 | 类型 | 默认值 | 说明 |
|-----|------|---------|-------------|
| `runtime.daemon_disk_monitor_enabled` | boolean | `true` | 在 daemon 健康循环中采样运行时状态与命令输出文件系统的剩余空间。禁用会停止采样，但不代表已恢复。 |
| `runtime.daemon_disk_monitor_interval_secs` | positive integer | `60` | daemon 磁盘监控采样周期的间隔秒数。 |
| `runtime.daemon_disk_warn_free_bytes` | nonnegative integer | `5368709120` (5 GiB) | 以空闲字节数表示的低空间告警阈值。零禁用该分量。显式值优先于旧键 `runtime.command_task_min_free_disk_bytes`。 |
| `runtime.daemon_disk_warn_free_percent` | integer (0-100) | `0` | 以文件系统总容量百分比表示的低空间告警阈值。零禁用该分量，并优先于旧键 `runtime.command_task_min_free_disk_percent`。 |

每个阈值分量独立解析：显式新键优先，其次是对应显式配置的旧键（配置文件或
`HOLON_COMMAND_TASK_MIN_FREE_DISK_*` 环境变量），最后是上述默认值。显式零
会覆盖旧值并禁用该分量。两个分量都未配置时，每个文件系统的告警阈值取
5 GiB 与总容量的 10%（向上取整）中的较小值。只要配置了任一分量，
则仍按原规则取解析后的字节阈值与总容量百分比（向上取整）中的较大值。
两个分量都设为零时仍继续采样，但不再产生低空间告警。daemon 健康与状态
报告中的 `threshold_bytes` 为该文件系统的实际阈值。

## Inbox 保留与清理

| 键 | 类型 | 默认值 | 说明 |
|-----|------|---------|-------------|
| `runtime.inbox_acked_retention_secs` | 正整数（秒） | `604800`（7 天） | 从确认时间起算；算出的截止时间必须能用四位数 UTC 年份表示。 |
| `runtime.inbox_prune_interval_secs` | 非负整数（秒） | `3600`（1 小时） | `0` 关闭周期清理；正值必须能由宿主机的 daemon 定时器表示。 |

无效或超出可表示范围的值会导致启动报错。配置在 daemon 挂载 inbox 时生效，
首次清理会等待一个完整周期；重启后不会补跑停机期间错过的轮次。对每个
owner，清理不会跨过未读、未到龄或仍有活跃认领的条目。去重墓碑独立到期。

**升级前请注意：** 默认策略同样适用于旧 inbox 库里已确认的条目。
删除后的历史载荷不能通过 inbox 恢复。如需保留更久，请在**启动新版 daemon 前**
在 `config.json` 中调大 `runtime.inbox_acked_retention_secs`，或将
`runtime.inbox_prune_interval_secs` 设为 `0` 以关闭周期清理。
`holon inbox status` 的 `retained_floor_position` 是该 owner 最后已清理的位置。
游标小于该位置时返回 `gap_detected`，等于该位置时仍可继续读。

## Agent 模板远程源

配置 Holon 同步以填充 Agent 模板目录的远程 Git 仓库：

| 键 | 类型 | 默认值 | 说明 |
|-----|------|---------|-------------|
| `agent_templates.remote_sources` | json_object | `{}` | 源 ID 到远程源配置的映射 |
| `agent_templates.remote_sources.<id>.url` | string | required | Git 仓库 URL（HTTPS） |
| `agent_templates.remote_sources.<id>.ref` | string | unset | Git ref（分支、标签或提交）；默认为仓库的默认分支 |
| `agent_templates.remote_sources.<id>.enabled` | boolean | `true` | 该源是否启用同步 |
| `agent_templates.remote_sources.<id>.credential_profile` | string | unset | 私有仓库的凭据 profile |

daemon 在启动时运行同步任务，把远程源模板拉取到本地模板库（`~/.agents/agent_templates`）。
重新同步会复用已记录安装映射，并拒绝覆盖本地编辑过的模板。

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

## Inbox 载荷上限

| 配置键 | 类型 | 默认值 | 说明 |
|--------|------|--------|------|
| `runtime.inbox_max_payload_bytes` | 整数 | `524288`（512 KiB） | 载荷上限，单位为字节。合法范围为 1 到 `min(usize::MAX, 9223372036854775807)`，包含端点（`usize::MAX` 取决于平台）。 |

可在 `config.json` 中设置，也可运行 `holon config set runtime.inbox_max_payload_bytes 307200`；
设置后重启 daemon。内置 webhook 以前单独使用 256 KiB 上限，现在与 inbox store
共享 512 KiB 的默认上限。内置 `POST /api/inbox/webhooks/{token}`
按原始请求体的字节数计算，超限返回 HTTP `413` 和错误码 `payload_too_large`。
经其他入口写入 inbox store 的载荷也受同一上限约束。enqueue 和 wake 的 HTTP 回调
仍各自使用 256 KiB 的请求体上限。未读 inbox 配额耗尽仍返回 HTTP `429`。

## Decision 子系统

Decision 子系统在 Agent 面临高歧义选择时提供非权威的咨询性第二意见（advisory second opinion），并与主对话模型解耦：

- **设计上非权威：** `AdvisoryDecision` 的结果属于结构化证据（排序选项、建议选择、置信度与推理摘要）。它绝不授予权限、不绕过执行门禁，也不改变生命周期状态。
- **提供者类型：** Holon 支持三种 Decision 提供者：
  - **本地 ONNX：** 基于 `local-onnx` feature 的嵌入式零网络外发推理，采用内置预设（如 `jev-selector-q4f16`）与 question-tail 尾部编码。
  - **原生 Jev：** 直接对接 TypeSafe Jev 协议的 HTTP 端点。
  - **OpenAI 兼容：** 显式声明 Decision 能力的标准远程模型端点。
- **路由隔离：** Decision 模型需要显式能力声明与独立路由，避免决策流量与主 Agent 对话上下文产生资源争用。
- **防御性防护：** 可配置 `decision.tools.max_calls_per_turn` 限制每轮最大调用次数，并通过 `decision.tools.min_confidence` 在置信度不足时强制弃权。

## 受监督子 Agent 维护

守护进程的清理协调器负责观察被保留的私有子 Agent。父级 Agent 可以直接调用 `DeleteAgent` 发起清理，创建子 Agent 时无需指定保留时长。`ListSubagents` 分页列举调用方直接监督的子 Agent，无需拉起子 Agent；`include_cleanup=true` 按需附带诊断，不改变成员或删除权限。

| 配置键 | 类型 | 默认值 | 说明 |
| --- | --- | --- | --- |
| `runtime.reclamation.reminders_enabled` | boolean | `true` | 为连续闲置满 7×24 小时的受监督临时子 Agent 发送持久化、去重的内部提醒：每 24 小时有界分页巡检全量候选，同一子 Agent 距上次成功投递至少 7×24 小时才可重复，每个父级每 24 小时最多收到 1 批（最多 16 个）提醒 |
| `runtime.reclamation.idle_retirement_enabled` | boolean | `false` | 协作式退出完全空闲的子 Agent 运行时实例，保留身份、历史记录与磁盘文件 |
| `runtime.reclamation.idle_grace_seconds` | positive_integer | `600` | 仅用于协作式空闲运行体退役的观察宽限期（秒）；与每日巡检及 7 天提醒门槛解耦，不会主动注销或删除 Agent 身份 |

清理提醒默认开启；空闲退役默认关闭（需显式 opt-in）。两项功能均支持运行时配置热重载，且以下四类周期彼此独立：

- **候选发现扫描周期（每 24 小时一轮）**：仅作用于普通父代理提醒的候选发现，通过有界分页覆盖全量并持久化轮次游标与下次到期时间；重启后可续扫、已完成轮次不重跑、频繁重启不推迟、跨多日停机仅补一轮。
- **连续闲置门槛与同一子代理重复间隔（7×24 小时）**：按当前有效监督关系与活动证据判断，连续无交互、无输出且无活动执行满 7×24 小时才进入候选（证据不足从首次可靠观察起算，不按身份年龄推断；恢复活动、输出、活动执行、监督转移或同 ID 换代均重新计时）。同一子代理持续闲置时，距上次**实际成功投递**至少再满 7×24 小时才可重复；未实际投递或投递前复核失效的批次不消耗配额。
- **父级合批与限频（每父级每 24 小时至多 1 批）**：同一父级单批最多合并 16 个到期子代理；已停止、预算耗尽或暂时忙碌的父级会延后而不丢失待发批次；投递前复核确保失效候选不发给旧监督者。保留中的 WorkItem、timer 仅作提示；文案明确说明可继续保留、不催促删除，且提醒永远不会触发自动删除。
- **实例退役宽限期（`idle_grace_seconds`，默认 `600` 秒）**：仅控制 `idle_retirement_enabled` 的运行体退出门槛，不改变提醒门槛。删除任务执行、崩溃恢复、孤儿监督检测及反复清理失败的 operator 通知仍保持原 60 秒协调器节奏，不受 24 小时巡检门控或 `reminders_enabled = false` 阻塞。

关闭功能会阻止新的清理接纳，但已接纳的删除任务会继续执行。空闲退役会拒绝活动中的工作、等待、定时器与待处理唤醒义务。默认的回调端点在退役后依然有效，可在外部事件到达时通过宿主入口重新加载 Agent。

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

<a id="mcp-plugin-host"></a>
<a id="connectors"></a>
## 连接器

连接器实例与按 Agent 划分的绑定配置在 `$HOLON_HOME/config.json` 的 `connectors` 下。使用 `holon config connector`（别名 `config mcp`）通过运行中的 daemon 管理；读取时仍兼容既有的 `installations` 和 `grants` 键。会话池字段（`idle_ttl_secs`、`session_scope` 和 `exclusive_keys`）可通过 `add` 的对应参数配置。runtime 会在工具操作和订阅投递时重新校验绑定。MCP 操作流程见[接入 MCP 事件源与工具](/zh-CN/guides/connect-mcp-event-sources.md)。

### `connectors.instances.<id>`

`connectors.instances` 下的每个键注册一个由操作者管理的连接器实例（连接器 ID 的 UTF-8 编码长度为 1–128 字节，不得包含空白字符或控制字符，且不能为 `.` 或 `..`）：

| 字段 | 类型 | 默认值 | 说明 |
| --- | --- | --- | --- |
| `enabled` | boolean | `true` | 该实例是否可用于提供工具调用（对于 MCP 传输，还包括事件订阅） |
| `description` | string | unset | 供 `holon config connector list` 与 Agent 提示词使用的简短目录标签 |
| `transport` | string | required | 传输协议：`stdio`、`streamable_http`、`openapi`、`graphql` 或 `jsonrpc` |
| `program` | string | required（`stdio`） | 直接启动的可执行文件名或路径，不经过 shell（仅 `stdio`） |
| `args` | string_list | `[]` | 传给 `program` 的参数列表（仅 `stdio`） |
| `url` | string | required（HTTP 传输） | 供 `streamable_http`、`openapi`、`graphql` 和 `jsonrpc` 使用的 `http://` 或 `https://` 端点 URL；拒绝内嵌凭据和 `#fragment` |
| `schema_url` | string | unset | 可选的 OpenAPI 或 OpenRPC 文档位置（仅 `openapi` 和 `jsonrpc`）：`http://` 或 `https://` URL、绝对文件路径或 `file://` URL。远程文档匿名抓取；若 OpenAPI 2.0 或 OpenRPC 文档声明的 server origin 与 `url` 不一致，将被拒绝 |
| `headers` | object | `{}` | 可选的非敏感静态请求头（仅 `openapi`）。会拒绝 `Authorization`、`Host` 等保留请求头；敏感认证请使用 `credential_profile` |
| `credential_profile` | string | unset | 绑定到该实例的 `$HOLON_HOME/credentials.json` 凭据 profile ID |
| `env` | object | `{}` | 子进程环境变量模板（仅 `stdio`） |
| `min_poll_interval_ms` | integer | `1000` | MCP 事件轮询周期的最小间隔毫秒数（下限钳制为 `100`） |
| `connect_timeout_ms` | integer | `30000` | 连接超时毫秒数（最小 `100`） |
| `request_timeout_ms` | integer | `30000` | 单次请求超时毫秒数（最小 `100`） |
| `close_timeout_ms` | integer | `5000` | 优雅关闭与子进程回收超时毫秒数（最小 `100`） |
| `idle_ttl_secs` | integer | `0` | 仅限 MCP 传输（`stdio`、`streamable_http`）；`openapi`、`graphql` 和 `jsonrpc` 会拒绝该字段。`0` 表示工具调用保持临时连接（连接、调用、关闭）；正数表示工具调用走池化的 MCP 会话，并在最后一次使用后继续保持该秒数 |
| `session_scope` | string | `"per_agent"` | 仅限 MCP 传输（`stdio`、`streamable_http`）；`openapi`、`graphql` 和 `jsonrpc` 会拒绝该字段。池化工具会话的隔离范围：`per_agent` 或 `shared`（不影响事件采集共享） |
| `exclusive_keys` | string_list | `[]` | 仅限 MCP 传输（`stdio`、`streamable_http`）；`openapi`、`graphql` 和 `jsonrpc` 会拒绝该字段。可选的冲突键（每个 1–256 字节，不含控制字符）；如果已有池化会话持有重叠键，会在连接前被驱逐 |

只有 MCP 传输（`stdio`、`streamable_http` 及 MCP `package` 实例）支持 inbox 事件；`openapi`、`graphql` 和 `jsonrpc` 连接器仅提供工具。经核验的 GitHub 可重放轮询源会在同一 daemon 内的可重放 Source Stream 中自动归并抓取，不再提供 `poll_scope` 配置项；旧配置中显式设置的 `"poll_scope": "per_agent"` 仍会被兼容读取并在保存与重启后保持隔离，旧的 `"poll_scope": "shared"` 等同于省略该字段。

对于 `stdio` 实例，`env` 的值可以引用从所绑定凭据 profile 解析的占位符：`{{secret}}`、`{{username}}`、`{{password}}`、`{{access_token}}`、`{{refresh_token}}`，或 profile 的 `fields` 映射中存储的任意自定义键 `{{field}}`。模板仅在宿主进程内部展开，若引用的字段缺失或为空则 fail-closed 拒绝；Agent 的 shell 环境永远不会收到原始凭据。对于 HTTP 传输（`streamable_http`、`openapi`、`graphql` 和 `jsonrpc`），HTTP 认证直接从绑定的凭据 profile 提供（bearer token、用户名/密码或 OAuth 状态）。MCP `streamable_http` 实例还可以使用自定义渲染请求头模板；基于 schema 的 `openapi`、`graphql` 和 `jsonrpc` 连接器会拒绝带有自定义请求头模板的凭据 profile。

### `connectors.access`（规范）与旧版 `connectors.bindings`

`connectors.access` 是规范的连接器级访问授权数组：

```json
{
  "connectors": {
    "access": [
      { "agent_id": "main", "connector_id": "team-events" },
      { "agent_id": "*", "connector_id": "public-events" }
    ]
  }
}
```

| 字段 | 类型 | 说明 |
| --- | --- | --- |
| `agent_id` | string | 精确的 Agent ID，或用 `"*"` 匹配全部 Agent |
| `connector_id` | string | 在 `connectors.instances` 下声明的实例键名（读取时兼容旧版 `installation_id`） |

connector access 表示该 Agent 可以使用对应连接器实例声明的全部工具与事件，**不会**自动启动事件订阅。事件订阅由 `holon inbox sub`、`holon inbox follow` 或 `holon inbox follow-pr` 单独管理，订阅的 cursor/generation/status 状态不会写入 `config.json`。

**旧版 `connectors.bindings` 迁移**：继续读取旧版 `connectors.bindings`（`tools`、`events`、`allowed_arguments`、`allowed_delivery`），并在读取时于内存中规范化为连接器级访问（诊断投影 `source=legacy_migrated`）并输出一次迁移警告；旧版按工具、按事件、参数与投递模式字段不再作为运行时准入上限。后续任意连接器配置写入或 `holon config connector normalize` 都会原子落盘规范的 `connectors.access`（保留磁盘上的旧 `bindings` 作回滚与诊断）。一旦 `connectors.access` 存在（即使为空），它就是唯一的运行时准入来源。

访问控制遵循 fail-closed 原则：缺少 connector access 时，工具调用与新订阅会被拒绝，既有订阅会停止并保留 `authorization_revoked` 诊断状态。若 Agent 可访问多个 MCP 实例且调用方省略了 `connector_id`，宿主会返回 `ambiguous_source` 及候选实例 ID，不会隐式择一。

### 示例

请将下方示例中的连接器 ID、URL、事件名称、参数约束与工具名称替换为你自己的服务器和 schema 对应的值。

使用 `holon config mcp`（`holon config connector` 的别名）：

```bash
holon config mcp add team-events \
  --http https://mcp.example.com/mcp \
  --credential team-events \
  --min-poll-interval-ms 2000

holon config connector bind --agent main --connector team-events \
  --tool lookup_item \
  --event example.events \
  --allow-arg repo=example/project
```

OpenAPI 连接器：

```bash
holon config connector add billing-api \
  --openapi https://billing.example.com \
  --schema-url https://billing.example.com/openapi.json \
  --header X-Api-Version=2026-01-01 \
  --credential billing-api
holon config connector bind --agent main --connector billing-api --tool 'get:/invoices/{id}'
```

GraphQL 使用 `--graphql <URL>`，JSON-RPC 使用 `--jsonrpc <URL> --schema-url <OPENRPC_DOC>`。事件仅支持 MCP 实例。

上述 MCP 示例等价的 `config.json` 结构（`connector_id` 引用 `connectors.instances` 下的键）：

```json
{
  "connectors": {
    "instances": {
      "team-events": {
        "enabled": true,
        "transport": "streamable_http",
        "url": "https://mcp.example.com/mcp",
        "credential_profile": "team-events",
        "min_poll_interval_ms": 2000
      }
    },
    "bindings": [
      {
        "agent_id": "main",
        "connector_id": "team-events",
        "events": [
          {
            "event_name": "example.events",
            "allowed_arguments": {
              "repo": "example/project"
            }
          }
        ],
        "tools": ["lookup_item"]
      }
    ]
  }
}
```

如需为 `credential_profile` 存储单个 bearer token，可运行：

```bash
holon config credentials set --kind bearer_token --stdin team-events
```

更复杂的凭据 profile（用户名/密码、自定义请求头以及 OAuth 刷新状态）由宿主管理，并在 token 刷新时原子持久化回 `$HOLON_HOME/credentials.json`。

可用的工具（以及 MCP 服务器的事件名称与投递模式）均由各连接器的服务器或 schema 声明；Holon 不捆绑连接器插件。

## ACP 托管代理设置

使用 `acp` 执行驱动的 Agent 会在外部托管进程（如 `agy acp`；内置 profile 包括 `antigravity`、`dsh`、`codex` 与 `claude-code`，默认 `antigravity`）中运行模型轮次。在 Holon home 下的 `config.json` 中，默认行为配置在 `runtime.acp`，按 profile 的覆盖项配置在 `runtime.acp.profiles.<name>`。旧的顶层 `acp` 会触发警告，继续被忽略，不会自动迁移。

例如 `holon agent create helper --driver acp --harness-profile dsh`。调用 `InvokeAgent` 时，设置 `target.kind` 为 `new_subagent`，`target.execution_driver` 为 `{"kind":"acp","harness_profile":"codex"}`。请先自行安装并认证所选程序，可通过 `runtime.acp.profiles.<name>.program` 指定可信绝对路径。

| Profile | 默认命令 | 认证 | 访问要求 |
|---|---|---|---|
| `dsh` | `dsh --profile acp` | DSH 提供方配置或 `DEEPSEEK_API_KEY` | 可写工作区 |
| `codex` | `codex-acp` | Codex 登录、`CODEX_API_KEY` 或 `OPENAI_API_KEY` | 必须确认 `workspace-write` 或 `read-only` 模式 |
| `claude-code` | `claude-agent-acp` | Claude Code 登录、`ANTHROPIC_API_KEY` 或 `CLAUDE_CODE_OAUTH_TOKEN` | 可写工作区，必须确认 `default` 模式 |

这三项只支持单一可信执行根，不提供操作系统隔离，拒绝全权限、附加目录和绕过审批。下表中的 `_meta`、模式、日志和绕过权限开关仅适用于 Antigravity；其他程序请使用实际公布的模型和思考等级。协商失败时请核对版本、登录状态和可选项。若提示执行结果不确定，原会话将被隔离且不会自动重发，请检查工作区后再决定是否重试。

| 配置键 | 类型 | 默认值 | 说明 |
| --- | --- | --- | --- |
| `runtime.acp.default_harness_profile` | string | 未设置（`antigravity`） | 当 ACP 驱动的 Agent 未指定 profile 时使用的默认配置 |
| `runtime.acp.interaction_timeout_ms` | positive_integer | `120000` | `interactive` 模式下等待操作者权限或表单回复的最长时间（毫秒），超时后自动拒绝；不允许设为 `0` |
| `runtime.acp.idle_retirement_ms` | positive_integer | `60000` | 常驻 ACP 托管进程空闲回收超时时间（毫秒，允许范围 `1`–`86400000`，最高 24 小时）；`0` 及超上限值会被拒绝 |
| `runtime.acp.profiles.<name>.program` | string | profile 默认值（`antigravity` 为 `agy`） | 托管进程的可执行文件名或绝对路径 |
| `runtime.acp.profiles.<name>.args` | string_list | `[]` | 放在 profile 默认参数之前的额外命令行参数 |
| `runtime.acp.profiles.<name>.sandbox` | string | `antigravity` 默认 `"full_access"` | 沙箱模式覆盖项：`read_only`、`workspace_write` 或 `full_access`。`antigravity` 默认不传 `--sandbox`；显式开启 `--sandbox` 仅提供终端沙箱，会阻断 `holon.sock`、本机 loopback 回调与外部网络 |
| `runtime.acp.profiles.<name>.env` | object | `{}` | 与宿主白名单环境变量一同注入托管进程的额外环境变量 |
| `runtime.acp.profiles.<name>.role` | string | 未设置 | 通过托管进程 persona 通道下发的角色文本 |
| `runtime.acp.profiles.<name>.model` | string | 未设置（由 Harness 选择） | 新建、加载或恢复 ACP 会话时使用的 Harness 模型 ID |
| `runtime.acp.profiles.<name>.thinking_level` | string | 未设置（由 Harness 选择） | 思考强度覆盖项（`low`、`medium`、`high`、`extra` 或 `max`）。在通告思考级别可选值的 Harness 上原地应用；否则通过 ACP 会话 `_meta` 下发，变更会重建常驻进程 |
| `runtime.acp.profiles.<name>.mode` | string | 未设置（由 Harness 选择） | 非空的 Harness 执行模式标识，仅通过 ACP 会话 `_meta` 下发；变更会重建常驻进程 |
| `runtime.acp.profiles.<name>.log_file` | string | 未设置 | 可选的非空诊断日志文件路径，透传给托管进程启动参数；变更会重建常驻进程 |
| `runtime.acp.profiles.<name>.permission_mode` | string | `"unattended"` | `unattended` 直接按静态工作区策略裁决；`interactive` 通过 [HTTP 控制平面](/zh-CN/reference/http-control-plane.md) 处理权限审批与表单输入 |
| `runtime.acp.profiles.<name>.disable_telemetry` | boolean | `true` | 通过传入 profile 声明的遥测开关抑制 Harness 自身的上游遥测；设为 `false` 可恢复上游遥测。未声明该开关的 profile 行为不变 |
| `runtime.acp.profiles.<name>.dangerously_skip_permissions` | boolean | `unattended` 为 `true`，`interactive` 为 `false` | 传入 profile 声明的权限绕过开关（`antigravity` 为 `--dangerously-skip-permissions`）。`interactive` 默认关闭，因为该开关会让 Harness 自动批准所有权限请求、绕过人工审批；显式配置始终优先，设为 `false` 可恢复静态权限门禁。每次放开权限门的 turn 都会记录一条 `acp_permission_gate_disabled` 审计事件 |

模型 ID 与思考级别可选值是否有效由 Harness 决定。设置 `model` 后，Holon 会把它作为会话元数据发送；若 Harness 未确认该模型，Holon 会在发送提示前尝试显式选择。如果 Harness 拒绝或无法启用所请求的模型或思考级别，本轮会失败，错误会包含请求的值和 Harness 的错误提示，不会静默回落。未设置时，Holon 不下发覆盖，由 Harness 自行选择。若已知，`GetAgent` 会在 `agent.agent.acp_current_model` 中返回最近一次建立会话时 Harness 确认的模型，与 Holon 自身的 provider 路由无关。

操作者还可以在 Web GUI 输入栏控件、`holon agent acp-model` CLI 或 `POST /api/control/agents/:id/acp-model` 保存 Agent 级 ACP 模型和/或思考级别请求。Agent 级请求会在后续轮次中优先于 profile 的 `model` 或 `thinking_level`；清除后会回退到 profile 配置值或 Harness 默认值。当 Harness 在会话上通告思考级别可选值时，修改思考级别（或清回已知的 Harness 默认值）会直接应用到当前会话，无需重启；否则，修改 profile 的 `thinking_level` 会重建常驻会话。

`holon config schema` 会列出规范键。`holon config get runtime.acp`、`holon config get runtime.acp.profiles.antigravity` 和对具体叶子键的读取都返回**持久化覆盖值**，而不是生效的默认值。未设置的叶子键返回 `null`。只有叶子键可写；`set` 会整体替换 `args` 或 `env` 的 JSON 值，`unset` 会清除覆盖项。例如：

```bash
holon config set runtime.acp.profiles.antigravity.permission_mode interactive
holon config set runtime.acp.profiles.antigravity.args '[]'
holon config unset runtime.acp.profiles.antigravity.args
```

daemon 正在运行时，写入走现有的运行时配置 PATCH 和授权流程。`accepted_reload_scheduled` 表示配置已保存并安排重载，不代表进行中的交互已改变。重载完成后，后续启动的 ACP 托管进程会使用新值。HTTP 响应不返回 ACP 覆盖值。

在 Unix 上，Cargo 依赖已缓存时，运行 `cargo test --locked --offline --test acp_persistent_config` 即可复跑 CI 中的验收。测试使用临时 Holon home、隔离 daemon 与模拟 ACP 进程，只通过本机 socket 通信，不需要真实 provider、密钥或外部网络。

在 `interactive` 模式下，所有权限请求（包括工作区根目录内的操作）都会通过 `GET/POST /api/control/agents/:id/acp-interactions` 等待人工答复，超时自动拒绝。只有 `allow_always` 会在当前 ACP 会话和工作区信任域内保留授权，并在会话轮换时清除；`reject_always` 仅拒绝当前请求。登录、错误码与观测事件详情见 [ACP 托管代理排障](/zh-CN/guides/troubleshooting.md#acp-托管代理agy-acp)。

## 另请参阅

- [CLI 参考](/zh-CN/reference/cli.md)：完整的 CLI 命令参考
- [入门指南](/zh-CN/getting-started/first-agent.md)：分步设置教程
- [Agent 模板](/zh-CN/reference/agent-templates.md)：内置 Agent 角色目录
