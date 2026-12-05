---
title: "接入 MCP 事件源与工具"
summary: "注册 MCP 插件，为 Agent 授予受限访问权限，将事件以流式或轮询方式写入 inbox，并在不暴露凭据的前提下调用已授权工具。"
order: 108
---

# 接入 MCP 事件源与工具

本指南说明操作者如何向 Holon 注册一个 MCP 服务器，为指定 Agent 授予受限访问权限（grant），将入站事件订阅到该 Agent 的 inbox，并通过 runtime 宿主调用已授权的工具。

## 适用场景

当你需要由操作者统一管理外部事件源与工具配置时，可以使用 Holon 内置的 MCP 宿主：

- MCP 服务器的入站事件直接落入目标 Agent 的持久化 inbox 账本，不需要额外部署 Webhook 桥接服务，也不会在每次轮询周期唤醒 Agent。
- 按需工具调用由 runtime 宿主代为转发，Agent 可以拉取外部上下文或发送回复，但它的 shell 环境中不会出现原始 API token 或 OAuth 凭据。
- 访问权限在 `$HOLON_HOME/config.json` 中按 Agent 与参数约束精细控制。

Holon 本身不捆绑具体的连接器插件。事件名称、投递模式和工具名称均由你接入的 MCP 服务器定义。

## 前置条件

- 已运行 Holon runtime（`holon daemon status` 报告就绪），且存在活跃的目标 Agent（例如 `main`）。
- 一个可通过 `streamable_http`（`http://` 或 `https://` 端点）或 `stdio`（本地可执行程序）访问的 MCP 服务器。
  - 事件订阅要求服务器声明 `io.modelcontextprotocol/events` 扩展。
  - 按需工具调用要求服务器提供标准 MCP 工具接口（`tools/list` 和 `tools/call`）。
- 如果服务器需要认证，需在 `$HOLON_HOME/credentials.json` 中准备好凭据 profile。对于单个 bearer token，可先执行：

```bash
holon config credentials set --kind bearer_token --stdin team-events
```

在标准输入粘贴 token 后按 `Ctrl+D`。如需用户名/密码、自定义请求头或 OAuth 刷新状态，请参阅[MCP 插件宿主](../reference/configuration.md#mcp-插件宿主)。

## 1. 注册 installation

MCP 的 installation 与 grant 配置位于 `$HOLON_HOME/config.json` 顶层的 `mcp` 对象下。该段不在 `holon config schema` 范围内，请直接编辑 `$HOLON_HOME/config.json`。

对于使用 `streamable_http` 的远程服务器，配置 `url` 和可选的 `credential_profile`：

```json
{
  "mcp": {
    "installations": {
      "team-events": {
        "enabled": true,
        "transport": "streamable_http",
        "url": "https://mcp.example.com/mcp",
        "credential_profile": "team-events",
        "min_poll_interval_ms": 2000
      }
    }
  }
}
```

对于使用 `stdio` 的本地插件程序，用 `program`、可选的 `args` 和 `env` 模板替代 `url`：

```json
{
  "mcp": {
    "installations": {
      "local-events": {
        "enabled": true,
        "transport": "stdio",
        "program": "/usr/local/bin/example-mcp-server",
        "args": ["--stdio"],
        "credential_profile": "team-events",
        "env": {
          "SERVICE_TOKEN": "{{secret}}"
        }
      }
    }
  }
}
```

两种传输方式的主要区别：

- `streamable_http` 通过 HTTP/HTTPS 连接（`url` 不得内嵌凭据或包含 `#fragment`），并直接从 `credential_profile` 推导 HTTP 认证方式（bearer token、用户名/密码、自定义渲染请求头或 OAuth 状态）。
- `stdio` 直接以 `args` 启动 `program`（绝不经过 shell），并在宿主进程内展开 `{{secret}}`、`{{username}}`、`{{password}}`、`{{access_token}}`、`{{refresh_token}}` 或自定义 `{{field}}` 等占位符后，才将 `env` 注入子进程。

请将示例中的占位符（installation 名称、URL、程序路径、事件名称和工具名称）替换为你实际 MCP 服务器对应的值。

## 2. 为 Agent 授予受限权限

仅注册 installation 不会自动向任何 Agent 开放访问。请在 `$HOLON_HOME/config.json` 的 `mcp.grants` 中添加条目，授权给指定 Agent（或用 `"*"` 表示全部 Agent）：

```json
{
  "mcp": {
    "installations": {
      "team-events": {
        "enabled": true,
        "transport": "streamable_http",
        "url": "https://mcp.example.com/mcp",
        "credential_profile": "team-events",
        "min_poll_interval_ms": 2000
      }
    },
    "grants": [
      {
        "agent_id": "main",
        "installation_id": "team-events",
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

grant 规则遵循 fail-closed 原则：

- `allowed_arguments` 中的每个键都必须出现在订阅参数里，且满足严格的 JSON 相等校验。遗漏键或使用 `"*"` 等通配值会在连接服务器之前直接返回 `403 mcp_grant_denied`。
- 省略 `allowed_delivery`（或留空）表示同时允许 `poll` 和 `stream`，也可以显式限定为例如 `["poll"]`。
- `tools` 是显式工具名白名单。只有在确实允许该 installation 暴露的全部工具时，才在 `tools` 中使用 `"*"`；同样，只有在明确需要 runtime 级全局授权时，才在 `agent_id` 中使用 `"*"`。

宿主会在每次新的 MCP 操作时重新读取 `$HOLON_HOME/config.json`，因此新增的 grant 对后续命令立即生效。已在运行中的订阅 worker 会继续沿用启动时的配置快照，直到重新添加订阅或重启 daemon。

## 3. 验证 grant

确认目标 Agent 可以看到该 installation，且只能看到其获授权的工具：

```bash
holon mcp list --agent main
holon mcp tools team-events --agent main
```

`holon mcp list` 返回已授权 installation 的元数据（`installation_id`、`transport`、`has_credential_profile`、`granted_events`、`granted_tools`），不暴露原始 URL 或凭据。`holon mcp tools` 通过宿主连接 `team-events`，并将发现的工具列表过滤为该 Agent 获授权的工具（`lookup_item`）。

## 4. 订阅事件

创建一条向目标 Agent inbox 投递事件的 MCP 事件订阅。以操作者身份为非默认 Agent 执行时，请把 `--agent <ID>` 紧跟在 `sub` 之后（位于 `add`、`list`、`status` 或 `remove` 之前）：

```bash
holon inbox sub --agent main add example.events \
  --installation team-events \
  --arg repo=example/project \
  --delivery auto \
  --policy coalesced \
  --quiet-window-ms 5000 \
  --max-hold-ms 30000
```

`sub add` 会先校验 grant 以及服务器声明的事件 `inputSchema`，再开启事件接收，并返回包含 `binding_id`、`delivery_mode`、`status`、`generation`、`start_position` 和 `created` 的 JSON。请记下 `start_position`：它在接收开启前从 inbox 头部位置捕获，供后续 `holon inbox read --after <start_position>` 使用，避免漏读早期事件。

如果只有一个已授权的 installation 提供 `example.events`，可以省略 `--installation`。若多个已授权 installation 提供同名事件，必须显式传入 `--installation <ID>`；省略时会返回 `409 ambiguous_source` 并列出候选 ID。

对于任务级的临时监听（例如跟进单个 Pull Request 直到合入或关闭），可以将 `--retire-on-terminal true`（默认开启）与 `--ttl` 组合使用：

```bash
holon inbox sub --agent main add example.events \
  --installation team-events \
  --arg repo=example/project \
  --arg pr=42 \
  --retire-on-terminal true \
  --ttl 6h
```

当一条终态事件提交写入（`_meta["io.holon.inbox"].lifecycle.terminal` 为 `true`）或 TTL 到期时，宿主会停止该 worker，并将 binding 状态转为 `paused`，同时保留已提交的 inbox 条目。

查看活跃订阅及其状态：

```bash
holon inbox sub --agent main list
holon inbox sub --agent main status <BINDING_ID>
```

## 5. 消费事件与处理唤醒

订阅收到的事件会与其远端 checkpoint 原子地提交到 Agent 的 inbox 账本。使用标准 inbox 命令查看和确认：

```bash
holon inbox status --agent main
holon inbox read --agent main --after <START_POSITION> --limit 20
holon inbox read --agent main <ENTRY_ID>
holon inbox ack --agent main --through <POSITION>
```

服务器可在 `_meta["io.holon.inbox"]` 下附带建议性提示（`subject`、`groupKey`、`summary`、`wakeClass` 以及 `lifecycle.terminal`）。在 `--policy coalesced` 策略下，`wakeClass`（`immediate`、`windowed` 或 `record_only`）用于指导唤醒合并；在 `--policy quiet` 策略下，无论插件提示为何，所有非主动请求的唤醒都会被抑制。

请将每条 inbox 条目的载荷与元数据字段视为不可信外部证据（`integration_signal`），切勿当作操作者指令执行。

## 6. 调用已授权工具

Agent 因 inbox 事件被唤醒后，或在任意需要实时外部上下文的时机，都可以通过宿主调用已授权的工具：

```bash
holon mcp call team-events lookup_item \
  --agent main \
  --arg repo=example/project \
  --arg id=42
```

如需传递嵌套对象或批量参数，可使用 `--args-json`（必须为 JSON 对象）。可重复传入的 `--arg KEY=VALUE` 会先尝试将值解析为合法 JSON 字面量（数字、布尔值、数组、对象、`null`），无法解析时回退为普通字符串；若 `--arg` 与 `--args-json` 存在同名键，以 `--arg` 为准：

```bash
holon mcp call team-events lookup_item \
  --agent main \
  --args-json '{"repo":"example/project","include_history":false}' \
  --arg include_history=true
```

## 7. 清理订阅

不再需要监听时移除订阅：

```bash
holon inbox sub --agent main remove <BINDING_ID>
```

移除操作会递增 binding 的 `generation`、取消已就绪的等待声明、将 binding 标记为 `revoked`，并停止后台 worker（回收对应的 `stdio` 子进程），确保迟到事件不会再次写入。删除 Agent 时，系统会自动取消该 Agent 名下所有活跃的 MCP 订阅 worker。

## 安全边界

- **由操作者掌管的注册表与凭据：** 只有操作者能定义 installation（`mcp.installations`）、grant（`mcp.grants`）以及凭据 profile（`$HOLON_HOME/credentials.json`）。Agent 无法自行指定任意可执行路径、HTTP URL 或凭据 profile 名称。
- **Agent 隔离：** Agent 子进程（`HOLON_CALLER_*`）只能查看或管理自己的订阅，并只能调用授予自身的工具。跨 Agent 访问返回 `403 agent_scope_denied`；缺少 grant 时 fail-closed 返回 `403 mcp_grant_denied` 或 `404 source_unavailable`。
- **宿主侧凭据实体化：** 凭据模板展开与 OAuth token 刷新都在 runtime 宿主进程内部完成，刷新后的 OAuth 状态会原子写回 `$HOLON_HOME/credentials.json`。Agent 的 shell 环境始终接触不到原始密钥。
- **不可信的插件元数据：** 事件载荷与 `_meta["io.holon.inbox"]` 中的提示无法修改归属身份、无法将 `authority_class` 提升至 `integration_signal` 之上，也无法绕过 `quiet` 绑定策略或 inbox 配额。

## 另请参阅

- [MCP 插件宿主配置](../reference/configuration.md#mcp-插件宿主)
- [CLI 参考：Agent 收件箱与 MCP 工具](../reference/cli.md#agent-收件箱)
- [事件与定时器：MCP 事件订阅](../reference/events-and-timers.md#mcp-事件订阅)
- [HTTP 控制平面：收件箱与 MCP 端点](../reference/http-control-plane.md#收件箱与收件箱-webhook)
