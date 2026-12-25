---
title: RFC: Execution Root Registry
date: 2026-07-14
status: draft
issue:
  - 2238
  - 5839
---

# RFC: Execution Root Registry

## Summary

Extend `workspace://` file reference URIs with an optional `?root=`
query parameter carrying an opaque `execution_root_id`, backed by a durable
runtime_db registry that maps root IDs to filesystem paths. This lets
worktree-generated links resolve correctly even after the agent switches to
a different execution root.

## Motivation

`workspace://<workspace_id>/<relative_path>` URIs only identify the logical
workspace, not the concrete execution root. When multiple worktrees share
the same `workspace_id`, a link generated in one worktree resolves against
the canonical or currently active root — opening the wrong path or failing.

The HTTP file API scanned all agents' `active_workspace_entry` to find a
matching `execution_root_id`, which is fragile and breaks when agents switch
roots.

## Usage and access

This is the target contract for #5839, not a claim that deployed runtimes
already allow concurrent writers. Git, editors and other daemons need not
consult Holon. The registry identifies a root; it cannot reserve a directory.

Keep three decisions separate:

- **Access** comes from current grants and execution policy. A read-only
  sandbox stays read-only, including on ACP launch and resume. Intent cannot
  grant access, and a missing record never defaults to a write grant.
  An agent with current workspace access may choose an existing worktree
  subject to that policy and the usual root checks. A historical entry in
  `authorized_agent_ids` is not an independent grant, a selection, proof of
  use or ownership, or permission to dispose of the worktree. Reusing an
  agent ID neither selects that worktree nor transfers the old agent's tasks,
  executions or bindings.
- **Projection** selects a canonical root or a particular worktree. Sharing
  a root does not authorize another workspace, principal or generation.
- **Usage** reports who selected the root, which nonterminal tasks reference
  it and which executions may still be using it. Query by workspace and root
  identity, distinguish holder incarnations and retain all reference reasons
  when coalescing a holder. A passive attachment is not a selection. Switching
  or stopping does not erase a running or cancelling execution. Unknown exit
  is not absence. Apply existing visibility rules to the result, not to the
  internal safety check.

Derive usage from these sources in a consistent snapshot, not another table,
heartbeat or lease. A task handoff verifies task ownership, current child
incarnation, the exact root and generation, and required access; a write
record proves none of them. A transfer is atomic with respect to cleanup:
never expose a gap where neither party protects the root.

### Destructive operations

Ordinary users do not exclude each other. Destructive operations still
exclude use. Serialize the final reference check and short cleanup lease
against selection, task handoff, execution admission and recovery for that
checkout, including aliases. If a user wins, cleanup refuses; if cleanup
wins, a contender must revalidate after it ends. An inconclusive reference
check blocks cleanup. Recheck authorization, pinned identity and Git safety
before mutation. On interruption preserve the existing intent and recovery
rules. This fence covers Holon admissions, not external filesystem actors.

### External changes

At activation, recovery and before project I/O, check the selected root,
not every historical registration. Distinguish these observations without
persisting a second directory state machine:

| Observation | Action |
| --- | --- |
| Original identity and access verified | Allow use under existing policy. |
| Path absent, Git still lists the checkout | Show the residual entry; allow switch or detach. Never prune it. |
| Path and original Git entry both absent | On explicit reconciliation, archive only the exact eligible registration after fresh checks under the lease. No prior Holon removal intent is required. |
| Moved, replaced, ambiguous or mismatched | Block use through the old identity. Require explicit selection and verification of the new root. Never follow a reused path. |
| Repository or mount uncertain, permission denied, or Git failed | Report unknown and retain evidence. Do not infer absence from a failed probe. |

Check the original repository identity, possible moves, other registrations,
live references and outstanding operations before archival. Preview is
read-only; repeated apply and restart preserve the same tombstone. Archival
does not attest physical removal or mutate Git, a branch or the filesystem.
Keep inspection, switch and detach available even when project I/O fails.
The narrow AgentHome recovery below is not a retry of the failed command.

### Rollout and compatibility

1. #5840 separates access and derives usage. #5841 moves cleanup and task
   transfer to these facts. Maintain the old writer check and its records
   temporarily; test safety with occupancy missing.
2. #5842 recovers projections from durable selections and target probes.
   #5843 applies [incarnation-scoped handoff](./agent-deletion-lifecycle.md#workspace-handoff-without-occupancy).
   Preserve the legacy list format. Check readers, including recovery, before
   relying on retained entries being inert. An older reader that treats the
   list as authority is not a compatible fallback for this behavior.
   Neither repair nor Stop (#5836) requires recreating occupancy.
3. Only after both paths and Stop pass, #5844 removes writer exclusion and
   stops occupancy writes together. Expose `read` / `write` intent and an
   explicit indication that writes are non-exclusive. Do not reject, queue
   or require confirmation solely because another writer exists. Keep
   reading persisted `SharedRead` / `ExclusiveWrite` as historical intent,
   subject to current access checks. Reject requests requiring exclusivity
   before mutation, with upgrade guidance. Never advertise an exclusive
   result or infer new behavior from an old server's missing capability.
4. After upgrade, restart and concurrent-use tests, #5845 removes acquisition,
   release, reconstruction and consistency checks, not historical decoding.
   No schema change in this sequence. Defer retired storage removal to a
   separately reviewed necessary migration.

Do not run mixed writers against the same state. Before downgrade, stop
admissions, drain executions and verify selections, tasks, pending operations
and old-version compatibility offline. Stale rows cannot reestablish the old
invariant. If compatibility is unproven, use a verified pre-cutover backup
with explicit data-loss review or fix forward, not an in-place binary swap.

## Design

### URI Format

```
workspace://<workspace_id>/<relative_path>?root=<execution_root_id>
```

- `?root=` is **optional**. When absent, resolves to the canonical root
  (backward compatible with all existing `workspace://` links).
- When present, the value is percent-encoded and treated as an **opaque
  lookup key** — the resolver never parses embedded path information.
- `root` is the only accepted query parameter and may appear once. Unknown,
  repeated, empty, or malformed parameters make the URI invalid. A `#fragment`
  is kept outside filesystem path and root resolution.
- Canonical-root links omit `?root=` and stay backward-compatible.

### Execution Root Registry

New `execution_root_entries` table in runtime_db:

```sql
CREATE TABLE execution_root_entries (
  execution_root_id TEXT PRIMARY KEY,
  workspace_id      TEXT NOT NULL,
  filesystem_path   TEXT NOT NULL,
  root_kind         TEXT NOT NULL,
  created_at        TEXT NOT NULL,
  removed_at        TEXT,
  payload_json      TEXT NOT NULL
);
```

Lifecycle:
- **Canonical root**: registered lazily when the agent enters a workspace.
  `removed_at` is always `None`.
- **Worktree root**: registered when `enter_workspace` (GitWorktreeRoot) or
  `enter_existing_git_worktree` is called.
- **Worktree cleanup**: `exit_worktree` marks `removed_at` (soft-delete).
- **Resolution**: look up by `execution_root_id`; if `removed_at` is set →
  HTTP 410 Gone; if not found → 404 Not Found.
- **Tombstone monotonicity**: ordinary root re-registration may update metadata,
  but an existing `removed_at` tombstone is preserved by both lifecycle callers
  and the database upsert boundary. The serialized payload and indexed
  `removed_at` column are updated from the same effective record, so they cannot
  disagree about whether the root is removed. Reactivation, if ever needed,
  requires a separate explicit and auditable contract; `None` in a normal
  upsert is not reactivation.

The serialized payload may also carry worktree artifact metadata without
changing the lookup columns:

- provenance (`runtime_created` or `discovered`);
- branch ref and tip;
- requested base ref and resolved commit when known;
- worktree common-directory identity;
- lifecycle state and latest cleanup evidence.

New managed-worktree registrations record a checkout generation separate from
branch, HEAD, and Git paths. Those Git values can all be identical after a
worktree is deleted and replaced. Automatic task cleanup, agent deletion and
recovery must prove the original instance. Their removal intents record the
generation being removed, not permission to remove a replacement at its path.
Existing registrations without generation evidence are not upgraded from
whatever checkout happens to occupy their paths.

For [versioned deletion](agent-deletion-lifecycle.md#external-resource-handoff-v1),
the registrar is historical provenance, not a grant to a later agent with
the same name. Only a runtime-created linked checkout registered by the
deleted incarnation can qualify. Under the root cleanup lease, verify the
original generation, repository, Git inventory and administration directory,
absence of live use, cleanliness and lock state. Persist an exact
generation intent and recheck before ordinary `git worktree remove`; keep
the branch. Never force or recursively delete. A crash with an outstanding
intent is not permission to repeat Git: reconcile only with matching evidence
and absence on both disk and Git inventory. Missing paths alone, changed
generations, timeouts and uncertain results are retained for inspection.

An explicit `RemoveWorktree` instead targets the **current** linked checkout
in the caller's attached workspace, regardless of creator. Both ID and path
require a live registration matching Git's inventory, root, common and admin
directories and branch or detached state. A rebuild before the call is allowed;
missing or conflicting historical generation evidence is not a veto. An
archived ID returns `already_removed` and never follows a reused path.

Preflight checks usage, lock, cleanliness, `return_to` and branch policy
before switching away. Directory handles pin the current instance across the
switch and cleanup lease. Recheck identity, HEAD and safety conditions under
the lease and again after persisting an `explicit:` operation ID. This ID is
not generation evidence and cannot authorize replay. Only the live call can
confirm Git removal and archive that exact intent. A path already absent at
entry follows the separate ID-only, keep-branch double-absence checks; registry
retirement never reports physical removal.

Generation capture requires filesystem birth times for the checkout and the
repository's common Git directory, plus a durable marker in the checkout's
Git administration directory. If this evidence is unavailable, registration
fails rather than falling back to path identity. A Git checkout created before
registration failed can remain on disk.
The same applies to task worktrees from before this registry recorded a task's
root ID and generation: automated cleanup retains them. An operator can
inspect the exact checkout in the original repository with `git worktree list
--porcelain`, verify that no agent or task is using it and that it is clean and
unlocked, and use ordinary `git worktree remove` without force. Do not retry
registration by deleting the generation marker or infer identity from a branch
name or path alone. This manual Git operation does not authorize Holon to
archive an unproven historical registration.

For an original task Stop, retiring the child identity is not sufficient to
remove its checkout. Under the root cleanup lease, the same Stop must also
prove that the original child exited before it can detach that child's exact
projection. A child already retired by another
operation does not supply that proof; other live references still block
removal.

This registry is the durable artifact lookup used by `GetWorkspaceState`,
`SwitchWorkspace`, `CreateWorktree`, and `RemoveWorktree`. Retained entries
remain discoverable after switching away or detaching a workspace binding.
Removed entries remain tombstoned for audit and return 410 through
file-resolution surfaces.

Operator reconciliation is a separate, workspace-ID-scoped command. Preview
does not write; apply takes the root's cleanup lease, rechecks fresh checkout
and Git absence plus live references, and only archives registrations.
Applied batches have an audit trail. Elapsed time never proves a user exited.
Removal and reconciliation also block on legacy sessions and nonterminal
tasks that name the checkout or a descendant by path. A path protects a
checkout from cleanup but cannot prove a registration match for an exemption.
During one-shot child completion or an original Stop that retires and drains
its child, the cleanup lease may retire that child's own legacy session for
the verified checkout. The session must match the checkout's exact path and
branch; other live references still block removal.
Registrations without recorded evidence of the original repository instance
are reported as `repository_identity_unproven` and cannot be archived, even
when the path and the current repository's Git inventory both show absence.
If the checkout was removed but final archival failed, retry removal by root
ID with branch policy `keep`, or use workspace reconciliation. A registry-only
retry never deletes a branch; verify and handle any leftover branch separately.

During decoupled agent-deletion handoff (#5602), physical Git removal never
runs inside the identity deletion transaction and never runs before identity
completion. Post-completion resource disposal uses per-resource version
conditional updates and per-root exclusive `intent_at`, re-checking original
ownership, registration hash, absence of sibling active registrations sharing
the same `filesystem_path`, checkout generation, live holders, and worktree
cleanliness before setting `intent_at` and again before invoking Git. If
`git worktree remove` returns a timeout, process error, or non-zero status
after `intent_at` is recorded, the worker verifies disk and fresh Git absence
first (`removed` when double-absent holds); only when `git worktree remove`
synchronously exited non-zero and post-failure verification proves the original
registered checkout generation and clean working tree remain intact does the
worker atomically roll back `intent_at` on that owned attempt and classify the
refusal as retryable `git_failed`—any unknown, timed-out, partially mutated, or
exit-0-without-double-absence outcome preserves `intent_at`, settles as
`removal_unconfirmed`, and never blindly replays `git worktree remove` (nor
does an explicit resource retry clear a previously recorded `intent_at`). A
recreated agent with the same ID never inherits old-incarnation worktree
registrations, authorizations, or active selections.

If the active worktree root itself is missing, the scheduler may switch the
agent to its own AgentHome without requiring repository identity evidence.
It still requires a matching durable root registration; cold startup does not
reconstruct or overwrite that evidence for a missing worktree. The scheduler
rechecks the binding, absence, AgentHome availability, and live execution,
task, and claim evidence at commit. A historical interjection or a settled
claim is not live work. A missing cwd beneath an existing worktree, an
unreadable path, or uncertain claim evidence does not authorize fallback.
The switch changes only the holder's selection; it neither archives
the original root nor changes Git, registry generation, or cleanup rules.

A `caller_admitted` result is historical for this check only if its activation
is settled or interrupted and any referenced parent turn is terminal. Missing
or conflicting evidence fails closed. This never clears an independent queue
claim, open attempt, or running or cancelling task. Startup retires stranded
admissions anchored to terminal parents as `invalid_or_stale`, recording the
activation and count in the same transaction. It leaves mixed activation
batches, scheduled or paused recovery, and replayable sources to their owners.

Automatic fallback does not pause dispatch or change queue admission. Original
inputs keep their priorities and authority. The model context in fallback
AgentHome identifies the missing directory along with its last-known
repository, branch, and commit, notes that safe cleanup is not assumed, and
asks the agent to revalidate the work before acting and explicitly switch or
create a verified workspace before project operations. The notice survives
restart; it is not an input and does not authorize work.

A registered linked worktree whose path is replaced, non-directory, removed
while still occupied on disk, or identity-mismatched does not block wake,
conversation, history inspection, wait-result delivery, or read-only status
queries, and triggers no automatic switch to AgentHome. Instead, live state
inspection marks the root `unavailable` while preserving its last-known
repository, branch, and commit, and project commands (`ExecCommand`,
`ExecCommandBatch`, `ApplyPatch`) targeting the unavailable root—or omitting
`workdir` while operating under a missing-root recovery notice—fail explicitly
with `execution_root_unavailable` and the last-known repository, branch, and
commit rather than redirecting to a default directory or `agent_home`.
Unresolved projection blocks report the reason, first observation, and
condition for release. Existing independent recovery pauses keep their
confirmation and queue rules.

### HTTP File API

`resolve_workspace_root` now looks up the registry instead of scanning agent
state. Accepts both `?root=` and `?execution_root_id=` query parameters. If
both are present their values must match. Canonical IDs are validated exactly
against the requested workspace; an ID with only a `canonical_root:` prefix is
not accepted.

The file-reference locator also uses registry tombstones when matching an
absolute path. It first selects the unique most-specific path-component match
and only then checks removal state, so a removed nested root cannot fall back
to a wider active root.

When matching absolute paths, the resolution root set is deduplicated by
normalized anchor path before the most-specific match. Distinct root ids may
point at the same directory (stale canonical-root backfills whose workspace
entry no longer exists, or the legacy shared `agent_home` alias next to a
canonical `agent_home:<id>` anchor); without deduplication every reference
below such a directory fails with `AmbiguousRoot`. One root claims each
anchor, chosen by priority: canonical `agent_home:<id>` live workspace
anchor, other live workspace anchors, non-removed registry entries, then
tombstoned entries; equal-priority collisions keep the first entry in
collection order. A tombstoned root that still uniquely claims its anchor
keeps returning 410.

### Provider Turn Resolver

`resolve_markdown_image_src` parses `?root=` from `workspace://` URIs and
resolves via `ExecutionSnapshot.execution_roots`, which is populated from
the registry for the agent's attached workspaces. The provider resolver checks
both the root ID and workspace ID and never substitutes the operator-visible
global registry for the execution snapshot.

## Security Model

- `execution_root_id` is an **opaque lookup key**. The resolver never parses
  embedded path information from it.
- Fabricating an ID does not grant filesystem access — the registry must
  contain a matching entry with a valid, existing path.
- Only roots registered through the trusted worktree lifecycle are
  resolvable.
- Removed worktree roots return 410 Gone, not the path.
- A root token owned by another workspace is rejected rather than resolved by
  token alone.

## Backward Compatibility

- All existing `workspace://` URIs without `?root=` continue to resolve to
  the canonical workspace anchor.
- `ExecutionSnapshot.execution_roots` defaults to empty vec; existing
  deserialization is unaffected.
- The HTTP file API `?execution_root_id=` query param continues to work.
