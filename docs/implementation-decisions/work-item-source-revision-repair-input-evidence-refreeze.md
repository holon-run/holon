# WorkItem source revision repair input-evidence re-freeze

Issue: #4699

## Choice

`holon debug runtime-db work-item-source-revision` apply now advances the
frozen input-evidence proofs in the same transaction as the registration
rewrite, inside `apply_entry_tx`. The semantics mirror the v119
`refresh_retired_work_item_input_evidence` migration (operator ruling (1),
2026-11-29):

- Current rows (`input_evidence_current`) advance when `content_digest`
  equals the pre-repair payload digest and the stored fingerprint parses
  equal to the pre-repair fingerprint; `revision`, `qualification`,
  `seed_id`, and pruned rows are untouched.
- Fixed seed proofs (`input_evidence_eligibility`,
  `input_evidence_seed_recovery_current`) advance when the stored proof
  parses equal to the pre-repair fingerprint with `frozen_payload_digest`
  set to the pre-repair digest.

The shared helper lives in `input_evidence_snapshot::refreeze`
(`input_evidence_refreeze.rs`) and is family-agnostic so a future
turn-family repair (#4675) can reuse the same contract. The audit (dry-run)
reports the pre-repair digest plus the predicted post-repair digest for
every repairable entry; apply reports the actual post-rewrite digest and
per-table `refreshed`/`candidates` counts, which also land in the
`work_item_source_revision_reconciled` audit event.

## Reason

The repair previously rewrote only the execution-protocol WorkItem payload.
Admission then recomputed the `work_execution` fingerprint, missed the
frozen set, and failed closed with `ProjectionChanged` — quarantining the
very agent the repair was supposed to unblock. The v119 migration already
proved the byte-verified, narrow-predicate re-freeze shape for the same
family, so the repair adopts it in-transaction instead of introducing a
qualified-writer contract for an offline tool (rejected option (2)).

## Preserved boundary

Fail-closed is preserved: a stored proof that does not exactly match the
pre-repair proof (digest or fingerprint) is left untouched and keeps
failing admission. The repair never invents evidence, never bumps Current
revisions, and never unprunes. A rejected repair transaction rolls back the
payload rewrite together with the re-freeze. The offline posture is
unchanged: apply still requires the maintenance and migration locks, and
the evidence gates (open attempt, missing per-revision attribution) are
untouched.

Dry-run's post-repair digest is a prediction from the same re-serialization
the apply path persists; apply anchors on the actual post-rewrite row, and
the report carries the actual value.

## Operations

Run the audit first: repairable entries now show `input-evidence
pre-repair digest=… post-repair digest=…`. After apply, per-table
`refreshed/candidates` counts below 1:1 (beyond an absent table) mean
frozen proofs did not match the pre-repair bytes and that record still
fails closed — inspect the audit event `input_evidence_refreeze` block and
the frozen rows before deciding anything further. Restarting the daemon
after a fully refreshed repair re-qualifies the agent; the count evidence
stays in the audit log for traceability.
