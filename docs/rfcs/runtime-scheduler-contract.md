---
title: RFC: Runtime Scheduler Contract
date: 2026-05-08
status: draft
handle: rfc-runtime-scheduler-contract
---

# RFC: Runtime Scheduler Contract

## Summary

Holon's scheduler should become an explicit runtime contract instead of an
emergent behavior spread across queue handling, task reducers, work-item
reactivation, waiting intents, turn execution, and context compaction.

The direction is:

- scheduler decisions are derived from typed runtime facts;
- `AgentState.status` is a projection, not an authority by itself;
- task, work-item, waiting, wake, and compaction transitions have explicit
  boundaries;
- every scheduler-sensitive transition is testable through pure reducers and
  replayable ledger fixtures.

This RFC does not propose a large rewrite as the first step. It defines the
contract Holon should converge toward and the tests that should guard the
existing implementation while it is refactored.

Local pinned-context over-budget failure uses the existing canonical
`WorkItemOutcome::Failed` / paused readiness boundary, not a new retry timer or
provider incident. The typed failure is committed with queue/turn settlement.
Only a changed source revision or configured context budget may automatically
reconsider that pause, with a typed canonical readiness recheck and independent
wait/blocker checks. See the
[context budget stop contract](./context-candidate-budget-planner.md#8-over-budget-failure).

## Target Admission Protocol

[Agent Activation, Settlement, and Dispatch](./agent-activation-settlement-and-dispatch.md)
defines the target admission and terminal-transition protocol for this broader
scheduler contract.

In that target:

- `AgentActivation` replaces Message or synthetic `SystemTick` as the unit of
  granted model execution;
- `ActivationSettlement` is the required terminal transition;
- WorkItem demand and agent lane intake use independent generations and
  revisions;
- wait resume claims an exact wait generation; and
- closure, `AgentStatus`, readiness, and display posture remain projections.

The Message/Turn/`SystemTick` descriptions below remain migration and current
implementation context until the activation protocol becomes authoritative.

The current migration path now constructs a unified
`canonical_activation_plan` for WorkItem autonomous continuation, exact task
rejoin, exact wait resume, and explicitly bound operator input. The canonical
authority/admission commands and the legacy queue claim enter one transaction.
Operator interjection instead attaches typed input to the existing running
activation in the same transaction as the legacy `Interjected` state,
transcript, and audit evidence. Queue, Turn, and `AgentState` records remain
compatibility bindings while scenario rollout policy is handled separately.

The rollout policy for this protocol is now defined by
[Scheduler Cutover Simplification](./scheduler-cutover-simplification.md).
Runtime shadow comparison, manifest/preflight gates, and per-scenario authority
are being retired. Canonical remains the default and long-term engine; any
legacy selector is a temporary process-wide compatibility mechanism.

## Problem

Holon is headless, event-driven, and long-lived. Scheduler bugs therefore have
a disproportionate impact on user experience:

- the agent may appear stuck while useful work is available;
- the agent may keep re-entering itself with duplicate work-queue ticks;
- completed tasks may continue to block progress;
- work items may drift after compaction;
- restarts may replay work in surprising ways;
- the TUI and API may disagree about what the agent is waiting on.

Recent task-completion fixes exposed the underlying design issue: scheduling
state is currently written from several places. Queue dequeue, message
processing, task transitions, command-task runners, work-item tools, system
ticks, control actions, and shutdown paths can all mutate pieces of the same
runtime posture.

That makes local fixes possible, but it makes global correctness hard to
reason about.

## Goals

- define one scheduler vocabulary for runtime inputs, decisions, and
  projections;
- make wake/sleep/wait/task/work-item behavior explainable from runtime facts;
- make scheduler behavior reproducible from append-only ledgers;
- prevent terminal tasks, completed work items, stale waits, or repeated ticks
  from corrupting the active runtime posture;
- keep context compaction from becoming an implicit scheduler mechanism;
- preserve existing public behavior while giving future refactors a clear
  target.

## Non-goals

- do not replace the provider turn loop in this RFC;
- do not redefine the WorkItem schema beyond scheduler-relevant boundaries;
- do not make the model the authority for closure or completion;
- do not introduce a UI-first plan mode;
- do not require remote provider compaction to become part of Holon's local
  scheduler state;
- do not remove append-only runtime ledgers.

## Terms

### Message

A queued ingress unit. Messages include operator prompts, task results, timer
ticks, system ticks, callback events, channel events, and internal follow-ups.

Messages are inputs to scheduling. They are not themselves proof that a model
turn should run.

### Turn

One conversational execution pass with a provider. A turn may contain multiple
provider/tool rounds.

Turns own:

- provider request construction;
- assistant round recording;
- tool execution inside the turn;
- turn-local compaction and checkpoints;
- a terminal record.

Turns do not own:

- high-level work identity;
- background task truth;
- long-lived wait truth.

### Task

A concrete operational execution unit such as a command task or supervised
child-agent task.

Tasks own:

- operational lifecycle;
- output retrieval;
- terminal result delivery;
- cancellation and restart recovery.

Tasks do not own high-level objective state.

### WorkItem

The goal-oriented unit of ongoing work.

Work items own:

- objective;
- durable plan;
- todo list;
- work-level blocker;
- completion summary.

Work items are scheduler inputs, but they should not be hidden scheduler state.

### Waiting Intent

A durable future-condition record, usually anchored to a work item.

Waiting intents explain why progress depends on a timer, callback, external
change, or operator input.

### Wake Hint

A liveness signal that tells the runtime to reconsider scheduling. A wake hint
does not automatically become rich model-reentry content.

### Closure

The derived outcome of current runtime facts:

- completed;
- continuable;
- failed;
- waiting.

Closure is evidence-driven and remains separate from runtime posture.

### Runtime Posture

The runtime's execution stance:

- booting;
- awake idle;
- awake running;
- awaiting task;
- asleep;
- paused;
- stopped.

Posture is a projection of scheduler facts plus control state.

## Scheduler Inputs

The scheduler should consume typed inputs. Current code may still receive these
inputs through existing modules, but scheduler-sensitive mutations should be
mapped into this vocabulary.

### Message Inputs

- `MessageQueued`
- `MessageDequeued`
- `MessageProcessed`
- `MessageAborted`
- `MessageDropped`

Required fields:

- `message_id`
- `message_kind`
- `priority`
- `origin`
- `trust`
- `work_item_id`
- `task_id`
- `correlation_id`
- `causation_id`

### Turn Inputs

- `TurnStarted`
- `ProviderRoundCompleted`
- `AssistantRoundRecorded`
- `ToolRoundCompleted`
- `TurnTerminal`
- `TurnAborted`
- `TurnBaselineOverBudget`

Required fields:

- `turn_index`
- `run_id`
- `message_id`
- `terminal_kind`
- `last_assistant_message`
- `checkpoint`
- token and timing diagnostics when available

### Task Inputs

- `TaskCreated`
- `TaskRunning`
- `TaskCancelling`
- `TaskCompleted`
- `TaskFailed`
- `TaskCancelled`
- `TaskInterrupted`
- `TaskResultQueued`
- `TaskResultDelivered`

Required fields:

- `task_id`
- `task_kind`
- `task_status`
- `wait_policy`
- `work_item_id` when known
- `recovery`
- `summary`
- terminal detail when available

### WorkItem Inputs

- `WorkItemCreated`
- `WorkItemPicked`
- `WorkItemUpdated`
- `WorkItemBlocked`
- `WorkItemUnblocked`
- `WorkItemCompleted`
- `WorkItemDelegated`
- `WorkItemDelegationCompleted`

Required fields:

- `work_item_id`
- `state`
- `readiness`
- `objective`
- `plan_status`
- `blocked_by`
- generation or updated-at marker

### Waiting Inputs

- `WaitingIntentCreated`
- `WaitingIntentTriggered`
- `WaitingIntentCancelled`
- `TimerCreated`
- `TimerFired`
- `TimerCompleted`
- `WakeHintSubmitted`
- `WakeHintCoalesced`
- `WakeHintIgnored`

Required fields:

- `waiting_intent_id`
- `scope`
- `work_item_id`
- `source`
- `resource`
- `delivery_mode`
- `trigger_count`

### Control Inputs

- `StartRequested`
- `StopRequested`
- `ShutdownRequested`
- `RuntimeRestarted`

Control inputs are authoritative for whether the agent is runnable. The
lifecycle vocabulary is defined by
[Agent Lifecycle Control Posture](./agent-lifecycle-control-posture.md). They
should not erase task, work-item, or waiting facts.

## Scheduler State

The scheduler state should be a derived projection over durable facts, not a
second independent source of truth.

Recommended shape:

```rust
struct SchedulerState {
    control_posture: ControlPosture,
    queue: QueueProjection,
    active_run: Option<RunProjection>,
    active_tasks: Vec<TaskProjection>,
    active_work_item: Option<WorkItemProjection>,
    queued_work_items: Vec<WorkItemProjection>,
    waiting_intents: Vec<WaitingIntentProjection>,
    timers: Vec<TimerProjection>,
    pending_wake_hint: Option<WakeHintProjection>,
    last_turn_terminal: Option<TurnTerminalProjection>,
    runtime_error: Option<RuntimeErrorProjection>,
}
```

The important point is not this exact struct. The important point is that the
scheduler decision can be derived from one explicit projection.

### Live-run authority and stale projection recovery

`AgentState.status` and `AgentState.current_run_id` are durable scheduler
projections. They do not, by themselves, prove that the current runtime still
owns a live provider/tool execution.

Within one runtime process, a run still owns execution when the projected run
id has a matching `CurrentRunAbortHandle`. Cancellation requests termination
but does not prove that execution has exited, so a cancelled matching handle
remains authoritative cancellation evidence until the owning execution clears
it. The runtime must reconcile a projection that claims a running turn but
lacks that ownership evidence at wake-hint submission, pending-system-tick
evaluation, and run-loop polling:

- `Stopped` remains authoritative and is never repaired into a runnable state;
- only a missing handle permits deterministic recovery to `AwakeIdle` with
  `current_run_id` cleared;
- a non-empty mismatched handle is an invariant violation and fails closed;
- recovery preserves queued messages, pending wake hints, waits, work items,
  and tasks, then re-evaluates the original scheduling signal in the same
  runtime call;
- the projection repair and its audit evidence commit atomically.

This recovery is ownership-based, not time-based. A wall-clock stale-run
timeout could terminate a legitimate long provider request or tool wait and is
therefore not part of the scheduler contract.

## Scheduler Decisions

The scheduler should produce one explicit decision at each boundary:

- `StartModelTurn`
- `ReduceMessageOnly`
- `EmitSystemTick`
- `WaitForExternalChange`
- `WaitForTimer`
- `WaitForOperator`
- `Sleep`
- `StayIdle`
- `Stop`
- `Noop`

Decisions should include evidence:

- which facts caused the decision;
- which message or work item is involved;
- whether the decision is model-reentry;
- whether it is a liveness-only decision;
- whether any input was ignored as mismatched.

## Decision Priority

Scheduler decisions should use a fixed priority order.

1. `stopped` or shutdown means `Stop`.
2. queued operator interjection input may be inserted into a running turn.
3. a queued model-reentry message may start a turn when no turn is running.
4. terminal task result may resume the model-reentry wait it satisfies.
5. active waiting intents mean `WaitForExternalChange`.
6. active timers mean `WaitForTimer`.
7. pending wake hint means `EmitSystemTick(wake_hint)`.
8. current runnable work item means `EmitSystemTick(continue_active)` unless an
   idempotency key has already been emitted for the same generation.
9. queued runnable work item means `EmitSystemTick(queued_available)` unless an
    idempotency key has already been emitted for the same generation.
10. no runnable work and no pending inputs means `Sleep` or `StayIdle`,
    depending on host mode.

Before step 3, after turn and required wait/Brief settlement, the runtime
also checks a due structured `inbox_wake`, including on recovery. Only that
runtime-owned batch may enter the tail of `Next` with ordinary inputs queued.
It cannot bypass a pause, waiting-reply filtering, `Interject` or existing
`Next` inputs. At idle Inbox precedes, but does not replace, an ordinary
`pending_wake_hint`. Message metadata grants no scheduling exception.

With continuous dispatch, successful refresh and no higher-priority
competition, a due Inbox batch waits for at most one `Normal` dispatch.
A refresh succeeds only if the batch version still matches at commit.
If `through` advances during the read, the scheduler discards the stale
result without advancing `after` and may dispatch `Normal` that round.
Successive Inbox dispatches must allow at least one continuously runnable
`Normal` to run between them; no empty slot is required otherwise. Verify
the dispatch order against the emitted batch, not the submission disposition.

Active task records remain part of the scheduler projection for diagnostics and
task-result reduction, but active task presence alone is not a waiting fact and
must not block work-queue self-reactivate ticks.

## Model Visibility

Not every scheduler input should run a provider turn.

Model-visible inputs:

- operator prompt;
- contentful external event;
- timer tick with contentful resume text;
- runtime-owned internal follow-up intended for the model;
- terminal task result.

Liveness-only inputs:

- wake hint without contentful body;
- non-terminal task status;
- duplicate work-queue tick;
- control-plane state updates;
- task result that does not satisfy the current wait and does not require model
  re-entry.

The continuation-trigger contract remains the source for the waiting matrix.
This RFC adds the scheduler-level requirement that mismatched triggers must be
recorded and must not silently satisfy an unrelated wait.

## Task Contract

Task transitions must be monotonic:

```text
queued -> running -> cancelling -> terminal
queued -> terminal
running -> terminal
```

Terminal statuses are:

- completed;
- failed;
- cancelled;
- interrupted.

Invariants:

- terminal tasks must not remain in the active task set;
- terminal task records outrank stale non-terminal task messages;
- task result delivery must not reopen a terminal task;
- a non-terminal task status is not model-reentry by itself;
- active task truth is derived from latest task records, not from stale active
  id lists alone;
- task completion should be persisted before the corresponding model-reentry
  task result is queued.

The Task rules in `holon-domain` evaluate status progression, rejoin generation,
and exact result wait evidence from supplied records. The runtime reads the
authoritative records and commits task status, result admission, and wait
changes through its existing transaction.

Recommended implementation boundary:

- all task lifecycle writes should go through one `TaskTransition` reducer;
- command tasks, child-agent tasks, and worktree child tasks should not each
  hand-roll `append_task + active_task_ids + status` updates.

## WorkItem Contract

The WorkItem projection in `holon-domain` derives readiness, candidate class,
and queue order from a WorkItem, its active WaitConditions and Trigger
deliveries, and the current and yielded facts supplied by the caller. The
runtime owns those snapshots, resource admission for materialized queue
views, and all scheduling transitions and effects.

WorkItem scheduling should use readiness:

- completed work is not runnable;
- blocked work is not runnable;
- `needs_input` is waiting for operator input;
- open, unblocked work is runnable.

Invariants:

- completed work items cannot become current;
- queued work items must not replace current work implicitly;
- a work-queue `queued_available` tick must not mutate current work;
- completing a work item clears it from current focus and clears `blocked_by`;
- completing a work item does not revoke agent-scoped external triggers;
- work-item completion is an explicit agent assertion and should not be blocked
  by generic task wait policy; durable WorkItem waiting state lives in
  `blocked_by`, `plan_status`, and todo state until the agent updates or
  completes the work item.

`current_work_item_id` and `current_turn_work_item_id` should remain distinct:

- current work item is the durable active focus;
- current turn binding is a scoped association for one real model turn.

Turn-end work-item commits should only run for a real turn boundary. Reducing a
non-model-reentry message should not accidentally rewrite a work item's blocker
state.

## Message Processing Failures

The processing error records the intended queue disposition, not a commit
receipt. The queue transition and its settlement audit establish the actual
status and reason. If evidence or terminal persistence fails, reconcile the
durable claim, turn, queue and receipts on restart; neither a log nor the
storage error's `retryable` flag proves consumption or authorizes replay.

- Ordinary operator and agent inputs default to `Aborted` unless an existing
  specialized disposition applies. Use the retained message ID to check the
  source, original receipt, tool executions and external effects. Do not resend
  on missing evidence.
- A matching active task-result claim establishes identity, not permission
  to replay a failed turn. An ordinary BUSY still defaults to `Aborted`.
  When startup closes that failed source, `InterruptedReplaySourceFinal`
  closes the obligation without asserting `ModelDelivered`.
- Stale-claim bootstrap repair and recovery of independently pending results
  remain separate protocols. The latter requires an eligible owner, generation,
  source and wait binding where applicable, an unconsumed result and remaining
  budget. Queueing a `task_result_recovery` wake does not charge it; admission
  charges once per new recovery root. `Interrupted` alone grants no permission.
- A returned tool with unresolved result persistence stays on its dedicated
  reconciliation path. Check its execution ID and external effects; never run
  the tool again to repair the record.

## Work Queue Tick Contract

Work queue ticks are runtime-generated messages used to make runnable work
model-reentry.

They must be idempotent.

Recommended idempotency keys:

```text
work_queue:continue_active:<work_item_id>:<work_item_generation>
work_queue:queued_available:<work_item_id>:<work_item_generation>
wake_hint:<waiting_intent_id_or_source>:<trigger_generation>
```

Queued notifications also need a no-progress guard because execution generations
advance even when the WorkItem itself does not change. A WorkItem revision and
the latest external input or terminal task result define a retry episode; task
start/status messages, provider rounds, tool activity, and scheduler generation
changes do not reset it. Retries back off for one, five, then thirty minutes
(capped at thirty minutes), and the idle loop wakes at the next retry deadline.
Queued items in backoff or stalled episodes are excluded before candidate
selection so they cannot block later runnable work. After five no-progress
attempts, the scheduler records an Info-visible stalled event and waits for a new
external signal or WorkItem revision before reactivating the item. Explicit
WaitFor state continues to take precedence over queued notifications.

Attempt detection scans the most recent 512 messages. This is a bounded
approximation: at high message volume, older ticks can age out of the window.

The current heuristic of scanning recent messages, briefs, tool executions, and
events remains useful for other scheduler paths; it must not treat arbitrary tool
activity as WorkItem progress. The scheduler contract should continue moving
toward explicit idempotency keys.

Invariants:

- a work-queue tick is emitted only when the runtime is idle enough to process
  it;
- a model-reentry continuation suppresses immediate duplicate
  `continue_active`;
- a wake hint has priority over work-queue ticks when both are pending;
- duplicate suppression records evidence, not just silence.

## Waiting Contract

Waiting belongs to the waiting plane.

Invariants:

- `awaiting_operator_input` is satisfied by operator input;
- `awaiting_task_result` is satisfied by a terminal task result;
- `awaiting_timer` is satisfied by a timer fire;
- `awaiting_external_change` is satisfied by a contentful external event or a
  wake hint tied to an active waiting condition;
- mismatched triggers are liveness-only unless explicitly allowed to override;
- switching the active work item preserves agent-scoped external triggers;
- agent-scoped waits are cancelled only by explicit revoke or rotation.

## Queue And Restart Contract

Queued messages are durable scheduler inputs.

Restart behavior should be explicit:

- `Queued` messages replay;
- `Dequeued` messages may replay at the message level when the previous run did
  not reach a terminal boundary;
- `Processed`, `Aborted`, `Dropped`, and `Interjected` messages do not
  replay as normal queued messages.

Holon should not replay prior tool calls as a recovery mechanism. Tool calls
are model-driven. After a restart, the runtime may replay the dequeued message
so the model can inspect current state and decide what to do next, but the
runtime must not automatically execute tool calls that were recorded before the
restart.

The scheduler contract is therefore:

- replay is message-level, not tool-call-level;
- prior assistant rounds, tool executions, task records, work items, and briefs
  should be visible enough for the next model turn to recover;
- duplicate prevention means the runtime does not re-execute an already
  recorded tool call id by itself;
- if a side effect happened but no durable tool record exists, the scheduler
  cannot reliably infer it and should not pretend otherwise.

This keeps side-effect recovery model-guided through observable evidence rather
than scheduler-owned semantic replay.

## Context And Compaction Contract

Compaction must not become an implicit scheduler authority.

### Cross-Turn Context Compaction

Cross-turn compaction keeps prompt history bounded across messages.

It may update:

- compacted message count;
- working-memory compression epoch;
- context summary when working memory is not active.

It must not decide:

- whether a task is active;
- whether a work item is complete;
- whether the runtime should wake.

### Turn-Local Compaction

Turn-local compaction keeps one provider/tool turn within the prompt budget.

It may create:

- deterministic round recaps;
- checkpoint prompts;
- checkpoint terminal records;
- baseline-over-budget terminal records.

It must not replace:

- WorkItem plan;
- task records;
- waiting intents;
- closure derivation.

### Provider Context Management

Provider context management is a provider-window optimization.

It must not become:

- Holon's semantic memory;
- scheduler state;
- a replacement for WorkItem plan or local checkpoint evidence.

## Closure Relationship

The scheduler should consume closure decisions, but closure should also be
derived from scheduler facts.

Expected precedence:

1. runtime error;
2. operator-input wait;
3. active waiting intents;
4. active timers;
5. active turn in progress;
6. failed terminal turn;
7. runnable work signal;
8. completed terminal turn;
9. no waiting condition.

The result-closure RFC remains the semantic contract. This scheduler RFC
defines how facts enter that closure derivation and how closure affects the
next decision.

## Event And Ledger Requirements

Every scheduler decision should be explainable from durable records.

Required ledger classes:

- messages;
- queue entries;
- events;
- transcript;
- tasks;
- work items;
- waiting intents;
- timers;
- tool executions;
- briefs.

Recommended new event:

```json
{
  "kind": "scheduler_decision",
  "data": {
    "decision": "EmitSystemTick",
    "reason": "continue_active",
    "model_reentry": false,
    "work_item_id": "work_...",
    "message_id": null,
    "evidence": [
      "runtime_idle",
      "current_work_item_runnable",
      "no_duplicate_tick_for_generation"
    ]
  }
}
```

The event should be generated from the scheduler projection, not hand-written
separately in each feature path.

## Test Strategy

The test plan should have four layers.

### Pure Reducer Tests

These should not boot a runtime.

Coverage:

- continuation matrix;
- closure priority;
- task status monotonicity;
- WorkItem readiness;
- work-queue tick idempotency;
- pause/stop gating;
- restart replay classification.

### Runtime Boundary Tests

These should run focused runtime instances with stub providers.

Coverage:

- queue -> dequeued -> processed transitions;
- provider turn started only when allowed;
- non-model-reentry task status does not start a turn;
- terminal task result resumes the expected wait;
- paused runtime persists task terminal state but does not start a provider
  turn;
- system tick generation does not duplicate across idle loops.

### Ledger Replay Tests

These should rebuild `SchedulerState` from saved ledger fixtures and assert the
same final projection.

Coverage:

- terminal task, TaskResult admission, queued row, and exact wait trigger
  commit atomically or all roll back;
- restart replay of an already committed terminal-result transition does not
  duplicate the message, queue row, or wait trigger;
- Dequeued message replay after restart;
- pending wake hint recovery;
- current work item with queued follow-up;
- blocked work item with active waiting intent;
- turn-local baseline-over-budget terminal record.

### Scenario Tests

These should cover end-to-end flows that combine mechanisms.

Required scenarios:

- task result rejoin after cross-turn compaction preserves current work truth;
- queued work item notification after compaction does not focus the queued
  item;
- wake hint after compaction preserves provenance;
- turn-local checkpoint followed by WorkItem update invalidates the checkpoint
  anchor;
- completing one work item is not blocked by an unrelated task once task
  association exists;
- operator interjection prompt during a long provider/tool turn preserves
  side-effect evidence and queue status.

## Incremental Implementation Plan

### Phase 1: Contract And Characterization

- land this RFC;
- add a `SchedulerProjection` read-only builder from current storage and agent
  state;
- emit `scheduler_decision` diagnostics without changing behavior;
- add pure invariant tests for terminal tasks, pause/stop gating, work-item
  readiness, and duplicate work-queue ticks.

### Phase 2: Task Transition Unification

- introduce `TaskTransition`;
- move command task and child task terminal persistence through the same path;
- enforce terminal active-task cleanup in one place;
- add restart and out-of-order task-message tests.

### Phase 3: Work Queue Idempotency

- add explicit work-queue tick idempotency keys;
- replace broad recent-ledger scans with generation-aware checks;
- keep old scans temporarily as diagnostics.

### Phase 4: Turn Binding Cleanup

- separate durable current work from scoped turn binding;
- make turn-end WorkItem commit require a real model turn terminal;
- prevent non-model-reentry reductions from mutating WorkItem blockers.

### Phase 5: Replay Harness

- add fixture-based scheduler replay tests;
- convert future "agent seems stuck" reports into ledger fixtures before
  patching;
- use replay mismatches to guide further reducer extraction.

## Current Implementation Status

The current implementation has landed the main scheduler contract pieces:

- `SchedulerProjection` is the explicit projection over durable scheduler
  facts;
- `decide_next_action` centralizes the main decision vocabulary for message
  processing, idle loop, and idle tick boundaries;
- `SchedulerDecisionExecutor` owns the normal run-loop
  `projection -> decide_next_action -> execute` boundary before queue mutation;
- active tasks are derived from the task ledger instead of a separate
  `active_task_ids` cache, and `active_task_ids` has been retired;
- task lifecycle writes pass through `TaskTransition` for the main command,
  child-agent, worktree, and task-result paths;
- work-queue ticks use explicit WorkItem revision-based idempotency keys;
- turn-local WorkItem binding is distinct from durable current WorkItem focus;
- scheduler replay fixtures and a debug fixture export command exist.
- queued and dequeued messages replay at the message level, while processed,
  aborted, interjected, and dropped messages do not replay as normal queued
  inputs;
- prior tool executions remain ledger evidence and are not replayed as
  scheduler-owned tool calls;
- compaction artifacts, briefs, and turn-local checkpoints do not become
  scheduler truth.

The focused gap-closing plan that followed this RFC has landed in three steps:

### Step 1: Decision Executor

Implemented by routing the normal run-loop polling path through
`SchedulerDecisionExecutor`:

- append the `scheduler_decision` event;
- pop queued messages only after the scheduler decision has been recorded;
- mark queue entries as `Dequeued` before processing and `Processed` after
  successful reduction;
- apply running projection after the scheduled message is selected;
- keep idle and stopped decisions explainable through `decide_next_action`;
- dispatch model-reentry versus reduce-only messages.

### Step 2: Event And Posture Convergence

Implemented by converging normal scheduler-sensitive posture writes and
decision events:

- normal `AwakeRunning`, `AwakeIdle`, and `Asleep` writes go
  through scheduler projection helpers;
- idle, stopped, work-queue, and wake-hint decisions are recorded as
  `scheduler_decision` events built from `SchedulerDecision`;
- runtime system tick helpers construct messages and rely on scheduler
  decisions for emit-versus-suppress behavior;
- operator interjection input uses the scheduler-owned classifier, while
  the turn loop still performs the safe-point interjection and records the
  `Interjected` queue status.

### Step 3: Idempotency And Replay Contract Tests

Implemented by making explicit idempotency keys the primary duplicate check and
adding replay contract coverage:

- queued and dequeued message replay classification;
- processed, aborted, interjected, and dropped messages excluded from normal
  replay;
- old tool calls not being automatically re-executed after restart;
- operator interjection input preserving queue status and side-effect evidence;
- mismatched continuation triggers staying liveness-only;
- wake hint priority over work-queue ticks;
- compaction not changing scheduler truth.

## Remaining Follow-Up

The high-risk scheduler gaps above are closed. The remaining items are narrower
refinements rather than blockers for the scheduler contract:

- `ContinuationResolution` still classifies whether its trigger requests model
  reentry; the scheduler owns the final `StartModelTurn` versus
  `ReduceMessageOnly` decision.
- operator interjection input is classified by scheduler code, but the
  turn loop still drains and injects it at provider/tool safe points.
- bootstrap, control, and shutdown remain explicit posture authorities. Normal
  running, idle, awaiting-task, and sleep posture should continue to use
  scheduler helpers.
- recent-ledger scans remain fallback duplicate evidence for some work-queue
  suppression paths. Explicit idempotency keys are primary, and fallback
  suppressions should remain visible through scheduler evidence.

## Invariants Checklist

- stopped runtime does not process messages;
- paused runtime does not start model turns;
- current run id exists only while a run is active;
- terminal tasks are absent from active task ids;
- stale non-terminal task updates do not reopen terminal tasks;
- active task presence alone is not a scheduler waiting condition;
- completed work items are never runnable;
- queued work items do not become current without an explicit pick;
- `needs_input` work items wait for operator input;
- duplicate work-queue ticks are suppressed with durable evidence;
- wake hints are liveness signals unless made contentful by trigger policy;
- mismatched continuation triggers do not satisfy unrelated waiting reasons;
- turn-end WorkItem commits run only for real turn terminals;
- compaction does not rewrite scheduler truth;
- ledger replay can explain the final scheduler projection.

## Decisions

### `AgentState.status` Remains A Cached Projection

`AgentState.status` should remain persisted for fast TUI, API, and recovery
reads.

It should not remain a shared authority that unrelated modules mutate
independently. The scheduler should become the only writer for status-like
runtime posture. Tests should be able to rebuild the scheduler projection from
durable ledgers and compare it with the cached agent state.

This avoids making every status read expensive while still preventing hidden
state drift.

### WorkItem Idempotency Uses Explicit Revision

Work-item idempotency should use an explicit revision or generation field, not
`updated_at`.

`updated_at` is useful for display and ordering, but it is too weak as a
scheduler idempotency key. It can be affected by clock precision, imports,
fixtures, and non-semantic writes.

The preferred direction is:

```rust
struct WorkItemRecord {
    revision: u64,
    // existing fields...
}
```

Every new WorkItem snapshot increments `revision`. Work-queue tick keys should
then use:

```text
work_queue:continue_active:<work_item_id>:<revision>
work_queue:queued_available:<work_item_id>:<revision>
```

If Holon later introduces ledger-wide sequence numbers, WorkItem revision can
still remain the work-item-local semantic generation.

### Dequeued Replay Is Message-Level

Holon should replay `Dequeued` messages at the message level, not at the
tool-call level.

The runtime should not try to classify every tool as safe or unsafe to replay.
Tools are model-invoked, and the model can inspect current state before
deciding whether to call a tool again. Runtime-owned automatic replay of old
tool calls would be both hard to classify and easy to get wrong.

The decision is:

- replaying a dequeued message may cause a new model turn;
- old tool call ids are never automatically re-executed by scheduler recovery;
- visible ledger evidence is the recovery mechanism;
- if no durable record exists for a side effect, the scheduler cannot
  reconstruct it reliably.

This keeps replay simple and avoids introducing a premature side-effect
classification system into the scheduler.

### Bootstrap Recovery Reconciles Durable Claims Atomically

Bootstrap recovery must reconcile a durable canonical activation and its
legacy `Dequeued` queue entry in one runtime-database transaction. Recovery
derives a typed settlement or missing-settlement command from persisted
message, Turn, WorkItem, and scheduler-protocol facts; it must not synthesize
terminal success when those facts are incomplete.

The transaction is fenced twice:

- the typed scheduler command validates the activation identity and admitted
  scheduling generation;
- the queue transition uses compare-and-set against the exact claim record
  inspected by recovery.

If either fence rejects, canonical protocol state, legacy queue state, and
recovery audit provenance all remain unchanged. Replaying a successful
reconciliation is idempotent. Automatic writes are allowed only while the
settlement scenario is authoritative; other rollout modes may inspect the
same candidates but remain read-only.

The controlled diagnostic surface reports the original queue and canonical
facts, the evidence used for classification, and any proposed typed commands.
It does not provide a handwritten SQL repair path and does not overwrite or
delete the source facts used to explain recovery.

The same bootstrap boundary also owns turn recovery. A started `TurnRecord`
cannot continue executing in a replacement daemon process. Before any runtime
activation or externally reachable server starts, bootstrap recovery must
atomically:

- reconcile orphaned `Dequeued` claims under the existing compare-and-set
  rules;
- terminalize every persisted turn that still lacks a terminal record as
  `interrupted`, with the matching typed no-brief reason;
- distinguish replay-superseded sources, orphaned-claim sources, and other
  daemon-restart orphans through stable audit reason classes;
- preserve already terminal turns and replacement-turn provenance unchanged.

Queue recovery and turn terminalization commit or roll back together. The
operation is idempotent: only non-terminal turns are eligible, and successful
recovery does not create another message replay beyond the existing
message-level recovery contract. Conversation history, prompt construction,
and active-turn admission must therefore observe no old-process turn as
active once startup recovery completes.

### Task-To-WorkItem Association Becomes First-Class

Task records should gain a first-class optional work-item association.

Recommended shape:

```rust
struct TaskRecord {
    work_item_id: Option<String>,
    // existing fields...
}
```

This lets Holon answer scheduler questions directly:

- which WorkItem is this task result related to?
- can this WorkItem continue while unrelated tasks are still running?
- should this task result satisfy the current wait?
- how should `/tasks` and state snapshots group active work?

During migration, old records may continue to expose work-item association from
`detail.work_item_id` as a fallback. New records should write the first-class
field.

### Scheduler Replay Fixtures Live Under `tests/fixtures/scheduler`

Scheduler replay fixtures should live under:

```text
tests/fixtures/scheduler/
```

Each fixture should preserve the minimum ledger subset needed to rebuild a
scheduler projection:

```text
tests/fixtures/scheduler/<case>/
  agent.json
  ledger/
    messages.jsonl
    queue_entries.jsonl
    events.jsonl
    tasks.jsonl
    work_items.jsonl
    waiting_intents.jsonl
    timers.jsonl
    tools.jsonl
    briefs.jsonl
  expected.json
```

Real `.holon/ledger` directories should be convertible into this fixture shape
through a debug/export command, but committed tests should use stable,
repository-local fixtures.

## Deferred Follow-Up

Tools may later expose a lightweight side-effect level such as `read_only`,
`workspace_mutation`, `external_mutation`, or `unknown` for diagnostics and
prompt guidance.

That belongs with tool contract work, not this scheduler RFC. Scheduler
recovery must not depend on it.

## Related RFCs

- [Result Closure](./result-closure.md)
- [Continuation Trigger](./continuation-trigger.md)
- [Work Item Runtime Model](./work-item-runtime-model.md)
- [Waiting Plane And Reactivation](./waiting-plane-and-reactivation.md)
- [Turn-Local Context Compaction](./turn-local-context-compaction.md)
- [OpenAI Remote Compaction Boundary](./openai-remote-compaction.md)
