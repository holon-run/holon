---
title: "将 HTTP API 接入为 Agent 工具"
summary: "将 OpenAPI、GraphQL 或 JSON-RPC 服务注册为连接器，将其操作绑定到 Agent，并在不暴露凭据的前提下调用。"
order: 109
---

# 将 HTTP API 接入为 Agent 工具

本指南说明操作者如何在 Holon 中注册 OpenAPI、GraphQL 或 JSON-RPC 服务，同步其 schema，将操作绑定到 Agent，并通过 runtime 宿主调用这些操作。

也可在 Web GUI 的**设置 → 模型与能力 → 连接器**中创建 OpenAPI、GraphQL 与 JSON-RPC 连接器并管理其绑定（见 [Web GUI 设置](use-web-gui.md#设置)）。下文的 CLI 步骤仍适用于无头或脚本化环境。

## 适用场景

当外部 API 已提供 OpenAPI 规范、支持 introspection 的 GraphQL 端点或 OpenRPC 文档时，可以使用基于 schema 的 HTTP 连接器：

- Holon 直接在 runtime 宿主上将 schema 操作转换为可调用工具，无需单独封装 MCP 服务器。
- 凭据保存在宿主上的 `$HOLON_HOME/credentials.json` 中，而不会出现在 Agent 的 shell 环境中。
- `$HOLON_HOME/config.json` 中按 Agent 划分的绑定控制每个 Agent 可调用哪些操作。

HTTP 连接器仅提供按需工具。如需向 Agent inbox 接入入站事件订阅，请使用 MCP 连接器（[接入 MCP 事件源与工具](/zh-CN/guides/connect-mcp-event-sources.md)）。

## 官方连接器目录

对于受支持的服务，可以安装声明式连接器包，而不必手动填写 `--openapi` URL。官方目录发布在 `https://holon.run/connectors/`，包含可搜索的目录页、每个服务的详情页，以及位于 `/connectors/index.json` 的版本化索引（记录每个文件的大小与 SHA-256 摘要）。

每个 HTTP 连接器包只包含不可变的声明式数据（`connector.yaml`、`README.md`、可选图标，以及 OpenAPI 3 或 JSON-RPC 对应的单份自包含 `openapi.yaml` / `openrpc.json` 文档），不含可执行代码或凭据。单一 `schema: 1` 目录同时支持 OpenAPI 3、GraphQL、JSON-RPC、MCP stdio 与远程 MCP（`streamable_http`）包（见[官方 MCP 连接器包](/zh-CN/guides/connect-mcp-event-sources.md#官方-mcp-连接器包)）。已发布版本不会被覆盖，修复会以新版本发布。manifest 格式与校验规则见仓库中的 `connectors/README.md`。

- **GraphQL 包**（`protocol: graphql`，能力 `http`、`graphql`）通过锁定 `baseUrl` 的运行时 introspection 发现 `query/<field>` 与 `mutation/<field>` 工具（复用结构化变量限制），支持 `none` 或 `bearer` 认证。配置 `bearer` 认证时，运行时 introspection 可能会向锁定端点发送绑定的 bearer 凭据（CLI 与 Web GUI 会明确提示）。
- **JSON-RPC 包**（`protocol: jsonrpc`，能力 `http`、`jsonrpc`）在版本目录内打包自包含的 `openrpc.json` 文档并纳入 `package-lock.json` 的 SHA-256 摘要锁定，支持 `none` 或 `bearer` 认证。工具发现与调用仅使用已校验的本地文件，不在线抓取或回退。
- **静态与动态切版确认：** OpenAPI 3 与 JSON-RPC 切版会静态比对操作/方法差异，并对现有绑定新覆盖的项逐一要求 `--allow-operation` 确认；GraphQL 与远程 MCP 切版会标明 `tools_unknown: true`（绝不把未知动态工具集当作无变化），且在存在活跃绑定时要求通过 `--confirm-binding <AGENT_ID>` 显式确认每个受影响的绑定。切版或凭据变化会驱逐旧会话与本地发现缓存。

安装包、基于包注册实例并绑定操作：

```bash
holon config connector catalog
holon config connector install billing --version 1.0.0
holon config connector add billing-api --package billing@1.0.0 --credential billing-prod
holon config connector bind --agent main --connector billing-api --tool listInvoices
```

- 安装包不会授予任何权限：注册实例、配置凭据 profile、绑定 Agent 是三个独立步骤。
- 用 `holon config connector upgrade billing-api --to 2.0.0` 切换版本（先省略 `--confirm` 查看差异与所需确认项），再用 `holon config connector rollback billing-api --to 1.0.0 --confirm` 回退。版本切换预览会比较当前与目标 URL 以及请求头映射。仅目标地址或请求头映射变化不会要求额外确认，也不要求替换实例的凭据 profile（`--confirm-target` 与 `--confirm-auth` 仍可作为可选的断言传入）。现有绑定覆盖范围内的新增操作仍需通过 `--allow-operation` 确认。如果目标版本需要凭据而实例没有兼容的 profile，请在提交时传入 `--credential <PROFILE>`。确认切换到 `none` 版本会清除实例上的凭据引用，但不会删除共享 profile。
- 仅当没有任何连接器实例引用该版本时，`holon config connector uninstall billing --version 1.0.0` 才会成功，且永远不会删除凭据 profile。
- 实例显式引用宿主上的凭据 profile ID，同一个 profile ID 可以跨不同的 HTTP 包目标复用：
  - `bearer` 包需要仅含 token 的 `bearer_token` profile（不得包含用户名/密码、OAuth 凭据、额外字段、自定义请求头或 HTTP 目标绑定）；`none` 包不能引用凭据 profile。
  - 对于 `basic` 或 `headers` 包，通过将所需凭据值以 JSON 管道传入
    `holon config credentials --offline set <PROFILE> --kind api_key --package <ID>@<VERSION> --fields-json-stdin`
    离线创建 `api_key` profile。Holon 会按已安装的包校验这些值，并且只保存值本身，不进行终端确认提示。请求目标与请求头映射由已校验的包声明决定，多个实例可以跨目标引用同一个 profile ID。
  - Holon 会在保存实例或绑定 Agent、提交 `upgrade` 或 `rollback`，以及运行时读取凭据时，按已安装的包校验所引用的 profile，不匹配即拒绝。
- 复用本地包或切换版本前，Holon 会按本地 lock 文件重新校验文件摘要。文件缺失、被修改或存在未声明的额外文件时会立即失败；重新安装该版本即可恢复。

全部包命令与确认参数见 [CLI 参考：连接器包](/zh-CN/reference/cli.md#连接器包)。

## 前置条件

- 已运行的 Holon runtime（`holon daemon status` 报告就绪），以及一个活跃的目标 Agent（例如 `main`）。
- 一个可访问的 OpenAPI、GraphQL 或 JSON-RPC 端点。
- 对于需要认证的 API，先在 `$HOLON_HOME/credentials.json` 中准备凭据 profile（粘贴 token 后按 `Ctrl+D`）：

  ```bash
  holon config credentials set --kind bearer_token --stdin billing-api
  ```

  HTTP 连接器可直接使用 bearer token、basic auth 等标准 profile。手动 OpenAPI 或 JSON-RPC 连接器的凭据 profile 若使用自定义 `headers`，则使用旧版 `http_binding` profile：通过受信任的密码管理器将 JSON 管道传入
  `holon config credentials --offline set <PROFILE> --kind api_key --fields-json-stdin`，
  其中包含 `http_binding.target`（仅供参考的连接器 URL：HTTPS 或回环 HTTP）、`http_binding.auth`（完整的 `headers` 声明）和 `fields`（敏感字段值）。
  请在控制终端确认显示的目标与请求头映射，或在非交互运行时传入 `--confirm-binding`；详见 [CLI 参考：凭据设置](/zh-CN/reference/cli.md#凭据设置)。
  保存的目标不会限制该 profile 跨 HTTP 目标复用，但 `http_binding` profile 仍与模型提供商、OAuth 刷新和 MCP 连接器等非 HTTP 消费方不兼容。未绑定目标的自定义请求头模板 profile 仍会被拒绝。

## 1. 注册连接器

以操作者身份在本地使用 `holon config connector` 管理所有连接器（`holon config mcp` 是其别名）。连接器实例与绑定保存在 `$HOLON_HOME/config.json` 的 `connectors.instances` 和 `connectors.bindings` 下。

### OpenAPI

```bash
holon config connector add billing \
  --openapi https://api.example.com \
  --schema-url https://api.example.com/openapi.json \
  --header X-Api-Version=2026-01 \
  --credential billing-api \
  --description "Billing REST API"
```

`--schema-url` 接受 `http://` 或 `https://` URL、绝对文件路径或 `file://` URL；省略时使用适配器的默认位置。仅对非敏感静态请求头重复使用 `--header KEY=VALUE`。`Authorization`、`Host` 等保留请求头会被拒绝，认证请使用 `--credential`。

### GraphQL

```bash
holon config connector add catalog \
  --graphql https://api.example.com/graphql \
  --credential billing-api
```

Holon 通过 introspection 发现 `query/<field>` 和 `mutation/<field>` 工具。GraphQL 连接器会拒绝 `--schema-url`。

### JSON-RPC

```bash
holon config connector add ledger \
  --jsonrpc https://rpc.example.com/jsonrpc \
  --schema-url /etc/holon/schemas/ledger-openrpc.json \
  --credential billing-api
```

通过 `--schema-url` 传入 OpenRPC 文档，可为 `http://` 或 `https://` URL、绝对文件路径或 `file://` URL。

在 `add` 时传入 `--disabled` 可保存连接器实例而不启用它。HTTP 连接器会拒绝仅适用于 MCP 的选项（`--env`、`--idle-ttl-secs`、`--session-scope` 和 `--exclusive-key`）。

## 2. 同步并检查 schema

对于 HTTP 连接器，`holon config connector add` 只写入配置，不会访问端点。运行 `sync` 以发现操作并构建本地目录：

```bash
holon config connector sync billing
# 或同步所有已启用的实例：
holon config connector sync
```

如果指定连接器实例已停用，`sync <ID>` 会失败；不带 ID 的 `sync` 会跳过已停用的实例。MCP 传输方式会在添加时自动同步。

同步会将物化后的缓存写入 `$HOLON_HOME/connectors/<ID>/`（包含 `manifest.json`、`index.md`、`tools/` 及相关文件）并输出完整的 JSON 结果行。失败目标会返回 `synced: false` 及脱敏的 `error: { code, message }`；只要存在任意失败目标，`holon config connector sync` 就会非零退出，同时保留已保存的配置以及批量同步中已成功的目录（无已启用目标时仍返回 `0`）。

远程 OpenAPI 和 OpenRPC schema 文档必须匿名拉取：即使配置了 `--credential`，Holon 在拉取 schema 时也不会发送凭据。如果 OpenAPI 2.0 或 OpenRPC 文档声明的服务端 origin（协议、主机和端口）与连接器 URL 不一致，Holon 会拒绝该文档；OpenAPI 3 操作始终使用配置的连接器 URL。拉取到的文档会缓存在本地并复用。

## 3. 将操作绑定到 Agent

仅注册连接器不会将其暴露给任何 Agent。使用 `holon config connector bind` 将操作绑定到 Agent：

```bash
holon config connector bind --agent main --connector billing \
  --tool get:/echo \
  --tool post:/items/{item}
```

- 重复使用 `--tool` 可暴露指定操作。传入 `--tool '*'`（在 shell 中加引号）可暴露全部工具；省略 `--tool` 同样会暴露全部工具。
- 重复执行 `bind` 会按 `(agent, connector)` 合并。
- HTTP 连接器没有事件，会拒绝 `--event` 和 `--delivery`（事件订阅仅适用于 MCP 连接器）。

使用 `holon config connector unbind --agent main --connector billing` 移除绑定。传入 `--tool` 可移除指定的工具。如果更宽泛的绑定仍覆盖对应访问权限，`unbind` 会拒绝移除；请先收窄该绑定。

## 4. 调用操作

使用 `holon connector call` 通过 runtime 宿主调用已绑定的操作（`holon mcp` 是 `holon connector` 的别名）：

```bash
holon connector call billing post:/items/{item} \
  --agent main \
  --arg item=42 \
  --arg quantity=3
```

工具名称和参数处理取决于传输方式：

- **OpenAPI：** `<method>:<path>`（例如 `get:/echo` 或 `post:/items/{item}`）。路径、查询和请求体参数按名称合并。不支持声明了文件或二进制输入的操作。
- **GraphQL：** `query/<field>` 或 `mutation/<field>`，接受结构化变量。
- **JSON-RPC：** OpenRPC 方法名。

可通过 `--args-json` 以 JSON 对象传入结构化输入，或通过 `--args-stdin` 从标准输入读取 JSON 对象（`--args-stdin` 与 `--arg`、`--args-json` 互斥）：

```bash
holon connector call catalog query/order \
  --agent main \
  --args-json '{"id":"ord_123","includeLines":true}'

printf '{"account":"acct_9","limit":10}\n' | \
  holon connector call ledger listEntries --agent main --args-stdin
```

**Beta**（自 `v0.66.0-beta.20270101` 起）：`holon connector call` 默认等待连接器的 `request_timeout_ms`，不再因连续 10 秒未收到数据而超时。可传入 `--timeout <DURATION>`（例如 `500ms`、`30s` 或 `2m`）来限制单次调用的客户端等待时间。请求发送前的失败会报告 `control_request_not_sent`。请求发送后若发生客户端超时、EOF 或连接错误，会在断开连接时取消在途请求，命令会报告 `connector_call_result_unknown`；请先核对上游状态再重试。

调用未绑定的连接器或工具会直接返回 `403 mcp_grant_denied`，不会发送上游请求。GraphQL 失败时会返回脱敏后的 `502 mcp_transport_error`，不会暴露上游错误详情。

## 5. 管理与移除

查看已配置的连接器实例与绑定：

```bash
holon config connector list
holon config connector show billing
```

`list` 返回 `{instances: [...]}`。`show <ID>` 返回 `{instance, bindings}`，其中每条绑定包含 `agent_id`、`tools` 和 `events`。

启停或删除连接器：

```bash
holon config connector disable billing
holon config connector enable billing
holon config connector remove billing
```

`remove` 会删除连接器实例、其绑定以及 `$HOLON_HOME/connectors/<ID>/` 下的缓存（并清理任何旧版 `$HOLON_HOME/mcp/<ID>/` 目录）。

## 安全边界

- **daemon 控制面：** `holon config connector` 将请求转发给运行中的 daemon。修改共享定义须走受信管理入口；Agent 绑定使用通用控制平面准入。
- **fail-closed 绑定：** 未绑定的调用在发送任何上游 HTTP 请求之前即失败并返回 `403 mcp_grant_denied`。
- **宿主侧凭据：** 来自 `$HOLON_HOME/credentials.json` 的凭据 profile 在宿主侧生效，不会向 Agent 的 shell 暴露密钥。对于 HTTP 包实例，请求目标与请求头映射由已校验的包声明决定，兼容的 profile ID 可以跨目标复用。对于手动 HTTP 连接器，未绑定目标的自定义请求头模板 profile 会被拒绝；旧版 `http_binding` profile 在创建时需要确认，不限制跨 HTTP 目标复用，且仍与 MCP 连接器、模型提供商、OAuth 刷新和 web 提供商等非 HTTP 消费方不兼容。GraphQL 连接器不支持自定义请求头凭据组。
- **匿名、同源 schema 拉取：** 远程 OpenAPI 和 OpenRPC schema 在不带凭据的情况下拉取，且必须与连接器 URL 的协议、主机和端口匹配；此后 Holon 使用校验通过的本地快照。
- **脱敏的 GraphQL 错误：** 上游 GraphQL 错误以 `502 mcp_transport_error` 返回，不泄露上游详情。

## 另请参阅

- [接入 MCP 事件源与工具](/zh-CN/guides/connect-mcp-event-sources.md)
- [配置参考：连接器](/zh-CN/reference/configuration.md#connectors)
- [CLI 参考：连接器工具](/zh-CN/reference/cli.md#connector-tools)
