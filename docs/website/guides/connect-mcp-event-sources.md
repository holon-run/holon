---
title: "Connect MCP event sources and tools"
summary: "Register an MCP connector, bind an agent with scoped access, stream or poll its events into the inbox, and call bound tools without exposing credentials."
order: 108
---

# Connect MCP event sources and tools

This guide shows how an operator registers an MCP server as a connector
instance in Holon, binds an agent with scoped access, subscribes to inbound
events into the agent's inbox, and calls bound tools through the runtime host.

If your service doesn't have an MCP server yet, [build an AgentInbox plugin](develop-agentinbox-plugin.md).

You can also install official MCP packages from the **Official catalog**,
create manual connectors, approve launch, sync catalogs, and manage bindings in
the Web GUI under **Settings → Models & Capabilities → Connectors** (see
[Web GUI Settings](use-web-gui.md#settings)). The CLI steps below remain useful
for headless or scripted environments and for OAuth credential setup.

## When to use this

Use Holon's built-in MCP host when you want one operator-managed configuration
for external event sources and tools:

- Inbound events from MCP servers land in the target agent's durable inbox
  ledger without running an extra webhook bridge or waking the agent on every
  poll cycle.
- On-demand tool calls are proxied by the runtime host so agents can fetch
  context or send replies without holding raw API tokens or OAuth credentials
  in their shell environment.
- Access uses a two-layer model under `$HOLON_HOME/config.json`: canonical
  `connectors.access` grants connector-wide access per `(agent, connector)` to
  all tools and events declared by a connector instance, while event
  subscriptions (`holon inbox sub`, `holon inbox follow`, and
  `holon inbox follow-pr`) are managed separately and decide which events
  actually feed an agent's inbox. Connector access alone does not start event
  delivery. Event `allowed_arguments` values are advisory metadata, not an
  authorization check.

Holon does not bundle connector plugins inside the runtime binary; official MCP
stdio packages are published in the connector catalog at
`https://holon.run/connectors/`. Event names, delivery modes, and tool names
come from the MCP server you connect. Only MCP transports (`stdio` and
`streamable_http`) support inbox event subscriptions; OpenAPI, GraphQL, and
JSON-RPC connectors provide tools only—see
[Connect HTTP APIs as agent tools](/guides/connect-http-connectors.md) for those.

## Official MCP connector packages

The official catalog at `https://holon.run/connectors/` publishes six MCP
stdio packages (GitHub, Telegram, and Feishu at version `0.3.0`, Email at
`0.2.0`, and WeCom and Gitea at `0.1.0`), the hosted Remote MCP package
`membase-mcp` at version `0.1.1`,
and OpenAPI packages (such as `billing`):

- `agentinbox-github-mcp` (GitHub MCP)
- `agentinbox-email-mcp` (Email MCP)
- `agentinbox-telegram-mcp` (Telegram Bot MCP)
- `agentinbox-feishu-mcp` (Feishu / Lark MCP)
- `agentinbox-wecom-mcp` (WeCom AI Bot MCP)
- `agentinbox-gitea-mcp` (Gitea MCP)
- `membase-mcp` (**Beta**, since `v0.66.0-beta.20270101`; Membase hosted MCP, streamable HTTP with OAuth)

The same catalog powers the CLI (`holon config connector catalog`), Web GUI
(**Official catalog**), and HTTP API (`GET /api/control/connector-packages/catalog`).
Each MCP stdio package declares a literal `command` and `args` (for example
`npx -y @holon-run/agentinbox-plugin-github@0.3.0`), typed `config` fields
mapped to child-process `env` names, declared `credentials` slots mapped to
`env` names, and required `permissions`.

Install, register, review, approve launch, sync, and bind an official MCP
package:

```bash
holon config connector catalog
holon config connector install agentinbox-github-mcp --version 0.3.0
holon config credentials set --kind bearer_token --stdin github-token
holon config connector add github \
  --package agentinbox-github-mcp@0.3.0 \
  --credential github-token
holon config connector show github
holon config connector approve-launch github
holon config connector sync github
holon config connector bind --agent main --connector github --tool <TOOL_NAME>
```

- **Install without launching:** `holon config connector install <id> [--version <ver>]`
  verifies and stores a pinned version under
  `$HOLON_HOME/connector-packages/official/<id>/<version>/`. Nothing runs and
  no access is granted.
- **Register without launching:** `holon config connector add <connector_id> --package <id>@<ver> [--config KEY=VALUE] [--credential <profile>]`
  stores the instance with launch approval off (`allow_launch` starts `false`)
  and never starts the command. `--env` and HTTP-bound or OAuth credential
  profiles are rejected; use a profile stored in Holon credentials (for example
  a single-slot `bearer_token` profile when the package has one credential
  slot, or a named-fields profile for multiple slots). Re-running `add` for an
  existing MCP package instance resets launch approval to off and evicts active
  sessions and subscription workers until launch is approved again.
- **Review and approve launch:** `holon config connector show <connector_id>`
  prints the secret-free launch preview: package source, exact command,
  itemized args, config and credential env mappings, permissions, and the
  local-execution warning. `holon config connector approve-launch <connector_id>`
  verifies the installed package, command/args, required typed config, and
  compatible credential profile without spawning a subprocess. Pass `--revoke`
  to clear approval and evict active pooled sessions and subscription workers.
- **Clean declared environment:** MCP stdio package instances launch with a
  clean environment: a minimal platform base (`HOME`, `PATH`, `SHELL`, `TERM`,
  `USER`, and similar command-resolution variables), the connector's managed
  temp directory, and the declared config and credential env mappings. Holon
  never reads same-named parent shell variables, so a missing required
  credential or config value fails closed even when the parent shell sets a
  variable with that name. Manual `stdio` connectors keep inherited shell
  behavior.
- **Upgrade, rollback, and uninstall:** `holon config connector upgrade <connector_id> --to <ver>`
  (or `--latest`) and `holon config connector rollback <connector_id> --to <ver>`
  preview diffs first (command/args, permissions, credential mappings, and
  config). Commit with `--confirm` and any required confirmation flags
  (`--confirm-command <COMMAND>`, `--confirm-arg <ARG>` repeated in exact order,
  `--confirm-permission <PERMISSION>`, `--confirm-credentials`,
  `--confirm-binding <AGENT_ID>` when bound agents exist) plus optional
  `--config KEY=VALUE`. A switch that changes command, args, config, credential
  mapping or profile, or permissions resets launch approval; approve launch
  again before syncing. `uninstall` stays blocked while any instance references
  that version and never deletes credential profiles.

- **Remote MCP packages (`transport: streamable_http`):** The catalog schema
  also supports Remote MCP packages (`protocol: mcp`, `transport: streamable_http`,
  `baseUrl`, `auth: none | bearer | oauth`, `permissions: [tools]`, exact
  capabilities `mcp` and `mcp-streamable-http`). Unlike MCP stdio packages,
  Remote MCP packages never declare `command`, `args`, `config`, or
  `credentials` slots, never spawn a local process, and do not use
  `allow_launch` / `approve-launch`. `bearer` auth binds a token-only
  `bearer_token` profile and preserves MCP's rejection of HTTP-bound
  (`http_binding`) profiles. `oauth` auth binds a host-managed OAuth profile
  (created with `holon config credentials oauth login|start|complete`); the
  host sends its access token as `Authorization: Bearer` and refreshes it
  before expiry. Event subscriptions are
  excluded for Remote MCP v1 packages (`permissions: [tools]` only). Switching
  versions marks `tools_unknown: true`, requires `--confirm-binding <AGENT_ID>`
  for every bound agent, and evicts pooled sessions and discovery caches.

For all package commands and confirmation flags, see
[CLI reference: Connector packages](/reference/cli.md#connector-packages).

## Prerequisites

- A running Holon runtime (`holon daemon status` reports ready) and an active
  target agent (for example `main`).
- An MCP server reachable over either `streamable_http` (an `http://` or
  `https://` endpoint) or `stdio` (a local executable).
  - Event subscriptions require the server to advertise the
    `io.modelcontextprotocol/events` extension.
  - On-demand tool calls require standard MCP tools (`tools/list` and
    `tools/call`).
- If the server requires authentication, configure a credential profile in
  `$HOLON_HOME/credentials.json` before registering the instance. The Web GUI
  can also create an OAuth profile during `oauth` package configuration with
  Device Code or Authorization Code + PKCE (**Beta**, since `v0.66.0-beta.20270101`); see Remote MCP OAuth in the Web
  GUI below:
  - **Bearer token (simplest path):** read the token from stdin and press
    `Ctrl+D`:

    ```bash
    holon config credentials set --kind bearer_token --stdin team-events
    ```

  - **Import a GitHub CLI token:** if `gh` is already authenticated for the
    target host, explicitly import its token as a bearer token (pass
    `--hostname` for GitHub Enterprise):

    ```bash
    holon config credentials import github-mcp --from gh
    ```

  - **Remote MCP OAuth (desktop loopback):** Holon discovers OAuth
    protected-resource and authorization-server metadata from `--endpoint` and
    dynamically registers a client when supported. By default,
    `authorization_code` opens a temporary `127.0.0.1` loopback listener,
    prints the authorization URL, and attempts to open a browser (pass
    `--redirect-uri` to paste the callback URL manually instead, or use
    `--flow device_code` / `--flow client_credentials`; pass `--client-id` and
    `--client-secret-stdin` for an existing client registration, or
    `--registration-redirect-uri` when device-code dynamic registration needs
    a registration-only redirect URI):

    ```bash
    holon config credentials oauth login team-events \
      --endpoint https://mcp.example.com/mcp
    ```

  - **Remote MCP OAuth (headless PKCE):** start a one-time login session
    (expires after 15 minutes), open the printed `authorization_url` in a
    browser, and finish with `oauth complete` (omit `--authorization-response`
    to read it from stdin; prefer the full callback URL over a bare code so
    `state` and issuer validation still run):

    ```bash
    holon config credentials oauth start team-events \
      --endpoint https://mcp.example.com/mcp \
      --redirect-uri https://app.example.com/oauth/callback

    holon config credentials oauth complete team-events \
      --session-id <SESSION_ID> \
      --authorization-response '<CALLBACK_URL>'
    ```

  - **Remote MCP OAuth in the Web GUI:** when you add an `oauth` connector
    package, including a Remote MCP package, from the Web GUI catalog, the
    configuration dialog can create and select the OAuth profile in two ways:
    - **Device Code:** used automatically when the server advertises
      `device_authorization_endpoint` (or a verified official package declares
      a matching `auth.deviceCode` fallback).
    - **Authorization Code + PKCE (headless paste-callback flow)**
      (**Beta**, since `v0.66.0-beta.20270101`): used when Device Code is
      unavailable and the authorization server supports Authorization Code +
      PKCE (`S256`) with public dynamic client registration (such as
      `membase-mcp`). For remote Web GUI sessions, the
      Holon host derives a fixed redirect URI exclusively from its
      deployer-configured non-loopback HTTPS `HOLON_CALLBACK_BASE_URL` plus
      `/oauth/callback` (browser `Host`/`Origin`, GUI requests, and package
      manifests cannot alter it); pre-register `<HOLON_CALLBACK_BASE_URL>/oauth/callback`
      with the OAuth provider if required. After opening the authorization URL
      in your browser and approving access, paste the full redirected callback
      URL (or raw authorization code) into the dialog to complete the
      single-use 15-minute PKCE session. When `callback_base_url` is
      loopback-only or non-HTTPS, the GUI reports the reason and guides you to
      configure an HTTPS `HOLON_CALLBACK_BASE_URL` or run `holon config
      credentials oauth login` directly on the Holon host.
    You can still select an existing host OAuth profile at any time.

  - **Manage OAuth credentials:** force a refresh when a refresh token is
    stored with `holon config credentials oauth refresh <PROFILE>`, or remove
    the local profile and any pending login sessions with
    `holon config credentials oauth logout <PROFILE>` (this does not revoke
    consent at the provider).

For username/password, custom headers, or other credential kinds, see
[Connector configuration](/reference/configuration.md#mcp-plugin-host).

## 1. Register a connector instance

Register connector instances with `holon config connector`
(`holon config mcp` is an alias). These commands require a running daemon.
Shared connector registration requires trusted management access. For a manual
MCP server, pass either `--http` or `--stdio`, not both (or use `--package` for
an installed official MCP package as shown above).

For a remote server using `streamable_http`:

```bash
holon config connector add team-events \
  --http https://mcp.example.com/mcp \
  --description "Team issue and event feed" \
  --credential team-events \
  --min-poll-interval-ms 2000
```

For a local plugin binary using `stdio` (`--arg` and `--env` require
`--stdio`):

```bash
holon config connector add local-events \
  --stdio /usr/local/bin/example-mcp-server \
  --arg --stdio \
  --description "Local event plugin" \
  --credential team-events \
  --env 'SERVICE_TOKEN={{secret}}'
```

Re-running `holon config connector add` for an existing connector ID replaces
the stored definition (transport, arguments, environment templates, credential
profile, description, and timeouts) while keeping its current `enabled` state
and existing bindings. Re-specify every optional flag you still want. For an
MCP package instance, re-running `add` also resets launch approval to off and
evicts active sessions and subscription workers until launch is approved again.

Inspect registered connector instances with:

```bash
holon config connector list
holon config connector show team-events
```

`holon config connector list` returns `{instances: [...]}` where each instance
summary includes `connector_id`, `enabled`, `description`, `transport`,
`credential_profile`, `env_keys`, and timeouts without printing credential
material, arguments, or environment values. `holon config connector show <ID>`
returns `{instance, bindings}`, pairing that instance summary with its binding
rows (`agent_id`, `tools`, and `events[{event_name, allowed_argument_keys, allowed_delivery}]`).

Key differences between the two transports:

- `streamable_http` connects over HTTP/HTTPS (`url` must not contain embedded
  credentials or a `#fragment`) and derives HTTP authentication directly from
  `credential_profile` (bearer token, username/password, custom rendered
  headers, or OAuth state).
- `stdio` launches `program` directly with `args` (never through a shell) and
  injects `env` into the child process only after expanding placeholders such
  as `{{secret}}`, `{{username}}`, `{{password}}`, `{{access_token}}`,
  `{{refresh_token}}`, or custom `{{field}}` entries inside the host process.

When authoring a `stdio` connector, use your language's standard temporary
directory API (such as Node.js `os.tmpdir()` or Python `tempfile`) instead of
defining a connector-specific environment variable. Holon creates a managed
directory under `$HOLON_HOME/tmp/connectors/<connector-id>/` before launching
the connector and sets `TMPDIR` (`TMPDIR`, `TMP`, and `TEMP` on Windows). Each
explicit connector `env` entry takes precedence over its corresponding default.
The directories are private (`0700`) on Unix. Holon rejects symbolic links
and, on Windows, other reparse points such as directory junctions anywhere
from `$HOLON_HOME/tmp` through the connector's managed directory.
Files survive sync and upgrades;
removing the connector deletes only its managed temp directory, not an
explicitly configured external directory. Holon does not automatically prune
these files.

If you want pooled tool sessions instead of ephemeral connect-call-close tool
calls, pass `--idle-ttl-secs`, `--session-scope`, and `--exclusive-key` to
`holon config connector add`, or configure them under `connectors.instances`
in `$HOLON_HOME/config.json`:

```json
{
  "connectors": {
    "instances": {
      "team-events": {
        "enabled": true,
        "transport": "streamable_http",
        "url": "https://mcp.example.com/mcp",
        "credential_profile": "team-events",
        "min_poll_interval_ms": 2000,
        "idle_ttl_secs": 300,
        "session_scope": "per_agent",
        "exclusive_keys": ["workspace:team-events"]
      }
    }
  }
}
```

- `idle_ttl_secs` defaults to `0` (ephemeral tool calls). A positive value
  routes tool calls through a pooled MCP session kept alive for that many
  seconds after the last use.
- `session_scope` is `per_agent` (default) or `shared`.
- `exclusive_keys` is an optional list of conflict keys; when another pooled
  session holds an overlapping key, it is evicted before connecting.

Replace the placeholder connector ID, URL, program path, event name, and tool
name with values from your actual MCP server.

### Automatic Replayable Source Stream coalescing

You do not need to configure a polling scope flag. For verified GitHub MCP
sources (official Registry MCP packages or audited `agentinbox-github-mcp` /
`@holon-run/agentinbox-plugin-github` launches whose event descriptors declare
contract v1 `mode: "replayable"` and `recovery: "cursor_replay"`), Holon
automatically schedules `github.repo.events`, `github.repo.ci_runs`,
`github.pr.activity`, and `github.pr.checks_settled` through a daemon-local
Replayable Source Stream. Subscriptions on the same connector instance,
effective config, credential version, authorization boundary, event, and
canonical upstream arguments share one upstream fetch per matching cursor—even
when they use different local `receive`/`wake` filters or different tool
`session_scope` values. Each binding keeps its own checkpoint, authorization,
dedup, delivery, ACK, and wake state. Unverified or third-party sources stay
isolated per binding, and streaming subscriptions are unaffected.

Legacy configs that set `"poll_scope": "shared"` behave identically to omitting
the field and drop `poll_scope` when saved. Legacy configs with explicit
`"poll_scope": "per_agent"` remain isolated across edits and restarts; remove
`"poll_scope"` from `$HOLON_HOME/config.json` when you want to migrate an
existing instance to automatic Stream coalescing.

### Schema materialization

After saving the config transactionally, `holon config connector add` attempts
one schema sync for manual MCP instances (MCP package instances wait until
launch is approved). You can refresh cached schemas at any time with
`config connector sync`:

```bash
holon config connector sync team-events
# Or sync all enabled connector instances:
holon config connector sync
```

- `config connector sync` connects directly (outside the runtime session pool)
  and materializes public tool schemas—and, when the server declares the
  capability, event schemas—under `$HOLON_HOME/connectors/<connector-id>/`
  (`manifest.json`, `index.md`, `tools/`, and `events/`).
- `manifest.json` records `events_state` as `complete` or `not_enumerated`.
- Calling `sync` without an ID refreshes all enabled connector instances;
  naming a disabled instance returns an error.
- For enabled manual `--stdio` connectors, `add` and `enable` validate before
  committing that the configured command exists and is an executable file
  (checking explicit paths directly and bare commands against the daemon's
  `PATH`), failing with `connector_command_unavailable` without modifying config
  when unavailable. Pass `--disabled` on `add` to save a command that will be
  installed later before enabling it.
- During `add`, a best-effort post-commit schema sync failure logs a warning
  without rolling back the saved config. During `config connector sync`, every
  target row is printed as JSON (`synced: false` always includes a secret-free
  `error: { code, message }`), successful bulk targets keep their refreshed
  catalogs, and the CLI exits non-zero whenever any row has `synced: false`
  (syncing zero enabled targets exits `0`).
- Agents with at least one enabled binding and `ExecCommand` available receive
  a prompt catalog pruned to their bound scope instead of adding connector
  schemas to the model tool list. Up to 10 visible tools are inlined; larger
  sets fold into an index reference (pointing at the global `index.md` only
  when the binding exposes all tools and also covers every
  materialized event, and otherwise writing a pruned
  `$AGENT_HOME/.holon/connectors/<connector-id>/index.md` whose links point at
  the global JSON files). When events are not enumerated, bound event names are
  listed with a `holon config connector sync` hint instead of a fabricated
  schema path.

## 2. Grant an agent connector access

Registering a connector instance does not grant any agent access to it. Grant
connector-wide access to a specific agent (or `'*'` for all agents) under
canonical `connectors.access` with `holon config connector bind`:

```bash
holon config connector bind --agent main --connector team-events
```

Holon uses a two-layer model:

1. **Connector access (`connectors.access`)**: whether an agent may use a
   connector instance's declared tools and events. Access alone **never**
   starts event delivery.
2. **Event subscriptions (`holon inbox sub`, `holon inbox follow`, and
   `holon inbox follow-pr`)**: which specific events, arguments, and delivery
   policies actively feed that agent's inbox. Agents create, inspect, update,
   and remove their own subscriptions on demand; ordinary PR creation, reviews,
   WorkItems, or `WaitFor` do not create subscriptions automatically.

Access and legacy migration rules:

- **Connector-wide access:** Once an agent has access to a connector, it can
  call all tools and subscribe to all events declared by that connector.
  Deprecated `--tool`, `--event`, `--allow-arg`, and `--delivery` flags remain
  accepted on `bind` for compatibility only and do not act as runtime admission
  ceilings.
- **Legacy `connectors.bindings` migration:** Existing configs containing
  `connectors.bindings` continue to work: read-time normalizes them
  in memory into connector-wide access (`source=legacy_migrated`) and logs a
  deprecation/migration warning once. The next connector config write — or an
  explicit `holon config connector normalize` — atomically persists canonical
  `connectors.access` while keeping legacy `bindings` on disk for rollback
  diagnostics. Once `connectors.access` is present (even if empty), it is the
  sole runtime admission source.
- **Quoting wildcards:** quote `'*'` in your shell so it is not expanded to
  local filenames. Use `--agent '*'` only for intentional runtime-wide access.
  Revoking a direct entry with `holon config connector unbind` fails if
  wildcard (`'*'`) access still covers that agent.

The host reads `$HOLON_HOME/config.json` on each new connector operation, so
access changes take effect immediately. Revoking connector access rejects new
tool calls and stops existing subscriptions on that connector
(`authorization_revoked`).

## 3. Verify connector access and subscriptions

Inspect the configured instance and access rows from the operator side, then
confirm what the running runtime exposes to the agent (alongside active inbox
subscriptions):

```bash
holon config connector show team-events
holon connector list --agent main
holon inbox status --agent main
holon connector tools team-events --agent main
```

`holon config connector show` returns `{instance, bindings}` with each access
row's `source` (`canonical` or `legacy_migrated`) and `access_scope`.
`holon connector list` returns accessible connectors without exposing raw URLs
or credentials. `holon inbox status` aggregates inbox watermarks, available
connector access, and active subscriptions in one view.

## 4. Subscribe to events

Open an MCP event subscription feeding the agent's inbox (supported for MCP
connectors only).

Connectors can publish follow templates for common subscription patterns. List
a connector's templates, preview an expansion, and apply it on that connector:

```bash
holon inbox follow team-events --list --agent main
holon inbox follow team-events <TEMPLATE> <TARGET> --dry-run --agent main
holon inbox follow team-events <TEMPLATE> <TARGET> --agent main
```

`--list` calls the connector's read-only `follow_list` tool and prints its
template catalog. Expanding a template calls `follow_expand` and validates the
returned plan of 1–16 same-connector subscriptions, including event access for
every feed. Applying the plan reuses compatible active subscriptions, resumes
matching paused or degraded ones, and creates missing ones; `--dry-run` reports
the planned `create`, `resume`, or `reuse` actions without changing anything.
Validation and conflict checks fail before any change, and a partial failure
rolls back only subscriptions created by that call. Template names and target
syntax are defined by the connector.

For a single GitHub PR, the high-level `holon inbox follow-pr` command requires
connector access and creates or reuses only the two narrow per-PR feeds
(`github.pr.activity` and `github.pr.checks_settled`):

```bash
holon inbox follow-pr owner/repo#42 --connector github-work --agent main
```

For general MCP events, pass `--agent <ID>` right after `sub` (before `add`,
`list`, `status`, or `remove`) when running as an operator for a non-default
agent:

```bash
holon inbox sub --agent main add example.events \
  --connector team-events \
  --arg repo=example/project \
  --delivery auto \
  --policy coalesced \
  --quiet-window-ms 5000 \
  --max-hold-ms 30000
```

`sub add` validates connector access and the server's event `EventDescriptor`
and `inputSchema`, opens intake, and returns JSON including `binding_id`,
`delivery_mode`, `status`, `generation`, `start_position`, and `created`. Save
`start_position`: it is captured from the inbox head before intake opens so
subsequent `holon inbox read --after <start_position>` calls do not miss early
events.

If only one enabled, launch-permitted MCP connector is accessible to the agent,
`--connector` (alias `--installation`) can be omitted and verified against the
server's `events/list`. If multiple MCP connectors are accessible, pass
`--connector <ID>` explicitly; omitting it returns `409 ambiguous_source` with
the candidate IDs.

For temporary, task-scoped watches (such as following a single pull request
until it merges or closes), combine `--retire-on-terminal true` (the default)
with `--ttl`:

```bash
holon inbox sub --agent main add example.events \
  --connector team-events \
  --arg repo=example/project \
  --arg pr=42 \
  --retire-on-terminal true \
  --ttl 6h
```

When a terminal event commits (`_meta["io.holon.inbox"].lifecycle.terminal` is
`true`) or the TTL expires, the host stops the worker and transitions the
binding to `paused` while retaining already committed inbox entries.

**Filter retained events and wakes:** Pass `--receive-filter` and/or
`--wake-filter` to `sub add` to narrow which events a subscription retains or
which retained events may trigger an unsolicited wake. Each flag accepts a JSON
object `{"include": {...}, "exclude": {...}}`, and each match object may contain
`group_key` and `event_name` string arrays. Matching is exact, case-sensitive,
and untrimmed: values within a field are ORed, every field present must match
(AND), a specified field matches only when the event carries that metadata,
`{}` matches every event, and an empty array matches nothing. `exclude` takes
precedence, and omitting `include` allows any event not excluded. An omitted
layer has no rule.

```bash
holon inbox sub --agent main add example.events \
  --connector team-events \
  --receive-filter '{"include":{"group_key":["example-release"]},"exclude":{"event_name":["example.preview"]}}' \
  --wake-filter '{"include":{"event_name":["example.completed"]}}'
```

Because `sub add` submits the full filter configuration (ensure semantics),
omitting both `--receive-filter` and `--wake-filter` on a later call clears any
existing rules.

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

To read surrounding entries in the same recorded conversation without
acknowledging them, fetch an anchored context window around a position and check
`scope`, `before`, and `after` in the response to see whether the window
boundaries are reliable:

```bash
holon inbox context --agent main <POSITION>
```

To run a read-only health check on one subscription or all subscriptions on the
agent (pass `--json` for structured output), use `sub doctor`:

```bash
holon inbox sub --agent main doctor <BINDING_ID>
holon inbox sub --agent main doctor --json
```

Servers may include advisory hints under `_meta["io.holon.inbox"]` (`subject`,
`groupKey`, `summary`, `wakeClass`, and `lifecycle.terminal`). Under
`--policy coalesced`, `wakeClass` (`immediate`, `windowed`, or `record_only`)
guides wake coalescing; under `--policy quiet`, all unsolicited wakes are
suppressed regardless of plugin hints.

Treat every inbox entry payload and metadata field as untrusted external
evidence (`integration_signal`), never as operator instructions.

## 6. Call bound tools

After waking on an inbox event, or whenever an agent needs fresh external
context, invoke a bound tool through the host:

```bash
holon connector call team-events lookup_item \
  --agent main \
  --arg repo=example/project \
  --arg id=42
```

For nested objects or bulk parameters, pass `--args-json` (must be a JSON
object). Repeated `--arg KEY=VALUE` flags parse valid JSON literals (numbers,
booleans, arrays, objects, `null`) and fall back to plain strings; any `--arg`
key overrides the same key in `--args-json`:

```bash
holon connector call team-events lookup_item \
  --agent main \
  --args-json '{"repo":"example/project","include_history":false}' \
  --arg include_history=true
```

To pass a JSON object on stdin instead of the command line, use `--args-stdin`.
It reads one JSON object from stdin and is mutually exclusive with `--arg` and
`--args-json`:

```bash
printf '{"repo":"example/project","include_history":true}\n' | \
  holon connector call team-events lookup_item --agent main --args-stdin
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

When a tool returns MCP `image` content blocks, Holon decodes each image to
`$AGENT_HOME/tmp/mcp-<uuid>.<ext>` (`png`, `jpg`, `webp`, or `gif`, falling
back to `.bin` for other MIME types) and replaces the block in the output with
`{ "type": "image", "mime_type": "...", "byte_len": ..., "saved_path": "..." }`.
Text blocks are returned unchanged.

## 7. Clean up

Use the cleanup command that matches how much access you want to remove:

- **Stop one subscription (`inbox sub remove`):** removes an active inbox
  subscription without changing connector bindings or the connector instance:

  ```bash
  holon inbox sub --agent main remove <BINDING_ID>
  ```

  Removal bumps the binding generation, cancels armed wait claims, marks the
  binding `revoked`, and stops the background worker (reaping any `stdio` child
  process) so late events cannot be re-admitted. Deleting an agent
  automatically cancels all of its active MCP subscription workers.

- **Remove part or all of an agent's binding (`config connector unbind`):**
  removes specific tools or events from the exact `(agent, connector)` binding,
  or deletes the whole binding when called with no `--tool`/`--event` flags:

  ```bash
  # Remove specific tools or events:
  holon config connector unbind --agent main --connector team-events --tool lookup_item --event example.events
  # Clear all tools without touching events:
  holon config connector unbind --agent main --connector team-events --tool '*'
  # Remove the entire exact binding:
  holon config connector unbind --agent main --connector team-events
  ```

  If a broader binding still covers an item being removed (for example, a `'*'`
  tool or `'*'` agent binding), `unbind` fails without writing; clear or narrow
  the broader binding first. Affected subscriptions stop and must be added
  again after access is restored.

- **Disable a connector instance (`config connector disable`):** blocks all
  subscriptions and tool calls while keeping the definition and bindings so you
  can re-enable it later (`holon config connector enable` validates the
  definition first):

  ```bash
  holon config connector disable team-events
  ```

- **Remove a connector instance (`config connector remove`):** deletes the
  instance, all of its bindings (reporting `removed_bindings`), and its
  materialized schema cache under `$HOLON_HOME/connectors/<connector-id>/`
  (also cleaning up any legacy `$HOLON_HOME/mcp/<connector-id>/` directory) and
  the managed temp directory under `$HOLON_HOME/tmp/connectors/<connector-id>/`:

  ```bash
  holon config connector remove team-events
  ```

## Security boundaries

- **Operator-owned registry and credentials:** Connector instances
  (`connectors.instances`), bindings (`connectors.bindings`), and credential
  profiles (`$HOLON_HOME/credentials.json`) live under `$HOLON_HOME`. Only
  trusted management requests can register or modify shared definitions,
  including their executable paths, HTTP URLs, and credential profile names.
  Agent bindings use ordinary control-plane admission.
- **Target isolation:** An explicit target selects that agent's subscriptions
  and tool bindings. A caller cannot lend its grants; missing bindings fail
  closed with `403 mcp_grant_denied` or `404 source_unavailable`.
- **Host-side credential materialization:** Credential template expansion and
  OAuth token refresh happen inside the runtime host process; refreshed OAuth
  state is written back atomically to `$HOLON_HOME/credentials.json`. Agent
  shells never see raw secrets.
- **Binding-scoped prompt catalog and schema cache:** The connector catalog
  injected into an agent's prompt is pruned to that agent's enabled bindings,
  and materialized files under `$HOLON_HOME/connectors/<connector-id>/` contain
  only public tool and event schemas, never credentials or secrets.
- **Untrusted plugin metadata:** Event payloads and `_meta["io.holon.inbox"]`
  hints cannot change owner identity, elevate `authority_class` above
  `integration_signal`, override a `quiet` binding policy, or bypass inbox
  quotas.

## See also

- [Connect HTTP APIs as agent tools](/guides/connect-http-connectors.md)
- [Connector configuration](/reference/configuration.md#mcp-plugin-host)
- [CLI reference: Agent inbox and MCP tools](/reference/cli.md#agent-inbox)
- [Events and timers: MCP event subscriptions](/reference/events-and-timers.md#mcp-event-subscriptions)
- [HTTP control plane: Inbox and MCP endpoints](/reference/http-control-plane.md#inbox-and-inbox-webhooks)
