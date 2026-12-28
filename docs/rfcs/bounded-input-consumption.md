---
title: "RFC: Bounded Input Consumption"
date: 2026-10-14
status: accepted
handle: rfc-bounded-input-consumption
---

# Bounded Input Consumption

This contract implements the approved P1/P2 direction of issue #3530. Acceptance
of the contract is not evidence that both implementation stages have shipped.
P1 and P2 require separate tests and pull requests. Waiting for future input uses
the existing `WaitFor` contract; there is no new `AwaitInputs` tool or P3 stage.

Related contracts:

- [Activation/Turn owner identity](activation-turn-owner-identity.md)
- [Unified execution protocol](scheduler-work-item-unified-execution-protocol.md)
- [Agent message routing](agent-message-routing-context.md)
- [Operator safe points](operator-interjection-safe-points.md)
- [Waiting and reactivation](waiting-plane-and-reactivation.md)

## Current structure and stages

The scheduler selects and durably claims a canonical queue anchor, then admits
eligible task-result settlements for that execution. Context construction
already renders multiple admitted results. Task-result notification messages
and settlement identities are not interchangeable.

P1 adds bounded initial input batches. Baseline tests must first count actual
activations, provider requests, and admitted/settled result identities; the
existing limit of eight settlements does not prove one activation per result.
Keep working result paths rather than introduce a second reducer.

P2 attaches eligible inputs to an already-running turn at a provider-request
safe point. It reuses the location and persistence pattern of operator
interjections, not their identity, trust, or authority.

## Grouping is not authority

Grouping means presenting several original inputs in one execution. It never
merges message identities, permissions, reply routes, or settlement obligations.
Do not infer grouping or authority from body text.

For an input with a runtime-validated recipient relationship, use:

1. an explicit recipient WorkItem owner, or the canonical completed reply-wait
   Task's original captured receiver owner when the message has no explicit one;
2. otherwise, the source's explicit lifecycle or exact delivery scope;
3. otherwise, for an ordinary unbound agent message, its authenticated runtime
   sender and required source/session boundary.

An invalid or conflicting relationship must not fall back to a sender bucket.
The sending agent's WorkItem and the recipient's current focus do not establish
recipient ownership. In particular, the sender relation is not a transitive
bridge between owner A, an unbound message, and owner B.

Dispatch and live attachment use the same reply-owner selection: prefer an open
captured owner, ordered by the original Task creation time at millisecond
precision and then Task ID. If no open captured owner remains, keep the
deterministic ended-owner binding for canonical non-model disposition. Missing
or invalid ownership does not become sender fallback. Derivation never rewrites
the original message or borrows the recipient's current focus.

Unbound ordinary messages from one sender may be presented together without
proving that their bodies describe one business task. Preserve receive order
and all originals: the model, not a runtime latest-only reducer, interprets
subsequent corrections and additions.

Task results and reply-wait settlements retain their canonical source-specific
admission. A legitimate cross-WorkItem waiter may receive its result without
changing the task's captured owner. A shared reply body is presented once, but
each waiter settlement remains an independently counted identity.

## P1: fixed, bounded initial batches

Select the anchor using existing canonical scheduling and control priorities.
Fix a source cutoff or candidate identity snapshot; scan at most 64 candidates.
Do not wait for future inputs or repeatedly drain a live queue to fill a batch.

The initial limits are eight source identities and 24 KiB of rendered UTF-8
input, including headers, provenance, route selectors, and source references.
The anchor and newly admitted result identities count toward the same limit;
the provider context budget may impose a smaller limit.

Reserve capacity before source admission. Do not admit eight results and later
hide some of them to make the context fit. Recovered, already-admitted inputs
must remain visibly recoverable before claiming additional ones.

Within a compatible, equal-priority mixed batch, reserve two places for eligible
task results and two for ordinary messages, then fill remaining capacity using
existing priority/FIFO ordering. A missing source releases its reservation.
Control/operator inputs retain their dedicated precedence.

Oversized single inputs must have a progress path: a bounded preview plus
recoverable original content and complete identity/routing metadata. Without a
recoverable original reference, reject admission rather than silently consume
truncated content.

For a runtime-routed agent reply carrying runtime instruction authority, the
bounded fallback is reference-only (zero body characters). Retain the complete
route, content version and `MemoryGet` reference, never a partial executable
instruction. Prefer the full body when it fits. This does not make operator
input, new agent requests, or runtime recovery guidance previewable. Admission
rejections keep the source queued and publish their audit through the same
mutation owner as the observed State.

## Persistence and per-input settlement

Reuse canonical queue transitions, execution authority, turn input identities,
incoming transcript evidence, and the task-result settlement ledger. Historical
`ActivationInputAttachment` wire records are not a new execution authority.

For a queue follower, source claim/consumption and durable turn attachment must
commit atomically. Persist each original input ID, its grouping evidence, reply
route, and presentation/source reference before the provider request.

A fully settled, fenced recovery owner wake can instead be consumed before any
turn or activation exists, with atomic queue/audit evidence as specified in
[task-result recovery](task-result-recovery-budget.md#already-settled-owner-wake-consumption).
This is not input admission or delivery, and does not generalize to other
reducer-only sources.

Anchor claim and task-result admission already have separate commits. Preserve
their defined recovery sequence rather than claim a nonexistent cross-source
transaction. Queue consumption at durable attachment and result settlement at
execution terminal are distinct source contracts, not business completion.

Every commit retains execution, owner, source generation/revision, stop,
replacement, completion, and unique-consumption fences. Competing claimants
cannot both attach one input. Recovery reuses durable identities and effects;
it must not requeue an entire batch after a provider or tool effect.

Repeated interrupted replay preserves the original ingress turn stamp. Terminal
queue settlement resolves that stamp through a bounded durable replay chain;
each intermediate turn must retain the same agent, source message, and owner.
Missing intermediate turns, foreign bindings, and cyclic lineage fail closed.

Provider fallback carries input evidence from the complete bounded, validated
turn lineage in original order, deduplicated by message identity, without
readmitting sources or migrating their ownership or settlement identities.

## Replies and forwarding

`SendAgentMessage.reply_context_id` selects a runtime-provided, durably admitted
original message route in the current legal execution. It cannot supply sender,
correlation, authority, or execution ownership.

A unique inherited route remains implicit for backward compatibility. Multiple
eligible routes require an explicit selector for a response or forwarding;
omission is an actionable ambiguity error, not selection of the latest input.
An unrelated third-party send remains a new direct route. `forward=true`
requires a unique or explicitly selected source and preserves original reply
and relay semantics.

The route registry must be recoverable from durable admitted input evidence and
must reject unknown, foreign-execution, and expired selectors. Task results do
not manufacture agent-message reply authority.

## P2: eligibility and safe-point timing

For the same recipient, a task result whose runtime creation/rejoin records
prove `parent_turn_id == current_turn_id` is directly eligible, before any
owner/sender classification. This includes command, child, and existing-agent
reply-wait handles created in this turn; arbitrary later agent messages are not
all results of such handles.

Other exact task/reply/wait sources require canonical delivery eligibility.
Ordinary owner-bound inputs require the current execution owner. Unbound
ordinary messages may only extend a durably established matching sender batch;
a WorkItem turn does not acquire this privilege from its latest sender.

An original reply whose completed Task captures the current receiver owner can
join that owner's later turn at an ordinary provider safe point, even when its
Task's parent is an older turn. This does not relax same-parent TaskResult
eligibility, exact-wait precedence, independent settlement grants, or source and
execution fences. Revalidate the canonical reply relationship and receiver
owner in the attachment transaction; never use a stale planning-only binding.

Attach only when no provider request is in flight and accepted tool calls have
their receipts paired. A background task's already-returned handle is a receipt;
the runtime does not wait for that task to finish.

Each safe point admits at most one fixed batch. New P2 attachments per turn are
bounded by four batches, 32 identities, and 96 KiB, additionally respecting
round/context limits. Prioritize eligible same-turn results within this budget.
Candidate discovery retains the fixed scan order without preparing every Task
body. Qualify each selected original within the same read cut before using it;
the batch limit stops further body preparation, not source validation.

Ordinary inputs only attach before an otherwise-required next provider request.
One exception mirrors operator interjection: after a pure final candidate and
before terminal commit, already-arrived, eligible same-turn task results may be
durably attached and cause another provider request. If none fit, do not wait or
invent a request. Unconsumed inputs retain their subsequent delivery path.

Terminal transitions and `WaitFor`/`CompleteWorkItem` pending-report stages stop
new attachment. Later results use existing continuation/reentry; they cannot
reopen the old turn or override its report binding.

### Live attachment transaction

P2 uses a separate durable live batch, never an enlarged idle-start batch.
Each batch records its current canonical ledger activation, immutable safe point
(original attachment activation and attempt-local target provider round), fixed
cutoff, exact settlement identities, source evidence, and rendered byte budget.
The source's same-parent grant is checked against the durable task's rejoin
fence, not an envelope's claimed turn or the current focus. Reply-wait results
retain the original reply body and independent grants for each waiter.

After the consuming turn completes, an interjected reply follower is consumed
only when its accepted delivery and canonical completed live/idle attachment
agree on the original reply identity. Bare queue state, an unfinished,
interrupted or aborted turn, and an invalid attachment are not consumption
evidence. Remaining waiter recovery still rechecks each captured owner or
exact-wait grant independently; consuming one reply never admits all waiters.

Reducer-only suppression after a parent turn has already delivered a result
preserves canonical admission through terminal settlement. The result settles
as invalid or stale, not model-delivered, without another model call or brief.
An admitted exact-task wait remains authoritative even when the parent
published a waiting report: only its open canonical triggered-wait attempt
or same-owner exact-task rejoin, with the matching resolved durable task wait,
permits model reentry. The source, task, message, and captured owner must agree;
a replaced wait or an unrelated result grants no exception.

Source revalidation and admission, queue/delivery consumption, the agent-state
CAS, turn attachment, transcript, and audit commit atomically. A competing claim
or stale execution cannot leave an admitted result without its attachment.
New admission is bounded before claiming by both the live-batch budget and the
next request's context/round capacity. Already-admitted evidence is replayed from
the durable snapshot, not clipped by the idle pending-results display limit.
Recovery preserves the predecessor's source identities and budgets; it does not
grant new inputs merely because an old attempt has closed or disappeared.
Recovery rebinds the ledger activation atomically, but preserves each batch's
original safe point and all predecessor snapshots. New batches use the current
attempt's actual provider-round ordinal, not an offset from inherited rounds.
Both boundaries targeting the same request share one attempt-scoped safe point;
a recovered attempt's round two cannot collide with its predecessor's round two.
Context deduplication uses that immutable identity, and the four-batch, 32-identity,
96-KiB cumulative budget includes all inherited batches across every attempt.
Bootstrap closes the canonical attached turn with the interrupted queue/attempt
transition, not an ingress turn selected by its envelope ID. Retained queue
claims recover the validated interrupted lineage leaf rather than the original
attempt. An `ExactTaskRejoin` admission's `recovery_of_attempt_id` selects that
predecessor independently of the legacy queue status: exact-task bootstrap recovery may
requeue its input as `Queued` rather than `Interrupted`. The selected source must
be shared by the claim selector and the persisted successor replay edge.
Provider fallback recovery is a distinct scenario and does not become an
interrupted task replay merely because it has a canonical predecessor.
Direct predecessor selection accepts canonical live or idle attachment;
invalid or ambiguous attachment cannot fall back to an ingress turn. Only a
predecessor without any attachment retains the older P1 envelope fallback.
An attached recovery ancestor requires an explicit interrupted turn terminal.
A legacy batchless ancestor may lack that terminal only when an interrupted
attempt and the exact persisted successor replay edge identify it; any existing
non-interrupted terminal remains ineligible.
This does not relax the existing bounded-replay policy for non-lifecycle
attempts. An already-admitted
notification may yield only to its own interrupted anchor after canonical
source validation; independent rejoin, operator, and exact-waiter barriers remain.
Initial result identities come from that activation's admission ledger, while
live identities also require membership in its persisted batch.
Recovery follows the persisted successor replay edge; claim-local envelope
annotations are not immutable source evidence.

### Rejected idle recovery

Idle snapshot recovery preserves every canonical predecessor, source, owner,
replay, budget, and durable attachment check. A failed check returns a typed
`Validation` error with a stable `idle_input_recovery_<predicate>` code and
`retryable=false`. A bounded, constant `field` distinguishes subconditions;
storage and I/O failures retain their own classification. A claim interrupted
before a snapshot existed still returns no attachment, not a rejection.

Safe diagnostics identify the attach stage and rejected disposition, and may
include format-checked opaque message, turn, and activation IDs. Invalid IDs are
redacted. They never include input bodies, previews, source-ref maps, arbitrary
replay reasons, credentials, or error contexts copied from rejected evidence.

For an already-started canonical recovery attempt, the existing failure
transaction commits the queue and turn as `Aborted` and the attempt as
`Interrupted`, together with the rejection audit, failure brief, transcript,
and `last_runtime_failure` artifact. Artifact processing-state metadata describes
that committed transition; a pre-commit trace is not proof of settlement. A
fenced or rolled-back transaction cannot publish partial success metadata.
Previously interjected followers and predecessor snapshots are not rewritten,
and the rejected source is not automatically requeued. A source-selection
rejection before the new attempt exists retains its earlier no-side-effect
boundary and must not report these attach-stage processing states.

Inspect the failure artifact's code, field, and safe metadata using supported
runtime inspection. Missing evidence means rejected, not recovered; this
contract adds no bypass, SQL repair, automatic rearm, or blind retry. The
historical failures reported in #3576 remain unconfirmed examples until a
supported diagnostic identifies their specific failed predicate.

### Provider fallback handoff

A pre-output provider failure does not settle its admitted task results. Before
the fallback's first provider request, one transaction revalidates the canonical
open attempt, owner/control fences, durable provider recovery directive and
complete terminal predecessor chain. It transfers only those predecessors'
unsettled admitted result identities to the new activation. It never requeues
an original result message, rewrites an ingress turn, migrates the captured task
owner, or selects other pending inputs. An inherited exact-wait grant may belong
to a different WorkItem from the captured task owner.

The transaction persists inherited input evidence and audit references with the
activation rebind. Existing provider-recovery context renders the validated root,
initial batches and predecessor turns; pending results are read from the current
activation. Inherited live batches retain immutable safe points and count toward
the four-batch, 32-identity, 96-KiB cumulative limit, rather than being clipped by
the eight-result initial admission limit. Reentry is idempotent; same-message
interrupted fallback attempts require their own persisted replay edges in
addition to provider lineage. Original input envelopes and source snapshots
remain unchanged. Context that cannot preserve admitted evidence must fail
closed, not silently consume hidden results.

Only the accepted terminal of the receiving activation records model delivery.
A failed fallback leaves its obligation pending for another validated handoff
or bounded recovery. Queue claim/processing alone is never that terminal fact.

## Ordinary wake hints and external events

Ordinary wake hints mean "check durable sources" and coalesce by recipient agent,
without requiring matching owner or sender. They are scheduling signals, not
business inputs. A new hint arriving during a claimed check must retain a path
to a subsequent check.

Actual business events remain in their source's durable queue/inbox with
independent claim/ack obligations. A callback capability or trigger ID identifies
an ingress, not necessarily an upstream sender. Do not guess an owner from
current focus or a payload-provided WorkItem ID.

Exact `WaitFor` obligations match and resume separately; an ordinary pending
check cannot replace their resource, generation, or consumption identity.
New durable external-event adapters, unknown-source event batching, and
webhook/timer attachment into a running turn are outside these implementation
stages. A contentful hint-only callback is not a lossless business-event queue.

## Acceptance evidence

Use existing Rust runtime/provider fixtures, not a synthetic queue simulation.
Compare identical traces before/after: message/result IDs, activations, provider
requests, settlement identities, pending high-water marks, and operator service.

Cover 1/2/8/9 messages and 1/2/8/9/16/17 results; corrections; owner/sender/source
boundaries; shared reply with multiple waiters; budgets; oversized inputs;
operator priority; duplicate/stale/replaced sources; concurrent claimants; and
recovery before/after attachment, provider/tool effects, and terminal settlement.

Report deterministic fixture gains only as measured fixture gains. Real-model
latency or production communication reductions require a separately authorized
experiment. Neither stage authorizes production deployment or PR self-merge.
