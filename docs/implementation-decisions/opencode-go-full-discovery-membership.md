# OpenCode Go discovery-driven model membership

Choice: `opencode-go` model membership comes solely from the official
`GET https://opencode.ai/inference/go/v1/models` listing; the
`OPENCODE_GO_TEXT_MODELS` membership whitelist and the full static Go model
catalog are both removed. The built-in snapshot keeps only conservative
translation-opt-in shells for reviewed `(model, endpoint)` pairs.

Reason: the listing is the authoritative membership source. The whitelist
duplicated it, so daily maintenance rounds had to hand-edit two copies of the
same fact, and newly listed IDs were silently dropped until reviewed. A
protocol is confirmed only when the listing declares it and its
`api.*.base_url` matches the registered Go endpoint for that protocol;
protocols are never mixed even when they share a base. When several protocols
are confirmed at once the listing does not determine a unique route, so no
default preference is guessed and native metadata stays withheld while the
model remains a member (membership is separate from callability).
`generate-content` (Gemini) has no registered native endpoint and
`systemone`/`embeddings` entries have no confirmed text route either; all of
them stay members without default callability.

Preserved boundary: translated text routes are reviewed opt-in pairs, not a
membership table. Only reviewed combinations that remain in the listing keep
translation permission (new or renamed IDs never inherit it), each carrying
its own conservative limits, capability, and cache policy without inheriting
native listing metadata. Mismatching `api.*.base_url` keeps an entry
translated-only. Retired IDs (`kimi-k2.7-code`, `crouton-alpha-free`,
`longcat-2.0`, `longcat-2.5-free`, `mimo-v2.5`, `mimo-v2.5-pro`, and similar)
are net-deleted from the built-in catalog with no auto-aliasing or silent
redirection. #4754

Follow-up: translated route entries keep `max_output_tokens_upper_limit`
unset instead of writing an explicit null. An explicit null is a reviewed
"unknown" that outranks `RemoteDiscovered` for this field (unlike
`context_window_tokens`, where discovery wins), which silently capped the
listing-derived output limit on a model's native endpoint. Translated
endpoints still resolve to no limit without discovery. #4754

Follow-up: the `messages` translation shell no longer pins
`supports_reasoning` / `image_input` to false or pins an empty
`reasoning_effort_options` list; those route fields stay unset so a listing
that uniquely confirms native Messages on the registered base states them
through discovery. This is exact-endpoint evidence, not a capability grant:
`default`/`responses` shells stay fully conservative, and a listing that does
not confirm native Messages leaves the model shell's false in place, so no
translated route gains a capability. Values still come from the valid listing
alone — nothing is statically written true and no ID whitelist exists.
#4794
