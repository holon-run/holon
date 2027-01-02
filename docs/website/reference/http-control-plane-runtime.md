---
title: "HTTP: Runtime, models, ACP, and Local Apps"
summary: HTTP endpoints for runtime health, configuration, diagnostics, models, ACP controls, and Local Apps.
order: 20.7
---

# HTTP: Runtime, models, ACP, and Local Apps

Check runtime health, read or update runtime configuration, collect metrics and traces, query or override models, manage ACP model choices and interactions, and serve Local Apps.

See [HTTP control plane](./http-control-plane.md) for authentication, ingress trust boundaries, and discovery endpoints.

## Runtime management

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

## Tailscale Serve

**`GET /api/control/network/tailscale/serve`** — Tailscale Serve status

Returns current Tailscale Serve status, target loopback port, and the active tailnet domain when configured. `control_authentication_available` indicates effective TCP control authentication without exposing credentials; disabled authentication does not qualify.

**`POST /api/control/network/tailscale/serve/enable`** — Enable Tailscale Serve

Enables Tailscale Serve to expose the local HTTP control plane securely over HTTPS on your tailnet. Effective control authentication and a listener including loopback are required before a rule is changed; LAN access is not required.

**`POST /api/control/network/tailscale/serve/disable`** — Disable Tailscale Serve

Disables Tailscale Serve sharing.

## Model discovery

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

## Agent models

**`GET /api/agents/:id/model`** — Agent model read state

Returns the agent's model state (`source`, runtime default, effective/requested/active
routes, fallback chain, overrides, service tier, and resolved policy) without
building a full or compact agent summary. Unloaded agents read only persisted
model metadata without starting an agent runtime.

**`POST /api/control/agents/:id/model`** — Set agent model

```json
{ "model": "claude-sonnet-4-20250514" }
```

**`POST /api/control/agents/:id/model/clear`** — Clear model override

Reverts to the default model. Accepts an optional body:

```json
{ "authority_class": "operator_instruction" }
```

## ACP models and interactions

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

## Local Apps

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
