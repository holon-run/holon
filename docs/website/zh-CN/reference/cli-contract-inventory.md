---
title: CLI 契约清单
summary: Holon 命令行参数、输出和后续契约工作的第一版稳定性清单。
order: 11
---

# CLI 契约清单

本清单按 `src/main.rs` 记录 Holon 当前的 CLI 接口，并对照 `target/debug/holon --help`（`holon 0.39.0`）核验。
它是稳定性规划文档，不代表清单中的每条命令都已稳定。

当前实现把 CLI 收在一个 Rust 二进制中：

- `src/main.rs` 定义 Clap 命令树和大部分 CLI 处理器。
- `docs/website/reference/cli.md` 是面向用户的命令参考。
- `docs/website/reference/cli-stability-policy.md` 记录 stable、experimental、internal 和
  deprecated CLI 接口的面向用户支持策略。
- `docs/website/reference/configuration.md` 记录配置文件、凭据相关环境变量和诊断。

## 稳定性级别

这些标签背后的面向用户支持策略见 [CLI 稳定性策略](/zh-CN/reference/cli-stability-policy.md)。

| 级别 | 含义 | 变更策略 |
|---|---|---|
| `stable` | 面向公众的预期接口，用户和脚本可以合理依赖。 | 避免破坏性变更；需要发布说明和迁移路径。 |
| `experimental` | 公开可达，但仍在成型。 | 1.0 前可能变化；移除前优先提供警告或别名。 |
| `internal` | 调试、运行时或本地开发接口。 | 不面向外部自动化；内部实现变化时可能改变。 |
| `deprecated` | 为兼容而保留，但已被其他接口取代。 | 记录替代方案，仅通过明确的废弃计划移除。 |

## 跨领域 CLI 契约

| 接口 | 当前行为 | 初始稳定性 | 备注 |
|---|---|---:|---|
| 命令解析器 | 由 Clap 派生的命令树，根级带 `--help` 和 `--version`。 | `stable` | 命令名和标志名是价值最高的 CLI 契约。 |
| 帮助文本 | 人类可读的 Clap 输出。 | `experimental` | 对用户有用；不应把确切的间距和措辞当作机器可读。 |
| 错误 | 由二进制运行时渲染的 Clap 校验错误或 `anyhow` 错误。 | `experimental` | 在宣布稳定前，退出码形态需要明确的测试。 |
| JSON 输出 | 面向脚本的 JSON 命令通过共享的 `print_json` 路径向 stdout 打印美化 JSON。 | `experimental` | JSON 字段形态通常来自运行时/控制平面结构体，需要与 API 清册对齐。顶层全局 `--json` 可以写在子命令之前或之后；本身就输出原生 JSON 的命令（`prompt`、`tail`、`transcript`、`control`）接受该标志，但不改变输出形态。 |
| 人类输出 | `run`、`solve`、`serve`、`debug latency`、`debug prompt` 以及部分 debug/export 命令向 stdout 输出人类文本。 | `experimental` | 除非命令有意面向脚本，否则不要对完整措辞做快照。 |
| stderr | tracing 日志、Clap 错误、凭据提示以及部分 provider/运行时诊断。 | `experimental` | 凭据提示有意写到 stderr。 |
| stdin | 目前只有 `config credentials set --stdin` 从 stdin 读取。 | `stable` 候选 | 交互细节需要专门的测试。 |
| 配置/环境变量 | 大多数命令加载 `AppConfig`；配置命令用 `$HOLON_HOME` 定位离线配置路径。 | `experimental` | 更广的环境变量范围见配置参考。 |

## 命令清单

### 根命令

| 命令 | 参数 | 选项 | 输出 | 初始稳定性 | 备注 |
|---|---|---|---|---:|---|
| `holon --help` | none | `-h, --help`, `-V, --version` | 向 stdout 输出人类帮助 | `stable` 候选 | 应由命令树快照测试覆盖。 |
| `holon <COMMAND> --help` | 取决于命令 | 取决于命令 | 向 stdout 输出人类帮助 | 形态为 `stable` 候选；措辞为 `experimental` | 命令形态变化时重新生成 `cli.md`。 |
| `holon docs` | 可选 `<TOPIC>` | `--json`；`--output <text\|json>` | Markdown 或 JSON 格式的主题目录或手册正文 | `experimental` | 离线读取编译时嵌入的操作手册（`cli`、`skills`、`apps`、`agents`、`workspace`、`agent-home`、`models`）。 |

### 服务器与守护进程

| 命令 | 参数 | 选项 | 输出 | 初始稳定性 | 备注 |
|---|---|---|---|---:|---|
| `holon serve` | none | `--access <local\|tunnel\|lan\|tailnet>` 默认 `local`；`--host <HOST>`；`--listen <LISTEN>`；`--port <PORT>`；`--advertise <ADVERTISE>`；`--token <TOKEN>`；`--token-file <TOKEN_FILE>` | 长期运行的服务器；启动摘要在 stdout；日志/tracing 在 stderr | `experimental` | 非 loopback/tailnet/lan 访问需要通过标志、文件或 `HOLON_CONTROL_TOKEN` 提供控制令牌。 |
| `holon daemon start` | none | `--json`；与 `serve` 相同的 `ServeOptions` | daemon 信封（`--json`）或有界人类摘要 | `stable` 候选 | 内联令牌通过环境变量传给子进程，而非 argv。 |
| `holon daemon stop` | none | `--json` | daemon 信封（`--json`）或有界人类摘要 | `stable` 候选 | 使用本地守护进程生命周期辅助函数。 |
| `holon daemon status` | none | `--json` | daemon 信封（`--json`）或有界人类摘要 | `stable` 候选 | 重要的本地检查接口。 |
| `holon daemon restart` | none | `--json`；与 `serve` 相同的 `ServeOptions` | daemon 信封（`--json`）或有界人类摘要 | `stable` 候选 | 与 `serve` 相同的访问/令牌校验。 |
| `holon daemon logs` | none | `--json`；`--tail <TAIL>` 默认 `80` | daemon 信封（`--json`）或有界人类摘要 | `stable` 候选 | `daemon logs` 被记录为本地故障排查接口。 |
| `holon daemon validate-startup` | none | `--json`；`--migrate` | daemon 信封（`--json`）或有界人类摘要 | `stable` 候选 | 默认离线只读启动兼容性检查（需要迁移时返回退出码 `22`）；停机状态下加 `--migrate` 可应用待处理迁移。 |

所有 daemon 子命令共用一个 `{ schema_version, command, status, data, error }`
信封与 `0/1/20/21/22` 退出码映射；详见
[CLI 退出码](./cli-exit-codes.md)。

### 离线配置

这些命令直接操作持久化配置或凭据文件，不要求守护进程运行。

| 命令 | 参数 | 选项 | 输出 | 初始稳定性 | 备注 |
|---|---|---|---|---:|---|
| `holon config get` | `<KEY>` | none | 该键的 JSON 值 | `stable` 候选 | 可达时优先使用守护进程运行时配置 API，保持 stdout 形态；键集来自配置契约。 |
| `holon config set` | `<KEY> <VALUE>` | none | 写入后的 JSON 值 | `stable` 候选 | 可达时优先使用守护进程运行时配置 API，否则回退到离线模式，并在 stderr 报告 `applied_via`；守护进程的拒绝会透出原因。 |
| `holon config unset` | `<KEY>` | none | JSON `{ "key": ..., "status": "unset" }` | `stable` 候选 | 可达时优先使用守护进程运行时配置 API，否则回退到离线模式，并在 stderr 报告 `applied_via`；若脚本依赖该状态字符串，应将其锁定。 |
| `holon config list` | none | none | 完整的持久化配置 JSON | `experimental` | 可达时优先使用守护进程运行时配置 API，保持 stdout 形态；会暴露较广的配置文件形态。 |
| `holon config schema` | none | none | JSON 配置 schema/元数据 | `stable` JSON | 由 `tests/cli_json_contract.rs` 锁定；条目对象暴露 `key`、`kind`、`description`、`default` 以及可选的 `allowed_values`。 |
| `holon config doctor` | none | none | JSON provider/系统诊断 | `experimental` | 诊断形态可能随 provider 变化。 |
| `holon config models list` | none | `--provider <PROVIDER>`；`--operation <view_image\|generate_image>`；`--all` | `ProviderModelEntry` 的 JSON 数组 | `experimental` | 默认仅输出可选模型；`--all` 为诊断视图，跳过可用性与 `--operation` 过滤，`--provider` 仍生效。元素与 `ListProviderModels` 工具及 `GET /api/models/providers/{provider}/models` 一致。 |
| `holon config model-providers list` | none | `--operation <view_image\|generate_image>`；`--all` | `ModelProviderEntry` 的 JSON 数组 | `experimental` | 镜像 `ListModelProviders` 工具与 `GET /api/models/providers`；默认仅 `availability != unavailable` 的提供商，`--all` 等价 `include_unavailable=true`（同时跳过 `--operation` 过滤）。 |

### Provider 配置

Provider 写入沿用 `config set` 的 daemon 探测规则。显式设置 `HOLON_HOME`
且未设置 `HOLON_HTTP_ADDR` 时，只探测选定的 Unix socket，不探测默认 HTTP
端口。通过 HTTP 探测时（使用已配置或默认地址，或显式设置 `HOLON_HTTP_ADDR`），
Provider 写入针对应答 daemon 的配置文件，不要求该路径与 CLI 一致。
`config providers list` 仍读取 CLI 的本地文件。

`providers set/remove/headers` 在本地守护进程可达时通过 API 写入，stdout 回报 `applied_via: "daemon_api"` 和 `reload_generation`。重载异步执行；移除未持久化的 provider 时返回 `not_configured`，不会安排新重载。守护进程不可达时离线写入，回报 `applied_via: "offline_store"`，不含 `reload_generation`；API 拒绝时不会回退。

| 命令 | 参数 | 选项 | 输出 | 初始稳定性 | 备注 |
|---|---|---|---|---:|---|
| `holon config providers set` | `<PROVIDER>` | `--transport <TRANSPORT>`；`--base-url <BASE_URL>`；`--credential-source <SOURCE>` 默认 `none`；`--credential-kind <KIND>` 默认 `none`；`--credential-env <ENV>`；`--credential-profile <PROFILE>`；`--credential-external <COMMAND>` | JSON `{ "applied_via": ..., "provider": ..., "model_discovery": ..., "next_step": ... }` | 命令形态为 `stable` 候选；provider 对象为 `experimental` | 内置 provider 可能拒绝不兼容的 transport 覆盖。`model_discovery` 报告发现缓存状态；`next_step` 为刷新命令，provider 不支持发现时为 `null`。 |
| `holon config providers get` | `<PROVIDER>` | none | JSON provider 视图 | `experimental` | 输出使用运行时 provider 视图。 |
| `holon config providers list` | none | none | provider 视图的 JSON 数组/对象 | `experimental` | 输出形态应与 API/配置清册对齐。 |
| `holon config providers remove` | `<PROVIDER>` | none | JSON `{ "applied_via": ..., "provider": ..., "status": "removed\|not_configured" }` | `stable` JSON | 由 `tests/cli_json_contract.rs` 锁定；状态字符串面向脚本。 |
| `holon config providers headers set/unset` | `<PROVIDER>`，`NAME=VALUE` 或 `NAME`（可重复） | `--endpoint <ENDPOINT>` | JSON `{ "applied_via": ..., "provider": ..., "endpoint": ..., "header_names": ..., "status": ... }` | `stable` JSON | 整批应用，仅返回 header 名。 |
| `holon config providers doctor` | `<PROVIDER>` | none | JSON provider 视图加模型链诊断 | `experimental` | 诊断细节可能变化。 |

### 凭据配置

`credentials set/import/list/remove` 默认要求可达的本地 daemon、有效的控制权限、Unix socket 或回环 IP 字面量，以及相同的 home 与配置路径。`list` 仅返回脱敏元数据。`import` 与 `set` 共用 PUT；在线写操作等待重载，成功时 JSON 含 `applied_via: "daemon_api"` 和 `reload_generation`。重载失败不等于提交失败，任何错误都不会触发离线回退。

停止 daemon 后可用 `holon config credentials --offline <操作>` 独占维护锁。离线写入返回 `applied_via: "offline_store"`，不安排重载，也不含 `reload_generation`。OAuth 仅限本地操作员，不接受 `--offline`。

| 命令 | 参数 | 选项 | 输出 | 初始稳定性 | 备注 |
|---|---|---|---|---:|---|
| `holon config credentials set` | `<PROFILE>` | `--offline`；必填 `--kind <KIND>`；`--stdin`、`--material` 或结构化字段（如 `--fields-json-stdin`） | JSON `{ "applied_via": ..., "credential": { "profile": ..., "kind": ..., "configured": true } }` | `stable` JSON | 由 `tests/cli_json_contract.rs` 锁定；`--stdin` 提示写到 stderr；raw `--material` 有意不推荐用于机密。 |
| `holon config credentials import` | `<PROFILE>` | `--offline`; `--from gh`; `--hostname <HOSTNAME>` | 与 `set` 相同，在线成功时含 `reload_generation` | `experimental` | 仅导入 `bearer_token`。 |
| `holon config credentials list` | none | `--offline` | 带 `profile`、`kind` 和 `configured` 的 JSON 凭据 profile 列表；绝不包含凭据材料 | `stable` JSON | 由 `tests/cli_json_contract.rs` 锁定；绝不能暴露凭据材料。 |
| `holon config credentials remove` | `<PROFILE>` | `--offline` | JSON `{ "applied_via": ..., "credential": { "profile": ..., "kind": ..., "configured": false } }` | `stable` JSON | 由 `tests/cli_json_contract.rs` 锁定；不存在的 profile 返回 `kind: "unknown"` 和 `configured: false`。 |

### Agent 交互与检查

`holon task output` 已移除，包括原有 `--block` 和 `--timeout-ms` 轮内短等。
改用 `holon task status`、运行时确认的命令输出文件的有界读取，以及
`holon tail --agent <AGENT>` 的 Agent 级观测。tail 不消费任务结果、不唤醒
生产者，也不保证输出属于某个任务独占；流或文件 EOF 不代表完成。模型工作流
通过 `WaitFor(task_result)` 等待完成并重新进入。底层 HTTP task-output 路由
仍保留。迁移详见[任务契约](../spec/tasks.md)。

除非另有说明，这些命令要求本地控制平面可达。

| 命令 | 参数 | 选项 | 输出 | 初始稳定性 | 备注 |
|---|---|---|---|---:|---|
| `holon prompt` | `<TEXT>` | `--agent <AGENT>`；`--json` | JSON 控制平面 prompt 响应 | `experimental` | 轻量 prompt 路径；响应形态属于控制平面 API 清册。 |
| `holon tail`（默认） | none | `--limit <LIMIT>` 默认 `20`；`--agent <AGENT>`；`--json` | JSON 近期 brief 快照 | `stable` 候选 | 保留现有 brief 快照契约；显式观测属于下列独立的实验性契约。 |
| `holon tail`（显式观测） | none | `--include-progress`；`--follow`；`--cursor <CURSOR>`；`--timeout-ms <TIMEOUT_MS>` 默认 `5000`；`--max-events <MAX_EVENTS>` 默认 `100`；`--max-bytes <MAX_BYTES>` 默认 `65536`；`--limit <LIMIT>` 默认 `20`；`--agent <AGENT>`；`--json` | NDJSON 观测记录，最后附带包含游标、停止原因、记录数和运行状态的 `end` 回执 | `experimental` | `--include-progress` 或 `--follow` 选择 NDJSON；仅 `--follow` 时跟踪 brief。游标要求 follow。整个操作的截止时间：1–30000 ms；记录预算：1–1000，不含最终回执；序列化字节预算：4096–1048576，含回执。要求 `agents.conversation-read.v1`；reset/gap 后须重新读取快照；停止原因为 `reset_required` 时退出码为 `1`，`end` 回执仍保留在 stdout 作为诊断。读取不唤醒 agent、不消费任务结果，观测不等同于等待任务完成。 |
| `holon transcript` | none | `--limit <LIMIT>` 默认 `50`；`--agent <AGENT>`；`--json` | JSON transcript 条目 | `stable` 候选 | transcript 条目的稳定性需要 API 清册。 |
| `holon task list` | none | `--limit <LIMIT>` 默认 `50`；`--agent <AGENT>` | `TaskRecord` 的美化 JSON 数组 | `experimental` | 通过 `/agents/:agent_id/tasks?limit=<LIMIT>` 列出目标 Agent 最近的 task。 |
| `holon task run` | `<SUMMARY>` | 必填 `--cmd <CMD>`；`--workdir <WORKDIR>`；`--shell <SHELL>`；`--login <true\|false>`；`--tty`；`--yield-time-ms <MS>`；`--max-output-tokens <N>`；`--agent <AGENT>` | 美化 JSON 控制平面响应 | `experimental` | 通过控制平面创建命令任务。 |
| `holon task status` | `<TASK_ID>` | `--agent <AGENT>` | 美化 JSON `TaskStatusSnapshot` | `experimental` | 通过任务状态 API 读取任务生命周期状态。 |
| `holon task input` | `<TASK_ID>` | 必填 `--text <TEXT>`；`--agent <AGENT>` | 美化 JSON `TaskInputResult` | `experimental` | 向命令任务 stdin/TTY 或受监督子 Agent 的后续输入发送可信操作者文本。 |
| `holon task stop` | `<TASK_ID>` | `--agent <AGENT>` | 美化 JSON `TaskStopResult` | `experimental` | 通过控制平面请求取消受管任务。 |
| `holon work-item list` | none | `--limit <LIMIT>` 默认 `50`；`--filter <all\|current\|open\|completing\|completed\|queued\|yielded\|blocked\|waiting_for_operator\|runnable>` 默认 `all`；`--output <auto\|json\|text>` 默认 `auto`；`--agent <AGENT>` | 美化 JSON `ListWorkItemsResult`（`work_items`、`context`、`filter`、`returned`、`total_matching`、`limit`）或 `id<TAB>objective` 行 | `experimental` | 查询 `/agents/:agent_id/work-items?limit=<LIMIT>&filter=<FILTER>&format=result`。`auto` 在 TTY 打印 `id<TAB>objective` 行，否则打印美化 JSON；`text` 始终打印这些行；`json` 始终美化打印 JSON。 |
| `holon work-item get` | `<WORK_ITEM_ID>` | `--agent <AGENT>` | 美化 JSON `WorkItemRecord` | `experimental` | 通过 `/agents/:agent_id/work-items/:work_item_id` 读取单个工作项；`create`、`pick`、`update`、`complete` 子命令已存在，但其变更 API 契约仍在稳定中。 |
| `holon timer` | none | 旧式创建语法：`--after-ms <MS>` 或 `--calendar-expression <CRON>` + `--timezone <TZ>`；`--every-ms <MS>`；`--summary <SUMMARY>`；`--agent <AGENT>` | 美化 JSON `TimerRecord` | `experimental` | `holon timer create` 的向后兼容别名；不支持 `--at`、`--title`、`--instruction`，也不支持 `create` 的别名（`--duration-ms`、`--interval-ms`、`--reason`）。 |
| `holon timer create` | none | `--after-ms <MS>`（别名 `--duration-ms`）、`--at <RFC3339>` 或 `--calendar-expression <CRON>` + `--timezone <TZ>` 三者之一；`--every-ms <MS>`（别名 `--interval-ms`；在 `--at` 与 `--calendar-expression` 下不可用）；`--title <TITLE>`；`--instruction <TEXT>`（别名 `--reason`；旧版 `--summary`）；`--agent <AGENT>` | 美化 JSON `TimerRecord` | `experimental` | 通过控制平面创建一次性、固定间隔或日历定时器。`--at` 安排未来的 RFC3339 一次性定时器（转换为 `duration_ms`；与其他调度参数及 `--timezone` 冲突）。使用 peer 控制平面路由和由调用方派生的 `authority_class`，畸形 `HOLON_CALLER_*` 上下文会 fail-closed。 |
| `holon timer list` | none | `--limit <LIMIT>` 默认 `50`；`--agent <AGENT>` | `TimerRecord` 的美化 JSON 数组 | `experimental` | 通过 agent 定时器 API 读取近期定时器。 |
| `holon timer get` | `<TIMER_ID>` | `--agent <AGENT>`；`--output <auto\|json\|text>` 默认 `auto` | JSON `TimerRecord`（`json` 为美化输出；`auto` 在非 TTY/Agent 模式下为紧凑输出）或人类可读文本 | `experimental` | 通过 `/agents/:agent_id/timers/:timer_id` 读取单个定时器；不存在时以退出码 1 结束（JSON 输出模式下 stderr 为结构化 `timer_not_found` 错误，含 `auto` 选择 JSON 时；文本模式下为人类可读 stderr 错误）。 |
| `holon timer pause` | `<TIMER_ID>` | `--agent <AGENT>` | 美化 JSON `TimerRecord` | `experimental` | 冻结定时器；重复执行会保留冻结的剩余延迟。对已取消或已完成定时器返回冲突。 |
| `holon timer resume` | `<TIMER_ID>` | `--agent <AGENT>` | 美化 JSON `TimerRecord` | `experimental` | 恢复定时器；重复执行会保留原有调度。对已取消或已完成定时器返回冲突。 |
| `holon timer edit` | `<TIMER_ID>` | `--title <TITLE>` \| `--clear-title`；`--instruction <TEXT>` \| `--clear-instruction`（兼容旧版 `--summary` / `--clear-summary`）；`--agent <AGENT>` | 美化 JSON `TimerRecord` | `experimental` | 更新展示标题或后续触发指令，不改变调度计划。 |
| `holon timer cancel` | `<TIMER_ID>` | `--agent <AGENT>` | 美化 JSON `TimerRecord` | `experimental` | 取消活跃定时器；已取消的定时器操作幂等。 |

### Agent 生命周期与模型选择

| 命令 | 参数 | 选项 | 输出 | 初始稳定性 | 备注 |
|---|---|---|---|---:|---|
| `holon agent` / `holon agents` | 可选子命令 | none | 默认为 `agent list` JSON | `stable` 候选 | `agents` 是别名。 |
| `holon agent list` | 无 | `--parent <AGENT_ID>`（agent 模式支持 `self`）；`--supervisor <AGENT_ID>`（agent 模式支持 `self`）；`--all`；`--output auto\|json\|text`（`--json` 选择 JSON） | `Vec<AgentListEntry>` JSON 或含同源关系字段与 `total=N` 的人类摘要 | `stable` 候选 | 通过 `GET /api/agents/list` 查询可见 Agent。`--parent` 仅按规范 `lineage_parent` 过滤（与 `agent tree` 同源，不返回仅监督关系的子项）；`--supervisor` 查询直接监督子 Agent（`supervisor_id`，非递归，包含存活的非 hot/空闲子项）；`--all` 在既有授权范围内包含存活的非 hot 条目（排除 deleted/retired）。 |
| `holon agent tree` | 无 | `--output auto\|json\|text`（`--json` 选择 JSON） | `AgentTreeProjection` JSON（`{ "roots": [...] }`）或含同源关系字段与 `total=N` 的缩进树文本 | `experimental` | 规范 Operator 血缘树，同源消费 `GET /api/control/agents/tree`；agent 模式下明确拒绝。 |
| `holon agent status` | 可选 `[AGENT_ID]` | `--detail <compact\|full>` 默认 `compact` | JSON compact agent 状态；传入 `--detail full` 时返回完整 `AgentSummary` | `stable` 候选（compact）；`--detail full` 已弃用 | 位置参数 agent id；默认为配置的默认 agent。`--detail full` 已弃用（#5336）：弃用期内 stdout 仍输出完整 `AgentSummary`，stderr 附带迁移警告；见 [Full status 弃用](./full-status-deprecation.md)。 |
| `holon agent create` | `<AGENT_ID>` | `--template <TEMPLATE>` | 美化 JSON 控制平面响应 | `stable` 候选 | 模板标识符契约应与 Agent 初始化文档对齐。 |
| `holon agent repair` | `<AGENT_ID>` | none | 美化 JSON `AgentDetail` | `experimental` | 重试未完成的创建后引导步骤，而不重建 Agent。 |
| `holon agent deletion-repair` | `[<AGENT_ID>]` | `--apply`；`--expected-incarnation <N>`；`--deletion-id <JOB>`；`--observed-phase <fence\|quiesce\|ingress\|scheduler\|workspace\|archive\|index\|home\|finalize>`；`--identity-revision <N>`；`--job-revision <N>`；`--evidence-revision <N>`；`--evidence-hash <HASH>`；`--confirmation-token <TOKEN>`；`--all-stopped`；`--reason-filter <SUBSTR>` | 美化 JSON `AgentDeletionRepairResponse` 或批量检查/应用报告 | `experimental` | 默认执行只读检查（`GET /api/control/agents/:id/deletion/repair`）。`--apply` 需要完整证据快照与确认令牌，在不恢复 `Active` 的前提下重新接续安全清理；遇到 `stale_repair_evidence` 或 `deletion_repair_blocked` 时 fail-closed，并幂等重放。`--all-stopped` 检查所有 `needs_attention` 与 `quarantined` 作业（可用 `--reason-filter` 过滤），返回绑定快照的 `batch_deletion_repair` 令牌，并在各自独立的短事务中应用每个可修复条目。 |
| `holon agent start` | 可选 `[AGENT_ID]` | none | JSON 生命周期控制响应 | `stable` 候选 | 已废弃 `control start` 的替代。 |
| `holon agent stop` | 可选 `[AGENT_ID]` | none | JSON 生命周期控制响应 | `stable` 候选 | 已废弃 `control stop` 的替代。 |
| `holon agent abort` | 可选 `[AGENT_ID]` | none | 美化 JSON 控制平面响应 | `stable` 候选 | 已废弃 `control abort` 的替代；与 start/stop 共用生命周期 JSON 输出路径。 |
| `holon agent delete` | `<AGENT_ID>` | `-y`/`--yes`；`--dry-run`；`--force`；`--reason <REASON>`；`--confirmation-token <TOKEN>`；`--no-archive`；`--from-policy-version <V>`；`--target-policy-version <V>`；`--expected-incarnation <N>`；`--cascade-supervised-children`（别名 `--cascade-private-children`）；`--archive`；`--wait`；`--timeout <SECS>`；`--resolve <abandon\|quarantine-worktree\|resume-workspace\|retain-conflicting-root\|reverify-workspace\|migrate-handoff-policy\|retry-archive\|retry-quarantined>`；`--deletion-id <JOB>`；`--execution-root-id <ID>`；`--json` | 人类摘要或 JSON 删除作业状态/预览 | `stable` 候选 | 调度持久化删除，运行只读预览（`--dry-run`），对任意非默认 Agent 执行控制面 `--force` 删除，或解决停在 `needs_attention` 或 `quarantined` 的删除（包括使用 `--expected-incarnation` 与 `--deletion-id` 执行 `retry-quarantined`）。`--resolve abandon` 仅在不可逆清理边界之前有效；清理越过 `index` 或在 `index` 期间观察到私有历史清除证明后，会以 `irreversible_cleanup_started` 拒绝（请改用 `retry-quarantined` 或 `holon agent deletion-repair`）。`--force` 会在原 `deletion_id` 上接管已停止或卡住的作业并记录 `force_delete_takeover`，但仍会拒绝策略不同的运行中作业和已停止且启用归档的归档作业；非交互 `--force --yes` 需要 `--expected-incarnation`。父监管子 Agent 默认走共享代际围栏准入；显式传入 `--expected-incarnation` 时会拒绝过期 incarnation，且（未加 `--force` 时）不能与 `--cascade-supervised-children` 或 `--archive` 组合使用。 |
| `holon agent deletions` | 无 | `--status <needs-attention\|quarantined>` 默认 `needs-attention`；`--deletion-id <JOB>`；`--resources`；`--include-incomplete`；`--execution-root-id <ROOT>`；`--incarnation <N>`；`--retry-root <ROOT>`；`--expected-version <VERSION>`；`--json` | 人类摘要或 JSON 删除列表、持久化记录或资源列表/重试结果 | `experimental` | 列出停在 `needs_attention`（默认）或 `quarantined` 的删除作业，查看某条持久化删除记录（`--deletion-id`），或查看/重试外部资源（`--resources`；`--include-incomplete` 在身份删除完成前保持严格只读）。 |
| `holon agent model get` | 可选 `[AGENT_ID]` | none | JSON 模型覆盖/状态片段 | `stable` 候选 | 从 agent 状态读取 `summary.model`。 |
| `holon agent model set` | `<MODEL> [AGENT_ID]` | none | JSON 模型覆盖响应 | `stable` 候选 | 位置参数 `AGENT_ID` 已测试。 |
| `holon agent model clear` | 可选 `[AGENT_ID]` | none | JSON 模型覆盖响应 | `stable` 候选 | 应与 set/get 共享契约。 |
| `holon agent acp-model get` | 可选 `[AGENT_ID]` | 无 | JSON `AcpModelView` | `experimental` | 从 agent 状态读取当前 ACP 模型、思考级别、覆盖与可选值。 |
| `holon agent acp-model set` | 可选 `[AGENT_ID]` | `--model <MODEL>`；`--thinking-level <LEVEL>` | JSON `{ "ok": true, "agent_id": ... }` | `experimental` | 保存 Agent 级 ACP 模型和/或思考级别覆盖（至少需要一个参数）。 |
| `holon agent acp-model clear` | 可选 `[AGENT_ID]` | `--target <all\|model\|thinking-level>` 默认 `model` | JSON `{ "ok": true, "agent_id": ... }` | `experimental` | 清除选定的 Agent 级 ACP 覆盖，回退到 profile 或 harness 默认值。 |
| `holon agent acp-model refresh` | 可选 `[AGENT_ID]` | 无 | JSON `{ "ok": true, "agent_id": ..., "profile": ..., "choices": ..., "thinking_choices": ... }` | `experimental` | 在隔离的只读进程中探测已配置的 ACP harness profile，刷新缓存的模型与思考级别可选值，不激活 Agent。 |
| `holon agent send` | `<TARGET_AGENT_ID> [MESSAGE]` | `--stdin`；`--from <AGENT_ID>`；`--forward`；`--reply-context-id <ID>`；`--correlation-id <ID>`；`--idempotency-key <KEY>`；`--output auto\|json\|text` | `AgentMessageDeliveryReceipt` JSON 或摘要文本 | `experimental` | 对齐 `SendAgentMessage`；保留发送方 Agent 身份与继承权限，不提权为 Operator。本地非 Agent 模式下必须显式传入 `--from`；在非本地 profile 上对已有 Agent 发送可省略该参数，走绑定调用方主体的跨节点消息，此时显式 `--from` 只命名发送方，远端主体仍单独绑定。 |
| `holon agent invoke` | `[MESSAGE]` | `--stdin`；`--from <AGENT_ID>`；`--agent <AGENT_ID>` \| `--new-subagent`；`--reply-timeout-ms <MS>`；`--template <TEMPLATE>`；`--name <NAME>`；`--workspace-mode inherit\|worktree`；`--model <SPEC>`；`--driver native\|acp`；`--acp-profile <PROFILE>`；`--acp-role <ROLE>`；`--acp-model <MODEL>`；`--output auto\|json\|text` | `AgentInvocationReceipt` JSON 或摘要文本；未带 `--from` 的绑定主体跨节点调用返回 `RemoteMessageReceipt` JSON 或摘要文本 | `experimental` | 对齐 `InvokeAgent`；`--agent` 与 `--new-subagent` 互斥。本地非 Agent 模式下必须显式传入 `--from`；在非本地 profile 上调用已有 Agent 时可省略该参数，此时以远端 profile 的已认证主体执行，返回携带 `invocation_id` 的 `RemoteMessageReceipt`（可用 `holon agent invocation` 查询），而不是任务句柄。Agent 间调用返回可查询的 `task_handle.task_id`；在非本地 profile 下 `--new-subagent` 仍必须显式传入 `--from`。 |
| `holon agent invocation` | `<INVOCATION_ID>` | `--wait-ms <MS>`（默认 `0`）；`--output auto\|json\|text` | `RemoteInvocation` JSON 或摘要文本 | `experimental` | 在同一非本地 profile 上查询跨节点调用（`GET /api/control/remote-invocations/:id`）；`--wait-ms` 会在已认证主体下按等待预算轮询，直到状态不再是 `pending`。 |
| `holon agent enqueue` | `[TEXT]` | `--stdin`；`--agent <AGENT_ID>`；`--priority interject\|next\|normal\|background`；`--output auto\|json\|text` | `EnqueueResult` JSON 或摘要文本 | `experimental` | 对齐 `Enqueue`；写入 `InternalFollowup` 并遵循 `for_self_enqueue()` 权限上限、当前活跃 `work_item_id` 与控制面溯源（不用于跨 Agent 消息）。 |
| `holon control` | `<start\|stop\|abort>` | `--agent <AGENT>`；`--json` | 美化 JSON 生命周期响应 | `deprecated` | 使用 `holon agent start|stop|abort [agent-id]`。 |

已废弃的 `holon control` 兼容性记录在
[CLI 稳定性策略](/zh-CN/reference/cli-stability-policy.md)。
新自动化应使用 `holon agent ...` 生命周期命令。

`holon agent status` 与 `holon agent get` 的 `--detail full` 已进入 #5336
弃用窗口：JSON 输出不变，stderr 警告指向替代查询，仅在允许破坏 CLI 兼容的
版本中移除。见 [Full status 弃用](./full-status-deprecation.md)。

### Skills

技能管理分为库操作和 Agent 启用两部分：

| 命令 | 参数 | 选项 | 输出 | 初始稳定性 | 备注 |
|---|---|---|---|---:|---|
| `holon skills catalog` | none | none | JSON catalog 响应 | `experimental` | 列出本地 Skill Library 中的所有技能。 |
| `holon skills refresh` | none | none | JSON catalog 响应 | `experimental` | 重新扫描本地技能根目录以刷新运行时 catalog。不与锁文件对账，也不拉取远程更新。 |
| `holon skills add` | `<SOURCE>` | `--remote`；`--skill <SKILL>`；`--copy` | 美化 JSON 控制平面响应 | `experimental` | 向本地 Skill Library 添加技能。本地路径为目录时相对 cwd 解析。 |
| `holon skills remove` | `<NAME>` | none | 美化 JSON 控制平面响应 | `experimental` | 从本地 Skill Library 移除技能。 |
| `holon skills check` | `[NAME]` | none | 美化 JSON 控制平面响应 | `experimental` | 对照 `.skill-lock.json` 检查 Skill Library 一致性。 |
| `holon skills reconcile` | `[NAME]` | none | 美化 JSON 控制平面响应 | `experimental` | 将库条目与锁文件对账。 |
| `holon skills list` | none | `--agent <AGENT>` | JSON agent 技能响应 | `experimental` | 列出某 agent 已启用/生效的技能。 |
| `holon skills enable` | `<NAME>` | `--agent <AGENT>`；`--copy` | 美化 JSON 控制平面响应 | `experimental` | 为 agent 启用本地已知技能。 |
| `holon skills disable` | `<NAME>` | `--agent <AGENT>` | 美化 JSON 控制平面响应 | `experimental` | 卸载 agent 本地安装的技能。仅由 workspace 或用户库提供时返回非零退出码（`409 skill_not_agent_installed`）且不修改文件；卸载后若仍有其他来源提供同名技能则提示剩余有效来源。 |
| `holon skills install` | `<NAME_OR_PATH>` | `--remote`；`--skill <SKILL>`；`--copy`；`--agent <AGENT>` | 美化 JSON 控制平面响应 | `deprecated` | 兼容别名。库操作用 `skills add`，agent 用 `skills enable`。 |
| `holon skills uninstall` | `<NAME>` | `--agent <AGENT>` | 美化 JSON 控制平面响应 | `deprecated` | `skills disable` 的兼容别名（仅处理 agent 本地安装）。库操作用 `skills remove`，agent 用 `skills disable`。 |

### 一次性与 solve 工作流

| 命令 | 参数 | 选项 | 输出 | 初始稳定性 | 备注 |
|---|---|---|---|---:|---|
| `holon run` | `<TEXT>` | `--authority-class <AUTHORITY_CLASS>` 默认 `operator-instruction`；`--json`；`--agent <AGENT>`；`--create-agent`；`--template <TEMPLATE>`；`--max-turns <N>`；`--no-wait-for-tasks`；`--home <HOME>`；`--workspace-root <PATH>`；`--cwd <PATH>` | 默认人类 `render_text()`；带 `--json` 时为美化 JSON | 命令形态为 `stable` 候选；输出为 `experimental` | 核心用户入口。JSON 响应形态应在给出稳定自动化指引前锁定。 |
| `holon solve` | `<REF>` | `--repo <REPO>`；`--base <BASE>`；`--goal <GOAL>`；`--role <ROLE>`；`--agent <AGENT>`；`--template <TEMPLATE>`；`--model <MODEL>`；`--max-turns <N>`；`--authority-class <AUTHORITY_CLASS>` 默认 `operator-instruction`；`--json`；`--home <HOME>`；`--workspace <PATH>`；`--workspace-root <PATH>`；`--cwd <PATH>`；`--input <INPUT>`；`--output <OUTPUT>` | 默认人类 `render_text()`；带 `--json` 时为美化 JSON | `experimental` | GitHub/任务工作流接口。`--workspace` 与 `--workspace-root` 目前被合并。 |

### Workspace

| 命令 | 参数 | 选项 | 输出 | 初始稳定性 | 备注 |
|---|---|---|---|---:|---|
| `holon workspace status` | 无 | `--agent <AGENT>`；`--output auto\|json\|text` | JSON `WorkspaceStateResult` 或人类文本 | `experimental` | 复刻 `GetWorkspaceState`，走 `GET /api/control/agents/{agent_id}/workspace/state`。 |
| `holon workspace switch` | 无 | `--agent <AGENT>`；`--workspace-id <ID>` / `--execution-root-id <ID>` / `--path <DIR>` 恰好选一；`--cwd <DIR>`；`--output auto\|json\|text` | JSON `SwitchWorkspaceResult` 或人类文本 | `experimental` | 复刻 `SwitchWorkspace`，走 `POST /api/control/agents/{agent_id}/workspace/switch`。 |
| `holon workspace worktree list` | 无 | `--agent <AGENT>`；`--output auto\|json\|text` | JSON `{agent_id, summary}` 或摘要文本 | `experimental` | 读取 `GET /api/agents/{agent_id}/worktree-summary`。 |
| `holon workspace worktree create` | 无 | `--agent <AGENT>`；`--workspace-id <ID>`；`--branch <NAME>`；`--base-ref <REF>`；`--label <LABEL>`；`--path <DIR>`；`--no-activate`；`--on-existing reuse\|error`；`--output auto\|json\|text` | JSON `CreateWorktreeResult` 或人类文本 | `experimental` | 复刻 `CreateWorktree`，走 `POST /api/control/agents/{agent_id}/worktrees`；默认激活。 |
| `holon workspace worktree remove` | 无 | `--agent <AGENT>`；`--execution-root-id <ID>` / `--path <DIR>` 恰好选一；`--return-to <ID\|PATH>`；`--branch-policy keep\|delete-if-merged`；`--merged-into <REF>`；`--output auto\|json\|text` | JSON `RemoveWorktreeResult` 或人类文本 | `experimental` | 复刻 `RemoveWorktree`，走 `POST /api/control/agents/{agent_id}/worktrees/remove`；保护语义不变。 |
| `holon workspace attach` | `<PATH>` | `--agent <AGENT>` | JSON attach 响应 | `stable` 候选 | Workspace 身份/投影契约是运行时稳定性的核心。 |
| `holon workspace list` | 无 | `--agent <AGENT>` 或 `--all` | JSON 工作区清单 | `stable` 候选 | 默认列出当前调用方 Agent 的绑定；operator 模式下须显式选择视图。 |
| `holon workspace repair` | `<PATH>` | 无 | JSON `WorkspaceRepairResponse` | `experimental` | 修复一条现有登记；相对路径以 CLI 的工作目录为准。不绑定或切换工作区。`blocked` 会输出诊断并以退出码 1 结束。 |
| `holon workspace exit` | none | `--agent <AGENT>` | JSON exit 响应 | `stable` 候选 | 应与 workspace 绑定 RFC 对齐。 |
| `holon workspace detach` | `<WORKSPACE_ID>` | `--agent <AGENT>` | JSON detach 响应 | `stable` 候选 | `WORKSPACE_ID` 的稳定性属于 API/运行时清册。 |

### TUI

| 命令 | 参数 | 选项 | 输出 | 初始稳定性 | 备注 |
|---|---|---|---|---:|---|
| `holon tui` | none | `--no-alt-screen`；`--connect <URL>`；`--token <TOKEN>`；`--token-file <PATH>`；`--token-profile <PROFILE>` | 交互式终端 UI | `experimental` | `--connect` 要求且仅要求一个令牌来源。TUI 不是主要的稳定运行时契约。 |

### 调试工具

| 命令 | 参数 | 选项 | 输出 | 初始稳定性 | 备注 |
|---|---|---|---|---:|---|
| `holon debug prompt` | `<TEXT>` | `--agent <AGENT>`；`--authority-class <AUTHORITY_CLASS>` 默认 `operator-instruction` | 人类 prompt dump | `internal` | 仅用于调试的 prompt 检查。 |
| `holon debug latency` | none | `--agent <AGENT>`；`--limit <LIMIT>` 默认 `10`；`--events-limit <EVENTS_LIMIT>` 默认 `5000` | 人类延迟报告 | `internal` | 有用的诊断；措辞不应作为机器契约。 |
| `holon debug scheduler-fixture` | none | `--agent <AGENT>`；必填 `--output <OUTPUT>` | 写出 JSON/JSONL fixture 文件；打印导出摘要 | `internal` | Fixture 文件形态对测试可能有用，但若稳定化应单独记录。 |
| `holon debug scheduler-recovery` | none | `--agent <AGENT>`；`--json`；`--apply`；`--no-backup`（要求 `--apply`） | 只读的规范化恢复诊断；可选的类型化 apply 结果 | `internal` | 默认只读。它是当前二进制中唯一允许打开紧邻的上一版 scheduler schema 而不迁移的命令，因此被阻塞的清理迁移仍可恢复。`--json` 输出 `{ "report": ..., "apply": null | { "changed": ..., "backup_path": ..., "backup_policy": ..., "backup_created": ... } }`。`--apply` 要求守护进程已停止，并默认创建经过校验的 SQLite 备份。显式 `--no-backup` 仅跳过该备份；类型化 source fence、恢复命令和审计证据仍然必需。 |

## CLI 触及的环境与配置输入

这不是完整的配置清册；它只列出在调用命令时明显影响 CLI 行为的环境变量。

| 输入 | 使用方 | 当前行为 | 初始稳定性 |
|---|---|---|---:|
| `HOLON_HOME` | 配置/凭据与运行时配置加载 | 选择 Holon home/配置/凭据路径。 | `stable` 候选 |
| `HOLON_HTTP_ADDR` | 运行时/控制平面命令 | 在加载 `AppConfig` 时选择本地控制平面 HTTP 地址。 | `stable` 候选 |
| `PORT` | `serve`、daemon 启动解析 | 容器平台约定：无显式 CLI/`HOLON_HTTP_ADDR` 时按 `0.0.0.0:$PORT` 监听；高于 profile 继承。 | `experimental` |
| `HOLON_CALLBACK_BASE_URL` | `serve`、运行时配置 | 设置回调 base URL 默认值。 | `experimental` |
| `HOLON_SOCKET_PATH` | daemon/serve | 选择本地控制 socket 路径。 | `experimental` |
| `HOLON_WORKSPACE_DIR` | 运行时命令 | 设置默认 workspace 目录。 | `experimental` |
| `HOLON_AGENT_ID` | 带可选 `--agent` / `[AGENT_ID]` 的命令 | 设置默认 agent id。 | `stable` 候选 |
| `HOLON_CONTROL_TOKEN` | `serve`、daemon、控制平面客户端配置 | 提供 bearer token/控制认证。 | `stable` 候选 |
| `HOLON_CONTROL_AUTH_MODE` | 控制平面配置 | 解析 `auto`、`required` 或 `disabled`。 | `experimental` |
| `HOLON_MODEL` | `run`、`solve`、provider 配置 | 设置默认模型；`solve --model` 会为该进程写入此环境变量。 | `stable` 候选 |
| Provider API-key 环境变量 | 由 provider 支撑的命令 | 例如 `OPENAI_API_KEY`、`ANTHROPIC_AUTH_TOKEN`，以及配置的自定义环境变量名。 | 已记录的 provider 环境变量为 `stable` 候选 |
| `RUST_LOG` 与 tracing 环境过滤器 | 所有命令 | 控制输出到 stderr 的 tracing。 | `internal` |

## 输出契约缺口

1. **面向脚本的命令现在共用规范化的 stdout 路径。** 剩余的输出工作是给每个响应形态指定 schema 归属和稳定性级别。
2. **退出码现在有基线进程契约。** 见
   [CLI 退出码](/zh-CN/reference/cli-exit-codes.md)。把特定命令的业务状态提升为非零退出仍是有意选择加入的，必须逐命令记录。
3. **机器可读输出需要 schema 归属。** CLI JSON 常镜像控制平面/运行时结构体。API 清册应决定哪些字段是稳定的、诊断的或内部的。
4. **人类输出与运维摘要混在一起。** `serve`、`run`、`solve` 和 debug 命令应明确说明其 stdout 是否脚本安全。
5. **已废弃的 `control` 仍可达。** 在记录移除计划前应保持兼容。
6. **帮助快照是手工的。** `docs/website/reference/cli.md` 声称由 `holon --help` 重新生成，但仓库中没有生成器或快照测试。

## 跟踪 issue

Milestone 8 的初始 CLI/API 稳定性后续工作已完成。第 2 阶段工作仍由
[CLI/API Stability Contracts](https://github.com/holon-run/holon/milestone/8)
里程碑通过
[#1444](https://github.com/holon-run/holon/issues/1444) 跟踪：

| 优先级 | Issue | 范围 |
|---:|---|---|
| 1 | [#1437](https://github.com/holon-run/holon/issues/1437) | 在 Milestone 8 完成后刷新 API/CLI 契约清册。 |
| 1 | [#1442](https://github.com/holon-run/holon/issues/1442) | 为稳定命令添加 JSON 输出 schema 和 golden 测试。 |
| 2 | [#1438](https://github.com/holon-run/holon/issues/1438) | 将 OpenAPI 基线迁移到 `aide` 路由/类型元数据。 |
| 2 | [#1439](https://github.com/holon-run/holon/issues/1439) | 为稳定读模型收紧 OpenAPI DTO schema。 |
| 2 | [#1440](https://github.com/holon-run/holon/issues/1440) | 添加 WorkItem 变更 HTTP 生命周期端点。 |
| 2 | [#1441](https://github.com/holon-run/holon/issues/1441) | 添加 Timer 取消生命周期端点。 |
| 3 | [#1443](https://github.com/holon-run/holon/issues/1443) | 定义稳定的面向操作者事件负载子集。 |

## 建议的下一批契约测试

| 优先级 | 测试 | 目的 |
|---:|---|---|
| 1 | 归一化空白后的 Clap 命令树/帮助快照 | 检测意外的命令/标志漂移。 |
| 1 | 针对稳定候选位置参数和别名的解析测试 | 锁定高价值 CLI 形态，而不过度快照措辞。 |
| 1 | 用假 provider 或 fixture 对 `run`/`solve` 做 `--json` 冒烟测试 | 确认机器可读模式仍可解析。 |
| 2 | `get`、`set`、`unset`、`schema`、provider remove、credential list/remove 的配置命令 golden JSON | 锁定离线脚本接口。 |
| 2 | daemon/status/log JSON 形态测试 | 锁定本地运维接口。 |
| 2 | 更多缺失令牌和命令特定业务状态的错误行为测试 | 在命令把领域失败提升为进程失败处扩展基线退出码契约。 |
| 3 | 规范或记录原始 HTTP-body 命令（`task`、`timer`、`agent create/abort`、skills add/remove/enable/disable） | 减少输出契约漂移。 |

## 后续清册范围

本 CLI 清册评审通过后，按以下顺序继续：

1. 稳定候选命令的 CLI JSON 输出 schema
   （[#1442](https://github.com/holon-run/holon/issues/1442)）。
2. CLI task/work-item/timer 命令使用的控制平面 DTO schema
   （[#1439](https://github.com/holon-run/holon/issues/1439)）。
3. tail、transcript、replay 和 SSE 使用的运行时事件负载子集
   （[#1443](https://github.com/holon-run/holon/issues/1443)）。
4. Rust crate 公开 API，如果它打算供外部使用。
