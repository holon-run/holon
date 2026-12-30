---
title: API contract inventory
summary: Post-baseline stability inventory for Holon's HTTP control-plane API parameters, responses, and Phase 2 contract work.
order: 25
---

# API contract inventory

This page is the post-baseline inventory for Holon's **HTTP control-plane API**.
It complements the [HTTP control plane](./http-control-plane.md) reference by
recording the route list, request parameters, response shapes, and contract
gaps that still need stabilization before scripts and integrations can rely on
the API long term.

- **Last reviewed against:** `holon` v0.39.0, `main` at `885367b9`.
- **Primary source:** [`crates/holon-http-api/src/http/mod.rs`](../../../crates/holon-http-api/src/http/mod.rs) Axum router
  and request/response structs.
- **Generated schema:** [`openapi.json`](./openapi.json), produced by
  `holon::openapi::generate_openapi_json()` and checked by
  `make snapshots-check`.
- **Route/schema drift check:** `tests/snapshots/http_route_inventory.json`,
  produced from the Axum route tree and generated OpenAPI baseline by
  `make snapshots-check`.
- **Client source:** `crates/holon-client/src/lib.rs` for the subset consumed by the TUI/CLI.
- **Current status:** pre-1.0 baseline. Treat shapes below as observed
  behavior, not a final compatibility promise. Milestone 8 established the
  first checked baseline; the remaining gaps are Phase 2 stabilization work.

## Stability levels

| Level | Meaning |
|-------|---------|
| Candidate stable | Publicly useful and already documented or consumed by the CLI/TUI, but still needs snapshot tests or explicit schema guarantees. |
| Experimental | Available in the current runtime but likely to change as the runtime model evolves. |
| Capability | Addressed through a generated callback capability token. Do not expose or log tokens. |
| Internal/debug | Intended for local diagnostics, compatibility aliases, or temporary integration paths. |
| Gap | Missing or underspecified API surface that should be designed before it is treated as stable. |

## Cross-cutting contracts

### Transport and authentication

| Surface | Current behavior | Stability |
|---------|------------------|-----------|
| HTTP TCP | Routes are served by the Axum router in [`crates/holon-http-api/src/http/mod.rs`](../../../crates/holon-http-api/src/http/mod.rs). | Candidate stable |
| Unix socket client fallback | `LocalClient` tries the configured Unix socket first when present, then falls back to HTTP. | Candidate stable for local clients; not documented as a general remote API |
| Bearer auth | When `require_control_token` is true, read routes and `/api/control/*` routes require `Authorization: Bearer <token>`. | Candidate stable |
| Local mode | When no control token is required, the server trusts the local process boundary. | Candidate stable, but should be tied to explicit deployment guidance |
| Webhook / callback capability tokens | `/api/inbox/webhooks/:webhook_token` (and deprecated alias `/api/callbacks/wake/:callback_token`) authenticate by resolving the capability token in `inbox.db` (or legacy `external_triggers` for the alias). | Capability |

### Ingress trust/auth boundaries

| Ingress class | Routes | Auth boundary | Runtime provenance | Priority policy | Stability |
|---------------|--------|---------------|--------------------|-----------------|-----------|
| Public enqueue | `/api/enqueue`, `/api/agents/:agent_id/enqueue` | Bearer token in bearer mode; local process boundary in local mode. | Accepts only channel or webhook origins. Caller-provided `trust` is rejected. Channel origins become untrusted external evidence; webhook origins become integration signals. Runtime-owned message kinds are rejected. | Allows `next`, `normal`, and `background`; rejects `interject`. | Candidate stable |
| Inbox webhook capability | `/api/inbox/webhooks/:webhook_token` (and deprecated alias `/api/callbacks/wake/:callback_token`) | Capability token in path must resolve to an active inbox webhook (or legacy active `wake_hint` external trigger on the alias). Full webhook URLs are secrets. | Commits to the agent's Event Inbox as an integration signal and schedules wake delivery asynchronously via `inbox_wake_bridge`. Payloads remain untrusted external evidence. | Caller does not choose queue priority. | Capability |
| Operator transport binding | `/api/control/agents/:agent_id/operator-bindings` | Control auth. Delivery bearer token is validated on input and redacted in audit events. | Records the binding used by remote operator ingress and delivery callbacks. | N/A. | Experimental |
| Operator transport ingress | `/api/control/agents/:agent_id/operator-ingress` | Control auth plus active binding, matching agent, matching actor, and matching provider when supplied. | Enqueues a trusted operator prompt with `operator_instruction` authority and remote-operator transport metadata. | Always `interject`. | Experimental |

### Common JSON and response behavior

Most successful responses are JSON, but Holon does not use one global success
envelope. The stable policy is route-class based:

| Route class | Success policy | Rationale |
|-------------|----------------|-----------|
| Discovery | Envelope responses include `ok: true` plus discovery fields, except catalog-style discovery routes such as `/api/models` that intentionally return a direct record. | Small discovery handshakes benefit from an explicit liveness marker; catalog records should remain directly consumable. |
| Read model | Direct records or arrays, without a synthetic `ok` field. | Read routes expose existing runtime records and lists; adding wrapper envelopes would make CLI/TUI consumers unwrap data without adding state-transition information. |
| Control mutations | Envelope responses include `ok: true` plus mutation outcome fields, unless the endpoint creates and returns a first-class record. | Mutation callers need a clear admission/side-effect acknowledgement; record-creation routes can use the created record as the acknowledgement. |
| Streams | Server-Sent Events frames with JSON event data; no JSON success envelope after the stream opens. | The successful response is the stream itself. Cursor and event-envelope details are covered by the event/SSE contract. |
| Capability callbacks | Envelope responses include `ok: true` plus callback delivery result fields. | Callback callers need a compact acknowledgement while preserving the capability-specific delivery result. |

Representative current examples:

- `/api/` and `/api/handshake` return `{ "ok": true, ... }`.
- `/api/models` returns `{ "available_models": ..., "model_availability": ... }`
  without an `ok` field.
- `/api/agents/list`, `/api/agents/:id/status`, `/api/agents/:id/state`,
  `/api/agents/:id/tasks`, and similar read routes return direct records or arrays.
- `/api/agents/:id` and `/api/agents/:id/status` return compact `SlimAgentDto`
  projections by default; `?detail=full` returns the complete `AgentSummary`.
  `detail=full` is deprecated (#5336): it stays the complete `AgentSummary`
  during the deprecation window and will be removed in a future breaking
  release. See [Full status deprecation](./full-status-deprecation.md).
- `/api/control/agents/:id/prompt`, `/api/control/agents/:id/wake`, and
  workspace/model mutation routes return `{ "ok": true, ... }`.
- `/api/control/agents/:id/tasks`, `/api/control/agents/:id/work-items`, and
  `/api/control/agents/:id/timers` return the created record directly.
- `/api/agents/:id/events/stream` returns Server-Sent Events rather than a JSON
  response body after the stream opens.

Handler-produced control-plane errors use one shared JSON envelope:

```json
{
  "ok": false,
  "error": "message",
  "code": "machine_readable_code",
  "hint": "optional operator guidance"
}
```

For those handler-produced errors, `ok` is always `false`; `error` is a
human-readable message. `code` and `hint` are optional shared fields, and
responses may also include optional taxonomy fields such as `retryable`. Routes
may add documented route-specific extension fields alongside the shared fields.
JSON request-body rejections handled by `extract_json` (used by `ApiJson`) use
this shared envelope with a stable `code`, the matching HTTP status, and
`retryable` set only where the outcome is deterministic; an omitted `retryable`
means the outcome is unknown, not permission to resend. Framework-level
rejections outside `extract_json` (for example query or path extraction, or
routes that use a plain Axum `Json` extractor) are not normalized into this
envelope.

Status-code mapping:

| Status | Class | Current mapping |
|--------|-------|-----------------|
| `400 Bad Request` | Validation | Malformed or unsupported request fields, malformed JSON syntax, unreadable request body (for example read timeout or disconnect), empty required strings, invalid callback body, unsupported operator delivery auth. |
| `403 Forbidden` | Authentication/authorization | Missing, malformed, or invalid bearer token; private agent access; invalid callback capability token; ingress policy rejection. |
| `404 Not Found` | Missing resource/cursor | Unknown public agent, archived public agent, unknown compatibility route, or event cursor outside the replay window. |
| `409 Conflict` | State conflict | Stopped agent, stale or missing current run for abort, duplicate skill install, active workspace detach conflict when surfaced as a conflict. |
| `413 Payload Too Large` | Payload limit | Request body exceeds the size limit. |
| `415 Unsupported Media Type` | Media type | Request does not use a supported JSON media type (`application/json` or `application/*+json`). |
| `422 Unprocessable Entity` | Validation | Valid JSON request body does not match the expected shape or field types. |
| `424 Failed Dependency` | Dependency unavailable | Skill manager is unavailable. |
| `502 Bad Gateway` | Upstream failure | Remote skill installer failed. |
| `504 Gateway Timeout` | Upstream timeout | Remote skill installer timed out. |
| `503 Service Unavailable` | Runtime service unavailable | Runtime service metadata is required but absent. |
| `500 Internal Server Error` | Internal/runtime error | Unexpected runtime, storage, workspace, or handler errors. |

Common route-specific error extensions currently include:

| Field | Used by | Meaning |
|-------|---------|---------|
| `agent_id` | stopped-agent and no-current-run conflicts | Agent related to the rejected operation. |
| `after_seq` / `event_seq` | event page/SSE cursor errors | Cursor sequence that was not available in the replay window. |
| `requested_run_id` / `current_run_id` | current-run abort conflicts | Stale requested run and current active run. |
| `skill_name`, `destination`, `destinations`, `effective_scope`, `effective_path`, `sources`, `changed`, `manager`, `package`, `exit_status`, `stdout`, `stderr`, `timeout_seconds` | skill install/disable errors | Skill-manager, remote-installer, or agent-local disable diagnostics. |

Known stable error `code` values:

| Code | Status | Meaning |
|------|--------|---------|
| `agent_stopped` | `409` | The target agent is stopped and must be started before prompts or wakes. |
| `cursor_not_found` | `404` | Requested event cursor is outside the retained replay window. |
| `stale_run_id` | `409` | Abort request named a run that is no longer current. |
| `no_current_run` | `409` | Abort request found no active run to abort. |
| `skill_already_installed` | `409` | Skill destination already exists. |
| `skill_not_agent_installed` | `409` | Skill is not locally installed under the target agent's skills directory, but is effectively provided by a non-agent source (`workspace` or `user_global`). No files were modified. |
| `ambiguous_skill_installation` | `409` | Skill exists in multiple distinct local skill roots under the target agent; neither copy was removed. |
| `invalid_skill_installation` | `409` | Matching local path under the target agent is not a valid skill installation (missing `SKILL.md` and not a symlink). |
| `skill_not_found` | `404` | Skill is neither locally installed under the target agent nor effectively discovered from any active source. |
| `invalid_skill_name` | `400` | Requested skill name is empty or not a single path component without traversal. |
| `skill_manager_unavailable` | `424` | Required skill manager executable is unavailable. |
| `remote_skill_install_failed` | `502` | Remote skill installer exited unsuccessfully. |
| `remote_skill_install_timeout` | `504` | Remote skill installer exceeded its timeout. |
| `request_body_too_large` | `413` | Request body exceeds the size limit (`retryable: false`). |
| `request_body_read_failed` | `400` | Request body could not be read, such as on a read timeout or disconnect (`retryable` omitted; outcome unknown). |
| `invalid_json` | `400` / `422` | Malformed JSON syntax (`400`) or valid JSON that does not match the expected shape (`422`); `retryable: false`. |
| `missing_json_content_type` | `415` | Request is missing a supported JSON media type such as `application/json` or `application/*+json` (`retryable: false`). |
| `request_body_rejected` | varies | Generic fallback for any other `extract_json` request-body rejection; keeps the Axum status (`retryable` omitted). |

`crates/holon-client/src/lib.rs` decodes this envelope compatibly: it requires only `error` for
display and preserves optional `code` and `hint` in `LocalHttpError`. Unknown
top-level extension fields are kept as sent in `LocalHttpError.extensions` for callers that
read them by key; they are not added to the displayed error text.

## Endpoint inventory

### Discovery and runtime

| Method | Path | Inputs | Success response | Stability | Notes |
|--------|------|--------|------------------|-----------|-------|
| `GET` | `/api/` | Auth header when bearer mode is active. | `{ ok, default_agent }` | Candidate stable | Root discovery for the default agent id. |
| `GET` | `/api/handshake` | Auth header when bearer mode is active. | `{ ok, protocol, auth, capabilities, runtime }` | Candidate stable | Protocol version is currently `holon-control` / `1`. |
| `GET` | `/api/models` | Auth header when bearer mode is active. | `{ available_models, model_availability }` | Experimental | Response has no `ok` envelope and returns model catalog/availability internals. |
| `GET` | `/api/control/runtime/readiness` | Control auth. | `RuntimeStatusResponse`-like readiness payload. | Candidate stable | Used by daemon/client readiness checks. |
| `GET` | `/api/control/runtime/status` | Control auth. | `RuntimeStatusResponse` with activity, startup surface, runtime config surface, and last failure. | Candidate stable | Response can expose runtime config summaries; keep credential fields redacted. |
| `POST` | `/api/control/runtime/shutdown` | Control auth; body is ignored/empty JSON in client. | `RuntimeShutdownResponse` | Experimental | Lifecycle control; should keep shutdown semantics explicit. |

### Agent read model

| Method | Path | Inputs | Success response | Stability | Notes |
|--------|------|--------|------------------|-----------|-------|
| `GET` | `/api/agents/list` | Auth header when bearer mode is active. | `AgentListEntry[]` | Candidate stable | Lightweight list for selection/navigation. |
| `GET` | `/api/agents/:agent_id/status` | Path `agent_id`; optional `detail=compact\|full`; auth header when bearer mode is active. | `SlimAgentDto` by default; `AgentSummary` with `detail=full` | Candidate stable (compact); `detail=full` deprecated | Main read model for one agent. `detail=full` is deprecated (#5336) and served unchanged during the deprecation window; see [Full status deprecation](./full-status-deprecation.md). |
| `GET` | `/api/agents/:agent_id/state` | Path `agent_id`; auth header when bearer mode is active. | `AgentStateSnapshot` | Experimental | Lightweight bootstrap snapshot; omits operator notifications, duplicate execution details, task details, and full work-item internals. |
| `GET` | `/api/agents/:agent_id/model` | Path `agent_id`; auth header when bearer mode is active. | Model read-state object | Experimental | Returns `.model` without building a full/compact summary or starting an unloaded runtime. |
| `GET` | `/api/agents/:agent_id/briefs` | Path `agent_id`; query `limit?`. | `BriefRecord[]` | Candidate stable | Defaults to `20`. |
| `GET` | `/api/agents/:agent_id/tasks` | Path `agent_id`; query `limit?`. | `TaskRecord[]` | Candidate stable for list; DTO schema still broad | Defaults to `50`; active/recent task listing. |
| `GET` | `/api/agents/:agent_id/tasks/:task_id` | Path `agent_id`, `task_id`. | `TaskStatusSnapshot` | Candidate stable route; DTO schema still broad | Returns a single task lifecycle snapshot. |
| `GET` | `/api/agents/:agent_id/tasks/:task_id/output` | Path `agent_id`, `task_id`; query `block?`, `timeout_ms?`. | `TaskOutputResult` | Candidate stable route; DTO schema still broad | Reads bounded task output and can optionally wait for readiness. |
| `GET` | `/api/agents/:agent_id/timers` | Path `agent_id`; query `limit?`. | `TimerRecord[]` | Candidate stable | Defaults to `50`. |
| `GET` | `/api/agents/:agent_id/transcript` | Path `agent_id`; query `limit?`. | `TranscriptEntry[]` | Experimental | Transcript data can include provider/tool internals. |
| `GET` | `/api/agents/:agent_id/worktree-summary` | Path `agent_id`. | `{ agent_id, summary }` | Experimental | Summary shape follows managed worktree internals. |
| `GET` | `/api/agents/:agent_id/skills` | Path `agent_id`; auth header when bearer mode is active. | `{ ok, agent_id, skills }` | Experimental | Skills list shape follows local skill catalog records. |
| `GET` | `/api/agents/:agent_id/skills/:skill_id` | Path `agent_id`, `skill_id`; auth header when bearer mode is active. | `{ ok, skill, content }` | Experimental | Resolves detail from the target agent's effective catalog and active execution root. |

Default-agent aliases:

| Method | Path | Alias target | Stability |
|--------|------|--------------|-----------|
| `GET` | `/api/status` | `/api/agents/:default/status` | Internal/debug compatibility |
| `GET` | `/api/briefs` | `/api/agents/:default/briefs` | Internal/debug compatibility |
| `GET` | `/api/state` | `/api/agents/:default/state` | Internal/debug compatibility |
| `GET` | `/api/transcript` | `/api/agents/:default/transcript` | Internal/debug compatibility |
| `GET` | `/api/worktree-summary` | `/api/agents/:default/worktree-summary` | Internal/debug compatibility |

### Events and streams

| Method | Path | Inputs | Success response | Stability | Notes |
|--------|------|--------|------------------|-----------|-------|
| `GET` | `/api/agents/:agent_id/events` | Path `agent_id`; query `before_seq?`, `after_seq?`, `limit?`, `order?`, `event_kind?`. | `EventsPageResponse` | Candidate stable route and envelope | `limit` defaults to the event window and is clamped. `order` is `asc` or `desc`. `event_kind` selects one raw event kind; display-level filtering is client-side. |
| `GET` | `/api/agents/:agent_id/events/stream` | Path `agent_id`; query `after_seq?`, `limit?`; `Accept: text/event-stream` recommended. | SSE frames with JSON `StreamEventEnvelope` data. | Candidate stable route and envelope | SSE `id` is `event_seq`; SSE `event` is the raw audit event kind. |

Event page cursors are exclusive: `after_seq` returns records with higher
`event_seq`, `before_seq` returns records with lower `event_seq`, and combining
both returns `after_seq < event_seq < before_seq`. SSE streams start after the
current tail when `after_seq` is omitted, replay from the current replay window
when `after_seq=0`, and return `404 cursor_not_found` before opening the stream
when a non-zero `after_seq` is outside that replay window. A lagged live
receiver closes the SSE connection rather than continuing across a hidden gap;
clients resume from the last contiguous per-agent `event_seq`. The live-only
global stream has no global cursor, so clients backfill each agent separately.

Stable `StreamEventEnvelope` fields:

```json
{
  "id": "event-uuid",
  "event_seq": 42,
  "ts": "2026-05-24T00:00:00Z",
  "agent_id": "main",
  "type": "task_created",
  "provenance": { "authority_class": "operator_instruction", "task_id": "task-..." },
  "payload": {}
}
```

Event payloads are the protocol standard and are included in full. The events
page may select an `event_kind`; filtering does not alter `payload`. Neither
event pages nor the raw live stream apply display-level filtering.

Breaking migration from the removed projection contract:

- delete `projection=operator` / `projection=local_debug` from event page and
  stream requests
- stop reading `StreamEventEnvelope.projection`; all envelopes now include the
  full standard payload
- remove server-side display-level query parameters; unsupported parameters
  are rejected without a compatibility period
- apply display-level filtering client-side to both raw history and streams

### Public ingress

| Method | Path | Inputs | Success response | Stability | Notes |
|--------|------|--------|------------------|-----------|-------|
| `POST` | `/api/enqueue` | `EnqueueRequest`; auth header when bearer mode is active. | `{ ok, agent_id, message_id }` | Candidate stable | Enqueues to the default agent. |
| `POST` | `/api/agents/:agent_id/enqueue` | Path `agent_id`; `EnqueueRequest`; auth header when bearer mode is active. | `{ ok, agent_id, message_id }` | Candidate stable | Public callers may not set `trust` or `interject` priority. |

`EnqueueRequest` fields:

| Field | Type / values | Required | Notes |
|-------|---------------|----------|-------|
| `kind` | `channel_event`, `webhook_event`, etc. | No | Defaults to `webhook_event`. Runtime-owned kinds such as `system_tick` and `callback_event` are rejected. |
| `priority` | `next`, `normal`, `background`; `interject` only for trusted ingress | No | Defaults to `normal`; public enqueue rejects `interject`. |
| `trust` | `trusted_operator`, `trusted_system`, `trusted_integration`, `untrusted_external` | No | Public enqueue rejects caller-provided trust. |
| `body` | `MessageBody` | No | Used as-is when present. |
| `text` | string | No | Converted to text body when `body` is absent. |
| `json` | JSON value | No | Converted to JSON body when `body` and `text` are absent. |
| `metadata` | JSON value | No | Stored on the message. |
| `correlation_id` / `causation_id` | string | No | Passed through to the message envelope. |
| `origin` | `channel` or `webhook` for public enqueue | No | Public enqueue rejects operator, timer, system, and task origins. |

### Control actions

| Method | Path | Request body | Success response | Stability | Notes |
|--------|------|--------------|------------------|-----------|-------|
| `POST` | `/api/control/agents/:agent_id/prompt` | `{ text, client_request_id?, expected_incarnation?, work_item_id?, attachments? }` | `{ ok, agent_id, message_id, disposition? }` | Candidate stable | Enqueues a trusted operator prompt with `interject` priority; classifies pre-commit contention (`409` retryable), prior recoverable reconciliation (`503` retryable), post-commit recoverable derived publication (`200` + `WARN`), and unknown/invariant failures (`500` non-retryable). The `200` receipt is issued after durable admission and does not mean execution: activation and bootstrap continue asynchronously. |
| `POST` | `/api/control/agents/:agent_id/wake` | `{ reason, source?, correlation_id?, causation_id? }` | `{ ok, agent_id, disposition }` | Candidate stable | Empty `reason` is rejected. Does not start a stopped agent. |
| `POST` | `/api/control/agents/:agent_id/control` | `{ action, authority_class? }`; `action` is `start` or `stop`. | `{ ok }` | Candidate stable | `authority_class` is currently audit/provenance metadata only. |
| `POST` | `/api/control/agents/:agent_id/current-run/abort` | `{ run_id?, mode?, authority_class? }` | `{ ok, aborted, agent_id, run_id, mode, admission_context, provided_trust }` | Candidate stable | `mode` defaults to `stop_after_abort`; deprecated alias `pause_after_abort` is accepted. |
| `POST` | `/api/control/agents/:agent_id/create` | `{ template?, authority_class? }` | `AgentSummary` | Experimental | Path id names the created agent. |
| `POST` | `/api/control/agents/:agent_id/debug-prompt` | `{ text, authority_class? }` | `{ ok, agent_id, dump }` | Internal/debug | Dumps prompt rendering and should not be a stable automation API. |

### Tasks, work items, and timers

| Method | Path | Request body | Success response | Stability | Notes |
|--------|------|--------------|------------------|-----------|-------|
| `POST` | `/api/control/agents/:agent_id/tasks` | `CreateCommandTaskRequest` | `TaskRecord` | Candidate stable for creation; DTO schema still broad | `serde(deny_unknown_fields)` rejects legacy fields. |
| `POST` | `/api/control/agents/:agent_id/tasks/:task_id/input` | `{ text, authority_class? }` | `TaskInputResult` | Candidate stable route; DTO schema still broad | Delivers operator-authority text to an interactive command task or supervised child-agent task. |
| `POST` | `/api/control/agents/:agent_id/tasks/:task_id/stop` | `{ authority_class? }` | `TaskStopResult` | Candidate stable route; DTO schema still broad | Requests managed-task cancellation. |
| `GET` | `/api/agents/:agent_id/work-items` | none | `WorkItemRecord[]` (default) or `ListWorkItemsResult` (`format=result`) | Experimental read model; CLI schema owner | Query parameters: `limit` (default `50`; clamped to `1..=100` for `format=result`), `filter` (`all`, `current`, `open`, `completing`, `completed`, `queued`, `yielded`, `blocked`, `waiting_for_operator`, `runnable`; defaults to `all` for `format=result`, or maps active/completed filters to storage status for the default array), and `format=result` (returns tool-shaped `ListWorkItemsResult` with `work_items`, `context`, `filter`, `returned`, `total_matching`, and `limit`, used by `holon work-item list`). Omitting `format` preserves the legacy `WorkItemRecord[]` array response. |
| `GET` | `/api/agents/:agent_id/work-items/:work_item_id` | none | `WorkItemRecord` | Experimental read model; CLI schema owner | Used by `holon work-item get`; returns 404 when the id is not found for the target agent. |
| `POST` | `/api/control/agents/:agent_id/work-items` | `{ objective, authority_class? }` | `WorkItemRecord` | Experimental | Creates/enqueues work items. |
| `POST` | `/api/control/agents/:agent_id/work-items/:work_item_id/pick` | `{ reason?, clear_blocker?, authority_class? }` | `PickWorkItemResponse` | Experimental | Sets the current WorkItem focus and can explicitly clear a resolved blocker when `clear_blocker=true` and `reason` is provided. |
| `PATCH` | `/api/control/agents/:agent_id/work-items/:work_item_id` | `UpdateWorkItemRequest` | `WorkItemRecord` | Experimental | Mutates objective, plan status, todo list, and legacy blocker/recheck fields. Empty mutations are rejected. |
| `POST` | `/api/control/agents/:agent_id/work-items/:work_item_id/complete` | `{ report_text, authority_class? }` | `WorkItemRecord` | Experimental | Atomically completes an open WorkItem with `report_text` as its canonical result brief; also finalizes an existing legacy `completing` record. Cancel/delete remains out of scope. |
| `GET` | `/api/agents/:agent_id/timers/:timer_id` | Path `agent_id`, `timer_id`. | `TimerRecord` | Candidate stable route; DTO schema still broad | Returns 404 when the timer id is not found for the target agent. |
| `POST` | `/api/control/agents/:agent_id/timers` | `{ duration_ms?, interval_ms?, calendar_expression?, timezone?, summary?, authority_class? }` | `TimerRecord` | Candidate stable | Creates either a relative/fixed-interval timer or a five-field cron timer. Calendar expression and timezone are required together and are mutually exclusive with duration/interval fields. |
| `POST` | `/api/control/agents/:agent_id/timers/:timer_id/pause` | `{ authority_class? }` | `TimerRecord` | Candidate stable | Idempotent for already-paused timers. Missing timers return 404; completed or cancelled timers return 409. |
| `POST` | `/api/control/agents/:agent_id/timers/:timer_id/resume` | `{ authority_class? }` | `TimerRecord` | Candidate stable | Idempotent for already-active timers. Missing timers return 404; completed or cancelled timers return 409. |
| `POST` | `/api/control/agents/:agent_id/timers/:timer_id/cancel` | `{ authority_class? }` | `TimerRecord` | Candidate stable | Cancels an active or paused timer; idempotent for already-cancelled timers. Missing timers return 404; completed timers return 400 because they already fired. |

`CreateCommandTaskRequest` fields:

| Field | Type | Required | Default / notes |
|-------|------|----------|-----------------|
| `summary` | string | Yes | Task summary. |
| `cmd` | string | Yes | Command line passed to the command task runner. |
| `workdir` | string or null | No | Optional working directory. |
| `shell` | string or null | No | Optional shell. |
| `login` | bool | No | Defaults to `true`. |
| `tty` | bool | No | Defaults to `false`. |
| `yield_time_ms` | integer | No | Defaults to `10000`. |
| `max_output_tokens` | integer or null | No | Bounded output preview budget. |
| `accepts_input` | bool | No | Defaults to `false`. |
| `authority_class` | `AuthorityClass` or null | No | Defaults to operator authority for admitted control-plane requests; recorded in provenance/audit. |

### Workspace and model controls

| Method | Path | Request body | Success response | Stability | Notes |
|--------|------|--------------|------------------|-----------|-------|
| `POST` | `/api/control/agents/:agent_id/workspace/attach` | `{ path, authority_class? }` | `{ ok, agent_id, workspace_id, workspace_anchor }` | Candidate stable | `path` is converted into a workspace entry. |
| `GET` | `/api/control/workspaces` | none | `WorkspaceListResponse` | Candidate stable | Requires control authorization. A declared caller may list only its own bindings; without a caller, select `?agent=<id>` or `?all=true`. The full registry includes unbound entries and marks none active. |
| `POST` | `/api/control/workspaces/repair` | `{ path }` (absolute) | `WorkspaceRepairResponse` | Experimental | Requires control authorization. Returns `repaired`, `unchanged`, or `blocked`; only `repaired` changes one registration. Does not bind or switch any agent. |
| `POST` | `/api/control/agents/:agent_id/workspace/exit` | `{ authority_class? }` | `{ ok, agent_id }` | Candidate stable | Returns agent to default workspace behavior. |
| `POST` | `/api/control/agents/:agent_id/workspace/detach` | `{ workspace_id, authority_class? }` | `{ ok, agent_id, workspace_id }` | Candidate stable | `workspace_id` is trimmed before use. |
| `GET` | `/api/control/agents/:agent_id/workspace/state` | none | `WorkspaceStateResult` | Experimental | Requires control authorization; read-only bindings, active projection, execution roots, and occupancy; parity with the `GetWorkspaceState` tool. |
| `POST` | `/api/control/agents/:agent_id/workspace/switch` | `{ workspace_id?, execution_root_id?, path?, cwd? }` | `SwitchWorkspaceResult` | Experimental | Exactly one selector; unknown selectors and state mismatches return typed 4xx errors. |
| `POST` | `/api/control/agents/:agent_id/worktrees` | `{ workspace_id, branch, base_ref, label?, path?, activate?, on_existing? }` | `CreateWorktreeResult` | Experimental | Mirrors the `CreateWorktree` tool; `path` must be absolute. |
| `POST` | `/api/control/agents/:agent_id/worktrees/remove` | `{ execution_root_id?, path?, return_to?, branch_policy?, merged_into? }` | `RemoveWorktreeResult` | Experimental | Exactly one of `execution_root_id` or `path`; occupancy and unmerged-branch protections unchanged. |
| `POST` | `/api/control/workspaces/:workspace_id/reconcile` | `{ apply? }` | `{ batch_id, workspace_id, applied, summary, roots }` | Preview | Operator control; defaults to a read-only preview. Apply independently rechecks and archives eligible registrations. |
| `POST` | `/api/control/agents/:agent_id/model` | `{ model, reasoning_effort?, authority_class? }` | `{ ok, agent_id, model }` | Experimental | `reasoning_effort` is validated against the selected model's catalog metadata. Codex models may expose `max`; `ultra` is unavailable until Holon implements its orchestration semantics. |
| `POST` | `/api/control/agents/:agent_id/model/clear` | `{ authority_class? }` | `{ ok, agent_id, model }` | Experimental | Clears the agent-level model override. |

### Operator transport integration

| Method | Path | Request body | Success response | Stability | Notes |
|--------|------|--------------|------------------|-----------|-------|
| `POST` | `/api/control/agents/:agent_id/operator-bindings` | `OperatorTransportBindingRequest` | `{ ok, agent_id, binding }` | Experimental | `target_agent_id`, when provided, must match the route `agent_id`. |
| `POST` | `/api/control/agents/:agent_id/operator-ingress` | `OperatorIngressRequest` | `{ ok, agent_id, message_id }` | Experimental | Requires an active binding and matching actor/provider. Enqueues a trusted operator prompt. |

`OperatorTransportBindingRequest` is strict (`deny_unknown_fields`) and
contains `binding_id?`, `transport`, `operator_actor_id`, `target_agent_id?`,
`default_route_id`, `delivery_callback_url`, `delivery_auth`, `capabilities`,
`provider?`, `provider_identity_ref?`, and `metadata?`.

`delivery_auth.kind = "bearer"` requires a non-empty `bearer_token`.
`delivery_auth.kind = "hmac"` is rejected until HMAC signing is implemented.

### Skills

Skill management separates library operations from agent enablement:

| Method | Path | Request body | Success response | Stability | Notes |
|--------|------|--------------|------------------|-----------|-------|
| `GET` | `/api/skills/catalog` | none | `{ catalog: [...] }` | Experimental | Lists all skills in the Skill Library. |
| `GET` | `/api/skills/catalog/:skill_id` | none | skill detail object | Experimental | Returns metadata for a single library skill. |
| `POST` | `/api/skills/catalog/add` | `{ kind }` where `kind` is a `SkillInstallKind` tagged union. | `{ skill_name }` | Experimental | Adds a skill to the library. Errors map to conflict, not found, or timeout. |
| `POST` | `/api/skills/catalog/remove` | `{ name }` | `{ skill_name }` | Experimental | Removes a skill from the library. |
| `POST` | `/api/skills/catalog/reconcile` | `{ name? }` | `{ ... }` | Experimental | Reconciles library with `.skill-lock.json`. |
| `POST` | `/api/skills/catalog/refresh` | `{ }` | `{ ok, catalog }` | Experimental | Refreshes runtime catalog by rescanning local skill roots. Does not reconcile with lock file or fetch remote updates. |
| `POST` | `/api/skills/catalog/check` | `{ name? }` | `{ ... }` | Experimental | Checks library consistency. |
| `GET` | `/api/agents/:agent_id/skills` | none | `{ ok, agent_id, skills }` | Experimental | Lists skills enabled for an agent. |
| `GET` | `/api/agents/:agent_id/skills/:skill_id` | none | `{ ok, skill, content }` | Experimental | Returns an effective skill using the target agent's active execution root as version context. |
| `POST` | `/api/control/agents/:agent_id/skills/enable` | `{ name, copy? }` | `{ ok, agent_id, skill_name }` | Experimental | Enables a library skill for an agent. |
| `POST` | `/api/control/agents/:agent_id/skills/disable` | `{ name }` | `{ ok, agent_id, skill_name, removed_path, still_effective, remaining_effective_source?, remaining_sources?, warning? }` | Experimental | Uninstalls a target agent's local skill installation. Returns `409 skill_not_agent_installed` when only provided by `workspace` or `user_global`, `404 skill_not_found` when absent everywhere, `400 invalid_skill_name` on invalid names, and `409 ambiguous_skill_installation` on duplicate distinct local roots. |
| `POST` | `/api/control/agents/:agent_id/skills/install` | `{ kind }` | `{ ok, agent_id, skill_name }` | Deprecated | Compatibility alias for add/enable. |
| `POST` | `/api/control/agents/:agent_id/skills/uninstall` | `{ name }` | `{ ok, agent_id, skill_name, removed_path, still_effective, compat, remaining_effective_source?, remaining_sources?, warning? }` | Deprecated | Compatibility alias for `/skills/disable` with the same agent-local uninstall semantics and error contract. |

### Webhook & deprecated callback capability ingress

| Method | Path | Inputs | Success response | Stability | Notes |
|--------|------|--------|------------------|-----------|-------|
| `POST` | `/api/inbox/webhooks/:webhook_token` | Capability token in path; arbitrary body; optional standard webhook/dedup headers. | `202 Accepted` `{ ok, binding_id, disposition, entry_id?, position? }` | Capability | Primary webhook ingress backed by Event Inbox (`inbox.db`) and `inbox_wake_bridge`. |
| `POST` | `/api/callbacks/wake/:callback_token` | Capability token in path; arbitrary body. | `202 Accepted` (`Deprecation: true`) `{ ok, binding_id, disposition, entry_id?, position? }` | Deprecated | Compatibility alias routed through Event Inbox; accepts inbox webhook tokens directly or falls back to active legacy `wake_hint` external triggers. |
| `GET` | `/api/control/agents/:agent_id/external-triggers` | Path `agent_id`; query `limit?`, `cursor?`, `fingerprint?`; control-plane auth. | `{ items, next_cursor? }` | Deprecated | Diagnostic list of retained active and revoked legacy triggers with 16-hex `token_fingerprint`; omits tokens and callback URLs. Prefer `/api/control/agents/:agent_id/inbox/webhooks`. |
| `POST` | `/api/control/agents/:agent_id/external-triggers/:external_trigger_id/reveal` | Path `agent_id`, `external_trigger_id`; ordinary control admission as for `ensure`. | `{ external_trigger_id, delivery_mode, token, trigger_url }` | Deprecated | Returns `Cache-Control: no-store`. Returns `409 trigger_not_active` or `409 token_unavailable` when unavailable. |

Body decoding rules:

- JSON content types become `MessageBody::Json`.
- `text/*` content types become `MessageBody::Text`.
- Other typed bodies become JSON with `content_type` and `body_base64`.
- Untyped UTF-8 bodies become text; non-UTF-8 bodies become JSON with
  `body_base64`.

## Shared record shapes to stabilize

The following response types are exposed by multiple endpoints and should be
treated as schema surfaces, not incidental Rust structs:

| Shape | Returned by | Key stability concerns |
|-------|-------------|------------------------|
| `SlimAgentDto` / `AgentSummary` | `/api/agents/:id/status` and `/api/agents/:id` (compact by default; deprecated `?detail=full` for `AgentSummary`, #5336); `/api/agents/:id/state` and agent creation use their documented envelopes. | Identity/profile fields, status enum, model state, workspace fields. `AgentSummary` is only served by the deprecated full detail level. |
| `AgentListEntry` | `/api/agents/list` | Keep lightweight; avoid reintroducing heavy runtime/model payloads. |
| `TaskRecord` | `/api/agents/:id/tasks`, task creation, state snapshot, events | Task kind/status enums, detail truncation, recovery metadata, output references. |
| `WorkItemRecord` | work-item creation, state snapshot, events | State, plan status, plan artifact, todo list, blockers/recheck timestamps. |
| `TimerRecord` | `/api/agents/:id/timers`, `/api/agents/:id/timers/:timer_id`, timer creation, state snapshot | Repeating timer fields and status enum. |
| `BriefRecord` | `/api/agents/:id/briefs` | User-facing delivery vs internal traces. |
| `TranscriptEntry` | `/api/agents/:id/transcript` | Potential provider/tool internals and truncation policy. |
| `StreamEventEnvelope` | events page and SSE stream | Projection/redaction, provenance, payload versioning. |
| `RuntimeStatusResponse` | runtime readiness/status | Startup/runtime config surface and credential redaction. |
| `SkillInstallKind` | skills install | Tagged union variants and local/remote package semantics. |

### v0.38.0 identity migration legacy

`AgentVisibility`, `AgentOwnership`, `PrivateChild`, and `PublicNamed` are
retained only as v0.38.0 migration vocabulary. They are not current public API
identity discriminators. New integrations should use `CreateAgent` for
addressable agent creation and `InvokeAgent` for parent-supervised delegated
execution.

## Detected contract gaps

1. **OpenAPI route/type metadata is still only partially colocated with
   implementation.** Route coverage and schema snapshots now exist, but the
   generated baseline still depends on a conservative OpenAPI table. Phase 2
   moves operation metadata closer to Axum route/type definitions.
2. **Stable DTO schemas need tightening.** Several task, work-item, timer,
   agent, event, and envelope responses are still represented broadly in the
   OpenAPI baseline and should become first-class typed components where they
   are stable client contracts.
3. **Client event presentation needs more real-world coverage.** Display-level
   inclusion rules belong in clients and should be validated against real
   TUI/GUI sessions; the server returns raw envelopes.
4. **WorkItem mutation APIs now cover focus/update/complete.** HTTP can
   list/get/create/enqueue, pick focus, update objective/planning/blocker
   fields, and complete work items. Cancel/delete remains intentionally out of
   scope until a distinct lifecycle contract is needed.
5. **Timer lifecycle APIs now cover pause, resume, and cancellation.** HTTP can
   create, list, get, pause, resume, and cancel timers. Delete/purge remains out
   of scope.
6. **Deployment guidance still needs hardening.** The HTTP ingress trust/auth
   table is documented, but production-facing guidance should still describe
   when to use bearer mode, local mode, callback capabilities, and dedicated
   operator adapters.
7. **Tool schema is a separate API surface.** Built-in tool input/result schemas
   now have their own checked inventory; this HTTP inventory should link to it
   rather than duplicate it.

## Tracking issues

Milestone 8 baseline issues are complete. Phase 2 follow-up issues are grouped
under the same
[`CLI/API Stability Contracts`](https://github.com/holon-run/holon/milestone/8)
milestone and tracked by
[#1444](https://github.com/holon-run/holon/issues/1444).

| Issue | Scope |
|-------|-------|
| [#1438](https://github.com/holon-run/holon/issues/1438) `api: migrate OpenAPI baseline to aide route/type metadata` | Move OpenAPI operation metadata closer to route and DTO definitions. |
| [#1439](https://github.com/holon-run/holon/issues/1439) `api: tighten OpenAPI DTO schemas for stable read models` | Replace selected generic JSON schemas with typed stable DTO schemas. |
| [#1443](https://github.com/holon-run/holon/issues/1443) `events: define stable operator-facing event payload subset` | Version/document stable event fields. Event payloads are the protocol standard; clients own display-level filtering. |

## Suggested next work

1. Migrate the OpenAPI baseline toward `aide` route/type metadata
   ([#1438](https://github.com/holon-run/holon/issues/1438)).
2. Tighten DTO schemas for stable read models and control-plane results
   ([#1439](https://github.com/holon-run/holon/issues/1439)).
3. Define the stable operator-facing event payload subset
   ([#1443](https://github.com/holon-run/holon/issues/1443)).
