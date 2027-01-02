---
title: 配置：连接器
summary: 连接器实例、Agent 访问授权与旧版绑定配置迁移。
order: 15.4
---

# 配置：连接器

本页说明如何定义连接器实例、控制各 Agent 的访问权限，以及迁移旧版绑定规则。

返回[配置参考](./configuration.md)。

## 连接器

连接器实例与各 Agent 的访问授权保存在 `$HOLON_HOME/config.json` 的 `connectors` 下。使用 `holon config connector`（别名 `config mcp`）通过运行中的 daemon 管理；读取时仍兼容既有的 `installations` 和 `grants` 键。会话池字段（`idle_ttl_secs`、`session_scope` 和 `exclusive_keys`）可通过 `add` 的对应参数配置。运行时会在工具操作和订阅投递时重新校验访问权限。MCP 操作流程见[接入 MCP 事件源与工具](/zh-CN/guides/connect-mcp-event-sources.md)。

### `connectors.instances`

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

请替换示例中的连接器 ID、URL 和凭据名称。每条 `bind` 命令都会授予 `main` 访问整个实例的权限。如需限制 `main` 在上游服务中能执行的操作，请单独建一个实例，使用权限更小的凭据。

使用 `holon config mcp`（`holon config connector` 的别名）：

```bash
holon config mcp add team-events \
  --http https://mcp.example.com/mcp \
  --credential team-events \
  --min-poll-interval-ms 2000

holon config connector bind --agent main --connector team-events
```

OpenAPI 连接器：

```bash
holon config connector add billing-api \
  --openapi https://billing.example.com \
  --schema-url https://billing.example.com/openapi.json \
  --header X-Api-Version=2026-01-01 \
  --credential billing-api
holon config connector bind --agent main --connector billing-api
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
    "access": [
      { "agent_id": "main", "connector_id": "team-events" }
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
