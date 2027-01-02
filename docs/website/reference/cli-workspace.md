---
title: "CLI: Workspaces and worktrees"
summary: CLI commands for inspecting and switching agent workspaces and managing worktrees.
order: 10.3
---

# CLI: Workspaces and worktrees

CLI commands for inspecting and switching agent workspaces and managing worktrees.

See the [CLI reference](./cli.md) for the command tree.

## Workspace management

```bash
holon workspace status --agent reviewer
holon workspace status --agent reviewer --include-removed --git-status
holon workspace switch --agent reviewer --workspace-id ws_1234567890
holon workspace switch --agent reviewer --execution-root-id git_worktree_root:ws_1:/repo/path
holon workspace switch --agent reviewer --path /home/user/src/project --cwd /home/user/src/project/crates
holon workspace worktree list --agent reviewer
holon workspace worktree create --agent reviewer --workspace-id ws_1234567890 --branch fix-issue --base-ref origin/main
holon workspace worktree create --agent reviewer --workspace-id ws_1234567890 --branch fix-issue --base-ref origin/main --no-activate --on-existing error
holon workspace worktree remove --agent reviewer --execution-root-id git_worktree_root:ws_1:/repo/path --return-to agent_home
holon workspace worktree remove --agent reviewer --path /home/user/worktrees/project/fix-issue --branch-policy delete-if-merged --merged-into origin/main
```

`holon workspace status` reads the target agent's workspace state through
`GET /api/control/agents/{agent_id}/workspace/state` and prints the same
`WorkspaceStateResult` payload as the `GetWorkspaceState` built-in tool
(attached workspaces, active projection, execution roots, occupancies). By
default it omits historical soft-deleted (`removed`) execution-root tombstones
(except an active projection tombstone that is visible to the agent) and skips
live `git status` checks on linked worktrees. `--include-removed` includes
those historical tombstones, `--git-status` runs the live per-worktree checks,
and `--refresh` bypasses the host's short-lived read-only Git display cache.
`--refresh` alone refreshes worktree inventory and marker scans without running
`git status`.
`holon workspace switch` activates an attached workspace, a registered
execution root, or a path inside an attached workspace through
`POST /api/control/agents/{agent_id}/workspace/switch` with the same runtime
validation as the `SwitchWorkspace` tool: exactly one of `--workspace-id`,
`--execution-root-id`, or `--path`, with optional `--cwd`. A relative `--path`
resolves from the CLI working directory, never the daemon's. The built-in tools
are not removed by these commands.

`holon workspace worktree list` reads the read-only worktree task summary
route (`GET /api/agents/{agent_id}/worktree-summary`, `{agent_id, summary}`);
it summarizes worktree-backed tasks, not the registered-worktree registry.
`holon workspace worktree create` mirrors the `CreateWorktree` tool over
`POST /api/control/agents/{agent_id}/worktrees`: `--workspace-id`,
`--branch`, and `--base-ref` are required; the new worktree is activated by
default (`--no-activate` opts out); `--on-existing reuse` (default) safely
reuses one unambiguous live worktree for the branch without resetting it,
while `--on-existing error` fails closed on any existing worktree.
`holon workspace worktree remove` mirrors the `RemoveWorktree` tool over
`POST /api/control/agents/{agent_id}/worktrees/remove` with exactly one of
`--execution-root-id` or `--path`, an optional `--return-to` (required when
removing the active root), and `--branch-policy keep` (default) or
`delete-if-merged` (which may set `--merged-into`). Removal keeps refusing
dirty, locked, unregistered, canonical, or occupied roots and retains
unmerged branches.

All five commands accept `--agent <AGENT_ID>` (in agent mode, omitting it
targets the declared caller) and `--output auto|json|text` (`auto` chooses
JSON for non-TTY or agent-mode invocations and human text otherwise). They
are peer control-plane commands: a declared caller is a trace, not an
authorization grant, and admission is independent of the declaration.
Malformed `HOLON_CALLER_*` context fails closed before any request is sent.
