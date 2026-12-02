ALTER TABLE work_items ADD COLUMN identity_incarnation INTEGER
  CHECK (identity_incarnation IS NULL OR (typeof(identity_incarnation) = 'integer' AND identity_incarnation > 0));
ALTER TABLE work_items ADD COLUMN work_publication_revision INTEGER
  CHECK ((identity_incarnation IS NULL) = (work_publication_revision IS NULL)
     AND (work_publication_revision IS NULL OR (typeof(work_publication_revision) = 'integer' AND work_publication_revision > 0)));

ALTER TABLE wait_conditions ADD COLUMN identity_incarnation INTEGER
  CHECK (identity_incarnation IS NULL OR (typeof(identity_incarnation) = 'integer' AND identity_incarnation > 0));
ALTER TABLE wait_conditions ADD COLUMN work_publication_revision INTEGER
  CHECK ((identity_incarnation IS NULL) = (work_publication_revision IS NULL)
     AND (work_publication_revision IS NULL OR (typeof(work_publication_revision) = 'integer' AND work_publication_revision > 0)));

ALTER TABLE work_item_continuations ADD COLUMN identity_incarnation INTEGER
  CHECK (identity_incarnation IS NULL OR (typeof(identity_incarnation) = 'integer' AND identity_incarnation > 0));
ALTER TABLE work_item_continuations ADD COLUMN work_publication_revision INTEGER
  CHECK ((identity_incarnation IS NULL) = (work_publication_revision IS NULL)
     AND (work_publication_revision IS NULL OR (typeof(work_publication_revision) = 'integer' AND work_publication_revision > 0)));

-- This address outlives the canonical row; only explicit Agent deletion retires it.
CREATE TABLE work_prune_tombstones (
  agent_id TEXT NOT NULL,
  identity_incarnation INTEGER NOT NULL
    CHECK (typeof(identity_incarnation) = 'integer' AND identity_incarnation > 0),
  family TEXT NOT NULL CHECK (family IN ('work','wait','frame')),
  record_id TEXT NOT NULL,
  prune_revision INTEGER NOT NULL
    CHECK (typeof(prune_revision) = 'integer' AND prune_revision > 0),
  PRIMARY KEY (agent_id,identity_incarnation,family,record_id)
);
CREATE INDEX idx_work_prune_tombstones_typed_id ON work_prune_tombstones(family,record_id);

-- Copy negative evidence before interpreting any canonical body or seed.
INSERT INTO work_prune_tombstones (agent_id,identity_incarnation,family,record_id,prune_revision)
SELECT agent_id,identity_incarnation,family,record_id,revision
FROM work_domain_records
WHERE availability = 'pruned';
