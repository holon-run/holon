# Startup recovery re-issues the source-revision reconcile

## Choice

When the startup recovery transaction finds an open WorkItem whose agent-side
registration `source_revision` is behind the durable `work_items.revision`, it
re-issues the existing evidence-fenced `ReconcileWorkItemSourceRevision`
command (#3816) inside the same transaction, after the interrupted turn and
open attempt passes. Startup only reconciles drifts whose per-revision
attribution evidence (`work_item_written` events) is complete for the whole
revision gap; anything else stays untouched.

## Reason

A crash with turns in flight could leave the registration stranded one
revision behind durable, and every later admission then fail-closed
permanently at `provider_admission/repair_block.rs` (#4698). The operator
ruling (issue #4698, option A) chose in-transaction convergence over
admission-time auto-repair (B) because the command, its fences, and its
evidence rules already exist and are verified by the offline repair tool:
startup re-uses that exact contract instead of inventing a second repair
semantics. Reusing `validate_execution_commands_tx` keeps the durable-row,
open-state, evidence-completeness, and no-mutation fences enforced on the same
code path the offline tool and the runtime command channel share.

## Preserved boundary

- Fail-closed is unchanged: startup never invents attribution evidence, never
  reconciles an in-flight or terminal registration, and a rejected or
  unevidenced item is skipped with a warning so the daemon still starts; the
  offline repair tool remains the only path for those rows.
- No new public contract: the #3816 command, its evidence fingerprint, and the
  `work_item_source_revision_reconciled` audit event are re-used; the
  attribution marker is `repair: "startup_recovery"`.
- Admission-time auto-repair (option B) stays out; visibility-only fallback
  (C) stays out of the default path.
- The command id (`work_item:reconcile_source_revision:{id}:{durable}`) and
  fingerprint match the offline tool, so an offline repair applied before a
  later crash and a startup reconcile cannot conflict; both are idempotent
  once the registration equals durable.
