---
title: "Configuration: Connectors"
summary: Connector instances, agent access grants, and migration from legacy bindings.
order: 15.4
---

# Configuration: Connectors

Use this page to define connector instances, control which agents can access them, and migrate legacy binding rules.

Back to [Configuration Reference](./configuration.md).

## Connectors

Connector instances and per-agent access grants live under `connectors` in
`$HOLON_HOME/config.json`. Manage them with `holon config connector` (alias
`config mcp`) through the running daemon. Existing `installations` and
`grants` keys are accepted on read. Configure `idle_ttl_secs`,
`session_scope`, and `exclusive_keys` using the corresponding `add` flags. The runtime
rechecks access for tool operations and subscription delivery. See
[Connect MCP event sources and tools](/guides/connect-mcp-event-sources.md) for
the MCP operator workflow.

### `connectors.instances`

Each key under `connectors.instances` registers one operator-managed connector
instance (connector IDs must be 1–128 bytes of UTF-8, without whitespace or
control characters, and not `.` or `..`):

| Field | Type | Default | Description |
| --- | --- | --- | --- |
| `enabled` | boolean | `true` | Whether the instance can serve tool calls (and subscriptions, for MCP transports) |
| `description` | string | unset | Short catalog label used by `holon config connector list` and the agent prompt |
| `transport` | string | required | Transport protocol: `stdio`, `streamable_http`, `openapi`, `graphql`, or `jsonrpc` |
| `program` | string | required for `stdio` | Executable name or path launched directly without a shell (`stdio` only) |
| `args` | string_list | `[]` | Arguments passed to `program` (`stdio` only) |
| `url` | string | required for HTTP transports | `http://` or `https://` endpoint URL for `streamable_http`, `openapi`, `graphql`, and `jsonrpc`; embedded credentials and `#fragment` are rejected |
| `schema_url` | string | unset | Optional OpenAPI or OpenRPC document location (`openapi` and `jsonrpc` only): an `http://` or `https://` URL, an absolute file path, or a `file://` URL. Remote documents are fetched anonymously; an OpenAPI 2.0 or OpenRPC document whose declared server origin differs from `url` is rejected |
| `headers` | object | `{}` | Optional non-sensitive static request headers (`openapi` only). Reserved headers such as `Authorization` and `Host` are rejected; use `credential_profile` for sensitive authentication |
| `credential_profile` | string | unset | Profile ID in `$HOLON_HOME/credentials.json` bound to this instance |
| `env` | object | `{}` | Child-process environment variable templates (`stdio` only) |
| `min_poll_interval_ms` | integer | `1000` | Minimum interval between MCP event poll cycles in milliseconds (clamped to a minimum of `100`) |
| `connect_timeout_ms` | integer | `30000` | Connection timeout in milliseconds (minimum `100`) |
| `request_timeout_ms` | integer | `30000` | Per-request timeout in milliseconds (minimum `100`) |
| `close_timeout_ms` | integer | `5000` | Graceful shutdown and child-reap timeout in milliseconds (minimum `100`) |
| `idle_ttl_secs` | integer | `0` | MCP transports only (`stdio`, `streamable_http`); rejected on `openapi`, `graphql`, and `jsonrpc`. `0` keeps tool calls ephemeral (connect, call, close); a positive value routes tool calls through a pooled MCP session kept alive for that many seconds after last use |
| `session_scope` | string | `"per_agent"` | MCP transports only (`stdio`, `streamable_http`); rejected on `openapi`, `graphql`, and `jsonrpc`. Isolation scope for pooled tool sessions: `per_agent` or `shared` (never controls event collection sharing) |
| `exclusive_keys` | string_list | `[]` | MCP transports only (`stdio`, `streamable_http`); rejected on `openapi`, `graphql`, and `jsonrpc`. Optional conflict keys (each 1–256 bytes, no control characters); an existing pooled session holding an overlapping key is evicted before connecting |

Only MCP transports (`stdio` and `streamable_http`, plus MCP `package`
instances) support inbox events; `openapi`, `graphql`, and `jsonrpc` connectors
provide tools only. Verified replayable GitHub poll sources automatically
coalesce inside a daemon-local Replayable Source Stream without a `poll_scope`
option; legacy configs with explicit `"poll_scope": "per_agent"` are still
honored and preserved as isolated across edits and restarts, while legacy
`"poll_scope": "shared"` is treated identically to omitting the field.

For `stdio` instances, values in `env` may reference placeholders resolved from
the bound credential profile: `{{secret}}`, `{{username}}`, `{{password}}`,
`{{access_token}}`, `{{refresh_token}}`, or any custom key `{{field}}` stored in
the profile's `fields` map. Templates are expanded only inside the host process
and fail closed if a referenced field is missing or empty; agent shells never
receive raw credentials. For HTTP transports (`streamable_http`, `openapi`,
`graphql`, and `jsonrpc`), HTTP authentication is supplied directly from the
bound credential profile (bearer token, username/password, or OAuth state).
MCP `streamable_http` instances may also use custom rendered header templates;
schema-based `openapi`, `graphql`, and `jsonrpc` connectors reject profiles
with custom header templates.

### `connectors.access` (canonical) and legacy `connectors.bindings`

`connectors.access` is the canonical array of connector-wide access grants:

```json
{
  "connectors": {
    "access": [
      { "agent_id": "main", "connector_id": "team-events" },
      { "agent_id": "*", "connector_id": "public-events" }
    ]
  }
}
```

| Field | Type | Description |
| --- | --- | --- |
| `agent_id` | string | Exact agent ID, or `"*"` to match all agents |
| `connector_id` | string | Instance key declared under `connectors.instances` (legacy `installation_id` is accepted on read) |

Connector access grants permission to use all tools and events declared by that
connector instance; it does **not** automatically start event subscriptions.
Event subscriptions are managed separately via `holon inbox sub`, `holon inbox
follow`, or `holon inbox follow-pr`, and subscription cursor/generation/status
state is never stored in `config.json`.

**Legacy `connectors.bindings` migration:** Existing `connectors.bindings`
entries (`tools`, `events`, `allowed_arguments`, `allowed_delivery`) continue
to be read and are normalized in memory to connector-wide access
(`source=legacy_migrated`) with a deprecation warning. Legacy per-tool,
per-event, argument, and delivery fields no longer act as runtime admission
ceilings. Any subsequent connector config write — or `holon config connector
normalize` — atomically persists canonical `connectors.access` while keeping
legacy `bindings` on disk for rollback diagnostics. Once `connectors.access` is
present (even when empty), it is the sole runtime admission source.

Access is fail-closed: without connector access, tool calls and subscriptions
are rejected and existing subscriptions on revoked access stop
(`authorization_revoked`). If multiple accessible MCP instances exist and the
caller omits `connector_id`, the host returns `ambiguous_source` with candidate
instance IDs rather than choosing implicitly.

### Example

Replace the connector IDs, URLs, and credential profile names with your own.
Each `bind` grants `main` access to the entire instance. To limit what `main`
can do upstream, use a separate instance with a less privileged credential.

With `holon config mcp` (alias of `holon config connector`):

```bash
holon config mcp add team-events \
  --http https://mcp.example.com/mcp \
  --credential team-events \
  --min-poll-interval-ms 2000

holon config connector bind --agent main --connector team-events
```

OpenAPI connector:

```bash
holon config connector add billing-api \
  --openapi https://billing.example.com \
  --schema-url https://billing.example.com/openapi.json \
  --header X-Api-Version=2026-01-01 \
  --credential billing-api
holon config connector bind --agent main --connector billing-api
```

Use `--graphql <URL>` for GraphQL and `--jsonrpc <URL> --schema-url <OPENRPC_DOC>`
for JSON-RPC. Events are supported on MCP instances only.

Equivalent `config.json` structure for the MCP example (`connector_id` references
the key under `connectors.instances`):

```json
{
  "connectors": {
    "instances": {
      "team-events": {
        "enabled": true,
        "transport": "streamable_http",
        "url": "https://mcp.example.com/mcp",
        "credential_profile": "team-events",
        "min_poll_interval_ms": 2000
      }
    },
    "access": [
      { "agent_id": "main", "connector_id": "team-events" }
    ]
  }
}
```

To store a single bearer token for `credential_profile`, run:

```bash
holon config credentials set --kind bearer_token --stdin team-events
```

More complex credential profiles (username/password, custom headers, and OAuth
refresh state) are managed by the host and persisted atomically back to
`$HOLON_HOME/credentials.json` on token refresh.

Available tools (and, for MCP servers, event names and delivery modes) are
declared by each connector's server or schema; Holon does not bundle connector
plugins.
