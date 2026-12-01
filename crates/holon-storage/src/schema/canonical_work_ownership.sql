-- WorkItem's business revision is not the Work snapshot publication revision.
-- Leave captured fingerprint JSON (and its manifest digest) immutable. The
-- membership view exposes the verified marker used for an exact comparison.
ALTER TABLE input_evidence_eligibility ADD COLUMN normalized_revision_marker TEXT
  CHECK (normalized_revision_marker IS NULL OR family = 'work_execution');
DROP VIEW input_evidence_seed_membership;
CREATE VIEW input_evidence_seed_membership AS
 SELECT e.seed_id,e.capture_phase,e.family,e.record_id,
   CASE WHEN e.normalized_revision_marker IS NULL THEN e.fingerprint_json
        ELSE json_set(e.fingerprint_json,'$.revision_marker',e.normalized_revision_marker)
   END AS fingerprint_json,e.mandatory
 FROM input_evidence_eligibility e WHERE NOT EXISTS(
   SELECT 1 FROM input_evidence_seed_recovery_current r WHERE r.seed_id=e.seed_id AND r.family=e.family AND r.record_id=e.record_id)
 UNION ALL
 SELECT r.seed_id,'startup_recovery',r.family,r.record_id,r.fingerprint_json,1
 FROM input_evidence_seed_recovery_current r;

ALTER TABLE work_items ADD COLUMN identity_incarnation INTEGER
  CHECK (identity_incarnation IS NULL OR (typeof(identity_incarnation) = 'integer' AND identity_incarnation > 0));
ALTER TABLE work_items ADD COLUMN work_publication_revision INTEGER
  CHECK ((identity_incarnation IS NULL) = (work_publication_revision IS NULL)
     AND (work_publication_revision IS NULL OR (typeof(work_publication_revision) = 'integer' AND work_publication_revision > 0)));
ALTER TABLE work_items ADD COLUMN work_pending_seed_id TEXT
  CHECK (work_pending_seed_id IS NULL OR identity_incarnation IS NULL);

ALTER TABLE wait_conditions ADD COLUMN identity_incarnation INTEGER
  CHECK (identity_incarnation IS NULL OR (typeof(identity_incarnation) = 'integer' AND identity_incarnation > 0));
ALTER TABLE wait_conditions ADD COLUMN work_publication_revision INTEGER
  CHECK ((identity_incarnation IS NULL) = (work_publication_revision IS NULL)
     AND (work_publication_revision IS NULL OR (typeof(work_publication_revision) = 'integer' AND work_publication_revision > 0)));
ALTER TABLE wait_conditions ADD COLUMN work_pending_seed_id TEXT
  CHECK (work_pending_seed_id IS NULL OR identity_incarnation IS NULL);

ALTER TABLE work_item_continuations ADD COLUMN identity_incarnation INTEGER
  CHECK (identity_incarnation IS NULL OR (typeof(identity_incarnation) = 'integer' AND identity_incarnation > 0));
ALTER TABLE work_item_continuations ADD COLUMN work_publication_revision INTEGER
  CHECK ((identity_incarnation IS NULL) = (work_publication_revision IS NULL)
     AND (work_publication_revision IS NULL OR (typeof(work_publication_revision) = 'integer' AND work_publication_revision > 0)));
ALTER TABLE work_item_continuations ADD COLUMN work_pending_seed_id TEXT
  CHECK (work_pending_seed_id IS NULL OR identity_incarnation IS NULL);

-- A pending seed vouches for this row, not for future rows at the same address.
-- Ordinary mutations cannot carry the grant forward. The typed startup Wait
-- cancellation expressly restores it after validating the finite transition.
CREATE TRIGGER work_item_pending_seed_invalidate AFTER UPDATE OF payload_json, agent_id, work_item_id ON work_items
WHEN OLD.work_pending_seed_id IS NOT NULL AND NEW.work_pending_seed_id IS NOT NULL
  AND (OLD.payload_json IS NOT NEW.payload_json OR OLD.agent_id IS NOT NEW.agent_id OR OLD.work_item_id IS NOT NEW.work_item_id)
BEGIN
  UPDATE work_items SET work_pending_seed_id=NULL WHERE work_item_id=NEW.work_item_id;
END;
CREATE TRIGGER wait_condition_pending_seed_invalidate AFTER UPDATE OF payload_json, agent_id, wait_condition_id ON wait_conditions
WHEN OLD.work_pending_seed_id IS NOT NULL AND NEW.work_pending_seed_id IS NOT NULL
  AND (OLD.payload_json IS NOT NEW.payload_json OR OLD.agent_id IS NOT NEW.agent_id OR OLD.wait_condition_id IS NOT NEW.wait_condition_id)
BEGIN
  UPDATE wait_conditions SET work_pending_seed_id=NULL WHERE wait_condition_id=NEW.wait_condition_id;
END;
CREATE TRIGGER work_frame_pending_seed_invalidate AFTER UPDATE OF payload_json, agent_id, continuation_id ON work_item_continuations
WHEN OLD.work_pending_seed_id IS NOT NULL AND NEW.work_pending_seed_id IS NOT NULL
  AND (OLD.payload_json IS NOT NEW.payload_json OR OLD.agent_id IS NOT NEW.agent_id OR OLD.continuation_id IS NOT NEW.continuation_id)
BEGIN
  UPDATE work_item_continuations SET work_pending_seed_id=NULL WHERE continuation_id=NEW.continuation_id;
END;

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

-- A capture row is necessary even when the fixed set has no members.
CREATE TABLE work_seed_captures (
  seed_id TEXT NOT NULL REFERENCES episode_continuity_seeds(seed_id),
  capture_phase TEXT NOT NULL CHECK (capture_phase IN ('upgrade','legacy_import','first_import')),
  PRIMARY KEY (seed_id,capture_phase)
);
CREATE TABLE work_seed_members (
  seed_id TEXT NOT NULL,
  capture_phase TEXT NOT NULL,
  family TEXT NOT NULL CHECK (family IN ('work','wait','frame')),
  record_id TEXT NOT NULL,
  PRIMARY KEY (seed_id,capture_phase,family,record_id),
  FOREIGN KEY (seed_id,capture_phase) REFERENCES work_seed_captures(seed_id,capture_phase)
);
CREATE INDEX idx_work_seed_members_typed_id ON work_seed_members(family,record_id);
CREATE INDEX idx_work_seed_members_seed_typed_id ON work_seed_members(seed_id,family,record_id);
