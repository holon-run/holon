---
title: Web tools
summary: WebFetch and WebSearch parameters, extract modes, search providers, truncation, and source handling.
order: 42
---

# Web tools

Holon agents have two built-in web tools that enable them to retrieve and
search the public web. These tools are part of the `Web` capability family and
are available to every agent by default.

## WebFetch

`WebFetch` fetches a specific HTTP or HTTPS URL, extracts readable text, and
returns structured provenance. The agent uses it to read web pages,
documentation, or API responses.

### Parameters

| Parameter | Required | Description |
|-----------|----------|-------------|
| `url` | yes | HTTP or HTTPS URL to fetch |
| `max_chars` | no | Maximum characters to return (defaults to `web.fetch.max_chars`, 20000; larger values are capped at that limit) |
| `extract_mode` | no | How to extract content from the response |
| `provider` | no | Configured remote fetch provider ID; omitted means local HTTP (invalid overrides return `available_providers` in error details) |

### Extract modes

| Mode | Behavior |
|------|----------|
| `auto` (default) | Detect content type: convert HTML to readable text while skipping non-content elements (`script`, `style`, `noscript`, `template`, `svg`, `iframe`, `object`, `embed`, `canvas`), and pass plain text through unchanged |
| `text` | Strip HTML tags and return plain text, skipping the same non-content elements |
| `raw` | Return the raw response body without processing |

### What WebFetch returns

Each response includes provenance metadata:

- Final URL (after redirects)
- HTTP status code
- Status source (`target_http` for local HTTP, `provider_api` for remote fetch)
- Provider ID (`null` for local HTTP, or the configured remote provider ID)
- Content type
- Size and truncation fields:
  - `bytes_read` and `truncated` (`true` when truncated for any reason)
  - `response_truncated` (`true` when the response body exceeds `web.fetch.max_response_bytes`, default 750000 bytes)
  - `output_truncated` (`true` when extracted text exceeds the active limit) and `effective_max_chars` (the active limit: the smaller of the requested `max_chars` and `web.fetch.max_chars`)
- Content hash (SHA-256)

Local HTTP fetches report all three detailed truncation fields; remote
provider responses omit them because upstream truncation is unknown.

Run `holon config web-providers` (or inspect `details.available_providers` on an invalid `provider` override) to see which fetch routes are available right now: the local HTTP route (`provider_id: null`) plus each
callable remote provider ID with its `kind` and supported `extract_modes`.
Remote fetching supports `kind=deepseek` (`auto` only), `kind=tavily` (`auto`
or `text`), `kind=exa` (`auto` only), and `kind=firecrawl` (`auto` only).

The fetched content is treated as **untrusted external content** by the
runtime. The agent receives the provenance wrapper and is instructed not to
escalate trust based on fetched content alone.

### Example usage

An agent calls WebFetch like any other tool:

```
WebFetch { url: "https://example.com/docs/api", max_chars: 5000 }
```

The runtime fetches the URL, applies Holon's web policy, extracts readable
text, and returns the result.

### Remote fetch providers

Remote extraction reuses configured `web.providers.<id>` entries (API keys via
`credential_profile` and optional `base_url`) without creating separate fetch
entries. Passing a provider ID to `WebFetch(provider="<ID>")` uses that
service directly without falling back to another provider or local HTTP.

| Kind | Allowed `extract_mode` | `source` | `final_url` and requirements |
|---|---|---|---|
| `deepseek` | `auto` only | `deepseek_remote` | `final_url=null`; requires API key profile |
| `tavily` | `auto`, `text` | `tavily_remote` | `final_url=null`; requires API key profile |
| `exa` | `auto` only | `exa_remote` | `final_url=null`; requires API key profile; no freshness guarantee |
| `firecrawl` | `auto` only | `firecrawl_remote` | Reports provider-observed `final_url` when available, otherwise `null`; requires API key profile (Search free tier does not apply to Scrape) |

Remote fetch discloses the URL path and query to the chosen service, returns the
**provider API** HTTP status (`status_source=provider_api`), and is rejected
when custom `allowed_hosts`/`denied_hosts` rules or non-default redirect limits
are configured; omit `provider` when local policy enforcement or `raw` mode is needed.

### DeepSeek remote Search and Fetch

Reuse an existing DeepSeek API key profile; do not put the key in config:

```sh
holon config set web.providers.deepseek.kind deepseek
holon config set web.providers.deepseek.credential_profile deepseek:default
```

Replace `deepseek:default` with your actual profile name. No model or transport
change is needed: any conversation model can use these tools.

```text
WebSearch { query: "DeepSeek API documentation", provider: "deepseek", max_results: 5 }
WebFetch { url: "https://api-docs.deepseek.com/", provider: "deepseek", max_chars: 5000 }
```

Search supports DeepSeek's query operators (`site:`, `-site:`, `lang:`,
`after:`, `before:`); queries must contain 1–128 Unicode characters. Empty
search results are valid. Fetch returns Markdown and only accepts `auto`.
Both APIs are billed separately from model tokens.

Remote Fetch discloses the URL to DeepSeek. Holon checks the initial public URL
and limits output, but the service controls downstream DNS and redirects.
Remote Fetch rejects custom host rules and redirect limits; omit `provider`
for local policy enforcement or `text`/`raw` extraction. Remote provenance has
`source=deepseek_remote`, `final_url=null`, and the **provider API** HTTP status,
not a claimed source-page status. Its hash and byte count describe the
returned Markdown.

## WebSearch

`WebSearch` searches the web through Holon's web provider registry and returns
structured results with citations.

### Parameters

| Parameter | Required | Description |
|-----------|----------|-------------|
| `query` | yes | Search query string |
| `max_results` | no | Maximum number of results to return |
| `provider` | no | Omit for configured default/mode; `"auto"` for automatic candidate order; `"aggregate"` to query automatic candidates in order and deduplicate by canonical URL; or a specific provider ID (no fallback) |
| `language` | no | Optional language hint; only providers whose capability metadata declares region-or-language support consume it (Google and SearchApi map it to `hl`, Brave to `search_lang`, SearXNG to its `language` parameter instead of auto-detection); other providers ignore it |
| `region` | no | Optional region hint consumed by the same providers (Google and SearchApi map it to `gl`, Brave to `country`; SearXNG merges it into the `language` locale when a language hint without its own region subtag is present, while a region-only hint keeps auto-detection) |

### Routing and provider discovery

- Omit `provider` to use the configured provider and routing mode.
- Pass `provider: "auto"` to use the automatic candidate order under the configured routing mode.
- Pass `provider: "aggregate"` to query automatic candidates in order for that call, deduplicating by canonical URL until enough unique results are found or the attempt cap (`web.search.max_provider_attempts`) is reached.
- Pass a specific provider ID to query only that provider with no fallback.

`auto` and `aggregate` are reserved selector values. If a provider is registered
with either name, calling it by that name fails; rename the provider or omit `provider`.

Run `holon config web-providers` (or inspect `details.available_providers` when an explicit `provider` override is rejected) to list the sorted, unique
provider IDs you can pass to `WebSearch(provider="<ID>")` based on local
configuration. Each entry carries a `source` marker: `configured` (explicit
`web.providers` entry), `builtin` (built-in keyless route), or `derived`
(auto-derived from an authenticated model provider with standalone-dispatchable
native search). Routing selectors (`auto`, `aggregate`) and conversation-only
native search are not included in the list.

### Search providers

Holon uses a provider-based search model with multiple provider options. With
no providers configured, `auto` mode uses a built-in keyless fallback chain:
Firecrawl -> Keenable -> DuckDuckGo. Explicitly configured providers always
take precedence over this chain.

- **DuckDuckGo (managed)** — Holon's built-in HTML search provider. No
  API key required; it is the final fallback of the keyless chain.
- **Tencent Cloud WSA** — Tencent Cloud SearchPro / Web Search API. Requires an
  API key set via credential profile. Configure with
  `holon config set web.providers.tencent.kind tencent_cloud_wsa` and
  `holon config set web.providers.tencent.credential_profile <profile>`.
- **Bocha AI Search** — Bocha AI Web Search API. Requires an API key set via
  credential profile. Configure with
  `holon config set web.providers.bocha.kind bocha` and
  `holon config set web.providers.bocha.credential_profile <profile>`.
- **Google Programmable Search** — official Google results through the Custom
  Search JSON API behind a Programmable Search engine. Requires an API key set
  via credential profile plus the engine id (`cx`); create the engine at
  programmablesearchengine.google.com with "Search the entire web" enabled so
  queries cover the whole web instead of a site-restricted index. Configure
  with `holon config set web.providers.google.kind google`,
  `holon config set web.providers.google.engine_id <cx>`, and
  `holon config set web.providers.google.credential_profile <profile>`.
- **SearchApi** — Google's results page as structured JSON through the
  SearchApi Google engine; no search engine id to create. Requires an API key
  set via credential profile. Configure with
  `holon config set web.providers.searchapi.kind searchapi` and
  `holon config set web.providers.searchapi.credential_profile <profile>`.
- **Tapline** — Brave web results through the Tapline API. Requires an API key
  set via credential profile. Configure with
  `holon config set web.providers.tapline.kind tapline` and
  `holon config set web.providers.tapline.credential_profile <profile>`.
- **Keenable** — an independent web index for agents. The public endpoint works
  without an API key; a key switches it to the authenticated endpoint. Configure
  with `holon config set web.providers.keenable.kind keenable` and, for keyed
  access, `holon config set web.providers.keenable.credential_profile <profile>`.
- **Firecrawl** — works without an API key on the search endpoint's free tier;
  a configured key raises rate limits. It is the first choice of the keyless
  fallback chain. Configure with
  `holon config set web.providers.firecrawl.kind firecrawl` and, for keyed
  access, `holon config set web.providers.firecrawl.credential_profile <profile>`.
- **DeepSeek** — independent Search/Fetch APIs using a DeepSeek API key profile
  (`kind=deepseek`), available to any conversation model. An authenticated
  DeepSeek model provider pinned to the official `https://api.deepseek.com`
  endpoint also derives an explicit-only `deepseek` search entry automatically
  (excluded from default, `auto`, and `aggregate` chains).
- **Z.AI / BigModel** — independent `POST /api/paas/v4/web_search` services at
  `api.z.ai` (`kind=zai`, engine `search-prime`) and `open.bigmodel.cn`
  (`kind=bigmodel`; engines `search_std`, `search_pro`, `search_pro_sogou`,
  `search_pro_quark`, default `search_pro`). Select a non-default engine with
  `web.providers.<name>.engine_id`. An existing official Z.AI or BigModel model
  API key also derives the matching explicit-only search entry automatically;
  the derived entry stays out of the default, `auto`, and `aggregate` chain.
  Discovery does not prove the account has search permission, and an actual
  search request may be billed.
- **Model-native search** — Some model providers (OpenAI, Anthropic) support
  native web search through their own APIs. In "Auto" mode, Holon prefers
  these for conversation turns when available. Standalone `WebSearch` native
  providers are separate: they run only when explicitly named via
  `WebSearch.provider`. A model provider with usable credentials and a
  standalone-dispatchable native search capability (today `openai`,
  `openai-codex`, and `gemini`) derives its native entry automatically with the model
  catalog preferred route; an explicit `web.providers.<id>.model_route` entry
  with the same id overrides the derived route.
- **SearXNG (self-hosted)** — an open-source meta-search engine backend requiring
  no external API credentials, ideal for self-hosted and privacy-conscious environments.
  Configure with `holon config set web.providers.searxng.kind searxng` and `holon config set web.providers.searxng.base_url <url>`.
  See the [Self-hosted SearXNG setup guide](/guides/searxng-websearch-provider.md) for deployment and tuning details.

Search results from all providers are standardized into a consistent format
with title, URL, and snippet text. Citations are preserved so agents can
follow up with `WebFetch` for full page content.

Search configuration is part of onboarding and can be changed later with
`holon config set`.

### What WebSearch returns

Each result includes:

- Title and URL
- Snippet or summary text
- Source attribution

Results are structured so the agent can follow up with `WebFetch` to read full
pages when needed. The tool description explicitly tells the agent: "Use
WebFetch after search when full page content is needed."

### Example usage

```
WebSearch { query: "Rust async runtime design patterns", max_results: 5 }
```

## Web policy

Holon applies a configurable web policy to all fetch and search operations:

- **Allowed schemes**: `http` and `https` only
- **Domain filtering**: configurable allow/deny lists
- **Timeout**: configurable per-request timeout
- **Redirects**: followed up to a configurable limit

The policy is controlled through Holon's configuration and applies uniformly
to both WebFetch and WebSearch.

## When agents use these tools

Agents decide when to use web tools based on the task context. Common
patterns:

- **Research**: Agent uses WebSearch to find information, then WebFetch to
  read specific pages.
- **Documentation lookup**: Agent fetches API docs, RFCs, or package
  documentation from the web.
- **Verification**: Agent cross-references claims against public sources.

The runtime exposes both tools in the model-facing tool schema, and the agent
selects them through normal tool-calling when the task requires web access.

## XSearch

`XSearch` searches public X (Twitter) posts using xAI's hosted `x_search`
endpoint. It operates as an isolated provider request — independent of the
main conversation model — and returns durable text with citations.

### When to use XSearch

Use XSearch for X-specific content, accounts, or discussions. Use `WebSearch`
for the general web.

The `query` may be keywords or a natural-language question. Holon wraps every
query with a search-intent instruction so keyword-style queries also run a real
search instead of degrading into a chat reply.

### Parameters

| Parameter | Required | Description |
|-----------|----------|-------------|
| `query` | yes | Search query string |
| `allowed_x_handles` | no | Restrict results to these X handles (max 10, without `@`) |
| `excluded_x_handles` | no | Exclude results from these X handles (max 10, without `@`) |
| `from_date` | no | Start date in `YYYY-MM-DD` format |
| `to_date` | no | End date in `YYYY-MM-DD` format |

### What XSearch returns

| Field | Description |
|-------|-------------|
| `text` | Search result text from the model response |
| `citations` | Structured citations with URL, title, and text position indices |
| `provider` | Always `xai` |
| `backend` | Always `x_search` |
| `model` | xAI model used for the search |
| `diagnostics` | Provider request ID, latency, and hosted item type counts; includes `search_not_triggered: true` when the model replied without calling the search tool |

### Prerequisites

XSearch requires:

1. **xAI provider configured** with `openai_responses` transport and
   valid credentials (OAuth device login through Codex, or API key).
2. **XSearch enabled** (enabled by default when xAI credentials are
   available).

To disable XSearch:

```bash
holon config set x_search.enabled false
```

### Configuration

XSearch configuration uses these keys:

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `x_search.enabled` | boolean | `true` | Enable XSearch when xAI credentials are available |
| `x_search.model` | model_ref | `grok-4.3` | xAI model route for isolated XSearch requests |
| `x_search.timeout_seconds` | integer | `60` | Request timeout in seconds |

The default model is `grok-4.3`. XSearch uses the xAI provider's OAuth
credentials and refreshes tokens only on 401 Unauthorized responses.

### Example usage

```
XSearch { query: "Holon runtime agent framework", from_date: "2026-01-01" }
```

## Configuration

Web tools are controlled through Holon's web configuration section:

```bash
# Check current web configuration
holon config get web.search.enabled

# Disable web tools entirely
holon config set web.fetch.enabled false
holon config set web.search.enabled false
```

See [Configuration reference](/reference/configuration.md) for the full web
configuration schema.

## See also

- [Model tool schema inventory](/reference/model-tool-schema-inventory.md) — tool registration and stability
- [Integration guide](/guides/automate-over-http.md) — HTTP control plane and webhooks
- [Configuration reference](/reference/configuration.md) — web policy settings
