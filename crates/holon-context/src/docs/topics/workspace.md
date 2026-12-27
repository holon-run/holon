# Workspace & Worktree Lifecycle

Every agent has one explicit active workspace defining the instruction root (`AGENTS.md` / `CLAUDE.md`), default `ExecCommand` working directory, and relative `ApplyPatch` base. `agent_home` is the fallback for agent-local state, not project source trees.

## CLI & Native Tool Equivalents

On shell-enabled agents (`ExecCommand` available), the 6 workspace/worktree native tools are hidden from model tool specs in favor of the `holon workspace` CLI below; no-shell profiles retain any policy-allowed native tools, and the runtime keeps them dispatchable for compatibility.

- `holon workspace status [--agent <id>] [--include-removed] [--git-status] [--refresh]` (native: `GetWorkspaceState`) — inspect attached workspaces, execution roots/worktrees (omitting inactive soft-deleted tombstones and per-worktree `git status` scans by default), active selection (`intent: read|write`, `exclusive: false`, independent `effective_access`), and derived non-exclusive usage (`GET /api/control/agents/{agent_id}/workspace/state`).
- `holon workspace attach <path>` (native: `AttachWorkspace`) — register a workspace binding without switching focus.
- `holon workspace switch [--agent <id>] --workspace-id <id> | --execution-root-id <id> | --path <dir> [--cwd <dir>] [--intent read|write] [--exclusive false]` (native: `SwitchWorkspace`) — activate an attached workspace or execution root without attaching or creating worktrees (`POST /api/control/agents/{agent_id}/workspace/switch`; exactly one selector; `holon workspace exit` returns focus to `agent_home`). Writes are non-exclusive (`exclusive: false`): concurrent authorized writers can share a root and changes can interfere; explicit exclusivity requests are rejected before mutation.
- `holon workspace worktree create [--agent <id>] --workspace-id <id> --branch <name> --base-ref <ref> [--label <label>] [--path <dir>] [--no-activate] [--on-existing reuse|error]` (native: `CreateWorktree`) — create and activate a separate linked git worktree by default (use separate worktrees when filesystem isolation from concurrent writers matters), reusing a unique live worktree for that branch and failing closed on conflicts (`POST /api/control/agents/{agent_id}/worktrees`).
- `holon workspace worktree remove [--agent <id>] (--execution-root-id <id> | --path <dir>) [--return-to <id|path>] [--branch-policy keep|delete-if-merged] [--merged-into <ref>]` (native: `RemoveWorktree`) — remove a clean, unreferenced non-canonical worktree (`--return-to` is required when removing the active root; `POST /api/control/agents/{agent_id}/worktrees/remove`).
- `holon workspace worktree list [--agent <id>]` — read the agent's worktree task summary (`GET /api/agents/{agent_id}/worktree-summary`); it summarizes worktree-backed tasks, not the registered-worktree registry.
- `holon workspace detach <workspace_id>` (native: `DetachWorkspace`) — remove a workspace binding (returning to `agent_home` if active) without deleting retained worktrees on disk.

The `status`, `switch`, and `worktree` command families (`worktree` has `create`, `remove`, and `list` subcommands) accept `--agent <id>` (agent mode defaults to the declared caller itself) and `--output auto|json|text`. They are peer control-plane operations: declared caller context is a trace, not authorization, and admission is independent of the declaration.

## Subprocess Working Directory & File References

- Shell `cd` inside `ExecCommand` affects only that subprocess and never updates the runtime active workspace, scoped instructions, or relative `ApplyPatch` base.
- Match file references to one of the four delivery surfaces (`delivery_contract`):
  - Active `workspace`: relative repo paths (`src/lib.rs`, `src/lib.rs:42`).
  - `agent_home`: agent-home-relative paths (`memory/self.md`, `media/generated/plot.png`) labeled as `agent_home`.
  - `runtime_artifact`: durable task/evidence log or artifact references.
  - `external_local_path`: explicit absolute paths outside workspace and `agent_home` when local filesystem paths are meaningful to the recipient.
