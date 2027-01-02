---
title: Configuration
summary: Holon configuration files, keys, credentials, environment variables, and diagnostics.
order: 15
---
<!-- maintenance: hand-written; verify against `holon config schema` and `holon config list` when config keys change. Last verified against v0.61.0. -->

# Configuration Reference

| Task | Reference |
|------|-----------|
| Set default models, configure providers and OAuth, list models, or apply overrides | [Models and providers](./configuration-models.md) |
| Store or import credentials, manage OAuth profiles, or check environment variables | [Credentials](./configuration-credentials.md) |
| Configure authentication, sessions, CORS, API security, and HTTP addressing | [Security and HTTP](./configuration-security.md) |
| Register connector instances, manage access grants, or migrate legacy bindings | [Connectors](./configuration-connectors.md) |
| Tune daemon storage, retention, output, disk, and inbox limits, plus TUI, observability, and web tools | [Runtime](./configuration-runtime.md) |
| Configure attachments, Projection Gate, scheduling, Decision, template sources, subagent maintenance, and ACP | [Agents](./configuration-agents.md) |

For setup and verification, see
[Configure models, credentials, and fallbacks](/guides/configure-models.md) and
[Configure advisory decisions](/guides/configure-decision-subsystem.md).
For route concepts, see [Models and providers](/concepts/models-and-providers.md).

Holon stores runtime configuration in JSON files under `~/.holon/`:

| File | Purpose |
|------|---------|
| `~/.holon/config.json` | Providers, model defaults, TUI, web, and runtime settings |
| `~/.holon/credentials.json` | Permission-protected credential storage (managed via `config credentials`) |

## Configuration Keys

Use `holon config get/set/unset/list` to read and write keys. These commands
prefer the local daemon runtime config API and use the offline config store
only when the daemon is absent. Authorization failures and timeouts do not
trigger offline writes. `set` and
`unset` print `applied_via=daemon_api` or `applied_via=offline_store` on
stderr, while stdout remains the script-facing JSON value/status. Unsupported
daemon updates fail with the daemon-provided rejection reason. Accepted daemon
updates are persisted to `config.json`; the running daemon may continue using
its current effective config until restart/reload support is available, and the
CLI surfaces that daemon note on stderr.

With `HOLON_HOME` explicitly set, configuration commands prefer that home's
Unix socket (`$HOLON_HOME/run/holon.sock` unless `HOLON_SOCKET_PATH` overrides
it). If the socket is missing or Unix sockets are unsupported, the commands
use TCP only when `HOLON_HTTP_ADDR` is explicitly set. Set this variable if
your daemon listens only on TCP; otherwise the commands use the selected
home's offline store rather than the default `127.0.0.1:7878`. These settings
select an endpoint; they do not verify which home the daemon uses.

Use `holon config schema` to see every available key with its type, default,
and description.

## Diagnostics

```bash
# Full system health check including model availability
holon config doctor

# List all configuration keys with types and defaults
holon config schema
```

`config doctor` reports: default model, fallback models, per-model availability, provider settings, and retry policy.

## Configuration File Location

Holon resolves its configuration directory as follows:

1. `$HOLON_HOME/config.json` (if `HOLON_HOME` is set)
2. `~/.holon/config.json` (fallback)

Credentials follow the same pattern with `credentials.json`.

## Settings by topic

### Models and providers

- <a id="model--provider-settings"></a>[Model & Provider Settings](./configuration-models.md#model--provider-settings)
  - <a id="provider-request-headers"></a>[Provider request headers](./configuration-models.md#provider-request-headers)
- <a id="per-model-policy"></a>[Per-Model Policy](./configuration-models.md#per-model-policy)
  - <a id="model-catalog-overrides-modelscatalog"></a>[Model Catalog Overrides (`models.catalog`)](./configuration-models.md#model-catalog-overrides-modelscatalog)
  - <a id="exact-route-cache-overrides-modelsroutes"></a>[Exact Route Cache Overrides (`models.routes`)](./configuration-models.md#exact-route-cache-overrides-modelsroutes)
- <a id="provider-configuration"></a>[Provider Configuration](./configuration-models.md#provider-configuration)
  - <a id="listing-registered-providers"></a>[Listing Registered Providers](./configuration-models.md#listing-registered-providers)
  - <a id="ollama-local"></a>[Ollama (local)](./configuration-models.md#ollama-local)
  - <a id="adding-a-custom-provider"></a>[Adding a Custom Provider](./configuration-models.md#adding-a-custom-provider)
  - <a id="provider-http-timeouts"></a>[Provider HTTP Timeouts](./configuration-models.md#provider-http-timeouts)
  - <a id="provider-endpoints-and-plans"></a>[Provider Endpoints and Plans](./configuration-models.md#provider-endpoints-and-plans)
  - <a id="provider-discovery"></a>[Provider Discovery](./configuration-models.md#provider-discovery)
  - <a id="removing-a-provider"></a>[Removing a Provider](./configuration-models.md#removing-a-provider)
- <a id="provider-oauth-and-login-flows"></a>[Provider OAuth and login flows](./configuration-models.md#provider-oauth-and-login-flows)
  - <a id="openai-codex-oauth"></a>[OpenAI Codex OAuth](./configuration-models.md#openai-codex-oauth)
  - <a id="vercel-ai-gateway-oidc"></a>[Vercel AI Gateway OIDC](./configuration-models.md#vercel-ai-gateway-oidc)
- <a id="listing-available-models"></a>[Listing Available Models](./configuration-models.md#listing-available-models)
- <a id="agent-level-model-overrides"></a>[Agent-Level Model Overrides](./configuration-models.md#agent-level-model-overrides)

### Credentials

- <a id="credential-management"></a>[Credential Management](./configuration-credentials.md#credential-management)
  - <a id="setting-credentials"></a>[Setting Credentials](./configuration-credentials.md#setting-credentials)
  - <a id="importing-credentials"></a>[Importing Credentials](./configuration-credentials.md#importing-credentials)
  - <a id="oauth-credentials"></a>[OAuth Credentials](./configuration-credentials.md#oauth-credentials)
  - <a id="listing--removing"></a>[Listing & Removing](./configuration-credentials.md#listing--removing)
  - <a id="environment-variables"></a>[Environment Variables](./configuration-credentials.md#environment-variables)
  - <a id="credential-sources"></a>[Credential sources](./configuration-credentials.md#credential-sources)

### Security and HTTP

- <a id="authentication--session-settings"></a>[Authentication & Session Settings](./configuration-security.md#authentication--session-settings)
- <a id="http-api-cors"></a>[HTTP API CORS](./configuration-security.md#http-api-cors)
- <a id="cookie-authenticated-unsafe-requests"></a>[Cookie-authenticated unsafe requests](./configuration-security.md#cookie-authenticated-unsafe-requests)
- <a id="http-addressing"></a>[HTTP Addressing](./configuration-security.md#http-addressing)
- <a id="authentication-and-api-security"></a>[Authentication and API Security](./configuration-security.md#authentication-and-api-security)
  - <a id="session-inactivity-policy"></a>[Session Inactivity Policy](./configuration-security.md#session-inactivity-policy)
  - <a id="cookie-origin-guard"></a>[Cookie Origin Guard](./configuration-security.md#cookie-origin-guard)

### Connector settings

- <a id="mcp-plugin-host"></a><a id="connectors"></a>[Connectors](./configuration-connectors.md#connectors)
  - <a id="connectorsinstancesid"></a>[`connectors.instances.<id>`](./configuration-connectors.md#connectorsinstances)
  - <a id="connectorsaccess-canonical-and-legacy-connectorsbindings"></a>[`connectors.access` (canonical) and legacy `connectors.bindings`](./configuration-connectors.md#connectorsaccess-canonical-and-legacy-connectorsbindings)
  - <a id="example"></a>[Example](./configuration-connectors.md#example)

### Runtime

- <a id="runtime-database-readers"></a>[Runtime Database Readers](./configuration-runtime.md#runtime-database-readers)
- <a id="tui-settings"></a>[TUI Settings](./configuration-runtime.md#tui-settings)
- <a id="runtime-observability"></a>[Runtime Observability](./configuration-runtime.md#runtime-observability)
- <a id="web-fetchsearch-settings"></a>[Web Fetch/Search Settings](./configuration-runtime.md#web-fetchsearch-settings)
- <a id="runtime-database-retention"></a>[Runtime Database Retention](./configuration-runtime.md#runtime-database-retention)
- <a id="command-task-output-safety"></a>[Command Task Output Safety](./configuration-runtime.md#command-task-output-safety)
  - <a id="environment-variables-1"></a>[Command output: Environment Variables](./configuration-runtime.md#environment-variables)
- <a id="daemon-disk-monitor"></a>[Daemon Disk Monitor](./configuration-runtime.md#daemon-disk-monitor)
- <a id="inbox-retention"></a>[Inbox Retention](./configuration-runtime.md#inbox-retention)
- <a id="inbox-payload-limit"></a>[Inbox Payload Limit](./configuration-runtime.md#inbox-payload-limit)

### Agents

- <a id="prompt-attachments"></a>[Prompt Attachments](./configuration-agents.md#prompt-attachments)
- <a id="projection-gate"></a>[Projection Gate](./configuration-agents.md#projection-gate)
- <a id="scheduler"></a>[Scheduler](./configuration-agents.md#scheduler)
- <a id="decision-subsystem-settings"></a>[Decision Subsystem Settings](./configuration-agents.md#decision-subsystem-settings)
- <a id="agent-template-remote-sources"></a>[Agent Template Remote Sources](./configuration-agents.md#agent-template-remote-sources)
- <a id="decision-subsystem"></a>[Decision Subsystem](./configuration-agents.md#decision-subsystem)
- <a id="supervised-subagent-maintenance"></a>[Supervised Subagent Maintenance](./configuration-agents.md#supervised-subagent-maintenance)
- <a id="acp-harness-settings"></a>[ACP Harness Settings](./configuration-agents.md#acp-harness-settings)

## See Also

- [CLI Reference](/reference/cli.md) — Complete CLI command reference
- [Getting Started](/getting-started/first-agent.md) — Step-by-step setup tutorial
- [Agent Templates](/reference/agent-templates.md) — Catalog of built-in agent roles
