# Runtime Host Activation Admission And Read Projections

## Status

Accepted for implementation by GitHub issue #2475.

## Crate boundary

The private `holon-runtime` crate owns the runtime host, loaded agent handles and
scheduler, runtime-aware database facade and transitions, and resource
accounting. It calls the existing domain, storage, provider, and tool crates.
Runtime-backed HTTP handlers and daemon hooks compose these same objects.
`holon-server` owns transport, and `holon-daemon` owns process lifecycle.

The application owns the binary, CLI, and terminal entrypoints. Its library
re-exports the runtime API for existing callers. Runtime fixtures use crate
visibility so they can exercise transitions and admission without exposing
the implementation to the application.

## Problem

`RuntimeHost` historically exposed runtime handles to both read-only queries and
execution-bearing requests. A read such as transcript retrieval could therefore
create an agent runtime, start its scheduler loop, and claim durable input.

That hidden side effect also raced with shutdown: shutdown drained the currently
registered runtimes while a concurrent read could spawn and register a new one
after the drain. The new runtime was not included in shutdown settlement and
could leave a message permanently `dequeued` across restart.

## Contract

The host separates three operations.

### Durable read

A durable read validates agent identity and opens agent storage without loading,
waking, or otherwise creating a runtime. Read-only HTTP and RPC handlers use this
surface by default.

### Loaded-runtime observation

A loaded-runtime lookup returns an existing live `RuntimeHandle` or `None`. A
miss is not an activation request. Read projections may use an existing runtime
to enrich durable state with transient information.

### Execution activation

Runtime creation is an explicit admission operation with a reason such as
scheduler dispatch, operator control, external ingress, wake, startup recovery,
agent lifecycle, or child supervision. The reason is included in structured
runtime activation logs.

## Host registry state

One lock protects both the activation phase and the loaded-runtime map:

```text
HostRuntimeRegistry {
    phase: Open | Closing | Closed,
    agents: Map<AgentId, AgentEntry>,
}
```

Activation holds the registry write lock while it:

1. verifies that the phase is `Open`;
2. returns an existing live runtime or removes a finished entry;
3. creates the runtime and its task;
4. registers the entry.

Shutdown holds the same write lock while it changes `Open` to `Closing` and
drains every registered entry. It then requests shutdown and awaits or aborts
the drained tasks before setting `Closed`.

The lock is the linearization boundary:

- activation registered first is included in shutdown;
- shutdown closed admission first causes activation to fail without spawning.

Repeated shutdown is idempotent. Execution-bearing HTTP requests rejected after
admission closes return retryable `runtime_shutting_down` with HTTP 503.

## Read behavior during shutdown

Durable reads do not require activation and may continue while their storage
dependencies remain available. Execution ingress is rejected once the registry
enters `Closing`; this issue does not introduce a new durable mailbox acceptance
contract for requests received during shutdown.

Blocking task output is a live-runtime operation. If the target runtime is not
loaded, callers may read already persisted output without blocking, but a
blocking request returns a typed conflict instead of activating the agent.

Event-stream filtering derives `awaiting_operator_input` from durable
work-item scheduling state. It therefore reports open work items waiting for
operator input, but does not project a transient agent-level
`WaitFor(operator_input)` that has no associated work item. Preserving that
broader live-runtime closure signal would require activation or a separate
durable projection and is outside this read-only contract.

## Startup recovery

Startup recovery runs before listeners accept requests. It may change a queue
entry from `dequeued` to `interrupted` only when one transaction proves:

1. the queue entry is still `dequeued`;
2. no canonical activation owns the message;
3. no terminal turn exists for the message;
4. startup has not admitted live runtimes;
5. the target agent identity remains active.

The transition is compare-and-set and records an audit event. Any canonical
activation or terminal turn excludes the entry from orphan recovery. No age,
posture, or heuristic threshold is sufficient evidence.

The same pre-listener pass discovers distinct owner agents for durable active
tasks (`queued`, `running`, or `cancelling`) directly from the shared runtime
database. It does not enumerate agent directories or use read APIs to
materialize runtimes. Timer ownership is discovered the same way: an agent is a
recovery candidate when it owns at least one non-terminal timer (`active` or
`scheduled`) or a pending `timer_wakes` admission. Queue, task, and timer
candidate sets are merged and deduplicated before activation so an agent with
several durable signals is activated exactly once.

Timer ownership alone does not bypass the stopped-owner gate: a
lifecycle-stopped agent whose only durable signal is a timer remains lazy.

Every affected owner is explicitly activated with the startup recovery reason,
and the host waits for a one-shot bootstrap result before continuing. Bootstrap
completion includes task/timer recovery, scheduler bootstrap settlement, and
canonical orphan-claim recovery; spawning a runtime task alone is not sufficient
evidence that startup reconciliation completed.

Agent creation owns the optional initialization message. Daemon startup
activates the configured default agent and resumes existing bootstrap work.
When `HOLON_AGENT_ID` explicitly selects A, an absent, inactive, or failed A
does not select B in its place or create A on demand. Default requests report
that A is unavailable instead of reaching B. A healthy B can be addressed
explicitly. Restart preserves the explicit selection; first-agent onboarding
without an explicit selection is unchanged.

A startup queue compare-and-set rejected by a constraint, with its
transaction confirmed rolled back, is the only queue-failure class that keeps
the daemon manageable: the daemon accepts authorized status, readiness,
config reads, and shutdown on the existing management endpoints. Startup has
finished but `healthy` is false; authorized status and readiness include
`startup_queue_failure`. `daemon start` and `daemon restart` leave the daemon
running for management but return a blocked result with the same diagnostic
instead of reporting a successful launch or timing out and stopping it.
The daemon does not continue queue recovery or start queue consumers, and
business routes return unavailable. A failed queue
operation does not by itself prove which agent is affected and does not create
an Agent quarantine record. An uncertain write is never retried by this path.
External structural damage to the shared database — a missing `queue_entries`
relation, a missing required `queue_entries` column, or a corrupt database file —
is class A global infrastructure damage (#4976), not a degraded-management
scenario. After opening and migrating the runtime DB, pre-server storage
preparation checks for all required queue columns even when there is no resolved
default agent. These steps fail closed before any listener binds, matching
whole-database-unavailability (R2) fail-fast behavior. The degraded management
route never opens for this damage, and preparation does not report a deferred
success.

### Agent-local constructor isolation

Shared or startup-wide failures (class A) still fail startup closed. Transient
contention (class B) follows the existing bounded retry policy without creating
a quarantine. A persistent inconsistency (class C) may be isolated during cold
construction only when all three conditions hold:

1. The failure is proven to belong to the exact, still-current
   `(agent_id, identity_incarnation)`.
2. The failed operation was strictly read-only or is proven not to have
   committed (`DefinitelyNotCommitted`), with no queue, timer, or wait recovery
   changes to carry forward.
3. The failure is neither class A nor class B.

An unproven scope or write outcome does not qualify. This constructor rule does
not broaden isolation to the later bootstrap wait. Publication of previously
acknowledged state does not publish a partially built runtime. The configured
default agent has no startup exception: if isolated, the daemon logs a
`NoActiveDefaultAgent` warning during startup while healthy agents can still
serve. The live quarantine entry appears in the authenticated runtime
status under `activity.quarantined_agents`, not in startup validation
warnings. The zero-quarantine upgrade gate is unchanged; a healthy candidate
with any quarantined agents does not pass.

The host serializes cold activation for the same agent from reconciliation
through installation, separately from mutation ownership. The general
bootstrap-state inconsistency reason can carry an optional non-sensitive
`detail_code` from a fixed allowlist; it does not carry underlying error text
or evidence identifiers. This reason follows the existing explicit retry
contract: only `OperatorQuarantineRetry` can retry that incarnation, and the
quarantine clears only after that same incarnation bootstraps successfully.
Ordinary ingress, startup, and background activation do not retry it. Other
constructor reasons that already permit authorized on-demand ingress or
operator control to retry keep their 15-second hold and clear on successful
installation.

Admission uses current identity and live quarantine state. Neither the persisted
summary nor the projected status fields are admission inputs.
Authorized ingress can receive `503 agent_quarantined` without enqueue;
invalid, revoked, or mismatched callback credentials still receive `403`.
Unrelated callback delivery failures return a generic `500 callback_internal_error`,
not a capability rejection or quarantine signal.

`holon daemon quarantine` reads the bounded, private diagnostic file without
contacting the daemon or opening its database. The report names the boot and
distinguishes its current entries from a short history. It contains only
allowlisted metadata, never raw storage exceptions or request contents. Writers
use version 2 of `quarantine-summary.json`; readers accept versions 1 and 2.
Older readers reject version 2 as explicitly invalid. This makes the diagnostic
report unavailable; it does not change live quarantine state or admission.
The existing limits remain unchanged and excess entries are counted as omitted.
A missing or unreadable report is not evidence of a healthy agent.

Authenticated local control status projects `activity.quarantined_agents` and
its count from one bounded live snapshot; the count equals the returned list
length, and excess entries are counted separately. Entries are sorted by agent
ID and expose only the agent ID, stage, reason, and optional detail code. The
list and omission count default when absent in older responses. This projection
is not exposed on public or remote surfaces and does not change readiness or
the upgrade gate.

### Post-commit startup-recovery isolation

When a single agent commits a durable SQL transition during startup recovery
and then persistently fails post-commit derived-domain publication (after its
at-most-once in-place authoritative rebuild fails or cannot proceed due to an
exhausted rebuild budget), the host may isolate only that `(agent_id,
identity_incarnation)` with a distinct post-commit quarantine outcome
(`stage = startup_recovery`,
`reason = committed_publication_requires_preparation`). This outcome is
strictly separate from pre-commit `DefinitelyNotCommitted` isolation
(`dispatch_memory_missing_start`): it never masquerades as a rollback and never
relaxes the `DefinitelyNotCommitted` precondition for pre-commit claims.

Post-commit isolation is allowed only when all of the following are proven:

1. Commit certainty is `ConfirmedCommitted` and all committed queue, ACK, wait,
   notification, and task-recovery obligations remain preserved in durable
   authoritative storage and `KnownCommit` reconciliation.
2. Every failed derived domain belongs to the exact still-active
   `(agent_id, identity_incarnation)` with no cross-scope ACK, multi-scope
   group, identity/binding mismatch, or shared storage/system error.
3. The host completely fences the failed incarnation **before** the startup
   coordinator admits further candidates: the coordinator holds an admission
   gate while fencing runs in a host-owned task (never cancellable by the
   per-agent bootstrap wait timeout); no half-initialized instance stays
   published in the runtime registry; execution and mutation admission close;
   the runtime loop, background tasks, timers, child/command monitors,
   scheduling, wakes, and deliveries for that failed instance exit and join
   with proof; and the old `MutationOwner` epoch is permanently fenced so no
   writable handle or running orphan survives. If the per-agent bootstrap wait
   timeout expires before a post-commit isolation claim arrives, a host-owned
   observer still upgrades the timeout entry to
   `committed_publication_requires_preparation` and completes full fencing when
   bootstrap settles.

If any scope, commit-certainty, obligation-preservation, shared-storage, or
fencing check fails—whether during initial startup recovery, deferred recovery,
or explicit `OperatorQuarantineRetry`—the host does not silently drop an
existing quarantine entry or continue admitting work; it stops admitting new
work, drains in-flight runtimes, and propagates the hard failure (#4713).

Once isolated, healthy startup candidates and the configured default-agent
`NoActiveDefaultAgent` warning (both direct and deferred bootstrap-gate paths)
continue without requiring a daemon restart. Within the current process,
ordinary ingress, control, scheduler, wake, and background recovery entrypoints
(scoped by `(agent_id, identity_incarnation)`) cannot auto-activate, enqueue,
or hot-loop the quarantined incarnation; authorized delivery returns
`503 agent_quarantined` while preserving credential/auth rejection (`403`)
precedence. Only an explicit same-incarnation `OperatorQuarantineRetry` (with
optional `expected_incarnation` pinning on the control retry endpoint) may
attempt recovery by re-preparing from authoritative durable facts: full
bootstrap completion clears the quarantine, a repeated local failure keeps the
incarnation quarantined and fenced, and a wrong incarnation is rejected
(`agent_incarnation_mismatch`). Cold restart re-evaluates solely from
authoritative durable storage—never clearing or inheriting live quarantine from
a persisted diagnostic report. The zero-quarantine upgrade gate remains
unchanged (`quarantined_agent_count > 0` still blocks upgrade verification even
while healthy agents serve).

### Startup phase observations

Startup observations are diagnostic evidence, not admission or readiness state.
One `startup_id` correlates storage preparation, host construction, durable
reconciliation, candidate discovery, serial owner activation,
listener binding, router construction, and the existing healthy transition.
The internal pre-server-prepared marker carries this identifier across daemon
launch; legacy markers remain accepted, and the marker is removed before
runtime commands can inherit it.

Each phase emits a start and a finish with monotonic elapsed milliseconds and
an outcome (`ok`, `error`, or `incomplete` if unwound or cancelled). Errors are
classified by the failing phase; arbitrary error text, provider payloads, and
credentials are not added to these observations. Agent observations identify
the agent; constructor and runtime bootstrap observations also identify the
actual host generation. Bootstrap distinguishes onboarding, task/child recovery,
timers, wake hints, scheduler settlement, and retained claims.

The durable-reconciliation completion message describes only that phase.
Candidate discovery reports the queue/task/timer/wait/execution source counts,
the distinct candidate count, and duplicates removed across sources. Candidate
skips carry a reason. The final recovery summary reports completed, skipped,
failed, and still-pending candidates, including on early failure; it is not an
assertion that listeners are serving. `serving_ready` observes the existing
healthy transition, not a new requirement that every loaded runtime has
completed bootstrap (default activation alone still does not await bootstrap).

These observations do not add deadlines, parallel recovery, retries,
cancellation, earlier listeners, or new readiness guarantees. Characterization
tests gate real bootstrap subphases using test-only per-observation hooks,
without provider latency or production sleep switches.
Optional observation uses one await path for the underlying future; separate
observed/unobserved await branches can multiply large inline runtime future
frames and overflow otherwise unchanged callers' stacks.
The startup future is heap-pinned at its construction boundary so its
instrumentation does not inflate the long-lived run loop's inline state or poll
stack. This does not spawn another task or alter cancellation or completion.
The public `run()` entrypoint returns the original run future directly rather
than adding another inline async wrapper.

Non-stopped agents retain the normal task-kind recovery policy: supervised child
tasks may reattach, while process-local command tasks become
`interrupted(runtime_restarted)` and emit an idempotent terminal result. A
stopped owner is materialized only to converge residual active tasks through the
existing lifecycle-stop path; it must not reattach children or emit restart
re-entry messages. Unrelated unloaded agents remain lazy.

## Verification

Tests cover:

- durable reads of unloaded agents without map mutation;
- activation and shutdown linearization in both orders;
- execution ingress after admission closes;
- orphan `dequeued` recovery and idempotence;
- active-task owner discovery for unloaded named and default agents;
- timer-only owner discovery, including overdue catch-up fire and resolution
  of the waiting condition bound to the recovered timer;
- bootstrap completion before startup recovery returns;
- stopped-owner task convergence without child reattach or model re-entry;
- canonical or terminal ownership exclusions;
- read-only HTTP routes without activation;
- unloaded blocking task-output behavior.

## Non-goals

- Waking or preloading agents for read convenience.
- Requeueing every `dequeued` entry.
- Changing canonical activation settlement semantics.
- Accepting shutdown-window ingress under a new delivery protocol.
- Introducing a general service or plugin framework.

## Safe idle instance retirement

An eligible supervised ephemeral child may close its per-instance execution
admission and cooperatively exit while its identity and durable state remain
active. Every cloned execution handle must respect the closed gate. Retirement
joins owned tasks and the scheduler before removing the same registry generation;
a replacement cannot overlap it. New execution that loses this race retries host
activation after exit. Durable reads continue without activation. Retirement is
distinct from Stop, force unload, recovery after failure, and identity deletion.

See [subagent residency and reclamation](./subagent-residency-and-reclamation.md).
