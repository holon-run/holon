---
title: "RFC: Holon Event Inbox and Coalesced External Ingress"
date: 2026-12-01
status: draft
issue:
  - 4612
  - 4772
  - 4913
  - 5471
  - 5472
---

# RFC: Holon Event Inbox and Coalesced External Ingress

## Summary

Give each agent a runtime-owned, durable **Event Inbox** that decouples
**edge-triggered inbound event receipt** from **level-triggered agent turn
scheduling**.

When external webhooks or event streams burst—or when an agent is busy,
offline, or has no active `WaitFor`—Holon persists every accepted occurrence
into a dedicated `inbox.db` ledger with a monotonic per-agent `position` (zero
LLM calls) while coalescing scheduler reactivation into at most one pending
notice (`"new entries through position N"`, or zero turns under `quiet` /
`record_only` policies). When the agent wakes, it reads bounded batches and
acknowledges processed entries via the `holon inbox` CLI rather than paying one
LLM turn per inbound HTTP request or losing intermediate payloads to blind
`wake_hint` coalescing.

The Event Inbox core is intentionally **source-agnostic**:

1. **Tier 1 — Dedicated Inbox Webhook Ingress (Zero-Plugin Default, Side-by-Side Coexistence)**:
   Each agent can provision dedicated Inbox Webhook capabilities (`POST /api/inbox/webhooks/{token}`,
   managed via `holon inbox webhook <url|list|rotate|revoke>`) whose token hashes
   and window policies live entirely inside `inbox.db`. All valid deliveries
   commit into `inbox.db` before signalling the wake gate—while leaving the
   existing [External Trigger](./external-trigger-capability.md) callback
   (`POST /api/callbacks/wake/{token}`, `holon agent trigger`) completely
   untouched so live external `AgentInbox` deployments coexist with zero
   compatibility risk during rollout and eventual cutover.
2. **Tier 2 — Structured Standing Subscriptions (MCP Events `SEP-3415`)**:
   External MCP Event servers (`io.modelcontextprotocol/events`, specified in
   [MCP Event Plugin Contract and UXC Embedded Host](./mcp-event-plugin-contract.md))
   supply typed `poll`, `stream`, or signed `webhook` occurrences via embedded
   `uxc::mcp` into the same host-owned receipt, checkpoint, wake-gate, and
   local ACK machinery—without embedding vendor schemas or a separate Node
   daemon into Holon core.

**Subscriptions and webhook bindings** determine what to accept and when to
activate the agent. **Inbox** durably buffers and coalesces notifications for
accepted events and gives the agent explicit `read` and `ack` operations.
**`WaitFor`** lets an in-progress WorkItem yield with a human- and
model-readable `reason`; it neither subscribes to an event source nor claims
an Inbox entry.

The Event Inbox is neither a second turn scheduler nor an operator instruction
channel, and it is distinct from [Operator Inbox Notifications](./operator-inbox-notifications.md)
(which projects human-facing pending waits and completed briefs).

---

## Motivation: Resolving the Webhook Enqueue vs. Wake Dilemma

External event ingress into long-lived agents faces a structural mismatch:

- **Direct webhook-to-`enqueue` floods the agent**: Holon's agent message queue
  allocates **attention and model turns** (one queued message triggers at least
  one LLM turn). Pointing a noisy GitHub repository, alert hook, or form webhook
  directly at queue admission lets external traffic spikes exhaust token budgets,
  saturate turn execution, and starve operator responsiveness.
- **Pure `wake_hint` drops concurrent event details**: [External Trigger Capability](./external-trigger-capability.md)
  protects the scheduler via level-triggered coalescing, which works when an
  external system already retains its own queryable backlog. However, for
  push-only webhooks with no upstream replay queue—or when standalone
  `AgentInbox` introduces separate daemon lifecycle, `HOLON_EXTERNAL_TRIGGER_URL`
  registration drift, and cross-process `WaitFor` race windows—coalescing raw
  `wake_hint` payloads overwrites intermediate occurrences while the agent is
  mid-turn.

Embedding the **storage, deduplication, wake gating, and local ACK** kernel
inside Holon—while keeping provider-specific adapters, outbound replies, and
model-facing tool surfaces outside the core—eliminates both failure modes.

---

## Architectural Guardrails

### 1. Source-Agnostic Core, Two Intake Tiers

Do not couple the inbox ledger exclusively to MCP Events (`SEP-3415`) plugins,
and do not embed third-party SaaS schemas (GitHub, Feishu/Lark, Slack, email)
into `holon-runtime`:

| Tier | Intake Source | Purpose |
| :--- | :--- | :--- |
| **Tier 1: Dedicated Inbox Webhook Ingress** | `POST /api/inbox/webhooks/{token}` (`holon inbox webhook`) | Self-contained `inbox.db` capability URLs providing zero-plugin durable buffering + coalesced wake for third-party webhooks, scripts, and alerts without disturbing legacy `/api/callbacks/wake/{token}` callers. |
| **Tier 2: Standing Subscriptions** | External MCP Event servers (`io.modelcontextprotocol/events`, `SEP-3415`: `poll`, `stream`, signed `webhook`) | Resource-scoped typed event streams with upstream cursor checkpoints, explicit operator grants, domain settle rollup, and gap detection. |

Existing external `AgentInbox` deployments continue to work unchanged during
migration; do not run both external `AgentInbox` and a built-in subscription
against the same upstream feed expecting automatic cross-system deduplication.

### 2. Physical Storage Isolation from `RuntimeDb`

Inbound event bursts must never contend with active turn commits or scheduler
state transitions:

- **Dedicated `inbox.db` storage plane**: High-frequency event receipts, bounded
  payloads, deduplication tombstones, and upstream transport checkpoints live in
  a dedicated SQLite database (`inbox.db`, separate WAL/writer lock from
  `runtime.db`).
- **Asynchronous Durable-Intent Bridge**:
  1. Webhook/poll/stream intake validates the binding, writes new `inbox_entries`
     + updated checkpoint + per-agent wake state atomically to `inbox.db`, and
     immediately returns HTTP `2xx` (for webhooks) **without acquiring
     `RuntimeDb`'s writer lock or the target agent's mutation lock**.
  2. A host background bridge observes eligible wake watermarks in `inbox.db`
     and submits coalesced agent-level wake hints
     through the [Runtime Transition Commit Contract](./runtime-transition-commit-contract.md)
     and [Agent Activation, Settlement, and Dispatch](./agent-activation-settlement-and-dispatch.md),
     and advances `discharged_position` idempotently.
  3. On daemon restart, undischarged watermarks in `inbox.db` are replayed
     safely even if the upstream source never redelivers.

`inbox_wait_claims` is a reserved low-level capability in `holon-inbox`.
`holon-runtime` does not use it to register or admit waits, and the wake bridge
does not dispatch claims. There is no two-phase wait state machine spanning
`runtime.db` and `inbox.db`.

### 3. CLI-First Surface & Zero Standing Prompt Tax

Following [Prompt Single-Owner Architecture and Tool Surface Convergence](./prompt-ownership-and-tool-surface-convergence.md):

- **No sprawl of standing Native Tools or premature prompt/docs noise**: Reading
  batches, acknowledging entries, managing Inbox Webhooks, and managing
  subscriptions are exposed through **`holon inbox` CLI subcommands**, not as
  permanent model-facing JSON tool schemas in `tools[]`. The Inbox workflows
  are documented under `holon docs cli`.
- **Native `WaitFor` reuse**: `WaitFor(wake = "external", reason = "...", ...)`
  is a turn-settling scheduler primitive. It has no Inbox selector
  (`binding_id`, `after_position`, `binding_generation`, or `subject`) and
  needs none for subscription-driven activation.
- **Just-in-time wake guidance (`L4` / Turn Envelope)**: Ordinary turns pay zero
  system-prompt tokens for inbox rules. When a coalesced inbox notification
  wakes an agent that actually received inbox events, the wake envelope itself
  is self-describing—stating the unread count, `through_position`, and exact CLI
  commands (`holon inbox read` / `holon inbox ack --through <pos>`).
- **No-shell profile fallback**: If a `process_execution_exposed = false` agent
  profile explicitly requires direct inbox access in the future, expose at most
  one profile-gated `Inbox` tool to that profile rather than adding standing
  tools to shell-capable agents.

### 4. Provenance, Trust, and Outbound Boundary

- Every inbox entry carries `AuthorityClass::IntegrationSignal` (or untrusted
  external provenance per [Provenance, Admission, and Authority](./default-trust-auth-and-control.md)).
  Possession of a valid webhook token or subscription grant proves intake
  authorization only—never operator instruction authority, agent routing
  override, or implicit capability elevation.
- **Inbound-only kernel**: Holon Event Inbox owns inbound durability, wake
  gating, and local ACK (while Holon's native `Timer` subsystem owns
  time-based scheduling). Platform-specific context window
  queries, cloud document/attachment conversion, credential brokering (`uxc`),
  and **outbound replies** (`deliver invoke`) remain in MCP tools, `uxc`, and
  skills.

---

## Aggregation & Wake-Gating Responsibility Split

Suppressing premature agent wakes (for example, waiting until **all** CI checks
on a PR finish rather than waking the agent on the first `in_progress` or
completed job, or batching 5 rapid review comments into one turn) cannot be
solved by read-time display grouping alone—it requires **gating when the wake
signal fires**, without complicating the underlying storage model into mutable
two-layer digest tables.

Responsibilities split cleanly across three layers:

| Layer | Owner | Responsibility | Concrete Example |
| :--- | :--- | :--- | :--- |
| **1. Cross-Event / API Domain Settle** | **Tier 2: MCP Event Plugin** | Stateful provider-aware aggregation that requires upstream API queries, commit-SHA superseding, or domain lifecycle knowledge. | `github` MCP plugin tracks Check Suites for PR `head_sha` and emits a settled `github.pr.checks_settled` occurrence (`wake_class = immediate`) only when all checks finish or a required check fails fast; intermediate runs emit `wake_class = record_only` or stay internal to the plugin. |
| **2. Providerless Wake Gate & Read Grouping** | **`inbox.db` Kernel** | Protocol-neutral wake suppression (`record_only`), sliding debounce windows (`windowed` + `wake_hold_until` capped by `max_hold_ms`), immediate wake piercing (`immediate`), and read-time grouping over `group_key`. | Five PR comments tagged `group_key = "pr:4625"`, `wake_class = windowed` append 5 immutable `inbox_entries` rows while extending `wake_hold_until` by 20s; once silent (or if an `@mention` arrives with `wake_class = immediate`), Holon fires **one** wake turn covering all 5 entries. |
| **3. Bare-Webhook Field & Noise Mapping** | **Tier 1: `InboxBinding` Config** | Optional declarative extraction rules (HTTP headers + JSON Pointers) on providerless webhook bindings when no MCP plugin is used. | Extract `external_event_id` from `X-GitHub-Delivery`, `group_key` from `/pull_request/number`, and classify `/action != "completed"` as `wake_class = record_only`. |

### Why Single-Layer `inbox_entries` Beats Dual-Table Digest Storage

Standalone TypeScript `AgentInbox` implemented aggregation by splitting storage
into `inbox_items` + `digest_threads` + `inbox_entries` (with `superseded_at`
and join tables), alongside an internal stream-bus (`streams` / `stream_events`
/ `consumers`). In practice:

- External process/terminal tables (`agents`, `activation_targets`, `timers`)
  and internal multi-table stream fan-out duplicate capabilities Holon already
  owns natively.
- Mutating and superseding folded `digest_threads` rows complicates
  `ack --through` synchronization across two tables and obscures monotonic
  position-based pagination.

Holon therefore keeps **`inbox_entries` strictly single-layer and append-only**
(`1 accepted occurrence = 1 immutable row` with one `acked_at` column), places
debounce/suppression state on the per-agent `O(1)` cursor row
(`inbox_agent_state`), and performs `group_key` rollup as a pure read/summary
projection.

---

## Core Data Model & Physical SQLite Schema (`inbox.db`)

### Design Principles Borrowed and Upgraded from `AgentInbox`

1. **Single-row `O(1)` per-agent cursor & wake-gate state** (upgrading
   `AgentInbox`'s `activation_dispatch_states`): Assigning the next `position`,
   checking unread count/byte quotas, evaluating debounce hold windows, and
   preventing infinite re-wake loops on unacknowledged items are all `O(1)`
   primary-key operations on `inbox_agent_state`—never `UPDATE`-ing `notified=1`
   across hundreds of `inbox_entries` rows.
2. **Narrow hot metadata table + vertical payload partitioning** (`inbox_entries`
   + `inbox_payloads`): List pagination (`holon inbox read`) scans compact
   metadata pages without pulling multi-kilobyte raw JSON
   blobs into SQLite page cache. Detail reads and opt-in `--include-payload`
   previews load payloads by primary key, after grouping for previews.
3. **Cross-retention deduplication tombstones** (`inbox_dedup_tombstones`):
   Preserves `(binding_id, binding_generation, external_event_id)` idempotency
   and contradictory-payload quarantine across the upstream retry horizon even
   after acknowledged `inbox_entries` and `inbox_payloads` rows are pruned.
4. **Empty-ping coalescing**: Valid webhook deliveries with an empty HTTP body
   and no `external_event_id` coalesce into an existing unacknowledged empty
   ping for the same binding (updating `received_at` and wake eligibility)
   rather than flooding `inbox_entries` with empty rows.

### Physical Tables (`inbox.db`, `PRAGMA journal_mode = WAL; PRAGMA foreign_keys = ON;`)

```sql
-- 1. Per-agent O(1) monotonic watermarks, quota counters, and wake gate state.
CREATE TABLE inbox_agent_state (
    owner_agent_id           TEXT PRIMARY KEY,
    head_position            INTEGER NOT NULL DEFAULT 0,
    retained_floor_position  INTEGER NOT NULL DEFAULT 0,
    -- Highest position whose wake_class permits waking (`windowed` or `immediate`).
    -- `record_only` entries advance head_position without advancing eligible_wake_position.
    eligible_wake_position   INTEGER NOT NULL DEFAULT 0,
    -- Highest head_position already discharged to RuntimeHandle wake admission.
    -- Decoupled from acked_at so unacked entries never cause infinite wake loops.
    discharged_position      INTEGER NOT NULL DEFAULT 0,
    wake_window_started_at   TEXT,
    wake_hold_until          TEXT,
    unread_count             INTEGER NOT NULL DEFAULT 0,
    unread_bytes             INTEGER NOT NULL DEFAULT 0,
    wake_attempts            INTEGER NOT NULL DEFAULT 0,
    next_wake_retry_at       TEXT,
    last_wake_error          TEXT,
    updated_at               TEXT NOT NULL
);

CREATE INDEX idx_inbox_agent_state_pending_wake
    ON inbox_agent_state (eligible_wake_position, discharged_position, wake_hold_until);

-- 2. Intake bindings: Inbox Webhooks (Tier 1) + MCP subscriptions (Tier 2).
CREATE TABLE inbox_bindings (
    binding_id         TEXT PRIMARY KEY,
    owner_agent_id     TEXT NOT NULL,
    kind               TEXT NOT NULL, -- 'webhook' | 'external_trigger' | 'mcp_subscription'
    generation         INTEGER NOT NULL DEFAULT 1,
    notify_policy      TEXT NOT NULL DEFAULT 'coalesced', -- 'coalesced' | 'quiet'
    quiet_window_ms    INTEGER NOT NULL DEFAULT 0,
    max_hold_ms        INTEGER NOT NULL DEFAULT 0,
    status             TEXT NOT NULL, -- 'opening' | 'active' | 'paused' | 'revoked' | 'degraded'
    config_json        TEXT NOT NULL DEFAULT '{}', -- MCP installation/event/args/grant or Tier 1 mapping rules
    remote_checkpoint  TEXT,
    gap_detected       INTEGER NOT NULL DEFAULT 0,
    last_error         TEXT, -- real errors only; cleared on normal retirement/expiry
    mcp_failure_kind   TEXT, -- allowlisted degraded failure evidence, not last_error text
    stop_reason        TEXT, -- nullable: 'retired_on_terminal' | 'expired' | 'authorization_revoked' | 'revoked'
    created_at         TEXT NOT NULL,
    updated_at         TEXT NOT NULL
);

CREATE INDEX idx_inbox_bindings_owner_status
    ON inbox_bindings (owner_agent_id, kind, status);

-- 3. Narrow, immutable per-occurrence metadata rows ordered by per-agent position.
CREATE TABLE inbox_entries (
    owner_agent_id      TEXT NOT NULL,
    position            INTEGER NOT NULL,
    entry_id            TEXT NOT NULL UNIQUE,
    binding_id          TEXT NOT NULL REFERENCES inbox_bindings(binding_id),
    binding_generation  INTEGER NOT NULL,
    external_event_id   TEXT,
    source              TEXT NOT NULL,
    event_name          TEXT NOT NULL,
    subject             TEXT,
    group_key           TEXT,
    wake_class          TEXT NOT NULL DEFAULT 'immediate', -- 'immediate' | 'windowed' | 'record_only'
    summary             TEXT NOT NULL,
    payload_size        INTEGER NOT NULL DEFAULT 0,
    provenance_json     TEXT NOT NULL,
    occurred_at         TEXT NOT NULL,
    received_at         TEXT NOT NULL,
    acked_at            TEXT,
    PRIMARY KEY (owner_agent_id, position)
);

CREATE INDEX idx_inbox_entries_unread_scan
    ON inbox_entries (owner_agent_id, acked_at, position);

CREATE INDEX idx_inbox_entries_group_scan
    ON inbox_entries (owner_agent_id, group_key, acked_at, position)
    WHERE group_key IS NOT NULL;

CREATE INDEX idx_inbox_entries_wait_match
    ON inbox_entries (binding_id, binding_generation, subject, position);

-- 4. Vertically partitioned raw payload storage (loaded only on detail read).
CREATE TABLE inbox_payloads (
    entry_id        TEXT PRIMARY KEY REFERENCES inbox_entries(entry_id) ON DELETE CASCADE,
    content_type    TEXT NOT NULL,
    payload_sha256  TEXT NOT NULL,
    payload_blob    BLOB NOT NULL
);

-- 5. Scoped deduplication tombstones retained across the upstream replay horizon.
CREATE TABLE inbox_dedup_tombstones (
    binding_id            TEXT NOT NULL,
    binding_generation    INTEGER NOT NULL,
    external_event_id     TEXT NOT NULL,
    owner_agent_id        TEXT NOT NULL,
    payload_sha256        TEXT NOT NULL,
    first_entry_id        TEXT NOT NULL,
    first_position        INTEGER NOT NULL,
    conflict_quarantined  INTEGER NOT NULL DEFAULT 0,
    received_at           TEXT NOT NULL,
    expires_at            TEXT NOT NULL,
    PRIMARY KEY (binding_id, binding_generation, external_event_id)
);

CREATE INDEX idx_inbox_dedup_expires_at
    ON inbox_dedup_tombstones (expires_at);

CREATE INDEX idx_inbox_dedup_owner
    ON inbox_dedup_tombstones (owner_agent_id);

-- 6. Reserved low-level inbox claim storage; not used by runtime scheduling.
CREATE TABLE inbox_wait_claims (
    wait_id             TEXT NOT NULL,
    wait_generation     INTEGER NOT NULL,
    owner_agent_id      TEXT NOT NULL,
    work_item_id        TEXT,
    binding_id          TEXT NOT NULL,
    binding_generation  INTEGER NOT NULL,
    after_position      INTEGER NOT NULL,
    subject             TEXT,
    matched_entry_id    TEXT,
    matched_position    INTEGER,
    admission_status    TEXT NOT NULL, -- 'armed' | 'matched_pending' | 'admitted' | 'cancelled'
    created_at          TEXT NOT NULL,
    updated_at          TEXT NOT NULL,
    PRIMARY KEY (wait_id, wait_generation)
);

CREATE INDEX idx_inbox_wait_claims_active_match
    ON inbox_wait_claims (binding_id, binding_generation, admission_status, after_position);

-- 7. Dedicated capability tokens for Tier 1 Inbox Webhooks (self-contained in inbox.db,
--    zero coupling to RuntimeDb external_triggers; migrated cleanly from user_version 1 -> 2).
CREATE TABLE inbox_webhook_tokens (
    binding_id         TEXT PRIMARY KEY REFERENCES inbox_bindings(binding_id) ON DELETE CASCADE,
    owner_agent_id     TEXT NOT NULL,
    webhook_name       TEXT NOT NULL,
    token_sha256       TEXT NOT NULL UNIQUE,
    token_fingerprint  TEXT NOT NULL,
    token_secret       TEXT NOT NULL,
    created_at         TEXT NOT NULL,
    updated_at         TEXT NOT NULL,
    UNIQUE (owner_agent_id, webhook_name)
);

CREATE INDEX idx_inbox_webhook_tokens_owner
    ON inbox_webhook_tokens (owner_agent_id);
```

### Ordering and Deduplication Rules

1. **Monotonic local `position`**: Never use an opaque upstream cursor or
   provider timestamp as the inbox order. `position` increments strictly
   (`head_position + 1`) per `owner_agent_id` inside `inbox.db` commit order.
2. **Scoped deduplication**:
   - When `external_event_id` is supplied (by MCP Events or webhook headers such
     as `Idempotency-Key` / `X-Request-Id` / `X-GitHub-Delivery`), check
     `inbox_dedup_tombstones` on `(binding_id, binding_generation, external_event_id)`.
   - Never deduplicate globally across different agents or distinct bindings:
     if two subscriptions observe the same upstream occurrence, each binding
     receives its own independent `InboxEntry` and independent `acked_at` state.
   - Authentic retries with matching `payload_sha256` return `2xx` without
     inserting a duplicate entry, advancing `eligible_wake_position`, or
     triggering a duplicate wake.
   - Reusing the same `(binding_id, binding_generation, external_event_id)` with
     a different `payload_sha256` sets `conflict_quarantined = 1` on the
     tombstone and records a binding health fault without overwriting the first
     committed receipt.

---

## Receipt, Wake Gate, and Turn Settlement

### 1. Atomic Intake and Crash Recovery

1. **Validate before write**: Verify that the target `InboxBinding` is `active`
   (and target agent is not `Stopped` / `Deleting`), payload size is within
   configured bounds, and any transport signature or capability token matches.
   Control frames (webhook verification challenges, heartbeats, upstream gap
   notices) are handled outside normal `InboxEntry` insertion.
2. **Single `inbox.db` `IMMEDIATE` transaction**:
   - Recheck `binding.generation` and per-agent `unread_count` / `unread_bytes`
     quotas in `inbox_agent_state`;
   - Insert `inbox_entries` + `inbox_payloads` + `inbox_dedup_tombstones` (for
     `poll`, commit the entire page + `remote_checkpoint` atomically or
     neither);
   - Update `inbox_agent_state` (`head_position`, `unread_count`,
     `unread_bytes`, and wake-gate fields below).
3. **Wire acknowledgement**: Webhook HTTP `2xx` is returned **only** after the
   `inbox.db` transaction commits. Storage failure or quota exhaustion returns
   a non-`2xx` (`503` / `429`) without advancing checkpoints.
4. **Asynchronous bridge dispatch**: Once the wake gate is due, the host bridge
   submits a coalesced `WakeHint` for the agent, not a WorkItem continuation.

### 2. Wake Gate State Transitions (`coalesced`, `quiet`, and `wake_class`)

A binding's `receive` filter can reject an event before it becomes an inbox
entry. A retained entry that fails the `wake` filter keeps its original
`wake_class`, but cannot trigger an unsolicited wake or appear in an unsolicited
wake summary, even if another entry triggers one. It remains available to
matching explicit inbox waits and can be read and acknowledged normally.
While unread, it counts toward `inbox status` but not toward the unread count
shown in an unsolicited wake summary.
Passing a `wake` filter does not override `quiet` policy or a `record_only`
`wake_class`.

Under `notify_policy = 'quiet'`, `eligible_wake_position` never advances (zero
unsolicited wake turns). Under `notify_policy = 'coalesced'` (default):

- **`wake_class = 'record_only'`**: Advances `head_position`, leaves
  `eligible_wake_position` and `wake_hold_until` unchanged.
- **`wake_class = 'windowed'`**: Sets `eligible_wake_position = head_position`.
  If `quiet_window_ms > 0`, initializes `wake_window_started_at` (if `NULL`)
  and sets `wake_hold_until = min(wake_window_started_at + max_hold_ms, now + quiet_window_ms)`.
  If `max_hold_ms = 0`, there is no cap: `wake_hold_until = now + quiet_window_ms`.
- **`wake_class = 'immediate'` (default)**: Sets `eligible_wake_position = head_position`
  and clears `wake_hold_until = NULL`, `wake_window_started_at = NULL` so any
  held batch flushes immediately.
- **Discharging a wake**: Whenever `eligible_wake_position > discharged_position`
  and `(wake_hold_until IS NULL OR now >= wake_hold_until)`, the bridge submits
  at most **one** coalesced wake notice covering entries through current
  `head_position` at selection time, then discharges that submitted
  `through_position`. Discharging a wake never acknowledges entries.
- **Admission vs. emission**: The internal bridge supplies the ledger instance
  and `(discharged_position, through_position]` from selection, not rendered
  text. The agent retains one independent Inbox cursor (`inbox_wake`); merging
  extends its upper bound without advancing its unfulfilled lower bound.
  At idle, immediate delivery or recovery, the Host reads one snapshot without
  holding a Runtime mutation reservation. Only unread eligible events in the
  outstanding interval trigger. The preview groups all unsuppressed unread
  entries through the accepted head, including older unread context. The
  emission commit checks the cursor and settles it with the queued tick;
  concurrent ACK after the read does not retract a tick. An empty trigger
  set settles only that version with `wake_hint_dropped_stale`. Read errors
  retain the cursor and use the scheduler's bounded backoff deadline.
  A legacy unstructured pending hint has no provable bounds and remains an
  ordinary one-shot signal, never authority to query or discharge the ledger.
- **Pre-v6 upgrade**: Only the last eligible position proves a gate advance.
  Earlier undischarged, unread, unsuppressed `immediate`/`windowed` candidates
  have unknown eligibility (`NULL`); mutable binding policy and generation
  cannot reconstruct it. They remain readable and appear alongside a proven
  trigger. If only unknown candidates remain, settle once without a tick or
  ACK and record `wake_hint_legacy_unproven` with the batch and first unknown
  position. This can miss one legacy wake rather than let a quiet event wake
  the agent. Settlement and its audit commit together, as for a stale batch.
- **Read != Ack & no infinite re-wake loop**: Plain reads never set `acked_at`.
  Even if an agent finishes its turn without calling
  `holon inbox ack`, `eligible_wake_position <= discharged_position` prevents
  repeated wake loops until a genuinely new wake-eligible event arrives.

### 3. Standing Subscriptions and Task-Scoped Waiting

- **Standing subscription**: For ongoing intake (such as new email, mentions,
  or repository issues), configure a standing subscription with
  `notify_policy = coalesced` and a `quiet_window_ms` appropriate for the feed.
  Wake-eligible receipts activate the agent automatically; no `WaitFor` is
  needed. Read the Inbox in bounded batches and acknowledge processed entries.
- **Task-scoped wait**: Narrow the subscription at the source with structured
  arguments such as `--arg repo=... --arg pr=123`; use
  `--retire-on-terminal true` when the source reports a terminal event. Call
  `WaitFor(wake = "external", reason = "waiting for PR #123 CI", ...)` to
  yield the current WorkItem and prevent `ContinueActive` from re-entering it
  while it waits. The subscription, not the wait, activates the agent.
- **After activation**: The `WakeHint` turn context lists waiting WorkItems
  and their reasons. Use `holon inbox read` and that context to identify the
  relevant item, even if the event was unexpected (such as a review arriving
  while CI is pending). The hint does not claim an entry, select a WorkItem, or
  clear its wait. If the event resolves the blocker, use `PickWorkItem` with
  `clear_blocker = true` and a reason. Self-reads acknowledge returned entries;
  use `holon inbox ack` for entries handled directly from the wake preview.

### 4. In-Flight Wake Hints Across the Turn Boundary

A wake-eligible event can commit and its Inbox watermark can be discharged
while the agent is `AwakeRunning`, before `WaitFor(external)` is called or
while `delivery = "final"` awaits its final report. The resulting
`state.inbox_wake` must survive wait preparation, re-preparation, and
terminal commit; settlement must not overwrite it with an earlier `None`
snapshot.

The hint neither rejects the wait nor interrupts the final report. The turn
settles normally into `Idle`, atomically persisting its `WaitCondition` with
the `Brief` when `delivery = "final"`. After settlement and before selecting
another input (including the first selection after recovery), the scheduler
revalidates a due batch even with a `Normal` backlog. It reads the Inbox
outside the runtime writer, then checks the exact batch and admission again.
It commits a valid tick at the tail of `Next` together with the cursor and
`system_tick_emitted` evidence. A stale read cannot settle a newer batch.
Only refresh failures advance `attempts` and set `retry_at`.

At most one unconsumed Inbox tick may be queued per agent. Later batches
coalesce without resetting scheduling progress. Under continued scheduling
with successful revalidation and no higher-priority competition, at most one
`Normal` dispatch may precede Inbox from the first safe boundary. Conversely,
when `Normal` stays runnable, at least one such dispatch separates successive
Inbox dispatches. This bounds dispatch order, not elapsed time.

If the watermark has not yet been discharged, the bridge can still deliver
it. This agent-level wake neither selects a WorkItem nor resolves a wait nor
acknowledges entries.

---

## CLI, HTTP, and MCP Plugin Contracts

### Connector follow templates (v1)

`holon inbox follow <connector> --list` calls the optional read-only MCP
tool `follow_list` with `{}`. Its structured result is
`{"version":1,"templates":[{"name":"pr","target":"OWNER/REPO#NUMBER"}]}`.
`holon inbox follow <connector> pr org/repo#42 [--dry-run]` calls
`follow_expand` with `{"template":"pr","target":"org/repo#42"}`. These are
ordinary connector tools, not new privileged RPCs. They must be pure:
no upstream writes, subscription changes, or host state access.

Example `structuredContent` (not a text response):

```json
{"version":1,"subscriptions":[
  {"event_name":"forge.pr.activity","arguments":{"repo":"org/repo","number":42},
   "delivery":"poll","policy":"coalesced","retire_on_terminal":true,
   "quiet_window_ms":60000,"max_hold_ms":180000}
]}
```

The CLI accepts 1–16 distinct event/argument pairs, object arguments,
`poll` or `stream`, `quiet` or `coalesced`, and optional windows
`0 <= quiet <= hold <= 86400000` ms (default zero). Plans cannot select
another connector, agent, credentials, or tools. Preview checks shape,
event grants and existing subscriptions, not upstream availability or
event-schema validity. The ordinary subscription API remains authoritative
at apply time. A failed add triggers best-effort removal only of bindings
confirmed newly created; resumed bindings are not rolled back. Re-run to
reconcile. `follow-pr` retains its built-in GitHub plan for older plugins.

### 1. `holon inbox` CLI Surface

These commands return machine-readable JSON and follow the
[peer control-plane contract](./agent-control-plane-model.md#peer-control-plane-access).
`--agent <id>` selects the inbox owner. If omitted, use the declared agent
in agent mode or `default_agent_id` in operator mode. Reject malformed
`HOLON_CALLER_*` context. Reading and acknowledging the selected inbox
does not require the `ExternalTrigger` capability.

- `holon inbox status [--agent <id>]`
  Returns `head_position`, `retained_floor_position`, `unread_count`,
  `unread_bytes`, `oldest_unread_at`, `wake_hold_until`, and per-binding
  health/gap summaries.
- `holon inbox read [<entry_id>] [--agent <id>] [--binding <id>] [--group <key>] [--group-by-key] [--after <pos>] [--ack-through <prev_pos>] [--limit <n>] [--include-acked] [--include-payload] [--ack | --no-ack]`
  - The CLI defaults to ACK only when the declared caller matches the target,
    locally or via `--profile`. Operators and peers inspect without consuming
    unread entries. Force either behavior with `--ack` or `--no-ack` (`--peek`).
    `--include-acked` and `--ack-through` disable automatic ACK and conflict
    with `--ack`. ACK marks a read, not successful processing or wake delivery.
  - In one transaction, ACK only unread IDs returned by a detail or page read,
    including rows folded into groups but excluding filtered and lookahead rows.
    The top-level page or detail includes `acked_count` (zero for read-only)
    and reflects committed `acked_at` values.
  - List-only `--include-payload` adds `latest_payload` when present, with
    content type, size, SHA-256 and `truncated`. JSON or UTF-8 text up to
    16 KiB is complete; larger text gets a UTF-8 prefix and non-UTF-8 data
    gets metadata only. Fetch the full payload by entry ID.
  - List mode (no `<entry_id>`): returns bounded summaries ordered by `position`
    ascending (or rolled up by `group_key` when `--group-by-key` is passed),
    including `last_position` and `next_after_position`. Passing
    `--ack-through <prev_pos>` atomically acknowledges the contiguous unfiltered
    prefix through `prev_pos` while fetching the next page in one CLI call
    (the existing `{ok, agent_id, acked_count, page}` ACK response).
    Unless `--after` is explicit, that page starts after `prev_pos`.
  - Detail mode (`<entry_id>`): loads `inbox_payloads` by primary key and
    returns the full bounded payload and provenance for one owner-scoped entry.
- `holon inbox context <position> [--agent <id>] [--before <n>] [--after <n>]`
  - Reads the anchor once and up to the nearest `n` matching deliveries on each
    side, ordered by position. The independent limits default to 10 and accept
    0–50. The window contains metadata (including retained ACKed entries), not
    payloads. It does not ACK, advance a checkpoint, or schedule a wake.
  - A recorded conversation is scoped to the owner, binding ID and generation,
    source label, and exact group key. Missing or blank keys and MCP keys that
    may be truncated yield only the anchor (`anchor_only_no_reliable_key`).
- `holon inbox ack (--id <entry_id>... | --through <pos>) [--agent <id>]`
  - `--id`: idempotently sets `acked_at` on explicit owner-scoped entry IDs and
    decrements `unread_count` / `unread_bytes`.
  - `--through <pos>`: acknowledges the contiguous unfiltered prefix of the
    owner's inbox where `acked_at IS NULL AND position <= pos`; refuses
    filtered-view ambiguity or `pos > head_position`. Never mutates upstream
    provider state.
- **Phase 2 subscription subcommands**:
  `holon inbox sub <add|list|status|remove>` managing `InboxBinding::McpSubscription`
  records (`opening` vs. `active` readiness, initial `start_position`, grant
  status, and fenced removal before remote unsubscribe).
  `holon inbox sub add <event_name>` and `holon inbox subscribe <event_name>`
  accept `--receive-filter <JSON>` and `--wake-filter <JSON>`.

B2 serves `GET inbox/status`, `GET inbox/entries`, `GET inbox/entries/{entry_id}`
and `POST inbox/ack` under `/api/control/agents/{agent_id}/`. The context window
uses `GET inbox/context?position=<position>&before=<n>&after=<n>`. The path
selects the owner for every query and ACK. `x-holon-caller-agent-id` records
the declared source without changing admission or owner scope.
GET never acknowledges entries. `POST inbox/entries/read` takes the list
query fields plus a required `ack` boolean; `POST inbox/entries/{entry_id}/read`
takes just `ack`. Only that body flag controls acknowledgment, never the caller
header. Both list methods accept `include_payload`. The detail payload exposes
one of `payload_json`, `payload_text`, or `payload_base64`; the ACK endpoint
can return a page from the same transaction. The ledger lives in the runtime
state directory as `inbox.db`, independently of the runtime database. Live
callback intake, wake dispatch, and deletion cleanup remain B3 work.

For example, the following read the same window around delivery 42:

```shell
holon inbox context 42 --agent demo --before 0 --after 2
```

```http
GET /api/control/agents/demo/inbox/context?position=42&before=0&after=2
```

The HTTP request uses normal control authentication and the caller header in
agent mode. In a fixture with matching positions 39, 42, 44 and no pruned
prefix, both return anchor 42 and entries `[42, 44]`. The `before` boundary is
`more` (39 is retained, even though the limit is zero) and `after` is
`natural_end` (no later matching recorded delivery in this snapshot). A
positive `retained_floor_position` proves that the owner inbox lost an older
prefix; if no additional retained match is found before the window, that side
is `retention_truncated`. This does **not** prove that the pruned prefix
contained any matches. No reliable key, a recorded source gap, or an older
binding generation without current history evidence makes an otherwise
unproven boundary `uncertain`. No boundary promises upstream completeness or
rules out future delivery. Expired and unknown anchors both return 404 without
the floor or a substitute anchor.

### 2. Dedicated Inbox Webhook Ingress & Legacy Coexistence (`#4779` / `#4772`)

To avoid breaking existing external `AgentInbox` deployments that rely on the
legacy [External Trigger](./external-trigger-capability.md) wake callback
(`POST /api/callbacks/wake/{token}`, `holon agent trigger`), Tier 1 Inbox
Webhooks use a dedicated, side-by-side HTTP ingress and CLI surface backed
entirely by `inbox.db`:

- **Public capability-token ingress (`POST /api/inbox/webhooks/{token}`)**:
  - Resolves `sha256(token)` in `inbox_webhook_tokens` (`O(1)` lookup inside
    `inbox.db`, zero `RuntimeDb` writer lock and zero synchronous cold-agent
    activation on the HTTP thread) and verifies target agent liveness.
  - Extracts optional standard headers automatically:
    - `external_event_id`: first non-empty of `Idempotency-Key`, `Webhook-Id`,
      `X-GitHub-Delivery`, `X-Request-Id`;
    - `event_name`: first non-empty of `X-Holon-Event`, `X-GitHub-Event`, or
      default `"webhook"`;
    - `group_key` / `subject` / `wake_class`: optional `X-Holon-Group-Key`,
      `X-Holon-Subject`, `X-Holon-Wake-Class` (`immediate` | `windowed` |
      `record_only`; defaults to `windowed` when `binding.quiet_window_ms > 0`,
      otherwise `immediate`).
  - Returns `202 Accepted` (`{ "ok": true, "binding_id", "disposition", "entry_id", "position" }`)
    for committed receipts. An event rejected by the receive filter also returns
    `202 Accepted`, for example
    `{"ok":true,"binding_id":"binding_example","disposition":"filtered"}`.
    No inbox entry is created, and `entry_id` and `position` are absent.
    Returns `413` on `PayloadBytes` backpressure and `429` on `UnreadCount` /
    `UnreadBytes` backpressure so upstream senders back off without silent data
    loss.
- **Control & CLI management (`holon inbox webhook`)**:
  - `holon inbox webhook [--agent <id>] url [--name default] [--quiet-window-ms <ms>] [--max-hold-ms <ms>] [--policy coalesced|quiet] [--receive-filter <JSON>] [--wake-filter <JSON>]`
    (`POST /api/control/agents/{agent_id}/inbox/webhooks/ensure`, `Cache-Control: no-store`):
    idempotently creates or updates the named webhook binding (default name
    `"default"`) and returns its full `webhook_url`.
  - `holon inbox webhook [--agent <id>] list`
    (`GET /api/control/agents/{agent_id}/inbox/webhooks`): lists bindings with
    `token_fingerprint`, window settings, health, optional UTC RFC 3339 binding
    `created_at`/`updated_at` timestamps, and configured `filters`
    (`GET` never returns plain tokens or URLs).
  - `holon inbox webhook [--agent <id>] rotate [--name default]`
    (`POST /api/control/agents/{agent_id}/inbox/webhooks/rotate`, `Cache-Control: no-store`):
    generates a new token, bumps `inbox_bindings.generation`, and returns the
    new `webhook_url` while keeping previously received entries readable.
  - `holon inbox webhook [--agent <id>] revoke [--name default]`
    (`POST /api/control/agents/{agent_id}/inbox/webhooks/revoke`): revokes the
    binding and bumps generation so further deliveries fail immediately.
  - Enforce the selected owner's `ExternalTrigger` capability for webhook
    management independently of any caller declaration.

### 3. Tier 2 MCP Event Plugin Wire Boundary (`SEP-3415`)

When structured subscriptions are enabled in Phase 2:

- **Discovery is not authorization**: Inspect `server/discover` for
  `io.modelcontextprotocol/events` and page `events/list` for event schemas and
  delivery modes (`poll`, `stream`, `webhook`). Opening a subscription requires
  an explicit local operator grant intersecting
  `(plugin_instance, connection, event_name, concrete_resource_args)`. Ambiguous
  overlapping plugins return `ambiguous_source` with candidate handles rather
  than picking an implicit install-order winner.
- **`opening` vs. `active`**: `holon inbox sub add` reports `active` only after
  the initial `poll` checkpoint commits, `stream` confirms active, or signed
  `webhook` challenge verification succeeds on a dedicated MCP Events webhook
  route (separate from `/api/callbacks/wake/{token}`).

#### Business identity and delivery identity

The authenticated event plugin can supply optional `entityKey` and
`operationKey` beside `eventId`. An entity key identifies the object:
`v1:<provider>:<instance>:<scope>:<kind>:<id>`. An operation key identifies one
change to that object and appends `:<action>:<revision>` to its exact entity
key. Each key is at most 512 encoded bytes. Encode UTF-8 bytes outside ASCII
letters, digits and `-._~` using uppercase `%HH`. Neither key may contain
credentials. Unknown versions, noncanonical encoding and overlong keys are
treated as absent. An operation requires a valid, matching entity. Never infer
a key from the payload text, arrival time, delivery ID or subscription.

The plugin is responsible for a trustworthy source mapping. For example,
`v1:github:github.com:42:pr:7:opened:1` can identify the initial opening of PR 7
from either a webhook or a compensating poll. `42` is the immutable repository
ID. An edit without a reliable revision can carry an entity key only. Neither
key grants access. The delivery fence `(binding_id, binding_generation,
external_event_id)` still controls intake deduplication; business keys never
discard another subscription's copy, change wakes, or link acknowledgments.

The built-in Holon webhook accepts opaque payloads; a matching field in its
body or a `group_key` never supplies a business key. MCP `poll` and `stream`
(push) subscriptions preserve optional top-level `entityKey` and `operationKey`
fields through `uxc-mcp` and validate them with `BusinessKeys::from_plugin`
before writing to the inbox; payload fields and `_meta` never supply business
keys.

Use `holon inbox lookup --entity-key KEY` or `--operation-key KEY` (HTTP
`GET /control/agents/{agent_id}/inbox/lookup` with one `entity_key` or
`operation_key` query parameter) to look up retained deliveries in the
authorized inbox. This metadata-only read includes source, position and
`acked_at` and never acknowledges entries. Pages are ordered by position; use
`next_after_position` as the exclusive cursor. If omitted, the cursor starts
at the retained floor. An explicit cursor below the floor reports a gap;
neither an empty result nor an acknowledgment proves that a side effect
occurred. When the source mapping is trusted, consumers can use the
[idempotent consumer example](../../examples/inbox-idempotent-consumer/) to
record a local side effect atomically with the operation key.

### 4. Per-Binding Receive and Wake Filters

Each optional `receive` or `wake` rule has optional `include` and `exclude`
match objects. With no `include`, the rule allows any event that does not
match `exclude`. Exclusions win. A match object compares the normalized
`group_key` and `event_name` metadata by exact equality; the filter values are
not trimmed. Values within one field are ORed, and all specified fields must
match (AND). A missing required field never matches. `{}` as a match object
matches everything, whereas an empty list for any specified field matches
nothing. A rule with neither match object has no effect.

The CLI sends `filters` only if a filter flag is passed. The two layers can be
specified independently; an omitted layer has no rule. Add and ensure requests
supply the full filter configuration, so omitting both flags (or omitting
`filters` in HTTP) clears any previous rules. Configured rules are visible
through the existing authorized reads: `holon inbox webhook list`,
`holon inbox sub list`, and `holon inbox sub status <binding_id>` (`GET`
`inbox/webhooks`, `inbox/subscriptions`, and `inbox/subscriptions/{binding_id}`
under `/api/control/agents/{agent_id}/`).

For example, retain MCP events in the synthetic group `example-release` except
previews, and only let `example.completed` events in that group trigger wakes:

```sh
holon inbox sub add example.updates --connector example-connector \
  --receive-filter '{"include":{"group_key":["example-release"]},"exclude":{"event_name":["example.preview"]}}' \
  --wake-filter '{"include":{"event_name":["example.completed"]}}'
```

The same request can be sent to
`POST /api/control/agents/{agent_id}/inbox/subscriptions` using existing control
authorization:

```json
{
  "connector_id": "example-connector",
  "event_name": "example.updates",
  "arguments": {},
  "filters": {
    "receive": {
      "include": { "group_key": ["example-release"] },
      "exclude": { "event_name": ["example.preview"] }
    },
    "wake": { "include": { "event_name": ["example.completed"] } }
  }
}
```

For a webhook with no receive filtering, allow only `example.completed`
events in `example-release` to trigger wakes:

```sh
holon inbox webhook url --name example \
  --wake-filter '{"include":{"group_key":["example-release"],"event_name":["example.completed"]}}'
```

The corresponding `POST /api/control/agents/{agent_id}/inbox/webhooks/ensure`
request body is:

```json
{
  "name": "example",
  "filters": {
    "wake": {
      "include": {
        "group_key": ["example-release"],
        "event_name": ["example.completed"]
      }
    }
  }
}
```

---

## Exclusive Single-Consumer Streams, Staging, and Fan-Out (#5471 / #5472)

For exclusive single-consumer MCP sources (Telegram Bot API `getUpdates`,
Feishu/Lark live long connection), `inbox.db` separates **stream-level
collection durability** from **per-subscription delivery and ACK**, synchronized
with the wire contract in
[MCP Event Plugin Contract — Exclusive Single-Consumer Event Sources](./mcp-event-plugin-contract.md#exclusive-single-consumer-event-sources-contract-v1-5471--5472).

Replayable sources—Tier 1 Inbox Webhooks, isolated per-binding `events/poll`
subscriptions, and verified GitHub Replayable Source Streams (`#5554`)—continue
committing directly into per-binding `inbox_bindings` / `inbox_entries` via
`ingest_poll_page` (preserving independent per-binding checkpoints without
staging tables). `inbox_entries` remains strictly single-layer and per-agent;
this extension introduces no separate daemon, no EventBus, no global historical
event log, and no legacy cursor migration.

### 1. Logical `inbox.db` Tables for Exclusive Streams

Alongside existing `inbox_bindings`, `inbox_entries`, `inbox_payloads`, and
`inbox_dedup_tombstones`, exclusive streams add four bounded staging/durability
tables inside `inbox.db` (implemented in `#5474`):

| Table | Primary Key / Fence | Purpose & Invariant |
| :--- | :--- | :--- |
| `inbox_source_streams` | `stream_key` | Holds `exclusive_host_key`, `trusted_provider_id`, `recovery_mode` (`offset` \| `live_only`), `intake_scope_digest`, monotonic `stream_generation`, `committed_cursor` (nullable), `last_committed_seq`, bounded staging counters (`pending_delivery_count`, `pending_payload_bytes`), and sanitized `gap_detected` / `last_gap_*` state. |
| `inbox_source_dedup` | `(stream_key, source_event_id)` | Source-level deduplication tombstones recording `payload_sha256`, `source_seq`, `conflict_quarantined`, `received_at`, and `expires_at`. Written even when zero subscriptions match a collected event so redelivery never recomputes targets for later subscriptions. |
| `inbox_source_events` | `(stream_key, source_seq)` | Bounded staging storage for `source_event_id`, `event_type`, `occurred_at`, `payload_blob`, `payload_bytes`, `entity_key`, `operation_key`, and normalized hints—stored **only** when at least one pending delivery target exists, and deleted immediately once all pending deliveries for that `source_seq` settle. |
| `inbox_source_pending_deliveries` | `(stream_key, source_seq, binding_id, binding_generation)` | Frozen authorized target snapshot per committed source event, holding `owner_agent_id`, `event_name`, projected descriptor hints, and retry/backoff metadata. Drained per binding in ascending `source_seq` order into `inbox_entries`. |

### 2. End-to-End State Machine & Lifecycle Transitions

```mermaid
flowchart TD
    R["1. Resolve (events/resolve)\nZero consumption side effects"] -->|"valid v1 + verified identity"| L["2. Exclusive Lease (Source Host)\n1 daemon lease per exclusive_host_key"]
    R -->|"missing/wrong version/invalid route/identity fail"| F1["Fail Closed\nStop & diagnose; no legacy worker"]
    L -->|"incompatible recovery or intakeScopeDigest"| F2["Reject: source_conflict\nNo 2nd consumer; no grant merge"]
    L -->|"lease acquired / compatible attach"| C["3. Collect & Atomic Source Commit (Tx #1)\nFreeze batch cut-point snapshot"]
    C -->|"stale stream_generation"| F3["Fence & Reject\nDiscard late batch; keep committed_cursor"]
    C -->|"staging capacity full (offset)"| BP1["Backpressure Pause\nDo NOT advance committed_cursor"]
    C -->|"staging capacity full (live_only)"| BP2["Preserve Pending + Record Gap\nhost_backpressure_overflow"]
    C -->|"Tx #1 committed"| D["4. Per-Target Ordered Drain (Tx #2)\nRe-verify agent, gen, grant, receive, quota"]
    D -->|"target quota full"| Q["Degrade Slow Target Only\nRetain pending order; healthy targets continue"]
    D -->|"binding deleted / revoked / re-gen / agent stopped"| INV["Invalidate Old-Gen Pending Rows\nNever hand off to new gen; GC payload if settled"]
    D -->|"Tx #2 committed"| A["5. Independent Read & ACK\nPer-agent wake gate & acked_at"]
    A -->|"never mutates committed_cursor or peer bindings"| A
```

State transitions across normal operation and failure/control boundaries:

| Trigger / Transition | Required Runtime & `inbox.db` Behavior |
| :--- | :--- |
| **Subscription add (batch cut point)** | After `events/resolve` succeeds and attaches to a compatible `stream_key`, the new `(binding_id, binding_generation)` enters the frozen participant set starting on the **next** collection batch. Previously committed events are never replayed to it. |
| **Filter / argument edit** | Bumps `inbox_bindings.generation` (`g -> g + 1`) and compiles a new `RoutePredicate`. Pending deliveries tagged with generation `g` are invalidated and never transferred to `g + 1`; generation `g + 1` begins matching from the next batch cut point. |
| **Pause (`paused`)** | Excluded from future batch cut points; Tx #2 stops draining its pending rows while paused (without deleting committed pending rows or blocking healthy peers). If pausing leaves **zero** `active` bindings on the `stream_key` (even if paused bindings still hold retained pending rows), the Source Host stops the upstream collector and releases the active lease so no idle collector runs without an active consumer. Resuming a binding to `active` re-acquires the Source Host lease (incrementing `stream_generation`), rejoins future batch cut points, and resumes ordered draining of retained pending rows. |
| **Revoke / Remove / Agent `Stopped` or `Deleting`** | Immediately fences `binding_generation` and invalidates all pending delivery rows for that `(binding_id, generation)` (never transferring them to another agent or new generation). When the last active binding on a `stream_key` exits, the Source Host stops the collector cleanly. Deleting the first binding that created the lease does **not** stop the host while other active bindings remain. |
| **Source Host replace / hot reload** | Holon MUST confirm the prior collector has stopped before starting a replacement; if stop cannot be confirmed, it refuses to open a concurrent consumer. The replacement increments `stream_generation` in `inbox_source_streams`; any late result carrying an older `stream_generation` is rejected by Tx #1. |
| **Crash before Tx #1 commits** | `committed_cursor` is unchanged. For `offset` (Telegram), restart calls `events/collect` with the prior committed cursor and receives the unconfirmed updates without loss. For `live_only` (Feishu), unpersisted live events cannot be replayed; restart starts a new plugin epoch and reports an explicit `process_restart` gap (`replayable: false`). |
| **Crash after Tx #1 commits, before Tx #2 settles all targets** | `committed_cursor`, `inbox_source_dedup`, `inbox_source_events`, and unsettled `inbox_source_pending_deliveries` survive in `inbox.db`. Restart drains only unsettled targets (e.g., if Agent A delivered and Agent B was full or mid-crash, restart drains only B in `source_seq` order). Redelivery of an already-committed `source_event_id` hits `inbox_source_dedup` and does not rebuild targets. |
| **Crash after Tx #2 commits, before wake discharge** | Handled by the existing `eligible_wake_position > discharged_position` wake bridge recovery; Agent A's `inbox_entries` row is protected by `(binding_id, binding_generation, external_event_id)` dedup tombstone. |

### 3. Batch Cut Points, Bounds, Capacity Exhaustion, and Gap Semantics

1. **Batch cut point & zero-match commit**:
   - Each collection batch evaluates events strictly against the active,
     authorized binding snapshot captured at the batch cut point (applying the
     full 5-condition authorization intersection defined in
     [MCP Event Plugin Contract](./mcp-event-plugin-contract.md#5-bounded-generic-routing-predicates--authorization-intersection)).
   - If a collected event matches **zero** subscriptions, Tx #1 still inserts
     its `(stream_key, source_event_id)` tombstone into `inbox_source_dedup`
     and advances `committed_cursor`, while storing **zero** rows in
     `inbox_source_events` and `inbox_source_pending_deliveries`.
   - If an already-deduped `source_event_id` arrives again with the same
     `payload_sha256`, Tx #1 skips fan-out and never recomputes targets for
     subscriptions added after the original commit. A conflicting
     `payload_sha256` sets `conflict_quarantined = 1` on `inbox_source_dedup`
     without overwriting the original receipt.
2. **Staging payload & tombstone retention bounds**:
   - **Per-stream staging bounds** (configurable defaults):
     `max_pending_deliveries_per_stream = 2048` rows,
     `max_pending_payload_bytes_per_stream = 32 MiB`, and per-event payload
     capped at `runtime.inbox_max_payload_bytes` (`512 KiB` default).
   - **No premature eviction**: Holon NEVER evicts unsettled
     `inbox_source_pending_deliveries` rows or their referenced
     `inbox_source_events` payload to make room for newer events. A staging
     payload row is freed as soon as its last pending delivery row is either
     committed into `inbox_entries` or invalidated by binding removal,
     revocation, or generation change.
   - **Source dedup tombstone retention**: bounded by both
     `source_dedup_retention_window` (default `7 days`, strictly exceeding
     upstream 24-hour retry/retention windows) and
     `max_source_dedup_entries_per_stream` (default `50_000` rows). Only
     tombstones whose `source_seq` has zero remaining pending deliveries are
     eligible for oldest-first pruning.
3. **Capacity exhaustion & slow-target isolation**:
   - **Single target full**: When Agent B hits `unread_count` or `unread_bytes`
     quota, Tx #2 marks B `degraded` and retains B's pending deliveries in
     order; healthy Agent A continues draining and receiving wakes without
     blocking.
   - **Stream staging full (`offset` sources)**: Tx #1 aborts without advancing
     `committed_cursor`; the Source Host pauses `events/collect` under visible
     `source_backpressure` diagnostics until pending rows drain below the resume
     watermark. Zero recoverable events are skipped.
   - **Stream staging full (`live_only` sources)**: Committed pending deliveries
     and their staging payloads remain intact (never evicted). Overflowing
     events from the unbufferable batch are **not** stored in
     `inbox_source_events`, `inbox_source_pending_deliveries`, or
     `inbox_source_dedup` (since they were not durably received); instead,
     `committed_cursor` advances per `result.cursor` atomically with recording
     `gap_detected = 1`, `last_gap_kind = "host_backpressure_overflow"`, and
     `last_gap_replayable = false` so the live stream does not stall forever on
     an unbufferable tail while surfacing the explicit non-replayable gap.
4. **Upstream confirmation & non-replayable gap semantics**:
   - **Telegram (`offset`)**: Upstream updates `<= last_update_id` are
     confirmed strictly when the **next** `events/collect` sends the committed
     `cursor` after Tx #1 succeeds. If the committed cursor ages past Telegram's
     retention horizon, the plugin reports `gap.kind = "upstream_retention_exceeded"`
     (`replayable: false`), surfaced via `gap_detected = 1` rather than silent
     emptiness.
   - **Feishu (`live_only`)**: At-least-once delivery starts at Tx #1 durable
     commit. Disconnects (`live_disconnect`), in-process buffer overflows
     (`buffer_overflow`), restarts (`process_restart`), and staging overflow
     (`host_backpressure_overflow`) all record sanitized, explicit non-replayable
     gaps without fabricating historical replay or lost-event counts.
5. **Known exclusive fail-closed & explicit test-environment rebuild**:
   - Known exclusive sources without a valid v1 consumption declaration, with an
     unsupported version, or with an identity/intake-scope conflict stop and
     report an error; Holon never falls back to per-binding `ingest_poll_page`
     or auto-deletes `inbox.db`.
   - Pre-release test environments follow the explicit manual rebuild procedure
     and cross-repo cutover order in
     [MCP Event Plugin Contract — Cutover & Explicit Rebuild](./mcp-event-plugin-contract.md#7-state-machine-cross-repo-cutover-order-and-explicit-rebuild),
     verified offline by
     [tests/fixtures/exclusive-event-sources/](../../tests/fixtures/exclusive-event-sources/README.md)
     and `make validate-exclusive-event-contract`.

---

## Retention, Backpressure, and Failure Visibility

- **Hard bounds**: Enforce configurable limits on per-entry payload bytes, page
  size, per-agent `unread_count` / `unread_bytes` quotas, webhook intake rate,
  and `max_hold_ms`. The built-in webhook and the inbox store share
  `runtime.inbox_max_payload_bytes` (512 KiB by default). A built-in webhook
  request exceeding this limit returns HTTP `413` with `payload_too_large`
  before attempting intake; this is distinct from unread quota backpressure.
- **No silent unread eviction**: Acknowledged `inbox_entries` (and cascading
  `inbox_payloads`) age out under retention while preserving compact rows in
  `inbox_dedup_tombstones` across the accepted retry/replay horizon. Unread
  entries are **never** silently evicted: when an agent's unread quota fills,
  apply HTTP `429` / `507` backpressure on webhook intake (or pause polling),
  mark `inbox_bindings.status = 'degraded'`, and surface an explicit overflow
  health record.
- **Explicit gaps over false emptiness**: Querying `holon inbox read --after <pos>`
  where `pos < retained_floor_position`—or when an upstream MCP source reports
  `truncated` / `gap`—returns a structured `gap_detected` status rather than
  pretending no events occurred.
- **Agent deletion cleanup**: Deleting an agent purges its rows across all
  per-agent `inbox.db` tables and invalidates any remaining
  `inbox_source_pending_deliveries` rows targeting that agent (freeing orphaned
  staging payloads once no other pending targets remain) within the agent
  deletion lifecycle.

---

## Phased Rollout Plan

Tracked under `#4772`:

### Phase 1 — Core `inbox.db` Ledger, `holon inbox` CLI & Dedicated Webhook Ingress

1. **B1 (`#4777`, completed)**: Implement the isolated `inbox.db` store, `O(1)`
   `inbox_agent_state` watermarks & wake-gate transitions (`record_only` /
   `windowed` / `immediate`), scoped deduplication tombstones, empty-ping
   coalescing, quota backpressure, and `purge_agent`.
2. **B2 (`#4778`, completed)**: Mount `inbox.db` on `RuntimeHost` and expose
   `holon inbox <status|read|ack>` CLI commands (including `--ack-through` and
   `--group-by-key`) plus HTTP control/caller surfaces, with zero prompt/docs
   changes.
3. **B3 (`#4779`)**: Add dedicated side-by-side Inbox Webhook ingress
   (`POST /api/inbox/webhooks/{token}` + `holon inbox webhook <url|list|rotate|revoke>`
   backed by `inbox_webhook_tokens` with `v1 -> v2` schema migration), lazy
   `inbox.db` mounting in `RuntimeHost::with_inbox`, the asynchronous
   `inbox.db -> RuntimeHandle` wake bridge (with self-describing CLI hints in
   the wake notice), and agent deletion `purge_agent` wiring—while leaving
   legacy `/api/callbacks/wake/{token}` and embedded `holon docs` untouched.
4. **Follow-up Phase 1 Extensions**: Preserve subscription wake hints across
   `WaitFor(external)` settlement and expose waiting WorkItem reasons (`#4913`);
   Web GUI Webhook + Inbox status panel (`#4776`).

### Phase 2 — Structured Standing Subscriptions via MCP Events (`SEP-3415`)

1. **C1**: Add MCP `io.modelcontextprotocol/events` client discovery, operator
   resource grant enforcement, domain settle metadata (`wake_class`,
   `group_key`), and `InboxBinding::McpSubscription` `poll` lifecycle +
   `holon inbox sub <add|list|status|remove>` CLI.
2. **C2**: Extend to `stream` and signed dynamic `webhook` receivers plus Web
   GUI subscription health diagnostics.

---

## Acceptance Matrix

| Scenario | Required Observation |
| :--- | :--- |
| **Webhook burst while agent is busy or offline** | 100 rapid callbacks commit 100 ordered `inbox_entries` rows in `inbox.db` with zero `RuntimeDb` writer lock contention and at most **one** coalesced wake turn; `holon inbox read` scans metadata without loading unrelated `inbox_payloads` blobs. |
| **Wake gate (`record_only` / `windowed` / `immediate`)** | `record_only` entries persist without advancing `eligible_wake_position` or waking the agent; `windowed` entries coalesce behind `wake_hold_until` (bounded by `max_hold_ms`); an `immediate` entry pierces any active hold window and wakes the agent once with all accumulated entries. |
| **Webhook commit failure vs. lost HTTP `2xx` retry** | Storage/quota failure returns non-`2xx` with no checkpoint advance; retrying an already-committed `external_event_id` matches `inbox_dedup_tombstones` (even after entry retention pruning) and returns `2xx` without a second entry or wake. |
| **Daemon crash between `inbox.db` commit and `RuntimeDb` bridge** | Committed entries and checkpoints survive restart; undischarged `eligible_wake_position > discharged_position` watermarks are replayed after recovery. |
| **Wake-eligible event arrives during the turn, before `WaitFor(external)` or during `awaiting_final_report`** | Both `silent` and `final` settle normally, with the `Brief` and wait committed atomically in `final`. The retained `pending_wake_hint` triggers the next `WakeHint` turn after `Idle`, even when the Inbox watermark is already discharged. The entry is readable and `acked_at` stays unchanged until explicit acknowledgement. |
| **Wake-eligible MCP event arrives after `WaitFor(external)`** | The subscription wakes the idle agent even if the event retires the subscription; the committed entry remains readable and the agent can resume the relevant WorkItem. |
| **Multiple WorkItems are waiting** | The `WakeHint` context shows each waiting WorkItem and its reason. No WorkItem is automatically claimed or unblocked, and `ContinueActive` does not spin. |
| **Peer access and independent inboxes** | A and B receive the same `external_event_id`. With equivalent admission, A can read and ACK B's entry by targeting B. Only B's `acked_at` changes. An entry belonging to A cannot be read or ACKed through B's route. Repeat with B declared and no declaration. |
| **Quota exhaustion, retention floor, or capability rotation** | Quota exhaustion backpressures intake and marks binding `degraded` without evicting unread entries; reading below `retained_floor_position` reports `gap_detected`; trigger rotation/revocation fences new receipts immediately. |
| **Exclusive single-consumer fan-out, crash recovery, and gaps (#5471/#5472)** | One daemon-local Source Host and Stream collects once for all compatible aliases and cross-descriptor bindings; Tx #1 commits source dedup, frozen authorized targets, bounded staging payload, and `committed_cursor` atomically (rejecting stale `stream_generation`); Telegram confirms upstream only after Tx #1 commits; Feishu surfaces non-replayable gaps explicitly; slow/full target B never blocks healthy target A and resumes in order across restart; pause/revoke/re-gen never leaks old pending targets to another binding or generation; verified replayable GitHub sources use the Replayable Source Stream strategy with independent per-binding checkpoints (#5554). |
