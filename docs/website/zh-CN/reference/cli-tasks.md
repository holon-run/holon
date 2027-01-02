---
title: "CLI：任务、队列与定时器"
summary: 管理 Agent 队列、后台任务、WorkItem、定时器与多轮运行的 CLI 命令。
order: 10.2
---

# CLI：任务、队列与定时器

管理 Agent 队列、后台任务、WorkItem、定时器与多轮运行的 CLI 命令。

返回 [CLI 参考](./cli.md) 查看命令树。

## 队列管理

检查并管理目标 Agent 的待处理队列条目、已结算处置记录与死信。所有
`holon queue` 子命令都要求 `--agent <AGENT_ID>`（远程 profile 上拒绝
`--agent self`），并以 JSON 输出。

```bash
holon queue messages --agent worker
holon queue messages --agent worker --priority normal --origin-kind webhook --limit 20
holon queue inspect <MESSAGE_ID> --agent worker
holon queue promote <MESSAGE_ID> --agent worker
holon queue inject <MESSAGE_ID> --agent worker --expected-turn-id <TURN_ID>
holon queue discard <MESSAGE_ID> --agent worker --reason "superseded"
holon queue discard <MESSAGE_ID> --agent worker --reason "operator cancelled" --confirm
holon queue dispositions --agent worker --disposition dead-lettered --limit 20
holon queue dead-letter ack <MESSAGE_ID> --agent worker --incarnation 1
```

- `messages --agent <AGENT_ID> [--priority interject|next|normal|background] [--origin-kind <KIND>] [--created-before <RFC3339>] [--cursor <CURSOR>] [--limit <N>]`：
  通过 `GET /api/agents/{agent_id}/queue/messages` 按派发顺序列出待处理
  队列条目。只返回元数据（优先级、状态、类型、origin 类型、权限类别、
  `waiting_ms`、`position_in_priority`）；绝不返回消息正文。
- `inspect <MESSAGE_ID> --agent <AGENT_ID>`：通过
  `GET /api/agents/{agent_id}/queue/messages/{message_id}` 检查一条待处理
  消息，返回屏障与诊断说明、持久化的派发顺序提示（`message_seq`）、
  `position_in_priority`、待处理的 `injection_request`，以及
  `available_actions`（`promote`、`inject`、`discard`）。
- `promote <MESSAGE_ID> --agent <AGENT_ID>`：通过
  `POST /api/agents/{agent_id}/queue/messages/{message_id}/promote` 持久化
  改写派发顺序提示，把 `normal` 或 `background` 条目移到 `next` 类队首。
  幂等（已在队首时上报 `at_head`），绝不触碰 `interject` 条目
  （`interject_not_promotable`），也绝不打断运行中的回合。
- `inject <MESSAGE_ID> --agent <AGENT_ID> [--expected-turn-id <TURN_ID>]`：
  通过 `POST /api/agents/{agent_id}/queue/messages/{message_id}/inject` 为
  当前打开的回合记录一条持久化的安全点注入请求。该请求由队列准入恰好消费
  一次，且绝不跨回合重定目标；拒绝时使用稳定错误码 `no_active_turn`、
  `turn_changed` 或 `not_injectable`。
- `discard <MESSAGE_ID> --agent <AGENT_ID> --reason <REASON> [--confirm]`：
  通过 `POST /api/agents/{agent_id}/queue/messages/{message_id}/discard`
  丢弃一条未被认领的待处理条目。`--reason` 必填，并记录进不含正文的审计
  轨迹。operator 提交的输入沿用撤回契约（必须 `--confirm`、删除正文、
  冲突时返回 `confirm_required` 或 `already_claimed`）；其他未认领条目
  转入 `dropped`，正文保留供审计。屏障条目以稳定错误码拒绝：
  `timer_wake`（应改为取消对应 timer）、`task_result_barrier` 与
  `recovery_barrier`。
- `dispositions --agent <AGENT_ID> [--disposition degraded|dead-lettered] [--include-acknowledged] [--cursor <CURSOR>] [--limit <N>]`：
  通过 `GET /api/control/agents/{agent_id}/queue/dispositions` 列出已结算
  的降级或死信队列处置记录。
- `dead-letter ack <MESSAGE_ID> --agent <AGENT_ID> --incarnation <N>`：通过
  `POST /api/control/agents/{agent_id}/queue/dead-letters/{message_id}/ack`
  为指定 Agent incarnation 确认一条死信条目。

## 后台任务

```bash
holon task list
holon task list --limit 20 --agent builder
holon task run "Build project" --cmd "cargo build"
holon task status <TASK_ID>
holon task input <TASK_ID> --text "continue\n"
holon task stop <TASK_ID>
```

`holon task list` 列出目标 Agent 最近的 task（`--limit` 默认 `50`，`--agent` 可选），
并打印 JSON。任务生命周期命令默认作用于已配置的默认 Agent（agent 模式下为声明的
调用方）。传入 `--agent <AGENT>` 可以查看或控制属于其他公开 Agent 的任务。所有任务
生命周期命令都会打印对应的 JSON 控制平面或读模型响应。

原 `holon task output` 命令和模型工具 `TaskOutput` 已移除，包括
`block`/`timeout_ms` 轮内短等；不要用 tail 轮询替代。命令日志只从状态响应中
运行时确认的文件路径有界读取，例如：

```bash
dd if="$CONFIRMED_OUTPUT_PATH" bs=1 skip=0 count=8192 status=none
```

变量必须设为精确返回路径，不能从 Agent home 或 task id 拼接。采集可能只保留
头尾并在终态重写文件；EOF 不等于完成，需要稳定最终日志时先等任务终止。
有界进度观测用 [`holon tail --agent`](./cli-agents.md#agent-输出观测)，不保证任务独占输出。
底层 HTTP task-output 路由与运行时 capture/result 服务继续保留。

## WorkItem

```bash
holon work-item list
holon work-item list --filter open --limit 10 --agent planner
holon work-item list --filter runnable --output json
holon work-item get <WORK_ITEM_ID>
holon work-item get <WORK_ITEM_ID> --agent planner
holon work-item create "Triage failing CI"
holon work-item pick <WORK_ITEM_ID> --reason "unblock release"
holon work-item complete <WORK_ITEM_ID>
```

`list` 和 `get` 为只读。`holon work-item list` 查询
`/agents/:agent_id/work-items?limit=<N>&filter=<FILTER>&format=result`
（`--limit` 默认 `50`），返回工具形状的结果对象（`work_items` 以及 `context`、
`filter`、`returned`、`total_matching` 与 `limit`）。传入 `--filter <FILTER>` 缩小结果
范围（`all`、`current`、`open`、`completing`、`completed`、`queued`、`yielded`、
`blocked`、`waiting_for_operator` 或 `runnable`；默认 `all`），以及
`--output <auto|json|text>`（默认 `auto`）：`auto` 在终端打印 `id<TAB>objective`
行，其他情况打印美化 JSON；`text` 始终打印这些行，`json` 始终打印 JSON。
`holon work-item get` 打印 `/agents/:agent_id/work-items/:work_item_id` 返回的
`WorkItemRecord` JSON。`create`、`update`、`pick` 和 `complete` 子命令会修改
WorkItem 状态，并返回对应的控制平面响应。

## 定时器

```bash
holon timer create --after-ms 60000 --title "心跳" --instruction "执行心跳检查"
holon timer create --at 2026-12-23T15:30:00Z --reason "跟进部署结果"
holon timer list
holon timer get <TIMER_ID>
holon timer pause <TIMER_ID>
holon timer resume <TIMER_ID>
holon timer edit <TIMER_ID> --title "心跳（已更新）"
holon timer cancel <TIMER_ID>
```

`holon timer` 用于管理 Agent 的延时、绝对时间或周期性定时器。定时器命令遵循与其他
命令一致的 peer 控制平面路由：代理模式之外未指定 `--agent <AGENT>` 时使用配置的默认
Agent；代理模式下省略 `--agent` 会指向声明的调用方，显式 `--agent <AGENT>` 则指向
该 Agent，且不改变调用方来源。
`holon timer get <TIMER_ID> [--agent <AGENT>] [--output auto|json|text]` 通过
`/agents/:agent_id/timers/:timer_id` 读取单个定时器，并返回与该 HTTP 路由一致的
`TimerRecord` JSON（`--output auto` 在非 TTY 或 Agent 模式下输出紧凑 JSON，否则输出
人类可读文本）。定时器不存在时以退出码 `1` 结束：JSON 输出模式（含 `--output auto`
选择 JSON 时）在 stderr 输出结构化 `timer_not_found` 错误，而 `--output text` 与
TTY 下的 `auto` 在 stderr 输出人类可读错误；畸形调用方上下文会在发送任何请求前
fail-closed，并在 JSON 模式下输出 `invalid_caller_context`。

在 `holon timer create` 上，需提供一种调度：`--after-ms <MS>`（别名
`--duration-ms`）、`--at <RFC3339>`，或 `--calendar-expression <CRON>` 与
`--timezone <TZ>`。`--at` 按 UTC 或显式偏移的 RFC3339 时间戳安排一次性定时器，时间
必须位于未来。它不能与其他调度参数（`--after-ms`、`--every-ms` 或
`--calendar-expression`）或 `--timezone` 同时使用。固定间隔定时器使用
`--every-ms <MS>`，也可用 `--interval-ms`。`--title` 设置可选展示标签，
`--instruction`（别名 `--reason`；`--summary` 仍为旧别名）设置定时器触发时投递的
提示词。代理模式下创建的定时器使用调用方继承的权限，而不是假定为操作者权限；声明
缺失或畸形时会在发送请求前失败。旧式 `holon timer --after-ms <MS>` 写法仍可用，
但不接受 `--at`、`--title`、`--instruction`，也不接受 `create` 的别名
（`--duration-ms`、`--interval-ms`、`--reason`）。

`edit` 支持通过 `--title` / `--clear-title` 与 `--instruction` /
`--clear-instruction` 就地修改内容，不影响调度周期或已入队的唤醒。

与 `cancel` 一样，`pause` 和 `resume` 会将更新后的 `TimerRecord` 打印为 JSON。
`pause` 会将状态设为 `paused` 并清空 `next_fire_at`；`resume` 会将状态恢复为
`active` 并重新设置 `next_fire_at`。对已暂停的定时器重复执行 `pause` 会保留
冻结的剩余延迟；对活跃定时器重复执行 `resume` 会保留原有调度。对已取消或已完成
的定时器执行这两个命令会返回冲突并以非零状态退出。

## 多轮任务

```bash
holon run --max-turns 5 "Write a Rust function with tests"
holon run --workspace-root /path/to/project "Analyze this codebase"
holon run --agent builder --workspace-root /path/to/project "Fix build errors"
```
