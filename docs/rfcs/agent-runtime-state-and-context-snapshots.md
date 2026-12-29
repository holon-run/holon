---
title: "RFC: Agent Runtime State and Context Snapshots"
date: 2026-10-12
status: accepted
handle: rfc-agent-runtime-state-and-context-snapshots
issue:
  - 3478
---

# Agent Runtime State and Context Snapshots

## Summary

Holon represents each loaded agent's active business state and bounded recent
continuity window in an explicit in-memory publication root (`AgentSnapshot`),
owned by a single per-agent `MutationOwner`. Context construction, budget
reprojection, and steady-state scheduling read consistent snapshots from memory
without recurring database or filesystem reads.

Canonical SQLite tables are the single persistent source of truth. Persistence
commits authoritative state transitions, reconstructs `AgentSnapshot` on
bootstrap, and serves unloaded inspection and cold historical queries. The
in-memory root is a coherent loaded-state projection and cache over committed
canonical records; it has no independent mutation authority and is not gated on
parallel byte-digest or qualification shadow tables.

The contract rests on three rules:

1. Current core control facts (`AgentState`, `work`, `tasks`, `scheduling`,
   `episodes`, and lightweight `SchedulerObserverFacts`) of a loaded agent
   reside in memory on `AgentSnapshot`. Historical `InputEvidence` is acquired
   ([Versioned Key-Value Evidence Cache and Decoupled Control Residency](./versioned-kv-context-cache.md),
   `#6049`) via a single short `DEFERRED` SQLite selector cut on the isolated
   `preparation` reader pool + incarnation-scoped `VersionedEvidenceCache`
   (`CachedScopedEvidenceReader`), while context rendering and smaller-budget
   reprojection over an acquired `ContextSnapshot` perform zero SQLite or
   filesystem reads.
2. Transient runtime handles (provider clients, subprocesses, cancellation
   tokens, locks) and versioned external resource observations (`AGENTS.md`,
   plans, skills, configuration) stay outside serialized business state.
3. Mutations validate optimistic concurrency and execution fences against
   canonical persistence, commit atomically to SQLite, and only then publish the
   new `ArcSwap<AgentSnapshot>` from the committed delta. Uncommitted state
   never drives provider requests, acknowledgements, or observer views.

### SQLite-only upgrade boundary

Holon supports fresh SQLite installations and in-place schema upgrades of
existing SQLite databases. Automatic runtime import of retired legacy agent JSON
and JSONL ledger files, as well as the `storage_domains` cutover ledger and
filesystem layout probing, are retired: a data directory without a SQLite
database initializes a fresh empty SQLite database directly and ignores any
residual legacy JSON/JSONL files without reading, importing, modifying, or
deleting them. Upgrading a pre-retirement SQLite database validates cutover
completion purely inside SQLite (rejecting any incomplete or non-`db`
`storage_domains` row or unsealed legacy Episode continuity import seed) before
dropping `storage_domains`; an unreadable, corrupt, or failed-cutover SQLite
database fails closed and is never overwritten as a fresh installation.

An SQLite upgrade can retain rows for which no canonical Agent identity
exists. These rows do not authorize a new identity for the same ID. The
runtime skips them during recovery and rejects directed use and same-ID
registration without rewriting their ownership. An unbound capture is not
identity proof; a positive-incarnation claim without an identity is an
ownership inconsistency, not a basis for repair. Registration checks both
live and retained directly owned records in the identity creation
transaction. This does not change validation for a legitimate identity with
an empty continuity binding or the explicit recreation of a deleted Agent.

Schema migrations evolve canonical tables directly. Steady-state readers
consume canonical formats rather than carrying permanent per-migration payload
exceptions. Existing databases require a verified backup before upgrade unless
the entire upgrade meets the compatibility contract below.

### Upgrade backups and older binaries (#5900)

Each migration declares `backward_compatible` (default `false`). Set it to
`true` only for a reviewed, reversible addition that older binaries can
ignore while **both versions can still read and write shared data**, including after switching back and forth.
This guarantee must hold across the entire run of compatible migrations since
the last incompatible migration. Adding a table alone is not proof: a new writer
that changes the meaning of existing rows breaks compatibility.

Before any durable change, inspect the complete pending work, including
history reconciliation, not just the highest version. Skip the full copy and
validation scan only if every pending migration explicitly declares `true`
and recovery is supported. Mixed, unclassified, destructive, data-rewriting
or history-repair upgrades require one verified backup before the first
change. Backup failure stops the upgrade. Invalid histories are still errors.
Fresh and current databases retain their existing behavior.

An older binary cannot consult future source code. Introduce a single
`schema_migrations.backward_compatible` column (default `0`) in the first
new migration under this contract, not as a separate startup step. Existing
rows default to incompatible. From that migration onward, commit the flag
with the migration and its ledger entry. Do not rewrite published history
or maintain a separate backup flag. The bootstrap requires a backup because
pre-contract binaries cannot interpret the declaration.

For normal daemon, CLI and runner opens, a higher version triggers a compatibility
check rather than unconditional rejection. Require an exact, complete known
history and a contiguous newer suffix whose entries all explicitly record
integer `1`. Missing or invalid metadata, a gap, or any incompatible entry in that
suffix means refuse to open before mutation. On success, use the database
as is: do not reconcile, replay, truncate or renumber the ledger. Offline
repairs that require an exact version keep that restriction.

**Transition for v152 → v153 only.** Binaries predating the check still
reject higher versions. The original v152 binary rejects v153.
To return to it, stop all clients, exclude writers, verify a full backup,
check the exact
v152 history plus the sole v153 `queue_injection_requests` entry and table,
then remove only that entry in a transaction. Keep the table and its rows.
Re-upgrade with the updated migrator: reuse only a matching table, reject
conflicts, and revalidate hints against live queue and turn state. Preserve
compatible writes after upgrade; downgrade is not point-in-time restore.
This isolated example never applies to v154 or later. Never downgrade
automatically, strip arbitrary future records or bypass the full-range check.

Verify interruption and retry, original v152 reopen and re-upgrade with and
without intervening writes, and direct reopen across both compatible and
incompatible future versions. Compare time to serving and backup I/O on the
same populated fixture. Log the version range, strategy, reason and duration.

## Goals

- Give loaded-agent scheduling, context assembly, and observer views one coherent
  in-memory model of committed business facts.
- Make context selection, rendering, and smaller-budget reprojection pure
  computations over an immutable `ContextSnapshot`.
- Keep steady-state execution reads in memory while keeping cold historical
  lookups explicit, read-only, and bounded.
- Bound resident memory structurally by active sets, fixed-size rolling history
  windows, and bounded previews with cold body locators.

## Non-Goals

- A general-purpose in-memory database, graph store, or speculative multi-version
  history for every table.
- Allowing uncommitted in-memory state to authorize model calls or acknowledgements.
- Maintaining parallel persistent shadow tables of JSON byte digests or per-row
  writer qualification proofs to police canonical SQLite tables at read/startup time.
- Per-allocation or AST-node heap estimation accounting on production hot paths.

## Related Contracts

- [Scheduler–WorkItem Unified Execution Protocol](./scheduler-work-item-unified-execution-protocol.md)
- [Runtime Transition Commit Contract](./runtime-transition-commit-contract.md)
- [Runtime Host Activation Admission and Read Projections](./runtime-host-activation-admission-and-read-projections.md)
- [Runtime Object and Reference Model](./runtime-object-and-reference-model.md)
- [Runtime Ledger Sequences and Object Revisions](./runtime-ledger-sequences-and-revisions.md)
- [Provenance, Admission, and Authority](./default-trust-auth-and-control.md)
- [WorkItem Current Focus](./work-item-current-focus.md)
- [Context Candidate Budget Planner](./context-candidate-budget-planner.md)
- [Deterministic Projection Evaluation Phase 0](./projection-evaluation-phase-0.md)
- [Runtime SQLite Retention](./runtime-db-retention.md)
- [Read-Side Performance Attribution](./read-side-performance-attribution.md)
- [Versioned Key-Value Evidence Cache and Decoupled Control Residency](./versioned-kv-context-cache.md)

## Core Invariants

### 1. Single-writer ownership and incarnation fencing

Each loaded agent has one active `MutationOwner` that serializes state mutations
and snapshot publications. Every durable write and in-memory publication is
fenced by `(agent_id, identity_incarnation, owner_epoch)`:

- Replacing an owner or unloading an agent retires the old `owner_epoch`.
- Deleting and recreating an agent increments `identity_incarnation`; stale
  tasks, callbacks, or delayed writes from a prior incarnation are rejected.

### 2. Commit-before-publish

A mutation prepares a candidate against the pinned published `AgentSnapshot`,
commits canonical SQLite changes and typed `AuditEvent`s in one transaction, and
publishes the resulting `ArcSwap<AgentSnapshot>` from the committed domain delta
before returning acknowledgements or triggering dependent effects.

- Ambiguous or failed commits reconcile from canonical SQLite rows and command
  idempotency keys before reopening ordinary mutation admission.
- For external side-effect tools (`ExecCommand`, `ExecCommandBatch`, destructive
  operations), the runtime persists a `Pending` `ToolExecutionRecord` before
  spawning the external action and settles it in the result transaction so
  crash recovery never silently replays an unknown external side effect.

### 3. Lock-free Ready capture, fenced `InputEvidence` cuts, and explicit cold reads

Steady-state observer summaries and resident control domains (`AgentState`,
`work`, `tasks`, `scheduling`, `episodes`) load one coherent
`ArcSwap<AgentSnapshot>` plus compatible resource observations without acquiring
`MutationOwner` reservations:

```text
capture_context(state, resources, request, policy)
  -> Ready(ContextSnapshot)
   | NeedsPreparation(reason)
   | NotReady(reason)
```

- While a resident domain is active and coverage is missing (for example cold
  bootstrap, owner change, or explicit policy window expansion), scoped
  preparation loads canonical rows from the read-only `preparation` connection
  pool and installs an updated root under the owner boundary.
- **Single-layer `InputEvidence` read-cut contract (`#6049`,
  [RFC: Versioned Key-Value Evidence Cache and Decoupled Control Residency](./versioned-kv-context-cache.md))**:
  With `AgentSnapshot.input_evidence` (`ResidentInputEvidence`) retired across
  Stages 3–7 (retaining only lightweight `SchedulerObserverFacts` on
  `AgentSnapshot` for zero-SQL observer projections):
  1. **Pre-read publication capture**: The caller captures one `Ready`
     `AgentSnapshot` publication (`PublicationToken = (identity_incarnation, owner_epoch, generation)`
     plus expected `control_revision` and depended resident domain snapshots).
     New admission proceeds **only** in normal `Active` posture (`Updating`
     never consumes stale publications; `Deleting` admits no new work).
  2. **Single short `DEFERRED` transaction on `preparation_readers`**: After
     capturing `read_gen = evidence_cache.current_generation()` while
     `autocommit == true`, the reader validates `ContextScopeRead`, positive
     `identity_incarnation`, registry status, and `control_revision`, and
     verifies `(agent_id, identity_incarnation)` scope,
     `work_publication_revision` / `task_publication_revision`, existence, and
     `latest`/set/empty-set selection boundaries for every cross-domain `work` /
     `task` (or `episode` / `scheduling`) fact depended on (or re-selects them
     inside the same `tx`). Historical `InputEvidence` selectors and
     `VersionedEvidenceCache` hits still enforce `input_evidence_prune_tombstones`
     exclusion, full body version vectors, and live relational projections
     (`conversation_input_assignments` and `attempt_turn::for_load`), releasing
     the transaction strictly before any `.await`, model call, or filesystem I/O.
  3. **Post-read admissibility & deletion serialization**: After closing the
     read transaction, the caller re-verifies `MutationOwner` publication
     admissibility (`PublicationToken` / `owner_epoch` / deletion posture) to
     reject committed-but-unpublished transitions or owner changes, and
     serializes `Preview` return and irrevocable provider dispatch against
     concurrent agent or turn deletion.
  4. **Unrelated external queue appends, `#5947`, `#4976`, and `ExistingAdmissionInputProof`**:
     Concurrent external queue appends that do not advance `control_revision` or
     mutate depended domain state need not invalidate the read cut, provided
     unclaimed rows never enter admitted turn inputs, anchors, or history.
     Scheduler claims re-verify candidate, priority, queue status, binding, and
     mutual exclusion inside the write transaction (`BEGIN IMMEDIATE`), applying
     bounded re-selection only while unclaimed and settling already-claimed
     inputs idempotently under their original run without re-dispatch (`#5947`).
     Bootstrap construction continues eagerly validating mandatory current-scope
     roots so single-incarnation `ProviderRecoverySourceUnproven` and
     `StrictInputEvidenceReferenceMissing` isolate only the affected agent
     (`#4976`). Cleanup and `Deleting` writes continue minting
     `ExistingAdmissionInputProof` inside the original write transaction before
     writes rather than using ordinary read snapshots.
- Explicit cold queries (`MemoryGet`, `GetWorkItem` on archived history,
  paginated event/turn history) read canonical SQLite tables directly in
  read-only transactions without activating unloaded agents, mutating resident
  windows, or acquiring the global SQLite writer lock.
- Cold Context acquisition uses `holon-storage` for row selection over the
  transaction held by Runtime. This includes open WorkItems, the bounded
  non-open window, active continuations, active waits, external triggers, and
  active tasks. Runtime checks the agent scope, filters waits against their
  WorkItems, assembles the source closure, and owns publication. When publishing an
  Agent list entry, Runtime requests only the suspended WorkItem IDs from
  active continuations and only active triggers. This projection does not
  need to decode continuation bodies.

### 4. Lightweight pre-dispatch execution fencing

Capturing a readable `ContextSnapshot` does not by itself authorize execution.
Immediately before dispatching a provider request or external effect, the
runtime validates integer and control fences: current `identity_incarnation`,
`owner_epoch`, Stop/cancellation posture, active execution/attempt binding,
capability policy, and expected object `revision`s.

## State Model and Residency

### One logical state, two representations

```text
AgentStateStore (MutationOwner + ArcSwap<AgentSnapshot>)
  published: AgentSnapshot
    identity, posture, and control revisions
    active execution attempts, bindings, and queue posture
    active WorkItems, tasks, waits, timers, triggers, continuations
    working memory, episode anchors, and bounded recent evidence windows
  resources: RuntimeResources
    provider clients, subprocess handles, cancellation tokens, subscriptions
    shared workspace registry and versioned file/guidance/skill observations
  persistence: canonical SQLite repositories and transition writers
```

Immutable records inside `AgentSnapshot` are shared via `Arc<Record>`. Updating
one domain copies only changed records and affected index maps while reusing
unchanged sibling domains. `ContextSnapshot` retains only the selected `Arc`
records and observation references needed for the request, never pinning the
entire `AgentSnapshot` across network or tool waits.

### Residency classes and structural memory bounds

| Class | Examples | Residency and authority |
| --- | --- | --- |
| Current business facts | identity/control, execution bindings, nonterminal WorkItems, active tasks/waits/timers/triggers, pending input obligations | Resident on `AgentSnapshot` while loaded; reconstructed from canonical SQLite tables |
| Continuity working set | admitted operator anchor, recent turns/messages/briefs/tool summaries, selected episode previews | Episode anchors and bounded `SchedulerObserverFacts` (`<= 17` recent briefs + canonical work execution states) reside on `AgentSnapshot`; historical `InputEvidence` windows/closures use short `DEFERRED` SQLite selector cuts + host-wide `VersionedEvidenceCache` (`256 MiB` default, `#6049`) |
| Derived projections | readiness maps, by-ref indexes, token estimates | Rebuilt in memory from published facts; no durable authority |
| Transient resources | child handles, HTTP clients, locks, cancellation tokens | Managed by runtime lifecycle; never serialized as business state |
| Observed external resources | `AGENTS.md`, plan files, curated memory files, skills, config | Files/config remain canonical; memory holds epoch-tagged observations |
| Cold evidence and large bodies | archived turns/transcripts, full command stdout, large attachments | Stored in SQLite/files; resident records keep bounded previews + typed locators |

Resident memory is bounded structurally by active obligation counts, fixed
rolling window sizes, and preview truncation limits (`EVIDENCE_PREVIEW_LIMIT`).
Process-level RSS, allocator metrics, and writer lock latency provide runtime
observability.

### Dynamic resources and shared workspace context

Workspace entries and execution roots are published through one host-wide
in-memory registry updated on workspace writes. Per-agent file and instruction
observations (`AGENTS.md`, plan files, skills) carry an observation epoch and
refresh on `KnownWrite`, workspace changes, configuration reload, or
`ExplicitRefresh`; asynchronous refreshes revalidate their starting generation
so stale reads never overwrite newer invalidations.

## Context as a Deterministic State Projection

```text
ContextSnapshot = capture(AgentSnapshot, ResourceObservations, Request, Policy, Clock)
BuiltContext    = project(ContextSnapshot, TokenBudget)
ProviderInput   = render(BuiltContext, ProviderFormat)
```

The runtime retains the acquired snapshot and its resource guards.
`holon-context` projects the captured history, assembles the rendered prompt,
and builds the initial and continuation provider requests. Markdown attachment
selection calls the runtime's scoped reader for file access and resource
accounting.

- Projection preserves admitted input watermarks, required predecessor turns,
  execution ownership, provenance, and `authority_class` boundaries. A model
  summary or tool output never elevates untrusted content to operator authority.
- Reprojecting the same `ContextSnapshot` to a smaller token budget is pure and
  idempotent: it never re-consumes queued messages or performs storage I/O, and
  fails explicitly if mandatory continuity cannot fit.
- Prompt and cache-scope fingerprints are computed locally by streaming rendered
  sections for diagnostics and prefix-cache observability; they are never stored
  as database admission gates.

## Startup, Recovery, Unload, and Retention

- **Bootstrap and recovery**: Startup validates migrations, resolves unfinished
  durable obligations (such as `Pending` external `ToolExecutionRecord`s marked
  `Interrupted` with `external_outcome_unknown`), and loads current canonical
  facts plus bounded recent windows before opening execution admission.
- **Unload**: Unloading closes mutation admission, drains in-flight commits, and
  drops the `AgentSnapshot` root without deleting durable agent history. Cold
  list/status/history inspection of unloaded agents does not wake them.
- **Retention**: Space reclamation and turn/evidence deletion act as coordinated
  canonical writers that advance or invalidate resident windows so pruned
  records are not served as available to new captures.

Scheduling keeps positive membership on the canonical Timer, TimerWake, and
ExternalTrigger rows, scoped to the owning identity incarnation and publication
revision. A bodyless tombstone prevents reuse of a pruned key, even by a later
incarnation. `scheduling_domain_current` retains the per-scope publication
revision and coverage; historical manifests and alias rows are upgrade evidence,
not inputs to online reads, writes, or startup recovery.

An unloaded agent's full Summary derives its finite view in one read
transaction, including on the first read. Before initial Scheduling coverage
it uses the same sealed, ownership-qualified discovery as bootstrap; once
published, the acknowledged membership still bounds discovery. Task and Work
selectors are evaluated against that same snapshot. None of these temporary
views establishes durable coverage, observer indexes or versions. Those
belong to registering writers and admitted bootstrap, not to readers. A
missing State still requires a complete empty-domain proof. Concurrent readers
share no derived state and discard results on publication invalidation.

Tasks and result settlements keep membership on their canonical rows, scoped
to the owning identity incarnation. Task publication revision and bounded
coverage remain per scope. The v131 migration reads legacy Task shadow tables
once; steady-state access and startup recovery do not depend on them.

An authorized Task Output or accepted TaskResult read may follow exact
canonical relationships to historical source rows that have no canonical
InputEvidence publication or frozen version. This recall is read-only and
never qualifies those rows for general InputEvidence access. Prune evidence
wins over recall. A verified sealed source gap makes Output unavailable for
that scope, not an observed empty window.

After Message evidence is published, the shared writer accepts only an exact
replay of its canonical head and payload. Publishing a new Task status requires
a new Message ID and its own evidence acknowledgment.

Storage reads and writes Dispatch Memory checkpoints on the caller's SQLite
view. Runtime validates the original Turn, Work writes, and Episode Memory
receipt before committing the checkpoint with its business effects.

Domain computes the post-dispatch Episode Memory plan from supplied State, Turn
binding, snapshots, timestamp, and IDs. Storage reads and inserts immutable
Episode anchors and result rows on the caller's SQLite view. Runtime validates
the command, original Turn and receipt, then coordinates the State, Audit,
index and checkpoint changes in the original transaction.

## Consolidating the v130–v133 ownership handoff

The published ledger and transaction boundaries remain intact. A single
upgrade can reuse InputEvidence proofs across those boundaries while the
legacy tables are immutable. Reuse requires the same agent, incarnation and
seed. The runtime keeps only completion flags and phase seal results for up
to 4,096 scopes. Other scopes use the standalone checks. A commit by another
connection invalidates this state, and reopening always starts without it.

- v130 installs the three ownership checks together before backfill. It
  hashes ordered eligibility rows and execution observations incrementally,
  preserving both historical Attempt proof formats. A completed current or
  cold scan can be skipped later. An incomplete scan retains its repair path.
- v131 preserves Task and transcript relations. It validates each checkpoint
  and inventory before binding any fixed members. The latest explicit
  present proof takes precedence over the fixed inventory.
- v132 repairs mutable queues in pages of 64, reading one Message body at a
  time. When v133 is pending it also applies the v133 member and canonical
  body checks to unresolved legacy records before writing a degradation.
  Successful reclaims receive the final recovery audit directly. Queue
  exclusions, real prunes and generation boundaries still apply.
- An upgrade starting at v132 runs standalone v133 reclaim. Shadow retirement
  still commits atomically with the remaining reclaim work and v133 ledger
  entry. A failed retirement can be retried from the last committed version.

These bounds cover application-side candidate collections. Individual JSON
records and checkpoints, SQLite index construction, temporary sorts and the
transaction journal still consume resources. Backup verification is unchanged.

## Retired Over-Defense Mechanisms

To keep upgrades, offline repairs, and steady-state writes simple and resilient,
the following transitional mechanisms from the initial `#3793` rollout have been
retired (`#4706` / `#4709` / `#4828`):

1. **Per-record qualification and JSON byte-digest shadow tables (`ProjectionChanged` quarantine)**:
   Canonical SQLite tables (`messages`, `turn_records`, `briefs`, `work_items`,
   `tasks`, `timers`, `external_triggers`, `audit_events`) are authoritative on
   their own (`v133` physically dropped the 50 shadow objects and `v134` retired
   `storage_domains`). Read, bootstrap, and repair paths do not recompute
   SHA-256 digests over raw `payload_json` against shadow tables or quarantine
   agents with `ProjectionChanged` when canonical columns or JSON fields evolve.
   Concurrent domain version mismatches (`CanonicalChanged`) reload canonical
   state and retry rather than failing as non-retryable fatal errors.
2. **Read-preparation fallback onto the global SQLite writer**:
   Window hydration and cold historical reads stay strictly read-only and never
   acquire the writer lock to stamp birth cursors or qualification ACKs.
3. **Hot-path heap estimation ledgers and duplicate admission tickets**:
   Per-clone `ResourceReadMaterial` / `BudgetViewGuard` charging, SQLite
   `json_tree` node counting inside write transactions, and in-memory
   `PendingAdmissionTicket` state machines have been removed in favor of
   structural window bounds and canonical `queue_entries` persistence.
4. **Read-path historical fingerprint carve-outs**:
   Readers consume current canonical schemas directly; per-migration digest
   exceptions and `refreeze` migration scaffolding have been retired alongside
   the shadow tables.
