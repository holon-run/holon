---
title: "接入 MCP 事件源与工具"
summary: "注册 MCP 连接器，为 Agent 绑定受限访问权限，将事件以流式或轮询方式写入 inbox，并在不暴露凭据的前提下调用已绑定工具。"
order: 108
---

# 接入 MCP 事件源与工具

本指南说明操作者如何将 MCP 服务器注册为 Holon 中的连接器实例，为指定 Agent 绑定受限访问权限，将入站事件订阅到该 Agent 的 inbox，并通过 runtime 宿主调用已绑定的工具。

如果你的服务还没有 MCP 服务器，可以先[开发 AgentInbox 插件](develop-agentinbox-plugin.md)。

也可在 Web GUI 的**设置 → 模型与能力 → 连接器**中从**官方目录**安装官方 MCP 包、创建手动连接器、审批启动、同步目录并管理绑定（见 [Web GUI 设置](use-web-gui.md#设置)）。下文的 CLI 步骤仍适用于无头或脚本化环境，以及 OAuth 凭证配置。

## 适用场景

当你需要由操作者统一管理外部事件源与工具配置时，可以使用 Holon 内置的 MCP 宿主：

- MCP 服务器的入站事件直接落入目标 Agent 的持久化 inbox 账本，不需要额外部署 Webhook 桥接服务，也不会在每次轮询周期唤醒 Agent。
- 按需工具调用由 runtime 宿主代为转发，Agent 可以拉取外部上下文或发送回复，但它的 shell 环境中不会出现原始 API token 或 OAuth 凭据。
- 访问权限采用两层模型：`$HOLON_HOME/config.json` 中的规范配置 `connectors.access` 按 `(agent, connector)` 授予连接器级（connector-wide）访问权限，允许 Agent 使用该连接器实例声明的全部工具与事件；事件订阅（`holon inbox sub`、`holon inbox follow` 与 `holon inbox follow-pr`）则单独管理，决定哪些事件实际投递到 Agent 的 inbox。仅有访问权限**不会**自动开始事件投递。事件 `allowed_arguments` 只是提示性元数据，不参与准入判断。

Holon 不在 runtime 二进制中捆绑连接器插件；官方 MCP stdio 包发布在连接器目录 `https://holon.run/connectors/` 中。事件名称、投递模式和工具名称均由你接入的 MCP 服务器定义。只有 MCP 传输（`stdio` 和 `streamable_http`）支持 inbox 事件订阅；OpenAPI、GraphQL 和 JSON-RPC 连接器仅提供工具，请参阅[将 HTTP API 接入为 Agent 工具](/zh-CN/guides/connect-http-connectors.md)。

## 官方 MCP 连接器包

官方目录 `https://holon.run/connectors/` 发布六个 MCP stdio 包（GitHub、Telegram、Feishu 版本为 `0.3.0`，Email 版本为 `0.2.0`，WeCom 与 Gitea 版本为 `0.1.0`）、托管的远程 MCP 包 `membase-mcp`（版本 `0.1.1`），以及 OpenAPI 包（例如 `billing`）：

- `agentinbox-github-mcp`（GitHub MCP）
- `agentinbox-email-mcp`（Email MCP）
- `agentinbox-telegram-mcp`（Telegram Bot MCP）
- `agentinbox-feishu-mcp`（飞书 / Lark MCP）
- `agentinbox-wecom-mcp`（WeCom 智能机器人 MCP）
- `agentinbox-gitea-mcp`（Gitea MCP）
- `membase-mcp`（**Beta**，自 `v0.66.0-beta.20270101` 起；Membase 托管 MCP，Streamable HTTP + OAuth）

同一目录同时支撑 CLI（`holon config connector catalog`）、Web GUI（**官方目录**）与 HTTP API（`GET /api/control/connector-packages/catalog`）。每个 MCP stdio 包声明字面量 `command` 与 `args`（例如 `npx -y @holon-run/agentinbox-plugin-github@0.3.0`）、映射到子进程 `env` 名称的类型化 `config` 字段、映射到 `env` 名称的 `credentials` 槽位，以及必需的 `permissions`。

安装、注册、审阅、审批启动、同步并绑定一个官方 MCP 包：

```bash
holon config connector catalog
holon config connector install agentinbox-github-mcp --version 0.3.0
holon config credentials set --kind bearer_token --stdin github-token
holon config connector add github \
  --package agentinbox-github-mcp@0.3.0 \
  --credential github-token
holon config connector show github
holon config connector approve-launch github
holon config connector sync github
holon config connector bind --agent main --connector github --tool <TOOL_NAME>
```

- **只安装不启动：** `holon config connector install <id> [--version <ver>]` 校验并把固定版本保存到 `$HOLON_HOME/connector-packages/official/<id>/<version>/`。不会运行任何程序，也不授予任何访问权限。
- **只注册不启动：** `holon config connector add <connector_id> --package <id>@<ver> [--config KEY=VALUE] [--credential <profile>]` 以关闭启动审批的状态（`allow_launch` 初始为 `false`）保存实例，绝不启动命令。`--env` 以及绑定 HTTP 目标的凭据 profile 或 OAuth 凭据 profile 会被拒绝；请使用保存在 Holon 凭据存储中的 profile（例如包只有一个凭据槽位时使用单槽 `bearer_token` profile，多个槽位时使用命名多字段 profile）。对已存在的 MCP 包实例重新执行 `add` 会把启动审批重置为关闭，并驱逐活跃会话与订阅 worker，直到重新审批启动。
- **审阅并审批启动：** `holon config connector show <connector_id>` 打印不含密钥的启动预览：包来源、精确命令、逐项参数、config 与凭据的 env 映射、权限以及本地执行警告。`holon config connector approve-launch <connector_id>` 校验已安装包、命令/参数、必需的带类型配置和兼容的凭据 profile，且不会启动子进程。传入 `--revoke` 可清除审批并驱逐活跃的池化会话与订阅 worker。
- **干净的声明式环境：** MCP stdio 包实例以干净环境启动：仅包含最小平台基础变量（`HOME`、`PATH`、`SHELL`、`TERM`、`USER` 等用于解析命令的变量）、连接器受管临时目录，以及声明的 config 与凭据 env 映射。Holon 绝不读取同名的父 shell 环境变量，因此即使父 shell 设置了同名变量，缺少必需的凭据或配置值也会失败关闭。手动 `stdio` 连接器仍保留继承 shell 环境的行为。
- **升级、回滚与卸载：** `holon config connector upgrade <connector_id> --to <ver>`（或 `--latest`）与 `holon config connector rollback <connector_id> --to <ver>` 会先预览差异（命令/参数、权限、凭据映射与 config）。使用 `--confirm` 以及任何必需的确认参数（`--confirm-command <COMMAND>`、按精确顺序重复的 `--confirm-arg <ARG>`、`--confirm-permission <PERMISSION>`、`--confirm-credentials`、存在绑定时使用的 `--confirm-binding <AGENT_ID>`）加可选 `--config KEY=VALUE` 提交。更改命令、参数、config、凭据映射或 profile、权限的切换会重置启动审批；再次审批启动后才能同步。只要仍有实例引用该版本，`uninstall` 就会被阻止，且永不删除凭据 profile。

- **远程 MCP 包（`transport: streamable_http`）：** 目录契约同时支持远程 MCP 包（`protocol: mcp`、`transport: streamable_http`、`baseUrl`、`auth: none | bearer | oauth`、`permissions: [tools]`，精确能力 `mcp`、`mcp-streamable-http`）。与 MCP stdio 包不同，远程 MCP 包不得声明 `command`、`args`、`config` 或 `credentials` 槽位，绝不启动本地子进程，也不走 `allow_launch` / `approve-launch` 流程。`bearer` 认证绑定仅含 token 的 `bearer_token` profile，并保留 MCP 对绑定 HTTP 目标凭据（`http_binding`）的拒绝。`oauth` 认证绑定由宿主管理的 OAuth 凭据配置（通过 `holon config credentials oauth login|start|complete` 创建），宿主以 `Authorization: Bearer` 发送 access token，并在过期前刷新。首版远程 MCP 包仅声明 `permissions: [tools]`，不包含事件订阅。切换版本时标明 `tools_unknown: true`，存在活跃绑定时要求对每个受影响绑定显式传入 `--confirm-binding <AGENT_ID>`，并驱逐旧会话与发现缓存。

全部包命令与确认参数见 [CLI 参考：连接器包](/zh-CN/reference/cli.md#连接器包)。

## 前置条件

- 已运行 Holon runtime（`holon daemon status` 报告就绪），且存在活跃的目标 Agent（例如 `main`）。
- 一个可通过 `streamable_http`（`http://` 或 `https://` 端点）或 `stdio`（本地可执行程序）访问的 MCP 服务器。
  - 事件订阅要求服务器声明 `io.modelcontextprotocol/events` 扩展。
  - 按需工具调用要求服务器提供标准 MCP 工具接口（`tools/list` 和 `tools/call`）。
- 如果服务器需要认证，请在注册实例前准备好 `$HOLON_HOME/credentials.json` 中的凭据 profile。配置 `oauth` 包时，Web GUI 也能通过 Device Code 或 Authorization Code + PKCE（**Beta**，自 `v0.66.0-beta.20270101` 起）创建 OAuth 凭据配置（见下文在 Web GUI 中使用 Remote MCP OAuth）：
  - **Bearer token（最简单）：** 从标准输入读取 token，按 `Ctrl+D` 结束：

    ```bash
    holon config credentials set --kind bearer_token --stdin team-events
    ```

  - **导入 GitHub CLI token：** 如果 `gh` 已针对目标主机完成认证，可以把它的 token 显式导入为 bearer token（GitHub Enterprise 需传 `--hostname`）：

    ```bash
    holon config credentials import github-mcp --from gh
    ```

  - **远程 MCP OAuth（桌面回环）：** Holon 会从 `--endpoint` 发现 OAuth protected-resource 与授权服务器元数据，并在服务器支持时动态注册客户端。默认的 `authorization_code` 流程会在 `127.0.0.1` 上打开临时回环监听、打印授权 URL 并尝试打开浏览器（传 `--redirect-uri` 则改为手动粘贴回调 URL；也可以使用 `--flow device_code` 或 `--flow client_credentials`；已有客户端注册时传 `--client-id` 和 `--client-secret-stdin`，或在 device-code 动态注册需要仅用于注册的重定向 URI 时传 `--registration-redirect-uri`）：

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

  - **在 Web GUI 中使用 Remote MCP OAuth：** 从 Web GUI 连接器目录添加 `oauth`
    连接器包（包括 Remote MCP 包）时，配置对话框可以通过两种方式创建并选中
    OAuth 凭据配置：
    - **Device Code：** 服务器声明 `device_authorization_endpoint`（或经过核验的
      官方包声明了匹配的 `auth.deviceCode` 回退）时自动使用。
    - **Authorization Code + PKCE（无头回调粘贴流程）**（**Beta**，自 `v0.66.0-beta.20270101` 起）：Device Code 不可用，且
      授权服务器支持 Authorization Code + PKCE（`S256`）与公共动态客户端注册
      （例如 `membase-mcp`）时使用。对于远程 Web GUI 会话，Holon 宿主仅根据
      部署者配置的非 loopback HTTPS `HOLON_CALLBACK_BASE_URL` 加上
      `/oauth/callback` 推导固定回调 URI（浏览器 `Host`/`Origin`、GUI 请求与包
      清单均无法修改它）；如服务商要求，请预注册
      `<HOLON_CALLBACK_BASE_URL>/oauth/callback`。在浏览器中打开授权 URL 并完成
      授权后，将完整的回调 URL（或原始授权码）粘贴到对话框，以完成一次性的
      15 分钟 PKCE 会话。当 `callback_base_url` 仅为 loopback 或不是 HTTPS 时，
      GUI 会说明原因，并引导你配置 HTTPS 的 `HOLON_CALLBACK_BASE_URL`，或在
      Holon 宿主机上直接运行 `holon config credentials oauth login`。
    随时仍可选择已有的宿主 OAuth 凭据配置。

  - **管理 OAuth 凭据：** 存有 refresh token 时，可以用 `holon config credentials oauth refresh <PROFILE>` 强制刷新；用 `holon config credentials oauth logout <PROFILE>` 删除本地 profile 与待完成的登录会话（不会在提供方撤销授权）。

用户名/密码、自定义请求头或其他凭据类型见[连接器配置](/zh-CN/reference/configuration.md#mcp-plugin-host)。

## 1. 注册连接器实例

使用 `holon config connector`（`holon config mcp` 为别名）通过运行中的 daemon 管理连接器。注册共享定义须走受信管理入口。对于手动 MCP 服务器，`--http` 与 `--stdio` 只能二选一（或使用上文所示 `--package` 指向已安装的官方 MCP 包）。

远程服务器使用 `streamable_http`：

```bash
holon config connector add team-events \
  --http https://mcp.example.com/mcp \
  --description "团队 issue 与事件源" \
  --credential team-events \
  --min-poll-interval-ms 2000
```

本地插件程序使用 `stdio`（`--arg` 与 `--env` 仅适用于 `--stdio`）：

```bash
holon config connector add local-events \
  --stdio /usr/local/bin/example-mcp-server \
  --arg --stdio \
  --description "本地事件插件" \
  --credential team-events \
  --env 'SERVICE_TOKEN={{secret}}'
```

对已存在的连接器 ID 重新执行 `holon config connector add` 会替换存储的定义（transport、参数、环境模板、凭据 profile、描述和超时），但保留当前的 `enabled` 状态与既有绑定。仍需使用的可选参数要重新指定。对于 MCP 包实例，重新执行 `add` 还会把启动审批重置为关闭，并驱逐活跃会话与订阅 worker，直到重新审批启动。

查看已注册的连接器实例：

```bash
holon config connector list
holon config connector show team-events
```

`holon config connector list` 返回 `{instances: [...]}`，其中每条实例摘要包含 `connector_id`、`enabled`、`description`、`transport`、`credential_profile`、`env_keys` 和各项超时，不会输出凭据内容、参数或环境变量值。`holon config connector show <ID>` 返回 `{instance, bindings}`，将该实例摘要与其绑定行（`agent_id`、`tools` 以及 `events[{event_name, allowed_argument_keys, allowed_delivery}]`）一并返回。

两种传输方式的主要区别：

- `streamable_http` 通过 HTTP/HTTPS 连接（`url` 不得内嵌凭据或包含 `#fragment`），并直接从 `credential_profile` 推导 HTTP 认证方式（bearer token、用户名/密码、自定义渲染请求头或 OAuth 状态）。
- `stdio` 直接以 `args` 启动 `program`（绝不经过 shell），并在宿主进程内展开 `{{secret}}`、`{{username}}`、`{{password}}`、`{{access_token}}`、`{{refresh_token}}` 或自定义 `{{field}}` 等占位符后，才将 `env` 注入子进程。

编写 `stdio` 连接器时，请使用语言的标准临时目录 API（如 Node.js `os.tmpdir()` 或 Python `tempfile`），不要另定义连接器专用的环境变量。Holon 会在启动连接器前创建 `$HOLON_HOME/tmp/connectors/<connector-id>/`，并设置 `TMPDIR`（Windows 上设置 `TMPDIR`、`TMP` 和 `TEMP`）。`env` 中显式设置的每个变量优先于对应默认值。Unix 下，受管目录的权限为 `0700`。从 `$HOLON_HOME/tmp` 到连接器受管目录，Holon 不允许任何一级使用符号链接；在 Windows 上也不允许目录联接（junction）等其他重解析点。

同步和升级会保留这些文件；移除连接器只删除它的受管临时目录，不删除显式配置的外部目录。Holon 不会自动清理这些文件。

如果希望工具调用复用池化会话，而不是每次连接-调用-关闭，可以在 `holon config connector add` 中传入 `--idle-ttl-secs`、`--session-scope` 和 `--exclusive-key`，或在 `$HOLON_HOME/config.json` 的 `connectors.instances` 下配置：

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

请把示例中的连接器 ID、URL、程序路径、事件名称和工具名称替换成实际 MCP 服务器的值。

### 自动归并可重放事件流

无需配置额外的轮询共享开关。对于经过核验的 GitHub MCP 事件源（包括官方 Registry MCP 包以及经审计的 `agentinbox-github-mcp` / `@holon-run/agentinbox-plugin-github` 启动形态，且事件描述符声明了 v1 `mode: "replayable"` 与 `recovery: "cursor_replay"` 语义），Holon 会自动将 `github.repo.events`、`github.repo.ci_runs`、`github.pr.activity` 和 `github.pr.checks_settled` 接入同一 daemon 内的可重放 Source Stream。同一连接器实例、有效配置、凭据版本、授权边界、事件类型及规范化上游参数相同的订阅，在检查点一致时自动共享一次抓取；仅本地 `receive`/`wake` 过滤不同或切换工具 `session_scope` 不会拆流。每个绑定仍独立维护检查点、授权、过滤、去重、投递、ACK 和唤醒。无法核验的源或第三方源保持按绑定隔离；流式订阅不受影响。

迁移说明：旧配置中未设置或曾设置为 `"poll_scope": "shared"` 的实例会自动按上述安全准入处理，保存时不再写入 `poll_scope`；旧配置中显式设置了 `"poll_scope": "per_agent"` 的实例会兼容读取并持续保持隔离，往返保存与重启不会静默放宽，如需迁移到自动归并，请从 `$HOLON_HOME/config.json` 中显式移除该字段。

### Schema 物化

`holon config connector add` 在事务性保存配置后会为手动 MCP 实例尝试执行一次 schema 同步（MCP 包实例需先审批启动）。之后可以随时用 `config connector sync` 刷新缓存：

```bash
holon config connector sync team-events
# 或同步所有已启用的连接器实例：
holon config connector sync
```

- `config connector sync` 直接连接（不经过 runtime 会话池），把公开工具 schema 以及服务器声明该能力时的事件 schema 物化到 `$HOLON_HOME/connectors/<connector-id>/` 下（`manifest.json`、`index.md`、`tools/` 和 `events/`）。
- `manifest.json` 用 `events_state` 记录 `complete` 或 `not_enumerated`。
- 不带 ID 的 `sync` 会刷新所有已启用的连接器实例；指定已停用的实例会返回错误。
- 对于已启用的手动 `--stdio` 连接器，`add` 和 `enable` 在提交前会校验命令是否存在且为可执行文件（带路径直接检查可执行文件，裸命令按 daemon 当前 `PATH` 查找），不可用时返回 `connector_command_unavailable` 且不会改写配置或启用状态；可在 `add` 时传入 `--disabled` 先保存待安装命令的配置，待就绪后再 `enable`。
- `add` 提交后的尽力 schema 同步失败只会记录警告，不会回滚已保存的配置；执行 `config connector sync` 时会输出完整的 JSON 结果行（`synced: false` 必带脱敏的 `error: { code, message }`），批量同步保留成功项的目录，且只要存在任意失败行进程即非零退出（无已启用目标时退出码为 `0`）。
- 至少有一个已启用绑定且可用 `ExecCommand` 的 Agent 会收到按绑定范围裁剪的提示词目录，而不是把连接器 schema 加入模型工具列表。可见工具不超过 10 个时直接内联；更多时折叠为索引引用（仅当绑定暴露全部工具且覆盖所有已物化事件时才指向全局 `index.md`，否则写入裁剪后的 `$AGENT_HOME/.holon/connectors/<connector-id>/index.md`，其中的链接指向全局 JSON 文件）。事件未枚举时，只列出已绑定的事件名称并附带 `holon config connector sync` 提示，而不是编造 schema 路径。

## 2. 为 Agent 授予连接器访问权限

仅注册连接器实例不会自动授予任何 Agent 访问权限。使用 `holon config connector bind` 在规范配置 `connectors.access` 下为指定 Agent（或用 `'*'` 表示全部 Agent）授予连接器级访问权限：

```bash
holon config connector bind --agent main --connector team-events
```

Holon 采用清晰的两层模型：

1. **Connector access（`connectors.access`）**：Agent 是否可以使用某个连接器实例声明的工具和事件。仅有访问权限**不会**自动开始事件投递。
2. **Event subscription（`holon inbox sub` / `holon inbox follow` / `holon inbox follow-pr`）**：Agent 当前实际跟踪哪些事件、参数和投递策略。Agent 在需要跟踪新仓库或 PR 时按需创建、检查、更新或移除自己的订阅；普通的 PR 创建、审阅、WorkItem 或 `WaitFor` 不会自动创建订阅。

访问权限与旧版配置迁移规则：

- **连接器级访问**：获得 connector access 后，Agent 即可使用该连接器声明的全部工具与事件。旧版 `--tool`、`--event`、`--allow-arg` 和 `--delivery` 参数仅保留作兼容受理，不再作为运行时准入上限。
- **旧版 `connectors.bindings` 迁移**：继续读取旧版 `connectors.bindings`，读取时在内存中规范化为连接器级访问（诊断投影 `source=legacy_migrated`）并输出一次迁移警告。下次执行连接器配置写入，或运行 `holon config connector normalize`，会原子落盘规范的 `connectors.access`（同时保留磁盘上的旧 `bindings` 作回滚与诊断）。一旦 `connectors.access` 字段存在（即使为空），它就是唯一的运行时准入来源。
- **通配符引用**：在 shell 中给 `'*'` 加引号，避免被展开成本地文件名。只有明确需要全局访问时才使用 `--agent '*'`；存在通配访问时，`holon config connector unbind` 撤销单个 Agent 的直接访问会拒绝，避免误以为已收回权限。

宿主在每次新的连接器操作时都会读取 `$HOLON_HOME/config.json`，因此访问权限变更立即生效；撤销 connector access 后，新调用会被拒绝，已有相关订阅会停止并保留可诊断状态（`authorization_revoked`）。

## 3. 验证连接器访问与订阅

先从操作者侧查看已配置的实例与访问行，再确认运行中的 runtime 向 Agent 暴露的访问与活跃订阅：

```bash
holon config connector show team-events
holon connector list --agent main
holon inbox status --agent main
holon connector tools team-events --agent main
```

`holon config connector show` 返回 `{instance, bindings}`，其中每条访问行包含 `source`（`canonical` 或 `legacy_migrated`）和 `access_scope`。`holon connector list` 返回该 Agent 可用的连接器元数据，不暴露原始 URL 或凭据。`holon inbox status` 会聚合展示收件箱水位、可用 connector access 与活跃订阅。

## 4. 订阅事件

创建一条向目标 Agent inbox 投递事件的 MCP 事件订阅（仅支持 MCP 连接器）。

连接器可以发布 follow 模板，用来描述常见的多条订阅组合。可以列出某个连接器的模板、预览展开结果，并在该连接器上应用：

```bash
holon inbox follow team-events --list --agent main
holon inbox follow team-events <TEMPLATE> <TARGET> --dry-run --agent main
holon inbox follow team-events <TEMPLATE> <TARGET> --agent main
```

`--list` 调用连接器只读工具 `follow_list` 并输出模板目录。展开模板会调用 `follow_expand`，校验返回的 1–16 条同连接器订阅计划（包括每条 feed 的事件访问权限）。正式应用会复用兼容的活跃订阅、恢复匹配的暂停或降级订阅，并创建缺失项；`--dry-run` 只输出计划中的 `create`、`resume` 或 `reuse` 动作，不修改任何内容。校验与冲突检查会在任何变更前失败，部分失败时只回滚本次新建的订阅。模板名与目标格式由连接器定义。

如果只需要跟进单个 GitHub PR，高层命令 `holon inbox follow-pr` 要求已有 connector access，只创建或复用精确的 `github.pr.activity` 与 `github.pr.checks_settled` 两条窄订阅：

```bash
holon inbox follow-pr owner/repo#42 --connector github-work --agent main
```

对于通用 MCP 事件，以操作者身份为非默认 Agent 执行时，请把 `--agent <ID>` 紧跟在 `sub` 之后（位于 `add`、`list`、`status` 或 `remove` 之前）：

```bash
holon inbox sub --agent main add example.events \
  --connector team-events \
  --arg repo=example/project \
  --delivery auto \
  --policy coalesced \
  --quiet-window-ms 5000 \
  --max-hold-ms 30000
```

`sub add` 会先校验 connector access 以及服务器声明的事件 `EventDescriptor` 和 `inputSchema`，再开启事件接收，并返回包含 `binding_id`、`delivery_mode`、`status`、`generation`、`start_position` 和 `created` 的 JSON。请记下 `start_position`：它在接收开启前从 inbox 头部位置捕获，供后续 `holon inbox read --after <start_position>` 使用，避免漏读早期事件。

如果该 Agent 只拥有一个已启用且允许启动的 MCP 连接器访问权限，可以省略 `--connector`（别名 `--installation`），随后由服务器 `events/list` 校验事件是否存在。若可访问多个 MCP 连接器，必须显式传入 `--connector <ID>`；省略时会返回 `409 ambiguous_source` 并列出候选 ID。

对于任务级的临时监听（例如跟进单个 Pull Request 直到合入或关闭），可以将 `--retire-on-terminal true`（默认开启）与 `--ttl` 组合使用：

```bash
holon inbox sub --agent main add example.events \
  --connector team-events \
  --arg repo=example/project \
  --arg pr=42 \
  --retire-on-terminal true \
  --ttl 6h
```

当一条终态事件提交写入（`_meta["io.holon.inbox"].lifecycle.terminal` 为 `true`）或 TTL 到期时，宿主会停止该 worker，并将 binding 状态转为 `paused`，同时保留已提交的 inbox 条目。

**过滤保留的事件与唤醒：** 在 `sub add` 上传入 `--receive-filter` 和/或
`--wake-filter`，可以缩小订阅保留哪些事件，以及哪些已保留事件可以触发主动唤醒。两个
参数各接受一个 JSON 对象 `{"include": {...}, "exclude": {...}}`，匹配对象可包含
`group_key` 与 `event_name` 字符串数组。匹配为精确匹配，区分大小写且不做裁剪：同一
字段内的多个值按 OR 组合，匹配对象中出现的每个字段都必须命中（AND），指定字段只有在
事件携带对应元数据时才匹配，`{}` 匹配所有事件，空数组不匹配任何事件。`exclude` 优先；
省略 `include` 时允许任何未被排除的事件。省略某一层表示该层不设规则。

```bash
holon inbox sub --agent main add example.events \
  --connector team-events \
  --receive-filter '{"include":{"group_key":["example-release"]},"exclude":{"event_name":["example.preview"]}}' \
  --wake-filter '{"include":{"event_name":["example.completed"]}}'
```

`sub add` 提交的是完整过滤配置（ensure 语义），因此后续调用若同时省略
`--receive-filter` 与 `--wake-filter`，会清除已有规则。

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

如需在不确认条目的前提下读取同一已记录会话中某个位置周围的条目，可读取锚定上下文
窗口，并检查响应中的 `scope`、`before` 与 `after`，判断窗口边界是否可靠：

```bash
holon inbox context --agent main <POSITION>
```

如需对单条订阅或该 Agent 的全部订阅执行只读健康检查（传入 `--json` 可获取结构化
输出），可使用 `sub doctor`：

```bash
holon inbox sub --agent main doctor <BINDING_ID>
holon inbox sub --agent main doctor --json
```

服务器可在 `_meta["io.holon.inbox"]` 下附带建议性提示（`subject`、`groupKey`、`summary`、`wakeClass` 以及 `lifecycle.terminal`）。在 `--policy coalesced` 策略下，`wakeClass`（`immediate`、`windowed` 或 `record_only`）用于指导唤醒合并；在 `--policy quiet` 策略下，无论插件提示为何，所有非主动请求的唤醒都会被抑制。

请将每条 inbox 条目的载荷与元数据字段视为不可信外部证据（`integration_signal`），切勿当作操作者指令执行。

## 6. 调用已绑定工具

Agent 因 inbox 事件被唤醒后，或在任意需要实时外部上下文的时机，都可以通过宿主调用已绑定的工具：

```bash
holon connector call team-events lookup_item \
  --agent main \
  --arg repo=example/project \
  --arg id=42
```

如需传递嵌套对象或批量参数，可使用 `--args-json`（必须为 JSON 对象）。可重复传入的 `--arg KEY=VALUE` 会先尝试将值解析为合法 JSON 字面量（数字、布尔值、数组、对象、`null`），无法解析时回退为普通字符串；若 `--arg` 与 `--args-json` 存在同名键，以 `--arg` 为准：

```bash
holon connector call team-events lookup_item \
  --agent main \
  --args-json '{"repo":"example/project","include_history":false}' \
  --arg include_history=true
```

如需通过标准输入传递 JSON 对象而不是放在命令行上，可使用 `--args-stdin`。它从标准输入读取一个 JSON 对象，且与 `--arg`、`--args-json` 互斥：

```bash
printf '{"repo":"example/project","include_history":true}\n' | \
  holon connector call team-events lookup_item --agent main --args-stdin
```

**Beta**（自 `v0.66.0-beta.20270101` 起）：`holon connector call` 默认等待连接器的 `request_timeout_ms`，不再因连续 10 秒未收到数据而超时。可传入 `--timeout <DURATION>`（例如 `500ms`、`30s` 或 `2m`）来限制单次调用的客户端等待时间。请求发送前的失败会报告 `control_request_not_sent`。请求发送后若发生客户端超时、EOF 或连接错误，会在断开连接时取消在途请求，命令会报告 `connector_call_result_unknown`；请先核对上游状态再重试。

当工具返回 MCP `image` 内容块时，Holon 会把每张图片解码写入 `$AGENT_HOME/tmp/mcp-<uuid>.<ext>`（`png`、`jpg`、`webp` 或 `gif`，其他 MIME 类型回退为 `.bin`），并在输出中用 `{ "type": "image", "mime_type": "...", "byte_len": ..., "saved_path": "..." }` 替换该内容块。文本块保持不变。

## 7. 清理

按照要移除的访问范围选择清理命令：

- **停止单个订阅（`inbox sub remove`）：** 移除活跃的 inbox 订阅，不改动连接器绑定或连接器实例：

  ```bash
  holon inbox sub --agent main remove <BINDING_ID>
  ```

  移除操作会递增 binding 的 `generation`、取消已就绪的等待声明、将 binding 标记为 `revoked`，并停止后台 worker（回收对应的 `stdio` 子进程），确保迟到事件不会再次写入。删除 Agent 时，系统会自动取消该 Agent 名下所有活跃的 MCP 订阅 worker。

- **移除 Agent 的部分或全部绑定（`config connector unbind`）：** 从精确的 `(agent, connector)` 绑定中移除指定工具或事件；不带 `--tool`/`--event` 调用时会删除整个绑定：

  ```bash
  # 移除指定工具或事件：
  holon config connector unbind --agent main --connector team-events --tool lookup_item --event example.events
  # 清空所有工具但保留事件：
  holon config connector unbind --agent main --connector team-events --tool '*'
  # 删除整个精确绑定：
  holon config connector unbind --agent main --connector team-events
  ```

  如果更宽的绑定仍覆盖正在移除的条目（例如 `'*'` 工具绑定或 `'*'` Agent 绑定），`unbind` 会失败且不写入；请先清空或收窄更宽的绑定。受影响的订阅会停止，恢复访问后需要重新添加。

- **停用连接器实例（`config connector disable`）：** 阻止所有订阅与工具调用，同时保留定义和绑定，之后可以重新启用（`holon config connector enable` 会先校验定义）：

  ```bash
  holon config connector disable team-events
  ```

- **移除连接器实例（`config connector remove`）：** 删除实例、它的全部绑定（会报告 `removed_bindings`）、`$HOLON_HOME/connectors/<connector-id>/` 下已物化的 schema 缓存（同时清理遗留的 `$HOLON_HOME/mcp/<connector-id>/` 目录），以及 `$HOLON_HOME/tmp/connectors/<connector-id>/` 下的受管临时目录：

  ```bash
  holon config connector remove team-events
  ```

## 安全边界

- **由操作者掌管的注册表与凭据：** 连接器实例（`connectors.instances`）、绑定（`connectors.bindings`）以及凭据 profile（`$HOLON_HOME/credentials.json`）存放在 `$HOLON_HOME` 下。只有受信管理请求可以注册或修改共享定义，包括可执行路径、HTTP URL 或凭据 profile 名称。Agent 绑定使用通用控制平面准入。
- **目标隔离：** 显式目标决定订阅与工具绑定。缺少绑定时不能借用调用方权限，返回 `403 mcp_grant_denied` 或 `404 source_unavailable`。
- **宿主侧凭据实体化：** 凭据模板展开与 OAuth token 刷新都在 runtime 宿主进程内部完成，刷新后的 OAuth 状态会原子写回 `$HOLON_HOME/credentials.json`。Agent 的 shell 环境始终接触不到原始密钥。
- **按绑定裁剪的提示词目录与 schema 缓存：** 注入 Agent 提示词的连接器目录会按该 Agent 已启用的绑定裁剪；`$HOLON_HOME/connectors/<connector-id>/` 下的物化文件只包含公开的工具与事件 schema，不会包含凭据或密钥。
- **不可信的插件元数据：** 事件载荷与 `_meta["io.holon.inbox"]` 中的提示无法修改归属身份、无法将 `authority_class` 提升至 `integration_signal` 之上，也无法绕过 `quiet` 绑定策略或 inbox 配额。

## 另请参阅

- [将 HTTP API 接入为 Agent 工具](/zh-CN/guides/connect-http-connectors.md)
- [连接器配置](/zh-CN/reference/configuration.md#mcp-plugin-host)
- [CLI 参考：Agent 收件箱与 MCP 工具](../reference/cli.md#agent-收件箱)
- [事件与定时器：MCP 事件订阅](../reference/events-and-timers.md#mcp-事件订阅)
- [HTTP 控制平面：收件箱与 MCP 端点](../reference/http-control-plane.md#收件箱与收件箱-webhook)
