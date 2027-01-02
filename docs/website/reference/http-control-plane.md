---
title: HTTP control plane
summary: How to think about Holon's headless integration surface.
order: 20
---
<!-- maintenance: hand-written; verify endpoints against `openapi.json` and the Axum route tree when routes change. Last reviewed against v0.61.0. -->

# HTTP control plane

Holon is designed to be headless. HTTP and event-driven integration surfaces
should preserve the same runtime concepts as the CLI: origin, trust, priority,
work items, tasks, queues, wakeups, and user-facing delivery.

The current generated OpenAPI baseline is checked in at
[`openapi.json`](./openapi.json). It is a conservative schema for the present
route surface; some request and response schemas intentionally remain broad
until the Phase 2 route/type metadata and DTO contracts are stabilized.

## Authentication

When a control token is configured (e.g. `--token`, `--token-file`, or the
`control_token` config key), the HTTP server operates in **bearer mode**.
All `/api/control/*` routes require an `Authorization: Bearer <token>` header,
and read-only routes (agent state, events, tasks) require it for remote
access as well. Without a control token, the server runs in **local mode**
and trusts the local process boundary.

Daemon startup intent is persisted separately in
`HOLON_HOME/daemon/serve_profile.json`; it is not a live HTTP listener
configuration API. CLI overrides win over explicit startup environment inputs,
then the profile and defaults (validated legacy metadata is migration-only).
Startup diagnostics report these sources without token values.
The profile stores only a token-file path or an `external_required` marker, not
credentials. If saved authentication cannot be supplied, startup fails even on
loopback; it never silently downgrades to local unauthenticated mode.
Stop / runtime cleanup preserves this intent. See
[Persistent serve options](cli.md#persistent-serve-options) for reset, failure
and downgrade behavior.

Starting in v0.36.0, Holon supports a **session-first authentication** architecture. Browser and Web UI clients can authenticate using HTTP-only session cookies in addition to bearer tokens:

- **`GET /api/auth/method`** — Returns current auth mode (`"local"` or `"oidc"`) together with independent CLI OIDC login capability booleans `native_oidc_loopback` and `device_login` (both `true` when `auth.mode="oidc"` with a configured `redirect_uri`, `false` otherwise).
- **`POST /api/auth/session/exchange`** — Exchange a bearer token for a revocable session credential and HTTP-only session cookie (primarily for browser/web clients).
- **`POST /api/auth/session/exchange/native`** — Exchange a static or bootstrap credential for a revocable session credential and native session response (used by native clients such as the Android app and CLI OIDC loopback login; retain the JSON `credential` and send it as `Authorization: Bearer <credential>`).
- **`GET /api/auth/session/me`** — Inspect the authenticated user identity and authentication method.
- **`POST /api/auth/session/logout`** — Invalidate current session and clear session cookies.
- **`GET /api/auth/oidc/start`** and **`GET /api/auth/oidc/callback`** — Initiate and complete OpenID Connect PKCE authorization code flow when `auth.mode="oidc"`.
- **`POST /api/auth/device/start`** — Start a cross-device CLI OIDC login transaction (`client_name` optional; returns `verification_uri` at `<origin>/device`, `user_code`, `device_code`, `expires_in`, and `interval` with `Cache-Control: no-store`).
- **`POST /api/auth/device/poll`** — Poll a pending device login transaction by `device_code` (returns `pending`/`slow_down`, `200` with a revocable native session credential once approved, `403` when denied, `410` when expired or cancelled, or `401` when invalid/consumed; `Cache-Control: no-store`).
- **`POST /api/auth/device/cancel`** — Cancel a pending device login transaction by `device_code` (`Cache-Control: no-store`).
- **`POST /api/auth/device/lookup`** — Authenticated OIDC browser lookup of a pending `user_code` (CSRF-protected; returns `confirmation_token`, `node_origin`, user identity, `client_label`, and `expires_at` with `Cache-Control: no-store`).
- **`POST /api/auth/device/decision`** — Authenticated OIDC browser approval or denial (`user_code`, `confirmation_token`, and `decision: "approve" | "deny"`; CSRF-protected, `Cache-Control: no-store`).
- **`POST /api/auth/:provider/device/start`** — Initiate OAuth device authorization flows (e.g. OpenAI Codex).
- **`POST /api/auth/pairing/issue`** — Issue a single-use pairing ticket (2-minute expiration) for browser and device handoff. Requires control token or valid session in local mode; rejected in OIDC mode.
- **`POST /api/auth/pairing/redeem`** — Redeem a pairing ticket for an HttpOnly browser session cookie.
- **`POST /api/auth/pairing/redeem/native`** — Redeem a pairing ticket for a revocable native session credential (used by Android and mobile clients).

For step-by-step IdP registration and session configuration, see [Configure OIDC authentication](/guides/configure-oidc-authentication.md).

### Browser write protection

The `/api` and `/apps` boundaries apply an Origin/CSRF guard to unsafe
requests that rely on the ambient `holon_session` cookie. The request `Origin`
must match the request `Host` by scheme, host, and port, or match an exact
entry in `api.csrf.trusted_origins`. Missing `Origin` is fail-closed unless
the browser supplies `Sec-Fetch-Site: same-origin` or a same-origin `Referer`.

The guard is separate from CORS: CORS controls whether a browser may read a
response, while this check controls whether a cross-origin browser may submit a
cookie-authenticated write. Bearer-authenticated requests and trusted Unix
control requests retain their existing behavior. Browser session exchange and
pairing redemption remain protected even before a session cookie exists;
native credential endpoints do not require browser-origin headers.

```
GET /api/handshake → { "auth": { "mode": "bearer" | "local", "required": bool } }
GET /api/auth/method → { "mode": "local" | "oidc", "native_oidc_loopback": bool, "device_login": bool }
```

## Ingress trust and auth boundaries

Holon treats authentication, message origin, trust level, priority, and
authority as separate runtime facts. HTTP ingress handlers may authenticate a
caller, but they still construct the message provenance explicitly instead of
trusting caller-supplied provenance fields.

| Ingress class | Routes | Auth boundary | Origin/trust/authority | Priority | Supported posture |
|---------------|--------|---------------|------------------------|----------|-------------------|
| Public enqueue | `POST /api/enqueue`, `POST /api/agents/:id/enqueue` | Bearer token in bearer mode; local process boundary in local mode. | Caller may provide only channel or webhook origin. Caller-provided `trust` is rejected. Channel origins become untrusted external evidence; webhook origins become integration signals. Runtime-owned kinds such as `system_tick` and `callback_event` are rejected. | `next`, `normal`, or `background`; `interject` is rejected. | Candidate stable external ingress for non-operator evidence. |
| Inbox webhook capability | `POST /api/inbox/webhooks/:webhook_token` (and deprecated alias `POST /api/callbacks/wake/:callback_token`) | Capability token in the URL path resolves to an active inbox webhook (or legacy active `wake_hint` external trigger on the alias). Do not log, repeat, or publish full webhook URLs. | Delivery commits to the agent's Event Inbox as an integration signal and schedules wake delivery asynchronously via `inbox_wake_bridge`; payloads remain untrusted external evidence. | Caller does not choose queue priority. | Capability surface for durable external systems that need to deliver webhook events or wake an agent. |
| Operator transport binding | `POST /api/control/agents/:id/operator-bindings` | Control-plane auth. Delivery credentials are stored on the binding and redacted from audit events. | Creates or updates the binding that later authorizes remote operator ingress. | N/A. | Experimental operator adapter setup surface. |
| Operator transport ingress | `POST /api/control/agents/:id/operator-ingress` | Control-plane auth plus active binding, matching target agent, matching operator actor, and matching provider when supplied. | Enqueues a `trusted_operator` `operator_prompt` with `operator_instruction` authority and remote-operator transport metadata. | Always `interject`. | Experimental authenticated operator adapter ingress. |

## Endpoint reference

### Discovery

**`GET /api/`** — Root

Returns the default agent ID.

```json
{ "ok": true, "default_agent": "main" }
```

**`GET /api/handshake`** — Protocol handshake

Returns auth mode, capabilities, and runtime info.

```json
{
  "ok": true,
  "protocol": { "name": "holon-control", "version": 1 },
  "auth": { "mode": "bearer", "required": true },
  "capabilities": ["agents.list", "agents.state", "agents.events", "agents.control", "tui.remote"],
  "runtime": {
    "default_agent": "main",
    "workspace_dir": "/path/to/workspace",
    "home_dir": "/path/to/holon/home",
    "listen": "127.0.0.1:7878",
    "advertise_url": null
  }
}
```

**`GET /api/models`** — Available models

Returns the cached model catalog and runtime availability without contacting
providers.

**`POST /api/models/refresh`** — Refresh available models

Probes the providers you have opted into, even when their discovery cache is
still fresh, then returns the same catalog shape as `GET /api/models`. A
provider is opted in when it is declared with `providers.<id>` in
`config.json`, referenced from a configured model route, or targeted by an
earlier refresh in the current session. Opted-in credential-free and
anonymous-access built-in providers (such as `ollama`, `vllm`, and `magpie`)
serve their discovered models for the current session without changes to
`config.json`. A discovery failure for one provider does not prevent other
available models from being returned.

```json
{
  "available_models": [
    { "id": "claude-sonnet-4-20250514", "display_name": "Claude Sonnet 4", … }
  ],
  "model_availability": { "claude-sonnet-4-20250514": true, … }
}
```

**`GET /api/models/providers`** — List resolved model providers

Returns the resolved provider projection (`providers`) along with the backing
discovery cache status (`model_discovery_cache`). Mirrors
`holon config model-providers list` and `ListModelProviders`.

- `operation` (optional query): `view_image` or `generate_image`. Restricts the list to providers that have at least one call-selectable model for that operation. Ignored when `include_unavailable=true`.
- `include_unavailable` (optional query, default `false`): Diagnostic view that skips both availability and `operation` filtering.

**`GET /api/models/providers/:provider/models`** — List resolved models for a provider

Returns the resolved `ProviderModelEntry` list for one provider ID returned by
`GET /api/models/providers`, paged by `model_ref` cursor. Mirrors
`holon config models list` and `ListProviderModels`.

- `operation` (optional query): `view_image` or `generate_image` (ignored when `include_unavailable=true`).
- `include_unavailable` (optional query, default `false`): Diagnostic view that skips availability and `operation` filtering.
- `limit` (optional query, default `100`, range `1..=500`): Maximum models returned per page; out-of-range values are clamped.
- `cursor` (optional query): Opaque `model_ref` cursor returned in `next_cursor` by the preceding page.

Returns `{ provider, models, limit, returned, next_cursor }`. Returns `404`
with error code `unknown_provider` when the provider ID is unknown, and `400`
with `invalid_cursor` when the cursor does not match a model in the filtered
sequence.

### Agents

**`GET /api/agents/list`** — List agent entries

Returns lightweight public agent entries for selection and navigation without
loading full per-agent runtime summaries.

**`GET /api/agents/:id/status`** — Single agent status

Returns the compact public agent status projection by default. Pass
`detail=full` to return the complete `AgentSummary` read model. `detail=full`
is deprecated (#5336): it is still served unchanged during the deprecation
window and will be removed in a future breaking release; prefer compact plus
the dedicated queries listed in
[Full status deprecation](./full-status-deprecation.md). The same applies to
`GET /api/agents/:id` and the default-agent alias `GET /api/status`.

**`GET /api/agents/:id/state`** — Lightweight agent state bootstrap

Returns a bounded bootstrap page: agent summary, session info (current run,
pending count), active task summaries, recent timers, slim work items, waiting
intents, external triggers, and workspace occupancy. Operator notifications,
execution details, task details, and full work item records are available from
events or dedicated routes.

**`GET /api/agents/:id/model`** — Agent model read state

Returns the agent's model state (`source`, runtime default, effective/requested/active
routes, fallback chain, overrides, service tier, and resolved policy) without
building a full or compact agent summary. Unloaded agents read only persisted
model metadata without starting an agent runtime.

**`GET /api/agents/:id/briefs`** — Recent briefs

Returns recent briefs (acknowledgements and results) for the agent.

**`GET /api/agents/brief-read-states`** — All agent brief read states

Returns authoritative brief read cursors and exact unread counts across all
visible public agents for the caller's principal and visibility scope.
Used by web and mobile clients to keep unread badges synchronized.

**`GET /api/agents/:id/brief-read-state`** — Single agent brief read state

Returns the authoritative brief read cursor (`read_through_event_seq`), event head,
and unread count for the specified agent.

**`POST /api/agents/:id/brief-read-cursor`** — Advance brief read cursor

Monotonically advances the caller's brief read cursor for an agent. Requested
cursors beyond the committed event head are clamped to that head. Request body:

```json
{ "read_through_event_seq": 42 }
```
Returns `MarkBriefReadResult` containing `applied_read_through_event_seq` and the updated `BriefReadState`.

**`GET /api/agents/:id/tasks`** — Active tasks

Returns active and recent tasks with status, kind, and timing metadata.

**`GET /api/agents/:id/tasks/:task_id`** — Task status

Returns the structured task lifecycle snapshot for one managed task.

**`GET /api/agents/:id/tasks/:task_id/output`** — Task output

Returns a bounded task output result. Query parameters:

| Param | Description |
|-------|-------------|
| `block` | Whether to wait for output/completion before returning |
| `timeout_ms` | Optional bounded wait duration when `block=true` |

**`GET /api/agents/:id/timers`** — Recent timers

Returns recent timer records.

**`GET /api/agents/:id/conversation`** — Conversation read-model summary

Returns conversation overview, current turn state, and visible message history.

**`GET /api/agents/:id/conversation/stream`** — Stream conversation updates

Server-sent events stream for active conversation turns, message streaming, and model thoughts.

**`GET /api/agents/:id/turns/:turn_id/activities`** — Turn activities detail

Returns fine-grained tool calls and internal activities for a specific conversation turn.

**`GET /api/agents/:id/timers/:timer_id`** — Timer detail

Returns a single timer record by id, or a shared error envelope when the timer
is not found for the target agent.

**`GET /api/agents/:id/events`** — Event log

Returns recent runtime events (turn entries, system events). Query parameters:

| Param | Description |
|-------|-------------|
| `before_seq` | Return events with durable `event_seq` lower than this value |
| `after_seq` | Return events with durable `event_seq` higher than this value |
| `limit` | Max events to return (default 128) |
| `order` | `asc` or `desc` (default) |
| `event_kind` | Optional exact event-kind inclusion filter |

The JSON response is an `EventsPageResponse`:

| Field | Contract |
|-------|----------|
| `events` | Array of full-payload `StreamEventEnvelope` records matching the optional `event_kind` filter |
| `oldest_seq` / `newest_seq` | Lowest/highest durable `event_seq` in the returned page, or `null` for an empty page |
| `next_before_seq` / `next_after_seq` | Exclusive scan continuation: last consumed candidate for descending/ascending pages respectively, only when the corresponding `has_older` / `has_newer` is true and the scan advanced; otherwise `null` |
| `cursor_seq` | Raw event-log high-watermark captured while serving the page; clients can start the raw stream after this cursor |
| `has_older` / `has_newer` | Whether more records remain before/after the page; in the scan direction, a budget-limited scan may conservatively report more candidates |
| `order` | Echoes the requested order |
| `limit` | Effective limit after server clamping |

`before_seq` and `after_seq` are exclusive cursors. When both are supplied, the
page contains events where `after_seq < event_seq < before_seq`. Event pages are
loaded from the durable event log, so an unknown cursor can yield an empty page
rather than a cursor error.

The scan and payload budgets can produce short or empty pages with a non-null
continuation. For `order=desc`, continue with `before_seq=next_before_seq`; for
`order=asc`, use `after_seq=next_after_seq`. Preserve the filter, order, and the
other bound. These cursors reflect consumed candidates, not returned event
boundaries or unconsumed lookahead. Do not stop solely because `events` is empty,
or substitute `oldest_seq`, `newest_seq`, or the SSE `cursor_seq`. Reject a
non-advancing continuation to avoid loops. The opposite-direction continuation
is always `null`; this does not imply its `has_*` flag is false. The
scan-direction continuation is `null` on exhaustion. Older responses may omit
these additive nullable fields.

Each page consumes at most **256 candidates** after safe kind selection and
**8 MiB** of canonical JSON's original UTF-8 input bytes, admitted before
hashing, JSON node traversal, and decoding. Exactly 8 MiB is allowed.
Legacy/mismatched candidates still require canonical verification and count
even if they do not match. A candidate that cannot fit the remaining budget is
not consumed; a single unconsumed lookahead never advances continuation.
These budgets do not bound total memory or wall-clock time.

If the first candidate exceeds the entire 8 MiB budget, the request fails with
HTTP **500**, `code=event_page_resource_exhausted`, `domain=runtime`, and
`retryable=false`, using the existing error envelope without event content or
successful-page continuation. Do not automatically retry the same cursor.
Earlier pages can succeed, but that oversized record cannot currently be read
through this interface; it is not skipped, truncated, or admitted over budget.

**`GET /api/agents/:id/events/stream`** — Server-sent events

SSE stream of raw agent events. Supports `after_seq` and `limit` query params.
The SSE `id` field is the per-agent durable `event_seq`, and the
SSE `event` field is set to the raw audit event kind (e.g. `turn_entry`,
`wake_requested`, `task_create_requested`), not a limited set of names.

Each SSE `data` frame is a JSON `StreamEventEnvelope` with these stable fields:

| Field | Contract |
|-------|----------|
| `id` | Audit event id. This is not the SSE frame id. |
| `event_seq` | Per-agent durable sequence number; equal to the SSE `id` field |
| `ts` | RFC 3339 timestamp |
| `agent_id` | Agent that owns the event log |
| `type` | Raw audit event kind; equal to the SSE `event` field |
| `provenance` | Stable provenance fields extracted from the raw payload when present |
| `payload` | Full event payload |

When `after_seq` is omitted, the stream starts after the current tail and only
emits future events. When `after_seq=0`, it replays from the beginning of the
current replay window. For non-zero `after_seq`, the cursor must still be inside
the replay window; otherwise the route returns `404` with `code:
cursor_not_found` and `after_seq`/`event_seq` extension fields before opening
the SSE stream. If an already-open stream falls behind the replay window, the
server closes that stream. Clients must treat EOF as a possible gap signal,
fetch durable event pages after the last contiguous SSE `id`, and then reopen
the stream from the recovered high-watermark.

**`GET /api/events/stream`** is a live-only stream across public agents. It has
no global durable cursor or historical replay. If its receiver lags, the server
closes the stream; clients must backfill each affected agent from that agent's
last contiguous `event_seq` before reopening the global stream.

Filtering behavior:

- Event payloads are always included in full.
- `/api/agents/:id/events` may use `event_kind` to select one raw event kind.
- Pages and streams do not apply operator display levels; clients filter locally.

Migration note:

- This is a breaking event API change from the earlier projection contract.
  Remove `projection=operator` and `projection=local_debug` query parameters.
- `StreamEventEnvelope.projection` is no longer present. Clients that checked
  `projection.raw_payload_included` should treat all event envelopes as
  full-payload envelopes.
- Remove server-side display-level query parameters. There is no compatibility
  period; unsupported query parameters are rejected.
- To reproduce operator-facing density, apply presentation filtering locally to
  pages and to `/api/agents/:id/events/stream`.

**`GET /api/agents/:id/transcript`** — Turn transcript

Returns the current turn transcript entries.

**`GET /api/agents/:id/worktree-summary`** — Worktree summary

Returns managed worktree entries for the agent's workspace.

### Enqueue (public ingress)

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


### Control plane (authenticated)

All `/api/control/*` routes require a control token when the server is in bearer
mode.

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

**`POST /api/control/agents/:id/control`** — Control action

Sends a control action. Request body:

```json
{ "action": "stop", "authority_class": "operator_instruction" }
```

**`POST /api/control/agents/:id/current-run/abort`** — Abort current run

Aborts the current agent run loop. New callers should use
`mode: "stop_after_abort"`. The legacy `pause_after_abort` value is accepted as
a compatibility alias and is treated as `stop_after_abort`.

```json
{ "mode": "stop_after_abort" }
```

**`POST /api/control/agents/:id/create`** — Create agent

Creates a new agent managed by the host. The agent id comes from the URL path.

```json
{ "template": null, "authority_class": "operator_instruction" }
```

Optional `initial_response_language` (BCP-47 tag or POSIX locale) is a one-time
hint for the language of the new agent's first default bootstrap reply. This
endpoint always creates the agent through the default bootstrap initialization
turn and rejects unknown request fields, so it accepts no explicit
`initial_message` and the hint always applies to that reply. The hint is stored
as runtime-owned bootstrap metadata; it never becomes an agent preference,
identity field, or persisted communication guidance, and unmapped values are
dropped rather than failing the request.

Creating an id whose deletion job fully completed starts a new incarnation
(`identity.incarnation` increments; the old state is never revived). While a
deletion is still in flight or failed, the request fails with
`409` / `deletion_incomplete`.

**`GET /api/control/agents/tree`** — Agent hierarchy tree

Returns the full tree of agents, including public self-owned agents and supervised child subagents with lineage relations.

**`GET /api/control/agents/:id/detail`** — Canonical agent detail

Returns complete canonical projection for an agent: identity, display name, incarnation, configuration, model override, state, and lineage.

**`PATCH /api/control/agents/:id/name`** — Rename agent display name

Updates the display name of a public self-owned agent. The canonical `agent_id` remains unchanged.

```json
{ "name": "Lead Reviewer" }
```

**`POST /api/control/agents/:id/repair`** — Repair agent bootstrap

Retries incomplete post-create bootstrap steps (template files, workspace binding, initial message) without recreating the agent identity.

**`POST /api/control/agents/:id/quarantine/retry`** — Retry constructor-quarantined agent

Re-runs normal constructor and bootstrap validation for an agent incarnation quarantined during construction because its current provider recovery evidence could not be verified. It does not repair or bypass evidence; if validation still fails, the agent remains quarantined. Requires trusted local control or authenticated operator control, and fails with `agent_not_constructor_quarantined` unless the current incarnation is in constructor quarantine.

Response:

```json
{ "status": "recovered", "agent_id": "main", "incarnation": 1 }
```

**`DELETE /api/control/agents/:id`** — Permanently delete agent

Fences an agent and creates or returns its durable deletion job
(`AgentDeletionResponse`). Pass `cascade_supervised_children: true` in the
request body (legacy alias `cascade_private_children` is still accepted) to
also delete attached supervised subagents (`Active | CleanupRequired`
supervision with `SupervisionAttached` lifecycle; independent agents with
lineage are never cascaded), and `archive: true` to export private history and
AgentHome before cleanup. Supplying `expected_incarnation` without `force`
selects the generation-fenced safe cleanup path shared with the `DeleteAgent`
tool and may return an advisory `caller_supervision_warning`.

Supplying `force: true` targets any non-default agent via control-plane
admission; the configured default and default-kind targets remain forbidden:

- **Preview** (`"force": true, "dry_run": true`, with optional
  `expected_incarnation`, `cascade_supervised_children`, and `no_archive`):
  runs a read-only impact preview with zero side effects and returns
  `ForceDeletePreviewResponse`, including a scope-bound `confirmation_token`.
- **Execution** (`"force": true, "confirm": true, "expected_incarnation": <N>, "reason": "..."`,
  with optional `confirmation_token`, `cascade_supervised_children`, and
  `no_archive`): validates target eligibility, cascade requirements,
  existing-job policy conflicts, confirmation scope, and non-abortable live
  blockers before aborting any live turn, so a rejected request never stops
  work; archives user deliverables by default (`no_archive: true` opts out;
  cannot combine with `archive`); and records a durable
  `agent_force_delete_requested` audit. For a stopped or stuck job
  (`needs_attention`, `quarantined`, `retryable_failed`) or orphaned
  `Deleting`/`Deleted` state, `force: true` takes over the existing job in
  place on its original `deletion_id` and records `force_delete_takeover`; it
  still rejects an in-flight different-policy job, a stopped archive-enabled
  `Archive` job, and `no_archive` against an archive-enabled job. Conflicting
  workspace-root registrations are isolated as retained resources, and an
  AgentHome containing linked Git checkouts is retained; if it still exists
  when the released ID is recreated, the runtime moves it into the agent
  quarantine directory before bootstrapping.

**`GET /api/control/agents/:id/delete-status`** — Query deletion job status

Returns the current `identity` and deletion `job` (`pending`, `running`,
`retryable_failed`, `needs_attention`, `quarantined`, `completed`, or
`abandoned`). `needs_attention` indicates a stopped deletion waiting on an
operator ownership or cleanup decision; `quarantined` indicates a force-delete
job that reached its logical terminal state (the identity is no longer admitted
and is hidden from the normal roster) while physical cleanup could not be
proven and durable blocker evidence remains for operator recovery. When a job
is parked in `needs_attention` or `quarantined`, inspect `job.required_input`
(and `job.quarantine` when quarantined) for the operator decision
needed.

**`POST /api/control/agents/:id/deletion/resolve`** — Resolve a stopped deletion

Resolves an agent deletion job parked in `needs_attention` or `quarantined`
(or post-deletion residue for `quarantine_worktree`). Existing decisions apply
to both parked statuses where valid for the blocked phase. A stopped job can
also be taken over in place by `DELETE /api/control/agents/:id` with
`force: true`; `force_delete_takeover` records that transition while
in-flight different-policy exclusion remains enforced. Supported `decision`
values:

- `"abandon"`: gives up on the deletion, marks the job `abandoned`, returns the
  agent identity to `Active`, and returns any remaining manual `cleanup` scope.
  Only valid **before** the irreversible cleanup boundary is crossed. Once the
  job has passed `index` (`home` or `finalize`), or once the runtime has
  observed the private-history purge proof even while the job phase is still
  `index`, `"abandon"` is rejected with `409 Conflict`
  (`irreversible_cleanup_started`) and the identity can never return to
  `Active`. Past that boundary, `job.required_input` reports
  `retry_quarantined` for `retry_budget_exhausted` stops and
  `repair_reconcile` for `terminal_invariant` stops (use
  `decision.retry_quarantined` or `/api/control/agents/:id/deletion/repair`).
- `{"quarantine_worktree": {"execution_root_id": "..."}}`: preserves the
  checkout, resolves an exact blocked registration without touching files or
  branches, and resumes a Workspace ownership stop or releases post-deletion
  residue.
- `{"resume_workspace": {"incarnation": <N>, "deletion_id": "...", "execution_root_id": "..."}}`:
  retains an unowned registration and resumes only the specified deletion job
  after verifying checkout absence on disk and in Git.
- `{"retain_conflicting_root": {"incarnation": <N>, "deletion_id": "...", "execution_root_id": "..."}}`:
  isolates a conflicting root registration untouched without mutating Git or
  disk and releases only proven stopped-target references so the original job
  can continue.
- `{"reverify_workspace": {"incarnation": <N>, "deletion_id": "..."}}`:
  re-verifies a stopped Workspace occupancy conflict or legacy `released_at`
  format false-positive on the original job against current evidence without
  skipping phases or resetting the retry budget.
- `{"retry_archive": {"incarnation": <N>, "deletion_id": "..."}}`: retries a
  failed archive phase on the original job without changing its sealed archive
  destination.
- `{"retry_quarantined": {"incarnation": <N>, "deletion_id": "..."}}`:
  explicitly retries a force-delete job parked in `quarantined`.
- `{"migrate_handoff_policy": {"incarnation": <N>, "deletion_id": "...", "expected_from_policy_version": 1, "target_policy_version": 2, "reason": "...", "confirmation_token": "..."}}`:
  migrates a paused pre-handoff Workspace deletion job from `policy_version` 1
  to 2 after read-only preflight confirmation without skipping Workspace.

```json
{ "decision": "abandon" }
```

**`GET /api/control/agents/:id/deletion/repair`** — Inspect deletion repair state

Operator-scoped, read-only inspection (`Cache-Control: no-store`) of an agent
in historical deletion limbo or with a stopped or in-progress deletion state.
It never mutates identity, deletion, audit, queue, task, or workspace state.

Returns `AgentDeletionRepairResponse` (`applied: false`, `dry_run: true`,
`idempotent: false`, `agent_id`, `diagnostic`, `before`, `after`; `audit_id` is
omitted on `GET`). The `diagnostic` object holds the evidence snapshot needed to
apply a repair: `expected_incarnation`, `deletion_id`, `observed_phase`,
`identity_revision`, `job_revision`, `evidence_revision`, and `evidence_hash`.
It also reports `safe_to_repair`, `irreversible_cleanup_started`, `verdict`
(`repair_required`, `manual_intervention`, or `blocked_workspace_handoff`),
`next_action` (`repair_reconcile`, `inspect_only`, `retry_quarantined`, or
`manual_intervention`), `blockers`, and `confirmation_token` (present when
`safe_to_repair` is `true`). Returns `409 Conflict`
(`deletion_repair_blocked` with `blockers: ["not_in_historical_limbo"]`) when
the agent has no historical limbo, stopped, or in-progress deletion state to
inspect.

**`POST /api/control/agents/:id/deletion/repair`** — Dry-run or apply deletion repair

Operator-scoped repair/reconcile endpoint accepting `AgentDeletionRepairRequest`.
`apply` defaults to `false` (dry-run). Both dry-run and applied requests write
an `agent_deletion_repair` audit record and return `audit_id`. Setting
`apply: true` requires the exact evidence snapshot from the inspection plus the
`confirmation_token`:

```json
{
  "apply": true,
  "expected_incarnation": 1,
  "deletion_id": "del-abc123",
  "observed_phase": "index",
  "identity_revision": 4,
  "job_revision": 1734912000000000000,
  "evidence_revision": 9876543210,
  "evidence_hash": "a1b2c3...",
  "confirmation_token": "repair:agent-a:del-abc123:a1b2c3..."
}
```

`observed_phase` accepts `fence`, `quiesce`, `ingress`, `scheduler`,
`workspace`, `archive`, `index`, `home`, or `finalize`. Applying a repair
moves the identity to `Deleting` and the job to `pending` at the observed phase
without moving the phase backward, notifies the deletion coordinator, and never
restores `Active` or bypasses Workspace handoff. Returns
`AgentDeletionRepairResponse` with `applied`, `dry_run`, `idempotent`,
`agent_id`, `diagnostic`, `before`, `after`, and `audit_id`. Replaying an
applied request with the same evidence and token (while runtime presence is
unchanged) returns the original response with `idempotent: true`. Fails closed:

- `409 Conflict` (`stale_repair_evidence`): any evidence field,
  `confirmation_token`, or runtime presence changed; rerun `GET` inspection and
  apply with current evidence.
- `409 Conflict` (`deletion_repair_blocked`, with `blockers` when present):
  active runtime, unsettled Workspace handoff, residual tasks or queue entries,
  missing deletion job, or a non-repairable state prevents apply.

**`GET /api/control/agents/:id/deletion/migrate-policy-preflight`** — Preflight handoff policy migration

Read-only preflight for migrating a paused pre-handoff Workspace deletion job
from `policy_version` 1 to 2. Query parameters: required `expected_incarnation`
and `deletion_id`, and optional `target_policy_version` (defaults to `2`).
Returns eligibility, reason code, and the evidence-bound `confirmation_token`
required by `decision.migrate_handoff_policy`.

**`GET /api/control/agent-deletions`** — List parked deletions

Lists deletion jobs parked in `needs_attention` or `quarantined` with
diagnostics (`deletion_id`, `agent_id`, `phase`, `attempts`, `failure_kind`,
`last_error`, `workspace_conflict`). Query parameter `status` accepts
`needs_attention` or `quarantined` and rejects any other value with `400 Bad
Request`; omitting `status` returns jobs in both `needs_attention` and
`quarantined`.

**`GET /api/control/agent-deletions/{deletion_id}`** — Get durable deletion record

Returns the durable deletion record (`AgentDeletionRecordResponse`), including
any `agent_force_delete_requested` audit, handoff policy and migration
metadata, terminal identity status, recovery decisions, and resource counts.
Survives AgentHome removal, runtime-history GC, and same-ID reincarnation.

**`GET /api/control/agent-deletions/resources`** — List deletion resources

Authenticated operator only. Lists unresolved deletion resources after identity
completion by default. Query parameters:

- `deletion_id` and `incarnation` (supplied together): return historical
  resources for that deletion, including settled roots.
- `include_incomplete=true`: widen the read-only view to include handed-off
  records before identity completion (disposal stays forbidden until identity
  completion).
- `execution_root_id`: optional exact filter for one execution root.

**`POST /api/control/agent-deletions/resources`** — Retry one retained root

Authenticated operator only. Accepts one versioned retry for an eligible
retryable retained root after identity completion:

```json
{
  "deletion_id": "del-abc123",
  "incarnation": 1,
  "execution_root_id": "git_worktree_root:ws_1:/repo/path",
  "expected_version": 2
}
```

Returns `202 Accepted` with `{"accepted": true}`, or `409 Conflict` for a stale
version or ineligible resource. Never forces removal or reopens identity
deletion.

**`POST /api/control/agents/:id/timers`** — Create timer

Creates a persistent delayed or recurring timer for the agent.

```json
{ "duration_ms": 60000, "interval_ms": null, "title": "Heartbeat", "instruction": "Run health check" }
```

**`POST /api/control/agents/:id/timers/:timer_id/pause`** — Pause timer

Pauses an active timer by id without removing its schedule or waits.

**`POST /api/control/agents/:id/timers/:timer_id/resume`** — Resume timer

Resumes a paused timer by id.

**`POST /api/control/agents/:id/timers/:timer_id/cancel`** — Cancel timer

Cancels an active timer by id.

**`POST /api/control/agents/:id/tasks`** — Create command task

Starts a background command task for the agent.

```json
{
  "summary": "Build project",
  "cmd": "cargo build",
  "workdir": null,
  "shell": null,
  "login": false
}
```

**`POST /api/control/agents/:id/tasks/:task_id/input`** — Send task input

Delivers text input to a managed task using trusted operator authority. Command
tasks receive stdin or TTY text when they were created with interactive input
enabled; supervised child-agent tasks receive a follow-up input.

```json
{ "text": "continue\n", "authority_class": "operator_instruction" }
```

**`POST /api/control/agents/:id/tasks/:task_id/stop`** — Stop task

Requests cancellation for a managed task and returns the structured task stop
receipt.

```json
{ "authority_class": "operator_instruction" }
```

**`POST /api/control/agents/:id/work-items`** — Create work item

Creates a durable work item for the agent.

```json
{
  "objective": "Fix the build",
  "authority_class": "operator_instruction"
}
```

**`POST /api/control/agents/:id/work-items/:work_item_id/pick`** — Pick work item

Makes an existing open work item the current focus for the agent. The response
returns the previous focus, current focus, current work item id, and the
recorded focus transition.

```json
{ "reason": "external scheduler selected next work", "authority_class": "integration_signal" }
```

**`PATCH /api/control/agents/:id/work-items/:work_item_id`** — Update work item

Mutates one or more WorkItem fields. Empty updates are rejected. `blocked_by` is
descriptive only (a string sets the note, `null` clears it, and omitting leaves
it unchanged) and does not pause or resume scheduling. Passing `recheck_after`
(including `null`) is rejected with `400 Bad Request`; use `WaitFor` with
`recheck_after_ms` instead.

```json
{
  "objective": "Fix the build and update docs",
  "plan_status": "ready",
  "todo_list": [{ "text": "Run cargo check", "state": "completed" }],
  "blocked_by": "waiting for CI",
  "authority_class": "operator_instruction"
}
```

**`POST /api/control/agents/:id/work-items/:work_item_id/complete`** — Complete work item

For an open work item, atomically persists the supplied report as the canonical
result brief, binds the completion intent, applies completion scheduling side
effects, and returns the `WorkItemRecord` in the `completed` state. The same
endpoint also finalizes an existing legacy `completing` record. Empty reports,
cancel, close-without-completion, and delete are intentionally out of scope for
this lifecycle surface.

```json
{
  "report_text": "Build fixed and all checks passed.",
  "authority_class": "operator_instruction"
}
```

**`POST /api/control/agents/:id/timers`** — Create timer

Creates a timer that will deliver a `TimerTick` to the agent.

```json
{
  "duration_ms": 60000,
  "interval_ms": null,
  "title": "Heartbeat",
  "instruction": "reminder",
  "authority_class": "operator_instruction"
}
```

`summary` remains accepted as a legacy alias for `instruction` (do not send both).

**`PATCH /api/control/agents/:id/timers/:timer_id`** — Edit timer title or instruction

Partially updates `title` and/or `instruction` (or legacy `summary`; `null` clears)
on an active or paused timer without changing its schedule or wakes already queued.

**`POST /api/control/agents/:id/timers/:timer_id/pause`** — Pause timer

Pauses an active timer and returns the updated `TimerRecord` (`status: "paused"`,
`next_fire_at: null`, and `paused_remaining_ms` frozen for non-calendar timers).
Idempotent for an already-paused timer. Missing timers return `404`; completed
or cancelled timers return `409 Conflict`. Pausing does not stop wakes already
queued or claimed.

**`POST /api/control/agents/:id/timers/:timer_id/resume`** — Resume timer

Resumes a paused timer and returns the updated `TimerRecord` (`status: "active"`).
Calendar timers pick the next valid occurrence after resume time; relative and
interval timers continue from `paused_remaining_ms`. Missed runs are not
replayed. Idempotent for an already-active timer; completed or cancelled timers
return `409 Conflict`.

**`POST /api/control/agents/:id/timers/:timer_id/cancel`** — Cancel timer

Cancels an active or paused timer and returns the updated `TimerRecord`.
Cancellation is idempotent for an already-cancelled timer. A missing timer returns
a shared 404 error envelope; a completed timer returns a shared 400 lifecycle
error because it already fired. Cancellation immediately updates timer list/detail
projections and emits `timer_cancelled`.

```json
{ "authority_class": "operator_instruction" }
```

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

**`POST /api/control/agents/:id/workspace/attach`** — Attach workspace

```json
{ "path": "/path/to/workspace" }
```

**`POST /api/control/agents/:id/workspace/exit`** — Exit current workspace

Returns to the agent home workspace. Accepts an optional body:

```json
{ "authority_class": "operator_instruction" }
```

**`POST /api/control/agents/:id/workspace/detach`** — Detach workspace

Removes a workspace registration without switching. Request body:

```json
{ "workspace_id": "ws-abc123", "authority_class": "operator_instruction" }
```

**`GET /api/control/agents/:id/workspace/state`** — Workspace state

Reads the target agent's active workspace, execution root, cwd, attached
workspaces, registered worktrees, and occupancy. Returns the same
`WorkspaceStateResult` payload as the `GetWorkspaceState` built-in tool; the
tool is not removed.
Optional query parameters control tombstones, live Git checks, and cache
refresh: `include_removed=true` includes historical soft-deleted (`removed`)
execution-root tombstones (an active projection tombstone visible to the agent
is always retained); `include_git_status=true` runs live per-worktree
`git status` checks on available linked worktrees instead of returning durable
historical `last_cleanup` evidence only; and `refresh=true` bypasses the host's
short-lived read-only Git display cache. `refresh=true` alone refreshes worktree
inventory and marker scans without running `git status`.

**`POST /api/control/agents/:id/workspace/switch`** — Switch workspace

Activates an attached workspace, registered execution root, or path inside an
attached workspace with the `SwitchWorkspace` tool's runtime validation.
Exactly one selector:

```json
{ "workspace_id": "ws-abc123" }
```

`execution_root_id` or `path` replace `workspace_id` as the selector;
optional `cwd` narrows the working directory.

**`POST /api/control/agents/:id/worktrees`** — Create worktree

Mirrors the `CreateWorktree` built-in tool:

```json
{
  "workspace_id": "ws-abc123",
  "branch": "fix-issue",
  "base_ref": "origin/main",
  "label": "optional label",
  "path": "/absolute/optional/path",
  "activate": true,
  "on_existing": "reuse"
}
```

`activate` defaults to `true`; `on_existing` is `reuse` (default) or `error`.

**`POST /api/control/agents/:id/worktrees/remove`** — Remove worktree

Mirrors the `RemoveWorktree` built-in tool. Exactly one of `execution_root_id`
or `path`:

```json
{ "execution_root_id": "git_worktree_root:ws-abc123:/repo/path" }
```

Optional `return_to` (required when removing the active root),
`branch_policy` (`keep` default, or `delete_if_merged`), and `merged_into`.
Registered-worktree validation, occupancy checks, and unmerged-branch
protection apply unchanged.

Workspace control client errors are domain-classified: unknown workspace or
execution-root selectors return 404 (`workspace_not_found`,
`execution_root_not_found`), state mismatches such as an unattached workspace
return 409 (`workspace_not_attached`), and invalid arguments such as an
unresolvable `base_ref` return 400. Only unexpected internal failures keep the
500 `runtime_error` envelope.

**`POST /api/control/agents/:id/model`** — Set agent model

```json
{ "model": "claude-sonnet-4-20250514" }
```

**`POST /api/control/agents/:id/model/clear`** — Clear model override

Reverts to the default model. Accepts an optional body:

```json
{ "authority_class": "operator_instruction" }
```

**`POST /api/control/agents/:id/acp-model`** — Set or clear ACP model or thinking-level request

Stores or clears a persisted per-agent harness model and/or thinking-level
request for an `acp`-driver agent without activating a sleeping agent or
contacting the harness. A `200` response acknowledges storage only. Requires
standard control-plane authentication. Non-ACP agents and malformed model IDs
or thinking-level values return `400 Bad Request`.

Request body (`set` requires at least one of `model_id` or `thinking_level`; an
omitted field keeps the existing override):

```json
{ "action": "set", "model_id": "claude-sonnet-4-6", "thinking_level": "high" }
```

On `clear`, `target` accepts `"all"`, `"model"`, or `"thinking_level"` and
defaults to `"model"` when omitted (so `{"action": "clear"}` clears only the
model override, keeping backward compatibility):

```json
{ "action": "clear", "target": "all" }
```

Response:

```json
{ "ok": true, "agent_id": "main" }
```

**`POST /api/control/agents/:id/acp-model/refresh`** — Refresh ACP model and thinking-level choices

Probes the agent's configured ACP harness profile in an isolated, read-only
process to refresh cached selectable model and thinking-level choices without
activating the agent or mutating its session state. Requires standard
control-plane authentication. Returns `400 Bad Request` for non-ACP agents,
`404 Not Found` if the agent does not exist, and `502 Bad Gateway` if the
harness probe fails.

Response:

```json
{
  "ok": true,
  "agent_id": "main",
  "profile": "antigravity",
  "choices": [ ... ],
  "thinking_choices": [ ... ]
}
```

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

**`GET /api/control/agents/:id/acp-interactions`** — List pending ACP interactions

Lists pending permission and elicitation prompts waiting for operator input on a
loaded `acp`-driver agent (`agent_id` and `interactions`). A loaded agent with no
pending interactions returns an empty array; sleeping agents are not woken by
this request.

**`POST /api/control/agents/:id/acp-interactions/:interaction_id`** — Resolve pending ACP interaction

Resolves one pending ACP permission or elicitation request.

- Permission decisions use `decision` (`allow_once`, `allow_always`, `reject_once`, or `reject_always`):

```json
{ "decision": "allow_once" }
```

- Elicitation responses use `action` (`accept`, `decline`, or `cancel`), with optional form `content` when accepting:

```json
{ "action": "accept", "content": { "answer": "yes" } }
```

Returns `200` with `{"agent_id": "...", "interaction_id": "...", "resolved": true}`.
Returns `400` for an invalid body, `404` when the agent or interaction ID is
unknown, and `409` with `settled_reason` (`timed_out`, `cancelled`, or
`resolved`) if the interaction already settled; late replies never grant authority
after a timeout fallback.

### Inbox and inbox webhooks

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

The MCP subscription and host-proxied MCP tool routes below require standard
control-plane authentication. Only the target agent's bindings apply; the
caller declaration does not transfer permissions. Access is further
restricted by operator grants in `$HOLON_HOME/config.json` (fail closed).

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

**`GET /api/control/network/tailscale/serve`** — Tailscale Serve status

Returns current Tailscale Serve status, target loopback port, and the active tailnet domain when configured. `control_authentication_available` indicates effective TCP control authentication without exposing credentials; disabled authentication does not qualify.

**`POST /api/control/network/tailscale/serve/enable`** — Enable Tailscale Serve

Enables Tailscale Serve to expose the local HTTP control plane securely over HTTPS on your tailnet. Effective control authentication and a listener including loopback are required before a rule is changed; LAN access is not required.

**`POST /api/control/network/tailscale/serve/disable`** — Disable Tailscale Serve

Disables Tailscale Serve sharing.

### Connectors

Connector instances are registered by the operator and related to agents
through bindings, mirroring `holon connector` and `holon config connector` on
the CLI. The previous `mcp`-prefixed per-agent routes now return `404`.
There are no compatibility aliases; clients must migrate to the paths below
in the same release.

Connector reads and per-agent operations use generic control-plane admission.
Shared management writes — instance registration, deletion, enable/disable,
and shared catalog sync — require a trusted Unix socket, a valid control
token (Local mode), or an authenticated session. Unauthenticated loopback TCP is not
sufficient. Caller identity headers
(`x-holon-caller-agent-id` / `HOLON_CALLER_*`) are audit metadata only; they
are not authentication and never widen access.

Connector configuration writes are committed synchronously when the request
is accepted. There is no offline or deferred-write mode: if the daemon is
unreachable the request fails immediately, and nothing is buffered to replay
on the next start.

**`GET /api/control/connectors`** — List connector instances

Returns registered connector instances with sanitized registration metadata
in `instances`, including `connector_id`, `transport`, `enabled`, and
the `credential_profile` reference. Raw URLs and credential values are
never returned.

**`GET /api/control/connectors/:connector_id`** — Get connector instance

Returns the sanitized `instance` and its `bindings`, or
`404 connector_not_found`.

**`PUT /api/control/connectors/:connector_id`** — Ensure connector instance

Idempotently creates or updates one connector instance registration and
returns its sanitized view. The request body selects the transport and
its transport-specific settings, an optional credential profile name, and
the enabled state. For enabled manual MCP `stdio` connectors, the daemon
validates that `program` exists and is an executable file before committing,
returning `400 connector_command_unavailable` without writing when unavailable
(`enabled: false` allows saving a deferred command until enabled). The write
commits synchronously and the response does not echo endpoints, environment
values, or credentials.

**`DELETE /api/control/connectors/:connector_id`** — Delete connector instance

Removes one connector instance registration together with the agent bindings
that reference it, in a single configuration transaction. Returns
`connector_id`, `removed`, and `removed_bindings`. It does not delete any
referenced credential profile.

**`PUT /api/control/connectors/:connector_id/enabled`** — Set connector instance enabled

Enables or disables one connector instance. Disabling stops new dispatch and
subscriptions without deleting the registration or its credentials. Enabling a
manual MCP `stdio` connector validates that `program` exists and is executable
before committing, returning `400 connector_command_unavailable` without
changing `enabled` when unavailable. This is a shared management write and
requires the same admission as the other instance writes. Request body:

```json
{ "enabled": false }
```

**`PUT /api/control/connectors/:connector_id/launch-approval`** — Approve or revoke MCP package command launch

Explicitly approves or revokes launching the declared stdio command of an MCP
package connector instance. Request body:

```json
{ "allow_launch": true }
```

Approving verifies the local package lock, manifest command and arguments,
required typed configuration, and compatible non-HTTP-bound credential profile
without spawning a subprocess. Revoking (`allow_launch: false`) clears approval
and evicts active pooled sessions and subscription workers.

**`POST /api/control/connectors`** — Sync connector catalogs

Refreshes the catalogs in the daemon and returns HTTP `200` with per-target
results in `instances`. Supply `{}` to sync all enabled instances, or set
`connector_id` in the JSON body to sync one enabled instance. Each result
includes `connector_id`, `synced`, `skipped_operations` when applicable, and a
secret-free `error: { code, message }` whenever `synced` is `false`. Bulk sync
executes each target independently without rolling back successful catalogs. To
sync a connector bound to a specific agent, use the per-agent sync route.
Shared sync requires the same trusted management admission as instance writes.

The connector package routes below use standard control-plane admission.
Package installs, uninstalls, upgrades, and rollbacks write
`connector_package_write` audit events.

**`GET /api/control/connector-packages/catalog`** — List the connector catalog

Discovers connector packages from the built-in catalog origin without modifying
the local package store. Pass `?id=<package_id>` to filter to one connector
package. Returns `{ origin, connectors }`, where each connector row includes
`id`, `name`, `summary`, `latest_version`, `protocol`, and `versions` (each
with `version`, `protocol`, `base_url`, `auth_type`, `capabilities`, and
`operations`, plus `command`, `args`, `config`, `credentials`, and
`permissions` for MCP stdio packages where `protocol` is `"mcp"`). Returns
`502` with `catalog_unavailable` when the catalog origin cannot be reached.
Each connector row also carries `icon_url` (`/control/connector-packages/catalog/<id>/icon`),
an authenticated control-plane route for its optional catalog logo.

**`GET /api/control/connector-packages/catalog/{id}/icon`** — Fetch a connector logo

Returns the catalog-level PNG logo (`connectors/icons/<id>.png`) with
`image/png` and `private` caching, or `404 connector_icon_not_found` when the
catalog has no valid logo for that connector. Missing or malformed assets never
fail catalog discovery; clients fall back to the protocol icon.

**`POST /api/control/connector-packages/install`** — Install a connector package

Downloads and verifies one catalog package into the local package store.
Request body:

```json
{ "id": "billing", "version": "1.0.0" }
```

`version` is optional and defaults to the latest catalog version. Returns the
installed package summary (`source`, `id`, `version`, `name`, `summary`,
`protocol`, `base_url`, `auth_type`, `capabilities`, `files`, `installed_at`)
together with `outcome` (`installed` or `already_present`). Installing a
package grants no permissions; registering instances, configuring credentials,
and binding agents are separate steps.

**`POST /api/control/connector-packages/import`** — Import a custom connector package

Imports a custom OpenAPI 3 document into the custom package store from a
host-local file path (`file`), pasted document text (`document`), or anonymous
HTTPS (or loopback HTTP) URL (`url`). The document is validated as a single
OpenAPI 3 file with in-document references only and `none` or `bearer` auth,
and stored with per-file digests. URL fetches never follow redirects, send
credentials, or persist URL parameters. Re-importing the same content is
idempotent (`already_present`); importing the same version with different
content is rejected. Importing grants no permissions.

```json
{
  "id": "billing-custom",
  "version": "1.0.0",
  "baseUrl": "https://api.billing.example.com",
  "authType": "bearer",
  "name": "Billing Custom",
  "summary": "Partner billing API",
  "document": "openapi: 3.0.3\n..."
}
```

Required fields are `id`, `version`, `baseUrl`, and exactly one of `file`,
`document`, or `url`. `authType` defaults to `"none"`; `name` and `summary` are
optional.

**`GET /api/control/connector-packages`** — List installed connector packages

Returns `{ packages }` from the local package store only, without network
access.

**`GET /api/control/connector-packages/:source/:id/:version/export`** — Export connector package files

Re-verifies the installed package against its recorded digests and returns the
secret-free declarative files (`source`, `id`, `version`, and `files` with
`path` and base64-encoded `bytes`). Never returns credential profiles, grants,
bindings, or the lock file.

**`DELETE /api/control/connector-packages/:source/:id/:version`** — Uninstall a connector package

Removes one installed package from the local store and returns `{ source, id,
version, removed }`. Fails with `409 package_in_use` while any connector
instance still references that exact version. Never deletes credential
profiles.

**`GET /api/control/connector-packages/:source/:id/:version/oauth/authorization-code`** — Check OAuth Authorization Code + PKCE support

**Beta** (since `v0.66.0-beta.20270101`): Read-only capability check for installed `auth: oauth` packages (MCP stdio
excluded). Reports `{ supported, provider_supported, callback_configured,
callback_base_url_is_loopback, redirect_uri?, unavailable_code?,
unavailable_reason?, issuer?, scopes_supported? }`. `supported` is `true`
only when the authorization server advertises Authorization Code + PKCE
(`S256`) with public dynamic client registration AND the host has a valid
deployer-configured non-loopback HTTPS `callback_base_url`. Never registers
clients, writes sessions, creates credentials, or trusts browser
`Host`/`Origin` headers.

**`POST /api/control/connector-packages/:source/:id/:version/oauth/authorization-code/start`** — Start OAuth Authorization Code + PKCE login

**Beta** (since `v0.66.0-beta.20270101`): Starts a single-use 15-minute headless PKCE (`S256`) session in the shared
`$HOLON_HOME/oauth_sessions` directory using the host's fixed redirect URI
`<callback_base_url>/oauth/callback` derived exclusively from configured
non-loopback HTTPS `callback_base_url`. Request body:

```json
{
  "profile": "membase-oauth",
  "scopes": ["read", "write"]
}
```

Unknown fields (such as `redirect_uri`) are rejected with `422 invalid_json`. Loopback
`callback_base_url` fails with `400 oauth_callback_base_url_loopback`; missing
or non-HTTPS `callback_base_url` fails with `400
oauth_callback_base_url_https_required`; existing profiles fail with `409
credential_profile_exists`. Returns `200` with `Cache-Control: no-store` and
`{ ok, session_id, profile, authorization_url, redirect_uri, scopes,
expires_at }`.

**`POST /api/control/connector-packages/:source/:id/:version/oauth/authorization-code/complete`** — Complete OAuth Authorization Code + PKCE login

**Beta** (since `v0.66.0-beta.20270101`): Completes a pending headless PKCE session with a pasted full callback URL (or
raw authorization code). Request body:

```json
{
  "session_id": "<32-hex-session-id>",
  "profile": "membase-oauth",
  "authorization_response": "https://holon.example.com/oauth/callback?code=...&state=..."
}
```

Reuses the CLI's shared `CredentialStoreLock`, `oauth_sessions` directory,
15-minute TTL, redirect URI / `state` / `iss` / denied validation, and
single-use consumption before token exchange (even when exchange fails).
Negative cases map to stable error codes (`oauth_session_not_found`,
`oauth_session_expired`, `oauth_session_profile_mismatch`,
`oauth_session_resource_mismatch`, `oauth_redirect_uri_mismatch`,
`oauth_state_mismatch`, `oauth_issuer_mismatch`, `oauth_authorization_denied`,
`oauth_invalid_authorization_response`, `oauth_token_exchange_failed`,
`credential_profile_exists`) without echoing tokens, verifiers, or provider
error bodies. Returns `200` with `Cache-Control: no-store` and `{ ok, profile,
kind, configured, scopes, expires_at?, reload_generation }`.

**`GET /api/control/connector-packages/:source/:id/:version/oauth/device`** — Check OAuth Device Code support

Checks whether an installed package with `auth: oauth` (MCP stdio packages
excluded) supports OAuth Device Code login, preferring a discovered
`device_authorization_endpoint` and falling back to a verified official Remote
MCP package's `auth.deviceCode` declaration only when discovery succeeds with
an exact issuer match, omits `device_authorization_endpoint`, and does not
exclude `device_code`. This route is read-only and returns `{ supported,
issuer?, scopes_supported?, default_scopes?,
default_registration_redirect_uri? }`; it never registers clients, contacts
fallback endpoints, creates credentials, or changes connector configuration.
Scoped `default_scopes` and `default_registration_redirect_uri` are returned
only for verified official packages matching `auth.deviceCode`.

**`POST /api/control/connector-packages/:source/:id/:version/oauth/device/start`** — Start OAuth Device Code login

Starts a Device Code login for an installed `auth: oauth` package. Request body:

```json
{
  "profile": "weibo-mcp",
  "scopes": ["mcp:read"],
  "registration_redirect_uri": "https://example.invalid/callback"
}
```

`profile` is required and must name a new OAuth credential profile. `scopes` and
`registration_redirect_uri` are optional. `registration_redirect_uri` is used
only during dynamic client registration and never starts a callback listener;
when present and the server's discovered `response_types_supported` explicitly
includes `"code"`, Device Code dynamic client registration sends
`response_types: ["code"]` (otherwise `[]`) with public `none` auth and
`device_code` + `refresh_token` grants.
The host re-validates package integrity, OAuth discovery, and any official
`auth.deviceCode` fallback (enforcing public HTTPS, connect-time non-private IP
pinning, and no redirects before registration), applies scoped defaults only
for verified matching `auth.deviceCode` packages when omitted, registers a
public device-code client once, and requests a device code. It returns `202`
with `ok`, `login_id`, `profile`, `verification_uri`, optional
`verification_uri_complete`, `user_code`, `interval`, `expires_at`, and a
background `job`. The request fails with `409` and `credential_profile_exists`
when the profile exists, or `409` and `device_login_in_progress` when another
login has reserved it. Poll `GET /api/jobs/:job_id` for status. The background
job writes the OAuth profile to `$HOLON_HOME/credentials.json` and schedules a
configuration reload only after authorization succeeds. The response uses
`Cache-Control: no-store`.

**`POST /api/control/connector-packages/oauth/device/:job_id/cancel`** — Cancel OAuth Device Code login

Cancels an active connector package Device Code login before credentials are
persisted and frees the profile ID for immediate retry. Returns `{ ok,
cancelled, job }`; `cancelled` is `false` when the job has already started
persisting or reached a terminal state. Once cancelled, the job reports
`failed` with phase `cancelled`, and no OAuth credential profile is written.
Returns `404` with `job_not_found` for unknown or non-device-login jobs. The
response uses `Cache-Control: no-store`.

**`POST /api/control/connectors/:connector_id/upgrade`** and **`POST /api/control/connectors/:connector_id/rollback`** — Upgrade or roll back a package-backed connector instance

Switches a package-backed connector instance to another package version using a
`ConnectorPackageSwitchRequest` body:

```json
{
  "to": "2.0.0",
  "latest": false,
  "confirm": false,
  "credential": "billing-prod",
  "allow_operations": ["createInvoice"]
}
```

- On `upgrade`, pass `to` or set `latest: true` to stage and verify the target
  from the catalog (or from local imported versions for custom packages).
- On `rollback`, `to` is required (must already be installed locally;
  `latest: true` is rejected) and no catalog access is needed.
- Without `confirm: true`, the endpoint only stages and verifies the target and
  returns `committed: false`, the switch diff, and `confirmations_required`
  without changing state. `confirmations_required` can include `target`,
  `auth`, `credential`, `allow_operations`, and for MCP packages `command`
  (requiring `confirm_command` and `confirm_args`), `permissions`
  (`confirm_permissions`), `credentials` (`confirm_credentials`), and
  `bindings` (`confirm_bindings`, enumerating affected `agent_id`s).
- For HTTP packages, target URL or header-mapping changes alone do not require
  extra confirmation or replacing the credential profile, and one credential
  profile ID may be reused across targets. `confirm_target` and `confirm_auth`
  remain optional assertions; `credential` is required only when the target
  needs authentication and the instance lacks a compatible profile (or when
  replacing the profile).
- For MCP packages, the request body also accepts an optional `config` map of
  updated typed configuration strings plus the MCP confirmation fields
  (`confirm_command`, `confirm_args`, `confirm_permissions`,
  `confirm_credentials`, and `confirm_bindings`). Switching an MCP package
  version when command, arguments, config, credential mapping or profile, or
  permissions change resets launch approval until approved again via
  `PUT /api/control/connectors/:connector_id/launch-approval`.
- With `confirm: true` and every required confirmation supplied, the switch
  commits atomically (`committed: true`). A rejected or failed switch keeps the
  old version active, and the old package stays installed for rollback.

The connector MCP session routes below use standard control-plane admission.

**`GET /api/control/connectors/:connector_id/sessions`** — List active pooled MCP sessions

Lists active pooled MCP tool sessions for `:connector_id` (pass optional query
`agent_id` to filter to one agent). Returns `{ ok, connector_id, agent_id?,
items }`, where each item includes `session_key`, `connector_id`, `scope`,
`transport`, `idle`, `in_flight`, `idle_ttl_secs`, `idle_for_secs`,
`last_activity_at`, `reuse_count`, and optional `agent_id`, `child_pid`, and
`exclusive_keys`.

**`POST /api/control/connectors/:connector_id/sessions/kill`** — Terminate one pooled MCP session

Request body:

```json
{ "session_key": "..." }
```

Terminates the matching active session and returns `{ ok, connector_id,
session_key, child_pid?, killed }`. Returns `404 session_not_found` if the
session key does not match an active session.

**`POST /api/control/connectors/:connector_id/sessions/restart`** — Restart connector sessions and subscription workers

Evicts all pooled MCP tool sessions for `:connector_id` and cancels and
rebuilds its active subscription workers while preserving binding generations,
remote checkpoints, and connector configuration. Returns `{ ok, connector_id,
evicted_pooled_sessions, stopped_subscription_workers,
restarted_subscription_workers }`.

**`GET /api/control/agents/:id/connectors`** — List agent connectors

Returns enabled connector instances bound to the target agent with at least
one event or tool exposure (`ok`, `agent_id`, and `items` with
`connector_id`, `transport`, `has_credential_profile`, `granted_events`, and
`granted_tools`). Raw URLs and credentials are never returned. The response
shape is unchanged.

**`PUT /api/control/agents/:id/connectors/:connector_id/binding`** — Ensure agent connector binding

Adds grants to the target agent's binding to a registered instance. Send
`tools` and `events` arrays. Empty arrays grant all tools; an event-only
request adds no tool grant. Returns `agent_id`, `connector_id`, and `bound`.
An unknown instance fails with `404 connector_not_found`.

**`DELETE /api/control/agents/:id/connectors/:connector_id/binding`** — Remove agent connector binding

Removes selected grants from the exact agent binding. Send `tools` and
`events` arrays of names; `"*"` in `tools` clears its tool grants, and two
empty arrays remove the whole binding. Returns `agent_id`, `connector_id`,
and `unbound`.

**`POST /api/control/agents/:id/connectors/:connector_id/sync`** — Sync one agent connector

Refreshes the catalog of one enabled connector already bound to the target
agent, returning one result in `instances`. The route never registers
instances or creates bindings; unbound connectors fail with
`403 grant_denied`. It uses generic control-plane admission.

**`GET /api/control/agents/:id/connectors/:connector_id/tools`** — List agent connector tools

Connects to the bound connector instance through the host, discovers
available tools, and returns only tools allowed by the agent's binding
(`ok`, `agent_id`, `connector_id`, and `tools` with `name`, `title`,
`description`, `input_schema`, and `output_schema`).

**`POST /api/control/agents/:id/connectors/:connector_id/tools/call`** — Invoke agent connector tool

Proxies one granted tool call through the host using the instance's bound
credential profile. Request body:

```json
{
  "tool_name": "lookup_item",
  "arguments": { "repo": "example/project", "id": 42 }
}
```

`arguments` is optional and must be a JSON object when provided. Returns
`ok`, `agent_id`, `connector_id`, `tool_name`, `is_error`, `content`, and
optional `structured_content` and `meta`. Connector tool errors share the MCP
error codes listed with the inbox subscription endpoints; registry and
binding routes add `404 connector_not_found`.

### Local Apps

Holon can host static HTML/JS applications stored in an agent's `agent_home/apps/<app-id>/` directory. Apps are addressed through logical `/apps` routes rather than direct filesystem paths.

**`GET /apps/:agent_id`** — Discover agent apps

Returns the valid apps owned by the specified agent in an `apps` array (alongside `agent_id`). Each app entry includes its manifest metadata and root `url`. Each app must contain a valid `manifest.json`.

**`GET /apps/:agent_id/:app_id`** or **`GET /apps/:agent_id/:app_id/`** — Serve app entry document

Serves the app entry HTML document declared in `manifest.json`. Served with `Cache-Control: no-store`, `X-Content-Type-Options: nosniff`, and a restrictive Content Security Policy.

**`GET /apps/:agent_id/:app_id/context`** — App SDK context

Returns runtime metadata for the hosted app:

```json
{
  "sdk_version": "1",
  "agent_id": "main",
  "app_id": "dashboard",
  "session": { "authenticated": true }
}
```

**`POST /apps/:agent_id/:app_id/request`** — Send app request

Enqueues a structured app request to the agent queue:

```json
{
  "version": "1",
  "request_type": "refresh_data",
  "payload": { "force": true },
  "request_id": "req-123"
}
```

**`GET /apps/:agent_id/:app_id/events`** — Stream app events

Streams app-originated lifecycle events via Server-Sent Events (SSE).

**`GET /apps/:agent_id/:app_id/holon.js`** — Browser App SDK

Serves the built `@holon/app-sdk` client artifact exposing `window.Holon`.

**`GET /apps/:agent_id/:app_id/:asset_path`** — Serve static asset

Serves allowlisted static assets (JS, CSS, images, fonts) within the app root directory. Path traversal attempts and symlinks pointing outside the app root are rejected.

### Runtime management

**`GET /health`** — Unauthenticated liveness and startup probe

Bound immediately after storage preparation (listen-first startup), returning
`200 OK` with `ok`, `healthy`, `startup` (`phase`: `starting`, `reconciling`,
`preparing_default_agent`, or `ready`, elapsed ms, and recovery counters), and
`disk_monitor`. During startup recovery, `/api/control/runtime/status` and
`/api/control/runtime/readiness` also return the structured `Starting` state,
while unmatched business routes return `503 Service Unavailable` with
`Retry-After: 1` until startup completes.

**`GET /api/control/runtime/status`** — Runtime status

Returns daemon and runtime health info including configured models, control
token status, and activity markers.

**`GET /api/control/runtime/config`** — Runtime config

Returns `config_file_path`, the daemon's current effective `runtime_surface`,
live `reload` generation status, and `setup` readiness state.
`runtime_surface` includes `available_acp_harness_profiles` (the built-in ACP
profile IDs the runtime supports, not a check of local installation or
authentication) and `default_acp_harness_profile` when configured.

**`PATCH /api/control/runtime/config`** — Update runtime config

Validates and persists a batch of runtime-mutable config updates (`"key"` with
either `"value"` or `"unset": true`). If any entry is unsupported, startup-only,
or invalid, or if the resulting configuration fails validation, the whole batch
is rejected (`"changed": false`, all entries `rejected`, and `config.json`
left untouched).

Accepted updates write `config.json`, schedule a live configuration reload, and
report `accepted_reload_scheduled` (`runtime.db_readers.*` keys instead report
`accepted_requires_restart`). The response's `runtime_surface` still reflects
the pre-reload snapshot; poll `GET /api/control/runtime/config` until
`reload.completed_generation` catches up to `reload.requested_generation`.

To declare a new custom provider over this endpoint, include both
`providers.<id>.transport` and a valid `providers.<id>.base_url` in the same
batch (in any order) for an `<id>` that is neither in `config.json` nor a
built-in provider. Omitting `base_url` rejects the batch, and other
`providers.<id>.*` keys alone still fail for unknown IDs.

```json
{
  "updates": [
    { "key": "model.default", "value": "openai@default/gpt-5.4" }
  ]
}
```

```json
{
  "ok": true,
  "changed": true,
  "config_file_path": "/path/to/holon-home/config.json",
  "results": [
    {
      "key": "model.default",
      "effect": "accepted_reload_scheduled",
      "reason": "persisted in config.json; reload generation 1 scheduled"
    }
  ],
  "runtime_surface": { "...": "..." },
  "reload": { "requested_generation": 1, "completed_generation": 0, "state": "applying" },
  "setup": { "status": "blocked", "default_model": "openai@default/gpt-5.4", "provider": "openai", "actions": [] }
}
```

**`POST /api/control/runtime/shutdown`** — Graceful shutdown

Shuts down the runtime and daemon gracefully.

**`GET /api/control/runtime/metrics`** — Performance diagnostics snapshot

Returns runtime performance metrics in standard OpenMetrics text format (`application/openmetrics-text; version=1.0.0; charset=utf-8`). Useful for Prometheus and operational monitoring.

**`GET /api/control/runtime/traces`** — Recent trace summaries

Returns recent runtime trace activity and spans for latency diagnosis.

### Workspace & Desktop integration

**`POST /api/file-references/resolve`** — Batch resolve file references

Resolves up to 64 file references (`workspace_uri`, `absolute_path`, or `relative_path` relative to a known base file) into canonical workspace file locations. Requires remote access authorization.

Request:

```json
{
  "references": [
    {
      "type": "workspace_uri",
      "workspace_uri": "workspace://ws_f375c191f64f3dd/src/main.rs"
    },
    {
      "type": "absolute_path",
      "absolute_path": "/home/user/project/README.md"
    }
  ]
}
```

Response:

```json
{
  "results": [
    {
      "status": "resolved",
      "location": {
        "workspace_id": "ws_f375c191f64f3dd",
        "execution_root_id": "root_c8010df5",
        "path": "src/main.rs",
        "absolute_path": "/home/user/project/src/main.rs",
        "kind": "file",
        "root_kind": "canonical"
      }
    },
    {
      "status": "unresolved",
      "reason": "unknown_workspace",
      "message": "workspace not found"
    }
  ]
}
```

**`GET /api/desktop/capabilities`** — Desktop integration capabilities

Returns the daemon host's desktop capability (such as macOS Finder reveal). This requires `--desktop-integration` enabled and running on macOS, independent of LAN/Serve or caller locality. The Web UI hides the action outside localhost/loopback entry points; this is not an API permission boundary.

```json
{
  "reveal_in_finder": true
}
```

**`POST /api/desktop/reveal`** — Reveal file in desktop file manager

Reveals the specified file or directory in the **daemon host's** macOS Finder, not the caller's device. Authorized remote calls are allowed when desktop integration is enabled, the desktop Origin/cross-site checks pass, and the path stays strictly within the registered workspace execution root.

```json
{
  "workspace_id": "ws_f375c191f64f3dd",
  "execution_root_id": "root_c8010df5",
  "path": "src/main.rs"
}
```

### Webhooks & callbacks

**`POST /api/inbox/webhooks/:webhook_token`** — Inbox webhook ingress

Accepts arbitrary webhook payloads for a provisioned inbox webhook binding,
commits them to the agent's Event Inbox (`202 Accepted`), and schedules wake
delivery through `inbox_wake_bridge`. Enforces the mounted inbox payload limit
(default 256 KB).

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

## Design goals

- Keep transport details outside the core runtime model.
- Preserve provenance for inbound messages and external events.
- Return structured lifecycle state rather than only streaming text.
- Make wake, sleep, enqueue, and task supervision visible to integrations.
- Keep user-facing output separate from internal traces.

## Integration posture

Treat the HTTP surface as a control plane for runtime state, not a chat-only
endpoint. A good integration should be able to ask:

- What work is active?
- Which tasks are running or waiting?
- What event woke the agent?
- Which output is safe to show to a user?
- Which evidence is internal runtime detail?

### Routes not yet documented

The following routes exist in [`crates/holon-http-api/src/http/mod.rs`](../../../crates/holon-http-api/src/http/mod.rs) but are not yet fully documented
on this reference page:

- `GET /api/agents/:id/skills`
- `POST /api/control/agents/:id/skills/install`
- `POST /api/control/agents/:id/skills/uninstall`
- Default-agent aliases: `/api/status`, `/api/briefs`, `/api/state`, `/api/transcript`,
  `/api/worktree-summary`

These will be added as the surface stabilizes.

## Common curl examples

```bash
# Check server health
curl http://127.0.0.1:7878/api/handshake

# List agents
curl http://127.0.0.1:7878/api/agents/list

# Get agent state
curl http://127.0.0.1:7878/api/agents/main/state

# Send a prompt (control token required)
curl -X POST http://127.0.0.1:7878/api/control/agents/main/prompt \
  -H "Authorization: Bearer $HOLON_CONTROL_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"text": "Run cargo check"}'

# Deliver an event via a provisioned inbox webhook
curl -X POST "http://127.0.0.1:7878/api/inbox/webhooks/$WEBHOOK_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"event": "ci-complete", "status": "success"}'

# Stream agent events
curl -N http://127.0.0.1:7878/api/agents/main/events/stream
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
