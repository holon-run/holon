---
title: HTTP control plane
summary: Find HTTP endpoints by task and check authentication requirements and trust boundaries.
order: 20
---
<!-- maintenance: hand-written; verify endpoints against `openapi.json` and the Axum route tree when routes change. Check the topic pages as well. -->

# HTTP control plane

Holon is designed to be headless. HTTP and event-driven integration surfaces
should preserve the same runtime concepts as the CLI: origin, trust, priority,
work items, tasks, queues, wakeups, and user-facing delivery.

The current generated OpenAPI baseline is checked in at
[`openapi.json`](./openapi.json). It is a conservative schema for the present
route surface; some request and response schemas intentionally remain broad
until the Phase 2 route/type metadata and DTO contracts are stabilized.

| Task | Reference |
|---|---|
| Inspect agents, stream events, or create, repair, and delete agents | [Agents](./http-control-plane-agents.md) |
| Enqueue messages, send prompts, invoke local or remote agents, manage queues, or bind operator transports | [Messages, queues, and operator bindings](./http-control-plane-messages.md) |
| Run background tasks, track work items, or schedule timers | [Tasks, work items, and timers](./http-control-plane-tasks.md) |
| Read the Event Inbox, manage inbox webhooks and subscriptions, or deliver callback wakeups | [Inbox, webhooks, and callbacks](./http-control-plane-inbox.md) |
| Manage connectors and packages, run OAuth flows, or invoke connector tools | [Connectors and authorization](./http-control-plane-connectors.md) |
| Attach or switch workspaces, manage Git worktrees, or use desktop integration | [Workspaces, worktrees, and desktop integration](./http-control-plane-workspace.md) |
| Manage runtime config and health, select models, handle ACP interactions, or serve Local Apps | [Runtime, models, ACP, and Local Apps](./http-control-plane-runtime.md) |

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

### Control plane (authenticated)

All `/api/control/*` routes require a control token when the server is in bearer
mode.

### Find a section

- <a id="agents"></a>[Agents](./http-control-plane-agents.md#agents)
- <a id="enqueue-public-ingress"></a>[Enqueue (public ingress)](./http-control-plane-messages.md#enqueue-public-ingress)
- <a id="message-shapes"></a>[Message shapes](./http-control-plane-messages.md#message-shapes)
- <a id="messagekind"></a>[MessageKind](./http-control-plane-messages.md#messagekind)
- <a id="priority"></a>[Priority](./http-control-plane-messages.md#priority)
- <a id="trustlevel"></a>[TrustLevel](./http-control-plane-messages.md#trustlevel)
- <a id="messageorigin"></a>[MessageOrigin](./http-control-plane-messages.md#messageorigin)
- <a id="messagebody"></a>[MessageBody](./http-control-plane-messages.md#messagebody)
- <a id="operator-transport-bindings"></a>[Operator Transport Bindings](./http-control-plane-messages.md#operator-transport-bindings)
- <a id="inbox-and-inbox-webhooks"></a>[Inbox and inbox webhooks](./http-control-plane-inbox.md#inbox-and-inbox-webhooks)
- <a id="webhooks--callbacks"></a>[Webhooks & callbacks](./http-control-plane-inbox.md#webhooks--callbacks)
- <a id="connectors"></a>[Connectors](./http-control-plane-connectors.md#connectors)
- <a id="workspace--desktop-integration"></a>[Workspace & Desktop integration](./http-control-plane-workspace.md#workspace--desktop-integration)
- <a id="local-apps"></a>[Local Apps](./http-control-plane-runtime.md#local-apps)
- <a id="runtime-management"></a>[Runtime management](./http-control-plane-runtime.md#runtime-management)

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
