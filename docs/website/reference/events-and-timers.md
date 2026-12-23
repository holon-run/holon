---
title: Events and timers
summary: Callback routes, delivery modes, timer fields, and explicit wait contracts.
order: 39
---

# Events and timers

For setup and verification, use [Connect external events](../guides/connect-external-events.md)
or [Schedule agent work](../guides/schedule-agent-work.md). This page records the
contracts behind those workflows.

## Inbox webhooks and consumption

Use an agent's built-in **Inbox webhook** (`POST /api/inbox/webhooks/:webhook_token`)
for durable external webhook ingestion with deduplication, quiet-window wake
coalescing, and inbox read/ack consumption:

| Method and route | Contract |
|---|---|
| `POST /api/inbox/webhooks/:webhook_token` | Public capability-token ingress; returns `202 Accepted` with `binding_id`, `disposition` (`inserted`, `duplicate`, or `coalesced_ping`), `entry_id`, and `position` |
| `GET /api/control/agents/:agent_id/inbox/status` | Return inbox watermarks, unread counts/bytes, wake retry state, and binding health |
| `GET /api/control/agents/:agent_id/inbox/entries` | Page inbox entries (optional `after_position` defaulting to `retained_floor_position`, `binding_id`, `group_key`, `group_by_key`, `include_acked`, `limit` 1–200 default 50); returns `409 gap_detected` when an explicit cursor is below `retained_floor_position` |
| `GET /api/control/agents/:agent_id/inbox/entries/:entry_id` | Read one entry's metadata and decoded payload (`Cache-Control: no-store`) |
| `GET /api/control/agents/:agent_id/inbox/context` | Read the anchor and up to 50 (default 10) preceding/following entries in the same recorded conversation without acknowledging; boundaries report `more`, `natural_end`, `retention_truncated` (`before` only), or `uncertain` (`position`, `before`, `after`; `Cache-Control: no-store`; `404` when missing or expired) |
| `GET /api/control/agents/:agent_id/inbox/lookup` | Look up retained delivery metadata (including acknowledged entries) in ascending position order by one exact, structured business key (`entity_key` or `operation_key`, optional `after_position`, `limit` 1–200 default 50); `409 gap_detected` below the floor; a miss does not prove an operation never occurred |
| `POST /api/control/agents/:agent_id/inbox/ack` | Acknowledge `entry_ids` or `through_position` (optionally with `read_next`); returns `409 position_beyond_head` above `head_position` |
| `GET /api/control/agents/:agent_id/inbox/webhooks` | List sanitized webhook bindings (`token_fingerprint`, `callback_base_url_is_loopback`, optional UTC RFC 3339 binding `created_at`/`updated_at`) |
| `POST /api/control/agents/:agent_id/inbox/webhooks/ensure` | Idempotently create or update a named webhook (`name` default `"default"`, `policy`: `coalesced` or `quiet`, `quiet_window_ms`, `max_hold_ms`, optional `filters` (`receive`/`wake` rules); submitting an existing active name updates settings and reuses the current token (`rotated: false`), while creating or reactivating issues a new token (`rotated: true`); `Cache-Control: no-store`) |
| `POST /api/control/agents/:agent_id/inbox/webhooks/rotate` | Rotate the named webhook token and return the new URL (`Cache-Control: no-store`) |
| `POST /api/control/agents/:agent_id/inbox/webhooks/revoke` | Revoke the named webhook binding |

Manage inbox webhooks with `holon inbox webhook` (`list`, `url`, `rotate`,
`revoke`) or the control-plane HTTP routes above. Returned webhook URLs contain
capability secrets; never print them into transcripts, paste them into issues,
or commit them to source control.

Inbox webhook ingress maps standard headers when present:

- **Deduplication ID**: first nonempty value of `Idempotency-Key`, `Webhook-Id`, `X-GitHub-Delivery`, or `X-Request-Id`.
- **Event metadata**: `X-Holon-Event` or `X-GitHub-Event` (defaults to `"webhook"`), `X-Holon-Group-Key`, and `X-Holon-Subject`.
- **Wake class**: `X-Holon-Wake-Class` (`immediate`, `windowed`, or `record_only`); when omitted, defaults to `windowed` if `quiet_window_ms > 0` and `immediate` otherwise.

Inbound payloads remain untrusted external evidence and are committed without
synchronously cold-starting a sleeping agent; the wake bridge schedules wakes
asynchronously. HTTP ingress enforces the mounted inbox payload limit (default
256 KB; `413 payload_too_large` on payload overflow) and per-agent unread limits
of 10,000 entries or 64 MiB (`429 inbox_backpressure`).

## Deprecated callback compatibility routes

`POST /api/callbacks/wake/:callback_token` is retained as a **deprecated**
compatibility alias (returns `Deprecation: true` and `202 Accepted`) that routes
through the Event Inbox ledger and `inbox_wake_bridge`. It accepts inbox webhook
tokens directly and falls back to active legacy `external_triggers` (`wake_hint`)
records via an isolated, create-if-absent `legacy-callback:{agent_id}` binding.
Because wake delivery is agent-scoped through `inbox_wake_bridge`, it no longer
auto-resolves `WaitFor(wake="external")` conditions; the agent inspects the
inbox event and calls `PickWorkItem(clear_blocker=true, reason=...)` to resume a
waiting WorkItem. Legacy `POST /api/callbacks/enqueue/:callback_token` and
`POST /api/webhooks/generic/:agent_id` have been retired.

| Method and route | Status / behavior |
|---|---|
| `POST /api/callbacks/wake/:callback_token` | **Deprecated** compatibility alias routed through Event Inbox (`202 Accepted`, `Deprecation: true`); prefer `POST /api/inbox/webhooks/:webhook_token` |
| `POST /api/control/agents/:agent_id/external-triggers/ensure` | Legacy compatibility control route; prefer `POST /api/control/agents/:agent_id/inbox/webhooks/ensure` |
| `POST /api/control/agents/:agent_id/external-triggers/revoke` | Legacy compatibility control route; prefer `POST /api/control/agents/:agent_id/inbox/webhooks/revoke` |
| `POST /api/control/agents/:agent_id/reset-callback` | Legacy compatibility rotation route; prefer `POST /api/control/agents/:agent_id/inbox/webhooks/rotate` |
| `GET /api/control/agents/:agent_id/external-triggers` | Read-only diagnostic list of retained active and revoked legacy triggers (`token_fingerprint` only; supports `limit`, `cursor`, and 16-hex `fingerprint`) |
| `POST /api/control/agents/:agent_id/external-triggers/:external_trigger_id/reveal` | Reveal stored token and `trigger_url` for one active legacy trigger (`Cache-Control: no-store`; `409 trigger_not_active` or `409 token_unavailable`) |

The CLI commands `holon agent trigger` (`status`, `url`, `rotate`, `revoke`) and
`holon agent reset-callback` are **deprecated** and emit a stderr warning; use
`holon inbox webhook` for all new integrations. Stopping an agent still revokes
its legacy external triggers.

### MCP event subscriptions

An MCP subscription is a second inbox binding kind (`mcp_subscription`) backed
by an operator-registered MCP server that advertises the
`io.modelcontextprotocol/events` extension. The runtime host supervises a
background `poll` or `stream` worker and commits incoming events together with
the remote checkpoint atomically into the agent's inbox.

| Method and route | Contract |
|---|---|
| `GET /api/control/agents/:agent_id/inbox/subscriptions` | List MCP event subscription bindings owned by the agent (`view=diagnosis` for health evidence and recovery guidance) |
| `POST /api/control/agents/:agent_id/inbox/subscriptions` | Validate operator grants and server event descriptor, then idempotently open or resume a subscription; captures `start_position` before intake opens; optional `filters` follow the webhook ensure contract |
| `GET /api/control/agents/:agent_id/inbox/subscriptions/:binding_id` | Return subscription status, delivery mode, checkpoint, health, and lifecycle metadata (`view=diagnosis` for health evidence and recovery guidance) |
| `DELETE /api/control/agents/:agent_id/inbox/subscriptions/:binding_id` | Fence `generation`, cancel armed wait claims, mark the binding `revoked`, and stop the worker |

Both webhook and MCP subscription bindings accept optional `receive` and `wake`
rules over `group_key` and `event_name`. Matching is exact and case-sensitive;
values within a field are ORed, fields are ANDed, `exclude` wins, and omitting
`include` allows anything not excluded. Each rule applies only to its own
layer, and omitting `filters` clears existing rules.

`start_position` is captured from the agent's current inbox `head_position`
before intake opens, giving callers a race-free baseline for subsequent
`holon inbox read --after <start_position>` calls.

Delivery mode selection intersects the caller's preference, the server's
advertised event descriptor, and the operator grant's `allowed_delivery`:

- `auto` (the default) selects `stream` when mutually supported and falls back
  to `poll`.
- If the server omits `delivery` on its event descriptor, Holon treats it as
  supporting `poll`.
- If no mode is mutually allowed by the request, server descriptor, and grant,
  subscription creation fails with `mcp_unsupported_capability`.

Servers may attach advisory inbox hints on each event under
`_meta["io.holon.inbox"]`: `subject`, `groupKey`, `summary`, `wakeClass`
(`immediate`, `windowed`, or `record_only`), and `lifecycle.terminal`. These
fields are hints only: they cannot override the binding's local `notify_policy`
(`quiet` suppresses all unsolicited wakes), and they cannot set owner identity,
authority class (always `integration_signal`), or bypass inbox quotas.

Auto-retirement prevents task-scoped subscriptions from running indefinitely:

- `retire_on_terminal` defaults to `true`. When an event commits with
  `_meta["io.holon.inbox"].lifecycle.terminal == true`, the host commits the
  final event first so matching waits and wakes fire normally, then stops the
  worker and transitions the binding out of active intake into `paused` with a
  retirement reason (`retired: terminal lifecycle event`).
- When `ttl` expires, the host stops the worker and transitions the binding to
  `paused` (`retired: ttl expired`). Previously committed inbox entries remain
  available under normal retention.
- Explicit removal (`DELETE` or `holon inbox sub remove`) bumps `generation`,
  cancels armed wait claims, and marks the binding `revoked` before stopping the
  worker so in-flight batches cannot be re-admitted.

On daemon startup, the host automatically resumes persisted MCP subscriptions
whose status is `opening`, `active`, or `degraded`. Deleting an agent cancels
its active subscription workers.

Common MCP subscription error codes:

- `source_unavailable` (`404`): installation missing/disabled, event not granted, or event not advertised by the server
- `ambiguous_source` (`409`): multiple granted installations offer the requested event and `connector_id` was omitted
- `mcp_grant_denied` (`403`): subscription request rejected at the binding layer (for example, an empty event name); advisory `allowed_arguments` values do not trigger this error
- `mcp_unsupported_capability` (`422`): server lacks `io.modelcontextprotocol/events` or no delivery mode is mutually supported
- `mcp_authentication_failed` (`502`): credential lookup, template expansion, OAuth refresh, or upstream authentication failed
- `mcp_timeout` (`504`): connection or MCP request timed out

Operate an agent's inbox from the CLI with `holon inbox`:

- `holon inbox status [--agent ID]`
- `holon inbox read [<ENTRY_ID>] [--agent ID] [--binding ID] [--group KEY] [--group-by-key] [--after POS] [--ack-through POS] [--limit N] [--include-acked]`
- `holon inbox ack [--agent ID] (--id ID... | --through POS)`
- `holon inbox webhook [--agent ID] url|list|rotate|revoke [--name NAME]`
- `holon inbox sub [--agent ID] add|list|status|remove ...`

`holon inbox --help` describes the target selector. An explicit target overrides
the caller default. Webhook management requires `ExternalTrigger` on the target.

## Timer operations

| Operation | Operator CLI | Agent tool |
|---|---|---|
| Create | `holon timer create --after-ms N [--every-ms N] [--title TITLE] [--instruction TEXT] [--agent ID]`, `holon timer create --at RFC3339 [--title TITLE] [--instruction TEXT] [--agent ID]`, or `holon timer create --calendar-expression "M H * * *" --timezone AREA/LOCATION` | `CreateTimer(duration_ms?, interval_ms?, calendar_expression?, timezone?, summary?)` |
| List | `holon timer list [--limit N] [--agent ID]` | `ListTimers(limit?)` |
| Read | `holon timer get TIMER_ID [--agent ID] [--output auto\|json\|text]` | `GetTimer(timer_id)` |
| Pause | `holon timer pause TIMER_ID [--agent ID]` | HTTP control route below |
| Resume | `holon timer resume TIMER_ID [--agent ID]` | HTTP control route below |
| Edit content | `holon timer edit TIMER_ID [--title TITLE \| --clear-title] [--instruction TEXT \| --clear-instruction] [--agent ID]` | `EditTimerContent(timer_id, title?, instruction?)` |
| Cancel | `holon timer cancel TIMER_ID [--agent ID]` | `CancelTimer(timer_id)` |

On `holon timer create`, `--at <RFC3339>` schedules a one-shot timer at a
future RFC3339 timestamp (UTC or explicit offset); it conflicts with
other schedule flags (`--after-ms`, `--every-ms`, `--calendar-expression`) and
with `--timezone`, and the CLI converts it into a positive `duration_ms` delay.
`holon timer create` also accepts visible aliases
`--duration-ms` (for `--after-ms`), `--interval-ms` (for `--every-ms`), and
`--reason` (for `--instruction`, alongside the legacy `--summary` alias). The
legacy `holon timer --after-ms N` creation form remains supported, without
`--at`, `--title`, `--instruction`, or the `create` aliases. Timer CLI commands
use peer control-plane routing consistently: `--agent` selects the target (or
the configured default outside agent mode), omitting `--agent` in agent mode
targets the declared caller, an explicit target leaves caller provenance
unchanged, `create` sends `authority_class` derived from the caller context
rather than hardcoded operator authority, and malformed or incomplete
`HOLON_CALLER_*` context fails closed before any request. Agent tools operate
on the current agent; they do not accept a target agent ID. Durations and
intervals are positive milliseconds. Creating a timer does not pause the turn.
Cancelling an already-cancelled timer is idempotent; a completed timer cannot
be cancelled.

Calendar timers accept exactly five standard cron fields (minute, hour, day of
month, month, day of week) and an IANA timezone. The expression is evaluated in
that timezone, while `next_fire_at` and persisted timestamps remain UTC. Calendar
timers recalculate the next matching occurrence after each fire and after
restart; they do not use a fixed UTC interval, so daylight-saving transitions
follow the named timezone. `calendar_expression` and `timezone` must be supplied
together and cannot be combined with `duration_ms` or `interval_ms`.

| HTTP route | Contract |
|---|---|
| `POST /api/control/agents/:id/timers` | Create with either `duration_ms`/`interval_ms` or `calendar_expression`/`timezone`, plus optional `title`, `instruction` (or legacy `summary`), and control `authority_class` metadata |
| `GET /api/agents/:id/timers` | List recent timer records |
| `GET /api/agents/:id/timers/:timer_id` | Read an owned timer or return a not-found error |
| `PATCH /api/control/agents/:id/timers/:timer_id` | Partially edit `title` or `instruction` (legacy `summary` alias) on an active or paused timer without changing its schedule or wakes already queued |
| `POST /api/control/agents/:id/timers/:timer_id/pause` | Pause an active timer, preserving its ID, schedule, history, and waits; idempotent when already paused |
| `POST /api/control/agents/:id/timers/:timer_id/resume` | Resume a paused timer; idempotent when already active |
| `POST /api/control/agents/:id/timers/:timer_id/cancel` | Cancel the timer; optional control `authority_class` metadata |

Control metadata does not elevate a caller's authority. Use the
[HTTP reference](http-control-plane.md) for authentication and admission rules.

Pausing stops a timer's countdown without discarding its schedule, firing
history, or explicit waits. A paused timer does not fire until resumed, and
missed occurrences during the pause are never replayed. On resume, a calendar
timer schedules the next match strictly after the resume time, while a one-shot
or fixed-interval timer resumes with its frozen remaining delay (`0` if already
due). Pausing or resuming an already-completed or cancelled timer returns `409
Conflict`; pausing does not retract wakes already queued or claimed.

### Timer record fields

| Field | Meaning |
|---|---|
| `id`, `agent_id` | Timer identity and owning agent |
| `created_at` | Creation time |
| `duration_ms` | Initial delay |
| `interval_ms` | Optional recurrence interval |
| `repeat` | Whether the timer repeats |
| `status` | `active`, `paused`, `completed`, or `cancelled`; legacy `scheduled` deserializes as `active` |
| `title` | Optional display label shown in UI lists |
| `instruction`, `summary` | Prompt text delivered when the timer fires (`summary` is preserved as a legacy alias for `instruction`) |
| `next_fire_at`, `last_fired_at` | Next scheduled and most recent firing timestamps |
| `paused_remaining_ms` | Frozen remaining delay in milliseconds while paused for relative or fixed-interval timers |
| `calendar` | Optional normalized five-field expression and IANA timezone for calendar timers |
| `fire_count` | Number of recorded firings |

## WaitFor contract

`WaitFor` registers a scheduling condition; it does not create a timer or install
a webhook. Its fields are:

| Field | Contract |
|---|---|
| `wake` | `operator_input`, `task_result`, `external`, `timer`, or `system` |
| `resource` | Task ID for task results; actual timer ID for timers; optional stable outside object for external waits |
| `reason` | Concrete explanation of what prevents progress |
| `delivery` | Required: `final` or `silent` |
| `work_item_id` | Optional owned open item when no execution-bound item takes precedence |
| `recheck_after_ms` | Optional fallback recheck delay, not a recurring schedule |

`wake=timer` requires a timer owned by the current agent with an available wake.
Invalid, foreign, cancelled, or already-consumed timer resources return a
recoverable error. For a task-result wait, the task can belong to any WorkItem
of the same agent; waiting never moves the task.

The execution-bound WorkItem owns the waiter when present, even if an explicit
conflicting item is supplied. Without that binding, resolution uses an explicit
owned open item, the turn-bound item, current focus, or agent lifecycle.

### Continuation and delivery

| Returned continuation | Agent action |
|---|---|
| `continue_turn` | Continue useful work now; do not publish a waiting report |
| `yield_and_wait` | Yield until the registered wake |
| `yield_and_reenter` | Yield for the exact queued result to reenter |

If a final-delivery path returns `awaiting_final_report`, the wait is not yet
committed. Supply a non-empty assistant report; only read-only fact checks are
allowed in that report continuation. Do not recursively call lifecycle tools.
Silent delivery requires no operator-facing waiting report.

Wait registration and final-report publication are validated together. Stale
execution, WorkItem revision, wake, or interjection state can invalidate a
prepared wait. A valid matching wake may resume its continuation despite an
independent business blocker, but does not satisfy that dependency or clear it.
Stop, completion, replacement, cancellation, and result-consumption checks still
prevent stale or duplicate continuations.
