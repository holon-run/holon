# 142: `JoinOnce` task joins and file-based panic reports

Issue: #4697 (daemon exit on tokio "JoinHandle polled after completion").

## Choice

Shared task registries and drain paths in `holon-runtime` join spawned
tasks through a consumable `JoinOnce` wrapper (`runtime/join_once.rs`)
instead of raw `tokio::task::JoinHandle`, and daemon panics are captured by
a process-wide hook that writes plain report files under
`<agent_home>/diagnostics/panics/`.

## Reason

- Tokio asserts a `JoinHandle` must never be polled again after returning
  `Ready` once; violating that assertion panics a worker thread and tears
  the runtime down. The call sites previously upheld the rule manually
  (`&mut` await followed by an immediate `take`), which is invisible to the
  type system and regresses silently under future edits. `JoinOnce` moves
  the invariant into the type: once its poll returns `Ready` the inner
  handle is removed, so even a contract-violating re-poll can never reach
  the tokio assertion; it parks the caller with an `error!` log instead.
- Panic reports are files, not `diagnostics.sqlite` rows, because the hook
  runs while the process may exit at any moment: depending on the
  diagnostics writer thread, its queue, or SQLite locks would race with
  process death. Backtraces use `Backtrace::force_capture` so evidence
  exists even when the deployment does not set `RUST_BACKTRACE`.

## Preserved boundary

- Multi-drainer semantics are preserved: a cancelled drainer leaves the
  wrapper in the slot for the next drainer to continue awaiting (covered by
  `control_cancellation` regression tests and
  `a_cancelled_drainer_leaves_the_pending_handle_to_the_next_one`).
- Local move-then-await sites (host handle slots, `run_once` temporary
  runtimes, `holon-web-retrieval` reader tasks) were audited and left on
  raw `JoinHandle`: they consume the handle by value exactly once and
  cannot re-poll it. The daemon deletion coordinator's four select-loop
  slots (`deletion`/`retirement`/`reminders`/`trash_sweep`) were migrated
  to `JoinOnce` in #4701; their branch-body clearing is respawn
  bookkeeping, not the single-poll guarantee.
- The wrapper's re-poll degradation to `Pending` trades a possible caller
  hang for not losing the whole daemon to a worker panic; the original
  panic remained unreproducible deliberately, so static audit coverage plus
  the new diagnostic capture is the accepted evidence basis.
