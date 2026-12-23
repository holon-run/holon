---
title: "RFC: Subagent Residency And Reclamation"
date: 2026-10-09
status: draft
related_issue: 3430
---

# RFC: Subagent Residency And Reclamation

Handle: `rfc-subagent-residency-and-reclamation`

## Decision

The supervising parent decides when a reusable child is no longer needed and
requests its deletion directly. Background maintenance discovers unresolved
cleanup responsibilities and reminds the parent. The runtime validates and
executes deletion, including recovery from failure.

Independently, the runtime may retire a safely idle execution instance while
preserving the child's identity and durable state for later invocation.
Creation requires no retention duration. There is no mandatory keep/renewal
action, structured review response, or monitoring agent.

## Responsibilities

| Owner | Responsibility |
| --- | --- |
| Parent | Reuse a child or directly request deletion after its purpose ends |
| Background maintenance | Discover unresolved responsibility, deliver bounded reminders, and retire safely idle runtime instances |
| Runtime | Enforce ownership and protection, confirm resource exit, and execute durable deletion |
| Operator | Resolve orphaned responsibility, persistent blockers, and exceptional resource growth |

## Lifecycle Contract

- A retained child's invocation completing does not delete its identity or
  require its runtime to remain resident. Existing explicit one-shot terminal
  deletion remains supported.
- Retiring an idle instance preserves identity, supervision, conversation,
  workspace, and artifacts. It is distinct from lifecycle Stop and deletion.
  Later invocation loads an instance for new work; read-only inspection does
  not. Retirement is permitted only when owned execution and wake obligations
  can be preserved safely and the retiring instance has actually exited.
- A supervising parent or an independent cleanup agent with `AgentCreation`
  capability (or authenticated control-plane access) may request explicit safe
  deletion during normal work without receiving a reminder first (#5526).
  **Change from prior supervisor-exclusive contract**: explicit safe cleanup is
  decoupled from supervision; supervision still governs task ownership and
  automatic lifecycle, not explicit cleanup permission. Real capability
  (`AgentCreation`) and control-plane admission remain strictly enforced, and
  declared caller context is used only for defaults and tracing.
- Explicit safe cleanup applies only to private, ephemeral, supervision-attached
  child identities matching an exact `(agent_id, incarnation)`. Missing, closed,
  or contradictory supervision records neither auto-deny nor auto-allow: the
  runtime independently cross-checks durable tasks, initial-input delivery,
  queues, execution, and settlement evidence by `(agent_id, incarnation)`.
  Ambiguous attribution, conflicting bindings, or missing key evidence retain
  the target with explicit missing-evidence diagnostics; `unknown` is never
  treated as `not_committed`, and zero turns, idle state, ended tasks, or
  `blocker=null` never imply disposability.
- Safe cleanup must preserve executing, queued, waiting, and settling work,
  other current uses, descendant responsibilities, and protected resources. Open
  WorkItems and retention timers are the reuse decision, not blockers. Cleanup
  cannot fabricate relations, cancel legitimate work, or fall back to
  destructive deletion merely to make the child eligible.
  A historical `last_runtime_failure` is a diagnostic, not an execution obligation.
  It does not by itself block idle retirement, cleanup reminders, or safe deletion, and cleanup must not clear it to create eligibility.
- Admission must serialize with new work and resource-reference changes. Stale
  observations or references to a previous identity incarnation cannot authorize
  deletion. Retirement must likewise preserve concurrently accepted work and
  prevent overlapping runtime instances.
- Parent task results remain readable after child deletion. Protected artifacts
  must survive through durable ownership or explicitly block deletion. Runtime
  command/tool output and WorkItem state may be removed by the shared deletion
  core; historical terminal output references do not pin these files. A
  historical identity reference alone does not require permanent live residency.
  Ordinary historical object IDs also do not pin private history: consumers may
  show unavailable after purge. Pending invocation cancellation is resolved from
  the durable deletion fence and captured incarnation through normal task-result
  settlement, including after caller recovery.
- An accepted deletion request is durable and idempotent. Failure and restart
  preserve its remaining cleanup responsibility. Logical task completion,
  confirmed resource exit, identity deletion, and evidence retention are distinct
  facts; identity deletion does not imply history purge.

### Explicit deletion, read-only preflight, and managed worktrees

The CLI (`holon agent delete --expected-incarnation` / `--dry-run`), HTTP
(`DELETE /control/agents/{agent_id}` with `expected_incarnation` and
`GET /control/agents/{agent_id}/cleanup-preflight`), and `DeleteAgent`
(`dry_run=true|false`) share the same runtime target judgment (#5526).
Authorization comes from real caller capability (`AgentCreation` for
`DeleteAgent`) or control-plane authentication (for CLI/HTTP)—never from
supervision, parentage, creator identity, or a special agent name. CLI
confirmation is not authorization; destructive operator deletion remains a
separate path.

Read-only preflight never writes, fences, or wakes the target runtime. Within
authorized visibility it distinguishes `eligible`, `existing_job`,
`not_applicable`, `insufficient_evidence`, `blocked`, and `stale_incarnation`.
Callers lacking capability or authentication receive a generic denial before
any target inspection, disclosing neither target existence nor alternative
incarnations. Submitting safe cleanup atomically rechecks all rules under the
target write fence and returns the durable idempotent deletion job.

After same-ID recreation, replaying a proven completed safe cleanup of the
immediately preceding incarnation returns `agent_cleanup_stale_incarnation`
without current identity or alternative incarnation details. `ListSubagents`
remains scoped to the caller's own directly supervised children; independent
cleanup workflows pass explicit `(agent_id, incarnation)` target lists and
verify incarnations via `GetAgent` or `holon agent status` without exposing
global private directories or conversation history.

An idle child's passive projection on its own verified exclusive worktree is a
resource to reclaim, not a reason to block deletion. Preflight does not release
it. Final admission serializes the deletion fence with new work and workspace
use; only after the runtime exits does cleanup release the verified projection.
Other holders and shared roots block *physical removal*, not new identity
deletions. Cleanup diagnostics follow the same distinction. The parent's
receipt reports resource counts separately from identity status; it confers
neither historical access nor retry authority.

Task worktrees must be registered with their workspace, creating incarnation,
and Git identity. Cleanup removes only the same registered, clean, unlocked
linked worktree, without force or branch deletion. A failed or uncertain removal
leaves a separate resource record for new jobs. Task-retained review trees
remain under task disposition. A legacy root
with missing identity needs read-only operator inspection; its name, path, or
presence in `git worktree list` is not proof of ownership.

### Decoupled linked worktree lifecycle and explicit continuation (#5184)

Agent identity residency and linked Git worktree residency are independent.
Keeping an agent wakeable does not require its linked worktree directory to
stay resident, and Holon does not perform transparent remount-on-wake or
automatic idle worktree reclamation:

- **No automatic reclamation in v1**: Idle duration, WorkItem completion,
  sidebar folding, and timers do not remove linked worktrees. Active removal
  reuses `RemoveWorktree` with no new control-plane surface and no `force`
  option.
- **Conservative active-removal admission**: Active removal validates identity
  and occupancy, refuses dirty files, untracked files, gitignored files, dirty
  submodules, non-empty Git stashes, locked worktrees, and active/admitted
  execution or third-party occupancy before switching away, removes only the
  checkout directory, and retains the local branch ref by default (no PR merge
  or push required).
- **Wake and state reflection**: Whether a linked worktree was actively removed
  by Holon or lost/replaced externally, the agent remains wakeable for
  conversation, history inspection, wait-result delivery, and read-only status
  queries. Active removal marks the root `removed`; a missing directory
  (including a deleted directory with a lingering Git worktree record) or a
  replaced/mismatched path marks the root `unavailable` and never infers safe
  cleanup. Pure conversation and status queries trigger no recovery mutation.
- **Refusal on unavailable roots**: Project commands (`ExecCommand`,
  `ExecCommandBatch`, `ApplyPatch`) targeting an unavailable or removed root
  (or implicit default cwd after missing-root fallback before an explicit
  workspace switch) fail explicitly with `execution_root_unavailable` and
  preserve last-known repository, branch, and commit metadata instead of
  redirecting to a default directory or `agent_home`.
- **Explicit continuation**: To resume project work, the agent explicitly
  selects or creates a verified worktree within existing permissions via
  `SwitchWorkspace` or `CreateWorktree`. Branch conflicts, externally merged
  and deleted branches, or replaced target paths are surfaced without guessing
  a default branch, auto-resetting, or silently switching so the agent can ask
  the operator.

### One-shot task worktree completion

For a one-shot invocation with automatic worktree cleanup, the original task
and child incarnation own the worktree generation recorded at creation. The
terminal result does not make the checkout safe to remove. Cleanup first
records a durable intent that closes new runtime execution for the checkout,
then waits for previously admitted execution to exit. Removal requires
revalidating the exact Git checkout and ensuring no other projection or
occupancy still references it. A dirty checkout is retained.

If an external Git operation has already removed the checkout, the same
handoff and archival checks apply. The runtime records `already_removed`
without attempting deletion only when the recorded path and Git directory are
absent and the recorded repository lists neither the path nor the task branch.
A missing directory with a lingering Git registration is retained.

For a clean checkout, branch deletion is separate from checkout removal.
The terminal cleanup path uses `git branch -d`, not `-D`. If Git refuses
to delete an unmerged branch, the checkout can still be removed and its
registration archived; the outcome records that the branch was retained.

Settlement is serialized between processes that share the runtime database.
A second observer waits for the current settler and reuses its durable outcome.
After a crash, intent without an outcome is retained, not retried or upgraded
to `already_removed`. The task publishes `Completed` only
after the cleanup decision and its evidence are durable. The parent does not
need to observe a separate asynchronous cleanup to find out what happened.

The settlement ledger keeps one row per fenced child incarnation even
after task and agent records are deleted. Storage grows with settled
invocations; there is no automatic expiration or supported manual purge.
A future compactor must prove the retired incarnation cannot be admitted
or recovered before removing its admission fence.

## Forgotten And Orphaned Children

Supervision persists the cleanup responsibility independently of parent model
memory. Ordinary parent reminders remain enabled by default
(`runtime.reclamation.reminders_enabled = true`) and are decoupled from both
the deletion coordinator's 60-second safety sweep and the idle instance
retirement grace period (`runtime.reclamation.idle_grace_seconds`, default
`600` seconds). The reminder asks the current supervisor to evaluate whether
the child's context is still needed; it explicitly notes that retained children
may continue to be kept, does not urge deletion, and grants no deletion
authority.

### Reminder Cadence, Thresholds, And Rate Limits

- **Candidate discovery scan interval (24 hours)**: Ordinary parent reminder
  candidate discovery runs on a durable 24-hour schedule. Each round covers all
  supervised ephemeral children using bounded pagination rather than stopping
  after one page. Round progress (in-progress cursor and next-due timestamp) is
  persisted so restarts resume mid-round, completed rounds do not re-run early,
  frequent restarts do not postpone the due time, and multi-day downtime
  collapses into a single catch-up round.
- **Continuous idle threshold (7×24 hours)**: Eligibility is evaluated against
  the current effective supervision relationship (not creation lineage) using
  reusable activity evidence (message sequence, turn index and terminal record,
  related task updates, transcript sequence, and emitted briefs) plus live
  execution blockers. A child enters candidate status only after 7×24 hours of
  continuous inactivity, no output, and no active execution. When prior
  evidence is insufficient, timing begins at the first reliable idle
  observation and is never inferred from identity age. Any resumed activity,
  output, active execution, supervision change/transfer, or same-ID incarnation
  change resets the 7×24-hour clock.
- **Per-subagent repeat interval (7×24 hours after delivery)**: While a child
  remains continuously idle, at least 7×24 hours must elapse after the last
  successful reminder delivery before it may be reminded again. Deferred,
  invalidated, or otherwise undelivered reminders do not consume the weekly
  quota.
- **Parent batching and daily rate limit**: Due children are batched per
  supervisor (up to 16 children per batch) at most once per 24 hours per parent
  after actual delivery, deduplicated while pending, and revalidated immediately
  before delivery (including upgrading/rejecting stale or legacy short-window
  pending records) so invalidated candidates are never delivered to a former
  supervisor. Open WorkItems and timers remain informational hints only.
- **Idle instance retirement grace (`idle_grace_seconds`, default 600s)**:
  Applies exclusively to cooperative idle runtime instance retirement
  (`runtime.reclamation.idle_retirement_enabled`, default `false`). Adjusting
  `idle_grace_seconds` does not change reminder thresholds or discovery cadence.

Reminders use ordinary authorized scheduling, preserve their internal origin,
respect stopped posture, turn budgets, `AgentCreation` capability, and busy
deferral. They do not reopen completed parent work or require a standardized
answer. Only an authorized lifecycle operation requests deletion.

No answer leaves the child retained; safely idle instances may still retire.
Parent crash/restart preserves supervision. Deletion execution, crash recovery,
legacy residue repair, orphan supervision detection, and operator notices for
orphaned children or repeatedly blocked parent cleanup remain on the
coordinator's regular 60-second cadence and are never blocked by the 24-hour
ordinary reminder gate or by disabling `reminders_enabled`. Persistent failures
and significant accumulation become visible without repeated unchanged
notifications.

## Scope And Related Documents

This contract concerns ephemeral, supervision-attached children and preserves
the current public/independent-agent exclusion. It introduces no creation-time
TTL, automatic identity expiration, implicit ownership transfer, or expansion
of cascade authority. Automatic identity-retention policy is separate work.

- [Identity and supervision](./agent-identity-relations-and-message-delivery.md)
- [Deletion lifecycle](./agent-deletion-lifecycle.md)
- [Lifecycle control](./agent-lifecycle-control-posture.md)
- [Host activation and durable reads](./runtime-host-activation-admission-and-read-projections.md)
- [Evidence retention](./runtime-db-retention.md)
- [Implementation research and plan (Chinese)](../rfc-implementation-notes/subagent-reclamation-plan.md)
