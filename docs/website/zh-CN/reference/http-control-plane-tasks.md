---
title: "HTTP：任务、工作项与定时器"
summary: 管理命令任务、持久工作项与 Agent 定时器的 HTTP 端点。
order: 20.3
---

# HTTP：任务、工作项与定时器

创建命令任务、发送输入、查看进度或停止任务，跨轮次跟踪持久工作项，以及创建、编辑、暂停、恢复或取消 Agent 定时器。

返回 [HTTP 控制平面](./http-control-plane.md) 查看认证方式、入口信任边界与发现端点。

## 命令任务

**`GET /api/agents/:id/tasks`** — 活跃任务

返回带状态、类型和计时元数据的活跃及近期任务。

**`GET /api/agents/:id/tasks/:task_id`** — 任务状态

返回某个受管任务的结构化任务生命周期快照。

**`GET /api/agents/:id/tasks/:task_id/output`** — 任务输出

返回有界的任务输出结果。查询参数：

| 参数 | 说明 |
|-------|-------------|
| `block` | 是否在返回前等待输出/完成 |
| `timeout_ms` | `block=true` 时可选的、有界的等待时长 |

**`POST /api/control/agents/:id/tasks`** — 创建命令任务

为该 agent 启动一个后台命令任务。

```json
{
  "summary": "Build project",
  "cmd": "cargo build",
  "workdir": null,
  "shell": null,
  "login": false
}
```

**`POST /api/control/agents/:id/tasks/:task_id/input`** — 发送任务输入

以可信 operator 权威向受管任务投递文本输入。命令任务在创建时启用了交互输入的情况下
接收 stdin 或 TTY 文本；受监督的子 agent 任务接收一条后续输入。

```json
{ "text": "continue\n", "authority_class": "operator_instruction" }
```

**`POST /api/control/agents/:id/tasks/:task_id/stop`** — 停止任务

为受管任务请求取消，并返回结构化的任务停止回执。

```json
{ "authority_class": "operator_instruction" }
```

## 工作项

**`POST /api/control/agents/:id/work-items`** — 创建工作项

为该 agent 创建一个持久工作项。

```json
{
  "objective": "Fix the build",
  "authority_class": "operator_instruction"
}
```

**`POST /api/control/agents/:id/work-items/:work_item_id/pick`** — 选定工作项

把一个已有的打开工作项设为该 agent 的当前焦点。响应会返回先前焦点、当前焦点、
当前工作项 id 以及记录下来的焦点转换。

```json
{ "reason": "external scheduler selected next work", "authority_class": "integration_signal" }
```

**`PATCH /api/control/agents/:id/work-items/:work_item_id`** — 更新工作项

修改一个或多个 WorkItem 字段。空更新会被拒绝。`blocked_by` 仅作说明备注
（字符串设置说明，`null` 清除，省略则保持不变），不会暂停或恢复调度。传入
`recheck_after`（包括 `null`）会被 `400 Bad Request` 拒绝；请改用带 `recheck_after_ms` 的 `WaitFor`。

```json
{
  "objective": "Fix the build and update docs",
  "plan_status": "ready",
  "todo_list": [{ "text": "Run cargo check", "state": "completed" }],
  "blocked_by": "waiting for CI",
  "authority_class": "operator_instruction"
}
```

**`POST /api/control/agents/:id/work-items/:work_item_id/complete`** — 完成工作项

对于一个打开的工作项，原子性地把所提供的报告持久化为规范结果简报，绑定完成意图，
应用完成调度的副作用，并返回处于 `completed` 状态的 `WorkItemRecord`。同一端点也会
终结一个已有的旧版 `completing` 记录。空报告、取消、未完成关闭和删除都刻意不在该
生命周期接口的范围内。

```json
{
  "report_text": "Build fixed and all checks passed.",
  "authority_class": "operator_instruction"
}
```

## 定时器

**`GET /api/agents/:id/timers`** — 近期 timer

返回近期 timer 记录。

**`GET /api/agents/:id/timers/:timer_id`** — Timer 详情

按 id 返回单个 timer 记录；当目标 agent 下找不到该 timer 时，返回共享的错误信封。

**`POST /api/control/agents/:id/timers`** — 创建 timer

创建一个会向 agent 投递 `TimerTick` 的 timer。

```json
{
  "duration_ms": 60000,
  "interval_ms": null,
  "title": "心跳",
  "instruction": "reminder",
  "authority_class": "operator_instruction"
}
```

`summary` 仍作为 `instruction` 的旧别名被接受（切勿同时发送两者）。

**`PATCH /api/control/agents/:id/timers/:timer_id`** — 编辑定时器标题或触发指令

对活跃或已暂停的定时器局部更新 `title` 与/或 `instruction`（兼容旧别名 `summary`；传 `null` 清除），
不改变调度计划，也不影响已入队的唤醒。

**`POST /api/control/agents/:id/timers/:timer_id/pause`** — 暂停 timer

暂停活跃 timer 并返回更新后的 `TimerRecord`（`status: "paused"`、`next_fire_at: null`，非日历 timer 会把剩余延迟冻结在 `paused_remaining_ms`）。对已暂停的 timer 调用幂等；找不到 timer 返回 `404`；已完成或已取消的 timer 返回 `409 Conflict`。暂停不会撤回已入队或已领取的唤醒。

**`POST /api/control/agents/:id/timers/:timer_id/resume`** — 恢复 timer

恢复已暂停 timer 并返回更新后的 `TimerRecord`（`status: "active"`）。日历 timer 会选取恢复时刻之后的下一个有效匹配时间，相对/间隔 timer 则按 `paused_remaining_ms` 继续倒计时；暂停期间错过的触发不会补跑。对已活跃的 timer 调用幂等；已完成或已取消的 timer 返回 `409 Conflict`。

**`POST /api/control/agents/:id/timers/:timer_id/cancel`** — 取消 timer

取消一个活跃或已暂停的 timer 并返回更新后的 `TimerRecord`。对已取消的 timer，取消是幂等的。
找不到 timer 时返回共享的 404 错误信封；已完成的 timer 返回共享的 400 生命周期错误，
因为它已经触发过。取消会立即更新 timer 列表/详情投影，并发出 `timer_cancelled`。

```json
{ "authority_class": "operator_instruction" }
```
