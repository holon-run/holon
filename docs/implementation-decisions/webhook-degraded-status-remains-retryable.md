# Inbox Webhook `degraded` Status Remains Retryable

## Decision

Treat `degraded` as a health signal, not token revocation. A webhook token
continues to resolve while its binding is degraded, so unread backpressure
continues to return `429` rather than becoming `403`. After a successful intake
once unread usage is below the limit, the binding returns to `active`.

## Boundary

Only `revoke` and generation changes fence a webhook token. The health status
and its `last_error` remain observable through the control-plane listing,
without changing default limits or the existing `413` payload contract.
