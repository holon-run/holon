-- Durable force-delete audit log (#5575).
-- Keyed by deletion_id (no FK to agent_deletion_jobs, which can be replaced at
-- same-ID reincarnation), never purged by private-history cleanup, and
-- independent of runtime-history retention GC.
CREATE TABLE IF NOT EXISTS agent_force_delete_audits (
    deletion_id TEXT PRIMARY KEY NOT NULL,
    event_kind TEXT NOT NULL CHECK(event_kind = 'agent_force_delete_requested'),
    agent_id TEXT NOT NULL,
    incarnation INTEGER NOT NULL,
    control_principal TEXT NOT NULL,
    declared_caller_agent_id TEXT,
    requested_at TEXT NOT NULL,
    audit_json TEXT NOT NULL,
    job_status TEXT NOT NULL,
    job_phase TEXT NOT NULL,
    completed_at TEXT,
    recovery_decisions_json TEXT NOT NULL DEFAULT '[]'
);

CREATE INDEX IF NOT EXISTS idx_agent_force_delete_audits_agent
    ON agent_force_delete_audits(agent_id, incarnation, requested_at DESC);
