-- Shipped v2-to-v3 migration from 4928f5b2c (#5191).
ALTER TABLE inbox_bindings ADD COLUMN mcp_failure_kind TEXT;
