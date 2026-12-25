Switch the active execution context to an existing attached workspace or
registered projection. Provide exactly one of workspace_id, execution_root_id,
or path, with optional cwd and non-exclusive `intent` (`read` or `write`).
Writes are non-exclusive (`exclusive: false`): concurrent authorized writers can
share the same root and changes can interfere; use `CreateWorktree` for a
separate worktree when isolation matters. Explicit exclusivity requests
(`exclusive: true` or legacy `access_mode: "exclusive_write"`) are rejected
before mutation. This operation never attaches a new repository and never
creates or removes a worktree.
