---
title: 事件与定时器
summary: 回调路由、交付模式、定时器字段与显式等待契约。
order: 39
---

# 事件与定时器

关于具体配置与验证步骤，请参阅[连接外部事件](../guides/connect-external-events.md)或[调度 Agent 工作](../guides/schedule-agent-work.md)。本页记录这些工作流背后的权威契约。

## 收件箱 Webhook 与消费契约

请使用 Agent 内置的**收件箱 Webhook**（`POST /api/inbox/webhooks/:webhook_token`）
接收外部 Webhook，以获得投递去重、载荷持久化、静默窗口合并唤醒以及标准的收件箱读取与确认流程：

| 方法与路由 | 契约 |
|---|---|
| `POST /api/inbox/webhooks/:webhook_token` | 公开 capability-token 入口；返回 `202 Accepted` 及 `binding_id`、`disposition`（`inserted`、`duplicate` 或 `coalesced_ping`）、`entry_id` 与 `position` |
| `GET /api/control/agents/:agent_id/inbox/status` | 返回收件箱水位线、未读条数与字节数、唤醒重试状态及绑定健康状态 |
| `GET /api/control/agents/:agent_id/inbox/entries` | 分页读取收件箱条目（可选 `after_position`，省略时默认从 `retained_floor_position` 开始；另支持 `binding_id`、`group_key`、`group_by_key`、`include_acked`、`limit` 1–200 默认 50）；显式游标低于 `retained_floor_position` 时返回 `409 gap_detected` |
| `GET /api/control/agents/:agent_id/inbox/entries/:entry_id` | 读取单条条目元数据及解码后的载荷（`Cache-Control: no-store`） |
| `GET /api/control/agents/:agent_id/inbox/context` | 读取同一已记录的会话中锚点前后各至多 50 条（默认 10 条）相邻条目且不确认；边界返回 `more`、`natural_end`、`retention_truncated`（仅 `before`）或 `uncertain`（`position`、`before`、`after`；`Cache-Control: no-store`；条目缺失或已过期时返回 `404`） |
| `GET /api/control/agents/:agent_id/inbox/lookup` | 按单个精确的结构化业务键（`entity_key` 或 `operation_key`，可选 `after_position`，`limit` 1–200 默认 50）按位置升序查找已保留的投递元数据（包括已确认条目）；低于保留下限时返回 `409 gap_detected`；未命中不证明操作从未发生 |
| `POST /api/control/agents/:agent_id/inbox/ack` | 按 `entry_ids` 或 `through_position`（可选附带 `read_next`）确认条目；超过 `head_position` 返回 `409 position_beyond_head` |
| `GET /api/control/agents/:agent_id/inbox/webhooks` | 列出脱敏后的 Webhook 绑定（`token_fingerprint`、`callback_base_url_is_loopback` 及可选的 UTC RFC 3339 绑定 `created_at`/`updated_at`） |
| `POST /api/control/agents/:agent_id/inbox/webhooks/ensure` | 幂等创建或更新命名 Webhook（`name` 默认 `"default"`，`policy` 为 `coalesced` 或 `quiet`，可设 `quiet_window_ms`、`max_hold_ms`、可选的 `filters`（`receive`/`wake` 规则）；同名活跃绑定会更新配置并复用现有 token（`rotated: false`），新建或重新启用会签发新 token（`rotated: true`）；`Cache-Control: no-store`） |
| `POST /api/control/agents/:agent_id/inbox/webhooks/rotate` | 轮换命名 Webhook token 并返回新 URL（`Cache-Control: no-store`） |
| `POST /api/control/agents/:agent_id/inbox/webhooks/revoke` | 吊销命名 Webhook 绑定 |

使用 `holon inbox webhook`（`list`、`url`、`rotate`、`revoke`）或上述控制面 HTTP 路由管理收件箱 Webhook。返回的 Webhook URL 包含能力凭据机密，切勿打印到对话记录、粘贴到 Issue 或提交进版本控制。

收件箱 Webhook 入口会按以下规则映射常见请求头：

- **去重 ID**：依次取 `Idempotency-Key`、`Webhook-Id`、`X-GitHub-Delivery` 或 `X-Request-Id` 中的首个非空值。
- **事件元数据**：`X-Holon-Event` 或 `X-GitHub-Event`（默认 `"webhook"`）、`X-Holon-Group-Key` 与 `X-Holon-Subject`。
- **唤醒级别**：`X-Holon-Wake-Class`（`immediate`、`windowed` 或 `record_only`）；未传时，若 `quiet_window_ms > 0` 则默认 `windowed`，否则默认 `immediate`。

入站载荷仍属于非受信任外部证据；写入过程中不会同步冷启动处于休眠状态的 Agent，唤醒由异步
唤醒桥按策略调度。HTTP 入口执行已挂载的收件箱载荷上限（默认 256 KB，超限返回 `413 payload_too_large`），
单个 Agent 的未读上限为 10,000 条或 64 MiB（达到上限返回 `429 inbox_backpressure`）。

## 已废弃的回调兼容路由

`POST /api/callbacks/wake/:callback_token` 作为**已废弃**的兼容别名保留（返回 `Deprecation: true` 与 `202 Accepted`），并统一经由 Event Inbox 账本与 `inbox_wake_bridge` 投递：它可直接接受 inbox webhook token，也可回退解析活跃的旧版 `external_triggers`（`wake_hint`）记录并写入独立的 create-if-absent 兼容绑定（`legacy-callback:{agent_id}`）。由于 `inbox_wake_bridge` 仅做 agent 级唤醒，该别名不再自动解开 `WaitFor(wake="external")` 等待条件，被唤醒的 agent 需检查收件箱事件并显式调用 `PickWorkItem(clear_blocker=true, reason=...)` 恢复等待中的 WorkItem。旧版 `POST /api/callbacks/enqueue/:callback_token` 与 `POST /api/webhooks/generic/:agent_id` 已下线移除。

| 方法与路由 | 状态 / 行为 |
|---|---|
| `POST /api/callbacks/wake/:callback_token` | **已废弃**的兼容别名，经由 Event Inbox 投递（`202 Accepted`、`Deprecation: true`）；新集成请改用 `POST /api/inbox/webhooks/:webhook_token` |
| `POST /api/control/agents/:agent_id/external-triggers/ensure` | 旧版兼容控制路由；请改用 `POST /api/control/agents/:agent_id/inbox/webhooks/ensure` |
| `POST /api/control/agents/:agent_id/external-triggers/revoke` | 旧版兼容控制路由；请改用 `POST /api/control/agents/:agent_id/inbox/webhooks/revoke` |
| `POST /api/control/agents/:agent_id/reset-callback` | 旧版兼容轮换路由；请改用 `POST /api/control/agents/:agent_id/inbox/webhooks/rotate` |
| `GET /api/control/agents/:agent_id/external-triggers` | 只读诊断接口：列出保留的活跃及已吊销旧版触发器（仅返回元数据与 `token_fingerprint`；支持 `limit`、`cursor` 与 16 位十六进制 `fingerprint`） |
| `POST /api/control/agents/:agent_id/external-triggers/:external_trigger_id/reveal` | 读取单个活跃旧版触发器存储的 token 与 `trigger_url`（`Cache-Control: no-store`；不可用时返回 `409 trigger_not_active` 或 `409 token_unavailable`） |

CLI 命令 `holon agent trigger`（`status`、`url`、`rotate`、`revoke`）与 `holon agent reset-callback` 均已标记为**废弃**并会在 stderr 输出迁移提示；新集成请统一使用 `holon inbox webhook`。停止 Agent 仍会吊销其旧版外部触发器。

### MCP 事件订阅

MCP 订阅是第二种 inbox 绑定类型（`mcp_subscription`），底层由操作者注册、且声明了
`io.modelcontextprotocol/events` 扩展的 MCP 服务器提供支持。runtime 宿主负责监管后台
`poll` 或 `stream` worker，并将入站事件与远端 checkpoint 原子地提交到 Agent 的 inbox。

| 方法与路由 | 契约 |
|---|---|
| `GET /api/control/agents/:agent_id/inbox/subscriptions` | 列出归属于该 Agent 的 MCP 事件订阅绑定（`view=diagnosis` 返回健康证据与恢复建议） |
| `POST /api/control/agents/:agent_id/inbox/subscriptions` | 校验操作者 grant 与服务器事件描述符，然后幂等地开启或恢复订阅；在接收开启前捕获 `start_position`；可选的 `filters` 遵循 Webhook ensure 的契约 |
| `GET /api/control/agents/:agent_id/inbox/subscriptions/:binding_id` | 返回订阅状态、投递模式、checkpoint、健康信息与生命周期元数据（`view=diagnosis` 返回健康证据与恢复建议） |
| `DELETE /api/control/agents/:agent_id/inbox/subscriptions/:binding_id` | 围栏保护 `generation`、取消已就绪的等待声明、将绑定标记为 `revoked` 并停止 worker |

Webhook 与 MCP 订阅绑定都支持可选的 `receive` 与 `wake` 规则，作用于 `group_key`
与 `event_name`。匹配为精确匹配且区分大小写；同一字段内的值按 OR 组合，字段之间按
AND 组合，`exclude` 优先，省略 `include` 时允许任何未被排除的事件。每条规则只作用于
自己那一层；省略 `filters` 会清除已有规则。

`start_position` 在事件接收开启前从 Agent 当前 inbox 的 `head_position` 捕获，为调用方
后续的 `holon inbox read --after <start_position>` 提供无竞态基线。

投递模式的选择取调用方偏好、服务器声明的事件描述符以及操作者 grant 中 `allowed_delivery`
三者的交集：

- `auto`（默认）在各方均支持时选择 `stream`，否则回退到 `poll`。
- 若服务器在事件描述符中省略 `delivery`，Holon 将其视为支持 `poll`。
- 若请求、服务器描述符与 grant 之间不存在共同允许的模式，创建订阅会失败并返回 `mcp_unsupported_capability`。

服务器可在每条事件的 `_meta["io.holon.inbox"]` 下附带建议性收件箱提示：`subject`、
`groupKey`、`summary`、`wakeClass`（`immediate`、`windowed` 或 `record_only`）以及
`lifecycle.terminal`。这些字段仅作提示：不能覆盖绑定的本地 `notify_policy`（`quiet`
会抑制所有非主动请求的唤醒），也不能修改归属身份、提升权限类别（恒为 `integration_signal`）
或绕过 inbox 配额。

自动退役机制可防止任务级订阅无限期运行：

- `retire_on_terminal` 默认为 `true`。当一条带有 `_meta["io.holon.inbox"].lifecycle.terminal == true` 的事件提交时，宿主会先提交这条终态事件，让匹配的等待和唤醒正常触发，随后停止 worker 并将绑定移出活跃接收状态、转为 `paused`，附带退役原因（`retired: terminal lifecycle event`）。
- 当 `ttl` 到期时，宿主停止 worker 并将绑定转为 `paused`（`retired: ttl expired`）。此前已提交的 inbox 条目仍按常规保留策略保留。
- 显式移除（`DELETE` 或 `holon inbox sub remove`）会先递增 `generation`、取消已就绪的等待声明，并在停止 worker 前将绑定标记为 `revoked`，避免在途批次被重新写入。

daemon 启动时，宿主会自动恢复状态为 `opening`、`active` 或 `degraded` 的持久化 MCP
订阅。删除 Agent 时，系统会自动取消其活跃的订阅 worker。

常见 MCP 订阅错误码：

- `source_unavailable`（`404`）：installation 缺失或已禁用、事件未获授权，或服务器未声明该事件
- `ambiguous_source`（`409`）：多个已授权 installation 提供所请求的事件且省略了 `connector_id`
- `mcp_grant_denied`（`403`）：订阅请求在绑定层被拒绝（例如 `event_name` 为空）；提示性的 `allowed_arguments` 不会触发该错误
- `mcp_unsupported_capability`（`422`）：服务器不支持 `io.modelcontextprotocol/events`，或没有共同支持的投递模式
- `mcp_authentication_failed`（`502`）：凭据查找、模板展开、OAuth 刷新或上游认证失败
- `mcp_timeout`（`504`）：连接或 MCP 请求超时

CLI 可通过 `holon inbox` 操作收件箱：

- `holon inbox status [--agent ID]`
- `holon inbox read [<ENTRY_ID>] [--agent ID] [--binding ID] [--group KEY] [--group-by-key] [--after POS] [--ack-through POS] [--limit N] [--include-acked]`
- `holon inbox ack [--agent ID] (--id ID... | --through POS)`
- `holon inbox webhook [--agent ID] url|list|rotate|revoke [--name NAME]`
- `holon inbox sub [--agent ID] add|list|status|remove ...`

`holon inbox` 显式目标优先于调用方默认值。`holon inbox webhook` 和对应的管理路由要求目标 Agent 具备 `ExternalTrigger` 能力。

## 定时器操作

| 操作 | 操作者 CLI | Agent 工具 |
|---|---|---|
| 创建 | `holon timer create --after-ms N [--every-ms N] [--title TITLE] [--instruction TEXT] [--agent ID]`、`holon timer create --at RFC3339 [--title TITLE] [--instruction TEXT] [--agent ID]`，或 `holon timer create --calendar-expression "M H * * *" --timezone AREA/LOCATION` | `CreateTimer(duration_ms?, interval_ms?, calendar_expression?, timezone?, summary?)` |
| 列表 | `holon timer list [--limit N] [--agent ID]` | `ListTimers(limit?)` |
| 详情 | `holon timer get TIMER_ID [--agent ID] [--output auto\|json\|text]` | `GetTimer(timer_id)` |
| 暂停 | `holon timer pause TIMER_ID [--agent ID]` | 见下方 HTTP 控制路由 |
| 恢复 | `holon timer resume TIMER_ID [--agent ID]` | 见下方 HTTP 控制路由 |
| 编辑内容 | `holon timer edit TIMER_ID [--title TITLE \| --clear-title] [--instruction TEXT \| --clear-instruction] [--agent ID]` | `EditTimerContent(timer_id, title?, instruction?)` |
| 取消 | `holon timer cancel TIMER_ID [--agent ID]` | `CancelTimer(timer_id)` |

在 `holon timer create` 上，`--at <RFC3339>` 会在未来的 RFC3339 时间戳（UTC 或显式偏移）
安排一次性定时器；它与其他调度参数（`--after-ms`、`--every-ms`、
`--calendar-expression`）以及 `--timezone` 冲突，CLI 会将其转换为正的 `duration_ms`
延迟。`holon timer create` 还接受可见别名 `--duration-ms`（对应 `--after-ms`）、
`--interval-ms`（对应 `--every-ms`）和 `--reason`（对应 `--instruction`，与旧版
`--summary` 别名并存）。旧式 `holon timer --after-ms N` 创建写法仍受支持，但不接受
`--at`、`--title`、`--instruction` 或 `create` 的别名。定时器 CLI 命令一致使用 peer
控制平面路由：`--agent` 选择目标（代理模式之外为配置的默认 Agent），代理模式下省略
`--agent` 会指向声明的调用方，显式目标不会改变调用方来源，`create` 发送由调用方上下文
派生的 `authority_class` 而非写死的操作者权限，畸形或不完整的 `HOLON_CALLER_*` 上下文
会在发送任何请求前 fail-closed。Agent 工具仅对当前 Agent 生效，不接受指定目标 Agent
ID。延迟与周期参数均为正毫秒数。创建定时器不会暂停当前轮次。取消已处于取消状态的
定时器是幂等的；已触发完成的单次定时器无法再被取消。

日历定时器接收严格的五段式标准 cron 字段（分、时、日、月、周）与 IANA 时区。表达式
根据指定时区求值，而 `next_fire_at` 和持久化时间戳依然保留为 UTC。日历定时器在每次
触发后以及系统重启后重新计算下一次匹配时间，不采用固定 UTC 间隔，因此能够准确处理
夏令时（DST）切换。`calendar_expression` 与 `timezone` 必须成对提供，且不能与
`duration_ms` 或 `interval_ms` 混用。

| HTTP 路由 | 契约说明 |
|---|---|
| `POST /api/control/agents/:id/timers` | 创建定时器，接收 `duration_ms`/`interval_ms` 或 `calendar_expression`/`timezone`，以及可选 `title`、`instruction`（或旧版 `summary`）与控制层 `authority_class` 元数据 |
| `GET /api/agents/:id/timers` | 列出近期的定时器记录 |
| `GET /api/agents/:id/timers/:timer_id` | 读取归属于该 Agent 的定时器详情，不存在时返回 404 |
| `PATCH /api/control/agents/:id/timers/:timer_id` | 局部更新活跃或已暂停定时器的 `title` 或 `instruction`（兼容旧版 `summary` 别名），不改变调度计划与已入队唤醒 |
| `POST /api/control/agents/:id/timers/:timer_id/pause` | 暂停活跃定时器，保留其 ID、调度配置、触发历史与显式等待；已暂停时调用幂等 |
| `POST /api/control/agents/:id/timers/:timer_id/resume` | 恢复已暂停定时器；已处于活跃状态时调用幂等 |
| `POST /api/control/agents/:id/timers/:timer_id/cancel` | 取消定时器；支持可选的控制层 `authority_class` 元数据 |

控制层元数据不会越权提升调用方本身的权限。认证与准入规则请参阅 [HTTP 控制平面参考](http-control-plane.md)。

暂停会停止倒计时，但保留定时器 ID、调度规则、历史记录与显式等待。暂停期间定时器不会触发，也不会补跑错过的次数。恢复后，日历定时器会从恢复时刻之后重新计算下一个匹配点；单次或固定间隔定时器则按冻结的剩余延迟继续计时（若已到期则为 `0`）。对已完成或已取消的定时器执行暂停或恢复会返回 `409 Conflict`；暂停不会撤回已入队或已领取的唤醒信号。

### 定时器记录字段

| 字段 | 含义 |
|---|---|
| `id`、`agent_id` | 定时器唯一标识与所属 Agent |
| `created_at` | 创建时间戳 |
| `duration_ms` | 首次触发延迟（毫秒） |
| `interval_ms` | 可选的重复周期（毫秒） |
| `repeat` | 是否周期性重复触发 |
| `status` | `active`、`paused`、`completed` 或 `cancelled`；旧版 `scheduled` 会被反序列化为 `active` |
| `title` | 可选的界面展示标题 |
| `instruction`、`summary` | 定时器触发时投递的指令文本（`summary` 保留为 `instruction` 的旧别名） |
| `next_fire_at`、`last_fired_at` | 下次预计触发时间戳与最近一次已触发时间戳 |
| `paused_remaining_ms` | 相对或固定间隔定时器暂停期间冻结的剩余毫秒数 |
| `calendar` | 日历定时器的归一化五段表达式与 IANA 时区配置 |
| `fire_count` | 已记录的触发次数 |

## WaitFor 契约

`WaitFor` 用于登记调度等待条件；它既不创建定时器，也不配置 Webhook。其字段定义如下：

| 字段 | 契约要求 |
|---|---|
| `wake` | `operator_input`、`task_result`、`external`、`timer` 或 `system` |
| `resource` | 任务结果对应任务 ID；定时器对应实际的定时器 ID；外部等待对应可选的稳定外部对象标识 |
| `reason` | 清晰阐明阻碍当前继续推进的具体原因 |
| `delivery` | 必填项：`final`（需要面向操作者的报告）或 `silent`（静默） |
| `work_item_id` | 可选项：当无绑定的执行项时，显式指定归属的已开启工作项 |
| `recheck_after_ms` | 可选项：回退重新核对的超时延迟，并非周期性调度 |

`wake=timer` 要求定时器归属于当前 Agent 且具备可用的唤醒信号。无效、归属于他人、已取消或已被消费的定时器资源会返回可恢复的工具错误。对于 `wake=task_result`，任务可以属于该 Agent 的任意工作项；等待操作绝不会迁移任务的归属。

若存在绑定的执行工作项，则该工作项具有等待所属权，即使传入了冲突的参数也会被忽略并如实记录。若无绑定，解析顺序依次为：显式指定的所属已开启工作项、轮次绑定的工作项、当前焦点，或回退至 Agent 生命周期级。

### 后续流转与交付模式

| 返回的延续状态 | Agent 应对动作 |
|---|---|
| `continue_turn` | 立即在当前轮次继续执行有效工作；无需发布等待报告 |
| `yield_and_wait` | 让出执行权，挂起直至注册的唤醒信号到达 |
| `yield_and_reenter` | 让出执行权，等待排队的确切结果重新进入模型 |

若选择 `delivery=final` 并返回了 `awaiting_final_report`，代表等待尚未最终提交。此时必须输出一段非空的操作者答复；在该报告后续轮次中，仅允许调用只读核验工具，严禁递归调用生命周期工具。若选择 `delivery=silent`，挂起时无需输出面向操作者的等待报告。

等待注册与最终报告提交是强原子绑定的。陈旧的执行上下文、工作项版本冲突、唤醒状态变更或并发插话均会导致预备的等待失效。即便工作项存在独立的业务阻塞，匹配成功的唤醒信号依然能够恢复后续执行，但这绝不代表满足或清除了该业务阻塞。停止、完成、替换、取消以及结果消费屏障依然能够防止过时或重复的延续执行。
