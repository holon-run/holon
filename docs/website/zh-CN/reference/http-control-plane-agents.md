---
title: "HTTP：Agent"
summary: 查询 Agent 状态、简报与事件流，以及创建、修复与删除 Agent 的 HTTP 端点。
order: 20.1
---

# HTTP：Agent

列出并查询 Agent，读取简报、对话、转录与事件流，以及创建、重命名、修复或永久删除 Agent。

返回 [HTTP 控制平面](./http-control-plane.md) 查看认证方式、入口信任边界与发现端点。

## Agent

**`GET /api/agents/list`** — 列出 agent 条目

返回轻量的公共 agent 条目，供选择和导航使用，不加载每个 agent 完整的运行时摘要。
可选查询参数 `parent` 按直接父 agent ID 筛选；结果仍仅包含公共 agent 条目。

**`GET /api/agents/:id/status`** — 单个 agent 状态

默认返回 compact 的公开 agent 状态投影。传入 `detail=full` 时返回完整的
`AgentSummary` 读模型。`detail=full` 已弃用（#5336）：弃用期内仍按原样返回，
将在后续允许破坏兼容的版本中移除；请改用 compact 加
[Full status 弃用](./full-status-deprecation.md)中列出的专用查询。
`GET /api/agents/:id` 与默认代理别名 `GET /api/status` 同样适用。

**`GET /api/agents/:id/state`** — 轻量 agent 状态引导

返回一个有界引导页：agent 摘要、会话信息（当前 run、待处理数量）、活跃任务摘要、近期 timer、
精简工作项、等待意图、外部触发器和 workspace 占用情况。Operator 通知、执行详情、
任务详情和完整工作项记录可从事件或专用路由获取。

**`GET /api/agents/:id/briefs`** — 近期简报

返回该 agent 的近期简报（确认和结果）。

**`GET /api/agents/brief-read-states`** — 所有 Agent 的简报已读状态

返回当前调用者主体和可见性作用域下所有可见 Agent 的权威 Brief 已读游标与精确未读数。
Web 端与移动客户端借此保持跨端未读标记与角标同步。

**`GET /api/agents/:id/brief-read-state`** — 单个 Agent 的简报已读状态

返回指定 Agent 的权威已读游标（`read_through_event_seq`）、事件日志头位置（`event_head_seq`）与未读数。

**`POST /api/agents/:id/brief-read-cursor`** — 推进简报已读游标

单调递增推进当前调用者针对该 Agent 的已读游标。若请求的序列号超过已提交事件日志头，服务端会自动安全夹断至日志头。请求体：

```json
{ "read_through_event_seq": 42 }
```

返回 `MarkBriefReadResult`，包含更新后的 `BriefReadState` 和实际应用的 `applied_read_through_event_seq`。

## 会话

**`GET /api/agents/:id/conversation`** — 对话读模型概要

返回对话总览、当前轮次状态与可见历史消息。

**`GET /api/agents/:id/conversation/stream`** — 对话流式更新

用于监听活跃对话轮次、流式文本输出与模型思考过程的 Server-Sent Events 流。

**`GET /api/agents/:id/turns/:turn_id/activities`** — 轮次活动详情

返回特定对话轮次中细粒度的工具调用与内部活动。

## 事件与转录

**`GET /api/agents/:id/events`** — 事件日志

返回近期运行时事件（turn 条目、系统事件）。查询参数：

| 参数 | 说明 |
|-------|-------------|
| `before_seq` | 返回持久 `event_seq` 低于该值的事件 |
| `after_seq` | 返回持久 `event_seq` 高于该值的事件 |
| `limit` | 最多返回的事件数（默认 128） |
| `order` | `asc` 或 `desc`（默认） |
| `event_kind` | 可选的事件类型精确纳入过滤 |

JSON 响应是一个 `EventsPageResponse`：

| 字段 | 契约 |
|-------|----------|
| `events` | 匹配可选 `event_kind` 过滤的完整 payload `StreamEventEnvelope` 记录数组 |
| `oldest_seq` / `newest_seq` | 返回页中最低/最高的持久 `event_seq`；空页时为 `null` |
| `next_before_seq` / `next_after_seq` | 排他扫描续页游标：分别用于降序/升序，指向最后已消费候选；仅对应的 `has_older` / `has_newer` 为 true 且扫描已推进时非空，否则为 `null` |
| `cursor_seq` | 在服务该页时捕获的原始事件日志高水位；客户端可在此游标之后开始原始流 |
| `has_older` / `has_newer` | 页面之前/之后是否还有记录；扫描方向受预算限制时可能保守地表示还有候选 |
| `order` | 回显所请求的 order |
| `limit` | 服务端钳制后的有效 limit |

`before_seq` 和 `after_seq` 是排他游标。两者都提供时，页面包含满足
`after_seq < event_seq < before_seq` 的事件。事件页从持久事件日志加载，因此未知游标
可能得到空页，而不是游标错误。

扫描和 payload 预算可能使短页或空页仍带有非空续页游标。`order=desc` 时使用
`before_seq=next_before_seq` 续页；`order=asc` 时使用 `after_seq=next_after_seq`。
保持过滤条件、排序及另一侧边界不变。这些游标表示已消费的候选，不是返回事件的边界，
也不包含未消费的前瞻候选。不要仅因 `events` 为空就停止，也不要用 `oldest_seq`、
`newest_seq` 或 SSE 的 `cursor_seq` 替代；游标不推进时应报错，避免循环。
非扫描方向的续页游标始终为 `null`，但不代表该方向的 `has_*` 为 false。
扫描方向耗尽时续页游标为 `null`。旧版本响应可能省略这两个新增的可空字段。

安全 kind 筛选后，每页最多消费 **256 条候选**及 **8 MiB** canonical JSON 原始
UTF-8 输入字节；在 hash、JSON 节点遍历和解码前准入，等于 8 MiB 可接纳。
legacy 或 normalized/canonical 不一致的候选仍须验证，即使不匹配也计入预算。
下一候选放不进剩余预算时不消费；至多一条未消费前瞻不推进续页水位。
这些预算不是总内存或墙钟硬上限。

若首条候选本身超过整页 8 MiB 预算，请求沿现有错误 envelope 返回 **HTTP 500**、
`code=event_page_resource_exhausted`、`domain=runtime`、`retryable=false`，
不携带事件正文或成功页续页游标。客户端不得自动重试同一游标。
先前页面可成功，但该超大记录当前无法经此接口读取；不会跳过、截断或放宽预算。

**`GET /api/agents/:id/events/stream`** — 服务端发送事件

原始 agent 事件的 SSE 流。支持 `after_seq` 和 `limit` 查询参数。
SSE 的 `id` 字段是每个 agent 的持久 `event_seq`，SSE 的 `event` 字段被设为
原始审计事件类型（例如 `turn_entry`、`wake_requested`、`task_create_requested`），
而不是一小组固定名称。

每个 SSE `data` 帧是一个 JSON `StreamEventEnvelope`，包含以下稳定字段：

| 字段 | 契约 |
|-------|----------|
| `id` | 审计事件 id。它不是 SSE 帧 id。 |
| `event_seq` | 每个 agent 的持久序列号；等于 SSE 的 `id` 字段 |
| `ts` | RFC 3339 时间戳 |
| `agent_id` | 拥有该事件日志的 agent |
| `type` | 原始审计事件类型；等于 SSE 的 `event` 字段 |
| `provenance` | 在原始 payload 中存在时，从中提取的稳定来源字段 |
| `payload` | 完整事件 payload |

省略 `after_seq` 时，流从当前尾部之后开始，只发出未来事件。`after_seq=0` 时，
从当前重放窗口的开头重放。对于非零 `after_seq`，游标必须仍在重放窗口内；否则在打开
SSE 流之前，路由返回 `404`，带 `code: cursor_not_found` 以及
`after_seq`/`event_seq` 扩展字段。如果已经打开的流落后于重放窗口，服务端会关闭该流。
客户端必须把 EOF 视为可能的缺口信号：在最后一个连续的 SSE `id` 之后拉取持久事件页，
然后从恢复的高水位重新打开流。

**`GET /api/events/stream`** 是一个跨公共 agent 的仅实时流。它没有全局持久游标，
也没有历史重放。如果它的接收方滞后，服务端会关闭该流；客户端必须在重新打开全局流之前，
从每个受影响 agent 最后一个连续的 `event_seq` 回填该 agent。

过滤行为：

- 事件 payload 始终完整包含。
- `/api/agents/:id/events` 可以用 `event_kind` 选择一种原始事件类型。
- 分页和流都不应用 operator 展示级别；客户端在本地过滤。

迁移说明：

- 这是相对早期投影契约的一次破坏性事件 API 变更。请移除 `projection=operator`
  和 `projection=local_debug` 查询参数。
- `StreamEventEnvelope.projection` 不再存在。检查过
  `projection.raw_payload_included` 的客户端应把所有事件信封视为
  完整 payload 信封。
- 移除服务端展示级别查询参数；不提供兼容期，不支持的查询参数会被拒绝。
- 要复现面向 operator 的页面密度，请对分页和
  `/api/agents/:id/events/stream` 在本地应用展示层过滤。

**`GET /api/agents/:id/transcript`** — Turn 记录

返回当前 turn 的记录条目。

## 运行控制与创建 Agent

**`POST /api/control/agents/:id/control`** — 控制动作

发送一个控制动作。请求体：

```json
{ "action": "stop", "authority_class": "operator_instruction" }
```

**`POST /api/control/agents/:id/current-run/abort`** — 中止当前 run

中止当前 agent 运行循环。新调用方应使用
`mode: "stop_after_abort"`。旧的 `pause_after_abort` 值作为兼容别名被接受，
并按 `stop_after_abort` 处理。

```json
{ "mode": "stop_after_abort" }
```

**`POST /api/control/agents/:id/create`** — 创建 agent

创建一个由宿主管理的 agent。agent id 来自 URL 路径。

```json
{ "template": null, "authority_class": "operator_instruction" }
```

可选字段 `initial_response_language`（BCP-47 标签或 POSIX locale）是针对新 Agent
首次默认引导回复语言的一次性提示。该端点始终通过默认引导轮次创建 Agent 且拒绝未知请求字段，
因此不接受显式 `initial_message`，该提示会直接作用于首次回复。它作为运行时自有的引导元数据
保存，不会成为 Agent 偏好、身份字段或持久化沟通指引；无法映射的值会被直接忽略，不会导致请求失败。

创建某个删除任务已完全完成的 id 会开启一个新化身
（`identity.incarnation` 递增；旧状态绝不会被复活）。当删除仍在进行中或已失败时，
请求会以 `409` / `deletion_incomplete` 失败。

**`GET /api/control/agents/tree`** — Agent 层次结构树

返回完整的 Agent 树，包括公开自属 Agent、受监督子 Agent 及其血统关系。

**`GET /api/control/agents/:id/detail`** — 规范 Agent 详情

返回 Agent 的完整规范投影：身份、显示名称、化身代际、配置、模型覆盖、状态与血统。

**`PATCH /api/control/agents/:id/name`** — 重命名 Agent 显示名称

更新公开自属 Agent 的显示名称。规范 `agent_id` 保持不变。

```json
{ "name": "Lead Reviewer" }
```

## 修复

**`POST /api/control/agents/:id/repair`** — 修复 Agent 引导步骤

重试创建后未完成的引导步骤（模板文件、工作区绑定、初始消息），无需重新创建 Agent 身份。

**`POST /api/control/agents/:id/quarantine/retry`** — 重试构造阶段被隔离的 Agent

对在构造阶段因 provider recovery 证据无法验证而被隔离的 Agent incarnation，重新执行正常的构造与引导校验。该请求不修复、也不绕过证据；如果校验仍然失败，Agent 会保持隔离。调用需要可信本地控制或经过认证的 operator 控制；仅当当前 incarnation 处于构造隔离状态时才允许重试，否则返回 `agent_not_constructor_quarantined`。

响应：

```json
{ "status": "recovered", "agent_id": "main", "incarnation": 1 }
```

## 删除与恢复

**`DELETE /api/control/agents/:id`** — 永久删除 Agent

围栏化 Agent，并创建或返回其持久化删除作业（`AgentDeletionResponse`）。在请求体中传入
`cascade_supervised_children: true`（兼容旧别名 `cascade_private_children`）可级联删除
受监督依附的子 Agent（匹配 `Active | CleanupRequired` 监督关系与 `SupervisionAttached`
生命周期，不会误删保留血缘但已独立的 Agent），传入 `archive: true` 可在清理前导出私有
历史与 AgentHome。未加 `force` 时传入 `expected_incarnation` 会走与 `DeleteAgent` 工具
统一的代际围栏安全清理路径，并可能返回提示性的 `caller_supervision_warning`。

传入 `force: true` 可通过控制面准入指定任意非默认 Agent；配置的默认 Agent 及
默认类型目标仍被禁止：

- **预览**（`"force": true, "dry_run": true`，可选 `expected_incarnation`、
  `cascade_supervised_children` 与 `no_archive`）：执行只读影响预览，零副作用，返回
  `ForceDeletePreviewResponse`，其中包含绑定范围的 `confirmation_token`。
- **执行**（`"force": true, "confirm": true, "expected_incarnation": <N>, "reason": "..."`
  以及可选的 `confirmation_token`、`cascade_supervised_children` 与 `no_archive`）：默认
  归档用户交付物（`no_archive: true` 可跳过；不能与 `archive` 同用），并记录一条持久化
  `agent_force_delete_requested` 审计。在终止任何活跃轮次之前，运行时会校验目标资格、
  级联要求、已有作业的策略冲突、确认范围以及不可中止的活跃阻塞项，因此被拒绝的请求不会
  停止工作。对已停止或卡住的作业（`needs_attention`、`quarantined`、`retryable_failed`）
  或孤立的 `Deleting`/`Deleted` 状态，`force: true` 会在原 `deletion_id` 上原地接管该
  作业并记录 `force_delete_takeover`；它仍会拒绝策略不同的运行中作业、已停止且启用归档的
  `Archive` 作业，以及针对启用归档作业的 `no_archive`。冲突的 Workspace 根注册会被隔离
  为保留资源；包含已关联 Git 检出目录的 AgentHome 会被保留；若释放 ID 重建时该目录仍
  存在，运行时会先把它移入 Agent 隔离目录再引导新 incarnation。

**`GET /api/control/agents/:id/delete-status`** — 查询删除作业状态

返回当前 `identity` 与删除 `job`（`pending`、`running`、`retryable_failed`、
`needs_attention`、`quarantined`、`completed` 或 `abandoned`）。`needs_attention`
表示删除已停止，等待操作者做出归属或清理决策；`quarantined` 表示强制删除作业已到达
逻辑终态（身份不再被准入，并从常规名册中隐藏），但物理清理无法证明，且持久化的阻塞
证据仍保留供操作者恢复。当作业停在 `needs_attention` 或 `quarantined` 时，可查看
`job.required_input`（处于隔离状态时还有 `job.quarantine`）了解需要操作者
做出的决策。

**`POST /api/control/agents/:id/deletion/resolve`** — 处理已暂停的删除作业

处理停在 `needs_attention` 或 `quarantined` 的 Agent 删除作业（针对 `quarantine_worktree`
还可处理删除完成后的残留）。在阻塞阶段有效的前提下，既有决策对两种停住状态都适用。
对已停止的作业，也可用
`DELETE /api/control/agents/:id`（`force: true`）原地接管；
`force_delete_takeover` 会记录这次转换，策略不同的运行中作业仍会被互斥拒绝。支持的
`decision` 取值：

- `"abandon"`：放弃本次删除，将作业标记为 `abandoned`，把 Agent 身份恢复为 `Active`，
  并返回仍需手动清理的 `cleanup` 范围。仅在**跨越不可逆清理边界之前**有效。一旦作业
  越过 `index`（进入 `home` 或 `finalize`），或运行时在作业阶段仍为 `index` 时已观察到
  私有历史清除证明，`"abandon"` 会被以 `409 Conflict`（`irreversible_cleanup_started`）
  拒绝，且身份永远不能恢复为 `Active`。越过该边界后，`job.required_input` 会在因
  `retry_budget_exhausted` 停止时报告 `retry_quarantined`，在因 `terminal_invariant`
  停止时报告 `repair_reconcile`（请使用 `decision.retry_quarantined` 或
  `/api/control/agents/:id/deletion/repair`）。
- `{"quarantine_worktree": {"execution_root_id": "..."}}`：保留检出，解决某个确切的阻塞
  注册，不改动文件或分支，并继续 Workspace 归属停止或释放删除完成后的残留。
- `{"resume_workspace": {"incarnation": <N>, "deletion_id": "...", "execution_root_id": "..."}}`：
  保留未归属的注册，并在确认磁盘与 Git 中均不存在检出后只继续指定的删除作业。
- `{"retain_conflicting_root": {"incarnation": <N>, "deletion_id": "...", "execution_root_id": "..."}}`：
  将冲突的根注册隔离为保留资源且不做改动，不改动 Git 或磁盘，只释放已证实属于已停止目标的
  引用，使原作业可以继续。
- `{"reverify_workspace": {"incarnation": <N>, "deletion_id": "..."}}`：对原作业重新核验
  已停止的 Workspace 占用冲突或旧版 `released_at` 格式误报，不跳过阶段，也不重置重试预算。
- `{"retry_archive": {"incarnation": <N>, "deletion_id": "..."}}`：重试原作业中失败的归档
  阶段，不改变已封存的归档目标。
- `{"retry_quarantined": {"incarnation": <N>, "deletion_id": "..."}}`：显式重试停在
  `quarantined` 的强制删除作业。
- `{"migrate_handoff_policy": {"incarnation": <N>, "deletion_id": "...", "expected_from_policy_version": 1, "target_policy_version": 2, "reason": "...", "confirmation_token": "..."}}`：
  在完成只读预检确认后，将暂停的移交前 Workspace 删除作业从 `policy_version` 1 迁移到 2，
  不跳过 Workspace。

```json
{ "decision": "abandon" }
```

**`GET /api/control/agents/:id/deletion/repair`** — 检查删除修复状态

仅限操作者，用于只读检查（`Cache-Control: no-store`）处于历史删除悬置、已停止或进行中
删除状态的 Agent。它不会改动身份、删除、审计、队列、任务或工作区状态。

返回 `AgentDeletionRepairResponse`（`applied: false`、`dry_run: true`、
`idempotent: false`、`agent_id`、`diagnostic`、`before`、`after`；`GET` 不包含
`audit_id`）。`diagnostic` 对象包含应用修复所需的证据快照：`expected_incarnation`、
`deletion_id`、`observed_phase`、`identity_revision`、`job_revision`、
`evidence_revision` 与 `evidence_hash`。它还会报告 `safe_to_repair`、
`irreversible_cleanup_started`、`verdict`（`repair_required`、`manual_intervention`
或 `blocked_workspace_handoff`）、`next_action`（`repair_reconcile`、
`inspect_only`、`retry_quarantined` 或 `manual_intervention`）、`blockers`，以及
`confirmation_token`（仅当 `safe_to_repair` 为 `true` 时出现）。如果该 Agent 没有
可检查的历史悬置、已停止或进行中的删除状态，则返回 `409 Conflict`
（`deletion_repair_blocked`，`blockers: ["not_in_historical_limbo"]`）。

**`POST /api/control/agents/:id/deletion/repair`** — 试运行或应用删除修复

仅限操作者的修复/协调端点，接收 `AgentDeletionRepairRequest`。`apply` 默认是 `false`
（试运行）。试运行和应用请求都会写入一条 `agent_deletion_repair` 审计记录，并返回
`audit_id`。将 `apply` 设为 `true` 时，必须提供来自检查的精确证据快照以及
`confirmation_token`：

```json
{
  "apply": true,
  "expected_incarnation": 1,
  "deletion_id": "del-abc123",
  "observed_phase": "index",
  "identity_revision": 4,
  "job_revision": 1734912000000000000,
  "evidence_revision": 9876543210,
  "evidence_hash": "a1b2c3...",
  "confirmation_token": "repair:agent-a:del-abc123:a1b2c3..."
}
```

`observed_phase` 接受 `fence`、`quiesce`、`ingress`、`scheduler`、`workspace`、
`archive`、`index`、`home` 或 `finalize`。应用修复会把身份改为 `Deleting`，把作业以
观察到的阶段改为 `pending`，不会让阶段后退；它会通知删除协调器，且永远不会恢复
`Active` 或绕过 Workspace 移交。返回包含 `applied`、`dry_run`、`idempotent`、
`agent_id`、`diagnostic`、`before`、`after` 与 `audit_id` 的
`AgentDeletionRepairResponse`。在运行时存在状态不变的前提下，使用相同证据和令牌重放
已应用的请求会返回原响应，且 `idempotent: true`。以下情况按 fail-closed 拒绝：

- `409 Conflict`（`stale_repair_evidence`）：任一证据字段、`confirmation_token` 或
  运行时存在状态发生变化；请重新执行 `GET` 检查，并用当前证据应用。
- `409 Conflict`（`deletion_repair_blocked`，存在阻塞项时附带 `blockers`）：活跃运行时、
  未结算的 Workspace 移交、残留任务或队列条目、缺失删除作业或不可修复状态会阻止应用。

**`GET /api/control/agents/:id/deletion/migrate-policy-preflight`** — 预检移交策略迁移

对暂停的移交前 Workspace 删除作业从 `policy_version` 1 迁移到 2 进行只读预检。查询参数：
必填 `expected_incarnation` 与 `deletion_id`，可选 `target_policy_version`（默认 `2`）。
返回是否具备资格、原因码，以及 `decision.migrate_handoff_policy` 所需的基于证据的
`confirmation_token`。

**`GET /api/control/agent-deletions`** — 列出需要处理的删除作业

列出停在 `needs_attention` 或 `quarantined` 的删除作业及其诊断信息（`deletion_id`、
`agent_id`、`phase`、`attempts`、`failure_kind`、`last_error`、`workspace_conflict`）。
查询参数 `status` 接受 `needs_attention` 或 `quarantined`，其他值以 `400 Bad Request`
拒绝；省略 `status` 时同时返回 `needs_attention` 与 `quarantined` 作业。

**`GET /api/control/agent-deletions/{deletion_id}`** — 读取持久化删除记录

返回持久化删除记录（`AgentDeletionRecordResponse`），包括 `agent_force_delete_requested`
审计、移交策略与迁移元数据、最终身份状态、恢复决策与资源计数。在 AgentHome 移除、运行时
历史 GC 与同名重建之后仍可查询。

**`GET /api/control/agent-deletions/resources`** — 列出删除资源

仅限已认证操作员。默认列出身份删除完成后的未结删除资源。查询参数：

- `deletion_id` 与 `incarnation`（需同时提供）：返回该删除作业的历史资源，包括已结算的根。
- `include_incomplete=true`：将只读视图扩大到身份删除完成前的已移交记录（身份删除完成前
  仍禁止处置）。
- `execution_root_id`：可选，按单个执行根精确过滤。

**`POST /api/control/agent-deletions/resources`** — 重试一个保留的根

仅限已认证操作员。对身份删除完成后符合条件且可重试的保留根接受一次带版本的重试：

```json
{
  "deletion_id": "del-abc123",
  "incarnation": 1,
  "execution_root_id": "git_worktree_root:ws_1:/repo/path",
  "expected_version": 2
}
```

返回 `202 Accepted` 与 `{"accepted": true}`，版本过期或资源不符合条件时返回 `409 Conflict`。
永不强制移除，也不会重新打开身份删除。
