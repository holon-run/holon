---
title: "CLI：模型、配置与记忆"
summary: 管理模型选择、提供商、凭据、运行时配置、初始化、记忆检索与离线内置手册的 CLI 命令。
order: 10.6
---

# CLI：模型、配置与记忆

管理模型选择、提供商、凭据、运行时配置、初始化、记忆检索与离线内置手册的 CLI 命令。

返回 [CLI 参考](./cli.md) 查看命令树。

## 初始化配置

`holon onboard` 是首次配置 Holon，或修复损坏的提供商/模型配置的最快方式。
它有两种模式：

- **交互式 TUI**（在终端中默认启用）：引导你依次完成提供商选择、模型选择、搜索
  设置和凭据输入，并且不会把密钥内容回显到屏幕上。
- **JSON 诊断**（`--json` 或非 TTY）：打印一份对密钥安全的诊断报告，并给出可执行
  的后续步骤，适合脚本和 CI。

```bash
holon onboard                    # 交互式配置向导（TTY）
holon onboard --json             # 对密钥安全的诊断报告（JSON）
```

TUI 流程会依次引导你完成：

1. **Provider** — 从内置和自定义提供商中选择
2. **Credential** — 对 OpenAI Codex：用浏览器完成 OAuth 登录；对其他提供商：
   输入你的 API key（输入内容不会被回显，也不写入日志）
3. **Model** — 为所选提供商选择默认模型，或输入自定义模型 id
4. **Search** — 启用托管搜索（免 key 回退链）、模型原生搜索，或关闭搜索
5. **Apply** — 写入配置、存储凭据并打印摘要

JSON 报告包含 `status`、`sections`（home、agent、model_provider、search、
credentials）和 `next_actions`。它在设计上对密钥安全：报告中不会出现任何凭据
内容。

## 配置查看

```bash
holon config list                # 当前全部配置
holon config schema              # 所有配置键及其类型和默认值
holon config doctor              # 完整健康检查
holon config providers list      # 所有已注册的提供商（配置平面）
holon config model-providers list # 已解析的提供商及其可用性与媒体能力
holon config models list         # 默认仅已就绪可选模型（--all 显示全量）
holon config credentials list    # 已存储的凭据配置
holon config connector list      # 已配置的连接器实例
```

目前稳定的、面向脚本的 JSON 契约覆盖 `holon config schema`、
`holon config providers remove` 和 `holon config credentials set/list/remove`。
其他配置命令也会输出 JSON，包括 `holon config connector`（`list` 返回
`{instances}`，`show` 返回 `{instance, bindings}`，`remove` 报告
`removed_bindings`），但在其提供商/runtime DTO 归属完全稳定之前仍属实验性。
`config connector` 的 JSON 统一使用 `connector_id` 表示连接器标识。例如，
`holon config connector bind --agent demo-agent --connector demo-connector`
返回 `{"agent_id":"demo-agent","connector_id":"demo-connector","bound":true}`。
人类可读的帮助和文本输出与这些 JSON 契约相互独立。

切换 `auth.mode`（例如从 `local` 切到 `oidc`）时，连续执行单键 `holon config set auth.*`
会被 fail-closed 拒绝，避免中间状态破坏配置加载。请用 `--file` 一次性原子替换整段 `auth` 配置：

```bash
holon config set auth --file auth-section.json
```

## 模型选择

```bash
holon config set model.default "deepseek-anthropic@default/deepseek-v4-pro"
holon agent model set "anthropic@default/claude-sonnet-4-6" reviewer
holon agent model set "openai@default/gpt-5.4" reviewer --reasoning-effort high --service-tier fast
holon agent model set "openai@default/gpt-6.2-sol" reviewer --service-tier ultrafast
holon agent model set "openai@default/gpt-5.4" reviewer --reasoning-effort clear --service-tier clear
holon agent model get reviewer
holon agent model clear reviewer
```

执行 `holon agent model set` 时，省略 `--reasoning-effort` 或 `--service-tier`
会保留该 Agent 当前的覆盖配置，传入新值会替换它，传入 `clear` 则会移除。

对于由 ACP 驱动的 Agent，可用 `holon agent acp-model` 查看和配置 Agent 级 harness 模型与
思考级别覆盖：

```bash
holon agent acp-model get reviewer-acp
holon agent acp-model set reviewer-acp --model <MODEL>
holon agent acp-model set reviewer-acp --thinking-level high
holon agent acp-model set reviewer-acp --model <MODEL> --thinking-level high
holon agent acp-model clear reviewer-acp --target model
holon agent acp-model clear reviewer-acp --target thinking-level
holon agent acp-model clear reviewer-acp --target all
holon agent acp-model refresh reviewer-acp
```

- `get [AGENT_ID]` 输出 ACP Agent 的当前模型、思考级别、生效覆盖与会话广告的可选值。
- `set [AGENT_ID] --model <MODEL> --thinking-level <LEVEL>` 保存 Agent 级 ACP 模型和/或
  思考级别覆盖（至少需要一个参数；省略的参数保留现有覆盖）。
- `clear [AGENT_ID] --target all|model|thinking-level` 清除选定的覆盖（`--target` 默认
  `model`）。
- `refresh [AGENT_ID]` 在隔离的只读进程中探测该 Agent 配置的 ACP harness profile，刷新
  缓存的模型与思考级别可选值，不激活该 Agent。

`[AGENT_ID]` 在 Agent 模式下默认为 `HOLON_CALLER_AGENT_ID`，在操作员模式下默认为配置的
默认 Agent。`holon agent acp-model` 管理的覆盖与 `--acp-model`（用于 `holon agent create`
和 `holon agent invoke --new-subagent`）、Web GUI 输入栏控件以及
`POST /api/control/agents/:id/acp-model` 相同：Agent 级覆盖优先于 harness profile 的
`model` 或 `thinking_level` 设置，清除后回退到 profile 值或 harness 默认值。

可执行的模型选择使用规范的 `provider@endpoint/model` 路由引用。旧的
`provider/model` 输入仍然接受。用以下命令查看或改写已持久化的旧值：

```bash
holon config migrate-model-routes          # 预演
holon config migrate-model-routes --write  # 经校验的规范化改写
```

## models.dev 提供商映射

Holon 附带一份检入仓库的 [models.dev](https://models.dev) 快照，以及一份带版本
的提供商映射清单，用来把上游模型元数据与 Holon 的提供商/路由标识对齐。
`holon models-dev` 的各子命令负责审计、校验和刷新这份快照：

```bash
holon models-dev validate        # 校验检入的快照和产物
holon models-dev audit           # 按快照审计提供商映射
holon models-dev audit --json    # 机器可读的映射审计报告
holon models-dev refresh         # 拉取上游并重新生成产物
holon models-dev validate --json # 输出单个结果对象，而不是文本摘要
holon --json models-dev refresh  # 全局标志可以写在子命令之前
```

`validate` 和 `refresh` 接受顶层全局 `--json`。此时它们向 stdout 输出单个结果对象，
拉取提示等进度信息改写到 stderr。结果对象包含 `valid: true`、模型与提供商映射计数，
以及 `warnings` 数组：Holon 仍在映射、但快照中已不存在的 models.dev ID 会以
`code: stale_mapping` 出现在该数组中，不会导致生成或校验失败。拉取、解析或校验真正
失败时，命令以非零退出码结束，且不输出结果对象。

`refresh` 和 `validate` 面向仓库中检入的 `models.dev/` 文件，供 Holon 开发和
发布自动化使用。运行时模型目录见[支持的模型](/zh-CN/reference/models.md)。

## 凭据设置

`holon config credentials set/import/list/remove` 默认要求可访问的本地 daemon、
有效的控制权限和相同的 home 与配置路径。请使用 Unix socket 或 `127.0.0.1`
等回环 IP 字面量，不要使用主机名。写入后 CLI 等待运行时重载；若提示已提交
但未生效，重试前请先核对存储中的 profile 和重载状态。任何错误都不会触发离线回退。

本地维护时先停止 daemon，再显式指定离线模式，例如
`holon config credentials --offline list`。此模式要求独占维护锁，不触发重载。
OAuth 仍为本地工作流（不按 caller 拒绝，支持无头环境使用 `oauth start` /
`oauth complete`，服务商授权仍在服务商侧完成），不接受 `--offline`。

对于已安装的 HTTP 包，请将凭据值以 JSON 从受信任的密码管理器通过管道传入
`holon config credentials --offline set <PROFILE> --kind api_key --package <ID>@<VERSION> --fields-json-stdin`。
Holon 会按已安装的包校验这些值，并且只保存值本身，不进行终端确认提示。请求目标
与请求头映射由已校验的包声明决定，多个实例可以跨不同 HTTP 包目标复用同一个
profile ID。

对于手动 OpenAPI 或 JSON-RPC 自定义 `headers` 绑定，将 JSON 通过管道传入
`holon config credentials --offline set billing-local --kind api_key --fields-json-stdin`，
其中包含 `http_binding.target`（仅供参考的 HTTPS 或回环 HTTP 基址）、
`http_binding.auth`（完整的 `headers` 声明）和 `fields`（各具名字段的值）。
不要额外指定 `headers`、`material`，也不要将敏感值放进命令参数。可在控制终端
核对显示的目标与模板后输入 `yes` 确认，或在非交互运行中附加 `--confirm-binding`；
未指定且无可用控制终端时退出 1，不写入并输出脱敏的重试命令。保存的目标不会限制该
profile 跨 HTTP 目标复用，而 `http_binding` profile 仍与模型提供商、OAuth 刷新和
MCP 连接器等非 HTTP 消费方不兼容。在实例上选择 profile 和向 Agent 授权是两个独立步骤。

```bash
holon config credentials set --kind api_key --stdin deepseek
# 粘贴密钥，按 Enter，然后按 Ctrl+D
holon config credentials remove deepseek

# 把现有 GitHub CLI token 导入为 bearer_token profile
holon config credentials import github --from gh
holon config credentials import github-ent --from gh --hostname github.example.com

# OAuth 登录（默认在 127.0.0.1 上打开临时回环回调）
holon config credentials oauth login team-mcp --endpoint https://mcp.example.com/mcp

# 无头 PKCE OAuth 登录（15 分钟一次性会话）
holon config credentials oauth start team-mcp \
  --endpoint https://mcp.example.com/mcp \
  --redirect-uri https://app.example.com/callback
holon config credentials oauth complete team-mcp --session-id <SESSION_ID>

# 通过动态客户端注册完成 Device Code 登录
holon config credentials oauth login team-mcp \
  --endpoint https://mcp.example.com/mcp \
  --flow device_code \
  --scope mcp \
  --registration-redirect-uri http://127.0.0.1:8765/callback

# 刷新或删除本地 OAuth 状态
holon config credentials oauth refresh team-mcp
holon config credentials oauth logout team-mcp
```

`import --from gh` 会针对指定主机运行 `gh auth token` 并显式存储 token；`gh` 必须已完成认证。`oauth login` 还支持 `--redirect-uri`（改为提示粘贴回调 URL，而不是监听回环）、`--flow device_code` 和 `--flow client_credentials`，以及 `--scope`、`--client-id`、`--client-secret-stdin` 和 `--registration-redirect-uri`。省略 `--scope` 时，`oauth login`（`authorization_code`、`device_code`、`client_credentials`）和 `oauth start` 会默认请求 protected-resource metadata 声明的 `scopes_supported`，未声明时回退到授权服务器元数据的 `scopes_supported`，两处都未声明时不发送 `scope` 参数；显式传入 `--scope` 时仅请求指定的 scope，不与元数据 scope 合并。共享授权服务器可能声明超出目标资源所需的权限，尤其是无交互式确认的 `--flow client_credentials`，建议按需显式指定 `--scope`。省略 `--authorization-response` 时，`oauth complete` 会从标准输入读取回调 URL 或 code（优先使用完整回调 URL，以便执行 `state` 与 issuer 校验）。`oauth refresh` 需要 refresh token；`oauth logout` 只删除本地 profile 与登录会话状态，不会在提供方撤销授权。

使用 `--flow device_code` 且未提供 `--client-id` 时，`oauth login` 会动态注册客户端。对于拒绝不带该字段的注册请求的服务商，`--registration-redirect-uri` 会补充一条仅用于注册的 `redirect_uris`；当提供了有效的 `--registration-redirect-uri` 且发现到的 `response_types_supported` 明确包含 `"code"` 时，动态注册会发送 `response_types: ["code"]`（其余情况保持 `[]`），并保留公开客户端与 `device_code` + `refresh_token` grant，不会启动回调监听，也不会转为授权码流程。省略该参数时，设备码注册请求不带 `redirect_uris` 且保持 `response_types: []`。

## 自定义提供商

```bash
holon config providers set my-proxy \
  --transport anthropic_messages \
  --base-url "https://my-proxy.example.com" \
  --credential-source env \
  --credential-env "MY_PROXY_API_KEY" \
  --credential-kind api_key
```

在不覆盖提供商其余配置的前提下，单独管理非敏感静态请求头：

```bash
holon config providers headers set my-proxy --header "X-Custom=value"
holon config providers headers unset my-proxy --name X-Custom
```

本地 daemon 可达时，`holon config providers` 通过 daemon 配置 API 写入并安排
热加载。没有运行中的 daemon 时，提供商写入会回退到离线存储，凭据命令则不会。

## 记忆检索与来源读取

以只读方式检索运行时记忆索引，并按 `source_ref` 读取有界内容：

```bash
holon memory search "goroutine" --limit 10
holon memory search "goroutine" --agent agent-a --agent agent-b --type message
holon memory search "goroutine" --include-all-workspaces
holon memory get message:msg-123 --agent agent-a --max-chars 4000
```

`holon memory search` 调用与 HTTP API 相同的只读 `POST /api/search` 路由，并输出
相同的 JSON 结构（`query`、`limit`、`results`、`index_status`，以及在存在时的
`index_status_by_agent`）。不提供 all-agents 标志：`/api/search` 没有全量 Agent
范围。Agent 模式下未传 `--agent` 时仅检索声明的调用方；`--agent` 可重复指定，
仅检索列出的 Agent 且不会隐式追加调用方。Operator 模式未传 `--agent` 时省略
`agent_ids`，保持 `/api/search` 仅默认 Agent 的默认范围。工作区过滤遵循 HTTP
现状：未传 `--include-all-workspaces` 时使用默认 Agent 的活跃工作区，传入时跨工作区
检索。`--type` 映射到 `types` 过滤条件。
`holon memory get <SOURCE_REF> [--agent <AGENT_ID>]` 调用 `POST /api/memory/get`
并输出相同的 `MemoryGetResult` JSON 结构。Agent 模式下未传 `--agent` 时目标为声明
的调用方；Operator 模式未传时保持默认 Agent 目标；显式 `--agent` 按目标 Agent 的
只读存储读取并保持 self-agent 归属范围，因此未知目标会报错，属于其他 Agent 的来源
会按不存在处理。`--max-chars` 取值范围为 `1..=50000`。两个命令都支持
`--output auto|json|text`（`auto` 在非 TTY 或 Agent 模式下选择紧凑 JSON，否则输出
人类可读文本），不会冷激活休眠 Agent 或写入记忆状态，并在 `HOLON_CALLER_*` 上下文
畸形时 fail-closed。来源不存在时在 JSON 模式下以退出码 `1` 输出结构化 `not_found`
错误。`holon memory-index rebuild` 继续用于索引维护。

## 记忆索引管理

管理面向 Agent 和工作区的本地向量与全文检索记忆索引：

```bash
holon memory-index rebuild                      # 向后台索引器提交全量重建任务
holon memory-index rebuild --agent <AGENT>      # 重建指定 Agent 的记忆索引
holon memory-index rebuild --workspace <WS>     # 重建指定工作区的记忆索引
holon memory-index rebuild --offline            # 离线直接执行，无需提交至 daemon
```

## 离线内置手册

```bash
holon docs                       # 列出嵌入的操作手册主题
holon docs models                # 离线阅读指定主题（cli、skills、apps、agents、workspace、agent-home、models）
holon docs models --json         # 输出结构化 JSON（亦可使用 --output json）
```
