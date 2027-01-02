---
title: "CLI: Connectors, events, and inbox"
summary: CLI commands for connector configuration and packages, runtime events, agent inbox operations, and connector tool calls.
order: 10.4
---

# CLI: Connectors, events, and inbox

CLI commands for connector configuration and packages, runtime events, agent inbox operations, and connector tool calls.

See the [CLI reference](./cli.md) for the command tree.

## Connector configuration

```bash
holon config connector add team-events \
  --http https://mcp.example.com/mcp \
  --credential team-mcp \
  --description "Team event source"
holon config connector sync team-events
holon config connector bind --agent main --connector team-events
holon config connector show team-events
holon config connector disable team-events
holon config connector enable team-events
holon config connector unbind --agent main --connector team-events
holon config connector remove team-events
```

All `config connector` commands (alias `config mcp`) use the running daemon.
Writes fail if the daemon is unreachable; the CLI neither edits local
configuration nor queues the write. See [Connectors in the control-plane
reference](./http-control-plane.md#connectors) for admission rules. Select
one transport on `add`:

- `--stdio <PROGRAM>` or `--http <URL>` for MCP
- `--openapi <BASE_URL>` (with optional `--schema-url` and `--header KEY=VALUE`)
- `--graphql <URL>`
- `--jsonrpc <URL>` (typically with `--schema-url <OPENRPC_DOC>`)

Only MCP transports support events. `--arg` and `--env KEY=TEMPLATE` apply to
`--stdio` only, and session-pooling flags (`--idle-ttl-secs`, `--session-scope`,
`--exclusive-key`) apply to MCP transports only. For enabled manual `--stdio`
connectors, `add` and `enable` verify before committing that `<PROGRAM>` exists
and is an executable file (checking paths directly and bare commands against
the daemon's `PATH`), failing with `connector_command_unavailable` without
saving or flipping `enabled` when unavailable; pass `--disabled` on `add` to
save a connector before installing its command. `add` writes config
transactionally and, for enabled MCP instances, attempts one schema sync into
`$HOLON_HOME/connectors/<connector-id>/` (a sync failure warns without rolling
back the write); re-running `add` replaces the stored definition while keeping
the `enabled` flag and existing bindings. `sync` materializes public schemas
under `$HOLON_HOME/connectors/<connector-id>/` (without an ID, it syncs all
enabled instances), prints every per-connector JSON row—including a secret-free
`error: { code, message }` object whenever `synced` is `false`—and exits
non-zero if any row failed while preserving successful catalogs on bulk sync
(syncing zero enabled targets exits `0`). `remove` deletes the instance, its
bindings, and its schema cache (including legacy `$HOLON_HOME/mcp/` caches). See
[Connect MCP event sources and tools](../guides/connect-mcp-event-sources.md)
and [Connectors](./configuration.md#connectors) for full workflow and
configuration details.

`bind` grants access to the entire connector. The legacy `--tool`, `--event`,
and `--allow-arg` flags do not narrow that access. To limit upstream access,
use a separate instance with a scoped credential. `unbind` revokes the entire
binding and does not accept `--tool`. See [Connectors and access](../concepts/connectors-and-access.md).

## Connector packages

Browse the [official connector catalog](https://holon.run/connectors/) for packages and versions.
`holon config connector catalog` fetches the index without installing or launching anything.

```bash
# Discover packages published in the catalog
holon config connector catalog
holon config connector catalog --id billing

# Download and verify one exact version into the local package store
holon config connector install billing --version 1.0.0
holon config connector install agentinbox-github-mcp --version 0.3.0

# Import a custom OpenAPI 3 document from a file, a paste, or a URL
holon config connector import billing-custom --version 1.0.0 \
  --base-url https://api.billing.example.com --auth bearer \
  --file ./billing-openapi.yaml
curl -s https://partner.example.com/openapi.yaml | \
  holon config connector import billing-custom --version 1.0.0 \
    --base-url https://api.billing.example.com --auth bearer --stdin
holon config connector import billing-custom --version 1.0.0 \
  --base-url https://api.billing.example.com --auth bearer \
  --url 'https://partner.example.com/openapi.yaml'

# Export the secret-free definition files of a custom package for contribution
holon config connector export billing-custom --version 1.0.0 --out ./contrib

# List installed packages (local store only, no network access)
holon config connector installed

# Register an HTTP package instance, then bind it explicitly
holon config connector add billing-api \
  --package billing@1.0.0 \
  --credential billing-prod
holon config connector bind --agent main --connector billing-api

# Register an MCP stdio package instance, review, approve launch, sync, and bind
holon config connector add github \
  --package agentinbox-github-mcp@0.3.0 \
  --credential github-token
holon config connector show github
holon config connector approve-launch github
holon config connector sync github
holon config connector bind --agent main --connector github

# Register an instance from an imported custom package
holon config connector add billing-partner \
  --package billing-custom@1.0.0 --source custom \
  --credential billing-partner

# Review the upgrade diff, then commit it
holon config connector upgrade billing-api --to 2.0.0
holon config connector upgrade billing-api --to 2.0.0 \
  --confirm \
  --allow-operation createInvoice

# Switch back to an installed older version
holon config connector rollback billing-api --to 1.0.0 --confirm

# Remove an installed version once no instance references it
holon config connector uninstall billing --version 1.0.0
```

Connector packages are installed under
`$HOLON_HOME/connector-packages/<source>/<id>/<version>/` with a local
`package-lock.json` that pins the origin, the exact version, and the per-file
digests. Installing a package grants nothing and launches nothing: registering
the instance, configuring its credential profile, and binding an agent are
separate steps. `upgrade` without `--confirm` only stages the target and
returns the diff plus required confirmations. For HTTP packages, target URL
or header-mapping changes alone do not require extra confirmation or replacing
the credential profile (`--confirm-target` and `--confirm-auth` remain optional
assertions); every new operation an existing binding would cover
still requires `--allow-operation`, and `--credential <PROFILE>`
is required only when the target version needs auth and the instance has no
compatible profile. A rejected or failed switch keeps the old version active,
and the old package stays installed so `rollback` can restore it. `uninstall`
is refused while any instance still references that version and never deletes
credential profiles. For HTTP package credentials, `bearer` packages require a
token-only `bearer_token` profile, `none` packages cannot reference a profile,
and `basic` or `headers` packages accept a compatible `api_key` profile
(create one offline with
`holon config credentials --offline set <PROFILE> --kind api_key --package <ID>@<VERSION> --fields-json-stdin`,
which validates against the package and stores only the values). One profile ID
may be reused across different HTTP package targets; the verified package
declaration determines the request target and header mapping. Before reusing a
local package or switching versions, Holon re-verifies the installed files
against their recorded digests and fails if the copy is corrupted; reinstall
the version to recover.

For MCP stdio packages, `add <connector_id> --package <id>@<ver> [--config KEY=VALUE] [--credential <profile>]`
registers the instance with launch approval off (`allow_launch` starts `false`),
never starts the command, and rejects `--env` and HTTP-bound or OAuth
credential profiles (use a non-HTTP-bound profile stored in Holon credentials,
such as `bearer_token` for a single credential slot or a named-fields profile
for multiple slots). Re-running `add` for an existing MCP package instance resets
launch approval to off and evicts active sessions and subscription workers
until launch is approved again. `show <connector_id>` prints the secret-free
launch preview (source, exact command, itemized args, config and credential
`env` mappings, permissions, and local-execution warning).
`approve-launch <connector_id>` verifies the installed package, command/args,
required typed config, and compatible credential profile without spawning a
subprocess; pass `--revoke` to clear approval and evict active pooled sessions
and subscription workers. Run `sync <connector_id>` for handshake and tool
discovery, then `bind`. MCP stdio package instances launch with a clean
environment: a minimal platform base, the connector temp directory, and the
declared config and credential `env` mappings only. Holon never reads
same-named parent shell variables and fails closed when a required value is
missing; manual `stdio` connectors keep inherited shell behavior. On `upgrade`
and `rollback`, the preview diffs command/args, permissions, credential
mappings, and config; commit with `--confirm`, `--confirm-command <COMMAND>`,
`--confirm-arg <ARG>` (repeated in exact order, requires `--confirm-command`),
`--confirm-permission <PERMISSION>` (repeated), `--confirm-credentials`,
`--confirm-binding <AGENT_ID>` (repeated when command/args, credential mapping,
or permissions change while agent bindings exist), and optional
`--config KEY=VALUE`. A switch that changes command, args, config, credential
mapping or profile, or permissions resets launch approval; approve launch again
before syncing.

Custom imports land in `$HOLON_HOME/connector-packages/custom/<id>/<version>/`
with the same digest lock: re-importing the same content is a no-op, the same
version with different content is rejected, and changes import as a new
version. The document must be a single OpenAPI 3 file with in-document
references only; external `$ref` targets are rejected with their position.
URL imports follow the host outbound rules (HTTPS, or loopback HTTP for
tests), never follow redirects, never send credentials, and never persist URL
parameters. Importing grants nothing, custom packages support only `none` or
`bearer` auth, and a registered instance ID cannot be re-pointed at another
package — same-name custom and official packages coexist under separate
instance IDs. Version switches of a custom instance resolve the target from
the imported local versions, never from the catalog. `export` re-verifies the
package and writes only the declarative files: no lock file, profiles, grants,
or bindings.

## Connector tools

```bash
holon connector list [--agent ID]
holon connector tools <CONNECTOR_ID> [--agent ID]
holon connector call <CONNECTOR_ID> <TOOL_NAME> [--arg KEY=VALUE]... [--args-json JSON] [--args-stdin] [--timeout DURATION] [--agent ID]
holon connector sessions <CONNECTOR_ID> [--agent ID]
holon connector session kill <CONNECTOR_ID> <SESSION_KEY>
holon connector restart-sessions <CONNECTOR_ID>
```

`holon connector` (alias `holon mcp`) inspects and invokes tools on bound
instances through the runtime host without handing raw credentials to agent shells,
and manages pooled MCP tool sessions on a running daemon.

- `list` returns enabled instances bound to the target agent.
- `tools <CONNECTOR_ID>` lists the tools exposed by the agent's bindings.
- `call <CONNECTOR_ID> <TOOL_NAME>` executes an exposed tool on the host.
  Each `--arg KEY=VALUE` parses `VALUE` as a JSON literal (number, boolean,
  array, object, or `null`) when valid and otherwise treats it as a plain
  string. `--args-json` must be a JSON object; any `--arg` key overrides the
  same key in `--args-json`. `--args-stdin` reads one JSON object from stdin
  and is mutually exclusive with `--arg` and `--args-json`.
  **Beta** (since `v0.66.0-beta.20270101`): `holon connector call` now waits for the
  connector’s `request_timeout_ms` instead of timing out after 10 seconds
  without a response. Pass `--timeout <DURATION>` (for
  example `500ms`, `30s`, or `2m`) to cap the client wait for this call only.
  Failures before the request is sent report `control_request_not_sent`. If a
  client timeout, EOF, or connection error occurs after the request is sent,
  the in-flight request is cancelled on disconnect and the command reports
  `connector_call_result_unknown`; check upstream state before retrying.
- `sessions <CONNECTOR_ID> [--agent ID]` lists active pooled MCP tool sessions
  for that connector (optionally filtered by `--agent`). Each item includes
  `session_key`, `connector_id`, `scope`, `transport`, `idle`, `in_flight`,
  `idle_ttl_secs`, `idle_for_secs`, `last_activity_at`, `reuse_count`, and
  optional `agent_id`, `child_pid`, and `exclusive_keys`.
- `session kill <CONNECTOR_ID> <SESSION_KEY>` terminates one active pooled
  session by `session_key`. Empty keys are rejected; an unknown session returns
  `session_not_found`.
- `restart-sessions <CONNECTOR_ID>` evicts all pooled sessions for that
  connector and cancels and rebuilds its active subscription workers while
  preserving binding generations, remote checkpoints, and connector
  configuration. Returns `evicted_pooled_sessions`,
  `stopped_subscription_workers`, and `restarted_subscription_workers`.

Returned MCP `image` blocks are decoded and written to
`$AGENT_HOME/tmp/mcp-<uuid>.<ext>` (`png`, `jpg`, `webp`, or `gif`; other MIME
types use `.bin`), then replaced in the tool result with
`{ "type": "image", "mime_type": "...", "byte_len": N, "saved_path": "..." }`.
Text blocks are returned unchanged.

The runtime must be running. It checks the selected agent's bindings, not
the caller's. Calling an unbound instance returns `403 mcp_grant_denied`.
A missing or disabled instance returns `404 source_unavailable`.

## Events

```bash
holon events tail --limit 20
holon events tail --order asc
holon events tail --agent benchmark-run --order asc --offline
holon events stream --after-seq 42 --max-events 100
```

`events tail --offline` reads the same stable event envelope from the local
runtime database without requiring a running daemon. Both online and offline
pages return raw event envelopes; display-level filtering belongs in clients.

## Agent inbox

```bash
holon inbox status
holon inbox read --limit 20
holon inbox read <ENTRY_ID>
holon inbox read --ack-through 42 --limit 20
holon inbox context 42 --before 5 --after 5
holon inbox lookup --operation-key <KEY>
holon inbox ack --id <ENTRY_ID>
holon inbox ack --through 42
holon inbox webhook url --policy coalesced --quiet-window-ms 5000 --max-hold-ms 30000
holon inbox webhook list
holon inbox webhook rotate
holon inbox webhook revoke
holon inbox sub [--agent ID] add <EVENT_NAME> [--connector ID] [--arg KEY=VALUE]... [--args-json JSON] [--policy coalesced|quiet] [--quiet-window-ms MS] [--max-hold-ms MS] [--delivery auto|poll|stream|push] [--retire-on-terminal true|false] [--ttl DURATION] [--receive-filter JSON] [--wake-filter JSON]
holon inbox sub [--agent ID] list
holon inbox sub [--agent ID] status <BINDING_ID>
holon inbox sub [--agent ID] doctor [BINDING_ID]
holon inbox sub [--agent ID] remove <BINDING_ID>
holon inbox subscribe <EVENT_NAME> ...
holon inbox follow <CONNECTOR> --list [--agent ID]
holon inbox follow <CONNECTOR> <TEMPLATE> <TARGET> [--dry-run] [--agent ID]
holon inbox follow-pr <OWNER/REPO#NUMBER> [--connector ID] [--agent ID]
```

`holon inbox` reads an agent's persisted inbox ledger and manages dedicated
inbox webhook bindings and MCP event subscriptions. `holon inbox status`
aggregates inbox watermarks, available connector access, and active
subscriptions in one view. `holon inbox follow <CONNECTOR> --list` calls the
connector's read-only `follow_list` tool and returns its follow catalog
(`{version, templates}`); template names and target syntax are defined by the
connector. With both `<TEMPLATE>` and `<TARGET>`, `holon inbox follow` calls
`follow_expand` and applies the resulting v1 plan of 1–16 subscriptions on that
connector. Holon validates the plan, requires event access for every feed, and
rejects duplicate feeds; with `--dry-run` it prints the planned `create`,
`resume`, or `reuse` actions without changing subscriptions. Applying the plan
reuses compatible active subscriptions, resumes matching paused or degraded
ones, and creates missing ones. Multiple existing matches for one feed, or
incompatible settings on an active or degraded match, fail before any change;
on partial failure, only subscriptions created by that call are rolled back.
`holon inbox follow-pr OWNER/REPO#NUMBER` is the GitHub pull-request shorthand:
it requires connector access and creates or reuses only the two narrow per-PR
subscriptions (`github.pr.activity` and `github.pr.checks_settled`), with the
same conflict and rollback behavior. Omit `--agent <AGENT>` to
target the calling agent in agent subprocess mode (malformed `HOLON_CALLER_*`
variables fail closed) or the configured default agent in operator mode. An
explicit target takes precedence. Webhook management requires the target's
`ExternalTrigger` capability. On `webhook` and `sub`, pass
`--agent <ID>` before the leaf subcommand (for example
`holon inbox sub --agent reviewer list`).

`read` accepts `--binding <ID>`, `--group <KEY>`, `--group-by-key`,
`--after <POSITION>`, `--ack-through <POSITION>`, `--limit <N>` (default 50,
max 200), and `--include-acked`. `webhook url|rotate|revoke` default `--name`
to `"default"`; `url` defaults `--policy` to `coalesced` (`coalesced` or
`quiet`) and defaults `--quiet-window-ms` and `--max-hold-ms` to `0`.

`context <POSITION>` is read-only. It returns the anchor plus up to `N`
preceding and following entries from the same recorded conversation (`--before`
and `--after`, range `0–50`, default `10`), in ascending position order, without
acknowledging entries. The response contains `anchor_position`, `scope`,
`before`, `after`, `entries`, and `retained_floor_position`. When the anchor has
no reliable conversation key, `scope` is `anchor_only_no_reliable_key`, the
window contains only the anchor, and both boundaries are `uncertain`.
Otherwise `scope` is `same_conversation`. `before` is `more`,
`retention_truncated` (the window reached a pruned prefix), `natural_end`, or
`uncertain`; `after` is `more`, `natural_end`, or `uncertain`. A boundary is
`uncertain` when a recorded binding gap or an older generation without intact
history leaves it unproven. A missing or expired anchor returns `404`.

`lookup` requires exactly one of `--entity-key <KEY>` or
`--operation-key <KEY>`. It is read-only and returns retained delivery metadata
in ascending position order, including acknowledged entries. `--after <POSITION>`
defaults to `retained_floor_position`, and `--limit <N>` defaults to `50` (max
`200`). The response contains `entries`, `next_after_position`, `has_more`, and
`retained_floor_position`. Business keys are optional structured values
supplied by trusted event plugins: a `v1:`-prefixed key of at most `512`
encoded bytes. They are never inferred from payload text, arrival time,
delivery ID, or subscription name, and malformed keys are rejected. A miss does
not prove an operation never occurred. The built-in webhook and the current MCP
decode path do not guarantee business keys, so `lookup` can return an empty
page even for events that were delivered.

`sub add` opens or idempotently resumes an MCP event subscription. Defaults:
`--policy coalesced`, `--delivery auto` (prefers streaming, otherwise `poll`),
and `--retire-on-terminal true`. On `--delivery` (both here and on
`holon config connector bind`), `push` is accepted as a standard alias for
`stream`; both select the JSON-RPC `events/stream` streaming delivery mode. `--ttl` accepts positive durations with
`ms`, `s`, `m`, `h`, or `d` suffixes (for example `500ms`, `30s`, `15m`, `2h`,
`1d`); bare numbers are interpreted as seconds. Repeating `sub add` for the
same agent, installation, event name, and canonical arguments is idempotent and
returns `binding_id`, `connector_id`, `event_name`, `delivery_mode`,
`status`, `generation`, `start_position`, and `created`. Incoming subscription
events are written to the agent's inbox and consumed with `holon inbox read`
and `holon inbox ack`. `subscribe` is a top-level shorthand equivalent to
`sub add` and accepts the same options.

`--receive-filter` and `--wake-filter` on `sub add` (and `webhook url`) each
accept one JSON object `{"include": {...}, "exclude": {...}}`. A match object
may contain `group_key` and `event_name` string arrays. Matching is exact,
case-sensitive, and untrimmed: values within a field are ORed, every field
present in the match object must match (AND), a specified field matches only
when the event carries that metadata, `{}` matches every event, and an empty
array matches nothing. `exclude` takes precedence, and omitting `include`
allows any event not excluded. `receive` controls retention and `wake` controls
whether a retained event may trigger an unsolicited wake; an omitted layer has
no rule. `sub add` and webhook ensure submit the full filter configuration, so
omitting both flags clears any existing rules.

`sub doctor [BINDING_ID]` runs a read-only health check on one subscription or,
when `BINDING_ID` is omitted, on all subscriptions for the target agent. It
prints a human-readable summary by default and structured JSON with `--json`.
The diagnostic view returns only binding ID, generation, status, checkpoint
presence, gap state, and diagnosis fields; it never includes subscription
arguments, checkpoint tokens, or raw worker error messages.

`sub remove <BINDING_ID>` fences the binding generation and cancels armed wait
claims before stopping the worker so late events cannot be re-admitted after
shutdown.
