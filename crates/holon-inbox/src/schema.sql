-- 1. Per-agent O(1) monotonic watermarks, quota counters, and wake gate state.
CREATE TABLE inbox_agent_state (
    owner_agent_id           TEXT PRIMARY KEY,
    wake_instance            TEXT NOT NULL DEFAULT '',
    head_position            INTEGER NOT NULL DEFAULT 0,
    retained_floor_position  INTEGER NOT NULL DEFAULT 0,
    -- Highest position whose wake_class permits waking (`windowed` or `immediate`).
    -- `record_only` entries advance head_position without advancing eligible_wake_position.
    eligible_wake_position   INTEGER NOT NULL DEFAULT 0,
    -- Highest head_position already discharged to RuntimeHandle wake admission.
    -- Decoupled from acked_at so unacked entries never cause infinite wake loops.
    discharged_position      INTEGER NOT NULL DEFAULT 0,
    wake_window_started_at   TEXT,
    wake_hold_until          TEXT,
    unread_count             INTEGER NOT NULL DEFAULT 0,
    unread_bytes             INTEGER NOT NULL DEFAULT 0,
    wake_attempts            INTEGER NOT NULL DEFAULT 0,
    next_wake_retry_at       TEXT,
    last_wake_error          TEXT,
    updated_at               TEXT NOT NULL
);

CREATE INDEX idx_inbox_agent_state_pending_wake
    ON inbox_agent_state (eligible_wake_position, discharged_position, wake_hold_until);

-- 2. Intake bindings: default ExternalTrigger binding (Tier 1) + MCP subscriptions (Tier 2).
CREATE TABLE inbox_bindings (
    binding_id         TEXT PRIMARY KEY,
    owner_agent_id     TEXT NOT NULL,
    kind               TEXT NOT NULL, -- 'external_trigger' | 'mcp_subscription'
    generation         INTEGER NOT NULL DEFAULT 1,
    notify_policy      TEXT NOT NULL DEFAULT 'coalesced', -- 'coalesced' | 'quiet'
    quiet_window_ms    INTEGER NOT NULL DEFAULT 0,
    max_hold_ms        INTEGER NOT NULL DEFAULT 0,
    status             TEXT NOT NULL, -- 'opening' | 'active' | 'paused' | 'revoked' | 'degraded'
    config_json        TEXT NOT NULL DEFAULT '{}', -- MCP installation/event/args/grant or Tier 1 mapping rules
    remote_checkpoint  TEXT,
    gap_detected       INTEGER NOT NULL DEFAULT 0,
    last_error         TEXT,
    mcp_failure_kind   TEXT, -- allowlisted evidence, not the last_error message
    created_at         TEXT NOT NULL,
    updated_at         TEXT NOT NULL
);

CREATE INDEX idx_inbox_bindings_owner_status
    ON inbox_bindings (owner_agent_id, kind, status);

-- 2b. Capability tokens for dedicated webhook ingress (v2).
CREATE TABLE inbox_webhook_tokens (
    binding_id       TEXT PRIMARY KEY REFERENCES inbox_bindings(binding_id) ON DELETE CASCADE,
    owner_agent_id   TEXT NOT NULL,
    webhook_name     TEXT NOT NULL,
    token_sha256     TEXT NOT NULL UNIQUE,
    token_fingerprint TEXT NOT NULL,
    token_secret     TEXT NOT NULL,
    created_at       TEXT NOT NULL,
    updated_at       TEXT NOT NULL,
    UNIQUE (owner_agent_id, webhook_name)
);

CREATE INDEX idx_inbox_webhook_tokens_owner
    ON inbox_webhook_tokens (owner_agent_id, webhook_name);

-- 3. Narrow, immutable per-occurrence metadata rows ordered by per-agent position.
CREATE TABLE inbox_entries (
    owner_agent_id      TEXT NOT NULL,
    position            INTEGER NOT NULL,
    entry_id            TEXT NOT NULL UNIQUE,
    binding_id          TEXT NOT NULL REFERENCES inbox_bindings(binding_id),
    binding_generation  INTEGER NOT NULL,
    external_event_id   TEXT,
    source              TEXT NOT NULL,
    event_name          TEXT NOT NULL,
    subject             TEXT,
    group_key           TEXT,
    wake_class          TEXT NOT NULL DEFAULT 'immediate', -- 'immediate' | 'windowed' | 'record_only'
    wake_filter_suppressed INTEGER NOT NULL DEFAULT 0,
    wake_eligible       INTEGER DEFAULT 0, -- NULL only for unprovable legacy candidates
    summary             TEXT NOT NULL,
    payload_size        INTEGER NOT NULL DEFAULT 0,
    provenance_json     TEXT NOT NULL,
    occurred_at         TEXT NOT NULL,
    received_at         TEXT NOT NULL,
    acked_at            TEXT,
    entity_key          TEXT COLLATE BINARY,
    operation_key       TEXT COLLATE BINARY,
    PRIMARY KEY (owner_agent_id, position)
);

CREATE INDEX idx_inbox_entries_unread_scan
    ON inbox_entries (owner_agent_id, acked_at, position);

CREATE INDEX idx_inbox_entries_group_scan
    ON inbox_entries (owner_agent_id, group_key, acked_at, position)
    WHERE group_key IS NOT NULL;

CREATE INDEX idx_inbox_entries_wait_match
    ON inbox_entries (binding_id, binding_generation, subject, position);

-- A business key can identify multiple independently delivered copies.
CREATE INDEX idx_inbox_entries_entity_key
    ON inbox_entries (owner_agent_id, entity_key, position)
    WHERE entity_key IS NOT NULL;
CREATE INDEX idx_inbox_entries_operation_key
    ON inbox_entries (owner_agent_id, operation_key, position)
    WHERE operation_key IS NOT NULL;

-- 4. Vertically partitioned raw payload storage (loaded only on detail read).
CREATE TABLE inbox_payloads (
    entry_id        TEXT PRIMARY KEY REFERENCES inbox_entries(entry_id) ON DELETE CASCADE,
    content_type    TEXT NOT NULL,
    payload_sha256  TEXT NOT NULL,
    payload_blob    BLOB NOT NULL
);

-- 5. Scoped deduplication tombstones retained across the upstream replay horizon.
CREATE TABLE inbox_dedup_tombstones (
    binding_id            TEXT NOT NULL,
    binding_generation    INTEGER NOT NULL,
    external_event_id     TEXT NOT NULL,
    owner_agent_id        TEXT NOT NULL,
    payload_sha256        TEXT NOT NULL,
    first_entry_id        TEXT NOT NULL,
    first_position        INTEGER NOT NULL,
    conflict_quarantined  INTEGER NOT NULL DEFAULT 0,
    received_at           TEXT NOT NULL,
    expires_at            TEXT NOT NULL,
    PRIMARY KEY (binding_id, binding_generation, external_event_id)
);

CREATE INDEX idx_inbox_dedup_expires_at
    ON inbox_dedup_tombstones (expires_at);

CREATE INDEX idx_inbox_dedup_owner
    ON inbox_dedup_tombstones (owner_agent_id);

-- 6. Exact WaitFor(external) claims serialized with inbox intake.
CREATE TABLE inbox_wait_claims (
    wait_id             TEXT NOT NULL,
    wait_generation     INTEGER NOT NULL,
    owner_agent_id      TEXT NOT NULL,
    work_item_id        TEXT,
    binding_id          TEXT NOT NULL,
    binding_generation  INTEGER NOT NULL,
    after_position      INTEGER NOT NULL,
    subject             TEXT,
    matched_entry_id    TEXT,
    matched_position    INTEGER,
    admission_status    TEXT NOT NULL, -- 'armed' | 'matched_pending' | 'admitted' | 'cancelled'
    created_at          TEXT NOT NULL,
    updated_at          TEXT NOT NULL,
    PRIMARY KEY (wait_id, wait_generation)
);

CREATE INDEX idx_inbox_wait_claims_active_match
    ON inbox_wait_claims (binding_id, binding_generation, admission_status, after_position);
