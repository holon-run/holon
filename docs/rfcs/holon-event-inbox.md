---
title: "RFC: Holon Event Inbox and Coalesced External Ingress"
date: 2026-12-01
status: draft
issue:
  - 4612
  - 4761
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
notice (`"new entries through position N"`, or zero turns under a `quiet`
policy). When the agent wakes, it reads bounded batches and acknowledges
processed entries via the `holon inbox` CLI rather than paying one LLM turn per
inbound HTTP request or losing intermediate payloads to blind `wake_hint`
coalescing.

The Event Inbox core is intentionally **source-agnostic**:

1. **Tier 1 — Providerless External Trigger Ingress (Zero-Plugin Default)**:
   Agent-level [External Trigger capabilities](./external-trigger-capability.md)
   can commit raw HTTP callbacks directly into the target agent's Event Inbox
   before signalling a coalesced wake, solving webhook flood protection and
   payload retention out of the box without any adapter plugin.
2. **Tier 2 — Structured Standing Subscriptions (MCP Events `SEP-3415`)**:
   External MCP Event servers (`io.modelcontextprotocol/events`) supply typed
   `poll`, `stream`, or signed `webhook` occurrences into the same host-owned
   receipt, checkpoint, `WaitFor` claim, and local ACK machinery—without
   embedding vendor schemas or a separate Node daemon into Holon core.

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
  protects the scheduler via level-triggered coalescing, which works well when an
  external system (such as a standalone `AgentInbox` daemon or GitHub API)
  already retains its own queryable backlog. However, for push-only webhooks
  that have no upstream replay queue—or when standalone `AgentInbox` introduces
  separate daemon lifecycle, `HOLON_EXTERNAL_TRIGGER_URL` registration drift,
  and cross-process `WaitFor` race windows—coalescing raw `wake_hint` payloads
  overwrites intermediate occurrences while the agent is mid-turn.

Embedding the **storage, deduplication, coalesced notification, local ACK, and
exact `WaitFor` matching** kernel inside Holon—while keeping provider-specific
adapters, outbound replies, and model-facing tool surfaces outside the core—
eliminates both failure modes cleanly.

---

## Architectural Guardrails

### 1. Source-Agnostic Core, Two Intake Tiers

Do not couple the inbox ledger exclusively to MCP Events (`SEP-3415`) plugins,
and do not embed third-party SaaS schemas (GitHub, Feishu/Lark, Slack, email)
into `holon-runtime`:

| Tier | Intake Source | Purpose |
| :--- | :--- | :--- |
| **Tier 1: Providerless Webhook Ingress** | Agent [External Trigger](./external-trigger-capability.md) HTTP callback | Zero-plugin durable buffering + coalesced wake for bare-URL third-party webhooks, scripts, alerts, and push-only hooks. |
| **Tier 2: Standing Subscriptions** | External MCP Event servers (`io.modelcontextprotocol/events`, `SEP-3415`: `poll`, `stream`, signed `webhook`) | Resource-scoped typed event streams with upstream cursor checkpoints, explicit operator grants, and gap detection. |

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
     + updated checkpoint + a `pending_dispatch_intent` row atomically to
     `inbox.db`, and immediately returns HTTP `2xx` (for webhooks) **without
     acquiring `RuntimeDb`'s writer lock or the target agent's mutation lock**.
  2. A host background bridge drains `pending_dispatch_intent` records, submits
     exact `WaitFor` claims or coalesced wake hints through the
     [Runtime Transition Commit Contract](./runtime-transition-commit-contract.md)
     and [Agent Activation, Settlement, and Dispatch](./agent-activation-settlement-and-dispatch.md),
     and marks the intent discharged idempotently.
  3. On daemon restart, undischarged intents in `inbox.db` are replayed safely
     even if the upstream source never redelivers.

### 3. CLI-First Surface & Zero Standing Prompt Tax

Following [Prompt Single-Owner Architecture and Tool Surface Convergence](./prompt-ownership-and-tool-surface-convergence.md):

- **No sprawl of standing Native Tools**: Reading batches, acknowledging
  entries, and managing subscriptions are exposed through **`holon inbox` CLI
  subcommands** + offline `holon docs` (`L5`), not as 7–8 permanent model-facing
  JSON tool schemas in `tools[]`.
- **Native `WaitFor` reuse**: Only `WaitFor(wake = "external", ...)` remains a
  first-class Native Tool, extended to accept a local inbox wait selector
  (`binding_id`, `after_position`, optional `subject`) because `WaitFor` is a
  turn-settling scheduler primitive.
- **Just-in-time wake guidance (`L4` / Turn Envelope)**: Ordinary turns pay zero
  system-prompt tokens for inbox rules. When a coalesced inbox notification
  wakes an agent, the wake envelope itself states the unread count,
  `high_water_position`, and exact CLI commands (`holon inbox read` /
  `holon inbox ack --through <pos>`).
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
- **Inbound-only kernel**: Holon Event Inbox owns inbound durability, coalesced
  reactivation, local ACK, and exact `WaitFor` matching (while Holon's native
  `Timer` subsystem owns time-based scheduling). Platform-specific context
  window queries, cloud document/attachment conversion, credential brokering
  (`uxc`), and **outbound replies** (`deliver invoke`) remain in MCP tools,
  `uxc`, and skills.

---

## Core Data Model (`inbox.db`)

| Record | Identity and Responsibility |
| :--- | :--- |
| **`InboxBinding`** | `binding_id`, `owner_agent_id`, `kind` (`external_trigger` \| `mcp_subscription`), `generation`, `notify_policy` (`coalesced` \| `quiet`), `status` (`opening` \| `active` \| `paused` \| `revoked` \| `degraded`), optional MCP `(plugin_instance, connection_id, event_name, validated_args, grant_ref)`, optional `remote_checkpoint`, and `last_gap`. |
| **`InboxEntry`** | Immutable `entry_id`, `owner_agent_id`, `binding_id`, `generation`, host-assigned per-agent monotonic `position: u64`, optional `external_event_id` (unique per `(binding_id, generation, external_event_id)` when present), `source`, optional `subject`, `occurred_at`, `received_at`, bounded inline `payload` (or content-addressed blob ref within `agent_home` / managed store), `provenance`, and nullable `acked_at`. |
| **`NotificationIntent`** | Coalescible per-agent `"entries available"` intent tracking `high_water_position`, `discharged_position`, attempt count, and retry backoff—decoupled from entry readability and `acked_at`. |
| **`WaitClaim`** | Runtime `wait_id` + `wait_generation`, `owner_agent_id`, bound `work_item_id`, `binding_id`, `binding_generation`, exclusive `after_position: u64`, optional exact `subject`, and on match `(matched_entry_id, admission_state)`. |

### Ordering and Deduplication Rules

1. **Monotonic local `position`**: Never use an opaque upstream cursor or
   provider timestamp as the inbox order. `position` is assigned strictly
   monotonically per `owner_agent_id` inside `inbox.db` commit order.
2. **Scoped deduplication**:
   - For structured subscriptions (or webhooks supplying an explicit
     `Idempotency-Key` / `X-Request-Id` / event ID header), deduplicate on
     `(binding_id, generation, external_event_id)`.
   - Never deduplicate globally across different agents or distinct bindings:
     if two subscriptions observe the same upstream occurrence, each binding
     receives its own independent `InboxEntry` and independent ACK state.
   - Authentic retries of an already-committed `(binding_id, generation, external_event_id)`
     with matching payload digest return `2xx` without inserting a duplicate
     entry, advancing `NotificationIntent`, or re-triggering waits.
   - Reusing the same `(binding_id, generation, external_event_id)` with
     contradictory payload content is recorded and quarantined as a source
     fault without overwriting the first committed receipt.

---

## Receipt, Notification, and Exact `WaitFor` Semantics

### 1. Atomic Intake and Crash Recovery

1. **Validate before write**: Verify that the target `InboxBinding` is `active`
   (and target agent is not `Stopped` / `Deleting`), payload size is within
   configured bounds, and any transport signature or capability token matches.
   Control frames (webhook verification challenges, heartbeats, upstream gap
   notices) are handled outside normal `InboxEntry` insertion.
2. **Single `inbox.db` transaction**: Recheck `binding.generation`; insert new
   `InboxEntry` row(s) with monotonic `position`(s); advance `remote_checkpoint`
   (for `poll`, commit the entire page + checkpoint atomically or neither); and
   upsert the owner's `pending_dispatch_intent` (`high_water_position`).
3. **Wire acknowledgement**: Webhook HTTP `2xx` is returned **only** after the
   `inbox.db` transaction commits. Storage failure or quota exhaustion returns
   a non-`2xx` (`503` / `429`) without advancing checkpoints.
4. **Bridge dispatch priority**: For each newly committed entry, the host bridge
   evaluates eligible `WaitClaim`s **before** emitting a general coalesced wake
   notice.

### 2. Notification Policies (`coalesced` vs. `quiet`)

- **`coalesced` (default)**: While an agent is running a turn, offline, or
  backed up, newly committed entries advance `NotificationIntent.high_water_position`
  without enqueuing per-event turns. At most **one** pending inbox wake notice
  is active for the agent (`"N unacknowledged entries available through position P"`).
  A general inbox notice never auto-resumes a blocked `WorkItem` or clears its
  `WaitCondition`.
- **`quiet`**: Entries commit to `inbox.db` and remain available for explicit
  `holon inbox read` inspection or exact `WaitFor` claims, but never trigger
  unsolicited wake turns.
- **ACK semantics**: Reading entries never ACKs them. `holon inbox ack` marks
  local consumption (`acked_at`) idempotently; it never deletes audit metadata
  immediately, never mutates upstream provider state (e.g., marking external
  emails/notifications read), and never implies a `WorkItem` is complete.

### 3. TOCTOU-Free Exact `WaitFor` Matching

`after_position` is an exclusive **local** inbox position captured *before*
triggering the external side effect whose completion the agent wants to await:

1. Capture `pos` (from `holon inbox status` or subscription activation).
2. Trigger the external action (e.g., push branch / start CI / dispatch job).
3. Call `WaitFor(wake = "external", ...)` anchored to `(binding_id, after_position = pos, optional subject)`.

Registration and intake matching serialize against `inbox.db` for that binding:

- **Event arrived before `WaitFor` registered**: Registration scans retained
  entries with `position > after_position` matching `(binding_id, generation, subject)`.
  If an eligible entry already exists, the wait claims it and resolves
  immediately without sleeping.
- **Event arrives after `WaitFor` registered**: The dispatch bridge matches
  `(owner_agent_id, binding_id, generation, subject, position > after_position)`,
  verifies the runtime's cancellation, replacement, stop, and completion fences
  at admission, and resumes **that exact bound `WorkItem` continuation**—never
  whichever `WorkItem` happens to hold current focus.
- **Orthogonality of claim and ACK**: One entry satisfies at most one `WaitClaim`
  within a binding (earliest eligible wait wins). Winning a `WaitClaim` does not
  set `acked_at`, and calling `holon inbox ack` from an ordinary turn never
  races an armed `WaitFor` out of its eligible match.

---

## CLI, HTTP, and MCP Plugin Contracts

### 1. `holon inbox` CLI Surface

All commands support `--json` (default machine-readable JSON when piped) and
enforce fail-closed `HOLON_CALLER_*` validation: an agent subprocess may access
**only** `self` (`owner_agent_id == caller_agent_id`) and must satisfy its
`AgentCapabilityPolicy`; operators may pass `--agent <id>` (defaulting to
`default_agent_id`).

- `holon inbox status [--agent <id>]`
  Returns `head_position`, `retained_floor_position`, `unread_count`,
  `oldest_unread_at`, and per-binding health/gap summaries.
- `holon inbox read [<entry_id>] [--agent <id>] [--binding <id>] [--after <pos>] [--limit <n>] [--include-acked]`
  - List mode (no `<entry_id>`): returns bounded summaries ordered by `position`
    ascending (default unacknowledged only, bounded `limit`) plus `next_after_position`.
  - Detail mode (`<entry_id>`): returns full bounded payload and provenance for
    one owner-scoped entry.
- `holon inbox ack (--id <entry_id>... | --through <pos>) [--agent <id>]`
  - `--id`: idempotently acknowledges explicit owner-scoped entry IDs.
  - `--through <pos>`: acknowledges the contiguous unfiltered prefix of the
    owner's inbox up to `pos`; refuses filtered-view ambiguity or `pos` values
    ahead of `head_position`.
- **Stage 2 subscription subcommands**:
  `holon inbox sub <add|list|status|remove>` managing `InboxBinding::McpSubscription`
  records (`opening` vs. `active` readiness, initial `start_position`, grant
  status, and fenced removal before remote unsubscribe).

### 2. Coordination with `holon agent trigger` (`#4761`)

Agent-level External Trigger (`holon agent trigger <url|status|rotate|revoke>`)
serves as the zero-plugin **Tier 1** HTTP ingress into the Event Inbox:

- Incoming `POST /api/callbacks/wake/{token}` (or explicit inbox-mode trigger
  deliveries) can persist each accepted callback payload into the target agent's
  `default_external_trigger` `InboxBinding` in `inbox.db` before firing the
  coalesced wake bridge.
- Rotating or revoking the trigger (`holon agent trigger rotate|revoke`) bumps
  or revokes the binding generation so stale tokens stop intake and wait
  matching immediately while already-retained `inbox.db` entries remain
  auditable under owner policy.

### 3. Tier 2 MCP Event Plugin Wire Boundary (`SEP-3415`)

When structured subscriptions are enabled in Phase 2:

- **Discovery is not authorization**: Inspect `server/discover` for
  `io.modelcontextprotocol/events` and page `events/list` for event schemas and
  delivery modes (`poll`, `stream`, `webhook`). Opening a subscription requires
  an explicit local operator grant intersecting `(plugin_instance, connection, event_name, concrete_resource_args)`.
  Ambiguous overlapping plugins return `ambiguous_source` with candidate handles
  rather than picking an implicit install-order winner.
- **`opening` vs. `active`**: `holon inbox sub add` reports `active` only after
  the initial `poll` checkpoint commits, `stream` confirms active, or signed
  `webhook` challenge verification succeeds on a dedicated MCP Events webhook
  route (separate from `/api/callbacks/wake/{token}`).

---

## Retention, Backpressure, and Failure Visibility

- **Hard bounds**: Enforce configurable limits on per-entry payload bytes, page
  size, per-agent `inbox.db` storage quota, webhook intake rate, and wake
  notification frequency.
- **No silent unread eviction**: ACKed entries age out under retention while
  preserving compact deduplication tombstones across the accepted retry/replay
  horizon (and protecting any entry referenced by an active `WaitClaim`). Unread
  entries are **never** silently evicted: when an agent's unread quota fills,
  apply HTTP `429` / `507` backpressure on webhook intake (or pause polling),
  mark the binding `degraded`, and surface an explicit overflow health record.
- **Explicit gaps over false emptiness**: Querying `holon inbox read --after <pos>`
  or registering `WaitFor(after_position = pos)` where `pos < retained_floor_position`—or
  when an upstream MCP source reports `truncated` / `gap`—returns a structured
  `gap_detected` status rather than pretending no events occurred.
- **Agent deletion cleanup**: Deleting an agent purges its `inbox.db` bindings,
  entries, tombstones, and pending dispatch intents within the agent deletion
  lifecycle.

---

## Phased Rollout Plan

### Phase 1 — Core `inbox.db` Ledger, `holon inbox` CLI & ExternalTrigger Ingress

1. Implement the isolated `inbox.db` store (`InboxBinding`, `InboxEntry`,
   `NotificationIntent`, `WaitClaim`) and the asynchronous durable-intent bridge
   to `RuntimeHandle` wake admission and `WaitFor(external)` resolution.
2. Expose `holon inbox <status|read|ack>` CLI commands, HTTP operator diagnostic
   read surfaces, and `holon docs` operational guidance (zero new standing
   model tools).
3. Wire Tier 1 ExternalTrigger callback deliveries into `inbox.db` so bare-URL
   webhooks gain burst-safe durability and coalesced wake notifications
   immediately alongside `#4761`.

### Phase 2 — Structured Standing Subscriptions via MCP Events (`SEP-3415`)

1. Add MCP `io.modelcontextprotocol/events` client discovery, operator resource
   grant enforcement, and `InboxBinding::McpSubscription` lifecycle (`poll`
   first, followed by `stream` and signed `webhook` receivers).
2. Expose `holon inbox sub <add|list|status|remove>` CLI commands and Web GUI
   subscription health diagnostics.

---

## Acceptance Matrix

| Scenario | Required Observation |
| :--- | :--- |
| **Webhook burst while agent is busy or offline** | 100 rapid callbacks commit 100 ordered `InboxEntry` rows in `inbox.db` with zero `RuntimeDb` writer lock contention and at most **one** coalesced wake turn; `holon inbox read` returns deterministic unacknowledged batches. |
| **Webhook commit failure vs. lost HTTP `2xx` retry** | Storage/quota failure returns non-`2xx` with no checkpoint advance; retrying an already-committed event ID returns `2xx` without creating a second entry, wake notice, or wait match. |
| **Daemon crash between `inbox.db` commit and `RuntimeDb` bridge** | Committed entries and checkpoints survive restart; undischarged `NotificationIntent` / `WaitClaim` intents replay and trigger admission exactly once after recovery. |
| **Event arrives just before vs. just after `WaitFor(after_position)`** | Both orderings resume the exact bound `WorkItem` once without sleeping past an already-received match; unrelated/cancelled/replaced waits and `focus` WorkItems are never falsely resumed; `acked_at` remains unchanged until explicit `holon inbox ack`. |
| **Cross-agent isolation & `HOLON_CALLER_*` boundary** | Two bindings observing the same upstream `event_id` maintain independent entries and ACK states; foreign-agent `read` / `ack` / `WaitFor` under `HOLON_CALLER_*` fails closed without leaking payloads. |
| **Quota exhaustion, retention floor, or capability rotation** | Quota exhaustion backpressures intake and marks binding `degraded` without evicting unread entries; reading/waiting below `retained_floor_position` reports `gap_detected`; trigger rotation/revocation fences new matches immediately. |
