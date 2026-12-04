ALTER TABLE timers ADD COLUMN identity_incarnation INTEGER
  CHECK (identity_incarnation IS NULL OR (typeof(identity_incarnation) = 'integer' AND identity_incarnation > 0));
ALTER TABLE timers ADD COLUMN scheduling_publication_revision INTEGER
  CHECK ((identity_incarnation IS NULL) = (scheduling_publication_revision IS NULL)
     AND (scheduling_publication_revision IS NULL OR (typeof(scheduling_publication_revision) = 'integer' AND scheduling_publication_revision > 0)));

ALTER TABLE timer_wakes ADD COLUMN identity_incarnation INTEGER
  CHECK (identity_incarnation IS NULL OR (typeof(identity_incarnation) = 'integer' AND identity_incarnation > 0));
ALTER TABLE timer_wakes ADD COLUMN scheduling_publication_revision INTEGER
  CHECK ((identity_incarnation IS NULL) = (scheduling_publication_revision IS NULL)
     AND (scheduling_publication_revision IS NULL OR (typeof(scheduling_publication_revision) = 'integer' AND scheduling_publication_revision > 0)));

ALTER TABLE external_triggers ADD COLUMN identity_incarnation INTEGER
  CHECK (identity_incarnation IS NULL OR (typeof(identity_incarnation) = 'integer' AND identity_incarnation > 0));
ALTER TABLE external_triggers ADD COLUMN scheduling_publication_revision INTEGER
  CHECK ((identity_incarnation IS NULL) = (scheduling_publication_revision IS NULL)
     AND (scheduling_publication_revision IS NULL OR (typeof(scheduling_publication_revision) = 'integer' AND scheduling_publication_revision > 0)));

-- This address outlives the canonical row; only explicit Agent deletion retires it.
CREATE TABLE scheduling_prune_tombstones (
  agent_id TEXT NOT NULL,
  identity_incarnation INTEGER NOT NULL
    CHECK (typeof(identity_incarnation) = 'integer' AND identity_incarnation > 0),
  family TEXT NOT NULL CHECK (family IN ('timer','timer_wake','external_trigger')),
  record_id TEXT NOT NULL,
  prune_revision INTEGER NOT NULL
    CHECK (typeof(prune_revision) = 'integer' AND prune_revision > 0),
  PRIMARY KEY (agent_id,identity_incarnation,family,record_id)
);
CREATE INDEX idx_scheduling_prune_tombstones_typed_id ON scheduling_prune_tombstones(family,record_id);

-- Copy negative evidence before interpreting any canonical body or seed.
INSERT INTO scheduling_prune_tombstones (agent_id,identity_incarnation,family,record_id,prune_revision)
SELECT agent_id,identity_incarnation,family,record_id,revision
FROM scheduling_domain_records
WHERE availability = 'pruned';
