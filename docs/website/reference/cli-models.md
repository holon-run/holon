---
title: "CLI: Models, configuration, and memory"
summary: CLI commands for model selection, providers, credentials, runtime configuration, onboarding, memory search, and offline manuals.
order: 10.6
---

# CLI: Models, configuration, and memory

CLI commands for model selection, providers, credentials, runtime configuration, onboarding, memory search, and offline manuals.

See the [CLI reference](./cli.md) for the command tree.

## Onboarding

`holon onboard` is the fastest way to configure Holon for the first time or
repair a broken provider/model configuration. It has two modes:

- **Interactive TUI** (default on a terminal): walks you through provider
  selection, model choice, search settings, and credential input — without
  echoing secret material to the screen.
- **JSON diagnostics** (`--json` or non-TTY): prints a secret-safe diagnostic
  report with actionable next steps, suitable for scripts and CI.

```bash
holon onboard                    # Interactive setup wizard (TTY)
holon onboard --json             # Secret-safe diagnostic report (JSON)
```

The TUI flow guides you through:

1. **Provider** — select from built-in and custom providers
2. **Credential** — for OpenAI Codex: browser-based OAuth login; for other
   providers: enter your API key (input never echoed or stored in logs)
3. **Model** — pick a default model for your provider, or enter a custom model id
4. **Search** — enable managed web search (keyless fallback chain), model-native search, or disable
5. **Apply** — writes config, stores credentials, and prints a summary

The JSON report includes `status`, `sections` (home, agent, model_provider,
search, credentials), and `next_actions`. It is secret-safe by design: no
credential material ever appears in the report.

## Configuration inspection

```bash
holon config list                # All current config
holon config schema              # All keys with types and defaults
holon config doctor              # Full health check
holon config providers list      # All registered providers (configuration plane)
holon config model-providers list # Resolved providers with availability and media capability
holon config models list         # Ready selectable models (--all shows the full catalog)
holon config credentials list    # Stored credential profiles
holon config connector list      # Configured connector instances
```

Stable script-facing JSON contracts currently cover `holon config schema`,
`holon config providers remove`, and `holon config credentials set/list/remove`.
Other configuration commands emit JSON too, including `holon config connector`
(`list` returns `{instances}`, `show` returns `{instance, bindings}`, and
`remove` reports `removed_bindings`), but remain experimental until their
provider/runtime DTO ownership is fully stabilized. `config connector` JSON
uses `connector_id` wherever it returns a connector identifier. For example,
`holon config connector bind --agent demo-agent --connector demo-connector`
returns `{"agent_id":"demo-agent","connector_id":"demo-connector","bound":true}`.
Human-readable help and prose output are separate from these JSON contracts.

When switching `auth.mode` (for example from `local` to `oidc`), sequential
`holon config set auth.*` updates are rejected fail-closed so intermediate
states never break config loading. Replace the full `auth` section atomically:

```bash
holon config set auth --file auth-section.json
```

## Model selection

```bash
holon config set model.default "deepseek-anthropic@default/deepseek-v4-pro"
holon agent model set "anthropic@default/claude-sonnet-4-6" reviewer
holon agent model set "openai@default/gpt-5.4" reviewer --reasoning-effort high --service-tier fast
holon agent model set "openai@default/gpt-6.2-sol" reviewer --service-tier ultrafast
holon agent model set "openai@default/gpt-5.4" reviewer --reasoning-effort clear --service-tier clear
holon agent model get reviewer
holon agent model clear reviewer
```

On `holon agent model set`, omitting `--reasoning-effort` or `--service-tier`
keeps the agent's current override, passing a value replaces it, and `clear` removes it.

For ACP-driven agents, inspect and configure per-agent harness model and
thinking-level overrides with `holon agent acp-model`:

```bash
holon agent acp-model get reviewer-acp
holon agent acp-model set reviewer-acp --model <MODEL>
holon agent acp-model set reviewer-acp --thinking-level high
holon agent acp-model set reviewer-acp --model <MODEL> --thinking-level high
holon agent acp-model clear reviewer-acp --target model
holon agent acp-model clear reviewer-acp --target thinking-level
holon agent acp-model clear reviewer-acp --target all
holon agent acp-model refresh reviewer-acp
```

- `get [AGENT_ID]` prints the ACP agent's current model, thinking level, active
  overrides, and advertised choices.
- `set [AGENT_ID] --model <MODEL> --thinking-level <LEVEL>` stores a per-agent
  ACP model and/or thinking-level override (at least one flag is required; an
  omitted flag keeps the existing override).
- `clear [AGENT_ID] --target all|model|thinking-level` clears the chosen
  override (`--target` defaults to `model`).
- `refresh [AGENT_ID]` probes the agent's configured ACP harness profile in an
  isolated, read-only process and refreshes cached selectable model and
  thinking-level choices without activating the agent.

`[AGENT_ID]` defaults to `HOLON_CALLER_AGENT_ID` in agent mode or the
configured default agent in operator mode. `holon agent acp-model` manages the
same per-agent override as `--acp-model` (on `holon agent create` and
`holon agent invoke --new-subagent`), the Web GUI composer controls, and
`POST /api/control/agents/:id/acp-model`: an agent-level override takes
precedence over the harness profile's `model` or `thinking_level` setting, and
clearing falls back to the profile value or the harness default.

Executable model selections use canonical
`provider@endpoint/model` route refs. Legacy `provider/model` input remains
accepted. Inspect or rewrite persisted legacy values with:

```bash
holon config migrate-model-routes          # dry-run
holon config migrate-model-routes --write  # validated canonical rewrite
```

## models.dev provider mapping

Holon ships a checked-in [models.dev](https://models.dev) snapshot and a
versioned provider mapping manifest that reconciles upstream model metadata
with Holon provider/route identities. The `holon models-dev` subcommands
audit, validate, and refresh this snapshot:

```bash
holon models-dev validate        # validate the checked-in snapshot and artifact
holon models-dev audit           # audit provider mappings against the snapshot
holon models-dev audit --json    # machine-readable mapping audit report
holon models-dev refresh         # fetch upstream and regenerate the artifact
holon models-dev validate --json # one result object instead of the text summary
holon --json models-dev refresh  # the global flag may precede the subcommand
```

`validate` and `refresh` accept the top-level global `--json` flag. They then
print one result object to stdout and send progress lines such as the fetch
notice to stderr. The object reports `valid: true`, model and provider mapping
counts, and a `warnings` array: a models.dev ID that Holon still maps but the
snapshot no longer lists appears there with `code: stale_mapping`, and neither
generation nor validation fails because of it. A failed fetch, parse, or
validation exits non-zero without printing a result object.

`refresh` and `validate` target the repository's checked-in `models.dev/`
files and are intended for Holon development and release automation. See
[Supported Models](./models.md) for the runtime model catalog.

## Credential setup

`holon config credentials set/import/list/remove` require an authorized local
daemon for the same home and config path. Use a Unix socket or a loopback IP
literal such as `127.0.0.1`, not a hostname. Writes wait for runtime reload;
if a write was committed but not applied, inspect the stored profile and reload
status before retrying. No error triggers an offline fallback.

For local maintenance, stop the daemon first and use, for example,
`holon config credentials --offline list`. This mode requires the exclusive
maintenance lock and never requests a reload. OAuth remains a local workflow
(available to all callers without caller-based gating) and does not accept
`--offline`; provider authorization still happens at the OAuth provider (use
`oauth start` / `oauth complete` in headless environments).

For an installed HTTP package, pipe the credential values as JSON from a
trusted secret manager into
`holon config credentials --offline set <PROFILE> --kind api_key --package <ID>@<VERSION> --fields-json-stdin`.
Holon validates the values against the installed package and stores only the
values, with no terminal confirmation prompt. The verified package declaration
determines the request target and header mapping, and multiple instances may
reuse the same profile ID across different HTTP package targets.

For manual OpenAPI or JSON-RPC custom `headers` bindings, pipe JSON into
`holon config credentials --offline set billing-local --kind api_key --fields-json-stdin`
with `http_binding.target` (an informational HTTPS or loopback HTTP base URL),
`http_binding.auth` (the complete `headers` declaration), and `fields` (one
value per named field). Do not supply additional `headers`, material, or values
on the command line. Confirm the displayed target and templates on the
controlling terminal (`yes`), or pass `--confirm-binding` in non-interactive
runs. Without `--confirm-binding` and without a controlling terminal, the CLI
exits `1`, writes nothing, and prints a redacted retry command. The stored
target does not restrict reusing that profile across HTTP targets, while
`http_binding` profiles remain incompatible with non-HTTP consumers (model
providers, OAuth refresh, and MCP connectors). Selecting a profile on an
instance and granting agent access are separate steps.

```bash
holon config credentials set --kind api_key --stdin deepseek
# Paste key, press Enter, then Ctrl+D
holon config credentials remove deepseek

# Import an existing GitHub CLI token as a bearer_token profile
holon config credentials import github --from gh
holon config credentials import github-ent --from gh --hostname github.example.com

# OAuth login (opens a temporary loopback callback on 127.0.0.1 by default)
holon config credentials oauth login team-mcp --endpoint https://mcp.example.com/mcp

# Headless PKCE OAuth login (15-minute one-time session)
holon config credentials oauth start team-mcp \
  --endpoint https://mcp.example.com/mcp \
  --redirect-uri https://app.example.com/callback
holon config credentials oauth complete team-mcp --session-id <SESSION_ID>

# Device Code login through dynamic client registration
holon config credentials oauth login team-mcp \
  --endpoint https://mcp.example.com/mcp \
  --flow device_code \
  --scope mcp \
  --registration-redirect-uri http://127.0.0.1:8765/callback

# Refresh or remove local OAuth state
holon config credentials oauth refresh team-mcp
holon config credentials oauth logout team-mcp
```

`import --from gh` runs `gh auth token` for the selected host and stores the
token explicitly; `gh` must already be authenticated. `oauth login` also
supports `--redirect-uri` (prompts for the callback URL instead of listening on
loopback), `--flow device_code`, and `--flow client_credentials`, plus
`--scope`, `--client-id`, `--client-secret-stdin`, and
`--registration-redirect-uri`. When `--scope` is omitted, `oauth login` (across
`authorization_code`, `device_code`, and `client_credentials`) and `oauth start`
request `scopes_supported` from protected-resource metadata, falling back to
authorization-server metadata, and omit the `scope` parameter if neither
declares scopes; when `--scope` is passed, Holon requests only the specified
scopes without merging metadata scopes. Because a shared authorization server
may advertise scopes broader than the target resource needs—especially for
non-interactive `--flow client_credentials`—pass `--scope` explicitly when you
want least-privilege access. `oauth complete` reads
the callback URL or code from stdin when `--authorization-response` is omitted
(prefer the full callback URL so `state` and issuer validation run).
`oauth refresh` requires a refresh token, and `oauth logout` removes only local
profile and session state without revoking consent at the provider.

With `--flow device_code` and no `--client-id`, `oauth login` registers the
client dynamically. `--registration-redirect-uri` adds a registration-only
`redirect_uris` entry for providers that reject a registration without one; when
it is supplied and discovered `response_types_supported` explicitly includes
`"code"`, dynamic registration sends `response_types: ["code"]` (otherwise `[]`)
while keeping public `none` authentication and `device_code` + `refresh_token`
grants. It does not open a callback listener or switch to the authorization code
flow. Without `--registration-redirect-uri`, the device code registration
request sends no `redirect_uris` and keeps `response_types: []`.

## Custom provider

```bash
holon config providers set my-proxy \
  --transport anthropic_messages \
  --base-url "https://my-proxy.example.com" \
  --credential-source env \
  --credential-env "MY_PROXY_API_KEY" \
  --credential-kind api_key
```

Manage non-sensitive static request headers without replacing the rest of a provider entry:

```bash
holon config providers headers set my-proxy --header "X-Custom=value"
holon config providers headers unset my-proxy --name X-Custom
```

`holon config providers` writes use the local daemon configuration API and
schedule a hot reload when the daemon is reachable. When no daemon is running,
provider writes fall back to the offline store. Credential commands do not.

## Memory search and source fetch

Search the read-only runtime memory index and fetch bounded content by `source_ref`:

```bash
holon memory search "goroutine" --limit 10
holon memory search "goroutine" --agent agent-a --agent agent-b --type message
holon memory search "goroutine" --include-all-workspaces
holon memory get message:msg-123 --agent agent-a --max-chars 4000
```

`holon memory search` calls the same read-only `POST /api/search` route used by
the HTTP API and prints the same JSON payload (`query`, `limit`, `results`,
`index_status`, and `index_status_by_agent` when present). There is no
all-agents flag: `/api/search` has no all-agents scope. In agent mode, omitting
`--agent` searches only the declared caller; `--agent` may be repeated to
search exactly those agents without appending the caller. Operator mode
without `--agent` omits `agent_ids` and keeps the `/api/search` default scope
of the default agent only. Workspace filtering follows the HTTP route: it uses
the default agent's active workspace unless `--include-all-workspaces` is
passed. `--type` maps to the `types` filter.
`holon memory get <SOURCE_REF> [--agent <AGENT_ID>]` calls
`POST /api/memory/get` and prints the same `MemoryGetResult` JSON payload. In
agent mode, omitting `--agent` targets the declared caller; operator mode
without `--agent` keeps the default-agent target; explicit `--agent` targets
that agent's read-only storage with self-agent ownership, so unknown targets
error and sources owned by another agent are reported as missing.
`--max-chars` accepts `1..=50000`. Both commands support
`--output auto|json|text` (`auto` chooses compact JSON for non-TTY or
agent-mode invocations and human text otherwise), never cold-activate dormant
agents or write memory state, and fail closed on malformed `HOLON_CALLER_*`
context. A missing source exits `1` with a structured `not_found` error in JSON
modes. `holon memory-index rebuild` remains available for index maintenance.

## Memory index management

Manage the local vector/full-text memory search index for agents and workspaces:

```bash
holon memory-index rebuild                      # submit a full rebuild to background indexer
holon memory-index rebuild --agent <AGENT>      # rebuild index for a specific agent
holon memory-index rebuild --workspace <WS>     # rebuild index for a specific workspace
holon memory-index rebuild --offline            # run directly without submitting to daemon
```

## Embedded manuals

```bash
holon docs                       # List embedded operational topics
holon docs models                # Read one topic offline (cli, skills, apps, agents, workspace, agent-home, models)
holon docs models --json         # Structured JSON output (also --output json)
```
