---
title: 配置：运行时
summary: Daemon 存储、保留策略、资源限制、可观测性、TUI 与 Web 工具设置。
order: 15.5
---

# 配置：运行时

本页说明如何调整 daemon 的存储、保留策略与资源上限，以及配置 TUI、可观测性、Inbox 限制和 Web 工具。

返回[配置参考](./configuration.md)。

## 运行时数据库读池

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
