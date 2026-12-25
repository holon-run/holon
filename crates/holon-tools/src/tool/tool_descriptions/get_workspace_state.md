Read the current agent's workspace lifecycle state. Returns attached workspace
bindings, the active projection and cwd (with `intent: read|write`,
`exclusive: false`, and independent `effective_access`), durable
execution-root/worktree records (including retained or removed artifacts), and
derived non-exclusive usage (`usage`, including reference reasons, completeness,
and concurrent-writer warnings). Concurrent authorized writers can share a root
and changes can interfere; use `CreateWorktree` when filesystem isolation
matters. The model-facing receipt is a bounded summary that prioritizes the
active root, roots with active usage, and recent roots; use `output_ref` when
the complete canonical evidence is required.
