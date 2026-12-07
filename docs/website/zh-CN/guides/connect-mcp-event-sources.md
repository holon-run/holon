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
- 如果服务器需要认证，先在 `$HOLON_HOME/credentials.json` 中创建凭据 profile：
  - **Bearer token（最简单）：** 从标准输入读取 token，按 `Ctrl+D` 结束：

    ```bash
    holon config credentials set --kind bearer_token --stdin team-events
    ```

  - **导入 GitHub CLI token：** 如果 `gh` 已针对目标主机完成认证，可以把它的 token 显式导入为 bearer token（GitHub Enterprise 需传 `--hostname`）：

    ```bash
    holon config credentials import github-mcp --from gh
    ```

  - **远程 MCP OAuth（桌面回环）：** Holon 会从 `--endpoint` 发现 OAuth protected-resource 与授权服务器元数据，并在服务器支持时动态注册客户端。默认的 `authorization_code` 流程会在 `127.0.0.1` 上打开临时回环监听、打印授权 URL 并尝试打开浏览器（传 `--redirect-uri` 则改为手动粘贴回调 URL；也可以使用 `--flow device_code` 或 `--flow client_credentials`；已有客户端注册时传 `--client-id` 和 `--client-secret-stdin`）：

    ```bash
    holon config credentials oauth login team-events \
      --endpoint https://mcp.example.com/mcp
    ```

  - **远程 MCP OAuth（无头 PKCE）：** 先启动一次性登录会话（15 分钟后过期），在浏览器中打开打印出的 `authorization_url`，再用 `oauth complete` 完成（省略 `--authorization-response` 时从标准输入读取；优先使用完整回调 URL 而不是裸 code，这样 `state` 与 issuer 校验仍会执行）：

    ```bash
    holon config credentials oauth start team-events \
      --endpoint https://mcp.example.com/mcp \
      --redirect-uri https://app.example.com/oauth/callback

    holon config credentials oauth complete team-events \
      --session-id <SESSION_ID> \
      --authorization-response '<CALLBACK_URL>'
    ```

  - **管理 OAuth 凭据：** 存有 refresh token 时，可以用 `holon config credentials oauth refresh <PROFILE>` 强制刷新；用 `holon config credentials oauth logout <PROFILE>` 删除本地 profile 与待完成的登录会话（不会在提供方撤销授权）。

用户名/密码、自定义请求头或其他凭据类型见 [MCP 插件宿主](../reference/configuration.md#mcp-插件宿主)。

## 1. 注册 installation

以操作者身份在本地使用 `holon config mcp` 注册 MCP installation（所有 `config mcp` 子命令都会拒绝在 Agent CLI 上下文中运行）。`--http` 与 `--stdio` 只能二选一。

远程服务器使用 `streamable_http`：

```bash
holon config mcp add team-events \
  --http https://mcp.example.com/mcp \
  --description "团队 issue 与事件源" \
  --credential team-events \
  --min-poll-interval-ms 2000
```

本地插件程序使用 `stdio`（`--arg` 与 `--env` 仅适用于 `--stdio`）：

```bash
holon config mcp add local-events \
  --stdio /usr/local/bin/example-mcp-server \
  --arg --stdio \
  --description "本地事件插件" \
  --credential team-events \
  --env 'SERVICE_TOKEN={{secret}}'
```

对已存在的 installation ID 重新执行 `holon config mcp add` 会替换存储的定义（transport、参数、环境模板、凭据绑定、描述和超时），但保留当前的 `enabled` 状态与既有 grant。仍需使用的可选参数要重新指定。

查看已注册的 installation：

```bash
holon config mcp list
holon config mcp show team-events
```

`holon config mcp list` 输出 `installation_id`、`enabled`、`description`、`transport`、`credential_profile`、`env_keys` 和各项超时，不会输出凭据内容、参数或环境变量值。`holon config mcp show` 输出 installation 及其已配置的 grant。

两种传输方式的主要区别：

- `streamable_http` 通过 HTTP/HTTPS 连接（`url` 不得内嵌凭据或包含 `#fragment`），并直接从 `credential_profile` 推导 HTTP 认证方式（bearer token、用户名/密码、自定义渲染请求头或 OAuth 状态）。
- `stdio` 直接以 `args` 启动 `program`（绝不经过 shell），并在宿主进程内展开 `{{secret}}`、`{{username}}`、`{{password}}`、`{{access_token}}`、`{{refresh_token}}` 或自定义 `{{field}}` 等占位符后，才将 `env` 注入子进程。

如果希望工具调用复用池化会话，而不是每次连接-调用-关闭，请直接编辑 `$HOLON_HOME/config.json` 中的 `idle_ttl_secs`、`session_scope` 和 `exclusive_keys`（`config mcp add` 不暴露这三个字段）：

```json
{
  "connectors": {
    "instances": {
      "team-events": {
        "enabled": true,
        "transport": "streamable_http",
        "url": "https://mcp.example.com/mcp",
        "credential_profile": "team-events",
        "min_poll_interval_ms": 2000,
        "idle_ttl_secs": 300,
        "session_scope": "per_agent",
        "exclusive_keys": ["workspace:team-events"]
      }
    }
  }
}
```

- `idle_ttl_secs` 默认为 `0`（每次调用临时连接）。设为正数后，工具调用会走池化的 MCP 会话，并在最后一次使用后继续保持该秒数。
- `session_scope` 为 `per_agent`（默认）或 `shared`。
- `exclusive_keys` 是可选的冲突键列表；如果另一个池化会话持有重叠的键，会先被驱逐，再建立连接。

请把示例中的 installation 名称、URL、程序路径、事件名称和工具名称替换成实际 MCP 服务器的值。

### Schema 物化

`holon config mcp add` 在事务性保存配置后会尝试执行一次 schema sync。之后可以随时用 `config mcp sync` 刷新缓存：

```bash
holon config mcp sync team-events
# 或同步所有已启用的 installation：
holon config mcp sync
```

- `config mcp sync` 直接连接（不经过 runtime 会话池），把公开工具 schema 以及服务器声明该能力时的事件 schema 物化到 `$HOLON_HOME/mcp/<installation-id>/` 下（`manifest.json`、`index.md`、`tools/` 和 `events/`）。
- `manifest.json` 用 `events_state` 记录 `complete` 或 `not_enumerated`。
- 不带 ID 的 `sync` 会刷新所有已启用的 installation；指定已停用的 installation 会返回错误。
- `add` 或 `sync` 过程中同步失败只会打印警告（`sync` 会报告 `synced: false`），不会回滚配置写入，也不会让命令失败。
- 至少有一个已启用 grant 且可用 `ExecCommand` 的 Agent 会收到按授权范围裁剪的提示词目录，而不是把 MCP schema 加入模型工具列表。可见工具不超过 10 个时直接内联；更多时折叠为索引引用（仅当通配工具 grant 也覆盖所有已物化事件时才指向全局 `index.md`，否则写入裁剪后的 `$AGENT_HOME/.holon/mcp/<installation-id>/index.md`，其中的链接指向全局 JSON 文件）。事件未枚举时，只列出已授权的名称并附带 `holon config mcp sync` 提示，而不是编造 schema 路径。

## 2. 为 Agent 授予受限权限

仅注册 installation 不会自动向任何 Agent 开放访问。使用 `holon config connector bind` 授权给指定 Agent（或用 `'*'` 表示全部 Agent），用 `--tool` 指定暴露的工具、用 `--event` 绑定事件；两者均不传时会暴露全部工具：

```bash
holon config connector bind --agent main --connector team-events \
  --tool lookup_item \
  --event example.events \
  --allow-arg repo=example/project
```

如需限制事件的投递模式，在 `--event` 之后加 `--delivery poll` 或 `--delivery stream`：

```bash
holon config connector bind --agent main --connector team-events \
  --event example.events \
  --allow-arg repo=example/project \
  --delivery poll
```

grant 规则遵循 fail-closed 原则：

- **工具合并：** 重复执行 `grant` 会把 `--tool` 名称合并到精确的 `(agent, installation)` grant 中。传 `--tool '*'` 会把工具列表折叠为通配符，允许该 installation 暴露的全部工具。
- **事件约束替换：** 指定某个 `--event` 会替换该事件的完整约束（允许的参数与投递模式）。`--allow-arg` 和 `--delivery` 必须与 `--event` 一起使用。
- **精确参数匹配：** 每个 `--allow-arg KEY=VALUE` 会先尝试按 JSON 解析，失败则按普通字符串处理。每个受约束的键都必须出现在订阅参数中并满足严格 JSON 相等；遗漏键或 `"*"` 之类的通配值会在连接服务器之前返回 `403 mcp_grant_denied`。
- **投递模式：** 省略 `--delivery` 表示同时允许 `poll` 和 `stream`，也可以只传 `--delivery poll` 和/或 `--delivery stream`。
- **通配符引用：** 在 shell 中给 `'*'` 加引号，避免被展开成本地文件名。只有确实想放开该 installation 的全部工具时才用 `--tool '*'`；只有明确需要 runtime 级全局授权时才把 `'*'` 作为 `<AGENT_ID>`。精确的 Agent grant 不会收窄通配 grant。

宿主会在每次新的 MCP 操作时重新读取 `$HOLON_HOME/config.json`，因此新增的 grant 对后续命令立即生效。已在运行中的订阅 worker 会继续沿用启动时的配置快照，直到重新添加订阅或重启 daemon。

## 3. 验证 grant

先从操作者侧查看 installation 与 grant，再确认运行中的 runtime 向 Agent 暴露了什么：

```bash
holon config mcp show team-events
holon mcp list --agent main
holon mcp tools team-events --agent main
```

`holon config mcp show` 输出 installation 定义及其 grant（`agent_id`、`tools`、事件名称、允许的参数键与投递模式）。`holon mcp list` 返回已授权 installation 的元数据（`installation_id`、`transport`、`has_credential_profile`、`granted_events`、`granted_tools`），不暴露原始 URL 或凭据。`holon mcp tools` 通过宿主连接 `team-events`，并将发现的工具列表过滤为该 Agent 获授权的工具（`lookup_item`）。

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

如需通过标准输入传递 JSON 对象而不是放在命令行上，可使用 `--args-stdin`。它从标准输入读取一个 JSON 对象，且与 `--arg`、`--args-json` 互斥：

```bash
printf '{"repo":"example/project","include_history":true}\n' | \
  holon mcp call team-events lookup_item --agent main --args-stdin
```

当工具返回 MCP `image` 内容块时，Holon 会把每张图片解码写入 `$AGENT_HOME/tmp/mcp-<uuid>.<ext>`（`png`、`jpg`、`webp` 或 `gif`，其他 MIME 类型回退为 `.bin`），并在输出中用 `{ "type": "image", "mime_type": "...", "byte_len": ..., "saved_path": "..." }` 替换该内容块。文本块保持不变。

## 7. 清理

按照要移除的访问范围选择清理命令：

- **停止单个订阅（`inbox sub remove`）：** 移除活跃的 inbox binding，不改动 grant 或 installation：

  ```bash
  holon inbox sub --agent main remove <BINDING_ID>
  ```

  移除操作会递增 binding 的 `generation`、取消已就绪的等待声明、将 binding 标记为 `revoked`，并停止后台 worker（回收对应的 `stdio` 子进程），确保迟到事件不会再次写入。删除 Agent 时，系统会自动取消该 Agent 名下所有活跃的 MCP 订阅 worker。

- **撤销部分或全部 grant（`config connector unbind`）：** 从精确的 `(agent, installation)` grant 中移除指定工具或事件；不带 `--tool`/`--event` 调用时会删除整个精确 grant：

  ```bash
  # 移除指定工具或事件：
  holon config connector unbind --agent main --connector team-events --tool lookup_item --event example.events
  # 清空所有工具但保留事件：
  holon config connector unbind --agent main --connector team-events --tool '*'
  # 删除整个精确 grant：
  holon config connector unbind --agent main --connector team-events
  ```

  如果另一个 grant 仍覆盖你正在撤销的权限（例如通配 grant），`unbind` 会失败且不写入；请先清空或收窄更宽的 grant。受影响的订阅会停止，恢复访问后需要重新添加。

- **停用 installation（`config mcp disable`）：** 阻止所有订阅与工具调用，同时保留定义和 grant，之后可以重新启用（`holon config mcp enable` 会先校验定义）：

  ```bash
  holon config mcp disable team-events
  ```

- **移除 installation（`config mcp remove`）：** 删除 installation、它的全部 grant（会报告 `removed_grants`）以及 `$HOLON_HOME/mcp/<installation-id>/` 下已物化的 schema 缓存：

  ```bash
  holon config mcp remove team-events
  ```

## 安全边界

- **由操作者掌管的注册表与凭据：** 只有操作者能定义 installation（`connectors.instances`）、grant（`connectors.bindings`）以及凭据 profile（`$HOLON_HOME/credentials.json`）。Agent 无法自行指定任意可执行路径、HTTP URL 或凭据 profile 名称。
- **Agent 隔离：** Agent 子进程（`HOLON_CALLER_*`）只能查看或管理自己的订阅，并只能调用授予自身的工具。跨 Agent 访问返回 `403 agent_scope_denied`；缺少 grant 时 fail-closed 返回 `403 mcp_grant_denied` 或 `404 source_unavailable`。
- **宿主侧凭据实体化：** 凭据模板展开与 OAuth token 刷新都在 runtime 宿主进程内部完成，刷新后的 OAuth 状态会原子写回 `$HOLON_HOME/credentials.json`。Agent 的 shell 环境始终接触不到原始密钥。
- **按 grant 裁剪的提示词目录与 schema 缓存：** 注入 Agent 提示词的 MCP 目录会按该 Agent 已启用的 grant 裁剪；`$HOLON_HOME/mcp/<installation-id>/` 下的物化文件只包含公开的工具与事件 schema，不会包含凭据或密钥。
- **不可信的插件元数据：** 事件载荷与 `_meta["io.holon.inbox"]` 中的提示无法修改归属身份、无法将 `authority_class` 提升至 `integration_signal` 之上，也无法绕过 `quiet` 绑定策略或 inbox 配额。

## 另请参阅

- [MCP 插件宿主配置](../reference/configuration.md#mcp-插件宿主)
- [CLI 参考：Agent 收件箱与 MCP 工具](../reference/cli.md#agent-收件箱)
- [事件与定时器：MCP 事件订阅](../reference/events-and-timers.md#mcp-事件订阅)
- [HTTP 控制平面：收件箱与 MCP 端点](../reference/http-control-plane.md#收件箱与收件箱-webhook)
