# Brief created-event atomic linkage (S3)

## Choice

Every Brief publication commits the Brief record, the audit event sequence
allocation, and the `brief_created` audit event in one SQLite transaction,
and stores the allocated sequence back on the record as the immutable
`created_event_seq` linkage. `persist_brief` and the work-item completion
transition are the two publication entry points, and both funnel through the
same transactional helpers (`append_brief_with_created_event` /
`link_transition_brief_created_events_tx`).

The event identity is deterministic: `stable_brief_created_event_id` hashes
the agent and brief ids, and the event `created_at` is the brief's
`created_at`. A retried publication therefore hits the audit-event
idempotency check and reuses the committed event instead of allocating a
second sequence.

The migration backfill links a historical Brief only when exactly one
candidate `brief_created` event exists for it. Zero or multiple candidates
leave the linkage `NULL` and insert a `brief_created_linkage_uncertain`
row; nothing is guessed. Brief content and timestamps are never rewritten —
only the additive linkage field changes.

## Reason

Briefs and audit events live in the same runtime DB, so a durable outbox
would add a second write path without strengthening the guarantee. The old
order (record transaction, then event transaction, then agent state) could
lose the event on a crash between the first two commits, and its random
event id made every retry append a duplicate event.

Other canonical reference families were inventoried rather than rewritten:
task, work-item, and message events already commit inside their transitions;
`agent_state_changed` is appended after the state write, which is
record-first, so an observed event still implies a readable record. A crash
there can drop the event but never inverts visibility.

## Preserved boundary

The linkage is immutable: relinking to a different sequence is a hard
conflict and rolls back the whole publication transaction. Audit-event
retention prunes continuous event prefixes and advances
`audit_event_retention_watermarks.oldest_retained_seq` in the same delete
transaction without clearing or mutating `briefs.created_event_seq`.

Accordingly, `briefs.atomic-created-event.v1` verification
(`verify_brief_atomic_linkage`) checks linkage soundness across the retained
boundary rather than assuming pruned `brief_created` events remain forever:

- `created_event_seq IS NULL` remains acceptable for legacy or uncertain
  historical Briefs, and unlinked historical events remain acceptable.
- Full-range uniqueness of `(agent_id, created_event_seq)` across non-null
  Briefs is enforced unconditionally, including below a retention watermark.
- Verification distinguishes **missing events** from **present-but-mismatched
  events**: whenever any `audit_events` row still exists in the Brief's Agent
  scope at `created_event_seq` (even below the watermark), it must be unique
  and match `kind = 'brief_created'`, Agent identity, and Brief identity.
- A missing event is exempt from `unmatched` only when no event exists for
  that Agent at `created_event_seq` and
  `0 < created_event_seq < audit_event_retention_watermarks.oldest_retained_seq`
  for the same `agent:<agent_id>` scope. The watermark marks only a prefix no
  longer guaranteed replayable—not proof that an event once existed—and is
  never inferred from an empty table, `MIN(event_seq)`, schema versions, or
  another scope's watermark. Absent or zero watermarks and sequences at or
  above `oldest_retained_seq` never exempt missing events.
