---
title: Workspaces and execution environments
summary: Workspace, execution root, and worktree binding, switching, and isolation contracts.
order: 30
---

# Workspaces and execution environments

For the model, see [Workspaces](/concepts/workspaces.md); for the procedure,
see [Work in a workspace or worktree](/guides/work-with-workspaces.md).
Internal invariants are in the
[Workspace and execution spec](/spec/workspace-and-execution.md).
Every agent has one active workspace, which can use a canonical root or a
registered worktree projection.

## What a Workspace Defines

| Concern | Set by workspace |
|---------|-----------------|
| Instruction root | Where `AGENTS.md` and policy files resolve |
| Execution root | Default working directory for commands in the active projection |
| ApplyPatch target | Base for relative patch paths; explicit absolute paths remain explicit targets |
| Memory scope | Workspace-scoped episode records and indexes |

## Workspace vs Shell Directory

See [Workspaces](/concepts/workspaces.md) for the scope distinction.

| Action | Effect |
|--------|--------|
| `cd /other` in shell | Only affects that command |
| `AttachWorkspace` | Adds a workspace binding without switching |
| `SwitchWorkspace` | Changes active workspace for subsequent operations |
| `holon workspace attach /path` | Attaches a binding for a path; does not switch the active workspace |

## Workspace Commands

### List

`holon workspace list [--agent <id> | --all]` reads the daemon's workspace
registry without changing any binding or projection.

- In agent mode, omitting both options lists the caller's effective bindings
  and marks its active workspace. Without an ambient agent, choose a view
  explicitly.
- `--agent <id>` shows the specified agent's bindings and active workspace.
- `--all` shows each visible registration once, including unbound workspaces.
  There is no global active workspace.

The options select a view, not a caller identity. Control-plane read permissions
still apply; an unauthorized or unknown target never falls back to the global
view. Listing neither grants workspace access nor depends on the memory index.

### Status

`holon workspace status [--agent <id>] [--include-removed] [--git-status]
[--refresh] [--output auto|json|text]` reads the
target agent's workspace state through
`GET /api/control/agents/{agent_id}/workspace/state`. It returns the same
`WorkspaceStateResult` payload as the `GetWorkspaceState` built-in tool: the
active workspace projection (`intent: read|write`, `exclusive: false`, and
independent `effective_access`), execution root and cwd, attached workspaces,
registered worktrees, and derived non-exclusive usage (`usage`, including
concurrent-writer warnings and completeness). When connected to an older
server lacking `workspace_capabilities.non_exclusive_write`, the CLI marks
legacy or unknown semantics instead of assuming shared writes. The built-in
tool is not removed.
By default, historical soft-deleted (`removed`) execution-root tombstones are
omitted (an active projection tombstone visible to the agent is always
retained), and linked worktrees report durable historical `last_cleanup`
evidence instead of live Git checks. `--include-removed` includes historical
tombstones, `--git-status` runs live per-worktree `git status` checks, and
`--refresh` bypasses the host's short-lived read-only Git display cache;
`--refresh` alone refreshes worktree inventory and marker scans without running
`git status`.

### Switch

`holon workspace switch [--agent <id>] (--workspace-id <id> |
--execution-root-id <id> | --path <dir>) [--cwd <dir>] [--intent read|write]
[--exclusive false]` activates an attached workspace, a registered execution
root, or a path inside an attached workspace through
`POST /api/control/agents/{agent_id}/workspace/switch`.
Exactly one selector is required, and the runtime validation of the
`SwitchWorkspace` tool applies unchanged: the target must already be attached
or registered; switch never attaches a repository. Writes are non-exclusive
(`exclusive: false`): multiple authorized writers can share the same root and
changes can interfere—use a separate worktree via `holon workspace worktree
create` when isolation matters. Requests asking for exclusivity
(`--exclusive true` or legacy `access_mode: "exclusive_write"`) are rejected
before any state mutation. Use `--workspace-id agent_home` to return focus to
the agent home workspace.

### Worktree list, create, and remove

`holon workspace worktree list [--agent <id>]` reads the read-only summary
route `GET /api/agents/{agent_id}/worktree-summary`.

`holon workspace worktree create [--agent <id>] --workspace-id <id> --branch
<name> --base-ref <ref> [--label <label>] [--path <dir>] [--no-activate]
[--on-existing reuse|error]` mirrors the `CreateWorktree` tool over
`POST /api/control/agents/{agent_id}/worktrees`. Use separate worktrees when
filesystem isolation from concurrent writers matters. Creation activates the
worktree by default; `--on-existing reuse` (the default) reuses one
unambiguous live worktree for the branch without resetting it.

`holon workspace worktree remove [--agent <id>] (--execution-root-id <id> |
--path <dir>) [--return-to <id|path>] [--branch-policy keep|delete-if-merged]
[--merged-into <ref>]` mirrors the `RemoveWorktree` tool over
`POST /api/control/agents/{agent_id}/worktrees/remove`. The
registered-worktree validation, live-reference checks, and unmerged-branch
protection of the shared removal path apply unchanged.

### Attach

`holon workspace attach [--agent <id>] <path>`

This discovers or creates a workspace record for the directory and binds it to
the agent. Attaching does not by itself change the active workspace; activate
it with `SwitchWorkspace` when you are ready to work there. The binding
persists across sessions.

### Exit

`holon workspace exit [--agent <id>]` returns to the agent's home workspace.

After confirmed loss of a project worktree, automatic fallback to AgentHome
does not resume scheduling. An operator can explicitly confirm the fallback
with `holon workspace exit --agent <id> --confirm-agent-home-recovery`. This
resumes control turns, not pending work for the lost project root. Provide a
valid project workspace or path and have the agent verify an explicit
`SwitchWorkspace` before resuming that work. Repeating the confirmation is a
no-op. The control API uses `confirm_agent_home_recovery: true` and requires
trusted local control or an explicit operator bearer credential.

### Detach

`holon workspace detach [--agent <id>] <workspace-id>` removes the target
agent's binding. An active target returns to agent home first.

Detaching does not delete project files or retained worktree artifacts.
Memory and episode records associated with the workspace are preserved.

### Reconcile stale worktree registrations

`holon workspace reconcile <workspace-id> [--apply]` is an operator command for
one registered project workspace. Without `--apply`, it previews each worktree
registration without writing anything. Applying checks the live evidence again
and archives only registrations whose checkout and Git administration are
proven absent and whose root is not in use. It never removes files, changes
branches, or runs Git cleanup.

The JSON report includes a batch ID, per-root outcomes with next steps, and a
summary. Applied batches are audited. If interrupted, rerun the same workspace:
archived roots are reported as `already_removed`. A live reference (an active
selection, a nonterminal task, or a live execution) or a pending operation
blocks archival; resolve the reported blocker before retrying. If a legacy
registration predates repository-instance evidence and its directory still
exists, both preview and apply report `repository_identity_unproven` and leave
it unchanged; when the path and Git administration are absent and no registered
repository inventory lists that path, `--apply` can retire the stale registry
record without mutating files or Git. Externally moved worktrees
(`worktree_moved`) and replaced or identity-mismatched checkouts
(`checkout_identity_mismatch`) are reported as `uncertain` and are never
followed or archived automatically.

## Worktree Isolation

`CreateWorktree` creates a managed linked worktree from an explicit attached
workspace, branch, and base ref:

| Field | Contract |
|-------|----------|
| `workspace_id` | Required attached repository workspace |
| `branch` | Required branch to check out |
| `base_ref` | Required starting ref for a new worktree |
| `activate` | Defaults to `true` |
| `on_existing` | `reuse` or `error`; reuse requires one unambiguous live worktree and does not reset it |
| `label` | Optional descriptive label |

`RemoveWorktree` accepts exactly one of `execution_root_id` or `path`.
Removal refuses dirty, locked, unregistered, canonical, or live-referenced
roots (active selections, nonterminal tasks, or live executions). For missing
paths, only verified registry retirement by ID is allowed—never physical
removal—and a removed ID never targets a replacement checkout.
Removing an active root requires `return_to`. `branch_policy` is `keep` or
`delete_if_merged`; the latter can use `merged_into` to name the comparison ref.
See the [workspace guide](/guides/work-with-workspaces.md) for safe cleanup.

### Worktree availability and agent lifecycle

During workspace state inspection, live worktree availability is classified as
`available`, `removed`, or `unavailable`. Persisted registrations that have not
been inspected live report no availability value. Externally moved worktrees
and replaced or identity-mismatched checkouts are classified as `unavailable`
and are not followed automatically.

Agent lifecycle is decoupled from linked worktree availability: a `removed` or
`unavailable` linked worktree does not stop or delete the agent; waking,
conversation, and control-plane access continue. There is no transparent
remount-on-wake; reattaching a worktree is an explicit action.

Idle agents remain stoppable even when their worktree is missing or
unavailable; housekeeping is not blocked by it.

## Agent Home vs Project Workspace

See [Workspaces](/concepts/workspaces.md) for their roles and
[Customize an agent](/guides/customize-agent.md) for choosing where to put
guidance. Agent home normally lives at `~/.holon/agents/<agent-id>/`; use
runtime-reported paths when `HOLON_HOME` or the active projection differs.

## Agent Workspace Tools

- `GetWorkspaceState({})` — inspect bindings, active projection, worktrees, and derived non-exclusive usage
- `AttachWorkspace({ path: "/repo" })` — attach without switching
- `SwitchWorkspace({ workspace_id: "ws_..." })` — activate a canonical root
- `SwitchWorkspace({ execution_root_id: "..." })` — activate a retained worktree
- `SwitchWorkspace({ workspace_id: "agent_home" })` — return to agent home
- `CreateWorktree(...)` — create or safely reuse a linked worktree
- `RemoveWorktree(...)` — clean-only registered cleanup
- `DetachWorkspace({ workspace_id: "ws_..." })` — remove a binding; active targets first return to agent home

`UseWorkspace` remains a hidden compatibility alias for historical calls.
`SwitchWorkspace` accepts exactly one selector: `workspace_id`,
`execution_root_id`, or `path`, with optional `cwd`. It only activates an
existing binding or registered projection; it does not attach a repository.
Shell `workdir` and `cd` do not change that activation.

## See Also

- [Runtime Model](/concepts/runtime-model.md) — Workspace lifecycle in the runtime
- [CLI Reference](/reference/cli.md) — All workspace commands
- [Agent Templates](/reference/agent-templates.md) — How templates initialize agent homes
