# First-Class llama.cpp Provider

## Status

Proposed for maintainer review. This RFC is the first step of [#5010](https://github.com/holon-run/holon/issues/5010).
The [maintainer's ready specification](https://github.com/holon-run/holon/issues/5010#issuecomment-7505691655)
supersedes the original issue's assumptions about port `8080`, a mandatory
manual catalog entry, and active capability probes. This RFC changes no runtime
behavior. Implementation requires a separate follow-up after maintainer review.

## Provider Selection and Inference

Holon will offer `llamacpp` as a built-in provider for a user-managed
`llama-server`. Today the same server can be reached through a custom provider.
The [Ollama precedent](first-class-ollama-provider.md) and the existing
[provider registry](../../crates/holon-domain/src/provider_registry.rs) separate
endpoint selection, inference transport, and model discovery.

- Contact the service only when the user explicitly selects `llamacpp` for the
  operation. Registering the provider must not cause background discovery or
  probing, or add it to the default model or fallback chain.
- Use `http://127.0.0.1:9931` when no `base_url` is configured. This is Holon's
  default, not a change to `llama-server`. An explicit `base_url`, including
  one on port `8080`, wins; existing custom configurations keep working without
  migration or a silent transport switch.
- On a connection failure or unexpected response, report the actual endpoint
  used and suggest checking `llama-server --port` and Holon's `base_url`. Do not
  scan ports or fall back to another address. Retain the existing
  [diagnostic for unauthenticated, non-loopback cleartext HTTP](../../crates/holon-provider/src/config/providers.rs).
- Use the existing [AnthropicMessages transport](../../crates/holon-provider/src/provider/transports/anthropic.rs)
  for `POST /v1/messages`, with implicit caching semantics. The default local
  configuration sends no authentication headers and no explicit `cache_control`
  markers. Implicit caching does not promise a cache hit.

## Supported Release and Read-Only Doctor

The support target is the latest official upstream release at implementation
acceptance. Resolve the [upstream release](https://github.com/ggml-org/llama.cpp/releases/latest)
then and record its tag, commit, and the actual server configuration used
(including model/alias, address, context and slot settings, and tool template
or flags as applicable). Do not add older-release or nightly compatibility
paths. Holon does not contact upstream to check versions at runtime.

For an explicitly selected `llamacpp` endpoint, `doctor` reads configuration
and uses `GET /v1/models`. It may supplement that result with `GET /props` only
when the read cannot trigger model loading. Otherwise omit the read and leave
the capability unknown. `doctor` must never generate text, invoke tools, or
load models. Read-only applies to server behavior, not just the HTTP method.

Keep three conclusions distinct:

1. A valid model-list response verifies only model discovery. It does not
   verify that `POST /v1/messages` works.
2. Safe metadata may show that a model's template **declares** tool support.
   This is a declaration for the identified model, not an observed tool call.
3. Only a separate inference test that successfully elicits a tool call and
   handles its result verifies tool behavior for that tested configuration.
   `doctor` does not perform that test.

Unknown capability is advisory and does not by itself block ordinary text
requests. Distinguish connection failures, interface failures (including an
unavailable or incompatible Messages endpoint), and tool failures when the
corresponding operation produces evidence. A successful list response alone
cannot attribute a failure to `--jinja` or any other tool configuration.

Use `holon config providers doctor llamacpp` (or the configured provider plan
alias) to probe one endpoint. General `holon config doctor`, startup discovery
and untargeted refreshes do not probe llama-server. The named doctor does not
follow redirects, send query parameters, refresh credentials, or write the
discovery cache. It skips discovery when explicitly disabled. It leaves
template tool support unknown because it does not call `/props`.

## Discovery and Manual Supplementation

Use the `DiscoveryOnly` catalog policy: no bundled static llama.cpp model
catalog. Reuse `ModelDiscoveryRoute::OpenAiV1` for the URL and HTTP transport
only. The generic `OpenAiCompatible` decoder drops the nested `meta` and
`architecture` fields. The `llamacpp` registry entry selects a dedicated
llama.cpp decoder in the [provider discovery layer](../../crates/holon-provider/src/model_discovery.rs),
following [Magpie's route/decoder split](../../crates/holon-domain/src/provider_registry.rs).
Other providers keep their existing decoders.

For each returned model ID, the decoder reads `meta.n_params` (parameter
count), `meta.n_ctx_train` (training context), and
`architecture.input_modalities` and `architecture.output_modalities`. Store
these values in a separate, optional `advertised_metadata` group on
[`BuiltInModelMetadata`](../../crates/holon-domain/src/model_values.rs).
All members are optional: `n_params` is a `u64`, `n_ctx_train` is a `usize`,
and the modality fields are lists of strings. The group and its members use
serde defaults and are omitted when `None`, so existing payloads remain valid.
This group is read-only and populated only by discovery; it adds no user
configuration or override keys.

The [catalog merge](../../crates/holon-model-catalog/src/lib.rs) selects the
discovered group for the full route identity: provider, endpoint, and model
ID. It does not fill missing values from another model, endpoint, or template.
Project the same optional group into
[`ResolvedModelAvailability`](../../crates/holon-domain/src/model.rs) for
the selected endpoint's `doctor` `model_availability` output. Missing fields
are unknown: `doctor` may omit them or label them unknown, but must not
display zero or guessed values. On connection failure, report the failure
rather than guessing metadata. `ProviderModelEntry`, `holon models`, and SDK
contracts remain unchanged.

Advertised metadata never enters resolved policy. Do not derive
`context_window_tokens`, `effective_context_window_percent`, auto-compaction
thresholds, prompt budgets, or any single-request budget from training context
or server-total context. Advertised modalities do not set tool-call, vision,
reasoning, or media capabilities. An ID-only response leaves metadata
unknown but still permits explicit selection for text without a manual
catalog entry. Explicit per-model budgets and capabilities still use the
existing [model catalog configuration](extensible-model-provider-configuration.md)
and resolution paths.

For schema reference, the [upstream server documentation at a pinned commit](https://github.com/ggml-org/llama.cpp/blob/1579b02545274244eb159d204218d8dfab37baf0/tools/server/README.md)
shows `/v1/models` metadata and the Anthropic-compatible endpoint. It is not
acceptance evidence or a fixed release requirement.

## Acceptance for the Implementation Follow-Up

These are future checks, not results from this RFC. Preserve request logs from
recording endpoints and record the official release and server configuration
for the real-server checks. Keep diagnostics and inference evidence separate.

| Area | Case | Required evidence |
| --- | --- | --- |
| Explicit selection | Run without selecting `llamacpp`. | Recording endpoints see zero requests from discovery, diagnostics, or inference. |
| Address resolution | Select `llamacpp` with no override, then repeat with explicit `base_url` on `8080` and an existing custom configuration. | The default case contacts only `9931`; the override contacts only `8080`; the custom configuration still works. |
| Address failures | Connection refusal and unexpected response at the selected address; explicitly selected unauthenticated, non-loopback HTTP. | The error identifies the attempted address and points to `--port` and `base_url`. No second address is attempted. The existing remote-cleartext diagnostic is preserved. |
| Read-only doctor | Inspect `model_availability` and capture requests and server effects on the selected endpoint with an unloaded-model fixture. | The output presents advertised values by model ID; absent fields are omitted or explicitly unknown. Only `GET /v1/models` and, if safe, `GET /props` are used. No generation, tool calls, or model loads occur. Omit `/props` when its no-load behavior cannot be established. |
| Diagnostic evidence | The list works but Messages is unavailable; include a template that declares tool support without a successful tool call. Also exercise connection, interface, and tool failures at their respective boundaries. | `doctor` reports discovery success, not verified Messages or tool behavior. Where available, it labels the template declaration as such. Error categories stay distinct and are not uniformly attributed to `--jinja`. |
| Decoder | Unit-test complete metadata, partial metadata, an empty `meta` object without `architecture`, and an ID-only response. Include a multi-model response with different values and missing fields. | Each ID retains only the values advertised for it. Absent fields stay unknown; models do not inherit one another's metadata. |
| Catalog and request budgeting | Run all four decoder fixtures and the multi-model response through catalog merge, resolved availability, and request budgeting. Also test the same model ID on two endpoints and repeat with explicit per-model budget and capability configuration. | The matching route's values survive; missing values stay unknown without cross-endpoint inheritance. With only `n_ctx_train` and no explicit budget, `policy.context_window_tokens` is `None` and no budget is inferred. Modalities enable no inference or media capability. Explicit overrides still take effect without changing advertised metadata. An ID-only model remains selectable for text. |
| Discovery regression | Exercise existing providers that share the `OpenAiV1` route, including the generic OpenAI-compatible and Magpie decoders. | The route still selects each provider's established decoder and preserves its existing behavior. |
| Inference | With the recorded official release, exercise ordinary text separately from `doctor` and use a tool-capable test configuration for a tool call and result. | Check `POST /v1/messages`, request headers with no default authentication, and a body with no explicit `cache_control`. Check the text response and tool round trip, rather than inferring either from discovery. |

## Non-Goals

No llama.cpp-native inference protocol, default or fallback model-chain
changes, alternate-address scanning or fallback, older-release adaptation,
runtime version lookups, GGUF download, model loading/unloading, or server
process management. This RFC does not implement registry, discovery, or
diagnostic changes and does not claim that any acceptance test has passed.
