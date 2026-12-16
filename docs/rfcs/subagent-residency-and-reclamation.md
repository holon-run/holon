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
- A parent may request deletion during normal work without receiving a reminder
  first. Authorization follows current lifecycle supervision, not lineage,
  visibility, name, or permission to inspect/message the child.
- Parent cleanup must preserve executing, queued, waiting, and settling work,
  other current uses, descendant responsibilities, and protected resources. Open
  WorkItems and retention timers are the parent's reuse decision, not blockers. Cleanup
  cannot cancel legitimate work merely to make the child eligible for deletion.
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

### Explicit deletion and managed worktrees

The CLI and `DeleteAgent` use the same parent deletion operation. The runtime
checks the authenticated caller's current direct supervision and the target
incarnation. CLI confirmation is not authorization; operator deletion is a
separate path.

After same-ID recreation, a former supervisor may only learn that its own
completed parent cleanup targeted a stale incarnation. The retained deletion
job must prove the requester and the immediately preceding incarnation.
This denial discloses no current identity or relationship details and grants
no authority. Historical parent fields and rejected attempts alone yield the
same generic denial as an unrelated caller.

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
memory. Settled work, long inactivity, or resource growth may prompt a compact
reminder. The reminder itself grants no deletion authority.

Reminders use ordinary authorized scheduling, preserve their internal origin,
respect stopped posture and budgets, and are deduplicated and rate-limited.
They do not reopen completed parent work or require a standardized answer.
Only an authorized lifecycle operation requests deletion.

No answer leaves the child retained; safely idle instances may still retire.
Parent crash/restart preserves supervision. Parent deletion with unresolved
children exposes an explicit cleanup obligation for authorized recovery or
operator handling. Persistent failures and significant accumulation become
visible without repeated unchanged notifications.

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
