ALTER TABLE inbox_agent_state ADD COLUMN wake_instance TEXT NOT NULL DEFAULT '';
UPDATE inbox_agent_state SET wake_instance = lower(hex(randomblob(16)));
ALTER TABLE inbox_entries ADD COLUMN wake_eligible INTEGER NOT NULL DEFAULT 0;
-- Older ledgers did not snapshot quiet policy. The last gate advance is
-- authoritative; for other undischarged entries use the matching binding.
UPDATE inbox_entries AS e SET wake_eligible = 1
WHERE e.acked_at IS NULL AND e.wake_filter_suppressed = 0
  AND e.wake_class IN ('windowed','immediate')
  AND EXISTS (
    SELECT 1 FROM inbox_agent_state a
    WHERE a.owner_agent_id = e.owner_agent_id
      AND e.position > a.discharged_position AND e.position <= a.eligible_wake_position
      AND (e.position = a.eligible_wake_position OR EXISTS (
        SELECT 1 FROM inbox_bindings b WHERE b.binding_id = e.binding_id
          AND b.generation = e.binding_generation AND b.notify_policy = 'coalesced'
      ))
  );
