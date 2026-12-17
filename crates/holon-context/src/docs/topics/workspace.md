# Workspace & Worktree Lifecycle

Every agent has one explicit active workspace defining the instruction root (`AGENTS.md` / `CLAUDE.md`), default `ExecCommand` working directory, and relative `ApplyPatch` base. `agent_home` is the fallback for agent-local state, not project source trees.

## Native Tools & CLI Equivalents

- `GetWorkspaceState` — inspect attached workspaces, execution roots/worktrees, active selection, and occupancy when uncertain.
- `holon workspace status [--agent <id>]` — control-plane read of the same state (`GET /api/control/agents/{agent_id}/workspace/state`); the tool stays available.
- `AttachWorkspace` / `holon workspace attach <path>` — register a workspace binding without switching focus.
- `SwitchWorkspace` — activate an attached workspace or execution root by `workspace_id`, `execution_root_id`, or `path` without attaching or creating worktrees (`holon workspace exit` returns focus to `agent_home`).
- `holon workspace switch [--agent <id>] --workspace-id <id> | --execution-root-id <id> | --path <dir> [--cwd <dir>]` — control-plane switch with the same validation (`POST /api/control/agents/{agent_id}/workspace/switch`); exactly one selector.
- `CreateWorktree` (`workspace_id`, `branch`, `base_ref`) — create and activate an isolated git worktree by default, reusing a unique live worktree for that branch and failing closed on conflicts.
- `holon workspace worktree create [--agent <id>] --workspace-id <id> --branch <name> --base-ref <ref> [--label <label>] [--path <dir>] [--no-activate] [--on-existing reuse|error]` — the same creation semantics over the control plane (`POST /api/control/agents/{agent_id}/worktrees`).
- `RemoveWorktree` — remove a clean, unoccupied non-canonical worktree (`return_to` is required when removing the active root).
- `holon workspace worktree remove [--agent <id>] (--execution-root-id <id> | --path <dir>) [--return-to <id|path>] [--branch-policy keep|delete-if-merged] [--merged-into <ref>]` — registered-worktree removal with unchanged occupancy and unmerged-branch protections (`POST /api/control/agents/{agent_id}/worktrees/remove`).
- `holon workspace worktree list [--agent <id>]` — read the agent's worktree task summary (`GET /api/agents/{agent_id}/worktree-summary`); it summarizes worktree-backed tasks, not the registered-worktree registry.
- `DetachWorkspace` / `holon workspace detach <workspace_id>` — remove a workspace binding (returning to `agent_home` if active) without deleting retained worktrees on disk.

The `status`, `switch`, and `worktree` command families (`worktree` has `create`, `remove`, and `list` subcommands) accept `--agent <id>` (agent mode defaults to the declared caller itself) and `--output auto|json|text`. They are peer control-plane operations: declared caller context is a trace, not authorization, and admission is independent of the declaration.

## Subprocess Working Directory & File References

- Shell `cd` inside `ExecCommand` affects only that subprocess and never updates the runtime active workspace, scoped instructions, or relative `ApplyPatch` base.
- Match file references to one of the four delivery surfaces (`delivery_contract`):
  - Active `workspace`: relative repo paths (`src/lib.rs`, `src/lib.rs:42`).
  - `agent_home`: agent-home-relative paths (`memory/self.md`, `media/generated/plot.png`) labeled as `agent_home`.
  - `runtime_artifact`: durable task/evidence log or artifact references.
  - `external_local_path`: explicit absolute paths outside workspace and `agent_home` when local filesystem paths are meaningful to the recipient.
