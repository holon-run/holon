---
title: RFC: Scheduler–WorkItem Unified Execution Protocol
date: 2026-08-01
status: accepted
handle: rfc-scheduler-work-item-unified-execution-protocol
---

# RFC: Scheduler–WorkItem Unified Execution Protocol

## Summary

Holon's canonical scheduler uses one execution protocol for queued input,
WorkItem continuation, wait resume, task rejoin, and lifecycle interaction.
The protocol keeps deterministic admission, generations, provenance, atomic
commit, and immutable execution evidence while removing scheduler-owned
mirrors of WorkItem and wait lifecycle.

One `ExecutionAttempt` grants one model-execution quantum. An attempt is the
only durable fact that owns the single agent lane. WorkItem, queue, wait, task,
host, and agent-control records remain authoritative for their own lifecycle.
Candidate construction is ephemeral. Admission and settlement are each one
business command and one SQLite transaction.

The ExecutionProtocol readers in `holon-storage` load from the connection or
transaction supplied by the caller and share the persisted row decoders.
Runtime binds closure reads to the admitted transaction and Agent scope and
charges the read material before decoding. Closure retains the WorkItem map
and validates Attempt and Outcome history one row at a time.

Runtime validates command authority and selects changed rows from the reducer's
before and after state. Storage writes those rows and command receipts on the
same transaction as the caller's other writes. Runtime qualifies InputEvidence
from SQL readback before committing.

This RFC supersedes the control-state model in
[Agent Activation, Settlement, and Dispatch](./agent-activation-settlement-and-dispatch.md)
where activation slot, dispatch reservation, WorkDemand, scheduler wait
mirror, and missing-settlement recovery jointly decide future eligibility.
The earlier RFC's provenance, fencing, deterministic transition, idempotency,
atomicity, immutable evidence, and process-global cutover requirements remain
accepted.

## Implementation Status

As of 2026-08-18, canonical admission, turn binding, terminal settlement,
operator interjection, exact wait reconciliation, and startup recovery read
only the unified execution protocol and their owning business ledgers. The
legacy engine and runtime engine selector have been removed. Historical
scheduler control tables and wire shapes remain only as published-migration
compatibility or explicit diagnostic input; they do not grant or settle
execution.

## Motivation

The scheduler was introduced to replace case-by-case coordination among
messages, WorkItems, waits, tasks, turns, and restarts with one explicit
protocol. The current implementation achieved deterministic transitions and
strong persistence boundaries, but also copied business lifecycle into
`slot`, `dispatch`, `WorkDemand`, scheduler waits, activation state, and
missing-settlement recovery.

That duplication makes normal execution depend on agreement among several
authorities. A locally correct transition can leave a reserved lane, stale
focus, missing settlement, or mismatched wait owner that prevents unrelated
work from running. Adding more repair branches preserves the duplicated model
instead of restoring the original goal.

The target is not a third scheduler and not a return to implicit legacy
behavior. It is a smaller canonical kernel with one authority per question.

## Authority Matrix

| Question | Authority | Evidence or projection only |
| --- | --- | --- |
| Is an input queued, claimed, or terminal? | queue/message state | attempt source, Turn, audit |
| Is the agent executing? | one open `ExecutionAttempt` | agent status, historical slot |
| Is a WorkItem runnable, waiting, paused, or terminal? | `WorkItemExecutionState` | plan, todo, focus, WorkDemand |
| What can resume a wait? | `WaitCondition` identity, owner, source, state | dispatch, closure reason |
| Is a task active or terminal? | task ledger | message presence, agent posture |
| May the host admit execution? | host runtime registry phase | loaded-runtime observation |
| May the agent administratively accept work? | agent control | focus, waits, settlement history |
| What is the collaboration focus? | durable WorkItem focus | execution ownership |
| Why did execution start and how did it end? | immutable attempt admission and outcome | future eligibility |

An authority added to admission must replace an existing authority in the
same change. No new durable candidate, reservation, intent, or lifecycle
mirror may be introduced without an explicit authority transfer.

## Core State

### ExecutionAttempt

```text
attempt_id
agent_id
source kind + identity + generation
owner/binding
origin + trust + priority + provenance
admitted fences
state = Open | Settled | Interrupted | ProtocolViolation
run_id / turn_id
recovery_of_attempt_id
terminal_outcome_id
admitted_at / terminal_at
```

Only `Open` owns the agent lane. All other states are terminal and lane-free.
The attempt records execution authority and evidence; it does not own future
WorkItem, queue, wait, or task lifecycle.

An exact wait source retains its `wait_id` and `trigger_message_id`. When the
trigger is a runtime-owned `InternalFollowup`, it also records the typed
`runtime_owned_internal_followup` ingress. The scheduler derives this marker
from the persisted message kind, runtime delivery surface, admission context,
and system/task origin; matching a wait alone never grants it. This preserves
the original message trust and the existing WorkItem/lifecycle followup
admission boundary. Ordinary wait sources gain no provenance exemption.
Admission revalidates marked sources against the durable trigger envelope
inside the transaction, including source identity, revision, origin, and trust.
Older serialized wait sources without the optional marker retain their
previous validation rules.

### WorkItemExecutionState

```text
Runnable(g)
Waiting(g, wait_id)
Paused(g, reason)
Terminal(g, completion)
```

Allowed transitions are:

```text
Runnable(g) or Waiting(g, wait_id) + open attempt
  -> Runnable(g + 1[, recovery_ref])
  -> Waiting(g + 1, wait_id)
  -> Paused(g + 1, reason)
  -> Terminal(g + 1, completion)

Paused(g) -> Runnable(g + 1)
```

Only the agent's open `ExecutionAttempt` represents execution. Admission
checks and captures the exact WorkItem generation without changing its state
or generation. Updating the WorkItem's scheduling state on settlement checks
that captured generation and advances it. If the owning turn clears a blocker
with `PickWorkItem`, the command may advance the source revision and cancel
waits, but it leaves the scheduling generation to settlement. The read model
derives `Executing` from the open attempt and WorkItem attribution or focus.
Terminal transition resolves owned waits and continuation obligations and
removes scheduler eligibility. Focus may be cleared or restored in the same
transaction, but it does not grant eligibility.

`NeedsRepair` has been retired. A pre-IO admission conflict settles the
still-owned WorkItem lane back to `Runnable(g + 1, recovery_ref)` for bounded
reentry; exhausting the reentry budget, or a true invariant violation
(ancestry cycle, missing owner, provenance mismatch), settles directly to
`Paused(g + 1, reason)` for explicit blocker clearance. Timer ticks, focus
changes, and blocker clearing cannot reopen a `Paused` lane. A continuation
resume with multiple active waits resolves deterministically: the latest
admitted wait wins, superseded waits are cancelled with audit evidence, and
only undecidable evidence settles to `Paused`. Legacy rows stored as
`needs_repair` are re-evaluated once on load: rows whose fence reason no
longer holds return to `Runnable`, the rest load as `Paused` with the
recorded repair reason. Settled attempts and resolved exact waits remain
terminal; a separately trusted new root is not replay of that source. See
[Atomic Wake Writer Contract](atomic-wake-writer-contract.md#revision-rejection-and-historical-repair).

Provider lineage recovery is the only runtime-owned admission that may claim a
`Waiting` WorkItem without consuming the wait that made it waiting. The source
must carry runtime-owned `model_lineage_recovery` provenance plus a valid typed
provider recovery directive. The directive must reference a durable same-agent
source message, a matching provider-failure terminal Turn, and exactly one
terminal execution attempt; the new attempt records that identity in
`recovery_of_attempt_id`. Admission preserves the WorkItem source revision and
generation fences, records `RuntimeRecovery(recovery_id)` as the execution
source, and leaves the `WaitCondition` unresolved. Settlement projects the
WorkItem as `Waiting` when that wait remains Active or was Triggered while
recovery owned the lane, so the exact queued wake can consume it next. Provider
recovery does not admit `Paused` or `Terminal` WorkItems, or an agent that
already has an open attempt. It does not clear blockers or waits.

Task-result handling obligations do not weaken these admission gates. A valid
terminal result is retained for its immutable agent-lifecycle or WorkItem
owner even when no exact task wait exists or focus points elsewhere.
Continuation classification is a request, not a claim: an ineligible owner
leaves the settlement durably deferred with a bounded recovery entry point.
Only a matching wait is consumed, and queue reduction is not model delivery.
The settlement ledger, rather than a second execution or wake authority,
records pending, admitted, and settled handling responsibility. Recovery must
re-enter through canonical admission and preserve owner and generation fences.

### WaitCondition

The runtime wait record is the sole wait authority. Every `WaitFor` creates a
new globally unique `wait_id`; that identity is the wait incarnation token.
Rearming cancels the prior unresolved wait and creates a different `wait_id`.
WorkItem record revision, WorkItem execution generation, message sequence, and
task generation keep their own meanings and are never reused as wait identity.

The wait state machine is:

```text
Active
  -> Triggered(trigger_message_id)
  -> Resolved(consuming_attempt_id)

Active | Triggered
  -> Cancelled | Expired
```

Ingress performs `Active -> Triggered` and enqueues the exact trigger message
in one transaction. Admission performs `Triggered -> Resolved` while opening
the consuming attempt. One deferred-settlement exception exists: an exact
task result that meets an independent WorkItem blocker settles its wait with
the same `Triggered -> Resolved` transition without opening a consuming
attempt; the task-result settlement ledger then carries the owner-scoped
recovery wake after the blocker is explicitly cleared. Duplicate, cancelled,
expired, unknown, or legacy wait correlations are typed terminal no-ops. A
scheduler-specific wait mirror, generation, or dispatch reservation must not
participate in admission.

Each agent-lifecycle owner and each WorkItem owner has at most one unresolved
wait (`Active` or `Triggered`). This is enforced by database uniqueness, not
only by runtime scans.

### Candidate

`ActivationCandidate` is a pure, ephemeral value containing source identity,
generation, proposed binding, provenance, priority, and expected revisions.
It is neither persisted nor reserved. Unknown source/binding combinations
return `Unsupported` or `Quarantined`; they do not fall through to model
execution.

## Candidate And Outcome Matrix

| Source | Binding | Allowed result | Source transition |
| --- | --- | --- | --- |
| trusted operator input | interaction or exact WorkItem affinity | conversation or WorkItem outcome | exact claim to terminal |
| external contentful input | interaction or verified WorkItem binding | conversation or compatible WorkItem outcome | exact claim to terminal/quarantined |
| task result | exact live rejoin, unbound reduce-only, or stale | compatible outcome or `ReduceOnly` | consume exact result; stale does not reenter model |
| child result | exact caller continuation or unbound notification | caller outcome or `ReduceOnly` | consume exact result/continuation |
| triggered wait | exact wait owner | owner-compatible outcome | consume exact `wait_id` and trigger message |
| WorkItem continuation | exact runnable generation | WorkItem outcome | remains `Runnable` until settlement |
| targeted yield/continuation | exact continuation frame | target-compatible outcome | consume exact continuation |
| internal contentful follow-up | declared interaction or WorkItem binding | binding-compatible outcome | exact claim to terminal |
| provider lineage recovery | exact Runnable or Waiting WorkItem generation, runtime-owned typed recovery provenance | WorkItem outcome | preserve WorkItem state and existing wait during admission |
| startup recovery, repair, stale reduction | command-owned, no model binding | typed `CommandResult` | deterministic state repair |
| shutdown or closed host | none | reject or defer | no execution |

Task and child results require a live rejoin obligation in addition to a
matching WorkItem generation. Priority orders candidates only after trust,
owner, generation, host, and agent-control gates pass.

## Admission

`AdmitExecution(candidate, expected_facts)` performs one transaction:

1. validate host and agent-control admission fences;
2. verify there is no open attempt for the agent;
3. compare-and-swap the source authority:
   - claim an exact queue entry;
   - verify and capture the exact WorkItem generation;
   - consume an exact triggered wait;
   - bind an exact live task/child rejoin or continuation;
4. create the open attempt with provenance and admitted fences;
5. bind source, WorkItem, wait, task, Run, and audit references;
6. commit before provider execution begins.

There is no separate authority issuance, slot claim, dispatch reservation, or
WorkDemand reservation.

An exact current wait continuation and ordinary WorkItem runnability are
different admission sources. A matching effective wait may admit its bounded
continuation while a business blocker remains; the blocker is not an agent
pause or a revocation. The current canonical execution wait identity, open
owner, agent-control posture, and source/consumption fences remain mandatory.
Do not downgrade an exact task-wait continuation solely because of an unrelated
blocker, and do not grant this authority to unwaited or stale task results.
Admission and settlement preserve independent business blockers and do not
authorize unrelated autonomous WorkItem execution.

When no new wait is registered and a business blocker requires suspension,
terminal settlement applies a paused WorkItem transition. Recovery of an interrupted exact
task-result claim restores `Waiting` on its resolved wait, preserving bounded
reentry without exposing a general `Runnable` state. Both advanced and
unadvanced revision recovery keep the attempt/rejoin/provenance and wait fences;
they do not require business blocker clearance.

Trusted operator interjection attaches durable input evidence to an existing
attempt at an allowed boundary. It does not create a second open attempt.

## Settlement

`SettleExecution` records one model `TurnOutcome`, independent of whether the
attempt carries WorkItem or interaction attribution. Command results remain
separate.

```text
TurnOutcome = Completed | Wait(wait) | Failed(policy) | Interrupted(reason)
```

An optional WorkItem transition is separately fenced and committed: runnable,
waiting, paused, or terminal. Historical Conversation and WorkItem outcomes
decode to the same model, retaining any pause, yield, completion, or recovery
facts needed to reproduce the WorkItem transition.

A text-only settlement on a runnable WorkItem continuation advances its
generation exactly once and leaves it runnable. A text-only event Turn does
not mutate a waiting or paused focus. `CompleteWorkItem` and `WaitFor` retain
their existing target and wait fences on either kind of model Turn.

One transaction:

1. compare-and-swap the open attempt;
2. validate the outcome and any WorkItem transition against their durable
   agent, source, revision, and wait fences;
3. terminalize the source queue claim;
4. update WorkItem execution state;
5. consume, resolve, create, or transfer waits and record consumption of task
   results delivered to this Turn;
6. perform continuation or yield handoff;
7. bind Run and Turn terminal facts;
8. write immutable outcome and audit evidence;
9. write completion/final-delivery outbox records;
10. close the attempt and commit.

Terminal tools such as `WaitFor`, execution-bound `CompleteWorkItem`,
execution-bound `PickWorkItem`, and explicit pause/fail/yield lower directly
to settlement. `CompleteWorkItem` targeting another owned, non-in-flight
WorkItem is detached terminalization: it updates that target through the same
completion planner without settling the unrelated current execution.
The provider/tool loop may prepare a terminal intent, but it must not publish a
successful terminal tool result until the transaction containing the source
queue terminal state, Turn terminal record, attempt outcome, owner state, and
wait/continuation mutations commits. A terminal tool returns success only
after that commit and then ends the provider/tool loop.

`CompleteWorkItem` may first return a non-terminal `Deferred` receipt when a
tool-only call must acquire its operator-facing report. This is not completion
success and does not mutate the WorkItem lifecycle. The canonical tool evidence
transition is `Deferred -> Success` inside `CompletionCommit`, or
`Deferred -> Interrupted` inside any competing terminal Turn transaction.
`Deferred` must never survive a terminal Turn.

For execution-bound `CompleteWorkItem`, this transaction is the
`CompletionCommit`. It also
binds the result brief, completes the legacy WorkItem, records the successful
tool execution, cancels child waits, resumes or cancels the matching
continuation frame, and applies the parent canonical transition through the
same WorkItem outcome planner used by ordinary settlement. The committed
terminal receipt is the only authority for success. A standalone Turn writer
must reject a prepared completion, and replay of the same command must not
duplicate Turn, queue, audit, brief, tool, or index-outbox facts.

When the agent execution lane is idle, detached completion atomically binds the
result brief, completes the target WorkItem, updates its canonical execution
record, cancels target-owned waits, and applies any safe continuation return.
An open attempt anywhere on the agent blocks detached and control completion,
even when the target is not the attempt's owner. The conflict must not partially
terminalize the target or end the current Turn.

`WaitFor(task_result)` reads the task and rejoin authority inside the same
transaction:

- if the task is non-terminal, create a new Active wait and settle to Waiting;
- if the task is terminal with an unconsumed result obligation, do not create a
  sleeping Active wait; settle to Continue/Runnable and atomically retain a
  Triggered wait correlated to the exact result message, queued idempotently;
- if the terminal result obligation was already consumed, return a typed
  stale/already-consumed result without sleeping;
- if the task is unknown or belongs to another owner, reject validation without
  mutating wait or execution state.

Task-result-before-wait is therefore a normal transition, not recovery.
Preparation of this fast path is read-only, just like ordinary wait preparation:
the triggered wait, exact result admission, terminal tool evidence, Turn/queue
settlement, and optional final brief commit together. If task authority changes
between preparation and commit, bounded OCC retry rebuilds the wait transition
from the current task while retaining the wait identity and final report.
Agent-state settlement applies only the wait's changes to the current baseline,
preserving concurrent queue admission. Explicit `silent`
delivery never promotes same-round or earlier progress text to a result brief.
Prepared waits, like prepared completions, bypass generic post-message bookkeeping
before the queue transaction. WorkItem reference refreshes, agent-state projections,
and continuation writes must not invalidate the prepared settlement's baseline or
publish terminal effects outside that transaction.

A WorkItem-bound provider turn that ends without a WorkItem outcome closes the
attempt as `ProtocolViolation` and normally returns the WorkItem to
`Runnable(g + 1, recovery_ref)`. Repeated violations without new durable
progress move that WorkItem to `Paused` with an explicit reason; they do not reserve the
agent lane.

## Interruption And Restart

Recovery is message/WorkItem-level model reentry, not provider or tool-call
continuation.

At startup, an open attempt without live host execution is recovered in one
transaction:

1. mark the old attempt `Interrupted`;
2. release its source claim or execution reservation;
3. create a new recovery eligibility epoch;
4. preserve prior transcript, tool, task, brief, WorkItem, and workspace
   evidence for the next model turn.

The scheduler does not infer whether an unrecorded external side effect
occurred. The recovery agent inspects current durable and external state,
decides whether work already happened, and verifies, continues, or repeats as
appropriate. The runtime never automatically replays an old tool-call
identity.

Source recovery is fixed by source kind:

| Interrupted source | Recovery transition |
| --- | --- |
| queued message | `Dequeued -> Interrupted`, same message remains claimable |
| autonomous WorkItem | `Runnable(g) -> Runnable(g + 1, recovery_ref)` |
| wait resume | `Waiting(g, wait_id) -> Waiting(g + 1, wait_id)`; preserve the exact wait from the attempt's triggered-wait source even if admission resolved it |
| task/child result | release rejoin claim; preserve exact live result identity |
| attached interjection | keep durable input evidence in recovery context |

A committed terminal outcome is never reentered into the model. Missing or
corrupt non-authoritative evidence may be diagnosed or rebuilt without
changing eligibility.

An external WaitFor trigger consumes its wait, not the WorkItem. A terminal
`runtime_error` on the exact activation settles as Aborted, not a replay
anchor. Exclusive startup can retire a legacy dangling Waiting edge only
after joining the current incarnation, exact source and Turn, queue, outcome,
and unchanged owner generation in the write transaction. The original
failure and Resolved wait remain history. No generic readiness or Pick rule
can authorize that repair. An interrupted, non-final external wake instead
retains its immutable input and original replay lineage.

An otherwise runnable owner with no successor/input gets one runtime-owned
progress-check wake keyed by the failed activation. The wake grants no new
authority, cannot repeat external effects by itself, and is not another
wait trigger. Independent blockers and cancellation remain authoritative.

The daemon startup transaction enumerates open protocol attempts directly;
turns and queue claims are not proxies for lane ownership. It uses the existing
interruption/rejoin commands and persists their outcomes, command receipts,
matching WorkItem recovery generation, source-claim disposition, interrupted
turns, and audit evidence together. Recovery fails closed on an invalid
partition and rolls back the entire transaction. Repeating startup recovery
does not add outcomes, receipts, or recovery generations.

Retained claims are classified before closing their attempts. Exact retained
task results use the source-specific recovery command, including the task owner,
resolved wait, admitted rejoin identity, source revision, and bounded-replay
checks; missing, cancelled, or ambiguous authority does not permit replay.
Ordinary replayable input becomes `Interrupted` under its existing source
policy, rather than remaining `Dequeued` for bootstrap to mistake for a
terminal-attempt claim. This does not authorize generic replay of interrupted
or settled attempts. A consumed result with no retained claim is never
reconstructed merely because its task is terminal.

The startup host also discovers owners whose execution was recovered, even
without queue, task, or timer wake candidates. Their matching Runnable
WorkItems can continue through new admissions; lifecycle-only owners can
accept later operator input. This discovery does not start stopped agents or
revive deleting/deleted identities. The sweep runs only before live executions
are admitted, never as an online repair on admission failure.

Queue candidate discovery includes `Queued` as well as `Dequeued` and
`Interrupted`: a committed admission can outlive the process before its first
claim or any execution, task, timer, or wait exists. Distinct active owners use
the same startup activation and bootstrap path; discovery is not authority to
clear a WorkItem blocker, bypass Stop, or replay a consumed source. Repeating
startup must not redispatch already processed input.

## Atomic Handoffs

Each of the following is one business transition, not a command sequence:

- lifecycle wait to WorkItem wait;
- task terminal result to exact WorkItem rejoin;
- child WorkItem completion to caller continuation;
- targeted yield from source WorkItem to target WorkItem;
- operator input attachment to a running attempt;
- orphan queue claim to restart recovery.
- provider-failure predecessor to fallback admitted-result snapshot.

Each transition validates the source identity and generation, updates the
target lifecycle, closes or records attempt outcome when applicable, and
writes audit evidence in the same transaction.

## Conflict Containment

| Conflict | Runtime result |
| --- | --- |
| duplicate command, same payload | return the stored result |
| same identity, different payload | typed payload conflict; preserve first result |
| stale generation or trigger | no-op/stale evidence; do not mutate current state |
| temporarily inadmissible candidate | keep source eligible and try bounded alternatives |
| terminal or paused target | quarantine that candidate; continue unrelated work |
| owner or binding conflict | isolate the source/WorkItem; keep operator and unrelated work available |
| repeated protocol violation | move the affected WorkItem to `Paused` with a recorded reason |
| corrupt primary partition | stop that partition; keep other agents and read APIs available |

A normal typed conflict must not cause an unbounded queue-head retry, agent
restart loop, or lane reservation leak.

A final provider dispatch guard refusal is a local execution conflict, not a
remote-provider failure. An aborted turn with typed local-dispatch evidence
settles its still-owned WorkItem lane back to `Runnable(g + 1, recovery_ref)`
for bounded reentry, escalating to `Paused` when the reentry budget is
exhausted or the refusal proves an invariant violation; lifecycle/conversation
attempts pause. A proven availability refusal instead persists queue parking
at the original provider deadline and interrupts the same source for canonical
replay, preserving its recovery root and budget. Other refusals must not take
the generic interruption-to-runnable path, enqueue model fallback, or fulfill
an unresolved task-result obligation. Repair stops atomically pause the selected
unfulfilled result ledger, rather than invalidating it through an aborted source.
Canonical settlement compares the same
attempt and generation, so an obsolete refusal cannot mutate a replacement.

Every FIFO queue head has one explicit disposition:

- `consume` when admission succeeds;
- `drop` when current durable facts prove the input stale or inadmissible;
- `bounded-defer` when authority may still converge;
- `quarantine` when the durable no-progress budget is exhausted.

Retained authority input, unresolved hard blockers, ambiguous waits, claim
contention, and exhausted claim replanning all consume the same durable
queue-head budget. The budget survives process restart. Its terminal
transition atomically marks the queue entry `Quarantined`, updates the pending
projection, and records diagnostic audit evidence, allowing the next queued
input to advance.

The run loop may terminalize a bounded number of provably stale or reduce-only
queue heads in one poll and continue to the next candidate. Wake-only timer,
callback, system, or legacy wait-trigger envelopes with no exact current
`wait_id` are dropped. Trusted operator input remains trusted operator input
even when historical wait correlation is absent or stale. Contentful external
input keeps its original ingress trust but loses stale correlation; a
wait-trigger-only envelope is dropped as a whole.

A WorkItem-bound internal follow-up is eligible only while its exact WorkItem
owner is runnable. If the WorkItem becomes waiting, paused, completing, or
otherwise non-runnable before admission, the queued follow-up is stale and is
terminally dropped with audit evidence. New operator input may independently
resume a `needs_input` WorkItem, but it does not revive or replay an older
follow-up. A WorkItem snapshot conflict at atomic queue claim discards the
entire prepared claim and rebuilds the candidate from current durable facts;
the runtime never retries the old execution plan against a refreshed partial
baseline.

A verified agent reply with a pending TaskResult and accepted queued delivery
can wait in place while its open WorkItem is temporarily waiting. A poll skips
the reply so later eligible work can run. An agent with only these replies can
sleep after revalidating the observed publication and queue. A scheduler
notification or restart re-evaluates the original reply against current
admission facts.

## Persistence And Compatibility

`WorkItemRecord.blocked_by` is an editable description, not an execution
transition. Updating it does not pause, resume, or schedule a recheck.
Explicit pauses remain protocol state. `WaitFor` keeps the wait reason and
optional fallback on the wait condition without mirroring into WorkItem
fields. Historical blocker and recheck fields remain readable; legacy
`work_item_recheck` ticks do not activate an execution.

The runtime database remains the transactional store. The target normalized
facts are:

- WorkItem execution state;
- runtime wait conditions and exact trigger relationships;
- queue claims and terminal status;
- tasks and rejoin obligations;
- execution attempts and immutable outcomes;
- continuation handoffs;
- command results, audit, and delivery outbox.

Historical activation authorities, slots, dispatch rows, scheduler WorkDemand,
scheduler wait mirrors, missing-settlement rows, and rollout metadata are
compatibility data or rebuildable evidence. The canonical reader and writer do
not consult or maintain them for admission or settlement.

The process always runs the canonical scheduler. There is no runtime selector
or scenario, agent, conflict, or claim-time fallback between engines.

The canonical cutover does not semantically migrate historical unresolved
waits. A protocol-version migration cancels every pre-cutover unresolved wait
with reason `protocol_cutover`. It clears a WorkItem blocker only when the
blocker is still provably owned by that exact `WaitFor`; otherwise it preserves
the newer blocker rather than guessing. Legacy wake envelopes are subsequently
dropped by normal stale-source reduction. Task results are judged only by the
task/rejoin ledger, never by a legacy wait generation. The same migration may
normalize historical terminal execution payloads to the current structural
shape, but only from identity already present on the attempt itself; this does
not revive, rebind, or trigger any historical wait.

## Migration

1. characterize current behavior and production incident traces; publish this
   authority matrix and state algebra;
2. build exact wait identity/state and terminal business commands on isolated
   fixtures and copied databases without changing the production canonical
   reader;
3. complete candidate, admission, settlement, interruption, handoff, and
   persistence-equivalence coverage;
4. switch canonical admission, settlement, restart, and recovery together in
   one cutover; do not operate two production authorities in shadow;
5. retain old control tables only as read-only diagnostic evidence for one
   observation period, then remove compatibility readers and writes, split
   global invariants into aggregate and transaction-boundary invariants, and
   remove dead schema;
6. run required scheduler CI, crash/restart, soak, incident replay, upgrade,
   repair, and rollback drills;
7. publish a canonical-default compatibility release retaining the
   process-global legacy selector (**complete**);
8. remove legacy after one explicit observation period and operator approval
   (**complete**).

## Required Verification

- pure transition sequence and property tests;
- SQLite rollback and reload equivalence;
- crash points at claim, admission, provider start, tool evidence, terminal
  transition, delivery, and commit;
- recovery of open attempts without automatic tool replay;
- candidate/binding/outcome/source-transition matrix;
- duplicate and out-of-order generation matrix;
- duplicate, stale, and out-of-order exact wait trigger matrix;
- task terminal before, during, and after `WaitFor(task_result)`;
- WorkItem metadata revision changes that do not change execution generation;
- bounded stale queue-head reduction followed by operator input;
- stale task result with no live rejoin obligation;
- wait and final-delivery consistency;
- host shutdown/admission linearization;
- queue-head conflict containment and restart-loop prevention;
- multi-agent SQLite busy and SIGKILL soak;
- deterministic replay of known scheduler incidents;
- compatibility database upgrade, diagnosis, repair, and rollback.

Acceptance requires both safety and simplification: one open attempt per
agent, one WorkItem generation per admission, one unresolved wait per owner,
atomic terminal delivery, no persisted candidate or terminal intent, and no
slot/dispatch/WorkDemand/missing-settlement authority in the canonical reader.

## Non-goals

- multi-lane model execution;
- general resource scheduling or cross-agent assignment;
- semantic-model authority over admission;
- replacement of the provider turn loop;
- removal of append-only audit;
- making plan, todo, prose, or focus grant execution;
- reintroduction of legacy or an engine selector after the completed cutover.
