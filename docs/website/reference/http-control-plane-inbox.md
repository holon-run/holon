---
title: "HTTP: Inbox, webhooks, and callbacks"
summary: HTTP endpoints for the agent Event Inbox, inbox webhooks, MCP subscriptions, and webhook or callback wakeups.
order: 20.4
---

# HTTP: Inbox, webhooks, and callbacks

Inspect and acknowledge Event Inbox deliveries, provision or rotate inbox webhooks, manage MCP inbox subscriptions, and handle external webhook or legacy callback wakeups.

See [HTTP control plane](./http-control-plane.md) for authentication, ingress trust boundaries, and discovery endpoints.

## Inbox and inbox webhooks

Agent inbox control routes require standard control-plane authentication.
The path selects the inbox, regardless of `x-holon-caller-agent-id`.
Webhook management (`webhooks*`) requires the target's `ExternalTrigger` capability.

**`GET /api/control/agents/:id/inbox/status`** — Inbox watermarks and health

Returns `head_position`, `retained_floor_position`, `eligible_wake_position`,
`discharged_position`, wake retry diagnostics, unread totals (`unread_count`,
`unread_bytes`, `oldest_unread_at`), and `bindings` health.

**`GET /api/control/agents/:id/inbox/entries`** — Page inbox entries

Returns a bounded page (`limit` 1–200, default 50). Supports optional
`after_position` (exclusive cursor; omitting it starts at
`retained_floor_position`, while an explicit value below
`retained_floor_position` returns `409 gap_detected`), `binding_id`,
`group_key`, `group_by_key`, and `include_acked`.

**`GET /api/control/agents/:id/inbox/entries/:entry_id`** — Read inbox entry detail

Returns entry metadata and decoded payload (`payload_json`, `payload_text`, or
`payload_base64`) with `Cache-Control: no-store`.

**`GET /api/control/agents/:id/inbox/context`** — Read an anchored inbox context window

Requires query parameter `position`; accepts optional `before` and `after`
(`0–50`, default `10`). Returns `anchor_position`, `scope`
(`same_conversation` or `anchor_only_no_reliable_key`), `before` (`more`,
`retention_truncated`, `natural_end`, or `uncertain`) and `after` (`more`,
`natural_end`, or `uncertain`), `entries` in ascending position order, and
`retained_floor_position`, with `Cache-Control: no-store`. Does not
acknowledge entries. Returns `404` when no retained entry exists at
`position`.

**`GET /api/control/agents/:id/inbox/lookup`** — Look up inbox deliveries by business key

Requires exactly one of `entity_key` or `operation_key`, a structured
`v1:`-prefixed key of at most `512` encoded bytes; a malformed key returns
`400`. Accepts optional `after_position` (exclusive cursor, defaulting to
`retained_floor_position`; a cursor below the floor returns `409 gap_detected`)
and `limit` (`1–200`, default `50`). Returns read-only delivery metadata in
ascending position order, including acknowledged deliveries (`entries`,
`next_after_position`, `has_more`, and `retained_floor_position`). A miss does
not prove an operation never occurred.

**`POST /api/control/agents/:id/inbox/ack`** — Acknowledge inbox entries

Accepts `{"entry_ids": ["..."]}` or `{"through_position": N, "read_next": {...}}`.
Returns `ok`, `agent_id`, `acked_count`, and optional `page`. In `read_next`, an
omitted `after_position` defaults to `through_position`, while an explicit
cursor below `retained_floor_position` returns `409 gap_detected`. Returns `409
position_beyond_head` if `through_position` exceeds `head_position`.

**`GET /api/control/agents/:id/inbox/webhooks`** — List inbox webhook bindings

Lists sanitized webhook bindings (`binding_id`, `webhook_name`, `status`,
`generation`, `notify_policy`, `quiet_window_ms`, `max_hold_ms`,
`token_fingerprint`, `callback_base_url_is_loopback`, and optional UTC RFC 3339
binding timestamps `created_at` and `updated_at`); tokens are never returned.
`created_at` and `updated_at` reflect the binding's creation and latest update
times, not token issuance times.

**`POST /api/control/agents/:id/inbox/webhooks/ensure`** — Ensure inbox webhook URL

Idempotently creates or updates a named webhook binding (`name` defaults to
`"default"`, `policy` defaults to `"coalesced"` (`"coalesced"` or `"quiet"`),
`quiet_window_ms` and `max_hold_ms` default to `0`). Submitting an existing
active name updates its configuration and reuses the current token
(`rotated: false`); it is not a read-only lookup. Creating a new binding or
reactivating a revoked binding issues a new token (`rotated: true`). Accepts an optional
`filters` object with optional `receive` (retention) and `wake` (unsolicited
wake) rules. Each rule accepts optional `include` and `exclude` match objects
with optional `group_key` and `event_name` string arrays. Matching is exact and
case-sensitive without trimming: values within a field are ORed, fields present
in a match object are ANDed, a specified field matches only when the event
carries that metadata, `{}` matches every event, and an empty array matches
nothing. `exclude` wins, and omitting `include` allows anything not excluded.
Omitting `filters` clears existing rules. Returns `webhook_url` and
`token_fingerprint` with `Cache-Control: no-store`.

**`POST /api/control/agents/:id/inbox/webhooks/rotate`** — Rotate inbox webhook token

Rotates the named binding (`name` defaults to `"default"`) and returns the new
`webhook_url` with `Cache-Control: no-store`.

**`POST /api/control/agents/:id/inbox/webhooks/revoke`** — Revoke inbox webhook binding

Revokes the named webhook binding (`name` defaults to `"default"`).

**`POST /api/inbox/webhooks/:webhook_token`** — Public inbox webhook ingress

Accepts capability-token webhook requests (`256 KB` HTTP body limit), commits
the event to the agent's inbox without synchronously cold-starting the agent,
and triggers the asynchronous wake bridge. Returns `202 Accepted` with `ok`,
`binding_id`, `disposition` (`inserted`, `duplicate`, or `coalesced_ping`),
`entry_id`, and `position`. Reusing the same external event ID with the same
payload returns `202 Accepted` with `disposition: duplicate`; reusing it with a
different payload returns `409` with `code: external_event_id_conflict` and
`retryable: false`. Both responses return the original `entry_id` and `position`.
Returns `413 payload_too_large` when payload limits are exceeded and
`429 inbox_backpressure` when unread limits (`10,000` entries or `64 MiB`) are
reached.

## MCP subscriptions

Subscriptions and [connector tool calls](./http-control-plane-connectors.md) require control-plane authentication. Holon checks the target agent’s connector access. The caller cannot lend its permissions to the target.

**`GET /api/control/agents/:id/inbox/subscriptions`** — List MCP inbox subscriptions

Returns `{ "ok": true, "agent_id": "...", "items": [...] }` containing the
agent's MCP event subscription bindings (`binding_id`, `connector_id`,
`event_name`, `arguments`, `delivery_mode`, `status`, `generation`,
`notify_policy`, `quiet_window_ms`, `max_hold_ms`, `retire_on_terminal`,
`expires_at`, `remote_checkpoint`, `gap_detected`, `last_error`, `created_at`,
`updated_at`). Pass `view=diagnosis` to return only health fields (`binding_id`,
`generation`, `status`, `has_checkpoint`, `gap_detected`, and `diagnosis`)
instead of the standard subscription representation; the diagnostic view never
includes subscription arguments, checkpoint tokens, or raw worker error
messages.

**`POST /api/control/agents/:id/inbox/subscriptions`** — Add or resume MCP inbox subscription

Validates operator grants, connects to the MCP server to verify
`io.modelcontextprotocol/events` and the event's `inputSchema`, and idempotently
opens or resumes the subscription binding. Request body fields mirror
`holon inbox sub add`:

```json
{
  "event_name": "example.events",
  "connector_id": "team-events",
  "arguments": { "repo": "example/project" },
  "policy": "coalesced",
  "quiet_window_ms": 0,
  "max_hold_ms": 0,
  "delivery": "auto",
  "retire_on_terminal": true,
  "ttl_ms": 1800000
}
```

Only `event_name` is required; `connector_id`, `arguments`, `policy`
(`coalesced` or `quiet`), `quiet_window_ms`, `max_hold_ms`, `delivery` (`auto`,
`poll`, or `stream`), `retire_on_terminal` (default `true`), `ttl_ms`
(positive milliseconds), and `filters` (same `receive`/`wake` shape and
omit-to-clear semantics as `POST /api/control/agents/:id/inbox/webhooks/ensure`)
are optional. Returns `ok`, `agent_id`, `binding_id`, `connector_id`,
`event_name`, `delivery_mode`, `status`, `generation`, `start_position`, and
`created`.

**`GET /api/control/agents/:id/inbox/subscriptions/:binding_id`** — Get MCP subscription status

Returns `{ "ok": true, "subscription": { ... } }` with the same fields as the
list entry, or `404 subscription_not_found`. Pass `view=diagnosis` to return
only the health fields listed above instead of the standard subscription
representation.

**`DELETE /api/control/agents/:id/inbox/subscriptions/:binding_id`** — Remove MCP subscription

Bumps the binding `generation`, cancels armed wait claims, marks the binding
`revoked`, and stops its background worker. Returns `ok`, `binding_id`,
`owner_agent_id`, `status`, and `generation`, or `404 subscription_not_found`.

Common error responses across the MCP subscription endpoints and the connector
tool endpoints:
`400 mcp_invalid_arguments` (or `mcp_configuration_error`),
`403 mcp_grant_denied`, `404 source_unavailable`,
`404 subscription_not_found`, `409 ambiguous_source` (includes `event_name` and
`candidates`), `422 mcp_unsupported_capability`,
`502 mcp_authentication_failed` (or `mcp_transport_error`), and
`504 mcp_timeout`.

## Webhooks & callbacks

**`POST /api/callbacks/wake/:callback_token`** — Callback wake (deprecated alias)

Deprecated compatibility alias (`Deprecation: true`, `202 Accepted`) routed
through Event Inbox. Accepts inbox webhook tokens directly or falls back to
active legacy `wake_hint` external triggers via an isolated, create-if-absent
`legacy-callback:{agent_id}` compatibility binding. Wake delivery is
agent-scoped through `inbox_wake_bridge` and does not auto-resolve legacy
`WaitFor(wake="external")` conditions; the awakened agent inspects the inbox
entry and explicitly calls `PickWorkItem(clear_blocker=true, reason=...)` to
resume a waiting WorkItem. Prefer `POST /api/inbox/webhooks/:webhook_token` for
new integrations. Legacy `POST /api/webhooks/generic/:agent_id` and
`POST /api/callbacks/enqueue/:callback_token` have been retired.

## Legacy external triggers

**`POST /api/control/agents/:id/external-triggers/ensure`** — Ensure default external trigger

Returns the agent's active default `wake_hint` capability or creates one on
demand (`ok`, `agent_id`, `external_trigger_id`, `trigger_url`, `delivery_mode`,
`status`, and `created`) with `Cache-Control: no-store`. The target agent must have the `ExternalTrigger` capability.

**`POST /api/control/agents/:id/external-triggers/revoke`** — Revoke external trigger

Revokes the active default external trigger, or a specific trigger when
`{"external_trigger_id": "..."}` is provided. Returns `ok`, `agent_id`, and
`revoked` metadata (or `404` when an explicit `external_trigger_id` does not
exist). The target agent must have the `ExternalTrigger` capability.

**`POST /api/control/agents/:id/reset-callback`** — Rotate default external trigger

Revokes the current default capability and issues a replacement (`ok`,
`agent_id`, `external_trigger_id`, `trigger_url`, `delivery_mode`, and `status`).
The target agent must have the `ExternalTrigger` capability.

**`GET /api/control/agents/:id/external-triggers`** — List external triggers

Read-only diagnostic list of retained active and revoked external triggers for
the agent. Supports cursor pagination (`limit` 1–100, default 20; `cursor`) and
an optional exact 16-lowercase-hex `fingerprint` filter. Returns trigger
metadata, `token_fingerprint`, and `callback_base_url_is_loopback` only;
plain-text tokens, full hashes, and callback URLs are never returned by this
route. The target agent must have the `ExternalTrigger` capability.

**`POST /api/control/agents/:id/external-triggers/:external_trigger_id/reveal`** — Reveal active external trigger token

Reads the stored plain-text callback token and `trigger_url` for one active
external trigger. Like `ensure`, this uses ordinary control admission, including
trusted-local access and supported sessions. No additional static control
token is required. Responses include `Cache-Control: no-store`. Returns `404` when the
agent or trigger does not exist, `409 trigger_not_active` when revoked, and
`409 token_unavailable` when no stored token verifies against its hash.
