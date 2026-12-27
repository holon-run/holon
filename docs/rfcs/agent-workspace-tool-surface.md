---
title: RFC: Agent Workspace Tool Surface
date: 2026-07-18
status: accepted
issue:
  - 1224
  - 5839
---

# RFC: Agent Workspace Tool Surface

## Summary

Holon exposes workspace lifecycle through explicit binding, activation, and
worktree-artifact operations while preserving the invariant that every agent
always has one active workspace.

The model-facing tool family is:

- `GetWorkspaceState`
- `AttachWorkspace`
- `DetachWorkspace`
- `SwitchWorkspace`
- `CreateWorktree`
- `RemoveWorktree`

`UseWorkspace` remains as a compatibility alias during migration. New
workflows should not use it to attach repositories or create isolated roots.

## Lifecycle Model

Workspace state has three independent layers:

1. **Binding**: which workspace identities the agent may use.
2. **Active projection**: the workspace, execution root, and `cwd` currently
   used by file and command tools.
3. **Worktree artifact**: a durable Git worktree identity with provenance,
   branch metadata, lifecycle state, and cleanup evidence.

Switching projections does not detach bindings or remove artifacts. Detaching
a binding does not remove artifacts. Removing an artifact does not forget the
workspace identity.

`agent_home` is the permanent fallback binding and active projection. It cannot
be detached.

## Shared use

The [registry rollout](./workspace-execution-root-registry.md#usage-and-access)
defines when shared writes become available. Binding grants no additional
access by virtue of another agent using the same root. Activation selects a
projection, not a reservation. Report `read` or `write` intent separately
from effective access. Two authorized writers may see each other and a
conflict warning; neither must confirm, queue, or switch to another worktree.
Changes can interfere. Use separate worktrees when isolation matters.

An unavailable source root does not prevent inspection, explicit detach or
switch to a verified destination. Preserve the AgentHome detach rules. A
failed switch leaves the binding unchanged. Never silently reroute a project
command, adopt a replacement directory, or recreate a missing worktree.
Identify the affected root and suggest inspection, switching, or explicit
creation. A concurrent execution still protects its original root.

## Read Surface

`GetWorkspaceState` (along with `GET /api/control/agents/{agent_id}/workspace/state`
and `holon workspace status`) returns attached bindings, the active projection,
registered execution roots, worktree provenance and lifecycle metadata, current
users, the basis for each reference, and Git cleanup evidence when available.
Distinguish an incomplete inspection from an empty user list.

All three surfaces accept three unified boolean options that default to `false`:

- `include_removed` (CLI `--include-removed`): omit historical soft-deleted
  (`removed`) execution-root tombstones by default, except when the agent's
  `active` projection currently points to that exact `(workspace_id,
  execution_root_id)` pair and the root is already visible to the agent. Missing,
  unavailable, and retained-dirty non-removed roots remain visible by default.
  Passing `include_removed=true` returns all visible historical tombstones;
  removed tombstones never trigger Git probes or usage queries.
- `include_git_status` (CLI `--git-status`): skip per-worktree `git status`
  working-tree scans by default (`0` `git status` subprocesses), preserving only
  durable historical `last_cleanup` evidence on available roots rather than
  synthesizing `"clean"`. Passing `include_git_status=true` inspects live
  per-worktree working-tree dirty state (`clean` or `dirty`, changed files, and
  lock notes).
- `refresh` (CLI `--refresh`): bypass the `RuntimeHost` short-lived read-only Git
  display cache. Passing `refresh=true` alone (`include_git_status=false`) still
  executes `0` `git status` subprocesses and refreshes only worktree inventory
  and common-dir marker tables; combining `include_git_status=true` and
  `refresh=true` (`--git-status --refresh`) forces fresh live `git status`
  inspections.

The result is derived from durable runtime state inside a short read snapshot
that is released before any Git or filesystem inspection, and is strictly
scoped to `attached_workspaces` or worktrees registered by the exact `(agent_id,
identity_incarnation)` (`active` is never an authorization grant). Linked
worktree artifacts report live `availability` (`available`, `removed`, or
`unavailable`): actively removed tombstones report `removed`; missing
directories (including lingering Git records), moved directories, replaced
directories, and identity mismatches report `unavailable` without inferring safe
cleanup and without overwriting last-known branch or commit metadata. Pure state
reads trigger no recovery mutation.

Across agents on the same `RuntimeHost`, display reads share a bounded,
short-TTL (`15s`), singleflight read-only Git inspection cache for `git
--no-optional-locks worktree list --porcelain`, common-dir generation marker
scans, and opt-in `git --no-optional-locks status --porcelain=v1
--untracked-files=all` results, fenced by monotonic epochs that advance on
`refresh=true` and on workspace/worktree mutations (`AttachWorkspace`,
`DetachWorkspace`, `SwitchWorkspace`, `CreateWorktree`, `RemoveWorktree`, and
task/deletion/reconciliation worktree archival). Callers after an invalidation or
`refresh=true` never join an older in-flight query, late older results never
overwrite newer entries, errors are never cached across requests or served via
stale fallback, and warm `git status` cache hits preserve the original
`inspected_at` observation timestamp. Every read still checks agent visibility
and verifies real-time filesystem directory presence, `.git` link metadata, and
live worktree generation off the async worker before accepting any cached
inventory or status entry; legacy roots without a generation token never reuse
cached `git status` across requests. Display Git commands share bounded
concurrency across workspaces and terminate/reap their process group on timeout
or cancellation. Destructive cleanup, handoff, reconciliation, and admission
operations never read this display cache and always perform their own fresh,
strict safety checks.

Content-free `workspace.state.*` attribution stages distinguish initial agent
lock wait and clone, registry reads, Git inventory and status, usage reads,
and serialization/model rendering. Git timings include execution preparation,
subprocess execution and parsing; list attempts count only actual inventory
loads, status attempts only actual per-root status reads. The total stage covers
state assembly only. Serialization and rendering measure delivery preparation,
with rendering including payload clone/deserialization and budget retries,
not result persistence or provider consumption. Timers include
failed/cancelled attempts, nested durations overlap, and counts are cumulative
non-transactional diagnostics rather than per-request latency percentiles.

`holon workspace list` is a separate, read-only control-plane registry query.
It reads workspace entries, bindings and the active workspace without inspecting
Git or the memory index. The default view is the caller's own binding set;
`--agent <id>` requests an authorized target's bindings and active workspace.
`--all` requests the authorized daemon-wide registry, including unbound entries,
with no active workspace. The flags are mutually exclusive, do not change caller
identity, and do not broaden the `GetWorkspaceState` tool's scope.

## Binding Surface

`AttachWorkspace { path }` discovers the stable workspace anchor and creates an
agent binding without changing the active projection.

For Git repositories, a repository subdirectory is normalized to its worktree
root. A linked worktree is normalized to the canonical repository identity;
the linked root remains a projection of that workspace rather than becoming a
new workspace.

`DetachWorkspace { workspace_id }` removes one agent-local binding and does not
delete directories, branches, or worktrees. If the target is active, the
runtime first switches atomically to `agent_home`. If that switch fails, the
binding is unchanged. Retained artifacts remain durably discoverable.

`agent_home` returns `protected_workspace`.

## Activation Surface

`SwitchWorkspace` activates an existing target:

```text
SwitchWorkspace {
  workspace_id?: string,
  execution_root_id?: string,
  path?: string,
  cwd?: string
}
```

Exactly one selector is required.

- `workspace_id` activates the canonical root of an attached workspace.
- `execution_root_id` activates a registered, non-removed projection.
- `path` discovers an existing canonical or linked-worktree projection, but
  does not attach a new repository.
- `cwd` must remain inside the resolved execution root.

Repository subdirectories resolve to the worktree root while retaining the
requested subdirectory as the default `cwd`. Linked worktrees resolve through
the shared Git common directory to an already attached origin workspace.

`SwitchWorkspace` never creates or removes a worktree. Repeating the active
target is an idempotent no-op.

## Worktree Creation

`CreateWorktree` creates or safely reuses a linked worktree:

```text
CreateWorktree {
  workspace_id: string,
  branch: string,
  base_ref: string,
  label?: string,
  path?: string,
  activate?: bool = true,
  on_existing?: "reuse" | "error" = "reuse"
}
```

Before mutation, the runtime resolves `base_ref` to a commit and records both
the requested ref and resolved commit.

When exactly one live linked worktree already checks out `branch`,
`on_existing="reuse"` registers or refreshes that artifact and may activate it.
Reuse never applies `base_ref`, resets, forces, moves, or recreates the branch.
The result explicitly reports `disposition="reused"`, branch tip, worktree
identity, and `base_ref_applied=false`.

Branch-only existence, canonical-checkout occupancy, multiple candidates,
missing backing paths, and identity mismatches return structured conflicts
without changing Git or active state.

New worktrees use runtime-generated paths unless an absolute `path` selects
the exact target directory. An explicit `path` must be an absolute filesystem
path: relative paths, `~`, and environment variables are not resolved, and
omitted, null, or blank values keep the runtime-managed default root and
naming. `label` remains a readable naming hint and never moves an explicit
target. Existing targets (including empty directories) and identities that
collide with the canonical root, another worktree, or a registered execution
root are rejected as structured conflicts before any Git mutation, without
cleanup or relocation of existing content. With `on_existing="reuse"`, an
explicit path is honored only when its normalized identity matches the unique
live worktree for the branch; otherwise the request returns a structured
conflict instead of silently reusing a different location. Explicit-path
worktrees enter the same registration, usage, activation, and
safety-removal lifecycle; removal never touches the parent directory or
adjacent files.

Creation and activation are separate internal transitions; activation
failure retains the created artifact for later inspection or switching.

## Worktree Removal

`RemoveWorktree` removes a registered linked worktree:

```text
RemoveWorktree {
  execution_root_id?: string,
  path?: string,
  return_to?: "canonical" | "agent_home" | execution_root_id | attached_path,
  branch_policy?: "keep" | "delete_if_merged" = "keep",
  merged_into?: git_ref
}
```

Exactly one of `execution_root_id` or `path` is required. Paths must resolve to
a unique registered worktree in a workspace already attached to the caller;
ID selectors enforce the same binding scope, including removed artifacts.
Removal never implicitly attaches a workspace.

`RemoveWorktree` belongs to `LocalEnvironment`, available by default to
supervised children as well as independent agents. Within an attached workspace,
creators, supervisors, peers, and cleanup agents use the same removal rules.
Artifact creator and historical authorization metadata remain provenance, not
cleanup admission requirements. No cleanup grant or supervisor role is needed.
The host-local shell environment is not a strong filesystem isolation boundary;
the native operation provides safety checks, audit, and registry consistency.
A clean and unoccupied worktree is mechanically removable, not necessarily
abandoned: agents must still respect their task scope.

For explicit removal, the runtime validates the selected live checkout as
specified by the [registry](./workspace-execution-root-registry.md). Automatic
cleanup additionally requires proof of the original generation. The runtime
refuses canonical roots, arbitrary directories, force removal, dirty or
untracked or ignored files, dirty submodules, locked worktrees, and roots
still referenced by another selection, task or execution. Git stashes are
shared across the repository, so they neither block removal nor change when
the runtime removes a linked worktree.

An active target requires `return_to`. All read-only identity, usage,
active-task, dirty/untracked/ignored, and reachability checks complete
before the switch. After the switch, the shared runtime registry atomically
checks for remaining references and acquires the cleanup lease. Uncertain
use blocks removal. The lease prevents new use until removal and tombstoning
finish or the operation aborts safely; it is not a writer lock.

`branch_policy="keep"` removes only the worktree. `delete_if_merged` deletes
the branch only after proving its tip is an ancestor of `merged_into`.
Detached HEAD removal requires an equivalent reachability proof.

Runtime-created and shell-created worktrees use the same explicit safety
checks. Provenance affects defaults and automatic recovery, not whether an
explicitly registered artifact may be inspected or safely removed.

Successful removal soft-deletes the execution-root entry and records structured
audit evidence. Dirty or unverifiable targets are retained with changed-file or
inspection-failure evidence. Re-creating a worktree at a previously removed path
allocates a new execution-root generation; old artifact IDs remain tombstones.

## Compatibility

`UseWorkspace` remains dispatchable while callers migrate:

- it is hidden from the model-facing catalog;
- historical direct selection and path-based implicit attach remain
  dispatch-compatible;
- historical `mode="isolated"` and `isolation_label` remain
  dispatch-compatible;
- all compatibility results direct callers to `AttachWorkspace`,
  `SwitchWorkspace`, or `CreateWorktree`.

The compatibility result includes a deprecation summary. No new workflow or
prompt guidance should introduce `UseWorkspace`.

CLI `workspace exit` means switch to `agent_home`. CLI `workspace detach`
shares the binding transition with `DetachWorkspace`. Neither operation removes
worktrees.

## Audit Contract

Workspace operations record structured events for binding attach/detach,
projection switch, worktree create/reuse, cleanup retained/removed/failed,
branch retention/deletion, and compatibility alias use.

Audit payloads include workspace and execution-root identities and do not use
untrusted path input as an authorization decision.

