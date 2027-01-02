---
title: "HTTP: Messages, queues, and operator bindings"
summary: HTTP endpoints for public enqueue, prompts, send and invoke, cross-node delivery, queue operations, message shapes, and operator transport bindings.
order: 20.2
---

# HTTP: Messages, queues, and operator bindings

Enqueue external messages, send operator prompts, message or invoke local and cross-node agents, manage pending queues and dead letters, and configure operator transport bindings. This page also documents canonical message shapes.

See [HTTP control plane](./http-control-plane.md) for authentication, ingress trust boundaries, and discovery endpoints.

## Enqueue (public ingress)

**`POST /api/agents/:id/enqueue`** — Enqueue a message

Accepts external callers on the public HTTP surface. When the server is in
**bearer mode**, this route calls `authorize_remote_access` and requires the
control token just like read-only routes. In **local mode** no auth header is
needed.

The runtime classifies origin, trust, and priority; public callers may not
override trust or use `interject` priority.
Request shape:

```json
{
  "kind": "channel_event | webhook_event",
  "priority": "next | normal | background",
  "text": "plain text body",
  "json": { "structured": "body" },
  "body": { "type": "text", "text": "…" },
  "origin": {
    "kind": "channel",
    "channel_id": "slack-general",
    "sender_id": "U123"
  },
  "metadata": {},
  "correlation_id": "optional-correlation",
  "causation_id": "optional-causation"
}
```

Response:

```json
{ "ok": true, "agent_id": "main", "message_id": "msg-abc123" }
```

**`POST /api/enqueue`** (no agent in path) — Enqueue to default agent.

## Prompts, messages, and invocations

**`POST /api/control/agents/:id/prompt`** — Send an operator prompt

Sends a prompt that enters the agent queue as an operator message with
`trusted_operator` classification. The `200` receipt is issued once the message
and its recoverable scheduling intent are durably committed; it does not wait
for agent activation, runtime bootstrap, or the provider, and admission does
not mean execution. Activation and turn processing continue asynchronously,
and a failed activation settles in the background while the queued message
stays recoverable.

```json
{ "text": "What is the current status?" }
```

Optional fields include `client_request_id`, `expected_incarnation`,
`work_item_id`, and `attachments`. Responses are classified from typed
per-request commit evidence:

- `200 OK`: durably accepted (`disposition: "accepted"` or `"duplicate"` when
  `client_request_id` is supplied). If the SQL commit succeeded with an
  authoritative `Accepted` receipt for this incarnation and request but only a
  recoverable derived projection/publication step failed, the endpoint still
  returns `200` with the original `message_id`, emits a sanitized `WARN`, and
  wakes reconciliation so the message is consumed once after recovery.
- `409 Conflict`: transient pre-commit owner contention (`agent_mutation_busy`,
  `agent_mutation_owner_replaced`) returns `retryable: true`; identity
  (`agent_incarnation_mismatch`) and idempotency (`idempotency_conflict`)
  conflicts return `retryable: false`.
- `503 Service Unavailable`: a prior recoverable reconciliation block
  (`agent_reconciliation_pending`) or quarantine (`agent_quarantined`) prevented
  this request before commit (`retryable: true`, `Retry-After: 1`).
- `500 Internal Server Error`: unknown commit outcome
  (`runtime_db_outcome_unknown`, `runtime_commit_outcome_unknown`) or
  post-commit invariant violation (`runtime_invariant_violation`) with
  `retryable: false` and explicit `context.commit_state`.

All HTTP responses include an `x-request-id` correlation header, and the
unified response layer emits one sanitized structured `ERROR` log per `5xx`
response (using the static route template and safe reason/commit metadata,
without raw URIs, bodies, credentials, attachments, or unfiltered error chains).

**`POST /api/control/agents/:id/send-message`** — Send agent message

Sends a direct agent-to-agent message as the path agent using the shared agent
messaging service and the caller's authority context (same contract as
`SendAgentMessage`). Preserves agent identity; it is not an operator prompt.
Idempotency conflicts return `409 idempotency_conflict`.

```json
{
  "target_agent_id": "reviewer",
  "message": "Please check PR #42",
  "forward": false,
  "reply_context_id": null,
  "correlation_id": null,
  "idempotency_key": "req-42"
}
```

Required fields are `target_agent_id` and `message`; optional fields are
`forward`, `reply_context_id`, `correlation_id`, `idempotency_key`,
`authority_class`, and `invocation_context`.

**`POST /api/control/agents/:id/invoke`** — Invoke agent

Invokes an existing agent or creates and invokes a supervised subagent as the
path agent, returning a tracked invocation task handle (same contract as
`InvokeAgent`).

```json
{
  "target": {
    "kind": "existing_agent",
    "agent_id": "reviewer",
    "reply_timeout_ms": 60000
  },
  "initial_message": "Audit the latest diff"
}
```

`target` is either `{ "kind": "existing_agent", "agent_id": "...", "reply_timeout_ms": ... }`
or `{ "kind": "new_subagent", ... }` with optional `template`, `name`,
`workspace_mode` (`"inherit"` or `"worktree"`), `model`, and
`execution_driver`. Optional top-level fields are `authority_class` and
`invocation_context`.

## Cross-node messages

**`POST /api/control/remote-messages`** — Send a principal-bound cross-node message or invocation

Delivers one message to an existing agent as the authenticated operator
principal. A local caller declaration (`HOLON_CALLER_AGENT_ID`) sent with the
request is trace metadata only and never authenticates the call or changes the
principal.

```json
{
  "target_agent_id": "worker",
  "message": "Record this update",
  "invoke": false
}
```

All three fields are required. The message carries `RuntimeInstruction` and
records the operator principal separately for audit and reply authorization.
`target_agent_id` must name an existing agent other than `self`, `message`
must not be blank, and unavailable or disallowed targets return `404`.

The response contains the flattened `AgentMessageDeliveryReceipt`
(`delivery_id`, `target_agent_id`, `outcome`, `state`, and related fields).
When `invoke` is `true`, it also includes an `invocation_id` for reply polling
through `GET /api/control/remote-invocations/:id`. Peer routing, correlation,
and idempotency fields are not accepted.

**`GET /api/control/remote-invocations/:id`** — Query a principal-bound cross-node invocation

Returns the reply handle for a principal-bound invocation created by
`POST /api/control/remote-messages` with `invoke: true`. The handle is visible
only to the same authenticated operator principal while the target remains
active at the original incarnation and policy allows the operator control
route; unknown handles, other principals' handles, and deleted or recreated
targets return `404`.

```json
{
  "invocation_id": "...",
  "target_agent_id": "worker",
  "message_id": "...",
  "status": "pending",
  "reply": null
}
```

`status` is `pending`, `replied`, or `failed`. `reply` contains the agent's
reply text once available. A `replied` status means the agent answered, not
that the requested work finished. Reading the handle is side-effect free: it
never resends or cancels the invocation.

## Internal follow-ups and wakeups

**`POST /api/control/agents/:id/enqueue`** — Enqueue internal follow-up

Enqueues an internal follow-up message using the `Enqueue` tool contract,
capped by self-enqueue authority.

```json
{
  "text": "Verify follow-up checks",
  "priority": "next"
}
```

`text` is required; optional fields are `priority` (`"interject"`, `"next"`,
`"normal"`, or `"background"`), `authority_class`, and `invocation_context`.

**`POST /api/control/agents/:id/wake`** — Explicit wake

Wakes a sleeping agent with a control-plane wake hint.

```json
{ "reason": "manual-wake", "source": "operator" }
```

Response:

```json
{ "ok": true, "agent_id": "main", "disposition": "woken" }
```

## Debugging and message removal

**`POST /api/control/agents/:id/debug-prompt`** — Debug prompt

Sends a debug-mode prompt (runtime-internal classification). Request body:

```json
{ "text": "debug instruction", "authority_class": "operator_instruction" }
```

**`GET /api/agents/:id/turns/:turn_id/deletion-preview`** — Preview turn content deletion

Returns the scope preview before deleting recorded conversation content for a turn.

**`DELETE /api/agents/:id/turns/:turn_id/content`** — Delete turn content

Deletes stored conversation content for a settled turn (optionally guarded by
`?expected_revision=<N>`). Deleted turn content is withheld from transcript,
event, and export reads.

**`POST /api/agents/:id/messages/:message_id/withdraw`** — Withdraw unexecuted input

Withdraws an operator-submitted queued message before it has been claimed for
execution. Already-claimed or non-operator messages fail with `409 Conflict`.

## Queues and dead letters

**`GET /api/agents/:id/queue/messages`** — List pending queue messages

Returns dispatch-ordered pending queue entries for the agent (`agent_id`,
`total`, `entries`, `next_cursor`) with control-plane authorization. Views are
metadata-only (priority, status, kind, origin kind, authority class,
`waiting_ms`, `position_in_priority`); message bodies are never returned.
Supports optional query parameters `priority` (`interject`, `next`, `normal`,
`background`), `origin_kind`, `created_before` (RFC 3339), `cursor` (offset),
and `limit`.

**`GET /api/agents/:id/queue/messages/:message_id`** — Inspect pending queue message

Returns body-free diagnostics for one pending queue entry: summary metadata,
durable dispatch-order hint (`message_seq`), `available_actions` (`promote`,
`inject`, `discard`), pending `injection_request` (`turn_id`, `requested_at`,
`state`: `requested` or `received`), and blocking `notes`. Returns `404
message_not_found` when the message is not pending for the agent.

**`POST /api/agents/:id/queue/messages/:message_id/promote`** — Promote pending queue message

Durably rewrites the dispatch-order hint to move a `normal` or `background`
entry to the head of the `next` class and nudges scheduling reconciliation.
Idempotent (returns `promoted`, `previous_priority`, `at_head`, and
`still_pending`). Rejects `interject` entries with `409
interject_not_promotable` and raced claims with `409 already_claimed`. Never
interrupts a running turn.

**`POST /api/agents/:id/queue/messages/:message_id/inject`** — Request safe-point injection

Records a durable safe-point injection request for the currently open turn
(optional `expected_turn_id`). Consumed exactly once by queue admission and
never retargeted to another turn.

```json
{ "expected_turn_id": "turn-abc123" }
```

Returns `agent_id`, `message_id`, `turn_id`, `state`, and `first_request`.
Rejects with `409 Conflict` using stable codes `no_active_turn`,
`turn_changed`, or `not_injectable`.

**`POST /api/agents/:id/queue/messages/:message_id/discard`** — Discard pending queue message

Discards one unclaimed pending queue entry. Requires a non-empty `reason`
recorded in the body-free audit trail.

```json
{ "reason": "operator cancelled", "confirm": true }
```

- Operator-submitted input follows the withdrawal contract: requires
  `confirm: true`, deletes the message body, and returns `status: "withdrawn"`
  (rejecting with `409 confirm_required` or `409 already_claimed`).
- Other unclaimed entries transition to `status: "dropped"` while retaining the
  body for audit.
- Barrier entries are rejected with `409 Conflict` and stable codes
  `timer_wake`, `task_result_barrier`, or `recovery_barrier`.

**`GET /api/control/agents/:id/queue/dispositions`** — List settled queue dispositions

Lists settled `degraded` or `dead-lettered` queue dispositions for an agent.
Supports optional query parameters `disposition`, `include_acknowledged`,
`cursor`, and `limit`.

**`POST /api/control/agents/:id/queue/dead-letters/:message_id/ack`** — Acknowledge dead letter

Acknowledges one dead-lettered queue entry for the specified agent incarnation
(`{ "identity_incarnation": 1 }`), returning `204 No Content` or `404` when not
found.

## Operator ingress

**`POST /api/control/agents/:id/operator-bindings`** — Create operator transport binding

Sets up a callback URL or transport binding for operator notifications.
Request body:

```json
{
  "binding_id": "my-binding",
  "transport": "http-callback",
  "operator_actor_id": "operator-1",
  "default_route_id": "default",
  "delivery_callback_url": "https://example.com/callback",
  "delivery_auth": { "type": "bearer", "token": "secret" },
  "capabilities": { "send_prompt": true },
  "provider": "anthropic",
  "provider_identity_ref": "user-123",
  "metadata": {}
}
```

**`POST /api/control/agents/:id/operator-ingress`** — Operator ingress

Direct ingress path for operator-origin messages through the control plane.
Request body:

```json
{
  "text": "operator message",
  "actor_id": "operator-1",
  "binding_id": "my-binding",
  "reply_route_id": "route-1",
  "provider": "anthropic",
  "correlation_id": "corr-123"
}
```

## Operator Transport Bindings

For persistent integration channels, register an operator transport binding:

```bash
curl -X POST http://localhost:8787/api/control/agents/my-agent/operator-bindings \
  -H "Content-Type: application/json" \
  -d '{
    "transport": "http_callback",
    "operator_actor_id": "slack-bot-01",
    "default_route_id": "slack-channel-general",
    "delivery_callback_url": "https://my-service.example.com/holon-delivery",
    "delivery_auth": {
      "kind": "bearer",
      "bearer_token": "my-delivery-token"
    },
    "capabilities": {
      "text": true,
      "markdown": true
    }
  }'
```

Once bound, use the operator ingress endpoint to relay messages:

```bash
curl -X POST http://localhost:8787/api/control/agents/my-agent/operator-ingress \
  -H "Content-Type: application/json" \
  -d '{
    "text": "User asked: can you explain the build error?",
    "actor_id": "slack-bot-01",
    "binding_id": "binding-abc"
  }'
```

## Message shapes

### MessageKind

Valid enqueue kinds for external callers: `channel_event`, `webhook_event`.
The policy only allows `operator_prompt` with an operator origin; public
enqueue rejects it. Runtime-owned kinds (`system_tick`, `task_result`,
`task_status`, `control`, `internal_followup`) are rejected from
external enqueue.

### Priority

| Value | Behavior |
|-------|----------|
| `interject` | Preempts normal queue; control-plane only |
| `next` | After current turn, before queued |
| `normal` | Standard queue position |
| `background` | Low urgency, processed when idle |

### TrustLevel

| Value | Default origin | Meaning |
|-------|----------------|---------|
| `trusted_operator` | `operator` | Direct operator action |
| `trusted_system` | `system`, `task`, `timer` | Runtime-internal action |
| `trusted_integration` | `webhook`, `callback` | Known integration with explicit trust |
| `untrusted_external` | `channel` | Public channel / unauthenticated caller |

### MessageOrigin

| Kind | Fields |
|------|--------|
| `operator` | `actor_id` (optional) |
| `channel` | `channel_id`, `sender_id` (optional) |
| `webhook` | `source`, `event_type` (optional) |
| `callback` | `descriptor_id`, `source` (optional) |
| `timer` | `timer_id` |
| `system` | `subsystem` |
| `task` | `task_id` |

### MessageBody

| Type | Fields |
|------|--------|
| `text` | `text: string` |
| `json` | `value: object` |
| `brief` | `title`, `text`, `attachments` |
