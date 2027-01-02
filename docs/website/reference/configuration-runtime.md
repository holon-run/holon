---
title: "Configuration: Runtime"
summary: Daemon storage, retention, resource safeguards, observability, TUI, and web tool settings.
order: 15.5
---

# Configuration: Runtime

Use this page to tune daemon storage, retention, and resource limits alongside TUI, observability, inbox, and web tool settings.

Back to [Configuration Reference](./configuration.md).

## Runtime Database Readers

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
