---
title: RFC: Conversation Read Model
date: 2026-09-13
status: accepted
---

# RFC: Conversation Read Model

## HTTP cache boundary for agent reads (2026-10-24)

Agent state, identity detail and event-page routes return `Cache-Control:
no-store` on success and handler errors, including deletion tombstones. These
URLs can name a replacement incarnation; an HTTP cache must not preserve a
previous identity's response. The GUI also requests event pages with
`cache: "no-store"` (as it already does for identity and state), bypassing any
negative responses cached before this server policy was deployed.

This does not change deletion/503 semantics, incarnation fences, conversation
ETag revalidation, application-level caches or static asset caching.

## Incarnation-bound delivery (2026-10-16)

Conversation records are keyed by agent id, while reads and cursors remain
incarnation-bound. Deletion now clears private history before admitting a
replacement; explicitly exported history is not mounted into its conversation.
A new canonical turn allocates
`max(persisted agent counter, retained turn indices, 0) + 1` in the same writer
transaction that saves AgentState, TurnRecord and input assignments. Only a
successful commit may publish the new in-memory turn or start provider work.
Allocation preserves incarnation, execution-binding and expected-state fences;
it is not execution admission. A same-turn retry preserves its identity without
replacing accumulated evidence or rolling back a later turn. Integer exhaustion
fails explicitly. Existing historical ties remain readable and are not renumbered.

`agents.conversation-incarnation.v1` explicitly negotiates incarnation-bound
reads. Clients send `x-holon-expected-incarnation` on summary, activities, Brief,
locate and stream requests, and on agent work-item list/detail plus task detail
reads (task status, task output, tool execution, timers). Successful
conversation responses (including conditional 304) carry `x-holon-agent-id`
and `x-holon-agent-incarnation`. Missing or mismatched bindings are terminal
protocol errors for a negotiated conversation client, not permission to fall
back to an unbound result.

The binding comes from the **same SQLite read transaction** as the projected
data, not an identity lookup before or after it. Admission compares the expected
incarnation with that transaction's binding before returning any data or 304.
An already admitted old snapshot may finish after replacement; it remains
labelled with its old identity and can never contain the replacement's data.
Cursor bindings include incarnation separately from the shared visibility scope,
so old history/detail/resume cursors cannot be reused for a replacement.
Pre-capability cursors require one fresh bootstrap after upgrade; an absent
incarnation decodes as zero and fails binding validation.

### Ordinary resource identity fence (2026-10-31)

Ordinary agent resources (work-item list/detail, task status, task output,
tool execution, timers, recent tasks) use the request precondition as the
contract, not a response-header gate. The GUI sends
`x-holon-expected-incarnation` and the daemon admits it inside the same read
transaction as the data, returning `409 conversation_identity_changed` on a
real mismatch. A 200 response means that precondition passed. These responses
still carry `x-holon-agent-id` and `x-holon-agent-incarnation` bound to the
data's snapshot identity for diagnostics and existing consumers, but the GUI
does not treat a missing or mismatched ordinary-resource identity header as
an identity change. That earlier client-side rule misread a plain 200 without
the headers (#3849) as `agent_incarnation_mismatch` and blocked live agent
pages. Late responses from an old identity are discarded client-side by the
refresh request generation, which keys commits on agent id plus incarnation.
Web and daemon ship together; mixed-version combinations are out of scope.

A stream binds to its initial transaction's identity, even for legacy callers.
Every SSE data frame, including batch begin, changes, checkpoint and reset,
carries `agent_id` and `agent_incarnation`. Each recovered transaction must match
that binding before any of its units are queued. Replacement/deletion terminates
the stream with `agent_identity_changed` for callers negotiating the binding via
`x-holon-expected-incarnation`; unnegotiated callers receive the existing
`agent_not_found` reset instead. An idle stream also checks lifecycle
on its recovery timer. It never follows a new incarnation. Queued old data stays
old-labelled; incomplete batches never advance a checkpoint.

The SDK decodes both reset reasons. Its Controller stops rather than re-bootstrap
across an identity loss, clearing turns, checkpoint, details, Briefs, and persistent
caches even without `expectedIdentity`. A bound client remains invalidated and
cannot accept the replacement identity.

The SDK validates HTTP bindings after decoding and each stream frame before
assembly/controller delivery, retaining cancellation and terminal invalidation.
The GUI removes post-decode identity requests only after exact capability
negotiation and use of this validating SDK client. Legacy servers retain strict
post-decode identity checking; unknown capabilities do not enable this path.
This does not change operator-input `expected_incarnation` admission, cache
authorization, or the existing runtime/epoch/visibility fences.

This binding identifies the admitted read, not the creation identity of every
historical record. The deletion lifecycle clears the prior identity's private
history before replacement, without adding per-record incarnation partitions.
The fence still prevents old clients, cursors and streams from following the
replacement. Ordinary reads do not automatically repair ambiguous legacy data.

## Canonical source location and bidirectional history (2026-10-14)

The read model also serves `agents.conversation-locate.v1` and
`agents.conversation-history-bidirectional.v1`. Search retains canonical
`source_ref`, not history, activity, or stream cursors. Resolving the source
again is required after runtime, epoch, or visibility-scope changes.

`POST /api/agents/{agent_id}/conversation/locate` accepts
`{source_ref, limit?}` (`1..100`, default `30`). Message and Brief identity
lookups are agent-scoped. Messages resolve through canonical
`conversation_input_assignments`; Briefs resolve through their persisted
`turn_id`. Neither timestamps, adjacent records, `message_seq`, nor a caller's
current WorkItem can establish turn ownership.

The response includes `schema_version`, `query_version`, `agent_id`, `status`,
canonical `source_ref`, `target`, `reason`,
`runtime_id`, `event_log_epoch`, `visibility_scope_id`, and nullable `window`.
`target` is a tagged union: `input_message` carries `message_id`, nullable
`turn_id` and `activity_id`; `brief` carries `brief_id` and nullable `turn_id`.
Unrelated IDs are absent. These are hydration identities, not
event cursors. A located source returns its exact owner in a bounded,
approximately centered conversation summary window.
The located message is always included in its owner turn's initial `inputs`,
even when the ordinary summary's 128-input bound would omit it. In that case
only the bounded visible identities and the exact canonical assignment are
rehydrated in canonical order; the window may carry one extra input, retaining
`inputs_truncated` to signal other omitted inputs. Brief IDs have a strict
64-per-turn canonical limit rather than silent summary truncation.
Pending queue input
returns `pending`, a target without an invented owner, and a summary containing
up to 100 pending inputs, always including the exact target in canonical order
even beyond the ordinary pending-summary cap. This bounded locate window does
not change the ordinary summary endpoint's count-limit error contract.
Valid non-conversation refs return `source_only` with reason
`non_conversation_source`; legacy sources without canonical ownership return
`source_only` with `unattributed_source` or `owner_turn_unavailable`. Unknown
or cross-agent message/Brief identities return the same typed 404. Invalid refs
and limits return typed 400 errors.
This location version resolves default message/Brief search sources; explicit
turn/tool references return `source_only` with
`unsupported_conversation_source`, rather than claiming to locate an input or
result. Their existing authorized source-detail entry points remain available.

`GET /api/agents/{agent_id}/conversation` accepts mutually exclusive `before`
and `after`. Both are opaque authenticated history cursors, with distinct cursor
kinds, bound to runtime, agent, epoch, visibility scope, schema/query versions,
and a fixed turn membership upper bound. The `after` history cursor is **not**
a stream checkpoint. Both directions seek directly by native
`(turn_index, turn_id)` ordering and hydrate only bounded read-model rows;
locating never paginates or scans the entire conversation to find its target.

Summary windows retain existing fields and add `next_after_cursor` and
`coverage: {first_turn_key, last_turn_key, membership_upper_bound, has_older,
has_newer, reaches_oldest, reaches_latest}`.
`has_more` retains its existing older-history meaning. Coverage and
`reaches_latest` describe the cursor's fixed membership, not turns inserted
after the initial window. Clients retain the independently synchronized live
tail and explicitly reconcile to it when they reach that boundary, rather than
promoting a focus window into a complete history cache. Active turn summaries,
pending input, and stream checkpoints still come from the same committed view;
stream event heads always come from the event ledger, never message sequences.

Locate has the same authentication, active-Agent identity check, read transaction,
timeout, count, and serialized-response budgets as summary reads. Activity
reads remain older-only and reject `after`; their identities and cursors must
not be substituted for history cursors. Neither navigation API writes Brief
read markers or changes unread authority.

Summary snapshots (including locate windows) can include `system_notices`:
at most eight unassigned disk-monitor messages for the target agent, newest
first. These notices carry a message ID, creation time, subsystem, and display
text (at most 1,024 characters); the original structured metadata remains in
message evidence. The list is independent of the turn window and is omitted
when empty. Notices create no turns, pending inputs, or stream batches. A new
summary snapshot is required to see newly written notices.

As of 2026-10-14, conversation summary, activities, locate, shadow and stream
reads are not restricted to public agents. Like brief and status reads, they
accept explicitly targeted active private agents under the existing route
authentication. This does not add private agents to the public roster or expand
activation/control permissions. Cursor agent/principal/runtime/epoch bindings
and cross-agent source checks remain unchanged.

## 1. Summary and status

Propose a read-only conversation surface for the Web GUI:

**Page by native turn, present results as briefs, load activity by turn.**

The initial history request returns turn summaries, not historical verbose
events. Active turns receive live activity. Opening a brief's execution details
loads the associated turn's activity on demand. Folding, animation, and manual
expansion preferences remain client decisions.

This RFC was accepted for phased implementation on 2026-09-13. Sections 3-7
define the normative v1 contract. Concrete DTO field names and hard limit values
may be refined without changing the lifecycle, consistency, or compatibility
boundaries frozen here.

The initial server implementation did not modify the existing `web-gui`. The summary and
detail reads and the conversation change stream are implemented by the Rust
runtime. An independent Web/TypeScript protocol SDK remains available for a
later phase and GUI integration WorkItem. Actual Codex/ChatGPT App folding
behavior has not been verified and is not a prerequisite for this interface.

As of 2026-09-14, the v1 server and independent SDK implementation also include
the compatibility and observability phase: fail-closed control/schema/query
version checks, bounded metadata-only shadow diagnostics, label-free
conversation metrics, and recovery fixes for long active turns, live terminal
summaries, and legacy ownership/result mappings. The existing `web-gui` remains
unchanged and no second event ledger has been introduced.

As of 2026-09-15, the Web GUI consumes the SDK turn read model. Its reading,
folding, and scrolling behavior is documented in [the GUI design contract](../../web-gui/DESIGN.md#conversation-reading-contract).
The display-summary refinement below keeps the existing v1 wire shape.

### TUI consumption contract

The TUI adopts the same versioned conversation summary, activity, and change
stream resources as the Web GUI. Default agent navigation reads the public
roster (`/agents/list` for bootstrap, `/agents/snapshot` for refresh), not the
complete operator tree. Private child identities remain available to explicit
control-plane inspection; they are not default conversation navigation entries.

State bootstrap, refresh and recovery read `/state` without waiting for a raw
event page. Conversation owns the first page and all historical navigation;
while unavailable the client shows loading/recovery rather than falling back to
`/events`. Replacing State for the same agent incarnation must not restart its
Conversation observer or discard loaded history and scroll anchors.

As in the Web GUI, Conversation readiness, a committed scope/`through_seq`
change (including an empty change batch), and stream reconnection invalidate
the selected agent's State view. Checkpoints are refresh hints, not an atomic
State watermark. Coalesce hints for 300ms, allow one State request in flight,
retain hints received during that request, and start automatic reads no more
often than every 5s. Poll only the selected agent: 5s while running or with
active tasks, 30s otherwise. Failures retain the last successful view and retry
with bounded backoff. Explicit refresh may bypass the automatic interval but
not failure backoff. These rules provide eventual convergence even when an
immediate read hits an older server cache; they do not promise atomic snapshots
across resources.

Normal conversation navigation does not attach `/events/stream`. The Raw Events
overlay attaches it on demand for a bounded, live diagnostic tail only, and
detaches on close. Diagnostic payloads never reduce into State or Conversation.
Diagnostic reconnect/cursor expiry must not reset Conversation or block State
refresh. Selection generations fence late diagnostic events and disconnects.

The TUI has one conversation page rather than separate result and execution
pages or an operator-selected display level. Historical turns load summaries
and canonical Briefs without replaying verbose event history. Active turns
load bounded activity and receive live changes. Working belongs to the turn,
not each activity: there is one running header and static assistant/tool rows.
A canonical terminal execution state stops Working immediately, independently
of result hydration. Retain already visible details while awaiting a readable
Brief; expose result loading/failure as static status. When the Brief body is
available, display it outside the detail group and fold that group in the same
draw. Do not wait for `settled`, delete details at execution stop, or fold an
active turn merely because an early Brief exists. Explicit no-result outcomes
retain typed terminal notices rather than an indefinite result wait.

`Ctrl+O D` opens a turn/task-result inspector. Manual expansion takes precedence
over automatic folding, including while reading the inspector. Historical
navigation still reads summaries/Briefs only; details and tool execution DTOs
are fetched on demand, not through an N+1 historical prefetch. Retain at most
16 detail turns (live turns are not evicted), 300 activities per turn and 128
tool records. Tool records are keyed by execution identity and activity revision.
Agent/snapshot/runtime-scope resets discard cached detail and fence responses.
Command, batch and patch details have dedicated bounded presentation; other
tools expose curated input/output/error. Preview truncation and artifacts are
explicit; tool success is not proof that a background command completed.

Task-result inputs use the typed task presentation, not a dump of command or
child-result envelopes. Queue consumption state is separate from task status;
the inspector preserves access to the original child reply or task output.
Reading mode is controlled by user scrolling. Stable input/turn/activity/Brief
identities and a visual subrow anchor preserve history through append, prepend,
hydration, folding and resize, falling back to the same turn when a child folds.
Layout changes never implicitly reenable tail-follow. Use normal terminal diff
draws, not screen clearing or alternate-screen transitions during updates.
Narrow status lines prioritize agent/model/connection state and visibly elide
lower-priority context without increasing the fixed status-bar height.

Input previews decode serialized message bodies, including bounded text
previews. Pending inputs retain queue-time ordering and assignment state.
Canonical Briefs and terminal/result notices are static, never working
indicators. A terminal turn with pending delivery retains a result-status
notice; failed Brief hydration retries with capped backoff independently of
new stream events. Legacy assistant envelopes expose only visible text
blocks, never thinking, signatures, or provider state.

Conversation cursors, revisions, and reset handling remain authoritative.
Agent switches and new snapshots fence stale activity/history/stream responses;
reconnects must not merge changes from another snapshot or runtime scope.
Raw event inspection and control-plane overlays are separate read surfaces,
not a fallback conversation reducer. Existing display-mode preferences do not
change the new page.

Related native contracts:

- [Operator Display Levels and Event Presentation](./operator-display-levels-and-event-presentation.md)
- [Event Stream Interface](./event-stream-interface.md)
- [Turn Model Lineage and Recovery](./turn-model-lineage-and-recovery.md)

## 2. Current structure and problem

The relevant existing layers are:

| Layer | Current responsibility |
| --- | --- |
| `crates/holon-domain/src/{turn,brief,message}.rs` via `src/types.rs` | Native turn, terminal, brief, and message identities and records |
| `src/storage/mod.rs`, `src/runtime_db/repositories.rs` | Persistent record queries |
| `src/http/events.rs`, `src/http/briefs.rs` | Raw event history/stream and brief reads |
| `web-gui/app/src/runtime/runtime-store.ts`, `agent-session-repository.ts` in the same directory | History loading, stream recovery, and client state |
| Web GUI conversation/timeline reducers | Derive display items and groups from loaded events and records |

The current conversation history/recovery path is built around a raw event
ledger. Hiding historical activity in the DOM does not stop that path from
fetching or hydrating it. Client-side display-level filtering of `/events` is
also not equivalent to a page of turn summaries.

The existing raw-stream RFC places projection in first-party clients. This
proposal adds a narrow server-side read projection for lightweight conversation
loading. It is an explicit extension to that architecture, not a claim that the
existing raw stream already has these semantics. Raw events remain available
without changing their diagnostic contract.

### Goals

- Load recent and older history without fetching verbose transcripts/tool output.
- Provide stable turn, input, brief, and activity identities.
- Connect summary snapshots, detail pages, and live changes without loss.
- Bound pagination, replay, and recovery work.
- Preserve authorization, canonical provenance, and existing diagnostic APIs.

### Non-goals

- Change scheduling, native turn boundaries, WorkItem lifecycle, or delivery.
- Create a second execution log or copy brief bodies into another authority.
- Design submission/cancellation APIs, token streaming, or a general projector framework.
- Expose raw provider request bodies, error payloads, credentials, or hidden
  reasoning as activity. Only the #4519 whitelisted fields may be projected;
  the provider request lifecycle and route switches are permitted as typed
  activity (`model_request` / `model_switch`).
- Specify desktop App parity or require its UI layout.

## 3. Resource and lifecycle model

### 3.1 Identity

- A **turn** is a native runtime execution pass identified by `turn_id`.
  It may originate from input, a timer, a task wake, or recovery.
- A **brief** is a canonical result identified by `brief_id`. A turn may have
  zero, one, or multiple briefs.
- An **input** keeps its canonical message identity. A queued input has no
  fabricated turn; several inputs may be associated with one turn.
- An **activity** is a compact verbose item with a stable `activity_id`,
  canonical source references, and an owning `turn_id`.
- A **conversation** here is an agent-scoped read view, not a new persisted
  Session or scheduling entity.

The server resolves ownership from canonical relationships, not adjacent
timestamps, the latest operator message, WorkItem focus, or a raw sequence range.
Cross-turn task relationships do not transfer ownership of earlier activity.
Multiple briefs from one turn share one detail cache and execution group.

Mutable public entities use durable monotonic revisions distinct from the
stream checkpoint. Prefer the canonical audit `event_seq` allocated in the same
transaction as the visible mutation. If a source cannot provide that atomic
linkage, add an entity-local monotonic revision before advertising the
capability. Timestamps are never revisions. Immutable Brief content starts at
revision 1; a turn-summary revision covers input assignment, Brief membership,
execution/result/finality, attention, and detail-coverage changes.

`pending_inputs` is a projection, not another lifecycle. It contains visible
messages (including operator input and task results) whose canonical queue/assignment state is `queued` or
`assigning` and which may still form a future turn. Assigned, processed,
interjected, aborted, dropped, and quarantined inputs are not pending. The
dequeue-to-turn-assignment transition must be atomic or revisioned so an input
cannot disappear between the pending set and its owning turn.

Each pending input carries a bounded message-body preview with the same shape
and limits as assigned turn-input previews, so clients can echo the operator's
in-flight text while the owning turn is still running. Each pending input also
carries `presentation_class`, derived from the canonical message kind and
continuation trigger with the same rules as turn classification, and `created_at`
from the queue entry. Clients order pending inputs by this timestamp, distinguish
operator input from background events, and must not infer provenance from body
text. Older servers may omit these additive fields; display unknown sources
neutrally and retain message-id ordering when timestamps are unavailable.

Pending and assigned inputs also carry optional `actor_display_name`, read only
from the canonical operator message origin. This is the display-name snapshot
captured when the authenticated user sent the message, not the current viewer's
identity or message-body text. Clients show it on operator inputs, including
interjections, without loading activity detail. Local/shared-token control and
older records omit it. The additive field uses the existing input/turn revision
and stream paths and does not change authority or authentication semantics.

### 3.2 Execution, result availability, and attention are separate

A summary must distinguish:

| Dimension | Proposed meaning |
| --- | --- |
| Execution | Whether the turn is active or terminal; a safe typed terminal outcome |
| Input previews | Canonical message ids plus bounded text previews for inputs assigned to the turn |
| Result availability | Whether known briefs are resolved, explicitly absent, or durably unavailable |
| Result finality | Whether canonical delivery lifecycle proves the result set is settled |
| Attention | Safe error/interruption/wait information requiring visibility |
| Detail availability | Whether activity is available, partial, unavailable, or unknown |

`inputs` on a turn summary carries the assigned input message ids with bounded
message-body previews (at most 128 per turn, with `inputs_truncated` explicitly
reporting overflow). This lets history pages render
inputs without issuing per-turn activity detail requests; the authoritative
activity sequence remains in turn detail. Input assignment bumps the turn
summary revision, so stream consumers receive refreshed previews on the same
revision path.

### Operator interjections in the conversation projection

Interjection admission atomically appends the message identity to the persisted
active TurnRecord alongside queue consumption and its incoming transcript/audit
evidence. Terminal assembly preserves these attached identities; immutable
message envelopes are not rewritten. The existing input-assignment and source
revision machinery publishes pending removal and updated turn membership in the
same conversation change batch.

Each input summary additionally carries its own `presentation_class`, an
`interjected` flag from the canonical queue disposition, and an optional
`activity_key` sharing the input activity's stable ordering key. This sequence
records arrival among execution evidence, not a claim that the model has already
read the input. Safe-point admission round and boundary remain in transcript and
audit evidence. Existing keys do not move when a queued input is admitted.

Clients keep initial inputs before the process disclosure and interleave
interjected inputs with execution activities by their keys. Folding hides only
execution content: operator inputs and briefs remain visible. Per-input
provenance prevents operator messages inside system/task turns from being
rendered as system events. Older servers may omit these additive fields; clients
retain the previous summary layout rather than guessing interjection boundaries.
Old unassigned interjections with no explicit owning turn evidence are not
retrospectively attached based on timestamps or the latest active turn.

Turn summaries expose canonical execution timing without loading activity:

- `started_at`: the persisted `TurnRecord.created_at` when execution starts,
  excluding input queue time.
- `completed_at`: terminal record completion time, or null while active.
- `duration_ms`: terminal record execution duration, or null while active.
  Clients prefer this recorded duration to subtracting wall-clock timestamps.

These additive fields share the turn summary's existing revision and stream
path. They do not advance with a frontend timer. While active, clients may
render elapsed wall time from `started_at`; once terminal, they freeze on the
recorded duration, even if Brief delivery or hydration is still pending.
Older servers may omit timing fields; clients display a status without an
invented duration. Historical turns use persisted timing, not activity fetch
time, last activity time, or Brief creation time.

`brief_upsert` does not terminate a turn. Agent idle and WorkItem completion
are not substitutes for a turn terminal record. A wait may close the current
turn while a WorkItem or background task remains open.

Native records already carry `TurnTerminalKind` and optional
`TurnNoBriefReason`. The public mapping must handle completed, aborted,
interrupted, baseline-budget failure, deferred fallback, and provider-recovery
outcomes without treating every terminal turn as successful or every recovery
as final failure of the user's objective. An `interrupted` outcome records a
turn that could not continue across a runtime-process boundary; it is terminal,
settles result availability with the matching typed no-brief reason, and must
not remain in the active execution projection. Raw reason strings and
checkpoints are not public summary fields. A failed terminal outcome may still
retain Briefs published earlier in the same Turn, such as a detached completion
report; `available` describes readable artifacts and does not imply terminal
success.

Proposed result states are `pending`, `available`, `none`, and `unavailable`:

- `pending`: result association/materialization is not yet resolved.
- `available`: currently associated briefs can be read.
- `none`: canonical facts explicitly establish no brief.
- `unavailable`: durable canonical linkage, retention, or legacy coverage is
  insufficient to resolve the result; return a safe typed reason and
  retryability, not a fabricated result.

Every summary also carries `settled`. It is true only when canonical delivery
lifecycle durably proves that no later Brief can join the result set. Turn
terminal state, agent idle state, a timeout, or the current contents of
`briefs[]` do not imply `settled`. `available` may therefore be either settled
or unsettled, and the summary's Brief list remains revisioned.

Transient storage, decoding, or authorization failures fail the HTTP/stream
operation. They never map to `unavailable`. An empty Brief list alone does not
prove `none`, and a short timeout must not turn missing evidence into a
no-result claim.

Attention is typed metadata, not a synthetic `BriefRecord`. Failed/interrupted
turns with no brief remain discoverable. Silent background turns do not acquire
fake assistant output.

### 3.3 Canonical source and event-coverage inventory

Phase 0 records the current storage boundary below. `verified` means the
existing write already provides the required committed linkage. `blocked`
means the source remains readable for diagnostics but prevents
`agents.conversation-read.v1` advertisement.

| Source | Canonical write boundary | Phase 0 state |
| --- | --- | --- |
| Turn create/update | `TurnRecord` repository upsert; terminal transitions use `commit_turn_terminal` | Blocked: ordinary create/update lacks one projection revision/event linkage |
| Input and assignment | message evidence plus queue/turn transitions | Blocked: pending-to-turn assignment is not yet one proven atomic transition |
| Brief result | `append_brief_with_created_event` | Verified: Brief, `brief_created`, `event_seq`, and `created_event_seq` commit together |
| Assistant activity | transcript/assistant-round evidence | Blocked: no atomic created-event linkage or unified revision |
| Tool activity | tool-execution evidence plus `tool_executed` audit event | Blocked: ordinary record and event currently commit separately |
| Wait/error activity | wait/queue/task transitions and typed audit events | Blocked: transition and direct write paths do not have complete shared coverage |
| Result finality | canonical delivery/terminal lifecycle | Blocked: `settled` is not yet a revisioned read-model fact |
| Snapshot watermark | observer projection snapshot read transaction and per-Agent event head | Verified foundation; conversation-specific sources still need coverage |

Phase 1 replaced these blockers with durable source revisions, canonical turn
ownership/assignment linkage, atomic source-event coverage, and a recomputed
`conversation_read_verified` diagnostic. The capability now identifies binary
protocol support: once schema migration succeeds, the runtime advertises and
serves `agents.conversation-read.v1` even when historical diagnostic checks
report projection drift. Migration repairs proven assignment drift, while
individual reads retain typed failures instead of disabling the whole node.

## 4. Summary snapshot and history pagination

Candidate route, relative to the existing API base:

```http
GET /agents/{agent_id}/conversation?limit=30
GET /agents/{agent_id}/conversation?before=<next_before_cursor>&limit=30
```

Logical response fields:

| Field | Contract |
| --- | --- |
| `schema_version`, `event_log_epoch` | Response contract and source-log identity |
| `turns[]` | One bounded page of turn summaries, returned in chronological order |
| `active_turns[]` | Active summary records for bootstrap/recovery, not activity bodies |
| `pending_inputs[]` | Visible unassigned inputs for bootstrap/recovery, each with the same bounded message-body preview shape as assigned turn inputs |
| `next_before_cursor`, `has_more` | Older-history navigation, counting turns |
| `snapshot_cursor` | Stream coverage boundary for this coherent read |

A turn summary contains stable identity and ordering information, a revision,
necessary visible inputs, safe execution/result/attention metadata, duration
when known, detail availability, and its `briefs[]`. Each brief includes its
canonical identity, citations, safe attachment metadata, and
`content_state = inline | deferred`. Inline content does not require transcript
hydration. Deferred content preserves complete Brief membership and is fetched
through the existing authorized Brief read. A summary never inlines attachment
files, arbitrary attachment values or URIs, commands, tool arguments/output, or
intermediate assistant text.

Phase 2 applies the RFC's allowed concrete-DTO refinement by publishing complete
Brief membership as canonical `brief_ids[]`. Brief bodies, citations,
attachments, artifact values, workspace metadata, and URIs remain on the
existing authorized Brief read surface and are never copied into the
conversation snapshot. Clients hydrate selected Brief IDs through that surface;
legacy Briefs without a canonical turn remain reachable there but are not
attached to a pseudo-turn.

All briefs associated with a turn travel with that turn's summary; the history
page never splits them. `limit` counts turns, not briefs, events, or rendered
rows. Count and byte budgets are both mandatory. An oversized Brief body becomes
`deferred`; an oversized summary returns a typed error that preserves its cursor
position rather than silently truncating, splitting the turn, or permanently
blocking pagination.

### 4.1 Page membership and order

1. Every native turn belongs to the conversation page chain, including timer,
   task-wake, recovery, operational, and otherwise silent turns. Each turn gets
   an immutable `presentation_class` derived from its creation trigger.
   Presentation clients may fold classes but must not change API membership.
2. The first request selects the most recent page of native turns. `active_turns`
   may overlap that page; merge by identity/revision, never render duplicates.
3. Older pages use keyset pagination with a stable total order. A candidate key
   is `(turn_index, turn_id)` within the agent; uniqueness/index assumptions
   must be verified against actual storage.
4. The page chain fixes a membership upper bound from the first page. New turns
   do not shift it. A new brief on an old turn updates that summary, not its
   position. No offset pagination or timestamp-only ordering.
5. The contract freezes page membership, not every historical value across
   requests. Each page is its own coherent read; mutable fields may be newer.
   Clients merge revisions and preserve live state against late page responses.
6. Bootstrap includes `active_turns` and `pending_inputs`; older-page reads need
   not repeat them. Older-page `snapshot_cursor` is not permission to advance an
   already connected client's stream checkpoint past unconsumed changes.

Opaque means clients store and return the cursor unchanged. A pagination cursor
may encode the ordering key, page-chain upper bound, agent, epoch, query version,
and scope. It is **not just a turn index** and is not a stream cursor.

### 4.2 Snapshot/stream consistency

Summary data, active turns, pending inputs, and `snapshot_cursor` must describe
one consistent coverage boundary. Reading rows and then independently taking a
later event-log head can omit changes forever and is prohibited.

Implementation must prove one mechanism: a consistent transaction over source
records and their covered watermark, or a projection barrier tied to committed
source changes. Every visible record mutation must participate in that coverage.
If current writes cannot provide this guarantee, repair that boundary before
exposing the API; do not disguise an arbitrary event head as a snapshot cursor.

The v1 capability is `agents.conversation-read.v1`. It remains absent unless a
durable verifier proves the required source tables, canonical ownership
linkages, monotonic entity revisions, and source-event coverage for turn,
message assignment, Brief, assistant activity, tool activity, wait/error, and
detail invalidation mutations. Route registration alone never advertises the
capability.

Query canonical records and indexes without scanning the entire audit history
per page. Add keyset queries/indexes first. Only introduce a rebuildable reference
index if bounded queries and consistent coverage cannot otherwise be achieved;
it must not become another copy of authoritative result bodies.

### 4.3 Legacy records

Nullable event linkage or missing turn ownership must not silently remove old
briefs or manufacture native turns. Return reliably associated legacy records
normally, marking missing activity coverage explicitly.

Briefs that cannot be attributed to any turn remain accessible through the
existing bounded `/briefs` compatibility surface. The normal turn page never
contains pseudo-turns, and v1 does not introduce another authoritative legacy
collection. Migration fixtures must prove that legacy results remain reachable.

## 5. Single-turn activity read

```http
GET /agents/{agent_id}/turns/{turn_id}/activities?limit=50
GET /agents/{agent_id}/turns/{turn_id}/activities?before=<detail_cursor>&limit=50
```

Return turn identity/metadata, `activities[]`, `next_before_cursor`, `has_more`,
`coverage`, and snapshot/revision metadata. The first page selects the most
recent activity and returns it in chronological order; older activity is loaded
explicitly. `coverage` distinguishes complete history, retained partial history,
and unavailable/unknown history. `has_more=false` alone does not mean complete.

Activity IDs and ordering keys remain stable as tools progress. Each item has
a comparable monotonic revision within its identity and epoch. A tool status
update replaces that item; it is not a second tool invocation. Known final
assistant output and the delivered brief are associated through canonical
finalization references, not text matching.

The v1 activity vocabulary is closed:

| Activity | Stable identity |
| --- | --- |
| `operator` | canonical `message_id` |
| `assistant` | canonical transcript/assistant-round identity |
| `tool` | canonical `tool_execution_id` |
| `wait` | canonical wait record or typed audit-event identity |
| `error` | canonical typed failure/event identity |
| `model_request` | `provider_request` evidence identity (`request_id`) |
| `model_switch` | `provider_switch` evidence identity (`model_switch:<turn_id>:<ordinal>`) |

Briefs are results and are not duplicated as activity. Unknown source types are
omitted and force `coverage = partial` with a safe typed reason. V1 does not
publish a generic item that can carry arbitrary source payload. Detail coverage
is computed per turn over two closed vocabularies instead of one string union: an
activity row whose `source_kind` is outside the activity vocabulary reports
`unknown_activity_type`, while a known source whose canonical evidence row was
retained away reports `retention_gap`. Transcript entry kinds are classified
explicitly: the kinds that back an activity source, the known detail kinds that
never do (`incoming_message`, `tool_results`, `continuation_prompt`,
`subagent_prompt`), and a stored kind the domain enum cannot represent, which is
conservatively `unknown_activity_type`. A known detail row therefore never
degrades coverage, and coverage remains a turn-level fact even when an unknown
row falls outside the requested page. The two model
activity kinds are typed whitelist items: `model_request` carries only
`provider`, `model_ref`, `dispatch_reason`, `status`, optional `duration_ms`,
and a `failure_kind` restricted to the public provider failure kinds;
`model_switch` carries only `from_provider`, `from_model_ref`, `to_provider`,
`to_model_ref`, and `reason_category`. One dispatch is one `model_request`
activity whose `finished` transition bumps the revision in place. A `started`
request without a `finished` counterpart is a legal terminal state; it is
projected as `status = unfinished` only when the owning turn is terminal, read
at request time and never backfilled into storage.

Both model kinds store one slot per identity, and a slot always carries the
latest attempt: an identical replay is a no-op, while a later write with a
different payload for the same slot replaces the stored row and bumps that
slot's revision. `model_switch` is therefore per-slot latest-attempt rather
than a globally immutable fact. Its ordinal counts the switches of one
execution of that turn, so an execution that later writes the same slot again
makes the newest switch win and advances the revision; a turn that never
rewrites a slot keeps every switch at `revision = 1`.

These are safe typed verbose items with bounded fields and authorized detail
references. Existing inspectors handle large output/diffs. Shared activity
resolution should be reused rather than implementing another set of tool-state
heuristics in a route. Unknown types have explicit compatibility behavior.

### Publishing active execution

The runtime persists the native turn record when execution begins, before the
provider request, then publishes `turn_started`. Input assignment and the turn
revision therefore become readable while the provider is still running. The
terminal transition updates that existing identity; run, owner, trigger,
creation time, and replay provenance remain fixed at admission. A failed terminal
settlement retains the active admission record without inventing a terminal.
Prompt history excludes the active turn carrying the current input, which is
already represented by the current-input and in-flight round sections.

Expanded clients refresh invalidated detail pages, including active turns whose
activity set exceeds the bounded stream budget. They do not wait for a Brief or
reconstruct a second turn ledger from generic audit events.
Transcript mutations advance both detail and summary revisions: transcript kinds
also determine the summary's detail coverage. Reusing a summary revision after
that coverage changes violates the SDK's immutable-revision contract and stops
live delivery.

### Activity display summaries

`summary` remains a bounded display field, not a serialized provider envelope.
For assistant activity, extract only text blocks from the canonical transcript
before taking the first 4,000 characters. Thinking blocks, signatures, tool-call
arguments, and provider checkpoint state are excluded. An activity without
visible text has an empty summary; clients may label that absence. Legacy
text-only transcript entries may use their string `text` field.

Tool summaries include the canonical tool name (up to 128 characters) and
status. Full tool output and its summary stay in the object inspector. Typed errors use a
short failure label; their evidence remains in authorized detail inspection.
Operator previews retain the existing MessageBody preview representation.
This refinement does not add fields, change identities, or alter pagination and
stream revisions. Extraction runs inside the existing indexed page query.

Detail pagination freezes membership independently from summary pagination.
Its cursor is bound to agent, turn, epoch, and query version; it cannot resume
the conversation stream. A late detail response cannot overwrite newer streamed
revisions. Detail read errors leave the already loaded brief intact.

Live streaming does not continuously update expanded *terminal* details. A
relevant later change emits `detail_invalidated` with the owning turn and detail
revision; an open detail view re-fetches bounded pages. Only active turns may
receive activity deltas, and their recovery count/bytes are hard bounded.

### 5.1 Phase 2 HTTP bounds and typed failures

The initial implementation uses these hard bounds:

- history page: default 30 turns, maximum 100;
- activity page: default 50 items, maximum 200;
- one serialized turn summary: 64 KiB;
- one serialized activity item: 256 KiB;
- complete summary response: 2 MiB;
- complete activity response: 4 MiB;
- one database-read and assembly attempt: 10 seconds.

Invalid requested counts return `400 conversation_invalid_limit`. Count budgets
enforced while assembling active turns, pending inputs, or Brief membership
return `413 conversation_count_limit_exceeded`. Item and response byte budgets
return stable `413` codes identifying the oversized resource. A read timeout
returns retryable `503 conversation_snapshot_timeout`; cursor scope/version/
integrity failures and fixed-coverage violations remain typed rather than
falling back to an unbounded or silently truncated response.

## 6. Conversation change stream

```http
GET /agents/{agent_id}/conversation/stream?after=<snapshot_cursor>
```

Reuse SSE transport, authorization, and underlying source subscriptions, while
keeping a separate projection contract:

| Existing `/events/stream` | Conversation stream |
| --- | --- |
| Runtime event envelopes | Changes to visible inputs, summaries, and activities |
| Raw `event_seq` recovery | Scoped opaque conversation checkpoint |
| Raw replay contract | Bounded view reconciliation plus live changes |
| Client resolves display relationships | Server supplies canonical ownership and safe typed fields |

This is a read projection over existing records/events, not a second execution
log. V1 uses the independent
`GET /agents/{agent_id}/conversation/stream` endpoint and leaves the raw stream
contract unchanged.

### 6.1 Message vocabulary

| Message | Purpose |
| --- | --- |
| `batch_begin` | Start one bounded reconciliation/live batch identified by `batch_id` |
| `operator_upsert` | Insert/update a visible pending input by canonical message identity |
| `operator_remove` | Remove an input from pending by identity after assignment or terminal queue state |
| `turn_summary_upsert` | Lightweight full summary, including Brief membership and entity revision |
| `activity_upsert` | Revisioned verbose item for a live-observed active turn |
| `detail_invalidated` | Advance a turn's detail revision and require bounded refetch |
| `checkpoint` | End the batch and expose its resumable opaque cursor |
| `reset_required` | Invalidate recovery and request a fresh bootstrap |

Messages carry scope/epoch and stable entity identities/revisions. Updates for a
turn outside loaded pages use a lightweight full-summary upsert; a bare terminal
flag cannot reconstruct missed Briefs and inputs. Clients retain it only when
the turn is already loaded or belongs to the bounded live window, so the stream
does not require an unbounded local history cache. Input assignment removes the
matching pending representation by identity.

Revisions are source-derived or durably reproducible, not response timestamps.
The stream checkpoint orders covered changes; entity revisions prevent stale
replacement. They have different roles and cannot be substituted for each other.

### 6.2 Live delivery and reconnect

- Live connections receive current-turn activity plus visible input, brief,
  and lifecycle changes. Do not prefetch historical activity.
- On reconnect, choose a coherent recovery boundary. Turns that ended during
  the gap reconcile to their summaries/terminal state instead of replaying
  every intermediate verbose item. Turns still active receive bounded activity
  recovery; missing earlier detail remains explicitly pageable.
- Reconciliation may coalesce mutations. This is view recovery, not exactly-once
  replay of every raw event.
- The server emits `checkpoint` only after every required change through that
  boundary has been encoded and sent in the same bounded batch. The client
  buffers the batch, applies it atomically, and only then persists the
  checkpoint/SSE id. The server never claims to know that the client applied it.
  A disconnect before `checkpoint` replays from the client's previously
  persisted cursor.
- SSE `id` values represent safe resumable checkpoints, not raw sequence
  numbers or incomplete reconciliation progress. `Last-Event-ID` takes
  precedence over `after`; `after` is used only when the header is absent.
- Filtered source events advance coverage via checkpoints; they are not gaps
  to repair using the raw event ledger.
- Expired cursors, epoch replacement, incompatible query versions, or exceeded
  replay budgets require an explicit reset. Never silently skip to the latest
  event or scan an unbounded gap.
- A normal daemon restart does not by itself imply a new log epoch. Slow
  consumers must not block execution; bounded queues/backpressure may force reset.

Malformed or cross-scope cursors are rejected; valid but no-longer-recoverable
cursors return a typed reset condition. Before SSE attachment, malformed or
cross-scope cursors return a normal HTTP error, while retention, epoch, schema,
query-version, cursor-ahead, and replay-budget failures return a typed
`conversation_reset_required` response. After attachment, a live recovery
failure emits `reset_required` when the bounded sender can still accept it and
then closes the stream. Existing authorization failure semantics remain
separate from recoverable cursor errors.

The v1 query accepts the opaque `after` cursor plus bounded `limit` and
`activity_limit` recovery budgets. Each emitted batch starts with `batch_begin`;
only its terminal `checkpoint` carries an SSE `id`. The implementation uses a
bounded per-connection queue and bounded send timeout, so a slow or disconnected
consumer cannot block canonical event writers.

## 7. How the three reads cooperate

```text
Open / reset
  1. conversation -> recent summaries, active turns, pending inputs, cursor S
  2. stream(after=S) -> reconcile and then follow changes
  3. activities(active turn) -> bounded process history from before opening

Older history
  conversation(before=history cursor) -> older summaries only

Expand a brief
  activities(brief.turn_id) -> shared per-turn detail cache

Live execution
  stream -> activity, input, result, and state updates

Reconnect
  stream(after=last applied checkpoint)
    -> summary reconciliation + bounded active detail recovery
    -> reset_required if recovery is unavailable
```

Steps 2 and 3 may overlap. Merge by identity and revision. If a turn ends between
steps 1 and 3, the late activity page must not resurrect its active state.
A brief arriving before terminal state does not fold the active turn; terminal
state arriving before brief readiness does not create a blank result.

Maintain separate summary membership, detail pagination/coverage, conversation
checkpoint, and diagnostic raw-ledger state. Cache keys include remote, agent,
epoch, schema version, and entity identity; stale responses from a previous
agent/remote generation must be discarded.

Summary updates outside loaded pages do not falsely mark intervening history
as loaded. Reset clears stale coverage assumptions; it does not mark unread
briefs as read. Existing unread/delivery semantics remain canonical, and detail
expansion alone does not create a new unread result.

## 8. Relationship to the northbound compatibility proposal

Repository issue **holon-run/holon#2904**, "OpenAI Agents API" compatibility,
proposes a broader external surface. This section compares that proposal;
it does not independently validate its claimed external beta API contract.

**Share native facts and bounded query primitives; separate public projections
and delivery.** Neither external surface should call the other.

Share:

- Reliable turn/input/brief/tool/task ownership resolution.
- Terminal, wait, and result-availability facts.
- Bounded identity/keyset reads, snapshot barriers, epoch/reset primitives.
- Source subscriptions and applicable authorization primitives.

Keep separate:

- GUI summary/activity DTOs versus protocol Sessions, Turns, and Items.
- Agent-scoped GUI cursors versus session-scoped protocol sequences.
- GUI compressed recovery versus the protocol's promised event replay.
- Protocol ID persistence, authentication, ownership, idempotency, required
  actions, tool-result submission, environments, and outbound webhooks.

A compatibility Turn around accepted input is not automatically one native
execution turn: recovery or waiting may create additional native turns.
The adapter must explicitly preserve that mapping. Briefs are only part of
protocol output, not a replacement for all protocol Items.

GUI operator permissions must never be inherited by a remote API principal.
Runtime/domain storage must not depend on compatibility schemas. Develop the
narrow GUI reads as needed; #2904 can reuse them without blocking on the entire
GUI or forcing a shared external Session model.

## 9. Compatibility, rollout, and security

- Preserve `/briefs`, `/events`, `/events/stream`, and existing diagnostic reads.
- Advertise `agents.conversation-read.v1` whenever the running binary supports
  the migrated contract. `conversation_read_verified` remains diagnostic and
  must not act as a node-wide feature flag.
- Ordinary conversation startup must not also initialize old raw-history
  catch-up/transcript hydration through roster or unread recovery side paths.
- Keep debug/trace separate. Reuse verbose visibility rules, not arbitrary raw
  payload serialization.
- Enforce agent and artifact/workspace access at every read. Cursors are not
  capabilities; validate scope and permissions independently.
- Do not persist folding state in runtime records or duplicate brief text.

The v1 compatibility matrix is:

| Boundary | Required value | Incompatible behavior |
| --- | --- | --- |
| Control handshake | `holon-control` protocol version `1` | SDK fails closed before conversation route use |
| Capability | `agents.conversation-read.v1` | Treat the surface as unavailable; do not probe routes |
| Summary/activity/stream | schema version `1`, query version `1` | Typed decode/reset failure; bootstrap or upgrade instead of guessing |
| Cursor/checkpoint | Opaque and scope/epoch/version bound | Typed cursor/reset response; never reinterpret client-side |

Rollout starts with capability preflight and a legacy client fallback. Operators
then compare a bounded recent window through the control-authenticated
`/api/control/agents/{agent_id}/conversation/shadow-diagnostics` endpoint and
watch the label-free conversation group in
`/api/control/runtime/performance` or `/api/control/runtime/metrics`.
Shadow reports contain IDs, revisions, membership/coverage counters, and
bounded mismatch samples only; they never contain Brief bodies, transcript
text, or tool payloads. The detailed rollout and rollback procedure is in
`docs/conversation-read-model-rollout.md`.

Sequence implementation as: source/event coverage proof; revisions and bounded
queries; snapshot/detail DTOs and backend contract tests; stream/recovery;
independent Web/TypeScript protocol SDK and real protocol E2E; compatibility
and observability. Existing `web-gui` repository/cache, dual-mode integration,
UI migration, and legacy side-path removal are explicitly out of scope.

### 9.1 Web GUI cutover (2026-09 follow-up)

The GUI migration originally deferred above has since landed on
`feat/web-gui-conversation-read-model`: normal conversation pages render only
from the SDK read model (`snapshot → stream → summary/brief/detail` with
opaque-cursor history paging), and the legacy side paths were deleted rather
than left as a fallback:

- Removed: the raw-event virtualized timeline in `AgentPage`, the
  `AgentTimeline`/`timeline-utils` projection, `ensureAgentSession` /
  `catchUpEvents` / `loadTargetEventWindow` / message-transcript-brief batch
  hydration, `loadOlderAgentEvents` semantic-history paging, the per-agent
  legacy session-content cache read/write, and resume-time full-session
  hydration. Ordinary conversation startup no longer triggers raw `/events`
  paging or transcript hydration through roster, unread, or resume paths.
- Kept intentionally: the raw event projection stack that backs the
  independent Debug `timeline-events` view and diagnostics bridge, the durable
  event ledger (unread markers, recovery, truncation acknowledgement), roster
  and run-state sync, and the model-catalog cache. The legacy per-agent
  session-content records are cleared per remote on init instead of being
  imported; connection config, read markers, and diagnostics ledger storage
  are untouched.

### 9.2 Reload-time cached presentation (2026-10 follow-up)

Agent roster/summary presentation and conversation snapshots may be restored
after `/auth/session/me` confirms the current subject, independently of a slow
bootstrap, identity, or state projection. Persisted presentation is namespaced
by remote and authenticated subject and pinned to an agent incarnation. It
does not carry input permission or authoritative roster membership.

The SDK's `restoreCachedSnapshot()` restores a controller's persisted snapshot
without network I/O or a `ready` transition. Starting the controller still
requires the GUI's online agent admission and performs the normal capability,
identity, and snapshot revalidation before streaming. Lifecycle generations
fence cache results that arrive after start, pause, or disposal. Authentication
rejection, deletion, and incarnation replacement revoke presentation and its
persisted entries; logout/connection changes clear private caches. A cache
schema upgrade must retain compatible authenticated conversation snapshots.

For a continuously mounted route already admitted by online identity/state,
a transient background projection timeout, transport failure, `429`, or `5xx`
is degraded freshness, not an authorization denial. Keep that admission,
display a non-error refresh-delay notice, and retry with bounded backoff.
Route reentry silently revalidates read-only history; persisted summaries
cannot grant read admission. A refresh failure appears once above the
conversation, not again above the composer. Definitive access/identity
rejections still revoke immediately.

Read admission is separate from an explicit operator-input attempt. A cached
summary for the confirmed subject and pinned incarnation may render an enabled
composer while background read validation is pending or temporarily offline,
unless input is explicitly disabled. Sending still uses the authenticated
operator endpoint with `expected_incarnation`; neither the cache nor the GUI
grants server-side input permission. Failed sends retain the draft and
attachments with a retryable error. This is not an offline sending queue:
only a successful server response clears the draft, and retries are manual.
Persisted summaries retain the last known input lifecycle hint, including
explicit stops, rather than fabricating an input denial for read-only history.
Presentation schema v2 rejects v1 summaries whose forced `acceptsInput: false`
cannot be distinguished from a real stop; conversation snapshots remain intact.
Read-only previews may restore persisted brief bodies through a cache-only
controller path. Cache misses and storage failures leave online loading available,
without issuing requests before read admission or accepting revoked/foreign data.

Cold routes have a separate online history-only admission when the authenticated
subject is known, online identity confirms the requested active agent and pinned
incarnation, and State returns exactly `503 agent_reconciliation_pending`.
This is not normal agent admission: no synthetic AgentSummary or State is created,
and cached-preview `readOnly` alone still forbids networking. An explicit history
read grant permits only the independent Conversation API (including pagination,
briefs, detail and stream), retaining acquired history through stream failures
without falling back to raw Events. A dedicated shell has no mutation callbacks;
send, attachments, stop, model controls and read-marker writes remain disabled.
Source location (a read-only POST), target expansion, bidirectional pagination and
return-to-latest remain available under this same read grant.
Persisted active turns are labelled execution-unconfirmed, not running.
Identity/access rejection, deletion and remote/subject/incarnation changes revoke
this grant and fence late responses under the existing scope lifecycle. State
recovery restores normal admission without replaying input. This cold-route grant
does not alter the explicit expected-incarnation sends from warm previews above.

## 10. Acceptance evidence required for implementation

1. Initial/older requests contain no historical verbose/transcript/tool output.
   A multi-brief turn stays together; zero-brief failures remain visible.
2. Concurrent insertions and late briefs do not duplicate/skip page membership
   or reorder old turns. Page cursors cannot be reused across agents/epochs.
3. A change committed between snapshot construction and stream attachment is
   observed; replay expiry produces reset rather than silent loss.
4. Both terminal-before-brief and brief-before-terminal work; waits, recovery,
   aborts, missing records, and unresolved result finalization have fixtures.
5. Detail snapshots racing stream updates converge by identity/revision,
   including tool completion and a turn ending during bootstrap.
6. Reconnect over completed turns returns summaries, not their entire process;
   active detail recovery is bounded. Mid-reconciliation disconnect is safe.
7. Long turns paginate; retention gaps differ from complete/empty detail.
   Unattributable legacy briefs stay accessible without invented turn IDs.
8. Query plans demonstrate indexed bounded reads, not full audit-log scans.
   Oversized summary behavior and slow-consumer recovery are tested.
9. Agent/remote switches discard stale responses; authorization and artifact
   access checks cover the new paths. Raw consumers remain compatible.
10. The independent TypeScript SDK runs the same bootstrap, history, detail,
    deferred-Brief, reconnect, reset, retention, and backpressure scenarios
    against a real HTTP/SSE server. Network assertions prove it never fetches
    historical `/events` or transcript/tool hydration.
11. The SDK has no `web-gui` store/view-model dependency and the existing
    `web-gui` is unchanged by this implementation.
12. Compatibility tests reject unknown control/schema/query versions and
    capability absence. Shadow diagnostics and performance/OpenMetrics
    snapshots expose only bounded metadata and fixed, label-free series.

## 11. Accepted v1 decisions

| Decision | Frozen v1 contract |
| --- | --- |
| Pagination membership | Every native turn; immutable trigger-derived `presentation_class` |
| Endpoint organization | Summary page, per-turn detail, and distinct conversation SSE stream |
| Summary DTO and size | Complete Brief membership; bounded inline content with `deferred` body fallback |
| Ordering and cursor encoding | Keyset + fixed membership upper bound; opaque agent/epoch/scope/schema/query-bound cursor |
| Consistent coverage | Same committed source view and covered watermark; capability gated on durable verification |
| Public terminal/result mapping | Execution, result, `settled`, attention, and detail coverage remain separate |
| Entity revisions | Same-transaction canonical event sequence where possible, otherwise durable monotonic entity revision |
| Pending inputs | Only `queued | assigning`; assignment atomically/revisionedly moves identity to a turn |
| Activity vocabulary | Closed operator/assistant/tool/wait/error set; unknown kinds omitted with partial coverage |
| Stream reconciliation | Lightweight full-summary upsert, bounded active recovery, terminal detail invalidation |
| Checkpoint framing | Server completes a batch; client atomically applies then persists; `Last-Event-ID` wins |
| Legacy ownership | Existing bounded `/briefs`; no invented turn or new authoritative legacy collection |
| Relationship to #2904 | Reuse native facts; independent external identities, DTOs, permissions, and replay contracts |

Changes to these lifecycle or consistency decisions require an RFC amendment.
DTO spelling, documented hard limits, and additive safe fields may evolve inside
the versioned capability and schema process.
