-- No FK to agent_deletion_jobs: that row can be replaced at reincarnation.
CREATE TABLE deletion_handoffs (
    deletion_id TEXT PRIMARY KEY NOT NULL,
    agent_id TEXT NOT NULL,
    incarnation INTEGER NOT NULL,
    policy_version INTEGER NOT NULL CHECK(policy_version = 1),
    handed_off_at TEXT,
    completed_at TEXT,
    UNIQUE (deletion_id, incarnation),
    CHECK(completed_at IS NULL OR handed_off_at IS NOT NULL)
);
CREATE TABLE deletion_resources (
    deletion_id TEXT NOT NULL,
    incarnation INTEGER NOT NULL,
    execution_root_id TEXT NOT NULL,
    registration_hash TEXT,
    generation_token TEXT,
    status TEXT NOT NULL CHECK(status IN
        ('pending','checking','removed','retained','resolved_elsewhere')),
    reason TEXT,
    attempt_id TEXT,
    checking_owner TEXT,
    intent_at TEXT,
    version INTEGER NOT NULL DEFAULT 1,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (deletion_id, incarnation, execution_root_id),
    FOREIGN KEY (deletion_id, incarnation) REFERENCES deletion_handoffs(deletion_id, incarnation)
);
CREATE INDEX idx_deletion_resources_open ON deletion_resources(status, deletion_id)
    WHERE status IN ('pending','checking','retained');
CREATE INDEX idx_deletion_handoff_owner ON deletion_handoffs(agent_id, incarnation);
CREATE UNIQUE INDEX idx_deletion_resource_intent ON deletion_resources(execution_root_id)
    WHERE status='checking' AND intent_at IS NOT NULL;
