Deprecated hidden compatibility surface. Historical direct/read-only calls may
still switch or implicitly attach a path, while legacy `mode="isolated"`
requires explicit `exclusive=false` to negotiate non-exclusive writes
(concurrent writers can interfere; explicit exclusivity requests are rejected
before mutation). New workflows must use `AttachWorkspace`, `SwitchWorkspace`,
and `CreateWorktree` (use separate worktrees when isolation matters).
