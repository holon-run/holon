---
title: 配置：Agent
summary: Agent 执行控制、模板源、Decision 子系统、子 Agent 维护与 ACP 托管代理。
order: 15.6
---

# 配置：Agent

本页说明如何配置 Agent 的执行控制、附件与 Projection Gate 限制、调度、咨询决策、模板源、子 Agent 维护和 ACP 托管代理。

返回[配置参考](./configuration.md)。

## Prompt 附件

| 键 | 类型 | 默认值 | 说明 |
|-----|------|---------|-------------|
| `api.prompt.attachment_max_bytes` | integer | `67108864` | 每个图片或文件附件解码后的最大字节数（64 MiB） |

Prompt HTTP 请求体上限由
`max(32 MiB, 2 × api.prompt.attachment_max_bytes)` 派生（默认 128 MiB），
为 Base64 和 JSON 预留空间。运行时重载后，修改对新请求生效；
处理中请求继续使用同一份配置快照校验请求体和单附件上限。

## Projection Gate

| 键 | 类型 | 默认值 | 说明 |
|-----|------|---------|-------------|
| `api.projection.max_leaders` | integer | `16` | 并发 projection 构建的上限；在 leader 释放前，更多不同 key 会得到 `429 projection_busy` |
| `api.projection.cache_ttl_ms` | integer | `500` | 已完成的 projection 构建被缓存并复用的毫秒数 |

## 调度器

规范调度器始终启用。`runtime.scheduler` 不再是可配置的键。为兼容一个次版本，已有的
持久化值 `runtime.scheduler=canonical` 或环境变量值 `HOLON_SCHEDULER=canonical` 会被
接受，并给出弃用警告。`legacy` 及其他所有值都会导致启动失败。请从部署配置中移除这个
过时的选择器。

迁移 40 把 rollout 表标记为已废弃的兼容数据。后续清理迁移会在恢复到达固定点后删除这些
表。它们不参与启动、常规调度器事务或类型化修复中的权限判定。

当存在未结束的规范执行、在途的执行工作项或已出队的队列条目时，后续清理迁移会失败关闭。
错误信息会列出受影响的 Agent ID。停止 Holon，运行
`holon debug scheduler-recovery --agent <agent>` 进行报告、应用类型化恢复，然后再次
报告。该命令可以在不触发清理的情况下打开紧邻的前一个 schema；当前二进制的其他命令做
不到。

对于仍需要旧调度器的部署，Holon v0.31.1 是回滚版本。仅在拥有迁移前数据库备份时使用它；
经后续 schema 清理迁移过的数据库不支持降级。

## Decision 子系统配置

| 键 | 类型 | 默认值 | 说明 |
|-----|------|---------|-------------|
| `decision.enabled` | boolean | `false` | 启用可选的 Decision 提供者子系统 |
| `decision.model` | model_route_ref | unset | Decision 使用的共享提供者模型路由；所选模型必须显式声明 Decision 能力 |
| `decision.local_onnx.enabled` | boolean | `false` | 启用嵌入式本地 ONNX 决策提供者 |
| `decision.local_onnx.preset` | string | `jev-selector-q4f16` | 内置本地 ONNX 模型预设名称 |
| `decision.local_onnx.model_dir` | string | unset | 包含 ONNX 模型文件和 manifest 的本地目录 |
| `decision.local_onnx.variant` | string | `q4f16` | 模型量化或变体标识 |
| `decision.local_onnx.num_threads` | integer | `1` | 本地 ONNX 推理使用的 CPU 线程数 |
| `decision.local_onnx.checksum` | string | unset | 模型目录的可选 SHA-256 校验和 |
| `decision.timeout_ms` | integer | unset | 提供者请求超时时间（毫秒） |
| `decision.max_tokens` | integer | unset | Decision 响应的最大输出 Token 数 |
| `decision.concurrency` | integer | unset | 最大并发 Decision 请求数 |
| `decision.queue_capacity` | integer | unset | 最大排队 Decision 请求数 |
| `decision.tools.enabled` | boolean | `false` | 向 Agent 暴露非权威决策工具（`AdvisoryDecision`） |
| `decision.tools.max_calls_per_turn` | integer | unset | 单轮对话允许的最大咨询工具调用次数（未设置表示不限） |
| `decision.tools.timeout_ms` | integer | unset | 咨询工具超时时间（毫秒） |
| `decision.tools.min_confidence` | float | unset | 最小置信度阈值（0.0 至 1.0）；低于该阈值时显式弃权（abstain） |

```bash
# 启用 Decision 子系统与咨询工具
holon config set decision.enabled true
holon config set decision.tools.enabled true

# 将决策路由至专用模型
holon config set decision.model "typesafe@default/typesafe-ai/jev"

# 或启用零外发的本地 ONNX 决策提供者
holon config set decision.local_onnx.enabled true
holon config set decision.local_onnx.preset "jev-selector-q4f16"

# 设置安全防护上限
holon config set decision.tools.max_calls_per_turn 3
holon config set decision.tools.min_confidence 0.65
```

## Agent 模板远程源

配置 Holon 同步以填充 Agent 模板目录的远程 Git 仓库：

| 键 | 类型 | 默认值 | 说明 |
|-----|------|---------|-------------|
| `agent_templates.remote_sources` | json_object | `{}` | 源 ID 到远程源配置的映射 |
| `agent_templates.remote_sources.<id>.url` | string | required | Git 仓库 URL（HTTPS） |
| `agent_templates.remote_sources.<id>.ref` | string | unset | Git ref（分支、标签或提交）；默认为仓库的默认分支 |
| `agent_templates.remote_sources.<id>.enabled` | boolean | `true` | 该源是否启用同步 |
| `agent_templates.remote_sources.<id>.credential_profile` | string | unset | 私有仓库的凭据 profile |

daemon 在启动时运行同步任务，把远程源模板拉取到本地模板库（`~/.agents/agent_templates`）。
重新同步会复用已记录安装映射，并拒绝覆盖本地编辑过的模板。

## Decision 子系统

Decision 子系统在 Agent 面临高歧义选择时提供非权威的咨询性第二意见（advisory second opinion），并与主对话模型解耦：

- **设计上非权威：** `AdvisoryDecision` 的结果属于结构化证据（排序选项、建议选择、置信度与推理摘要）。它绝不授予权限、不绕过执行门禁，也不改变生命周期状态。
- **提供者类型：** Holon 支持三种 Decision 提供者：
  - **本地 ONNX：** 基于 `local-onnx` feature 的嵌入式零网络外发推理，采用内置预设（如 `jev-selector-q4f16`）与 question-tail 尾部编码。
  - **原生 Jev：** 直接对接 TypeSafe Jev 协议的 HTTP 端点。
  - **OpenAI 兼容：** 显式声明 Decision 能力的标准远程模型端点。
- **路由隔离：** Decision 模型需要显式能力声明与独立路由，避免决策流量与主 Agent 对话上下文产生资源争用。
- **防御性防护：** 可配置 `decision.tools.max_calls_per_turn` 限制每轮最大调用次数，并通过 `decision.tools.min_confidence` 在置信度不足时强制弃权。

## 受监督子 Agent 维护

守护进程的清理协调器负责观察被保留的私有子 Agent。父级 Agent 可以直接调用 `DeleteAgent` 发起清理，创建子 Agent 时无需指定保留时长。`ListSubagents` 分页列举调用方直接监督的子 Agent，无需拉起子 Agent；`include_cleanup=true` 按需附带诊断，不改变成员或删除权限。

| 配置键 | 类型 | 默认值 | 说明 |
| --- | --- | --- | --- |
| `runtime.reclamation.reminders_enabled` | boolean | `true` | 为连续闲置满 7×24 小时的受监督临时子 Agent 发送持久化、去重的内部提醒：每 24 小时有界分页巡检全量候选，同一子 Agent 距上次成功投递至少 7×24 小时才可重复，每个父级每 24 小时最多收到 1 批（最多 16 个）提醒 |
| `runtime.reclamation.idle_retirement_enabled` | boolean | `false` | 协作式退出完全空闲的子 Agent 运行时实例，保留身份、历史记录与磁盘文件 |
| `runtime.reclamation.idle_grace_seconds` | positive_integer | `600` | 仅用于协作式空闲运行体退役的观察宽限期（秒）；与每日巡检及 7 天提醒门槛解耦，不会主动注销或删除 Agent 身份 |

清理提醒默认开启；空闲退役默认关闭（需显式 opt-in）。两项功能均支持运行时配置热重载，且以下四类周期彼此独立：

- **候选发现扫描周期（每 24 小时一轮）**：仅作用于普通父代理提醒的候选发现，通过有界分页覆盖全量并持久化轮次游标与下次到期时间；重启后可续扫、已完成轮次不重跑、频繁重启不推迟、跨多日停机仅补一轮。
- **连续闲置门槛与同一子代理重复间隔（7×24 小时）**：按当前有效监督关系与活动证据判断，连续无交互、无输出且无活动执行满 7×24 小时才进入候选（证据不足从首次可靠观察起算，不按身份年龄推断；恢复活动、输出、活动执行、监督转移或同 ID 换代均重新计时）。同一子代理持续闲置时，距上次**实际成功投递**至少再满 7×24 小时才可重复；未实际投递或投递前复核失效的批次不消耗配额。
- **父级合批与限频（每父级每 24 小时至多 1 批）**：同一父级单批最多合并 16 个到期子代理；已停止、预算耗尽或暂时忙碌的父级会延后而不丢失待发批次；投递前复核确保失效候选不发给旧监督者。保留中的 WorkItem、timer 仅作提示；文案明确说明可继续保留、不催促删除，且提醒永远不会触发自动删除。
- **实例退役宽限期（`idle_grace_seconds`，默认 `600` 秒）**：仅控制 `idle_retirement_enabled` 的运行体退出门槛，不改变提醒门槛。删除任务执行、崩溃恢复、孤儿监督检测及反复清理失败的 operator 通知仍保持原 60 秒协调器节奏，不受 24 小时巡检门控或 `reminders_enabled = false` 阻塞。

关闭功能会阻止新的清理接纳，但已接纳的删除任务会继续执行。空闲退役会拒绝活动中的工作、等待、定时器与待处理唤醒义务。默认的回调端点在退役后依然有效，可在外部事件到达时通过宿主入口重新加载 Agent。

## ACP 托管代理设置

使用 `acp` 执行驱动的 Agent 会在外部托管进程（如 `agy acp`；内置 profile 包括 `antigravity`、`dsh`、`codex` 与 `claude-code`，默认 `antigravity`）中运行模型轮次。在 Holon home 下的 `config.json` 中，默认行为配置在 `runtime.acp`，按 profile 的覆盖项配置在 `runtime.acp.profiles.<name>`。旧的顶层 `acp` 会触发警告，继续被忽略，不会自动迁移。

例如 `holon agent create helper --driver acp --harness-profile dsh`。调用 `InvokeAgent` 时，设置 `target.kind` 为 `new_subagent`，`target.execution_driver` 为 `{"kind":"acp","harness_profile":"codex"}`。请先自行安装并认证所选程序，可通过 `runtime.acp.profiles.<name>.program` 指定可信绝对路径。

| Profile | 默认命令 | 认证 | 访问要求 |
|---|---|---|---|
| `dsh` | `dsh --profile acp` | DSH 提供方配置或 `DEEPSEEK_API_KEY` | 可写工作区 |
| `codex` | `codex-acp` | Codex 登录、`CODEX_API_KEY` 或 `OPENAI_API_KEY` | 必须确认 `workspace-write` 或 `read-only` 模式 |
| `claude-code` | `claude-agent-acp` | Claude Code 登录、`ANTHROPIC_API_KEY` 或 `CLAUDE_CODE_OAUTH_TOKEN` | 可写工作区，必须确认 `default` 模式 |

这三项只支持单一可信执行根，不提供操作系统隔离，拒绝全权限、附加目录和绕过审批。下表中的 `_meta`、模式、日志和绕过权限开关仅适用于 Antigravity；其他程序请使用实际公布的模型和思考等级。协商失败时请核对版本、登录状态和可选项。若提示执行结果不确定，原会话将被隔离且不会自动重发，请检查工作区后再决定是否重试。

| 配置键 | 类型 | 默认值 | 说明 |
| --- | --- | --- | --- |
| `runtime.acp.default_harness_profile` | string | 未设置（`antigravity`） | 当 ACP 驱动的 Agent 未指定 profile 时使用的默认配置 |
| `runtime.acp.interaction_timeout_ms` | positive_integer | `120000` | `interactive` 模式下等待操作者权限或表单回复的最长时间（毫秒），超时后自动拒绝；不允许设为 `0` |
| `runtime.acp.idle_retirement_ms` | positive_integer | `60000` | 常驻 ACP 托管进程空闲回收超时时间（毫秒，允许范围 `1`–`86400000`，最高 24 小时）；`0` 及超上限值会被拒绝 |
| `runtime.acp.profiles.<name>.program` | string | profile 默认值（`antigravity` 为 `agy`） | 托管进程的可执行文件名或绝对路径 |
| `runtime.acp.profiles.<name>.args` | string_list | `[]` | 放在 profile 默认参数之前的额外命令行参数 |
| `runtime.acp.profiles.<name>.sandbox` | string | `antigravity` 默认 `"full_access"` | 沙箱模式覆盖项：`read_only`、`workspace_write` 或 `full_access`。`antigravity` 默认不传 `--sandbox`；显式开启 `--sandbox` 仅提供终端沙箱，会阻断 `holon.sock`、本机 loopback 回调与外部网络 |
| `runtime.acp.profiles.<name>.env` | object | `{}` | 与宿主白名单环境变量一同注入托管进程的额外环境变量 |
| `runtime.acp.profiles.<name>.role` | string | 未设置 | 通过托管进程 persona 通道下发的角色文本 |
| `runtime.acp.profiles.<name>.model` | string | 未设置（由 Harness 选择） | 新建、加载或恢复 ACP 会话时使用的 Harness 模型 ID |
| `runtime.acp.profiles.<name>.thinking_level` | string | 未设置（由 Harness 选择） | 思考强度覆盖项（`low`、`medium`、`high`、`extra` 或 `max`）。在通告思考级别可选值的 Harness 上原地应用；否则通过 ACP 会话 `_meta` 下发，变更会重建常驻进程 |
| `runtime.acp.profiles.<name>.mode` | string | 未设置（由 Harness 选择） | 非空的 Harness 执行模式标识，仅通过 ACP 会话 `_meta` 下发；变更会重建常驻进程 |
| `runtime.acp.profiles.<name>.log_file` | string | 未设置 | 可选的非空诊断日志文件路径，透传给托管进程启动参数；变更会重建常驻进程 |
| `runtime.acp.profiles.<name>.permission_mode` | string | `"unattended"` | `unattended` 直接按静态工作区策略裁决；`interactive` 通过 [HTTP 控制平面](/zh-CN/reference/http-control-plane.md) 处理权限审批与表单输入 |
| `runtime.acp.profiles.<name>.disable_telemetry` | boolean | `true` | 通过传入 profile 声明的遥测开关抑制 Harness 自身的上游遥测；设为 `false` 可恢复上游遥测。未声明该开关的 profile 行为不变 |
| `runtime.acp.profiles.<name>.dangerously_skip_permissions` | boolean | `unattended` 为 `true`，`interactive` 为 `false` | 传入 profile 声明的权限绕过开关（`antigravity` 为 `--dangerously-skip-permissions`）。`interactive` 默认关闭，因为该开关会让 Harness 自动批准所有权限请求、绕过人工审批；显式配置始终优先，设为 `false` 可恢复静态权限门禁。每次放开权限门的 turn 都会记录一条 `acp_permission_gate_disabled` 审计事件 |

模型 ID 与思考级别可选值是否有效由 Harness 决定。设置 `model` 后，Holon 会把它作为会话元数据发送；若 Harness 未确认该模型，Holon 会在发送提示前尝试显式选择。如果 Harness 拒绝或无法启用所请求的模型或思考级别，本轮会失败，错误会包含请求的值和 Harness 的错误提示，不会静默回落。未设置时，Holon 不下发覆盖，由 Harness 自行选择。若已知，`GetAgent` 会在 `agent.agent.acp_current_model` 中返回最近一次建立会话时 Harness 确认的模型，与 Holon 自身的 provider 路由无关。

操作者还可以在 Web GUI 输入栏控件、`holon agent acp-model` CLI 或 `POST /api/control/agents/:id/acp-model` 保存 Agent 级 ACP 模型和/或思考级别请求。Agent 级请求会在后续轮次中优先于 profile 的 `model` 或 `thinking_level`；清除后会回退到 profile 配置值或 Harness 默认值。当 Harness 在会话上通告思考级别可选值时，修改思考级别（或清回已知的 Harness 默认值）会直接应用到当前会话，无需重启；否则，修改 profile 的 `thinking_level` 会重建常驻会话。

`holon config schema` 会列出规范键。`holon config get runtime.acp`、`holon config get runtime.acp.profiles.antigravity` 和对具体叶子键的读取都返回**持久化覆盖值**，而不是生效的默认值。未设置的叶子键返回 `null`。只有叶子键可写；`set` 会整体替换 `args` 或 `env` 的 JSON 值，`unset` 会清除覆盖项。例如：

```bash
holon config set runtime.acp.profiles.antigravity.permission_mode interactive
holon config set runtime.acp.profiles.antigravity.args '[]'
holon config unset runtime.acp.profiles.antigravity.args
```

daemon 正在运行时，写入走现有的运行时配置 PATCH 和授权流程。`accepted_reload_scheduled` 表示配置已保存并安排重载，不代表进行中的交互已改变。重载完成后，后续启动的 ACP 托管进程会使用新值。HTTP 响应不返回 ACP 覆盖值。

在 Unix 上，Cargo 依赖已缓存时，运行 `cargo test --locked --offline --test acp_persistent_config` 即可复跑 CI 中的验收。测试使用临时 Holon home、隔离 daemon 与模拟 ACP 进程，只通过本机 socket 通信，不需要真实 provider、密钥或外部网络。

在 `interactive` 模式下，所有权限请求（包括工作区根目录内的操作）都会通过 `GET/POST /api/control/agents/:id/acp-interactions` 等待人工答复，超时自动拒绝。只有 `allow_always` 会在当前 ACP 会话和工作区信任域内保留授权，并在会话轮换时清除；`reject_always` 仅拒绝当前请求。登录、错误码与观测事件详情见 [ACP 托管代理排障](/zh-CN/guides/troubleshooting.md#acp-托管代理agy-acp)。
