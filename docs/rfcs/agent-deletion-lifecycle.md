---
title: RFC: Agent Deletion Lifecycle
date: 2026-07-24
status: draft
---

# RFC: Agent Deletion Lifecycle

## Summary

Holon separates reversible execution control from irreversible identity
deletion:

- `stop` / `start` change `AgentStatus` and remain reversible;
- `delete` transitions identity `Active -> Deleting -> Deleted`;
- `purge` is a future evidence-erasure contract and is not part of delete.

Deletion is normally an authenticated operator control-plane operation. A
parent-supervised task may also persist an explicit lifecycle disposition that
admits deletion when its one-shot child becomes terminal. Both paths create the
same durable, idempotent deletion job before cleanup begins.

The same operation repairs legacy terminal private children that were archived
without a deletion job. A repair job records `mode=cleanup_repair`, keeps the
identity `Deleted`, and starts at `Quiesce`; normal jobs record `mode=delete`
and retain the `Active -> Deleting` fence.

## Phase 0–1 Contract

Agent identity is canonical in `agent_identities.payload_json`, with projected
columns for queries. Legacy `archived` identity payloads decode as `Deleted`;
the historical SQLite `archived_at` column remains a compatibility projection
for the Rust `deleted_at` field.

Database upgrade also canonicalizes every legacy `archived` identity to
`deleted` and retires its identity reservation in the same transaction,
including tombstones without a completed deletion job. Verification remains
alias-aware during compatibility reads, so historical spelling cannot disable
observer-sync capabilities before the idempotent reconcile completes.

The deletion transaction verifies the current identity revision and then:

1. rejects the configured default agent and identities that are neither public
   self-owned agents nor private parent-supervised child agents;
2. returns an existing deletion job for repeated requests;
3. for `Active`, atomically changes identity status to `Deleting` and inserts a
   normal job starting at `Fence`;
4. for `Deleting` without a job, inserts a recovery job starting at `Fence`
   without changing identity revision again;
5. for `Deleted` without a job, inserts a `cleanup_repair` job starting at
   `Quiesce` without reopening the identity;
6. replaces a legacy completed `delete` job once with `cleanup_repair`, because
   completion under the older contract is not evidence that shared index and
   outbox cleanup ran. A completed repair job is returned idempotently.

`AgentDeletionJob.mode` is backward-compatible: old payloads without the field
decode as `delete`. A `cleanup_repair` job is valid only while the canonical
identity remains `Deleted`; it never synthesizes `Deleted -> Deleting`.
Concurrent requests are serialized by the identity revision and the unique
per-agent deletion-job row. Existing actionable jobs are returned before
revision validation so retries carrying the original admission revision remain
idempotent; revision validation fences only job creation or replacement.

After the fence commits, runtime bootstrap, ingress, wake, prompt, enqueue, and
control paths must not return or create a runnable runtime for that identity.
Destructive deletion unloads an already loaded runtime at admission. Safe cleanup
(`DeleteAgent` and CLI/HTTP safe cleanup with `expected_incarnation`) is decoupled
from supervision (#5526): it verifies caller capability or control-plane auth
independently of supervision, shares one runtime target judgment and read-only
preflight (`dry_run` / `cleanup-preflight`), closes execution admission, and
cooperatively joins the retiring instance before resource removal. A cross-entry
replay follows the already admitted job's policy; an operator replay of safe
cleanup must not force-abort that instance. Automatic terminal disposition,
legacy residue scanning, and cascade deletion remain unchanged and still require
resolved canonical supervision.

## Supervised Child Terminal Disposition

The task recovery contract persists an `AgentLifecycleDisposition`:

- legacy and current `ChildAgentTask` records default to
  `delete_on_terminal`;
- `ActorInvocation` records created by `InvokeAgent`, including
  `InvokeAgent(new_subagent)`, default to `retain`.

Terminal deletion admission is allowed only when the target resolves to the
canonical `Child + Private + ParentSupervised + Ephemeral` shape, its lifecycle
is `supervision_attached`, and its lineage, supervisor, and delegated task all
match the terminal parent task. Agent names and legacy name prefixes are not
admission evidence.

For `delete_on_terminal`, the terminal task/result settlement, the
`Active -> Deleting` identity fence, and deletion-job creation commit in one
runtime-database transaction. The parent then wakes the deletion coordinator;
a crash or wake failure after commit cannot lose the durable job. Replayed
terminal notifications return the existing job, including a completed job,
and never promote normal terminal cleanup to `cleanup_repair`.

For `retain`, task completion does not create or wake a deletion job. The child
identity remains available for another invocation, including after runtime
restart. This preserves the reusable `InvokeAgent(new_subagent)` contract.

Normal supervised terminal cleanup never uses the archive-only compatibility
path. Repairing already-deleted legacy residue remains an explicit operator or
maintenance admission and is outside terminal-task cleanup.

## Legacy Residue Maintenance Scan

The daemon deletion coordinator also owns a bounded maintenance scan for
upgrade residue. The scanner walks identities in stable `agent_id` order with
a durable keyset cursor stored in runtime metadata. Each pass reads at most one
bounded batch, advances the cursor even when a candidate is ambiguous, and
yields before continuing. Reopening the runtime resumes after the persisted
cursor; reaching the end clears it so a later safety sweep starts a new cycle.

Continuation batches use a separate deadline, with at least 200ms of idle time
after each batch. They do not reset the coordinator's 60-second safety sweep:
cleanup observations, reminder discovery, trash scans, and idle retirement must
not run once per residue batch. Deletion admission wakes and persisted retry
deadlines remain independent of this maintenance pacing.
Jobs admitted by a continuation batch notify the deletion coordinator immediately;
they do not wait for the next safety sweep.

The scanner may create a job only for these proven shapes:

1. an `Active` private parent-supervised ephemeral child whose resolved
   canonical lineage, supervision, durability, lifecycle attachment, and
   terminal one-shot child task all agree; this creates the normal `delete`
   generation through the same terminal-child admission used by live task
   settlement;
2. a `Deleted` identity without a job; this creates `cleanup_repair`;
3. a `Deleted` identity whose completed legacy job has `mode=delete`; this
   replaces that old generation once with `cleanup_repair`, because legacy
   completion is not proof that current outbox and shared-index phases ran.

Existing `Pending`, `Running`, `RetryableFailed`, or `NeedsAttention` jobs
remain coordinator owned and are never duplicated. A completed
`cleanup_repair` generation is terminal and is not replaced on every scan.

Missing or conflicting relations, task ownership, task kind, or lifecycle
evidence never authorize deletion. The scanner emits a structured
`legacy_deletion_repair_ambiguous` audit event keyed by the identity
incarnation, revision, reason code, and observed facts, so unchanged ambiguity
deduplicates across repeated scans. Names such as `tmp_child_*` are never
evidence. Terminal `ActorInvocation` tasks with `retain`, including reusable
`InvokeAgent(new_subagent)` children, remain active.

## Workspace handoff without occupancy

This is the #5839 target for #5843. It replaces the global candidate scan,
occupancy-based association and release requirements in the older Workspace
procedures below. Preserve their historical formats and scoped recovery
receipts; do not make those procedures prerequisites for new handoffs.
See [usage and access](./workspace-execution-root-registry.md#usage-and-access).

Stop (#5836) persists the scheduling fence independently of occupancy and
requests interruption. Report unconfirmed exits separately. A stopped
schedule, cleared binding or missing directory is never proof of exit.

For deletion, start from the original job and target incarnation. Resolve
current bindings, effective workspace grants (even without a selection),
task and execution references, and owned or already handed-off resources by
target. Verify every effective access path. A missing lookup is not proof of
no grants. An unrelated malformed historical row must not fail the job.

Do not scan root or occupancy history or build a reverse index to erase a
name from `authorized_agent_ids`. A list-only match may remain after handoff;
it cannot associate a resource with the job or give a successor access.
Check registrar and incarnation evidence separately. A name alone cannot
transfer ownership or disposal rights. Retain resources when ownership is
unclear. If an effective authority source cannot be checked by target, stop
at the revocation boundary rather than treating an incomplete lookup as
success.

1. Fence admissions and verify settlement. If exit, revocation or protection
   against same-ID inheritance cannot be established, park the original job
   in `needs_attention` with the missing evidence. Do not revoke a peer.
2. In the existing handoff transaction revoke only the target's authority,
   record unresolved resources as retained, audit and commit the handoff
   marker last. A stale occupancy is neither an entitlement nor a veto.
   Record ambiguity without choosing a checkout by path, granting removal
   rights or scheduling automatic disposal. Failed recording rolls back
   revocation and the marker together.
3. Complete the remaining identity phases normally. Distinguish identity
   completion, retained resources, registry archival and proven physical
   removal. Only the separate disposal path can report physical removal.
   A leftover resource never reopens a completed identity.

For existing stops, inspect one `deletion_id` read-only first. Recheck that
job, incarnation, policy, phase and evidence on explicit resume. Reuse an
existing handoff only after checking revocation; repeated resume or restart
must not duplicate receipts, resources or audit events. A job blocked solely
by old occupancy may proceed if these checks pass. Missing worktrees need
not be archived to finish revocation. Keep incompatible unversioned jobs on
their explicit migration path; never silently change policy. An upgrade or
recheck does not enqueue bulk retries, invoke Git removal or clear a pending
removal intent.

## Coordinator Ownership and Retry

One daemon-owned coordinator is the only normal executor of deletion jobs.
Deletion admission emits a coalesced wake; it never starts a detached full
sweep. The coordinator processes a bounded batch, yields between full batches,
and then checks for newly admitted work again.

Persisted status has one owner interpretation:

- `Pending` is eligible for the coordinator;
- `Running` is owned by the live process-local coordinator and is excluded from
  ordinary due queries;
- `RetryableFailed` is eligible only when `next_attempt_at` is absent for
  legacy compatibility or has elapsed;
- `NeedsAttention` is terminal and never scheduled again: the failure class says
  another attempt cannot make progress;
- `Completed` is terminal.

At daemon startup, before ordinary draining begins, persisted `Running` jobs
are atomically reset to due `RetryableFailed` jobs. Recovery preserves phase,
attempt count, and last error; normal sweeps never infer that a `Running` job
is stale.

Transient phase failure persists a capped exponential retry deadline with
deterministic per-job jitter. The coordinator wakes for the earliest deadline
or a periodic safety sweep. This bounds lock-error amplification while keeping
retry state crash-recoverable.

Only explicitly retryable failures take that path. The layer that detects a
data-condition invariant marks the error with a shared typed class, and the job
state machine reads that class instead of matching error text. Marked failures
settle in `NeedsAttention` on the first attempt with `failure_kind =
terminal_invariant`; a retryable failure that reaches
`DELETION_MAX_ATTEMPTS` also settles there with `failure_kind =
retry_budget_exhausted`. Both leave `next_attempt_at` empty and keep
`last_error` to one actionable layer plus the root cause, without repeating a
context that nested assertion layers already added.

The following legacy Workspace procedures describe pre-#5843 evidence and
explicit historical repair, not live usage or authority after cutover.

For unversioned jobs, dirty, foreign, or shared worktrees and a workspace root held by another agent
carry the same marker: the Workspace phase cannot clear them by retrying, so
they settle in `NeedsAttention` too. A failed `git worktree remove` stays
retryable because it can be a transient lock.

The control-plane `quarantine_worktree` decision names one exact execution
root. It can resume a Workspace ownership stop, including cleanup repair on
a Deleted identity, or resolve residue of an already completed deletion.
Only the fenced holder's inactive references can be released. An unowned
registration or a checkout mismatch is tombstoned, never removed from Git
or disk; a matching live checkout with just a stale occupancy remains
registered for normal verified removal. Other holders block tombstoning,
not the release of a single deleted holder's stale occupancy. Compare the
linked Git directory and checkout generation, not ordinary HEAD advances.
Missing inspection evidence is not a mismatch; independently established
legacy or unowned registrations can still be quarantined with the inspection
failure recorded. Record the decision, principal, job,
root, time and checkout evidence in the same transaction. No agent tool,
automatic timeout or inference from caller declarations grants this decision.

Quarantine requires a durable relation: registration by the fenced agent,
authorization, or a matching holder/workspace/root occupancy acquired in the
current incarnation at or after registration and by job creation. For a
stopped job the occupancy must still be held or have been released no earlier
than job creation. Being enumerated for cleanup is not sufficient.

### Resume one Workspace stop without reclaiming a registration

Read deletion status for the exact incarnation and deletion ID. Check the
registered roots, active projections, tasks, occupancy history, path and
`git -C <workspace> worktree list --porcelain` without changing them. For
an unloaded, settled `Deleting` incarnation stopped in `Workspace` with
`NeedsAttention / terminal_invariant / ownership_resolution`, the operator
can request:

```sh
holon agent delete <agent> --resolve resume-workspace --expected-incarnation <n> \
  --deletion-id <job> --execution-root-id <root>
```

Only the sole remaining linked worktree selected by the original job qualifies.
It must have no registrant, authorization, outstanding removal intent, live
reference, occupancy or reuse conflict. A released record must match holder,
workspace and root, with incarnation creation ≤ acquisition < registration
creation ≤ job creation ≤ release ≤ stop. This explains the ownership block;
it grants no ownership. Both filesystem absence and a fresh successful Git
inventory omitting the checkout are required. Neither proves the original
repository instance. Missing or conflicting evidence, a failed check or an
ambiguous selection returns `409` with read-only checks, not a repair.

The server records the operator, decision and evidence with the pending job.
The worker rechecks before advancing Workspace, retaining the registration
without changing Git, the directory or any branch. A change invalidates the
decision and parks the job again. The receipt in `workspace_resume` survives
restart; identical retries return that decision, never another exemption.
Later phases and retention policy still apply. Read status to confirm the
outcome. No automatic retry of historical stops or workspace reconcile is
triggered; completed deletions and cleanup repairs cannot take new decisions.

### Workspace Root Registration Conflicts and Retained-Resource Recovery (#5574)

Shared Workspace handoff (`handoff::transfer`) applies to every deletion mode
(normal operator delete, `parent_cleanup`, terminal child delete, and explicit
force delete) without requiring callers to switch to force delete:

1. **Option A evidence-first evaluation**: keep candidate discovery complete
   across all `execution_root_entries` and `workspace_occupancies` rows before
   deciding whether to block. Evaluate association across column ID and payload
   ID (including transitive cross-references), registrar and incarnation,
   `authorized_agent_ids`, active workspace projections, occupancies, worktree
   session paths, and the candidate set.
2. **Proven unrelated vs associated/unclear**:
   - An inconsistent row (`removed_at` column/payload presence mismatch in
     either direction, or `execution_root_id` column/payload mismatch) that is
     decodable and positively proven to belong to another owner or retired
     earlier incarnation is skipped and left untouched in the database.
   - Any inconsistent row that is associated with the deleting target, cannot
     be proven unrelated (including unowned anomalous rows), or has undecodable
     JSON payload rolls back the entire handoff transaction with zero partial
     transfer. It is never guessed-fixed or downgraded to `registration_missing`;
     genuinely absent registrations keep the existing `registration_missing`
     contract.
3. **Structured terminal-invariant parking**: deterministic registration and
   occupancy invariants in `handoff.rs` are marked with
   `mark_ownership_unresolved` / `mark_workspace_conflict`, keeping storage
   write callbacks and the deletion state machine aligned. The job parks on the
   first attempt in `needs_attention / terminal_invariant / ownership_resolution`
   with `next_attempt_at = None` so restarts never auto-retry it. Transient DB
   and I/O failures keep normal exponential backoff. Pre-upgrade retrying jobs
   re-evaluate on their next scheduled run; already-parked jobs are never
   reopened automatically.
4. **Consistent triage & diagnostics**: `holon daemon status` reports
   `deletions needing attention` from `needs_attention` jobs only, matching
   `GET /api/control/agent-deletions?status=needs_attention` and per-agent
   `delete-status`. Parked conflict jobs expose `workspace_conflict`
   (`conflict_type`, obtainable `execution_root_id`, optional
   `payload_execution_root_id`, and `next_step`) without raw payload bytes.
5. **Audited retained-resource recovery (`retain_conflicting_root`)**:
   existing `quarantine_worktree` and `resume_workspace` ownership checks are
   never relaxed. For decodable registration conflicts where all remaining
   resources can be safely handed off, the operator can isolate the conflicting
   row untouched (no rewrite to `execution_root_entries`, no Git or disk
   mutation) and release only proven stopped-target references:

```sh
# 1. Inspect the parked job and workspace registrations read-only
holon agent deletions
holon agent status <agent>
holon workspace reconcile

# 2. Isolate the conflicting registration as a retained resource and resume the original job
holon agent delete <agent> --resolve retain-conflicting-root \
  --expected-incarnation <n> --deletion-id <job> --execution-root-id <root>

# 3. Inspect retained external resources after completion
holon agent deletions --resources --deletion-id <job> --incarnation <n>
```

   The decision records an audited `workspace_conflict_resolution` digest
   receipt and `agent_deletion_conflict_root_retained` audit event, marks the
   isolated root `status = 'retained'`, `reason = 'registration_conflict_retained'`
   (non-retryable) in `deletion_resources`, leaves other holders unaffected, and
   is idempotent on identical replays. When separation cannot be proven safe
   (for example undecodable payloads, unproven occupancy incarnations, or
   additional unresolved conflicts), `retain_conflicting_root` returns `409`
   keeping the job parked with explicit missing evidence, read-only checks, and
   re-verification steps for the original job—never suggesting direct DB edits,
   abandoning as a fix, or force-deleting to bypass.

### Workspace Occupancy `released_at` Compatibility and Per-Job Re-Verification (#5597)

Historical releases wrote `workspace_occupancies.released_at` with
`DateTime::<Utc>::to_rfc3339()` (full nanosecond precision with `+00:00`) from
`projection_recovery` and `workspace_reconciliation`, whereas `evidence` and
`worktree_resolution` write `codec::timestamp` (millisecond precision with `Z`).

1. **Canonical writes**: `projection_recovery` and `workspace_reconciliation`
   now write `workspace_occupancies.released_at` using `codec::timestamp`
   (canonical millisecond `Z` projection). Historical rows are not bulk-rewritten.
2. **Shared `released_at` validation (`handoff` and `workspace_resume`)**:
   both sides validate `workspace_occupancies.released_at` with one shared rule:
   - `(None, None)` is consistent; single-sided `NULL` is rejected.
   - `(Some(payload_ts), Some(col))` is consistent iff `col == codec::timestamp(payload_ts)`
     (canonical millisecond `Z` projection) **or** `col == payload_ts.to_rfc3339()`
     (the legacy writer's exact full-precision UTC representation of the same
     instant). Arbitrary millisecond truncation, same-millisecond
     different-nanosecond values, non-UTC offsets, and malformed timestamps are
     rejected.
3. **Historical time boundary and true conflicts**:
   - Consistent historical occupancies with `released_at < job.created_at`
     remain retained as evidence, do not block handoff merely because of legacy
     `+00:00` formatting, and do not add healthy `deletion_resources` cleanup
     targets. Occupancies with `released_at >= job.created_at` or active
     occupancies (`released_at IS NULL`) keep their original candidate,
     incarnation (`acquired_at >= identity.created_at`), holder, occupancy ID,
     execution root, and `acquired_at` checks.
   - Genuine occupancy mismatches continue to fail closed on the first attempt
     with `workspace_occupancy_conflict` in
     `needs_attention / terminal_invariant / ownership_resolution`,
     `next_attempt_at = None`, zero partial handoff, and sanitized read-only
     diagnostics; transient DB/IO failures keep exponential backoff.
4. **Explicit per-job re-verification (`reverify_workspace`)**:
   Upgrading the daemon never auto-reopens `needs_attention` jobs. For jobs
   parked at `Workspace` due to the legacy `released_at` format guard, operators
   use the existing deletion decision entrypoint without inventing a worktree
   and without relaxing `resume-workspace`, `retain-conflicting-root`, or adding
   unconditional retries:
   - **Narrow eligibility**: accepts only incomplete `Deleting` jobs parked at
     `Workspace` in either:
     1. the legacy `RetryBudgetExhausted / AbandonDecision` occupancy sample
        class (`last_error` recording `inconsistent workspace occupancy`), or
     2. `TerminalInvariant / OwnershipResolution` explicitly marked with
        `workspace_conflict.conflict_type == "workspace_occupancy_conflict"`.
     Unrelated parked jobs (including `#5450`/`#5453` worktree stops, root
     registration conflicts, or other phases) are rejected with `409`.
   - **Evidence reconstruction & full preflight**: inside one transaction (after
     confirming runtime absence, original `Deleting` incarnation, versioned
     `deletion_handoffs` not yet handed off, settlement proof, and execution
     quiescence), `reverify_workspace` runs full new-rule `plan_handoff_tx`
     preflight with zero exemptions and requires positively reconstructing at
     least one legacy full-precision UTC `released_at` row from persisted
     `workspace_occupancies` — never matching `last_error` alone.
   - **Receipt, non-skipping, budget preservation, and worker re-check**:
     records an idempotent `workspace_reverify` digest receipt and
     `agent_deletion_workspace_reverified` audit event, transitions the original
     job to `Pending` **without skipping `Workspace` and without resetting
     `attempts`**, and re-verifies the live evidence digest in `handoff::transfer`
     before mutating any row. Identical replays (including concurrent or
     post-completion replays for the same incarnation/deletion ID) return the
     existing job without duplicate side effects; mismatched job/incarnation,
     missing evidence, or other conflicts return `409` leaving state unchanged;
     evidence drift before worker execution invalidates the receipt and safely
     re-parks the job in `needs_attention / terminal_invariant / ownership_resolution`
     (`workspace_reverify_evidence_changed`), after which the operator may
     inspect the drifted evidence read-only and re-submit `reverify_workspace`
     to run full preflight and legacy reconstruction again against a fresh digest.

#### Post-Upgrade Per-Job Inspection, Re-Verification, and Verification Steps

Do not edit SQLite directly, run bulk startup unparking, abandon as a fix, or
force-delete to bypass. Handle each parked job individually:

```sh
# 1. Inspect parked jobs and confirm phase=Workspace, deletion_id, and incarnation read-only
holon agent deletions
holon agent deletions --deletion-id <deletion_id> --json
holon agent status <agent_id> --json

# 2. Explicitly re-verify one eligible original job (reuses identity, expected incarnation, deletion ID)
holon agent delete <agent_id> --resolve reverify-workspace \
  --expected-incarnation <n> --deletion-id <deletion_id>

# 3. Confirm completion on the original deletion_id and verify no unexpected parked jobs remain
holon agent deletions --deletion-id <deletion_id> --json
holon agent deletions
```

HTTP equivalent (operator control-plane auth):

```sh
curl -sS "$HOLON_URL/api/control/agent-deletions?status=needs_attention"
curl -sS "$HOLON_URL/api/control/agents/<agent_id>/delete-status"
curl -sS -X POST "$HOLON_URL/api/control/agents/<agent_id>/deletion/resolve" \
  -H 'Content-Type: application/json' \
  -d '{"decision":{"reverify_workspace":{"incarnation":<n>,"deletion_id":"<deletion_id>"}}}'
curl -sS "$HOLON_URL/api/control/agent-deletions/<deletion_id>"
```

### Unversioned Workspace Missing-Worktree Reconciliation and Original-Job Recovery (#5785)

Legacy unversioned normal deletion jobs (`mode = delete`, no `deletion_handoffs`
row) execute `process_relatable_worktree` in `Workspace`. When a managed
`RuntimeCreated` worktree owned by the deleting incarnation disappears from disk
and Git without a verified `removal_intent`, `process_relatable_worktree` fails
closed and parks the job in
`Deleting / Workspace / needs_attention / terminal_invariant / ownership_resolution`.
That registration is neither a `#5450` unowned root (`resume_workspace`) nor a
`quarantine_worktree` mismatch, and unversioned jobs do not have a v1→v2
`deletion_handoffs` policy to migrate.

1. **Read-only diagnostics and list posture**:
   - New stops attach `workspace_conflict` (`conflict_type = "unversioned_missing_worktree"`)
     naming the exact `execution_root_id`, `workspace_id`, and read-only
     verification / recovery steps.
   - Historical parked records without `workspace_conflict` reconstruct the
     candidate registration read-only from durable `execution_root_entries` and
     `workspace_entries` relations without writes or wakes; multiple ambiguous
     candidates never guess an `execution_root_id`.
   - `Deleting` identities never emit the administrative `start` lifecycle hint
     in agent lists or status projections.
2. **Explicit workspace reconciliation (`#5080`) with settled `Deleting` holders**:
   - When the only remaining reference on a double-absent managed worktree is
     the passive `agent_states` projection/session of its unloaded, settled,
     unversioned `Deleting` owner parked at the matching `Workspace` stop,
     read-only `holon workspace reconcile <workspace>` reports `eligible`
     without writes or wakes, and `--apply` rechecks live runtime absence,
     settlement, double-absence, and no other references before detaching that
     passive projection and archiving the registration without reopening the
     deletion job.
   - Any active reference, nonterminal task, other holder, loaded runtime,
     unsettled execution, or reappeared path remains `referenced` / `present` /
     `uncertain`.
3. **Explicit per-job recovery via `reverify_workspace` (both orderings)**:
   - Reuses `POST /api/control/agents/{agent_id}/deletion/resolve` with
     `reverify_workspace` (`incarnation`, `deletion_id`) — no new public
     decision or schema migration, no guessed `deletion_handoffs` policy, no
     fabricated `removal_intent`, no Git/disk mutation, and no queue deletion.
   - Restricted strictly to the original `Deleting` incarnation, original
     incomplete normal unversioned `Delete` job parked at `Workspace /
     needs_attention / terminal_invariant / ownership_resolution` on the
     missing-worktree stop (or an invalidated unversioned
     `workspace_reverify_evidence_changed` re-park), with unloaded runtime and
     complete execution settlement & quiescence proofs.
   - Reuses `#5080` repository identity (`generation` + `git_common_dir`),
     filesystem + fresh Git inventory double-absence, registration consistency,
     no-conflict, and holder/ownership rules across both orderings:
     1. **Already safely archived by reconciliation** (`removed_at >= job.created_at`):
        confirms double-absence and zero live references, records the audited
        `workspace_reverify` receipt, and resumes the original job at
        `Workspace`.
     2. **Registration still present** (`removed_at IS NULL`): confirms
        double-absence, no foreign references/tasks/occupancies, and passive
        self-projection match; records the audited receipt, and during worker
        `Workspace` execution re-verifies live evidence under the per-root
        cleanup lease, detaches the target's passive projection, archives the
        registration (registry tombstone only), and continues remaining
        `Workspace` checks.
   - Preserves `attempts` (never resets retry budget), never skips `Workspace`
     or later phases (`Archive -> Index -> Home -> Finalize`), surfaces any
     other blockers accurately, persists the original target
     `execution_root_id` atomically with the receipt so worker consumption and
     drift retries re-verify only that target (and refuse to guess if a legacy
     receipt lacks its persisted target), preserves idempotent replay and
     restart safety, and invalidates the receipt to re-park cleanly on
     concurrent evidence drift. Existing `cleanup_repair`, versioned handoff
     policies, `#5450` `resume_workspace`, and `quarantine_worktree` behavior
     remain unchanged.

## Explicit Control-Plane Force Delete (#5575, #5728)

Explicit force delete provides a control-plane escape hatch for agents
blocked by non-executing durable state
(such as expired or unexpired `sleeping_until`, active timers, queued wakes or
inputs, open waits, or unfinished delegated work), while reusing the existing
`AgentDeletionMode::Delete` deletion engine and `deletion_handoffs` pipeline.

- **Scope**: a direct target may be any deletable agent other than the
  configured default/root, including independent, promoted and persistent
  agents. This does not widen cascade, ordinary or parent authorization.
  Ordinary, parent and force deletion share an identity revision/incarnation
  check, projection reconciliation and audited commit barrier.
- **Peer control-plane admission (#5203)**: uses ordinary control-plane
  authentication before inspecting target existence or state. Any principal or
  agent with valid control-plane access may invoke preview or force delete;
  supervision alone grants no control-plane authority, and `HOLON_CALLER_*`,
  TTY, or `--yes` never authorize requests. Unauthorized requests fail before
  reading target metadata.
- **Read-only preview & scope-bound confirmation**:
  - Preview: `holon agent delete <id> --force --dry-run` (or HTTP `DELETE` with
    `force=true, dry_run=true`) performs zero writes, wakes, or runtime loads
    and reports incarnation, execution blockers and supported next steps,
    pending work to cancel, descendant scope, archive disposition, external
    resources, and a stateless `confirmation_token`.
  - Submit: interactive CLI runs preview, displays target/incarnation/impact,
    and binds confirmation to `confirmation_token`; non-interactive CLI
    requires `--force --expected-incarnation <n> --yes --reason <reason>` (and
    accepts `--confirmation-token <token>`). HTTP requires `force=true`,
    `confirm=true`, `expected_incarnation`, and non-empty `reason` (plus
    optional `confirmation_token`, `cascade_supervised_children`, `no_archive`).
  - Newly added descendants or widened pending impact invalidate a preview
    `confirmation_token` (`409 force_delete_scope_changed`) and require
    re-preview and re-confirmation. Supervised descendants block unless
    `--cascade-supervised-children` is explicit; cascade reuses existing
    supervision-attached eligibility and never expands by creation history.
- **Execution evidence**:
  commit re-verifies target, incarnation, supervision, scope, and live+durable
  execution facts across every affected agent before fencing any identity. If
  `stale_projection` requires matching durable terminal evidence, no open
  turn or protocol attempt, and no conflicting live state. Preview reports
  it without writing; commit clears only active fields and records
  `agent_deletion_projection_reconciled` in the fence transaction.
  A live run (`live_execution`) or unproven state (`unknown_execution`)
  refuses the whole scope without partial deletion and returns
  execution IDs plus supported private-child recovery commands (never
  `holon agent stop`, which returns `403` on private children):

```sh
# Active run on a private child: abort -> wait for exit -> re-preview -> force delete
holon agent abort <child_id>
holon agent status <child_id>
holon agent delete <child_id> --force --dry-run
holon agent delete <child_id> --force --expected-incarnation <n> --yes --reason "cleanup after abort"

# Manual alternative for a command task: stop task -> wait for exit -> re-preview
holon task stop <task_id> --agent <child_id>
holon task status <task_id> --agent <child_id>
holon agent delete <child_id> --force --dry-run

# Stale persisted running state without proven exit (never cleared by time alone):
holon agent status <child_id>
holon debug scheduler-recovery --agent <child_id>
# After confirming exit evidence, apply evidence-based recovery and re-preview:
holon debug scheduler-recovery --agent <child_id> --apply
holon agent delete <child_id> --force --dry-run
```

- **Accepted is not completed**: `accepted` means a durable `Deleting`
  fence. For an owned command with an original monitor, the fence records
  its lease before requesting cancellation. The coordinator requires exit
  evidence from that exact monitor, agent incarnation and task before
  advancing. Losing the monitor (including on restart) is `unknown_execution`,
  not proof of exit. `completed` requires both a completed job and a
  `Deleted` identity.
- **Atomic barrier, idempotency, and policy conflict**:
  the deletion fence (`Active -> Deleting`), job(s), `deletion_handoffs`, and
  durable `agent_force_delete_requested` audit commit in one SQLite
  transaction under bootstrap, mutation, and runtime admission locks (rolling
  back completely if audit persistence fails; racing wake/start lets only one
  side win). Subsequent phases idempotently cancel sleep (including unexpired),
  timers, pending wakes, waits, and queued inputs, and settle unfinished
  inbound tasks notifying waiters once without overwriting terminal results or
  re-activating work. Replaying the exact same force-delete request returns
  the existing job; recreated same-ID incarnations never inherit old
  confirmations; an existing job with a different policy (such as
  `parent_cleanup`, non-force `delete`, or a parked #5574 job) is never
  upgraded or duplicated (`409` with original job status and recovery steps).
- **Default deliverable archival & external resources**:
  force delete enables `Archive` by default (`--no-archive` opts out), sealing
  private history and safe AgentHome before `Index`/`Home` remove private data.
  Unsafe homes and protected artifacts are preserved with a `cleanup_deferred`
  disposition on the job, not treated as proof the identity must stay active. If
  archival fails, sources stay intact and can be retried on the original job
  via `holon agent delete <id> --resolve retry-archive --expected-incarnation <n> --deletion-id <job>`.
  Dirty worktrees remain on disk and are tracked via `deletion_resources`
  (`holon agent deletions --resources`); registration conflicts follow #5574.
- **Durable audit independent of runtime-history GC**:
  `agent_force_delete_audits` (and host-scoped `audit_events`) record
  `agent_force_delete_requested` with the trusted `control_principal`,
  separately labeled `declared_caller_agent_id`, target ID and incarnation,
  reason, timestamp, `original_sleeping_until`, cascade scope, content-free
  disposition summary (no full messages or sensitive payloads), and
  `deletion_id`, linked to job terminal state and recovery decisions. It
  survives AgentHome removal, runtime-history GC, and same-ID reincarnation,
  and is queryable via `GET /api/control/agent-deletions/{deletion_id}` and
  `holon agent deletions --deletion-id <job>`.

A future multi-process runtime sharing one
database would require explicit owner leases and fenced updates; that contract
is not implied by the current single-daemon model.

## HTTP Contract

The authenticated operator control plane exposes:

- `DELETE /api/control/agents/{agent_id}` to create or return the deletion job
  (or preview/execute explicit force delete via `force`, `dry_run`, `reason`,
  `expected_incarnation`, `confirm`, `confirmation_token`, `no_archive`, and
  `cascade_supervised_children`);
- `POST /api/control/agents/{agent_id}/deletion/resolve` for an explicit
  decision: `abandon`, `quarantine_worktree`, `resume_workspace`,
  `retain_conflicting_root` (`{"decision":{"retain_conflicting_root":{"incarnation":1,"deletion_id":"job","execution_root_id":"root"}}}`),
  `reverify_workspace` (`{"decision":{"reverify_workspace":{"incarnation":1,"deletion_id":"job"}}}`),
  `migrate_handoff_policy` (`{"decision":{"migrate_handoff_policy":{"incarnation":1,"deletion_id":"job","expected_from_policy_version":1,"target_policy_version":2,"reason":"...","confirmation_token":"..."}}}`),
  or `retry_archive` (`{"decision":{"retry_archive":{"incarnation":1,"deletion_id":"job"}}}`);
- `GET /api/control/agents/{agent_id}/deletion/migrate-policy-preflight?expected_incarnation=<n>&deletion_id=<job>`
  for read-only preflight of explicit policy migration (`policy_version 1 -> 2`)
  on a paused pre-handoff `Workspace` job;
- `GET /api/control/agents/{agent_id}/delete-status` to read identity and job;
- `GET /api/control/agent-deletions?status=needs_attention` to list parked jobs;
- `GET /api/control/agent-deletions/{deletion_id}` to read a durable deletion
  record (including `agent_force_delete_requested` audit, handoff policy and
  migration metadata, terminal identity status, recovery decisions, and
  resource counts) even after AgentHome deletion, runtime-history GC, or
  same-ID reincarnation;
- `GET /api/control/agent-deletions/resources` to list unresolved resources
  after identity completion, or supply both `deletion_id` and `incarnation`
  to include settled roots for that deletion; optional read-only filters
  `include_incomplete=true` (to include handed-off records before identity
  completion without enabling disposal) and `execution_root_id=<root>` narrow
  or widen read-only inspection while keeping defaults and operator auth
  unchanged. Treat the ID as an opaque query value, including IDs such as
  `deletion:child-terminal:lease_1`;
- `POST /api/control/agent-deletions/resources` to retry one eligible retained
  root at its observed version (`202 Accepted` for admission, `409 Conflict`
  for a stale version, incomplete identity, missing original evidence, prior
  removal intent, or ineligible root). This does not reopen deletion.

Status semantics are:

- unknown identity: `404 Not Found`;
- `Deleting`: `409 Conflict` on ordinary agent surfaces;
- `Deleted`: `410 Gone` on ordinary agent surfaces;
- forbidden delete target, including the configured default agent: `409
  Conflict`.

Normal public lists include only `Active` identities.

## ID Release and Reincarnation

An agent id is released for creation again once its deletion job reaches
`Completed`. Re-creating a released id never revives the old agent: it starts
a new incarnation with a fresh AgentHome bootstrap and no inherited
WorkItems, tasks, waits, timers, triggers, queue entries, occupancy, or
workspace bindings.

This explicit recreation also accepts a released temporary child id; the
temporary prefix remains reserved for new ids and active identities. Recreation
creates a public self-owned named agent, not a restored supervised child.

Retained turns remain historical evidence keyed by agent id. Their `turn_index`
high-water mark survives recreation without restoring the previous runtime state.
The first new canonical turn allocates above that mark; creation itself does not
restore an old AgentState or make old execution bindings valid.

- The identity record carries a monotonic `incarnation` counter (`1` for the
  original identity, `+1` per recreation) and continues its `revision`
  counter so stale observers cannot write back.
- The recreation runs in one transaction that flips the identity reservation
  from `retired` back to `active` — the only sanctioned `retired -> active`
  transition — and appends an `agent_recreated` audit boundary event
  (`agent_id`, `incarnation`, `previous_deleted_at`, `deletion_id`,
  `requested_by`).
- Historical evidence (deletion jobs, audit events) is retained and stays
  distinguishable from the new incarnation via the incarnation counter and
  the `agent_recreated` boundary.
- If the latest deletion job is not `Completed` (in-flight, pending,
  `retryable_failed`, or `needs_attention`), create fails closed with `409 Conflict`,
  `deletion_incomplete`, including job status/phase/last_error details.
- Release only happens after a canonical deletion job completes. Admission is
  either operator-authenticated or the persisted terminal disposition of the
  lifecycle-owning supervision task; agents cannot otherwise delete themselves
  or peers. External stale references to a recreated id resolve to the new
  incarnation — the accepted residual risk, mitigated by the incarnation
  counter and audit boundary.

## Cleanup Boundary

Normal deletion advances through `Fence -> Quiesce -> Ingress -> Scheduler ->
Workspace -> Archive -> Index -> Home -> Finalize`. Cleanup repair starts at `Quiesce`
and uses the same idempotent terminal-safe phases. Missing AgentHome state is a
successful no-op; shared index cleanup does not depend on reopening or
recreating the deleted agent's home.

The `Scheduler` phase uses a deletion-only WorkItem focus transaction. It
releases durable focus and turn/execution attribution before changing a
WorkItem out of `Open`, and atomically cancels continuation returns, writes
completion intent/result evidence, audits, and index outbox changes. The
owned/open focus triggers remain enforced. Reentry can resume an existing
`Completing` item without duplicating its completion result.

That same transaction interrupts any remaining canonical execution attempts
with outcome evidence and retires all execution WorkItem demand. Incomplete
sources become `Paused(agent_deleted)` until their result is bound; completed
sources become `Terminal` with that brief. Legacy completed sources without a
brief retain existing terminal evidence, or remain non-runnable without
inventing a brief. An agent with no incomplete WorkItems still releases its
focus/attribution and retires stale execution demand. Historical attempts and
outcomes are retained until private-history cleanup; a missing execution
partition is not bootstrapped.
These terminal-safe writes require an admitted deleting/deleted identity and
do not reopen parent-cleanup admission or relax ordinary protocol write fences.

The `Index` phase removes the agent's shared memory projection, pending source
state, checkpoints, metadata, cursors, and pending runtime-index outbox rows.
The produced outbox watermark is retained as monotonic propagation evidence.

Shared-index cleanup commits bounded maintenance batches and releases the
writer coordinator between them. It uses the FTS rowid map for healthy
documents, followed by a bounded-candidate rowid sweep for residual, duplicate,
or incompletely mapped FTS rows. Agent ids cannot contain `:`, so the
`agent_id:` document-key prefix identifies only that agent during the sweep.
Other large projection tables are also paged; small lifecycle metadata is
removed last. A failed `Index` phase can repeat these idempotent batches without
reopening the deleted AgentHome. Partial derived cleanup does not complete the
deletion job, release the id for reincarnation, or relax memory-index admission.

Single private parent-supervised children use either the authenticated operator
delete surface or the lifecycle-owning task's persisted
`delete_on_terminal` disposition. Explicit parent cascade uses the same
ensure-job transaction for `Active`, `Deleting`, and legacy `Deleted` children.
Public named descendants never cascade automatically.

## Private history and clean-slate recreation (2026-10-23)

`stop` preserves resumable data. `delete` fences admission, stops the runtime and
settles its execution before removing agent-owned private history. Quiescence
interrupts open turns with an explicit no-Brief reason and aborts nonterminal
queue/attempt/claim/activation evidence; it never makes an old input replayable
or rewrites a successful terminal result. Parent cleanup retains its existing
active-work and protected-resource checks.

The settlement transaction also cancels both active and triggered waits.
Settlement proof is valid only while no unresolved wait remains, so a legacy
proof that omitted triggered waits restarts at the cancellation gate rather
than retrying `Index` indefinitely. Deletion does not replay external effects.

Deletion removes private conversation, tools, tasks, waits, timers, WorkItems,
runtime traces and their owned derived projections, as well as the home allowed
by the selected deletion policy. Shared repositories, other agents' data and
protected or ambiguously owned resources are not deletion authority. Keep only
identity incarnation/revision tombstones, necessary deletion fencing and
content-free cleanup evidence. Database cleanup is transactional; filesystem
cleanup remains a separate retryable job phase. A failed phase cannot mark the
job complete or allow a replacement.

### Private addresses and lifecycle checks (#5259)

An agent ID has **one** private store. Incarnation identifies the caller or
owner of an operation, not a way to select a second copy of that store.
`PRIVATE_TABLES` in `holon-storage` drives both purge and the empty-store
check before reuse. Both include owned projections, not just canonical bodies.
The two private birth counters are selected separately by exact domain and
agent ID in `runtime_sequences`; an ID containing `:` is not a prefix match.

| Domain | Address after admission | What still needs an instance |
| --- | --- | --- |
| Task and result settlement | Snapshot head by agent, tombstone by agent/family/record, task birth counter by agent | A command completion, child callback or retry has to prove its original owner. A raw task without publication evidence is not a qualified task. |
| WorkItem, continuation and WaitCondition | Head by agent, result head by agent/work, wait edge by agent/kind/source/wait, prune by agent/family/record | Original cleanup can finish already admitted work for a deleting owner, not admit new work. |
| Timer, wake and trigger | Scheduling head by agent, prune by agent/family/record | A delayed fire or external delivery cannot target a replacement. Scheduling revisions still order updates. |
| Messages and queue | Input birth counter by agent; current-read queue and event tombstones by agent/family/record | Input repair and current-read publication distinguish unqualified history from a published row. Evidence and audit provenance are not interchangeable with a current address. |
| Memory | Documents, rebuild jobs, checkpoints and cursors already use the agent owner; search rows follow owned documents | An index job cannot authorize adoption of another owner's source or an unattributed search row. |

Pass the **originating** instance into the read snapshot or write transaction.
Retry admission on a new snapshot, not with a newly discovered owner. Even
equal business keys and equal coverage revisions do not make a predecessor's
proof valid. The receiver of an asynchronous operation must check its binding
again; a successful producer-side check is insufficient.

Migration v152 checks the addresses it changes before replacing keys. It stops
on missing or mismatched owners, mixed instances or collisions, rather than
picking a winner. The preflight, table/index replacements, counter rewrite and
migration record commit together. Preserve the original database on failure;
resolve the reported ownership or cleanup problem before retrying.

### Task owner publication fence (2026-10-24)

Task transitions carry the owner incarnation captured when their Runtime was
loaded. The task/result transaction requires that exact owner incarnation to
remain `Active` before any task upsert, result evidence, settlement obligation,
wait, queue, audit or index write, including idempotent replay. Missing owners,
deletion fences and replacement incarnations reject stale monitors without
partial persistence. Target deletion remains a separate cancellation fact:
an active same-incarnation owner can still publish the target's cancellation.
Deletion's control-plane task cancellation does not require Runtime admission.

Result-admission CAS retries may refresh their baseline only from a single
identity/state read snapshot matching the Runtime's owner incarnation. This
refresh guard is not a substitute for the transactional publication fence.

New task creation records `task_rejoin: true` instead of repeating the task ID
and the initial numeric generation. This marker alone grants no permission.
The v1 binding digest still distinguishes unbound, creator-only, parent-turn
and command-creation states. Recovery accepts a complete legacy pair only
when the obligation equals the task ID and the generation is positive; it
preserves that generation rather than resetting it to one. Mixed encodings or
incomplete pairs cannot authorize a result.

### Historical references and consumer cancellation (2026-10-24)

An ID in another agent's tool, message, audit or task history does not retain
ownership of the referenced private row. Export and purge select rows by their
explicit owner; they never traverse foreign JSON to discover consumers or rewrite
another agent's history. Dereferencing purged history may return unavailable.
Unknown owner schemas and jointly owned resources still fail closed. Global
search-index orphan auditing is separate maintenance, not a deletion preflight.

The durable identity fence is also a cancellation fact for pending invocations.
Consumers resolve their persisted target incarnation before reading private source
or execution evidence. A same-generation `Deleting`/`Deleted` identity, or a newer
incarnation, ends an unfinished invocation as `Cancelled` with reason
`agent_deleted`. This follows the existing atomic task/result/wait settlement
protocol and wakes the caller. It never creates a replacement, resends the old
request, or retries an external effect. Missing identity, an impossible future
generation and ambiguous legacy bindings are not deletion evidence.

This is lazy consumer settlement: deletion need not activate parents or find
historical references. A running monitor observes the fence; an unloaded caller
settles from the same durable fact during recovery. Task-owned worktrees retained
by cancellation remain explicitly owned by the parent task, marked
`retained_for_review` with reason `agent_deleted`; physical cleanup follows the
existing explicit workspace cleanup flow and is not part of lazy result
settlement. This also applies when stopping a task archives its child. Ordinary
terminal-result worktree cleanup keeps its existing authorization and behavior;
cleanup already authorized before deletion is not rolled back by cancellation.
Parent task results that already committed remain immutable. A losing concurrent terminal publisher exits
when it observes that committed result. Accepted message waits persist their
target incarnation, delivery and reply cursor in the admission transaction, so a
crash before monitor startup does not erase their generation binding.

Deletion completion still means private cleanup completed. It does not mean all
caller projections have refreshed. Identity tombstones and incarnation fences
survive purge; ordinary historical links may remain unavailable indefinitely.
Parent cleanup retains its rule that accepted active work cannot be cancelled to
make a child eligible. Operator deletion retains explicit cancellation semantics.

Recovery requires same-incarnation execution-settlement proof before resuming
past `Quiesce`, and purge proof before resuming past `Index`. A legacy job
without that proof restarts at its cancellation gate. A job with valid proof
keeps its persisted phase, so retrying home cleanup cannot recreate private
audit or execution rows after purge. Control-plane host operations targeting
an agent selector—including connector bind/unbind and agent-targeted connector
sync (`connector_binding_write`, `connector_write_outcome`, `connector_sync`)—
always record host-scoped `audit_events` (`agent_id = NULL`,
`identity_incarnation = NULL`) with the target agent kept only as redacted
correlation data, never as an agent-owned row. Performing those operations
while an agent is parked in `Home`, or spanning private-history purge and
same-ID reincarnation, therefore never creates private audit residue; the
deletion-repair guard on target-scoped `audit_events` (`agent_id = target`,
failing closed with `unproven_private_audit_residue` for any unproven row)
remains strict and unchanged.

Historical retention is explicit export, not an implicit backup or a data source
for a replacement. An export failure must not proceed to destructive cleanup.
The minimal operator entry point is `holon agent delete ID --archive`: admission
persists a unique archive destination under the runtime's `archives/` directory,
and the retryable `Archive` phase exports the fenced database snapshot and
agent-home without following symlinks. It seals and validates the archive before
`Index` removes any private history. The destination cannot be changed on a
retry; enabling archival after deletion started is rejected. Archives are
explicit user-retained files, never replacement context or implicit backups.
Legacy `Deleted` identities whose old completed jobs retained private history
must finish cleanup before the recreation writer transaction admits them.
Already-`Active` legacy identities are not repaired by guessing record ages or
mutating read APIs. Late callbacks, old cursors and bootstrap retries remain
incarnation-fenced.

## Memory Index Admission

Memory-index candidates are the union of runtime outbox rows, pending source
state, produced-watermark backfill candidates, and self-heal discovery.
Immediately before refresh or rebuild dispatch, the daemon reads the canonical
identity from `agent_identities` while holding the per-agent bootstrap fence.
Only `Active` identities proceed; active private children remain eligible.
Unknown, `Deleting`, `Deleted`, or undecodable identities fail closed for that
round.

Operator deletion, parent cascade, and terminal supervised cleanup acquire the
same fence before changing a child identity, preventing a refresh from crossing
the deletion admission boundary.

## Parent-requested cleanup

Any authorized caller—a supervising parent, an independent cleanup agent with
`AgentCreation` capability, or an authorized control-plane CLI/HTTP caller—may
request explicit safe cleanup (`parent_cleanup`) of an ephemeral,
supervision-attached private child by explicit `(agent_id, incarnation)`.
Authorization follows caller capability (liveness, caller incarnation, and
`AgentCreation`) or control-plane authentication rather than current
supervision; missing, closed, or contradictory supervision records neither
auto-reject nor auto-allow cleanup and instead require independent cross-table
evidence. The `parent_cleanup` deletion mode fences new execution and
references only after protected work and resources pass admission. It
cooperatively joins owned runtime work and never cancels legitimate work to
make deletion possible. Protected artifacts and descendants still block this
mode. External worktree conditions no longer block admission for new jobs.
Retries preserve the durable job and parent result. Missing parent/task
evidence at startup is not authorization to archive a child or remove its home.

### Shared deletion core and explicit policies

Tool and operator CLI requests use the same resource classification and deletion
phases. Authorization selects an explicit policy, not a separate filesystem
implementation: `parent_cleanup` preserves accepted work and protected resources;
operator `delete` (and explicit legacy repair) may cancel work and discard user
home data. The separate `delete_on_terminal` child lifecycle also admits
`mode=delete` and uses that destructive policy; operator deletion is not its
exclusive source. Persisted job modes remain compatible.

Both policies reject symlinked homes, paths outside the runtime agents root
and removal of a Home that would also discard a protected checkout.

### External resource handoff (v1)

New deletion jobs, including cascaded and force-delete jobs, persist the
current handoff policy version (`policy_version = 2`, extending the v1
external resource handoff contract under #5602) and target incarnation
at admission. Existing `policy_version = 1` jobs, unversioned legacy jobs, and
historical cleanup repairs keep their original rules by default, including on
replay and upgrade; upgrading never auto-unparks `needs_attention` jobs. Never
infer a policy from the job phase, identity revision, or daemon version.

#### Decoupled deletion decision table (v2)

Identity deletion proves that the old identity has lost access and that
unresolved external resources are durably recorded; it does not require
repairing or reclaiming every Workspace before identity deletion completes.
Evaluate current associations for the original job and target incarnation
before mutation, as defined in [Workspace handoff without occupancy](#workspace-handoff-without-occupancy):

| Verifiable evidence | Identity deletion | Resource & observable outcome |
| --- | --- | --- |
| History only, including occupancy without current authority or use | Continue | No release or repair of historical records required |
| Shared, dirty, or unclear-ownership root where target exit is confirmed, revocation succeeds, and generational isolation is proven | Continue after durable handoff | Preserved untouched with structured `reason`, `evidence_basis`, and allowed `next_step`; other holders stay untouched; retention grants no deletion authority |
| Exit, isolation of the target's current grants, revocation or same-ID non-inheritance cannot be proven | Park at safety boundary (`needs_attention`), listing missing evidence and next step | No speculative release, mutation of peers or destructive operation |
| Failure writing revocation, pending/retained `deletion_resources`, minimal handoff audit, or `handed_off_at` | Roll back the handoff transaction; do not advance phase or report `Completed` | Classify error to retry or park on the original job; never delegate revocation to the resource worker |

#### Handoff transaction and crash recovery

1. Fence old-incarnation admission and confirm target exit first. Inside one
   SQLite transaction, re-verify the original job, incarnation, settlement
   proof, and holding evidence; revoke target bindings, passive projections,
   and target grants in `authorized_agent_ids`; write pending
   or retained `deletion_resources` rows with structured `evidence_basis`;
   append a minimal content-free `agent_deletion_workspace_handed_off` audit
   event (including revocations and handed-off resources, without scanning
   unrelated history—never path snapshots, file contents, or Git
   output); re-verify every admission path no longer grants old authority; and
   set `deletion_handoffs.handed_off_at` last. A conflict-retention record
   alone is never revocation proof and never widens existing explicit
   `retain_conflicting_root` exemptions (which remain strictly scoped to the
   job's approved, consumed `workspace_conflict_resolution` receipt). No Git
   cleanup executes inside the handoff transaction.
2. On a crash before commit, recovery re-verifies from scratch. On a crash
   after commit, recovery re-verifies by original key, `handed_off_at`, and
   live revocation/receipt evidence without duplicating handoff rows or audit
   entries; contradictions between the marker and live evidence park in
   `needs_attention`. `Archive`, `Index`, `Home`, and `Finalize` must all
   succeed before reporting `Completed`.

#### Separation of read-only query and post-completion disposal

Each linked root has a separate record keyed by `(deletion_id, incarnation,
execution_root_id)` linked to `deletion_handoffs`. Both tables survive
private-history purge, Home removal, and `agent_deletion_jobs` row replacement
at same-ID reincarnation. `deletion_handoffs` also tracks the durable
`identity_status`, `identity_phase`, and `identity_blocker`, so both
`GET /api/control/agent-deletions/{deletion_id}` and
`GET /api/control/agent-deletions/resources` remain independently verifiable
after identity completion, history purge, and same-ID recreation without
relying on logs.

- **Read-only queries** preserve default behavior and authenticated-operator
  permissions:
  - Default `GET /api/control/agent-deletions/resources` (and
    `holon agent deletions --resources`) returns unresolved resources only
    after identity completion (`completed_at IS NOT NULL`).
  - Passing `include_incomplete=true` (`--include-incomplete`) widens the
    read-only query to include handed-off records whose identity deletion has
    not yet completed (`handed_off_at IS NOT NULL AND completed_at IS NULL`);
    without `(deletion_id, incarnation)` it lists unresolved resources across
    handed-off deletions, and with `(deletion_id, incarnation)` it includes all
    resources for that deletion—strictly read-only with `identity_completed =
    false`, `disposal_allowed = false`, and `retryable = false`.
  - Passing `deletion_id`, `incarnation`, and optional `execution_root_id`
    (`--execution-root-id`) locates exact records and displays identity
    status/phase/blocker separately from resource status, version, reason,
    `evidence_basis`, and allowed `next_step`.
- **Resource disposal** is allowed only after identity completion
  (`completed_at IS NOT NULL`). Resource failure never reopens the deletion
  job or alters the identity's terminal `Deleted` status. Completion
  dispatches one bounded attempt per pending root; startup resumes only
  unfinished attempts for completed jobs with no periodic retries.
  - Only temporary blockers carrying original registration and checkout
    generation evidence (`registration_hash IS NOT NULL AND generation_token
    IS NOT NULL AND intent_at IS NULL`) are retryable via explicit versioned
    retry (`POST /api/control/agent-deletions/resources`). Ownership conflicts,
    task-retained roots, missing/changed registrations, replacement checkouts,
    isolated conflicts, and unconfirmed Git removals stay retained and follow
    explicit operator inspection/disposal paths.
  - Every disposal step uses optimistic resource-version conditional updates
    and per-root exclusive `intent_at` (`idx_deletion_resource_intent`),
    re-checking original ownership, registration hash, active same-path
    registrations, checkout generation, live holders, and worktree cleanliness.
    Evidence changes reject stale operations; concurrent duplicates take effect
    at most once; when `git worktree remove` fails or returns an unknown outcome
    after `intent_at` is committed, the worker verifies disk + fresh Git
    absence first and settles to `removed` if double-absent is confirmed. If
    `git worktree remove` synchronously exited with an explicit non-zero status
    code and post-failure verification proves the original registered checkout
    generation, holder absence, unlocked state, and clean working tree remain
    intact (an explicit non-destructive Git refusal), the worker atomically
    clears `intent_at` on the owned attempt and settles to retryable `retained`
    (`git_failed`); otherwise (process timeout, signal termination, IO error,
    partial mutation, pre-existing intent recovery without confirmed
    double-absence, or exit 0 without confirmed double-absence) it preserves
    `intent_at` and settles to non-retryable `retained` (`removal_unconfirmed`)
    without blindly replaying removal. See the
    [registry](workspace-execution-root-registry.md) for the physical removal
    boundary.

#### Explicit policy migration for paused pre-handoff jobs (`policy_version 1 -> 2`)

Upgrading never auto-migrates or auto-unparks existing jobs. Only a paused
(`needs_attention`), pre-handoff (`handed_off_at IS NULL`) `Workspace` job
with an identifiable `policy_version = 1` row in `deletion_handoffs` may be
migrated to `policy_version = 2` via a two-step explicit operator flow:

1. **Read-only preflight**: `GET /api/control/agents/{agent_id}/deletion/migrate-policy-preflight?expected_incarnation=<n>&deletion_id=<id>`
   (or `holon agent delete <agent> --resolve migrate-handoff-policy --expected-incarnation <n> --deletion-id <id> --dry-run`)
   verifies unloaded runtime, original `Deleting` incarnation, `Workspace`
   stop, identifiable `policy_version = 1` (or a `policy_migration_evidence_changed`
   drift re-park on `policy_version = 2`), `handed_off_at IS NULL`,
   settlement proof, execution quiescence, non-bypass of #5597's independent
   `reverify_workspace` flow, and full v2 handoff readiness without writing,
   waking, or mutating state, returning `200 OK` with `eligible`, `reason_code`,
   and an evidence-bound `confirmation_token` when eligible.
2. **Confirmed migration**: `POST /api/control/agents/{agent_id}/deletion/resolve`
   with `decision.migrate_handoff_policy` (or CLI `--resolve migrate-handoff-policy --reason <reason> --confirmation-token <token>`)
   atomically re-verifies version, phase, incarnation, and live evidence digest
   against `confirmation_token`, updates `deletion_handoffs` (`1 -> 2` with
   `previous_policy_version`, `migrated_at`, `migrated_by`, `migration_reason`),
   records an `agent_deletion_policy_migrated` audit event and a durable
   `policy_migration` receipt on the original job, and transitions the job to
   `Pending` at `phase = Workspace` (never skipping `Workspace`). For unversioned
   jobs, missing evidence, post-preflight evidence drift, already-handed-off
   jobs, and #5597 legacy `released_at` false-positive jobs, read-only preflight
   reports `200 OK` with `eligible = false` and `reason_code`, while confirmed
   `POST .../deletion/resolve` rejects with `409 Conflict`. If evidence drifts
   after migration commit before `handoff::transfer` executes, the worker
   invalidates the receipt and re-parks in `policy_migration_evidence_changed`,
   from which the operator may inspect read-only and re-run preflight + confirm
   against a fresh digest.

Acceptance is not completion. Authorized parent receipts report counts and
whether operator action is needed, never historical details. Only an
authenticated operator may list outstanding items, look up the original
deletion and incarnation, or retry a retryable retained root by exact key
and record version. A retry rechecks all evidence; it never grants force or
authority over the current checkout. No retry for missing original ownership,
a replacement checkout, or task-retained work.

Home classification treats identity configuration and runtime state
(`.holon/`, `memory/`, `skills/`, `work-items/`) and command/tool output
(`task-output/`, `tool-artifacts/`) as disposable runtime-owned namespaces.
The safe policy requires their expected file/directory types, not symlinks.
Historical terminal command output references do not retain those bytes.
Registered protected artifacts and user deliverables, including nonempty
`work/`, `notes/`, `media/`, `apps/`, or unknown files, still block safe
cleanup; explicit operator deletion authorizes their removal. A real `tmp/`
directory is documented disposable scratch space: the safe policy removes it
like runtime-owned output, while a file or symlink named `tmp` is rejected as
an unknown artifact.

Home validation applies again at physical removal and when resuming from
rename-to-trash. An in-progress deletion job owns its trash; the orphan sweep
cannot bypass its policy or a failed Home phase. Host deletion admission, Home,
and the orphan sweep share an ownership fence. Directory enumeration is not
ownership evidence: each sweep removal rechecks current identities and both
full-ID and legacy aliases while holding that fence. Parent task result payloads
remain readable after the child's runtime-owned files and identity are removed.
Trash names append `.deleting_trash` to the complete ID, including dots. Legacy
extension-replaced trash is recovered only with unambiguous identity ownership;
aliases shared by registered identities fail closed.
Both Home and the orphan sweep check cross-identity full/legacy aliases,
including when the current home is absent or the conflicting directory has
not yet been created. Operator authorization for one identity never authorizes
removing another identity's home or trash.

An idempotent request from either entry point returns the already admitted job
and its policy; it does not silently upgrade safe cleanup to destructive deletion
or restart phases. Agent replays still require caller liveness, caller
incarnation, and `AgentCreation` capability authorization (plus matching target
incarnation), without requiring current supervision. Protected resources must be
resolved before retrying that job.
There is no policy-upgrade API for an admitted job: even an operator `delete`
retry after a safe job fails in Home preserves `PreserveProtectedResources`.
The operator must first move protected files out of that agent's home or trash,
then retry the existing job. A parent replay likewise cannot downgrade an
operator-admitted `DeleteAgentData` job.

See [subagent residency and reclamation](./subagent-residency-and-reclamation.md).

## Finishing a stalled cleanup for a sealed ID (#6007, #6024, #6047, #6083)

`holon agent deletion-repair <id> --json` (`GET
/api/control/agents/{agent_id}/deletion/repair`, or `POST` the same endpoint
with `apply=false`) is read-only. General reconciliation still excludes
`Deleted`. A separate action, `diagnostic.next_action = finish_deleted_cleanup`,
reports `safe_to_repair=true` and `safe_to_delete=false` only when:

- The current `Deleted` tombstone and retired reservation seal the ID. Its
  unique job is stopped (`needs_attention` or `quarantined`) at `finalize`,
  with matching agent, deletion ID, and expected identity revision, and a
  missing cleanup proof.
- Historical job metadata does not block this action (#6024). A
  `cleanup_repair` job written by a pre-#6013 terminalizer can still carry a
  milestone `completed_at` and a stale `required_input` while it is stopped in
  `needs_attention / finalize`. Those fields are metadata, never cleanup proof,
  and a stale `abandon_decision` still requires an explicit abandonment. The
  diagnostic reports the accepted residue in `legacy_job_metadata`, that list
  is part of the evidence digest the confirmation token binds, and finalizing
  the job writes the fresh `completed_at` and clears `required_input`.
- There is no runtime, live execution, outstanding delivery, open supervision,
  unsettled handoff or other live resource. Ownership and cascade checks pass.
- **Sealed-ID lifecycle audit and passive canonical state/policy retention
  exception (#6047, #6083)**: the remaining private state contains only:
  1. derived sealed projections below,
  2. target-scoped (`audit_events.agent_id = <agent_id>`) lifecycle audit rows
     whose `kind` is `deletion_quiesce` or `agent_recreated` across incarnations
     (including legacy rows whose payload lacks `incarnation` or `deletion_id`),
     and/or
  3. the 8 passive canonical state/policy tables across revisions and
     incarnations: `agent_states` (strictly verified as passive `Stopped` in
     both column and decoded JSON payload, with no active run/turn/work/binding,
     sleep, wake hint, worktree session, or unarchived `GitWorktreeRoot`),
     `agent_bootstraps`, `agent_capability_policy_rules`,
     `agent_capability_policy_records`, `agent_message_policy_rules`,
     `agent_message_policy_records`, `agent_durability_records`, and
     `agent_lifecycle_attachment_records`.
  Active, conflicting, or undecodable `agent_states` rows, any other
  target-scoped `audit_events` `kind`, or any conversational/business private
  table residue (`messages`, `turn_records`, `conversation_input_assignments`,
  `tasks`, `queue_entries`, etc.) blocks this action (`manual_intervention`,
  enumerating all remaining non-sealed `private_history_residue:<table>`
  blockers via indexed checks before scanning unindexed recovery/command tables)
  with no confirmation token and zero partial cleanup; conversational tombstones
  use `holon agent delete <id> --force --no-archive`. Ordinary deletion
  (`Finalize`), other repair actions, host-scoped (`agent_id IS NULL`) audits,
  and other agents' rows are never changed or touched by this exception.
- **Transaction-level `agent_states` write fence (#6083)**: `upsert_agent_state_at_tx`
  rejects all writes once private-history purge has started or completed for the
  identity's current incarnation, rejects inserting any new `agent_states` row
  while the identity is `Deleted`, and rejects updating an unpurged legacy
  `agent_states` row on a `Deleted` identity outside passive settlement by an
  active (`pending` / `running`) deletion job. Projection recovery and offline
  turn-settlement repair likewise require an `Active` identity (and matching
  incarnation), preventing post-deletion backfills and stale-incarnation
  overwrites after same-ID reincarnation.

As with normal deletion, **one ID owns one private store**. This action clears
all its local projections, the two allowed target-scoped lifecycle audit kinds,
and the 8 passive canonical state/policy tables across observers and
generations, including imported rows. It does not infer a row's generation from
its epoch, age, or surviving history. Once committed, deleted lifecycle audit
and canonical state/policy raw payloads are permanently unrecoverable (rolling
back code cannot restore erased rows), and it cannot retract notifications sent
outside the runtime.
`diagnostic.sealed_id_cleanup` describes the exact scope by count and surfaces
explicit irreversibility during dry-run preview:

| Field | Selection / Meaning |
| --- | --- |
| `read_cursors` | `agent_brief_read_cursors.agent_id` |
| `index_cursors` | `memory_index_cursors.agent_id` |
| `notifications` | `operator_notifications.agent_id` |
| `inbox_records` | `operator_inbox_recent.agent_id` |
| `inbox_causes` | Only causes cascading from those inbox rows by `(principal_id, brief_id)` |
| `deletion_quiesce_audits` | `audit_events` where `agent_id = <id>` and `kind = 'deletion_quiesce'` |
| `agent_recreated_audits` | `audit_events` where `agent_id = <id>` and `kind = 'agent_recreated'` |
| `irreversible_audit_erasure` | `true` when `deletion_quiesce_audits + agent_recreated_audits > 0` |
| `audit_erasure_notice` | Explicit warning (when `irreversible_audit_erasure = true`) that those target-scoped audit rows will be permanently deleted without payload archival and only the host-scoped summary will be retained |
| `agent_states` | Passive stopped `agent_states` rows for `agent_id` |
| `agent_bootstraps` | `agent_bootstraps.agent_id` |
| `agent_capability_policy_rules` | `agent_capability_policy_rules.agent_id` across revisions |
| `agent_capability_policy_records` | `agent_capability_policy_records.agent_id` across revisions |
| `agent_message_policy_rules` | `agent_message_policy_rules.agent_id` across revisions |
| `agent_message_policy_records` | `agent_message_policy_records.agent_id` across revisions |
| `agent_durability_records` | `agent_durability_records.agent_id` across revisions |
| `agent_lifecycle_attachment_records` | `agent_lifecycle_attachment_records.agent_id` across revisions |
| `irreversible_state_and_policy_erasure` | `true` when any of the 8 passive canonical state/policy tables has `> 0` rows |
| `state_and_policy_erasure_notice` | Explicit warning (when `irreversible_state_and_policy_erasure = true`) that those state/policy rows will be permanently deleted without payload archival and only the host-scoped summary will be retained |

Review the counts and irreversibility notices before explicit `--apply` (`POST
/api/control/agents/{agent_id}/deletion/repair` with `apply=true`, or batch
`holon agent deletion-repair --all-stopped --apply --confirmation-token <token>`).
Supply the returned `expected_incarnation`, `deletion_id`, `observed_phase`,
`identity_revision`, `job_revision`, `evidence_revision`, `evidence_hash` and
`confirmation_token` using the corresponding hyphenated CLI flags. The
action-specific `deleted_cleanup_repair:` token binds the target ID,
incarnation, original job, tombstone, resource and proof assessment, and the
complete typed row snapshot (including SQLite row identity and all columns of
both lifecycle audit kinds, all 8 passive state/policy tables, projections, and
cascades—never counts alone, so a same-count row swap after preview invalidates
the token). It does not confer authority or expire by time. On any drift,
inspect again. A blocked diagnostic provides reasons, not a token.

Apply takes the lifecycle locks and rechecks every gate and the complete purge
set inside one write transaction. It checks settlement and known FK cascades,
purges the two confirmed target-scoped lifecycle audit kinds, the 8 confirmed
passive state/policy tables in dependency order (`*_rules` before `*_records`),
and confirmed projections, runs the full unmodified private-history empty check,
records `CleanupProof`, finalizes the original job, and retains only the
sanitized host-scoped cleanup summary (`agent_deletion_repair` with `agent_id IS
NULL`: operator, job, incarnation, sealed-ID scope, counts, digest and
result—never purged raw payloads or the confirmation token). Verification or
audit failure rolls back the entire transaction with zero partial cleanup. No
Index/Home replay, identity restoration or automatic recreation occurs. A
verified identical retry returns the completed result without another purge or
audit. The `Deleted` tombstone remains until a separate ordinary create passes
the unchanged recreation gate; a stale request or old confirmation token cannot
act on the new incarnation.

## Convergent Post-Admission Deletion, Full-State Force Takeover, and Batch Repair (#6026)

To prevent admitted deletions from stalling indefinitely without introducing a
new bad-debt job status or schema migration, the deletion engine and
control-plane escape hatches enforce convergent post-admission semantics:

1. **Bidirectional `message-wait` receipt convergence (accepted and rejected, #6026)**:
   two-scope `input_mutation_receipts` created by `AgentMessageWait` admission
   (`route = transition`) bind both caller and target scopes. For accepted
   peer deliveries, caller-first deletion preserves the shared receipt for the
   living target and target deletion purges it cleanly. For rejected admissions
   (such as `agent_stopped` or `message_not_authorized`, where zero message was
   queued and neither scope installed task/queue mutations), both target-first
   deletion (while the caller remains `Active`) and caller-first deletion verify
   the checksum-protected receipt, rejected delivery record, and unbound
   terminal caller wait task before converging cleanly. Open parent-supervised
   waits still fail closed if a parent attempts to purge before closing child
   supervision.
2. **Host-scoped `deletion_quiesce`, post-purge control-plane audit migration, and `Finalize` straggler sweep**:
   `deletion_phase_quiesce` emits `deletion_quiesce` to host scope (`agent_id =
   NULL`), and write paths for `agent_brief_read_cursors`,
   `operator_notifications`, `provider_recovery_episodes`, and `agent_states`
   enforce `Deleting`/`Deleted` identity fences. For jobs that already hold a
   same-incarnation completed purge proof (`purged = true`), pre-#5855
   target-scoped `agent_deletion_repair` rows and pre-#5939 target-scoped
   control-plane connector audits (`connector_binding_write`, correlated
   `connector_write_outcome`, and `connector_sync`) are validated against target
   provenance and losslessly re-homed to host scope (`agent_id = NULL`), while
   regressed `Fence`/`Quiesce` jobs across all deletion modes fast-forward
   directly to `Index`. During `Finalize` (and `finish_deleted_cleanup` on
   `Deleted` tombstones), the runtime sweeps derived non-exportable stragglers
   (`SEALED_PROJECTIONS`, `provider_queue_parking`,
   `provider_recovery_requests`, `provider_recovery_episodes`, and
   `PURGE_ONLY_TABLES`; explicit `finish_deleted_cleanup` additionally deletes
   confirmed target-scoped `deletion_quiesce`/`agent_recreated` audit rows per
   #6047 and the 8 confirmed passive state/policy tables per #6083, whereas
   ordinary `Finalize` never erases audit or canonical state/policy rows) and
   mints a verified `CleanupProof` once all exportable private history tables
   are provably empty.
3. **Full-state `--force` takeover & `agents_quarantine` reincarnation safety**:
   `holon agent delete <id> --force` accepts any non-default target even when
   `canonical_relations` are missing/unresolved, validates target eligibility,
   cascade requirements, existing-job policy conflicts, confirmation-token
   scope, and non-abortable live blockers under admission locks before aborting
   live turns on the confirmed scope (never aborting runs on rejected requests),
   reconciles unloaded `unknown_execution` running projections, and takes over
   stopped/stuck deletion jobs (`NeedsAttention`, `Quarantined`,
   `RetryableFailed`, or missing-job `Deleting`/`Deleted`) in place on the
   original `deletion_id` (recording `"force_delete_takeover"`, while keeping
   mutual exclusion for in-flight jobs with a different policy, preserving
   matching in-flight cascaded force-delete jobs untouched, and rejecting
   bypasses of stopped archive-enabled `Archive` jobs or `--no-archive` strips
   on existing archive-enabled jobs). On `--force` jobs, `#5574` conflicting
   `execution_root_entries` rows are isolated automatically as
   `registration_conflict_retained` in `deletion_resources`, shared blocking
   records (`content_reports`, `work_item_delegations`) are detached with host
   audit, and `AgentHome` directories containing linked Git checkouts are
   retained (`cleanup_deferred = ["linked_checkout"]`) rather than deleted. If
   a retained `AgentHome` still exists on disk when the released ID is
   recreated, `reincarnate_deleted_agent` atomically renames it into
   `<data_dir>/agents_quarantine/<agent>-inc<n>-<ts>` with host audit
   `agent_home_quarantined_for_reincarnation` before bootstrapping the new
   incarnation.
4. **Symmetric `Archive`/`Index` repair preflight & short-transaction batch CLI**:
   `inspect_deletion_repair` runs `check_index_pre_purge_readiness_tx` across
   all post-handoff `!purged` jobs (`Workspace` after handoff, `Archive`, and
   `Index`), preventing false `safe_to_repair = true` previews when DB-resident
   `Archive` export or `Index` purge ownership is still blocked.
   `holon agent deletion-repair --all-stopped [--reason-filter <substr>]`
   inspects all stopped deletion jobs (`needs_attention` and `quarantined`),
   mints a snapshot-bound `batch_deletion_repair:<count>:<sha256>` token, and
   with `--apply --confirmation-token <token>` applies each eligible repair in
   its own independent short transaction without holding a monolithic write
   lock across the queue.
