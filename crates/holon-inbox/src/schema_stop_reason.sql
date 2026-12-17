ALTER TABLE inbox_bindings ADD COLUMN stop_reason TEXT;

UPDATE inbox_bindings
SET stop_reason = 'retired_on_terminal',
    last_error = NULL,
    mcp_failure_kind = NULL
WHERE kind = 'mcp_subscription'
  AND status = 'paused'
  AND last_error = 'retired: terminal lifecycle event';

UPDATE inbox_bindings
SET stop_reason = 'expired',
    last_error = NULL,
    mcp_failure_kind = NULL
WHERE kind = 'mcp_subscription'
  AND status = 'paused'
  AND last_error = 'retired: ttl expired';

UPDATE inbox_bindings
SET stop_reason = 'authorization_revoked',
    mcp_failure_kind = NULL
WHERE kind = 'mcp_subscription'
  AND status = 'paused'
  AND last_error IN (
    'revoked: grant removed or installation unavailable',
    'revoked: delivery mode no longer granted'
  );
