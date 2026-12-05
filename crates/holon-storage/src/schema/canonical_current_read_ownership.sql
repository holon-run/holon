ALTER TABLE queue_entries ADD COLUMN identity_incarnation INTEGER
  CHECK (identity_incarnation IS NULL OR (typeof(identity_incarnation) = 'integer' AND identity_incarnation > 0));
ALTER TABLE queue_entries ADD COLUMN current_read_revision INTEGER
  CHECK ((identity_incarnation IS NULL) = (current_read_revision IS NULL)
     AND (current_read_revision IS NULL OR (typeof(current_read_revision) = 'integer' AND current_read_revision > 0)));

ALTER TABLE audit_events ADD COLUMN identity_incarnation INTEGER
  CHECK (identity_incarnation IS NULL OR (typeof(identity_incarnation) = 'integer' AND identity_incarnation > 0));
ALTER TABLE audit_events ADD COLUMN current_read_revision INTEGER
  CHECK (current_read_revision IS NULL
     OR (identity_incarnation IS NOT NULL AND typeof(current_read_revision) = 'integer' AND current_read_revision > 0));

CREATE INDEX idx_queue_entries_current_scope_status ON queue_entries(agent_id, identity_incarnation, status)
  WHERE identity_incarnation IS NOT NULL;
CREATE INDEX idx_audit_events_current_scope_seq ON audit_events(agent_id, identity_incarnation, event_seq, created_at)
  WHERE identity_incarnation IS NOT NULL;

-- Each scope watermark must reach the highest revision without walking its rows.
CREATE INDEX idx_queue_entries_current_scope_revision ON queue_entries(agent_id, identity_incarnation, current_read_revision)
  WHERE identity_incarnation IS NOT NULL;
CREATE INDEX idx_audit_events_current_scope_revision ON audit_events(agent_id, identity_incarnation, current_read_revision)
  WHERE identity_incarnation IS NOT NULL AND current_read_revision IS NOT NULL;

-- A fence outlives its canonical body and carries no payload.
CREATE TABLE current_read_prune_tombstones (
  agent_id TEXT NOT NULL,
  identity_incarnation INTEGER NOT NULL
    CHECK (typeof(identity_incarnation) = 'integer' AND identity_incarnation > 0),
  family TEXT NOT NULL CHECK (family IN ('queue','event')),
  record_id TEXT NOT NULL,
  prune_revision INTEGER NOT NULL
    CHECK (typeof(prune_revision) = 'integer' AND prune_revision > 0),
  PRIMARY KEY (agent_id,identity_incarnation,family,record_id)
) WITHOUT ROWID;
CREATE INDEX idx_current_read_prune_tombstones_typed_id ON current_read_prune_tombstones(family,record_id);
CREATE INDEX idx_current_read_prune_tombstones_scope_revision
  ON current_read_prune_tombstones(agent_id,identity_incarnation,prune_revision);
