---
title: "HTTP: Tasks, work items, and timers"
summary: HTTP endpoints for command tasks, durable work items, and agent timers.
order: 20.3
---

# HTTP: Tasks, work items, and timers

Create, feed input to, inspect, and stop command tasks, track durable work items across turns, and create, edit, pause, resume, or cancel agent timers.

See [HTTP control plane](./http-control-plane.md) for authentication, ingress trust boundaries, and discovery endpoints.

## Command tasks

**`GET /api/agents/:id/tasks`** — Active tasks

Returns active and recent tasks with status, kind, and timing metadata.

**`GET /api/agents/:id/tasks/:task_id`** — Task status

Returns the structured task lifecycle snapshot for one managed task.

**`GET /api/agents/:id/tasks/:task_id/output`** — Task output

Returns a bounded task output result. Query parameters:

| Param | Description |
|-------|-------------|
| `block` | Whether to wait for output/completion before returning |
| `timeout_ms` | Optional bounded wait duration when `block=true` |

**`POST /api/control/agents/:id/tasks`** — Create command task

Starts a background command task for the agent.

```json
{
  "summary": "Build project",
  "cmd": "cargo build",
  "workdir": null,
  "shell": null,
  "login": false
}
```

**`POST /api/control/agents/:id/tasks/:task_id/input`** — Send task input

Delivers text input to a managed task using trusted operator authority. Command
tasks receive stdin or TTY text when they were created with interactive input
enabled; supervised child-agent tasks receive a follow-up input.

```json
{ "text": "continue\n", "authority_class": "operator_instruction" }
```

**`POST /api/control/agents/:id/tasks/:task_id/stop`** — Stop task

Requests cancellation for a managed task and returns the structured task stop
receipt.

```json
{ "authority_class": "operator_instruction" }
```

## Work items

**`POST /api/control/agents/:id/work-items`** — Create work item

Creates a durable work item for the agent.

```json
{
  "objective": "Fix the build",
  "authority_class": "operator_instruction"
}
```

**`POST /api/control/agents/:id/work-items/:work_item_id/pick`** — Pick work item

Makes an existing open work item the current focus for the agent. The response
returns the previous focus, current focus, current work item id, and the
recorded focus transition.

```json
{ "reason": "external scheduler selected next work", "authority_class": "integration_signal" }
```

**`PATCH /api/control/agents/:id/work-items/:work_item_id`** — Update work item

Mutates one or more WorkItem fields. Empty updates are rejected. `blocked_by` is
descriptive only (a string sets the note, `null` clears it, and omitting leaves
it unchanged) and does not pause or resume scheduling. Passing `recheck_after`
(including `null`) is rejected with `400 Bad Request`; use `WaitFor` with
`recheck_after_ms` instead.

```json
{
  "objective": "Fix the build and update docs",
  "plan_status": "ready",
  "todo_list": [{ "text": "Run cargo check", "state": "completed" }],
  "blocked_by": "waiting for CI",
  "authority_class": "operator_instruction"
}
```

**`POST /api/control/agents/:id/work-items/:work_item_id/complete`** — Complete work item

For an open work item, atomically persists the supplied report as the canonical
result brief, binds the completion intent, applies completion scheduling side
effects, and returns the `WorkItemRecord` in the `completed` state. The same
endpoint also finalizes an existing legacy `completing` record. Empty reports,
cancel, close-without-completion, and delete are intentionally out of scope for
this lifecycle surface.

```json
{
  "report_text": "Build fixed and all checks passed.",
  "authority_class": "operator_instruction"
}
```

## Timers

**`GET /api/agents/:id/timers`** — Recent timers

Returns recent timer records.

**`GET /api/agents/:id/timers/:timer_id`** — Timer detail

Returns a single timer record by id, or a shared error envelope when the timer
is not found for the target agent.

**`POST /api/control/agents/:id/timers`** — Create timer

Creates a timer that will deliver a `TimerTick` to the agent.

```json
{
  "duration_ms": 60000,
  "interval_ms": null,
  "title": "Heartbeat",
  "instruction": "reminder",
  "authority_class": "operator_instruction"
}
```

`summary` remains accepted as a legacy alias for `instruction` (do not send both).

**`PATCH /api/control/agents/:id/timers/:timer_id`** — Edit timer title or instruction

Partially updates `title` and/or `instruction` (or legacy `summary`; `null` clears)
on an active or paused timer without changing its schedule or wakes already queued.

**`POST /api/control/agents/:id/timers/:timer_id/pause`** — Pause timer

Pauses an active timer and returns the updated `TimerRecord` (`status: "paused"`,
`next_fire_at: null`, and `paused_remaining_ms` frozen for non-calendar timers).
Idempotent for an already-paused timer. Missing timers return `404`; completed
or cancelled timers return `409 Conflict`. Pausing does not stop wakes already
queued or claimed.

**`POST /api/control/agents/:id/timers/:timer_id/resume`** — Resume timer

Resumes a paused timer and returns the updated `TimerRecord` (`status: "active"`).
Calendar timers pick the next valid occurrence after resume time; relative and
interval timers continue from `paused_remaining_ms`. Missed runs are not
replayed. Idempotent for an already-active timer; completed or cancelled timers
return `409 Conflict`.

**`POST /api/control/agents/:id/timers/:timer_id/cancel`** — Cancel timer

Cancels an active or paused timer and returns the updated `TimerRecord`.
Cancellation is idempotent for an already-cancelled timer. A missing timer returns
a shared 404 error envelope; a completed timer returns a shared 400 lifecycle
error because it already fired. Cancellation immediately updates timer list/detail
projections and emits `timer_cancelled`.

```json
{ "authority_class": "operator_instruction" }
```
