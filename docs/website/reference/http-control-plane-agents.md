---
title: "HTTP: Agents"
summary: HTTP endpoints for inspecting agents, reading briefs and event streams, and creating, repairing, or deleting agents.
order: 20.1
---

# HTTP: Agents

List and inspect agents, read briefs, conversations, transcripts, and event streams, and create, rename, repair, or permanently delete agents.

See [HTTP control plane](./http-control-plane.md) for authentication, ingress trust boundaries, and discovery endpoints.

## Agents

**`GET /api/agents/list`** — List agent entries

Returns lightweight public agent entries for selection and navigation without
loading full per-agent runtime summaries.

**`GET /api/agents/:id/status`** — Single agent status

Returns the compact public agent status projection by default. Pass
`detail=full` to return the complete `AgentSummary` read model. `detail=full`
is deprecated (#5336): it is still served unchanged during the deprecation
window and will be removed in a future breaking release; prefer compact plus
the dedicated queries listed in
[Full status deprecation](./full-status-deprecation.md). The same applies to
`GET /api/agents/:id` and the default-agent alias `GET /api/status`.

**`GET /api/agents/:id/state`** — Lightweight agent state bootstrap

Returns a bounded bootstrap page: agent summary, session info (current run,
pending count), active task summaries, recent timers, slim work items, waiting
intents, external triggers, and workspace occupancy. Operator notifications,
execution details, task details, and full work item records are available from
events or dedicated routes.

**`GET /api/agents/:id/briefs`** — Recent briefs

Returns recent briefs (acknowledgements and results) for the agent.

**`GET /api/agents/brief-read-states`** — All agent brief read states

Returns authoritative brief read cursors and exact unread counts across all
visible public agents for the caller's principal and visibility scope.
Used by web and mobile clients to keep unread badges synchronized.

**`GET /api/agents/:id/brief-read-state`** — Single agent brief read state

Returns the authoritative brief read cursor (`read_through_event_seq`), event head,
and unread count for the specified agent.

**`POST /api/agents/:id/brief-read-cursor`** — Advance brief read cursor

Monotonically advances the caller's brief read cursor for an agent. Requested
cursors beyond the committed event head are clamped to that head. Request body:

```json
{ "read_through_event_seq": 42 }
```
Returns `MarkBriefReadResult` containing `applied_read_through_event_seq` and the updated `BriefReadState`.

## Conversations

**`GET /api/agents/:id/conversation`** — Conversation read-model summary

Returns conversation overview, current turn state, and visible message history.

**`GET /api/agents/:id/conversation/stream`** — Stream conversation updates

Server-sent events stream for active conversation turns, message streaming, and model thoughts.

**`GET /api/agents/:id/turns/:turn_id/activities`** — Turn activities detail

Returns fine-grained tool calls and internal activities for a specific conversation turn.

## Events and transcripts

**`GET /api/agents/:id/events`** — Event log

Returns recent runtime events (turn entries, system events). Query parameters:

| Param | Description |
|-------|-------------|
| `before_seq` | Return events with durable `event_seq` lower than this value |
| `after_seq` | Return events with durable `event_seq` higher than this value |
| `limit` | Max events to return (default 128) |
| `order` | `asc` or `desc` (default) |
| `event_kind` | Optional exact event-kind inclusion filter |

The JSON response is an `EventsPageResponse`:

| Field | Contract |
|-------|----------|
| `events` | Array of full-payload `StreamEventEnvelope` records matching the optional `event_kind` filter |
| `oldest_seq` / `newest_seq` | Lowest/highest durable `event_seq` in the returned page, or `null` for an empty page |
| `next_before_seq` / `next_after_seq` | Exclusive scan continuation: last consumed candidate for descending/ascending pages respectively, only when the corresponding `has_older` / `has_newer` is true and the scan advanced; otherwise `null` |
| `cursor_seq` | Raw event-log high-watermark captured while serving the page; clients can start the raw stream after this cursor |
| `has_older` / `has_newer` | Whether more records remain before/after the page; in the scan direction, a budget-limited scan may conservatively report more candidates |
| `order` | Echoes the requested order |
| `limit` | Effective limit after server clamping |

`before_seq` and `after_seq` are exclusive cursors. When both are supplied, the
page contains events where `after_seq < event_seq < before_seq`. Event pages are
loaded from the durable event log, so an unknown cursor can yield an empty page
rather than a cursor error.

The scan and payload budgets can produce short or empty pages with a non-null
continuation. For `order=desc`, continue with `before_seq=next_before_seq`; for
`order=asc`, use `after_seq=next_after_seq`. Preserve the filter, order, and the
other bound. These cursors reflect consumed candidates, not returned event
boundaries or unconsumed lookahead. Do not stop solely because `events` is empty,
or substitute `oldest_seq`, `newest_seq`, or the SSE `cursor_seq`. Reject a
non-advancing continuation to avoid loops. The opposite-direction continuation
is always `null`; this does not imply its `has_*` flag is false. The
scan-direction continuation is `null` on exhaustion. Older responses may omit
these additive nullable fields.

Each page consumes at most **256 candidates** after safe kind selection and
**8 MiB** of canonical JSON's original UTF-8 input bytes, admitted before
hashing, JSON node traversal, and decoding. Exactly 8 MiB is allowed.
Legacy/mismatched candidates still require canonical verification and count
even if they do not match. A candidate that cannot fit the remaining budget is
not consumed; a single unconsumed lookahead never advances continuation.
These budgets do not bound total memory or wall-clock time.

If the first candidate exceeds the entire 8 MiB budget, the request fails with
HTTP **500**, `code=event_page_resource_exhausted`, `domain=runtime`, and
`retryable=false`, using the existing error envelope without event content or
successful-page continuation. Do not automatically retry the same cursor.
Earlier pages can succeed, but that oversized record cannot currently be read
through this interface; it is not skipped, truncated, or admitted over budget.

**`GET /api/agents/:id/events/stream`** — Server-sent events

SSE stream of raw agent events. Supports `after_seq` and `limit` query params.
The SSE `id` field is the per-agent durable `event_seq`, and the
SSE `event` field is set to the raw audit event kind (e.g. `turn_entry`,
`wake_requested`, `task_create_requested`), not a limited set of names.

Each SSE `data` frame is a JSON `StreamEventEnvelope` with these stable fields:

| Field | Contract |
|-------|----------|
| `id` | Audit event id. This is not the SSE frame id. |
| `event_seq` | Per-agent durable sequence number; equal to the SSE `id` field |
| `ts` | RFC 3339 timestamp |
| `agent_id` | Agent that owns the event log |
| `type` | Raw audit event kind; equal to the SSE `event` field |
| `provenance` | Stable provenance fields extracted from the raw payload when present |
| `payload` | Full event payload |

When `after_seq` is omitted, the stream starts after the current tail and only
emits future events. When `after_seq=0`, it replays from the beginning of the
current replay window. For non-zero `after_seq`, the cursor must still be inside
the replay window; otherwise the route returns `404` with `code:
cursor_not_found` and `after_seq`/`event_seq` extension fields before opening
the SSE stream. If an already-open stream falls behind the replay window, the
server closes that stream. Clients must treat EOF as a possible gap signal,
fetch durable event pages after the last contiguous SSE `id`, and then reopen
the stream from the recovered high-watermark.

**`GET /api/events/stream`** is a live-only stream across public agents. It has
no global durable cursor or historical replay. If its receiver lags, the server
closes the stream; clients must backfill each affected agent from that agent's
last contiguous `event_seq` before reopening the global stream.

Filtering behavior:

- Event payloads are always included in full.
- `/api/agents/:id/events` may use `event_kind` to select one raw event kind.
- Pages and streams do not apply operator display levels; clients filter locally.

Migration note:

- This is a breaking event API change from the earlier projection contract.
  Remove `projection=operator` and `projection=local_debug` query parameters.
- `StreamEventEnvelope.projection` is no longer present. Clients that checked
  `projection.raw_payload_included` should treat all event envelopes as
  full-payload envelopes.
- Remove server-side display-level query parameters. There is no compatibility
  period; unsupported query parameters are rejected.
- To reproduce operator-facing density, apply presentation filtering locally to
  pages and to `/api/agents/:id/events/stream`.

**`GET /api/agents/:id/transcript`** — Turn transcript

Returns the current turn transcript entries.

## Run control and agent creation

**`POST /api/control/agents/:id/control`** — Control action

Sends a control action. Request body:

```json
{ "action": "stop", "authority_class": "operator_instruction" }
```

**`POST /api/control/agents/:id/current-run/abort`** — Abort current run

Aborts the current agent run loop. New callers should use
`mode: "stop_after_abort"`. The legacy `pause_after_abort` value is accepted as
a compatibility alias and is treated as `stop_after_abort`.

```json
{ "mode": "stop_after_abort" }
```

**`POST /api/control/agents/:id/create`** — Create agent

Creates a new agent managed by the host. The agent id comes from the URL path.

```json
{ "template": null, "authority_class": "operator_instruction" }
```

Optional `initial_response_language` (BCP-47 tag or POSIX locale) is a one-time
hint for the language of the new agent's first default bootstrap reply. This
endpoint always creates the agent through the default bootstrap initialization
turn and rejects unknown request fields, so it accepts no explicit
`initial_message` and the hint always applies to that reply. The hint is stored
as runtime-owned bootstrap metadata; it never becomes an agent preference,
identity field, or persisted communication guidance, and unmapped values are
dropped rather than failing the request.

Creating an id whose deletion job fully completed starts a new incarnation
(`identity.incarnation` increments; the old state is never revived). While a
deletion is still in flight or failed, the request fails with
`409` / `deletion_incomplete`.

**`GET /api/control/agents/tree`** — Agent hierarchy tree

Returns the full tree of agents, including public self-owned agents and supervised child subagents with lineage relations.

**`GET /api/control/agents/:id/detail`** — Canonical agent detail

Returns complete canonical projection for an agent: identity, display name, incarnation, configuration, model override, state, and lineage.

**`PATCH /api/control/agents/:id/name`** — Rename agent display name

Updates the display name of a public self-owned agent. The canonical `agent_id` remains unchanged.

```json
{ "name": "Lead Reviewer" }
```

## Repair

**`POST /api/control/agents/:id/repair`** — Repair agent bootstrap

Retries incomplete post-create bootstrap steps (template files, workspace binding, initial message) without recreating the agent identity.

**`POST /api/control/agents/:id/quarantine/retry`** — Retry constructor-quarantined agent

Re-runs normal constructor and bootstrap validation for an agent incarnation quarantined during construction because its current provider recovery evidence could not be verified. It does not repair or bypass evidence; if validation still fails, the agent remains quarantined. Requires trusted local control or authenticated operator control, and fails with `agent_not_constructor_quarantined` unless the current incarnation is in constructor quarantine.

Response:

```json
{ "status": "recovered", "agent_id": "main", "incarnation": 1 }
```

## Deletion and recovery

**`DELETE /api/control/agents/:id`** — Permanently delete agent

Fences an agent and creates or returns its durable deletion job
(`AgentDeletionResponse`). Pass `cascade_supervised_children: true` in the
request body (legacy alias `cascade_private_children` is still accepted) to
also delete attached supervised subagents (`Active | CleanupRequired`
supervision with `SupervisionAttached` lifecycle; independent agents with
lineage are never cascaded), and `archive: true` to export private history and
AgentHome before cleanup. Supplying `expected_incarnation` without `force`
selects the generation-fenced safe cleanup path shared with the `DeleteAgent`
tool and may return an advisory `caller_supervision_warning`.

Supplying `force: true` targets any non-default agent via control-plane
admission; the configured default and default-kind targets remain forbidden:

- **Preview** (`"force": true, "dry_run": true`, with optional
  `expected_incarnation`, `cascade_supervised_children`, and `no_archive`):
  runs a read-only impact preview with zero side effects and returns
  `ForceDeletePreviewResponse`, including a scope-bound `confirmation_token`.
- **Execution** (`"force": true, "confirm": true, "expected_incarnation": <N>, "reason": "..."`,
  with optional `confirmation_token`, `cascade_supervised_children`, and
  `no_archive`): validates target eligibility, cascade requirements,
  existing-job policy conflicts, confirmation scope, and non-abortable live
  blockers before aborting any live turn, so a rejected request never stops
  work; archives user deliverables by default (`no_archive: true` opts out;
  cannot combine with `archive`); and records a durable
  `agent_force_delete_requested` audit. For a stopped or stuck job
  (`needs_attention`, `quarantined`, `retryable_failed`) or orphaned
  `Deleting`/`Deleted` state, `force: true` takes over the existing job in
  place on its original `deletion_id` and records `force_delete_takeover`; it
  still rejects an in-flight different-policy job, a stopped archive-enabled
  `Archive` job, and `no_archive` against an archive-enabled job. Conflicting
  workspace-root registrations are isolated as retained resources, and an
  AgentHome containing linked Git checkouts is retained; if it still exists
  when the released ID is recreated, the runtime moves it into the agent
  quarantine directory before bootstrapping.

**`GET /api/control/agents/:id/delete-status`** — Query deletion job status

Returns the current `identity` and deletion `job` (`pending`, `running`,
`retryable_failed`, `needs_attention`, `quarantined`, `completed`, or
`abandoned`). `needs_attention` indicates a stopped deletion waiting on an
operator ownership or cleanup decision; `quarantined` indicates a force-delete
job that reached its logical terminal state (the identity is no longer admitted
and is hidden from the normal roster) while physical cleanup could not be
proven and durable blocker evidence remains for operator recovery. When a job
is parked in `needs_attention` or `quarantined`, inspect `job.required_input`
(and `job.quarantine` when quarantined) for the operator decision
needed.

**`POST /api/control/agents/:id/deletion/resolve`** — Resolve a stopped deletion

Resolves an agent deletion job parked in `needs_attention` or `quarantined`
(or post-deletion residue for `quarantine_worktree`). Existing decisions apply
to both parked statuses where valid for the blocked phase. A stopped job can
also be taken over in place by `DELETE /api/control/agents/:id` with
`force: true`; `force_delete_takeover` records that transition while
in-flight different-policy exclusion remains enforced. Supported `decision`
values:

- `"abandon"`: gives up on the deletion, marks the job `abandoned`, returns the
  agent identity to `Active`, and returns any remaining manual `cleanup` scope.
  Only valid **before** the irreversible cleanup boundary is crossed. Once the
  job has passed `index` (`home` or `finalize`), or once the runtime has
  observed the private-history purge proof even while the job phase is still
  `index`, `"abandon"` is rejected with `409 Conflict`
  (`irreversible_cleanup_started`) and the identity can never return to
  `Active`. Past that boundary, `job.required_input` reports
  `retry_quarantined` for `retry_budget_exhausted` stops and
  `repair_reconcile` for `terminal_invariant` stops (use
  `decision.retry_quarantined` or `/api/control/agents/:id/deletion/repair`).
- `{"quarantine_worktree": {"execution_root_id": "..."}}`: preserves the
  checkout, resolves an exact blocked registration without touching files or
  branches, and resumes a Workspace ownership stop or releases post-deletion
  residue.
- `{"resume_workspace": {"incarnation": <N>, "deletion_id": "...", "execution_root_id": "..."}}`:
  retains an unowned registration and resumes only the specified deletion job
  after verifying checkout absence on disk and in Git.
- `{"retain_conflicting_root": {"incarnation": <N>, "deletion_id": "...", "execution_root_id": "..."}}`:
  isolates a conflicting root registration untouched without mutating Git or
  disk and releases only proven stopped-target references so the original job
  can continue.
- `{"reverify_workspace": {"incarnation": <N>, "deletion_id": "..."}}`:
  re-verifies a stopped Workspace occupancy conflict or legacy `released_at`
  format false-positive on the original job against current evidence without
  skipping phases or resetting the retry budget.
- `{"retry_archive": {"incarnation": <N>, "deletion_id": "..."}}`: retries a
  failed archive phase on the original job without changing its sealed archive
  destination.
- `{"retry_quarantined": {"incarnation": <N>, "deletion_id": "..."}}`:
  explicitly retries a force-delete job parked in `quarantined`.
- `{"migrate_handoff_policy": {"incarnation": <N>, "deletion_id": "...", "expected_from_policy_version": 1, "target_policy_version": 2, "reason": "...", "confirmation_token": "..."}}`:
  migrates a paused pre-handoff Workspace deletion job from `policy_version` 1
  to 2 after read-only preflight confirmation without skipping Workspace.

```json
{ "decision": "abandon" }
```

**`GET /api/control/agents/:id/deletion/repair`** — Inspect deletion repair state

Operator-scoped, read-only inspection (`Cache-Control: no-store`) of an agent
in historical deletion limbo or with a stopped or in-progress deletion state.
It never mutates identity, deletion, audit, queue, task, or workspace state.

Returns `AgentDeletionRepairResponse` (`applied: false`, `dry_run: true`,
`idempotent: false`, `agent_id`, `diagnostic`, `before`, `after`; `audit_id` is
omitted on `GET`). The `diagnostic` object holds the evidence snapshot needed to
apply a repair: `expected_incarnation`, `deletion_id`, `observed_phase`,
`identity_revision`, `job_revision`, `evidence_revision`, and `evidence_hash`.
It also reports `safe_to_repair`, `irreversible_cleanup_started`, `verdict`
(`repair_required`, `manual_intervention`, or `blocked_workspace_handoff`),
`next_action` (`repair_reconcile`, `inspect_only`, `retry_quarantined`, or
`manual_intervention`), `blockers`, and `confirmation_token` (present when
`safe_to_repair` is `true`). Returns `409 Conflict`
(`deletion_repair_blocked` with `blockers: ["not_in_historical_limbo"]`) when
the agent has no historical limbo, stopped, or in-progress deletion state to
inspect.

**`POST /api/control/agents/:id/deletion/repair`** — Dry-run or apply deletion repair

Operator-scoped repair/reconcile endpoint accepting `AgentDeletionRepairRequest`.
`apply` defaults to `false` (dry-run). Both dry-run and applied requests write
an `agent_deletion_repair` audit record and return `audit_id`. Setting
`apply: true` requires the exact evidence snapshot from the inspection plus the
`confirmation_token`:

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

`observed_phase` accepts `fence`, `quiesce`, `ingress`, `scheduler`,
`workspace`, `archive`, `index`, `home`, or `finalize`. Applying a repair
moves the identity to `Deleting` and the job to `pending` at the observed phase
without moving the phase backward, notifies the deletion coordinator, and never
restores `Active` or bypasses Workspace handoff. Returns
`AgentDeletionRepairResponse` with `applied`, `dry_run`, `idempotent`,
`agent_id`, `diagnostic`, `before`, `after`, and `audit_id`. Replaying an
applied request with the same evidence and token (while runtime presence is
unchanged) returns the original response with `idempotent: true`. Fails closed:

- `409 Conflict` (`stale_repair_evidence`): any evidence field,
  `confirmation_token`, or runtime presence changed; rerun `GET` inspection and
  apply with current evidence.
- `409 Conflict` (`deletion_repair_blocked`, with `blockers` when present):
  active runtime, unsettled Workspace handoff, residual tasks or queue entries,
  missing deletion job, or a non-repairable state prevents apply.

**`GET /api/control/agents/:id/deletion/migrate-policy-preflight`** — Preflight handoff policy migration

Read-only preflight for migrating a paused pre-handoff Workspace deletion job
from `policy_version` 1 to 2. Query parameters: required `expected_incarnation`
and `deletion_id`, and optional `target_policy_version` (defaults to `2`).
Returns eligibility, reason code, and the evidence-bound `confirmation_token`
required by `decision.migrate_handoff_policy`.

**`GET /api/control/agent-deletions`** — List parked deletions

Lists deletion jobs parked in `needs_attention` or `quarantined` with
diagnostics (`deletion_id`, `agent_id`, `phase`, `attempts`, `failure_kind`,
`last_error`, `workspace_conflict`). Query parameter `status` accepts
`needs_attention` or `quarantined` and rejects any other value with `400 Bad
Request`; omitting `status` returns jobs in both `needs_attention` and
`quarantined`.

**`GET /api/control/agent-deletions/{deletion_id}`** — Get durable deletion record

Returns the durable deletion record (`AgentDeletionRecordResponse`), including
any `agent_force_delete_requested` audit, handoff policy and migration
metadata, terminal identity status, recovery decisions, and resource counts.
Survives AgentHome removal, runtime-history GC, and same-ID reincarnation.

**`GET /api/control/agent-deletions/resources`** — List deletion resources

Authenticated operator only. Lists unresolved deletion resources after identity
completion by default. Query parameters:

- `deletion_id` and `incarnation` (supplied together): return historical
  resources for that deletion, including settled roots.
- `include_incomplete=true`: widen the read-only view to include handed-off
  records before identity completion (disposal stays forbidden until identity
  completion).
- `execution_root_id`: optional exact filter for one execution root.

**`POST /api/control/agent-deletions/resources`** — Retry one retained root

Authenticated operator only. Accepts one versioned retry for an eligible
retryable retained root after identity completion:

```json
{
  "deletion_id": "del-abc123",
  "incarnation": 1,
  "execution_root_id": "git_worktree_root:ws_1:/repo/path",
  "expected_version": 2
}
```

Returns `202 Accepted` with `{"accepted": true}`, or `409 Conflict` for a stale
version or ineligible resource. Never forces removal or reopens identity
deletion.
