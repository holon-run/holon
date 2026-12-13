-- Historical entries have no trustworthy keys to backfill. These indexes
-- are intentionally non-unique: every independently delivered copy remains.
ALTER TABLE inbox_entries ADD COLUMN entity_key TEXT COLLATE BINARY;
ALTER TABLE inbox_entries ADD COLUMN operation_key TEXT COLLATE BINARY;

CREATE INDEX idx_inbox_entries_entity_key
    ON inbox_entries (owner_agent_id, entity_key, position)
    WHERE entity_key IS NOT NULL;
CREATE INDEX idx_inbox_entries_operation_key
    ON inbox_entries (owner_agent_id, operation_key, position)
    WHERE operation_key IS NOT NULL;
