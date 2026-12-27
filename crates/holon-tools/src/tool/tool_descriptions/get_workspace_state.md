Read the current agent's workspace lifecycle state. Returns attached workspace
bindings, the active projection and cwd (with `intent: read|write`,
`exclusive: false`, and independent `effective_access`), durable
execution-root/worktree records (active, unavailable, and retained roots by
default; pass `include_removed=true` to include historical soft-deleted
tombstones beyond an active tombstone), and derived non-exclusive usage
(`usage`, including reference reasons, completeness, and concurrent-writer
warnings). By default `include_git_status=false` skips per-worktree `git status`
subprocesses and preserves durable historical `last_cleanup` evidence; pass
`include_git_status=true` to inspect live working-tree dirty state, and
`refresh=true` to bypass the host's short-lived read-only Git display cache
(`refresh=true` alone refreshes worktree inventory without running `git status`).
Concurrent authorized writers can share a root and changes can interfere; use
`CreateWorktree` when filesystem isolation matters. The model-facing receipt is
a bounded summary that prioritizes the active root, roots with active usage, and
recent roots; use `output_ref` when the complete canonical evidence is required.
