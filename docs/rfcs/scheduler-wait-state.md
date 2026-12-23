---
title: RFC: Scheduler Wait State And Recoverable Agent Continuation
date: 2026-05-19
updated: 2026-07-20
status: partially superseded
superseded_by:
  - rfc-agent-activation-settlement-and-dispatch
---

# RFC: Scheduler Wait State And Recoverable Agent Continuation

> The `WaitFor` tool, wake-source mapping, and compatibility persistence
> behavior in this RFC remain applicable during migration. The target
> scheduling derivation below is superseded by
> [Agent Activation, Settlement, and Dispatch](./agent-activation-settlement-and-dispatch.md)
> and
> [WorkItem Scheduling Read Model](./work-item-scheduling-read-model.md).
> In particular, `plan_status` and generic `blocked_by` text are planning or
> display data, not target scheduler authority.

## Summary

Holon's scheduler should derive an explicit scheduling state for each open
WorkItem and use that state to decide whether an agent should continue now,
wait for a trusted wake source, ask the operator, remain blocked, or become
idle.

Sleep should not by itself mean "there is no runnable work". It should become
the runtime posture after the agent has committed enough durable state for the
runtime to classify the work. If any WorkItem is still runnable, turn
closure must not silently strand the agent; the runtime should enqueue or
schedule a continuation instead.

The current agent-facing contract is intentionally small: `WaitFor` records one
explicit wait condition and yields the turn. It supports three wake classes:
operator input, task result, and external state. `blocked_by` remains as
display text on WorkItems; `UpdateWorkItem` no longer exposes blocker mutation
or fallback recheck fields to agents. After inspecting evidence and confirming
a blocker is resolved, agents use `PickWorkItem(clear_blocker=true, reason=...)`
to restore the WorkItem as runnable while making the recovery explicit.

`WaitFor` is not generic WaitCondition CRUD. It is the narrow public path for
the common scheduler waits that the runtime can reason about.

## Problem

Holon is intended to drive long-lived goals. In practice, an agent pursuing a
long objective often reaches a turn boundary where it is:

- ready to continue immediately;
- waiting for an internal task result;
- waiting for external state;
- waiting for operator input;
- blocked by an unrecoverable or unstructured dependency;
- actually complete; or
- idle because no open work exists.

Today those states are not expressed as a single scheduler-facing contract.
They are partially encoded through:

- WorkItem lifecycle and readiness;
- `plan_status`;
- natural-language `blocked_by`;
- task lifecycle;
- waiting intents;
- external trigger callbacks;
- turn closure and legacy `Sleep` calls.

That makes closure-time behavior hard to reason about. A long-lived agent can
appear to be asleep even though it has runnable work, or it can record an
external wait that depends only on a callback path with no visible recovery or
audit path if the callback never arrives.

The runtime needs a generic scheduling model that keeps agent continuation
reliable without teaching the core scheduler provider-specific business rules.

## Goals

- Define a scheduler-facing state model for WorkItems.
- Make runnable work non-silent: indefinite sleep must not strand runnable
  WorkItems.
- Add a minimal structured wait path without requiring provider-specific wait
  metadata.
- Keep task result, external ingress, timer, operator input, and system tick
  wakeups compatible with a future generic wake-source model.
- Preserve the boundary between generic runtime scheduling and provider or
  skill-specific business policy.
- Support incremental migration from existing WorkItem, waiting intent, task,
  and external trigger records.

## Non-goals

- Do not define GitHub, CI, review, merge, deployment, inbox, or other
  provider-specific fallback durations.
- Do not make the scheduler decide whether an external condition is
  semantically resolved.
- Do not require every external wait to have a timer.
- Do not replace WorkItem planning or todo tracking with a new project
  management system.
- Do not make `Sleep` a complex business workflow tool.

## Current structure

The current repository already has the major runtime pieces:

- `WorkItem` records goal, readiness, plan state, blockers, todo progress, and
  completion.
- `Task` records command tasks, child-agent tasks, and other runtime-owned
  execution units.
- external trigger capability records provide providerless ingress for waking
  or enqueueing agent input.
- waiting intents provide a lower-level way to describe external waiting.
- closure and lifecycle code decide whether to enqueue additional work or let
  the agent rest.

This RFC does not propose replacing those pieces. It adds a clearer derived
scheduling layer over them and exposes the minimal `WaitFor` tool needed to
create scheduler-visible wait conditions.

## Core model

### WorkItemSchedulingState

The scheduler should derive a state for each WorkItem:

```text
WorkItemSchedulingState =
  Runnable
  WaitingOperator
  WaitingTask
  WaitingExternal
  WaitingTimer
  WaitingSystem
  Blocked
  Completed
```

`Idle` is an agent-level state, not a WorkItem state. An agent is idle when it
has no open WorkItems and no other runnable runtime work.

### Runnable

A target WorkItem is runnable only when the shared read model observes an
offered scheduling generation and all lifecycle, activation, wait, yield, and
manual-hold gates permit it.

The earlier compatibility implementation approximated this as:

```text
open
plan_status == ready
blocked_by == None
no active WaitCondition
```

That approximation is not the target authority contract. In particular,
changing `plan_status` or clearing display-only `blocked_by` must not create a
scheduling generation.

Runnable WorkItems should cause the runtime to continue agent execution. If a
turn closes while runnable WorkItems exist, the runtime must not treat the
agent as truly idle. It should enqueue or schedule continuation.

### WaitingOperator

A WorkItem is waiting for the operator when it has an active operator
`WaitCondition`.

The earlier compatibility implementation also projected:

```text
open
plan_status == needs_input
```

That projection is superseded. `plan_status=needs_input` records planning
posture but does not create a wait or suppress already-authorized demand. The
agent must use `WaitFor(wake=operator_input)` when execution must pause for
operator input.

### WaitingTask

A WorkItem is waiting on a runtime task when it has an active wait condition
whose wake source is a task result.

Task result wakeups are internal runtime signals. They usually do not need a
provider fallback because the runtime owns the task lifecycle and terminal
result delivery.

### WaitingExternal

A WorkItem is waiting externally when it has an active external wait condition.

The scheduler does not understand what the external source means. It only knows:

- there is an opaque waiting subject;
- one or more wake sources may reactivate the agent;
- a continuation should run when a wake source fires;
- the wait may be auditable as weak if it lacks a durable recovery path.

### WaitingTimer

A WorkItem is waiting for a timer when progress is intentionally delayed until
a runtime-owned timer fires.

Blocked WorkItem `recheck_at` deadlines are not part of `WaitingTimer`; they
remain `Blocked` and only create a fallback reminder for the owning agent to
inspect the blocker.

Timer wait registration and timer wake execution use a durable per-wake
admission fence:

- an active timer may accept a new wait normally
- a completed one-shot timer may accept a wait only while its unique pending
  wake is still valid
- a cancelled timer, or a completed timer with no pending wake, cannot create
  an unresolvable wait
- queue dequeue alone is not authority to run; the queue claim, wait
  resolution, timer-wake incorporation, and execution admission must commit
  atomically

Repeating timer ticks are coalesced while a prior wake remains pending
execution admission. Once that wake is incorporated into an execution, a later
fire may create one further pending wake. Cancellation invalidates only wakes
that have not crossed this admission fence and does not abort an execution
that already crossed it.

### WaitingSystem

A WorkItem is waiting for a runtime-owned system tick when progress should
continue by emitting scheduler-generated maintenance or recovery instead of
operator input, task completion, a wall-clock timer, or an external callback.

### Blocked

A target WorkItem is paused when it has a typed manual hold. During migration,
legacy records with an explicit blocker that is not represented as a
structured active wait may still project a compatibility `Blocked` state.

Natural-language blockers remain useful for operator visibility, but they are
not target scheduler authority and are not enough for reliable automatic
continuation. Compatibility blocked WorkItems may carry a `recheck_at`
deadline so the runtime can remind the owning agent to inspect the blocker
later.

The deadline does not change WorkItem readiness:

```text
blocked_by != None
recheck_at <= now
=> WorkItemSchedulingState::Blocked
=> enqueue or consume a reminder for the owning agent
=> agent must explicitly update or clear blocked_by
```

The scheduler must not parse `blocked_by` or infer whether the blocker is
resolved.

### Completed

Completed WorkItems do not participate in scheduling.

## Agent-facing `WaitFor`

`WaitFor` classifies the requested wait before deciding whether to yield.
Successful receipts expose `result.continuation`:

| Outcome | Continuation | Effect |
| --- | --- | --- |
| Registered wait | `yield_and_wait` | Yield until the wake arrives. |
| Exact terminal task result queued | `yield_and_reenter` | Yield, then reenter the model through the existing exact-result admission. |
| Task result already consumed or claimed by another waiter | `continue_turn` | Continue useful work in the same turn; no new wait, duplicate result admission, or waiting report. |

These fields describe the existing lifecycle outcome, not a new scheduling
authority. Internal `should_sleep` and `terminal_transition` still control the
tool loop. Errors retain the error envelope rather than claiming a successful
continuation.

```text
WaitFor {
  reason: Option<String>
  wake: Option<operator_input | task_result | external | timer | system>
  delivery: final | silent
  work_item_id: Option<String>
  resource: Option<String>
  recheck_after_ms: Option<u64>
}
```

Rules:

- `delivery` is required. Only yielding outcomes request a report for `final`.
  Immediate `continue_turn` outcomes bypass the report protocol for both
  delivery modes. For yielding outcomes, `final` defers registration until the model produces
  one non-empty operator-facing assistant final. This is a soft finishing
  prompt: the follow-up retains ordinary authorized cleanup and verification
  tools, without a report-specific tool-round cap or read-only allowlist.
  Tool-bearing responses do not commit the wait or supply its final report.
  Runtime-private compaction checkpoints, including empty or reasoning-only
  responses, preserve the pending intent and resume execution; only an
  operator-facing `AgentResponse` can supply the final report.
  `WaitFor`, `CompleteWorkItem`, `PickWorkItem` and legacy `Sleep` remain
  listed in the provider request for tool-prefix byte stability, but are
  intercepted and not accepted while that terminal intent is pending. Empty
  final text or a
  conflicting terminal tool call receives at most one corrective retry.
  General loop budgets, cancellation and normal capability checks still apply.
  `silent` performs no follow-up model round and publishes no new Brief. It
  records typed no-brief settlement only when the Turn has no earlier Brief.
- `reason` is scheduling metadata, not operator-facing assistant text. If
  omitted or blank, the runtime generates it from the resolved wake and resource.
  `delivery=silent` never promotes it into a result brief; waiting state remains
  authoritative in the wait condition and WorkItem projection.
- Explicit `wake` wins. `wake=task_result` requires `resource=<task_id>`;
  `wake=timer` requires `resource=<timer_id>`.
- With no `wake`, an exact match to an owned task, timer, or external trigger
  determines the wake. An unmatched `task_`, `timer_`, or `trigger_` ID is
  rejected. An ordinary external locator (such as `github:holon-run/holon#1435`)
  or no `resource` selects `external`. Subscriptions, not WaitFor parameters,
  filter external events.
- Successful receipts disclose `wake_resolution` (`explicit`,
  `inferred_from_resource`, or `default_external`) and `reason_resolution`
  (`explicit` or `generated`).
- `wake=operator_input` may omit `resource`.
- `recheck_after_ms` is optional. When present, it records a fallback recheck
  deadline at `now + recheck_after_ms`; when omitted, the wait has no fallback
  recheck deadline.
- explicit `work_item_id` selects an open WorkItem owned by the same agent;
- otherwise the current activation's authoritative WorkItem binding wins,
  followed by current turn binding and durable focus;
- if none exists, the wait is owned by `AgentLifecycle(agent_id)`.

The tool request prepares rather than commits the wait. The canonical queue
terminal transaction revalidates task state, execution binding, WorkItem
revision, timer/wake claims, and delivery state, then commits the result brief
or typed no-brief reason, wait records, WorkItem changes, successful tool
evidence, execution protocol, Turn terminal, and queue terminal together. If a
wake, task completion, interjection, cancellation, or provider failure
invalidates that preparation, the runtime must not publish an obsolete
"still waiting" brief or leave a partially registered wait.

For `final` without an available report, the tool first performs a side-effect-free
prepare/classification. Only a yielding preparation returns the deferred
`awaiting_final_report` directive, which has no successful `continuation` yet.
The report continuation prepares again against current state; the resulting
preparation remains subject to the atomic terminal validation above. If the
result was consumed or claimed during report generation, the continuation
records the updated receipt, clears the pending terminal intent, and continues the
same turn without publishing an obsolete waiting brief. Preparation never
registers a wait merely to obtain a final report.

Durable tool execution envelopes retain the same continuation as model-facing
receipts. `wait_condition_registered` and `late_task_result_queued` audit payloads
also record the yielding continuation. Immediate no-op outcomes create no wait
event; their successful tool evidence records `continue_turn`.

For `delivery=final`, that same transaction binds the result brief to the
canonical Turn and source assistant round, commits exactly one new deterministic
`brief_created` event, and stores the event sequence on the brief. The Turn may
already contain an earlier Brief, such as a detached WorkItem completion report;
validation preserves that prefix and requires the new publication suffix to be
exactly the prepared final-wait Brief. Conversation read models must therefore
observe the terminal Turn and its available results together. `delivery=silent`
commits neither a new Brief nor a `brief_created` event and preserves any earlier
Turn Briefs.

If terminal materialization or commit fails, the runtime first reads back the
queue, Turn, and exact execution attempt. A durably committed transition wins
even if post-commit projection work reported a warning. A confirmed-uncommitted
completed transition is replaced by one fenced `Aborted` settlement that closes
the same queue claim and execution attempt without publishing the prepared wait
or completion artifacts. Ambiguous readback is not overwritten; it is left for
explicit recovery rather than risking a conflicting second terminal outcome.

Historical final-wait briefs that predate this invariant are repaired only by
the explicit, default-read-only
`holon debug runtime-db wait-final-brief-publication` maintenance command. The
command requires `--apply` before writing, creates a verified backup unless
`--no-backup` is explicitly supplied, and repairs only briefs whose canonical
Turn ownership is uniquely proven by durable Turn evidence.

WorkItem-scoped `WaitFor` replaces active waits on that WorkItem, writes
`blocked_by=reason` for display, writes `recheck_at` only when
`recheck_after_ms` is present, clears `recheck_at` otherwise, clears
`recheck_consumed_at`, and releases only the current turn binding. The durable
`current_work_item_id` remains the focused WorkItem so the agent can resume or
inspect the same long-lived objective after the wait wakes. Scheduler waiting
comes from the active wait condition, not from clearing the agent's current
focus or from the display blocker text.

Agent-scoped `WaitFor` has no WorkItem record to mutate. When
`recheck_after_ms` is present, the wait condition continuation records both the
relative delay and absolute `recheck_at` so scheduler diagnostics can classify
the external wait as recoverable.

The tool result returns the resolved tagged owner. A lifecycle activation must
not inherit an unrelated durable focus when selecting the wait owner.

Mapping:

| `wake` | `WaitCondition.kind` | `subject_ref` | `wake_sources` |
|--------|----------------------|---------------|----------------|
| `task_result` | `Task` | `resource` | `TaskResult { task_id: resource }` |
| `external` | `External` | `resource` when present | `ExternalIngress { external_trigger_id: Some(default ingress id) }` |
| `operator_input` | `Operator` | `resource` when present | `OperatorInput` |

Terminal task results, operator input, and callbacks delivered through the
default ingress bound when `WaitFor(external)` is registered may exactly resume
a matching wait when the runtime can prove its identity. Legacy wildcard
external waits and otherwise uncorrelated external wakeups use a lifecycle
nudge and do not automatically resolve the wait or mutate a WorkItem, because
the agent must inspect the new evidence. `resource` is intent/context, not
proof that a wake matches that object.

`CompleteWorkItem` cancels active WorkItem-scoped waits.

Authenticated operator repair is a separate control path. It supports
inspection, dry-run, expected-state cancellation of active waits, and
expected-state dropping of queued/interrupted wake-only entries. Repairs use
the normal transition repository and audit ledger rather than direct SQL.

## Superseded Phase 0: blocked WorkItem recheck fallback

The earlier phase-0 plan used the existing WorkItem blocker field plus one
small scheduler-facing deadline:

```text
WorkItem {
  blocked_by: Option<String>
  recheck_at: Option<Timestamp>
}
```

`UpdateWorkItem` previously supported a small `recheck_after` input when the
agent set or refreshed `blocked_by`. That public entry point is removed:
`UpdateWorkItem` updates WorkItem content and plan state only, while `WaitFor`
is the authoritative entry point for wait state and fallback rechecks.
Historical `recheck_at` and `recheck_consumed_at` fields remain in storage and
read models for older records and for `WaitFor`-managed fallback rechecks. A
resolved blocker is cleared by explicitly picking the WorkItem with
`clear_blocker=true` and a reason, not by setting `blocked_by` through
`UpdateWorkItem`.

Rules:

- Setting `blocked_by` with an explicit `recheck_after` sets one `recheck_at`
  deadline relative to the update time.
- Setting `blocked_by` without an explicit recheck value sets a default
  `recheck_at = now + 1 hour`.
- The 1-hour default is a generic runtime anti-forget fallback for unstructured
  blocked WorkItems. It is not a provider-specific GitHub, CI, review, merge,
  deployment, or inbox policy.
- Clearing `blocked_by` clears `recheck_at` and any delivery marker for that
  reminder.
- Updating objective, plan status, todo list, or other WorkItem fields without
  touching `blocked_by` must not reset `recheck_at`.
- `recheck_at` is one-shot. Once the due reminder is delivered or consumed, the
  runtime should not repeatedly enqueue new reminders for the same due
  deadline. If the agent still needs a fallback, it must set or refresh
  `blocked_by` with another `recheck_after`.

Due rechecks are delivered per owning agent, not per WorkItem:

- If one or more blocked WorkItems are due for the same agent, the scheduler
  should coalesce them into one low-priority recheck wake/event.
- The recheck payload or runtime context should identify the due WorkItems so
  the agent can decide what to inspect.
- Multiple due WorkItems should be ordered by earliest `recheck_at`, then by
  the existing WorkItem ranking.
- If the agent is sleeping or awake-idle, enqueue the coalesced recheck.
- If the agent is already running a turn, consume or clear the due recheck
  marker without interrupting and without enqueueing a later noise reminder.
- If the agent already has queued input but is not running, do not add an extra
  reminder solely for the recheck; rely on the existing queued turn/context to
  surface due blocked WorkItems.

The recheck reminder only asks the agent to reconcile state. It must not:

- make the WorkItem runnable;
- clear `blocked_by`;
- resolve a wait;
- choose provider-specific policy based on blocker text.

After the agent inspects the reminder evidence, `PickWorkItem(clear_blocker=true,
reason=...)` is the explicit recovery action that clears `blocked_by`, fallback
recheck fields, and active WorkItem-scoped waits.

## Deferred WaitCondition direction

The following shape is a future direction, not the first implementation scope.
It should be introduced only if the scheduler or a provider integration has a
clear contract for using these fields.

`WaitCondition` records that a WorkItem is waiting for a recoverable or
operator-visible condition.

Initial shape:

```text
WaitCondition {
  id
  work_item_id
  status: active | resolved | cancelled | expired

  kind: task | external | operator | timer
  source: Option<String>
  subject_ref: Option<String>
  waiting_for: String

  wake_sources: Vec<WakeSource>
  continuation: ContinuationSpec

  created_at
  updated_at
  expires_at: Option<Timestamp>
}
```

The fields `source`, `subject_ref`, and `waiting_for` are intentionally opaque
to the core scheduler. They are for display, correlation, and handoff to the
agent, skill, provider, or operator.

The scheduler should not mark an external wait as resolved simply because a
wake source fired. A wake source means "reconcile this wait now". The agent,
skill, provider, or operator-facing workflow decides whether the external
condition is actually resolved.

## WakeSource

`WakeSource` is the scheduler-executable part of a wait condition.

```text
WakeSource =
  TaskResult { task_id }
  ExternalIngress { external_trigger_id: Option<String> }
  Timer { wake_at }
  OperatorInput
  SystemTick
```

### Task result

Used when the runtime owns the executing task.

```text
WaitCondition {
  kind: task
  waiting_for: "task_completed"
  wake_sources: [
    TaskResult { task_id: "task_..." }
  ]
}
```

### External ingress

Used when a providerless external trigger or other ingress path may wake the
agent.

```text
WaitCondition {
  kind: external
  source: "github"
  subject_ref: "repo=holon-run/holon,pr=123"
  waiting_for: "checks_success"
  wake_sources: [
    ExternalIngress { external_trigger_id: "default" },
    Timer { wake_at: "..." }
  ]
}
```

The example uses GitHub-like labels only as opaque metadata. The scheduler does
not know what `checks_success` means.

### Timer

Used to make a wait recoverable even if another wake source fails or never
arrives. The timer wake should enqueue a reconciliation continuation, not assume
success or failure.

### Operator input

Used for waits that are explicitly waiting on the operator.

### System tick

Used for generic maintenance, audit, or soft recovery. A system tick is not a
provider-specific fallback policy.

## Turn-end and Sleep contract

Sleep should be treated as a runtime rest posture after state has been
committed, not as a model-facing tool or the primary source of scheduling truth.

At a turn boundary, the runtime should be able to classify the agent posture as:

```text
ContinueNow
Wait
NeedOperator
Blocked
Complete
Idle
```

These posture labels are the coarse turn-end contract. The implementation may
use a more granular `SchedulerDecisionKind` to express the concrete action that
realizes the posture:

- `ContinueNow` -> `StartModelTurn`, `ReduceMessageOnly`, or `EmitSystemTick`;
- `Wait` -> `WaitForTask`, `WaitForExternalChange`, or `WaitForTimer`;
- `NeedOperator` -> `WaitForOperator`;
- `Blocked` -> a liveness-only wait or sleep decision with blocker evidence;
- `Complete` -> no scheduling for completed WorkItems;
- `Idle` -> `Sleep`, `StayIdle`, `Stop`, or `Noop` depending on lifecycle and
  duplicate-suppression facts.

The preferred durable forms are:

- runnable WorkItem exists -> `ContinueNow`;
- active wait condition exists -> `Wait`;
- WorkItem needs input -> `NeedOperator`;
- WorkItem has unstructured blocker -> `Blocked`;
- WorkItem completed -> `Complete`;
- no open work -> `Idle`.

If a turn closes while any WorkItem is `Runnable`, closure should enqueue or
schedule a continuation instead of leaving the agent asleep.

If all open WorkItems are `WaitingTask`, indefinite sleep is safe because task
results are runtime-owned wake sources.

If all open WorkItems are `WaitingOperator`, indefinite sleep is safe because
operator input is the expected wake source.

If any open WorkItem is `WaitingExternal`, sleep is safe only to the degree that
the wait has recoverable wake sources. An external wait with only external
ingress may be allowed during migration but should be auditable.

If any open WorkItem is `Blocked` with only unstructured natural-language
blockers, the runtime should not auto-continue it, but it should make the state
visible as non-recoverable or weakly recoverable.

## External wait recovery policy

The core scheduler should not choose provider-specific fallback durations.

For legacy phase-0 records, the only built-in duration was the generic 1-hour
default for unstructured blocked WorkItems with no explicit `recheck_after`.
The scheduler still does not interpret `blocked_by`; it only detects that the
one-shot deadline is due and asks the agent to recheck.

The fuller external wait classification below is deferred with the
`WaitCondition` direction:

It may classify external waits by recoverability:

```text
RecoverableExternalWait:
  has ExternalIngress and Timer
  or has Timer
  or has provider-declared durable queue / recheck source

WeakExternalWait:
  has ExternalIngress only

ExplicitNoFallbackExternalWait:
  has no recovery path, with a recorded reason
```

The runtime can then evolve in phases:

### Phase 1: warning

Allow external waits without timer recovery, but surface an audit warning such
as `external_wait_without_recovery`.

Implemented status surfaces should expose active wait conditions without
provider-specific interpretation. Each active wait condition may include a
derived `external_recoverability` value:

- `recoverable` when the wait has a timer, system tick, or opaque
  provider/user-declared fallback metadata such as a durable queue or recheck
  source;
- `weak` when the wait only has external ingress/callback wake sources;
- `explicit_no_fallback` when opaque metadata records that no fallback exists
  and includes a reason.

Agent-facing projections such as `GetAgent` and `ListWorkItems` should preserve
the opaque wait metadata alongside the derived classification so agents and
skills can reconcile provider-specific details without teaching the scheduler
about GitHub, CI, or other providers.

### Phase 2: soft recovery

Allow a generic system tick to re-enter the agent for audit or reconciliation.
This is runtime safety, not business policy.

### Phase 3: strict mode

Require external waits to declare one of:

- a recoverable wake source;
- a provider-declared durable queue or recheck source;
- an explicit `no_fallback` reason.

## Scheduler responsibility boundary

Message reconciliation is admission-scoped. Operator input and callback events
resolve only the exact canonical wait generation consumed by the scheduler
admission for that message. They do not broadly match every active wait; a wait
that was not admitted as the message's resume source remains untouched.

The scheduler owns:

- deriving `WorkItemSchedulingState`;
- preventing silent indefinite sleep while runnable work exists;
- persisting and displaying blocked WorkItem recheck deadlines;
- routing task, external ingress, timer, operator, and system tick wake sources;
- enqueueing continuation for wake reconciliation;
- surfacing weak or non-recoverable waits in audit/status views.

The scheduler does not own:

- interpreting CI, review, merge, deployment, inbox, or provider-specific state;
- choosing provider-specific fallback durations;
- deciding whether an external condition has semantically passed;
- resolving an external wait without agent, skill, provider, or operator
  reconciliation.

## Incremental implementation plan

### 0. Historical blocked WorkItem recheck fallback

The earlier implementation added the minimal
`blocked_by + recheck_after/recheck_at` contract:

- persist `recheck_at` on blocked WorkItems;
- historically extend `UpdateWorkItem` with `recheck_after` or an equivalent
  small input;
- apply the 1-hour default only when setting or refreshing `blocked_by` without
  an explicit recheck value;
- clear `recheck_at` when `blocked_by` is cleared;
- coalesce due reminders per agent;
- preserve `Blocked` readiness until the agent explicitly updates the WorkItem.

This legacy phase must not be extended with new agent-facing blocker fields.

### 1. Derive scheduling state

Add an internal `WorkItemSchedulingState` derivation from existing WorkItem,
task, waiting, and blocker state.

Use the derived state in work listing, closure, and scheduler diagnostics before
changing tool surfaces.

### 2. Use scheduling state in closure

Replace ad hoc runnable-work checks with state-derived closure behavior:

- `Runnable` -> enqueue or schedule continuation;
- `WaitingTask` -> sleep until task result;
- `WaitingOperator` -> wait for operator input;
- `WaitingExternal` -> wait for wake source and surface recoverability;
- `WaitingTimer` -> wait until the runtime timer fires;
- `WaitingSystem` -> emit a runtime-owned system tick;
- `Blocked` -> expose blocker and do not auto-continue;
- `Completed` -> ignore for scheduling.

### 3. Add narrow WaitFor ledger writes

Generalize waiting state into `WaitCondition` records through the narrow
`WaitFor` tool. This is not open-ended CRUD; the schema stays small:

```text
reason
wake
resource
```

### 4. Normalize wake-source continuation

External ingress, timer, operator input, and system tick should enqueue
continuation that asks the agent to reconcile the wait, rather than implicitly
resolving the wait. A terminal task result atomically admits its structured
message and changes the exact matching `task_result` wait from `Active` to
`Triggered(message_id)`. The canonical activation claim changes that wait to
`Resolved(message_id)`; terminal task state alone is not sufficient evidence
that a continuation consumed the result.

When `WaitFor(task_result)` arrives after the task is already terminal (the
fast path), the runtime re-queues the exact result message and, in the same
atomic transition, materializes the wait directly as
`Triggered(result_message_id)` and cancels replaced same-scope waits exactly
like a normal registration. The wake promise of `WaitFor` must be durable even
when the result already exists; otherwise the queued message can be resolved
as `liveness_only` and the agent sleeps forever.

An effective explicit wait authorizes its exact model continuation independently
of the WorkItem's business blocker. Normal and late task-wait registration
preserve independent blockers, their provenance, and recheck deadlines. The
claim must match the canonical execution's current wait identity; it must not
reduce an otherwise valid exact result to liveness-only because a business
blocker remains. Settlement clears only a blocker owned by the resumed wait.
Resuming the model does not satisfy an external dependency or make unrelated
WorkItem work runnable.

This is not a general task-result bypass. A result without a current matching
wait remains subject to ordinary admission. Stop, owner completion, wait
replacement/cancellation, consumed-result fences, and provenance validation
still prevent reentry. Recovered triggered/resolved waits use the same exact
identity and consumption fences; historical blocker text grants no authority.

After a resumed turn ends without another wait, a remaining business blocker
settles the WorkItem as `Pause`, not `Continue`/`Runnable`. Interrupted consuming
claims are recovered to `Waiting` on their exact resolved task wait rather than
making ordinary WorkItem work runnable. Startup and bootstrap recovery validate
the original attempt, open owner, source revision, task/rejoin, result provenance,
and resolved wait inside the recovery transaction; a business blocker alone is
not a recovery veto.

For agent-scope (WorkItem-unbound) terminal task results, the continuation
resolver treats an exact matching wait (`kind = task`,
`trigger_message_id = message_id`, matching wake source) as reentry authority
even when the prior closure `waiting_reason` was polluted by unrelated waits.
Closure cleanliness is a fallback signal, not the only proof of an explicit
wait.

### 5. Add external wait audit

Surface weak external waits that have no timer, durable queue, or explicit
`no_fallback` reason.

## Resolved target boundaries

- `plan_status=needs_input` remains a separate planning posture. It does not
  become a waiting fact; pausing for input requires
  `WaitCondition(kind = operator)`.
- `blocked_by` remains compatibility/display data during migration. The target
  scheduler uses typed waits and manual holds rather than blocker prose.

## Open questions

- What is the minimum continuation payload needed for reliable wake
  reconciliation?
- Should system tick be a first-class `WakeSource` for agent-facing waits, or
  remain scheduler-only?
- How should weak external waits be shown in `ListWorkItems`, `GetAgent`, and
  TUI surfaces?

## Relationship to existing RFCs

- `work-item-runtime-model.md` defines WorkItem as the durable goal anchor.
  This RFC defines the scheduling state derived from that anchor.
- `waiting-plane-and-reactivation.md` describes waiting and reactivation
  concepts. This RFC narrows the scheduler-facing contract around
  `WaitCondition` and `WakeSource`.
- `external-trigger-capability.md` defines providerless ingress as an
  agent-level capability. This RFC treats external trigger capability as one
  possible wake source, not as the waiting state itself.
- `runtime-scheduler-contract.md` defines broader scheduler behavior. This RFC
  should either extend it or be folded into it after discussion.
