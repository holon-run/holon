# Endpoint-specific catalog review

Initial review: **2026-10-16 Beijing time**; subsequent cycles are recorded below. This is an
evidence record, not a claim that every account, region, subscription tier, or
model was exercised. No credentials were read and no paid inference was called.

The general API catalog is not a subscription allowlist. Preserve previously
reviewed routes unless there is affirmative removal evidence. New routes require
their own endpoint evidence; missing capability flags are conservative omissions,
not proof that a model lacks the feature.

## 2027-01-01: endpoint review

The January 1 Beijing cycle pinned the live `models.dev` payload (SHA-256
`70fc8abfa3c8d8d1ccde01e0741ee4be7d3ec82dee01eecaa242cc1dd40d7288`,
7,576,767 bytes, sampled **December 31, 2026 20:32 UTC** / **January 1,
2027 04:32 Beijing**) against main `53cff14cef70`. The pinned refresh (with
`--supplement-path`) reported 17 drafted, 65 retained, 1 removed, and 137
deferred. **No route changes were adopted this cycle.** Coverage stays at
619 routes, and the supplement ledger remains 66 models / 17 routes. Refresh
products stayed in the isolated draft, so the checked-in catalog and
supplement remain identical to HEAD.

All seventeen drafted entries repeat previously declined candidates: five
Macaron V1.1 variants, seven OpenAI healthcare variants, `gemini-4-argon`,
`stepaudio-3-chat`, and three dated Volcengine Ark IDs including
`kimi-k3-2-flash-261221`. The `openai/gpt-realtime-2.1` MissingUpstream
removal is rejected a twenty-second time: OpenAI's official
[model page](https://developers.openai.com/api/docs/models/gpt-realtime-2.1.md)
still lists the live 128,000-context / 32,000-output Realtime-only model,
and the deprecation table has no row for it. The upstream snapshot carries
10,941 model IDs across 330 providers (23 mapped / 307 unmapped); the
checked-in baseline carries 10,125. Retained-entry field drift in the isolated
draft (four description-only changes and ten capacity/effort changes, including
`dashscope/kimi-k3.1-pro-prime` null → 1,048,576/1,048,576,
`gemini/gemini-4-carbon` 32,768 → 65,536, and seven Volcengine entries) is
not copied without endpoint-specific evidence.

**Reviewed and unchanged.**

- Moonshot's general API
  [pricing page](https://platform.moonshot.ai/docs/pricing/chat) still lists
  `kimi-k2.6`, `kimi-k2.7-code`, and `kimi-k2.7-code-highspeed` and says
  only "plan to retire all K2 series models by the end of December 2026"
  with no exact effective time or shutdown notice; the deprecation paths
  serve the same generic documentation shell. With no affirmative evidence,
  the routes and reviewed facts stay and remain scheduled for recheck. Kimi
  Code Plan's
  [models page](https://www.kimi.com/code/docs/en/kimi-code/models.html)
  keeps its **2027-01-12 20:00 (UTC+8)** removal date for K2.8 Preview and
  K2.7 Code Highspeed; the new mistyped-ID fallback removal effective
  December 31 does not change routed models, and `k3.2-flash` still lacks
  output and plan-protocol evidence.
- Baidu Qianfan's
  [retirement mechanism page](https://cloud.baidu.com/doc/qianfan/s/zmh4stou3)
  (updated December 3, 2026) still lists the six retirements dated
  **2026-12-31** and no 2027 rows; those six `qianfan@default` routes were
  removed in the December 31 cycle. Its
  [model table](https://cloud.baidu.com/doc/qianfan/s/rmh4stp0j) (updated
  December 30, 2026) still lists the four Qwen rows, but the dated
  retirement table remains affirmative and the Qwen rows are not a
  postponement notice. No new Qianfan retirement affects a Holon route.
- Tencent [Notice 2632](https://cloud.tencent.com/announce/detail/2632) keeps
  `deepseek-v4.1-flash-1017` / `deepseek-v4.1-flash` at **2027-01-22 00:00
  Beijing**; [Notice 2636](https://cloud.tencent.com/announce/detail/2636)
  keeps the same-ID Hy4 → Hy4.1 `hy4-flash` upgrade. Both are unchanged.
  TokenHub's model table and announcement index returned JavaScript or
  challenge shells this cycle, so the TokenHub `kimi-k2.6`,
  `kimi-k2.7-code`, and `kimi-k2.7-code-highspeed` **2027-01-07 00:00
  Beijing** removal could not be re-confirmed; the existing records and
  routes stay.
- Volcengine's Coding Plan and general Ark documentation were JavaScript
  shells this cycle, so its records could not be re-confirmed: `glm-5.3`
  **2027-01-05 14:00 (UTC+8)**, `kimi-k2.8-preview` / `deepseek-v4-flash`
  **2027-01-06 14:00 (UTC+8)**, and general-Ark
  `doubao-seed-2-0-pro-260215` **2027-01-22 14:00 (UTC+8)** stay pending
  recheck; dated general-Ark IDs are not Coding Plan aliases.
- OpenAI Codex's
  [model page](https://developers.openai.com/api/docs/models/codex-models.md)
  still records `gpt-5.6-sol` / `gpt-5.6-terra` picker removal on December 2
  and automatic thread switching from December 23 (Sol → GPT-6.2 Sol,
  Terra → GPT-6.1 Terra), with API-key sessions unaffected and no API
  shutdown announcement; `openai-codex@default` routes stay pending a
  settled recheck. `openai/gpt-image-2` keeps its **2027-02-10** shutdown
  date and has no Holon route; `gpt-image-2.6-sunburst` / `-flare` remain
  index-only replacements, and `gpt-realtime-2.1-mini` remains deferred.
- Anthropic's
  [deprecation page](https://platform.claude.com/docs/en/about-claude/model-deprecations)
  keeps `claude-opus-4-5-20251101` at **2027-01-22** (no Holon route), and
  all registered `anthropic@default` routes are Active. Google's deprecation
  and model pages keep `gemini-4-argon` auto-routing to Carbon, so the
  drafted direct route stays rejected; `gemini-3.1-flash-tts-preview`
  (**2027-01-30**) has no route, and registered `gemini@default` routes stay
  Stable.
- xAI's [models page](https://docs.x.ai/docs/models) still lists all
  registered `xai@default` names with no retirement or capacity change; its
  `/v1/models` list requires credentials (`401`, unconfirmed). Mistral and
  Venice official endpoints remained unreachable (TLS reset), Fireworks
  returned `401`, and Together `403`; their routes and sample changes stay
  unconfirmed, not retired. Cohere's official model page lists 28 models
  with no retired rows and no Holon route.
- OpenRouter's `/v1/models` returns 489 models and still shows
  `openrouter/auto` aggregate 2,000,000 context / 65,536 top-provider
  completion; those aggregate numbers are not copied into the registered
  endpoint. OpenCode Go's live `/v1/models` is runtime discovery: 40 entries
  (previously 42), still including `kimi-k3.2-flash`, `gemini-4-argon`, and
  `grok-4.7`, while `hy3`, `beam-free`, and `muse-spark-*` remain absent with
  no retirement notice; absent entries stay unconfirmed and discovery limits
  are not copied. GitHub Copilot's official support table still lists 32 GA
  rows including `Grok 4.5` (plus new `Grok 4.7`), so its `grok-4.5` removal
  remains unsupported.
- DashScope's Coding Plan page keeps the same model set, and the model list
  omits `glm-5.2-fast-preview`, which remains deferred without Messages
  protocol evidence; the Token Plan URL serves a 404 page, so its
  memberships stay unconfirmed. Macaron variants still have no official
  endpoint specification. Zhipu Coding Plan lists `GLM-5.4` / `GLM-5.3` /
  `GLM-5.3-Flash` without exact output or protocol limits, so `glm-5.4`
  stays deferred. MiniMax M Plan shows no new retirement, StepFun's
  `stepaudio-3-chat` remains rejected as an audio conversation model, and
  BytePlus / Xiaomi Token Plan still expose JavaScript or empty shells with
  no new endpoint evidence. The builtin-capacity candidates remain
  unresolved without same-endpoint exact-capacity evidence.

## 2026-12-31: endpoint review

The December 31 Beijing cycle pinned the live `models.dev` payload (SHA-256
`5e09c7f7c34be843f9cfa6b46c3cd9ff34e9593467281e4f93b51de5307ba9ea`,
7,539,267 bytes, sampled **December 30, 2026 20:33 UTC** / **December 31,
2026 04:33 Beijing**) against main `5f48647738b7`. The pinned refresh (with
`--supplement-path`) reported 17 drafted, 65 retained, 1 removed, and 137
deferred. All seventeen drafted entries repeat previously declined candidates
(five Macaron V1.1 variants, seven OpenAI healthcare variants,
`gemini-4-argon`, `stepaudio-3-chat`, and three dated Volcengine Ark IDs
including `kimi-k3-2-flash-261221`); none gains endpoint-level evidence. The
`openai/gpt-realtime-2.1` MissingUpstream removal is rejected a twenty-first
time: OpenAI's official model page still lists the live
128,000-context / 32,000-output `Realtime v1` model.

**Adopted this cycle.**

- Remove six expired `qianfan@default` routes: `glm-5.2`, `glm-5.1`,
  `qwen3.5-397b-a17b`, `qwen3.5-122b-a10b`, `qwen3.5-27b`, and
  `qwen3.5-35b-a3b`. Baidu Qianfan's
  [retirement mechanism page](https://cloud.baidu.com/doc/qianfan/s/zmh4stou3)
  (updated December 3, 2026) records all six retirements on
  **2026-12-31** (GLM successors to `GLM-5.4`; Qwen successors to
  `ERNIE-5.5-Flash-Preview`), which is now effective in Beijing. The official
  [model table](https://cloud.baidu.com/doc/qianfan/s/rmh4stp0j) no longer
  lists either GLM ID; its continued Qwen rows are not a postponement notice,
  while the dated retirement table is affirmative. The six model entries and
  their `qianfan@default` routes are removed. The successor
  `qianfan@default/glm-5.4` is already registered. No other endpoint's
  same-model routes change.

**Declined or deferred this cycle.**

- Tencent
  [Notice 2632](https://cloud.tencent.com/announce/detail/2632) still sets
  `deepseek-v4.1-flash-1017` / `deepseek-v4.1-flash` retirement for
  **2027-01-22 00:00 Beijing**; Notice 2636 records the same-ID `hy4-flash`
  upgrade. Both keep their reviewed facts until the stated dates.
- Tencent TokenHub's `kimi-k2.6`, `kimi-k2.7-code`, and
  `kimi-k2.7-code-highspeed` retain the announced **2027-01-07 00:00
  Beijing** removal; the batch retains its existing routes.
- Volcengine Coding Plan keeps `glm-5.3` until **2027-01-05 14:00
  (UTC+8)** and `kimi-k2.8-preview` / `deepseek-v4-flash` until
  **2027-01-06 14:00 (UTC+8)**. New dated general-Ark IDs are not Coding
  Plan aliases.
- Kimi Code Plan keeps its **2027-01-12 20:00 (UTC+8)** removal date for
  K2.8 Preview and K2.7 Code Highspeed. Moonshot's general API still gives
  only "planned retirement at the end of December 2026"
  without an exact effective time, so no route is removed yet.
- `openai-codex@default/gpt-5.6-sol` and `-terra` remain: the Codex model
  page confirms their December 2 picker removal and December 23 automatic
  thread switching, but does not announce an API shutdown, and API-key
  sessions are unaffected. Recheck after the switch has settled.
- DashScope `glm-5.2-fast-preview` stays deferred because the
  Anthropic-compatible Messages page still omits it and the protocol does
  not support `reasoning_effort`; Macaron variants still have no official
  endpoint specification. Zhipu Coding Plan's `glm-5.4`, DashScope Token
  Plan memberships, and MiniMax M Plan retain existing facts without new
  exact plan limits; unassociated plan providers remain unregistered.
- StepFun's `stepaudio-3-chat` stays rejected as an audio conversation
  model. BytePlus pages still require JavaScript, and Xiaomi Token Plan
  remains a JavaScript shell; their new IDs add no endpoint evidence.
  OpenCode Go's live list (42 entries, including `kimi-k3.2-flash` and
  `gemini-4-argon`) is runtime discovery: absent `hy3`, `beam-free`, and
  `muse-spark-*` entries have no retirement notice and stay unconfirmed.
- Mistral and Venice official endpoints remain unreachable (TLS reset), as
  do Fireworks (`401`) and Together (`403`); their sample additions and
  deletions are unconfirmed, not retirements. OpenRouter's aggregate
  `openrouter/auto` 2,000,000 context/output limits are not copied into the
  registered endpoint; Copilot's `grok-4.5` removal is unconfirmed because
  the official support table still lists it.
- The builtin-capacity review candidates (including Chutes, Fireworks,
  Hugging Face, NVIDIA, and Together entries) still lack same-endpoint
  exact-capacity evidence and remain unresolved. `openai/gpt-image-2` has
  a published **2027-02-10** shutdown date and no Holon route;
  `claude-opus-4-5-20251101` keeps its **2027-01-22** retirement date and
  also has no Holon route.

## 2026-12-30: endpoint review

The December 30 Beijing cycle pinned the live `models.dev` payload (SHA-256
`ac78e5a3fc5498f0adba8d9dc658e48615c8d743af4b2eda2ecb4fd43f01f8fb`,
7,535,912 bytes, sampled **December 29, 2026 20:33 UTC** / **December 30,
2026 04:33 Beijing**) against main `b062c34b46b3`. The pinned refresh (with
`--supplement-path`) reported 17 drafted, 66 retained, 1 removed, and 137
deferred. Sixteen of the seventeen drafted entries repeat previously declined
candidates (five Macaron V1.1 variants, seven OpenAI healthcare variants,
`gemini-4-argon`, `stepaudio-3-chat`, and the Volcengine dated internal IDs
`glm-5-4-261123` / `kimi-k3-1-pro-261024`). The sole newly appearing drafted
candidate is `volcengine/kimi-k3-2-flash-261221`, a third dated Ark internal
ID; it is rejected under the same rule because the official Coding Plan
table uses the already-registered `kimi-k3.2-flash` alias. The
`openai/gpt-realtime-2.1` MissingUpstream removal is rejected a twentieth
time: OpenAI's official
[model page](https://developers.openai.com/api/docs/models/gpt-realtime-2.1.md)
still lists it as live at 128,000 context / 32,000 output.

**Retired this cycle.**

- `tencent-tokenhub@{default,messages,responses}/hy3` (3 routes): Tencent's
  [Notice 2602](https://cloud.tencent.com/announce/detail/2602) states that
  `hy3` is removed from **2026-12-30 00:00:00 Beijing** (= 2026-12-29
  16:00 UTC, already effective) across Tencent TokenHub, ADP, and CloudBase,
  is no longer served after that time, and auto-switches to `hy4-flash`.
  Remove the canonical `tencent-tokenhub/hy3` model entry and its three
  protocol routes, plus the `tencent-tokenhub-messages/hy3` and
  `tencent-tokenhub-responses/hy3` aliases from `builtin_snapshot_v1.json`;
  the generated review ledger drops the same
  three entries. The same notice covers the upstream `tencent-token-plan`
  entries `hy3` and `hy3-202608`, but that provider has no associated Holon
  route or ledger entry, so only the three TokenHub routes are removed.
  The official TokenHub documentation page fetched this cycle
  was a product introduction without a model list, so the notice is the
  affirmative retirement evidence and the upstream sample still listing
  `hy3` is lagging rather than a contradiction. Coverage moves 628 → 625
  routes; the supplemental catalog remains 67 models.
The preferred `tencent-tokenhub` route resolves to the already-reviewed
`tencent-tokenhub@messages/hy4`; no new route or capability is added.

**Reviewed and unchanged, declined, or deferred.**

- `opencode-go@{default,messages}/hy3` stays. The Tencent notice covers
  TokenHub/ADP/CloudBase, not OpenCode Go. OpenCode Go's official live
  `/v1/models` still returns 42 IDs without `hy3` (along with `beam-free` and
  the two `muse-spark` contributor IDs), but no official OpenCode deprecation
  notice names it; absent listing entries alone are not a retirement rule.
- Tencent's [Notice 2632](https://cloud.tencent.com/announce/detail/2632)
  schedules `deepseek-v4.1-flash-1017` and `deepseek-v4.1-flash` for
  **2027-01-22 00:00 Beijing**, not yet effective, so both routes stay.
  [Notice 2636](https://cloud.tencent.com/announce/detail/2636) records the
  same-ID silent upgrade of `hy4-flash` from Hy4 flash to Hy4.1 flash
  (2026-12-24 14:00 Beijing); no route or capacity change is adopted, and the
  abbreviated `1M`/`960k`/`64k` limits are not converted to exact integers.
- Qianfan's [retirement table](https://cloud.baidu.com/doc/qianfan/s/zmh4stou3)
  still schedules the six models (`GLM-5.2`, `GLM-5.1`,
  `Qwen3.5-397B-A17B`, `Qwen3.5-122B-A10B`, `Qwen3.5-27B`,
  `Qwen3.5-35B-A3B`) for **2026-12-31**, not yet effective; keep them until
  that date. The model list still shows the four Qwen IDs while GLM-5.2/5.1
  have disappeared from sale; early sales removal is not an effective-date
  deletion rule.
- Volcengine's
  [Coding Plan deprecation notice](https://ark.volcengine.com/region:cn-beijing/docs/coding-plan-personal-model-deprecation.md)
  confirms `glm-5.3` EOS **2027-01-05 14:00 (UTC+8)** and
  `kimi-k2.8-preview` / `deepseek-v4-flash` EOS **2027-01-06 14:00
  (UTC+8)**; the routes stay until then. The official coding-plan overview
  lists `glm-5.4`, `glm-5.3-flash`, `kimi-k3.2-flash`, and `kimi-k3.1-pro`;
  their registered routes stay, and abbreviated `1024K`/`384K` limits are not
  converted to exact integers. The dated general-Ark IDs, including
  `kimi-k3-2-flash-261221`, are not substituted for the plan aliases.
- Zhipu's [Coding Plan overview](https://docs.bigmodel.cn/cn/coding-plan/overview.md)
  confirms every tier supports `GLM-5.4` (and `GLM-5.3` / `GLM-5.3-Flash`);
  `GLM-5.4` has a 1M context and the page's `512000` is a client-window
  recommendation, not an output or service cap. The plan providers remain
  unassociated with registered routes, so no plan route or exact capacity is
  added. MiniMax's M Plan pages confirm the model set M4 / M3.1 Flash /
  DeepSeek V4.1 Flash without an exact model-ID/limit table; no route or
  capacity change. DashScope Token Plan personal/team pages confirm
  `glm-5.4`, `qwen3.8-max`, `qwen3.8-flash`, `deepseek-v4.1-flash-1214`,
  and team `kimi-k3.1-pro`, but provide no exact plan table; personal's
  omission of Kimi is not negative evidence for team routes. Coding Plan is
  unchanged, and `glm-5.2-fast-preview` stays deferred because its page marks
  international deployment without a protocol contract. Macaron variants
  have no official hit and stay deferred.
- Moonshot's general API page marks `kimi-k2.6` and `kimi-k2.7-code`
  `deprecated: true` with only "planned retirement at the end of December
  2026" and no firm API date; `kimi-k2.7-code-highspeed` appears in the
  parameter table without that deprecation description. All three routes
  stay, and no retirement date is invented. The
  [Kimi Code Plan model page](https://www.kimi.com/code/docs/en/kimi-code/models.html)
  fixes K2.8 Preview and K2.7 Code Highspeed removal at **2027-01-12 20:00
  (UTC+8)** and lists K3.2 Flash with 1M context, image/video input, and
  always-on reasoning, but no output ceiling or plan protocol; those plan
  endpoints remain unregistered and K3.2 Flash stays deferred there.
  `stepaudio-3-chat` remains rejected as an audio conversation model;
  StepFun's `deepseek-v4.1-flash` stays (this cycle's StepFun check was
  sample-only). Xiaomi token plans returned a JS shell and BytePlus returned
  JS redirect shells with no model table, so both stay unconfirmed and
  unchanged.
- OpenAI Codex remains consistent with the recorded GPT-5.6 Sol/Terra
  removal (both absent from the current picker and from registered Codex
  routes). OpenAI's `gpt-image-2` is deprecated with shutdown
  **2027-02-10**, so its route stays; its listed
  `gpt-image-2.6-sunburst`/`-flare` replacements stay deferred as new
  routes without independent endpoint evidence. The official model index
  also lists `gpt-realtime-2.1-mini`, deferred because only the index entry
  was collected (no independent 128K/32K page or route evidence).
  Anthropic's `claude-fable-5-2` / `claude-opus-5-6` /
  `claude-sonnet-5-6` / `claude-haiku-5-5` all match the
  already-registered 1M/128K facts; `claude-opus-4-5-20251101` is
  deprecated with retirement **2027-01-22** and touches no registered
  route. Google's `gemini-4-argon` is deprecated with automatic routing to
  `gemini-4-carbon` on Google's API, so the drafted `gemini/gemini-4-argon`
  addition is declined; `opencode-go`'s live 42-ID listing still includes
  `gemini-4-argon`, so its existing routes stay pending endpoint-specific
  evidence. Google's `gemini-2.5-flash` auto-routes to
  `gemini-3.5-flash-lite` since **2026-12-01**, but Holon has no
  `gemini-2.5-flash` route and `gemini@default/gemini-2.5-flash-lite` is
  not deprecated. xAI's live `grok-4.7`/4.6/4.5/4.3 pages add no routed
  model; `grok-4.20-multi-agent-0309` is beta and deferred. Cohere (19
  models) and Copilot (31 models) match their official lists and have no
  Holon routes.
  OpenRouter's official 491-model list and live `auto` entry authorize no
  aggregate-limit copy into `openrouter@default/auto`. Mistral and Venice
  official pages/APIs remained unreachable (TLS reset, HTTP 000), so their
  routes stay unchanged and unconfirmed, not retired. The unconfirmed
  builtin capacity candidates still lack exact same-endpoint output
  evidence.

## 2026-12-29: endpoint review

The December 29 Beijing cycle pinned the live `models.dev` payload (SHA-256
`6264aeff99b3c3feb767ae02c56b57eeb48aff536738eb8059bfebc78cc07245`,
7,518,888 bytes, sampled **December 28, 2026 20:32 UTC**) against main
`12bf112e4cee`. The pinned refresh (with `--supplement-path`) reported
17 drafted, 65 retained, 1 removed, 137 deferred. Sixteen of the seventeen
drafted entries repeat previously declined candidates (five Macaron V1.1
variants, seven OpenAI healthcare variants, `gemini-4-argon`,
`stepaudio-3-chat`, and the Volcengine dated internal IDs `glm-5-4-261123` /
`kimi-k3-1-pro-261024`); the sole new drafted candidate is
`moonshot/kimi-k3.2-flash`, adopted below. The `openai/gpt-realtime-2.1`
MissingUpstream removal is rejected a nineteenth time. OpenAI's official
[model page](https://developers.openai.com/api/docs/models/gpt-realtime-2.1.md)
still lists it as live at 128,000 context / 32,000 output on Realtime
`v1/realtime` only; the deprecations page names it as the replacement for
older realtime models, not as retired itself.

**Adopted this cycle.**

- `moonshot@default/kimi-k3.2-flash`: Moonshot's official
  [model parameter reference](https://platform.kimi.com/docs/api/models-overview.md),
  [K3.2 Flash quickstart](https://platform.kimi.ai/docs/guide/kimi-k3-2-flash-quickstart.md),
  and [Model List](https://platform.kimi.ai/docs/models.md) document the
  exact `kimi-k3.2-flash` model ID, 1M context, `max_completion_tokens`
  defaulting to 131,072 and settable up to 1,048,576, native image and video
  input, tool calling, streaming, structured output, always-on preserved
  reasoning, and five reasoning-effort levels (`low`/`medium`/`high`/`xhigh`/
  `max`, default `max`). Moonshot's
  [API quickstart](https://platform.moonshot.cn/docs/api/models.md) documents
  OpenAI-compatible Chat Completions and Responses as well as
  Anthropic-compatible Messages APIs; the new route uses the existing OpenAI
  Chat Completions `moonshot@default` endpoint. Add the canonical
  model entry to `supplemental_catalog.json` with 1,048,576 context (95%
  effective, 996,147 auto-compaction threshold), 1,048,576 maximum output
  ceiling, 131,072 default output, image input, reasoning, and the five effort
  levels, preserving the same default-output guard used by the other Moonshot
  K3 models. The new route is explicitly selectable as
  `moonshot@default/kimi-k3.2-flash`; route count 627 → 628 and supplement
  66 → 67 models (17 explicit routes unchanged). The provider's preferred
  route remains `moonshot@default/kimi-k2.7-code`.

**Reviewed and unchanged, declined, or deferred.**

- OpenAI Codex's official
  [model page](https://developers.openai.com/codex/models.md) remains
  consistent with the recorded GPT-5.6 Sol/Terra removal from the picker on
  December 2 and automatic switching from December 23 (Sol → GPT-6.2 Sol,
  Terra → GPT-6.1 Terra); both replacement routes already exist, and the
  remaining `gpt-5.6` / `gpt-5.6-luna` aliases have no documented mapping.
  OpenAI's 41 upstream models add no new endpoint candidate.
- Anthropic's `claude-opus-5-6` / `claude-sonnet-5-6` remain current with the
  already-registered 1M context / 128K output values. Google's
  `gemini@default/gemini-helium` matches its Stable page facts; Carbon retains
  the reviewed 32,768 direct non-streaming contract, Argon has no direct route,
  and no new model shutdown date appears. xAI's current page lists
  `grok-4.7`/4.6/4.5/4.3 without the beta, unrouted
  `grok-4.20-multi-agent-0309`. Mistral and Venice official docs remained
  unreachable (TLS connection reset / HTTP 000); their routes stay unchanged
  and unconfirmed, not retired. OpenRouter's aggregate list (491 models)
  authorizes no aggregate-limit copy into `openrouter@default/auto`.
- Tencent TokenHub's
  [Notice 2602](https://cloud.tencent.com/announce/detail/2602) still schedules
  `hy3` shutdown at **2026-12-30 00:00:00 Beijing** (auto-switch to
  `hy4-flash`), so the three routes stay until the effective date. `hy4-flash`
  is documented as Hy4.1 flash with 1M/960k/64k limits, and
  `deepseek-v4.1-flash-1214` is confirmed on the general and Token Plan pages;
  both already have routes. Token Plan personal also marks
  `kimi-k2.7-code` retiring **2027-01-07**, which is plan-context only while
  the general TokenHub model list still carries it. The international notice
  page returned an empty/blocked body, so that region stays unconfirmed.
- Qianfan's retirement table still schedules the six models (`GLM-5.2`,
  `GLM-5.1`, `Qwen3.5-397B-A17B`, `Qwen3.5-122B-A10B`, `Qwen3.5-27B`,
  `Qwen3.5-35B-A3B`) for **2026-12-31**; keep them until the effective date.
  Volcengine Coding Plan confirms `glm-5.3` retiring **2027-01-05 14:00
  (UTC+8)** and `kimi-k2.8-preview` / `deepseek-v4-flash` retiring
  **2027-01-06 14:00 (UTC+8)**; its table removal of `kimi-k3` follows the
  November 11 shutdown notice and no `kimi-k3` route exists. New Coding Plan
  entries and dated default IDs already have routes; the abbreviated
  `1024K`/`256K`/`384K` limits are not converted into exact integers.
  `doubao-seed-character-251128` remains deferred for missing exact output
  limits/protocol, and BytePlus's three new IDs remain unconfirmed because the
  official model list returned no specification body.
- Moonshot's general API still calls `kimi-k2.6`, `kimi-k2.7-code`, and
  `kimi-k2.7-code-highspeed` "Deprecation expected in late December 2026"
  without a firm date, so those routes stay. Kimi Code Plan marks K2.8
  Preview and K2.7 Code Highspeed for removal **2027-01-12 20:00 (UTC+8)**
  and routes `kimi-for-coding` to K3.2 Flash then; no Kimi Code Plan endpoint
  is registered, and its `k3.2-flash` entry lacks an output limit, so it
  stays deferred.
- DashScope's `glm-5.2-fast-preview` has exact 1M/131,072 specifications but
  no per-model protocol statement, so it stays deferred. MiniMax M Plan
  confirms DeepSeek V4.1 Flash across tiers with OpenAI/Anthropic-compatible
  protocols and keeps its existing routes, but its pages provide no exact
  model-ID/limit table for additional routes. StepFun's
  `deepseek-v4.1-flash` retains its two routes; `stepaudio-3-chat` is an audio
  conversation model and remains rejected. Xiaomi token-plan pages remain a
  JavaScript shell (unconfirmed) with no upstream change.
- Zhipu/Z.AI `glm-4.5v` still publishes only the shorthand `64K`, not the
  exact 65,536; `glm-4.5` and `glm-4.5-flash` remain in the model overview.
  Coding Plan confirms `glm-5.4` availability across tiers but has no
  registered plan endpoint route and lacks exact plan limits/protocol, so it
  stays deferred. DashScope Macaron variants, `qwen-plus-character`, Kimi
  cost/modality drift, and `glm-5.4` open-weight claims remain unconfirmed.

## 2026-12-28: endpoint review

The December 28 Beijing cycle pinned the live `models.dev` payload (SHA-256
`4a99785a01527b65b10da2d66b33c4817ab05401fdd1b5a5e72ef075409743e1`,
7,516,856 bytes, sampled **December 27, 2026 20:32 UTC**) against main
`a4b402d03ae5`. The pinned refresh (with `--supplement-path`) reported
16 drafted, 65 retained, 1 removed, 137 deferred. **No route changes were
adopted this cycle.** Refresh products stayed in the isolated draft, so the
checked-in catalog remains exactly at HEAD.

All sixteen drafted entries repeat previously declined candidates: five
Macaron V1.1 variants (the Alibaba Cloud release page scopes them to the
Singapore/international deployment, with no matching Holon endpoint), seven
OpenAI healthcare variants (the official API model index still lists no such
IDs, rechecked December 27, 2026 21:35 UTC, and no endpoint contract exists),
`gemini-4-argon` (Google marks it deprecated and auto-routes existing
projects to Carbon; no direct route), `stepaudio-3-chat` (the official
StepAudio page classifies it as an audio conversation model rather than a
standard text token-context model), and the Volcengine dated internal IDs
`glm-5-4-261123` / `kimi-k3-1-pro-261024` (aliases of the already-routed
`glm-5.4` / `kimi-k3.1-pro` models).

The `openai/gpt-realtime-2.1` MissingUpstream removal is rejected an
eighteenth time. OpenAI's official
[model page](https://developers.openai.com/api/docs/models/gpt-realtime-2.1.md)
still lists the live 128,000-context / 32,000-output model with no retirement
date, and its endpoint table supports only Realtime `v1/realtime` — not Chat
Completions or Responses. Keep rejecting the removal and keep the model out
of text routes.

The upstream snapshot grew from the December 26 pin reported last cycle
(10,860 → 10,873 upstream model IDs across 330 providers; 23 mapped / 307
unmapped providers) and remains dominated by unmapped aggregators. No
mapped-provider addition escapes the reviewed classes or gains new
endpoint-specific evidence.

**Reviewed and unchanged.**

- OpenAI Codex's official
  [model page](https://developers.openai.com/codex/models.md) again records
  GPT-5.6 Sol/Terra removed from the picker on December 2 and automatic
  switching from December 23 (Sol → GPT-6.2 Sol, Terra → GPT-6.1 Terra),
  with Daybreak Blue and UAE-residency exceptions. Those two routes were
  already removed in the December 23 recheck, and both replacement routes
  already exist. The remaining `openai-codex@default/gpt-5.6` and
  `gpt-5.6-luna` aliases have no documented mapping to Sol/Terra, so they
  stay unchanged.
- Anthropic's official models overview and detail pages confirm
  `claude-opus-5-6` and `claude-sonnet-5-6` with exact 1,000,000 context /
  128,000 output limits; both are already registered with those values.
- Google's
  [Carbon page](https://ai.google.dev/gemini-api/docs/models/gemini-4-carbon.md)
  states 65,536 default synchronous output / up to 1,048,576 with long
  decode. `gemini@default/gemini-4-carbon` retains 32,768/32,768 under the
  previously reviewed direct non-streaming GenerateContent contract, where
  calls without a continuation token are capped at 32,768 and reject larger
  values. The broad page does not override that wire-specific limit. Vertex
  Claude 5.6 confirms the same 1M/128K values, but Holon has no Vertex
  route. `gemini-3.1-flash-tts-preview` shuts down 2027-01-30 and has no
  route; the `gemini-3.1-flash-lite-image` function-calling correction
  affects no existing route field.
- Mistral and Venice official docs remained unreachable (TLS reset / HTTP
  000); their routes stay unchanged and unconfirmed, not retired. Upstream
  `mistral-5-flash` / `mistral-5-nano` already match registered routes.
- OpenCode Go's live `/v1/models` lists 42 IDs (34 chat), including all seven
  upstream-new IDs. `deepseek-v4.1-flash-fast`, `glm-5.3-fast`,
  `kimi-k3.1-pro-fast`, `kimi-k3.2-flash`, and `muse-ember-1.1` already have
  reviewed routes; `subq-savant-1.4` / `1.5` remain unshelled,
  runtime-discovered contributor IDs. Discovery limits and the
  `iceman-contributor-free` context change are not copied into reviewed
  routes. Four registered IDs absent from discovery have no affirmative
  retirement notice and stay.
- StepFun's `stepfun@plan/step-5-preview` and `stepfun@plan/step-router-v1`
  routes are already removed after their official retirement notices; Step
  Plan's current list confirms DeepSeek V4.1 Flash and the remaining models.
  `stepaudio-3-chat` stays rejected as an audio conversation model.
- Moonshot's `kimi-k2.6`, `kimi-k2.7-code`, and
  `kimi-k2.7-code-highspeed` still say only "late December 2026" without a
  firm shutdown date. Kimi Code's new `k3.2-flash` (`kimi-code-plan-cn` /
  `kimi-code-plan-global`) confirms image/video input, but those plan
  endpoints remain unregistered and the upstream 1,048,576 output value is
  rejected.
- Existing schedules remain unchanged: Qianfan's six retirements 2026-12-31,
  Tencent TokenHub's `hy3` retirement (2026-12-30), and
  `kimi-k2.7-code` retirement (2027-01-07) remain confirmed; today's pages
  did not re-confirm dates for `kimi-k2.6` or `kimi-k2.7-code-highspeed`.
  Announcement 2632 schedules `deepseek-v4.1-flash-1017` and its undated
  alias for 2027-01-22, and 2636 records the Hy4 → Hy4.1 flash same-ID
  upgrade; no current route changes. Tencent's international Token Plan page
  stayed captcha-blocked and is unconfirmed, not retired.
- Volcengine's Coding Plan notice confirms `glm-5.3` EOS 2027-01-05 and
  `kimi-k2.8-preview` / `deepseek-v4-flash` EOS 2027-01-06; routes stay until
  those dates. BytePlus, Volcengine, Tencent, and StepFun pages mostly give
  abbreviated K limits; no exact integers were copied.
- DashScope's `deepseek-v4.1-flash-1214` page confirms 1,000,000 context /
  393,216 output, already matching the registered default route; the alias
  release-date drift adds no route. `glm-5.2-fast-preview` remains deferred
  because the Anthropic-compatible Messages page still omits it. `kimi-k3`
  video input is explicitly unsupported, `glm-5.4` video support is Chat
  Completions-only, and `kimi-k3.1-pro-prime` upstream limits lack an
  Anthropic-compatible endpoint contract. `qwen-plus-character` has no
  reviewed route; upstream's 32,768 output is Singapore/global while Beijing
  remains 4,096.
- MiniMax's intl M Plan / CN Token Plan and StepFun's Step Plan confirm
  DeepSeek V4.1 Flash membership; all matching routes already exist.
  Alibaba Token Plan details are unchanged from the December 15 evidence;
  `qwen4-35b-a3b` and `deepseek-v4.1-flash-1214` routes remain in place.
- GitHub Copilot's official table lists 32 GA models and matches the
  upstream +4/-6 diff; Holon has no Copilot routes. OpenRouter's live list
  has 496 models and `openrouter/auto` is unchanged in the upstream diff;
  aggregator limits that conflict with vendor data are not copied.
- Chutes exposes exact `max_output_length: 65536` only for
  `mistralai/Mistral-Nemo-Instruct-2407-TEE`, not the registered
  `unsloth/...` ID; pending candidates gain no exact same-endpoint output
  evidence. Hugging Face's `gpt-oss-120b` provider entries are
  provider-specific, NVIDIA's `kimi-k2.6` remains without an exact output
  limit despite its discovery absence, Together/Fireworks/Cerebras/Groq
  offer only shorthand or unreachable official data, and all remain
  unconfirmed rather than retired.

## 2026-12-27: endpoint review

The December 27 Beijing cycle pinned the live `models.dev` payload (SHA-256
`396d190aa21034d5c368c53b59910c162510b93b9265092b42ccb86d0deef974`,
7,507,677 bytes, sampled **December 26, 2026 20:38 UTC**) against main
`bdcc1c778238`. The pinned refresh (with `--supplement-path`) reported
16 drafted, 65 retained, 1 removed, 137 deferred. **No route changes were
adopted this cycle.** All sixteen drafted entries repeat previously declined
candidates: five Macaron V1.1 international variants (dashscope), seven
OpenAI healthcare variants, `gemini-4-argon`, `stepaudio-3-chat`, and the
Volcengine dated internal IDs `glm-5-4-261123` / `kimi-k3-1-pro-261024`
aliasing already-routed models. The `openai/gpt-realtime-2.1` MissingUpstream
removal is rejected a seventeenth time: OpenAI's official
[model page](https://developers.openai.com/api/docs/models/gpt-realtime-2.1.md)
(rechecked December 26, 2026 20:46 UTC) still lists GPT-Realtime-2.1 as a
live reasoning model with 128,000 context and 32,000 max output, and the
[deprecations page](https://developers.openai.com/api/docs/deprecations)
names it the replacement for `gpt-realtime` / `gpt-4o-realtime` (retiring
2027-01-20).

The upstream snapshot grew from the December 25 pin reported last cycle
(10,839 → 10,860 upstream model IDs across 330 providers). The growth is
dominated by unmapped aggregator providers and repeats already-reviewed or
unrouted entries. Upstream field drift written only to the isolated draft is
not adopted without endpoint-specific evidence: `gemini/gemini-4-carbon`
output 32,768 → 65,536 retains 32,768 for direct non-streaming REST
long-decode limits; the deprecated `gemini/gemini-4-argon` entry has no direct
google route (its opencode-go routes remain unknown capacity); and `zai` /
`zhipuai` GLM-4.5V context 64,000 → 65,536 retains 64,000 pending
exact-endpoint evidence. The
`volcengine/doubao-seed-evolving` modality/effort drift applies only to the
unregistered default entry; Coding Plan / Plan capacities remain unknown.

Endpoint checks (Groups A and B, 2026-12-26 20:43–20:55 UTC, read-only)
confirmed no new admissible routes or affirmative retirements:

- Alibaba Model Studio's December 25 releases list the Macaron V1.1
  `venti-max` / `venti-ultra` variants only under the Singapore international
  deployment scope; the other three Macaron variants have the same scope and
  none appears in Coding Plan or Token Plan. All five drafts stay rejected.
- Tencent TokenHub's [announcement 2632](https://cloud.tencent.com/announce/detail/2632)
  schedules `deepseek-v4.1-flash-1017` and `deepseek-v4.1-flash` retirement
  for **2027-01-22 00:00 Beijing** (automatic migration to the latest
  DeepSeek model, publication-time `DeepSeek-V4.1-Flash-1214`). The routes
  stay live until then; recheck on or after that date.
- Tencent TokenHub's [announcement 2636](https://cloud.tencent.com/announce/detail/2636)
  records `hy4-flash` silently upgraded to Hy4.1 flash from **2026-12-24
  14:00 Beijing**, with the API model ID and pricing unchanged. The model
  list shows label `Hy4.1 flash` for model ID `hy4-flash`; no route,
  capability, or capacity change was adopted.
- Existing schedules are unchanged: Qianfan six retirements **2026-12-31**;
  Tencent `hy3` **2026-12-30 00:00 Beijing** and `kimi-k2.6` /
  `kimi-k2.7-code` / `kimi-k2.7-code-highspeed` **2027-01-07 00:00
  Beijing**; Volcengine `glm-5.3` **2027-01-05 14:00 UTC+8** and
  `kimi-k2.8-preview` / `deepseek-v4-flash` **2027-01-06 14:00 UTC+8**;
  Moonshot `kimi-k2.6` / `kimi-k2.7-code` still only "late December 2026".
- OpenCode Go's live [`/v1/models`](https://opencode.ai/inference/go/v1/models)
  lists 42 IDs (34 chat), unchanged; the four registered IDs still absent
  (`beam-free`, `hy3`, `muse-spark-1.2-contributor`,
  `muse-spark-1.3-contributor`) have no official deprecation notice and are
  not auto-retired.
- OpenRouter's official API still lists `openrouter/auto`; its limits page
  gives no fixed per-model table to copy. GitHub Copilot's 32 GA model IDs
  still have zero routes. Mistral and Venice remained unreachable (TLS reset,
  HTTP 000/0 bytes) and are recorded as unconfirmed, not retired.
- The 18 original builtin capacity candidates remain unconfirmed; no exact
  same-endpoint output evidence was obtained this cycle.

Local gates at the unchanged baseline: models-dev validate (1087 models,
stale=0; supplement 66 models), coverage --check (627 routes), and
sync-generated-pages.py --check all pass. No Rust, data, or generated files
changed, so the Rust fmt/check gates are unaffected by this commit.

## 2026-12-26: endpoint review

The December 26 Beijing cycle pinned the live `models.dev` payload (SHA-256
`45f5a84639de3e5d6e2542bd90532968b11e8e77ccd1ed9971f49a520f7c4e0a`,
7,491,219 bytes, sampled **December 25, 2026 20:36 UTC**) against main
`011256bdd8a5`. The pinned refresh (with `--supplement-path`) reported
16 drafted, 65 retained, 1 removed, 137 deferred. **No route changes were
adopted this cycle.** Fourteen of the sixteen drafted entries repeat
previously declined candidates; the two new drafts are the Macaron V1.1
`venti-max` and `venti-ultra` international variants released December 25
(the Alibaba Cloud
[model releases page](https://www.alibabacloud.com/help/en/model-studio/newly-released-models)
lists them only under the Singapore international deployment scope). The
`openai/gpt-realtime-2.1` MissingUpstream removal is rejected a sixteenth
time: OpenAI's official
[model page](https://developers.openai.com/api/docs/models/gpt-realtime-2.1.md)
(rechecked December 25, 2026 20:58 UTC) still lists GPT-Realtime-2.1 as a
live reasoning model with 128,000 context and 32,000 max output.

The upstream snapshot grew from the December 24 checked-in pin (10,125 →
10,839 upstream model IDs; the December 25 isolated pin reported 10,803).
The growth is dominated by unmapped aggregator providers. The material new
upstream entries for supported providers are already routed or reviewed in
Holon: Anthropic `claude-opus-5-6` / `claude-sonnet-5-6`, `gemini-helium`,
and `mistral/mistral-5-flash` / `mistral-5-nano` are registered in
`supplemental_catalog.json`; Volcengine `doubao-seed-2-2-turbo-261215` and
`coze-2-2-turbo-261215` match the December 24 plan adoptions and their
default-route IDs; `deepseek-v4-1-flash-261214` / `-economy-261214` are the
reviewed December 17 renames; `doubao-seed-character-251128` and
`dashscope/deepseek-v4.1-flash-1214` / `glm-5.2-fast-preview` stay deferred
per their recorded decisions. Deferred additions `gemini/gemini-2.5-flash`
and `gemini/gemini-2.5-pro` are the models shut down 2026-12-01 (stale
upstream listings); the removed `gemini-3*-preview` deferred entries were
never routed.

- OpenCode Go's live [`/v1/models`](https://opencode.ai/inference/go/v1/models)
  (re-sampled December 25, 2026 20:59 UTC) lists 42 IDs (34 chat), unchanged
  from the December 25 re-sample: `subq-savant-1.4` / `1.5`,
  `beam-contributor`, and `iceman-contributor-free` stay runtime-discovered
  contributor IDs; the four registered IDs still absent from the live listing
  (`beam-free`, `hy3`, `muse-spark-1.2-contributor`,
  `muse-spark-1.3-contributor`) have no official deprecation notice and are
  not auto-retired.
- Moonshot / Kimi: the official
  [models page](https://platform.kimi.ai/docs/models.md) (re-sampled December
  25, 2026 20:58 UTC) still lists `kimi-k3.1-pro`, `kimi-k3.1-pro-highspeed`,
  and `kimi-k3` as current; `kimi-k2.5` is fully Deprecated; `kimi-k2.6`,
  `kimi-k2.7-code`, and `kimi-k2.7-code-highspeed` still say "late December
  2026" without a firm shutdown date. No route changes.
- Volcengine Coding Plan's official
  [model deprecation notice](https://ark.volcengine.com/region:cn-beijing/docs/coding-plan-personal-model-deprecation.md)
  has no new sections after the December 23 notice: `glm-5.3` EOS
  **2027-01-05 14:00 (UTC+8)**, `kimi-k2.8-preview` and `deepseek-v4-flash`
  EOS **2027-01-06 14:00 (UTC+8)**. Recheck on or after those dates.
- Qianfan's six **2026-12-31** retirements and Tencent TokenHub's `hy3`
  (**2026-12-30 00:00 Beijing**) and `kimi-k2.6`/`kimi-k2.7-code`/
  `kimi-k2.7-code-highspeed` (**2027-01-07 00:00 Beijing**) dates are
  unchanged; their rechecks fall in later cycles, not today.
- Mistral and Venice remain unreachable per prior cycles and are recorded as
  unconfirmed rather than retired. No affirmative retirement evidence was
  found anywhere this cycle, so no removals. Local gates re-run at the
  unchanged baseline: models-dev validate (1087 models, stale=0; supplement
  66 models), coverage --check (627 routes), and sync-generated-pages.py
  --check all pass. No Rust, data, or generated files changed, so the Rust
  fmt/check gates are unaffected by this commit.

## 2026-12-25: endpoint review

The December 25 Beijing cycle pinned the live `models.dev` payload (SHA-256
`d531bd36e6db382558863df33ff5f7b5642ddbdb3b59f847044472dc991111f6`,
7,464,424 bytes, sampled **December 24, 2026 20:30 UTC**) against main
`e835bc84c5eb`. The pinned refresh (with `--supplement-path`) reported 14
drafted, 65 retained, 1 removed, 137 deferred. **No route changes were
adopted this cycle.** All fourteen drafted entries repeat previously declined
candidates (three macaron international variants, seven OpenAI healthcare
variants, `gemini-4-argon`, `stepaudio-3-chat`, Volcengine
`glm-5-4-261123` and `kimi-k3-1-pro-261024`). The
`openai/gpt-realtime-2.1` MissingUpstream removal is rejected a fifteenth
time: OpenAI's official
[model page](https://developers.openai.com/api/docs/models/gpt-realtime-2.1.md)
(rechecked December 24, 2026 20:37 UTC) still lists GPT-Realtime-2.1 as a
live reasoning model (128,000 context, 32,000 max output, reasoning token
support).

The upstream snapshot grew from the December 24 pin (10,125 → 10,803 upstream
model IDs) but the growth is dominated by unmapped aggregator providers. The
material new upstream entries are already routed in Holon: Anthropic
`claude-opus-5-6` / `claude-sonnet-5-6` (released 2026-12-21; the Anthropic
platform [models overview](https://platform.claude.com/docs/en/models/overview)
lists Opus 5.6, Sonnet 5.6, Fable 5.2, and Haiku 5.5 as the current lineup),
`google/gemini-helium`, and `mistral/mistral-5-flash` / `mistral-5-nano` are
all already registered in `supplemental_catalog.json` and
`metadata-review.json`; models.dev upstream merely caught up this cycle.

**Declined, deferred, or unchanged this cycle.**

- OpenCode Go's live [`/v1/models`](https://opencode.ai/inference/go/v1/models)
  (re-sampled December 24, 2026 20:38 UTC) lists 42 IDs (34 chat). The new
  chat IDs `subq-savant-1.4` and `subq-savant-1.5` (released 2026-12-22), plus
  `beam-contributor` and `iceman-contributor-free`, are unshelled contributor
  IDs and stay runtime-discovered per `090-opencode-go-model-catalog.md`. The
  four registered IDs still absent from the live listing (`beam-free`, `hy3`,
  `muse-spark-1.2-contributor`, `muse-spark-1.3-contributor`) have no official
  deprecation notice and are not auto-retired.
- Moonshot / Kimi: the official
  [models page](https://platform.kimi.ai/docs/models.md) (re-sampled this
  cycle) lists `kimi-k3.1-pro`, `kimi-k3.1-pro-highspeed`, and `kimi-k3` as
  current; `kimi-k2.5` is fully Deprecated; `kimi-k2.6`, `kimi-k2.7-code`, and
  `kimi-k2.7-code-highspeed` still say "late December 2026" without a firm
  shutdown date. No route changes.
- Volcengine Coding Plan's official
  [model deprecation notice](https://ark.volcengine.com/region:cn-beijing/docs/coding-plan-personal-model-deprecation.md)
  has no new sections after the December 23 notice: `glm-5.3` EOS
  **2027-01-05 14:00 (UTC+8)**, `kimi-k2.8-preview` and `deepseek-v4-flash`
  EOS **2027-01-06 14:00 (UTC+8)**. Recheck on or after those dates.
- Qianfan's six **2026-12-31** retirements and Tencent TokenHub's `hy3`
  (**2026-12-30 00:00 Beijing**) and `kimi-k2.6`/`kimi-k2.7-code`/
  `kimi-k2.7-code-highspeed` (**2027-01-07 00:00 Beijing**) dates are
  unchanged; their rechecks fall in later cycles, not today.
- Mistral and Venice remain unreachable per prior cycles and are recorded as
  unconfirmed rather than retired. No affirmative retirement evidence was
  found anywhere this cycle, so no removals.

Local gates re-run at the unchanged baseline: `models-dev validate`
(1087 models, stale=0; supplement 66 models), `coverage --check` (627 routes),
and `sync-generated-pages.py --check` all pass. No Rust, data, or generated
files changed, so the Rust fmt/check gates are unaffected by this commit.

## 2026-12-24: endpoint review

The December 24 Beijing cycle pinned the live `models.dev` payload (SHA-256
`25aefd299a466afa470f257c15972f46ad45d9faa26d4aeb9066028944455419`,
7,441,580 bytes, sampled **December 23, 2026 20:38 UTC**) against main
`c94c98c556d8`. The pinned refresh (with `--supplement-path`) reported 15
drafted, 64 retained, 1 removed, 137 deferred. Fourteen of the fifteen drafted
entries repeat previously declined candidates (three macaron international
variants, seven OpenAI healthcare variants, `gemini-4-argon`,
`stepaudio-3-chat`, Volcengine `glm-5-4-261123` and `kimi-k3-1-pro-261024`);
the sole new drafted candidate is `stepfun/deepseek-v4.1-flash`, adopted below.
The `openai/gpt-realtime-2.1` MissingUpstream removal is rejected a fourteenth
time because OpenAI's official
[model index](https://developers.openai.com/api/docs/models/all.md) and
[model page](https://developers.openai.com/api/docs/models/gpt-realtime-2.1.md)
still list it as Active and as the recommended replacement for deprecated
realtime models.

**Adopted this cycle.**

- `stepfun@default/deepseek-v4.1-flash` and
  `stepfun@plan/deepseek-v4.1-flash`: StepFun's official
  [model list](https://platform.stepfun.com/docs/zh/guides/models/list.md),
  [model page](https://platform.stepfun.com/docs/zh/guides/models/deepseek-v4-1-flash.md),
  [pricing details](https://platform.stepfun.com/docs/zh/guides/pricing/details.md),
  [Step Plan overview](https://platform.stepfun.com/docs/zh/step-plan/overview.md),
  and [Step Plan reasoning API guide](https://platform.stepfun.com/docs/zh/step-plan/integrations/reasoning-api.md)
  independently confirm `deepseek-v4.1-flash` on both the general API and Step
  Plan (monthly cap 10% of Step Plan monthly Credit). The model page documents
  Chat Completions, Messages, and Responses support (Step Plan docs list Chat
  Completions and Messages), 1M context, 384K maximum output, image and video
  input (video via Responses `input_video`), automatic prefix caching
  (≥256 tokens, no explicit `cache_control` breakpoints), and four reasoning
  efforts (`none`/`low`/`high`/`max`, default `high`). Add the canonical model
  entry and explicit `stepfun@plan/deepseek-v4.1-flash` route to
  `supplemental_catalog.json`, recording 1,000,000 context (95% effective
  950,000 compaction trigger), 384,000 output ceiling, `default_max_output_tokens: null`
  (no vendor output default is published), vision, reasoning, and the four
  effort levels without changing preferred routes.
- `volcengine@coding/{doubao-seed-2.2-turbo,coze-2.2-turbo,kimi-k3.2-flash}`
  and `volcengine@plan/{doubao-seed-2.2-turbo,coze-2.2-turbo,kimi-k3.2-flash}`:
  Volcengine's official
  [Coding Plan model release log](https://ark.volcengine.com/region:cn-beijing/docs/coding-plan-personal-model-release.md)
  records all three launching on **December 23, 2026**, and both the
  [Coding Plan overview](https://ark.volcengine.com/region:cn-beijing/docs/coding-plan-personal-plan-overview.md)
  and [Agent Plan overview](https://ark.volcengine.com/region:cn-beijing/docs/agent-plan-personal-plan-overview.md)
  list all three with image input (text/image/video/audio for Seed 2.2 Turbo
  and Coze 2.2 Turbo; text/image/video for Kimi K3.2 Flash). Both plan tables
  publish abbreviated limits (`1024K`/`256K` and `1049K`/`1024K`) while the
  OpenCode client configuration gives `output: 65536`, so context and output
  capacities stay unknown in `metadata-review.json` and reasoning controls stay
  conservatively omitted (matching `volcengine@plan/glm-5.4` and `minimax-m4`).
  Do not add `kimi-k3-2-flash` to `volcengine@default` (its general API page
  returns HTTP 404 and `model-list.md` omits it); the dated general API routes
  `doubao-seed-2-2-turbo-261215` and `coze-2-2-turbo-261215` are already
  registered. Route count 619 → 627.

**Declined, deferred, or newly dated retirements.**

- Volcengine Coding Plan's official
  [model deprecation notice](https://ark.volcengine.com/region:cn-beijing/docs/coding-plan-personal-model-deprecation.md)
  now gives firm shutdown dates: `glm-5.3` (previously undated "retiring soon")
  retires **2027-01-05 14:00 (UTC+8)** (closed to new users 2026-12-22 10:00),
  and `kimi-k2.8-preview` and `deepseek-v4-flash` retire **2027-01-06 14:00
  (UTC+8)** (closed to new users 2026-12-23 10:00). Keep all three until their
  announced EOS dates and recheck then. General API `doubao-seed-2-0-pro-260215`
  stays until EOS **2027-01-22 14:00 (UTC+8)**; `doubao-seed-evolving` audio
  input remains unconfirmed due to conflicting Ark docs (model card vs. audio
  and plan tables).
- BytePlus Coding Plan (`byteplus@coding`) still lists `ark-code-latest` plus
  its eight explicit models with no December 23 additions or new retirements.
- Moonshot / Kimi: official
  [pricing](https://platform.kimi.ai/docs/pricing/chat.md) and
  [models](https://platform.kimi.ai/docs/models.md) pages explicitly state that
  `kimi-k3.2-flash` is not yet available on the Kimi API Platform (domestic or
  international). It is live only on Kimi Code Plan (`api.kimi.com/coding` and
  `api.kimi.ai/coding`, model ID `k3.2-flash`), which has no registered Holon
  endpoint and stays deferred. `kimi-k2.6`, `kimi-k2.7-code`, and
  `kimi-k2.7-code-highspeed` still say "late December 2026" without a firm
  shutdown date.
- DashScope: `glm-5.4` and `glm-5.2-fast-preview` remain absent from the
  [Anthropic-compatible Messages list](https://help.aliyun.com/zh/model-studio/anthropic-api-messages);
  Token Plan (`qwen4-35b-a3b` added December 23) and Coding Plan CN/Intl
  (six models each) have no new additions; `mindlab/macaron-v1.1-*` have zero
  matches in official DashScope docs.
- Qianfan: no new models; the six **2026-12-31** retirements are unchanged;
  `qianfan@default/ernie-5.5-flash-preview` remains deferred because official
  thinking docs (`Wm95lyynv`) show tension between its listed `low`/`medium`/`high`
  options and the general mapping rule (`low`/`medium` → `high`).
- Tencent TokenHub: no new models; `hy3` stays until **2026-12-30 00:00
  Beijing**, and official
  [Notice 101636](https://www.tencentcloud.com/announce/detail/101636) confirms
  `kimi-k2.6`, `kimi-k2.7-code`, and `kimi-k2.7-code-highspeed` retire at
  **2027-01-07 00:00 Beijing** (auto-switched). `hy4` / `hy4-flash` retain
  abbreviated `1M`/`960k`/`64k` limits (with Chat/Responses video input
  documented in `132252`).
- MiniMax (CN/Intl), Xiaomi (default/token-plan), DeepSeek (default/responses),
  and Zhipu (`bigmodel@default`, `zai@default`): no new admissions or
  affirmative shutdowns; BigModel `glm-4.5` remains undated "retiring soon" and
  `glm-4.5-flash` remains a callable auto-routing alias listed in the overview.
- OpenAI Codex (12 routes after December 23 removal of `gpt-5.6-sol`/`-terra`),
  OpenAI (`gpt-image-2` 2027-02-10; `gpt-live-1.2` Live WebRTC; `gpt-6.2-cyber`
  restricted), Anthropic (`claude-opus-5-6`/`sonnet-5-6` Active; `claude-opus-4-5`
  2027-01-22), Gemini (`gemini-helium` Active; `gemini-4-argon` declined on
  direct endpoint; `gemini-3.1-flash-lite` 2027-05-07; `gemini-3.5-flash`
  auto-routed), xAI (`grok-imagine-image-quality` callable alias), and Cohere:
  no route changes.
- OpenCode Go: live [`/v1/models`](https://opencode.ai/inference/go/v1/models)
  lists 41 IDs (33 `chat`, 5 `decision`, 3 `embedding`) with no new chat models
  since December 23's `kimi-k3.2-flash`; the six older unshelled chat IDs stay
  runtime-discovered per `090-opencode-go-model-catalog.md`, and the four
  registered IDs absent from the live listing (`beam-free`, `hy3`,
  `muse-spark-1.2-contributor`, `muse-spark-1.3-contributor`) have no official
  deprecation notice and are not auto-retired.
- Mistral and Venice (direct TLS reset, HTTP 000) and Together (Cloudflare
  HTTP 403) remain unreachable and are recorded as unconfirmed rather than
  retired. OpenRouter (`openrouter@default/auto`), GitHub Copilot (0 routes;
  audit only), Vercel AI Gateway (4/4 live), HuggingFace (1/1 live), Arcee
  (2/2 documented), Chutes, NVIDIA, Synthetic, NearAI, and Fireworks have no
  new route changes this cycle. Retained-entry metadata drift without
  independent endpoint evidence is declined.

## 2026-12-23: OpenAI Codex GPT-5.6 Sol/Terra retirement recheck

Follow-up recheck of the December 23 boundary scheduled by earlier cycles
(the December 22 Beijing cycle deferred this decision until after December 23
16:00 Beijing). No new `models.dev` snapshot was pinned for this targeted
recheck; the upstream general API catalog is unchanged and the generic
`openai` routes are untouched.

**Adopted and removed this recheck.**

- `openai-codex@default/gpt-5.6-sol` and `openai-codex@default/gpt-5.6-terra`
  are removed. OpenAI's model documentation
  ([models](https://learn.chatgpt.com/docs/models), section "GPT-5.6 Sol and
  Terra retirement", rechecked December 23, 2026 08:36 UTC) records that Codex
  removed GPT-5.6 Sol and GPT-5.6 Terra from the model picker for most users
  on December 2, 2026, and starting December 23, 2026 automatically switches
  GPT-5.6 Sol → **GPT-6.2 Sol** and GPT-5.6 Terra → **GPT-6.1 Terra**, with
  exceptions only for Daybreak Blue and UAE inference residency workspaces.
  This affirmative retirement notice, not a listing omission, supports the
  removal. Both replacement routes (`openai-codex@default/gpt-6.2-sol` and
  `openai-codex@default/gpt-6.1-terra`) are already reviewed and unchanged.
  Route count 621 → 619.

No other endpoint decisions change in this recheck.

## 2026-12-23: endpoint review

The December 23 Beijing cycle pinned the live `models.dev` payload (SHA-256
`eab587395d22ed4bff24a6b69d8c9c2ccb9c85f09c01e20438a5d54ab5be73c0`,
7,431,643 bytes, sampled **December 22, 2026 20:33 UTC**) against main
`a3bf2fd7e555`. The pinned refresh (with `--supplement-path`) reported 14
drafted, 65 retained, 1 removed, 135 deferred. All fourteen drafted entries
repeat previously declined candidates (three macaron international variants,
seven OpenAI healthcare variants, `gemini-4-argon`, `stepaudio-3-chat`,
Volcengine `glm-5-4-261123` and `kimi-k3-1-pro-261024`). The
`openai/gpt-realtime-2.1` MissingUpstream removal is rejected a thirteenth
time because the official OpenAI model index and model docs still list it.

**Adopted and removed this cycle.**

- `dashscope@token-plan/qwen4-35b-a3b`: Alibaba's official
  [Token Plan overview](https://help.aliyun.com/zh/model-studio/token-plan-personal-overview)
  lists `qwen4-35b-a3b` in the Qwen Token Plan table, the
  [Anthropic-compatible Messages page](https://help.aliyun.com/zh/model-studio/anthropic-api-messages)
  lists it among supported models, and its
  [model page](https://help.aliyun.com/zh/model-studio/qwen4-35b-a3b)
  publishes 1,000,000 context with 128k non-thinking / 256k thinking output.
  Promote the existing supplemental model card into reviewed built-in metadata
  and add the Token Plan route using the reviewed 1M context, 95% effective
  950k compaction trigger, default output 131,072, output upper limit 262,144,
  and `none`/`low`/`high`/`xhigh` efforts. Token Plan `cache_control` remains
  `false`: the model page does not establish Token Plan cache-breakpoint
  entitlement, matching the reviewed `qwen4-max` subscription policy.
- `opencode-go@default/kimi-k3.2-flash` and
  `opencode-go@messages/kimi-k3.2-flash`: the official
  [`/v1/models`](https://opencode.ai/inference/go/v1/models) response lists
  `kimi-k3.2-flash` as a chat model added December 22, 2026, and the
  [Go Console](https://opencode.ai/console/go) advertises its availability.
  The [Go docs](https://opencode.ai/docs/console/go.md) state that every text
  model also works through the other APIs via Console translation. Add the
  reviewed translation opt-in pair with preferred `default`; keep capacities,
  vision, reasoning and explicit cache unknown rather than copying vendor
  limits or the native listing's 1M context. Route count 619 → 621.
- `stepfun@plan/step-router-v1` is removed. StepFun's official
  [Step Router V1 retirement announcement](https://platform.stepfun.com/docs/zh/announcements/step-router-v1-retirement.md)
  states that the model stopped serving on Step Plan at **December 22, 2026
  12:00 Beijing time**, and the current
  [model list](https://platform.stepfun.com/docs/zh/guides/models/list.md)
  omits it. This affirmative post-retirement announcement, not a listing
  omission alone, supports the removal.

**Declined or deferred this cycle.**

- DashScope `deepseek-v4.1-flash`: the
  [official model page](https://help.aliyun.com/zh/model-studio/deepseek-v4-1-flash)
  now confirms that the undated alias maps to `deepseek-v4.1-flash-1214`.
  Keep the existing `dashscope@default/deepseek-v4.1-flash-1214` route and the
  Token Plan `deepseek-v4.1-flash` / `-1017` / `-1214` routes unchanged; the
  historical `-1017` snapshot is still documented. `glm-5.4` remains unadded
  because the Anthropic-compatible Messages list still omits it;
  `glm-5.2-fast-preview` stays deferred.
- StepFun `stepaudio-3-chat` stays rejected: official audio docs classify it
  as an audio conversation model rather than a standard text token-context
  model, so no text route is registered.
- Kimi Code Plan `k3.2-flash` (`kimi-code-plan-global` and `kimi-code-plan-cn`)
  is a new sample entry on December 22, and the Kimi Code model page announces
  K3.2 Flash with plan-tier eligibility on the membership page. However these
  plan endpoints are not registered in Holon and lack an endpoint contract and
  API details; record and defer rather than opening a new plan endpoint from a
  generic model announcement.
- Qianfan's six December 31, 2026 retirements (`glm-5.1`, `glm-5.2`,
  `qwen3.5-397b-a17b`, `qwen3.5-122b-a10b`, `qwen3.5-27b`,
  `qwen3.5-35b-a3b`) stay until that date, and
  `qianfan@default/ernie-5.5-flash-preview` stays deferred. Tencent TokenHub
  `hy3` stays until 2026-12-30 00:00 Beijing (automatic switch to
  `hy4-flash`); Volcengine `doubao-seed-2-0-pro-260215` stays until EOS
  2027-01-22 14:00 Beijing; Moonshot's `kimi-k2.6` / `kimi-k2.7-code*` stay
  pending a firm shutdown notice. Volcengine now marks `glm-5.3` as
  "retiring soon" without a date; record it and keep the existing coding/plan
  routes until affirmative dated retirement evidence exists. The sample and
  official Volcengine tables no longer list `kimi-k3`, which has no
  registered route, so no route changes.
- OpenAI Codex's
  [model list](https://developers.openai.com/codex/models) still says Codex
  will automatically switch `GPT-5.6 Sol` → `GPT-6.2 Sol` and
  `GPT-5.6 Terra` → `GPT-6.1 Terra` starting December 23. As of December 22
  20:43 UTC the page remains future tense and the OpenAI API model index
  still lists 5.6 Sol/Terra; `openai-codex@default` already contains all four
  IDs. Keep both 5.6 routes and the existing 6.2/6.1 routes without adding
  or replacing anything, and recheck after the Pacific December 23 boundary
  (after December 23 16:00 Beijing) for affirmative retirement language.
  `gpt-image-2` stays until its 2027-02-10 retirement.
- OpenCode Go's remaining 21 sampled IDs absent from the official listing have
  no per-model retirement notice and stay deferred; the eight official
  decision/embedding IDs are non-chat and are not registered. `gemini-4-argon`
  stays declined on the direct Gemini endpoint because official docs
  auto-route it to `gemini-4-carbon`; `gemini-3.1-flash-lite` stays until
  2027-05-07 and `gemini-3.5-flash` remains auto-routed to `3.6-flash`
  without a shutdown date. Anthropic's `claude-opus-5-6` / `sonnet-5-6` are
  Active and `claude-opus-4-5` stays until 2027-01-22. xAI's
  `grok-imagine-image-quality` remains a callable compatibility alias and
  `grok-4.7` is unchanged. Mistral direct docs still fail with a TLS reset
  (HTTP 000); treat Mistral facts as unconfirmed rather than retired.
  OpenRouter keeps only `openrouter@default/auto`, GitHub Copilot has no
  registered routes, Bedrock/Azure have no routes, and the four Vercel routes
  remain in the official API.

## 2026-12-22: endpoint review

The December 22 Beijing cycle pinned the live `models.dev` payload (SHA-256
`d913466bf7aba46ce6a944798eb35c3be32a7f1970b57dc6950e9ae076425878`,
7,382,289 bytes, sampled **December 21, 2026 20:35 UTC**) against main
`0763df453bf8`. The pinned refresh (with `--supplement-path`) reported 16
drafted, 63 retained, 1 removed, 135 deferred. Fourteen of the sixteen drafted
entries repeat previously declined candidates (macaron international variants,
OpenAI healthcare variants, `gemini-4-argon`, `stepaudio-3-chat`, Volcengine
`glm-5-4-261123` and `kimi-k3-1-pro-261024`); the remaining two are the
Anthropic additions below. The `openai/gpt-realtime-2.1` MissingUpstream
removal is rejected a twelfth time because the official OpenAI model index and
model docs still list it.

**Adopted this cycle.**

- `anthropic@default/claude-opus-5-6` and
  `anthropic@default/claude-sonnet-5-6`: Anthropic's official model
  [overview](https://platform.claude.com/docs/en/models/overview) and
  [deprecation table](https://platform.claude.com/docs/en/about-claude/model-deprecations)
  list both as current Active models (not sooner than December 21, 2027), and
  their model pages publish 1M context, 128k maximum output, vision, and the
  standard reasoning effort range. Add both on the default endpoint with the
  reviewed Anthropic defaults (95% effective context, vision and reasoning on,
  parallel tools off). Route count 609 → 619.
- OpenCode Go's official
  [`/v1/models`](https://opencode.ai/inference/go/v1/models) response (HTTP 200)
  now lists `deepseek-v4.1-flash-fast`, `glm-5.3-fast`, `kimi-k3.1-pro-fast`
  and `muse-ember-1.1`, and the
  [Go Console docs](https://opencode.ai/docs/console/go.md) state that every
  text model also works through the other APIs via Console translation. Move
  these four IDs from deferred to reviewed translation opt-ins on both
  `opencode-go@default` and `opencode-go@messages`, keeping capacities unknown
  and not copying vendor limits. `muse-ember-1.1` prefers `messages`; the
  other three prefer `default`. The three older unlisted contributor/free IDs
  stay deferred because there is no retirement notice.

**Declined or deferred this cycle.**

- DashScope `deepseek-v4.1-flash`: the official model page at December 22
  04:40 Beijing time still says the alias is `1017` and is expected to switch
  to `1214` on December 22; the switch is not confirmed. Keep the existing
  `dashscope@default/deepseek-v4.1-flash-1214` route and the Token Plan
  `deepseek-v4.1-flash`/`-1017`/`-1214` routes unchanged, and recheck after
  December 22 12:00 Beijing and on December 23. `glm-5.4` remains unadded
  because the Anthropic-compatible Messages list still omits it;
  `glm-5.2-fast-preview` stays deferred.
- StepFun's `stepfun@plan/step-router-v1` stays until its announced December
  22, 2026 12:00 Beijing retirement; recheck after that time. The announcement
  is still online and the model overview omission is not removal evidence.
- Qianfan's six December 31, 2026 retirements (`glm-5.1`, `glm-5.2`,
  `qwen3.5-397b-a17b`, `qwen3.5-122b-a10b`, `qwen3.5-27b`,
  `qwen3.5-35b-a3b`) stay until that date, and
  `qianfan@default/ernie-5.5-flash-preview` stays deferred. Tencent TokenHub
  `hy3` stays until 2026-12-30 00:00 Beijing (auto-switch to `hy4-flash`);
  Volcengine `doubao-seed-2-0-pro-260215` stays until EOS 2027-01-22 14:00
  Beijing; Moonshot's `kimi-k2.6`/`kimi-k2.7-code*` stay pending the late
  December full shutdown, and Kimi Code's undated "retiring soon" notices are
  recorded without removal.
- OpenAI Codex's
  [model list](https://developers.openai.com/codex/models) repeats the
  December 23 automatic switching (GPT-5.6 Sol → GPT-6.2 Sol, GPT-5.6 Terra →
  GPT-6.1 Terra); keep `openai-codex@default/gpt-5.6-sol` and `-terra` and
  recheck on December 23. `gpt-image-2` stays until its 2027-02-10 shutdown.
  Anthropic's deprecated `claude-opus-4-5` (including the dated ID) retires
  2027-01-22; keep it and record the migration to `claude-opus-5-6`/`5-5`.
- Gemini: `gemini-helium` is confirmed and already registered;
  `gemini-4-argon` stays declined on the direct Gemini endpoint (auto-routes
  to carbon); `gemini-3.1-flash-lite` stays until 2027-05-07 and
  `gemini-3.5-flash` remains auto-routed to `3.6-flash` without a shutdown
  date. OpenCode Go's `gemini-4-argon` entry is independent of the direct
  endpoint and stays.
- xAI's release notes confirm `grok-imagine-image-quality` retired on
  2026-11-02, with requests to it and `grok-imagine-image-pro` now served by
  `grok-imagine-image-2.0-low` without request changes. Keep the existing
  `xai@default/grok-imagine-image-quality` compatibility route because the
  official alias remains callable; no other xAI route changes.
- Mistral direct docs still fail with a TLS reset (HTTP 000); treat Mistral
  facts as unconfirmed rather than removed. Cohere's model overview has no
  sample drift. OpenRouter's official API adds 23 and drops 8 IDs against the
  sample, but only `openrouter@default/auto` is registered and no per-model
  route is added from aggregator data. GitHub Copilot's official GA and
  retirement table matches the sample's +2/-6; runtime discovery remains
  unauthorized and no limits are copied. Xiaomi Token Plan and MiniMax M Plan
  show no new text-model or limit changes. Unassociated plan-node drift is
  observed without endpoint evidence and changes no committed route.

## 2026-12-21: endpoint review

The December 21 Beijing cycle pinned the live `models.dev` payload (SHA-256
`ca8a8e94b965499b7371180bd1900ab8d9e1c487aab5047a808dd9d8a65bc58a`,
7,177,149 bytes, sampled **December 20, 2026 20:33 UTC**) against main
`8d7dcdcd14d8`. The pinned refresh (with `--supplement-path`) reported 14
drafted, 63 retained, 1 removed, 135 deferred. All fourteen drafted entries
repeat previously declined candidates (macaron international variants, OpenAI
healthcare variants, `gemini-4-argon`, `stepaudio-3-chat`, Volcengine
`glm-5-4-261123` and `kimi-k3-1-pro-261024`); the `openai/gpt-realtime-2.1`
MissingUpstream removal is rejected an eleventh time because the official
OpenAI model index and model docs still list it.

**Adopted this cycle.**

- `qianfan@default/glm-5.4`: Baidu Qianfan's
  [model table](https://cloud.baidu.com/doc/qianfan/s/rmh4stp0j) (updated
  December 14, 2026) lists GLM-5.4 with an abbreviated 1M context and 128k
  maximum output, and the
  [retirement mechanism page](https://cloud.baidu.com/doc/qianfan/s/zmh4stou3)
  names it as the successor for the December 31, 2026 retirements. Mirror the
  reviewed Qianfan Chat contract: output ceiling 131,072, context and output
  default unknown, optional reasoning and image input not confirmed by the
  listing. Only the default endpoint is added; no Qianfan coding, plan,
  Messages or Responses route is inferred. Route count 608 → 609; the preferred
  Qianfan route is unchanged.

**Declined or deferred this cycle.**

- `qianfan@default/ernie-5.5-flash-preview` stays deferred: the updated model
  table lists it in the deep-thinking section with abbreviated 1M
  context/output and 300 RPM / 3M TPM, but its public contract fixes effort at
  high with mandatory thinking, and admission still waits for exact-route
  request enforcement with construction-path tests. Abbreviated integers are
  not converted.
- Qianfan's six models with a December 31, 2026 retirement (`glm-5.1`,
  `glm-5.2`, `qwen3.5-397b-a17b`, `qwen3.5-122b-a10b`, `qwen3.5-27b`,
  `qwen3.5-35b-a3b`) remain until the announced date.
- DashScope: `glm-5.4` appears in the default model list and both Token Plan
  pages, but the Anthropic-compatible Messages list still omits it, so
  `dashscope@default/glm-5.4` is not added. `glm-5.2-fast-preview` stays
  deferred. The undated `deepseek-v4.1-flash` alias still maps to `1017` with
  the announced December 22 switch to `1214`; recheck that date.
- StepFun's `step-router-v1` stays until its announced December 22, 2026 12:00
  Beijing retirement. Tencent TokenHub's `hy3` stays until 2026-12-30 00:00
  Beijing, and `kimi-k2.6` / `kimi-k2.7-code*` keep the Token Plan
  January 7, 2027 date alongside Moonshot's late-December notice.
- Volcengine marks `doubao-seed-2-0-pro-260215` 即将下线 with EOS 2027-01-22
  14:00 Beijing; keep the route and recheck after that date.
- OpenAI Codex's [model list](https://developers.openai.com/codex/models)
  repeats the December 23, 2026 automatic switching (GPT-5.6 Sol → GPT-6.2 Sol,
  GPT-5.6 Terra → GPT-6.1 Terra); keep `openai-codex@default/gpt-5.6-sol` and
  `-terra` and recheck after December 23. `gpt-image-2` is deprecated
  (announced 2026-11-10, shutdown 2027-02-10) but still listed; keep it until
  the shutdown date.
- Anthropic's current flagship and registered families stay Active; the
  deprecated `claude-opus-4-5-20251101` (2027-01-22) is not a registered
  route. Gemini's `gemini-helium` stays stable and `gemini-4-argon` stays
  declined; the registered `gemini-3.1-flash-lite` shutdown date is
  2027-05-07 and `gemini-3.5-flash` auto-routes to `3.6-flash` without a
  shutdown date, so no route changes.
- OpenCode Go's listing now publishes 40 IDs (new `deepseek-v4.1-flash-fast`,
  `muse-ember-1.1`, `glm-5.3-fast`, `kimi-k3.1-pro-fast` plus decision and
  embedding IDs) and its docs add Decision and Embedding endpoint sections.
  `deepseek-v4.1-flash-fast` and `muse-ember-1.1` stay deferred pending
  single-endpoint translation review; decision and embedding endpoints fall
  outside Holon's registered route shapes.
- xAI's `grok-4.7` facts are unchanged and `grok-imagine-image-quality` has no
  pricing row and no retirement notice, so it stays. Mistral direct and web
  fetches still fail with TLS resets, so Mistral facts remain at the reviewed
  baseline (unconfirmed, not removed). GitHub Copilot runtime discovery stays
  unauthorized and no limits are copied.
- Upstream window drift adds models to unassociated plan nodes
  (`alibaba-token-plan*`, the two MiniMax coding plans,
  `tencent-token-plan*`, `opencode-go`) and drops `step-5-preview` from the two
  StepFun plan nodes; none of those nodes has a registered Holon route and no
  endpoint evidence is added this cycle, so the committed snapshot is
  unchanged. Retained-entry field drift is declined without independent
  endpoint evidence.

## 2026-12-20: endpoint review

The December 20 Beijing cycle pinned the live `models.dev` payload (SHA-256
`69e8f7b54cd0591fbe413f15e2fd8be15350fae22a7b734839d79821d60398cb`,
7,146,513 bytes, sampled **December 19, 2026 20:31 UTC**) against main
`d6773129caab`. The pinned refresh (with `--supplement-path`) reported 14
drafted, 63 retained, 1 removed, 135 deferred. All fourteen drafted entries
repeat previously declined candidates (macaron international variants, OpenAI
healthcare variants, `gemini-4-argon`, `stepaudio-3-chat`, Volcengine
`glm-5-4-261123` and `kimi-k3-1-pro-261024`); the `openai/gpt-realtime-2.1`
MissingUpstream removal is rejected a tenth time because the official OpenAI
model index and model docs still list it.

**Adopted this cycle.**

- Remove `qianfan@default/deepseek-v4-flash-0731`: Baidu Qianfan's
  [retirement mechanism page](https://cloud.baidu.com/doc/qianfan/s/zmh4stou3)
  (updated December 3, 2026) records `2026-11-04 DeepSeek-V4-Flash-0731 →
  2026-12-04 DeepSeek-V4.1-Flash-1017`, and the official
  [model table](https://cloud.baidu.com/doc/qianfan/s/rmh4stp0j) no longer
  lists the ID. The retirement date has passed and the replacement
  `qianfan@default/deepseek-v4.1-flash-1017` is already registered. No other
  endpoint's `deepseek-v4-flash-0731` route (DashScope default/token-plan,
  Tencent TokenHub) changes.

**Declined or deferred this cycle.**

- Qianfan's six models with a December 31, 2026 retirement (`glm-5.1`,
  `glm-5.2`, `qwen3.5-397b-a17b`, `qwen3.5-122b-a10b`, `qwen3.5-27b`,
  `qwen3.5-35b-a3b`) remain until the announced date; the successor `glm-5.4`
  and `ernie-5.5-flash-preview` routes are not registered yet.
- DashScope's `glm-5.2-fast-preview` stays deferred: the Anthropic-compatible
  Messages page (updated December 15, 2026) still omits it and that protocol
  does not support `reasoning_effort`. The undated `deepseek-v4.1-flash` alias
  still maps to `1017` with the announced December 22 switch to `1214`;
  recheck that date.
- StepFun's `step-router-v1` stays until its announced December 22, 2026 12:00
  Beijing retirement. Moonshot's `kimi-k2.6` and `kimi-k2.7-code*` keep the
  late-December-2026 deprecation notice without an exact shutdown date.
- OpenAI Codex's [model list](https://developers.openai.com/codex/models)
  states GPT-5.6 Sol and GPT-5.6 Terra were removed from the Codex model
  picker on December 2, 2026, with automatic thread switching starting
  December 23, 2026, while API-key sessions are unaffected. Keep
  `openai-codex@default/gpt-5.6-sol` and `-terra` and recheck after
  December 23.
- OpenCode Go's official member listing confirms `deepseek-v4.1-flash-fast`
  (Chat Completions) and `muse-ember-1.1` (Responses); both stay deferred
  pending single-endpoint translation review, and no Zen-only route is added.
  GitHub Copilot, Groq, Cerebras, Vertex Claude and OpenCode Zen changes fall
  outside Holon's registered endpoint groups. xAI's `grok-imagine-image-quality`
  redirect, OpenAI's `gpt-realtime-2.1` and `gpt-image-2` status, Moonshot,
  MiniMax, Tencent Token Plan/TokenHub, Xiaomi, Volcengine, BytePlus, Zhipu,
  Bailing, DeepSeek and the aggregators show no further confirmed route
  change.
- Retained-entry field drift is declined without independent endpoint
  evidence.

## 2026-12-19: endpoint review

The December 19 Beijing cycle pinned the live `models.dev` payload (SHA-256
`d5aea1661ffba3143be87915745a0e18cfeee17364ab5f82c6ee05458ba7eec8`,
7,086,229 bytes, sampled **December 18, 2026 20:31 UTC**) against main
`4042a408058f`. The pinned refresh (with `--supplement-path`) reported 18
drafted, 60 retained, 1 removed, 135 deferred. Fourteen drafted entries repeat
previously declined candidates (macaron international variants, OpenAI
healthcare variants, `gemini-4-argon`, `stepaudio-3-chat`, Volcengine
`glm-5-4-261123` and `kimi-k3-1-pro-261024`); the `openai/gpt-realtime-2.1`
MissingUpstream removal is rejected a ninth time because the official OpenAI
model index and model docs still list it.

**Adopted this cycle.**

- `gemini@default/gemini-helium`: Google's
  [Gemini Helium model page](https://aistudio.google.com/docs/models/gemini-helium)
  marks it stable, with a unified 1,048,576-token context window, 65,536
  default per-request output (up to the shared 1M window), five thinking
  levels (`minimal`/`low`/`medium`/`high`/`xhigh`), text/image/video/audio/PDF
  input, function calling, structured outputs, code execution, computer use
  and context caching, on both GenerateContent and the Interactions API. No
  `gemini-helium-latest` alias exists on the official pages, so none is added.
  Keep the other 16 reviewed Gemini routes (`gemini-4-argon`, `gemini-2.5-flash`
  and `gemini-2.5-pro` retired on December 15, 2026 and auto-routed).
- `mistral@default/mistral-5-flash` and `mistral@default/mistral-5-nano`:
  Mistral's [Mistral 5 announcement](https://mistral.ai/news/mistral-5/)
  introduces the two preview open-weight models; official model pages publish
  a 1M-token context window and 256K output, and the official inference page
  documents Chat Completions and Responses with vision, reasoning, function
  calling and structured outputs. Direct fetches of `mistral.ai` and
  `docs.mistral.ai` still reset TLS from this host (persistent blocking
  recorded in prior cycles), so the page facts were confirmed through
  canonical official-page search snippets plus independent third-party
  reports; recheck exact output and effort controls when direct access is
  possible.
- `volcengine@default/coze-2-2-turbo-261215`: the Ark
  [model list](https://ark.volcengine.com/region:cn-beijing/docs/model-list.md),
  [release announcement](https://ark.volcengine.com/region:cn-beijing/docs/model-release-announcement.md)
  and Responses API capability tables list it as a recommended native
  Responses model with deep thinking, 1024K context, 256K maximum output and
  maximum reasoning chain, GUI tasks, multimodal understanding, tool calling
  and structured output. Register only the default route with the same
  endpoint scoping as the other dated Ark Responses IDs; Coding and Agent
  Plan lists do not mention it, so no subscription route is added.
- Remove `stepfun@plan/step-5-preview`: StepFun's
  [Step Plan retirement notice](https://platform.stepfun.com/docs/zh/announcements/step-5-preview-retirement.md)
  says the model stopped serving on the Step Plan channel at **2026-12-18
  12:00 Beijing time** (04:00 UTC), before this review, and directs callers
  to `step-5`. The paid general API remains unaffected, so
  `stepfun@default/step-5-preview` stays. Keep `stepfun@plan/step-router-v1`
  until its announced December 22, 2026 12:00 Beijing retirement.

**Declined or deferred this cycle.**

- `volcengine@default/doubao-seed-character-251128`: the official model list
  documents a text-generation model (128K context, 96K input, 32K output, tool
  calling, no deep thinking) with Responses API caching, but its release date
  is outside the recency window and the model has been listed since April
  2026; defer a separate route review rather than mixing it into this window.
- DashScope's `glm-5.2-fast-preview` stays deferred: the updated
  Anthropic-compatible Messages page still omits it and that protocol does not
  support `reasoning_effort`. `vanchin/deepseek-v4.1-flash-1214` is recorded
  only. Tencent Token Plan additions match the official plan table but Holon
  has no registered token-plan routes yet, and the TokenHub protocol matrix
  agrees with the existing three routes. Qianfan and Xiaomi stay unchanged.
- OpenAI/Codex, DeepSeek, OpenCode Go (`deepseek-v4.1-flash-fast` and
  `muse-ember-1.1` stay deferred; four listed IDs need a membership baseline
  recheck), xAI, MiniMax and the aggregators (Chutes, NVIDIA, Hugging Face,
  Together, Fireworks, NearAI, Venice, Vercel, Kilo) show no additional
  confirmed route change. Retained-entry field drift is declined without
  independent endpoint evidence.

## 2026-12-18: endpoint review

- DashScope's [DeepSeek V4.1 Flash page](https://help.aliyun.com/zh/model-studio/deepseek-v4-1-flash)
  confirms the Beijing general API supports Chat Completions, Responses and
  Anthropic Messages for `deepseek-v4.1-flash-1214` with 1,000,000 context,
  393,216 maximum output, reasoning, text and image input, tool calling,
  structured output, web search and implicit caching. The
  [Anthropic-compatible Messages page](https://www.alibabacloud.com/help/en/model-studio/anthropic-api-messages)
  (updated December 15, 2026) now lists the model, closing the protocol-evidence
  gap recorded on December 17. Add `dashscope@default/deepseek-v4.1-flash-1214`
  with its own 393,216 output ceiling and description; the shared canonical
  entry's 384,000 ceiling stays scoped to the Beijing Token Plan. Keep
  `dashscope@coding-plan` and `@coding-plan-intl` unregistered. The undated
  `deepseek-v4.1-flash` alias currently maps to `1017` and is expected to
  switch to `1214` on December 22; recheck on that date.
- `dashscope@default/glm-5.2-fast-preview` stays deferred: the updated
  Anthropic-compatible Messages page still lists only `glm-5.3`, `glm-5.2`,
  `glm-5.1`, and `glm-5`, and that protocol does not support
  `reasoning_effort`.
- xAI [release notes](https://docs.x.ai/developers/release-notes) repeat the
  November 2, 2026 retirement of `grok-imagine-image-quality`; requests to the
  slug are still served by `grok-imagine-image-2.0` with `quality: "low"` and
  unchanged request and response shapes. Keep the reviewed compatibility alias
  `xai@default/grok-imagine-image-quality`; the missing upstream record is not
  removal evidence while the redirect remains live.
- OpenAI's [deprecations page](https://platform.openai.com/docs/deprecations)
  marks `gpt-image-2` Deprecated since November 10, 2026 with a February 10,
  2027 shutdown and `gpt-image-2.6-sunburst`/`-flare` replacements. Keep
  `openai@default/gpt-image-2` and recheck before the shutdown date; the
  Images route's text capacity stays not applicable.
- Moonshot's [model list](https://platform.kimi.ai/docs/models) still serves
  `kimi-k3.1-pro`, `kimi-k3.1-pro-highspeed` and `kimi-k3`, and marks
  `kimi-k2.6`, `kimi-k2.7-code` and `kimi-k2.7-code-highspeed` deprecated
  without an exact shutdown date (expected in late December 2026 for existing
  accounts). Keep the three `moonshot@default` routes and recheck before year
  end. Do not add `kimi-k3.1-pro` routes this round: the API keeps a 131,072
  default generation budget against a 1,048,576 ceiling, and its controls are
  not a subscription contract.
- OpenCode's Go discovery listing adds `deepseek-v4.1-flash-fast` (Go and Zen)
  and `muse-ember-1.1` (Go only). Membership is runtime discovery; a reviewed
  translation opt-in registers both `@default` and `@messages` shells, so hold
  both additions until a single-endpoint translation review exists. Do not add
  Zen-only variants.
- Kimi Code's `k3` and `k3-256k` stay through the scheduled December 18, 20:00
  Beijing time (12:00 UTC) removal; this review predates it. Recheck at that
  time.
- The pinned refresh drafted 13 supplement entries (macaron international
  variants, OpenAI healthcare variants, `gemini-4-argon`, Volcengine
  `glm-5-4-261123` and `kimi-k3-1-pro-261024`); all repeat previously declined
  candidates and are declined again. The `openai/gpt-realtime-2.1`
  MissingUpstream removal is rejected an eighth time: the official OpenAI
  model index and model docs still list `gpt-realtime-2.1` and
  `gpt-realtime-2.1-mini`. Retained-entry drift is declined without independent
  official evidence. Rechecked Volcengine, Tencent TokenHub/Token Plan,
  MiniMax, StepFun, Qianfan, Xiaomi (SPA documentation only), SiliconFlow,
  Chutes (decline the third-party UNCENSORED-TEE variant), Novita, OpenRouter,
  Vercel, GitHub Copilot (runtime discovery) and DeepSeek platform legacy
  aliases: no additional confirmed route changes.

## 2026-12-17: endpoint review

- Volcengine's [model list](https://ark.volcengine.com/region:cn-beijing/docs/model-list.md),
  [Responses reference](https://ark.volcengine.com/region:cn-beijing/docs/create-model-responses-api.md)
  and [release notice](https://ark.volcengine.com/region:cn-beijing/docs/model-release-announcement.md)
  now identify the two 1214 native Responses models as
  `deepseek-v4-1-flash-261214` and `deepseek-v4-1-flash-economy-261214`
  (output defaults 131,072), matching the upstream `volcengine` provider.
  Replace the December 16 IDs `deepseek-v4-1-flash-1214-261214` and
  `deepseek-v4-1-flash-1214-economy-261214`; do not convert abbreviated
  context or output text into hard limits. The dotted subscription selector
  `deepseek-v4.1-flash-1214` and the legacy `glm-5.2` compatibility alias
  stay unchanged.
- Gemini [deprecations](https://ai.google.dev/gemini-api/docs/deprecations)
  give elapsed shutdown dates for `gemini-4-argon` (December 15, 2026:
  existing projects auto-route to `gemini-4-carbon`, new projects cannot
  call it), `gemini-2.5-flash` and `gemini-2.5-pro` (both December 1, 2026:
  auto-routing to `gemini-3.5-flash-lite` and `gemini-3.8-flash`). Remove
  those three `gemini@default` routes. Keep `gemini-2.5-flash-lite`
  (explicitly not deprecated), `gemini-3.5-flash` and `gemini-3.7-flash`
  (auto-routing without shutdown dates), and the `-latest` aliases.
- Baidu Qianfan's [model list](https://cloud.baidu.com/doc/qianfan/s/rmh4stp0j)
  lists `deepseek-v4.1-flash-1214` with a 393,216 output ceiling. Add
  `qianfan@default/deepseek-v4.1-flash-1214`, keeping the abbreviated context
  unknown and preserving the existing preferred route.
- Deferred: DashScope's [DeepSeek V4.1 Flash page](https://help.aliyun.com/zh/model-studio/deepseek-v4-1-flash)
  and upstream `alibaba` now list `deepseek-v4.1-flash-1214` on the general
  API (1,000,000 context, 393,216 maximum output). The canonical
  `dashscope/deepseek-v4.1-flash-1214` model entry is scoped to the Beijing
  Token Plan (1,000,000 / 384,000); do not add a default route that would
  inherit those plan facts. Upstream `alibaba-cn`'s
  `vanchin/deepseek-v4.1-flash-1214` is recorded only, consistent with the
  other unrouted `vanchin/*` IDs.
- Deferred: DashScope's [GLM-5.2 Fast Preview card](https://help.aliyun.com/en/model-studio/glm-5-2-fast.md)
  and [GLM guide](https://help.aliyun.com/en/model-studio/glm.md) give a
  Prime-mode Chat Completions example with 1,048,576 context and 131,072
  maximum output, and upstream `alibaba`/`alibaba-cn` list the ID. The
  [Anthropic-compatible Messages page](https://www.alibabacloud.com/help/en/model-studio/anthropic-api-messages)
  (updated December 15, 2026) lists only `glm-5.3`, `glm-5.2`, `glm-5.1`
  and `glm-5`, and the guide states Anthropic-compatible mode does not
  support `reasoning_effort`. Since `dashscope@default` is Anthropic
  Messages, do not route it or carry the Chat effort levels there until
  endpoint/protocol-specific evidence exists.
- Rechecked Tencent TokenHub/Token Plan, DashScope Coding/Token Plans, MiniMax
  M Plan, StepFun, Xiaomi, Moonshot, Volcengine plans, GitHub Copilot
  (runtime-discovered), OpenCode Go (runtime discovery) and OpenAI Codex:
  no additional confirmed route changes. OpenAI Realtime 2.1/mini remain
  listed and are retained again. Partial Chutes, NVIDIA, Synthetic, NearAI and
  OpenCode Go listings without retirement notices stay unchanged pending
  review; Mistral and Venice evidence remained unreachable.

## 2026-12-16: endpoint review

- Volcengine [Coding](https://ark.volcengine.com/region:cn-beijing/docs/coding-plan-personal-plan-overview.md)
  and [Agent](https://ark.volcengine.com/region:cn-beijing/docs/agent-plan-personal-plan-overview.md)
  list `deepseek-v4.1-flash-1214` alongside the rolling selector and confirm
  image input for `kimi-k3.1-pro`. Only Agent lists `minimax-m4`. Do not
  extend these findings to BytePlus. The three dated Ark IDs below are
  separate Responses routes, not plan selectors.
- Tencent's [protocol matrix](https://cloud.tencent.com/document/product/1823/130079)
  lists Chat, Messages and Responses for `deepseek-v4.1-flash-1214`,
  `glm-5.4`, `minimax-m4`, `minimax-m4-highspeed` and `step-5`. The
  [model table](https://cloud.tencent.com/document/product/1823/130051)
  supports reasoning and multimodal input; keep Responses conservative.
  The table lists `deepseek-v4.1-flash-economy`, but the matrix's general
  Chat statement lacks a model-specific row. Defer it pending confirmation.
  [Notice 2568](https://cloud.tencent.com/announce/detail/2568) overrides
  stale rows: remove `deepseek-v4-flash-202605` and
  `deepseek/deepseek-v4-flash-vision-exp` on all three protocols effective
  December 10. The other two Flash IDs are already absent. Keep V4 Pro;
  conditional migration is not a local alias. Recheck 11 routes at
  [December 30, 00:00 Beijing time](https://cloud.tencent.com/announce/detail/2602):
  `hy3` on three protocols and four older vision/role IDs on two each.
  Neither [domestic](https://cloud.tencent.com/document/product/1823/130060)
  nor [international](https://www.tencentcloud.com/document/product/1300/81315)
  Token Plan establishes general API aliases. The separate Coding Plan
  lists only `tc-code-latest`.
- The [Chutes listing](https://llm.chutes.ai/v1/models) confirms the exact
  `deepseek-ai/DeepSeek-V4.1-Flash-1214-TEE` ID, tools, reasoning and images.
  [OpenCode Go](https://opencode.ai/inference/go/v1/models) resolves the
  undated Flash ID to 1214 on native Chat through discovery. Do not copy
  its limits into the Messages translation or add Zen-only variants.
- Rechecked DashScope Coding and Token Plans, Xiaomi, GLM, Kimi Code,
  MiniMax M Plan and Step Plan separately. No other supported selector
  changes confirmed. The international GLM guide was unavailable; retain
  prior evidence. Revisit [Kimi Code](https://www.kimi.com/code/docs/kimi-code/models.html)
  `k3` and `k3-256k` on December 18 at 20:00 Beijing time, not Moonshot API.
  Copilot's 34 entries matched. Keep Codex separate from OpenAI API:
  no new entitlement evidence and no affirmative retirement of `gpt-5.6`.

## 2026-12-15 follow-up: DashScope Token Plan

The [personal](https://help.aliyun.com/zh/model-studio/token-plan-personal-overview)
and [team](https://help.aliyun.com/zh/model-studio/token-plan-team-overview)
tables both list `deepseek-v4.1-flash-1214` alongside the undated and `1017`
IDs, with reasoning, vision and text generation. Add the exact Beijing Token
Plan selector only. The [DeepSeek API](https://help.aliyun.com/zh/model-studio/deepseek-api)
documents Messages and implicit caching: omit explicit `cache_control` by
default. General API availability does not establish a Holon default route;
neither the [China](https://help.aliyun.com/zh/model-studio/coding-plan) nor
[international](https://www.alibabacloud.com/help/en/model-studio/coding-plan)
Coding Plan table lists this snapshot.

## 2026-12-15 incremental review

The Beijing run pinned `99929d0f601b` (December 14 UTC). Of 15 drafts, adopt
three IDs. The reviewed catalog adds 11 routes, not the set proposed by the
unfiltered [refresh summary](refresh-summary.md). See the
[capacity decisions](metadata-evidence.md#incremental-review-2026-12-15).

| Endpoint | Decision |
| --- | --- |
| `minimax` and `minimax-cn` | Both [international](https://platform.minimax.io/docs/m-plan/faq.md) and [China](https://platform.minimaxi.com/docs/m-plan/faq.md) M Plan FAQs include M4 and DeepSeek V4.1 Flash. Register `MiniMax-M4` and `DeepSeek-Flash` on `default` and `m-plan` in each region. International API M4 already existed. Keep `MiniMax-M4-Highspeed` on pay-as-you-go `default` only; no new plan aliases for it. |
| `stepfun` | [Step 5](https://platform.stepfun.com/docs/zh/guides/models/step-5.md) and the [Step Plan API](https://platform.stepfun.com/docs/zh/step-plan/integrations/reasoning-api.md) document `step-5`. Add `default` and `plan` alongside `step-5-preview`, without changing the preferred model or exposing the plan router on the API. |
| DashScope | [DeepSeek API](https://help.aliyun.com/zh/model-studio/deepseek-api) and both personal and team Token Plan tables confirm `deepseek-v4-flash-0731` despite its absence from the summary. Keep plan-specific limits. Team-only K3.1 Pro evidence is insufficient for the shared plan. Retain both coding regions; the shorter upstream China list is not a retirement notice. |
| Volcengine / BytePlus | Keep Ark Coding and Agent Plan request IDs, not the two dated response IDs. No K3 route to retire on either plan. Ark Coding's K3.1 Pro multimodal listing warrants a separate check of the Chat input path and exact token units. BytePlus Coding still lists GLM and DeepSeek; do not copy Ark entitlements. |
| Tencent | Official pages returned a JS challenge. Domestic Token Plan lists bare `deepseek-v4-pro-0813`, international lists `deepseek/deepseek-v4-pro`, Coding lists `tc-code-latest`. None proves the scheduled Pro withdrawal took effect on TokenHub. Recheck the December 30 HY retirement against all three protocols. |
| Other plans | Xiaomi Token Plan retains V2.6 Pro, Flash and tier-limited Pro-Ultraspeed. Both GLM coding regions list 5.4. Kimi Code's December 18 20:00 Beijing `k3` and `k3-256k` sunset does not retire Moonshot API routes. No matching dedicated KUAE, SCNet or Umans plan routes to change. |
| OpenAI / Codex / Copilot | Keep `gpt-realtime-2.1` despite the proposed removal: the official card still lists it, not as a Responses model. The Codex list matches 13 of 14 reviewed slugs; bare `gpt-5.6` missing alone is inconclusive. Recheck Sol/Terra conversation migration on December 23, not an API cutoff. Copilot's 34 supported IDs match upstream; access remains account-specific. |
| OpenCode / gateways | Keep Go discovery protocol-specific (Step 5 Chat, M4 Chat and Messages); Console's conflicting M2.5 listing does not grant Go access. Vercel matched all four reviewed IDs. No deletions from partial gateway lists, Mistral/Venice TLS failures, Together 403 or Arcee 401. |

## 2026-12-14 incremental review

The December 14 Beijing cycle pinned the live `models.dev` payload
(SHA-256 `6f0cd9c7cb8a`, 6,951,624 bytes, sampled **December 13, 2026
20:31 UTC**) against main `1927bc5ee`. The pinned refresh (with
`--supplement-path`) reported 13 drafted, 61 retained, 1 removed, 131
deferred. **No route changes were adopted this cycle**; the single removal
(`openai/gpt-realtime-2.1`, MissingUpstream) was rejected for the seventh
consecutive cycle (the OpenAI API model index, re-verified via a
parent-side fetch and an independent Group B fetch, still lists
GPT-Realtime-2.1 and 2.1 mini) and the refresh products restored to
HEAD, leaving the coverage baseline at 579 routes (validate: 1081
models, stale=0).

Declined: the thirteen drafted candidates repeat the multi-cycle declined
classes (3 macaron v1.1, 7 openai healthcare, stepfun step-5, volcengine
dated internal ids `glm-5-4-261123` and `kimi-k3-1-pro-261024` aliasing
already-routed models) with no new official listing evidence.

Independent evidence re-sampling (Group A 2026-12-13 21:21 UTC; Group B
re-collected 21:38–21:40 UTC after its first run settled without delivering
the evidence archive; both read-only, archived under the cycle evidence
directories) confirmed: the Tencent Token Plan page still labels
`deepseek/deepseek-v4-pro` "scheduled to go offline 2026-12-10" four days
past that date with no executed-offline marker anywhere on the Tencent
pages, and both Tencent providers in the pinned payload still list the
deepseek-v4-pro family, so the in-book routes are retained and rechecked
next cycle (removal requires an executed-offline marker or an upstream
payload removal); the Alibaba Model Studio page no longer shows
`deepseek-v4-flash-0731` while the payload alibaba-cn provider still
lists it — a cross-source inconsistency recorded for follow-up, not an
adopted change; hy-mt3, MiniMax M4, glm-5.4, and Xiaomi Token Plan
listings are unchanged; MiniMax M2.7 stays off the Tencent providers per
announcement 2511 while the MiniMax coding-plan payload still carries it
(no in-book official-endpoint route affected). Group B found no model
changes on any of the ten reachable sources (the only byte-level Codex
page diff is an Astro build artifact; the model slug set is identical),
and noted the opencode console listing MiniMax M2.5 in both its current
and deprecated tables — a contradictory upstream signal flagged for
upstream review with no in-book impact (Holon's official minimax
endpoints route M3/M3.1/M4 only). Mistral and Venice were unreachable
for the seventh consecutive cycle, this time with the local DoH resolver
itself reset; opencode-limits stayed 404 (second consecutive day).
Forward schedule unchanged: Tencent Hy3 goes offline 2026-12-30; the
OpenAI Codex gpt-5.6-sol/terra picker auto-switch lands 2026-12-23; Kimi
K2.7 Code 2027-01-07.

## 2026-12-13 incremental review

The December 13 Beijing cycle pinned the live `models.dev` payload
(SHA-256 `fc101841dea5`, 6,948,779 bytes, sampled **December 12, 2026
20:31 UTC**) against main `56ba7b836`. The pinned refresh (with
`--supplement-path`) reported 13 drafted, 61 retained, 1 removed, 131
deferred. **No route changes were adopted this cycle**; the single removal
(`openai/gpt-realtime-2.1`, MissingUpstream) was rejected for the sixth
consecutive cycle (the OpenAI API index, re-verified via independent Group
B fetch, still lists GPT-Realtime-2.1 and 2.1 mini) and the refresh
products restored to HEAD, leaving the coverage baseline at 579 routes.

Declined: the thirteen drafted candidates repeat the multi-cycle declined
classes (3 macaron v1.1, 7 openai healthcare, stepfun step-5, volcengine
dated internal ids `glm-5-4-261123` and `kimi-k3-1-pro-261024` aliasing
already-routed models) with no new official listing evidence.

Independent evidence re-sampling (Groups A and B, 2026-12-12 20:34–20:43
UTC, read-only, archived under the cycle evidence directories) confirmed:
the Tencent TokenHub and Token Plan pages still list
`deepseek-v4-pro` / `deepseek-v4-pro-0813` without retirement markers
(retained, recheck next cycle); the TokenHub list and announcement 2511
confirm MiniMax-M2.7 went offline 2026-11-17 with no in-book Tencent route
affected; Xiaomi Token Plan pages confirm `mimo-v2.6-pro-ultraspeed` is
available on Pro/Max tiers (in-book since 2026-12-09); the MiniMax
coding-plan pages mention M3/M4 (M4 in-book since 2026-12-05). Mistral
and Venice were unreachable again (TLS reset after ClientHello, sixth
consecutive cycle). Forward schedule unchanged: Tencent Hy3 goes offline
2026-12-30 (opencode-go limit table already shows no hy3 member); the
OpenAI Codex gpt-5.6-sol/terra picker auto-switch lands 2026-12-23
(API-key sessions unaffected); Kimi K2.7 Code 2027-01-07.

## 2026-12-12 incremental review

The December 12 Beijing cycle pinned the live `models.dev` payload
(SHA-256 `52ebbfcc4bd94f029517c195da9d5666531e51dd38395bb48d9d078bcff2cb5f`,
6,927,287 bytes, sampled **December 11, 2026 20:31 UTC**) against main
`1fc6288f4`. The pinned refresh (with `--supplement-path`) reported 11
drafted, 60 retained, 1 removed, 139 deferred.

One adoption: **`openai/gpt-6.3-astra`** (OpenAI flagship released
2026-12-11), adding `openai@default/gpt-6.3-astra` and
`openai-codex@default/gpt-6.3-astra` (coverage 577→579 routes, docs
432→433 models), mirroring the 2026-11 gpt-6.2-astra adoption (#4242).
Evidence: the OpenAI API model index (Group B, re-fetched this cycle)
lists GPT-6.3 Astra as the flagship for complex reasoning and coding; the
official Codex `models.json` lists the `gpt-6.3-astra` slug with
text/image/audio input modalities and the Codex-bundle default context of
272000 tokens (Fast service tier, efforts low–max), so the Codex route's
272000 default context is recorded independently of the API
1050000 maximum, per the existing astra pattern.

Declined: the other ten drafted candidates repeat the multi-cycle
declined classes (3 macaron v1.1, 4 openai healthcare, stepfun step-5,
volcengine dated internal ids aliasing already-routed models) with no new
official listing evidence; the `openai/gpt-realtime-2.1` MissingUpstream
removal is rejected a fifth consecutive cycle (the OpenAI API index,
re-verified via independent Group B fetch, still lists GPT-Realtime-2.1
and 2.1 mini).

Independent evidence re-sampling (Groups A and B, 2026-12-12 00:42–00:47
UTC, read-only, archived under the cycle evidence directories) confirmed:
Alibaba Model Studio still lists glm-5.4 (in-book since 2026-12-08); the
Tencent TokenHub and Token Plan pages still list `deepseek-v4-pro` /
`deepseek-v4-pro-0813` without retirement markers (retained, recheck next
cycle); the TokenHub model list still shows no MiniMax-M2.7. Mistral and
Venice were unreachable again (TLS reset after ClientHello, fifth
consecutive cycle). Forward schedule unchanged: Tencent Hy3 goes offline
2026-12-30; the OpenAI Codex gpt-5.6-sol/terra picker auto-switch lands
2026-12-23 (API-key sessions unaffected); Kimi K2.7 Code 2027-01-07.

## 2026-12-11 incremental review

The December 11 Beijing cycle pinned the live `models.dev` payload
(SHA-256 `6270deb88e3c06d095ba43b814dcba3527bcc269d3491b7a59a9ac1bfc65752f`,
6,918,327 bytes, sampled **December 10, 2026 20:31 UTC**) against main
`6248bdac9`. The pinned refresh (with `--supplement-path`) reported 10
drafted, 60 retained, 1 removed, 139 deferred. **No route changes were
adopted this cycle**; the single removal (`openai/gpt-realtime-2.1`,
MissingUpstream) was rejected for the fourth consecutive cycle and the
refresh products restored to HEAD, leaving the coverage baseline at 577
routes.

Independent evidence re-sampling (Groups A and B, 20:33–20:41 UTC,
read-only, archived under the cycle evidence directories) confirmed:
Alibaba Model Studio and z.ai/Zhipu Coding Plan still list glm-5.4
(in-book since 2026-12-08, no change); Tencent TokenHub and Token Plan
pages still list `deepseek-v4-pro` / `deepseek-v4-pro-0813` without
retirement markers (retained, recheck next cycle); the OpenAI API index
still lists GPT-Realtime-2.1/2.1 mini.

Forward schedule updated from official pages: Tencent Token Plan document
130060 explicitly states **Hy3 goes offline 2026-12-30**; the TokenHub model
list (130051) no longer shows MiniMax-M2.7 while the Token Plan page keeps
a residual 2026-11-17 removal row; GitHub Copilot's supported-models page
records GPT-5.6 Terra retired 2026-11-16 (no in-book Copilot route is
affected); the OpenAI Codex gpt-5.6-sol/terra picker auto-switch lands
2026-12-23 (API-key sessions unaffected; no in-book openai-codex change);
Kimi K2.7 Code 2027-01-07 and Moonshot K2 series end of December remain
tracked. Mistral and Venice were unreachable again (TLS reset after
ClientHello, fourth consecutive cycle); Vercel and the Xiaomi SPA pages
remained JS-rendered and unclosed.

## 2026-12-10 incremental review

The December 10 Beijing cycle pinned the live `models.dev` payload
(SHA-256 `8134896cbe6226b484d0833b5b0de4313fcb1d2eb489368c4fcbd8570faabf89`,
6,905,277 bytes, sampled **December 9, 2026 20:31 UTC**) against main
`ad0919ff3`. The pinned refresh (with `--supplement-path`) reported 10 drafted,
60 retained, 1 removed, 139 deferred.

Two Tencent TokenHub retirements were adopted, resolving the 12-09
scheduled-retirement follow-ups. **Retired:
`tencent-tokenhub@{default,messages,responses}/deepseek/deepseek-v4-flash-0731`
(3 routes) and `tencent-tokenhub@{default,messages,responses}/
deepseek/deepseek-v4-flash` (3 routes).** The 0731 id is covered by Tencent
announcement 2496 (archived this cycle in English and Chinese: TokenHub, ADP
and CloudBase take `deepseek-v4-flash-0731` offline with auto-switch, from
2026-10-31 Beijing on TokenHub and 2026-11-02 on CloudBase, successor
`deepseek-v4.1-flash`), plus the upstream payload removal. The plain slash id
`deepseek/deepseek-v4-flash` left the TokenHub listing on its announced
2026-12-10 date (12-09 archived Token Plan page reading: both `deepseek/
deepseek-v4-flash` and `deepseek/deepseek-v4-pro` leave the listing
2026-12-10); today's pinned payload confirms the flash id is gone from both
tencent endpoints while `deepseek/deepseek-v4-pro` and
`deepseek-v4-pro-0813` remain listed, so the pro routes are retained and
rechecked next cycle. The retirements drop the two models, their six route
policies, aliases and preferred-route references from the builtin snapshot
(−130 snapshot lines), `metadata-review.json` drops the six stale baseline
entries (583→577 routes), and the docs tables drop the two tencent rows
(434→432).

Other signals, all deferred or declined: the ten repeat drafted candidates
(3 macaron v1.1, 4 openai healthcare, stepfun step-5, and the volcengine
internal dated ids aliasing already-routed models) again carry no new
official listing evidence; the MissingUpstream removal of
`openai/gpt-realtime-2.1` is rejected for the third consecutive cycle — the
OpenAI API model index (re-verified December 9, 2026) still lists
GPT-Realtime-2.1 and GPT-Realtime-2.1 mini; the kimi description drift
repeats the 12-08/12-09 declined class and stays at HEAD. The upstream
`deepseek-v4-flash-202605`, `deepseek-v4-pro-202606`, and
`deepseek/deepseek-v4-flash-vision-exp` ids remain absent from the current
listing without a specific offline announcement; per the established
boundary, index absence alone is not retirement evidence and their routes
are retained.

Forward schedule unchanged: `hy3` 2026-12-30; Kimi K2.7 Code 2027-01-07;
Tencent-side MiniMax-M2.7 already removed 2026-11-17; Moonshot K2 series
end of December; the OpenAI Codex gpt-5.6-sol/terra picker auto-switch lands
2026-12-23 (API-key sessions unaffected; no in-book openai-codex change).

## 2026-12-09 incremental review

The December 9 Beijing cycle pinned the live `models.dev` payload
(SHA-256 `3544ccc381b3cca7db0c13badd1ebe0ddd69dec9903111f8c98a2731013106e8`,
6,887,118 bytes, sampled **December 8, 2026 20:31 UTC**) against main
`27f9af6b5`. The pinned refresh (with `--supplement-path`) reported 10 drafted,
60 retained, 2 removed, 139 deferred.

Two Xiaomi route changes were adopted. **Adopted:
`xiaomi@token-plan/mimo-v2.6-pro-ultraspeed`.** The official Xiaomi Token Plan
subscription pages (personal and team, archived 2026-12-08) list
`mimo-v2.6-pro-ultraspeed` in the Pro/Max tiers with pricing, and the two pages
agree. This supersedes the 2026-10-16 exclusion whose FAQ source said Token
Plan did not yet support ultraspeed models. Reasoning-effort options stay
default-endpoint-scoped: the cycle captured no token-plan-specific effort
evidence, so the new route keeps an empty effort list rather than extending
the default-endpoint effort table.

**Retired: `xiaomi/mimo-v2.5-pro-ultraspeed`** (the supplement model, its
implicit default route, and the token-plan route). Official Xiaomi pages state
the V2.5/V2.5-Pro model IDs stopped working with the V2.5 series retirement
effective 2026-10-21, the models page no longer lists the v2.5 series, and the
pinned upstream payload removed the model (v2.6-pro-ultraspeed succeeds it).
This resolves the MissingUpstream defers that preserved the route in the
12-02/12-05/12-08 cycles.

The 12-08 follow-up member-level baseline check is complete: the archived
opencode Go limits table (30 members) again lists neither `hy3` nor
`beam-free`, while `beam-contributor` is listed; the pinned upstream payload
still carries undeprecated `hy3`/`beam-free` entries, and Tencent's `hy3`
retirement takes effect 2026-12-30. The four opt-in translation routes are
retained; recheck at the 12-30 retirement date.

Other signals, all deferred or declined: the ten repeat drafted candidates
(3 macaron v1.1, 4 openai healthcare, stepfun step-5, and the volcengine
internal dated ids aliasing already-routed `glm-5.4`/`kimi-k3.1-pro`) carry no
new official listing evidence; the MissingUpstream removal of
`openai/gpt-realtime-2.1` is again rejected — the OpenAI API model index
(archived 2026-12-08) still lists gpt-realtime-2.1; the eleven retained field
drifts (volcengine effort vocabulary, description drifts, capacity backfills)
repeat the 12-08 rejected classes and stay at HEAD.

Scheduled retirements recorded for their effective dates: the Tencent TokenHub
Token Plan page confirms `deepseek/deepseek-v4-flash` and
`deepseek/deepseek-v4-pro` leave the listing 2026-12-10 (the in-book
`tencent-tokenhub` routes for those ids retire next cycle); `hy3` 2026-12-30;
Kimi K2.7 Code 2027-01-07; Tencent-side MiniMax-M2.7 was already removed
2026-11-17 (its tokenhub ids are asserted retired with no in-book routes,
and the nvidia/together aggregator copies remain upstream-derived). Moonshot
retires the K2 series at end of December. The OpenAI Codex docs announce that
gpt-5.6-sol/terra picker sessions switch automatically on 2026-12-23
(API-key sessions unaffected; no in-book openai-codex change). Venice and
Mistral remained unreachable from this network for the third consecutive
cycle (DNS pollution); no Venice deprecation overlap with in-book routes was
found in the pinned payload.

## 2026-12-08 incremental review

The December 8 Beijing cycle pinned the live `models.dev` payload
(SHA-256 `81f2c06686d7c05574fbd82e08ee2dea88417585d934df73f3def742c8fb4b68`,
6,794,579 bytes, sampled **December 7, 2026 20:32 UTC**) against main
`9229f71f0`. The pinned refresh (with `--supplement-path`) reported 11 drafted,
59 retained, 2 removed, 139 deferred.

Two route changes were adopted. **Retired: `opencode-go@{default,messages}/
hy4-preview` (2 routes).** The official opencode Go inference listing dropped
hy4-preview (38→36 callable members) and removed its pricing row, completing
the double evidence with the Tencent announcement 2559 retirement that took
effect 2026-12-07 00:00 Beijing time; the 2026-12-07 retention of these two
routes is resolved. The pair is dropped from
`OPENCODE_GO_TRANSLATION_OPT_IN`, the builtin snapshot regenerates without the
model, its 2 route policies, and its preferred-route reference (−69 snapshot
lines), and `metadata-review.json` drops the two stale baseline entries.

**Adopted: `dashscope@default/glm-5.4` and `dashscope@token-plan/glm-5.4`.**
The plain id is now officially listed by Alibaba Model Studio: the Token Plan
personal overview capability table lists `glm-5.4` (推理模型、视觉理解、文本生成
— vision, unlike the glm-5.3 row), and the OpenCode integration page ships an
official model config for plain `glm-5.4` (text+image input, 1,048,576-token
context). The pinned upstream `alibaba` and `alibaba-token-plan-cn` providers
both list `glm-5.4` (1M context, 131,072 output, image input, effort
low/high/max), resolving the 2026-12-05→2026-12-07 defer that lacked an
official plain-id listing (only the marketplace id `glm-5-4-by-zhipu` was
visible). The supplement gains the model entry plus the token-plan route;
the default route derives from the alibaba mapping. The marketplace id
relationship stays unregistered: only the plain id carries official
Token-Plan/OpenCode listing evidence.

A capability flip was adopted. **`mistral/zai-glm-5-4` image_input
false→true**: the official Mistral model page
https://docs.mistral.ai/models/zai-glm-5-4 (archived 2026-12-02) states
"GLM 5.4 also takes images, so your agents can work from UI screenshots and
architecture diagrams."

Other signals, all deferred or declined: the ten repeat drafted candidates
(3 macaron v1.1, 4 openai healthcare, stepfun step-5, and the two volcengine
internal dated ids — the latter alias already-routed `glm-5.4` and
`kimi-k3.1-pro`) carry no new official listing evidence; the two
MissingUpstream removals (`openai/gpt-realtime-2.1`,
`xiaomi/mimo-v2.5-pro-ultraspeed`) are again preserved (the OpenAI platform
API index still lists gpt-realtime-2.1); retained-entry drift is declined
without independent official evidence (kimi-k3.1-pro-prime aggregator
capacity claim, kimi-k3 / kimi-k3.1-pro-highspeed / gemini-flash-latest
descriptions, qwen4-35b-a3b default-output flip keeps the 2026-12-07
conservative non-thinking default — the docs row is realigned to the
default_max_output_tokens semantics with 131,072 — and the six volcengine
reasoning-effort vocabulary changes). Official retirement evidence for
`dashscope/qwen4-max-preview` (requests auto-route to qwen4-max at standard
pricing) is documented with no in-catalog routes to remove; the Tencent Token
Plan page retirement marks (Hy3 2026-12-30, Kimi K2.7 Code 2027-01-07,
MiniMax-M2.7) are recorded as scheduled retirements to action on their dates.

Follow-up (listing member baseline): the 12-07 listing archive was cleaned up
with the round's evidence directory, so beyond the confirmed hy4-preview
removal the 38→36 member delta cannot be recomputed member-by-member. `hy3`
and `beam-free` are currently absent from the Go listing and deprecated in
the pinned payload; their opt-in pairs are retained this round pending a
member-level baseline check next cycle (Tencent's scheduled 2026-12-30 hy3
retirement is expected to complete that evidence), while six listing-only
callable ids (embedding/decision variants, jev-1.14) stay runtime-derived
per #4760.

## 2026-12-07 incremental review

The December 7 Beijing cycle pinned the live `models.dev` payload
(SHA-256 `2153a0df4ae27801735d999e8246e68d2cafb18b8705c23d83c2ade35f636197`,
6,774,353 bytes, sampled **December 6, 2026 20:31 UTC**) against main
`33cbade84`. The pinned refresh (with `--supplement-path`) reported 12 drafted,
58 retained, 2 removed, 139 deferred.

Two route changes were adopted. **Retired: `tencent-tokenhub@{default,messages,
responses}/hy4-preview` (3 routes).** The official Tencent announcement
https://cloud.tencent.com/document/product/1823/2559 confirms hy4-preview was
retired from TokenHub (plus ADP and CloudBase) at Beijing time 2026-12-07
00:00, with eligible postpaid and Token Plan users auto-migrated to `hy4` and
unmigrated calls failing; the TokenHub model list still carries the
2026-12-07 retirement mark while `hy4`/`hy4-flash`/`hy3` remain on sale without
one. The removal follows the 2026-11-18 retirement precedent (#4242):
the ID is dropped from `TENCENT_TOKENHUB_ADDITIONAL_MODEL_IDS` and its
responses/chat test entries, the builtin snapshot regenerates without the
model or its 3 routes, and the docs table row is removed.

**Adopted: `dashscope@default/qwen4-35b-a3b`** (previously deferred for lack of
official evidence). The official Alibaba Model Studio model card
https://help.aliyun.com/zh/model-studio/qwen4-35b-a3b (released 2026-12-04)
confirms the open-weight sparse MoE Qwen4 35B-A3B with a 1M-token context,
128K non-thinking / 256K thinking max output length, and text/image/video
input modalities; the 2026-12-05 defer is resolved with direct official
listing evidence, so the supplement gains the entry with mirror-conservative
reviewed values.

The two opencode-go `hy4-preview` routes (default/messages) are **retained**:
the official opencode Go inference listing and pricing page still list
hy4-preview ($30/$120 tier) after the Tencent retirement, so opencode has not
followed the upstream vendor. Removal evidence exists only for the
Tencent-side endpoints.

Other signals, all deferred or unchanged: `dashscope/glm-5.4` remains drafted
but the Alibaba Model Studio listing still exposes only
`glm-5-4-by-zhipu` (ZHIPU/GLM-5.4, listed 2026-12-02) with no plain
`glm-5.4` entry, so the plain id stays deferred pending an official listing;
the ten repeat drafted candidates and the two MissingUpstream removals
(`openai/gpt-realtime-2.1`, `xiaomi/mimo-v2.5-pro-ultraspeed`) are unchanged
from 2026-12-06; the Venice Deprecation Tracker is now confirmed via the
official GitHub source `veniceai/api-docs@81b380e6` (2026-12-06):
`qwen3-235b-a22b-thinking-2507` was removed 2026-12-03 and stays listed for
30 days (~2027-01-02), so the venice #092 route is retained inside the window
with the replacement watch recorded; Mistral `zai-glm-5-4` is GA since
2026-12-02 per official docs snapshots but remains deferred per the standing
policy that Mistral-page absence/presence alone has not been re-reviewed this
cycle; the opencode Go listing grew to 38 callable models — membership is
runtime-derived per #4760, no static change required.

Coverage routes 586→584 (−3 retired, +1 adopted); `coverage --check` and
`models-dev validate` pass on the changed tree.

## 2026-12-06 incremental review

The December 6 Beijing cycle pinned the live `models.dev` payload
(SHA-256 `d52cbd16cc96e3888d36033ff07ef55b28f1b79ac3a807ec31efa6abb7d88eab`,
6,776,988 bytes, sampled **December 5, 2026 20:31 UTC**) against main
`9c156cd13`. The pinned refresh (with `--supplement-path`) reported 12 drafted,
58 retained, 2 removed, 139 deferred. No adoptable route change was identified
this cycle; the review is docs-only.

Ten of the twelve drafted entries repeat previously declined candidates
(3 macaron v1.1 variants, 4 openai healthcare variants, `stepfun/step-5`,
`volcengine/glm-5-4-261123`, `volcengine/kimi-k3-1-pro-261024`; the two
volcengine dated-internal IDs alias models already routed as
`volcengine@*/glm-5.4` and `volcengine@default/kimi-k3-1-pro`). The 2 removals
are the same MissingUpstream pair as prior cycles
(`openai/gpt-realtime-2.1`, `xiaomi/mimo-v2.5-pro-ultraspeed`), both still
preserved per prior official-page listings.

New drafted signals this cycle, both deferred: `dashscope/glm-5.4` (the
aggregator now lists glm-5.4 under its alibaba and alibaba-token-plan
providers, but the Alibaba Model Studio catalog captured this cycle
(https://help.aliyun.com/zh/model-studio/models, lastModified 2026-12-04)
still lists `glm-5.3` and `ZHIPU/GLM-5.3` with no plain `glm-5.4` entry, and
the GLM series call page lists glm-5.2/glm-5.3 only — deferred pending
official DashScope listing); `dashscope/qwen4-35b-a3b` remains absent from
every official DashScope page captured (deferred, second cycle). The official
opencode Go inference listing returned 37 callable models (glm-5.4,
minimax-m4, qwen4-max included); membership is runtime-derived per #4760, no
static change required.

Watch items recorded from the China evidence group: the Tencent TokenHub
product page marks `hy4-preview` with a 2026-12-07 retirement countdown while
`hy3` remains on sale without a retirement mark — the five in-ledger
`hy4-preview` routes (3 tencent-tokenhub, 2 opencode-go) stay unchanged this
cycle and are scheduled for re-review on/after 2026-12-07; Volcengine retired
`kimi-k3` on 2026-11-25 (migration to kimi-k3.1-pro), already reflected by
the checked-in volcengine set. The Venice deprecations page could not be
fetched this cycle from any of the three attempted routes (TLS resets and a
522 upstream), so the `qwen3-235b-a22b-thinking-2507` removal-window status
is unverified this cycle; the route stays within its 30-day listing window
per the 2026-12-05 review.

No route, capacity, or documentation table change was adopted; coverage
`--check` passes on the unchanged tree (routes 586).

## 2026-12-05 incremental review

The December 5 Beijing cycle pinned the live `models.dev` payload
(SHA-256 `f87bdb61077f48726f92d2cabc25ac4e8ad5659534a66493a5a21f3e52c6ad0c`,
6,753,669 bytes, sampled **December 4, 2026 20:44 UTC**) against main
`26c99bf34`. The pinned refresh (with `--supplement-path`) reported 12 drafted,
57 retained, 2 removed, 139 deferred. Ten drafted entries repeat previously
declined candidates (3 macaron v1.1 variants, 4 openai healthcare variants,
`stepfun/step-5`, `volcengine/glm-5-4-261123`, `volcengine/kimi-k3-1-pro-261024`);
the 2 removals are the same MissingUpstream pair as prior cycles
(`openai/gpt-realtime-2.1`, `xiaomi/mimo-v2.5-pro-ultraspeed`), both still
listed by their official vendor pages in prior reviews, so both remain
preserved.

**Adopted this cycle: MiniMax-M4 on `minimax@default`.** MiniMax released M4
on 2026-12-03: the official API docs page
([platform.minimax.io/docs/guides/text-generation](https://platform.minimax.io/docs/guides/text-generation),
dateModified 2026-12-03) and the official research blog
([minimax.io/blog/m4](https://www.minimax.io/blog/m4)) describe a
2.74T-parameter natively multimodal model with a 1M-token context window
(direct page fetches from this network return the SPA shell; the official
statements were captured via the official docs page fetch plus search-index
snippets of the same official pages). The new supplement entry mirrors the
reviewed MiniMax family entries: context 1,000,000 with 95% budget, output
ceiling 262,144 per the pinned upstream sample, `supports_reasoning` true with
low/medium/high/xhigh/max effort options, `image_input` true (natively
multimodal, text+image input modalities). Corroborating official listings:
Alibaba Model Studio catalog lists `MiniMax/MiniMax-M4` (text generation),
the Tencent TokenHub model table lists `minimax-m4` (1M/1M/256k) with a
2026-12-03 product-news announcement, and the official opencode Go bundle
console table lists MiniMax M4 (New). Supplement ledger grows 59→60 models,
routes 585→586; `docs/website/(zh-CN/)reference/models.md` gain one minimax
row (432→433 header count).

Declined / deferred this cycle: the 10 repeat drafted candidates above (no
new official evidence); `dashscope/qwen4-35b-a3b` is a newly drafted candidate
but appears on no official DashScope page captured this cycle (the Model
Studio catalog capture lists qwen4-max, not qwen4-35b-a3b), so it is deferred
pending official vendor evidence. The opencode Go bundle upstream sample grew
to 47 members with new official console members (`glm-5.4`, `qwen4-max`,
`minimax-m4`, `longcat-2.5`, `beam-contributor`); membership and capacities
are runtime-derived from the live listing per #4760, so no static change is
required, and `kimi-k2.7-code` remains on its adopted legacy trajectory
(official deprecation date 2026-12-01 passed; still listed through the 30-day
window). The Tencent TokenHub official table now also lists `minimax-m4` and
`step-5` (2026-12-02 product news) alongside the checked-in preview IDs; the
checked-in TokenHub set remains the 2026-11-27 reviewed snapshot and a
dedicated propagation review is recorded as a follow-up rather than adopting
aggregator-side additions in this cycle (per the 2026-12-03 precedent of
adopting GLM-5.4 only on native vendor endpoints). Volcengine Coding Plan
marks `kimi-k3` as retiring soon; no `volcengine@*/kimi-k3` route exists, and
the kimi-k3 routes on moonshot, opencode-go, and tencent-tokenhub are
unaffected by the Volcengine warning (no action).

Venice: the official Deprecation Tracker
([docs.venice.ai/overview/deprecations](https://docs.venice.ai/overview/deprecations),
captured from the official `veniceai/api-docs` repository) lists
`qwen3-235b-a22b-thinking-2507` as Deprecated with removal date
2026-12-03 and recommended replacement `qwen3-235b-a22b-instruct-2507`; the
same page states models remain listed for 30 days after their removal date.
The routed `venice@default/qwen3-235b-a22b-thinking-2507` stays this cycle
(still inside the 30-day listing window; the 2026-11-30 review found the
official API serving it online with no deprecation field), with a scheduled
recheck to remove the route once the listing/API removal is confirmed. The
replacement `qwen3-235b-a22b-instruct-2507` (128K/16K) holds no #092 trait
and is not admitted, consistent with the lightning-30b decision.

Special endpoints (coding-plan / code-plan / token-plan / openai-codex
families) show no other mapped-provider membership changes: the Alibaba
Coding Plan official list is unchanged (qwen3.7/3.6/3.5-plus, kimi-k2.5,
glm-5, MiniMax-M2.5; glm-4.7 and the qwen3-coder series remain absent per the
established keep boundary), DashScope's qwen4-max formal page is unchanged,
Tencent's Hy-MT2 and Hy-MT3 coexist, and the OpenAI public model index still
lists GPT-Realtime-2.1.

## 2026-12-04 incremental review

The December 4 Beijing cycle pinned the live `models.dev` payload
(SHA-256 `76b0644279393a59cdc508e4dc901b2c5f09f06167cd49b609fd682aa4baf079`,
6,713,204 bytes, sampled **December 3, 2026 20:30 UTC**) against main
`57a851fb1`. The pinned refresh (with `--supplement-path`) reported 10 drafted,
56 retained, 2 removed, 139 deferred. Nine drafted entries repeat previously
declined candidates (3 macaron v1.1 variants, 4 openai healthcare variants,
`stepfun/step-5`, `volcengine/kimi-k3-1-pro-261024`); the 2 removals are the
same MissingUpstream pair as prior cycles (`openai/gpt-realtime-2.1`,
`xiaomi/mimo-v2.5-pro-ultraspeed`), both still listed by their official vendor
pages in prior reviews, so both remain preserved.

**Adopted this cycle: GLM-5.4 on `mistral@default`.** Mistral announced
day-zero availability of Z.ai's GLM-5.4 on Mistral Cloud on December 3
([mistral.ai/news/glm-5-4](https://mistral.ai/news/glm-5-4), Model ID
`zai-glm-5-4`) and the official documentation page
`docs.mistral.ai/models/zai-glm-5-4` exists; direct fetches of both pages from
this network remain connection-reset (persistent Mistral blocking observed in
prior cycles), so page content was confirmed via search-index snippets of the
official pages plus multiple independent third-party reports (1M context,
thinking mode, function calling; Mistral news snippet states Model ID
`zai-glm-5-4`). The new route mirrors the reviewed `mistral/zai-glm-5-3`
entry (context 1,048,576, 95% budget, reasoning low/high/max) with output
128,000 per the pinned upstream sample; `image_input` stays false — the sample
omits it while third-party reports claim image input, so it is recorded as a
conservative omission pending direct official-page access. Supplement ledger
grows 58→59 models, routes 584→585; `docs/website/(zh-CN/)reference/models.md`
gain one mistral row (431→432 header count).

Declined this cycle: the 9 repeat drafted candidates above (no new official
evidence); upstream field/description drift on existing supplement entries
(kimi-k3 wording, moonshot kimi-k3.1-pro unreviewed-capacity backfill to
1M/131072, gemini flash description and 128K output backfill) — none has
independent endpoint evidence, so the checked-in reviewed values stay; the
upstream removal of `openai/chatgpt-image-latest`, `gpt-image-1-mini`, and
`gpt-image-1.5` touches no checked-in Holon route (no action); new upstream
aggregator plan nodes `amd-tokenlab` and `tokenharbor` are unassociated
candidates with no Holon endpoint mapping or contract evidence (deferred).
Special endpoints (coding-plan / code-plan / token-plan / openai-codex
families) show no new mapped-provider membership changes beyond the glm-5.4
entries already adopted on 2026-12-03; the upstream `zai`/`zhipuai` glm-5.4
additions match that adoption.

## 2026-12-03 incremental review

The December 3 Beijing cycle pinned the live `models.dev` payload
(SHA-256 `b7e55ec646b5ca6ec1672683fe4acfaa47d7d36b7115c09e0a77e12ccb2b1e27`,
6,713,009 bytes, sampled **December 2, 2026 20:31 UTC**) against main
`0fa3d7aed`. The pinned refresh (with `--supplement-path`) reported 12 drafted,
56 retained, 2 removed, 139 deferred. Nine drafted entries repeat previously
declined candidates (3 macaron international variants, 4 openai healthcare
variants, `stepfun/step-5`, one volcengine internal id); the 2 removals are the
same MissingUpstream pair as prior cycles (`openai/gpt-realtime-2.1`,
`xiaomi/mimo-v2.5-pro-ultraspeed`), both still listed by their official
vendor pages, so both remain preserved.

**Adopted this cycle: GLM-5.4 on `bigmodel@default` and `zai@default`.** The
Zhipu official model page
([docs.bigmodel.cn/cn/guide/models/glm-5.4](https://docs.bigmodel.cn/cn/guide/models/glm-5.4),
fetched December 2, 21:02 UTC) lists GLM-5.4 with a 1M context and 128K output,
image/video input, and Coding Plan availability; the Volcengine Coding Plan and
Agent Plan model tables (A-group captures V04/V05) list `glm-5.4` at
1024K/128K alongside glm-5.3. Both new routes mirror the reviewed glm-5.3
entries (context 1,000,000, output 131,072 per the established table-caliber
record, reasoning + image input); preferred-model order is unchanged (glm-5.3
stays first, so no default/fallback behavior changes). Ledger grows 582→584
routes; snapshot 352→354 models; `docs/website/(zh-CN/)reference/models.md`
gain one bigmodel and one zai row (429→431 header count).

Declined this cycle: `mistral/zai-glm-5-4` (Mistral official models.md does not
list it — sample-only entry, deferred); `anthropic/claude-sonnet-4-5` removal
signal (Anthropic official docs still list it; the removal exists only in the
models.dev sample); opencode-go sample growth to 45 members vs the live
`/v1/models` listing at 35 (aggregation drift — catalog membership derives
from the live listing, no action); the new venice models (nvidia-nemotron-3-5-
lightning-30b-a3b, gemini-4-carbon, claude-fable-5-2, inkling-2-mini,
gpt-6.2 series) fail the #092 admission policy (empty traits or beta flags),
and venice removesAt batches do not touch reviewed routes. Special endpoints
(coding-plan / code-plan / token-plan / openai-codex families) were rechecked
via the A/B evidence captures: Volcengine plan tables include glm-5.4,
kimi-k2.8-preview output stays 128K as adopted, the live Go listing is
unchanged at 35 members with the 12-01 renames intact, and `kimi-k2.7-code`
does not reappear.

Non-blocking observation: the checked-in `docs/website/reference/models.md`
header count (429) predates the #4760 manual removal of the static opencode-go
rows and no longer matches what `holon-docgen models` computes post-#4760
(the tool still emits opencode-go rows and a different model count). This
cycle keeps the existing convention (increment the header count) and leaves
the docgen/manual-edit divergence for a maintainer decision.

## 2026-12-02 incremental review

The December 2 Beijing cycle pinned the live `models.dev` payload
(SHA-256 `772fe26ea4013217abdef44bff09958c4358db1a48067d85066ff9825acf70f3`,
6,617,971 bytes, sampled **December 1, 2026 20:44 UTC**) against main
`02d44fa32`. The pinned refresh (with `--supplement-path`) reported 9 drafted,
56 retained, 2 removed, 147 deferred; every drafted candidate was a repeat of
a December 1 declined entry (3 macaron international variants, 4 openai
healthcare variants, `stepfun/step-5`, one volcengine internal id), so the
supplement stays at HEAD unchanged. The 2 removals are the familiar
MissingUpstream pair (`openai/gpt-realtime-2.1`, `xiaomi/mimo-v2.5-pro-ultraspeed`);
the OpenAI public model index still lists GPT-Realtime-2.1 and the Xiaomi page
still lists the mimo variant, so both routes are preserved.

The upstream `alibaba-coding-plan(-cn)` entries dropped `glm-4.7` in this
window and the official Aliyun [Coding Plan page](https://help.aliyun.com/zh/model-studio/coding-plan)
(fetched December 1, 20:53 UTC) lists the other six plan models but no
`glm-4.7` (it also omits `qwen3-max-2026-01-23` and the qwen3-coder ids that
were previously ruled retained). Under the recorded boundary "absence from the
official plan list is not retirement evidence for routes already reviewed",
`dashscope@coding-plan/glm-4.7` is retained.

Volcengine's official plan JSON and plan tables now state a 128000 output
limit for `kimi-k2.8-preview` uniformly, confirming the 128K value adopted on
November 29; no further change is needed. Tencent announcement 2602 (verified
again this cycle) retires only vision/role models off the reviewed chat routes.

The official [Go model listing](https://opencode.ai/inference/go/v1/models)
held at 35 members with no additions or removals versus December 1. Mistral's
docs now show a hosted third-party `deepseek-v4.1-flash-1017` (beta) and
Venice's changelog removes `nemotron-cascade-2-30b` / marks
`nemotron-3.5-lightning-30b` New, but none of those ids are reviewed routes
here (evidence via search snapshots; docs.mistral.ai and api.venice.ai were
network-reset from this host), so no route changes follow. Mistral's
`codestral-latest` / `mistral-medium-latest` deprecation flags remain
unconfirmed by any official `-latest` contract line and stay retained.

Result: zero route changes this cycle.

## 2026-12-01 incremental review

The December 1 Beijing cycle pinned the live `models.dev` payload
(SHA-256 `8941cc1098f31a496c2bc14c6d6eab1dae039f496f64e6c52a120a13e248e86e`,
6,898,484 bytes, sampled **November 30, 2026 20:31 UTC**) against main
`95cae4fcd`. A first pinned refresh run omitted `--supplement-path` and its
fresh 49-model draft was discarded; the reviewed supplement was then refreshed
in place (9 drafted, 56 retained, 2 removed, 147 deferred).

Adopted from the official [Go model listing](https://opencode.ai/inference/go/v1/models)
(2026-11-30 20:39 UTC, SHA-256
`252329e67deebfade76d1c8f7959d76da762608de2377ae0d07e215585dcb551`, byte-identical
across the OpenAI/Anthropic/Zen views), which went from 37 to 35 members:

- `hy4-flash-free` → `hy4-flash` (free → paid, $0.07/$0.281): the reviewed
  facts are unchanged (1048576 context, 983040 input, 65536 output, efforts
  `none`/`high`, image input). `opencode-go@{default,messages,responses}/hy4-flash-free`
  is renamed `hy4-flash`.
- `step-5-preview` → `step-5` (pure rename; 1000000/65536 and pricing
  unchanged): `opencode-go@{default,messages,responses}/step-5-preview` is
  renamed `step-5`. `step-5-preview-free` stays untouched — the listing still
  serves it.
- `kimi-k2.7-code` left the listing and the reviewed text table exactly like
  `kimi-k2.6` before it: the translated `@messages` and `@responses` routes
  are removed and `opencode-go@default/kimi-k2.7-code` is retained as a
  historical mapping. DashScope, Moonshot, and Tencent TokenHub routes for the
  same model are unaffected; no Alibaba/Moonshot/Tencent retirement evidence
  appeared this cycle.
- `hungerg-free` left the listing too, but never had a route.

Recorded, no route change this cycle:

- Tencent announcement [2602](https://cloud.tencent.com/announce/detail/2602)
  (November 30) retires `hy3` (auto-switch `hy4-flash`),
  `hunyuan-t1-vision-20250916`, `hy-vision-2.0-instruct`, `hy-role`, and
  `hunyuan-role-latest` on TokenHub/ADP/CloudBase at Beijing time
  **2026-12-30 00:00**. Nine `tencent-tokenhub@{default,messages,responses}`
  routes are affected and stay until the effective date;
  `opencode-go@*/hy3` is unaffected while the Go listing still serves `hy3`.
- DashScope `qwen4-max-preview`: the [qwen4-max page](https://www.alibabacloud.com/help/en/model-studio/qwen4-max)
  now states directly that the preview is retired with automatic routing to
  `qwen4-max`; no in-ledger route exists.
- Mistral upstream flags `codestral-latest` and `mistral-medium-latest` as
  deprecated. The official [models.md](https://docs.mistral.ai/models.md) is
  byte-identical to the November 18 archive and carries no `-latest` alias rows,
  so this stays an aggregator-only signal. The same page deprecates
  `mistral-medium-3-5` and `mistral-large-2512` with retirement 2027-04-30;
  neither has an in-ledger route.
- `gemini-4-argon`: the Go listing limit is unchanged for the third
  consecutive sample and the 50% promo pricing expired as documented (cost
  change only). Google's [models index](https://ai.google.dev/gemini-api/docs/models)
  still reads "Max output 64K / 1M tokens" while the upstream `google` entry
  says 32768; the ambiguous prose is not converted (stepfun 64K precedent), and
  `gemini@default/gemini-4-argon` keeps 32768 pending a precise google@default
  contract. Translated opencode-go routes stay null/8192 (native-protocol
  boundary).
- Venice [models API](https://api.venice.ai/api/v1/models): all five
  in-ledger routes match the live entries exactly (128000/16384, 256000/65536,
  128000/16384, 128000/8192, 198000/16384; all `offline:false`).
  `nvidia-nemotron-3-5-lightning-30b-a3b` lost its `betaModel` marker but
  `traits` remains empty, so decision #092 admission still fails; its capacity
  now reads 262144/32768. Pareto remains on the marketing page but absent from
  the API list.

Evaluated and not adopted:

- `dashscope/mindlab/macaron-v1.1-{coding-venti,venti,venti-pro}`: unchanged
  international (Singapore) deployment scope; no Beijing default-route
  admission.
- `openai/gpt-6-astra-healthcare`, `openai/gpt-6.1-sol-healthcare`,
  `openai/gpt-6.2-astra-healthcare`, `openai/gpt-6.2-sol-healthcare`: still
  absent from the [OpenAI model index](https://developers.openai.com/api/docs/models.md).
- `stepfun/step-5`: the upstream `stepfun` entry adds `step-5` beside
  `step-5-preview`, but no official StepFun source was captured this cycle
  (known coverage gap); no admission without endpoint evidence.
- `volcengine/kimi-k3-1-pro-261024`: the dated internal response-only
  identifier boundary is unchanged.
- `dashscope/kimi-k3.1-pro-prime` capacity null→1048576/1048576 and the
  `dashscope/kimi-k3` description tweak: aggregator-only claims without
  Alibaba evidence this cycle; the supplement is restored.
- `openai/gpt-realtime-2.1` and `xiaomi/mimo-v2.5-pro-ultraspeed` remain
  MissingUpstream but stay: the OpenAI index still lists Realtime 2.1 and
  Xiaomi's pages still list the ultraspeed model.

## 2026-11-30 incremental review

The November 30 Beijing cycle pinned the live `models.dev` payload
(SHA-256 `9aafdb9c4650d3a5764255e70a30e5ece63d549ab5b2a6af588ea1a9619cd8de`,
6,900,321 bytes), refreshed every special-endpoint group (A: China region and
plan endpoints, B: international vendors and aggregators), and resolved each
drafted candidate against official endpoint sources. Direct HTTPS to
`docs.mistral.ai`, `venice.ai`, and `api.venice.ai` still resets locally, so
that evidence was captured through a reader channel. No credentials were read
and no paid inference was called. No route changed this cycle: every drafted
candidate was evaluated and declined under a recorded boundary.

| Route | Decision |
|---|---|
| `venice@default/nvidia-nemotron-3-5-lightning-30b-a3b` | Not admitted: the official Venice [models API](https://api.venice.ai/api/v1/models) lists the ID live with 1,000,000 available context tokens and 32,768 max completion tokens, but marks it `betaModel: true` with empty traits. The [Venice catalog policy](../docs/implementation-decisions/092-venice-model-catalog.md) admits only current stable text models carrying the `default`, `default_reasoning`, `default_vision`, `default_code`, or `most_uncensored` traits and leaves the fast-changing recommendation and beta inventory to runtime discovery. |
| `venice@default/qwen3-235b-a22b-thinking-2507` (with four non-routed IDs) | Retained: upstream marks five Venice records `status=deprecated`, but the same official models API returns them `offline: false` with no deprecation field and the marketing pages still sell them; the flags are aggregator drift, not a Venice contract. |
| `opencode-go@{default,messages,responses}/gemini-4-argon` | Capacities stay null: the official [Go model listing](https://opencode.ai/inference/go/v1/models) publishes the model-level limit 1,048,576/65,536 — byte-identical across both listing spellings and unchanged since the 2026-11-26 sample — and Google's [model card](https://ai.google.dev/gemini-api/docs/models) corroborates the 1M context. Capacity certification on this provider follows each model's native protocol route only (`claude-haiku-5-5` → Messages, `gpt-6-luna`/`grok-4.7` → Responses, Hy4/`glm-5.3` → Chat); gemini-4-argon's native Go API is Google generate-content/interactions, which Holon does not register, so all three routes are translated and keep conservative facts. The upstream limit backfill is aggregator catch-up, and the per-route recheck entries stay open for translated-surface evidence. |
| `mistral@default/mistral-large-latest` | Unchanged: the official [models overview](https://docs.mistral.ai/models.md) lists no `-latest` alias row at all, and the [Large 4 page](https://docs.mistral.ai/models/mistral-large-4-0) publishes no output-token ceiling and no alias binding statement. No official alias capacity contract exists to adopt; the upstream 1,048,576/262,144 values are aggregator data, and the routed `mistral-large-4` already carries its recorded facts. |
| `openai@default/gpt-realtime-2.1`; `xiaomi@{default,token-plan}/mimo-v2.5-pro-ultraspeed` | Retained: the pinned refresh drafted both supplement models as MissingUpstream removals, but OpenAI's public [model index](https://developers.openai.com/api/docs/models.md) still lists GPT-Realtime-2.1 and Xiaomi's official [model page](https://mimo.mi.com/models/en-US/mimo-v2.5-pro-ultraspeed) still lists the ultraspeed ID; upstream index absence is not retirement evidence. |
| `volcengine@coding/kimi-k2.8-preview`, `@plan` | Confirmed, no change: the Coding and Agent Plan tables plus the client configuration still agree on 1024K/128K (adopted 2026-11-29); the Agent Plan client's GLM-5.4 output conflict is likewise unchanged, so the 2026-11-26 coding-only contract stays. |
| `volcengine@coding/doubao-embedding-vision` | Deferred again: the embedding/vision plan-table row is not a chat route; the standing plan-page embedding boundary also covers the Agent Plan row. |
| Drafted macaron, healthcare, and internal IDs | Deferred: three macaron international entries, four OpenAI `gpt-6*` healthcare variants (still absent from the public model index), and `volcengine@coding/kimi-k3.1-pro-261024` repeat previously declined candidates with no new admission contract. |

Non-route observations recorded for traceability: the OpenAI Codex docs now
308-redirect to `learn.chatgpt.com` (outside this cycle's source allowlist, a
follow-up verification item rather than a catalog change); OpenRouter's public
list confirms `moonshotai/kimi-k2` and `qwen/qwen3-235b-a22b-thinking-2507`
were removed there while `openrouter/auto` is still listed (neither removed
ID is routed through OpenRouter); Venice's marketing page still displays
`pareto` while the API excerpt does not capture its ID — no retirement
evidence either way, and it is not a routed model; Mistral Large 3's
deprecation and medium-3-5's retirement window are existing events with no
routed `-latest` binding change; China plan endpoints were stable (Qianfan
navigation-only churn, Tencent image/video/3D non-chat categories, Alibaba
wording tweaks, Volcengine anchor-format changes, Tencent Hy-MT2 still listed
alongside Hy-MT3); the sampled snapshot, artifact, refresh summary, and
drafted supplement are restored, not committed.

## 2026-11-29 incremental review

The November 29 Beijing cycle pinned the live `models.dev` payload
(SHA-256 `550dbcd731a6f…`, 6,865,153 bytes), refreshed every special-endpoint
group (A: China region and plan endpoints, B: international vendors and
aggregators), and resolved each drafted candidate against official endpoint
sources. Direct HTTPS to `docs.mistral.ai` still resets, so the Mistral
evidence was captured through a reader channel. No credentials were read and
no paid inference was called.

| Route | Decision |
|---|---|
| `mistral@default/labs-leanstral-1-5-1` | Removed: the official [Leanstral 1.5 page](https://docs.mistral.ai/models/leanstral-1-5.md) marks the model deprecated 2026-09-29 with retirement 2026-09-30 (elapsed) and no replacement; the [models overview](https://docs.mistral.ai/models.md) lists no surviving leanstral ID. |
| `mistral@default/glm-5-2`, `mistral@default/zai-glm-5-2` | Removed: one official [GLM 5.2 page](https://docs.mistral.ai/models/zai-glm-5-2.md) binds both API IDs (`v5.2`, `zai-glm-5-2`, `glm-5-2`), deprecated 2026-09-29 with retirement 2026-10-31 (elapsed); the replacement `zai-glm-5-3` is already routed and unchanged. |
| `volcengine@coding/kimi-k2.8-preview`, `volcengine@plan/kimi-k2.8-preview` | Limits recorded: the [Coding Plan table](https://ark.volcengine.com/region:cn-beijing/docs/coding-plan-personal-plan-overview.md), the [Agent Plan table](https://ark.volcengine.com/region:cn-beijing/docs/agent-plan-personal-plan-overview.md), and the [Agent Plan client configuration](https://ark.volcengine.com/region:cn-beijing/docs/agent-plan-personal-opencode.md) now agree on 1024K context and 128K maximum output; the client configuration pins the exact integers 1024000/128000 behind the tables' abbreviated units, so both subscription routes record context 1024000 and output ceiling 128000. The default API route stays unlisted. |
| `tencent-tokenhub@default/hy-mt3-pro`, `…/hy-mt3-plus`, `…/hy-mt3-lite` | Added (Chat-only): the [protocol matrix](https://cloud.tencent.com/document/product/1823/130079) lists the Hy-MT3 IDs with Chat ✅ / Responses ❌ / Anthropic ❌ while keeping Hy-MT2 as compatibility aliases, and the [model tables](https://cloud.tencent.com/document/product/1823/130051) publish them as first-class translation models. The 8k/4k/4k units stay abbreviated without exact integers, so capacities remain unknown and no Messages or Responses route is inferred. |
| `tencent-tokenhub@*/mimo-v2.5-pro` | Not re-admitted: TokenHub retired its copy on 2026-10-20 (announcement 2494) and no re-admission announcement exists; the model tables and protocol matrix have listed the ID continuously since before the retirement, and the new upstream node is aggregator drift, not a Tencent contract. |
| `volcengine@coding/doubao-embedding-vision` | Deferred: an embedding/vision plan-table row is not a chat route; the prior boundary that plan-page embedding entries do not generate chat routes stands (the Agent Plan row was already deferred the same way). |
| `fireworks@default/accounts/fireworks/models/{inkling-2-small,inkling-2-mini,hy4-flash,qwen4-max}` | Deferred: official pricing-table rows with app model links, but no changelog entry, no per-model documentation page (docs.fireworks.ai/models/* stays 404), no capability/limit data, and the app site is unreachable from this environment; pricing alone is not an admission contract. |
| `volcengine@coding/glm-5.4`, `volcengine@plan/glm-5.4` | Unchanged: the 2026-11-26 coding-only 1024K/128K contract stays, because the Agent Plan client configuration still conflicts with the plan tables for GLM-5.4 (output 65536 versus 128K). |
| `dashscope@coding-plan-intl/{qwen3.7-plus,qwen3.6-plus,qwen3.5-plus,kimi-k2.5}` | Confirmed, no change: the international plan page's new "(supports image understanding)" notes match the already-recorded `image_input` facts; `glm-5` and `MiniMax-M2.5` stay text-only. |

Non-route observations recorded for traceability: the Volcengine capability
table dropped prefix/session cache annotations for `glm-5-3-flash-260828` and
added "Messages API + Session cache" rows for the deepseek-v4.1-flash family
(no ledger cache fields exist, so no route change); the Responses API
reference added `tool_search`, tool namespaces, function `defer_loading`, and
removed the `item_reference` input element (protocol-level contract, no route
change); Tencent's DeepSeek web-search billing reverted to free from
2026-11-18 12:00 Beijing time; Volcengine added a 500-request-per-month free
search quota; the public catalog JSON removed five nodes
(`doubao-seedance-1-0-pro`, `…lite-t2v`, `…lite-i2v`, `doubao-seed-2-0-code`,
`deepseek-v4-pro`) — none hit a current route and index absence is not
retirement evidence; the new upstream provider `tencent-token-plan-intl` has
no covered official source and remains a coverage gap.

## 2026-11-28 incremental review

The November 28 Beijing cycle re-fetched the live `models.dev` payload and
resolved every drafted candidate against official endpoint sources. No
credentials were read and no paid inference was called. Four default routes
were admitted; the remaining draft drift is deferred.

| Route | Decision |
|---|---|
| `bigmodel@default/glm-5.3-flashx-legal`, `zai@default/glm-5.3-flashx-legal` | Added: official model code `glm-5.3-flashx-legal`, 1M context / 128K output, multimodal input. `reasoning_effort: max` is a recommended setting (alongside `temperature: 1`), not the only accepted tier; effort tiers follow GLM-5.3 (`low/high/max`). The only hard restriction is `thinking.type` = `enabled` only. |
| `dashscope@default/glm-5.3-prime` | Added: 1M context / 128K output, three thinking-depth levels, text-only. |
| `dashscope@default/kimi-k3.1-pro-prime` | Added with unknown exact Anthropic-compatible capacity: the release note says Prime keeps Kimi-K3.1-Pro's capability and limits, and that route's exact Beijing capacity remains unreviewed. |
| `volcengine@default/kimi-k3-1-pro-261024` | Deferred: the dated row is an internal response-only identifier, not a direct API alias; `volcengine@default/kimi-k3-1-pro` remains the reviewed ID. |
| `dashscope@default/mindlab/macaron-v1.1-*` | Deferred: international (Singapore) scope only; no Beijing default-route admission. |
| `openai@default/gpt-6*-healthcare` | Deferred: absent from the public OpenAI model index. |
| Volcengine retained routes | The refresh's `reasoning_effort_options` narrowing is not adopted; the official reference accepts all seven tiers and the reviewed lists are preserved. |
| `mistral@default/labs-leanstral-1-5-1`, `openai@default/gpt-realtime-2.1`, `xiaomi@default/mimo-v2.5-pro-ultraspeed`, `xiaomi@token-plan/mimo-v2.5-pro-ultraspeed` | Preserved: a missing models.dev node is not removal evidence. |

## 2026-11-27 incremental review

Promote the default protocol of `tencent-tokenhub` and `opencode-go` to their
Anthropic Messages endpoints and review the TokenHub Messages policy per model.

- `tencent-tokenhub`: the [Messages guide](https://cloud.tencent.com/document/product/1823/130051)
  and the [thinking/effort reference](https://cloud.tencent.com/document/product/1823/135874)
  document that the TokenHub language-model table is served through Anthropic
  Messages with thinking (`thinking.type`) and reasoning effort
  (`output_config.effort`). Reviewed model facts therefore carry the published
  Chat limits and documented reasoning/vision support over to `@messages`;
  capacities without affirmative evidence stay unknown, and every per-model
  entry is recorded in `metadata-review.json`. `@responses` remains a
  compatibility-mode route with its own limitations and unknown exact
  capacities.
- `opencode-go`: default turn selection moves to `@messages/minimax-m3` because
  the public [Go endpoint table](https://opencode.ai/docs/console/go/) and
  [Go model listing](https://opencode.ai/inference/go/v1/models) publish one
  per-model table across protocols. No new model facts are asserted here; the
  Chat and Responses routes stay routable with their own policies.

## 2026-11-26 incremental review

Retire the eight Volcengine routes with affirmative endpoint-specific
deprecation evidence:

- `volcengine@default/doubao-seed-2-0-code-preview-260215`
- `volcengine@coding/doubao-seed-2-0-code-preview-260215`
- `volcengine@coding/doubao-seed-2-0-lite-260215`
- `volcengine@plan/doubao-seed-2-0-code-preview-260215`
- `volcengine@plan/doubao-seed-2-0-lite-260215`
- `volcengine@plan/doubao-seed-2-0-mini-260215`
- `volcengine@coding/kimi-k3`
- `volcengine@plan/kimi-k3`

The official [model deprecation notice](https://ark.volcengine.com/region:cn-beijing/docs/model-deprecation-notice.md)
and separate [Coding Plan](https://ark.volcengine.com/region:cn-beijing/docs/coding-plan-personal-model-deprecation.md)
and [Agent Plan](https://ark.volcengine.com/region:cn-beijing/docs/agent-plan-personal-model-deprecation-announcement.md)
notices give EOS at **October 22, 2026 14:00 UTC+8** for
`doubao-seed-2-0-lite-260215` and `doubao-seed-2-0-mini-260215`, at
**November 24, 2026 14:00 UTC+8** for `doubao-seed-2-0-code-preview-260215`,
and at **November 25, 2026 14:00 UTC+8** for `kimi-k3`. Keep the separately
dated `doubao-seed-2-0-pro-260215` routes; its EOS is **January 22, 2027
14:00 UTC+8**.

Add only `volcengine@coding/glm-5.4`: the official [Coding Plan overview](https://ark.volcengine.com/region:cn-beijing/docs/coding-plan-personal-plan-overview.md)
and its HTML-equivalent page list the exact model ID with **1024K context** and
**128K maximum output**. Do not add a general API route or change the existing
`volcengine@plan/glm-5.4` route; its exact Agent Plan capacity remains unknown.
[Field evidence](metadata-evidence.md#incremental-review-2026-11-26)

## 2026-11-25 incremental review

Retire `dashscope@token-plan/qwen4-max-preview`: the official Chinese and English
model pages state that its preview window ran from **November 11, 2026 at 10:00
UTC+8** to **November 25, 2026 at 10:00 UTC+8** and that the model is retired
once the preview ends. A post-boundary recheck at 10:03 UTC+8 returned the same
published text, and the stated window had elapsed. Remove only that Token Plan
preview route. Keep formal `dashscope@default/qwen4-max` and
`dashscope@token-plan/qwen4-max`; the deadline is specific to the preview
entitlement. Alibaba's personal and team Token Plan model tables still listed the
preview row at that hour, so the removal rests on the published retirement
commitment rather than on an already updated listing.
[Field evidence](metadata-evidence.md#incremental-review-2026-11-25)

## 2026-11-24 incremental review

Add only `volcengine@plan/glm-5.4`: the personal Agent Plan lists the exact
ID for Small, Medium, Large, and Max, and its Responses example documents
image input. Do not inherit that capability on unreviewed endpoints.
Do not change the default model or `glm-latest`, expose a separate Chat
route, or extend this admission to Coding Plan or the general API.
[Field evidence](metadata-evidence.md#incremental-review-2026-11-24)
separates the plan's abbreviated limits from client settings.

[BigModel](https://docs.bigmodel.cn/cn/coding-plan/latest-model) and
[Z.AI](https://docs.z.ai/devpack/latest-model) independently list `glm-5.4`
for every GLM Coding Plan tier. Holon does not yet represent those distinct
plan routes. Do not add the model to either general `@default` catalog
or copy their capabilities onto the Volcengine route.

The [Volcengine general API notice](https://ark.volcengine.com/region:cn-beijing/docs/model-deprecation-notice.md)
calls for rechecking `doubao-seed-2-0-code-preview-260215` at 14:00 UTC+8
on November 24; it does not retire the same ID on a plan. The same
notice puts `doubao-seed-2-0-pro-260215` at January 22, 2027, 14:00
UTC+8. Keep the separate November 25 boundary for plan `kimi-k3`.
The November 24 review's DashScope `qwen4-max-preview` window (ending
November 26 at 00:00 UTC+8) is historical and superseded by the corrected
November 25 evidence above. Do not remove the two older OpenCode Go LongCat IDs:
repeated absence from Go's public list is not proof of a Go shutdown,
and the Console pay-as-you-go retirement is scoped to a different service.

## 2026-11-23 incremental review

Add only `opencode-go@default/longcat-2.5`. The two public Go catalogs
publish the exact ID on native Chat Completions: 1,000,000 context,
262,144 output ceiling, image input, and reasoning with a toggle. Neither
a service output default nor effort levels were established. Go's plan
page requires the workspace's `Global` privacy setting for this model;
static registration does not grant account access. Do not add Messages or
Responses routes. The first absence of `longcat-2.0` and
`longcat-2.5-free` from both catalogs is a recheck trigger, not confirmation
that their existing routes have stopped serving.
[Field evidence](metadata-evidence.md#incremental-review-2026-11-23)
records the exact source boundaries.

The November 23 Qianfan retirement table lists seven IDs; none matches
the 16 built-in Qianfan routes. Keep the four previously tracked
retirements at their published boundaries: Volcengine `kimi-k3`
November 25 at 14:00 (UTC+8), Qianfan `deepseek-v4-flash-0731`
December 4 (no time specified), and Tencent `hy4-preview` December 7
at 00:00 and four DeepSeek parameter values December 10 at 00:00
(UTC+8). No other special endpoint changed in this patch.

## 2026-11-22 incremental review

The November 22 Beijing cycle uses main `c6e91ec84b` and the models.dev
payload sampled November 21 at 20:32 UTC (6,791,490 bytes, SHA256
`14061cdeb6e453b851411c23deb135cd5f4a7b4892687c360ac09cfe61a241b9`).
Upstream rolled a `family` value across most model entries; after filtering
that metadata wave, the residual changes within the twenty-three mapped
providers are openrouter additions
(`thinkingmachines/inkling-2-mini`, `radixark/daisyrose-27b`), removals
(`dots-studio/dots-3-note-preview:free`, `meituan/longcat-2.0`,
`tencent/hy3-preview`), roughly eighteen openrouter billing/limit edits,
and Venice Gemini-family `reasoning_effort_options` expansions — every one
on unreviewed entries. Outside the provider mapping, the raw upstream
projection also picked up model-set churn with no Holon catalog impact:
keln −`moonshotai/kimi-k3`; kilo +2/−3 mirroring the openrouter listings;
llmgateway and llmgateway-providers +`pixtral-large-2502`; nano-gpt
+`google/gemini-4-neon` −2; prime −4 (kimi/qwen listings); vivgrid +3
Gemini ids.

OpenCode Go's `glm-5.2` is retired this cycle. The public [model
listing](https://opencode.ai/inference/go/v1/models) has omitted it for
three consecutive days while staying at 31 models whose only glm ids are
`glm-5.3` and `glm-5.3-flash` (November 19/20/21 samples), the [model
detail probe](https://opencode.ai/inference/go/v1/models/glm-5.2) returned
404 on both probe days, and the [console data-retention
table](https://opencode.ai/docs/console/go/) deleted its only remaining
`GLM-5.2` row today after still listing it yesterday. With every official
OpenCode Go surface now excluding the id and no changelog or interim
notice explaining a temporary removal,
`opencode-go@{default,messages,responses}/glm-5.2` are removed while
`glm-5.3` and `glm-5.3-flash` stay. The removal is endpoint-specific:
`zai`, `bigmodel`, `dashscope`, `volcengine`, and `qianfan` keep their own
independently reviewed `glm-5.2` routes, and NVIDIA's still-live z-ai
`glm-5.2` reference page keeps `nvidia@default/z-ai/glm-5.2`.

Qianfan's 2026-11-23 retirement batch is OCR/image models only and does
not intersect the catalog; the four registered FU boundaries (kimi-k3
full stop November 25, `DeepSeek-V4-Flash-0731` December 4, TokenHub
`hy4-preview` December 7, `deepseek-v4-flash` parameter values December
10) are byte-identical. Moonshot's dual-site K2 end-of-December window,
the Kimi Code documented default-effort conflict, MiniMax's retired-model
tables, and the M Plan compatibility names are unchanged. Fireworks'
serverless pricing page dropped the already-retired GPT OSS 120B row and
added Kimi K3.1 Pro (US) pricing for the already-routed
`accounts/fireworks/models/kimi-k3p1-pro`; the four router billing edits
stay under `accounts/fireworks/routers/*` and touch none of the nine
built-in `models/*` ids. Volcengine's `llms.txt` dropped its model-list
navigation section while `models.json` stays reachable — a discovery-layer
edit with no route effect. Parent-side fixed sources show DashScope
`qwen4-max` gaining Virginia-region deployment/pricing/rate rows and two
OpenAI model pages adding Google Cloud (private preview) distribution
notes — documentation-level only — and the Codex models catalog is
byte-identical (`d50b6749…`).

## 2026-11-21 incremental review

The November 21 Beijing cycle uses main `3413f4d8d` and the models.dev
payload sampled November 20 at 20:31 UTC (6,779,085 bytes, SHA256
`2e27cd6ba2500aff8229e7ac17094faab080a9dd1a0227f4a0669bad16694b81`).
No route is admitted or removed this cycle: the fixed refresh reports zero
reviewed-record changes, and the upstream projection's four additions, four
removals, and twelve edits all fall on unreviewed entries.

Qianfan's [retirement mechanism page](https://cloud.baidu.com/doc/qianfan/s/zmh4stou3),
updated November 20, adds a row for `DeepSeek-V4-Flash-0731`: notice date
2026-11-04, retirement 2026-12-04 (day granularity, UTC+8), recommended
replacement `DeepSeek-V4.1-Flash-1017`. Register the boundary and keep
`qianfan@default/deepseek-v4-flash-0731` until it elapses; the replacement
route already exists. This follows the TokenHub timed-retirement handling.

Moonshot's [international](https://platform.moonshot.ai/docs/models.md) and
[China](https://platform.moonshot.cn/docs/models.md) model lists now both
mark the K2 series as closed to new users since 2026-10-31 (accounts
registered before November 1 keep access) with full shutdown planned by the
end of December 2026; the [China pricing page](https://platform.moonshot.cn/docs/pricing/chat.md)
carries the same end-of-December note. That window covers
`moonshot@default/{kimi-k2.6,kimi-k2.7-code,kimi-k2.7-code-highspeed}` and
corroborates `nvidia@default/moonshotai/kimi-k2.6`, whose vendor NIM
reference page returned 404 this cycle. Keep every route until an exact
removal boundary is published; today only records the announced window.

NVIDIA's public [model listing](https://integrate.api.nvidia.com/v1/models)
grew from 32 to 33 entries with `fastino/gliner2-pii`, a non-chat tool
model; the six built-in NVIDIA routes are unchanged. OpenCode Go's
[model listing](https://opencode.ai/inference/go/v1/models) still omits
`glm-5.2` for a second day while its documentation data-retention table
still lists GLM-5.2 and llms.txt has no changelog or retirement entry, so
the route stays pending an official announcement; the new `gemini-4-argon`
Interactions block in that listing does not add an Interactions API surface
here. Volcengine's
[Agent Plan opencode guide](https://ark.volcengine.com/region:cn-beijing/docs/agent-plan-personal-opencode.md)
sample output moved from 32000 to 65536 and its image-generation quota
tier from Medium to Small-or-above; both are sample-level edits with no
route or capacity change.

The MiniMax retired-model tables did not swing back and the M Plan pages
are unchanged. Kimi Code's documented default-effort conflict, Qianfan
ERNIE Flash's fixed-`high` enforcement gap, and Go `qwen4-max` Messages
admission remain deferred. Fireworks' four router billing edits sit under
`accounts/fireworks/routers/*` and touch none of the nine built-in
`models/*` IDs; price-page visibility alone is not admission evidence.

## 2026-11-20 incremental review

The November 20 Beijing cycle uses main `7af698c0d` and the models.dev
payload sampled November 19 at 20:32:49 UTC, SHA256
`521966d0ab124ef2dc6ebe444415a0ac682cfab97b0d3746c4e547126202d97e`.

Admit `gemini@default/gemini-4-neon` on the existing native Gemini
`generateContent` route only. Google's [model card](https://aistudio.google.com/docs/models/gemini-4-neon)
and [GenerateContent output guide](https://aistudio.google.com/docs/long-decode?generate-content=true)
distinguish the 1,048,576-token unified window from the 65,536-token single
direct REST response limit without continuation. No Vertex, Interactions API,
long-decode, explicit caching, or new media mode is added. See the
[field evidence](metadata-evidence.md#incremental-review-2026-11-20).

The [international](https://platform.minimax.io/docs/faq/models.md) and
[China](https://platform.minimax.cn/docs/faq/models.md) MiniMax FAQs give
November 18, 2026 as the pay-as-you-go retirement date and list
`MiniMax-M2.5`, `MiniMax-M2.5-highspeed`, `MiniMax-M2.7`, and
`MiniMax-M2.7-highspeed` as retired. That date has elapsed even in UTC−12;
no exact switch-off time or live account check is claimed. Remove the four
built-in `minimax@default` routes and prevent refresh from drafting them
again. `minimax-cn@default` already has none of the four. The same FAQ
specifies subscription compatibility forwarding; do not change existing
M Plan aliases or third-party routes.

Keep TokenHub's current routes until their separate public deadlines:
[`hy4-preview`](https://cloud.tencent.com/announce/detail/2559) retires
December 7, 2026 at 00:00 UTC+8, and
[four older DeepSeek Flash IDs](https://cloud.tencent.com/announce/detail/2568)
retire December 10 at 00:00 UTC+8. Both notices cover the same three
TokenHub protocol routes per ID. Provider-side migration is conditional;
no unconditional local aliases or early removals are introduced.
Volcengine's [`kimi-k3` Coding Plan](https://ark.volcengine.com/region:cn-beijing/docs/coding-plan-personal-model-deprecation.md)
and [Agent Plan](https://ark.volcengine.com/region:cn-beijing/docs/agent-plan-personal-model-deprecation-announcement.md)
full retirement is still November 25 at 14:00 UTC+8. Seed Character
capacity remains unknown; the older published reference tables will need
a separate full regeneration rather than a manual edit.

Xiaomi documents [limited Pro/Max Token Plan eligibility](https://mimo.mi.com/docs/en-US/tokenplan/Token%20Plan/subscription)
for `mimo-v2.6-pro-ultraspeed`. Do not advertise that as an unconditional
plan route or reuse ordinary API capacities. The current [ordinary API
Responses reference](https://mimo.mi.com/docs/en-US/api/chat/responses-post)
still requires full history replay and does not support remote compaction.
Keep Qianfan ERNIE Flash deferred: the request path does not yet enforce
its required fixed `high` reasoning.

Public model discovery no longer lists five previously reviewed NVIDIA
IDs or OpenCode Go's `glm-5.2` Chat ID. Keep those routes pending
endpoint-specific retirement or access confirmation; the absent public
list entries do not establish that existing credentials have lost access.
Go Qwen4 still lacks an executable Messages thinking-control contract;
Kimi Code has conflicting documented default effort for `k3.1-pro`.
Fireworks model-level access was not independently verified this cycle.

## 2026-11-19 incremental review

Baseline main is `50a4e1e2`. The fixed models.dev payload was sampled on
**November 18, 2026 at 20:38:31 UTC** (November 19 Beijing cycle), SHA256
`53fe4bbc0f0911bf07abb49956b71302d1cd269817cfac0ace5ea540bd8fad97`.
An initial refresh preserved all 648 runtime coverage records; upstream
candidate changes alone did not authorize new routes. Independent public
contract review then identified the capacity conflict below.

### Seed Character: withdraw conflicting capacity, not routes

The exact ordinary API ID `doubao-seed-character-260628` is documented with
128K context, 128K maximum input, 32K maximum answer, and 32K maximum reasoning.
Its answer default is 4K. The previous sample had 96K maximum input and 128K
maximum reasoning; neither sample supports upstream's 256000 context or
256000 total-output ceiling/default.

These abbreviations do not establish exact integers. The Responses API
`max_output_tokens` budget includes both reasoning and answer tokens, so the
answer-only default is not its total-output default. The shared projection
therefore clears context, derived auto-compaction, output default and output
ceiling for this exact provider/model pair. It does not invent 128000, 131072,
32768, 4096, or a sum of independent answer/reasoning maxima.

The existing default and plan routes remain; the plan route no longer inherits
the same unsupported upstream capacity. The plan overview supplies no
independent capacity for this dated ID. This is not fresh subscription
eligibility certification. Other dates/providers, route metadata, capabilities
and model preferences remain unchanged.
[Field evidence](metadata-evidence.md#incremental-review-2026-11-19)
records the independently archived sources.

### Special endpoint review and retained boundaries

The review covers the same 30 tracked endpoint prefixes: four parent-owned
DashScope variants, eleven China-provider prefixes (50 public sources, all
HTTP 200), and fifteen other prefixes (39 sources, 38 HTTP 200 and one 404).
Raw responses, timestamps, hashes and previous-sample comparisons are archived;
this is limited public-contract review, not inference or account testing.

- Volcengine lists 128K rather than 384K reasoning maxima for the three
  `deepseek-v4-1-flash-*` IDs. Their explicit Responses default remains
  **131072**, and the model does not expose a separate reasoning-token ceiling;
  do not overwrite that total-output default with an abbreviated reasoning
  maximum. The plan adds image `doubao-seedream-5.5` at all four tiers and
  video `doubao-seedance-2.5-flash` only at Large/Max. No agent-turn routes or
  generic API entitlements are added from these generation-only plan entries.
- TokenHub's dated M2.7 retirement remains effective; stale static model tables
  do not restore its three removed routes. `hy4-preview` has an upcoming
  retirement label but no effective date. Volcengine K3's November 25,
  2026 14:00 UTC+8 retirement remains future, not a deletion instruction today.
- MiniMax ordinary API's November 18 retirement announcement still lacks an
  hour or time zone; at this sample that date has not ended globally. Keep the
  four M2.5/M2.7 ordinary API IDs pending a settled boundary. M Plan's Flash
  Preview compatibility alias is independent of ordinary API retirement.
- Go's 32-model inventory is unchanged. Recommendation/featured/quota metadata
  does not supply Qwen4 Messages reasoning fields; keep Qwen4 deferred.
  Qianfan ERNIE Flash still needs fixed-high implementation and verification.
- Kimi's default-effort conflict and account-scoped legacy access remain.
  NVIDIA's Flash total context remains unknown; Nemotron was not freshly
  sampled in this limited group review and is not newly certified.
- DashScope formal/preview Qwen4 IDs, personal/team discounts and expiry remain
  separate and unchanged. New PDF documentation is not implemented Holon input
  support. Codex inventory and API 6.2 contracts do not authorize new variants.
  Fireworks, Xiaomi, Qwen Portal, BigModel and Z.ai retain their existing
  protocol, dynamic-discovery, credential and subscription boundaries.

### Verification status

The new precise projection regression failed first against the upstream
256000 capacity as expected, then passed after correction. Fixed regeneration
and validation passed; the expected coverage gate required explicit review.
Strict full-object assertions establish exactly two changed routes and 646
unchanged complete objects, with no route, capability or endpoint-mapping
changes. Only those two ledger records are updated to reviewed unknown, with
the local 128000 prompt / 8192 execution-output fallback distinguished from
provider limits.

Final fixed regeneration, validation, 648-route coverage and strict full-object
assertions passed. Catalog tests passed 200 unit and 24 integration tests
(one ignored); domain and provider tests passed 51 and 516, respectively.
Both workspace/provider formatting checks and both all-target checks with
`RUSTFLAGS="-D warnings"` passed.

The complete lib-c run is **not green**: 804 passed, four failed, seven ignored.
`cookie_only_reader_checkout_failure_remains_storage_error` and
`capability_read_and_build_share_the_callers_absolute_deadline` failed with
Disconnected / RecvError; each subsequently passed two exact isolated runs.
The two tailscale listener failures reported unavailable-address /
unreachable-network errors. These results do not prove patch causation or
erase the original concurrent failures.

Independent read-only review of the seven production/evidence files found no
confirmed findings; review is not a substitute for the failing full lib-c run.
The initial unchanged-refresh run passed 648 coverage checks and 222 catalog
tests (one ignored); it is not final-patch or full-repository acceptance.

## 2026-11-18 incremental review

Baseline main is `6198b476`. The fixed models.dev payload was sampled on
November 17 at **20:35:16 UTC** (November 18 Beijing cycle), SHA256
`3a6ced626e1b3e47270eb82c15ed55ab967ae74948634d46e6f7b3c7a0e4c4de`.
The upstream delta covers 458 complete model objects across 26 providers;
it does not authorize every upstream model or subscription endpoint.
[Field evidence](metadata-evidence.md#incremental-review-2026-11-18)
records the endpoint-specific contracts.

### Endpoint-specific changes

- Add ordinary API `gpt-6.2-sol` / `gpt-6.2-astra` independently of Codex:
  both API models have **1,050,000** context and **128,000** output ceilings.
- Add the two exact Codex IDs with default contexts **500,000 / 272,000**.
  Change only the existing Codex `gpt-6.1-sol` default context to **500,000**.
  The official Codex **872,000** maximum is not a default. Output defaults,
  output ceilings, and explicit auto-compaction thresholds remain unknown.
  New entries expose `low` through `max`, not delegation-enabled `ultra`;
  existing model preferences and existing reasoning modes are unchanged.
- Remove TokenHub `minimax-m2.7` from default, Messages, and Responses.
  The official TokenHub/CloudBase retirement took effect at **November 17,
  2026 23:59:59 UTC+8** (15:59:59 UTC), before this sample. The alternate
  `minimax-m-2-7` spelling remains absent. Account-dependent automatic M3
  migration does not keep either old ID available and is not a universal
  M3 entitlement. This notice does not retire other providers' routes.
- Keep Qwen4 formal and preview contracts separate. Token Plan preview's
  stated window remains November 11, 10:00 through November 25, 24:00
  UTC+8 (November 26, 00:00). The personal page still lists the additional
  22:00–08:00 discount; the team page no longer lists that preview-specific
  discount. Neither is a permanent API price or another plan's entitlement.
  The formal API's new Batch support does not enable a Holon batch transport.

### Special-endpoint sweep and retained boundaries

All 30 tracked prefixes were separately reviewed against public material:
four DashScope prefixes above, eleven Chinese-service prefixes, and fifteen
other prefixes below. This is not all-field recertification, account-access
testing, or a claim that every upstream model object was unchanged.

| Exact endpoint(s) | This cycle's decision / remaining boundary |
|---|---|
| `volcengine@default`, `@coding`, `@plan` | Keep version/protocol/plan boundaries separate. Seed `260628` exact integer context remains unknown; dotted Plan aliases do not prove dated API capacity. Do not pre-retire K3 before November 25, 14:00 UTC+8. |
| `tencent-tokenhub@default`, `@messages`, `@responses` | Remove only M2.7 and its translated aliases. Hy4 Flash protocol eligibility remains distinct from Chat effort controls; exact capacities/output defaults remain unknown. |
| `qianfan@default` | Light's existing contract is preserved. Flash's fixed-high, mandatory-thinking public contract is now established, but admission remains deferred until exact-route request enforcement and real construction-path tests reject incompatible configured efforts. This is an implementation gap, not missing model/tool evidence. |
| `bigmodel@default`, `zai@default` | Review domestic/international Messages and key/plan qualification independently. No new Legal/FlashX entitlement or exact omitted-output limit is inferred from a generic model card. |
| `xiaomi@default`, `@token-plan` | Keep existing Responses full-history/no-remote-compaction contracts. No new Token Plan ultraspeed admission; historical entitlement gaps are not removals. |
| `minimax@default`, `minimax-cn@default`, `minimax@m-plan`, `minimax-cn@m-plan` | The ordinary API notice gives November 18 but no hour/timezone. The historical retired-table/date conflict was already known; it is not fresh proof of execution at this UTC November 17 sample. Retain the four international API IDs for now; domestic catalog has no matching four entries to remove. Do not transfer ordinary API retirement to M Plan compatibility names. |
| `moonshot@default`, `moonshot-cn@default`, `kimi@default`, `kimi@coding` | Preserve independent API, Code, and Coding contracts. Existing Coding default-effort documentation conflicts and account qualification remain unresolved. |
| `qwen-portal@default`, `nvidia@default` | No new admission. Portal dynamic/OAuth qualification and per-hosted-model NVIDIA limits stay separate from manufacturer limits. |
| `opencode-go@default`, `@messages`, `@responses` | Qwen4 Messages remains deferred specifically for missing executable reasoning-control request fields, not missing existence/tool/image/capacity evidence. Capability menus do not establish `budget_tokens` or DashScope's `output_config`. Historical IDs missing from a list are not automatically retired. |
| `fireworks@default`, independently tracked `xiaomi@responses` | Preserve reviewed serverless/hosted bounds and unresolved Fireworks M3 image evidence. Xiaomi Responses is the existing default protocol, not a new separately registered endpoint. |

### Verification

Both targeted regressions failed before the fixes. The catalog, domain, and
provider suites then passed **199 / 51 / 360** tests, respectively (catalog:
one ignored snapshot-regeneration test). Strict comparison against all 647
baseline routes admits exactly four additions, three removals, and one
existing Codex context change; the other **643 complete objects** are unchanged.
Snapshot aliases and per-model route selectors change only for these IDs;
provider defaults/preferences remain unchanged. Only the four new review
records and the changed Sol record are approved, with three retired records
removed and the other 643 records preserved.

The final pinned refresh, validation, **648-route coverage check**, strict
complete-object comparison, 23 related integration tests, formatting, and both
`-D warnings` all-targets checks passed. Cargo still reports existing root
manifest warnings for redundant `package.homepage` and unused `rpassword`.

The complete local root lib-c run was **1081 passed / 4 failed / 7 ignored**,
not all green. Two unchanged IPv6 listener tests failed with
`AddrNotAvailable` / `NetworkUnreachable`. The other failures were
`cookie_only_reader_checkout_failure_remains_storage_error` (`Disconnected`)
and `capability_read_and_build_share_the_callers_absolute_deadline`
(`RecvError`); each subsequently passed two separate exact reruns. Those reruns
do not replace the original complete-run failures.

Independent review of the 13-file frozen change (61 hunks), runtime delta,
generated data, and review-record delta found no confirmed P1/P2/P3 finding.
The subsequent review-status-only documentation edits were checked separately
before publication; neither review certifies every external field or account
entitlement.

## 2026-11-17 incremental review

Baseline main is `3841ea0f`. The fixed models.dev payload was sampled on
November 16 at **22:35:28 UTC** (November 17 Beijing cycle), SHA256
`82eb03a35fac1b36ca09218a3c64126dbf8f1bc08ddd879c5f59fd1987780282`.
The complete upstream inventory changed 2,019 model objects across 223
providers; unmapped providers and unrelated prices/temperature declarations
do not grant new runtime routes or subscription eligibility.
[Field evidence](metadata-evidence.md#incremental-review-2026-11-17)
separates endpoint contracts from upstream advisory data.

### Endpoint-specific changes

- Register `dashscope@default/qwen4-max` and the two Token Plan routes
  `qwen4-max` / `qwen4-max-preview`. Preview is not a general API or Coding
  Plan entitlement. Formal and preview Messages controls use their own
  `output_config.effort` values, not a percentage-based `budget_tokens`.
  Both Messages output defaults remain unknown. Token Plan explicit cache
  qualification remains unconfirmed and disabled. Existing preferences stay.
- Promote the two existing Daybreak Codex models out of the generic
  supplement: Blue/Red default contexts are **272,000 / 372,000**, not the
  ordinary API values or Blue's experimental maximum. Codex output limits
  and auto-compaction thresholds remain unknown; do not enable delegation
  `ultra`. The ordinary API models retain their independent metadata.
- Keep `doubao-seed-2-1-pro-260628` context/derived auto-compaction unknown
  on native and Plan routes. The exact dated row says **256K**; **1024K**
  belongs to `260915` or the Plan dotted alias. Neither proves an exact
  integer for `260628`; block the upstream `1,024,000 / 972,800` propagation.
- Add Go native Chat `hy4-flash-free` and correct only the native K3/K3.1
  output ceilings to **1,048,576**. Preserve their respective existing
  output defaults and all translated-route limits. The new Flash
  translations remain ineligible for agent turns until independently reviewed.
- Add TokenHub `hy4-flash` on Chat, Messages and Responses: unknown capacities,
  independently documented vision on all three, Chat effort `high/no_think`.
  Do not advertise Chat reasoning controls on the other two protocols.
- Add Qianfan Chat `ernie-light-dt-1.0` with its exact output contract and
  `low/high/max` efforts. Context stays unknown; omit optional `thinking`
  to preserve its documented enabled default rather than inventing a budget.
- Add Xiaomi `mimo-v2.6-flash` on the existing default and Token Plan
  Responses hosts. Context stays unknown, output default/ceiling is
  **131,072**, and no independent custom effort levels are advertised.
  Both existing Xiaomi Responses endpoint contracts require full input
  history and disable remote compaction: the service rejects or ignores
  `previous_response_id` / `context_management`, not just on the new model.
- Review NVIDIA output defaults/ceilings from each exact hosted OpenAPI
  schema, not manufacturer limits; add hosted M3.1 with unknown total context.
  Fireworks M3.1 is separately confirmed serverless with context **1,048,576**;
  its output default/ceiling and effort menu remain unknown.
- Reject the exact native `gemini-3.5-live-translate-preview` supplement
  candidate in both drafting and retention. Audio/transcript on Live API
  is not an agent text route for Holon's GenerateContent transport. This
  does not remove aggregator routes or claim that Live itself is unsupported.

### Special-endpoint sweep and retained boundaries

Each prefix below was checked against endpoint-specific public material.
This is not a paid inference run, account entitlement check, or all-field
recertification. A readable page or unchanged object alone is not acceptance
evidence. Precise changes above supersede older gap statements below.

| Exact endpoint | This cycle's decision / remaining boundary |
|---|---|
| `dashscope@default` | Formal Qwen4 only; no preview entitlement inferred. |
| `dashscope@token-plan` | Formal + preview separately listed; explicit cache/default output unknown. |
| `dashscope@coding-plan` | No Qwen4 transfer from API/Token Plan; existing reviewed set retained. |
| `dashscope@coding-plan-intl` | No effective new page body; fresh all-field confirmation remains open. |
| `volcengine@default` | Block exact Seed version capacity conflation; output facts not recertified by that decision. |
| `volcengine@coding` | Existing reviewed aliases retained; ordinary API limits not copied. |
| `volcengine@plan` | Dotted Seed alias does not establish the dated model's capacity. |
| `tencent-tokenhub@default` | Hy4 Flash Chat eligible; capacities and explicit cache TTLs unknown. |
| `tencent-tokenhub@messages` | Hy4 Flash vision independently confirmed; reasoning controls conservative. |
| `tencent-tokenhub@responses` | Independent matrix permits Hy4 Flash; no Chat effort inheritance. |
| `qianfan@default` | Light admitted; ERNIE 5.5 Flash deferred pending safe fixed-high request handling, not missing tools evidence. |
| `bigmodel@default` | Existing routes retained; quota/region/account and unconfirmed defaults remain open. |
| `zai@default` | Independent international evidence; no domestic limits or membership inferred. |
| `xiaomi@default` | Flash on Responses, not Chat; unknown context; full-history-only contract. |
| `xiaomi@token-plan` | Flash separately listed for Chinese subscription host; dedicated Key and quota boundaries retained. |
| `minimax@default` | November **18** M2.5/M2.7 pay-as-you-go retirement is not November 17 deletion. Recommended output is not an omitted-parameter default. |
| `minimax@m-plan` | Subscription aliases/Preview forwarding retained independently of API retirement. |
| `minimax-cn@default` | Domestic schema/lifecycle sampled independently; same future retirement boundary. |
| `minimax-cn@m-plan` | Domestic dedicated subscription evidence; Preview limits/account rights remain unknown. |
| `moonshot@default` | Existing K3 facts retained; K2.x new-user restrictions are not universal immediate retirement. |
| `moonshot-cn@default` | Independent domestic contract; zero static objects retained, not copied from international. |
| `kimi@default` | Coding IDs are not native `kimi-k3*` IDs; dynamic configuration/qualification remains open. |
| `kimi@coding` | Six public IDs/tier details now known, but high-vs-max default conflict and exact output limits remain open; no static additions. |
| `qwen-portal@default` | OAuth requires Qwen Plus/Pro per official Qwen Code material; dynamic exact models/limits remain unknown. |
| `nvidia@default` | Hosted schema values reviewed separately; no manufacturer retirement/cache/effort inheritance. |
| `opencode-go@default` | Flash and Kimi native capacity changes only; free label is not unconditional external-client access. |
| `opencode-go@messages` | Qwen4 existence/limits confirmed, but request controls not; defer admission rather than send invented budget percentages. |
| `opencode-go@responses` | Existing native table retained; no Google/Zen Hydrogen transfer. |
| `fireworks@default` | M3.1 independently serverless; implicit prompt caching is not explicit TTL support. |
| `xiaomi@responses` | Public protocol material readable, but this separately tracked prefix still has zero static objects; not a new registered endpoint. |
| `openai-codex@default` | Current official bundle reviewed; two Daybreak defaults corrected independently of ordinary API, experiments and delegation. |

The Qwen4 preview entitlement runs **November 11, 2026 10:00 through
November 25, 2026 24:00 UTC+8** (the latter is November 26 00:00).
The current Token Plan page advertises Credits as low as 20%, with another
40% nighttime multiplier at 22:00–08:00, subject to adjustment. This is
temporary subscription evidence, not a permanent API price entry. Formal
Beijing API RMB 10/30 per million input/output tokens is a different contract.

### Verification

The fixed refresh and validate completed. Explicit before/after assertions
cover all 636 baseline routes: 12 additions, one native Live-only removal,
19 existing runtime-object changes, three upstream-candidate-only changes,
and 613 completely unchanged objects, leaving 647 routes. Five new aliases
are individually checked; existing preferred models/routes remain unchanged.
Only 29 review records were updated and the removed route's record deleted;
the other 618 records are byte-value equivalent. The real 647-route
`coverage --check` passes.

Final isolated-target gates passed 198 catalog tests (one ignored), 328
provider tests, 48 domain tests, and 11 + 11 + 1 adapter/coverage/capacity
integration tests. Fixed refresh, validate, the real 647-route coverage check,
complete-object assertions, formatting, and warning-denying all-targets
checks for the main crate (all shards), catalog and provider passed.

The full main-crate lib-c run was **1196 passed, six failed, eight ignored**,
not green. Two failures were local IPv6 listener/network restrictions; the
other four were daemon startup stability (`sleep` spawn NotFound), zombie
liveness (`sleep` spawn NotFound), authentication reader checkout
(Disconnected), and projection preflight (RecvError). Each of those four
tests subsequently passed twice under exact serial filters, without code
changes or skips. These eight passes do not replace the original full-run
failures or establish a root cause for them.

The final fixed-input refresh completed; its artifact fetch timestamp is
November 17, 2026 01:39:57 UTC. The artifact differs only in that actual fetch
timestamp; the summary now reflects the approved review notes, 54 retained
supplement models and 190 deferred candidates. Runtime and review-record
assertions and all eight exact reruns passed after that refresh.
Independent read-only review covered 14 Rust files / 50 production hunks,
1086 generated complete objects and two test corrections, with no confirmed
finding within those scopes. The final metadata/runtime and summary/document
delta review remains pending; this is not full vendor/account certification.
Earlier Qwen/Live 192/327 passes and failed promoted-supplement loading
attempts are not substitutes for these gates. Strict loading checks were
retained while promoted Daybreak/Xiaomi records and their routes migrated.

## 2026-11-13 incremental review

Baseline main is `5685f66f`. The fixed models.dev payload was sampled on
November 12 at 20:49:19 UTC:
`0fd23a4d9e4a865c3a785fb69375356ce6bf73692985f9e3ae04732ff2f0faf0`.
This UTC sample belongs to the November 13 Beijing cycle.
[Field evidence](metadata-evidence.md#incremental-review-2026-11-13)
separates the native REST contract from SDK and streaming limits.

### Native GenerateContent decisions

The official [Hydrogen model page](https://aistudio.google.com/docs/models/gemini-4-hydrogen)
and [migration guide](https://aistudio.google.com/docs/whats-new-gemini-4-hydrogen)
confirm `gemini@default/gemini-4-hydrogen`: a unified **1,048,576**-token
window, synchronous default and upper limit **65,536**, text/image input,
function calling, structured output, and `low`/`medium`/`high`/`xhigh`
thinking levels (server default `high`). The generated native supplement
keeps conservative capabilities; it does not enable audio/video/PDF transport,
image generation, parallel tools, or interactive execution.

The official [GenerateContent long-decode contract](https://aistudio.google.com/docs/long-decode?generate-content=true)
distinguishes direct non-streaming REST from SDK and streaming calls.
For Carbon and Argon, direct REST without a continuation token defaults to
**32,768** output tokens and rejects values above that cap with HTTP 400.
Hydrogen supports **65,536** for this same transport.
Holon calls `:generateContent` directly without streaming or a continuation
loop. Therefore, withdraw the November 11 Carbon-only 65,536 projection
exception and restore `gemini@default/gemini-4-carbon` default/upper limit
to **32,768**. The broad Carbon model page's 65K synchronous statement
does not override the explicit wire-specific restriction. Argon's existing
32,768 values and all non-native endpoints remain unchanged.

Neither model enables the separate long-decode protocol or a million-token
output budget. Existing GenerateContent requests omit sampling parameters,
explicit cache references and thinking selection; Hydrogen therefore uses
the server's default thinking level. Implicit cache support is not explicit
cache support, and an omitted request field does not imply vendor rejection.
No account discovery, paid inference, credential or runtime configuration
change is part of this review.

### Special-endpoint review and retained boundaries

The evidence groups covered 30 endpoint prefixes (332 + 142 complete
objects), plus Codex and Zen evidence. Initial runtime equality is not a
claim that all vendor contracts are unchanged or every field was certified.
Group one archived 48 public source responses; group two archived 57
(48 HTTP 200, six 404, three redirects).

- **Qwen4 Token Plan:** both aliases remain deferred. Tools, text/image/video,
  output ceiling 393,216 and Chat default 393,216 remain confirmed. Context
  still says only `1M`. Messages requires `max_tokens`, so an omitted default
  is not applicable rather than an unknown number. Responses permits
  omission without declaring a default. Request adaptation remains unverified.
- **DashScope / Volcengine / Baidu:** structured-output documentation has
  changed, but generic Beijing Chat support does not move Token Plan models
  to ordinary API or other regions. Volcengine prefill guidance and image
  updates do not change these text routes. Baidu's retirement page now has
  usable text; no existing model is newly confirmed for deletion. Its upgrade
  notice has ambiguous chronology; do not invent an effective date.
- **Moonshot:** the [Chat schema](https://platform.kimi.ai/docs/api/chat.md)
  newly marks `kimi-k2.6` and `kimi-k2.7-code` unavailable to new users.
  Accounts registered before November 1, 2026 retain access until planned
  retirement at the end of December 2026; no precise day is stated.
  Do not globally delete them or extend this notice to highspeed IDs.
  K2.7 Code permits omitted/null/`all` preserved thinking; K2.6 defaults
  to no preservation and enables it with `all`.
- **Kimi Coding:** the [model configuration](https://www.kimi.com/code/docs/en/kimi-code/models.html)
  and [membership](https://www.kimi.com/code/docs/en/kimi-code/membership.html)
  pages supply six public IDs and tier-dependent capacity. Public model
  information is no longer wholly unknown. The overview's default effort
  `max` conflicts with the model page's `high`; exact output defaults,
  ceilings and real account eligibility remain unresolved.
- **Zen versus Go:** the [Zen listing](https://opencode.ai/inference/v1/models)
  adds Hydrogen (85→86), native GenerateContent and a separate Google host.
  Its `limit.output` is not an independent default-output contract.
  The [Go listing](https://opencode.ai/inference/go/v1/models) stays at
  30 objects except volatile `created` fields. Do not register Zen Hydrogen
  on Go or present it as natively Chat/Messages/Responses.
- **Other endpoints / Codex:** MiniMax/M Plan source bodies are unchanged;
  NVIDIA count/usage movement is not an exact retirement contract.
  Qwen OAuth, Xiaomi application-shell limitations and per-model
  cache/effort/entitlement debts remain. Codex paths have migrated;
  unchanged canonical bodies and the OpenAI API catalog do not prove
  ChatGPT-plan eligibility. Retain zero-static-object dynamic endpoints.

### Verification

Initial fixed refresh and validation passed. Initial coverage is **635→636**:
only native Hydrogen is added, and all 635 previous complete objects are
identical before the reviewed Carbon correction. The second fixed refresh
and validation passed; coverage failed closed for the new Hydrogen review
and the deliberate Carbon correction. Strict full-object comparison then
confirmed exactly those two accepted changes: the other **634** existing
runtime objects and review records remain identical. Only the Carbon and
Hydrogen metadata review records were updated. The Carbon regression failed
before the fix; both native projection tests now pass. All three models.dev
integration targets passed (**11 + 11 + 1** tests), as did final validation,
636-route coverage, strict full-object comparison, formatting, warning-free
all-targets checking, diff checks, and frozen hashes before/after the gates.

The full local lib-c shard is **not green**: **1,971 passed, 4 failed,
7 ignored**. Two unchanged Tailscale IPv6 tests failed with
`AddrNotAvailable` / `NetworkUnreachable`. The other failures were
`cookie_only_reader_checkout_failure_remains_storage_error` (reader-ready
channel disconnected) and
`capability_read_and_build_share_the_callers_absolute_deadline` (start
channel `RecvError`). Each of those two tests subsequently passed twice
in exact single-test, single-thread runs; the original failures remain
unresolved at full-shard concurrency and require remote CI confirmation.
The first rerun wrapper failed on zsh's read-only `status` variable after
the cookie test passed; the corrected wrapper completed all four reruns.
No failing test was skipped or changed.

Independent incremental review found no confirmed P1/P2/P3 within its
declared scope, including the native request chain, changed objects, and
new evidence/documentation. It did not certify every historical field,
source page, translated endpoint, or account entitlement; nor does it
establish complete CI success.

## 2026-11-12 incremental review

Baseline main is `b98082ef`. The fixed models.dev payload was sampled on
November 11 at 21:03:40 UTC:
`5a4aee967f0a0586ca3bd638129ff4e39bb71518f48e0ad8385fe38212426aac`.
November 11 UTC sampling corresponds to this Beijing cycle.
[Field evidence](metadata-evidence.md#incremental-review-2026-11-12)
distinguishes endpoint defaults from unknown hard limits.

### Accepted increment

The native Responses API documents `max_output_tokens` default **131072** for
exactly these existing `volcengine@default` IDs:

- `deepseek-v4-1-flash-261017`
- `deepseek-v4-1-flash-260910`
- `deepseek-v4-1-flash-economy-261017`

Only their built-in default output changes from unknown to 131,072. Neither
context nor output hard upper limits become known. Do not infer an upper limit
from a default, multiply ambiguous `K` units, or copy this Responses contract to
Messages, Coding Plan, Agent Plan, or dotted subscription IDs. Existing
capabilities, effort choices, cache policy, aliases and preferred mappings stay
unchanged. K3.1's separate conflicting output specifications remain unresolved.

The refreshed artifact contains reviewed upstream additions, removals and
capacity changes for OpenRouter/NearAI metadata. It does not grant access to new
special-endpoint models. Before this manual three-route correction, all 635
complete runtime coverage objects were identical to the baseline, including the
30 special endpoints' 332 + 142 objects. This is a static comparison, not
first-party certification of every field or an account-entitlement test.

### Deferred candidates and evidence boundaries

The following pre-correction window is historical and superseded by the
2026-11-25 evidence above. Alibaba's separate personal and team Token Plan tables add
`qwen4-max-preview` and callable alias `qwen4.0-max-preview`; the preview runs
from November 11, 2026 at 10:00 through November 25 at 24:00 (UTC+8), after which
it is scheduled to go offline. The Messages contract marks this model as
**Token Plan only**: do not add it to the default API or either Coding endpoint.
It documents vision/reasoning, default thinking, `output_config.effort`
low/medium/xhigh (default xhigh; high/max map to xhigh), and strict JSON Schema.
Subsequent model-specific documentation confirms Function Calling and the
393,216-token output hard limit, shared by reasoning and answer tokens.
The independently documented Chat default is also 393,216; do not transfer that
default to Messages or Responses. Context is stated only as `1M Token`, without
an exact integer. Neither ID is registered in this change: exact context,
Messages/Responses defaults and runtime request compatibility remain unresolved.
Do not infer eligibility from a generic schema or ship an unreachable adaptation.

The new ERNIE-Light candidate likewise lacks sufficient tool/capacity evidence
for admission. Volcengine's Kimi K3 subscription notice says it will go offline
soon without an exact date; retain existing routes and do not remove K3.1.
Other previously recorded per-model, per-region, cache and account-qualification
uncertainties remain open. HTTP success, saved hashes, unchanged static objects
and a model listing are not interchangeable evidence.

### Verification status

Fixed refresh/validate and the original 635-route coverage check passed.
The existing exact native-Responses regression failed once on the expected
unknown-versus-131072 default assertion before the production correction.
Snapshot regeneration and the corrected regression each passed exactly one test.
Final coverage and strict complete-object review passed: only the three exact
defaults, their derived runtime values and three review records changed; the
other 632 objects and review records, route set, capabilities, cache policy,
aliases and preferred mappings remain unchanged.

The actual CI group `c` ran with Rust 1.99.1 and reported **1970 passed, 2 failed,
7 ignored**. The unchanged IPv6 listener tests
`ipv6_wildcard_listener_accepts_selected_backend_target` and
`localhost_legacy_rule_can_migrate_to_resolved_listener` failed with
`Network is unreachable` and `Cannot assign requested address`, respectively.
This is not a fully green local suite; both tests still require remote CI
verification. `models_dev_adapter` passed 11 tests and `context_budget` passed
one. Validation, the 635-route coverage check, strict object comparison,
`cargo fmt --all -- --check`, locked all-targets checking with all shards and
`RUSTFLAGS="-D warnings"`, `git diff --check` and nine-file freeze checks passed.
Cargo still emitted its existing manifest diagnostics for redundant homepage
and unused `rpassword`; the successful build is not a claim of no diagnostics.
Independent local patch review found no confirmed findings, without certifying
the unresolved vendor fields or account entitlements described above.

## 2026-11-11 incremental review

Baseline main is `a7d285db`; November 10 UTC sampling corresponds to this
Beijing cycle. [Field evidence](metadata-evidence.md#incremental-review-2026-11-11)
records the fixed payload and first-party contracts.

### Accepted increment

The only new checked-in route is `gemini@default/gemini-4-carbon`.
The exact native projection uses the documented 1,048,576 context and 65,536
synchronous output, correcting Google's stale 32,768 snapshot value without
editing the pinned payload. Existing GenerateContent request construction
omits sampling parameters and explicit cache references and retains the
model's automatic thinking default. The catalog's upstream effort enum does
not constitute a new transport control or an exercised reasoning selection.
Million-token long decode, Interactions, background execution, and explicit
caching are not added. Exact-model regression isolates Argon, preview suffixes,
and the same model name on Go.

All 634 existing effective route objects and review facts are preserved.
Only two existing complete objects change, both at Moonshot K3.1
Pro/Highspeed's `raw_model.description`. Aliases, preferred/default mappings,
static routes, and cache policy are unchanged. Generated discovery adds seven
models and removes one OpenRouter listing; it also updates aggregator
capacities and Kimi descriptions. These are not new special-endpoint grants.

### Special endpoint audit and unresolved evidence

The two read-only groups independently sampled 37 and 36 public official
sources; the first group additionally sampled Baidu's function-calling guide.
Fresh CLI objects, not Rust text reconstruction, cover all 30 endpoints:
332 objects in the first group and 142 in the second. Endpoint selection
splits at the first `/`, preserving model IDs containing `/`; the initial
311 count omitted 21 such objects and is superseded. The first group's
objects are identical; the second has only the two descriptions above.
Source hashes and object equality do not certify every model or field.

- The first 15 are `dashscope@default`, `dashscope@token-plan`,
  `dashscope@coding-plan`, `dashscope@coding-plan-intl`, `volcengine@default`,
  `volcengine@coding`, `volcengine@plan`, `tencent-tokenhub@default`,
  `tencent-tokenhub@messages`, `tencent-tokenhub@responses`, `qianfan@default`,
  `bigmodel@default`, `zai@default`, `xiaomi@default`, and `xiaomi@token-plan`.
  No confirmed production patch is proposed. Plan, region, account, SPA,
  per-model effort/cache/vision and capacity evidence gaps remain.
- The next 15 are `minimax@default`, `minimax@m-plan`, `minimax-cn@default`,
  `minimax-cn@m-plan`, `moonshot@default`, `moonshot-cn@default`, `kimi@default`,
  `kimi@coding`, `qwen-portal@default`, `nvidia@default`, `opencode-go@default`,
  `opencode-go@messages`, `opencode-go@responses`, `fireworks@default`, and
  `xiaomi@responses`. No confirmed static admission or removal is proposed.
  The group's initial report used historical objects; the parent subsequently
  verified the fresh complete CLI objects and did not call them vendor
  certification.
- [Qianfan's model table](https://cloud.baidu.com/doc/qianfan/s/rmh4stp0j)
  adds `ernie-5.5-flash-preview`, but the exact model's tool/agent-turn,
  vision, effort, cache and default-output contracts remain unconfirmed.
  Its native route is not admitted merely because OpenRouter lists it.
- Fresh Go and Zen listings remain separate. Zen's Carbon is not Go evidence;
  LongCat is already registered. Missing/deprecated Crouton entries do not
  prove retirement. Luna cache-write price maps do not prove protocol TTLs.
  MiniMax H3 image-plan benefits do not expand the text routes. Fireworks
  Serverless, US-only, Dedicated and mode-router boundaries remain unchanged;
  account and per-field qualifications are still incomplete.

### Verification status

The exact native Carbon regression first failed at 32,768 versus 65,536.
The same fully qualified regression then passed once after the exact native
projection fix. Fixed refresh and validation, 635 reviewed coverage rows,
preservation of all 634 old review facts, and strict complete-object comparison
passed. All eight frozen file hashes matched before and after the full gates.

On Rust 1.99.1, the complete CI library shard `c` recorded **1,954 passed,
2 failed, 7 ignored**. The unchanged
`http::tailscale_serve::tests::ipv6_wildcard_listener_accepts_selected_backend_target`
and `http::tailscale_serve::tests::localhost_legacy_rule_can_migrate_to_resolved_listener`
failed with `NetworkUnreachable` and `AddrNotAvailable`, respectively. This is
not a fully passing local suite; remote CI must still verify those tests.
The `models_dev_adapter` and `context_budget` integration targets passed
11 and 1 tests. Format, diff, and all-targets `-D warnings` checks passed;
Cargo still emitted the existing redundant-homepage and unused-`rpassword`
manifest notices.

Every gate ran and recorded its exit code before the outer zsh wrapper failed
while assigning its read-only `status` variable. The inner suite's recorded
failure flag was already 1; the wrapper error does not replace the test results.
Independent review remains limited, with no confirmed finding in the inspected
scope; outstanding request-construction and evidence checks must not be called
complete. No paid inference or account discovery was run.

## 2026-11-10 incremental review

Baseline main is `567d5a46`. The November 10 Beijing cycle fixes the
November 9 21:00:28 UTC models.dev payload at SHA-256
`b93c6e319c6ccec47273ecbee54934fbdaf1e1863407fd19e7cd42a833e23496`.
This review distinguishes new, independently supported changes from preserved
facts and unresolved evidence; it does not recertify all historical fields.
[Field evidence](metadata-evidence.md#incremental-review-2026-11-10) records
the new model contracts and sampling hashes.

### Accepted increments

- Add `anthropic@default/claude-fable-5-2` from the normal API supplement:
  1,000,000 context, 128,000 output ceiling, image input and reasoning;
  efforts `low/medium/high/xhigh/max`. The native API always uses adaptive
  thinking. Send effort in `output_config`, not manual `budget_tokens`;
  omitted effort leaves the API's `high` default alone. Reject forced-tool
  structured-response lowering locally and omit prompt-cache `temperature`.
  Scope this adaptation to the exact native Anthropic model, not gateway
  lookalikes or earlier Fable versions. The official contract requires
  30-day retention and does not grant ordinary ZDR access. Do not change
  preferred/default models, account settings, or infer account eligibility.
- Add `opencode-go/longcat-2.5-free` with **native Chat** preferred:
  context 1,000,000, output ceiling 262,144, image input and reasoning.
  Its Go-specific listing has a reasoning toggle but no effort enumeration
  or service output default; keep both unassigned. Existing reviewed text
  translation registers Messages/Responses separately, without capacity,
  vision, reasoning, explicit cache support, or agent-turn certification.
  Zen has independent evidence on a different host; it grants no Go
  entitlement and does not authorize a new Zen endpoint here.
- The discovery artifact adds three other remote records (OpenRouter Fable
  5.2 and Muse Ember, Venice Fable 5.2), removes absent OpenRouter MiniMax M1
  and three Venice Mercury records, and updates twelve remote projections.
  These are discovery records, not new static subscription registrations.
  OpenRouter's independently sampled limits agree on the changed records.
  Batch-only additions in its live listing are not imported outside the
  fixed models.dev snapshot.

### Special endpoint audit and preserved uncertainties

| Endpoint | Result and preserved boundary |
| --- | --- |
| `dashscope@default` | Targeted model/protocol review; native Messages effort is not a Chat budget. |
| `dashscope@token-plan` | Personal/team eligibility remains separate; no ordinary-API entitlement inference. |
| `dashscope@coding-plan` | Domestic eligibility remains independent of Token Plan and international Coding. |
| `dashscope@coding-plan-intl` | Six exact published versions; no domestic-list expansion. |
| `volcengine@default` | Retain K3.1 output-default uncertainty: the model card's 131,072 still conflicts with the ordinary list's 4k. |
| `volcengine@coding` | Retain package-specific IDs/limits and the already effective M3 withdrawal. |
| `volcengine@plan` | Agent Plan model-specific 1M statements do not certify every subscription route. |
| `tencent-tokenhub@default` | Preserve exact retirements; M2.7's November 17 deadline is still in the future. |
| `tencent-tokenhub@messages` | Preserve model/protocol matrix; public compatible parameters are not per-model support. |
| `tencent-tokenhub@responses` | Native-versus-compatible effort mapping remains unresolved; do not enable all Responses routes. |
| `qianfan@default` | Preserve exact units, model-specific limits and unresolved thinking-exp semantics. |
| `bigmodel@default` | Domestic ordinary API, plan and legal-model evidence remain distinct. |
| `zai@default` | International eligibility is not copied from Bigmodel or its subscription API. |
| `xiaomi@default` | Preserve V2.5 retirements and V2.6 facts; three archived overview/update URLs contain only a SPA shell. |
| `xiaomi@token-plan` | Preserve separate Key/region/model eligibility; no ultraspeed expansion or blanket effort inference. |
| `minimax@default` | Preserve native model and reasoning controls; no plan eligibility inference. |
| `minimax@m-plan` | Review separately from ordinary API and mainland subscription. |
| `minimax-cn@default` | Preserve mainland native contract and existing unknowns. |
| `minimax-cn@m-plan` | Preserve mainland plan limits and eligibility separately. |
| `moonshot@default` | Preserve international model IDs/limits; no Coding inheritance. |
| `moonshot-cn@default` | Require merged runtime objects, not snapshot-only reconstruction. |
| `kimi@default` | Preserve independent native endpoint contract and unknowns. |
| `kimi@coding` | Preserve Coding eligibility; an unavailable api.html is not evidence of removal. |
| `qwen-portal@default` | Preserve portal/OAuth isolation; unavailable raw authentication.md is not an entitlement change. |
| `nvidia@default` | Preserve exact hosted IDs and deployment-specific unknowns. |
| `opencode-go@default` | Admit only the independently published LongCat Chat contract; keep historical IDs absent from one listing. |
| `opencode-go@messages` | LongCat is translated text only; do not copy native Chat capabilities. |
| `opencode-go@responses` | Same isolation; a newer listing missing Crouton is not retirement evidence. |
| `fireworks@default` | Preserve mode/deployment isolation; index serverless=false alone does not settle existing route policy or prove dated retirement. |
| `xiaomi@responses` | Preserve independent Responses effort/character-limit uncertainty, not a Chat or Token Plan copy. |

The first group's archived review reached 92/95 relevant-source readings;
three Xiaomi shell responses contain no contractual body. Prior per-model
eligibility/effort gaps remain explicitly unresolved, not silently certified
by a successful HTTP response or unchanged objects. The second group's
corrected real coverage export contains 139 objects across its 15 target
endpoints, not the earlier snapshot-only 137 or historical 173 estimate.
Five endpoints have zero routes in this checked-in, no-local-config export;
this is not an assertion about their dynamic or account-specific catalogs.
All 630 historical coverage records match main in their recorded facts and
inputs. The earlier Go capability discrepancies were reconstruction errors;
the corrected source comparison preserves unknowns and translated overrides.
Fireworks' six serverless=false index rows do not independently establish
runtime mode-policy violations. Codex's sampled catalog bytes and the two DeepSeek contract texts
are unchanged from the preceding cycle. No credentials, account-specific
configuration, paid inference, or automatic refresh schedule is involved.

### Verification status

Two pre-fix regressions failed at the intended LongCat registration and Fable
manual-thinking assertions. Builtin regeneration passed exactly one test;
the initial focused green run passed seven tests, followed by three Fable
regressions. Fixed refresh, validation, complete-object review and 634-route
coverage passed; the historical 630 records, defaults and cache policies
remain unchanged. Both integration targets passed (11 adapter tests and one
context-budget test), as did formatting, diff checks and
`RUSTFLAGS="-D warnings"` all-target checking with Rust 1.99.1.

The full CI compile-group `c` run was **not green**: 1,950 passed, two failed
and seven were ignored. Both failures are in unchanged
`http::tailscale_serve` IPv6 listener tests: the wildcard backend reports
`NetworkUnreachable` (OS 101), and localhost migration reports
`AddrNotAvailable` (OS 99). Remote CI must verify these tests; no unrelated
network code or host configuration was changed. Existing Cargo manifest
warnings about redundant homepage metadata and the unused `rpassword`
dependency remain; the successful Rust check is not a claim of warning-free
Cargo output.

The first independent review found no confirmed defects in its checked
production/test hunks, but did not finish all document and LongCat source
cross-checks. It is a limited review, not a complete twelve-file sign-off;
the remaining evidence/document review is pending. Frozen hashes passed
for all twelve files before this verification-only document update.

## 2026-11-09 incremental review

Baseline main is `4352b899`; November 8 UTC sampling corresponds to the
November 9 Beijing cycle. The fixed models.dev SHA-256 is
`06f904263b196dae1281b28f95963fa2fec04f0cba6d8205af13827746833412`.
The separate endpoint audit covered all 30 special endpoints and 507 complete
baseline objects. [Field evidence](metadata-evidence.md#incremental-review-2026-11-09)
distinguishes discovered records from static route admission.

The only static removals are the Fireworks default public Serverless routes
for `accounts/fireworks/models/gpt-oss-120b` and
`accounts/fireworks/models/nemotron-3-ultra-nvfp4`. The
[October 19 retirement announcement](https://docs.fireworks.ai/updates/changelog)
explicitly ends their Serverless availability on **November 7, 2026**;
their exact model cards also report Serverless unsupported. Dedicated and
Reserved Throughput deployments are unaffected. Custom deployment fallback,
other providers' same-name models, and the preferred global MiniMax M3 route
remain unchanged; MiniMax M3's separate US-only retirement is not global.
Removing these two registrations also removes their two required review rows,
leaving 630 routes. Snapshot absence alone is not the removal criterion.

No new static routes are admitted:

- OpenCode's `frantic-ferret-free` raw entry names a Zen URL, not Go. Fresh
  [Go](https://opencode.ai/inference/go/v1/models) and
  [Zen](https://opencode.ai/inference/openai/v1/models) listings did not contain
  the exact ID. This does not prove retirement; it does not authorize copying
  Zen modalities, limits, or effort settings into Go's three protocols.
- Fireworks Kimi K3.1 Pro is an existing route, not a new static addition.
  Its verified context, tools and image support remain unchanged; output
  default/ceiling and reasoning/effort remain unverified. Discovery metadata
  does not override these reviewed unknowns.
- The exact Ultra-fast Preview router
  `accounts/fireworks/routers/deepseek-v4p1-flash-1017-ultrafast`
  is documented in the
  [Serverless modes guide](https://docs.fireworks.ai/serverless/serverless-modes)
  and November 3 changelog. It remains discovery-only here: the raw context
  disagrees with the base-model index, and router-specific output and reasoning
  limits are not established. Do not change preferred/default routes.

All other reviewed routes, cache policies, endpoint/protocol/region isolation,
unknown values and provider defaults are preserved. Public catalog sampling
does not certify account-specific access or a successful inference call.

### Verification

The exact builtin regeneration test passed once; four Fireworks regressions
and the builtin snapshot consistency test passed. Fixed refresh/validate,
the 630-entry coverage gate, strict complete-object comparison, all 10 frozen
file hashes, `cargo fmt --all -- --check`, and `git diff --check` passed.
`models_dev_adapter` passed all 11 tests and `context_budget` passed its one
test. With `RUSTFLAGS="-D warnings"` and `HOLON_LIB_TEST_SHARD=all`,
`cargo check --all-targets --locked` passed. Independent semantic review and
the formatting-only follow-up found no unresolved confirmed P1/P2 findings.

The full CI compile-group-c library run was **not all green**: 1,943 passed,
two unmodified `http::tailscale_serve` IPv6 tests failed, and seven were
ignored. This host has no IPv6 loopback address; a separate bind to `::1`
reproduced errno 99 (`Cannot assign requested address`). The failure log is
retained; no test was disabled and no host networking was changed. Remote CI
must still verify the complete group.

These commands used the installed Rust 1.99.1 only for this cycle; the default
1.91.1 cannot compile the baseline's existing `atomic_try_update` use.
Existing Cargo manifest diagnostics (`package.homepage` /
`package.documentation` redundancy and unused `rpassword`) remain; the
successful build is not a warning-free Cargo manifest claim.

## 2026-11-08 incremental review

Baseline main is `08b4d452`; November 7 UTC sampling corresponds to the
November 8 Beijing cycle. The fixed models.dev SHA-256 is
`6a3f0abfcc9a357d8f29230659697e4ba1a3793ebebb3d9838ecd4160e6f84a6`.
[Exact field evidence](metadata-evidence.md#incremental-review-2026-11-08)
describes two OpenRouter discovery additions, two output projections and one
Venice discovery image flag. There are no static additions or removals.

All 30 endpoints were reviewed independently of the general API refresh:

| Endpoint | Complete stored objects | Evidence and preserved boundary |
| --- | ---: | --- |
| `dashscope@default` | 47 | Models/Kimi/thinking/Messages body unchanged; K3.1 unknowns retained. |
| `dashscope@token-plan` | 26 | Personal/team/quick-start unchanged; no ordinary-API entitlement copied. |
| `dashscope@coding-plan` | 13 | Legacy Coding qualification independently unchanged. |
| `dashscope@coding-plan-intl` | 6 | International qualification retained independently of domestic host. |
| `volcengine@default` | 16 | Models/cache/retirement/Responses unchanged; no key-required Models API called. |
| `volcengine@coding` | 23 | Coding/discount/retirement unchanged; 261101 same-ID upgrade is not a new wire ID. |
| `volcengine@plan` | 31 | Agent Plan remains separate; its Evolving qualification is not ordinary Responses evidence. |
| `tencent-tokenhub@default` | 39 | Matrix/thinking/notices unchanged; Chat efforts remain protocol-specific. |
| `tencent-tokenhub@messages` | 36 | No Chat reasoning/effort copied; existing Hy4 image fact retained. |
| `tencent-tokenhub@responses` | 28 | Same protocol isolation; no exact integer Hy4 capacity invented. |
| `qianfan@default` | 15 | Only navigation removed; article unchanged, no exact thinking-exp retirement evidence. |
| `bigmodel@default` | 23 | Domestic models/compatibility/plan/index unchanged; Legal qualification unknown. |
| `zai@default` | 22 | International models/DevPack/tools/index unchanged; no domestic qualification copied. |
| `xiaomi@default` | 4 | Readable documentation unchanged; three JS shells cannot certify fields. |
| `xiaomi@token-plan` | 3 | Plan/Responses unchanged; ordinary API, other region and audio rights not inherited. |
| `minimax@default` | 6 | Anthropic page deletions do not prove early retirement or image support. |
| `minimax@m-plan` | 2 | Independently sampled plan unchanged; Preview output ceiling/default unknown. |
| `minimax-cn@default` | 2 | Domestic evidence separate; M3/M3.1 recommendation is not request-omission default. |
| `minimax-cn@m-plan` | 2 | Domestic plan unchanged; no ordinary-API qualification copied. |
| `moonshot@default` | 6 | Models/Chat/pricing/cache unchanged; legacy-account restrictions retained. |
| `byteplus@default` | 0 | Ordinary `/api/v3` does not inherit Coding membership. |
| `byteplus@coding` | 13 | Six decoded bodies unchanged except one punctuation difference; separate `/api/coding/v3`. |
| `stepfun@default` | 4 | Models/API body unchanged. |
| `stepfun@plan` | 5 | Independent plan paths reviewed; registered Chat contract and router unknowns retained. |
| `opencode-go@default` | 40 | Go listing unchanged except creation timestamps; conservative translations retained. |
| `opencode-go@messages` | 36 | Crouton annotation corrected to Chat/Messages translation; facts unchanged. |
| `opencode-go@responses` | 32 | Native Crouton exact protocol/base URL and fields still match. |
| `kilocode@default` | 5 | Five auto objects and routing pool unchanged; two Liquid dynamic IDs are not auto admission. |
| `together@default` | 12 | Sidebar names do not establish wire IDs; protocol/account evidence still incomplete. |
| `fireworks@default` | 10 | New Beam card explicitly lacks Serverless/function calling; no public Serverless route added. |

The two evidence groups compared **332 + 175 = 507** complete stored objects,
including facts, inputs, review/evidence attribution and unknowns, against
the baseline. All are unchanged before the two annotation-only corrections.
This is preservation, not a claim that every historical field was newly
certified by HTTP. Group one sampled 87 unique URLs (all HTTP 200); group two
sampled 95 (68 HTTP 200, 8 HTTP 403, 7 HTTP 404, 12 network failures).
Raw bodies, receipts and full-object comparisons were hash-checked; failures
have no fabricated body/status/final URL. Together remains incomplete;
12 supplemental Mistral native requests failed and certify no new version.

MiniMax's FAQ still sets November 18, 2026 as retirement, and BytePlus's
November 11 cutoff is also future at this cycle. Tencent M2.7 remains until
November 17 at 23:59:59 Beijing time. Volcengine November 8/9 discount ends
are not retirements. Moonshot K2.6/K2.7 still require an account registered
before November 1 and are expected to retire in late December. No route is
removed early or revived from an older affirmative retirement.

Kilo's new Liquid records and existing model metadata do not alter its auto
pool. Fireworks Beam and Ripple require On-demand deployment rather than
the registered public Serverless contract; Ripple's function calling is
supported, not the missing qualification. Go's 29 current native projections
and 61 conservative translations remain separate; listing omissions do not
retire historical routes.

Codex's fixed official file at revision `126a0ee9` is byte/JSON unchanged;
DeepSeek's canonical Models & Pricing and Responses bodies are unchanged.
No credentials, paid inference or account configuration were used. Static
routes, aliases, preferred models/routes and unknown service defaults remain
unchanged.

Validation for this cycle passed: fixed-byte refresh, `models-dev validate
--input-dir models.dev`, `models-dev coverage --check` (632 reviewed routes),
and strict complete-object comparisons. The serial gates ran
`cargo test --locked models_dev`, the `model_catalog::` and
`model_discovery::` library tests, and the `models_dev_adapter` and
`context_budget` integration targets: **319 test executions passed, 1
snapshot-regeneration test ignored**. `cargo fmt --all -- --check`,
`RUSTFLAGS="-D warnings" cargo check --all-targets --locked`,
`git diff --check`, and initial/final frozen hashes passed. Existing Cargo
target-directory and manifest diagnostics (redundant homepage and unused
`rpassword`) remain; this is not a warning-free Cargo manifest claim.
Independent read-only review found no unresolved P1/P2. Its non-blocking
source-link mismatch was corrected to the sampled Go listing URL; no
source code, generated facts, static routes or defaults changed afterward.

## 2026-11-07 incremental review

Baseline main is `fbaf6c6a`; November 6 UTC sampling corresponds to the
November 7 Beijing cycle. The fixed models.dev payload is
`91a77f08f7e88368aa75455a33e7074abcc04c330b1cb7b41c1778961c75a312`.
[Exact field evidence](metadata-evidence.md#incremental-review-2026-11-07)
separates discovery projections from the one new native Go admission.
All 30 endpoints were independently rechecked: the existing 332 first-group
and 172 second-group complete review objects have no field changes.
First-group sampling obtained 87 HTTP 200 responses; three Xiaomi bodies
are still JavaScript shells, not capability evidence. The second group
verified 88 request receipts and 75 response-body hashes. HTTP failures,
listing omissions and successful document access do not establish retirement,
subscription eligibility or successful inference.

| Endpoints | New evidence and preserved boundary |
| --- | --- |
| `dashscope@default` | The Kimi guide only corrects a Chat Python SDK effort example. Existing Messages `output_config.effort`, capacity and defaults remain unchanged. |
| `dashscope@token-plan`, `@coding-plan`, `@coding-plan-intl` | Independently reviewed personal/team, legacy Coding and international plan bodies are unchanged. No generic K3.1 eligibility is copied into these plans. |
| `volcengine@default` | Existing Responses evidence is unchanged. Removal of a structured-output section from the separate Messages guide does not retire a Responses capability. The Models API still requires credentials and was not called. |
| `volcengine@coding`, `@plan` | Separate overviews and discount pages describe a same-ID `deepseek-v4.1-flash` upgrade to version 261101. This does not publish a new exact wire ID, capacity or effort enum. November 7–December 15 discounts and November 8/9 promotion deadlines are pricing boundaries, not retirement or restored eligibility for old models. |
| `tencent-tokenhub@default`, `@messages`, `@responses` | Model, effort and retirement bodies are unchanged. Keep Chat-specific reasoning controls separate from image support across protocols. The exact M2.7 cutoff remains November 17, 2026, 23:59:59 Beijing time; do not remove its three routes early. |
| `qianfan@default` | Article bodies are identical after navigation changes; no newly confirmed thinking-exp retirement or capacity. |
| `bigmodel@default`, `zai@default` | Domestic and international bodies remain independently unchanged; Legal Messages IDs and exact capacity remain unresolved. |
| `xiaomi@default`, `@token-plan` | Readable model, protocol and plan bodies are unchanged; JavaScript shells neither certify new fields nor retire ultraspeed. |
| `minimax@default`, `minimax-cn@default`, both `@m-plan` | Regional evidence only removes an unrelated H3-Max video entry. November 18 API retirement remains future; keep text routes and unknown Preview limits/defaults. |
| `moonshot@default` | Keep six existing routes. Pre-November-1 account restrictions do not certify access for new accounts or retire retained models. |
| `byteplus@default`, `@coding` | Independently decoded official model/plan bodies are unchanged. A failed SSL request followed by HTTP 200 is retained as such. November 11 remains future; keep 13 Coding routes without copying them into ordinary API. |
| `stepfun@default`, `@plan` | Existing four ordinary and five plan routes are unchanged. Router budgets, output defaults and Messages effort remain unresolved. |
| `opencode-go@default`, `@messages`, `@responses` | The official listing grows 29→30 with exact `crouton-alpha-free`, native **Responses only**. Add its native route and two conservative translations under the existing translation policy; preserve all existing model and endpoint preferred selections. Old listing omissions do not remove retained routes. |
| `kilocode@default` | All five complete auto objects and pool members are unchanged. Non-auto listing changes and OpenRouter batch records do not alter auto admission or metadata. |
| `together@default` | Existing twelve static routes unchanged. Documentation 403/404 responses do not establish retirement or substitute for exact admission evidence. |
| `fireworks@default` | Existing ten static routes unchanged. Ripple has a published base-model resource path and Function Calling, but Serverless remains unsupported and deployment is On-demand only; do not add a public serverless route. |

The [official Go listing](https://opencode.ai/inference/go/v1/models),
sampled November 6 at 20:35:11 UTC, has raw SHA-256
`cbc5fe208831cde8ffe71d425079e038dbe1ae5ea9c0a204dbc2acef82792e18`.
Its sole Crouton object declares only `api.responses`, with base URL
`https://opencode.ai/inference/go/openai/v1`, exactly the registered endpoint.
Native context is 1,048,576, output **ceiling** 270,000, image input and
reasoning are supported, and effort is exactly
`minimal/low/medium/high/xhigh/max`. The service output default is unknown.
The literal `image` modality is supported by the existing parser; video/PDF
listing modalities are not new Holon multimodal certifications. Default and
Messages translations keep unknown capacity, no image/reasoning controls,
and `agent_turn=false`; none inherits native or OpenRouter Crouton metadata.
No credentials or inference calls were used.

### Final verification

The final serial gate passed 319 test executions with one intentional
snapshot-writing test ignored: `cargo test --locked models_dev` (86),
`cargo test --locked --lib model_catalog::` (186, one ignored),
`cargo test --locked --lib model_discovery::` (35),
`cargo test --locked --test models_dev_adapter` (11), and
`cargo test --locked --test context_budget` (1). The exact protocol/host
discovery regression also passed separately after correcting two test-only
field references. Earlier focused green tests passed five executions.

`models-dev validate --input-dir models.dev`, `models-dev coverage --check`
(632 reviewed rows), strict complete-object prediction, `cargo fmt --all
-- --check`, `RUSTFLAGS="-D warnings" cargo check --all-targets --locked`,
`git diff --check`, and all 11 frozen-file hashes passed. Cargo still reports
existing manifest notices about redundant homepage/documentation and unused
`rpassword`; the Rust warning-denial build passed. Independent frozen review
and the test-field/documentation deltas have no unresolved confirmed P1/P2.
The nonblocking Ripple source-label wording was corrected and rechecked.
Existing preferred mappings remain unchanged. This is local verification,
not live endpoint inference or a remote CI result.

## 2026-11-06 incremental review

Baseline main is `8bc65e0b`; November 5 UTC sampling corresponds to the
November 6 Beijing cycle. The immutable models.dev payload is
`3f019fca55828f87d462e6140e635dc0548a5961f66e9f059026521912214ebc`.
[Exact field evidence](metadata-evidence.md#incremental-review-2026-11-06)
separates OpenRouter discovery changes from static endpoint admission.
All 30 registered endpoints were independently reviewed: 332 first-group
and 172 second-group complete static objects, with no new static patch.
The first group obtained 85/85 HTTP 200 responses at 20:34:04–20:35:16 UTC.
The second group's 20:33–20:43 UTC archive contains 86 receipts:
66 HTTP 200 and 20 HTTP/network failures. Obtained response bodies and
receipts passed their SHA-256 checks. Failures, absence and successful
HTTP access do not establish retirement, entitlement or live inference.

| Endpoints | New evidence and preserved boundary |
| --- | --- |
| `dashscope@default` | K3.1 Messages effort already uses `output_config.effort`. Newly explicit sampling restrictions and Chat-only dynamic-tool examples do not add Messages capabilities, budgets or output defaults. |
| `dashscope@token-plan`, `@coding-plan`, `@coding-plan-intl` | Personal/team promotional prices and table layout changed, not the reviewed model allowlists. No K3.1 plan grant; domestic/international eligibility remains separate. |
| `volcengine@default`, `@coding`, `@plan` | Evolving's same-ID November update does not change existing plan records. Its Anthropic-compatible card is not evidence of ordinary v3 Responses eligibility; K3.1 default conflict remains unresolved. |
| `tencent-tokenhub@default`, `@messages`, `@responses` | Hy4 and three Chat effort updates are already in main. Image input remains certified across protocols; reasoning/effort remain Chat-only. New image/video generation services are not agent Chat/Messages/Responses admission. |
| `qianfan@default` | Navigation changes do not certify an agent OCR route or exact thinking-exp retirement. |
| `bigmodel@default`, `zai@default` | Managed Agent Channel navigation changes do not resolve Legal's exact Messages ID; international evidence remains independent. |
| `xiaomi@default`, `@token-plan` | Readable official bodies unchanged; three JS shells do not recertify fields. No exact ultraspeed retirement or new plan entitlement established. |
| `minimax@default`, `minimax-cn@default`, both `@m-plan` | Separate regional/plan records unchanged. November 18 API retirement remains future; Preview output limits/default remain unknown. |
| `moonshot@default` | November 1 new-account restrictions do not delete six retained routes or promise access for new accounts. |
| `byteplus@default`, `@coding` | November 11 cutoff remains future. Two SSL failures do not prove removal; other successful sources retain 13 Coding routes without transferring eligibility to ordinary API. |
| `stepfun@default`, `@plan` | No newly certified route or field change; router budgets and Messages effort remain unresolved. |
| `opencode-go@default`, `@messages`, `@responses` | Hy4 now has an explicit console entry; all three routes are already in main. Native listing remains 29 objects with timestamp-only changes; 28 native projections match and 59 translated routes remain conservative. |
| `kilocode@default` | Five complete auto objects are unchanged. The three new OpenRouter IDs also occur in non-auto discovery, but none belongs to an auto pool; do not propagate their fields into auto routes. |
| `together@default` | Existing 12 static routes unchanged. Documentation 403/404 responses are not retirement evidence or a substitute for exact admission evidence. |
| `fireworks@default` | Existing K3.1 route independently reconfirmed. Ripple's index and model card confirm Function Calling and an explicit base-model resource path, but mark Serverless unsupported and offer On-demand deployment only. Direct callability on the registered public serverless endpoint is not established. Keep ten static routes. |

The [DashScope Kimi guide](https://help.aliyun.com/zh/model-studio/kimi-api)
documents exact K3.1 sampling defaults `temperature=1.0`, `top_p=0.95`,
and `presence_penalty=0.0`; non-default values are rejected. Messages,
Responses and Chat use different effort fields. Dynamic tools target Chat
and Kimi-K3 web search is labeled Responses-only; neither feature certifies
the registered Messages endpoint or subscription eligibility.
Ark's [release notice](https://ark.volcengine.com/region:cn-beijing/docs/model-release-announcement.md)
and [Evolving card](https://ark.volcengine.com/models/doubao-seed-evolving.md)
describe the same-ID update, but their `/api/compatible` example and
abbreviated `1M/1024k/256k` do not supply ordinary v3 eligibility or new
integer budgets/defaults.

The [Kilo listing](https://api.kilo.ai/api/gateway/models), sampled at
20:35:04 UTC, raw SHA-256
`aa4b2ed426a55674023d5a65967a68cdbc1a4d44bb5a91811fda612c02717be0`,
contains both Gemini Omni Flash IDs and Ling 3.0 Tiny as non-auto records.
Both Omni records omit `tools`/`tool_choice`; Ling declares these only as
aggregator metadata. Kilo's existing `StaticAndDiscovery` decoder accepts
nonempty IDs without filtering on tools. Discovery candidates and inherited
`agent_turn` defaults are therefore not static admission or tested capability.
All five auto records and their memberships remain unchanged.

The second group's derived set grows from 168 to 172 only because Go's
three Hy4 routes and Fireworks K3.1 are now independently derivable;
all four already exist in the baseline. Fireworks' [Ripple model card](https://fireworks.ai/models/fireworks/ripple-65b-preview)
independently confirms Function Calling and explicitly publishes
`accounts/fireworks/models/ripple-65b-preview` as a base-model resource path.
Both the index and card mark Serverless unsupported and offer On-demand
deployment only. This does not establish direct callability on the currently
registered public serverless endpoint; no static route is admitted.
Marketing tags, `updatedAt` churn and removal of a fine-tuning section
do not change the other static records. Twelve native Mistral connection
resets leave the exact-version admission gate unresolved.

Tencent's [Step 5 cached-input price notice](https://cloud.tencent.com/announce/detail/2542)
is now effective: November 6 at 00:00 Beijing is November 5 at 16:00 UTC.
Guangzhou changes 0.35 → 0.70 and Singapore 0.36 → 0.72 CNY per million
tokens; uncached input/output prices are unchanged. This is not explicit
cache-breakpoint authorization or an observed cache hit.
The [M2.7 cutoff](https://cloud.tencent.com/announce/detail/2511) remains
November 17 at 23:59:59 Beijing (15:59:59 UTC), still future at sampling.
Existing retired IDs stay absent; no early deletion is inferred.
Codex's fixed revision and all 12 objects are byte-identical, and normalized
DeepSeek pricing/Responses bodies are unchanged. No credentials,
authenticated discovery or paid inference were used.

### Final verification

Final serial local verification passed 318 test executions with one intentional
snapshot-writer ignore across `cargo test --locked models_dev`,
`cargo test --locked --lib model_catalog::`,
`cargo test --locked --lib model_discovery::`,
`cargo test --locked --test models_dev_adapter`, and
`cargo test --locked --test context_budget`.
`models-dev validate`, the 629-record `models-dev coverage --check` gate,
strict complete-object delta review, `cargo fmt --all -- --check`,
`RUSTFLAGS="-D warnings" cargo check --all-targets --locked`, and
`git diff --check` all pass. Data/protection hashes match before and after
the gates. Independent read-only final review of the six changed files and
two unchanged protected baselines found no unresolved confirmed P1/P2,
including the Ripple base-model/Serverless distinction above.
This is local verification, not live endpoint inference or a remote CI result.

## 2026-11-05 incremental review

Baseline main is `82c2a236`; sampling on November 4 UTC corresponds to
November 5 in Beijing. The fixed models.dev payload is
`a032bd9630156a5a601e8097d13005838c9be0822e37b1e0cb035af10e6e79ca`.
[Exact field evidence](metadata-evidence.md#incremental-review-2026-11-05)
separates provider-local additions, discovery projections and unknowns.
All 30 registered endpoints were reviewed independently: 328 first-group
and 168 second-group pre-change review objects. First-group 83/83 responses
were HTTP 200; second-group 87 receipts comprise 67 HTTP 200, eight
403/404 and 12 connection failures. All 158 obtained response bodies and
the second group's receipts passed raw SHA-256 checks; failures are not
model-retirement evidence.

| Endpoints | New evidence and preserved boundary |
| --- | --- |
| `dashscope@default` | Exact K3.1 Pro Messages route; image/reasoning and four effort values independently supported. No integer budgets, output default or explicit cache entitlement inferred. |
| `dashscope@token-plan`, `@coding-plan`, `@coding-plan-intl` | Separate allowlists preserved; K3.1 API eligibility is not a subscription grant. |
| `volcengine@default`, `@coding`, `@plan` | Removed display rows for already retired M3/K2.7 do not trigger duplicate code removal. Ordinary K3.1 default conflict and subscription K3.1 effort/budgets remain unresolved. |
| `tencent-tokenhub@default`, `@messages`, `@responses` | Add Hy4 with independently certified image input in all three. Reasoning/effort only on Chat; exact three existing Chat effort changes do not spread across IDs or protocols. Prior 33 retired routes stay absent, preview stays present. |
| `qianfan@default` | No newly certified change; experimental listing gaps do not prove retirement. |
| `bigmodel@default`, `zai@default` | No new exact Legal Messages ID or account entitlement established. |
| `xiaomi@default`, `@token-plan` | No new certified change; three JS shells do not recertify fields, and no exact ultraspeed retirement was found. |
| `minimax@default`, `minimax-cn@default`, both `@m-plan` | Region and subscription boundaries preserved. November 18 API retirement is still future; Preview output limits/default remain unknown. |
| `moonshot@default` | K2.6/K2.7-Code/Highspeed remain available to users registered before November 1; expected late-December retirement has no exact timestamp. Do not remove existing routes or promise new-account access. |
| `byteplus@default`, `@coding` | Ordinary November 11 retirement table now distinguishes recommended and automatic replacements. Neither transparent identity/capabilities nor Coding eligibility is inferred. Ordinary regional shutdown and cache evidence stay separate. |
| `stepfun@default`, `@plan` | No new semantic change; abbreviated router capacity and Messages effort remain unresolved. |
| `opencode-go@default`, `@messages`, `@responses` | New Hy4 native Chat with provider-local integer context/ceiling and `none/high`; output default unknown. Two translated routes retain unknown budgets and disabled unconfirmed capabilities. Existing 27 native/57 translated records and preview are independently retained. |
| `kilocode@default` | Five complete auto records unchanged. Non-auto listing additions and capacity changes do not change auto mappings/defaults/effort. |
| `together@default` | New K3.1 provider card remains discovery-only; `1M` is not converted into a static integer or copied output budget. |
| `fireworks@default` | K3.1's own index confirms integer context, images and Function Calling. Output limits/default/effort remain unknown; preferred model unchanged. |

Codex revision `126a0ee92ed2c5e73cd8a8f7e37563e8527552d7` still contains
the same 12 models, byte-for-byte unchanged. DeepSeek Responses is
unchanged; removing an old Search/Fetch billing notice is not a capacity
or entitlement change. Tencent Step 5's November 6 price change is not a
cache-capability change; M2.7's November 17 23:59:59 Beijing cutoff remains
future. Twelve native Mistral source failures leave exact-version gates
unresolved, not recertified by another host's data.

### Final verification

Seven real behavioral regressions first failed at their intended assertions.
The four focused green groups then passed 21 tests. The final serial gate
passed 390 test executions, with one existing ignored test:

- `cargo test --locked models_dev`
- `cargo test --locked --lib model_catalog::`
- `cargo test --locked --lib model_discovery::`
- `cargo test --locked --lib config::builtin_providers::reasoning_effort_tests`
- `cargo test --locked --lib provider::transports::anthropic::`
- `cargo test --locked --test models_dev_adapter`
- `cargo test --locked --test context_budget`

Catalog validation, the final 629-record coverage gate, strict complete-object
review, `cargo fmt --all -- --check`, `RUSTFLAGS="-D warnings" cargo check
--all-targets --locked`, and `git diff --check` passed. All 16 reviewed files
matched their frozen SHA-256 values before and after the serial gate.
Independent review confirmed both configuration/transport findings closed,
with no unresolved P1/P2. Two subsequent test-only count/sentinel deltas
were independently checked and passed focused and complete regressions.
Existing preferred mappings remain unchanged. This is local verification,
not a claim that remote PR CI or paid inference was exercised.

## 2026-11-04 incremental review

This cycle starts from main `aaee7b22`; evidence was sampled on November 3
UTC (November 4 in Beijing). The frozen models.dev payload is
`0d6995e11f1174c560cf6dd7bf7458e53258ea0b4de19dc8072e9b3e972051c8`.
The [capacity evidence](metadata-evidence.md#incremental-review-2026-11-04)
records the exact changes and separates new retirement evidence from
previously missed shutdowns. All 30 registered endpoints were individually
reviewed: 361 first-group and 168 second-group pre-change review records.
These counts are effective review projections, not counts of explicit
built-in route objects.

### First endpoint group

All 78 successful raw-source hashes were verified. Tencent's fourteen exact
retired model IDs lose 33 existing routes; only two V4.1 Chat routes gain
reviewed thinking and `low/high/max` effort. The four corresponding
Messages/Responses routes stay reasoning-disabled and keep empty effort;
this means independently unaudited, not proof of server incapability.
Unknown context, output ceiling and omitted-request defaults remain unknown.

| Registered endpoint | Result and preserved boundary |
| --- | --- |
| `dashscope@default` | Preserve existing fields; ordinary API eligibility is not a plan allowlist. |
| `dashscope@token-plan` | Personal/team Token Plan remains independently scoped. |
| `dashscope@coding-plan` | “Legacy” navigation labeling is not a shutdown notice; eligibility is retained. |
| `dashscope@coding-plan-intl` | FAQ host typo corrected to the already-registered international host; six-model eligibility unchanged. |
| `volcengine@default` | New V4.1 parallel-tool parameter restrictions do not change capacities or plan support. |
| `volcengine@coding` | M3 remains retired; other live aliases and unknowns are preserved. |
| `volcengine@plan` | Independent plan boundary preserved; no generic API inheritance. |
| `tencent-tokenhub@default` | Remove fourteen retired exact IDs; refine only two V4.1 Chat policies. |
| `tencent-tokenhub@messages` | Remove fourteen exact IDs; do not inherit Chat reasoning. |
| `tencent-tokenhub@responses` | Remove five existing exact routes; do not inherit Chat reasoning. |
| `qianfan@default` | Prior six retirements remain removed; no broader family retirement. |
| `bigmodel@default` | No new exact model eligibility or independently audited fields. |
| `zai@default` | Preserve international/API distinctions and unknowns. |
| `xiaomi@default` | Responses/model bodies unchanged; Finance navigation is not new model evidence. |
| `xiaomi@token-plan` | Historical ultraspeed and plan eligibility are not retired by absence. |

The ordinary Volcengine DeepSeek V4.1 guide now says Responses accepts
`parallel_tool_calls` but ignores it, including the economy variant; even
`false` can yield multiple calls. Chat does not support this parameter and
always enables parallel calls. This does not certify that disabling
parallelism is enforceable or justify copying fields to subscription routes.
Reformatted cache-token thresholds are unchanged. Responses storage billing
uses natural hours (10:57–12:27 is three hours), not a model budget change.

### Second endpoint group

All 15 endpoints and 168 effective review records were unchanged. Of 89
source receipts, 65 returned HTTP 200; all available raw bodies and all
receipts were hash-verified. Sixteen Mistral requests reset; Together had
six 403/404 responses and Fireworks two 404s. Failures and navigation
changes are not model removal or admission evidence.

| Registered endpoint | Result and preserved boundary |
| --- | --- |
| `minimax@default` | Text contract unchanged; November 18 retirement is still future. |
| `minimax-cn@default` | Domestic host/schema separately checked; no borrowed international fields. |
| `minimax@m-plan` | Plan eligibility/preview forwarding is not native API retirement. |
| `minimax-cn@m-plan` | Domestic plan defaults remain unknown where undocumented. |
| `moonshot@default` | K3.1 marketing changes do not certify capacity; October 31 was a new-registration cutoff. |
| `byteplus@default` | Ordinary API cache matrix changed; November 11 deactivation is still future. |
| `byteplus@coding` | No new plan evidence; do not copy the ordinary API cache matrix. |
| `stepfun@default` | Step Code documentation links do not change model budgets. |
| `stepfun@plan` | Router effort and ambiguous 64K remain independently scoped. |
| `opencode-go@default` | 38 review records retained, including ten historically absent IDs. |
| `opencode-go@messages` | 34 review records retained, including six historically absent IDs. |
| `opencode-go@responses` | 30 review records retained, including two historically absent IDs. |
| `kilocode@default` | Five complete auto records unchanged; non-auto changes do not propagate. |
| `together@default` | Existing five model cards unchanged; navigation/403/404 is not availability evidence. |
| `fireworks@default` | 329 indexed IDs and six reviewed capability/deployment fields unchanged. |

The [ordinary BytePlus cache matrix](https://docs.byteplus.com/en/docs/modelark/model-list)
now distinguishes implicit Chat/Responses/Messages/Batch caching from explicit
Responses prefix/session caching. In particular, the two Seed 2.0 code/pro
IDs have no implicit caching but do have explicit Responses caching. This
does not certify any Coding-plan cache capability.
The [Go listing](https://opencode.ai/inference/go/v1/models) still has 28 IDs:
the DeepSeek V4 Pro name loses “(New)” (already reflected locally), and
MiniMax M3.1 Flash changes `open_weights` to true. Neither changes runtime
capabilities or independently proves a native vendor license. Zen-only
models are not admitted to Go.

The [Kilo listing](https://api.kilo.ai/api/gateway/models) changes from 383
to 379 non-auto records, including new `stealth/crouton-alpha`, five absent
free IDs, and 110 changed common records (17 capability/output subsets).
All five auto objects remain exactly unchanged. Fireworks has 280 index
timestamp changes and a price-only change for `ultramarine-1-flash-us`;
no capacity follows from either. Native Mistral exact version
`mistral-large-4.0-26-10` remains unverified; an OpenRouter record or a failed
native request cannot establish native wire identity, integer ceiling or
omitted-request default.

Local verification passes: 313 test executions passed and one snapshot-writing
test was ignored across the real `models_dev` CI filter, catalog/discovery,
adapter and context-budget targets. Artifact/supplement validation (1,073/55),
the 621-route field gate, strict full-object increment review, formatting,
warning-free locked all-target checks and all 12 frozen hashes pass.
Independent frozen review and the test-only retired-MiMo fixture follow-up
found no unresolved P1/P2. This is offline verification, not paid inference
or proof of account entitlement; the documented evidence gaps remain.

## 2026-11-03 incremental review

This cycle starts from main `536449d8`; evidence was sampled on November 2
UTC (November 3 in Beijing). The frozen payload SHA-256 is
`dbfacaf2b8140dadc0be5a1354bb4a4284c24d01814e3370865817d727e2d76a`.
The [capacity evidence](metadata-evidence.md#incremental-review-2026-11-03)
separates the OpenRouter remote record/capacity changes from two affirmative
Volcengine subscription retirements. No generic API list becomes a plan
allowlist.

### Independently rechecked first endpoint group

All 15 endpoints and 363 pre-change review records were checked. The only
required route removals are `volcengine@coding/minimax-m3` and
`volcengine@plan/minimax-m3`: both independent official shutdown notices
still say November 2, 2026, 14:00 Beijing time, already past at this sample.
The remaining 361 records are preserved, not newly certified.

All 61 sources returned HTTP 200 and their raw hashes were verified.
Content normalization leaves five changed bodies; do not describe the
whole group as unchanged. Responses/cache guidance and Legal marketing
copy changes below do not widen model, protocol or plan eligibility.
Three Xiaomi documentation shells still supply no model-body evidence.

| Registered endpoint | Result and preserved boundary |
| --- | --- |
| `dashscope@default` | Messages fields unchanged; navigation changes are not capability evidence. |
| `dashscope@token-plan` | Personal/team contracts remain independently scoped. |
| `dashscope@coding-plan` | Domestic eligibility is not inferred from the API. |
| `dashscope@coding-plan-intl` | International six-model contract independently preserved. |
| `volcengine@default` | K3.1 output-default conflict remains; cache guidance does not extend plan support. |
| `volcengine@coding` | Remove only the expired exact M3 route; preserve live aliases and other unknown fields. |
| `volcengine@plan` | Independent notice confirms the same exact M3 removal; Lite/Mini/DeepSeek remain. |
| `tencent-tokenhub@default` | Chat model/schema facts unchanged; M3 remains. |
| `tencent-tokenhub@messages` | Independent Messages schema unchanged; M3 remains. |
| `tencent-tokenhub@responses` | Independent Responses schema unchanged; M3 remains. |
| `qianfan@default` | Prior six retirements stay removed; no exact experimental-model retirement. |
| `bigmodel@default` | Legal enterprise-application copy changed, without exact Messages model eligibility. |
| `zai@default` | International Legal copy independently changed; do not copy OpenRouter's wire ID. |
| `xiaomi@default` | Historical field facts retained; shells do not recertify them. |
| `xiaomi@token-plan` | Token Plan remains separate; historical ultraspeed is not removed by absence. |

Volcengine's revised `prompt_cache_key` guidance keeps keys endpoint/model
scoped and sessions isolated. The suggested 15 RPM per key is not a hard
limit or a hit guarantee. Cache example corrections do not certify new
subscription cache features or change model budgets.

### Independently rechecked second endpoint group

All 15 endpoints and 168 existing review records remain unchanged. The
27 Go native routes, 57 conservative translated routes and five Kilo auto
records were compared field by field. The sample selected 84 URL receipts:
65 HTTP 200 and 19 failures. Two superseded HTTP-200 JavaScript shells were
archived separately, not used as model evidence. All archived successful
response hashes were verified; failed reads do not recertify eligibility.

| Registered endpoint | Result and retained boundary |
| --- | --- |
| `minimax@default` | International API unchanged; November 18 existing-user retirement remains future. |
| `minimax-cn@default` | China host/schema independently unchanged. |
| `minimax@m-plan` | Preview forwarding and plan eligibility remain separate from API retirement. |
| `minimax-cn@m-plan` | China plan unchanged; unknown output defaults stay unknown. |
| `moonshot@default` | October 31 is a new-user cutoff, not existing-user EOS; K3 fields unchanged. |
| `byteplus@default` | No static additions; independent November 11 boundary remains future. |
| `byteplus@coding` | Six decoded bodies unchanged; replaced JavaScript shells supply no fields. |
| `stepfun@default` | Ordinary model/schema/effort facts unchanged; no router capacity copied. |
| `stepfun@plan` | Ambiguous 64K is not an integer; ignored Messages effort remains disabled. |
| `opencode-go@default` | 17 native and 11 translated routes checked; ten historical absences retained. |
| `opencode-go@messages` | Five native and 23 translated routes checked; six historical absences retained. |
| `opencode-go@responses` | Five native and 23 translated routes checked; two historical absences retained. |
| `kilocode@default` | Five auto records unchanged; non-auto aggregation changes do not propagate. |
| `together@default` | Five selected cards unchanged; navigation candidates lack independent eligibility proof. |
| `fireworks@default` | All 329 index IDs and six reviewed fields match; on-demand/serverless stay separate. |

Go's public 28-ID list differs only in `created`; 27 match the three
registered native protocols. `gemini-4-argon` not matching those native
protocols is not proof that it is unavailable across all Go transports.
Native capacities, images, reasoning and efforts are not copied into
translated routes. DeepSeek monthly ZDR still ends November 30; account
entitlements, region/privacy switches and quota percentages do not become
global provider promises or token capacities.

Kilo's non-auto aggregation adds GLM Legal, loses two Hermes records and
changes Muse/Qwen capacities and Grok parameters. None changes its five
auto records or certifies another endpoint. Together navigation-only
discoveries and missing navigation entries neither admit nor retire a
reviewed model.

This cycle's 11 native Mistral URL reads reset; previously obtained
family/reasoning evidence is preserved, not re-certified. No new exact
`mistral-large-4-0-8` wire binding, integer output ceiling/default or Small
3.5 version evidence was obtained. An empty official Hugging Face result
is not proof of commercial-API absence. Keep the precise candidate gates,
existing Large 4 alias fields and the independent OpenRouter effort rule.

### Verification

Initial refresh, validation and the pre-change 656-route metadata gate
passed. Both exact M3 removal/retention regressions failed on behavior
before the fix and passed afterward; the builtin snapshot was regenerated.
Final `cargo test --locked models_dev` passed 72 library and 13 selected
integration cases. The catalog suite passed 195 with one ignored;
discovery passed 36, the full adapter suite passed 11, and context-budget
integration passed one. These command counts overlap, not a unique total.

Artifact/supplement validation (1,074/55 models), the 654-route metadata
gate, strict complete-object delta review, `cargo fmt --all -- --check`,
warning-free `cargo check --locked --all-targets`, and all ten frozen-file
hashes passed. Independent read-only review found no confirmed P1/P2;
it separately checked both shutdown notices, retained route boundaries,
raw evidence hashes and the full generated delta. No paid inference or
account-specific entitlement validation was performed.

## 2026-11-02 incremental review

This cycle starts from main `bc586ecd`; public evidence was sampled on
November 1 UTC (November 2 in Beijing). The frozen upstream SHA-256 is
`a2e417bd2a17eb0839af84dcc16280542da492809502f2faedf86ba0a52cc911`.
Two OpenRouter output projections have fresh endpoint support. Its Mistral
Large 4.0 effort projection requires an exact endpoint exception because
the official listing contradicts the new upstream enum; details are in
the [capacity evidence](metadata-evidence.md#incremental-review-2026-11-02).
Raw pricing changes and unmapped-provider additions are not new runtime
eligibility or independently certified native capacities.

### Verification

The exact-endpoint effort regression failed with `low/medium/high` before
the fix and passed with `none/high` afterwards. The frozen refresh,
artifact/supplement validation and 656-route metadata gate pass.
`cargo test --locked models_dev` passed 85 tests; the complete catalog
suite passed 178 with one ignored, discovery passed 35, and the adapter,
coverage, reviewed-capacity and context-budget integration targets passed
24. These command counts overlap and are not a distinct-test total.
Formatting, warning-free locked all-target checking, strict semantic
increment review and frozen code/artifact hashes all pass. Independent
read-only review found no confirmed P1/P2; its evidence-link correction
was applied without changing source or generated data. Account access,
paid inference and unknown historical fields were not re-certified.

### Independently rechecked first endpoint group

All 15 endpoints and 363 reviewed route records are unchanged. All 61
official URLs returned HTTP 200; extracted text is unchanged after newline
normalization. The three Xiaomi documentation shells still do not supply
model-body field evidence. Historical values are preserved, not recertified.

| Registered endpoint | Result and preserved boundary |
| --- | --- |
| `dashscope@default` | Messages unchanged; no new cache or integer-limit evidence. |
| `dashscope@token-plan` | Personal/team plan contracts independently unchanged. |
| `dashscope@coding-plan` | Domestic contract unchanged; no ordinary API eligibility copied. |
| `dashscope@coding-plan-intl` | International six-model contract independently unchanged. |
| `volcengine@default` | K3.1 output-default conflict remains unresolved. |
| `volcengine@coding` | M3 stop is November 2, 2026, 14:00 Beijing time, still future at this sample. |
| `volcengine@plan` | Independent future M3 boundary and unknown K3.1 plan limits retained. |
| `tencent-tokenhub@default` | Chat contract unchanged; no Messages/Responses fields copied. |
| `tencent-tokenhub@messages` | Independent schema and allowlist unchanged. |
| `tencent-tokenhub@responses` | Independent schema and allowlist unchanged. |
| `qianfan@default` | Six prior retirements stay removed; no new experimental ERNIE retirement. |
| `bigmodel@default` | Domestic model, Messages and key contract unchanged. |
| `zai@default` | International model, DevPack and key contract independently unchanged. |
| `xiaomi@default` | No new model-body evidence; historical records preserved. |
| `xiaomi@token-plan` | Independent plan unchanged; shells do not resolve existing gaps. |

### Independently rechecked second endpoint group

All 15 endpoints and 168 frozen reviewed routes match the previous cycle.
Local sampling produced 87 URL receipts: 65 HTTP 200 and 22 failures
(14 Mistral connection resets, five Together 403s and three guessed-card
404s). Successful response hashes were rechecked. Separate browser-assisted
Mistral excerpts have local excerpt hashes, not full upstream response hashes;
numeric HTTP status was not exposed for those successful reads.

| Registered endpoint | Review outcome and retained boundary |
| --- | --- |
| `minimax@default` | International schema/FAQ unchanged; November 18 existing-user retirement boundary remains future. |
| `minimax-cn@default` | China schema and host independently unchanged; no international eligibility copied. |
| `minimax@m-plan` | Preview forwarding and independent plan eligibility unchanged; no ordinary-API retirement inferred. |
| `minimax-cn@m-plan` | China plan independently unchanged; unknown output defaults remain unknown. |
| `moonshot@default` | October 31 new-user cutoff has passed, not an existing-user retirement; K3 fields unchanged. |
| `byteplus@default` | No static routes added; November 11 boundary remains future. |
| `byteplus@coding` | Six decoded page bodies unchanged; prior Dola IDs retained, no example limit promoted. |
| `stepfun@default` | Ordinary models and effort enums unchanged; no plan-router capacity inherited. |
| `stepfun@plan` | Router contract unchanged; ambiguous 64K is not converted to an integer; ignored Messages effort is not enabled. |
| `opencode-go@default` | 17 native Chat routes rechecked; ten missing historical routes retained, not treated as EOS. |
| `opencode-go@messages` | Five native routes rechecked; six historical absences and translated routes remain separate. |
| `opencode-go@responses` | Five native routes rechecked; two historical absences retained; Gemini native protocol not generalized. |
| `kilocode@default` | Five auto records unchanged; two non-auto aggregate field changes do not widen static eligibility. |
| `together@default` | Five model cards unchanged; failed serverless/retirement reads do not certify eligibility or EOS. |
| `fireworks@default` | All 329 index records match on six reviewed fields; on-demand/serverless boundaries retained. |

The 27 Go native routes and 57 conservative translated routes were checked
independently against the [public model list](https://opencode.ai/inference/go/v1/models).
Its [console page](https://opencode.ai/v2/docs/console/go/) only extends the
DeepSeek monthly ZDR term to November 30; this is not a capacity or
cross-provider privacy claim. The [Kilo listing](https://api.kilo.ai/api/gateway/models)
has no ID changes: its non-auto GPT-OSS-20B output ceiling changes to 117,964
and Gemma 4 gains a parameter; neither is a five-auto-selector contract.

Mistral's [Large 4 family card](https://docs.mistral.ai/models/mistral-large-4-0)
and [reasoning reference](https://docs.mistral.ai/studio/conversations/reasoning)
were partly readable through the independent browser transport. Native
Large 4's `low/medium/high` does not replace OpenRouter's `none/high`.
The exact `mistral-large-4-0-8` binding and integer capacity/default limits
remain unverified, so its existing admission gate stays closed. The overview
names Medium 3.5, not Small 3.5; family names and failed guessed paths do not
certify a new wire ID or retirement.

## 2026-11-01 incremental review

This cycle starts from main `38fceacb`; public evidence was sampled on
October 31 UTC (November 1 in Beijing). The frozen upstream SHA-256 is
`30f6fb19affa533339b2930bafacbc59fb4ee2c4e034288e8e972f31a82d5e9a`.
Refresh, validation and the 656-route field gate pass. The generated delta
is limited to four removed OpenRouter discovery records and four changed
output projections, detailed with the sampling caveats in the
[field evidence](metadata-evidence.md#incremental-review-2026-11-01).
No production source, endpoint mapping, reviewed baseline, static route,
alias, preferred model or user configuration changes.

### Independently rechecked endpoint matrix

Unchanged historical fields are preserved, not newly certified. Generic
documentation shells are not model-body evidence; new billing or usage
text is not a context/output limit.

| Registered endpoint | Result and preserved boundary |
| --- | --- |
| `dashscope@default` | Messages unchanged; no new explicit-cache/integer-limit evidence. |
| `dashscope@token-plan` | Personal/team contracts unchanged; no ordinary API eligibility copied. |
| `dashscope@coding-plan` | Domestic contract independently unchanged. |
| `dashscope@coding-plan-intl` | International six-model contract independently unchanged. |
| `volcengine@default` | No new field evidence; K3.1 output-default conflict remains unresolved. |
| `volcengine@coding` | M3 stop remains November 2, 2026, 14:00 Beijing time, still future. |
| `volcengine@plan` | Independently unchanged; future M3 boundary and unknown K3.1 plan limits retained. |
| `tencent-tokenhub@default` | New search billing/usage prose does not change Chat fields or allowlist. |
| `tencent-tokenhub@messages` | Independent schema unchanged; no Chat defaults/cache semantics copied. |
| `tencent-tokenhub@responses` | Independent schema unchanged; own allowlist retained. |
| `qianfan@default` | Six prior retirements remain removed; no new experimental ERNIE retirement. |
| `bigmodel@default` | Domestic Messages/model/key contract unchanged. |
| `zai@default` | International DevPack/key contract independently unchanged. |
| `xiaomi@default` | No new model-body evidence; historical records preserved. |
| `xiaomi@token-plan` | Independent plan unchanged; generic shells do not resolve existing gaps. |
| `minimax@default` | International Messages contract unchanged; recommended output is not an omitted-request default, and existing-user M2.5/M2.7 access is not removed early. |
| `minimax-cn@default` | Chinese schema and eligibility independently unchanged; no international key or default copied. |
| `minimax@m-plan` | International plan unchanged; ordinary API retirement dates and Flash output limits do not certify Preview fields. |
| `minimax-cn@m-plan` | Chinese plan independently unchanged; quota is not context/output capacity. |
| `moonshot@default` | October 31 restricts new registrations, not existing users; no exact year-end retirement time inferred. |
| `byteplus@default` | Ordinary API evidence unchanged; November 11 remains future and Coding/Ark eligibility is not copied. |
| `byteplus@coding` | Six documentation bodies unchanged; yesterday's Dola additions are already present, and older account/date gaps remain unknown. |
| `stepfun@default` | Ordinary model and effort contracts unchanged; no plan capacity borrowed. |
| `stepfun@plan` | Router unchanged; `64K` does not resolve an exact integer/default or authorize Messages, images, or backend effort inheritance. |
| `opencode-go@default` | Seventeen native Chat projections match the baseline; historical absent IDs are not removed. |
| `opencode-go@messages` | Five native Messages projections match; translated capacities and omitted-output defaults remain conservative. |
| `opencode-go@responses` | Five native Responses projections match; Gemini generate-content evidence does not certify a translated protocol. |
| `kilocode@default` | All five auto records are unchanged; aggregate non-auto changes do not widen static eligibility. |
| `together@default` | Five retrieved model bodies unchanged; Dedicated eligibility is not Serverless, and failed documentation requests are not EOS evidence. |
| `fireworks@default` | All 329 index IDs and selected capacity/eligibility fields unchanged; Serverless retirement is not on-demand EOS. |

All thirty registered endpoints have been rechecked without a new static
route or field patch. The second group independently compared 168 frozen
routes, including 27 native Go projections and 57 conservatively translated
current-ID routes. The [Go listing](https://opencode.ai/inference/go/v1/models)
has the same 28 IDs and differs only in `created`; this is not a new native
capacity change.

The [Kilo listing](https://api.kilo.ai/api/gateway/models) decreases from
388 to 384 records, omitting the same four Poolside IDs as OpenRouter.
Other non-auto records change, but none of the five registered auto records
does. In particular, Kilo's M2.5 `top_provider` context/output change is not
an OpenRouter model-level context reduction or evidence for another
provider's native endpoint.

Seventeen of the second group's 82 public-source requests failed, including
Mistral connection resets, Together documentation 403s, and guessed model
paths returning 404. No exact Mistral Small 3.5 wire ID, integer capacity,
or effort contract was established; existing candidate gates remain closed.
Failure or an empty search result is not proof of model absence/retirement.
Historical Step exact-limit/default, MiniMax Preview, BytePlus eligibility,
and Fireworks image/context/router gaps remain unresolved.

Final local verification passed: 315 tests passed and one was ignored across
the `models_dev` CI filter, catalog/discovery unit tests and context-budget
integration test. Formatting, warning-free locked all-targets checking,
artifact/supplement validation and the 656-route field gate passed; frozen
generated JSON hashes remained unchanged. Independent review of the frozen
generated delta found no unresolved confirmed P1/P2; the remaining endpoint
evidence adds documentation only, not a newly admitted model.

## 2026-10-31 incremental review

This cycle starts from main `2563c0e5`; public evidence was sampled on
October 30 UTC (October 31 in Beijing). The frozen upstream SHA-256 is
`490b395ef18abff5b3fadfeffef6604ffbc79e1523d111eb0710335c63bc59e3`.
Initial refresh/validation passed; the field gate correctly rejected one
changed Mistral alias and one unreviewed candidate. Generated output is not
automatic endpoint approval. Final post-change verification is separate.

### Confirmed changes and unresolved evidence

- The official [Go listing](https://opencode.ai/inference/go/v1/models) still
  has 28 IDs but now publishes native `api`, `base_url`, limits, modalities
  and reasoning metadata. Of 27 registered native matches, 22 have field
  differences, including 20 exact effort enums. K3.1 Chat confirms context
  **1,048,576**, output ceiling **131,072**, image input and reasoning;
  Iceman Chat confirms **262,144 / 131,072** and reasoning; M3 Messages
  confirms its previously unknown **131,072** ceiling. None establishes an
  omitted-request output default. Preserve existing output defaults/runtime
  policy and preferred routes. Discovery must match the native protocol
  and registered host exactly; translated/missing metadata stays unknown.
  Explicit Go route resolution also rejects the whole discovery record
  when its native endpoint differs, before selecting fields or evidence;
  a missing endpoint equals `default`. Model-only preferred resolution,
  other providers and explicit overrides retain their existing behavior.
  Real decoded Chat/Messages/Responses payloads cover native metadata,
  complete translated-policy equality against no discovery, default
  endpoint normalization and override precedence.
  Gemini's native `generate-content` remains unregistered. Cache prices do
  not prove an explicit `cache_control` request parameter.
- Mistral's existing `mistral-large-4` alias now has independently documented
  `low/medium/high` efforts. Defer the new exact `mistral-large-4-0-8` on
  both new and retained supplement paths until exact-ID/capacity review;
  retain its raw artifact and all reviewed peers. The earlier DeepSeek
  candidate now documents image input, but unresolved endpoint limits and
  efforts still prevent admission. See the [field evidence](metadata-evidence.md#incremental-review-2026-10-31).
- Step's [router integration](https://platform.stepfun.com/docs/zh/step-plan/integrations/reasoning-api.md)
  now names Step5 Preview / Step3.7, replacing DeepSeek V4 Pro / Step3.7.
  Both [Chat](https://platform.stepfun.com/docs/zh/api-reference/chat/chat-completion-create.md)
  and [Messages](https://platform.stepfun.com/docs/zh/api-reference/chat/messages-create.md)
  now say **64K**, superseding the earlier 250K evidence. The static limits
  were already unknown: do not invent a 250,000 field to fix or guess
  65,536 versus 64,000. No inherited vision/effort, `web_search` or new
  Messages registration.
- BytePlus's [quick start](https://docs.byteplus.com/en/docs/modelark/coding-plan-personal-get-started)
  and [OpenCode integration](https://docs.byteplus.com/en/docs/modelark/coding-plan-personal-ai-opencode)
  now explicitly confirm `dola-seed-2.0-pro/lite/code`, resolving three of
  six literal-ID gaps. Three older gaps remain. Client configuration is not
  an independent service-schema guarantee of image support or hard/default
  limits: preserve conservative fields. The [support table](https://docs.byteplus.com/en/docs/modelark/coding-plan-personal-plan-overview)
  removed four older names, superseding the prior “all 13 still listed”
  evidence. Its [retirement date](https://docs.byteplus.com/en/docs/modelark/coding-plan-personal-model-deprecation)
  still lacks a year and resolved account/wire-ID scope. Absence alone does
  not authorize deletion.

### Independently rechecked endpoint matrix

Unchanged historical fields are preserved, not newly certified. Earlier
dated entries remain historical; this section supersedes conflicting prose.

| Registered endpoint | Result and preserved boundary |
| --- | --- |
| `dashscope@default` | Messages unchanged; no new explicit-cache/integer-limit evidence. |
| `dashscope@token-plan` | Personal/team pages semantically unchanged; quotas/custom URLs are not limits. |
| `dashscope@coding-plan` | Domestic contract unchanged; no ordinary/Token Plan eligibility copied. |
| `dashscope@coding-plan-intl` | Independent international six-model contract unchanged. |
| `volcengine@default` | New concurrency/TPM quotas are not context/output; K3.1 default conflict remains. |
| `volcengine@coding` | M3 final stop remains November 2, 2026, 14:00 Beijing time, still future. |
| `volcengine@plan` | Independently unchanged; unknown K3.1 plan limits and future M3 boundary retained. |
| `tencent-tokenhub@default` | Chat matrix/schema unchanged; endpoint-specific fields retained. |
| `tencent-tokenhub@messages` | Independent schema unchanged; no Chat defaults/cache semantics copied. |
| `tencent-tokenhub@responses` | Independent schema unchanged; own allowlist retained. |
| `qianfan@default` | Six retirements already merged; experimental ERNIE not newly retired. |
| `bigmodel@default` | Domestic Messages/model/key pages semantically unchanged. |
| `zai@default` | International DevPack/key contract semantically unchanged; no domestic inference. |
| `xiaomi@default` | Responses/model/parameter/retirement pages unchanged; historical IDs retained. |
| `xiaomi@token-plan` | Independent plan unchanged; no ordinary/custom/region eligibility copied. |
| `minimax@default` | Existing international users retain old-model access until November 18; recommendation is not default. |
| `minimax-cn@default` | Chinese schema independently unchanged; no international eligibility copied. |
| `minimax@m-plan` | Flash/Preview forwarding unchanged; ordinary retirement is not plan retirement. |
| `minimax-cn@m-plan` | Chinese plan unchanged; Preview exact output remains unknown. |
| `moonshot@default` | October 31 restricts new users, not existing-user EOS; K3 policy unchanged. |
| `byteplus@default` | Zero static routes retained; November 11 is future; Coding evidence does not apply. |
| `byteplus@coding` | Three Dola ID gaps resolved; older removal/date/qualification gaps remain. |
| `stepfun@default` | Cards/retirement table unchanged; no plan-router limits copied. |
| `stepfun@plan` | Router backend/output prose changed as above; exact integers still unknown. |
| `opencode-go@default` | 17 native Chat records match; only native fields upgraded, absent historical IDs retained. |
| `opencode-go@messages` | Five native matches; M3 ceiling/three effort enums confirmed, no translated upgrades. |
| `opencode-go@responses` | Five native matches with effort enums; Gemini's different API does not apply. |
| `kilocode@default` | Five auto selectors unchanged; listing 387→388/eight non-auto differences do not expand admission. |
| `together@default` | Available cards unchanged; dedicated M2.7 not serverless; fetch failure is not retirement. |
| `fireworks@default` | 329 selected listing contracts unchanged; Qwen Max exact context remains unresolved. |

Codex's immutable 12-slug catalog is unchanged. DeepSeek's Flash image
support is already implemented. Five OpenRouter audit deltas match its
public listing; other raw changes do not prove special-endpoint eligibility
or retirement. No live session, paid inference, credentials, deployment or
user configuration was changed.

### Final verification

Frozen-file checks passed before and after the final serial gates. The
656-route field audit confirms no route additions/removals: only 22 Go
native routes and the existing Mistral alias change effective fields.
All other effective fields, default/preferred mappings, 55 supplemental
models and 16 explicit supplemental routes retain their reviewed contracts.

- Pinned refresh, `models-dev validate`, fresh `coverage --json`, the
  independent expected-field comparison and `coverage --check` passed.
- `cargo test --locked --lib model_catalog::`: 177 passed, 1 ignored.
- `cargo test --locked --lib model_discovery::`: 35 passed.
- `cargo test --locked --lib config::tests::`: 155 passed.
- `cargo test --locked models_dev`: nonempty targets passed with
  71 / 1 / 11 / 1 tests; filters overlap the library runs above.
- `cargo fmt --all -- --check`, `RUSTFLAGS="-D warnings" cargo check
  --all-targets --locked` and `git diff --check` passed.

Independent read-only review found no unresolved P1/P2 findings and verified
the Go cross-protocol regression red-to-green, default-endpoint compatibility,
precise Mistral admission gate and frozen artifact boundaries. This is local
verification, not live account/session or paid inference acceptance.

## 2026-10-30 incremental review

This cycle starts from main `330d105b`. Public evidence was sampled on
October 29 UTC (October 30 in Beijing). The frozen upstream revision is
`94aeb98e4f87dfa5df3cdfdee97b54647e697cc40564693badeae1a8c876075c`.
The initial refresh, validation and 662-route metadata gate passed. The
55 supplement models and 16 explicitly reviewed non-default routes did not
change. Final post-change verification is recorded below.

### Confirmed endpoint changes

- Qianfan's independent [retirement table](https://cloud.baidu.com/doc/qianfan/s/zmh4stou3)
  explicitly ends V1 and V2 access, including the registered V2 Chat URL.
  Exact `ernie-5.0`, `ernie-5.0-thinking-latest` and
  `ernie-5.0-thinking-preview` retired on **2026-10-29**; `ernie-x1.1`,
  `deepseek-v3.2` and `deepseek-v3.2-think` retired on **2026-09-29**.
  Both dates have passed in the service's Beijing timezone. Remove only
  those six IDs. `ernie-5.0-thinking-exp` is not explicitly named: preserve
  it without claiming new eligibility. Qianfan has no upstream mapping or
  supplement admission; keep that existing exclusion and test that previous
  supplement entries cannot revive these IDs. Removing the retired leading
  entries naturally selects the existing `deepseek-v4.1-flash-1017` under
  the unchanged default-candidate gate, not a user-config edit. `ernie-5.1`
  remains registered but has neither confirmed context nor candidate
  capabilities; do not invent either to force its selection.
- Volcengine's [ordinary model list](https://ark.volcengine.com/region:cn-beijing/docs/model-list.md)
  now agrees with the [K3.1 model card](https://ark.volcengine.com/models/kimi-k3-1-pro.md)
  on the maximum output. Add **1,048,576** only to
  `volcengine@default/kimi-k3-1-pro`. The model list still states a 4k
  default while the card states 131,072: leave the output default unknown.
  Keep the existing exact context, vision and native low/high/max efforts.
  Coding/Agent Plan pages use abbreviated 1024k output figures, not
  independently confirmed exact integers; do not copy the ordinary ceiling
  into `kimi-k3.1-pro` subscription routes.

### Preserved boundaries

Native DeepSeek's [Responses reference](https://api-docs.deepseek.com/guides/responses_api/)
confirms Flash `input_image` support. The registration and regression already
cover it; this is not a new implementation change. Preserve the reviewed
1,000,000 / 384,000 native ceilings and protocol-specific effort support.
The official Codex model metadata is byte-identical to the preceding cycle;
no login route or limit is inferred from generic OpenAI availability.
Mistral's single `deepseek-v4-1-flash-1017` candidate remains gated pending
endpoint-specific exact limit and effort evidence.

The four changed OpenRouter artifact records match the separately sampled
public listing: DeepSeek V3.1 output 147,456; V4 Pro output 393,216; V4.1 Flash
output 943,718; Nemotron 3 Super context 1,048,576 / output 262,144. These are
audit projections, not automatic builtin updates or proof of an output
default. The artifact also drops Solar Pro 3 and Venice Inkling; upstream
membership changes do not establish native retirement or remove static
routes. Artifact aliases, routes and preferred mappings are unchanged.

### Second endpoint group

Independently checked all 15 registered endpoints: MiniMax international
and China ordinary/M Plan, international Moonshot, BytePlus ordinary/Coding,
StepFun ordinary/Plan, all three Go protocols, Kilo, Together and Fireworks.
The ordinary BytePlus endpoint still has no static routes. No new
implementable route deletion or exact capacity change was confirmed.

- Go's [public listing](https://opencode.ai/inference/go/v1/models) fell
  from 30 to 28 IDs; `mimo-v2.5` and `mimo-v2.5-pro` disappeared while the
  [subscription documentation](https://opencode.ai/v2/docs/console/go/)
  still lists them. All 28 current IDs are covered by each protocol.
  Static Chat/Messages/Responses counts remain 38/34/30 (42 unique IDs);
  listing absences are 10/6/2 respectively, or 14 unique historical IDs
  across the protocols. Absence and conflicting sources do not prove EOS.
- Fireworks' [Qwen3.8-specific Chat section](https://docs.fireworks.ai/api-reference/post-chatcompletions.md)
  confirms the two models' effort controls. The two model IDs and
  `accounts/fireworks/routers/qwen-max-latest` exist only in raw upstream,
  not in the builtin/effective catalog: no static effort field was fixed.
  The [large model](https://fireworks.ai/models/fireworks/qwen3p8-2p4t-a95b)
  is on-demand-only; [Max](https://fireworks.ai/models/fireworks/qwen3p8-max)
  has public serverless eligibility but lacks an independently confirmed
  exact context limit. Model-specific controls do not certify the router.
- BytePlus's decoded SSR [Coding table](https://docs.byteplus.com/en/docs/modelark/coding-plan-personal-plan-overview)
  includes display-name counterparts of all 13 historical entries; that
  does not newly certify six unresolved exact wire IDs or account access.
  Its [retirement table](https://docs.byteplus.com/en/docs/modelark/coding-plan-personal-model-deprecation)
  has a `09.23` date without a year and conflicts with the support table.
  Preserve that uncertainty rather than guessing a deadline or deleting.
- MiniMax international existing-user access through November 18,
  Moonshot's October 31 new-user restriction and BytePlus's November 11
  ordinary batch are not all-user retirements effective in this cycle.
  Kilo's five exact fields, Together's serverless/dedicated boundary and
  StepFun's independent Plan router retain their previous reviewed values.

### Final verification

- Regenerated the builtin snapshot, reran the pinned refresh and validation,
  and verified snapshot/source consistency.
- The 656-route metadata gate passes. Exact review permits only six Qianfan
  retirements and the ordinary K3.1 output ceiling; the other 655 surviving
  field projections, all supplement entries and other preferred mappings
  are unchanged. Qianfan's existing eligible Flash route is the sole
  preferred-model/route replacement.
- Final locked tests pass: catalog 193 passed / 1 ignored; adapter 11,
  coverage 11, reviewed capacity 1, route cache 17 and Responses 77 passed
  (310 passed / 1 ignored total). Two stale Qianfan test assertions were
  corrected without changing the frozen catalog or field-review artifacts.
- `cargo fmt --all -- --check`, warning-free locked all-targets checking
  (`RUSTFLAGS="-D warnings" cargo check --all-targets --locked`) and
  `git diff --check` pass.
- Independent final review found no unresolved confirmed P1/P2 defects.
  Offline verification does not certify live account, region, subscription
  or session eligibility; no paid inference or deployment was performed.

## 2026-10-29 incremental review

This cycle starts from main `20f5e26c`. Public evidence was sampled on
October 28 UTC (October 29 in Beijing). The frozen upstream revision is
`4adab25c2649c5b5dcc43e983d4891125163d558cbbc5db00664facf5629bdc3`.
The generic artifact has three additions, twelve removals, and eleven changed
records. Artifact membership is not endpoint eligibility or native retirement.
In particular, OpenRouter's removed `gpt-5.2-chat` still appears in its public
listing; preserve that distinction.

The new `mistral/deepseek-v4-1-flash-1017` draft is not admitted this cycle.
Its [official native model page](https://docs.mistral.ai/models/deepseek-v4-flash-1017)
confirms the precise API ID, text and function calling, but does not resolve
the exact upstream limits or effort enum. Keep it as a snapshot/artifact
candidate with `endpoint_review_required`, including if an unreviewed local
refresh had already drafted it. Preserve all 55 baseline supplement models
and existing Mistral routes; no unsupported or retirement claim is made.

### Affirmative endpoint retirement evidence

- Volcengine's separate [Coding Plan notice](https://ark.volcengine.com/region:cn-beijing/docs/coding-plan-personal-model-deprecation.md)
  and [Agent Plan notice](https://ark.volcengine.com/region:cn-beijing/docs/agent-plan-personal-model-deprecation-announcement.md)
  ended exact `kimi-k2.7-code` service on **2026-10-28 14:00 UTC+8**.
  Remove only `volcengine@coding/kimi-k2.7-code` and
  `volcengine@plan/kimi-k2.7-code`, including their retained-supplement path.
  Ordinary API and other providers are independent. Preserve `kimi-latest`:
  its documented old target is stale, not affirmative alias retirement.
  `minimax-m3` has not reached its November 2 final cutoff.
- Fireworks' [K2.6](https://fireworks.ai/models/fireworks/kimi-k2p6),
  [K2.7 Code](https://fireworks.ai/models/fireworks/kimi-k2p7-code), and
  [GLM 5.2](https://fireworks.ai/models/fireworks/glm-5p2) cards explicitly
  ended **serverless only** on **2026-09-25**; on-demand continues.
  The affected public IDs are `accounts/fireworks/models/kimi-k2p6`,
  `accounts/fireworks/models/kimi-k2p7-code`, and
  `accounts/fireworks/models/glm-5p2` at `fireworks@default`.
  Do not infer native Moonshot/GLM retirement, revoke user deployment IDs,
  or copy these models' capacities onto custom deployments.
  The retired K2.6 ID was also the built-in provider preference. Prefer the
  existing MiniMax M3 entry, whose current official index explicitly supports
  serverless, rather than falling through to a deployment-only model.
  M3 metadata is unchanged; this is a built-in fallback change, not a rewrite
  of user defaults or account configuration.

### Independent registered-endpoint rechecks

The two evidence groups cover 30 registered endpoints, including
`byteplus@default` with zero static effective routes. The following are
preservation decisions, not guarantees for every account or region.

| Endpoints | Current evidence and retained boundary |
| --- | --- |
| `dashscope@default`, `@token-plan`, `@coding-plan`, `@coding-plan-intl` | Separate Messages and domestic/international plan documents reviewed. No new confirmed field changes. Historical list omissions do not retire routes; quotas are not token capacities. |
| `volcengine@default`, `@coding`, `@plan` | Exact subscription retirement above. Ordinary API EOS filtering and K3.1 `low/high/max` remain; API/plan IDs and capacity conflicts stay separate. |
| `tencent-tokenhub@default`, `@messages`, `@responses` | Each protocol's current schema and eligibility reviewed independently; existing output, reasoning, vision and cache boundaries retained. |
| `qianfan@default` | Current model/schema evidence preserves existing precise IDs; output-limit conflicts remain unresolved, not enlarged. |
| `bigmodel@default`, `zai@default` | Domestic and international Messages/DevPack evidence independently checked; GLM 5.3 text versus Flash vision, separate keys, and unknown limits retained. No new plan endpoint inferred. |
| `xiaomi@default`, `@token-plan` | Current Responses and plan evidence reviewed separately. Existing multimodal/output facts remain; historical ultraspeed plan eligibility is not recertified or inferred from ordinary API. |
| `minimax@default`, `minimax-cn@default`, `minimax@m-plan`, `minimax-cn@m-plan` | Four independent Messages/plan boundaries. International M2.5/M2.7 existing-user access lasts to November 18; plan forwarding aliases are not native-service retirement. Recommended output is not a service default. |
| `moonshot@default` | International K3/K3.1 facts unchanged. K2 new-user restriction on October 31 is not immediate retirement for existing users; planned end-of-December retirement has no precise cutoff yet. |
| `byteplus@default`, `@coding` | Ordinary Singapore API and plan checked separately. Thirteen historical plan routes retained, but current public docs defer to the console/region and do not recertify all thirteen IDs. Missing public IDs are not affirmative EOS. |
| `stepfun@default`, `@plan` | Existing four models and plan router retained. Router text-only limits and unknown exact capacities stay isolated; no new Messages registration inferred. |
| `opencode-go@default`, `@messages`, `@responses` | Current public discovery lists 30 IDs, all already covered. Eight historical IDs missing from discovery are not proven retired. Preserve prior translated routes, native preferred routes, conservative capabilities, and session-header requirements. No real session tested. |
| `kilocode@default` | All five exact static context/output-ceiling/image facts match the public gateway JSON; output request parameters do not establish service defaults. |
| `together@default` | Existing M3 reasoning correction retained. Dedicated deployment specifications are not serverless capacities; the alternate example hostname does not retire the registered host. |
| `fireworks@default` | The three dated serverless retirements above are affirmative. Other index/card deployment flags, Qwen availability and M3 vision remain unresolved; absence or a contradictory flag is not a provider-wide ban. Rune does not generate text and is not an agent-turn addition. |

The current [Go public listing](https://opencode.ai/inference/go/v1/models)
omits eight retained IDs: `cat-jam-free`, `deepseek-v4-flash`, `glm-5.1`,
`kimi-k2.6`, `longcat-2.5-preview-free`, `minimax-m3.1-flash-free`,
`space-bunny`, and `step-5-preview-free`. All 30 currently listed IDs already
have the reviewed protocol coverage. Zen's separate October 26 retirement
notice is not evidence to remove a Go route.

BytePlus's current [plan overview](https://docs.byteplus.com/en/docs/modelark/coding-plan-personal-plan-overview)
does not independently recertify six historical exact IDs:
`bytedance-seed-code`, `dola-seed-2.0-code`, `dola-seed-2.0-lite`,
`dola-seed-2.0-pro`, `glm-5.1`, and `kimi-k2.5`. Keep these as explicit
evidence gaps, not newly certified routes or proven retirements. Do not
borrow ordinary API or mainland China capacities.

Codex's pinned catalog remains byte-identical to the previous cycle
(`126a0ee92ed2c5e73cd8a8f7e37563e8527552d7`); do not add new API-to-Codex
routes without endpoint evidence. DeepSeek Pricing/Responses preserve the
old-name forwarding boundary, reviewed Responses ceilings and native-unit
isolation. The separate [coverage-enumeration issue #3788](https://github.com/holon-run/holon/issues/3788)
remains unresolved: a field-gate pass must not be described as proof that all
compatible routes are enumerated.

Final review removed only the five retired routes from the metadata baseline.
All 661 surviving raw/effective/provenance/status projections remain unchanged,
as do the 55 supplement models and their 16 explicit routes. Other provider
defaults and surviving model preferences are unchanged; Fireworks alone moves
its built-in preference from retired K2.6 to the existing MiniMax M3 entry.

Local verification passed: pinned refresh, catalog validation, 661-route
coverage gate, retirement and cross-endpoint regressions, and the exact Mistral
new/retained/peer admission tests. The final serial run passed 173 catalog
tests (one ignored), 33 discovery tests, 19 models.dev integration tests,
17 route-cache tests and 54 Responses tests, followed by formatting,
warning-free `cargo check --locked --all-targets`, and `git diff --check`.
The exact reasoning-contract regression also passed: the replacement Coding
and Plan K3.1 Pro routes preserve route-existence, reasoning and empty-effort
assertions; M3 retains its reviewed low/medium/high effort enum.

Independent frozen-artifact review and the subsequent test-only recheck found
no confirmed P1/P2 blockers. No live account/session or paid-inference
acceptance was performed. These local gates do not resolve the compatible-route
enumeration gap tracked in #3788.

## 2026-10-28 incremental review

This cycle starts from main `6a848009`; public endpoint evidence was checked
on October 27 at 20:36–20:43 UTC (October 28 in Beijing).
Refresh uses upstream revision
`0bc5ae4e21918c0396a4885bd6b427e7a5af4c60eddf65795fc05ad0f2f8f7bb`.
The artifact has three additions, two removals, and nine changed records;
the supplement's 55 models and explicit route associations are unchanged.
The eleven added/changed OpenRouter records match its independently fetched
[public listing](https://openrouter.ai/api/v1/models); the two removed records
are absent there, not proven retired on their native providers.

### Confirmed endpoint changes

- [OpenAI's Codex catalog](https://github.com/openai/codex/blob/126a0ee92ed2c5e73cd8a8f7e37563e8527552d7/codex-rs/models-manager/models.json)
  now includes `gpt-6.1-terra`. Its default context is 500,000, distinct
  from the API's 1,050,000 and optional Codex maximum 872,000.
  Explicit admission must preserve the future-model review gate, existing
  preferred model, unknown output capacities, and independent runtime budget.
  Text/image input, parallel tools, shell execution, and six effort levels
  are confirmed; image generation is not inferred.
- [Go's model table](https://opencode.ai/v2/docs/console/go/) describes
  native formats, not exclusive access. Its
  [harness guide](https://opencode.ai/v2/docs/console/harnesses/) confirms
  translation across all three existing APIs for current text models.
  Review all 30 exact table IDs, including `gemini-4-argon`, in both the
  static catalog and discovery. Preserve native preferred routes and metadata;
  new translated routes require conservative field narrowing, not native
  capability or capacity inheritance. Historical names are not renamed,
  retired, or automatically expanded. Stable `x-opencode-session` is an
  integration prerequisite, not a newly verified transport implementation.

### Implemented metadata and preservation checks

The regenerated builtin snapshot adds two models and 62 routes: one explicit
Codex admission and 61 Go routes, completing 30 current IDs across the three
registered protocols. The 60 non-preferred Go routes explicitly clear nullable
capacities and verbosity, disable unconfirmed capabilities and cache controls,
and retain empty effort options. Gemini's preferred text fallback is also
conservative because its native Google protocol is not registered.

All 384 previous builtin models, 533 routes, 170 aliases, 43 provider defaults,
and 384 per-model preferred routes are unchanged. The offline field review adds
62 records to the baseline for **666 total**, with all **604 existing field
projections unchanged**. New output capacities remain unknown; the existing
8192-token runtime fallback is policy, not a certified output limit.
Real snapshot generation, Terra admission, 11 Go-related regressions and
snapshot consistency passed. Final serial verification completed on October 27
at 21:16 UTC: pinned refresh, `models-dev validate`, and the 666-record
`models-dev coverage --check` passed; catalog tests passed 171 with one ignored,
discovery 33, models.dev integration 19, route cache 17, and Responses 53.
`cargo fmt --all -- --check`, warning-free `cargo check --locked --all-targets`,
and `git diff --check` passed. Independent review found no confirmed P1/P2
blockers and separately checked all 62 additions and unchanged baseline objects.
These local gates do not establish live Go session or paid-inference acceptance.

### Independent endpoint rechecks

The source links below refer to the same independently fetched endpoint
documents as the preceding cycle unless a new conflict is noted.

| Registered endpoints | This cycle's result and preserved boundary |
| --- | --- |
| `dashscope@default` | Messages matrix unchanged; 46 existing exact IDs covered, with model-specific capability exceptions. |
| `dashscope@token-plan` | Personal/team documentation unchanged; six historically unconfirmed routes are not newly certified. |
| `dashscope@coding-plan`, `@coding-plan-intl` | Domestic/international tables independently unchanged; no cross-plan eligibility inference. |
| `bigmodel@default`, `zai@default` | China and international model/key/cache sources independently unchanged; moved documentation is not endpoint retirement. |
| `minimax@default`, `minimax-cn@default` | Separate regional schemas unchanged; implicit cache is not explicit control, recommended output is not default capacity. Existing native M2.5/M2.7 remain until November 18. |
| `minimax@m-plan`, `minimax-cn@m-plan` | Independent plan tables unchanged; Preview/old plan names forward to Flash, without borrowing native retirement or regional quotas. |
| `volcengine@default` | Native matrix and EOS unchanged. New K3.1 thinking/sampling conflicts are documented in the [capacity evidence](metadata-evidence.md); retain `low/high/max` and unknown output capacities. |
| `volcengine@coding`, `@plan` | Independently unchanged. K2.7 Code EOS is **October 28 at 14:00 UTC+8**, later than this 04:30 review; retain it now. M3 remains until November 2 at 14:00 UTC+8. |
| `tencent-tokenhub@default`, `@messages`, `@responses` | Protocol matrix and three schemas unchanged; Chat's reviewed fields do not migrate to the other protocols. |
| `qianfan@default` | Model list/Chat schema unchanged; preserve conflicting capacities and historical IDs without affirmative retirement evidence. |
| `moonshot@default` | International model/Chat/pricing/cache text unchanged. October 31 restricts new K2 users; full retirement remains planned for end of December, with no exact cutoff invented. |
| `byteplus@coding` | Independently unchanged; retain 13 names and Singapore subscription boundary without borrowing ordinary API limits. |
| `stepfun@default`, `@plan` | Separate model/EOS/plan documents unchanged; keep five plan IDs, router restrictions, and non-integer capacity gaps. |
| `opencode-go@default`, `@messages`, `@responses` | Confirmed translated-access change above; current table is 30 IDs, public discovery 38, and absence of historical names is not retirement. |
| `kilocode@default` | Five `kilo-auto` objects unchanged. Two new gateway discovery IDs are already parseable; OpenRouter records do not imply Kilo static admission. |
| `together@default` | Six model cards unchanged; `.ai` examples do not retire registered `.xyz`, and Dedicated limits do not overwrite serverless fields. |
| `fireworks@default` | Relevant model cards/cache guide unchanged. Rune's current card says it returns probabilities rather than generated text, so do not add it as an agent-turn model despite index marketing changes. |
| `openrouter@default` Auto | Auto metadata unchanged; routing cost tiers and underlying model capacities are not guaranteed Auto effort levels or limits. |
| DeepSeek native endpoints | Pricing and Responses documentation rechecked; no new qualifications or exact integer capacities established by shorthand. |

This is public metadata review, not live account, inference, or session
acceptance. No credentials, paid probes, deployment, or persistent user
configuration changes are part of this cycle.

## 2026-10-27 incremental review

This cycle starts from main `95236be5`. Independent endpoint checks were made
on 2026-10-26 at 21:22–21:33 UTC (October 27 in Beijing), in addition to the
ordinary API refresh. No credentials, paid inference, deployment, or account
availability checks were used.

### Ordinary API changes and endpoint admission

- The refreshed upstream revision is
  `075da82620b738f6da30c52e4e2cb4ff19a054dcaef9018519c233a71bc5f3f8`.
  The artifact has eight additions, six removals, and four changed records.
  Changed OpenRouter output limits match the separately saved public model
  listing; aggregator data does not grant native or subscription access.
- The [Terra API model card](https://developers.openai.com/api/docs/models/gpt-6.1-terra)
  confirms context 1,050,000, output ceiling 128,000, text/image input, and six
  reasoning levels. Tool calling requires Responses, already used by
  `openai@default`. The public [Codex model metadata](https://learn.chatgpt.com/docs/models)
  does not list Terra. New OpenAI-to-Codex aliases now require endpoint review,
  while previously reviewed aliases remain admitted subject to existing
  retirement/modality filters. Missing Codex evidence is not retirement.
- DeepSeek's [pricing](https://api-docs.deepseek.com/quick_start/pricing/) and
  [Responses guide](https://api-docs.deepseek.com/guides/responses_api/) do not
  establish new subscription qualifications or integer limits this cycle.

### Volcengine ordinary Responses

The [native retirement notice](https://ark.volcengine.com/region:cn-beijing/docs/model-deprecation-notice.md)
establishes these already effective EOS dates, all at 14:00 UTC+8:

| Exact ordinary API ID | EOS date |
| --- | --- |
| `deepseek-v3-2-251201` | 2026-07-30 (batch-specific exception) |
| `doubao-seed-1-8-251228` | 2026-09-21 |
| `doubao-seed-1-6-251015` | 2026-09-21 |
| `doubao-seed-1-6-flash-250828` | 2026-09-21 |
| `doubao-seed-1-6-vision-250815` | 2026-09-21 |
| `doubao-seed-2-0-lite-260215` | 2026-10-22 (batch-specific exception) |
| `doubao-seed-2-0-mini-260215` | 2026-10-22 (batch-specific exception) |

Remove ordinary registrations where present and prevent supplement refresh
from resurrecting these default API routes. This is not a global `ModelRef`
ban: independently registered coding/plan and hosted offerings remain.
EOS may automatically migrate an old access point rather than make every
request fail. Pro/code-preview `260215` do not reach EOS until November 24.
Removing the retired Seed 1.8 ordinary default necessarily changes only that
provider's default candidate; new registrations must not reorder other defaults.

The [native model list](https://ark.volcengine.com/region:cn-beijing/docs/model-list.md),
[Responses thinking matrix](https://ark.volcengine.com/region:cn-beijing/docs/responses-api-deep-thinking.md),
and [Responses schema](https://ark.volcengine.com/region:cn-beijing/docs/create-model-responses-api.md)
confirm five missing exact Responses IDs:
`doubao-seed-2-1-pro-260915`, `doubao-seed-2-1-lite-260915`,
`deepseek-v4-1-flash-261017`, `deepseek-v4-1-flash-260910`, and
`deepseek-v4-1-flash-economy-261017`. They support reasoning and image input.
Use real effort levels, not compatibility aliases: Seed `minimal/low/medium/high`,
DeepSeek `none/low/high/max`. Capacity expressions such as `1024k`, `384k`,
and `128k` do not establish new exact integers.

The [native K3.1 card](https://ark.volcengine.com/models/kimi-k3-1-pro.md)
separately confirms the direct API ID `kimi-k3-1-pro`, distinct from the
dotted subscription name and the dated internal response ID. Responses,
image input, always-on reasoning, `low/high/max`, and context 1,048,576 are
confirmed. Its exact output integers conflict with the overview; output
default/ceiling remain unknown. Native implicit caching or Responses
`caching`/`previous_response_id` does not imply Anthropic `cache_control`.

### Registered endpoint rechecks

Each endpoint below was checked independently; grouped rows do not imply
shared credentials, regions, protocols, capacities, or model entitlements.

| Registered endpoints | Evidence and retained boundary |
| --- | --- |
| `dashscope@default` | [Messages matrix](https://help.aliyun.com/zh/model-studio/anthropic-api-messages): all 46 listed exact IDs covered; existing host remains supported. Model-specific effort/cache exceptions remain. |
| `dashscope@token-plan` | [Personal](https://help.aliyun.com/zh/model-studio/token-plan-personal-overview), [team](https://help.aliyun.com/zh/model-studio/token-plan-team-overview), and [team quickstart](https://help.aliyun.com/zh/model-studio/token-plan-team-quickstart) unchanged; team shared Beijing hosts are published, but deployment/account details remain independent. Six historically unconfirmed routes are not newly certified. |
| `dashscope@coding-plan`, `@coding-plan-intl` | [Domestic](https://help.aliyun.com/zh/model-studio/coding-plan) and [international](https://www.alibabacloud.com/help/en/model-studio/coding-plan) tables independently unchanged; historical absence is not retirement. |
| `volcengine@coding`, `@plan` | [Coding](https://ark.volcengine.com/region:cn-beijing/docs/coding-plan-personal-plan-overview.md) and [Agent](https://ark.volcengine.com/region:cn-beijing/docs/agent-plan-personal-plan-overview.md) unchanged. Their independent notices retain K2.7 Code until October 28 14:00 UTC+8 and M3 until November 2 14:00 UTC+8. The October 25 K3 discount expiry is not retirement. |
| `tencent-tokenhub@default`, `@messages`, `@responses` | [Protocol matrix](https://cloud.tencent.com/document/product/1823/130079) and three schemas unchanged; yesterday's exact Chat capacity/reasoning/vision repairs do not extend to other protocols. Guangzhou/Singapore keys remain distinct. |
| `qianfan@default` | [Models](https://cloud.baidu.com/doc/qianfan/s/rmh4stp0j) and [Chat schema](https://cloud.baidu.com/doc/qianfan-api/s/3m7of64lb) unchanged; yesterday's 15 additions and capacity-conflict cleanup remain. Absence is not ERNIE X1.1/DS V3.2 retirement. |
| `bigmodel@default`, `zai@default` | [China latest models](https://docs.bigmodel.cn/cn/coding-plan/latest-model.md) and [international DevPack](https://docs.z.ai/devpack/latest-model.md), key and model documents independently checked; no new Messages/plan ID confirmed. |
| `minimax@default`, `minimax-cn@default` | Independent [international](https://platform.minimax.io/docs/api-reference/text-chat-anthropic.md) and [China](https://platform.minimax.cn/docs/api-reference/text-chat-anthropic.md) schemas retain M3/M3.1 limits and distinct effort support. Recommended output is not a server default. Implicit cache exists despite unsupported explicit `cache_control`. M2.5/M2.7 remain available to existing native API users until November 18, not immediately retired. |
| `minimax@m-plan`, `minimax-cn@m-plan` | Independent [international](https://platform.minimax.io/docs/m-plan/intro.md) and [China](https://platform.minimax.cn/docs/m-plan/intro.md) tables retain M3.1 Flash qualifications and unknown Preview limits; old M2.5/M2.7 plan names forward to M3.1 rather than follow native retirement. |
| `moonshot@default` | [Models](https://platform.kimi.ai/docs/models.md), [Chat](https://platform.kimi.ai/docs/api/chat.md), and [pricing](https://platform.kimi.ai/docs/pricing/chat.md) unchanged. K2 new-user restriction starts October 31; full retirement is planned for **end of December 2026**, not November. Kimi Code remains a separate unregistered product. |
| `byteplus@coding` | [Quickstart](https://docs.byteplus.com/en/docs/modelark/coding-plan-personal-get-started) and [plan](https://docs.byteplus.com/en/docs/modelark/coding-plan-personal-plan-overview) cover the existing 13 names; SSR content was checked. Ordinary `/api/v3` is separately billed; router capabilities and integer shorthand remain unexpanded. |
| `stepfun@default`, `@plan` | [Models](https://platform.stepfun.com/docs/zh/guides/models/list.md), [retirement](https://platform.stepfun.com/docs/zh/guides/models/deprecations.md), and [plan integration](https://platform.stepfun.com/docs/zh/step-plan/integrations/reasoning-api.md) retain separate five-ID plan access and router restrictions. `INF`/`250K` are not integer defaults/ceilings; unregistered Messages is not added. |
| `opencode-go@default`, `@messages`, `@responses` | [Go protocol table](https://opencode.ai/v2/docs/console/go/) and public discovery unchanged; K3.1/Iceman remain Chat-only. Zen is separate; its delayed DeepSeek retirement publication does not remove Go routes. |
| `kilocode@default` | [Gateway listing](https://api.kilo.ai/api/gateway/models) and [auto model guide](https://kilo.ai/docs/code-with-ai/agents/auto-model) retain the same five exact records. `max_completion_tokens` is not a new server default; reasoning support is not an effort enum. |
| `together@default` | [M3](https://www.together.ai/models/minimax-m3) and other checked cards retain yesterday's repair. Examples now recommend `api.together.ai`, but this is not evidence that the registered `.xyz` host retired. Dedicated M2.7 limits do not overwrite serverless limits; blocked documentation remains an evidence gap. |
| `fireworks@default` | [329-ID index](https://fireworks.ai/models), model cards, and [prompt caching](https://docs.fireworks.ai/guides/prompt-caching.md) retain yesterday's M3 ceiling fix. Service default 2048 does not overwrite the runtime budget; the M3 vision conflict remains unresolved. Prefix caching is not Anthropic control support. |

No new protocol, endpoint, credential, default/fallback configuration, or
production service is enabled by these checks.

### Final field review and local verification

- The reviewed metadata baseline contains 604 routes: one ordinary OpenAI API
  addition, six native Responses additions, three ordinary EOS removals, and
  597 unchanged existing
  raw/effective/evidence projections. The Lite coding/plan raw image-input
  capability remains at its previous value; effective plan capabilities
  are covered separately.
- The artifact (1,087 models), supplement (55 models), mapping audit (zero
  stale mappings), and `models-dev coverage --check --json` pass.
- `cargo test --locked --lib model_catalog`: 186 passed, one ignored.
  The three `models_dev_*` integration targets pass 11, seven, and one tests;
  `route_cache` passes 17 tests and `responses` passes 76.
- `cargo fmt --all -- --check`,
  `RUSTFLAGS="-D warnings" cargo check --locked --all-targets`, and
  `git diff --check` pass. The preceding 17-test Volcengine run also passes;
  new Codex admission and ordinary EOS filtering have failing-before /
  passing-after regression evidence.
- Independent final review of the frozen increment found no confirmed P1/P2
  blockers or outstanding facts blocking its conclusion. It covered Codex
  admission, ordinary EOS versus plan isolation, native Responses wiring,
  and exact preservation of the 597 existing metadata records. Local checks
  and static review do not establish account availability or live supplier
  behavior.

## 2026-10-26 incremental review

This cycle starts from main `31e3ffcd`, including #3746's field-review gate
and independent runtime-budget fallback. Preserve reviewed endpoint limits,
cache defaults, and user overrides; an upstream candidate is not an accepted
runtime field or subscription entitlement.

- Refresh revision:
  `f72eac48dfa8e32794722e77de0c66f2cf6ae79ec2026436cd524394eb41b83a`.
  The artifact contains 1,084 records: three additions, no removals, and
  two changed records. The new IDs are `chutes/Qwen/Qwen3.8-Max-0902`,
  `chutes/deepseek-ai/DeepSeek-V4-Pro-0813`, and
  `openrouter/liquid/lfm-2.5-2.6b`. Chutes capacities remain unknown;
  these `remote_discovered` artifact entries are not newly accepted runtime
  routes. All 54 supplement models and 16 explicit routes retain their
  previous semantics.
- Compared the three added/changed OpenRouter records with this cycle's
  467-entry [public model list](https://openrouter.ai/api/v1/models).
  LFM2.5-2.6B has context 128,000 and output 8,192;
  `meta-llama/llama-3.2-3b-instruct` retains context 131,072 and changes
  output 72,000 → 117,964; `qwen/qwen3.6-27b` retains context 262,144
  and changes output 65,536 → 81,920. Each matches the public
  `top_provider.max_completion_tokens`. This is a changed-record comparison,
  not a full-catalog reconciliation or proof of subscription access.
- Re-fetched [Codex model metadata](https://github.com/openai/codex/blob/main/codex-rs/models-manager/models.json):
  SHA-256 remains
  `943ca7fe1d19ed019054158303f0dbbd80b3bef43b3aa425a71aa7cb3fb52c2b`,
  byte-identical to the previous cycle. The seven listed, non-retired models
  remain covered. Keep the published 272,000 default context separate from
  the optional/account-specific 872,000 maximum. The
  [lifecycle page](https://learn.chatgpt.com/docs/models) still distinguishes
  ChatGPT sign-in retirements from API access.
- Rechecked DeepSeek [pricing](https://api-docs.deepseek.com/quick_start/pricing/)
  and [Responses restrictions](https://api-docs.deepseek.com/guides/responses_api/).
  The existing aliases, published capacities, Flash image support, and
  Pro-only server-search boundary remain unchanged. Preserve #3746's
  distinction between native exact integers and separately reviewed Responses
  ceilings; do not derive endpoint-specific limits or cache policies from
  native API metadata alone.
- The refresh-only stage passed artifact/supplement validation and
  `coverage --check`: all 585 runtime routes retained their protected facts
  and inputs, so that stage did not rewrite `metadata-review.json`.
  Its 148 unknown contexts and 205 unknown output ceilings were existing
  review debt, not newly completed reviews. The subsequent official
  endpoint review found the separate builtin repairs below; their changed
  inputs require a new review and final verification.

### Independently confirmed builtin repairs

- Tencent's [Kimi Chat comparison](https://cloud.tencent.com/document/product/1823/132232)
  gives K3/K3.1's exact output default **131072** and ceiling **1048576**,
  and K2.8/K2.7's default **32768**. Preserve the K2.7 ceiling **262144**.
  The [reasoning guide](https://cloud.tencent.com/document/product/1823/131208),
  [GLM guide](https://cloud.tencent.com/document/product/1823/132061), and
  [DeepSeek guide](https://cloud.tencent.com/document/product/1823/132248)
  also establish exact Chat reasoning/vision flags and effort menus.
  Keep Chat capacities, defaults, and menus off Messages/Responses.
  Because route policies can only narrow intrinsic capabilities, newly
  confirmed model flags require explicit narrowing on other protocols to
  preserve their prior effective behavior. No protocol eligibility changes.
  GLM-5.2 accepts aliases rather than seven distinct reasoning strengths;
  HY3 maps low to high with tools. Contradictory K3/GLM default-effort
  descriptions are not resolved by inventing a default.
- Qianfan's [model table](https://cloud.baidu.com/doc/qianfan/s/rmh4stp0j)
  and [v2 Chat schema](https://cloud.baidu.com/doc/qianfan-api/s/3m7of64lb)
  establish 15 missing same-endpoint IDs: five DeepSeek, two ERNIE thinking,
  four GLM, and four Qwen 3.5. These are confirmed coverage omissions, not
  a claim that all were released today. Only exact published output ceilings
  are accepted; abbreviated contexts and undocumented defaults stay unknown.
  Four old ERNIE context integers contradict the current table and are
  cleared rather than replaced with a guessed unit conversion; ERNIE 5.0
  also gains its documented reasoning capability. Preserve X1.1 and V3.2
  routes: an upcoming retirement or absence from a current table is not
  an already-effective retirement.
- The [Together M3 card](https://www.together.ai/models/minimax-m3)
  confirms request-time thinking on exact serverless `MiniMaxAI/MiniMax-M3`.
  Enable reasoning only; do not invent effort controls or new token limits.
- The [Fireworks M3 card](https://fireworks.ai/models/fireworks/minimax-m3)
  and [official index](https://fireworks.ai/models) jointly support the
  **512000** advisory output ceiling. The absent local default, runtime
  output **8192**, existing image flag, and other Fireworks models remain
  unchanged. See [capacity evidence](metadata-evidence.md) for the distinction
  between output capacity, a service default, and Holon's budget.

### Registered endpoint rechecks and unresolved boundaries

- Independently rechecked DashScope Beijing
  [personal](https://help.aliyun.com/zh/model-studio/token-plan-personal-overview)
  and [team](https://help.aliyun.com/zh/model-studio/token-plan-team-overview)
  eligibility; current confirmed text IDs are covered. The
  [team quickstart](https://help.aliyun.com/zh/model-studio/token-plan-team-quickstart)
  now documents shared Beijing OpenAI/Anthropic hosts, so the older
  console-only wording below must not be read as a current universal claim.
  Actual subscriptions still follow their console/deployment; Singapore
  remains separate and unregistered. The decision-model `systemone`
  request schema is not a natural-language Messages route. Preserve exact
  DeepSeek cache defaults, Qwen caching, and six historical unconfirmed routes.
- Rechecked Volcengine Coding and Agent Plan separately; their already
  accepted K3.1/other IDs remain covered. `doubao-seed-evolving`'s **1024k /
  256k** and economy's **1049k** do not establish new exact integers.
  Do not add Anthropic registrations from a documentation example.
- Rechecked the Tencent [protocol matrix](https://cloud.tencent.com/document/product/1823/130079)
  separately from its Chat field guides: no new eligible model ID.
  Code Plan is not an extra registered TokenHub endpoint. Partial Messages
  caching documentation does not guarantee complete explicit-cache semantics.
- Xiaomi's Responses enum and Token Plan still distinguish the three
  ordinary V2.6 IDs from the two subscription text IDs and region domains.
  Existing effort mappings/retirement filters remain; **1M** is not a new
  exact context certification. BigModel GLM FlashX Legal and the Z.AI
  counterpart remain candidates without exact Messages/plan eligibility;
  ordinary API and October 16 key categories are not interchangeable.
- MiniMax international/China and their M Plans were independently
  rechecked. Existing M3/M3.1 limits, effort and cache policies remain;
  native retirements are not copied onto hosted or plan models.
  Moonshot's six current IDs and prior retirement filters remain covered;
  October 31 is a new-account restriction, not today's global retirement.
- Rechecked OpenCode Go's independent Chat/Messages/Responses source table;
  K3.1/Iceman remain Chat-only. Discovery now lists Iceman but does not prove
  token capacity. Kilo's five public Auto limits still match. Zen, Kimi Code,
  and MiniMax's unregistered OpenAI interface do not create runtime endpoints.
- Together/Fireworks remaining hosted-capacity candidates stay unresolved;
  authenticated metadata failures were not bypassed. Dedicated Together
  M2.7 context and unusual Fireworks context integers are not substituted
  into unrelated serverless policies.

### Post-repair metadata review

- Compared all changed raw model/route fields, effective facts, and evidence
  against the previously reviewed baseline before updating it: 80 rows
  changed, including 15 new Qianfan routes; 520 existing rows were preserved
  without modification and no reviewed route was removed.
- The changed rows comprise 59 TokenHub, 19 Qianfan, and the two exact hosted
  routes above. Of these, 18 Messages and 17 Responses rows changed only
  their raw narrowing policies and provenance; their effective facts stayed
  identical. Chat defaults, effort, vision, and reasoning did not leak.
- The independent review additionally caught an intrinsic-only automatic
  preference check and the K3 output-field mismatch. Explicit-route default
  candidates now honor endpoint context/capability narrowing, retaining
  `tencent-tokenhub@responses/hy3`. Only the three exact Tencent K3 Chat
  routes send `max_completion_tokens`, including budget estimation and
  clipping; all other Chat routes retain `max_tokens`. Regressions cover
  compiled-in/generated preferences and local wire budgets without paid probes.
- Unknown capacities retain explicit owner/date/evidence/recheck records.
  The baseline migration is not an upstream capacity certification; the
  grouped semantic review above precedes the migration. Final verification
  passed: catalog 181 passed / 1 ignored, models.dev 67 passed, route-cache
  17 passed, OpenAI transport 52 passed, and Chat Completions 41 passed.
  The 600-route raw/effective/evidence projection matches the reviewed baseline;
  `coverage --check`, `cargo fmt --all -- --check`,
  `RUSTFLAGS="-D warnings" cargo check --locked --all-targets`, and
  `git diff --check` passed. Independent follow-up review confirmed both
  final P2 findings closed with no new blockers. The 24-request local HTTP
  mock regression is not a provider-hosted inference acceptance test.

## 2026-10-25 incremental review

This cycle starts from main `bc1a3dbe`, including #3729's exact Token Plan
DeepSeek cache defaults. Preserve those defaults and Qwen's existing explicit
cache behavior; a generic catalog refresh is not a replacement for that policy.

- Initial models.dev refresh revision
  `02fb1f3db076358d5dd0440889d3e9be0c8d4513bb3e47cd29bb3680027a607e`.
  The artifact retains 1,081 records: two Venice additions
  (`kimi-k3-1-pro` and `kimi-k3-1-pro-highspeed`), two upstream OpenRouter
  removals (`openai/gpt-3.5-turbo` and `openai/gpt-3.5-turbo-instruct`),
  and three changed records. Venice metadata remains `remote_discovered`
  upstream evidence, not a subscription qualification or independently
  verified endpoint specification. All 54 supplement models, 16 explicit
  supplement routes, artifact routes, aliases, and preferred selections are
  semantically unchanged by that initial refresh, before the independently
  reviewed additions below.
- Final refresh revision after the reviewed source changes:
  `4d78111a562730683698be7a3815b6741b29aa026b988335ceceb32840ac0462`.
  This is the snapshot SHA-256 and the artifact/supplement upstream revision.
  The final artifact contains 1,081 records, with two additions, two removals
  and four metadata changes from the baseline, including the K3 default-output
  correction below. All 54 supplement models and 16 explicit routes retain
  their previous semantics.
- Compared the three changed OpenRouter records with this cycle's 466-entry
  [public model list](https://openrouter.ai/api/v1/models).
  MiniMax M2.5 retains context 204,800 and changes output 32,768 → 131,072;
  `~z-ai/glm-latest` and `~z-ai/glm-flash-latest` retain context 1,048,576
  and change output 943,718 → 131,072. Each matches the public
  `top_provider.max_completion_tokens`; both removed GPT-3.5 IDs are absent.
  This checks only changed records and removal presence, not the full catalog.
- Re-fetched [Codex model metadata](https://github.com/openai/codex/blob/main/codex-rs/models-manager/models.json):
  SHA-256 remains
  `943ca7fe1d19ed019054158303f0dbbd80b3bef43b3aa425a71aa7cb3fb52c2b`,
  byte-identical to October 24. The seven listed, non-retired models remain
  covered. Keep the published 272,000 default context separate from the
  optional/account-specific 872,000 maximum. The [lifecycle page](https://learn.chatgpt.com/docs/models)
  still distinguishes ChatGPT sign-in retirements from API access.
- Rechecked DeepSeek [pricing](https://api-docs.deepseek.com/quick_start/pricing/)
  and [Responses restrictions](https://api-docs.deepseek.com/guides/responses_api/).
  Legacy Flash aliases, 1M/384K notation, image support, Pro-only server search,
  and stateless Responses restrictions remain unchanged. No subscription
  entitlement or cache override is inferred from these native API contracts.
- Retrieved Mistral's [GLM-5.3-Flash model page](https://docs.mistral.ai/models/zai-glm-5-3-flash)
  successfully through the documentation reader. It confirms the exact
  `zai-glm-5-3-flash` ID, multimodal/function-calling support, and published
  1M context / 128k maximum-output labels.
  The separate Markdown fetch still failed with a TLS reset. The page does
  not establish the exact integer conversion or `low/high/max` effort menu:
  the retained 1,048,576 / 131,072 integers and effort values remain attributed
  to models.dev rather than independently confirmed exact Mistral values.

### Independently confirmed endpoint changes

- [TokenHub's protocol matrix](https://cloud.tencent.com/document/product/1823/130079)
  and [Kimi call reference](https://cloud.tencent.com/document/product/1823/132232)
  agree on `kimi-k3.1-pro` and `kimi-k3.1-pro-highspeed` for all three registered
  protocols. Do not add the inconsistent shortened `kimi-k3-pro` IDs in the
  general model table. Only Chat has independently checked output/effort
  parameters; a shared URL is not evidence of identical protocol parameters.
- Volcengine's independent [Coding](https://ark.volcengine.com/region:cn-beijing/docs/coding-plan-personal-plan-overview.md)
  and [Agent](https://ark.volcengine.com/region:cn-beijing/docs/agent-plan-personal-plan-overview.md)
  tables qualify `kimi-k3.1-pro` on the existing `coding` and `plan` Responses
  endpoints. Agent qualifies every tier, unlike the older K3 restriction.
  Their 1024k/128k notation does not establish exact integers or effort options;
  do not inherit native Moonshot limits or the provider-wide effort fallback.
- [DashScope's Messages allowlist](https://help.aliyun.com/zh/model-studio/anthropic-api-messages)
  confirms eleven missing ordinary-API IDs: `qwen3.8-2.4t-a95b`, `qwen3.8-27b`,
  `qwen3.8-max-0902`, `qwen-plus-latest`, `qwen-flash-2025-07-28`,
  `qwen3.5-flash-2026-02-23`, `qwen3.5-plus-2026-02-15`,
  `qwen3.5-plus-2026-04-20`, `qwen3.6-flash-2026-04-16`,
  `qwen3.6-plus-2026-04-02`, and `qwen3.7-flash-2026-07-15`.
  These are confirmed coverage gaps, not a claim of eleven new releases.
  Add only ordinary Messages routes; no subscription route follows from this
  list. The independent [2.4T](https://help.aliyun.com/zh/model-studio/qwen3-8-2-4t-a95b),
  [27B](https://help.aliyun.com/zh/model-studio/qwen3-8-27b), and
  [Max snapshot](https://help.aliyun.com/zh/model-studio/qwen3-8-max) cards
  additionally confirm exact 1,000,000 context / 131,072 maximum output and
  thinking support for the three Qwen3.8 IDs. Only 27B and Max have image
  input. Leave their effort menus and the other eight IDs' metadata unknown.
- The [international Moonshot lifecycle page](https://platform.kimi.ai/docs/models.md)
  directly confirms the August 31 retirement of `kimi-k2.5` and the seven
  `moonshot-v1` IDs (including auto and vision-preview). Remove only native
  static entries and reject their admission/retention in the supplement.
  K2.6/K2.7 remain available: October 31 new-account closure and a planned
  end-of-December sunset are not an October 25 retirement.
  The [international Chat schema](https://platform.kimi.ai/docs/api/chat.md)
  includes `kimi-k3` alongside both K3.1 IDs in the 131,072 default /
  1,048,576 maximum output contract. Extend the existing exact projection
  rule to K3 and correct its static fallback; its exact context integer is
  retained from the existing models.dev record, not inferred from “1M”.
- The [pinned OpenCode Go protocol table](https://github.com/anomalyco/opencode/blob/0093fe5782766f180167efab86fb8fdb3c5b6a4a/services/www/src/docs/content/console/go.mdx)
  adds `iceman-contributor-free` on Chat only. Record the limited-time free,
  training-eligible/non-ZDR boundary; exact limits, modalities, and effort
  remain unknown. Its absence from the successful public model-list response
  does not override the explicit official protocol table.
- Together's own [M3.1 Flash](https://www.together.ai/models/minimax-m3-1-flash)
  and [DeepSeek 1017](https://www.together.ai/models/deepseek-v4-1-flash-1017)
  pages provide exact serverless Chat IDs, image input, and reasoning support.
  M3.1 Flash documents low/medium/high/xhigh/max; DeepSeek documents a numeric
  1–100 range, which the current string-menu contract cannot faithfully
  represent, so its menu stays empty. Exact context integers and output
  ceilings remain unknown; the recommended DeepSeek 256K budget is not a cap.
  Together's full docs/model-list fetches remained blocked; this is not a
  zero-difference claim for its whole catalog.
- The [Fireworks model index](https://fireworks.ai/models) publishes exact
  `contextLength=512000` for `accounts/fireworks/models/minimax-m3`, matching
  the artifact and correcting the old static 524,288 fallback. Its image
  flag conflicts with the multimodal detail page, so retain the existing
  image capability rather than treating the index flag as a new restriction.

### Registered endpoint coverage and preserved boundaries

All rows are documentation checks, not authenticated account-availability tests.
Unregistered protocols or regions are not silently introduced.

| Endpoint | This cycle's result |
| --- | --- |
| `dashscope@default` | Eleven Messages coverage additions above; the existing host is still supported, not retired by the recommended workspace-domain migration. |
| `dashscope@token-plan` | Personal/team pages independently rechecked; no new qualified ID, no promotion of the six previously unconfirmed routes. Team deployments still use console-specific URLs. Preserve #3729 and Qwen policies. |
| `dashscope@coding-plan` | Domestic six-ID current list covered, including `qwen3.5-plus`; omission is not affirmative retirement of historical routes. |
| `dashscope@coding-plan-intl` | International list independently checked; distinct host/key retained, no inferred exact token or effort limits. |
| `bigmodel@default` | GLM-5.3 text / Flash multimodal boundaries unchanged; FlashX ordinary-API listing does not prove Messages or plan eligibility. No distinct coding endpoint is registered. |
| `zai@default` | International model/plan pages independently checked; FlashX still excluded from the plan. Distinct key classification remains significant despite the common Anthropic URL. |
| `xiaomi@default` | Three V2.6 IDs and exact 131,072 output contract covered; effort values other than none are compatibility mappings, not distinct reasoning strengths. Existing October 21 retirement filters remain. |
| `xiaomi@token-plan` | Pro/Flash qualify, Ultraspeed does not gain new qualification; only China is registered, not the documented Singapore/Amsterdam hosts. |
| `volcengine@default` | Ordinary Responses unchanged; subscription qualification and retirement notices do not apply to it. |
| `volcengine@coding` | K3.1 addition above; K2.7 Code remains callable until October 28 14:00 UTC+8, lowercase M3 until November 2 14:00 UTC+8. |
| `volcengine@plan` | Independent Agent K3.1 qualification above; preserve exact dated/uppercase IDs and GLM-5.2 forwarding. |
| `tencent-tokenhub@default` | Two K3.1 additions, 42 current matrix Chat IDs; three HY translation IDs remain Chat-only. |
| `tencent-tokenhub@messages` | Two additions, 39 current matrix IDs; Guangzhou host/key only, not an alias for Singapore or an unregistered Token Plan. |
| `tencent-tokenhub@responses` | Two additions, 32 current matrix IDs; GLM-5.2 remains compatibility mode. |
| `byteplus@coding` | All 13 official quick-start IDs covered; Seed Code vision omissions were already fixed. Keep published k notation unconverted; do not copy the Chat list into unregistered alternative protocols. |
| `stepfun@default` | Ordinary API remains separate from Plan; the router's Plan-only contract is unchanged. |
| `stepfun@plan` | Five official IDs covered. Plan Messages exists in documentation but is not registered. Router image/document/web-search restrictions and ignored output effort are not inherited from underlying models. |
| `minimax@default` | International Anthropic pages rechecked: M3/M3.1 covered, M2/M2.1 retirement preserved, M2.5/M2.7 existing-API access retained until November 18 despite conflicting FAQ footer. |
| `minimax-cn@default` | China pages independently checked; native M3/M3.1 defaults and exact cache policies retained. Do not infer international access from China evidence. |
| `minimax@m-plan` | Formal/legacy M3.1 qualified; native M3 ordinary-API availability does not qualify it for the plan. |
| `minimax-cn@m-plan` | China plan independently rechecked; region/key separation and formal/legacy mapping preserved. |
| `moonshot@default` | International retirement and K3 budget corrections above; domestic API and Kimi Code are not registered endpoints. |
| `opencode-go@default` | Iceman addition; K3.1 remains Chat-only. Google protocol is not registered. |
| `opencode-go@messages` | Current protocol allocations covered; native MiniMax retirements do not retire Go history. |
| `opencode-go@responses` | Grok/GPT/Muse allocations covered; no K3.1 or Iceman protocol expansion. |
| `kilocode@default` | Five Auto context/output pairs match the public gateway list; Free text-only/training and Small paid boundaries retained. Supported parameters are not an effort enum. |
| `together@default` | Two directly confirmed Chat additions above; unrelated video-generation MiniMax H3 excluded. |
| `fireworks@default` | M3 fallback context correction above; no family-wide retirement inferred from directory absence. |
| `openai-codex@default` | Seven current non-retired metadata entries covered; optional account-specific context is not the default. |
| `deepseek@default`, `deepseek@responses` | Native contracts rechecked above; no package qualification or cache policy inferred. |
| `openrouter@default`, `mistral@default` | Changed-record validation and Mistral exact-limit evidence gap retained above. |
| OpenCode Zen / Kimi Code | Catalog sources exist but no independent runtime endpoints are registered; no endpoint is added by this review. |

BytePlus sources: [quick start](https://docs.byteplus.com/en/docs/modelark/coding-plan-personal-get-started)
and [overview](https://docs.byteplus.com/en/docs/modelark/coding-plan-personal-plan-overview).
StepFun sources: [Plan integration](https://platform.stepfun.com/docs/zh/step-plan/integrations/reasoning-api.md)
and [Messages restrictions](https://platform.stepfun.com/docs/zh/api-reference/chat/messages-create.md).
Other unchanged endpoint source links and unresolved historical evidence are
retained in the October 24 review below.

Validation for this cycle: built-in snapshot regeneration, refresh, and
`models-dev validate` pass (1,081 artifact models, 54 supplement models, 16
explicit supplement routes). `cargo test --locked --lib model_catalog::`
passes 165 tests with one intentional snapshot-writer ignore;
`cargo test --locked models_dev` passes 67 matching library tests, and
`cargo test --locked --lib route_cache` passes 17 tests.
After formatting the corrected test fixture, `cargo fmt --all -- --check`,
`RUSTFLAGS="-D warnings" cargo check --locked --all-targets`, and
`git diff --check` all pass. Independent final review found no blocking
defect; its sole low-priority audit revision mismatch has been corrected.

## 2026-10-24 incremental review

- Refreshed models.dev revision
  `3800890225bd879647209b9559344168f6e60f41a6b46a25c2e016707265f92b`.
  The artifact has 1,081 models: 10 additions, 20 upstream removals, and five
  changed records. These generic catalog removals do not retire independently
  reviewed subscription routes. The supplement has 54 models (three new
  drafts, 51 retained) and the same 16 explicit routes.
- Compared all six added or changed OpenRouter records with this cycle's
  [public model list](https://openrouter.ai/api/v1/models). Context and
  `top_provider.max_completion_tokens` match for Kimi K3.1 Pro, MiniMax M3.1
  Flash, Qwen 3.5 9B, Qwen 3.8 27B, GLM-5.3, and GLM-5.3-Flash. This is
  a changed-record comparison, not a full-catalog zero-diff claim.
- New generic draft `mistral/zai-glm-5-3-flash` has upstream context
  1,048,576, output 131,072, and explicit effort options `low/high/max`.
  Mistral's [model page](https://docs.mistral.ai/models/zai-glm-5-3-flash)
  is discoverable with the exact ID and identifies an unmodified multimodal
  model. Full-page retrieval failed with a TLS connection reset; exact limits
  and effort values remain attributed to models.dev, not independently
  verified Mistral contract values.
- Two other generic drafts are `moonshot/kimi-k3.1-pro` and
  `moonshot/kimi-k3.1-pro-highspeed`. The international [model list](https://platform.kimi.ai/docs/models),
  [Chat API](https://platform.kimi.ai/docs/api/chat), and
  [parameter table](https://platform.kimi.ai/docs/api/models-overview) independently
  confirm both IDs at `api.moonshot.ai/v1`, 1,048,576 context, always-on thinking,
  and top-level `reasoning_effort=low/high/max` (default `max`).
  The API explicitly distinguishes the 131,072 default generation budget
  from the configurable 1,048,576 ceiling. Preserve that distinction in
  projection and retained supplements rather than using the upstream ceiling
  as the runtime request default. No new subscription route is inferred.
  The legacy `platform.moonshot.ai` documentation returned HTTP 403, but the
  linked `platform.kimi.ai` pages and full Chat API Markdown were retrieved
  successfully and explicitly use the international API base URL; these
  findings do not rely on domestic Kimi API or Code Plan documentation.
- Codex metadata is byte-identical to the previous cycle (SHA-256
  `943ca7fe1d19ed019054158303f0dbbd80b3bef43b3aa425a71aa7cb3fb52c2b`);
  its path history still identifies revision `d63a9b83`. The existing
  seven listed, non-retired models remain covered. Keep published default
  context 272,000 distinct from maximum 872,000 and account-specific access.
  Rechecked [lifecycle](https://learn.chatgpt.com/docs/models) information
  still distinguishes ChatGPT-sign-in retirements from API-key access.
- Rechecked DeepSeek's [pricing](https://api-docs.deepseek.com/quick_start/pricing/)
  and [Responses contract](https://api-docs.deepseek.com/guides/responses_api/):
  legacy Flash aliases, 1M/384K notation, image input, Pro-only server search,
  and stateless Responses restrictions remain unchanged.

### Endpoint-specific findings

The two endpoint review groups re-fetched public evidence on October 23,
20:34–20:41 UTC. No credentials or inference calls were used.

- MiniMax's independently checked [international](https://platform.minimax.io/docs/guides/text-generation.md)
  and [Chinese](https://platform.minimax.cn/docs/guides/text-generation.md)
  model tables both list `MiniMax-M3` and `MiniMax-M3.1-Flash`. Add the
  previously missing Chinese **default API** M3 route with context 1,000,000,
  recommended output 131,072 and maximum output 524,288. Do not add M3 to
  M Plan or copy M3.1's five effort options into M3.
- Both regional Anthropic schemas
  ([international](https://platform.minimax.io/docs/api-reference/text-chat-anthropic.md),
  [China](https://platform.minimax.cn/docs/api-reference/text-chat-anthropic.md))
  explicitly exclude M3/M3.1 from `cache_control` support. Set the built-in
  **exact route** policy to false for each region's default M3/M3.1 and M Plan
  M3.1. The legacy Preview subscription ID forwards to formal M3.1 according
  to each region's [M Plan introduction](https://platform.minimax.io/docs/m-plan/intro.md)
  ([China](https://platform.minimax.cn/docs/m-plan/intro.md)); apply the same
  conservative default there, without claiming a separately exercised cache
  contract. User route/provider overrides remain higher priority; implicit
  caching and M2-family routes are unaffected.
- The international [retirement FAQ](https://platform.minimax.io/docs/faq/models.md)
  explicitly lists `MiniMax-M2`, `MiniMax-M2.1`, and
  `MiniMax-M2.1-highspeed` as retired, without an effective date. Remove their
  native international catalog entries and prevent supplement reintroduction,
  not their aggregator counterparts or manually configured references.
  Keep M2.5/M2.7: the same page's dated existing-API clause allows them until
  **November 18, 2026**, despite its conflicting bottom retirement table.
  Subscription migration on October 19 does not retire ordinary API access.
- OpenCode Go's [pinned official endpoint table](https://raw.githubusercontent.com/anomalyco/opencode/755bbc743a497526262461852b52b0c7995e27d1/services/www/src/docs/content/console/go.mdx)
  adds `kimi-k3.1-pro` for Go and Go Plus, **Chat only**. Register only that
  protocol; token limits, modalities, and reasoning controls remain unknown,
  not inherited from native Kimi or Kimi Code. Keep existing historical Go
  IDs. Public Go discovery still returns 403, not retirement evidence.
- Volcengine's separate [Coding retirement notice](https://ark.volcengine.com/region:cn-beijing/docs/coding-plan-personal-model-deprecation.md)
  and [Agent retirement notice](https://ark.volcengine.com/region:cn-beijing/docs/agent-plan-personal-model-deprecation-announcement.md)
  explicitly retired exact `kimi-k2.6` on **August 18, 2026, 14:00 UTC+8**.
  Remove both subscription routes, including retained supplement routes,
  without claiming ordinary API or other providers' retirement. Retain
  `glm-5.2` as a documented compatibility ID forwarding to GLM-5.3, not as
  original GLM-5.2 service.
- Those independent notices also document `minimax-latest`, `kimi-latest`,
  and `deepseek-latest`; add these subscription router aliases with unknown
  token limits and no inherited model capabilities. Keep future retirements:
  `kimi-k2.7-code` ends **October 28, 2026, 14:00 UTC+8** and lowercase
  `minimax-m3` ends **November 2, 2026, 14:00 UTC+8**. Earlier new-user
  cutoffs do not terminate existing users; do not infer retirement of
  dated IDs or uppercase `MiniMax-M3` aliases.

### Other registered endpoints and evidence boundaries

| Endpoint(s) | Independently rechecked evidence and preserved boundary |
|---|---|
| `bigmodel@default`, `zai@default` | Separate [China](https://docs.bigmodel.cn/cn/coding-plan/latest-model.md) / [international](https://docs.z.ai/devpack/latest-model.md) guides still confirm GLM-5.3/Flash and `low/high/max`. The 1,000,000 client context configuration is not proof of every historical model's service limit. Exact subscription output limits remain unconfirmed; no unregistered Chat/Responses or coding-plan endpoint is added. |
| DashScope `@coding-plan`, `@coding-plan-intl` | Separate [China](https://help.aliyun.com/zh/model-studio/coding-plan) / [international](https://www.alibabacloud.com/help/en/model-studio/coding-plan) lists remain covered. Regional hosts and subscription credentials stay separate; current-list absence does not retire historical IDs. |
| DashScope `@token-plan` | [Personal](https://help.aliyun.com/zh/model-studio/token-plan-personal-overview) / [team](https://help.aliyun.com/zh/model-studio/token-plan-team-overview) lists remain covered, including dated DeepSeek. Keep `qwen3.8-max-preview` because requests forward to max. Team deployment URLs remain console-specific; the fixed local host is not claimed to cover every team deployment. Six previously unconfirmed supplement routes gain no new eligibility. Preserve exact GLM-5.3 cache policy and user precedence from #3705/#3706. |
| MiniMax regional `@m-plan` | Separate [international](https://platform.minimax.io/docs/m-plan/quickstart.md) / [China](https://platform.minimax.cn/docs/m-plan/quickstart.md) credentials and two formal/legacy M3.1 IDs remain covered. Regional [existing Token Plan](https://platform.minimax.io/docs/m-plan/token-plan-notice.md) ([China](https://platform.minimax.cn/docs/m-plan/token-plan-notice.md)) access is not an unregistered token-plan endpoint. Preview output limits remain unknown. |
| `xiaomi@token-plan` | [Subscription table](https://mimo.mi.com/docs/en-US/tokenplan/Token%20Plan/subscription) still confirms V2.6 Pro/Flash, not Ultraspeed eligibility. Official client catalog keeps 1,048,576 context and `none/low/medium/high`; [Responses](https://mimo.mi.com/docs/en-US/api/chat/responses) documents 131,072 output. No new regional endpoint or historical Ultraspeed retirement is inferred. |
| `stepfun@plan` | [Reasoning integration](https://platform.stepfun.com/docs/zh/step-plan/integrations/reasoning-api.md) still lists the five covered models. Step5/3.7 have three efforts; 2603 only low/high. “1M”/“250K” do not independently establish exact integer service limits; no Messages endpoint is added. |
| `moonshot@default` | International [models](https://platform.kimi.ai/docs/models), [Chat API](https://platform.kimi.ai/docs/api/chat), and [parameters](https://platform.kimi.ai/docs/api/models-overview) confirm the two new generic K3.1 IDs, 1M context, `low/high/max`, default output 131,072 and configurable ceiling 1,048,576. The former `platform.moonshot.ai` retrieval failure no longer blocks these new official sources. |
| Kimi Code | The separate [subscription model table](https://www.kimi.com/code/docs/en/kimi-code/models.html) names `k3.1-pro` / `k3.1-pro-highspeed` without the generic `kimi-` prefix, with `low/high/max` (default `max`) and tier-dependent 1M access. China/international hosts are `api.kimi.com/coding/v1` / `api.kimi.ai/coding/v1`; neither endpoint is registered. Do not copy generic output defaults/ceilings, model IDs, qualification, or credentials into them. |
| `byteplus@coding` | Independent international [overview](https://docs.byteplus.com/en/docs/modelark/coding-plan-personal-plan-overview) covers 13 IDs. GPT-OSS-120B remains Chat-only; do not apply mainland Volcengine retirement or interpret OpenCode configuration limits as service hard limits. |
| Tencent PAYG `@default`, `@messages`, `@responses` | [Protocol table](https://cloud.tencent.com/document/product/1823/130079) covers 40 Chat / 37 Messages / 30 Responses IDs. All current rows are covered; Responses equals the local allowlist. Retain ten additional historical Chat IDs without retirement evidence. Guangzhou/Singapore hosts and credentials remain independent; unregistered personal/enterprise Token Plans do not qualify PAYG models or authorize new endpoints. |
| OpenCode Go `@messages`, `@responses` | The pinned table's other registered protocol assignments match. Historical free IDs remain distinct. Gemini's Google protocol is unregistered; K3.1 is not added to these two endpoints. |
| `kilocode@default` | [Public API](https://api.kilo.ai/api/gateway/models) confirms all five Auto routers and their limits. Small is paid; Free alone has no image input and may train on prompts. No fixed effort menu is inferred from reasoning-parameter support. |
| `openrouter@default` Auto | [Public API](https://openrouter.ai/api/v1/models) still publishes `openrouter/auto`, context 2,000,000 and null maximum completion tokens. Short `auto` request compatibility remains unverified; do not migrate persistent references or label artifact fallback as a hard limit. |

Final built-in snapshot regeneration and `models-dev refresh`/`validate` passed
with 1,081 artifact models and 54 supplement models. The final locked
`model_catalog` run passed 158 tests with one intentional snapshot-writer ignore;
`route_cache` passed all 16 tests. Format, diff, and warning-free locked
all-targets checks passed. Incremental independent review found no blocking
defects; the GLM-5.2 forwarding descriptions are covered for both subscription
endpoints in source, regression assertions, and the regenerated snapshot.

## 2026-10-23 incremental review

- Refreshed models.dev revision
  `fb43d87ae4f5d28f2467baedce982615c7ed30cd492e05ca27c0cc4cbbc6fa0b`.
  The artifact retains 1,091 models: four additions, four removals, and one
  changed record relative to the merged catalog. The additions are three
  Fireworks spot routers and the OpenRouter formal MiniMax ID; removals are
  three Gemini Veo previews and the OpenRouter MiniMax `:free` ID. OpenRouter
  GLM-5.3's output limit changes from 943718 to 262144. Only the two added or
  changed OpenRouter records were compared with the public API's context and
  `top_provider.max_completion_tokens`; this is not a full-catalog zero-diff
  claim. These upstream changes are not subscription eligibility evidence.
  The supplement retains 51 models and 16 explicit routes, with no semantic
  model or route changes.
- The official Codex `models-manager/models.json` is byte-identical to the
  previous cycle (SHA-256
  `943ca7fe1d19ed019054158303f0dbbd80b3bef43b3aa425a71aa7cb3fb52c2b`).
  The [lifecycle page](https://learn.chatgpt.com/docs/models) continues to
  distinguish GPT-5.5's October 14 ChatGPT-sign-in retirement from API-key
  access. No hidden model, account-specific window, or new Codex route is added.
- [DeepSeek pricing](https://api-docs.deepseek.com/quick_start/pricing/) and
  [Responses](https://api-docs.deepseek.com/guides/responses_api/) retain the
  reviewed Flash legacy aliases, 1M/384K notation, Flash image support, Pro-only
  server web search, and stateless Responses restrictions. No route change.
- Xiaomi's [Responses parameters](https://mimo.mi.com/docs/en-US/api/chat/responses)
  and the [official client model JSON](https://example-files.cnbj1.mi-fds.com/example-files/configs/model-catalogs.json),
  linked by its [Codex setup](https://mimo.mi.com/docs/en-US/tokenplan/integration/codex-configuration),
  confirm the `none/low/medium/high` menu for V2.6 Pro, Flash, and Pro Ultraspeed.
  Add these options to the exact native route policy, including existing
  Pro/Flash Token Plan routes but not Ultraspeed Token Plan or aggregators.
  The API accepts additional aliases: `minimal` maps to `low`, and
  `xhigh/max/ultra` map to `high`. `none` disables thinking; the remaining
  values currently do not distinguish actual thinking intensity. The client
  menu is not proof of distinct server budgets, and its `low` default is not
  promoted to a service default. The documented output default/maximum is
  131072; the 1048576 context integer remains client-configuration evidence,
  not an independently verified service hard limit.

China endpoint evidence was checked on October 22, 20:34–20:42 UTC
(October 23 Beijing time):

| Endpoint | Result and preserved boundary |
| --- | --- |
| DashScope `coding-plan` | [Mainland table](https://help.aliyun.com/zh/model-studio/coding-plan) still lists the same six IDs. Keep reviewed history; six previously unconfirmed supplement routes remain unconfirmed. |
| DashScope `coding-plan-intl` | [International table](https://www.alibabacloud.com/help/en/model-studio/coding-plan) independently confirms the same six IDs, with vision on the first three Qwen IDs and Kimi. Keep its `coding-intl` domains and plan-specific key separate; no exact token/effort limit evidence. |
| DashScope `token-plan` | The [personal table](https://help.aliyun.com/zh/model-studio/token-plan-personal-overview) now directly lists `deepseek-v4-pro-0813`, superseding the previous team-only evidence note. Retain the union with the [team table](https://help.aliyun.com/zh/model-studio/token-plan-team-overview), `auto`, and reviewed history. No route changes. |
| Volcengine `coding` / `coding-plan` | [Current overview](https://docs.volcengine.com/docs/ark/coding-plan-personal-plan-overview?lang=zh) includes the already-added Economy route. Both `MiniMax-M3` and `Kimi-K2.7-Code` are marked for future removal without an effective date; do not remove them. |
| Volcengine `code-plan` spelling | [Alternate page](https://docs.volcengine.com/docs/ark/code-plan-personal-plan-overview?lang=zh) still yielded only a JavaScript shell. Its equivalence is not independently established; no new endpoint. |
| Volcengine `plan` | [Agent Plan](https://docs.volcengine.com/docs/ark/agent-plan-personal-plan-overview?lang=zh) confirms multimodal Economy and only `1049k/384k` notation, not exact integers or effort enums. Preserve seven historical dated routes. Enabling excess postpaid use permits charges on the same URL/key; this review did not enable it. |
| Tencent TokenHub default / `messages` / `responses` | [Protocol matrix](https://cloud.tencent.com/document/product/1823/130079) lists 40/37/30 IDs respectively. The 30 Responses IDs exactly match the local allowlist; all current IDs are covered. Retain history absent from the current table, exclude the three Chat-only `hy-mt2-*` IDs from Messages, and do not inherit original-vendor capabilities or effort. |
| Xiaomi native | Add the route-scoped effort menu above. Both V2.5 native chat IDs were already removed after the [October 21, 10:00 Beijing retirement](https://mimo.mi.com/docs/en-US/updates/deprecate); do not repeat the removal or affect Tencent's same-named routes. |
| Xiaomi `token-plan` | [Subscription table](https://mimo.mi.com/docs/en-US/tokenplan/Token%20Plan/subscription) preserves Pro/Flash eligibility. [OpenCode setup](https://mimo.mi.com/docs/en-US/tokenplan/integration/opencode) additionally lists the European `token-plan-ams.xiaomimimo.com` domain; this alone does not establish regional model parity or authorize a new endpoint. No Ultraspeed plan route. |
| Z.AI `coding-plan` | [Model table](https://docs.z.ai/devpack/latest-model.md) retains text GLM-5.3, image GLM-5.3-Flash, configured context 1000000, and `low/high/max`. Chat/Responses alternative URLs remain an unregistered coverage gap, not an implicit expansion. [Key types](https://docs.z.ai/devpack/notice/api-key-management.md) remain separate from URL selection. |
| BigModel `coding-plan` | Independently checked the [regional model table](https://docs.bigmodel.cn/cn/coding-plan/latest-model.md) and [key rules](https://docs.bigmodel.cn/cn/coding-plan/notice/api-key-management.md), rather than copying Z.AI eligibility. New standard/personal/team keys since October 16 are billed by key type; changing URLs does not change that purpose, and legacy keys have separate compatibility rules. No route changes. |

Other endpoint evidence was checked on October 22, 20:34–20:50 UTC
(October 23 Beijing time):

| Endpoint | Result and preserved boundary |
| --- | --- |
| MiniMax international `default` / `m-plan` | The [international schema](https://platform.minimax.io/docs/api-reference/text-chat-anthropic.md) explicitly gives both M3 and M3.1 a recommended output of 131072 and maximum 524288. Correct the existing native M3's 32768 values; do not copy M3.1's effort menu to M3 or change aggregator limits. Formal M3.1 was already correct. The [subscription guide](https://platform.minimax.io/docs/m-plan/quickstart.md) requires a separate Subscription Key; [Preview forwarding](https://platform.minimax.io/docs/m-plan/intro.md) remains subscription compatibility, not a new general API route. |
| MiniMax China `default` / `m-plan` | Independently checked the [regional schema](https://platform.minimaxi.com/docs/api-reference/text-chat-anthropic.md) and [subscription guide](https://platform.minimaxi.com/docs/m-plan/quickstart.md): formal M3.1 and separate subscription credentials remain correct. [Existing Token Plans](https://platform.minimaxi.com/docs/m-plan/token-plan-notice.md) do not require inventing another endpoint. No new regional M3 route. |
| Moonshot international `default` | The [international model page](https://platform.moonshot.ai/docs/models.md) still returns 403. China's [model table](https://platform.kimi.com/docs/models.md) and [K3 guide](https://platform.kimi.com/docs/guide/kimi-k3-quickstart.md) do not establish international retirement, eligibility, or limits. Preserve reviewed routes and record this regional evidence gap. |
| StepFun `plan` | The [Plan integration](https://platform.stepfun.com/docs/zh/step-plan/integrations/reasoning-api.md) confirms the existing Chat address and five IDs. [Messages](https://platform.stepfun.com/docs/zh/api-reference/chat/messages-create.md) is separately documented but unregistered; do not silently expand protocol coverage or turn “250K” into an integer hard limit. |
| OpenCode Go `default` / `messages` / `responses` | The [official protocol table](https://github.com/anomalyco/opencode/blob/074f2fe524892a7efc03b2709b86008188ee9057/services/www/src/docs/content/console/go.mdx), updated after the previous cycle, confirms formal `minimax-m3.1-flash` on Chat only. Add that exact ID; retain the distinct historical Free ID. Advisory context 1000000, output 512000, image input, and reasoning come from the Go-specific models.dev entry, not MiniMax's native API. No new Messages/Responses route or effort enum. Other registered protocol assignments remain supported; direct discovery still returns 403, so this is not a live model-count claim. |
| Kilo `default` | The [public model API](https://api.kilo.ai/api/gateway/models) still confirms all five Auto IDs and their reviewed limits. Free is text-only and may use data for training; Small is paid. No fixed effort enum or new route. |
| OpenRouter `default` | The [public API](https://openrouter.ai/api/v1/models) lists native `openrouter/auto`, context 2000000, and a null completion ceiling. The existing short model ID `auto` remains a compatibility uncertainty, not proven request failure. Record it without silently migrating stored model references or treating artifact fallback output values as an official ceiling. |

Unregistered coverage and remaining evidence boundaries:

- Kimi Code's [Chinese](https://www.kimi.com/code/docs/) and
  [English](https://www.kimi.com/code/docs/en/) overviews separately document
  `api.kimi.com/coding/v1` and `api.kimi.ai/coding/v1` for Chat/Responses,
  with `/coding/` bases for Messages. Its Code key is separate from Moonshot's
  prepaid API; cross-region key interchangeability is unconfirmed. The
  [model settings](https://www.kimi.com/code/docs/kimi-code/models.html) and
  [membership rules](https://www.kimi.com/code/docs/kimi-code/membership.html)
  confirm tier-specific K3 context and default effort `high`, not native K3's
  `max`. Neither regional endpoint is added in this incremental repair.
- OpenCode's [pay-as-you-go table](https://github.com/anomalyco/opencode/blob/074f2fe524892a7efc03b2709b86008188ee9057/services/www/src/docs/content/console/models.mdx)
  is independent of Go: same-named M3 and Qwen models can use different protocols.
  Zen/Console remains unregistered; no Go eligibility is copied across.
- Go documents a real client User-Agent and stable `x-opencode-session`.
  Runtime registration alone does not demonstrate these client requirements
  or authenticated subscription usability; no live inference was performed.

Validation for this cycle: built-in snapshot regeneration and `models-dev
validate` pass (1,091 artifact models, 51 supplement models, 16 explicit
supplement routes, no stale mappings). `cargo test --locked --lib
model_catalog::` passes 134 tests with one intentional snapshot-writer ignore;
`cargo test --locked models_dev` passes 63 matching library tests.
`cargo fmt --all -- --check`, `RUSTFLAGS="-D warnings" cargo check --locked
--all-targets`, and `git diff --check` pass. Independent read-only review and
the focused Go/M3 follow-up found no confirmed defects. Generated metadata and
routes match the reviewed source; supplement changes are provenance-only.

## 2026-10-22 incremental review

- Refreshed models.dev revision
  `fd70d4edf75e6b29b624a2683b316bac61a871d5b0ca6122e4fbe4e99f7f41de`,
  fetched on October 22 at 14:33 UTC.
  Relative to the last merged catalog, the artifact contains 1,091 models
  (nine additions, 63 removals, 97 changed records). This includes the
  previous cycle's unsubmitted increment. The supplement retains 51 models
  and 16 explicit routes, with no new drafts. The existing `mimo-v2.6-pro`
  metadata and its Token Plan route move into the built-in catalog without
  changing their effective token defaults or reviewed eligibility.
  Most changes are upstream-only aggregator descriptions, token limits, or
  reasoning options; 56 removals are NVIDIA upstream records, not affirmative
  model-retirement evidence or deletions from the reviewed runtime catalog.
  The artifact is not loaded directly by the runtime.
  No general API addition establishes subscription eligibility.
- All 20 added/changed OpenRouter records match the
  [public models API](https://openrouter.ai/api/v1/models) for context and
  `top_provider.max_completion_tokens`, rechecked on October 22 at 14:23 UTC.
  This comparison is deliberately limited to changed records.
- The [published Codex model metadata at revision d63a9b83](https://github.com/openai/codex/blob/d63a9b8344cfe58bc78bbe319b560378fc8756ef/codex-rs/models-manager/models.json)
  is byte-identical to the previous cycle, and GitHub's path-specific commit
  history now confirms that revision. Existing Codex definitions cover all
  seven visible, non-retired models, using the published 272,000 default
  context rather than the optional 872,000 maximum or general API limits.
  The [Codex lifecycle](https://learn.chatgpt.com/docs/models) still confirms
  the six previously excluded ChatGPT-sign-in retirements; no new Codex
  model or route change is established.
- Rechecked [DeepSeek pricing](https://api-docs.deepseek.com/quick_start/pricing)
  and the [Responses guide](https://api-docs.deepseek.com/guides/responses_api/).
  Flash legacy names remain accepted aliases, not new model versions;
  published context/output units remain 1M/384K. The supplement's sole
  model-metadata change remains the prior cycle's models.dev integer
  normalization for `deepseek-v4-flash-vision-exp`, not independent proof
  of an exact context integer. Endpoint-specific capability and search
  restrictions remain separate from that upstream metadata.
- [Xiaomi's retirement notice](https://mimo.mi.com/docs/en-US/updates/deprecate)
  ended native `mimo-v2.5-pro` and `mimo-v2.5` service on **October 21,
  2026 at 10:00 Beijing time**. Remove both native API models and Token Plan
  routes, and reject these exact IDs when drafting or retaining Xiaomi
  supplement entries. This does not retire Tencent/OpenRouter offerings,
  Ultraspeed variants, or audio IDs. The [current model table](https://mimo.mi.com/docs/en-US/quick-start/summary/model),
  [Token Plan table](https://mimo.mi.com/docs/en-US/tokenplan/Token%20Plan/subscription),
  [Codex configuration](https://mimo.mi.com/docs/en-US/tokenplan/integration/codex-configuration),
  and [OpenCode configuration](https://mimo.mi.com/docs/en-US/tokenplan/integration/opencode)
  independently retain the existing V2.6 Pro/Flash eligibility, Responses
  protocol, image/reasoning/tool configuration, and 1,048,576/131,072 example
  limits. Configuration examples are not independent service hard limits;
  no V2.6 Pro Ultraspeed subscription route is inferred. Promote the already
  reviewed `mimo-v2.6-pro` entry and Token Plan route into the built-in catalog
  so both providers retain a non-retired preferred route. This preserves
  credential-only automatic model selection; user defaults and fallbacks are
  not rewritten. The promoted description preserves the client-example
  evidence boundary rather than presenting those defaults as service limits.
- Volcengine's [Coding Plan](https://docs.volcengine.com/docs/ark/coding-plan-personal-plan-overview?lang=zh)
  and [Agent Plan](https://docs.volcengine.com/docs/ark/agent-plan-personal-plan-overview?lang=zh)
  independently add `deepseek-v4.1-flash-economy`. Add only these two
  subscription routes, with documented image/reasoning support; do not
  infer a default API route. Published 1049k/384k units do not establish
  exact integer limits or an effort enum, so those fields remain unset.
  The `code-plan` spelling returned only a JavaScript shell in this check;
  its body equivalence to `coding-plan` remains unverified.
- Tencent's [protocol matrix](https://cloud.tencent.com/document/product/1823/130079)
  independently supports `deepseek-v4.1-flash-1017` and
  `minimax-m3.1-flash` in Chat, Messages, and Responses. Add six routes;
  the separately reviewed Responses allowlist grows from 28 to 30.
  Exact TokenHub limits, capabilities, and effort controls remain unknown,
  rather than being inherited from the original vendors. Native Xiaomi
  retirement does not remove the matrix's `mimo-v2.5-pro` entry.
- Rechecked [mainland](https://help.aliyun.com/zh/model-studio/coding-plan)
  and [international](https://www.alibabacloud.com/help/en/model-studio/coding-plan)
  DashScope Coding Plan separately: the same six current IDs and their
  image eligibility remain documented, with distinct subscription keys
  and regional bases. Token Plan retains the union of the
  [personal](https://help.aliyun.com/zh/model-studio/token-plan-personal-overview)
  and [team](https://help.aliyun.com/zh/model-studio/token-plan-team-overview)
  tables, including the already registered dated DeepSeek ID; absence
  from the personal table does not remove team eligibility. The six
  previously deferred Qwen/Kimi subscription routes remain unconfirmed.
- MiniMax [international](https://platform.minimax.io/docs/m-plan/quickstart.md)
  and [China](https://platform.minimaxi.com/docs/m-plan/quickstart.md)
  independently retain formal M3.1 Flash API/subscription support and key
  isolation. Its published Messages schema still specifies 131,072
  recommended output and a 524,288 ceiling, forced thinking, and five
  effort values; Preview requests remain compatibility aliases, not
  separate current products. [Z.AI](https://docs.z.ai/devpack/latest-model.md)
  and [BigModel](https://docs.bigmodel.cn/cn/coding-plan/latest-model.md)
  retain their independently reviewed model/modality/effort and key-type
  boundaries. No additional route change is established in these groups.
- [Step Plan](https://platform.stepfun.com/docs/zh/step-plan/integrations/reasoning-api),
  [Kilo Auto](https://api.kilo.ai/api/gateway/models), and
  [OpenRouter Auto](https://openrouter.ai/api/v1/models) retain reviewed
  routes and limits; OpenRouter's completion ceiling is still null.
  [OpenCode Go](https://opencode.ai/v2/docs/console/go/) documentation is
  consistent with existing protocol registrations, but its public models
  endpoint returned 403: the model total was not reverified. The
  [Moonshot model table](https://platform.kimi.com/docs/models.md) still
  lists the four reviewed IDs, but an international-site 403 leaves
  regional eligibility partially unverified. Do not infer new domains,
  subscription rights, or historical removals from these gaps.

### Final verification

- Snapshot regeneration, refresh, and catalog validation passed: 1,091
  artifact models, 51 supplement models, and 16 explicit supplement routes.
  The promoted Xiaomi metadata is unique, both preferred routes are present,
  and retired native IDs are absent from the built-in catalog and supplement.
- Catalog tests: 133 passed, one ignored; configuration model-selection
  tests: seven passed; models.dev adapter tests: 11 passed.
- `cargo fmt --all -- --check`, `git diff --check`, and
  `RUSTFLAGS="-D warnings" cargo check --locked --all-targets` passed.
- Independent read-only review confirmed the Xiaomi automatic-selection
  repair and found no remaining confirmed blockers in the reviewed changes.
  This is source and offline verification, not live endpoint execution.

## 2026-10-21 incremental review

- Refreshed models.dev revision
  `7bd62f47cf6dbda6c70929f5ee5c398e9fc054d7f6dbb964d78eb18de5136b5e`.
  The artifact contains 1,141 models (two additions, six removals);
  the supplement retains 52 models with no new drafts or removals.
  General API additions/removals do not establish subscription eligibility.
- [DeepSeek Models & Pricing](https://api-docs.deepseek.com/quick_start/pricing)
  still documents 1M context and 384K maximum output. The refreshed artifact
  normalizes four DeepSeek context limits from 1,000,000 to 1,048,576;
  only `deepseek-v4-flash-vision-exp` changes in the supplement.
  These integer values follow models.dev; the official page publishes unit
  labels, not an independently verified exact integer context limit.
  Its compatibility notice still accepts `deepseek-v4-flash` and
  `deepseek-v4-flash-vision-exp`, backed by V4.1-Flash-1017 and billed as Flash.
  Preserve those aliases; do not infer new capabilities for legacy routes.
- This cycle's changed OpenRouter context/output limits match its
  [public models API](https://openrouter.ai/api/v1/models); this is not a
  full-catalog zero-difference claim. The existing `minimax/minimax-01`
  output-limit discrepancy is outside this incremental review.
  Other upstream changes include Together output limits, xAI reasoning
  options, and MiniMax integer output ceilings. The MiniMax M3.1-Flash
  ceiling matches reviewed built-in metadata; M3's direct-endpoint integer
  limit remains unverified rather than newly established by gateway data.
- Codex's fetched public model metadata is byte-identical to the previous
  cycle. The fetched lifecycle document records GPT-5.5's Codex retirement
  on October 14; the existing Codex routes already exclude it.
  GitHub API/raw TLS timeouts prevent establishing whether upstream main
  advanced after the captured metadata; do not claim a newer revision.
- The extra Token Plan models observed in the running catalog
  (`qwen3.7-flash`, `qwen3.8-omni-flash`, `kimi-k3`) come from the existing
  supplement, not missing built-in definitions. Their six Coding/Token Plan
  routes remain deferred/unconfirmed as recorded below. Preserve them pending
  affirmative removal evidence; general API metadata is not eligibility proof.

## 2026-10-20 incremental review

- Refreshed models.dev revision
  `3759647be3fd5d98270b03b5e834bc984ed06e897d55b504b5cd07b5685e6af0`.
  The artifact contains 1,145 models (eight additions, four removals).
  The sole new supplement draft, `minimax/MiniMax-M3.1-Flash`, is promoted
  to reviewed built-in metadata after the endpoint-specific checks below.
  Remove its duplicate supplement record before regeneration.
  Aggregator audit additions/removals do not create or remove runtime routes.
- Rechecked the [OpenRouter public list](https://openrouter.ai/api/v1/models).
  Both additions (`inception/mercury-3` and
  `minimax/minimax-m3.1-flash:free`) and all eight changed entries match
  advertised context/output metadata. The three removed OpenRouter IDs are
  absent from the public list. These are service metadata checks, not
  verified inference limits.
- Rechecked OpenAI's
  [published Codex metadata at revision d63a9b83](https://github.com/openai/codex/blob/d63a9b8344cfe58bc78bbe319b560378fc8756ef/codex-rs/models-manager/models.json):
  model objects are unchanged from the previously reviewed `8c076942`
  revision. Retain Codex-specific default contexts, reasoning options, and
  the existing preferred model. The
  [Codex lifecycle](https://learn.chatgpt.com/docs/models) still confirms
  the same six retired ChatGPT-sign-in IDs; no new entitlement is inferred.
- Rechecked the [DeepSeek Responses guide](https://api-docs.deepseek.com/guides/responses_api/):
  Flash image input and V4 Pro-only search remain consistent with the
  reviewed routes. No general API specification is copied to a subscription.
- MiniMax's international and China
  [Anthropic API](https://platform.minimax.io/docs/api-reference/text-anthropic-api.md)
  [references](https://platform.minimaxi.com/docs/api-reference/text-anthropic-api.md)
  independently identify the official `MiniMax-M3.1-Flash`, a **1,000,000**
  context and image/video input. The
  [Create Message schema](https://platform.minimax.io/docs/api-reference/text-chat-anthropic.md)
  confirms **524,288** maximum output and **131,072** recommended output,
  not models.dev's 512,000. Thinking is always on: efforts are exactly
  `low/medium/high/xhigh/max`, defaulting to `max`; `none` is rejected.
  If sent, `thinking.type` must be `adaptive`, not generic `enabled` with
  `budget_tokens`. Use the exact provider/model-scoped `output_config.effort`
  branch for both the official and Preview IDs, without sending `thinking`.
- Both [international](https://platform.minimax.io/docs/m-plan/quickstart.md)
  and [China](https://platform.minimaxi.com/docs/m-plan/quickstart.md)
  M Plan quickstarts use the exact official ID with a Subscription Key.
  The [international](https://platform.minimax.io/docs/m-plan/token-plan-notice.md)
  and [China](https://platform.minimaxi.com/docs/m-plan/token-plan-notice.md)
  legacy notices explicitly include M3.1 Flash in both M Plan and Token Plan.
  Register the official ID on each region's default and `m-plan` routes;
  legacy Token Plan uses that subscription route, not a new `token-plan`
  endpoint. Add the missing China default registration with the documented
  `https://api.minimax.cn/anthropic` base and independent `MINIMAX_CN_API_KEY`;
  do not reuse subscription keys or change actual credentials/enabled state. The
  [M Plan lifecycle](https://platform.minimax.io/docs/m-plan/intro.md)
  says Preview is offline and old-name requests are served by the official
  version: preserve its compatibility route, not an independent current offer.
  This supersedes the earlier Preview-only review, not the old model IDs.
- DashScope Token Plan's
  [personal](https://help.aliyun.com/zh/model-studio/token-plan-personal-overview)
  and [team](https://help.aliyun.com/zh/model-studio/token-plan-team-overview)
  lists add exact `deepseek-v4.1-flash-1017` with reasoning and image input.
  Add only the Token Plan route, leaving exact token limits and efforts unknown;
  do not inherit the unversioned model's advisory limits or Coding eligibility.
  [China](https://help.aliyun.com/zh/model-studio/coding-plan) and
  [international](https://www.alibabacloud.com/help/en/model-studio/coding-plan)
  Coding lists still show the same six current IDs; their absence of historical
  IDs is not affirmative removal evidence. Xiaomi's
  [deprecation notice](https://mimo.mi.com/docs/en-US/updates/deprecate) says V2.5
  remains valid until **October 21, 2026 at 10:00 Beijing time**; conflicting
  switching-hour documentation remains unresolved.
  [StepFun's Plan guide](https://platform.stepfun.com/docs/zh/step-plan/integrations/reasoning-api.md)
  retains five IDs and router restrictions.
  [Z.AI](https://docs.z.ai/devpack/notice/api-key-management.md) and
  [BigModel](https://docs.bigmodel.cn/cn/coding-plan/latest-model.md) key-type
  billing does not establish universal subscription eligibility.
- The [OpenCode Go protocol table](https://opencode.ai/v2/docs/console/go/)
  and [public IDs](https://opencode.ai/inference/go/v1/models) confirm the
  missing `minimax-m3.1-flash-free` on **Chat**, not MiniMax's Messages route.
  Add that exact ID without copying native MiniMax efforts or limits.
  Its **1,000,000 / 512,000** and vision/reasoning metadata are advisory
  values from models.dev's Go entry, not verified Go service hard limits.
  The current discovery still contains 37 identifiers, not a protocol matrix;
  keep historical routes absent from today's list and defer unsupported
  Gemini/other discovery-only protocols.
- The [Kilo public model interface](https://api.kilo.ai/api/gateway/models)
  confirms missing `kilo-auto/small`: **262,144** context, **32,768** output,
  image/reasoning/tools support. Keep default output unset and effort options
  empty for this dynamic virtual model. Small
  [uses credits](https://kilo.ai/docs/getting-started/using-kilo-for-free);
  it is not Free. Other Auto limits, including Free's 32,768, are unchanged.
  OpenRouter Auto remains 2,000,000 context with unknown output ceiling.
- Rechecked BytePlus Coding, both Volcengine plans and all three registered
  Tencent TokenHub transports against their official protocol tables:
  no additional confirmed registered-route differences. Tencent Responses
  still has 28 IDs and requires JSON handling, complete chronological history
  and no remote compaction. BytePlus `gpt-oss-120b` remains Chat-only.
  Preserve Volcengine's seven historically reviewed dated IDs with their
  unresolved subscription evidence and do not delete models merely marked
  "upcoming offline".
- Tencent [Coding](https://cloud.tencent.com/document/product/1772/128947),
  [personal general/Hy](https://cloud.tencent.com/document/product/1823/130060),
  [enterprise professional](https://cloud.tencent.com/document/product/1823/130659)
  and [light](https://cloud.tencent.com/document/product/1823/131173) remain
  distinct unregistered SKUs, each with per-model protocol/qualification gaps.
  Personal uses `tc-code-latest`; enterprise uses `auto`, and light is
  auto-only. Guangzhou and Singapore have separate hosts, keys and allowlists;
  do not copy Guangzhou's Kimi K2.6/M2.7 eligibility to Singapore.
  The personal/Coding interactive-use restrictions are not enterprise API
  restrictions. Guangzhou retirements on **October 31** and **November 17,
  2026** are still future events, not cross-region removal evidence.

## 2026-10-19 incremental review

- Refreshed models.dev revision
  `6a843075ca9ce62e9a5138e1673b51447c96dd8d4ad352172d293958ee1a99fb`.
  The refresh initially retained all 54 supplement models. Artifact additions
  are `openrouter/unbiased/pareto-26.10` and
  `venice/deepseek-v4-1-flash-1017`; aggregator audit records do not create
  runtime routes. The Venice addition has not been independently confirmed
  against an authenticated endpoint; its upstream limits remain advisory.
- Rechecked the [OpenRouter public list](https://openrouter.ai/api/v1/models)
  at 2026-10-18 20:39 UTC. The new Pareto entry and five changed records
  (`~unbiased/pareto-latest`, `~deepseek/deepseek-flash-latest`,
  `deepseek/deepseek-v4.1-flash`, `z-ai/glm-5.3-flash`, and
  `deepseek/deepseek-v4-pro-0813`) match the advertised context or output
  changes. These are service metadata, not verified inference limits.
- The [Codex lifecycle](https://learn.chatgpt.com/docs/models) still recommends
  GPT-6.1 Sol / GPT-6 Luna where available and documents GPT-6 Astra; the six
  previously removed ChatGPT-sign-in IDs remain retired. Availability still
  depends on the account, plan, client, and workspace administrator.
- Correct Codex-specific defaults using OpenAI's
  [published Codex model metadata at revision 8c076942](https://github.com/openai/codex/blob/8c076942cb70fba8e5c4732c23f1faabc4aed484/codex-rs/models-manager/models.json).
  GPT-6.1 Sol and GPT-6 Luna have a default context of 272,000 tokens, not the
  general API's 1,050,000-token window. Promote these two existing Codex IDs
  from the supplement to reviewed built-ins, retaining the API entries and
  leaving unreported Codex output limits unset. The public metadata also
  specifies 272,000 for the three GPT-5.6 Sol/Terra/Luna defaults, correcting
  their stale 372,000 values. Retain the existing 95% effective-context policy;
  do not treat `max_context_window` as the default context. Local account
  metadata differs for GPT-6.1 Sol (500,000); it is account-scoped evidence,
  not a global default or proof of other accounts' entitlements. No credential
  or inference call was used for this check.
  The same published metadata supports `low/medium/high/xhigh/max` for both
  promoted Codex models and additionally `ultra` for GPT-6.1 Sol only.
  Preserve that distinction without changing general API reasoning options.
  Keep GPT-6 Astra first so promotion does not change the provider's preferred
  default model.
- Rechecked the [DeepSeek Responses guide](https://api-docs.deepseek.com/guides/responses_api/):
  `deepseek-flash` image input and `deepseek-v4-pro`-only server-side search
  remain consistent with the current model-specific routing. The refreshed
  upstream Flash display/description changes do not establish new subscription
  eligibility or justify copying general API limits into reviewed routes.
- The [Kilo public model list](https://api.kilo.ai/api/gateway/models) now
  advertises `kilo-auto/free` output up to 32,768 tokens, replacing 10,000.
  Its 256,000-token context, text-only input, and reasoning/tools remain
  unchanged. Update only the upper bound, leaving default output unset.
  The other three Kilo Auto routes and OpenRouter `auto` metadata are unchanged.
- The [TokenHub protocol matrix](https://cloud.tencent.com/document/product/1823/130079)
  now independently confirms 28 Responses IDs. Register only those reviewed
  IDs on `tencent-tokenhub@responses` at `https://tokenhub.tencentmaas.com/v1`;
  do not copy the Chat/Messages allowlist or infer new model capabilities.
  GLM-5.2 is marked compatibility mode. The
  [Responses guide](https://cloud.tencent.com/document/product/1823/135873)
  and [compatibility guide](https://cloud.tencent.com/document/product/1823/133813)
  require full-history `input` for models without `previous_response_id`
  support; use that conservative boundary for the endpoint, with function
  tools only, no server-side compaction or built-in web search.
  The compatibility guide confirms standard JSON responses as well as SSE.
  Keep JSON transport and send chronological full history with matching
  function `call_id` values, omitting `previous_response_id`.
- Independently rechecked `byteplus@coding`, `volcengine@coding/@plan`,
  `tencent-tokenhub@default/@messages`, and all three OpenCode Go endpoints:
  no other confirmed registered-route differences. BytePlus still confirms
  its own 13 Coding IDs, with GPT-OSS Chat-only; do not copy domestic Volcano
  IDs. Agent Plan's seven dated IDs remain unconfirmed rather than retired.
  OpenCode Go discovery still returns 37 IDs without protocol/capability
  fields; do not infer new static routes from it. Existing subscription
  sources and unresolved exact-ID evidence below remain applicable.
- Refine the Tencent subscription coverage gap into distinct SKUs:
  [personal general and Hy](https://cloud.tencent.com/document/product/1823/130060),
  [enterprise professional](https://cloud.tencent.com/document/product/1823/130659)
  in Guangzhou/Singapore, and
  [enterprise light](https://cloud.tencent.com/document/product/1823/131173)
  in both regions. Hy lists only `hy3`, `hy3-preview`, `hy3-202608`,
  `hy4-preview` without multimodal support; enterprise light lists only
  `auto`, not the professional allowlist. Published protocol URLs do not
  establish model-by-protocol subscription eligibility or Holon authorization.
  Personal automation restrictions must not be applied to enterprise API
  products. Coding Plan still confirms only `tc-code-latest` on Chat/Messages,
  not Responses. The professional Flash-0731 and M2.7 retirement dates are
  October 31 and November 17, 2026 respectively, not removals for this cycle.
  General API Singapore coverage is also still unregistered.
- Independently rechecked all registered China subscription variants:
  `dashscope@coding-plan/@coding-plan-intl/@token-plan`, `xiaomi@token-plan`,
  `stepfun@plan`, and MiniMax international/China M Plan and legacy Token Plan.
  No additional model change was confirmed. The
  [China Coding Plan list](https://help.aliyun.com/zh/model-studio/coding-plan)
  currently lists the same six exact versions as the international list;
  retained `qwen3-max-2026-01-23`, `qwen3-coder-next`, `qwen3-coder-plus`, and
  `glm-4.7` lack current-list eligibility evidence, not affirmative retirement
  evidence. Token Plan eligibility must use the union of
  [personal](https://help.aliyun.com/zh/model-studio/token-plan-personal-overview)
  and [team](https://help.aliyun.com/zh/model-studio/token-plan-team-overview)
  lists. Its `deepseek-v3.2` and undated `deepseek-v4-flash`, plus the six
  historical supplement routes, still lack exact-ID eligibility evidence.
  No historical route was removed on absence alone.
- The [MiniMax lifecycle](https://platform.minimax.io/docs/guides/models-intro.md)
  reaches its **2026-10-19** M2.5/M2.7 subscription migration date in this
  Beijing cycle: requests redirect to M3.1 Flash Preview, not a reason to
  delete old IDs. General API retirement remains **2026-11-18**. Xiaomi's
  announced V2.5 final stop remains **2026-10-21 10:00 Beijing time**.
  Z.AI/BigModel's separate Coding Plan key/alternative protocol gaps remain
  disclosed below; no new `coding-plan` endpoint was inferred or registered.

## 2026-10-18 incremental review

- Refreshed models.dev revision
  `dae7c0c79d38964b123dd0cc8c64a4520d6d61816950f9ca8928bbbeab79dd85`.
  The supplement retains the same 54 models and existing endpoint routes.
  Artifact-only additions are two OpenRouter and three Together records; no
  aggregator runtime routes are automatically added.
- The [OpenRouter public model list](https://openrouter.ai/api/v1/models),
  rechecked at 2026-10-17 20:36 UTC, agrees with all seven added/changed
  OpenRouter records' context and output limits, including the five output-limit
  corrections. The [Together serverless catalog](https://docs.together.ai/docs/serverless/models)
  returned HTTP 403 during this check. Its three additions remain secondary
  models.dev audit data, not independently verified service support or limits.
- Rechecked the [OpenCode Go protocol table](https://opencode.ai/v2/docs/console/go/)
  and [public model list](https://opencode.ai/inference/go/v1/models):
  all currently documented non-Gemini routes are already covered. Do not infer
  retirement of older IDs or route Gemini's native protocol through Chat.
- Rechecked the [Codex model lifecycle](https://learn.chatgpt.com/docs/models).
  The recommended `gpt-6.1-sol`/`gpt-6-luna`, documented `gpt-6-astra`, and six
  retired ChatGPT-sign-in IDs are already covered. Account/client availability
  still requires its own entitlement; API metadata does not grant Codex access.
- MiniMax's [international M Plan](https://platform.minimax.io/docs/m-plan/intro),
  [China M Plan](https://platform.minimax.cn/docs/m-plan/intro), and
  [legacy Token Plan notice](https://platform.minimax.io/docs/m-plan/token-plan-notice.md)
  explicitly cover `MiniMax-M3.1-Flash-Preview`.
  The [Anthropic API reference](https://platform.minimax.io/docs/api-reference/text-anthropic-api.md)
  limits its current eligibility to M Plan / MiniMax Code, states an exact
  1,000,000-token context, image/video input, and five thinking efforts
  (`low`, `medium`, `high`, `xhigh`, `max`; not disabled). Output maximum remains
  unknown: neither the older M3 limit nor example request sizes establish it.
  Keep this model off the ordinary `minimax@default` API route. International
  and China subscription routes require separate, explicit credentials;
  [China quickstart](https://platform.minimax.cn/docs/m-plan/quickstart) confirms
  `api.minimax.cn`, not an inferred regional alias.
  [Model lifecycle](https://platform.minimax.io/docs/guides/models-intro)
  schedules M2.5/M2.7 subscription migration from **2026-10-19** and general API
  retirement on **2026-11-18**. Neither has happened as of this review; retain
  existing models and do not infer every legacy ID's new subscription eligibility.
- [International DashScope Coding Plan](https://www.alibabacloud.com/help/en/model-studio/coding-plan)
  directly documents the `coding-intl.dashscope.aliyuncs.com` Chat/Anthropic bases
  and six exact IDs: `qwen3.7-plus`, `qwen3.6-plus`, `qwen3.5-plus`, `kimi-k2.5`,
  `glm-5`, `MiniMax-M2.5`. The first four explicitly accept images.
  Add only that allowlist on a separately keyed Anthropic endpoint; leave exact
  token limits and effort controls unset, rather than copy China Token Plan
  metadata or its larger allowlist.
  The [international Token Plan team overview](https://www.alibabacloud.com/help/en/model-studio/token-plan-team-overview)
  confirms a separate product but exposes its exact bases only in the account
  console. This remains an unregistered coverage gap; do not guess its host.
- [China Coding Plan](https://help.aliyun.com/zh/model-studio/coding-plan) and
  [Token Plan](https://help.aliyun.com/zh/model-studio/token-plan-personal-overview)
  provided no newly confirmed model or hard-limit changes relative to the
  existing reviewed routes. Previously recorded unsupported-evidence routes
  remain explicitly unresolved, not newly verified. Token Plan's old
  `qwen3.8-max-preview` ID remains compatible; its separate decision interface
  is not a normal chat model.
- [Xiaomi Token Plan integration](https://mimo.mi.com/docs/en-US/tokenplan/integration/opencode)
  confirms existing V2.6 Pro/Flash limits and images. Its Singapore Token Plan
  host is a documented regional coverage gap, not proof that every China route
  is also available there. The [retirement notice](https://mimo.mi.com/docs/en-US/updates/deprecate)
  stops old V2.5 IDs at **2026-10-21 10:00 UTC+8**, so retain them now; no new
  evidence establishes V2.6 Pro Ultraspeed subscription eligibility.
- [Step Plan](https://platform.stepfun.com/docs/zh/step-plan/integrations/reasoning-api.md)
  still lists the existing five models, including the separate router.
  [Messages constraints](https://platform.stepfun.com/docs/zh/api-reference/chat/messages-create.md)
  prohibit router images/documents and built-in search and ignore its effort.
  Do not reinterpret `250K` or `1M` prose as newly confirmed exact integers.
- [Z.AI](https://docs.z.ai/devpack/latest-model.md) and
  [BigModel](https://docs.bigmodel.cn/cn/coding-plan/latest-model.md) continue to
  confirm GLM5.3/Flash with existing modality and effort boundaries. Their
  Anthropic bases are already registered; their documented Responses/Chat
  subscription alternatives are not yet separately registered.
  The [Z.AI](https://docs.z.ai/devpack/notice/api-key-management.md) and
  [BigModel](https://docs.bigmodel.cn/cn/coding-plan/notice/api-key-management.md)
  key-classification notices, effective **2026-10-16**, make key type a billing
  boundary. A shared Anthropic URL alone cannot establish subscription
  entitlement or make every default API model subscription-eligible.
- [DeepSeek Responses](https://api-docs.deepseek.com/guides/responses_api/)
  confirms existing Flash image input and V4 Pro-only built-in search. The
  exact model allowlist and official-URL search isolation are already covered;
  unconfirmed Flash token limits remain unset.
- [BytePlus Coding Plan](https://docs.byteplus.com/en/docs/modelark/coding-plan-personal-plan-overview)
  independently confirms reasoning for `glm-5.1`, `kimi-k2.5`, `gpt-oss-120b`;
  correct these conservative capability omissions without inventing effort
  controls or exact limits from its `k` values.
  Its [OpenCode integration](https://docs.byteplus.com/en/docs/modelark/coding-plan-personal-ai-opencode)
  also documents Responses/Messages alternatives, but **GPT-OSS is Chat-only**.
  These alternative protocol endpoints are not yet separately registered;
  never apply the whole Chat allowlist to them. The candidate BytePlus Agent
  Plan page returned navigation without a readable body, so its eligibility,
  bases and model list remain unknown.
- The current [Volcengine Coding overview](https://ark.volcengine.com/region:cn-beijing/docs/coding-plan-personal-plan-overview)
  explicitly supports Kimi K2.7 Code images; enable that capability only on
  `coding`, not on `plan` or the general API.
  The [Agent Plan overview](https://docs.volcengine.com/docs/ark/agent-plan-personal-plan-overview?lang=zh)
  is readable again this cycle, superseding the previous fetch gap.
  Its [own integration guide](https://ark.volcengine.com/region:cn-beijing/docs/agent-plan-personal-opencode)
  independently confirms `glm-latest`, so add the alias to `plan` without
  copying Coding eligibility. Kimi K3 still requires Medium/Large/Max there.
  Both products document Chat/Messages alternatives to the registered Responses
  endpoints, but those alternatives are not yet separately registered.
  Continue treating `k`-unit limits as inexact; example client settings are
  not service hard limits, and the two products' keys are not interchangeable.
- Tencent [Coding](https://cloud.tencent.com/document/product/1772/128947),
  [personal Token Plan](https://cloud.tencent.com/document/product/1823/130060),
  and [enterprise regional Token Plans](https://cloud.tencent.com/document/product/1823/130659)
  are separate coverage gaps: the current TokenHub default/messages endpoints
  are **not** any of these subscription routes.
  Coding currently explicitly lists `tc-code-latest`, no native multimodal
  support, and Chat/Messages, not confirmed Responses.
  Personal Token Plan uses lkeap for Chat/Messages and tokenhub for Responses.
  Enterprise Guangzhou/Singapore have distinct hosts and model allowlists;
  enterprise `auto` must not be confused with personal `tc-code-latest`.
  Precise per-model subscription limits and protocol compatibility are not
  established by the general API matrix, so do not auto-register those routes
  from models.dev or generic TokenHub metadata.
  Future retirements (Guangzhou DeepSeek Flash-0731 **2026-10-31**, MiniMax M2.7
  **2026-11-17**) have not happened yet and are not cross-region facts.
  Personal plan terms restrict scripts/self-hosted backends/noninteractive
  batch use: protocol compatibility is not permission for arbitrary Holon
  headless automation. Account/tier/usage eligibility remains the user's
  responsibility; no paid or credential-based availability checks were made.

## 2026-10-17 incremental review

- Rechecked the official [OpenCode Go protocol table](https://opencode.ai/v2/docs/console/go/)
  and its [public model list](https://opencode.ai/inference/go/v1/models).
  Add the exact Chat IDs `step-5-preview` and `beam-free`; do not alias them to
  `step-5-preview-free` or `cat-jam-free`, or infer retirement of those older IDs.
  Their advisory limits and capability flags come from the refreshed
  **Go-specific** models.dev records, not the older IDs or a vendor API:
  Step 5 Preview has context/output `1000000/65536` with image input; Beam Free
  has `1048576/131072` with text input. Both advertise reasoning and tool calls.
  These are secondary catalog specifications, not independently tested service
  hard limits. Beam Free is free for a limited time and has regional exclusions.
- Rechecked the [Codex model lifecycle](https://learn.chatgpt.com/docs/models).
  The recommended `gpt-6.1-sol`/`gpt-6-luna` entries and six retired
  ChatGPT-sign-in IDs are already covered. No further Codex change was confirmed;
  model selection still does not grant account access.
- Refreshed models.dev revision
  `f11359f4b3df31af3e62211d3585e8eec01c3c9dc88d9997d413621159335eeb`.
  Aggregator audit data adds four OpenRouter and three Venice records and changes
  five OpenRouter output limits; it does not auto-draft aggregator runtime routes.
  The [OpenRouter public API](https://openrouter.ai/api/v1/models), rechecked at
  2026-10-17 02:17 UTC, agrees with all nine changed/added OpenRouter records'
  context/output values. The earlier DeepSeek output-limit discrepancy belonged
  to an intermediate refresh, not this revision's diff; no runtime override is
  installed.

### Other special endpoints rechecked

| Endpoint | Current decision and remaining evidence boundary |
| --- | --- |
| `tencent-tokenhub@default`, `@messages` | The [official protocol matrix](https://cloud.tencent.com/document/product/1823/130079) confirms Chat and Messages for 21 previously Chat-only or missing IDs, including `deepseek-v4.1-flash` and `step-5-preview`. Add their missing routes without inferring integer limits or capabilities. The matrix explicitly excludes Messages for `hy-mt2-pro`, `hy-mt2-plus`, and `hy-mt2-lite`; retain only their Chat routes. The two new IDs are absent from the [general model table](https://cloud.tencent.com/document/product/1823/130078), a source discrepancy, not an account-availability test. `glm-5v-turbo` is upcoming retirement, not retired. |
| `deepseek@responses` | The [Responses guide](https://api-docs.deepseek.com/guides/responses_api/) explicitly documents `deepseek-flash` and image input through Responses. Register that exact ID on Responses only, with model-level image input; leave unpublished integer limits unset rather than inheriting V4 specifications. `deepseek-v4-flash` and `deepseek-v4-pro` remain non-vision models. The manifest uses an exact allowlist; its shared image ceiling permits Flash vision but does not assert vision for every model, and its limit ceilings do not supply missing model limits. Built-in `web_search` remains exclusive to `deepseek-v4-pro`, respecting configured opt-out; Flash ignores it. Stateless restrictions remain. |
| `dashscope@coding-plan`, `@token-plan` | Existing supplement routes for `kimi-k3`, `qwen3.7-flash`, and `qwen3.8-omni-flash` remain **unconfirmed on each endpoint** (six routes), not newly verified additions. Preserve them pending affirmative removal evidence; the [Coding list](https://help.aliyun.com/zh/model-studio/coding-plan) does not establish their eligibility. Add the independently documented Token Plan `auto` router conservatively; do not inherit its underlying models' capabilities or integer limits. Retain the [personal](https://help.aliyun.com/zh/model-studio/token-plan-personal-overview)/[team](https://help.aliyun.com/zh/model-studio/token-plan-team-overview) eligibility union. `decision-model-preview` requires a [dedicated systemone endpoint](https://help.aliyun.com/zh/model-studio/token-plan-decision-model), not an ordinary chat route. |
| `xiaomi@token-plan` | Reconfirmed existing V2.6 Pro/Flash exact limits `1048576/131072` and image support from the [OpenCode example](https://mimo.mi.com/docs/en-US/tokenplan/integration/opencode), and the [Codex Responses base](https://mimo.mi.com/docs/en-US/tokenplan/integration/codex-configuration). Preserve both V2.5 IDs until the [announced stop](https://mimo.mi.com/docs/en-US/updates/deprecate) on **October 21, 2026, 10:00 Beijing time**. They currently redirect to V2.6; the announcement disagrees internally on the October 14 redirect start hour, not the final stop time. No additional Ultraspeed subscription eligibility was established. |
| `stepfun@plan` | The [plan integration](https://platform.stepfun.com/docs/zh/step-plan/integrations/reasoning-api.md) independently confirms `step-router-v1`. Register it as a text-only router, without inheriting underlying vision or reasoning-effort controls. The [Chat](https://platform.stepfun.com/docs/zh/api-reference/chat/chat-completion-create.md)/[Messages](https://platform.stepfun.com/docs/zh/api-reference/chat/messages-create.md) restrictions prohibit image/document input and `web_search`, cap output at published `250K`, and ignore `output_config.effort`. Exact integer context/output limits remain unset rather than guessing the meaning of `K`. Existing four plan models remain. |
| `byteplus@coding` | [Quick start](https://docs.byteplus.com/en/docs/modelark/coding-plan-personal-get-started) confirms the existing 13 IDs; no retirement was established. Enable vision for `dola-seed-2.0-code` and `bytedance-seed-code`, explicitly marked “Multimodal visual understanding” in the [overview](https://docs.byteplus.com/en/docs/modelark/coding-plan-personal-plan-overview) model table. This fixes a conservative baseline omission, not an October 17 release. Keep this review distinct from Volcengine. |
| `volcengine@coding` | [Quick start](https://docs.volcengine.com/docs/ark/coding-plan-personal-get-started?lang=zh) (updated October 13)/[overview](https://docs.volcengine.com/docs/ark/coding-plan-personal-plan-overview?lang=zh) confirm the existing model names and the `glm-latest` alias for GLM-5.3. Add the alias only to Coding with unknown integer limits; do not infer Agent Plan eligibility. `kimi-k2.7-code` is still upcoming retirement, not removed. Kimi K3 requires thinking; Pro is recommended for Coding, not a hard tier restriction. GLM-5.3 publishes `1024k/128k`; existing integer values are conservative defaults, not newly verified service limits. |
| `volcengine@plan` | **Current verification incomplete:** the [overview](https://docs.volcengine.com/docs/ark/agent-plan-personal-plan-overview?lang=zh) and [quick start](https://www.volcengine.com/docs/82379/2373738) returned error shells, not current model-list bodies. Preserve the October 16 evidence and seven unconfirmed dated routes below. Do not claim “unchanged” or substitute Coding eligibility. |

## 2026-10-16 decisions and unresolved evidence

| Endpoint | Review result | Boundary / unresolved evidence |
| --- | --- | --- |
| `openai-codex` | Remove six retired ChatGPT-sign-in IDs from static definitions and supplement projection: `gpt-5.2`, `gpt-5.3-codex`, `gpt-5.3-codex-spark`, `gpt-5.4`, `gpt-5.4-mini`, `gpt-5.5`. | API-key models remain. Current GPT-6 models already exist; catalog eligibility does not establish account access. [Official model lifecycle](https://learn.chatgpt.com/docs/models). |
| `dashscope@token-plan` | Add `glm-5.3`, `deepseek-v4.1-flash`, `deepseek-v4-pro-0813`; retain the union of personal/team eligibility. | Limits/tools for these additions come from the endpoint-specific `alibaba-token-plan-cn` models.dev snapshot, **not** confirmed official hard limits. [Personal](https://help.aliyun.com/zh/model-studio/token-plan-personal-overview), [team](https://help.aliyun.com/zh/model-studio/token-plan-team-overview). |
| `dashscope@coding-plan` | No automatic additions from either the API or Token Plan lists. | `kimi-k3`, `qwen3.7-flash`, `qwen3.8-omni-flash` are not established as eligible. Absence is not retirement. [Coding Plan](https://help.aliyun.com/zh/model-studio/coding-plan). |
| `xiaomi@token-plan` | V2.6 Flash/Pro routes already exist in the baseline. Remove the unsupported baseline V2.6 Pro Ultraspeed subscription route, preserving its standard API model. | V2.6 Pro Ultraspeed lacks subscription-route evidence: the supported-model list omits it, and the Desktop FAQ says current Token Plan tiers do not include it. That FAQ concerns Desktop integration, not observed rejection by every Token Plan API endpoint; do not auto-expand routes or infer model retirement. V2.5 Pro Ultraspeed eligibility is merely unconfirmed. Recheck the announced V2.5 transition on October 21, 2026, 10:00 Beijing time. [Integration](https://mimo.mi.com/docs/en-US/tokenplan/integration/opencode), [FAQ](https://mimo.mi.com/docs/en-US/quick-start/faq/token-plan/desktop-guide). |
| `stepfun@plan` | Step 5 already exists; no duplicate addition. | Router is deferred: its API restrictions must not inherit vision/reasoning from its underlying models. [Plan integration](https://platform.stepfun.com/docs/zh/step-plan/integrations/reasoning-api.md), [Router API](https://platform.stepfun.com/docs/zh/api-reference/chat/messages-create.md). |
| `byteplus@coding` | Add only the independently documented BytePlus Coding IDs, not Volcengine names or dated IDs. | Coding base is `/api/coding/v3`; `/api/v3` incurs separate charges. Retain unknown exact integer limits as unset. V4 Flash/Pro remain preview in this offering. [Quick start](https://docs.byteplus.com/en/docs/ModelArk/1928261), [overview](https://docs.byteplus.com/en/docs/ModelArk/1925114). |
| `volcengine@coding` | Add nine missing subscription IDs; preserve existing IDs, including `ark-code-latest`. `Auto` is a console choice, not a model ID. | Use Coding evidence independently of Agent Plan. Do not switch to paid `/api/v3`. [Quick start](https://docs.volcengine.com/docs/ark/coding-plan-personal-get-started?lang=zh), [overview](https://docs.volcengine.com/docs/ark/coding-plan-personal-plan-overview?lang=zh). |
| `volcengine@plan` | Independently confirm the same nine additions in the Agent Plan table. | Kimi K3 requires Medium/Large/Max, not Small. `kimi-k2.7-code` is **upcoming** retirement, not removed. Plan keys are distinct from Coding keys. Keep existing OpenAI Responses transport; this review did not establish a transport regression. [Overview](https://docs.volcengine.com/docs/ark/agent-plan-personal-plan-overview?lang=zh), [quick start](https://www.volcengine.com/docs/82379/2373738). |
| `opencode-go` default / `messages` / `responses` | Follow the current per-model protocol table; add Responses rather than send those IDs through Chat. Use published `/inference/go/openai/v1` and `/inference/go/anthropic/v1` bases. | Existing IDs missing from the new table are not automatically deleted. New model limits/capabilities may use the **Go-specific** models.dev snapshot as secondary evidence, not vendor API metadata. Google-only Gemini and entries without sufficient metadata are deferred. Clients must preserve a stable session ID and identify their application via User-Agent. [Protocol table](https://opencode.ai/v2/docs/console/go/), [public IDs](https://opencode.ai/inference/go/v1/models). |
| `tencent-tokenhub` default / `messages` | Add 19 newly confirmed language-model IDs to Chat only. Retain existing DeepSeek IDs, including Tencent's dated and slash-qualified IDs. | The general table is not a per-model Messages matrix. New exact limits/capabilities remain unset; do not infer native vendor limits or structured-output support. `/v1/models` requires a key and was not called. [API/model table](https://cloud.tencent.com/document/product/1823/130078), [Messages guide](https://cloud.tencent.com/document/product/1823/135874). |
| `deepseek@responses` | Remove incorrect built-in web-search advertisement; keep the existing stateless transport contract. | Officially supports function tools and custom `apply_patch`, ignores built-in tools and `parallel_tool_calls`. `deepseek-flash` image examples do not establish new image support for every existing versioned ID. [Responses guide](https://api-docs.deepseek.com/guides/responses_api/). |

## Volcengine subscription additions

Both lists independently establish these IDs:
`doubao-seed-evolving`, `doubao-seed-2.1-pro`, `doubao-seed-2.1-lite`,
`doubao-seed-2.0-mini`, `minimax-m3`, `glm-5.3-flash`,
`deepseek-v4.1-flash`, `kimi-k2.8-preview`, `kimi-k3`.
This does not add their default API routes.

### Historical Agent Plan routes: support unconfirmed

The supplemental read-only review found exact subscription-name evidence for
`doubao-seed-evolving` in all four tiers. It did not establish that these
seven existing dated API IDs are accepted as Agent Plan model names:
`deepseek-v4-flash-ga-260731`, `deepseek-v4-pro-ga-260813`,
`doubao-seed-2-1-pro-260628`, `doubao-seed-2-1-turbo-260628`,
`doubao-seed-character-260628`, `glm-5-2-260617`, and
`glm-5-3-flash-260828`.

The matrix uses subscription aliases such as `deepseek-v4-flash`,
`deepseek-v4-pro`, `doubao-seed-2.1-pro`, and `glm-5.3-flash`, not those
dated API IDs. Preserve the historical routes pending exact-ID evidence;
absence from the matrix is not proof of rejection or retirement. The
quick start requires matrix model names, an Agent Plan key, and `/api/plan`.
Do not substitute default API IDs or a Coding key. See the Agent Plan
overview and quick-start sources in the endpoint table above.

The published Agent Plan context/output values are retained here in their
original units rather than guessing whether `k` means 1000 or 1024:

| Model | Context / output |
| --- | --- |
| Seed 2.0 Mini | 256k / 128k |
| Seed 2.1 Pro, Seed 2.1 Lite, Seed Evolving | 1024k / 256k |
| MiniMax M3, GLM-5.3, GLM-5.3 Flash, Kimi K3 | 1024k / 128k |
| DeepSeek V4 Flash, V4 Pro, V4.1 Flash | 1024k / 384k |
| Kimi K2.8 Preview | 1024k / 1024k |
| Kimi K2.7 Code (upcoming retirement) | 256k / 32k |

New records leave exact integer limits unset. Existing conservative limits are
not relabeled as newly verified hard limits. The Coding overview independently
confirms vision for MiniMax M3, Kimi K2.8 Preview/K3, GLM-5.3 Flash and DeepSeek
V4.1 Flash; it also confirms Kimi K3 thinking cannot be disabled.

## OpenCode Go discovery boundary

The public model list is `/inference/go/v1/models`, independently of the
`/inference/go/openai/v1` inference base. An unauthenticated GET returned 37
model IDs; appending `/models` to the inference base returned HTTP 404.
Discovery-only models retain their decoded endpoint during runtime route
enumeration, resolution, and vision candidate selection. Explicitly reviewed
built-in routes still take precedence over discovered metadata.

## Other evidence conflicts

Z.AI's GLM-5.2/5.3 model documentation says output `128K`, while the current
OpenRouter model endpoint reports substantially larger values for several IDs.
Keep the aggregator audit data and disclose the conflict; do not install a
speculative runtime override or claim an inference validation was performed.
