ALTER TABLE inbox_agent_state ADD COLUMN wake_instance TEXT NOT NULL DEFAULT '';
UPDATE inbox_agent_state SET wake_instance = lower(hex(randomblob(16)));
ALTER TABLE inbox_entries ADD COLUMN wake_eligible INTEGER DEFAULT 0;
-- Only the last gate advance proves historical eligibility. Earlier candidates
-- are unknown (NULL): neither generation nor today's policy is a snapshot.
UPDATE inbox_entries AS e SET wake_eligible = (
    SELECT CASE WHEN e.position = a.eligible_wake_position THEN 1 ELSE NULL END
    FROM inbox_agent_state a WHERE a.owner_agent_id = e.owner_agent_id
)
WHERE e.acked_at IS NULL AND e.wake_filter_suppressed = 0
  AND e.wake_class IN ('windowed','immediate')
  AND EXISTS (
    SELECT 1 FROM inbox_agent_state a
    WHERE a.owner_agent_id = e.owner_agent_id
      AND e.position > a.discharged_position AND e.position <= a.eligible_wake_position
  );
