---
title: "CLI：连接器、事件与收件箱"
summary: 管理连接器配置与包、运行时事件、Agent 收件箱与连接器工具调用的 CLI 命令。
order: 10.4
---

# CLI：连接器、事件与收件箱

管理连接器配置与包、运行时事件、Agent 收件箱与连接器工具调用的 CLI 命令。

返回 [CLI 参考](./cli.md) 查看命令树。

## 连接器配置

```bash
holon config connector add team-events \
  --http https://mcp.example.com/mcp \
  --credential team-mcp \
  --description "团队事件源"
holon config connector sync team-events
holon config connector bind --agent main --connector team-events
holon config connector show team-events
holon config connector disable team-events
holon config connector enable team-events
holon config connector unbind --agent main --connector team-events
holon config connector remove team-events
```

所有 `config connector` 命令（别名 `config mcp`）都通过运行中的 daemon。daemon 不可达时，写命令直接失败，不会改写本机配置，也不会排队补写。准入规则见[控制平面参考](./http-control-plane.md)。执行 `add` 时需选择一种传输方式：

- `--stdio <PROGRAM>` 或 `--http <URL>`（用于 MCP）
- `--openapi <BASE_URL>`（可选 `--schema-url` 和 `--header KEY=VALUE`）
- `--graphql <URL>`
- `--jsonrpc <URL>`（通常配合 `--schema-url <OPENRPC_DOC>` 使用）

只有 MCP 传输支持事件。`--arg` 和 `--env KEY=TEMPLATE` 仅适用于 `--stdio`，会话池化参数（`--idle-ttl-secs`、`--session-scope`、`--exclusive-key`）仅适用于 MCP 传输。对于已启用的手动 `--stdio` 连接器，`add` 和 `enable` 在提交配置前会校验 `<PROGRAM>` 是否存在且为可执行文件（带路径直接检查可执行文件，裸命令按 daemon 当前 `PATH` 查找）；不可用时返回 `connector_command_unavailable` 且不会写入或修改 `enabled` 状态。如需先保存待安装命令的配置，可在 `add` 时传入 `--disabled`，待命令就绪后再 `enable`。`add` 以事务方式写入配置，且仅为已启用的 MCP 实例尝试向 `$HOLON_HOME/connectors/<connector-id>/` 执行一次 schema 同步（同步失败只会警告，不会回滚写入）；重复执行 `add` 会替换存储的定义，同时保留 `enabled` 标志和既有绑定。`sync` 会将公开 schema 物化到 `$HOLON_HOME/connectors/<connector-id>/`（不带 ID 时同步所有已启用实例），输出完整的每连接器 JSON 结果行——`synced: false` 的条目必带脱敏的 `error: { code, message }`——且存在任意失败行时进程非零退出，批量同步仍保留成功项的目录（无已启用目标时退出码仍为 `0`）。`remove` 会删除连接器实例、其绑定与 schema 缓存（包括旧版 `$HOLON_HOME/mcp/` 缓存）。完整工作流与配置细节见[接入 MCP 事件源与工具](/zh-CN/guides/connect-mcp-event-sources.md)和[连接器](/zh-CN/reference/configuration.md#connectors)。

`bind` 授予 Agent 整个连接器的访问权限。旧参数 `--tool`、`--event` 和 `--allow-arg` 不能缩小授权范围。要限制上游权限，请单独创建实例，使用权限受限的凭据。`unbind` 撤销整个绑定，不接受 `--tool`。详见[连接器与访问权限](../concepts/connectors-and-access.md)。

## 连接器包

在[官方连接器目录](https://holon.run/zh-CN/connectors/)查看可用的包和版本。`holon config connector catalog` 只拉取索引，不安装或启动任何程序。

```bash
# 发现目录中发布的连接器包
holon config connector catalog
holon config connector catalog --id billing

# 下载并校验一个精确版本到本地包仓库
holon config connector install billing --version 1.0.0
holon config connector install agentinbox-github-mcp --version 0.3.0

# 从文件、粘贴或 URL 导入自定义 OpenAPI 3 文档
holon config connector import billing-custom --version 1.0.0 \
  --base-url https://api.billing.example.com --auth bearer \
  --file ./billing-openapi.yaml
cat ./billing-openapi.yaml | holon config connector import billing-custom \
  --version 1.0.0 \
  --base-url https://api.billing.example.com --auth bearer --stdin
holon config connector import billing-custom --version 1.0.0 \
  --base-url https://api.billing.example.com --auth bearer \
  --url 'https://partner.example.com/openapi.yaml'

# 导出无密定义文件用于贡献
holon config connector export billing-custom --version 1.0.0 --out ./contrib

# 列出已安装的包（只读本地仓库，不访问网络）
holon config connector installed

# 基于已安装的 HTTP 包注册实例，然后显式绑定 Agent
holon config connector add billing-api \
  --package billing@1.0.0 \
  --credential billing-prod
holon config connector bind --agent main --connector billing-api

# 基于 MCP stdio 包注册实例、审阅、批准启动、同步并绑定
holon config connector add github \
  --package agentinbox-github-mcp@0.3.0 \
  --credential github-token
holon config connector show github
holon config connector approve-launch github
holon config connector sync github
holon config connector bind --agent main --connector github

# 基于导入的自定义包注册实例
holon config connector add billing-partner \
  --package billing-custom@1.0.0 --source custom \
  --credential billing-partner

# 先查看升级差异，再确认提交
holon config connector upgrade billing-api --to 2.0.0
holon config connector upgrade billing-api --to 2.0.0 \
  --confirm \
  --allow-operation createInvoice

# 回退到已安装的旧版本
holon config connector rollback billing-api --to 1.0.0 --confirm

# 没有实例引用后删除已安装版本
holon config connector uninstall billing --version 1.0.0
```

连接器包安装在 `$HOLON_HOME/connector-packages/<source>/<id>/<version>/`，
并有本地 `package-lock.json` 固定来源、精确版本与逐文件摘要。安装包不授予
任何权限，也不启动任何程序：注册实例、配置凭据 Profile、绑定 Agent 是三个独立步骤。
不带 `--confirm` 的 `upgrade` 只暂存目标版本并返回差异与所需确认项。对于 HTTP 包，
仅目标 URL 或请求头映射变化不会要求额外确认，也不要求替换凭据 Profile
（`--confirm-target` 与 `--confirm-auth` 仍可作为可选的断言传入）；既有绑定会覆盖的
每个新增操作仍需通过 `--allow-operation` 确认，仅当目标版本需要认证
且实例没有兼容 profile 时才需要传入 `--credential <PROFILE>`。被拒绝或失败的切换保留
旧版本继续生效，旧包也会保留在仓库中以便 `rollback` 回退。只要仍有实例引用该版本，
`uninstall` 就会被拒绝，并且不会删除凭据 Profile。对于 HTTP 包凭据，`bearer` 包需要
仅含 token 的 `bearer_token` profile，`none` 包不能引用 profile，`basic` 或 `headers`
包接受兼容的 `api_key` profile（可通过
`holon config credentials --offline set <PROFILE> --kind api_key --package <ID>@<VERSION> --fields-json-stdin`
离线创建，它会按包校验并且只保存值本身）。同一个 profile ID 可以跨不同的 HTTP 包目标
复用；请求目标与请求头映射由已校验的包声明决定。复用本地包或切换版本前，Holon 会按
记录的摘要重新校验已安装文件，副本损坏时失败；重新安装该版本即可恢复。

对于 MCP stdio 包，`add <connector_id> --package <id>@<ver> [--config KEY=VALUE] [--credential <profile>]`
以关闭启动审批的状态（`allow_launch` 初始为 `false`）注册实例，绝不启动命令，并拒绝
`--env` 以及绑定 HTTP 目标的凭据 profile 或 OAuth 凭据 profile（请使用保存在 Holon
凭据存储中的非 HTTP 绑定 profile，例如单凭据槽位的 `bearer_token` 或多槽位的命名多字段
profile）。对已存在的 MCP 包实例重新执行 `add` 会把启动审批重置为关闭，并驱逐活跃
会话与订阅 worker，直到重新审批启动。`show <connector_id>` 打印不含密钥的启动预览
（来源、精确命令、逐项参数、config 与凭据的 `env` 映射、权限以及本地执行警告）。
`approve-launch <connector_id>` 校验已安装包、命令/参数、必需的带类型配置和兼容的
凭据 profile，且不会启动子进程；传入 `--revoke` 可清除审批并驱逐活跃的池化会话与
订阅 worker。先运行 `sync <connector_id>` 完成握手与工具发现，再执行 `bind`。MCP
stdio 包实例以干净环境启动：仅包含最小平台基础变量、连接器临时目录，以及声明的
config 与凭据 `env` 映射。Holon 绝不读取同名的父 shell 环境变量，缺少必需值时失败
关闭；手动 `stdio` 连接器仍保留继承 shell 环境的行为。`upgrade` 与 `rollback` 的预览
会比较命令/参数、权限、凭据映射与 config；使用 `--confirm`、`--confirm-command <COMMAND>`、
`--confirm-arg <ARG>`（按精确顺序重复，需配合 `--confirm-command`）、
`--confirm-permission <PERMISSION>`（可重复）、`--confirm-credentials`、
`--confirm-binding <AGENT_ID>`（命令/参数、凭据映射或权限变化且存在绑定 Agent 时重复）
以及可选 `--config KEY=VALUE` 提交。更改命令、参数、config、凭据映射或 profile、权限的
切换会重置启动审批；再次审批启动后才能同步。

自定义导入保存在 `$HOLON_HOME/connector-packages/custom/<id>/<version>/`，
使用同样的摘要锁：相同内容重复导入是无操作，同版本不同内容会被拒绝，
改动必须以新版本导入。文档必须是单文件 OpenAPI 3 且仅含文内引用；外部
`$ref` 会连同位置一起被拒绝。URL 导入遵守宿主出站规则（HTTPS，测试可用
环回 HTTP），不跟随重定向、不发送凭据、不持久化 URL 参数。导入本身不授
予任何权限，自定义包仅支持 `none` 或 `bearer` 认证；已注册的实例 ID 不
能被改指向其他包——同名自定义包与官方包以不同实例 ID 并存。自定义实例
的版本切换只从已导入的本地版本解析目标，绝不访问目录。`export` 会先重新
校验包，并且只写声明式文件：不含 lock 文件、Profile、授权或绑定。

## 连接器工具

```bash
holon connector list [--agent ID]
holon connector tools <CONNECTOR_ID> [--agent ID]
holon connector call <CONNECTOR_ID> <TOOL_NAME> [--arg KEY=VALUE]... [--args-json JSON] [--args-stdin] [--timeout DURATION] [--agent ID]
holon connector sessions <CONNECTOR_ID> [--agent ID]
holon connector session kill <CONNECTOR_ID> <SESSION_KEY>
holon connector restart-sessions <CONNECTOR_ID>
```

`holon connector`（别名 `holon mcp`）通过 runtime 宿主查看并调用已绑定实例上的工具，
不会向 Agent 的 shell 环境传递原始凭据，并在运行中的 daemon 上管理池化 MCP 工具会话。

- `list` 返回绑定到目标 Agent 的已启用实例。
- `tools <CONNECTOR_ID>` 列出该 Agent 的绑定所暴露的工具。
- `call <CONNECTOR_ID> <TOOL_NAME>` 在宿主上执行已暴露的工具。每个 `--arg KEY=VALUE` 在 `VALUE` 为合法 JSON 字面量（数字、布尔值、数组、对象或 `null`）时按 JSON 解析，否则视为普通字符串。`--args-json` 必须为 JSON 对象；若存在同名键，`--arg` 覆盖 `--args-json` 中的对应键。`--args-stdin` 从标准输入读取一个 JSON 对象，且与 `--arg`、`--args-json` 互斥。
  **Beta**（自 `v0.66.0-beta.20270101` 起）：`holon connector call` 默认等待连接器的 `request_timeout_ms`，不再因连续 10 秒未收到数据而超时。可传入 `--timeout <DURATION>`（例如 `500ms`、`30s` 或 `2m`）来限制本次调用的客户端等待时间。请求发送前的失败会报告 `control_request_not_sent`。请求发送后若发生客户端超时、EOF 或连接错误，会在断开连接时取消在途请求，命令会报告 `connector_call_result_unknown`；请先核对上游状态再重试。
- `sessions <CONNECTOR_ID> [--agent ID]` 列出该连接器当前活跃的池化 MCP 工具会话（可用 `--agent` 过滤）。每项包含 `session_key`、`connector_id`、`scope`、`transport`、`idle`、`in_flight`、`idle_ttl_secs`、`idle_for_secs`、`last_activity_at`、`reuse_count`，以及可选的 `agent_id`、`child_pid` 和 `exclusive_keys`。
- `session kill <CONNECTOR_ID> <SESSION_KEY>` 按 `session_key` 终止一个活跃的池化会话。空键会被拒绝；未知会话返回 `session_not_found`。
- `restart-sessions <CONNECTOR_ID>` 驱逐该连接器的全部池化会话，并取消、重建其活跃订阅 worker，同时保留绑定 generation、远端 checkpoint 与连接器配置。返回 `evicted_pooled_sessions`、`stopped_subscription_workers` 与 `restarted_subscription_workers`。

返回的 MCP `image` 内容块会被解码并写入
`$AGENT_HOME/tmp/mcp-<uuid>.<ext>`（`png`、`jpg`、`webp` 或 `gif`；其他 MIME
类型使用 `.bin`），然后在工具结果中替换为
`{ "type": "image", "mime_type": "...", "byte_len": N, "saved_path": "..." }`。
文本块原样返回。

这些命令需要运行时在线。运行时只检查目标 Agent 的绑定，不借用调用方的权限。
调用未绑定的实例会返回 `403 mcp_grant_denied`。实例不存在或已禁用时返回 `404 source_unavailable`。

## 事件

```bash
holon events tail --limit 20
holon events tail --order asc
holon events tail --agent benchmark-run --order asc --offline
holon events stream --after-seq 42 --max-events 100
```

`events tail --offline` 会从本地运行时数据库读取同样稳定的事件信封，无需运行中
的 daemon。在线和离线分页都返回原始事件信封；展示级别过滤属于客户端行为。

## Agent 收件箱

```bash
holon inbox status
holon inbox read --limit 20
holon inbox read <ENTRY_ID>
holon inbox read --ack-through 42 --limit 20
holon inbox context 42 --before 5 --after 5
holon inbox lookup --operation-key <KEY>
holon inbox ack --id <ENTRY_ID>
holon inbox ack --through 42
holon inbox webhook url --policy coalesced --quiet-window-ms 5000 --max-hold-ms 30000
holon inbox webhook list
holon inbox webhook rotate
holon inbox webhook revoke
holon inbox sub [--agent ID] add <EVENT_NAME> [--connector ID] [--arg KEY=VALUE]... [--args-json JSON] [--policy coalesced|quiet] [--quiet-window-ms MS] [--max-hold-ms MS] [--delivery auto|poll|stream|push] [--retire-on-terminal true|false] [--ttl DURATION] [--receive-filter JSON] [--wake-filter JSON]
holon inbox sub [--agent ID] list
holon inbox sub [--agent ID] status <BINDING_ID>
holon inbox sub [--agent ID] doctor [BINDING_ID]
holon inbox sub [--agent ID] remove <BINDING_ID>
holon inbox subscribe <EVENT_NAME> ...
holon inbox follow <CONNECTOR> --list [--agent ID]
holon inbox follow <CONNECTOR> <TEMPLATE> <TARGET> [--dry-run] [--agent ID]
holon inbox follow-pr <OWNER/REPO#NUMBER> [--connector ID] [--agent ID]
```

`holon inbox` 用于读取 Agent 的持久化收件箱账本，并管理专用收件箱 Webhook 绑定与 MCP 事件订阅。
`holon inbox status` 会聚合展示收件箱水位、可用 connector access 与活跃订阅。

`holon inbox follow <CONNECTOR> --list` 调用连接器只读工具 `follow_list`，返回其 follow 模板目录（`{version, templates}`）；模板名与目标格式由连接器定义。同时传入 `<TEMPLATE>` 与 `<TARGET>` 时，`holon inbox follow` 调用 `follow_expand`，并在该连接器上应用返回的 v1 计划（1–16 条订阅）。Holon 会校验计划、要求每条 feed 都有事件访问权限并拒绝重复 feed；使用 `--dry-run` 时只打印计划中的 `create`、`resume` 或 `reuse` 动作，不修改订阅。正式执行会复用兼容的活跃订阅、恢复匹配的暂停或降级订阅，并创建缺失项。同一 feed 存在多条匹配，或活跃/降级订阅的设置不兼容时，会在任何变更前失败；部分失败时只回滚本次新建的订阅。

`holon inbox follow-pr OWNER/REPO#NUMBER` 是 GitHub PR 的快捷命令：要求目标 Agent 已有 connector access，仅创建或复用精确的 `github.pr.activity` 与 `github.pr.checks_settled` 两条窄订阅，冲突与回滚行为同上。

省略 `--agent <AGENT>` 时，Agent 子进程模式默认作用于调用方自身（格式异常的
`HOLON_CALLER_*` 环境变量会按 fail-closed 拒绝），操作者模式默认作用于已配置的默认
Agent。显式目标优先；`webhook` 子命令要求目标 Agent 具备
`ExternalTrigger` 能力族权限。在 `webhook` 和 `sub` 命令下，请将 `--agent <ID>`
放在叶子子命令之前（例如 `holon inbox sub --agent reviewer list`）。

`read` 支持 `--binding <ID>`、`--group <KEY>`、`--group-by-key`、
`--after <POSITION>`、`--ack-through <POSITION>`、`--limit <N>`（默认 50，上限
200）与 `--include-acked`。`webhook url|rotate|revoke` 的 `--name` 默认为
`"default"`；`url` 的 `--policy` 默认为 `coalesced`（可选 `coalesced` 或
`quiet`），`--quiet-window-ms` 与 `--max-hold-ms` 默认为 `0`。

`context <POSITION>` 为只读命令，返回锚点以及同一已记录的会话中前后各至多 `N` 条相邻
条目（`--before` 与 `--after`，范围 `0–50`，默认 `10`），按位置升序排列，且不会确认
条目。响应包含 `anchor_position`、`scope`、`before`、`after`、`entries` 与
`retained_floor_position`。当锚点没有可靠的会话键时，`scope` 为
`anchor_only_no_reliable_key`，窗口只包含锚点，两侧边界均为 `uncertain`。否则 `scope`
为 `same_conversation`：`before` 取值为 `more`、`retention_truncated`（窗口到达已裁剪
的前缀）、`natural_end` 或 `uncertain`，`after` 取值为 `more`、`natural_end` 或
`uncertain`。边界为 `uncertain` 表示 binding 存在已记录的间隙，或旧 generation 缺少
完整历史。锚点不存在或已过期时返回 `404`。

`lookup` 要求 `--entity-key <KEY>` 与 `--operation-key <KEY>` 二者恰好提供一个。该命令
为只读，按位置升序返回已保留的投递元数据，包括已确认条目。`--after <POSITION>` 默认为
`retained_floor_position`，`--limit <N>` 默认为 `50`（上限 `200`）。响应包含 `entries`、
`next_after_position`、`has_more` 与 `retained_floor_position`。业务键由受信任的事件
插件提供，是可选的 `v1:` 前缀结构化值，编码后最多 `512` 字节；运行时绝不会从载荷文本、
到达时间、投递 ID 或订阅名称推断业务键，格式非法的键会被拒绝。查找未命中并不证明操作
从未发生。内建 Webhook 与当前 MCP 解码路径不保证提供业务键，因此即使事件已经投递，
`lookup` 也可能返回空页。

`sub add` 用于开启或幂等恢复一条 MCP 事件订阅。默认值为 `--policy coalesced`、
`--delivery auto`（优先选择流式投递，否则使用 `poll`）与 `--retire-on-terminal true`。
在 `--delivery` 上（包括此处与 `holon config connector bind`），`push` 是 `stream` 的
标准别名；两者都选择 JSON-RPC `events/stream` 流式投递模式。
`--ttl` 接受带 `ms`、`s`、`m`、`h` 或 `d` 后缀的正时长（例如 `500ms`、`30s`、
`15m`、`2h`、`1d`）；不带后缀的数字按秒解释。对同一 Agent、installation、事件名与
规范化参数重复执行 `sub add` 具有幂等性，返回 `binding_id`、`connector_id`、
`event_name`、`delivery_mode`、`status`、`generation`、`start_position` 与 `created`。
订阅收到的事件会写入 Agent 的收件箱，可通过 `holon inbox read` 与 `holon inbox ack`
消费。`subscribe` 是等效于 `sub add` 的顶层快捷命令，接受相同选项。

`sub add`（以及 `webhook url`）上的 `--receive-filter` 与 `--wake-filter` 各接受一个
JSON 对象 `{"include": {...}, "exclude": {...}}`。匹配对象可包含 `group_key` 与
`event_name` 字符串数组。匹配为精确匹配，区分大小写且不做裁剪：同一字段内的多个值按
OR 组合，匹配对象中出现的每个字段都必须命中（AND），指定字段只有在事件携带对应元数据
时才匹配，`{}` 匹配所有事件，空数组不匹配任何事件。`exclude` 优先；省略 `include` 时
允许任何未被排除的事件。`receive` 控制是否保留事件，`wake` 控制已保留事件是否可以触发
主动唤醒；省略某一层表示该层不设规则。`sub add` 与 Webhook ensure 提交的是完整过滤
配置，因此省略这两个参数会清除已有规则。

`sub doctor [BINDING_ID]` 对单条订阅执行只读健康检查；省略 `BINDING_ID` 时检查目标
Agent 的所有订阅。默认输出人类可读摘要，使用 `--json` 时输出结构化 JSON。诊断视图只
返回 binding ID、generation、状态、checkpoint 是否存在、间隙状态与诊断字段，绝不包含
订阅参数、checkpoint token 或 worker 原始错误信息。

`sub remove <BINDING_ID>` 会先围栏保护 binding 的 `generation` 并取消已就绪的
等待声明，再停止 worker，防止关闭后仍有迟到事件被重新写入。

<a id="connector-tools"></a>
