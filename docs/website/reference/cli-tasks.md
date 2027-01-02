---
title: "CLI: Tasks, queues, and timers"
summary: CLI commands for agent queues, background tasks, WorkItems, timers, and multi-turn runs.
order: 10.2
---

# CLI: Tasks, queues, and timers

CLI commands for agent queues, background tasks, WorkItems, timers, and multi-turn runs.

See the [CLI reference](./cli.md) for the command tree.

## Queue management

Inspect and manage pending queue entries, settled dispositions, and dead
letters for a target agent. All `holon queue` subcommands require `--agent
<AGENT_ID>` (and reject `--agent self` on remote profiles) and emit JSON.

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

- `messages --agent <AGENT_ID> [--priority interject|next|normal|background] [--origin-kind <KIND>] [--created-before <RFC3339>] [--cursor <CURSOR>] [--limit <N>]`:
  lists pending queue entries in dispatch order via
  `GET /api/agents/{agent_id}/queue/messages`. Returns metadata only (priority,
  status, kind, origin kind, authority class, `waiting_ms`,
  `position_in_priority`); message bodies are never returned.
- `inspect <MESSAGE_ID> --agent <AGENT_ID>`: inspects one pending message via
  `GET /api/agents/{agent_id}/queue/messages/{message_id}`, returning barriers
  and diagnostic notes, the durable dispatch-order hint (`message_seq`),
  `position_in_priority`, any pending `injection_request`, and
  `available_actions` (`promote`, `inject`, `discard`).
- `promote <MESSAGE_ID> --agent <AGENT_ID>`: durably rewrites the
  dispatch-order hint via `POST /api/agents/{agent_id}/queue/messages/{message_id}/promote`
  so a `normal` or `background` entry moves to the head of the `next` class.
  Idempotent (reports `at_head` if already at head), never touches `interject`
  entries (`interject_not_promotable`), and never interrupts a running turn.
- `inject <MESSAGE_ID> --agent <AGENT_ID> [--expected-turn-id <TURN_ID>]`:
  records a durable safe-point injection request for the currently open turn
  via `POST /api/agents/{agent_id}/queue/messages/{message_id}/inject`.
  Consumed exactly once by queue admission and never retargeted across turns;
  rejected with stable codes `no_active_turn`, `turn_changed`, or
  `not_injectable`.
- `discard <MESSAGE_ID> --agent <AGENT_ID> --reason <REASON> [--confirm]`:
  discards one unclaimed pending entry via
  `POST /api/agents/{agent_id}/queue/messages/{message_id}/discard`. `--reason`
  is required and recorded in the body-free audit trail. Operator-submitted
  input keeps the withdrawal contract (`--confirm` required, deletes the body,
  returns `confirm_required` or `already_claimed` on conflict); other unclaimed
  entries transition to `dropped` while retaining the body for audit. Barrier
  entries are rejected with stable codes: `timer_wake` (cancel the timer
  instead), `task_result_barrier`, and `recovery_barrier`.
- `dispositions --agent <AGENT_ID> [--disposition degraded|dead-lettered] [--include-acknowledged] [--cursor <CURSOR>] [--limit <N>]`:
  lists settled degraded or dead-lettered queue dispositions via
  `GET /api/control/agents/{agent_id}/queue/dispositions`.
- `dead-letter ack <MESSAGE_ID> --agent <AGENT_ID> --incarnation <N>`:
  acknowledges one dead-lettered entry for a specific agent incarnation via
  `POST /api/control/agents/{agent_id}/queue/dead-letters/{message_id}/ack`.

## Background tasks

```bash
holon task list
holon task list --limit 20 --agent builder
holon task run "Build project" --cmd "cargo build"
holon task status <TASK_ID>
holon task input <TASK_ID> --text "continue\n"
holon task stop <TASK_ID>
```

`holon task list` lists recent tasks for the target agent (`--limit` defaults
to `50`, `--agent` optional) and prints JSON. Task lifecycle commands default to
the configured default agent (or the declared caller in agent mode). Pass
`--agent <AGENT>` to inspect or control a task owned by a different public
agent. All task lifecycle commands print the corresponding JSON control-plane
or read-model response.

The former `holon task output` command and model tool `TaskOutput` are removed,
including their `block`/`timeout_ms` current-turn short wait. They are not
replaced by tail polling. Use the status response's runtime-confirmed command
file path for bounded reads, for example:

```bash
dd if="$CONFIRMED_OUTPUT_PATH" bs=1 skip=0 count=8192 status=none
```

Set the variable to the exact returned path; never derive it from an agent home
or task id. Capture can retain only a head/tail and rewrite the file at
termination. EOF is not completion; wait for a terminal task before relying on
a stable final log. Observe agent progress with bounded
[`holon tail --agent`](./cli-agents.md#agent-output-observation), which does not promise
task-exclusive output. The underlying HTTP task-output route and runtime
capture/result services remain available.

## WorkItems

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

`list` and `get` are read-only. `holon work-item list` queries
`/agents/:agent_id/work-items?limit=<N>&filter=<FILTER>&format=result` (`--limit`
defaults to `50`) and returns the tool-shaped result object (`work_items` plus
`context`, `filter`, `returned`, `total_matching`, and `limit`). Pass
`--filter <FILTER>` to narrow results (`all`, `current`, `open`, `completing`,
`completed`, `queued`, `yielded`, `blocked`, `waiting_for_operator`, or
`runnable`; default `all`) and `--output <auto|json|text>` (default `auto`):
`auto` prints `id<TAB>objective` lines on a terminal and pretty JSON otherwise;
`text` always prints the lines, and `json` always prints JSON. `holon work-item
get` prints the `WorkItemRecord` JSON returned by
`/agents/:agent_id/work-items/:work_item_id`. The `create`, `update`, `pick`,
and `complete` subcommands mutate WorkItem state and return the corresponding
control-plane response.

## Timers

```bash
holon timer create --after-ms 60000 --title "Heartbeat" --instruction "Run heartbeat check"
holon timer create --at 2026-12-23T15:30:00Z --reason "Follow up on deploy"
holon timer list
holon timer get <TIMER_ID>
holon timer pause <TIMER_ID>
holon timer resume <TIMER_ID>
holon timer edit <TIMER_ID> --title "Heartbeat (updated)"
holon timer cancel <TIMER_ID>
```

`holon timer` manages delayed, absolute, or recurring timers for an agent.
Timer commands follow the same peer control-plane routing as other commands:
outside agent mode they use the configured default agent unless you pass
`--agent <AGENT>`; in agent mode, omitting `--agent` targets the declared
caller, and passing `--agent <AGENT>` targets that agent without changing
caller provenance. Malformed caller context (`HOLON_CALLER_*`) fails closed
before any request is sent.

On `holon timer create`, supply one schedule: `--after-ms <MS>` (alias
`--duration-ms`), `--at <RFC3339>`, or `--calendar-expression <CRON>` with
`--timezone <TZ>`. `--at` schedules a one-shot timer at a future RFC3339
timestamp in UTC or with an explicit offset. It cannot be combined with another
schedule (`--after-ms`, `--every-ms`, or `--calendar-expression`) or with
`--timezone`. For fixed-interval timers, use `--every-ms <MS>` (also accepted
as `--interval-ms`). `--title` sets an optional display label, and
`--instruction` (alias `--reason`; `--summary` remains a legacy alias) sets the
prompt delivered when the timer fires. A timer created in agent mode uses the
caller's inherited authority instead of assuming operator authority, and fails
before sending a request if that declaration is missing or malformed. The
legacy `holon timer --after-ms <MS>` form still works, but does not accept
`--at`, `--title`, `--instruction`, or the `create` aliases (`--duration-ms`,
`--interval-ms`, `--reason`).

`holon timer get <TIMER_ID> [--agent <AGENT>] [--output auto|json|text]` reads
one timer through `/agents/:agent_id/timers/:timer_id` and returns the same
`TimerRecord` JSON as that HTTP route (`--output auto` chooses compact JSON for
non-TTY or agent-mode invocations and human text otherwise). A missing timer
exits `1`: JSON output modes (including `--output auto` when it selects JSON)
emit a structured `timer_not_found` error on stderr, while `--output text` and
TTY `auto` print a human-readable error to stderr (malformed caller context
emits `invalid_caller_context` in JSON modes before any request).
`edit` updates `--title` / `--clear-title` and
`--instruction` / `--clear-instruction` in place without changing the timer's
schedule or wakes already queued.

`pause` and `resume` print a `TimerRecord` as JSON, just like `cancel`. Pausing
sets the status to `paused` and clears `next_fire_at`. Resuming sets the status
to `active` and restores `next_fire_at`. Pausing an already paused timer
preserves its frozen delay; resuming an already active timer preserves its
schedule. Both commands fail with a conflict and a nonzero exit code for
cancelled or completed timers.

## Multi-turn tasks

```bash
holon run --max-turns 5 "Write a Rust function with tests"
holon run --workspace-root /path/to/project "Analyze this codebase"
holon run --agent builder --workspace-root /path/to/project "Fix build errors"
```
