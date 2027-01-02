---
title: "Configuration: Models and providers"
summary: Model routes, provider setup and OAuth login, catalog overrides, and per-agent model selection.
order: 15.1
---

# Configuration: Models and providers

Use this page to configure model routing and provider endpoints, sign in to OAuth-backed providers, and inspect or override how Holon selects models.

Back to [Configuration Reference](./configuration.md).

## Model & Provider Settings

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

### Provider request headers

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

## Per-Model Policy

The `models.catalog` key lets you override runtime metadata for specific provider/model refs. Keys under `model.unknown_fallback.*` control policy for models without built-in metadata.

Model metadata and executable selection use distinct identities:

- `provider/model` is a logical model ref used by `models.catalog`.
- `provider@endpoint/model` is a model route ref used by defaults, fallbacks,
  vision/image generation selections, and agent overrides.

### Model Catalog Overrides (`models.catalog`)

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

### Exact Route Cache Overrides (`models.routes`)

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
