---
title: "HTTP: Connectors and authorization"
summary: HTTP endpoints for connector packages and instances, OAuth authorization flows, pooled MCP sessions, and agent connector bindings.
order: 20.5
---

# HTTP: Connectors and authorization

Install and configure connector packages and instances, complete OAuth Authorization Code or Device Code flows, manage pooled MCP sessions, and grant connector access or call tools for an agent.

See [HTTP control plane](./http-control-plane.md) for authentication, ingress trust boundaries, and discovery endpoints.

## Connectors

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

## Connector packages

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

## Authorization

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

## Upgrades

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

## MCP sessions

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

## Agent access and tool calls

**`GET /api/control/agents/:id/connectors`** — List agent connectors

Lists enabled instances the target agent can access. Each item includes
`connector_id`, `transport`, `has_credential_profile`, `granted_tools` (`["*"]`),
and `granted_events` (`["*"]` for event-capable transports, otherwise `[]`).
Check `access_scope` for direct or inherited access. The response omits raw URLs and credentials.

**`PUT /api/control/agents/:id/connectors/:connector_id/binding`** — Ensure agent connector binding

Send `{"tools":[],"events":[]}` to grant access to the **entire connector instance**.
Legacy `tools` and `events` selectors do not restrict access. Even an event-only
request grants tool access. To receive events, [create an Inbox subscription](./http-control-plane-inbox.md).
Returns `agent_id`, `connector_id`, and `bound`.
An unknown instance fails with `404 connector_not_found`.

**`DELETE /api/control/agents/:id/connectors/:connector_id/binding`** — Remove agent connector binding

Send `{"tools":[],"events":[]}` to revoke direct access. Nonempty arrays
request partial revocation and return `400`. If a wildcard grant still covers
the agent, the request fails without changing the configuration. On success,
returns `agent_id`, `connector_id`, and `unbound`.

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
