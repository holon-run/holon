---
title: "Connect HTTP APIs as agent tools"
summary: "Register an OpenAPI, GraphQL, or JSON-RPC service as a connector, bind its operations to an agent, and call them without exposing credentials."
order: 109
---

# Connect HTTP APIs as agent tools

This guide shows how an operator registers an OpenAPI, GraphQL, or JSON-RPC
service in Holon, syncs its schema, binds operations to an agent, and calls
them through the runtime host.

You can also create OpenAPI, GraphQL, and JSON-RPC connectors and manage their
bindings in the Web GUI under **Settings → Models & Capabilities → Connectors**
(see [Web GUI Settings](use-web-gui.md#settings)). The CLI steps below remain
useful for headless or scripted environments.

## When to use this

Use a schema-based HTTP connector when an external API already provides an
OpenAPI specification, a GraphQL endpoint with introspection, or an OpenRPC
document:

- Holon turns schema operations into callable tools on the runtime host without
  a separate MCP server wrapper.
- Credentials stay in `$HOLON_HOME/credentials.json` on the host instead of
  agent shell environments.
- Per-agent bindings in `$HOLON_HOME/config.json` control which operations each
  agent can call.

HTTP connectors provide on-demand tools only. For inbound event subscriptions
into an agent inbox, use an MCP connector
([Connect MCP event sources and tools](/guides/connect-mcp-event-sources.md)).

## Official connector catalog

For supported services, you can install a declarative connector package instead
of typing a manual `--openapi` URL. The official catalog is published at
`https://holon.run/connectors/` with a searchable directory page, a detail page
for each service, and a versioned index at `/connectors/index.json` that
records each file's size and SHA-256 digest.

Each HTTP connector package contains immutable declarative data
(`connector.yaml`, `README.md`, an optional icon, and for OpenAPI 3 or JSON-RPC
a single self-contained `openapi.yaml` or `openrpc.json` schema document), with
no executable code or credentials. The single `schema: 1` catalog supports
OpenAPI 3, GraphQL, JSON-RPC, MCP stdio, and Remote MCP (`streamable_http`)
packages (see
[Official MCP connector packages](/guides/connect-mcp-event-sources.md#official-mcp-connector-packages)).
Released versions are never overwritten; fixes ship as a new version. See
`connectors/README.md` in the repository for the manifest format and validation
rules.

- **GraphQL packages** (`protocol: graphql`, capabilities `http`, `graphql`)
  discover `query/<field>` and `mutation/<field>` tools via runtime
  introspection against the locked `baseUrl` (enforcing structured variable
  rules) and support `none` or `bearer` authentication. When `bearer` auth is
  configured, runtime introspection may send the bound bearer credential to the
  locked endpoint (surfaced in CLI and Web GUI).
- **JSON-RPC packages** (`protocol: jsonrpc`, capabilities `http`, `jsonrpc`)
  bundle a verified self-contained `openrpc.json` document inside the version
  directory, pinned by SHA-256 digest in `package-lock.json`, and support
  `none` or `bearer` authentication. Discovery and invocation use only the
  verified local file—never remote fetching or fallback.
- **Dynamic vs. static version switches:** OpenAPI 3 and JSON-RPC switches diff
  static operations/methods and require `--allow-operation` confirmation for
  newly covered items. GraphQL and Remote MCP switches mark `tools_unknown: true`
  (never treating dynamic toolsets as unchanged) and require explicit
  `--confirm-binding <AGENT_ID>` confirmation for every affected bound agent.
  Switching versions or rotating a referenced credential evicts pooled sessions
  and local discovery caches.

Install a package, register an instance from it, and bind operations:

```bash
holon config connector catalog
holon config connector install billing --version 1.0.0
holon config connector add billing-api --package billing@1.0.0 --credential billing-prod
holon config connector bind --agent main --connector billing-api --tool listInvoices
```

- Installing a package grants no permissions: registering the instance,
  configuring its credential profile, and binding an agent are three separate
  steps.
- Switch versions with `holon config connector upgrade billing-api --to 2.0.0`
  (omit `--confirm` first to review the diff and required confirmations) and
  `holon config connector rollback billing-api --to 1.0.0 --confirm`. Version
  switch previews compare the current and target URLs and header mappings.
  Target or header-mapping changes alone do not require extra confirmation or
  replacing the instance's credential profile (`--confirm-target` and
  `--confirm-auth` remain available as optional assertions). New operations an
  existing binding would cover still require `--allow-operation` confirmation.
  If the new version requires credentials and the instance has no compatible
  profile, pass `--credential <PROFILE>` when committing. Confirming a switch
  to a `none` version clears the credential reference on the instance without
  deleting the shared profile.
- `holon config connector uninstall billing --version 1.0.0` succeeds only when
  no connector instance references that version, and never deletes credential
  profiles.
- An instance explicitly references a host credential profile ID, and one
  profile ID can be reused across different HTTP package targets:
  - `bearer` packages require a `bearer_token` profile containing only a token
    (no username/password, OAuth credentials, extra fields, custom headers, or
    HTTP binding); `none` packages cannot reference a credential profile.
  - For `basic` or `headers` packages, create an `api_key` profile offline by
    piping the requested credential values as JSON into
    `holon config credentials --offline set <PROFILE> --kind api_key --package <ID>@<VERSION> --fields-json-stdin`.
    Holon validates the values against the installed package and stores only
    the values, with no terminal confirmation prompt. The verified package
    declaration determines the request target and header mapping, and multiple
    instances can reference the same profile ID across targets.
  - Holon validates the referenced profile against the installed package when
    saving an instance or binding an agent, when committing an `upgrade` or
    `rollback`, and when reading credentials at runtime, and rejects any
    profile that does not match.
- Before reusing a local package or switching versions, Holon re-verifies the
  installed files against its recorded digests. Missing, modified, or
  undeclared extra files fail immediately; reinstall that version to restore
  it.

For all package commands and confirmation flags, see
[CLI reference: Connector packages](/reference/cli.md#connector-packages).

## Prerequisites

- A running Holon runtime (`holon daemon status` reports ready) and an active
  target agent (for example `main`).
- A reachable OpenAPI, GraphQL, or JSON-RPC endpoint.
- For authenticated APIs, a credential profile in `$HOLON_HOME/credentials.json`
  (press `Ctrl+D` after pasting the token):

  ```bash
  holon config credentials set --kind bearer_token --stdin billing-api
  ```

  HTTP connectors work with standard profiles such as bearer tokens and basic
  auth. A manual OpenAPI or JSON-RPC connector whose credential profile uses
  custom `headers` uses a legacy `http_binding` profile. Create it offline with
  `holon config credentials --offline set <PROFILE> --kind api_key --fields-json-stdin`,
  piping JSON from a trusted secret manager with `http_binding.target` (an
  informational connector URL: HTTPS or loopback HTTP), `http_binding.auth`
  (the complete `headers` declaration), and `fields` (the sensitive field
  values). Confirm the displayed target and header mapping on the controlling
  terminal, or pass `--confirm-binding` in non-interactive runs; see
  [CLI reference: Credential setup](/reference/cli.md#credential-setup). The
  stored target does not restrict reusing that profile across HTTP targets,
  while `http_binding` profiles remain incompatible with non-HTTP consumers
  (model providers, OAuth refresh, and MCP connectors). Unbound custom header
  template profiles are still rejected.

## 1. Register a connector

Manage all connectors locally as the operator with `holon config connector`
(`holon config mcp` is an alias). Instances and bindings are stored in
`$HOLON_HOME/config.json` under `connectors.instances` and
`connectors.bindings`.

### OpenAPI

```bash
holon config connector add billing \
  --openapi https://api.example.com \
  --schema-url https://api.example.com/openapi.json \
  --header X-Api-Version=2026-01 \
  --credential billing-api \
  --description "Billing REST API"
```

`--schema-url` accepts an `http://` or `https://` URL, an absolute file path,
or a `file://` URL; omitting it uses the adapter's default location. Repeat
`--header KEY=VALUE` only for non-sensitive static headers. Reserved headers
such as `Authorization` and `Host` are rejected; use `--credential` for auth.

### GraphQL

```bash
holon config connector add catalog \
  --graphql https://api.example.com/graphql \
  --credential billing-api
```

Holon discovers `query/<field>` and `mutation/<field>` tools via introspection.
GraphQL connectors reject `--schema-url`.

### JSON-RPC

```bash
holon config connector add ledger \
  --jsonrpc https://rpc.example.com/jsonrpc \
  --schema-url /etc/holon/schemas/ledger-openrpc.json \
  --credential billing-api
```

Pass an OpenRPC document to `--schema-url` as an `http://` or `https://` URL,
an absolute file path, or a `file://` URL.

Pass `--disabled` on `add` to save an instance without enabling it. HTTP
connectors reject MCP-only flags (`--env`, `--idle-ttl-secs`,
`--session-scope`, and `--exclusive-key`).

## 2. Sync and inspect schemas

For HTTP connectors, `holon config connector add` only writes the
configuration; it does not contact the endpoint. Run `sync` to discover
operations and build the local catalog:

```bash
holon config connector sync billing
# Or sync all enabled instances:
holon config connector sync
```

`sync <ID>` fails if that instance is disabled; `sync` without an ID skips
disabled instances. MCP transports sync automatically when added.

Sync writes the materialized cache under `$HOLON_HOME/connectors/<ID>/`
(`manifest.json`, `index.md`, `tools/`, and related files) and prints the full
JSON result rows. Failed targets report `synced: false` with a secret-free
`error: { code, message }` object; if any target fails, `holon config connector
sync` exits non-zero while keeping the saved configuration and any successful
catalogs refreshed during a bulk sync (syncing zero enabled targets still exits
`0`).

Remote OpenAPI and OpenRPC schema documents must be fetched anonymously: even
when `--credential` is configured, Holon does not send credentials to fetch the
schema. Holon rejects an OpenAPI 2.0 or OpenRPC document whose declared server
origin (scheme, host, and port) differs from the connector URL; OpenAPI 3
operations always use the configured connector URL. The fetched document is
cached locally and reused.

## 3. Bind operations to an agent

Registering a connector does not expose it to any agent. Bind operations to an
agent with `holon config connector bind`:

```bash
holon config connector bind --agent main --connector billing \
  --tool get:/echo \
  --tool post:/items/{item}
```

- Repeat `--tool` to expose specific operations. Pass `--tool '*'` (quoted in
  your shell) to expose all tools; omitting `--tool` also exposes all tools.
- Repeated `bind` calls merge by `(agent, connector)`.
- HTTP connectors have no events and reject `--event` and `--delivery` (event
  subscriptions apply only to MCP connectors).

Remove a binding with `holon config connector unbind --agent main --connector
billing`. Pass `--tool` to remove selected tools. `unbind` refuses to remove
access that a broader binding still covers; narrow that binding first.

## 4. Call operations

Call bound operations through the runtime host with `holon connector call`
(`holon mcp` is an alias for `holon connector`):

```bash
holon connector call billing post:/items/{item} \
  --agent main \
  --arg item=42 \
  --arg quantity=3
```

Tool names and parameter handling depend on the transport:

- **OpenAPI:** `<method>:<path>` (for example `get:/echo` or
  `post:/items/{item}`). Path, query, and body parameters are merged by name.
  Operations declaring file or binary inputs are not supported.
- **GraphQL:** `query/<field>` or `mutation/<field>`, accepting structured
  variables.
- **JSON-RPC:** the OpenRPC method name.

Pass structured inputs as a JSON object with `--args-json`, or read one from
stdin with `--args-stdin` (`--args-stdin` is mutually exclusive with `--arg`
and `--args-json`):

```bash
holon connector call catalog query/order \
  --agent main \
  --args-json '{"id":"ord_123","includeLines":true}'

printf '{"account":"acct_9","limit":10}\n' | \
  holon connector call ledger listEntries --agent main --args-stdin
```

**Beta** (since `v0.66.0-beta.20270101`): `holon connector call` now waits for the
connector’s `request_timeout_ms` instead of timing out after 10 seconds
without a response. Pass
`--timeout <DURATION>` (for example `500ms`, `30s`, or `2m`) to cap the client
wait for one call. Failures before the request is sent report
`control_request_not_sent`. If a client timeout, EOF, or connection error
occurs after the request is sent, the in-flight request is cancelled on
disconnect and the command reports `connector_call_result_unknown`; check
upstream state before retrying.

Calling an unbound connector or tool returns `403 mcp_grant_denied` without
sending an upstream request. GraphQL failures return a sanitized
`502 mcp_transport_error` without exposing upstream error details.

## 5. Manage and remove

Inspect configured instances and bindings:

```bash
holon config connector list
holon config connector show billing
```

`list` returns `{instances: [...]}`. `show <ID>` returns `{instance, bindings}`,
where each binding includes `agent_id`, `tools`, and `events`.

Toggle or delete a connector:

```bash
holon config connector disable billing
holon config connector enable billing
holon config connector remove billing
```

`remove` deletes the instance, its bindings, and its cache under
`$HOLON_HOME/connectors/<ID>/` (and cleans up any legacy
`$HOLON_HOME/mcp/<ID>/` directory).

## Security boundaries

- **Daemon control:** `holon config connector` forwards to the running daemon.
  Shared definition changes require trusted management access; per-agent
  bindings use ordinary control-plane admission.
- **Fail-closed bindings:** Unbound calls fail with `403 mcp_grant_denied`
  before any upstream HTTP request is sent.
- **Host-side credentials:** Profiles from `$HOLON_HOME/credentials.json` are
  applied on the host without exposing secrets to agent shells. For HTTP
  package instances, the verified package declaration determines the request
  target and header mapping, and a compatible profile ID can be reused across
  targets. For manual HTTP connectors, unbound custom header template profiles
  are rejected; legacy `http_binding` profiles require confirmation when
  created, do not restrict reuse across HTTP targets, and remain incompatible
  with non-HTTP consumers (MCP connectors, model providers, OAuth refresh, and
  web providers). GraphQL connectors do not support custom header credential
  groups.
- **Anonymous, same-origin schema fetches:** Remote OpenAPI and OpenRPC schemas
  are fetched without credentials and must match the connector URL's scheme,
  host, and port; Holon uses the validated local snapshot thereafter.
- **Sanitized GraphQL errors:** Upstream GraphQL errors are returned as
  `502 mcp_transport_error` without leaking upstream details.

## See also

- [Connect MCP event sources and tools](/guides/connect-mcp-event-sources.md)
- [Configuration reference: Connectors](/reference/configuration.md#mcp-plugin-host)
- [CLI reference: Connector tools](/reference/cli.md#connector-tools)
