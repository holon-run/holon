# OpenCode Go discovery-driven model membership

Choice: `opencode-go` model membership, endpoint preference, limits, and
capabilities are derived directly from the official
`GET https://opencode.ai/inference/go/v1/models` listing, and the
`OPENCODE_GO_TEXT_MODELS` reviewed ID table is removed.

Reason: the listing is the authoritative membership source. The whitelist
duplicated it (every reviewed preference matched the listing's native API key),
so daily maintenance rounds had to hand-edit two copies of the same fact, and
newly listed IDs (e.g. `qwen4-max`) were silently dropped until reviewed.
Endpoint preference now follows the listing's `api` map with protocol priority
Messages > Responses > Chat Completions; `generate-content` (Gemini) has no
registered native endpoint and stays a translated-only default route;
`systemone`/`embeddings` entries are not text chat routes.

Preserved boundary: translated routes remain conservative and human-reviewed
policy (no capability inheritance on non-preferred endpoints), and a mismatching
`api.*.base_url` still downgrades an entry to translated-only. Legacy mappings
for IDs no longer published upstream (`crouton-alpha-free`, `mimo-v2.5`,
`deepseek-v4-flash`, `longcat-2.5-free`, and similar) are retired rather than
retained: upstream removals now disappear from the built-in catalog, which
matches the listing-driven contract. #4754
