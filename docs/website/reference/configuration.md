---
title: Configuration
summary: Holon configuration files, keys, credentials, environment variables, and diagnostics.
order: 15
---
<!-- maintenance: hand-written; verify against `holon config schema` and `holon config list` when config keys change. Last verified against v0.61.0. -->

# Configuration Reference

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

### Runtime Database Readers

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `runtime.db_readers.ordinary_max_connections` | positive_integer | `16` | Shared ordinary read pool maximum |
| `runtime.db_readers.preparation_max_connections` | positive_integer | `8` | Shared reserved preparation read pool maximum |

Both limits must be positive and total at most **64**. When
`runtime.db_readers.preparation_max_connections` is omitted and
`ordinary_max_connections` is set to `57`–`60`, resolution falls back to the
legacy `4`-connection preparation default so pre-upgrade configurations stay
within 64; explicit combinations exceeding 64 (or omitted `ordinary_max_connections`
above 60) are rejected. They apply to the
RuntimeDb shared by all Agents in one Host, not separately to each Agent.
Connections grow on demand up to each maximum and remain idle for reuse.
The dedicated writer remains serialized. Higher limits allow more concurrent
SQL and can increase memory, file descriptor and disk usage; they do not fix
slow queries or database write locks.

```bash
holon config set runtime.db_readers.ordinary_max_connections 16
holon config set runtime.db_readers.preparation_max_connections 8
```

Changes persist immediately and take effect after **daemon restart**. Runtime
config/model reload keeps the existing pools and effective limits. Unset restores
the corresponding default and is rejected if the resulting total exceeds 64.
Internal readers wait for capacity; explicit request deadlines and cancellation
still apply. These settings do not add a short checkout timeout.

### Model & Provider Settings

| Key | Type | Description |
|-----|------|-------------|
| `vision.default` | model_route_ref_or_auto | Route ref for ViewImage visual observation. Unset auto-discovers an image-capable provider |
| `image_generation.default` | model_route_ref_or_auto | Route ref for GenerateImage requests. Unset selects the first turn model that supports image generation |
| `model.default` | model_route_ref | Default executable route, e.g. `"anthropic@default/claude-sonnet-4-6"` |
| `model.fallbacks` | model_route_ref_list_or_auto | Ordered executable fallback routes; entries may also be `auto`. Unset or empty defaults to `auto`, which expands to one preferred route per authenticated provider |
| `runtime.disable_provider_fallback` | boolean | Disable provider/model fallback; require deterministic single-provider execution |

The provider chain is the primary model (agent override, or `model.default` when
no override is set) followed by `model.fallbacks`. `model.default` never joins
the chain as an implicit fallback; when you want it as a safety net, list it in
`model.fallbacks` explicitly or rely on the `auto` default.

Commands: `holon config get <key>`, `set <key> <value>`, `unset <key>`, and
`list`. List/object values use JSON. Follow the
[model guide](/guides/configure-models.md) to choose available routes.

#### Provider request headers

`providers.<id>.headers` and `providers.<id>.endpoints.<endpoint_id>.headers`
are optional objects of non-sensitive, literal HTTP header values. Names are
lowercased; endpoint keys override provider keys, and an empty endpoint object
inherits the provider headers. Empty maps are omitted when saving.

Use `holon config providers headers set <provider> --header NAME=VALUE`
and `holon config providers headers unset <provider> --name NAME`, optionally
with `--endpoint <id>`, to change only the selected header map. Repeated flags
are supported; duplicate case-insensitive names and invalid batches fail without
writing. Authentication/protocol/session headers are reserved, and budgets apply
to each layer and the merged result (32 entries, 4096 bytes per value, 16384
bytes total). See the [model guide](/guides/configure-models.md) for inheritance,
security boundaries, and OpenCode Go's runtime-owned session.

Header values remain plaintext in the local configuration and command-line
arguments. Safe provider views show only header names; raw configuration access
is not a redaction or encryption boundary.

### Per-Model Policy

The `models.catalog` key lets you override runtime metadata for specific provider/model refs. Keys under `model.unknown_fallback.*` control policy for models without built-in metadata.

Model metadata and executable selection use distinct identities:

- `provider/model` is a logical model ref used by `models.catalog`.
- `provider@endpoint/model` is a model route ref used by defaults, fallbacks,
  vision/image generation selections, and agent overrides.

#### Model Catalog Overrides (`models.catalog`)

`models.catalog` accepts a JSON object mapping logical model refs (`provider/model`) to override objects. Common override fields include:

| Field | Type | Description |
|-------|------|-------------|
| `capabilities.agent_turn` | boolean | Whether the model can serve primary agent turns |
| `capabilities.decision` | boolean | Opts the model into serving advisory decisions |
| `capabilities.image_input` | boolean | Declares multimodal vision input capability |
| `capabilities.image_generation` | boolean | Declares image generation capability |
| `capabilities.supports_reasoning` | boolean | Enables reasoning effort options |
| `decision_protocol` | enum | Wire protocol for decision models: `jev`, `cloudflare_clef`, `openai_decisions`, or `openai_compatible` |
| `context_window_tokens` | integer | Total context window size in tokens |
| `prompt_budget_estimated_tokens` | integer | Reserved prompt budget before auto-compaction |
| `display_name` | string | Human-readable model label |

Setting `models.catalog` replaces the object value. Preserve unrelated entries
when adding an override. Capability metadata declares supported behavior; it
does not provision a provider endpoint or grant model access.

Legacy `provider/model` selection values remain accepted, but all new writes
include the endpoint. Inspect or explicitly rewrite existing config and agent
state with:

```bash
holon config migrate-model-routes          # dry-run
holon config migrate-model-routes --write  # validated canonical rewrite
```

The write creates a one-time config backup and updates all agent state in a
SQLite transaction. Invalid or ambiguous refs prevent partial writes.

#### Exact Route Cache Overrides (`models.routes`)

`models.routes` maps exact `provider@endpoint/model` refs to endpoint/model
policy overrides. Unlike `models.catalog`, an endpoint is required. For example,
to suppress explicit Anthropic cache breakpoints on one route without changing
other models on the same endpoint:

```json
{
  "models": {
    "routes": {
      "dashscope@token-plan/deepseek-v4.1-flash": {
        "cache_capabilities": { "cache_control": false }
      }
    }
  }
}
```

This is a manual override example, not a claim about that route's server-side
cache support. Omitted/null values inherit. Precedence is explicit user route >
explicit user provider > built-in route > endpoint default > compatibility
default (`true`). Both `true` and `false` can override a broader setting.
Other transports ignore this Anthropic-only policy.

Use `holon config get/set/unset models.routes` to inspect, replace or remove the
object; preserve unrelated entries when setting it. Invalid fields, malformed
route refs and conflicting aliases are rejected. Removing an override restores
inheritance. Disabling explicit control also suppresses cache-dependent Claude
Code mimicry, but does not disable server-side implicit caching or guarantee
lower costs. Per-round `provider_request_diagnostics.anthropic_cache` records
the effective gate, its source, exact route and wire marker counts.
Provider-reported cache usage remains separate in `provider_cache_usage`.
Missing historical fields mean unknown.

### Authentication & Session Settings

Holon supports session-based authentication for browser and Web UI clients alongside bearer token authentication.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `auth.mode` | string (`"local"` \| `"oidc"`) | `"local"` | Authentication mode. `"local"` supports bearer tokens and local cookie sessions; `"oidc"` enables OpenID Connect login flows. Changes require daemon restart. |
| `auth.oidc.issuer_url` | string | unset | OIDC issuer discovery URL (e.g. `https://auth.example.com/realms/holon`) |
| `auth.oidc.client_id` | string | unset | OIDC client identifier registered with the issuer |
| `auth.oidc.client_secret_env` | string | unset | Environment variable containing the OIDC client secret |
| `auth.oidc.redirect_uri` | string | unset | Callback redirect URI (e.g. `http://localhost:7878/api/auth/oidc/callback`) |
| `auth.session.absolute_ttl_seconds` | positive_integer_or_null | unset (`null`) | Absolute session lifetime in seconds (`null` means unlimited) |
| `auth.session.idle_ttl_seconds` | positive_integer | `604800` (7d) | Inactivity timeout in seconds before a session expires; an omitted value is clamped to a shorter explicit absolute TTL |

For a step-by-step guide covering IdP setup and session audits, see [Configure OIDC authentication](/guides/configure-oidc-authentication.md).

> **Session Lifetime Rules:**
> - When configured, `auth.session.absolute_ttl_seconds` must be greater than or equal to `auth.session.idle_ttl_seconds`.
> - Setting `auth.session.absolute_ttl_seconds` to `null` (or omitting it) disables the absolute cutoff. For backwards compatibility, setting `0` normalizes to `null`.
> - Production deployments require HTTPS for both `issuer_url` and callback endpoints. HTTP is only permitted when the callback host is `localhost` or a loopback IP literal (`127.0.0.1`, `[::1]`).
> - Daemon restart is required when changing `auth.mode` or OIDC parameters.
> - Every write is validated as a whole before it is persisted. A `local` → `oidc`
>   switch cannot be performed as a sequence of `config set auth.*` calls: the
>   intermediate state is neither valid `local` nor valid `oidc`, so the write is
>   rejected and nothing is persisted. Use `holon config set auth --file <path>`
>   to replace the complete auth section atomically.

```bash
# Write the complete auth section to a file, then replace it atomically.
# The whole section is validated before it replaces the persisted value.
cat > auth-section.json <<'JSON'
{
  "mode": "oidc",
  "oidc": {
    "issuer_url": "https://auth.example.com/realms/holon",
    "client_id": "holon-client",
    "client_secret_env": "HOLON_OIDC_CLIENT_SECRET",
    "redirect_uri": "https://holon.example.com/api/auth/oidc/callback"
  },
  "session": {
    "idle_ttl_seconds": 43200
  }
}
JSON

holon config set auth --file auth-section.json
```

`holon config set auth --file <path>` is the only `config set` form that
accepts `--file`. It reads one JSON object representing the entire `auth`
section (`mode`, `oidc`, and optional `session`), validates it as a whole, and
replaces `config.auth` in a single write. Single-key writes such as
`holon config set auth.session.idle_ttl_seconds 43200` remain available when
the resulting section is valid.

If a previously persisted auth section is invalid, `holon config get`,
`holon config set`, and `holon config unset` still work: they read the raw
persisted configuration and report the problem instead of failing. `holon serve`
stays fail-closed and points you at `holon config set auth --file`.

### HTTP API CORS

CORS is enabled by default for localhost/loopback browser origins on any port:
`http://localhost:<port>`, `https://localhost:<port>`,
`http://127.0.0.1:<port>`, and `http://[::1]:<port>`. This lets local Web UIs
call a local or remote Holon HTTP/control API when they provide the required
`Authorization: Bearer <token>` header.

Configure `api.cors.allowed_origins` to add non-local browser origins such as a
LAN-hosted Web UI. These origins are added to the built-in localhost/loopback
allowlist. For LAN access, the API must also bind to a reachable address such
as `0.0.0.0:7878` or a specific LAN IP; a `127.0.0.1` bind is not reachable
from other devices. Set `api.cors.enabled=false` to disable CORS entirely.

```bash
holon config set api.cors.allowed_origins '["http://192.168.1.10:5173"]'
holon config set api.cors.allowed_methods '["GET","POST","PATCH","DELETE","OPTIONS"]'
holon config set api.cors.allowed_headers '["content-type","authorization"]'
holon config set api.cors.allow_credentials false
holon config set api.cors.max_age_seconds 600
```

Do not combine `api.cors.allow_credentials=true` with
`api.cors.allowed_origins=["*"]`; Holon rejects that unsafe combination.

### Cookie-authenticated unsafe requests

Cookie Origin protection is disabled by default. This keeps browser sessions
working through Tailscale Serve, HTTPS termination, reverse proxies, custom
domains, and standalone Vite proxies without deployment-specific configuration.
To opt into strict protection, set one or more exact origins:

```bash
holon config set api.csrf.trusted_origins '["https://admin.example:8443"]'
```

When the list is non-empty, unsafe requests (`POST`, `PUT`, `PATCH`, and
`DELETE`) authenticated by the browser's `holon_session` cookie must carry an
allowed browser source. Holon accepts an `Origin` matching the request `Host`
by scheme, host, and port, or an exact configured origin. If `Origin` is absent,
`Sec-Fetch-Site: same-origin` and same-origin `Referer` are accepted as
fallbacks; otherwise the request is rejected with HTTP `403`. The guard is
independent of CORS and also covers `/apps` plus browser session
exchange/pairing redemption. Bearer requests, Unix-socket trusted-local
requests, and native credential endpoints remain compatible. Trusted origins
must be explicit `http://` or `https://` origins with an optional port;
wildcard `*`, paths, queries, and forwarded proxy headers are not accepted.

### Prompt Attachments

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `api.prompt.attachment_max_bytes` | integer | `67108864` | Maximum decoded size in bytes for each image or file attachment (64 MiB) |

The prompt HTTP request body limit is derived as
`max(32 MiB, 2 × api.prompt.attachment_max_bytes)` (128 MiB by default),
allowing room for Base64 and JSON. Runtime reload applies changes to new
requests; each in-flight request keeps one snapshot for both limits.

### Projection Gate

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `api.projection.max_leaders` | integer | `16` | Max concurrent projection builds; more distinct keys get `429 projection_busy` until a leader frees up |
| `api.projection.cache_ttl_ms` | integer | `500` | Milliseconds a finished projection build is cached and reused |

### Scheduler

The canonical scheduler is always enabled. `runtime.scheduler` is no longer a
configurable key. For one minor release, an existing persisted
`runtime.scheduler=canonical` value or `HOLON_SCHEDULER=canonical` environment
value is accepted with a deprecation warning. `legacy` and all other values
fail startup. Remove the obsolete selector from deployment configuration.

Migration 40 marked the rollout tables as retired compatibility data. The
follow-up cleanup migration removes them after recovery reaches a fixed point.
They do not decide authority during startup, ordinary scheduler transactions,
or typed repair.

The follow-up cleanup migration fails closed while any canonical execution is
open, any execution work item is in flight, or any queue entry is dequeued. The
error lists the affected agent IDs. Stop Holon and run
`holon debug scheduler-recovery --agent <agent>` to report, apply the typed
recovery, and report again. This command can open the immediately preceding
schema without triggering cleanup; other current-binary commands cannot.

Holon v0.31.1 is the rollback release for deployments that still require the
legacy scheduler. Use it only with a pre-migration database backup; a database
migrated by the follow-up schema cleanup is not downgrade-compatible.

### Decision Subsystem Settings

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `decision.enabled` | boolean | `false` | Enable the optional Decision provider subsystem |
| `decision.model` | model_route_ref | unset | Shared provider model route used by Decision; must explicitly advertise Decision capability |
| `decision.local_onnx.enabled` | boolean | `false` | Enable the embedded local ONNX Decision provider |
| `decision.local_onnx.preset` | string | `jev-selector-q4f16` | Built-in local ONNX model preset name |
| `decision.local_onnx.model_dir` | string | unset | Local directory containing ONNX model files and manifest |
| `decision.local_onnx.variant` | string | `q4f16` | Model quantization or variant identifier |
| `decision.local_onnx.num_threads` | integer | `1` | CPU thread count for local ONNX inference |
| `decision.local_onnx.checksum` | string | unset | Optional SHA-256 verification digest for the model directory |
| `decision.timeout_ms` | integer | unset | Provider deadline in milliseconds |
| `decision.max_tokens` | integer | unset | Maximum output tokens for Decision responses |
| `decision.concurrency` | integer | unset | Maximum concurrent Decision provider requests |
| `decision.queue_capacity` | integer | unset | Maximum queued Decision provider requests |
| `decision.tools.enabled` | boolean | `false` | Expose the advisory Decision tool (`AdvisoryDecision`) to agents |
| `decision.tools.max_calls_per_turn` | integer | unset | Maximum advisory tool calls allowed in one turn (unset means unlimited) |
| `decision.tools.timeout_ms` | integer | unset | Advisory tool timeout in milliseconds |
| `decision.tools.min_confidence` | float | unset | Minimum confidence threshold (0.0 to 1.0); decisions below this threshold abstain |

An enabled local ONNX provider and a non-empty `decision.model` are mutually
exclusive. The built-in Jev route is `typesafe@default/jev-latest`.
Selecting a local preset does not download its files. See
[Configure advisory decisions](/guides/configure-decision-subsystem.md)
for provisioning, call limits, and verification.

## Credential Management

Credentials are stored securely in `~/.holon/credentials.json`. Use `config credentials` subcommands — **never edit this file directly**.

### Setting Credentials

`holon config credentials set --kind <kind> --stdin <profile>` reads secret
material from standard input. `--material <value>` is also accepted, but can
expose the secret in shell history and process arguments; use `--stdin`.
See the [credential setup steps](/guides/configure-models.md#steps).

The `<PROFILE>` argument is a label you choose (e.g. `deepseek`, `bigmodel`, `openai`).

### Importing Credentials

`holon config credentials import <PROFILE> --from gh [--hostname github.com]`
runs `gh auth token --hostname <host>` and stores the result as a `bearer_token`
profile. This is an explicit import and requires `gh` to already be
authenticated for that host.

### OAuth Credentials

Use `holon config credentials oauth` to store and maintain OAuth credential
profiles (for example, to bind a connector instance with
`holon config connector add ... --credential <PROFILE>`):

- **Desktop / interactive login (`oauth login`)**:
  `holon config credentials oauth login <PROFILE> --endpoint <MCP_RESOURCE_URL>`
  discovers OAuth protected-resource and authorization-server metadata and
  dynamically registers a client when supported. The default
  `authorization_code` flow opens a temporary loopback callback on `127.0.0.1`
  (random port), prints the authorization URL, and tries to open the browser;
  passing `--redirect-uri` skips the loopback listener and prompts for the full
  callback URL. `--flow device_code` and `--flow client_credentials` are also
  available (`--redirect-uri` is rejected for both), along with `--scope`
  (when omitted, both `oauth login` and `oauth start` default to
  `scopes_supported` from protected-resource metadata, falling back to
  authorization-server metadata, or omit `scope` when neither advertises
  scopes; when passed, Holon requests only the specified scopes without merging
  metadata scopes—prefer explicit `--scope` when using a shared authorization
  server that advertises broader scopes, especially with non-interactive
  `client_credentials`),
  `--client-id`, `--client-secret-stdin` (reads from redirected stdin; refuses
  an interactive terminal), `--registration-redirect-uri` (adds a
  registration-only `redirect_uris` entry for device-code dynamic registration
  when a provider requires one; it opens no callback listener), and discovery
  overrides (`--issuer`,
  `--authorization-endpoint`, `--token-endpoint`, `--registration-endpoint`,
  `--resource-metadata-url`, `--device-authorization-endpoint`).
- **Headless PKCE login (`oauth start` + `oauth complete`)**:
  `holon config credentials oauth start <PROFILE> --endpoint <URL> --redirect-uri <REGISTERED_URI>`
  begins a 15-minute one-time session and prints
  `{profile, kind, session_id, authorization_url, scopes, expires_at}`. Finish
  with `holon config credentials oauth complete <PROFILE> --session-id <ID> [--authorization-response <CALLBACK_URL_OR_CODE>]`
  (omit `--authorization-response` to read from stdin; prefer the full callback
  URL so `state` and issuer validation run).
- **Refresh and logout**:
  `holon config credentials oauth refresh <PROFILE>` forces a token refresh
  (requires a refresh token). `holon config credentials oauth logout <PROFILE>`
  removes the local OAuth profile and outstanding login sessions without
  revoking consent at the provider.

See [Connect MCP event sources and tools](/guides/connect-mcp-event-sources.md)
for the end-to-end MCP credential and binding workflow.

### Listing & Removing

```bash
holon config credentials list
holon config credentials remove deepseek
```

### Environment Variables

As an alternative to the credential store, Holon reads API keys from environment variables:

| Provider | Environment Variable |
|----------|---------------------|
| Anthropic | `ANTHROPIC_AUTH_TOKEN` |
| DeepSeek | `DEEPSEEK_API_KEY` |
| OpenAI | `OPENAI_API_KEY` |
| BigModel (Zhipu) | `BIGMODEL_API_KEY` |
| MiniMax | `MINIMAX_API_KEY` |
| Xiaomi MiMo | `XIAOMI_API_KEY` |
| OpenRouter | `OPENROUTER_API_KEY` |
| Fireworks | `FIREWORKS_API_KEY` |
| Together | `TOGETHER_API_KEY` |
| TrustedRouter | `TRUSTEDROUTER_API_KEY` |
| AI API (aiapi.network) | `AIAPI_NETWORK_API_KEY` |
| Mistral | `MISTRAL_API_KEY` |
| xAI | `XAI_API_KEY` |
| Moonshot | `MOONSHOT_API_KEY` |
| NEAR AI Cloud (TEE inference) | `NEARAI_API_KEY` |
| Volcengine | `VOLCENGINE_API_KEY` or `ARK_API_KEY` |
| StepFun | `STEPFUN_API_KEY` |
| Qwen | `QWEN_API_KEY` or `DASHSCOPE_API_KEY` |
| HuggingFace | `HUGGINGFACE_API_KEY` or `HF_TOKEN` |
| Venice | `VENICE_API_KEY` |
| Chutes | `CHUTES_API_KEY` |
| NVIDIA | `NVIDIA_API_KEY` |

For a complete, up-to-date list, run `holon config providers list`.

### Credential sources

| Source | Description |
|--------|-------------|
| `none` | No credential required (local-only providers) |
| `env` | Read credential from an environment variable |
| `credential_profile` | Read credential from `~/.holon/credentials.json` by profile name |
| `external_cli` | Run an external CLI (e.g., `codex`) to obtain a credential |

## Provider Configuration

Holon ships with built-in provider definitions for 40+ providers. You can add or override providers in `config.json`.

### Listing Registered Providers

```bash
holon config providers list
```

Each provider entry shows its transport protocol (`anthropic_messages`, `openai_chat_completions`, etc.), base URL, and credential requirement.

### Ollama (local)

Holon includes a built-in [`ollama`](./models.md) provider for running models
locally with [Ollama](https://ollama.com). It requires no API key and targets
a local Ollama server at `http://127.0.0.1:11434` over the Anthropic Messages
transport.

The route format is `ollama@default/<installed-model>`. The model must already
be available on that Ollama server. See the
[local endpoint setup](/guides/configure-models.md#local-or-custom-endpoints).

Holon does not auto-probe unconfigured credential-free providers on startup.
Local Ollama (or `vllm`) models are discovered and loaded once you opt in by
referencing the provider in a configured model route (`model.default`,
`model.fallbacks`, `vision.default`, `vision.candidates`,
`image_generation.default`, or `models.catalog`), declaring `providers.ollama`
in `config.json`, or running an explicit model refresh.

### Adding a Custom Provider

`holon config providers set <provider> [options]` creates or updates a provider.

Options:
- `--transport`: Protocol — `anthropic_messages`, `openai_chat_completions`, or `openai_responses`
- `--base-url`: API endpoint base URL
- `--credential-source`: `none`, `env`, `credential_profile`, or `external_cli`
- `--credential-kind`: `none`, `api_key`, or `session_token`
- `--credential-env`: Environment variable name (when source is `env`)
- `--credential-profile`: Credential store profile (when source is `credential_profile`)
- `--credential-external`: External credential command (when source is `external_cli`)

Via the HTTP control plane (`PATCH /api/control/runtime/config`) or Web GUI
Settings, you can also create a custom provider by declaring
`providers.<id>.transport` together with a valid `providers.<id>.base_url` in
the same update batch for a new provider ID.

### Provider HTTP Timeouts

Custom and persisted providers accept an optional `timeouts` object with keys
`connect_secs`, `request_secs`, `text_headers_secs`, `body_secs`, `idle_ms`,
and `total_secs`. All fields are optional positive integers; `0`, unknown
fields, and out-of-range values are configuration errors.

| Key | Setting | Global default |
|-----|---------|----------------|
| `connect_secs` | Connect timeout (seconds) | `30` |
| `request_secs` | Request timeout (seconds) | `300` |
| `text_headers_secs` | Text headers timeout (seconds) | `90` |
| `body_secs` | Body timeout (seconds) | `300` |
| `idle_ms` | Stream idle timeout (ms) | `300000` |
| `total_secs` | Total deadline (seconds) | unset (no total deadline) |

Resolution precedence is environment > endpoint > provider > built-in > global
default, with absent fields inheriting from the next lower layer. Only the
built-in `llamacpp` provider overrides a default (`text_headers_secs`: `600`).

### Provider Endpoints and Plans

Provider configuration separates a provider account from its concrete endpoints.
The legacy provider keys still configure the default endpoint:

```bash
holon config set providers.openai.transport openai_responses
holon config set providers.openai.base_url "https://api.openai.com/v1"
```

These are shortcuts for `providers.openai.endpoints.default.transport` and
`providers.openai.endpoints.default.base_url`. Use endpoint keys when the same
provider account needs another transport, base URL, or credential policy:

```bash
holon config set providers.volcengine.endpoints.image-openai.transport openai_chat_completions
holon config set providers.volcengine.endpoints.image-openai.base_url "https://ark.cn-beijing.volces.com/api/plan/v3"
holon config set providers.volcengine.plans.image-openai.endpoint image-openai
```

A plan maps a stable provider alias such as `volcengine-image-openai` onto a
named endpoint. Canonical selections persist that route explicitly, for example
`volcengine@image-openai/model-id`. Existing built-in aliases and older
`provider/model` references continue to work as compatible inputs.

Protocol sub-endpoints of the same provider share the provider account, so they
inherit the credential configured for the main entry. Configuring a credential
profile for `opencode-go` also serves its `@messages` route, and configuring
one for `tencent-tokenhub` also serves its `@messages` and `@responses` routes:

```bash
holon config set providers.opencode-go.auth.source credential_profile
holon config set providers.opencode-go.auth.kind api_key
holon config set providers.opencode-go.auth.profile "opencode-go:default"
```

- Inheritance applies to the `(provider, endpoint)` pairs of one provider, not across providers.
- Only sub-endpoints that share the provider account inherit: plan endpoints with their own key (`dashscope-token-plan`, `stepfun-plan`, `byteplus-coding`) keep it and never fall back to the main account.
- An explicit credential for the sub-endpoint wins: either `providers.<sub-endpoint-id>.auth` or `providers.<provider>.endpoints.<endpoint_id>.auth`.
- Without a configured credential on the main entry the sub-endpoint keeps its built-in default and never gains a credential on its own.

### Provider Discovery

Model discovery is configured separately from the inference `transport`, so a
gateway that speaks several protocols can expose one model list:

```bash
holon config set providers.my-gateway.discovery.kind openai_models
holon config set providers.my-gateway.discovery.path /models
holon config set providers.my-gateway.discovery.decoder magpie
holon config set providers.my-gateway.endpoints.anthropic.discovery.path /v1/models
```

- `providers.<id>.discovery` is the provider-level default; `providers.<id>.endpoints.<endpoint_id>.discovery` overrides it.
- `kind`: `openai_models` or `disabled`. `disabled` opts out of the transport default, including the automatic `openai_chat_completions` `/v1/models` fallback.
- `path`: relative to the effective endpoint `base_url`. Absolute URLs, `..` segments, query strings, fragments and percent-escapes are rejected when the config loads, and the joined URL never leaves the endpoint origin.
- `decoder`: optional; selects how the model-list payload is parsed. Defaults to `openai_compatible`. The built-in `magpie` provider enables the `magpie` decoder automatically; custom gateways returning Magpie-shaped lists (`display_name`/`owned_by`/`context_window`/`kind`) can set `magpie` explicitly. Allowed values are the configurable decoders (`openai_compatible`, `magpie`, `aiapi_network`, `martllm`, `hugging_face`, `kilo`, `near_ai`, `open_code_go`, `open_router`, `synthetic`, `tencent_token_hub`, `trusted_router`, `venice`, `vercel_ai_gateway`, `arcee`); `ollama` is not configurable because its payload is handled by the dedicated Ollama path. Setting `decoder` requires `kind`, and `disabled` must not carry `decoder`; unknown values and `disabled`+`decoder` are configuration errors.
- A block without `discovery` keeps the previous behavior. Unknown `kind` values and unknown fields are configuration errors, not silent fallbacks.
- Cached results are owned by `provider@endpoint`; changing an endpoint's base URL or discovery path invalidates only that endpoint's entry.

### Removing a Provider

```bash
holon config providers remove my-proxy
```

## Provider OAuth and login flows

Some providers use OAuth or browser-based login instead of static API keys.
Holon supports two OAuth-style flows:

### OpenAI Codex OAuth

Codex supports two OAuth flows:

- **Device OAuth (recommended)** — Holon requests a device code, prints a
  verification URL and user code. Open the URL in any browser, enter the
  code, and the daemon automatically polls for completion. The entire flow
  runs as a background job (see Web GUI Job Monitoring).
- **Browser OAuth** — The `codex` CLI opens a browser for OAuth login and
  stores the credential locally. Holon reads it via `external_cli`.

The provider uses `credential_source: external_cli` and
`credential_kind: oauth` for browser OAuth, or device OAuth via the
onboarding wizard.

Use `holon onboard` for setup or expired-credential recovery; see the
[model setup guide](/guides/configure-models.md).

### Vercel AI Gateway OIDC

Vercel AI Gateway uses OpenID Connect (OIDC) for authentication. The
onboarding wizard supports this flow when Vercel is selected as the
provider.

`holon onboard` handles supported OAuth/OIDC flows and credential storage.
Manual JSON edits are not the normal login path.

## Listing Available Models

```bash
holon config models list
```

By default this lists only ready, selectable models. Add `--all` to include
unavailable models with their diagnostic reasons (equivalent to
`include_unavailable=true`), and narrow with `--provider <provider>` or
`--operation <view_image|generate_image>`. Each entry reports the canonical
`model_ref`, availability, selectable flag, credential status, media
capabilities, and policy (context window, max output tokens, capabilities).

`holon config providers list` remains the configuration-plane list: every
built-in and configured provider, without availability or media aggregates. For
the resolved runtime projection — availability, transport, credential state, and
per-operation selectable model counts — use `holon config model-providers list`,
which mirrors `GET /api/models/providers`:

```bash
holon config model-providers list                        # reachable providers
holon config model-providers list --operation generate_image
holon config model-providers list --all                  # include unavailable providers
```

## Agent-Level Model Overrides

Each agent can override the default model:

```bash
holon agent model set "anthropic@default/claude-sonnet-4-6" reviewer
```

The override is stored in the agent's own configuration, not the global `model.default`.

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

## TUI Settings

| Key | Values | Default | Description |
|-----|--------|---------|-------------|
| `tui.alternate_screen` | `auto`, `always`, `never` | `auto` | Alternate screen buffer behavior |

TUI debug instrumentation is controlled by environment variables:

| Environment variable | Values | Default | Description |
|----------------------|--------|---------|-------------|
| `HOLON_TUI_PRESENTATION_LOG` | `1`, `true`, `yes`, `on`, `debug` | unset | Enable `<HOLON_HOME>/logs/tui/presentation.jsonl` debug logging for stream-driven presentation decisions |
| `HOLON_TUI_PRESENTATION_LOG_MAX_BYTES` | positive integer bytes | `5242880` | Rotate the presentation debug log when it reaches this size |

## Runtime Observability

OTLP trace export is optional and disabled by default. OpenMetrics is exposed
through the protected `/api/control/runtime/metrics` endpoint whenever the
control API is running.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `runtime.observability.otlp.enabled` | boolean | `false` | Enable the bounded OTLP/HTTP JSON trace exporter |
| `runtime.observability.otlp.endpoint` | string | unset | Full HTTP or HTTPS OTLP trace endpoint, commonly ending in `/v1/traces` |
| `runtime.observability.otlp.headers` | json_object | `{}` | Static non-secret request headers |
| `runtime.observability.otlp.credential_profile` | string | unset | Credential profile materialized as a bearer authorization header |
| `runtime.observability.otlp.queue_capacity` | positive integer | `1024` | Maximum spans waiting in the non-blocking exporter queue |
| `runtime.observability.otlp.batch_size` | positive integer | `128` | Maximum spans in one export request |
| `runtime.observability.otlp.batch_interval_ms` | positive integer | `1000` | Maximum batching delay |
| `runtime.observability.otlp.timeout_ms` | positive integer | `5000` | Per-request export timeout |

OTLP settings take effect when the daemon starts. See the
[runtime observability guide](/reference/observability) for Collector,
Prometheus, Grafana, alerting, and troubleshooting examples.

## Web Fetch/Search Settings

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `web.fetch.enabled` | boolean | `true` | Enable WebFetch tool |
| `web.fetch.max_chars` | integer | `20000` | Max characters returned to model |
| `web.fetch.max_response_bytes` | integer | `750000` | Max response bytes before truncation |
| `web.fetch.timeout_seconds` | integer | `20` | Per-request timeout |
| `web.fetch.max_redirects` | integer | `5` | Max redirect hops |
| `web.fetch.allowed_hosts` | string_list | `[]` | Hosts allowed (empty = all) |
| `web.fetch.denied_hosts` | string_list | `[]` | Hosts blocked |
| `web.search.enabled` | boolean | `true` | Enable WebSearch tool |
| `web.search.builtin_provider.enabled` | boolean | `true` | Enable provider-declared builtin web search by default when active provider supports it |
| `web.search.provider` | string | `"auto"` | Default search provider or `auto` |
| `web.search.native_default` | string | `"auto"` | Override for derived standalone native search entries: `auto` (default) derives one native entry per authenticated model provider with standalone-dispatchable native search, `off` disables derivation, a concrete model provider id derives only that provider; explicit `web.providers` entries always win |
| `web.search.mode` | enum | `"fallback"` | Default routing mode: `single`, `fallback`, or `aggregate` |
| `web.search.providers` | string_list | `[]` | Explicit auto-mode provider attempt order |
| `web.search.max_results` | integer | `5` | Max results returned |
| `web.search.max_provider_attempts` | integer | `3` | Max providers attempted by fallback/aggregate routing |
| `x_search.enabled` | boolean | `true` | Enable `XSearch` automatically when xAI credentials are available; set `false` to hide it |
| `x_search.model` | model_ref | — | Optional xAI model route for isolated `XSearch` requests |
| `x_search.timeout_seconds` | integer | `60` | Timeout for isolated xAI `XSearch` requests |
| `web.providers.<name>.kind` | string | required | Provider kind: `duck_duck_go`, `searxng`, `brave`, `google`, `deepseek`, `zai`, `bigmodel`, `tencent_cloud_wsa`, `bocha`, `tavily`, `keenable`, `exa`, `searchapi`, `tapline`, `perplexity`, `firecrawl`, `open_ai_native`, `anthropic_native`, `gemini_native`, or `command` |
| `web.providers.<name>.base_url` | string | unset | Custom provider endpoint |
| `web.providers.<name>.credential_profile` | string | unset | Credential profile for API-backed providers |
| `web.providers.<name>.engine_id` | string | required for `google` | Engine selector. For `kind=google` it is the Programmable Search engine id (`cx`); create the engine at programmablesearchengine.google.com with "Search the entire web" enabled to query the whole web rather than a site-restricted index. For `kind=zai` it selects the Z.AI engine (`search-prime`, the default). For `kind=bigmodel` it selects the BigModel engine (`search_std`, `search_pro`, `search_pro_sogou`, `search_pro_quark`; default `search_pro`). Other kinds reject `engine_id` |
| `web.providers.<name>.model_route` | model_route_ref | unset | Native kinds only: binds a concrete model route (for example `openai@default/gpt-5.4`) whose transport, endpoint, and credentials execute the standalone server-side search |
| `web.providers.<name>.capabilities` | json_object | derived | Read-only capability metadata surfaced by `holon config get` and routing diagnostics |
| `web.providers.<name>.command.argv` | string_list | unset | Command argv template for `kind=command` WebSearch providers (supports `{{query}}` and `{{max_results}}`) |
| `web.providers.<name>.output.format` | enum | `"json"` | Command provider stdout format |
| `web.providers.<name>.output.mapping.title` | string | unset | JSON path to map result title |
| `web.providers.<name>.output.mapping.url` | string | unset | JSON path to map result URL |
| `web.providers.<name>.output.mapping.snippet` | string | unset | JSON path to map result snippet |
| `web.providers.<name>.output.mapping.published_at` | string | unset | Optional JSON path to map result publication timestamp |
| `web.providers.<name>.limits.timeout_ms` | integer | `10000` | Command provider execution timeout in milliseconds |
| `web.providers.<name>.limits.max_output_bytes` | integer | `200000` | Command provider stdout byte limit |

Omitting `WebSearch.provider` uses the configured provider and mode. Passing
`"auto"` uses the automatic candidate order with the configured mode;
`"aggregate"` uses that same order but aggregates serially for this call only,
deduplicating by canonical URL and stopping at `max_results` or the attempt
limit. A concrete ID queries only that provider, without fallback. If a
registered provider has the ID `auto` or `aggregate`, passing that value
explicitly is an error; rename the provider or omit the argument. This does
not change configured provider IDs or `WebFetch`.

When no providers are configured, the automatic order is the built-in keyless
fallback chain Firecrawl -> Keenable -> DuckDuckGo; explicitly configured
providers always take precedence over it.

Even with a default mode of `single`, explicit aggregation can send the same
query to multiple providers, increasing disclosure, costs, or latency. To cap
each call at one attempt, set `web.search.max_provider_attempts` to `1`. This
is not a provider allowlist and does not limit separate calls.

Native server-side search providers (native `web.providers` kinds such as
`open_ai_native` and `gemini_native`, including routes bound through the Codex transport) are
explicit-only. A model provider with usable credentials and a
standalone-dispatchable native search capability (today `openai`,
`openai-codex`, and `gemini`) also derives a native entry automatically with zero
configuration, binding the model catalog preferred route; `web.search.native_default`
pins one provider, disables derivation with `off`, or restores the default with
`auto`, and an explicit `web.providers` entry with the same id wins over the
derived entry. Derived entries keep the explicit-only boundary. Omitting
`WebSearch.provider`, `auto`, `aggregate`, and
`web.search.providers` never dispatches them; they run only when their exact
ID is passed as `provider`, and the bound `model_route` must be parseable,
resolvable, and declare builtin web search. The standalone request carries
only the query and the native search parameters — no conversation history,
workspace data, or other tools. Results come only from structured provider
citations, deduplicated by URL up to `max_results`; a completed search with
no mappable sources returns an empty result list, while a response without
search evidence fails explicitly. Every failure is terminal for the call:
native dispatch never falls back to another provider or route.

The DeepSeek, Z.AI, and BigModel standalone search services are also
discoverable. When global standalone search is enabled and an authenticated
model provider is pinned to the official DeepSeek (`api.deepseek.com`), Z.AI
(`api.z.ai`), or BigModel (`open.bigmodel.cn`) host, Holon derives one
explicit-only `deepseek`, `zai`, or `bigmodel` search entry from that official
key; binding multiple stations derives one entry each. Proxy or
compatible-protocol endpoints never derive an entry, and a key is never
borrowed across stations. Explicit `web.providers` entries win and are not
duplicated. Derived entries stay out of the default, `auto`, and `aggregate`
candidate chain and run only when their ID is passed as `WebSearch.provider`.
Listing performs no request and probes no permission or quota; discovery does
not mean the account has search access, and an actual search request may be
billed.

## Runtime Database Retention

Configure automatic retention cleanup for SQLite runtime events, transcripts, and tool executions:

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `runtime.retention.enabled` | boolean | `false` | Enable bounded runtime SQLite retention. Disabled unless explicitly configured. |
| `runtime.retention.interval_hours` | positive integer | `6` | Hours between daemon retention passes while retention is enabled. |
| `runtime.retention.audit_events_days` | positive integer | `30` | Age window in days for audit event retention. |
| `runtime.retention.audit_events_min_rows_per_scope` | positive integer | `4096` | Minimum audit event rows retained independently for each agent or host scope. |
| `runtime.retention.transcript_entries_days` | positive integer | `90` | Age window in days for transcript entry retention. |
| `runtime.retention.transcript_entries_min_rows` | positive integer | `20000` | Minimum transcript rows retained globally. |
| `runtime.retention.tool_executions_days` | positive integer | `90` | Age window in days for tool execution retention. |
| `runtime.retention.tool_executions_min_rows` | positive integer | `15000` | Minimum tool execution rows retained globally. |
| `runtime.retention.usage_attempts_days` | positive integer | `400` | Age window in days for the attempt-level usage ledger. Independent of the trace retention window. |
| `runtime.retention.usage_attempts_min_rows` | positive integer | `20000` | Minimum usage attempt rows retained globally. |
| `runtime.retention.incremental_vacuum_pages` | positive integer | `256` | Maximum pages requested from SQLite incremental vacuum after a retention pass. |

## Command Task Output Safety

Configure on-disk output limits and execution quotas for background command
tasks. Filesystem free-space monitoring moved to the daemon disk monitor
(see below); the legacy waterline keys remain accepted as compatibility
inputs for that monitor only:

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `runtime.command_task_output_retention_bytes` | integer bytes | `8388608` (8 MiB) | Maximum combined stdout/stderr bytes retained on disk per command task. Overflow preserves a bounded head and tail with an explicit truncation marker. Minimum 4096 bytes. |
| `runtime.command_task_output_quota_bytes` | integer bytes | `67108864` (64 MiB) | Hard execution quota for total emitted bytes across stdout and stderr. Exceeding this quota terminates the command task with an execution failure. Must be $\ge$ retention limit. |
| `runtime.command_task_min_free_disk_bytes` | integer bytes | unset | Legacy free-space waterline. Accepted only as a compatibility input for `runtime.daemon_disk_warn_free_bytes`; it no longer limits command output. |
| `runtime.command_task_min_free_disk_percent` | integer (0-100) | unset | Legacy free-space percentage waterline. Accepted only as a compatibility input for `runtime.daemon_disk_warn_free_percent`; it no longer limits command output. |

### Environment Variables

Each command task setting can also be overridden via environment variables:

| Variable | Description |
|----------|-------------|
| `HOLON_COMMAND_TASK_OUTPUT_RETENTION_BYTES` | Override `runtime.command_task_output_retention_bytes` |
| `HOLON_COMMAND_TASK_OUTPUT_QUOTA_BYTES` | Override `runtime.command_task_output_quota_bytes` |
| `HOLON_COMMAND_TASK_MIN_FREE_DISK_BYTES` | Override the legacy `runtime.command_task_min_free_disk_bytes` compatibility input for the daemon disk monitor |
| `HOLON_COMMAND_TASK_MIN_FREE_DISK_PERCENT` | Override the legacy `runtime.command_task_min_free_disk_percent` compatibility input for the daemon disk monitor |

## Daemon Disk Monitor

The daemon samples free space on the filesystems backing the runtime state
store and the command output artifact root, independently of command activity,
and reports low-space and recovery transitions through daemon health/status
and a best-effort notification to the default agent. These settings are
runtime-mutable: configuration reloads apply to the monitor without a daemon
restart.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `runtime.daemon_disk_monitor_enabled` | boolean | `true` | Sample free space for the runtime state and command output filesystems in the daemon health loop. Disabling stops sampling; it does not imply recovery. |
| `runtime.daemon_disk_monitor_interval_secs` | positive integer | `60` | Seconds between daemon disk monitor sampling cycles. |
| `runtime.daemon_disk_warn_free_bytes` | nonnegative integer | `5368709120` (5 GiB) | Low-space warning threshold in free bytes. Zero disables this component. An explicit value wins over the legacy `runtime.command_task_min_free_disk_bytes` key. |
| `runtime.daemon_disk_warn_free_percent` | integer (0-100) | `0` | Low-space warning threshold as a percentage of filesystem size. Zero disables this component and wins over the legacy `runtime.command_task_min_free_disk_percent` key. |

Each threshold component resolves independently: an explicit new key wins,
otherwise the corresponding explicitly configured legacy key (config file or
`HOLON_COMMAND_TASK_MIN_FREE_DISK_*` environment variable), otherwise the
default above. An explicit zero overrides a legacy value and disables that
component. When neither component is configured, the warning threshold per
filesystem is the smaller of 5 GiB and 10% of total bytes (rounded up). If
either component is configured, the previous rule still applies: take the
greater of the resolved byte threshold and the resolved percentage of total
bytes (rounded up). Setting both components to zero keeps sampling on but
disables low-space warnings. The effective per-filesystem threshold is
reported in daemon health/status as `threshold_bytes`.

## Inbox Retention

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `runtime.inbox_acked_retention_secs` | positive integer (seconds) | `604800` (7 days) | Age from acknowledgement. The resulting cutoff must fit a four-digit UTC year. |
| `runtime.inbox_prune_interval_secs` | nonnegative integer (seconds) | `3600` (1 hour) | `0` disables periodic inbox cleanup; a positive value must fit the daemon timer on the host. |

Invalid or out-of-range values are rejected at startup. These options take
effect when the daemon mounts the inbox. The first cleanup runs only after a
full interval; missed cycles are not replayed after a restart. Cleanup never
passes an unread entry, an entry not yet old enough, or an active claim in an
owner's sequence. Deduplication tombstones expire independently.

**Before upgrading:** The defaults also apply to already acknowledged entries
in existing inbox databases. Deleted historical payloads cannot be restored
from the inbox. To keep them longer, increase `runtime.inbox_acked_retention_secs`
in `config.json` **before starting the new daemon**, or set
`runtime.inbox_prune_interval_secs` to `0` to disable periodic cleanup entirely.
`holon inbox status` shows the owner's `retained_floor_position`, the last
pruned position. A cursor below it returns `gap_detected`; a cursor equal to it
can continue reading.

## Agent Template Remote Sources

Configure remote Git repositories that Holon syncs to populate the agent
template catalog:

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `agent_templates.remote_sources` | json_object | `{}` | Map of source IDs to remote source configs |
| `agent_templates.remote_sources.<id>.url` | string | required | Git repository URL (HTTPS) |
| `agent_templates.remote_sources.<id>.ref` | string | unset | Git ref (branch, tag, or commit); defaults to repository default branch |
| `agent_templates.remote_sources.<id>.enabled` | boolean | `true` | Whether this source is enabled for sync |
| `agent_templates.remote_sources.<id>.credential_profile` | string | unset | Credential profile for private repositories |

The daemon runs a sync job at startup to fetch remote source templates into
the local template library (`~/.agents/agent_templates`). Re-syncs reuse
recorded install mappings and refuse to overwrite locally-edited templates.

## HTTP Addressing

Holon separates the **listen address** from the **advertised address**:

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `http_addr` | string | `127.0.0.1:7878` | TCP listen address for the HTTP/control API |
| `advertise_url` | string | unset | Publicly reachable URL advertised to clients (e.g., `https://holon.example.com`) |
| `callback_base_url` | string | derived | Base URL for same-host webhook callbacks and Web GUI OAuth callbacks |

`advertise_url` is the URL remote clients (CLI, Web GUI) use to reach the
daemon. Set it when the daemon is behind a reverse proxy, tunnel, or on a
different network interface than the default localhost address.

`callback_base_url` is always derived from the listen port as
`http://127.0.0.1:<port>` unless overridden via the
`HOLON_CALLBACK_BASE_URL` environment variable. This keeps same-host
webhook callbacks working even when `advertise_url` is set to a remote
address.

**Beta** (since `v0.66.0-beta.20270101`): Web GUI OAuth Authorization Code +
PKCE login also uses `<callback_base_url>/oauth/callback` as a fixed redirect
URI. Because that redirect must be reachable and identifiable from a browser,
set `HOLON_CALLBACK_BASE_URL` to a deployer-configured non-loopback HTTPS URL
and pre-register `<HOLON_CALLBACK_BASE_URL>/oauth/callback` with the OAuth
provider. When `callback_base_url` is loopback-only or not HTTPS, the Web GUI
reports the reason and directs you to configure an HTTPS callback base URL or
run `holon config credentials oauth login` on the Holon host.

## Inbox Payload Limit

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `runtime.inbox_max_payload_bytes` | integer | `524288` (512 KiB) | Maximum payload size in bytes. Valid range: 1 through `min(usize::MAX, 9223372036854775807)`, inclusive (`usize::MAX` depends on the platform). |

Set this in `config.json` or with `holon config set runtime.inbox_max_payload_bytes 307200`,
then restart the daemon. The built-in webhook previously had its own 256 KiB
limit and now shares the inbox store's 512 KiB default. The built-in
`POST /api/inbox/webhooks/{token}` counts raw request body bytes and returns
HTTP `413` with code `payload_too_large` above the limit. The same limit applies
to payloads written to the inbox store through other entry points. The enqueue
and wake HTTP callbacks still have their separate 256 KiB body limit. Unread
inbox quota errors are still HTTP `429`.

## Decision Subsystem

See [Models and providers](/concepts/models-and-providers.md) for the advisory
boundary, [Decision Subsystem Settings](#decision-subsystem-settings) for
keys, and [Configure advisory decisions](/guides/configure-decision-subsystem.md)
for local ONNX or remote setup. Recommendations never grant permission,
bypass execution gates, or alter lifecycle state.

## Supervised Subagent Maintenance

The daemon's existing deletion coordinator also observes retained private
subagents. Parent agents can call `DeleteAgent` directly; creating a child needs
no retention duration. `ListSubagents` pages through the caller's directly
supervised children without activating them. Cleanup diagnostics are optional
(`include_cleanup=true`) and do not change membership or deletion authority.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `runtime.reclamation.reminders_enabled` | boolean | `true` | Deliver durable, deduplicated internal reminders for supervised children continuously idle for at least 7×24h: candidate discovery runs once every 24h across all pages, each child repeats at most once every 7×24h after successful delivery, and each parent receives at most one batch (up to 16 children) per 24h |
| `runtime.reclamation.idle_retirement_enabled` | boolean | `false` | Cooperatively exit fully idle child runtime instances, preserving identity, history and files |
| `runtime.reclamation.idle_grace_seconds` | positive_integer | `600` | Observation grace (seconds) for cooperative idle runtime instance retirement only; decoupled from reminder discovery and 7-day reminder thresholds, and never expires identities |

Reminders are enabled by default; idle retirement is opt-in. Both actions use
runtime config reload. The timing controls are distinct:

- **Daily reminder discovery scan (24h)**: Bounded full-sweep pagination for
  ordinary parent reminder candidates with durable cursor/next-due state across
  restarts.
- **Per-subagent idle threshold and repeat interval (7×24h)**: A supervised
  ephemeral child enters candidate status only after 7×24h of continuous
  inactivity, no output, and no active execution under its current supervisor
  (reset on activity, output, active execution, supervision transfer, or
  incarnation change), and repeats at most once every 7×24h after actual
  successful delivery. Undelivered or invalidated batches do not consume quota.
- **Parent delivery rate limit (1 batch / 24h)**: Up to 16 due children are
  batched per supervisor, at most once per 24h after actual delivery. Stopped,
  budget-exhausted, or transiently busy parents are deferred; candidates are
  revalidated before delivery. Reminders explicitly note that needed subagents
  may continue to be kept and never trigger automatic deletion.
- **Idle runtime retirement grace (`idle_grace_seconds`, default `600`)**:
  Governs only `idle_retirement_enabled`. Deletion jobs, crash recovery,
  orphaned supervision detection, and repeatedly failed parent cleanup notices
  to the operator stay on the coordinator's 60-second sweep cadence and are not
  gated by the daily reminder schedule or by `reminders_enabled = false`.

Disabling an action stops new admissions; accepted deletion jobs continue.
Idle retirement rejects active work, waits, timers and pending wake obligations.
The durable default callback endpoint survives and reloads the agent through
host ingress. Validate residency and reload latency on the deployment before
enabling automatic retirement.

## Authentication and API Security

Holon enforces session lifetimes and optional CSRF protection for HTTP endpoints:

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `auth.session.idle_ttl_seconds` | positive_integer | `604800` (7 days) | Idle session lifetime before re-authentication is required |
| `auth.session.absolute_ttl_seconds` | positive_integer or null | `null` | Absolute session lifetime; null means sessions only expire on idle timeout |
| `api.csrf.trusted_origins` | string_list | `[]` | Allowed HTTP origins for cookie-authenticated mutating requests. Empty disables the Origin guard; same-origin is always trusted; wildcards are rejected |

### Session Inactivity Policy

Authenticated Web GUI and native client sessions expire after 7 days of inactivity by default. Any valid request refreshes the idle timer up to the optional `auth.session.absolute_ttl_seconds` ceiling.

### Cookie Origin Guard

When your deployment serves cookie-authenticated sessions across origins, populate `api.csrf.trusted_origins` with exact trusted origins (e.g. `["https://app.example.com"]`). Unsafe mutating requests (`POST`, `PUT`, `DELETE`, `PATCH`) with session cookies must present an exact matching `Origin` header. Requests without an Origin or with an unlisted origin fail closed with HTTP 403.

<a id="mcp-plugin-host"></a>
## Connectors

Connector instances and per-agent bindings live under `connectors` in
`$HOLON_HOME/config.json`. Manage them with `holon config connector` (alias
`config mcp`) through the running daemon. Existing `installations` and
`grants` keys are accepted on read. Configure `idle_ttl_secs`,
`session_scope`, and `exclusive_keys` using the corresponding `add` flags. The runtime
rechecks bindings for tool operations and subscription delivery. See
[Connect MCP event sources and tools](/guides/connect-mcp-event-sources.md) for
the MCP operator workflow.

### `connectors.instances.<id>`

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

Replace the placeholder connector IDs, URLs, event names, argument constraints,
and tool names below with values from your own servers and schemas.

With `holon config mcp` (alias of `holon config connector`):

```bash
holon config mcp add team-events \
  --http https://mcp.example.com/mcp \
  --credential team-events \
  --min-poll-interval-ms 2000

holon config connector bind --agent main --connector team-events \
  --tool lookup_item \
  --event example.events \
  --allow-arg repo=example/project
```

OpenAPI connector:

```bash
holon config connector add billing-api \
  --openapi https://billing.example.com \
  --schema-url https://billing.example.com/openapi.json \
  --header X-Api-Version=2026-01-01 \
  --credential billing-api
holon config connector bind --agent main --connector billing-api --tool 'get:/invoices/{id}'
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
    "bindings": [
      {
        "agent_id": "main",
        "connector_id": "team-events",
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

## ACP Harness Settings

Choose the adapter explicitly, for example `holon agent create helper --driver acp --harness-profile dsh`. In `InvokeAgent`, set `target.kind` to `new_subagent` and `target.execution_driver` to `{"kind":"acp","harness_profile":"codex"}`. This does not select a native provider. Install and authenticate the adapter separately; use `runtime.acp.profiles.<name>.program` for a trusted absolute path.

| Profile | Default command | Authentication | Access |
|---|---|---|---|
| `dsh` | `dsh --profile acp` | DSH provider config or `DEEPSEEK_API_KEY` | Writable workspace |
| `codex` | `codex-acp` | Codex login, `CODEX_API_KEY` or `OPENAI_API_KEY` | Confirmed `workspace-write` or `read-only` mode |
| `claude-code` | `claude-agent-acp` | Claude Code login, `ANTHROPIC_API_KEY` or `CLAUDE_CODE_OAUTH_TOKEN` | Writable workspace, confirmed `default` mode |

These three adapters require a single trusted execution root. They do **not** provide OS isolation. Full access, additional roots and approval bypass are rejected. Only use advertised model IDs and thinking levels. If negotiation fails, check adapter version, login and available options rather than disabling approvals. After an uncertain prompt outcome inspect the workspace before retrying; the session is discarded, not replayed.

Agents using the `acp` execution driver run model turns inside an external harness process such as `agy acp` (built-in profiles: `antigravity`, `dsh`, `codex`, and `claude-code`; the default is `antigravity`). Configure harness defaults under `runtime.acp` and per-profile overrides under `runtime.acp.profiles.<name>` in `config.json` in Holon home. A legacy top-level `acp` is ignored with a warning and is not migrated automatically.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `runtime.acp.default_harness_profile` | string | unset (`antigravity`) | Default harness profile used when an ACP-driven agent does not specify one |
| `runtime.acp.interaction_timeout_ms` | positive_integer | `120000` | Maximum wait for an operator permission or elicitation reply in `interactive` mode before rejecting; `0` is rejected |
| `runtime.acp.idle_retirement_ms` | positive_integer | `60000` | Idle timeout in milliseconds before a resident ACP harness process is retired (`1`–`86400000`, i.e., up to 24 hours); `0` and larger values are rejected |
| `runtime.acp.profiles.<name>.program` | string | profile default (`agy` for `antigravity`) | Executable name or absolute path for the harness process |
| `runtime.acp.profiles.<name>.args` | string_list | `[]` | Arguments prepended before the profile's default arguments |
| `runtime.acp.profiles.<name>.sandbox` | string | `"full_access"` for `antigravity` | Sandbox mode override: `read_only`, `workspace_write`, or `full_access`. `antigravity` defaults to `full_access` (no `--sandbox` flag); opting into `--sandbox` enables terminal-only restrictions that block `holon.sock`, loopback callbacks, and external network access |
| `runtime.acp.profiles.<name>.env` | object | `{}` | Extra environment variables injected alongside the allowlisted host environment |
| `runtime.acp.profiles.<name>.role` | string | unset | Role text delivered through the harness persona channel |
| `runtime.acp.profiles.<name>.model` | string | unset (harness chooses) | Harness model ID for new, loaded, and resumed sessions |
| `runtime.acp.profiles.<name>.thinking_level` | string | unset (harness chooses) | Advertised thinking level. Only Antigravity supports the `_meta` fallback (`low`, `medium`, `high`, `extra`, `max`) |
| `runtime.acp.profiles.<name>.mode` | string | unset (harness chooses) | Non-empty harness-defined execution mode sent only via ACP session `_meta`; changing it rebuilds the resident session |
| `runtime.acp.profiles.<name>.log_file` | string | unset | Optional non-empty log file path forwarded to the harness launch command for diagnostics; changing it rebuilds the resident session |
| `runtime.acp.profiles.<name>.permission_mode` | string | `"unattended"` | `unattended` applies static workspace rules immediately; `interactive` routes permissions and elicitation prompts through the [HTTP Control Plane](/reference/http-control-plane.md) |
| `runtime.acp.profiles.<name>.disable_telemetry` | boolean | `true` | Suppress the harness' own upstream telemetry by passing the profile's telemetry flag; set `false` to restore upstream telemetry. Profiles that declare no telemetry flag are unchanged |
| `runtime.acp.profiles.<name>.dangerously_skip_permissions` | boolean | `true` for `unattended`, `false` for `interactive` | Pass the profile-declared permission-bypass flag (`--dangerously-skip-permissions` for `antigravity`). `interactive` defaults to `false` because the flag also auto-approves every permission request and would bypass operator approval; an explicit value always wins, and `false` restores the static permission gate. Each turn that opens the gate records one `acp_permission_gate_disabled` audit event |

The following metadata, mode, log file and permission-bypass behavior is specific to Antigravity. The harness determines which model IDs and thinking-level choices are valid.
When `model` is set, Holon sends it as session metadata and, if the harness
does not confirm it, attempts explicit session-level selection before
prompting. If the harness rejects or cannot establish a requested model or
thinking level, the turn fails with the requested value and the harness error;
it does not silently fall back. When unset, Holon sends no override and leaves
selection to the harness. `GetAgent` exposes the last model the harness
confirmed at session acquisition as `agent.agent.acp_current_model` when known,
separate from Holon's provider routing.

Operators can also store a per-agent ACP model and/or thinking-level request
from the Web GUI composer controls, the `holon agent acp-model` CLI, or
`POST /api/control/agents/:id/acp-model`. An agent-level request takes
precedence over the profile's `model` or `thinking_level` for subsequent turns;
clearing falls back to the profile value or the harness default. When the
harness advertises thinking-level choices on the session, changing the thinking
level (or clearing it back to a known harness default) applies to the live
session without restarting it; otherwise, changing the profile's
`thinking_level` rebuilds the resident session.

`holon config schema` lists the canonical keys. `holon config get runtime.acp`, `holon config get runtime.acp.profiles.antigravity`, and leaf reads show **persisted overrides**, not effective defaults. An unset leaf returns `null`. Only leaves can be written. `set` replaces `args` and `env` as whole JSON values; `unset` removes the override. For example:

```bash
holon config set runtime.acp.profiles.antigravity.permission_mode interactive
holon config set runtime.acp.profiles.antigravity.args '[]'
holon config unset runtime.acp.profiles.antigravity.args
```

When the daemon is running, writes use the authorized runtime config PATCH. `accepted_reload_scheduled` means the file was saved and reload was scheduled, not that running interactions changed. Subsequent ACP launches use the new values after reload completes. The HTTP response does not return the ACP overrides.

On Unix, run `cargo test --locked --offline --test acp_persistent_config` to rerun the CI acceptance tests with cached Cargo dependencies, temporary Holon homes, an isolated daemon, and a fake ACP process. Only local sockets are used; no provider credentials or external network access are needed.

In `interactive` mode, every permission prompt (including in-root requests) waits for an operator response via `GET/POST /api/control/agents/:id/acp-interactions` and falls back to rejection on timeout. Only `allow_always` is saved for the current ACP session and workspace trust domain (and cleared when the session rotates); `reject_always` rejects only that request. See [Troubleshooting ACP harness agents](/guides/troubleshooting.md#acp-harness-agents-agy-acp) for login, error codes, and event details.

## See Also

- [CLI Reference](/reference/cli.md) — Complete CLI command reference
- [Getting Started](/getting-started/first-agent.md) — Step-by-step setup tutorial
- [Agent Templates](/reference/agent-templates.md) — Catalog of built-in agent roles
