ALTER TABLE messages ADD COLUMN input_evidence_identity_incarnation INTEGER
  CHECK (input_evidence_identity_incarnation IS NULL
      OR (typeof(input_evidence_identity_incarnation) = 'integer'
          AND input_evidence_identity_incarnation > 0));
ALTER TABLE turn_records ADD COLUMN input_evidence_identity_incarnation INTEGER
  CHECK (input_evidence_identity_incarnation IS NULL
      OR (typeof(input_evidence_identity_incarnation) = 'integer'
          AND input_evidence_identity_incarnation > 0));
ALTER TABLE tool_executions ADD COLUMN input_evidence_identity_incarnation INTEGER
  CHECK (input_evidence_identity_incarnation IS NULL
      OR (typeof(input_evidence_identity_incarnation) = 'integer'
          AND input_evidence_identity_incarnation > 0));
ALTER TABLE briefs ADD COLUMN input_evidence_identity_incarnation INTEGER
  CHECK (input_evidence_identity_incarnation IS NULL
      OR (typeof(input_evidence_identity_incarnation) = 'integer'
          AND input_evidence_identity_incarnation > 0));
ALTER TABLE transcript_entries ADD COLUMN input_evidence_identity_incarnation INTEGER
  CHECK (input_evidence_identity_incarnation IS NULL
      OR (typeof(input_evidence_identity_incarnation) = 'integer'
          AND input_evidence_identity_incarnation > 0));
ALTER TABLE execution_protocol_attempts ADD COLUMN input_evidence_identity_incarnation INTEGER
  CHECK (input_evidence_identity_incarnation IS NULL
      OR (typeof(input_evidence_identity_incarnation) = 'integer'
          AND input_evidence_identity_incarnation > 0));
ALTER TABLE execution_protocol_outcomes ADD COLUMN input_evidence_identity_incarnation INTEGER
  CHECK (input_evidence_identity_incarnation IS NULL
      OR (typeof(input_evidence_identity_incarnation) = 'integer'
          AND input_evidence_identity_incarnation > 0));
ALTER TABLE execution_protocol_work_items ADD COLUMN input_evidence_identity_incarnation INTEGER
  CHECK (input_evidence_identity_incarnation IS NULL
      OR (typeof(input_evidence_identity_incarnation) = 'integer'
          AND input_evidence_identity_incarnation > 0));

ALTER TABLE messages ADD COLUMN input_evidence_revision INTEGER
  CHECK (input_evidence_revision IS NULL
      OR (typeof(input_evidence_revision) = 'integer' AND input_evidence_revision > 0));
ALTER TABLE turn_records ADD COLUMN input_evidence_revision INTEGER
  CHECK (input_evidence_revision IS NULL
      OR (typeof(input_evidence_revision) = 'integer' AND input_evidence_revision > 0));
ALTER TABLE tool_executions ADD COLUMN input_evidence_revision INTEGER
  CHECK (input_evidence_revision IS NULL
      OR (typeof(input_evidence_revision) = 'integer' AND input_evidence_revision > 0));
ALTER TABLE briefs ADD COLUMN input_evidence_revision INTEGER
  CHECK (input_evidence_revision IS NULL
      OR (typeof(input_evidence_revision) = 'integer' AND input_evidence_revision > 0));
ALTER TABLE transcript_entries ADD COLUMN input_evidence_revision INTEGER
  CHECK (input_evidence_revision IS NULL
      OR (typeof(input_evidence_revision) = 'integer' AND input_evidence_revision > 0));
ALTER TABLE execution_protocol_attempts ADD COLUMN input_evidence_revision INTEGER
  CHECK (input_evidence_revision IS NULL
      OR (typeof(input_evidence_revision) = 'integer' AND input_evidence_revision > 0));
ALTER TABLE execution_protocol_outcomes ADD COLUMN input_evidence_revision INTEGER
  CHECK (input_evidence_revision IS NULL
      OR (typeof(input_evidence_revision) = 'integer' AND input_evidence_revision > 0));
ALTER TABLE execution_protocol_work_items ADD COLUMN input_evidence_revision INTEGER
  CHECK (input_evidence_revision IS NULL
      OR (typeof(input_evidence_revision) = 'integer' AND input_evidence_revision > 0));

ALTER TABLE messages ADD COLUMN input_evidence_content_digest TEXT
  CHECK (input_evidence_content_digest IS NULL OR length(input_evidence_content_digest) = 64);
ALTER TABLE turn_records ADD COLUMN input_evidence_content_digest TEXT
  CHECK (input_evidence_content_digest IS NULL OR length(input_evidence_content_digest) = 64);
ALTER TABLE tool_executions ADD COLUMN input_evidence_content_digest TEXT
  CHECK (input_evidence_content_digest IS NULL OR length(input_evidence_content_digest) = 64);
ALTER TABLE briefs ADD COLUMN input_evidence_content_digest TEXT
  CHECK (input_evidence_content_digest IS NULL OR length(input_evidence_content_digest) = 64);
ALTER TABLE transcript_entries ADD COLUMN input_evidence_content_digest TEXT
  CHECK (input_evidence_content_digest IS NULL OR length(input_evidence_content_digest) = 64);
ALTER TABLE execution_protocol_attempts ADD COLUMN input_evidence_content_digest TEXT
  CHECK (input_evidence_content_digest IS NULL OR length(input_evidence_content_digest) = 64);
ALTER TABLE execution_protocol_outcomes ADD COLUMN input_evidence_content_digest TEXT
  CHECK (input_evidence_content_digest IS NULL OR length(input_evidence_content_digest) = 64);
ALTER TABLE execution_protocol_work_items ADD COLUMN input_evidence_content_digest TEXT
  CHECK (input_evidence_content_digest IS NULL OR length(input_evidence_content_digest) = 64);

ALTER TABLE messages ADD COLUMN input_evidence_fingerprint_json TEXT;
ALTER TABLE turn_records ADD COLUMN input_evidence_fingerprint_json TEXT;
ALTER TABLE tool_executions ADD COLUMN input_evidence_fingerprint_json TEXT;
ALTER TABLE briefs ADD COLUMN input_evidence_fingerprint_json TEXT;
ALTER TABLE transcript_entries ADD COLUMN input_evidence_fingerprint_json TEXT;
ALTER TABLE execution_protocol_attempts ADD COLUMN input_evidence_fingerprint_json TEXT;
ALTER TABLE execution_protocol_outcomes ADD COLUMN input_evidence_fingerprint_json TEXT;
ALTER TABLE execution_protocol_work_items ADD COLUMN input_evidence_fingerprint_json TEXT;

ALTER TABLE messages ADD COLUMN input_evidence_attempt_turn_proof_json TEXT;
ALTER TABLE turn_records ADD COLUMN input_evidence_attempt_turn_proof_json TEXT;
ALTER TABLE tool_executions ADD COLUMN input_evidence_attempt_turn_proof_json TEXT;
ALTER TABLE briefs ADD COLUMN input_evidence_attempt_turn_proof_json TEXT;
ALTER TABLE transcript_entries ADD COLUMN input_evidence_attempt_turn_proof_json TEXT;
ALTER TABLE execution_protocol_attempts ADD COLUMN input_evidence_attempt_turn_proof_json TEXT;
ALTER TABLE execution_protocol_outcomes ADD COLUMN input_evidence_attempt_turn_proof_json TEXT;
ALTER TABLE execution_protocol_work_items ADD COLUMN input_evidence_attempt_turn_proof_json TEXT;

ALTER TABLE messages ADD COLUMN input_evidence_birth_seq INTEGER
  CHECK (input_evidence_birth_seq IS NULL
      OR (typeof(input_evidence_birth_seq) = 'integer' AND input_evidence_birth_seq > 0));
ALTER TABLE turn_records ADD COLUMN input_evidence_birth_seq INTEGER
  CHECK (input_evidence_birth_seq IS NULL
      OR (typeof(input_evidence_birth_seq) = 'integer' AND input_evidence_birth_seq > 0));
ALTER TABLE tool_executions ADD COLUMN input_evidence_birth_seq INTEGER
  CHECK (input_evidence_birth_seq IS NULL
      OR (typeof(input_evidence_birth_seq) = 'integer' AND input_evidence_birth_seq > 0));
ALTER TABLE briefs ADD COLUMN input_evidence_birth_seq INTEGER
  CHECK (input_evidence_birth_seq IS NULL
      OR (typeof(input_evidence_birth_seq) = 'integer' AND input_evidence_birth_seq > 0));
ALTER TABLE transcript_entries ADD COLUMN input_evidence_birth_seq INTEGER
  CHECK (input_evidence_birth_seq IS NULL
      OR (typeof(input_evidence_birth_seq) = 'integer' AND input_evidence_birth_seq > 0));
ALTER TABLE execution_protocol_attempts ADD COLUMN input_evidence_birth_seq INTEGER
  CHECK (input_evidence_birth_seq IS NULL
      OR (typeof(input_evidence_birth_seq) = 'integer' AND input_evidence_birth_seq > 0));
ALTER TABLE execution_protocol_outcomes ADD COLUMN input_evidence_birth_seq INTEGER
  CHECK (input_evidence_birth_seq IS NULL
      OR (typeof(input_evidence_birth_seq) = 'integer' AND input_evidence_birth_seq > 0));
ALTER TABLE execution_protocol_work_items ADD COLUMN input_evidence_birth_seq INTEGER
  CHECK (input_evidence_birth_seq IS NULL
      OR (typeof(input_evidence_birth_seq) = 'integer' AND input_evidence_birth_seq > 0));

CREATE TABLE input_evidence_prune_tombstones (
  agent_id TEXT NOT NULL,
  identity_incarnation INTEGER NOT NULL CHECK(identity_incarnation > 0),
  family TEXT NOT NULL CHECK(family IN
    ('message','turn','tool_execution','brief','transcript','attempt','outcome','work_execution')),
  record_id TEXT NOT NULL CHECK(length(CAST(record_id AS BLOB)) > 0),
  revision INTEGER NOT NULL CHECK(revision > 0),
  content_digest TEXT,
  fingerprint_json TEXT NOT NULL,
  attempt_turn_proof_json TEXT,
  qualification TEXT NOT NULL,
  PRIMARY KEY(agent_id, identity_incarnation, family, record_id)
);
CREATE INDEX input_evidence_prune_tombstones_address
  ON input_evidence_prune_tombstones(family, record_id);

ALTER TABLE queue_entries ADD COLUMN current_read_identity_incarnation INTEGER
  CHECK (current_read_identity_incarnation IS NULL
      OR (typeof(current_read_identity_incarnation) = 'integer'
          AND current_read_identity_incarnation > 0));
ALTER TABLE audit_events ADD COLUMN current_read_identity_incarnation INTEGER
  CHECK (current_read_identity_incarnation IS NULL
      OR (typeof(current_read_identity_incarnation) = 'integer'
          AND current_read_identity_incarnation > 0));
ALTER TABLE queue_entries ADD COLUMN current_read_revision INTEGER
  CHECK (current_read_revision IS NULL
      OR (typeof(current_read_revision) = 'integer' AND current_read_revision > 0));
ALTER TABLE audit_events ADD COLUMN current_read_revision INTEGER
  CHECK (current_read_revision IS NULL
      OR (typeof(current_read_revision) = 'integer' AND current_read_revision > 0));
ALTER TABLE queue_entries ADD COLUMN current_read_content_digest TEXT
  CHECK (current_read_content_digest IS NULL OR length(current_read_content_digest) = 64);
ALTER TABLE audit_events ADD COLUMN current_read_content_digest TEXT
  CHECK (current_read_content_digest IS NULL OR length(current_read_content_digest) = 64);

CREATE TABLE current_read_prune_tombstones (
  agent_id TEXT NOT NULL,
  identity_incarnation INTEGER NOT NULL CHECK(identity_incarnation > 0),
  family TEXT NOT NULL CHECK(family IN ('queue','event')),
  record_id TEXT NOT NULL CHECK(length(CAST(record_id AS BLOB)) > 0),
  revision INTEGER NOT NULL CHECK(revision > 0),
  qualification_state TEXT NOT NULL
    CHECK(qualification_state IN ('unborn','absent','unprepared')),
  PRIMARY KEY(agent_id, identity_incarnation, family, record_id)
);
CREATE INDEX current_read_prune_tombstones_address
  ON current_read_prune_tombstones(family, record_id);

UPDATE queue_entries
   SET current_read_identity_incarnation = (
         SELECT q.identity_incarnation
           FROM current_read_qualification q
          WHERE q.agent_id=queue_entries.agent_id
            AND q.family='queue'
            AND q.record_id=queue_entries.message_id
            AND q.qualification_state='qualified'
          ORDER BY q.revision DESC, q.identity_incarnation DESC
          LIMIT 1
       ),
       current_read_revision = (
         SELECT q.revision
           FROM current_read_qualification q
          WHERE q.agent_id=queue_entries.agent_id
            AND q.family='queue'
            AND q.record_id=queue_entries.message_id
            AND q.qualification_state='qualified'
          ORDER BY q.revision DESC, q.identity_incarnation DESC
          LIMIT 1
       ),
       current_read_content_digest = (
         SELECT q.content_digest
           FROM current_read_qualification q
          WHERE q.agent_id=queue_entries.agent_id
            AND q.family='queue'
            AND q.record_id=queue_entries.message_id
            AND q.qualification_state='qualified'
          ORDER BY q.revision DESC, q.identity_incarnation DESC
          LIMIT 1
       );
UPDATE audit_events
   SET current_read_identity_incarnation = (
         SELECT q.identity_incarnation
           FROM current_read_qualification q
          WHERE q.agent_id=audit_events.agent_id
            AND q.family='event'
            AND q.record_id=audit_events.audit_event_id
            AND q.qualification_state='qualified'
          ORDER BY q.revision DESC, q.identity_incarnation DESC
          LIMIT 1
       ),
       current_read_revision = (
         SELECT q.revision
           FROM current_read_qualification q
          WHERE q.agent_id=audit_events.agent_id
            AND q.family='event'
            AND q.record_id=audit_events.audit_event_id
            AND q.qualification_state='qualified'
          ORDER BY q.revision DESC, q.identity_incarnation DESC
          LIMIT 1
       ),
       current_read_content_digest = (
         SELECT q.content_digest
           FROM current_read_qualification q
          WHERE q.agent_id=audit_events.agent_id
            AND q.family='event'
            AND q.record_id=audit_events.audit_event_id
            AND q.qualification_state='qualified'
          ORDER BY q.revision DESC, q.identity_incarnation DESC
          LIMIT 1
       );

INSERT OR REPLACE INTO current_read_prune_tombstones
    (agent_id,identity_incarnation,family,record_id,revision,qualification_state)
SELECT agent_id,identity_incarnation,family,record_id,revision,qualification_state
  FROM current_read_qualification
 WHERE qualification_state <> 'qualified';

UPDATE messages
   SET input_evidence_identity_incarnation = (
         SELECT c.identity_incarnation FROM input_evidence_current c
          WHERE c.agent_id=messages.agent_id AND c.family='message'
            AND c.record_id=messages.evidence_id AND c.availability='present'
          ORDER BY c.revision DESC, c.identity_incarnation DESC LIMIT 1
       ),
       input_evidence_revision = (
         SELECT c.revision FROM input_evidence_current c
          WHERE c.agent_id=messages.agent_id AND c.family='message'
            AND c.record_id=messages.evidence_id AND c.availability='present'
          ORDER BY c.revision DESC, c.identity_incarnation DESC LIMIT 1
       ),
       input_evidence_content_digest = (
         SELECT c.content_digest FROM input_evidence_current c
          WHERE c.agent_id=messages.agent_id AND c.family='message'
            AND c.record_id=messages.evidence_id AND c.availability='present'
          ORDER BY c.revision DESC, c.identity_incarnation DESC LIMIT 1
       ),
       input_evidence_fingerprint_json = (
         SELECT c.fingerprint_json FROM input_evidence_current c
          WHERE c.agent_id=messages.agent_id AND c.family='message'
            AND c.record_id=messages.evidence_id AND c.availability='present'
          ORDER BY c.revision DESC, c.identity_incarnation DESC LIMIT 1
       ),
       input_evidence_attempt_turn_proof_json = (
         SELECT c.attempt_turn_proof_json FROM input_evidence_current c
          WHERE c.agent_id=messages.agent_id AND c.family='message'
            AND c.record_id=messages.evidence_id AND c.availability='present'
          ORDER BY c.revision DESC, c.identity_incarnation DESC LIMIT 1
       );
UPDATE turn_records
   SET input_evidence_identity_incarnation = (
         SELECT c.identity_incarnation FROM input_evidence_current c
          WHERE c.agent_id=turn_records.agent_id AND c.family='turn'
            AND c.record_id=turn_records.turn_id AND c.availability='present'
          ORDER BY c.revision DESC, c.identity_incarnation DESC LIMIT 1
       ),
       input_evidence_revision = (
         SELECT c.revision FROM input_evidence_current c
          WHERE c.agent_id=turn_records.agent_id AND c.family='turn'
            AND c.record_id=turn_records.turn_id AND c.availability='present'
          ORDER BY c.revision DESC, c.identity_incarnation DESC LIMIT 1
       ),
       input_evidence_content_digest = (
         SELECT c.content_digest FROM input_evidence_current c
          WHERE c.agent_id=turn_records.agent_id AND c.family='turn'
            AND c.record_id=turn_records.turn_id AND c.availability='present'
          ORDER BY c.revision DESC, c.identity_incarnation DESC LIMIT 1
       ),
       input_evidence_fingerprint_json = (
         SELECT c.fingerprint_json FROM input_evidence_current c
          WHERE c.agent_id=turn_records.agent_id AND c.family='turn'
            AND c.record_id=turn_records.turn_id AND c.availability='present'
          ORDER BY c.revision DESC, c.identity_incarnation DESC LIMIT 1
       ),
       input_evidence_attempt_turn_proof_json = (
         SELECT c.attempt_turn_proof_json FROM input_evidence_current c
          WHERE c.agent_id=turn_records.agent_id AND c.family='turn'
            AND c.record_id=turn_records.turn_id AND c.availability='present'
          ORDER BY c.revision DESC, c.identity_incarnation DESC LIMIT 1
       );
UPDATE tool_executions
   SET input_evidence_identity_incarnation = (
         SELECT c.identity_incarnation FROM input_evidence_current c
          WHERE c.agent_id=tool_executions.agent_id AND c.family='tool_execution'
            AND c.record_id=tool_executions.evidence_id AND c.availability='present'
          ORDER BY c.revision DESC, c.identity_incarnation DESC LIMIT 1
       ),
       input_evidence_revision = (
         SELECT c.revision FROM input_evidence_current c
          WHERE c.agent_id=tool_executions.agent_id AND c.family='tool_execution'
            AND c.record_id=tool_executions.evidence_id AND c.availability='present'
          ORDER BY c.revision DESC, c.identity_incarnation DESC LIMIT 1
       ),
       input_evidence_content_digest = (
         SELECT c.content_digest FROM input_evidence_current c
          WHERE c.agent_id=tool_executions.agent_id AND c.family='tool_execution'
            AND c.record_id=tool_executions.evidence_id AND c.availability='present'
          ORDER BY c.revision DESC, c.identity_incarnation DESC LIMIT 1
       ),
       input_evidence_fingerprint_json = (
         SELECT c.fingerprint_json FROM input_evidence_current c
          WHERE c.agent_id=tool_executions.agent_id AND c.family='tool_execution'
            AND c.record_id=tool_executions.evidence_id AND c.availability='present'
          ORDER BY c.revision DESC, c.identity_incarnation DESC LIMIT 1
       ),
       input_evidence_attempt_turn_proof_json = (
         SELECT c.attempt_turn_proof_json FROM input_evidence_current c
          WHERE c.agent_id=tool_executions.agent_id AND c.family='tool_execution'
            AND c.record_id=tool_executions.evidence_id AND c.availability='present'
          ORDER BY c.revision DESC, c.identity_incarnation DESC LIMIT 1
       );
UPDATE briefs
   SET input_evidence_identity_incarnation = (
         SELECT c.identity_incarnation FROM input_evidence_current c
          WHERE c.agent_id=briefs.agent_id AND c.family='brief'
            AND c.record_id=briefs.evidence_id AND c.availability='present'
          ORDER BY c.revision DESC, c.identity_incarnation DESC LIMIT 1
       ),
       input_evidence_revision = (
         SELECT c.revision FROM input_evidence_current c
          WHERE c.agent_id=briefs.agent_id AND c.family='brief'
            AND c.record_id=briefs.evidence_id AND c.availability='present'
          ORDER BY c.revision DESC, c.identity_incarnation DESC LIMIT 1
       ),
       input_evidence_content_digest = (
         SELECT c.content_digest FROM input_evidence_current c
          WHERE c.agent_id=briefs.agent_id AND c.family='brief'
            AND c.record_id=briefs.evidence_id AND c.availability='present'
          ORDER BY c.revision DESC, c.identity_incarnation DESC LIMIT 1
       ),
       input_evidence_fingerprint_json = (
         SELECT c.fingerprint_json FROM input_evidence_current c
          WHERE c.agent_id=briefs.agent_id AND c.family='brief'
            AND c.record_id=briefs.evidence_id AND c.availability='present'
          ORDER BY c.revision DESC, c.identity_incarnation DESC LIMIT 1
       ),
       input_evidence_attempt_turn_proof_json = (
         SELECT c.attempt_turn_proof_json FROM input_evidence_current c
          WHERE c.agent_id=briefs.agent_id AND c.family='brief'
            AND c.record_id=briefs.evidence_id AND c.availability='present'
          ORDER BY c.revision DESC, c.identity_incarnation DESC LIMIT 1
       );
UPDATE transcript_entries
   SET input_evidence_identity_incarnation = (
         SELECT c.identity_incarnation FROM input_evidence_current c
          WHERE c.agent_id=transcript_entries.agent_id AND c.family='transcript'
            AND c.record_id=transcript_entries.evidence_id AND c.availability='present'
          ORDER BY c.revision DESC, c.identity_incarnation DESC LIMIT 1
       ),
       input_evidence_revision = (
         SELECT c.revision FROM input_evidence_current c
          WHERE c.agent_id=transcript_entries.agent_id AND c.family='transcript'
            AND c.record_id=transcript_entries.evidence_id AND c.availability='present'
          ORDER BY c.revision DESC, c.identity_incarnation DESC LIMIT 1
       ),
       input_evidence_content_digest = (
         SELECT c.content_digest FROM input_evidence_current c
          WHERE c.agent_id=transcript_entries.agent_id AND c.family='transcript'
            AND c.record_id=transcript_entries.evidence_id AND c.availability='present'
          ORDER BY c.revision DESC, c.identity_incarnation DESC LIMIT 1
       ),
       input_evidence_fingerprint_json = (
         SELECT c.fingerprint_json FROM input_evidence_current c
          WHERE c.agent_id=transcript_entries.agent_id AND c.family='transcript'
            AND c.record_id=transcript_entries.evidence_id AND c.availability='present'
          ORDER BY c.revision DESC, c.identity_incarnation DESC LIMIT 1
       ),
       input_evidence_attempt_turn_proof_json = (
         SELECT c.attempt_turn_proof_json FROM input_evidence_current c
          WHERE c.agent_id=transcript_entries.agent_id AND c.family='transcript'
            AND c.record_id=transcript_entries.evidence_id AND c.availability='present'
          ORDER BY c.revision DESC, c.identity_incarnation DESC LIMIT 1
       );
UPDATE execution_protocol_attempts
   SET input_evidence_identity_incarnation = (
         SELECT c.identity_incarnation FROM input_evidence_current c
          WHERE c.agent_id=execution_protocol_attempts.agent_id AND c.family='attempt'
            AND c.record_id=execution_protocol_attempts.attempt_id AND c.availability='present'
          ORDER BY c.revision DESC, c.identity_incarnation DESC LIMIT 1
       ),
       input_evidence_revision = (
         SELECT c.revision FROM input_evidence_current c
          WHERE c.agent_id=execution_protocol_attempts.agent_id AND c.family='attempt'
            AND c.record_id=execution_protocol_attempts.attempt_id AND c.availability='present'
          ORDER BY c.revision DESC, c.identity_incarnation DESC LIMIT 1
       ),
       input_evidence_content_digest = (
         SELECT c.content_digest FROM input_evidence_current c
          WHERE c.agent_id=execution_protocol_attempts.agent_id AND c.family='attempt'
            AND c.record_id=execution_protocol_attempts.attempt_id AND c.availability='present'
          ORDER BY c.revision DESC, c.identity_incarnation DESC LIMIT 1
       ),
       input_evidence_fingerprint_json = (
         SELECT c.fingerprint_json FROM input_evidence_current c
          WHERE c.agent_id=execution_protocol_attempts.agent_id AND c.family='attempt'
            AND c.record_id=execution_protocol_attempts.attempt_id AND c.availability='present'
          ORDER BY c.revision DESC, c.identity_incarnation DESC LIMIT 1
       ),
       input_evidence_attempt_turn_proof_json = (
         SELECT c.attempt_turn_proof_json FROM input_evidence_current c
          WHERE c.agent_id=execution_protocol_attempts.agent_id AND c.family='attempt'
            AND c.record_id=execution_protocol_attempts.attempt_id AND c.availability='present'
          ORDER BY c.revision DESC, c.identity_incarnation DESC LIMIT 1
       );
UPDATE execution_protocol_outcomes
   SET input_evidence_identity_incarnation = (
         SELECT c.identity_incarnation FROM input_evidence_current c
          WHERE c.agent_id=execution_protocol_outcomes.agent_id AND c.family='outcome'
            AND c.record_id=execution_protocol_outcomes.outcome_id AND c.availability='present'
          ORDER BY c.revision DESC, c.identity_incarnation DESC LIMIT 1
       ),
       input_evidence_revision = (
         SELECT c.revision FROM input_evidence_current c
          WHERE c.agent_id=execution_protocol_outcomes.agent_id AND c.family='outcome'
            AND c.record_id=execution_protocol_outcomes.outcome_id AND c.availability='present'
          ORDER BY c.revision DESC, c.identity_incarnation DESC LIMIT 1
       ),
       input_evidence_content_digest = (
         SELECT c.content_digest FROM input_evidence_current c
          WHERE c.agent_id=execution_protocol_outcomes.agent_id AND c.family='outcome'
            AND c.record_id=execution_protocol_outcomes.outcome_id AND c.availability='present'
          ORDER BY c.revision DESC, c.identity_incarnation DESC LIMIT 1
       ),
       input_evidence_fingerprint_json = (
         SELECT c.fingerprint_json FROM input_evidence_current c
          WHERE c.agent_id=execution_protocol_outcomes.agent_id AND c.family='outcome'
            AND c.record_id=execution_protocol_outcomes.outcome_id AND c.availability='present'
          ORDER BY c.revision DESC, c.identity_incarnation DESC LIMIT 1
       ),
       input_evidence_attempt_turn_proof_json = (
         SELECT c.attempt_turn_proof_json FROM input_evidence_current c
          WHERE c.agent_id=execution_protocol_outcomes.agent_id AND c.family='outcome'
            AND c.record_id=execution_protocol_outcomes.outcome_id AND c.availability='present'
          ORDER BY c.revision DESC, c.identity_incarnation DESC LIMIT 1
       );
UPDATE execution_protocol_work_items
   SET input_evidence_identity_incarnation = (
         SELECT c.identity_incarnation FROM input_evidence_current c
          WHERE c.agent_id=execution_protocol_work_items.agent_id AND c.family='work_execution'
            AND c.record_id=execution_protocol_work_items.work_item_id AND c.availability='present'
          ORDER BY c.revision DESC, c.identity_incarnation DESC LIMIT 1
       ),
       input_evidence_revision = (
         SELECT c.revision FROM input_evidence_current c
          WHERE c.agent_id=execution_protocol_work_items.agent_id AND c.family='work_execution'
            AND c.record_id=execution_protocol_work_items.work_item_id AND c.availability='present'
          ORDER BY c.revision DESC, c.identity_incarnation DESC LIMIT 1
       ),
       input_evidence_content_digest = (
         SELECT c.content_digest FROM input_evidence_current c
          WHERE c.agent_id=execution_protocol_work_items.agent_id AND c.family='work_execution'
            AND c.record_id=execution_protocol_work_items.work_item_id AND c.availability='present'
          ORDER BY c.revision DESC, c.identity_incarnation DESC LIMIT 1
       ),
       input_evidence_fingerprint_json = (
         SELECT c.fingerprint_json FROM input_evidence_current c
          WHERE c.agent_id=execution_protocol_work_items.agent_id AND c.family='work_execution'
            AND c.record_id=execution_protocol_work_items.work_item_id AND c.availability='present'
          ORDER BY c.revision DESC, c.identity_incarnation DESC LIMIT 1
       ),
       input_evidence_attempt_turn_proof_json = (
         SELECT c.attempt_turn_proof_json FROM input_evidence_current c
          WHERE c.agent_id=execution_protocol_work_items.agent_id AND c.family='work_execution'
            AND c.record_id=execution_protocol_work_items.work_item_id AND c.availability='present'
          ORDER BY c.revision DESC, c.identity_incarnation DESC LIMIT 1
       );

INSERT OR REPLACE INTO input_evidence_prune_tombstones
    (agent_id,identity_incarnation,family,record_id,revision,content_digest,
     fingerprint_json,attempt_turn_proof_json,qualification)
SELECT agent_id,identity_incarnation,family,record_id,revision,content_digest,
       fingerprint_json,attempt_turn_proof_json,qualification
  FROM input_evidence_current
 WHERE availability <> 'present';



-- Legacy frozen eligibility members (upgrade/first-import captures whose
-- bodies predate canonical current-read columns) are backfilled onto the
-- canonical ownership columns here so online and recovery reads stop
-- consulting the shadow eligibility tables.
UPDATE messages
   SET input_evidence_identity_incarnation = (
         SELECT c.identity_incarnation FROM agent_episode_continuity c
          JOIN input_evidence_seed_membership m ON m.seed_id=c.seed_id
          WHERE c.agent_id=messages.agent_id
            AND m.family='message' AND m.record_id=messages.evidence_id
          ORDER BY c.identity_incarnation DESC LIMIT 1
       ),
       input_evidence_revision = 1,
       input_evidence_fingerprint_json = (
         SELECT m.fingerprint_json FROM agent_episode_continuity c
          JOIN input_evidence_seed_membership m ON m.seed_id=c.seed_id
          WHERE c.agent_id=messages.agent_id
            AND m.family='message' AND m.record_id=messages.evidence_id
          ORDER BY c.identity_incarnation DESC LIMIT 1
       )
 WHERE input_evidence_identity_incarnation IS NULL
   AND EXISTS (
         SELECT 1 FROM agent_episode_continuity c
          JOIN input_evidence_seed_membership m ON m.seed_id=c.seed_id
          WHERE c.agent_id=messages.agent_id
            AND m.family='message' AND m.record_id=messages.evidence_id
       );
UPDATE turn_records
   SET input_evidence_identity_incarnation = (
         SELECT c.identity_incarnation FROM agent_episode_continuity c
          JOIN input_evidence_seed_membership m ON m.seed_id=c.seed_id
          WHERE c.agent_id=turn_records.agent_id
            AND m.family='turn' AND m.record_id=turn_records.turn_id
          ORDER BY c.identity_incarnation DESC LIMIT 1
       ),
       input_evidence_revision = 1,
       input_evidence_fingerprint_json = (
         SELECT m.fingerprint_json FROM agent_episode_continuity c
          JOIN input_evidence_seed_membership m ON m.seed_id=c.seed_id
          WHERE c.agent_id=turn_records.agent_id
            AND m.family='turn' AND m.record_id=turn_records.turn_id
          ORDER BY c.identity_incarnation DESC LIMIT 1
       )
 WHERE input_evidence_identity_incarnation IS NULL
   AND EXISTS (
         SELECT 1 FROM agent_episode_continuity c
          JOIN input_evidence_seed_membership m ON m.seed_id=c.seed_id
          WHERE c.agent_id=turn_records.agent_id
            AND m.family='turn' AND m.record_id=turn_records.turn_id
       );
UPDATE tool_executions
   SET input_evidence_identity_incarnation = (
         SELECT c.identity_incarnation FROM agent_episode_continuity c
          JOIN input_evidence_seed_membership m ON m.seed_id=c.seed_id
          WHERE c.agent_id=tool_executions.agent_id
            AND m.family='tool_execution' AND m.record_id=tool_executions.evidence_id
          ORDER BY c.identity_incarnation DESC LIMIT 1
       ),
       input_evidence_revision = 1,
       input_evidence_fingerprint_json = (
         SELECT m.fingerprint_json FROM agent_episode_continuity c
          JOIN input_evidence_seed_membership m ON m.seed_id=c.seed_id
          WHERE c.agent_id=tool_executions.agent_id
            AND m.family='tool_execution' AND m.record_id=tool_executions.evidence_id
          ORDER BY c.identity_incarnation DESC LIMIT 1
       )
 WHERE input_evidence_identity_incarnation IS NULL
   AND EXISTS (
         SELECT 1 FROM agent_episode_continuity c
          JOIN input_evidence_seed_membership m ON m.seed_id=c.seed_id
          WHERE c.agent_id=tool_executions.agent_id
            AND m.family='tool_execution' AND m.record_id=tool_executions.evidence_id
       );
UPDATE briefs
   SET input_evidence_identity_incarnation = (
         SELECT c.identity_incarnation FROM agent_episode_continuity c
          JOIN input_evidence_seed_membership m ON m.seed_id=c.seed_id
          WHERE c.agent_id=briefs.agent_id
            AND m.family='brief' AND m.record_id=briefs.evidence_id
          ORDER BY c.identity_incarnation DESC LIMIT 1
       ),
       input_evidence_revision = 1,
       input_evidence_fingerprint_json = (
         SELECT m.fingerprint_json FROM agent_episode_continuity c
          JOIN input_evidence_seed_membership m ON m.seed_id=c.seed_id
          WHERE c.agent_id=briefs.agent_id
            AND m.family='brief' AND m.record_id=briefs.evidence_id
          ORDER BY c.identity_incarnation DESC LIMIT 1
       )
 WHERE input_evidence_identity_incarnation IS NULL
   AND EXISTS (
         SELECT 1 FROM agent_episode_continuity c
          JOIN input_evidence_seed_membership m ON m.seed_id=c.seed_id
          WHERE c.agent_id=briefs.agent_id
            AND m.family='brief' AND m.record_id=briefs.evidence_id
       );
UPDATE transcript_entries
   SET input_evidence_identity_incarnation = (
         SELECT c.identity_incarnation FROM agent_episode_continuity c
          JOIN input_evidence_seed_membership m ON m.seed_id=c.seed_id
          WHERE c.agent_id=transcript_entries.agent_id
            AND m.family='transcript' AND m.record_id=transcript_entries.evidence_id
          ORDER BY c.identity_incarnation DESC LIMIT 1
       ),
       input_evidence_revision = 1,
       input_evidence_fingerprint_json = (
         SELECT m.fingerprint_json FROM agent_episode_continuity c
          JOIN input_evidence_seed_membership m ON m.seed_id=c.seed_id
          WHERE c.agent_id=transcript_entries.agent_id
            AND m.family='transcript' AND m.record_id=transcript_entries.evidence_id
          ORDER BY c.identity_incarnation DESC LIMIT 1
       )
 WHERE input_evidence_identity_incarnation IS NULL
   AND EXISTS (
         SELECT 1 FROM agent_episode_continuity c
          JOIN input_evidence_seed_membership m ON m.seed_id=c.seed_id
          WHERE c.agent_id=transcript_entries.agent_id
            AND m.family='transcript' AND m.record_id=transcript_entries.evidence_id
       );
UPDATE execution_protocol_attempts
   SET input_evidence_identity_incarnation = (
         SELECT c.identity_incarnation FROM agent_episode_continuity c
          JOIN input_evidence_seed_membership m ON m.seed_id=c.seed_id
          WHERE c.agent_id=execution_protocol_attempts.agent_id
            AND m.family='attempt' AND m.record_id=execution_protocol_attempts.attempt_id
          ORDER BY c.identity_incarnation DESC LIMIT 1
       ),
       input_evidence_revision = 1,
       input_evidence_fingerprint_json = (
         SELECT m.fingerprint_json FROM agent_episode_continuity c
          JOIN input_evidence_seed_membership m ON m.seed_id=c.seed_id
          WHERE c.agent_id=execution_protocol_attempts.agent_id
            AND m.family='attempt' AND m.record_id=execution_protocol_attempts.attempt_id
          ORDER BY c.identity_incarnation DESC LIMIT 1
       )
 WHERE input_evidence_identity_incarnation IS NULL
   AND EXISTS (
         SELECT 1 FROM agent_episode_continuity c
          JOIN input_evidence_seed_membership m ON m.seed_id=c.seed_id
          WHERE c.agent_id=execution_protocol_attempts.agent_id
            AND m.family='attempt' AND m.record_id=execution_protocol_attempts.attempt_id
       );
UPDATE execution_protocol_outcomes
   SET input_evidence_identity_incarnation = (
         SELECT c.identity_incarnation FROM agent_episode_continuity c
          JOIN input_evidence_seed_membership m ON m.seed_id=c.seed_id
          WHERE c.agent_id=execution_protocol_outcomes.agent_id
            AND m.family='outcome' AND m.record_id=execution_protocol_outcomes.outcome_id
          ORDER BY c.identity_incarnation DESC LIMIT 1
       ),
       input_evidence_revision = 1,
       input_evidence_fingerprint_json = (
         SELECT m.fingerprint_json FROM agent_episode_continuity c
          JOIN input_evidence_seed_membership m ON m.seed_id=c.seed_id
          WHERE c.agent_id=execution_protocol_outcomes.agent_id
            AND m.family='outcome' AND m.record_id=execution_protocol_outcomes.outcome_id
          ORDER BY c.identity_incarnation DESC LIMIT 1
       )
 WHERE input_evidence_identity_incarnation IS NULL
   AND EXISTS (
         SELECT 1 FROM agent_episode_continuity c
          JOIN input_evidence_seed_membership m ON m.seed_id=c.seed_id
          WHERE c.agent_id=execution_protocol_outcomes.agent_id
            AND m.family='outcome' AND m.record_id=execution_protocol_outcomes.outcome_id
       );
UPDATE execution_protocol_work_items
   SET input_evidence_identity_incarnation = (
         SELECT c.identity_incarnation FROM agent_episode_continuity c
          JOIN input_evidence_seed_membership m ON m.seed_id=c.seed_id
          WHERE c.agent_id=execution_protocol_work_items.agent_id
            AND m.family='work_execution' AND m.record_id=execution_protocol_work_items.work_item_id
          ORDER BY c.identity_incarnation DESC LIMIT 1
       ),
       input_evidence_revision = 1,
       input_evidence_fingerprint_json = (
         SELECT m.fingerprint_json FROM agent_episode_continuity c
          JOIN input_evidence_seed_membership m ON m.seed_id=c.seed_id
          WHERE c.agent_id=execution_protocol_work_items.agent_id
            AND m.family='work_execution' AND m.record_id=execution_protocol_work_items.work_item_id
          ORDER BY c.identity_incarnation DESC LIMIT 1
       )
 WHERE input_evidence_identity_incarnation IS NULL
   AND EXISTS (
         SELECT 1 FROM agent_episode_continuity c
          JOIN input_evidence_seed_membership m ON m.seed_id=c.seed_id
          WHERE c.agent_id=execution_protocol_work_items.agent_id
            AND m.family='work_execution' AND m.record_id=execution_protocol_work_items.work_item_id
       );

UPDATE messages
   SET input_evidence_birth_seq = (
     SELECT m.birth_seq FROM input_query_birth_members m
      WHERE m.agent_id=messages.agent_id AND m.identity_incarnation=messages.input_evidence_identity_incarnation
        AND m.family='message' AND m.record_id=messages.evidence_id
   );
UPDATE turn_records
   SET input_evidence_birth_seq = (
     SELECT m.birth_seq FROM input_query_birth_members m
      WHERE m.agent_id=turn_records.agent_id AND m.identity_incarnation=turn_records.input_evidence_identity_incarnation
        AND m.family='turn' AND m.record_id=turn_records.turn_id
   );
UPDATE tool_executions
   SET input_evidence_birth_seq = (
     SELECT m.birth_seq FROM input_query_birth_members m
      WHERE m.agent_id=tool_executions.agent_id AND m.identity_incarnation=tool_executions.input_evidence_identity_incarnation
        AND m.family='tool_execution' AND m.record_id=tool_executions.evidence_id
   );
UPDATE briefs
   SET input_evidence_birth_seq = (
     SELECT m.birth_seq FROM input_query_birth_members m
      WHERE m.agent_id=briefs.agent_id AND m.identity_incarnation=briefs.input_evidence_identity_incarnation
        AND m.family='brief' AND m.record_id=briefs.evidence_id
   );
UPDATE transcript_entries
   SET input_evidence_birth_seq = (
     SELECT m.birth_seq FROM input_query_birth_members m
      WHERE m.agent_id=transcript_entries.agent_id AND m.identity_incarnation=transcript_entries.input_evidence_identity_incarnation
        AND m.family='transcript' AND m.record_id=transcript_entries.evidence_id
   );
UPDATE execution_protocol_attempts
   SET input_evidence_birth_seq = (
     SELECT m.birth_seq FROM input_query_birth_members m
      WHERE m.agent_id=execution_protocol_attempts.agent_id AND m.identity_incarnation=execution_protocol_attempts.input_evidence_identity_incarnation
        AND m.family='attempt' AND m.record_id=execution_protocol_attempts.attempt_id
   );
UPDATE execution_protocol_outcomes
   SET input_evidence_birth_seq = (
     SELECT m.birth_seq FROM input_query_birth_members m
      WHERE m.agent_id=execution_protocol_outcomes.agent_id AND m.identity_incarnation=execution_protocol_outcomes.input_evidence_identity_incarnation
        AND m.family='outcome' AND m.record_id=execution_protocol_outcomes.outcome_id
   );
UPDATE execution_protocol_work_items
   SET input_evidence_birth_seq = (
     SELECT m.birth_seq FROM input_query_birth_members m
      WHERE m.agent_id=execution_protocol_work_items.agent_id AND m.identity_incarnation=execution_protocol_work_items.input_evidence_identity_incarnation
        AND m.family='work_execution' AND m.record_id=execution_protocol_work_items.work_item_id
   );
