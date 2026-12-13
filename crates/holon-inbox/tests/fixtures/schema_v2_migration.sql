-- Shipped v1-to-v2 migration from 12346fcba (#4834).
CREATE TABLE IF NOT EXISTS inbox_webhook_tokens (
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
CREATE INDEX IF NOT EXISTS idx_inbox_webhook_tokens_owner
    ON inbox_webhook_tokens (owner_agent_id, webhook_name);
