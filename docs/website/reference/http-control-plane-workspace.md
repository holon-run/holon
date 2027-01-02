---
title: "HTTP: Workspaces, worktrees, and desktop integration"
summary: HTTP endpoints for agent workspaces, managed Git worktrees, file reference resolution, and desktop integration.
order: 20.6
---

# HTTP: Workspaces, worktrees, and desktop integration

Inspect, attach, switch, exit, or detach agent workspaces, create and remove managed Git worktrees, resolve file references, and reveal files through desktop integration.

See [HTTP control plane](./http-control-plane.md) for authentication, ingress trust boundaries, and discovery endpoints.

## Workspaces

**`POST /api/control/agents/:id/workspace/attach`** — Attach workspace

```json
{ "path": "/path/to/workspace" }
```

**`POST /api/control/agents/:id/workspace/exit`** — Exit current workspace

Returns to the agent home workspace. Accepts an optional body:

```json
{ "authority_class": "operator_instruction" }
```

**`POST /api/control/agents/:id/workspace/detach`** — Detach workspace

Removes a workspace registration without switching. Request body:

```json
{ "workspace_id": "ws-abc123", "authority_class": "operator_instruction" }
```

**`GET /api/control/agents/:id/workspace/state`** — Workspace state

Reads the target agent's active workspace, execution root, cwd, attached
workspaces, registered worktrees, and occupancy. Returns the same
`WorkspaceStateResult` payload as the `GetWorkspaceState` built-in tool; the
tool is not removed.
Optional query parameters control tombstones, live Git checks, and cache
refresh: `include_removed=true` includes historical soft-deleted (`removed`)
execution-root tombstones (an active projection tombstone visible to the agent
is always retained); `include_git_status=true` runs live per-worktree
`git status` checks on available linked worktrees instead of returning durable
historical `last_cleanup` evidence only; and `refresh=true` bypasses the host's
short-lived read-only Git display cache. `refresh=true` alone refreshes worktree
inventory and marker scans without running `git status`.

**`POST /api/control/agents/:id/workspace/switch`** — Switch workspace

Activates an attached workspace, registered execution root, or path inside an
attached workspace with the `SwitchWorkspace` tool's runtime validation.
Exactly one selector:

```json
{ "workspace_id": "ws-abc123" }
```

`execution_root_id` or `path` replace `workspace_id` as the selector;
optional `cwd` narrows the working directory.

## Git worktrees

**`GET /api/agents/:id/worktree-summary`** — Worktree summary

Returns managed worktree entries for the agent's workspace.

**`POST /api/control/agents/:id/worktrees`** — Create worktree

Mirrors the `CreateWorktree` built-in tool:

```json
{
  "workspace_id": "ws-abc123",
  "branch": "fix-issue",
  "base_ref": "origin/main",
  "label": "optional label",
  "path": "/absolute/optional/path",
  "activate": true,
  "on_existing": "reuse"
}
```

`activate` defaults to `true`; `on_existing` is `reuse` (default) or `error`.

**`POST /api/control/agents/:id/worktrees/remove`** — Remove worktree

Mirrors the `RemoveWorktree` built-in tool. Exactly one of `execution_root_id`
or `path`:

```json
{ "execution_root_id": "git_worktree_root:ws-abc123:/repo/path" }
```

Optional `return_to` (required when removing the active root),
`branch_policy` (`keep` default, or `delete_if_merged`), and `merged_into`.
Registered-worktree validation, occupancy checks, and unmerged-branch
protection apply unchanged.

Workspace control client errors are domain-classified: unknown workspace or
execution-root selectors return 404 (`workspace_not_found`,
`execution_root_not_found`), state mismatches such as an unattached workspace
return 409 (`workspace_not_attached`), and invalid arguments such as an
unresolvable `base_ref` return 400. Only unexpected internal failures keep the
500 `runtime_error` envelope.

## Workspace & Desktop integration

**`POST /api/file-references/resolve`** — Batch resolve file references

Resolves up to 64 file references (`workspace_uri`, `absolute_path`, or `relative_path` relative to a known base file) into canonical workspace file locations. Requires remote access authorization.

Request:

```json
{
  "references": [
    {
      "type": "workspace_uri",
      "workspace_uri": "workspace://ws_f375c191f64f3dd/src/main.rs"
    },
    {
      "type": "absolute_path",
      "absolute_path": "/home/user/project/README.md"
    }
  ]
}
```

Response:

```json
{
  "results": [
    {
      "status": "resolved",
      "location": {
        "workspace_id": "ws_f375c191f64f3dd",
        "execution_root_id": "root_c8010df5",
        "path": "src/main.rs",
        "absolute_path": "/home/user/project/src/main.rs",
        "kind": "file",
        "root_kind": "canonical"
      }
    },
    {
      "status": "unresolved",
      "reason": "unknown_workspace",
      "message": "workspace not found"
    }
  ]
}
```

**`GET /api/desktop/capabilities`** — Desktop integration capabilities

Returns the daemon host's desktop capability (such as macOS Finder reveal). This requires `--desktop-integration` enabled and running on macOS, independent of LAN/Serve or caller locality. The Web UI hides the action outside localhost/loopback entry points; this is not an API permission boundary.

```json
{
  "reveal_in_finder": true
}
```

**`POST /api/desktop/reveal`** — Reveal file in desktop file manager

Reveals the specified file or directory in the **daemon host's** macOS Finder, not the caller's device. Authorized remote calls are allowed when desktop integration is enabled, the desktop Origin/cross-site checks pass, and the path stays strictly within the registered workspace execution root.

```json
{
  "workspace_id": "ws_f375c191f64f3dd",
  "execution_root_id": "root_c8010df5",
  "path": "src/main.rs"
}
```
