-- 7. Exclusive single-consumer event source streams, dedup, staging, and pending fan-out.
CREATE TABLE inbox_source_streams (
    stream_key               TEXT PRIMARY KEY,
    exclusive_host_key       TEXT NOT NULL,
    trusted_provider_id      TEXT NOT NULL,
    recovery_mode            TEXT NOT NULL, -- 'offset' | 'live_only'
    intake_scope_digest      TEXT NOT NULL,
    stream_generation        INTEGER NOT NULL DEFAULT 1,
    lease_token              TEXT NOT NULL,
    committed_cursor         TEXT,
    last_committed_seq       INTEGER NOT NULL DEFAULT 0,
    source_dedup_count       INTEGER NOT NULL DEFAULT 0,
    pending_delivery_count   INTEGER NOT NULL DEFAULT 0,
    pending_payload_bytes    INTEGER NOT NULL DEFAULT 0,
    gap_detected             INTEGER NOT NULL DEFAULT 0,
    last_gap_kind            TEXT,
    last_gap_replayable      INTEGER,
    last_gap_reason          TEXT,
    last_gap_since_cursor    TEXT,
    last_gap_observed_at     TEXT,
    created_at               TEXT NOT NULL,
    updated_at               TEXT NOT NULL
);

CREATE INDEX idx_inbox_source_streams_host
    ON inbox_source_streams (exclusive_host_key);

CREATE TABLE inbox_source_dedup (
    stream_key            TEXT NOT NULL REFERENCES inbox_source_streams(stream_key) ON DELETE CASCADE,
    source_event_id       TEXT NOT NULL,
    payload_sha256        TEXT NOT NULL,
    source_seq            INTEGER NOT NULL,
    conflict_quarantined  INTEGER NOT NULL DEFAULT 0,
    received_at           TEXT NOT NULL,
    expires_at            TEXT NOT NULL,
    PRIMARY KEY (stream_key, source_event_id)
);

CREATE INDEX idx_inbox_source_dedup_prune
    ON inbox_source_dedup (stream_key, source_seq);

CREATE INDEX idx_inbox_source_dedup_expires
    ON inbox_source_dedup (expires_at);

CREATE TABLE inbox_source_events (
    stream_key      TEXT NOT NULL REFERENCES inbox_source_streams(stream_key) ON DELETE CASCADE,
    source_seq      INTEGER NOT NULL,
    source_event_id TEXT NOT NULL,
    event_type      TEXT NOT NULL,
    occurred_at     TEXT NOT NULL,
    content_type    TEXT NOT NULL,
    payload_sha256  TEXT NOT NULL,
    payload_blob    BLOB NOT NULL,
    payload_bytes   INTEGER NOT NULL,
    entity_key      TEXT COLLATE BINARY,
    operation_key   TEXT COLLATE BINARY,
    created_at      TEXT NOT NULL,
    PRIMARY KEY (stream_key, source_seq)
);

CREATE TABLE inbox_source_pending_deliveries (
    stream_key            TEXT NOT NULL,
    source_seq            INTEGER NOT NULL,
    binding_id            TEXT NOT NULL,
    binding_generation    INTEGER NOT NULL,
    owner_agent_id        TEXT NOT NULL,
    source                TEXT NOT NULL,
    event_name            TEXT NOT NULL,
    subject               TEXT,
    group_key             TEXT,
    wake_class            TEXT NOT NULL DEFAULT 'immediate',
    summary               TEXT NOT NULL,
    provenance_json       TEXT NOT NULL DEFAULT '{}',
    projected_hints_json  TEXT NOT NULL DEFAULT '{}',
    attempts              INTEGER NOT NULL DEFAULT 0,
    next_retry_at         TEXT,
    last_error            TEXT,
    created_at            TEXT NOT NULL,
    updated_at            TEXT NOT NULL,
    PRIMARY KEY (stream_key, source_seq, binding_id, binding_generation),
    FOREIGN KEY (stream_key, source_seq)
        REFERENCES inbox_source_events(stream_key, source_seq) ON DELETE CASCADE
);

CREATE INDEX idx_inbox_source_pending_stream_binding_order
    ON inbox_source_pending_deliveries (stream_key, binding_id, binding_generation, source_seq);

CREATE INDEX idx_inbox_source_pending_binding_order
    ON inbox_source_pending_deliveries (binding_id, binding_generation, stream_key, source_seq);

CREATE INDEX idx_inbox_source_pending_owner
    ON inbox_source_pending_deliveries (owner_agent_id, binding_id, binding_generation, stream_key, source_seq);

CREATE INDEX idx_inbox_source_pending_stream_seq
    ON inbox_source_pending_deliveries (stream_key, source_seq);
