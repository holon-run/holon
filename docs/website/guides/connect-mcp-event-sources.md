---
title: "Connect MCP event sources and tools"
summary: "Register an MCP plugin, grant an agent scoped access, stream or poll its events into the inbox, and call granted tools without exposing credentials."
order: 108
---

# Connect MCP event sources and tools

This guide shows how an operator registers an MCP server with Holon, grants an
agent scoped access, subscribes to inbound events into the agent's inbox, and
calls granted tools through the runtime host.

## When to use this

Use Holon's built-in MCP host when you want one operator-managed configuration
for external event sources and tools:

- Inbound events from MCP servers land in the target agent's durable inbox
  ledger without running an extra webhook bridge or waking the agent on every
  poll cycle.
- On-demand tool calls are proxied by the runtime host so agents can fetch
  context or send replies without holding raw API tokens or OAuth credentials
  in their shell environment.
- Access is scoped per agent and per argument constraint in
  `$HOLON_HOME/config.json`.

Holon does not bundle connector plugins. Event names, delivery modes, and tool
names come from the MCP server you connect.

## Prerequisites

- A running Holon runtime (`holon daemon status` reports ready) and an active
  target agent (for example `main`).
- An MCP server reachable over either `streamable_http` (an `http://` or
  `https://` endpoint) or `stdio` (a local executable).
  - Event subscriptions require the server to advertise the
    `io.modelcontextprotocol/events` extension.
  - On-demand tool calls require standard MCP tools (`tools/list` and
    `tools/call`).
- If the server requires authentication, a credential profile in
  `$HOLON_HOME/credentials.json`. For a single bearer token, create it first:

```bash
holon config credentials set --kind bearer_token --stdin team-events
```

Paste the token on stdin and press `Ctrl+D`. For username/password, custom
headers, or OAuth refresh state, see
[MCP Plugin Host](/reference/configuration.md#mcp-plugin-host).

## 1. Register an installation

MCP installations and grants are configured under the top-level `mcp` object in
`$HOLON_HOME/config.json`. Because this section is not part of
`holon config schema`, edit `$HOLON_HOME/config.json` directly.

For a remote server using `streamable_http`, specify `url` and an optional
`credential_profile`:

```json
{
  "mcp": {
    "installations": {
      "team-events": {
        "enabled": true,
        "transport": "streamable_http",
        "url": "https://mcp.example.com/mcp",
        "credential_profile": "team-events",
        "min_poll_interval_ms": 2000
      }
    }
  }
}
```

For a local plugin binary using `stdio`, specify `program`, optional `args`,
and optional `env` templates instead of `url`:

```json
{
  "mcp": {
    "installations": {
      "local-events": {
        "enabled": true,
        "transport": "stdio",
        "program": "/usr/local/bin/example-mcp-server",
        "args": ["--stdio"],
        "credential_profile": "team-events",
        "env": {
          "SERVICE_TOKEN": "{{secret}}"
        }
      }
    }
  }
}
```

Key differences between the two transports:

- `streamable_http` connects over HTTP/HTTPS (`url` must not contain embedded
  credentials or a `#fragment`) and derives HTTP authentication directly from
  `credential_profile` (bearer token, username/password, custom rendered
  headers, or OAuth state).
- `stdio` launches `program` directly with `args` (never through a shell) and
  injects `env` into the child process only after expanding placeholders such
  as `{{secret}}`, `{{username}}`, `{{password}}`, `{{access_token}}`,
  `{{refresh_token}}`, or custom `{{field}}` entries inside the host process.

Replace the placeholder installation name, URL, program path, event name, and
tool name with values from your actual MCP server.

## 2. Grant an agent scoped access

Registering an installation does not grant any agent access. Add an entry under
`mcp.grants` in `$HOLON_HOME/config.json` to authorize a specific agent (or
`"*"` for all agents):

```json
{
  "mcp": {
    "installations": {
      "team-events": {
        "enabled": true,
        "transport": "streamable_http",
        "url": "https://mcp.example.com/mcp",
        "credential_profile": "team-events",
        "min_poll_interval_ms": 2000
      }
    },
    "grants": [
      {
        "agent_id": "main",
        "installation_id": "team-events",
        "events": [
          {
            "event_name": "example.events",
            "allowed_arguments": {
              "repo": "example/project"
            }
          }
        ],
        "tools": ["lookup_item"]
      }
    ]
  }
}
```

Grant rules are fail-closed:

- Every key in `allowed_arguments` must appear in the subscription arguments
  with strict JSON equality. Omitted keys or wildcard values such as `"*"` are
  rejected with `403 mcp_grant_denied` before contacting the server.
- Omit `allowed_delivery` (or leave it empty) to allow both `poll` and
  `stream`, or list explicit modes such as `["poll"]`.
- `tools` is an explicit allowlist of tool names. Use `"*"` in `tools` only
  when you intend to allow every tool advertised by that installation, and use
  `"*"` in `agent_id` only for an intentional runtime-wide grant.

The host reads `$HOLON_HOME/config.json` on each new MCP operation, so new
grants take effect immediately for subsequent commands. Already-running
subscription workers keep their startup configuration snapshot until re-added
or restarted.

## 3. Verify grants

Confirm that the agent can see the installation and only its granted tools:

```bash
holon mcp list --agent main
holon mcp tools team-events --agent main
```

`holon mcp list` returns granted installation metadata (`installation_id`,
`transport`, `has_credential_profile`, `granted_events`, `granted_tools`)
without exposing raw URLs or credentials. `holon mcp tools` connects to
`team-events` through the host and filters the discovered tool list to the
agent's granted tools (`lookup_item`).

## 4. Subscribe to events

Open an MCP event subscription feeding the agent's inbox. Pass `--agent <ID>`
right after `sub` (before `add`, `list`, `status`, or `remove`) when running as
an operator for a non-default agent:

```bash
holon inbox sub --agent main add example.events \
  --installation team-events \
  --arg repo=example/project \
  --delivery auto \
  --policy coalesced \
  --quiet-window-ms 5000 \
  --max-hold-ms 30000
```

`sub add` validates the grant and the server's event `inputSchema`, opens
intake, and returns JSON including `binding_id`, `delivery_mode`, `status`,
`generation`, `start_position`, and `created`. Save `start_position`: it is
captured from the inbox head before intake opens so subsequent
`holon inbox read --after <start_position>` calls do not miss early events.

If only one granted installation offers `example.events`, `--installation` can
be omitted. If multiple granted installations offer the same event name, pass
`--installation <ID>` explicitly; omitting it returns `409 ambiguous_source`
with the candidate IDs.

For temporary, task-scoped watches (such as following a single pull request
until it merges or closes), combine `--retire-on-terminal true` (the default)
with `--ttl`:

```bash
holon inbox sub --agent main add example.events \
  --installation team-events \
  --arg repo=example/project \
  --arg pr=42 \
  --retire-on-terminal true \
  --ttl 6h
```

When a terminal event commits (`_meta["io.holon.inbox"].lifecycle.terminal` is
`true`) or the TTL expires, the host stops the worker and transitions the
binding to `paused` while retaining already committed inbox entries.

Inspect active subscriptions with:

```bash
holon inbox sub --agent main list
holon inbox sub --agent main status <BINDING_ID>
```

## 5. Consume events and handle wakes

Subscribed events are committed atomically with their remote checkpoint into
the agent's inbox ledger. Inspect and acknowledge them with standard inbox
commands:

```bash
holon inbox status --agent main
holon inbox read --agent main --after <START_POSITION> --limit 20
holon inbox read --agent main <ENTRY_ID>
holon inbox ack --agent main --through <POSITION>
```

Servers may include advisory hints under `_meta["io.holon.inbox"]` (`subject`,
`groupKey`, `summary`, `wakeClass`, and `lifecycle.terminal`). Under
`--policy coalesced`, `wakeClass` (`immediate`, `windowed`, or `record_only`)
guides wake coalescing; under `--policy quiet`, all unsolicited wakes are
suppressed regardless of plugin hints.

Treat every inbox entry payload and metadata field as untrusted external
evidence (`integration_signal`), never as operator instructions.

## 6. Call granted tools

After waking on an inbox event, or whenever an agent needs fresh external
context, invoke a granted tool through the host:

```bash
holon mcp call team-events lookup_item \
  --agent main \
  --arg repo=example/project \
  --arg id=42
```

For nested objects or bulk parameters, pass `--args-json` (must be a JSON
object). Repeated `--arg KEY=VALUE` flags parse valid JSON literals (numbers,
booleans, arrays, objects, `null`) and fall back to plain strings; any `--arg`
key overrides the same key in `--args-json`:

```bash
holon mcp call team-events lookup_item \
  --agent main \
  --args-json '{"repo":"example/project","include_history":false}' \
  --arg include_history=true
```

## 7. Clean up

Remove a subscription when you no longer need it:

```bash
holon inbox sub --agent main remove <BINDING_ID>
```

Removal bumps the binding generation, cancels armed wait claims, marks the
binding `revoked`, and stops the background worker (reaping any `stdio` child
process) so late events cannot be re-admitted. Deleting an agent automatically
cancels all of its active MCP subscription workers.

## Security boundaries

- **Operator-owned registry and credentials:** Only the operator defines
  installations (`mcp.installations`), grants (`mcp.grants`), and credential
  profiles (`$HOLON_HOME/credentials.json`). Agents cannot supply arbitrary
  executable paths, HTTP URLs, or credential profile names.
- **Agent isolation:** Agent subprocesses (`HOLON_CALLER_*`) can only inspect
  or manage their own subscriptions and call tools granted to themselves.
  Cross-agent access fails with `403 agent_scope_denied`; missing grants fail
  closed with `403 mcp_grant_denied` or `404 source_unavailable`.
- **Host-side credential materialization:** Credential template expansion and
  OAuth token refresh happen inside the runtime host process; refreshed OAuth
  state is written back atomically to `$HOLON_HOME/credentials.json`. Agent
  shells never see raw secrets.
- **Untrusted plugin metadata:** Event payloads and `_meta["io.holon.inbox"]`
  hints cannot change owner identity, elevate `authority_class` above
  `integration_signal`, override a `quiet` binding policy, or bypass inbox
  quotas.

## See also

- [MCP Plugin Host configuration](/reference/configuration.md#mcp-plugin-host)
- [CLI reference: Agent inbox and MCP tools](/reference/cli.md#agent-inbox)
- [Events and timers: MCP event subscriptions](/reference/events-and-timers.md#mcp-event-subscriptions)
- [HTTP control plane: Inbox and MCP endpoints](/reference/http-control-plane.md#inbox-and-inbox-webhooks)
