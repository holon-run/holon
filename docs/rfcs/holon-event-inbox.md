---
title: "RFC Draft: Holon Event Inbox"
date: 2026-11-22
status: draft
---

# Holon event inbox

**Decision proposed:** give each agent a durable inbox for events from its standing subscriptions. An issue opened at 09:00 should still be available at 10:00 even if the agent was offline, no WorkItem was waiting, or a notification failed. This guarantee starts when Holon accepts the occurrence; an offline host cannot recover events a source cannot replay.

The [MCP event plugin RFC](mcp-event-plugin-contract.md) ends at durable receipt. This RFC starts there: who can see a receipt, when to notify, what an ACK means, and when an entry can resume an execution. The inbox is neither a second scheduler nor a new channel for operator instructions.

## What to borrow from AgentInbox

Reference implementation: [AgentInbox README at `47bfb4e`](https://github.com/holon-run/agentinbox/blob/47bfb4e66e0bee44bab57fa94a4de56d546b87cd/README.md) and [subscription fan-out, activation and ACK implementation](https://github.com/holon-run/agentinbox/blob/47bfb4e66e0bee44bab57fa94a4de56d546b87cd/src/service.ts).

| AgentInbox today | Proposed in Holon |
| --- | --- |
| A source can serve multiple agent subscriptions. Matching a source event produces inbox items/entries for the recipient. | Keep the resource-scoped standing subscription and per-owner entry. MCP supplies event occurrences; plugin authors need not implement routing to agents. |
| An activation target can receive a batched notice. The Holon integration uses a wake hint; the agent reads entries via CLI. The callback is not the authoritative event payload. | Record the occurrence first. Schedule an internal notification that refers to the inbox; no external wake callback and no CLI round trip to retrieve the authoritative entry. |
| Reading is separate from ACK; the CLI supports ACK through a particular entry. | Make read and idempotent consumption ACK host operations. ACK is not deletion, provider-side processing, or proof that a WorkItem completed. |

Do not embed the AgentInbox daemon, duplicate its provider adapters or copy its entire public API. Existing AgentInbox integrations continue unchanged. Do not run both paths for the same feed expecting automatic cross-system deduplication; cutover is explicit.

## Minimum durable records

| Record | Identity and purpose |
| --- | --- |
| Standing subscription | Local ID, owning agent, selected plugin instance and connection, event name and validated arguments, grant, binding generation, delivery mode, status, remote checkpoint and last gap. Store secret references separately. |
| Event receipt / inbox entry | Unique `(local subscription, generation, eventId)`; owner, immutable `entry_id`, host-assigned monotonic inbox position, source/subject, occurred and received times, bounded payload or durable restricted reference, external provenance, nullable `acked_at`. One row can serve both roles for the MVP. |
| Notification intent | Durable, coalescible “entries available” signal scoped to owner; includes a local high-water position. Delivery attempts and retry state are separate from entries. |
| Wait claim | Existing runtime wait identity, execution owner/revision, subscription generation, exact selector and lower-bound position; on match, the entry reference and admission state. Not a subscription, and not an ACK. |

Do not use the opaque upstream cursor as an inbox position. Do not deduplicate globally by `eventId`: if two subscriptions receive the same upstream occurrence, both must see it; ACK in one never affects the other. In the MVP each logical subscription has its own worker or webhook route. Sharing upstream delivery is a later optimization and must preserve independent grants, checkpoints and recipient fan-out.

## Receipt and crash recovery

1. Resolve the authenticated transport binding. Check it is live and granted, the expected event name and applicable resource match, and the schema and size are acceptable. Where the payload carries no resource, attribution must come from the resource-bound delivery, not a guess from the event text. Treat all content as external data. Route verification, heartbeat, termination and gap controls separately from occurrences.
2. In one storage transaction, recheck the generation; insert the entry if new, assign its local position, and record a durable dispatch intent. Advance only the transport checkpoint safe for the committed input. For poll, commit the **entire page** and checkpoint or neither. Do not re-notify on duplicate. A reused identity with contradictory event content is a source fault: quarantine and surface it, do not overwrite the first receipt.
3. Only after commit may the webhook ingress return success. An authentic retry of a committed event also gets success. Stream and poll have no wire receipt call. Process durable intents after commit; after a crash, replay undischarged intents even if the source never redelivers. Failed local writes never produce a positive receipt or advance a checkpoint.
4. Match eligible waits before sending a general notification for the same entry. Admission belongs to the [runtime transition boundary](runtime-transition-commit-contract.md): claim the wait and enqueue its exact continuation atomically, with a uniqueness fence on the claim. If inbox and admission use separate transactions, retry via the durable intent, not by relying on a process-local callback. Receipt is not conditional on a model turn or on immediate wake admission.

## Agent interface and notification policy

Names below describe proposed host operations, not registered tools or MCP methods. The runtime supplies caller identity. A subscription is scoped to the agent; a WorkItem is needed only when that execution elects to wait.

| Operation | Contract |
| --- | --- |
| `Subscriptions.add / list / status / remove` | Bind a permitted concrete source, e.g. `github.issue.opened(repo="holon-run/holon")`. Return a local handle and start position; expose delivery health and gaps. Removal fences ingress and future matches before remote cleanup; cleanup retries do not restore the grant. |
| `Inbox.read` | Default to unacknowledged entries, ordered by local position. Return IDs, summaries, provenance and a bounded page token. A detail read uses an owner-scoped entry ID. Neither form claims or ACKs. |
| `Inbox.ack` | ACK explicit entry IDs after processing; repeats succeed without new effects. Optionally ACK a contiguous unfiltered owner-inbox prefix through a returned position; refuse ambiguous filtered-page or foreign-owner prefixes. Never send an upstream ACK or mark a provider object as read. |
| `Inbox.wait_resource` + `WaitFor` | Resolve a local wait resource for an owned subscription, generation, `after` position and optional exact subject. Pass it to `WaitFor(wake=external, resource=…, delivery=…)`. No remote call, new subscription, or polling turn. |

`Subscriptions.add` distinguishes **opening** from **active**. Report active only after the initial poll checkpoint commits, the stream confirms `active`, or the webhook registration succeeds and the receiver can accept deliveries. Expose the starting local position from before intake opened. For a follow-then-trigger workflow, wait for active before triggering the external action; a local handle alone cannot close a gap at the source.

When the agent is busy or offline, entries accumulate subject to retention. Under a notify policy, coalesce pending positions into one bounded notice (“new entries through position N”), not one model turn per event. A quiet policy records entries without an unsolicited turn. Notification failure retries with backoff; even a lost or redundant notice changes neither readability nor ACK state. A general notice cannot resume a particular WorkItem or clear its blockers.

## Exact waits and races

`after` is an exclusive **local** position, fixed before the action whose result the agent wants to observe. For example, take the position returned by subscription creation, trigger CI, then register a wait for that CI subject after that position. An event received between triggering CI and calling `WaitFor` is eligible. To wait only for future occurrences, capture the current head instead. Filtering by subject is supported only when the adapter/binding can identify it unambiguously.

Register the wait and check retained entries under one serialization boundary with receipt/claim processing. If an eligible entry already exists, resolve the wait without sleeping; otherwise leave it armed. The dispatch path performs the same match for event-after-wait. Match owner, subscription, generation, subject and position; check the runtime's cancellation, replacement, stop and completion fences again at admission. Never wake whichever WorkItem happens to have focus. For the MVP one entry satisfies at most one exact wait within a subscription (earliest eligible registration wins); another independent consumer needs its own subscription. Winning a wait does not consume the inbox item. Conversely, explicit ACK by an ordinary reader is not a wait claim and must not race a previously armed wait out of its match.

## Bounds and failure visibility

- Bound payload size, page size, per-agent storage, retry rate and notification frequency. Keep subscription health, receipt/duplicate counts, oldest unread age, last successful intake, gaps and pending dispatch age observable without logging payloads or secrets.
- ACKed entries may expire under retention. Preserve receipt tombstones across the accepted retry/replay horizon and protect pending dispatch/claim references. A filtered page token or wait position older than the retained floor returns a visible gap, not “no events.” Never silently evict unread entries or ACK past a loss; on exhaustion backpressure where possible, record degraded health and require reconciliation when replay is unavailable.
- Revocation stops intake and wait matching immediately; reads of retained restricted payloads must still pass current access policy. Expose a revoked/terminated binding to its owner without admitting a successful event match. Upstream gaps and local overflow are health records, not fabricated GitHub events.

## Acceptance cases

The worktree MVP implements the host-owned store for replayable poll sources:
binding checks, cursor and delivery transaction, deduplication, pending
notification records, and explicit local acknowledgement. A test-only adapter
uses an inbox position to drive the existing external `WaitFor` on a real
runtime. It does not add an agent tool, register a poll loop in the daemon,
or make inbox notification and scheduler admission one transaction. The normal
daemon and CLI do not expose this slice yet.

| Scenario | Required observation |
| --- | --- |
| Agent offline, no wait; several issues open | Separate entries survive restart; at most one pending coalesced hint for the batch; read twice returns the same unacknowledged IDs. |
| Webhook commit fails, or commit succeeds but its HTTP response is lost | First case: non-success and no checkpoint; second: retry succeeds without a second entry, notification intent or admission. |
| Crash after poll receipt but before dispatch | Page and checkpoint agree after restart; a persisted intent still causes dispatch. Test the inverse crash before commit as well. |
| Event just before or after wait registration; unrelated, cancelled or replaced wait | Exactly the eligible original execution continues once in either ordering; negative cases produce no such continuation. ACK state is unchanged. |
| Two subscriptions see one `eventId`; another agent guesses an entry ID | Two independently readable entries; ACK affects only its owner/binding; foreign read, wait and ACK reveal no payload. |
| Cursor expires, quota fills, or access is revoked mid-delivery | Report gap/degradation/revocation, do not assert continuity, and never admit an event from a fenced generation. |

Implementation gate: exercise receipt, dispatch recovery and exact admission against the real storage and runtime transition paths, including crash injection. The older [wait bridge fixture](../../tests/mcp_events_wait_bridge.rs) motivates these cases but is not evidence that this inbox or the Events wire protocol is implemented.
