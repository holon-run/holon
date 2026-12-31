# Capacity review: 2026-10-25

This record supports the initial route metadata coverage baseline. Existing
unchanged catalog facts are preserved, not newly certified as vendor hard
limits. An upstream candidate is evidence to review, not permission to change
an endpoint, region, subscription entitlement, or runtime output policy.

## Incremental review: 2027-01-01

Pinned payload: SHA-256
`70fc8abfa3c8d8d1ccde01e0741ee4be7d3ec82dee01eecaa242cc1dd40d7288`,
7,576,767 bytes, sampled December 31, 2026 20:32 UTC (January 1, 2027
04:32 Beijing), against main `53cff14cef70`. Pinned refresh (with
`--supplement-path`): 17 drafted / 65 retained / 1 removed / 137 deferred.
Coverage stays 619 → 619 routes (zero additions, zero removals); the
supplement ledger remains 66 models / 17 routes. Validate at the checked-in
baseline remains valid with 0 stale mappings; `metadata-review.json` is
unchanged.

The pinned payload contains 10,941 upstream model IDs across 330 providers
(23 mapped / 307 unmapped). All seventeen drafted candidates repeat
previously declined classes: five Macaron V1.1 variants, seven OpenAI
healthcare variants, `gemini-4-argon`, `stepaudio-3-chat`, and three dated
Volcengine Ark IDs including `kimi-k3-2-flash-261221`. The
`openai/gpt-realtime-2.1` MissingUpstream removal is rejected a twenty-second
time; OpenAI's official model page still lists the live 128,000-context /
32,000-output Realtime-only model and its deprecation table has no row for
it. The isolated draft also carries retained-entry field drift on fourteen
models, all declined without same-endpoint evidence:

- Description-only upstream drift: `dashscope/kimi-k3`,
  `deepseek/deepseek-v4-flash-vision-exp`, `gemini/gemini-flash-latest`, and
  `moonshot/kimi-k3.1-pro-highspeed`.
- `dashscope/kimi-k3.1-pro-prime` proposes 1,048,576 context / 1,048,576
  default and maximum output (plus 996,147 auto-compaction); it stays
  unknown until the Anthropic-compatible endpoint publishes exact capacity.
- `gemini/gemini-4-carbon` proposes 65,536 default/maximum output; the route
  keeps 32,768 under the direct non-streaming GenerateContent long-decode
  contract, where calls without a continuation token are capped at 32,768.
- `stepfun/deepseek-v4.1-flash` proposes a 384,000 default output; StepFun's
  docs were a 404 / JavaScript shell and publish no exact integer, so the
  unknown default stays.
- Volcengine drift (`deepseek-v4-flash-ga-260731`,
  `deepseek-v4-pro-ga-260813`, `doubao-seed-2-1-pro-260628`,
  `doubao-seed-2-1-turbo-260628`, `doubao-seed-character-260628`,
  `glm-5-2-260617`, `glm-5-3-flash-260828`) proposes 1,048,576 context /
  393,216 output on the DeepSeek entries, 262,144 context/output on
  `doubao-seed-2-1-pro-260628` and `doubao-seed-2-1-turbo-260628`,
  131,072 context / 32,768 output on `doubao-seed-character-260628`,
  1,048,576 context / 131,072 output on the GLM entries, and remapped
  `reasoning_effort_options`. Volcengine's official pages were JavaScript
  shells this cycle; the existing reviewed capacity and effort fields stay.

- No other capacity fact changes. Kimi Code Plan keeps its **2027-01-12
  20:00 (UTC+8)** removal for K2.8 Preview / K2.7 Code Highspeed and
  `k3.2-flash` still lacks output/plan-protocol fields; Moonshot's general
  API still gives only "planned retirement at the end of December 2026"
  without an exact effective time, so its routes stay. Tencent Notice 2632
  keeps **2027-01-22 00:00 Beijing** for `deepseek-v4.1-flash-1017` /
  `deepseek-v4.1-flash`; Notice 2636 keeps the same-ID `hy4-flash` upgrade;
  Tencent TokenHub's model and announcement pages returned JavaScript or
  challenge shells, so the **2027-01-07 00:00 Beijing** removal for
  `kimi-k2.6` / `kimi-k2.7-code` / `kimi-k2.7-code-highspeed` could not be
  re-confirmed and the existing record stays. Qianfan's retirement table
  still has the six **2026-12-31** entries (already removed yesterday) and no
  2027 additions; Volcengine's JS-shell pages could not re-confirm
  `glm-5.3` **2027-01-05 14:00 (UTC+8)**, `kimi-k2.8-preview` /
  `deepseek-v4-flash` **2027-01-06 14:00 (UTC+8)**, or general-Ark
  `doubao-seed-2-0-pro-260215` **2027-01-22 14:00 (UTC+8)**, so those
  existing records stay unchanged.
- OpenAI Codex's model page confirms `gpt-5.6-sol` / `gpt-5.6-terra` picker
  removal and December 23 automatic thread switching, but no API shutdown
  and API-key sessions are unaffected; `openai-codex@default` routes stay.
  `openai/gpt-image-2` retains **2027-02-10** with no Holon route;
  `claude-opus-4-5-20251101` retains **2027-01-22** with no Holon route;
  `gemini-3.1-flash-tts-preview` retains **2027-01-30** with no route.
- Registered Anthropic, Gemini, and xAI routes remain Active/listed with no
  new retirements or exact-capacity changes. OpenRouter's aggregate
  `openrouter/auto` 2,000,000 context / 65,536 top-provider completion are
  not copied. OpenCode Go's live runtime discovery list has 40 IDs (from 42)
  and still includes `kimi-k3.2-flash`, `gemini-4-argon`, and `grok-4.7`;
  absent `hy3`, `beam-free`, and `muse-spark-*` remain unconfirmed, and
  discovery limits are not copied. Mistral, Venice, Fireworks, and Together
  remain unreachable (TLS reset / 401 / 403) and unconfirmed rather than
  retired; Cohere's official model page shows 28 Live models and no Holon
  route; Copilot still lists Grok 4.5. DashScope `glm-5.2-fast-preview`
  stays deferred, and Zhipu Coding Plan `glm-5.4`, DashScope Token Plan,
  MiniMax M Plan, StepFun `stepaudio-3-chat`, BytePlus, Xiaomi Token Plan,
  and the builtin-capacity candidates keep their existing decisions.

## Incremental review: 2026-12-31

Pinned payload: SHA-256
`5e09c7f7c34be843f9cfa6b46c3cd9ff34e9593467281e4f93b51de5307ba9ea`,
7,539,267 bytes, sampled December 30, 2026 20:33 UTC (December 31, 2026
04:33 Beijing), against main `5f48647738b7`. Pinned refresh (with
`--supplement-path`): 17 drafted / 65 retained / 1 removed / 137 deferred.
Coverage moves 625 → 619 routes (six removals, zero additions); the
supplement ledger remains 66 models / 17 routes. Validate at the updated
baseline: 1087 mapped models, stale=0. `metadata-review.json` drops only the
six removed `qianfan@default` route records generated from the builtin
snapshot; no new capacity review entry is added.

The pinned payload contains 10,895 upstream model IDs across 330 providers
(23 mapped / 307 unmapped). All seventeen drafted candidates repeat
previously declined classes: five Macaron V1.1 variants, seven OpenAI
healthcare variants, `gemini-4-argon`, `stepaudio-3-chat`, and three dated
Volcengine Ark IDs including `kimi-k3-2-flash-261221`. The
`openai/gpt-realtime-2.1` MissingUpstream removal is rejected a twenty-first
time; OpenAI's official model page still lists the live 128,000-context /
32,000-output `Realtime v1` model.

- Retired six expired Qianfan models and their `qianfan@default` routes:
  `glm-5.2`, `glm-5.1`, `qwen3.5-397b-a17b`, `qwen3.5-122b-a10b`,
  `qwen3.5-27b`, and `qwen3.5-35b-a3b`. Qianfan's
  [retirement mechanism page](https://cloud.baidu.com/doc/qianfan/s/zmh4stou3)
  (updated December 3, 2026) sets all six retirements to **2026-12-31**
  (GLM models to `GLM-5.4`; Qwen models to `ERNIE-5.5-Flash-Preview`), and the
  date is now effective in Beijing. The official
  [model table](https://cloud.baidu.com/doc/qianfan/s/rmh4stp0j) no longer
  lists either GLM ID; its continued Qwen rows are not a postponement notice,
  while the dated retirement table is affirmative. This removes six builtin
  model entries and six routes. `qianfan@default/glm-5.4` is already
  registered and no other endpoint's same-model route changes. The Qwen
  successors are named as `ERNIE-5.5-Flash-Preview`, but no unregistered
  Holon route is inferred from the successor column.
- No other capacity fact changes. Tencent Notice 2632 still sets
  `deepseek-v4.1-flash-1017` / `deepseek-v4.1-flash` retirement for
  **2027-01-22 00:00 Beijing**; Notice 2636 records the same-ID
  `hy4-flash` upgrade and the sample shorthand (`1M` / `960k` / `64k`) is not
  converted to exact integers. Tencent TokenHub keeps `kimi-k2.6`,
  `kimi-k2.7-code`, and `kimi-k2.7-code-highspeed` until **2027-01-07
  00:00 Beijing**. Volcengine Coding Plan keeps `glm-5.3` until **2027-01-05
  14:00 (UTC+8)** and `kimi-k2.8-preview` / `deepseek-v4-flash` until
  **2027-01-06 14:00 (UTC+8)**; dated general-Ark IDs are not plan aliases.
  `glm-5.4`, `glm-5.3-flash`, `kimi-k3.2-flash`, and `kimi-k3.1-pro` retain
  reviewed plan facts; abbreviated sample values do not establish new exact
  ceilings.
- Kimi Code Plan keeps K2.8 Preview / K2.7 Code Highspeed removal at
  **2027-01-12 20:00 (UTC+8)**. Moonshot's general API retains only the
  "planned retirement at the end of December 2026" wording with no exact
  effective time, so its routes and facts stay. OpenCode Go's live list is
  runtime discovery: its 42 entries confirm `kimi-k3.2-flash` and
  `gemini-4-argon` but do not establish retirements for absent `hy3`,
  `beam-free`, or `muse-spark-*`.
- OpenAI Codex's model page confirms `gpt-5.6-sol` / `gpt-5.6-terra` picker
  removal and automatic thread switching on December 23, but announces no
  API shutdown and API-key sessions are unaffected; `openai-codex@default`
  routes stay pending a settled recheck. `openai/gpt-image-2` has a published
  **2027-02-10** shutdown date, and `claude-opus-4-5-20251101` retains its
  **2027-01-22** retirement date; neither has a Holon route. Anthropic's
  current family table confirms 1M context / 128K output for Fable 5.2,
  Opus 5.6, Sonnet 5.6, and Haiku 5.5; Gemini's official page confirms
  `gemini-4-argon` automatic routing to Carbon and Carbon's streaming/default
  65,536 vs non-streaming 32,768 single-hop output distinction. Those
  existing routes keep their reviewed facts unless separately reviewed.
- DashScope `glm-5.2-fast-preview` stays deferred (Messages page omission and
  unsupported `reasoning_effort`), and Macaron variants still have no official
  endpoint specification. Zhipu Coding Plan's `glm-5.4`, DashScope Token Plan
  memberships, and MiniMax M Plan keep existing facts without a new exact plan
  limit table; unassociated plan providers remain unregistered. StepFun
  `stepaudio-3-chat` remains rejected as an audio conversation model, and
  BytePlus / Xiaomi Token Plan still expose JavaScript shells with no new
  endpoint evidence.
- Mistral and Venice official endpoints remain unreachable (TLS reset);
  Fireworks (`401`) and Together (`403`) are also unreachable, and Copilot's
  `grok-4.5` deletion is not supported by its official still-live table. Their
  sample changes and deletions remain unconfirmed, not retirements. The
  builtin-capacity candidates (Chutes, Fireworks, Hugging Face, NVIDIA,
  Together, and the other reviewed rows) still lack same-endpoint exact
  capacity evidence; no unknown capacity is guessed. OpenRouter's aggregate
  `openrouter/auto` numbers are not copied into a fixed endpoint ceiling.

## Incremental review: 2026-12-30

Pinned payload: SHA-256
`ac78e5a3fc5498f0adba8d9dc658e48615c8d743af4b2eda2ecb4fd43f01f8fb`,
7,535,912 bytes, sampled December 29, 2026 20:33 UTC (December 30, 2026
04:33 Beijing), against main `b062c34b46b3`. Pinned refresh (with
`--supplement-path`): 17 drafted / 66 retained / 1 removed / 137 deferred.
Coverage moves 628 → 625 routes (three removals, zero additions); the
supplement ledger remains 67 models. Validate at the updated baseline:
1087 mapped models, stale=0; supplement 67 models. `metadata-review.json`
drops only the three removed `hy3` route records generated from the
snapshot; no new capacity review entry is added.

The upstream snapshot grew from the December 29 pin (10,876 → 10,899
upstream model IDs across 330 providers; 23 mapped / 307 unmapped providers).
Sixteen of the seventeen drafted candidates repeat previously declined
classes (five Macaron V1.1 international variants, seven OpenAI healthcare
variants, `gemini-4-argon`, `stepaudio-3-chat`, and the two Volcengine dated
internal IDs); the remaining new candidate,
`volcengine/kimi-k3-2-flash-261221`, is another dated general-Ark ID rather
than the registered Coding Plan alias and is declined. The
`openai/gpt-realtime-2.1` MissingUpstream removal is rejected a twentieth
time; OpenAI's official model page still lists the live 128,000-context /
32,000-output model.

- Retired `tencent-tokenhub@{default,messages,responses}/hy3`: Tencent
  [Notice 2602](https://cloud.tencent.com/announce/detail/2602) states
  `hy3` stops being served from **2026-12-30 00:00 Beijing** (2026-12-29
  16:00 UTC, already effective) with automatic switching to `hy4-flash`.
  This removes one builtin model entry (256,000 context, 128,000 output,
  `low`/`high`/`no_think` reasoning efforts), three routes, and two
  aliases (`tencent-tokenhub-messages/hy3`,
  `tencent-tokenhub-responses/hy3`).
  The upstream sample and unassociated Token Plan entries still listing
  `hy3` are trailing the effective notice, not contrary endpoint evidence.
  The preferred route falls through to the already-reviewed
  `tencent-tokenhub@messages/hy4`; no other route changes.
- No other capacity fact changes. Tencent `hy4-flash` remains at its
  previously reviewed values: the official notice 2636 records the
  same-ID Hy4 → Hy4.1 flash upgrade and the sample uses `1M`/`960k`/`64k`
  shorthand, which is not converted into exact integers. Tencent's
  `deepseek-v4.1-flash-1017` / `deepseek-v4.1-flash` keep their registered
  facts until **2027-01-22 00:00 Beijing**; Qianfan's six models
  (`GLM-5.2`, `GLM-5.1`, `Qwen3.5-397B-A17B`, `Qwen3.5-122B-A10B`,
  `Qwen3.5-27B`, `Qwen3.5-35B-A3B`) keep theirs until **2026-12-31**.
  Qianfan's early removal of GLM-5.2/5.1 from its model list is not an
  effective-date deletion or a capacity signal.
- Volcengine Coding Plan keeps `glm-5.3` until **2027-01-05 14:00
  (UTC+8)** and `kimi-k2.8-preview` / `deepseek-v4-flash` until
  **2027-01-06 14:00 (UTC+8)**. `glm-5.4`, `glm-5.3-flash`,
  `kimi-k3.2-flash`, and `kimi-k3.1-pro` are confirmed on the Coding Plan
  overview and retain their existing routes; abbreviated `1024K`/`384K`
  values are not copied as exact output limits. The new dated general-Ark
  IDs, including `kimi-k3-2-flash-261221`, are not plan aliases and add no
  route or capacity fact.
- Zhipu's Coding Plan page confirms `GLM-5.4` on every tier and a 1M
  context, but `512000` is a suggested client window rather than a service
  or output ceiling; the plan providers remain unassociated and no plan
  route or capacity is added. MiniMax M Plan confirms M4 / M3.1 Flash /
  DeepSeek V4.1 Flash membership but publishes no exact model-ID or limit
  table, so existing routes keep their reviewed facts. DashScope Token
  Plan personal/team pages confirm `glm-5.4`, `qwen3.8-max`,
  `qwen3.8-flash`, `deepseek-v4.1-flash-1214`, and team `kimi-k3.1-pro`,
  but provide no exact plan limit table; personal's lack of Kimi is not a
  removal signal. Coding Plan is unchanged. `glm-5.2-fast-preview` remains
  deferred (international deployment, protocol unstated), and Macaron
  variants have no official specification and remain deferred.
- Moonshot's general API marks `kimi-k2.6` / `kimi-k2.7-code` deprecated
  with only "planned retirement at the end of December 2026" and no firm
  date; `kimi-k2.7-code-highspeed` lacks that deprecation description.
  Their routes and facts stay. Kimi Code Plan fixes K2.8 Preview and K2.7
  Code Highspeed removal at **2027-01-12 20:00 (UTC+8)** and lists K3.2
  Flash with 1M context, image/video input, and always-on reasoning, but
  no output ceiling or plan protocol; those plan endpoints remain
  unregistered, and K3.2 Flash's 1,048,576 context is not reinterpreted
  as an output cap. `stepaudio-3-chat` stays rejected as an audio
  conversation model; StepFun's `deepseek-v4.1-flash` keeps its reviewed
  facts (sample-only check this cycle). BytePlus (JS redirect shells) and
  Xiaomi token plans (JS application shell) yielded no model table and
  stay unconfirmed, with no changed facts.
- OpenAI `gpt-realtime-2.1` remains live at 128,000 context / 32,000 output
  on its official page (twentieth rejection of the draft removal);
  `gpt-image-2` keeps its route and facts through its **2027-02-10**
  shutdown, and its listed `gpt-image-2.6-sunburst`/`-flare` replacements
  stay deferred as new routes without independent endpoint evidence. The
  official model index also lists `gpt-realtime-2.1-mini`, deferred
  because only the index entry was collected (no independent 128K/32K page
  or route evidence). Anthropic's `claude-fable-5-2` / `claude-opus-5-6` /
  `claude-sonnet-5-6` / `claude-haiku-5-5` all match the registered 1M /
  128K facts; `claude-opus-4-5-20251101` is deprecated with retirement
  **2027-01-22** and touches no registered route. Google's
  `gemini-4-argon` is deprecated with automatic routing to
  `gemini-4-carbon` on Google's API, so the draft addition is declined;
  `opencode-go`'s live listing still includes `gemini-4-argon`, so its
  routes stay pending endpoint-specific evidence. Google's
  `gemini-2.5-flash` auto-routes to `gemini-3.5-flash-lite` since
  **2026-12-01**, but Holon has no `gemini-2.5-flash` route and
  `gemini@default/gemini-2.5-flash-lite` is not deprecated. xAI's live
  Grok 4.7/4.6/4.5/4.3 pages add no routed model, and the beta
  `grok-4.20-multi-agent-0309` is deferred.
  Cohere and Copilot match their official lists without Holon routes;
  OpenRouter's aggregate list supplies no exact limit for
  `openrouter@default/auto`. Mistral and Venice official endpoints
  remained unreachable (TLS reset, HTTP 000), so their routes and facts
  stay unchanged and unconfirmed rather than retired. Upstream field drift
  from mapped aggregators and providers (including NVIDIA removals and
  Anthropic/Mistral additions) is not copied without same-endpoint
  evidence. The remaining unconfirmed builtin capacity candidates still
  lack exact same-endpoint output evidence.

## Incremental review: 2026-12-29

Pinned payload: SHA-256
`6264aeff99b3c3feb767ae02c56b57eeb48aff536738eb8059bfebc78cc07245`,
7,518,888 bytes, sampled December 28, 2026 20:32 UTC, against main
`12bf112e4cee`. Pinned refresh (with `--supplement-path`): 17 drafted /
65 retained / 1 removed / 137 deferred. Coverage: 627 → 628 routes (one
addition, zero removals). The supplement ledger grows 66 → 67 models while
the 17 explicit routes stay unchanged; the new model's default route is
derived automatically. The coverage gate re-passed at the updated baseline
(validate: 1087 models, stale=0; supplement 67 models).

The upstream snapshot grew from the December 28 pin (10,873 → 10,876
upstream model IDs across 330 providers; 23 mapped / 307 unmapped providers).
Sixteen of the seventeen drafted candidates repeat previously declined
classes (five Macaron V1.1 international variants, seven OpenAI healthcare
variants, `gemini-4-argon`, `stepaudio-3-chat`, and the two Volcengine dated
internal IDs); the `openai/gpt-realtime-2.1` MissingUpstream removal is
rejected a nineteenth time, and the sole new candidate is adopted:

- `moonshot@default/kimi-k3.2-flash`: Moonshot's official parameter reference
  and K3.2 Flash quickstart confirm the exact `kimi-k3.2-flash` model ID,
  1,048,576 context, `max_completion_tokens` defaulting to 131,072 with a
  1,048,576 ceiling, native image/video input, tool calling, streaming,
  structured output, always-on preserved reasoning, and five reasoning-effort
  options (`low`/`medium`/`high`/`xhigh`/`max`, default `max`). Record
  1,048,576 context (95% effective 996,147 prompt-budget/auto-compaction
  threshold), 1,048,576 maximum output ceiling, and 131,072 default output
  (`runtime_max_output_tokens` 131,072) instead of sending the full
  capability ceiling by default; `default_verbosity` remains unset. Enable
  the catalog's image-input and reasoning capability flags and retain the
  five effort levels in `metadata-review.json`. Video input is documented by
  the vendor but has no distinct catalog capability flag.
- No other capacity fact changes. Tencent TokenHub's `hy4-flash` page now
  labels the model Hy4.1 flash and publishes abbreviated 1M/960k/64k limits;
  the existing route keeps unknown exact capacities rather than converting
  shorthand. `deepseek-v4.1-flash-1214` on Tencent and StepFun's
  `deepseek-v4.1-flash` keep their registered facts. Tencent `hy3` remains
  active until its December 30 00:00 Beijing shutdown; Qianfan's six
  December 31 retirements and Volcengine Coding Plan's January 5–6
  retirements stay scheduled. Volcengine's `1024K`/`256K`/`384K` shorthand
  is not converted to exact integers.
- Moonshot `kimi-k2.6` / `kimi-k2.7-code` / `kimi-k2.7-code-highspeed`
  remain on "late December 2026" without a firm API date. Kimi Code Plan's
  January 12 retirement dates and `k3.2-flash` lack a registered endpoint and
  an output limit, so no capacity route is added. DashScope
  `glm-5.2-fast-preview` stays deferred for an unstated protocol despite its
  1M/131,072 page. MiniMax M Plan confirms DeepSeek V4.1 Flash support and
  OpenAI/Anthropic-compatible protocols but publishes no exact model-ID/limit
  table, so existing routes are unchanged. Zhipu `glm-4.5v` keeps the
  existing 64,000 capacity because the official page writes only `64K`; the
  Coding Plan `glm-5.4` endpoint remains deferred without exact plan limits
  or protocol. BytePlus new IDs, Xiaomi token plans, and DashScope Macaron
  variants remain unconfirmed.

## Incremental review: 2026-12-28

Pinned payload: SHA-256
`4a99785a01527b65b10da2d66b33c4817ab05401fdd1b5a5e72ef075409743e1`,
7,516,856 bytes, sampled December 27, 2026 20:32 UTC, against main
`a4b402d03ae5`. Pinned refresh (with `--supplement-path`): 16 drafted /
65 retained / 1 removed / 137 deferred. **No route changes were adopted this
cycle**; all refresh products stayed in the isolated draft, so the checked-in
catalog remains exactly at HEAD. The coverage gate re-passed at the unchanged
627-route baseline (validate: 1087 models, stale=0; supplement 66 models).

The upstream snapshot grew from the December 26 pin (10,860 → 10,873 upstream
model IDs across 330 providers; 23 mapped / 307 unmapped providers) and is
again dominated by unmapped aggregators. The sixteen drafted candidates
repeat the declined classes (five Macaron V1.1 international variants, seven
OpenAI healthcare variants, `gemini-4-argon`, `stepaudio-3-chat`, and the two
Volcengine dated internal IDs); the `openai/gpt-realtime-2.1`
MissingUpstream removal is rejected an eighteenth time (official model page
still lists the live 128,000/32,000 model, Realtime-only). Upstream field
drift was not copied without endpoint-specific evidence:

- `gemini` `gemini-4-carbon` output 32,768 → 65,536 retains 32,768 for
  `gemini@default/gemini-4-carbon`: the direct non-streaming GenerateContent
  long-decode contract caps Carbon at 32,768 without a continuation token,
  and the broad model page's 65,536 synchronous default does not override
  it. The deprecated Argon entry has no direct google route, and its
  opencode-go routes remain unknown capacity.
- DashScope's general model page confirms `deepseek-v4.1-flash-1214`
  1,000,000 / 393,216 values already registered on the default route; the
  alias release-date drift adds no route. `kimi-k3.1-pro-prime` stays unknown
  without the Anthropic-compatible endpoint contract; `glm-5.2` 131,072
  output is not officially confirmed; `qwen-plus-character` has no reviewed
  route and its 32,768 upstream value is Singapore/global (Beijing 4,096);
  `glm-5.2-fast-preview` remains deferred; `glm-5.4` video is Chat
  Completions-only and is not copied into the Anthropic route.
- `zai` / `zhipuai` `glm-4.5v` context 64,000 → 65,536 retains 64,000
  because the official page does not confirm the exact integer. BytePlus,
  Volcengine, Tencent, and StepFun shorthand limits are not converted to
  exact token integers, and no unknown-capacity field is filled.
- OpenCode Go's live discovery (42 IDs / 34 chat) does not authorize copying
  discovery limits into reviewed routes: `iceman-contributor-free` keeps no
  output limit, the five upstream-new IDs already have reviewed routes, and
  `subq-savant-1.4` / `1.5` stay runtime-discovered. Four absent registered
  IDs lack affirmative retirement evidence.
- Copilot (32 GA models), OpenRouter (496 models; `auto` unchanged),
  Chutes, Hugging Face, NVIDIA, Together, Fireworks, Cerebras, and Groq
  show no exact same-endpoint output evidence for a registered route;
  aggregator/provider-specific limits are not copied. No remaining builtin
  capacity candidate gained exact endpoint evidence this cycle.

## Incremental review: 2026-12-27

Pinned payload: SHA-256
`396d190aa21034d5c368c53b59910c162510b93b9265092b42ccb86d0deef974`,
7,507,677 bytes, sampled December 26, 2026 20:38 UTC, against main
`bdcc1c778238`. Pinned refresh (with `--supplement-path`): 16 drafted /
65 retained / 1 removed / 137 deferred. **No route changes were adopted this
cycle**; all refresh products stayed in the isolated draft, so the checked-in
catalog remains exactly at HEAD. The coverage gate re-passed at the unchanged
627-route baseline (validate: 1087 models, stale=0; supplement 66 models).

The upstream snapshot grew from the December 25 pin reported last cycle
(10,839 → 10,860 upstream model IDs) and is again dominated by unmapped
aggregator providers. All sixteen drafted candidates repeat the declared
classes (five Macaron V1.1 international variants, seven OpenAI healthcare
variants, `gemini-4-argon`, `stepaudio-3-chat`, Volcengine dated internal IDs
`glm-5-4-261123` / `kimi-k3-1-pro-261024`); the `openai/gpt-realtime-2.1`
MissingUpstream removal is rejected a seventeenth time (the official model
page still lists the live 128,000-context / 32,000-output model). Upstream
field drift is not copied without endpoint-specific evidence: `gemini`
`gemini-4-carbon` output 32,768 → 65,536 retains 32,768 for the direct
non-streaming REST long-decode policy (the deprecated Argon entry has no
direct google route; its opencode-go routes remain unknown capacity); `zai` /
`zhipuai` GLM-4.5V context 64,000 → 65,536 retains 64,000;
`volcengine/doubao-seed-evolving` modality/effort drift applies only to the
unregistered default entry and does not establish Coding Plan / Plan
capacity. Tencent TokenHub
[announcement 2632](https://cloud.tencent.com/announce/detail/2632)
schedules `deepseek-v4.1-flash-1017` / `deepseek-v4.1-flash` retirement for
2027-01-22, and
[announcement 2636](https://cloud.tencent.com/announce/detail/2636) records
the same-ID Hy4 → Hy4.1 flash upgrade; neither changes a current route.
No new exact-endpoint evidence resolved the 18 remaining builtin capacity
candidates; they stay recorded as unconfirmed.

## Incremental review: 2026-12-26

Pinned payload: SHA-256
`45f5a84639de3e5d6e2542bd90532968b11e8e77ccd1ed9971f49a520f7c4e0a`,
7,491,219 bytes, sampled December 25, 2026 20:36 UTC, against main
`011256bdd8a5`. Pinned refresh (with `--supplement-path`): 16 drafted /
65 retained / 1 removed / 137 deferred. **No route changes were adopted this
cycle**; the refresh products were reviewed and reverted, so the checked-in
catalog stays exactly at HEAD. The coverage gate re-passed at the unchanged
627-route baseline (validate: 1087 models, stale=0; supplement 66 models).

The upstream snapshot grew from the December 24 checked-in pin (10,125 →
10,839 upstream model IDs), still dominated by unmapped aggregator
providers; the material new upstream entries for supported providers are
already routed or reviewed in Holon (Anthropic `claude-opus-5-6` /
`claude-sonnet-5-6`, `gemini-helium`, and `mistral-5-flash` /
`mistral-5-nano` are registered in `supplemental_catalog.json`; the
Volcengine `doubao-seed-2-2-turbo-261215` / `coze-2-2-turbo-261215` and
renamed `deepseek-v4-1-flash-261214` IDs match existing routes).
Declined: the `openai/gpt-realtime-2.1` MissingUpstream removal, 16
drafted entries and retained-entry field drift without independent
evidence; the GPT-Realtime-2.1 removal is rejected a sixteenth time (the
official model page still lists the live model, rechecked 2026-12-25
20:58 UTC); the two new Macaron V1.1 `venti-max` / `venti-ultra` drafts
are listed on the Alibaba Cloud model releases page only under the
Singapore international deployment scope, matching the other three Macaron
variants; the healthcare drafts stay rejected (the official model index
still lists no healthcare variant, rechecked 2026-12-25 20:58 UTC); no
capacity fields changed this cycle.

## Incremental review: 2026-12-25

Pinned payload: SHA-256
`d531bd36e6db382558863df33ff5f7b5642ddbdb3b59f847044472dc991111f6`,
7,464,424 bytes, sampled December 24, 2026 20:30 UTC, against main
`e835bc84c5eb`. Pinned refresh (with `--supplement-path`): 14 drafted /
65 retained / 1 removed / 137 deferred. **No route changes were adopted this
cycle**; the isolated draft run kept all refresh products out of the repo, so
the checked-in catalog stays exactly at HEAD. The coverage gate re-passed at
the unchanged 627-route baseline (validate: 1087 models, stale=0; supplement
66 models).

Declined metadata signals: the fourteen drafted candidates repeat the
multi-cycle declined classes (three macaron international variants, seven
OpenAI healthcare variants, `gemini-4-argon`, `stepaudio-3-chat`, Volcengine
dated internal IDs `glm-5-4-261123` and `kimi-k3-1-pro-261024`) with no new
official listing evidence; the `openai/gpt-realtime-2.1` MissingUpstream
removal is rejected a fifteenth time (the OpenAI model page, re-verified
December 24, 2026 20:37 UTC, still lists the model as live with 128,000
context and 32,000 max output). Retained-model field drift written only to
the isolated draft output was not copied into the repo. No capacity fields
changed this cycle; unknown-capacity entries in `metadata-review.json` stay
as recorded.

## Capacity review: 2026-12-24

Pinned models.dev SHA-256
`25aefd299a466afa470f257c15972f46ad45d9faa26d4aeb9066028944455419`.
Review the [endpoint decisions](endpoint-review.md#2026-12-24-endpoint-review)
separately from the isolated refresh proposals. Coverage: 619 → 627 routes
(eight additions, zero removals). The supplement ledger grows 65 → 66 models
and 16 → 17 explicit routes (`stepfun/deepseek-v4.1-flash` and
`stepfun@plan/deepseek-v4.1-flash`).

- `stepfun@default/deepseek-v4.1-flash` and
  `stepfun@plan/deepseek-v4.1-flash`: StepFun's official model list, model
  page, pricing page, Step Plan overview, and Step Plan reasoning API guide
  confirm both endpoints (Step Plan monthly usage cap 10% of monthly Credit),
  1M context, 384K maximum output, image input, reasoning, and four effort
  options (`none`/`low`/`high`/`max`, default `high`). Record 1,000,000
  context (95% effective 950,000 compaction trigger) and 384,000 output
  ceiling, leaving `default_max_output_tokens` unset (`null`) because StepFun
  publishes no vendor output default; runtime uses its 8,192 fallback budget
  rather than issuing 384K output requests by default.
- `volcengine@coding/{doubao-seed-2.2-turbo,coze-2.2-turbo,kimi-k3.2-flash}`
  and `volcengine@plan/{doubao-seed-2.2-turbo,coze-2.2-turbo,kimi-k3.2-flash}`:
  Volcengine's December 23 Coding Plan release log and both Coding Plan and
  Agent Plan overviews confirm plan availability and image input for all three
  models. Both plan overviews publish abbreviated units (`1024K`/`256K` for
  Seed 2.2 Turbo and Coze 2.2 Turbo; `1049K`/`1024K` for Kimi K3.2 Flash) while
  the OpenCode client configuration lists `output: 65536`, so context and
  output capacities remain `unknown` in `metadata-review.json` (using local
  128,000 prompt / 8,192 output fallbacks) and reasoning controls stay
  conservatively omitted without endpoint-specific plan parameter confirmation.
- No other capacity fact changes: the `openai/gpt-realtime-2.1` MissingUpstream
  draft is declined a fourteenth time, the other fourteen drafted entries and
  retained-entry drifts stay declined, and newly dated Volcengine Coding Plan
  retirements (`glm-5.3` 2027-01-05 14:00 UTC+8; `kimi-k2.8-preview` and
  `deepseek-v4-flash` 2027-01-06 14:00 UTC+8) and Tencent TokenHub Notice
  101636 (`kimi-k2.6`/`kimi-k2.7-code*` 2027-01-07 00:00 Beijing) are logged
  for future recheck without modifying active routes.

## Capacity review: 2026-12-23 (Sol/Terra retirement recheck)

Targeted recheck of the December 23 Codex GPT-5.6 Sol/Terra retirement boundary
([endpoint decisions](endpoint-review.md#2026-12-23-openai-codex-gpt-56-solterra-retirement-recheck)).
No pinned refresh and no capacity fact changes: coverage 621 → 619 routes
(two removals, no additions), and the supplement ledger is unchanged.

- `openai-codex@default/gpt-5.6-sol` and
  `openai-codex@default/gpt-5.6-terra` leave the reviewed route set. OpenAI's
  model documentation records the December 23 automatic switch to
  `gpt-6.2-sol` / `gpt-6.1-terra` (Daybreak Blue and UAE residency excepted),
  which is affirmative retirement evidence for the Codex routes. Their
  reviewed unknown-capacity ledger entries are removed with them; no capacity
  numbers are transferred to the replacement routes.

## Capacity review: 2026-12-23

Pinned models.dev SHA-256
`eab587395d22ed4bff24a6b69d8c9c2ccb9c85f09c01e20438a5d54ab5be73c0`.
Review the [endpoint decisions](endpoint-review.md#2026-12-23-endpoint-review)
separately from the isolated refresh proposals. Coverage: 619 → 621 routes
(three additions and one removal). The supplement ledger shrinks 66 → 65
models because `dashscope/qwen4-35b-a3b` is promoted into reviewed built-in
metadata; its explicit plan/route table stays at 16 routes.

- `dashscope@token-plan/qwen4-35b-a3b`: Alibaba's Token Plan overview lists
  the model for the Token Plan, the Anthropic-compatible Messages page lists
  it for Messages compatibility, and its model page publishes 1,000,000
  context, 128k non-thinking / 256k thinking output, vision input, tool calling
  and reasoning. The reviewed card
  mirrors the existing `qwen4-35b-a3b` model metadata: 95% effective context,
  950,000 compaction trigger, 131,072 default output, 262,144 output upper
  limit, and `none`/`low`/`high`/`xhigh` efforts. Token Plan cache
  breakpoints remain explicitly unsupported (`cache_control: false`) because
  the model page does not establish that entitlement; no generic Messages
  cache capability is copied onto the subscription endpoint.
- `opencode-go@default/kimi-k3.2-flash` and
  `opencode-go@messages/kimi-k3.2-flash`: the official `/v1/models` response
  confirms the new December 22 chat model and the Go docs confirm cross-API
  text translation. Both translated shells keep context, output default and
  ceiling, vision, reasoning and explicit cache facts unknown. No native
  listing capacity or vendor limit is inherited. `default` is the reviewed
  preferred protocol because the native listing is `chat-completions` and
  other Kimi opt-ins prefer `default`.
- `stepfun@plan/step-router-v1` is removed after StepFun's official
  retirement announcement states it stopped serving on Step Plan at
  December 22, 2026 12:00 Beijing time. Its unknown capacity placeholders are
  removed with the route; all other StepFun routes keep their reviewed facts.
- No other capacity fact changes: the December 22 Anthropic 5.6 admissions,
  OpenCode Go fast/muse opt-ins and the December 21 Qianfan `glm-5.4`
  addition stand. The DashScope `deepseek-v4.1-flash` alias now maps to
  `1214`; all existing default and Token Plan routes keep their facts. The
  `openai/gpt-realtime-2.1` MissingUpstream draft is declined a thirteenth
  time, and OpenAI Codex 5.6 Sol/Terra keep their existing reviewed facts
  pending affirmative retirement evidence.

## Capacity review: 2026-12-22

Pinned models.dev SHA-256
`d913466bf7aba46ce6a944798eb35c3be32a7f1970b57dc6950e9ae076425878`.
Review the [endpoint decisions](endpoint-review.md#2026-12-22-endpoint-review)
separately from the isolated refresh proposals. Coverage: 609 → 619 routes
(ten additions). The supplement ledger grows 64 → 66 models; its explicit
plan/route table stays at 16 routes.

- `anthropic@default/claude-opus-5-6` and
  `anthropic@default/claude-sonnet-5-6`: official pages list 1,000,000 context
  and 128,000 maximum output with vision and reasoning effort options
  `low`/`medium`/`high`/`xhigh`/`max`; the reviewed Anthropic defaults record
  a 95% effective context window (950,000 auto-compact budget, 128,000
  default and maximum output).
- `opencode-go@default/{deepseek-v4.1-flash-fast,glm-5.3-fast,kimi-k3.1-pro-fast,muse-ember-1.1}`
  and the matching `opencode-go@messages/*` routes: the official listing
  confirms all four IDs and Go docs confirm cross-API text translation, so
  both protocol shells are registered. Capacities, reasoning controls, vision
  and explicit cache support stay unknown on these conservative shells until
  runtime discovery supplies trusted listing facts.
- No other capacity fact changes: the December 21 `qianfan@default/glm-5.4`
  addition and the December 20 removal of `qianfan@default/deepseek-v4-flash-0731`
  stand. `openai/gpt-realtime-2.1`'s MissingUpstream draft is declined again,
  the DashScope alias and StepFun `step-router-v1` dates are rechecked without
  changes, and the other fourteen drafted entries stay declined.

## Capacity review: 2026-12-21

Pinned models.dev SHA-256
`ca8a8e94b965499b7371180bd1900ab8d9e1c487aab5047a808dd9d8a65bc58a`.
Review the [endpoint decisions](endpoint-review.md#2026-12-21-endpoint-review)
separately from the isolated refresh proposals. Coverage: 608 → 609 routes
(one addition). The supplement ledger stays at 64 models and 16 routes.

- `qianfan@default/glm-5.4`: Baidu Qianfan's official model table (updated
  2026-12-14) publishes an abbreviated 1M context and 128k output; the reviewed
  Qianfan Chat contract records the exact 131,072 output ceiling and leaves
  context, output default and optional reasoning/image input unknown. The route
  is added on the default endpoint only.
- No other capacity fact changes: the December 20 removal of
  `qianfan@default/deepseek-v4-flash-0731` and the December 19 Gemini Helium,
  Mistral 5 and Ark Coze 2.2 Turbo facts stand. `qianfan@default/ernie-5.5-flash-preview`
  stays deferred (fixed-high mandatory thinking awaits exact-route request
  enforcement; abbreviated integers are not converted), and the
  `openai/gpt-realtime-2.1` MissingUpstream draft is declined again.

## Capacity review: 2026-12-20

Pinned models.dev SHA-256
`69e8f7b54cd0591fbe413f15e2fd8be15350fae22a7b734839d79821d60398cb`.
Review the [endpoint decisions](endpoint-review.md#2026-12-20-endpoint-review)
separately from the isolated refresh proposals. Coverage: 609 → 608 routes
(one removal). The supplement ledger stays at 64 models and 16 routes.

- `qianfan@default/deepseek-v4-flash-0731` leaves the baseline: Baidu
  Qianfan's retirement table records it replaced by `deepseek-v4.1-flash-1017`
  on 2026-12-04 and the official model table no longer lists it. The
  replacement route keeps its reviewed 393,216 output ceiling with exact
  context and output default unknown. The six Qianfan routes scheduled for
  December 31, 2026 retirement stay until that date.
- No other capacity fact changes: the December 19 Gemini Helium, Mistral 5 and
  Ark Coze 2.2 Turbo facts stand, and the `openai/gpt-realtime-2.1`
  MissingUpstream draft is declined again. The `openai-codex@default`
  GPT-5.6 Sol/Terra picker retirement is rechecked after December 23.

## Capacity review: 2026-12-19

Pinned models.dev SHA-256
`d5aea1661ffba3143be87915745a0e18cfeee17364ab5f82c6ee05458ba7eec8`.
Review the [endpoint decisions](endpoint-review.md#2026-12-19-endpoint-review)
separately from the isolated refresh proposals. Coverage: 606 → 609 routes
(four additions, one removal). The supplement ledger grows 61 → 64 models
and shrinks 17 → 16 routes.

- `gemini@default/gemini-helium`: official model page publishes a unified
  1,048,576-token context window, 65,536 default per-request output and
  five thinking levels `minimal`/`low`/`medium`/`high`/`xhigh`; the entry
  records the reviewed default ceiling and thinking enum.
- `mistral@default/mistral-5-flash` and `mistral@default/mistral-5-nano`:
  official Mistral pages publish a 1M-token context window and 256K output
  with vision, reasoning, function calling and structured outputs; direct
  TLS remains blocked, so these facts come from canonical official-page
  search snippets plus independent reports and keep a recheck note.
- `volcengine@default/coze-2-2-turbo-261215`: official Ark tables publish
  1024K context, 256K output, 256K reasoning chain, deep thinking, GUI,
  multimodal understanding, tools and structured output. As with the other
  dated Ark Responses IDs, the `k` abbreviations leave exact context and
  maximum output upper limit unset; only the documented 262,144 Responses
  default output is recorded, scoped to the default endpoint. Coding and
  Agent Plan stay unregistered and resolve to unknown fallback.
- `stepfun@plan/step-5-preview` is retired by the official Step Plan notice
  effective 2026-12-18 12:00 Beijing time; its facts move out of the baseline
  with the route. `stepfun@default/step-5-preview` keeps the reviewed
  1M/65536 facts, and `stepfun@plan/step-router-v1` stays until its
  December 22 retirement.
- Declined: the `openai/gpt-realtime-2.1` MissingUpstream draft, 14 other
  drafted entries and retained-entry field drift without independent
  evidence; `doubao-seed-character-251128` is deferred outside the window.

## Capacity review: 2026-12-18

Pinned models.dev SHA-256
`bb87de6a905d39cd702d0894dd64ddf65b738c309460891e5109c811c3c1ac3a`.
Review the [endpoint decisions](endpoint-review.md#2026-12-18-endpoint-review)
separately from the isolated refresh proposals. Coverage: 605 → 606 routes
(one addition). The supplement ledger stays at 61 models and 17 routes.

- `dashscope@default/deepseek-v4.1-flash-1214`: the official general-API page
  publishes 1,000,000 context and 393,216 maximum output, and the updated
  Anthropic-compatible Messages page lists the model. The route uses its own
  393,216 ceiling and description while context, reasoning and image input
  come from the shared entry that matches both endpoints. Default output and
  effort controls stay unset, and coding plans stay unregistered.
- `xai@default/grok-imagine-image-quality` stays as a reviewed compatibility
  alias: xAI release notes still redirect the retired slug to
  `grok-imagine-image-2.0` with `quality: "low"`, with unchanged request and
  response shapes. The missing upstream record is not removal evidence.
- `openai@default/gpt-image-2` stays until its February 10, 2027 shutdown
  (deprecated November 10, 2026). Moonshot's three deprecated legacy routes
  (`kimi-k2.6`, `kimi-k2.7-code`, `kimi-k2.7-code-highspeed`) stay pending an
  exact late-December date. OpenCode Go's `deepseek-v4.1-flash-fast` and
  `muse-ember-1.1` are deferred because a reviewed opt-in adds both default
  and messages shells.
- The `openai/gpt-realtime-2.1` MissingUpstream draft, the 13 drafted
  supplement entries and retained-entry drift are declined without new
  endpoint evidence; the previous review decisions are preserved.

## Capacity review: 2026-12-17

Pinned models.dev SHA-256
`8f9893ecfc9814e1e53f18487094a4a7e1d2304d0b5f5dbba3c5b19f528b765a`.
Review the [endpoint decisions](endpoint-review.md#2026-12-17-endpoint-review)
separately from the isolated refresh proposals. Coverage: 607 → 605 routes
(three additions, five removals; two additions replace renamed Volcengine IDs).
The supplement ledger goes from 62 to 61 models (Gemini 4 Argon removed);
supplement routes are unchanged.

- Volcengine renamed its two dated native Responses IDs from
  `deepseek-v4-1-flash-1214-261214` and
  `deepseek-v4-1-flash-1214-economy-261214` to
  `deepseek-v4-1-flash-261214` and
  `deepseek-v4-1-flash-economy-261214`. The official Responses reference
  still gives a 131,072 output default; context and output hard caps remain
  unknown. Only the route names change.
- `qianfan@default/deepseek-v4.1-flash-1214`: Qianfan publishes a 393,216
  output ceiling and a "1M" context abbreviation. Keep context, output default
  and effort controls unknown, supports_reasoning true and image_input false.
  The existing preferred Qianfan route is unchanged.
- Gemini retirements: `gemini-4-argon` (shutdown 2026-12-15) and
  `gemini-2.5-flash` / `gemini-2.5-pro` (shutdown 2026-12-01) are removed
  after their official auto-routing dates. `gemini-2.5-flash-lite` stays,
  as do `gemini-3.5-flash` and `gemini-3.7-flash` (auto-routing without a
  shutdown date) and the `-latest` aliases.
- DashScope `deepseek-v4.1-flash-1214` on the default endpoint is deferred:
  the general API model page publishes 1,000,000 context and 393,216 maximum
  output, while the shared canonical model entry is scoped to the Beijing
  Token Plan (1,000,000 / 384,000). Do not share plan metadata across
  endpoints; revisit after endpoint-specific capacity scoping.
- `dashscope@default/glm-5.2-fast-preview` is deferred: the model card and
  GLM guide give a Prime-mode Chat Completions example (1,048,576 context,
  131,072 maximum output, seven Chat effort levels), but the
  Anthropic-compatible Messages page (updated 2026-12-15) lists only
  `glm-5.3`, `glm-5.2`, `glm-5.1`, and `glm-5`, and Anthropic-compatible
  mode does not support `reasoning_effort`. `dashscope@default` is
  Anthropic Messages in Holon, so neither the route nor the Chat facts are
  adopted.

## Capacity review: 2026-12-16

Pinned models.dev SHA-256
`2ef5e426a4525f6e4ef3e4975d771834bddde92f09cefad364df19c8d4f1603a`.
Review the [endpoint decisions](endpoint-review.md#2026-12-16-endpoint-review)
separately from the isolated refresh proposals. Coverage: 591 → 607 routes
(22 additions, six retirements, three existing routes updated).

- `alibaba-token-plan-cn` now lists `deepseek-v4.1-flash-1214` with
  1,000,000 context and 384,000 maximum output. Use those advisory limits
  only for Beijing Token Plan, not as a request default.
- [Ark Responses](https://ark.volcengine.com/region:cn-beijing/docs/create-model-responses-api.md)
  gives output defaults of 131,072 for `deepseek-v4-1-flash-1214-261214`
  and `deepseek-v4-1-flash-1214-economy-261214`, and 262,144 for
  `doubao-seed-2-2-turbo-261215`. These are neither hard caps nor plan
  defaults. Leave abbreviated Ark and Tencent capacities unknown rather
  than guessing integer units or importing another deployment's limits.
- Chutes reports `context_length` 1,048,576 and `max_output_length`
  393,216 for the new TEE route. No vendor request default is inferred.

## DashScope Token Plan follow-up: 2026-12-15

The targeted refresh (SHA-256
`eb1e11ce7adbf35fef2eb436c50dbca7e364e76aec8fc19759848518423d3a28`)
did not include `deepseek-v4.1-flash-1214` in `alibaba-token-plan-cn`.
Keep the unrelated refresh proposals out of this change. The
[two plan tables](endpoint-review.md#2026-12-15-follow-up-dashscope-token-plan)
establish eligibility, not exact context or output limits. Leave both unknown
pending plan-specific evidence. Do not copy the `1017` advisory limits or
the generic API's default. The 128,000 prompt and 8,192 output budgets are
local fallbacks. Coverage increases from 590 to 591 routes.

## Incremental review: 2026-12-15

Pinned 6,969,278 bytes, SHA-256
`99929d0f601b00af98e9b3621758d81cea94c45f0f16d4006722afdea921344d`.
Refresh drafted 15, retained 61, proposed one removal and deferred 131.
The reviewed ledger goes from 579 to 590 routes: nine new MiniMax routes,
two StepFun routes and one revised existing route (`minimax@default/MiniMax-M4`).
All twelve reviewed rows support image input and reasoning with a 1,000,000
token context. No paid calls or account access checks.

- The [international matrix](https://platform.minimax.io/docs/guides/text-models-matrix.md),
  [China matrix](https://platform.minimaxi.com/docs/guides/text-models-matrix.md)
  and [Messages schema](https://platform.minimax.io/docs/api-reference/text-chat-anthropic.md)
  distinguish defaults from ceilings. M4 and M4 Highspeed use 131072 default,
  262144 maximum. Move M4 out of the supplement to share the reviewed
  region and plan definitions. DeepSeek Flash uses 65536 at default high
  effort, 393216 maximum. The vendor's omitted-token defaults for off and
  max (8K and 128K) are not separate ceilings. Send `output_config.effort`
  without a thinking budget: low, medium, high, xhigh or max; only
  DeepSeek Flash also accepts `none` among these three models.
- Step 5 retains the upstream 65536 output limit (64K in the model guide)
  and five effort levels from low through max. The preview remains distinct.
- Defer three Macaron drafts without endpoint confirmation, two Volcengine
  response IDs, and seven Healthcare IDs. The latter **are** documented in
  the November 24 and December 11 OpenAI changelog; model-specific access
  and limits cannot be assumed from the corresponding general models.
  Preserve Realtime 2.1 and previously reviewed retained fields.
- Synthetic reports larger contexts for `syn:large:vision` (524288) and
  `syn:small:vision` (1024000). Keep the conservative 262144 until these
  dynamic aliases have stable backing-model guarantees. Do not copy
  aggregator capacities or general API limits into subscription routes.

## Incremental review: 2026-12-14

Pinned payload: SHA-256 `6f0cd9c7cb8a`, 6,951,624 bytes, sampled
December 13, 2026 20:31 UTC, against main `1927bc5ee`. Pinned refresh
(with `--supplement-path`): 13 drafted / 61 retained / 1 removed / 131
deferred. No route changes were adopted this cycle; the refresh products
were restored to HEAD after review and the coverage gate re-passed at the
unchanged 579-route baseline (validate: 1081 models, stale=0).

Declined metadata signals: the thirteen drafted candidates repeat the
multi-cycle declined classes (macaron, openai healthcare, stepfun step-5,
volcengine dated internal ids) with no new official listing evidence; the
`openai/gpt-realtime-2.1` MissingUpstream removal is rejected a seventh
time (the OpenAI API model index, re-verified this cycle via a parent-side
fetch and an independent Group B fetch, still lists GPT-Realtime-2.1 and
2.1 mini). Retained-model field drift written by the pinned refresh
(kimi entries) was again reverted to HEAD per the standing decline
decisions.

Re-verified listings (Group A evidence, sampled 2026-12-13 21:21 UTC):
the Tencent Token Plan page still labels `deepseek/deepseek-v4-pro`
"scheduled to go offline 2026-12-10" with no executed-offline marker, and
both Tencent providers in the pinned payload still list the
deepseek-v4-pro family — retained and rechecked next cycle; the Alibaba
Model Studio page no longer lists `deepseek-v4-flash-0731` while the
payload alibaba-cn provider still does (cross-source inconsistency
recorded for follow-up); hy-mt3 and MiniMax M4 listings unchanged;
Xiaomi Token Plan 6+1 models unchanged. Group B (re-collected
21:38–21:40 UTC after the first run settled without evidence): ten
reachable sources show no model or metadata changes (the only Codex
page byte diff is a build artifact); the opencode console lists MiniMax
M2.5 in both its current and deprecated tables, a contradictory upstream
signal noted for upstream review (Holon's official minimax endpoints
route M3/M3.1/M4 only, so no in-book change); Mistral and Venice
remained unreachable (seventh consecutive cycle; today the local DoH
endpoint was also reset). No metadata change is made without official
evidence.

## Incremental review: 2026-12-13

Pinned payload: SHA-256 `fc101841dea5`, 6,948,779 bytes, sampled
December 12, 2026 20:31 UTC, against main `56ba7b836`. Pinned refresh
(with `--supplement-path`): 13 drafted / 61 retained / 1 removed / 131
deferred. No route changes were adopted this cycle; the refresh products
were restored to HEAD after review and the coverage gate re-passed at the
unchanged 579-route baseline.

Declined metadata signals: the thirteen drafted candidates repeat the
multi-cycle declined classes (macaron, openai healthcare, stepfun step-5,
volcengine dated internal ids) with no new official listing evidence; the
`openai/gpt-realtime-2.1` MissingUpstream removal is rejected a sixth
time (the OpenAI API model index, re-verified this cycle via independent
Group B fetch, still lists GPT-Realtime-2.1 and 2.1 mini). Retained
model-field drift written by the pinned refresh was again reverted to
HEAD per the standing decline decisions.

Re-verified listings (Group A evidence, sampled 2026-12-12 20:34–20:42
UTC): Tencent TokenHub/Token Plan pages still list `deepseek-v4-pro`
and `deepseek-v4-pro-0813` with no retirement marker (retained,
rechecked next cycle); MiniMax-M2.7 confirmed offline 2026-11-17 with no
in-book Tencent route; Xiaomi Token Plan confirms
`mimo-v2.6-pro-ultraspeed` on Pro/Max tiers (in-book); MiniMax
coding-plan mentions M3/M4 (M4 in-book). Mistral and Venice remained
unreachable (DNS pollution pattern, sixth consecutive cycle); no
metadata change is made without official evidence.

## Incremental review: 2026-12-12

Pinned payload: SHA-256
`52ebbfcc4bd94f029517c195da9d5666531e51dd38395bb48d9d078bcff2cb5f`,
6,927,287 bytes, sampled December 11, 2026 20:31 UTC, against main
`1fc6288f4`. Pinned refresh (with `--supplement-path`): 11 drafted / 60
retained / 1 removed / 139 deferred.

Adopted: `openai/gpt-6.3-astra` adds two routes — `openai@default`
(API context 1050000) and `openai-codex@default` (Codex-bundle default
context 272000, conservative per the astra pattern). Both metadata
ledger entries carry reviewed facts only from the official OpenAI index
and Codex `models.json`; no experimental maximums were recorded. Coverage
gate re-passed at 579 routes (577 + 2), stale=0.

Declined metadata signals: the ten repeat drafted candidates carry no new
official listing evidence; `openai/gpt-realtime-2.1` MissingUpstream
removal rejected a fifth time (OpenAI index re-verified this cycle still
lists GPT-Realtime-2.1 and 2.1 mini). Retained model-field drift written
by the pinned refresh (kimi/gemini/qwen descriptions and capacities,
volcengine plan rows) was again reverted to HEAD per the standing
decline decisions.

## Incremental review: 2026-12-11

Pinned payload: SHA-256
`6270deb88e3c06d095ba43b814dcba3527bcc269d3491b7a59a9ac1bfc65752f`,
6,918,327 bytes, sampled December 10, 2026 20:31 UTC, against main
`6248bdac9`. Pinned refresh (with `--supplement-path`): 10 drafted / 60
retained / 1 removed / 139 deferred. No route changes were adopted this
cycle; the refresh products were restored to HEAD after review and the
coverage gate re-passed at the unchanged 577-route baseline.

Re-verified listings (Group A evidence, sampled 2026-12-10 20:36–20:41 UTC):
Alibaba Model Studio lists `glm-5.4`, matching the in-book
`dashscope@default/glm-5.4` and `dashscope@token-plan/glm-5.4` entries
adopted 2026-12-08 — no field change. Tencent TokenHub/Token Plan pages
still list `deepseek-v4-pro` and `deepseek-v4-pro-0813` with no retirement
marker, so those routes are retained and rechecked next cycle. z.ai and
Zhipu Coding Plan listings still show glm-5.4/`glm-5-4`.

Declined / deferred metadata signals: the ten drafted candidates repeat the
12-08/12-09/12-10 declined classes (macaron, openai healthcare, stepfun
step-5, volcengine dated internal ids) with no new official listing
evidence; the `openai/gpt-realtime-2.1` MissingUpstream removal is rejected
a fourth time (the OpenAI API model index, re-verified this cycle via
independent Group B fetch, still lists GPT-Realtime-2.1 and 2.1 mini, and
the deprecations page has no 2.1 entry).

Follow-up schedule reconfirmed from official pages: Tencent Token Plan
document 130060 states Hy3 goes offline 2026-12-30; MiniMax-M2.7 is gone
from the TokenHub model list (130051) while the Token Plan page still
carries a residual "will be removed 2026-11-17" row — the in-book
tokenhub MiniMax-M2.7 routes were already handled by earlier cycles; Kimi
K2.7 Code 2027-01-07 and Moonshot K2 series end of December remain
tracked. Xiaomi and MiniMax China official pages were JS-rendered shells
this cycle and produced no evidence.

Correction: the 2026-12-10 entry above originally said "two aliases" were
dropped from the builtin snapshot; the frozen diff actually removed four
alias entries (messages/responses aliases for the two retired deepseek
ids). The wording has been corrected per review feedback (jolestar,
2026-12-10 review of #5076).

## Incremental review: 2026-12-10

Pinned payload: SHA-256
`8134896cbe6226b484d0833b5b0de4313fcb1d2eb489368c4fcbd8570faabf89`,
6,905,277 bytes, sampled December 9, 2026 20:31 UTC, against main
`ad0919ff3`. Pinned refresh (with `--supplement-path`): 10 drafted / 60
retained / 1 removed / 139 deferred.

**Retired route metadata — DeepSeek V4-Flash TokenHub routes
(`tencent-tokenhub@{default,messages,responses}/deepseek/deepseek-v4-flash-0731`
and `.../deepseek/deepseek-v4-flash`).** Retirement evidence: Tencent
announcement 2496 (archived 2026-12-09) takes `deepseek-v4-flash-0731`
offline on TokenHub from 2026-10-31 Beijing with auto-switch to the
successor `deepseek-v4.1-flash`; the CloudBase notice (archived) mirrors the
same retirement on 2026-11-02; the 12-09 archived Token Plan page reading
records `deepseek/deepseek-v4-flash` and `deepseek/deepseek-v4-pro` leaving
the listing 2026-12-10; the pinned upstream payload now omits
`deepseek/deepseek-v4-flash` from both tencent endpoints while the pro ids
remain. Coverage routes 583→577 (−6 retired); `metadata-review.json` drops
the six stale baseline entries; the builtin snapshot regenerates without
the two models, six route policies, four aliases, and preferred-route
references; docs tables drop two tencent rows (434→432); `coverage --check`
passes against the updated ledger.

Declined / deferred metadata signals: the ten repeat drafted candidates and
the kimi description drift repeat the 12-08/12-09 declined classes; the
`openai/gpt-realtime-2.1` MissingUpstream removal is rejected a third time
(the OpenAI API model index, re-verified 2026-12-09, still lists it);
`dashscope/qwen4-35b-a3b` keeps its reviewed values (official Alibaba model
card re-archived this cycle: 1M context, December 2026 release — consistent
with the in-book entry, no field change); the ids absent upstream without a
specific announcement (`deepseek-v4-flash-202605`,
`deepseek-v4-pro-202606`, `deepseek/deepseek-v4-flash-vision-exp`) stay
retained per the index-absence boundary.

## Incremental review: 2026-12-09

Pinned payload: SHA-256
`3544ccc381b3cca7db0c13badd1ebe0ddd69dec9903111f8c98a2731013106e8`,
6,887,118 bytes, sampled December 8, 2026 20:31 UTC, against main
`27f9af6b5`. Pinned refresh (with `--supplement-path`): 10 drafted / 60
retained / 2 removed / 139 deferred.

**New route metadata — MiMo-V2.6-Pro-UltraSpeed token-plan
(`xiaomi@token-plan/mimo-v2.6-pro-ultraspeed`).** Adopted on official Xiaomi
Token Plan subscription listing evidence: the personal and team subscription
pages (archived 2026-12-08) both list `mimo-v2.6-pro-ultraspeed` in the
Pro/Max tiers. Reviewed values mirror the existing supplement model entry:
context_window_tokens 1,048,576, effective_context_window_percent 95,
auto_compact_token_limit 996,147, default_max_output_tokens 131,072,
max_output_tokens_upper_limit 131,072, supports_reasoning true, image_input
true. reasoning_effort_options stays empty on token-plan (the effort table
remains default-endpoint-scoped; no token-plan-specific effort evidence was
captured). Field sources are `model_builtin` for reviewed fields and
`derived` for budget fields.

**Retired route metadata — MiMo-V2.5-Pro-UltraSpeed
(`xiaomi@default/mimo-v2.5-pro-ultraspeed`,
`xiaomi@token-plan/mimo-v2.5-pro-ultraspeed`).** The official Xiaomi V2.5
series retirement (effective 2026-10-21, "model IDs no longer work"), the
models page no longer listing the v2.5 series, and the pinned upstream
removal provide the affirmative retirement evidence; the repeated
MissingUpstream defers are resolved as retirements. Supplement ledger 62→61
models; coverage routes 584→583 (−2 retired, +1 adopted); docs tables drop
the v2.5 row (435→434). `metadata-review.json` drops the two stale v2.5
baseline entries and gains the token-plan v2.6 entry; `coverage --check`
passes against it.

Declined / deferred metadata signals: the ten repeat drafted candidates
carry no new official evidence (macaron Singapore-scope, healthcare absent
from the public OpenAI index, stepfun step-5 without an official endpoint,
volcengine internal dated ids aliasing routed models); the
`openai/gpt-realtime-2.1` MissingUpstream removal is rejected (the OpenAI
API model index still lists it); the eleven retained drifts (volcengine
reasoning-effort vocabulary, description drifts, capacity backfills) repeat
the 12-08 declined classes; `dashscope/qwen4-35b-a3b` keeps its
default_max_output_tokens 131,072.

## Incremental review: 2026-12-08

Pinned payload: SHA-256
`81f2c06686d7c05574fbd82e08ee2dea88417585d934df73f3def742c8fb4b68`,
6,794,579 bytes, sampled December 7, 2026 20:32 UTC, against main
`9229f71f0`. Pinned refresh (with `--supplement-path`): 11 drafted / 59
retained / 2 removed / 139 deferred.

**New model metadata — GLM-5.4 (`dashscope@default/glm-5.4`,
`dashscope@token-plan/glm-5.4`).** Adopted on official Alibaba Model Studio
listing evidence: the Token Plan personal overview capability table lists the
plain id `glm-5.4` with 推理模型、视觉理解、文本生成 (the glm-5.3 row carries
no vision), and the OpenCode integration page publishes an official model
config for plain `glm-5.4` (text+image input, 1,048,576-token context). The
pinned upstream `alibaba` and `alibaba-token-plan-cn` providers both list
`glm-5.4` with the same limits. Reviewed values: context_window_tokens
1,048,576, effective_context_window_percent 95, auto_compact_token_limit
996,147, default_max_output_tokens 131,072,
max_output_tokens_upper_limit 131,072, supports_reasoning true,
image_input true, reasoning_effort_options low/high/max. Field sources are
`model_builtin` for reviewed fields and `derived` for budget fields. Supplement
ledger 61→62 models; coverage routes 584→584 (−2 retired opencode-go
hy4-preview routes, +2 adopted); docs tables gain the GLM-5.4 row.
`metadata-review.json` gains the `dashscope@default/glm-5.4` and
`dashscope@token-plan/glm-5.4` baseline entries and drops the two stale
opencode-go hy4-preview entries; `coverage --check` passes against it.

**Capability flip — `mistral/zai-glm-5-4` image_input false→true.** The
official Mistral model page https://docs.mistral.ai/models/zai-glm-5-4
(archived 2026-12-02, GA) states "GLM 5.4 also takes images, so your agents
can work from UI screenshots and architecture diagrams"; the flip follows the
official page over the prior conservative default.

**Retired routes — opencode-go hy4-preview (default/messages).** The official
opencode Go listing removed hy4-preview (38→36 members, pricing row dropped),
completing the double evidence with the Tencent announcement 2559 retirement
effective 2026-12-07 00:00 Beijing time; the builtin snapshot regenerates
without the model and its 2 routes (−69 snapshot lines).

Declined / deferred metadata signals: the ten repeat drafted candidates
carry no new official evidence (macaron Singapore-scope, healthcare absent
from the public OpenAI index, stepfun step-5, volcengine internal dated
ids aliasing routed models); `dashscope/kimi-k3.1-pro-prime` capacity
backfill remains an untrusted aggregator claim; description drift for
`dashscope/kimi-k3`, `moonshot/kimi-k3.1-pro-highspeed`, and
`gemini/gemini-flash-latest` and the six volcengine reasoning-effort
vocabulary changes have no independent official evidence;
`dashscope/qwen4-35b-a3b` default output stays 131,072 (the 2026-12-07
conservative non-thinking default) rather than the aggregator's 262,144; the
two MissingUpstream removals remain preserved per prior official-page
listings; official qwen4-max-preview retirement (auto-route to qwen4-max,
standard pricing) has no in-catalog routes; Tencent Token Plan retirement
marks (Hy3 2026-12-30, Kimi K2.7 Code 2027-01-07) are scheduled retirements.

## Incremental review: 2026-12-07

Pinned payload: SHA-256
`2153a0df4ae27801735d999e8246e68d2cafb18b8705c23d83c2ade35f636197`,
6,774,353 bytes, sampled December 6, 2026 20:31 UTC, against main
`33cbade84`. Pinned refresh (with `--supplement-path`): 12 drafted / 58
retained / 2 removed / 139 deferred.

**New model metadata — Qwen4 35B-A3B (dashscope@default/qwen4-35b-a3b).**
Adopted on the official Alibaba Model Studio model card
https://help.aliyun.com/zh/model-studio/qwen4-35b-a3b (2026-12-04): 1M-token
context, 128K non-thinking / 256K thinking max output length, and
text/image/video input modalities. Reviewed values:
context_window_tokens 1,000,000, effective_context_window_percent 95,
auto_compact_token_limit 950,000, default_max_output_tokens 131,072
conservative default (non-thinking bound) with
max_output_tokens_upper_limit 262,144 (thinking bound), supports_reasoning
true, image_input true, reasoning_effort_options none/low/high/xhigh from the
pinned upstream `alibaba/qwen4-35b-a3b` reasoning options. Field sources are
`model_builtin` for reviewed fields and `derived` for budget fields, matching
the sibling dashscope entries. Supplement ledger 60→61 models; coverage routes
586→584 (−3 retired tencent-tokenhub hy4-preview routes, +1 adopted); docs
tables 433→434 models with the tencent-tokenhub hy4-preview row removed.
`metadata-review.json` gains the `dashscope@default/qwen4-35b-a3b` baseline
entry and drops the three stale tencent-tokenhub hy4-preview entries;
`coverage --check` passes against it.

**Retired routes — tencent-tokenhub hy4-preview (default/messages/responses).**
Official announcement 2559 (https://cloud.tencent.com/document/product/1823/2559)
confirms retirement at Beijing time 2026-12-07 00:00 with auto-migration to
`hy4`; the builtin snapshot regenerates without the model and its 3 routes
(−71 snapshot lines). The two opencode-go hy4-preview routes are retained: the
official Go listing and pricing still list hy4-preview, so the opencode side
has not followed the Tencent retirement.

Declined / deferred metadata signals: `dashscope/glm-5.4` drafted again but
the official Model Studio listing exposes only `glm-5-4-by-zhipu`
(ZHIPU/GLM-5.4, listed 2026-12-02), so the plain `glm-5.4` id stays deferred;
the ten repeat drafted candidates carry no new official capacity evidence;
the two MissingUpstream removals remain preserved per prior official-page
listings; Venice `qwen3-235b-a22b-thinking-2507` removal (2026-12-03) is now
confirmed via the official GitHub deprecations source, and the route is
retained inside the 30-day listing window (~2027-01-02) per the 2026-12-05
record; Mistral `zai-glm-5-4` is GA since 2026-12-02 per official doc
snapshots and stays deferred for a dedicated Mistral listing review; the
opencode Go listing grew to 38 callable models (runtime-derived per #4760,
no static metadata change).

## Incremental review: 2026-12-06

Pinned payload: SHA-256
`d52cbd16cc96e3888d36033ff07ef55b28f1b79ac3a807ec31efa6abb7d88eab`,
6,776,988 bytes, sampled December 5, 2026 20:31 UTC, against main
`9c156cd13`. Pinned refresh (with `--supplement-path`): 12 drafted / 58
retained / 2 removed / 139 deferred. No metadata change adopted this cycle.

Declined / deferred metadata signals: ten drafted candidates repeat prior
declines (3 macaron v1.1, 4 openai healthcare, `stepfun/step-5`, and the two
volcengine dated-internal IDs aliasing already-routed `glm-5.4` and
`kimi-k3-1-pro`); `dashscope/glm-5.4` is newly drafted but the Alibaba
Model Studio catalog captured this cycle (lastModified 2026-12-04) lists
`glm-5.3` and `ZHIPU/GLM-5.3` with no plain `glm-5.4` entry and the GLM
series call page lists glm-5.2/glm-5.3 only, so it is deferred pending an
official DashScope listing (aggregator alibaba / alibaba-token-plan presence
alone is not admission evidence); `dashscope/qwen4-35b-a3b` again has no
official listing (deferred, second cycle); the two MissingUpstream removals
(`openai/gpt-realtime-2.1`, `xiaomi/mimo-v2.5-pro-ultraspeed`) remain
preserved per prior official-page listings. Venice Deprecation Tracker was
unreachable this cycle (TLS reset from three routes), so
`qwen3-235b-a22b-thinking-2507` stays inside its 30-day window per the
2026-12-05 record, unverified this cycle. Supplement ledger stays 60 models;
coverage routes 586; `coverage --check` passes on the unchanged tree; docs
tables unchanged.

## Incremental review: 2026-12-05

Pinned payload: SHA-256
`f87bdb61077f48726f92d2cabc25ac4e8ad5659534a66493a5a21f3e52c6ad0c`,
6,753,669 bytes, sampled December 4, 2026 20:44 UTC, against main
`26c99bf34`. Pinned refresh (with `--supplement-path`): 12 drafted / 57
retained / 2 removed / 139 deferred.

**New model metadata — MiniMax-M4 (minimax@default/MiniMax-M4).** Mirrors
the reviewed MiniMax family entries: context_window_tokens 1,000,000,
effective_context_window_percent 95, auto_compact_token_limit 950,000,
default_max_output_tokens and max_output_tokens_upper_limit 262,144 (pinned
upstream sample value; the official MiniMax API docs page
platform.minimax.io/docs/guides/text-generation, dateModified 2026-12-03, and
the official research blog confirm the 2026-12-03 release of the
natively multimodal M4 with a 1M context window), supports_reasoning true
with low/medium/high/xhigh/max effort options, image_input true (natively
multimodal, text+image input modalities). Field sources are `model_builtin`
for reviewed fields and `derived` for budget fields, matching the sibling
entries. Supplement ledger 59→60 models; coverage routes 585→586; docs tables
gain one row (432→433). `metadata-review.json` gains the
`minimax@default/MiniMax-M4` baseline entry; `coverage --check` passes
against it.

Declined / deferred metadata signals: the 10 repeat drafted candidates carry
no new official capacity evidence; `dashscope/qwen4-35b-a3b` appears only in
aggregator data with no official DashScope listing captured this cycle
(deferred); the two MissingUpstream removals remain preserved per prior
official-page listings; the Venice Deprecation Tracker entry for
`qwen3-235b-a22b-thinking-2507` (Deprecated, removal date 2026-12-03,
replacement `qwen3-235b-a22b-instruct-2507`) is recorded with a scheduled
recheck — the route stays inside the 30-day listing window and the
replacement holds no #092 admission trait; opencode-go listing growth
(glm-5.4, qwen4-max, minimax-m4, longcat-2.5, beam-contributor) is
runtime-derived per #4760 with no static metadata change; Tencent TokenHub
`minimax-m4`/`step-5` additions and the MiniMax M4 propagation to
minimax-cn/m-plan remain a recorded follow-up review, not adopted here.

## Incremental review: 2026-12-04

Pinned payload: SHA-256
`76b0644279393a59cdc508e4dc901b2c5f09f06167cd49b609fd682aa4baf079`,
6,713,204 bytes, sampled December 3, 2026 20:30 UTC, against main
`57a851fb1`. Pinned refresh (with `--supplement-path`): 10 drafted / 56
retained / 2 removed / 139 deferred.

**New model metadata — GLM-5.4 (mistral@default/zai-glm-5-4).** Mirrors the
reviewed mistral zai-glm-5-3 entry: context_window_tokens 1,048,576,
effective_context_window_percent 95, auto_compact_token_limit 996,147,
default_max_output_tokens and max_output_tokens_upper_limit 128,000 (pinned
upstream sample value; Mistral official pages unreachable from this network,
existence and 1M context corroborated by the official news announcement and
search-index snippets), supports_reasoning true with low/high/max effort
options, image_input false (conservative omission: third-party reports claim
image input, the upstream sample does not). Field sources are `model_builtin`
for reviewed fields and `derived` for budget fields, matching the sibling
entries. Supplement ledger 58→59 models; coverage routes 584→585; docs tables
gain one row (431→432). `metadata-review.json` gains the
`mistral@default/zai-glm-5-4` baseline entry; `coverage --check` passes
against it.

Declined / deferred metadata signals: the 9 repeat drafted candidates carry no
new official capacity evidence; the two MissingUpstream removals remain
preserved per prior official-page listings; upstream description and capacity
backfill drift on existing supplement entries (moonshot kimi-k3.1-pro, gemini
flash) lacks endpoint-specific review and is not adopted; `mistral/zai-glm-5-4`
upstream fields were adopted only after the December 3 day-zero announcement
provided official existence evidence (the same candidate was declined on
December 3 for lack of an official listing). Special endpoint membership shows
no new mapped candidates; `amd-tokenlab` / `tokenharbor` stay unassociated.

## Incremental review: 2026-12-03

Pinned payload: SHA-256
`b7e55ec646b5ca6ec1672683fe4acfaa47d7d36b7115c09e0a77e12ccb2b1e27`,
6,713,009 bytes, sampled December 2, 2026 20:31 UTC, against main
`0fa3d7aed`. Pinned refresh (with `--supplement-path`): 12 drafted / 56
retained / 2 removed / 139 deferred; supplement stays at HEAD.

**New model metadata — GLM-5.4 (bigmodel@default, zai@default).** Mirrors the
reviewed glm-5.3 entries: context_window_tokens 1,000,000,
runtime_max_output_tokens field source `route_builtin` at 131,072 (table
caliber per the glm-5.3 precedent; the Zhipu model page documents 128K output
and 1M context, Volcengine plan tables 1024K/128K), supports_reasoning via
the effort ladder registered in `holon-model-catalog/src/lib.rs`, and
image_input true (Zhipu page documents image and video input).
Preferred-model ordering is unchanged (glm-5.3 stays first on both
providers). Ledger 582→584 routes; snapshot regenerated (354 models);
docs tables gain the two rows.

Declined / deferred metadata signals: `mistral/zai-glm-5-4` has no Mistral
official listing (sample-only, deferred); `anthropic/claude-sonnet-4-5`
appears removed only in the models.dev sample while Anthropic docs still list
it (no retirement action); opencode-go sample carries 45 members vs the 35
live `/v1/models` members — membership is runtime-derived from the live
listing, so the sample-side growth is aggregation drift with no catalog
impact; new venice entries fail the #092 admission policy (empty traits or
betaModel). Mistral official models.md still lists no `-latest` alias rows
(codestral-latest / mistral-medium-latest upstream deprecation remains
unconfirmed by official evidence). kimi-k2.8-preview output at 128K is
confirmed consistent with the adopted route facts.

## Incremental review: 2026-12-02

The December 2 Beijing cycle pinned the live `models.dev` payload
(`772fe26ea4013217abdef44bff09958c4358db1a48067d85066ff9825acf70f3`,
6,617,971 bytes, sampled **December 1, 2026 20:44 UTC**) against main
`02d44fa32`. The pinned refresh (with `--supplement-path`) reported 9 drafted,
56 retained, 2 removed, 147 deferred. Every drafted candidate repeated a
December 1 declined entry, and both removals are the retained MissingUpstream
pair (`openai/gpt-realtime-2.1` — still in the public OpenAI model index with
its own model page; `xiaomi/mimo-v2.5-pro-ultraspeed` — still on the official
Xiaomi page), so no capacity or route fact changes and the supplement stays at
HEAD.

Volcengine's official plan JSON and plan tables now uniformly state a
128000 max output for `kimi-k2.8-preview` (context 1024000 unchanged),
confirming the value adopted on November 29. The official Aliyun
Coding Plan page omits `glm-4.7` (and the previously ruled retained
qwen3-max/qwen3-coder ids); under the recorded boundary that plan-page absence
is not retirement evidence, `dashscope@coding-plan/glm-4.7` keeps its reviewed
capacity facts. The Go model listing held at 35 members with no capacity edits.
Mistral's newly hosted beta `deepseek-v4.1-flash-1017` and Venice's
nemotron-cascade-2 removal / nemotron-3.5-lightning New flags touch no
reviewed route (search-snapshot evidence; both vendor domains were
network-reset from this host), and Mistral's `-latest` deprecation flags
remain without any official contract line, so all reviewed capacities are
preserved unchanged.

Result: zero route changes this cycle.

## Incremental review: 2026-12-01

The December 1 Beijing cycle pinned the live `models.dev` payload
(`8941cc1098f31a496c2bc14c6d6eab1dae039f496f64e6c52a120a13e248e86e`,
6,898,484 bytes, sampled **November 30, 2026 20:31 UTC**) against main
`95cae4fcd`. The first pinned refresh omitted `--supplement-path`; its fresh
49-model draft was discarded and the checked-in supplement was refreshed in
place: 9 drafted, 56 retained, 2 removed, 147 deferred. Every drafted candidate
was declined under a recorded boundary, so the supplement is restored to HEAD
unchanged.

Adopted route changes (all from the official
[Go model listing](https://opencode.ai/inference/go/v1/models), 2026-11-30
20:39 UTC, SHA-256
`252329e67deebfade76d1c8f7959d76da762608de2377ae0d07e215585dcb551`):

| Change | Facts |
|---|---|
| `opencode-go@{default,messages,responses}/hy4-flash-free` → `hy4-flash` | Free→paid ($0.07/$0.281); reviewed facts unchanged: 1048576 context, 983040 input, 65536 output, efforts `none`/`high`, image input. |
| `opencode-go@{default,messages,responses}/step-5-preview` → `step-5` | Pure rename; 1000000/65536 and pricing identical. `step-5-preview-free` untouched. |
| `opencode-go@{messages,responses}/kimi-k2.7-code` removed; `@default` retained as a historical mapping | Mirrors `kimi-k2.6`/`deepseek-v4-flash`/`glm-5.1`/`longcat-2.5-preview-free`; listing 37→35 members, `hungerg-free` also gone (never had routes). |

Evaluated and not adopted: the three `macaron-v1.1` drafts (Singapore-only
scope), the four `gpt-6*` healthcare variants (absent from the
[OpenAI model index](https://developers.openai.com/api/docs/models.md), SHA-256
`17ccdfe4098e838f457e2b6b104dd7ba934382220db78f7e11946d90b1af0687`),
`stepfun/step-5` (no official StepFun source captured this cycle),
`volcengine/kimi-k3-1-pro-261024` (internal response-only identifier), and the
`dashscope/kimi-k3.1-pro-prime` capacity claim null→1048576/1048576 plus the
`dashscope/kimi-k3` description tweak (aggregator-only, no Alibaba evidence).
`openai/gpt-realtime-2.1` and `xiaomi/mimo-v2.5-pro-ultraspeed` stay
MissingUpstream-retained: the OpenAI index still lists Realtime 2.1 and
Xiaomi's pages still list the ultraspeed model.

Scheduled retirements recorded with no route change: Tencent
[2602](https://cloud.tencent.com/announce/detail/2602) retires `hy3`,
`hunyuan-t1-vision-20250916`, `hy-vision-2.0-instruct`, `hy-role`, and
`hunyuan-role-latest` at Beijing 2026-12-30 00:00 (nine `tencent-tokenhub`
routes affected; `opencode-go@*/hy3` unaffected while the Go listing serves
`hy3`); Mistral models.md (Wayback capture, byte-identical to the 11-18
archive) deprecates `mistral-medium-3-5`/`mistral-large-2512` with retirement
2027-04-30 and no in-ledger routes, while upstream `codestral-latest`/
`mistral-medium-latest` deprecated flags stay uncorroborated because the
official table carries no `-latest` alias rows.

Re-verified unchanged: all five in-ledger Venice routes match the live
[models API](https://api.venice.ai/api/v1/models) fields exactly
(`venice-uncensored-1-2` 128000/8192 included); lightning lost `betaModel` but
keeps `traits: []`, so decision #092 still blocks admission (capacity now
262144/32768). DashScope `qwen4-max-preview` is confirmed retired with
automatic routing to `qwen4-max`
([qwen4-max page](https://www.alibabacloud.com/help/en/model-studio/qwen4-max));
no in-ledger route. `gemini-4-argon`: Google's
[models index](https://ai.google.dev/gemini-api/docs/models) prose "Max output
64K / 1M tokens" conflicts with the upstream `google` entry's 32768; ambiguous
prose is not converted and `gemini@default/gemini-4-argon` keeps 32768 pending
a precise google@default contract; the Go promo-price expiry is a cost change
only.

## Incremental review: 2026-11-30

The November 30 Beijing cycle pinned the live `models.dev` payload
(`9aafdb9c4650d3a5764255e70a30e5ece63d549ab5b2a6af588ea1a9619cd8de`,
6,900,321 bytes, sampled **November 29, 2026 20:32 UTC**) against main
`0fd346182`, and drafted eight supplement candidates plus two MissingUpstream
removals. No route changed this cycle; every candidate was resolved against
official endpoint sources and declined under a recorded boundary.

Evaluated and not adopted:

- `venice/nvidia-nemotron-3-5-lightning-30b-a3b`: the official
  [models API](https://api.venice.ai/api/v1/models) (reader channel; local
  direct HTTPS resets) returns the entry live with 1,000,000 available
  context tokens, 32,768 max completion tokens, reasoning and function
  calling, but `betaModel: true` and empty traits. The Venice catalog policy
  ([implementation decision 092](../docs/implementation-decisions/092-venice-model-catalog.md))
  admits only current stable text models carrying the `default`,
  `default_reasoning`, `default_vision`, `default_code`, or
  `most_uncensored` traits; the fast-changing recommendation and beta
  inventory stays with runtime discovery.
- Five upstream `status=deprecated` Venice records
  (`qwen3-235b-a22b-thinking-2507`, `minimax-m25`, `minimax-m27`,
  `nvidia-nemotron-3-nano-30b-a3b`, `xiaomi-mimo-v2-5`): the same official
  API returns each `offline: false` with no deprecation field, and the
  marketing pages still sell them. Aggregator drift; the routed
  `qwen3-235b-a22b-thinking-2507` stays.
- `opencode-go` translated gemini-4-argon capacities: the official
  [Go listing](https://opencode.ai/inference/go/v1/models) sampled 20:43 UTC
  (SHA256 `adece7d136aad1efed45ef4799038eac939cffc6bc938ff08029f87e0d69e877`;
  both listing spellings byte-identical, 49,366 bytes) publishes the
  model-level limit 1,048,576/65,536, and Google's
  [model card](https://ai.google.dev/gemini-api/docs/models) corroborates the
  1M context. Capacity certification on this provider follows each model's
  native protocol route only (`claude-haiku-5-5` Messages, `gpt-6-luna` and
  `grok-4.7` Responses, Hy4 and `glm-5.3` Chat); gemini-4-argon's native Go
  API is Google generate-content/interactions, which Holon does not register,
  so the Chat, Messages, and Responses routes keep conservative facts and the
  ledger's recheck entries stay open for translated-surface evidence. The
  limit was already present in the 2026-11-26 listing sample, so the upstream
  field change is aggregator catch-up.
- `mistral-large-latest` capacity: the official
  [models overview](https://docs.mistral.ai/models.md) (reader channel) lists
  no `-latest` alias row at all, and the
  [Large 4 page](https://docs.mistral.ai/models/mistral-large-4-0) publishes
  no output-token ceiling and no alias binding statement. No official alias
  capacity contract exists to adopt; the routed `mistral-large-4` already
  carries its recorded 1M/262,144 facts and the `-latest` route keeps its
  current values.
- MissingUpstream drafts `openai/gpt-realtime-2.1` and
  `xiaomi/mimo-v2.5-pro-ultraspeed`: OpenAI's public
  [model index](https://developers.openai.com/api/docs/models.md) still lists
  GPT-Realtime-2.1 and Xiaomi's official
  [model page](https://mimo.mi.com/models/en-US/mimo-v2.5-pro-ultraspeed)
  still lists the ultraspeed ID; upstream index absence is not retirement
  evidence and both routed models stay.
- The drafted `macaron-v1.1` international series, OpenAI `gpt-6*` healthcare
  variants, and Volcengine internal dated identifiers remain deferred as in
  the previous cycles.

Confirmations with no change: Volcengine Coding/Agent Plan still publish
1024K/128K for `kimi-k2.8-preview` — adopted 2026-11-29 — and the GLM-5.4
client/table output conflict is unchanged; Tencent's language-model table
still lists Hy-MT2 alongside Hy-MT3; Xiaomi's official pages still list the
mimo-v2.5-pro-ultraspeed ID; DashScope's `qwen4-max` formal page is unchanged
and `qwen4-max-preview` remains absent from every upstream endpoint (retired
2026-11-26 boundary); the international coding-plan "(supports image
understanding)" notes match already-recorded `image_input` facts; OpenAI's
public model index is substantively unchanged (GPT-Rosalind is an
approval-gated model, not a catalog candidate). OpenRouter's official API
confirms `moonshotai/kimi-k2` and `qwen/qwen3-235b-a22b-thinking-2507` were
removed there, but neither is routed through OpenRouter and `openrouter/auto`
is still listed. The OpenAI Codex docs now 308-redirect to
`learn.chatgpt.com`; the target is outside this cycle's source allowlist and
remains a follow-up verification item, not a catalog change.

The refreshed `models.dev` snapshot, artifact, refresh summary, and drafted
supplement are sampled evidence for this review and are restored, not
committed; no route, ledger, or registry change is part of this cycle.

## Incremental review: 2026-11-29

The November 29 Beijing cycle pinned the live `models.dev` payload
(`550dbcd731a6f…`) and drafted eight new supplement candidates plus three
removals. Three retirements were executed, two Volcengine subscription routes
gained exact limits, and three Tencent TokenHub translation routes were
admitted.

Retired with official evidence (the pages state a deprecated model answers
until its retirement date and a retired model no longer does):

- `mistral/labs-leanstral-1-5-1`: the [Leanstral 1.5 page](https://docs.mistral.ai/models/leanstral-1-5.md)
  marks the model Deprecated with deprecation 2026-09-29 and retirement
  2026-09-30 (elapsed), no replacement, 256K context. The models overview
  lists no surviving leanstral ID, and no upstream node exists for the ID.
- `mistral/glm-5-2` and `mistral/zai-glm-5-2`: the [GLM 5.2 page](https://docs.mistral.ai/models/zai-glm-5-2.md)
  binds `v5.2`, `zai-glm-5-2`, and `glm-5-2` to one model, Deprecated with
  deprecation 2026-09-29 and retirement 2026-10-31 (elapsed), replacement
  `zai-glm-5-3` (already routed). The upstream snapshot still carries the two
  deprecated nodes; elapsed official retirement controls over lagging
  aggregator nodes.

Adopted:

- `volcengine@coding/kimi-k2.8-preview` and `volcengine@plan/kimi-k2.8-preview`:
  the [Coding Plan table](https://ark.volcengine.com/region:cn-beijing/docs/coding-plan-personal-plan-overview.md)
  and [Agent Plan table](https://ark.volcengine.com/region:cn-beijing/docs/agent-plan-personal-plan-overview.md)
  both list Kimi K2.8 Preview with 1024K context and 128K maximum output, and
  the [Agent Plan client configuration](https://ark.volcengine.com/region:cn-beijing/docs/agent-plan-personal-opencode.md)
  pins the exact integers `context: 1024000` and `output: 128000`. Both
  subscription routes therefore record **1024000** context and **128000**
  output ceiling, resolving the earlier boundary where the client showed
  65536 while the plan pages showed 128K. GLM-5.4 keeps its narrower
  2026-11-26 coding-only contract because its client configuration (output
  65536) still conflicts with the plan tables.
- `tencent-tokenhub@default/hy-mt3-{lite,plus,pro}`: the
  [protocol matrix](https://cloud.tencent.com/document/product/1823/130079)
  marks the three Hy-MT3 IDs Chat-only (Responses and Anthropic ❌) with
  Hy-MT2 kept as compatibility aliases, and the [language-model table](https://cloud.tencent.com/document/product/1823/130051)
  lists them as first-class translation models. The published 8k/4k/4k
  units stay abbreviated without exact integers, so capacities remain
  unknown; the routes mirror the existing Hy-MT2 Chat-only treatment.

Not adopted:

- `tencent-tokenhub/mimo-v2.5-pro` re-admission: TokenHub announcement 2494
  retired the ID on 2026-10-20 and nothing re-admits it; the model tables and
  protocol matrix have listed it since before the retirement, and the newly
  appeared upstream node is aggregator drift, not a Tencent contract.
- `volcengine/doubao-embedding-vision`: a plan-table embedding/vision row is
  not a chat route; the prior boundary stands.
- Fireworks pricing rows for `inkling-2-small`, `inkling-2-mini`,
  `hy4-flash`, and `qwen4-max`: pricing plus app links without a changelog
  entry, per-model page, or capability/limit data is not an admission
  contract; the main site stays unreachable.
- The drafted `macaron-v1.1` international series, OpenAI `gpt-6*` healthcare
  variants (still absent from the public model index), and Volcengine
  internal dated identifiers remain deferred as in the previous cycle.

The refreshed `models.dev` snapshot, artifact, and refresh summary are sampled
evidence for this review and are not part of the patch; only reviewed catalog
entries and their ledgers are committed. The supplement records the sampled
payload revision in `upstream_revision` so the review stays traceable to the
payload it read.

## Incremental review: 2026-11-28

The November 28 Beijing cycle refreshed the live `models.dev` payload and
drafted twelve new supplement candidates, three upstream removals, and
reasoning-effort edits on six retained Volcengine entries. Only candidates
with an official same-endpoint contract were admitted.

Adopted as reviewed supplement entries with default routes:

- `bigmodel/glm-5.3-flashx-legal` and `zai/glm-5.3-flashx-legal`: the
  [Zhipu GLM-5.3-Flash/FlashX page](https://docs.bigmodel.cn/cn/guide/models/vlm/glm-5.3-flash)
  and the [Z.ai GLM-5.3-Flash page](https://docs.z.ai/guides/vlm/glm-5.3-flash.md)
  list the model code `glm-5.3-flashx-legal` with a 1M context window, 128K
  maximum output, video/image/text/file input, and a recommended
  `reasoning_effort: max` listed alongside `temperature: 1` and `top_p: 0.95`.
  Text parameters are stated to be consistent with GLM-5.3, so the accepted
  effort tiers stay `low/high/max`; the only hard restriction is
  `thinking.type` restricted to `enabled`. Reviewed facts keep
  **1000000** context and **131072** output.
- `dashscope/glm-5.3-prime`: the
  [Model releases page](https://help.aliyun.com/zh/model-studio/newly-released-models)
  entry dated 2026-09-20 documents GLM-5.3-Prime as the high-speed GLM-5.3
  variant with a 1M context window, 128K output, and three thinking-depth
  levels, for text generation and deep thinking only. Vision stays omitted
  and the reviewed effort list stays `low/high/max`.
- `dashscope/kimi-k3.1-pro-prime`: the same page (2026-11-19 domestic,
  2026-11-16 international) describes Prime as the speed-oriented variant of
  Kimi-K3.1-Pro with identical capability and usage limits, and the
  [Kimi-K3.1-Pro model page](https://help.aliyun.com/zh/model-studio/kimi-k3-1-pro)
  publishes **1048576** context and **1048576** maximum output. Because the
  existing `dashscope@default/kimi-k3.1-pro` review keeps the exact Beijing
  Anthropic-compatible capacity unknown, the Prime route keeps null
  capacities plus an unknown-capacity review entry instead of extending the
  published numbers to this protocol.

Not adopted:

- `dashscope/mindlab/macaron-v1.1-{coding-venti,venti,venti-pro}`: the
  [Model releases page](https://www.alibabacloud.com/help/en/model-studio/newly-released-models)
  lists the Macaron V1.1 series only under the international (Singapore)
  deployment scope. `dashscope@default` targets `dashscope.aliyuncs.com`, so
  no Beijing default-route admission is evidenced; the drafted entries and
  their vision flags stay deferred.
- `volcengine/kimi-k3-1-pro-261024`: the
  [Ark model list](https://ark.volcengine.com/region:cn-beijing/docs/model-list.md)
  does list this dated row with 1024K context, 1024K maximum answer, and
  multimodal understanding, but the reviewed
  [K3.1 native card](https://ark.volcengine.com/models/kimi-k3-1-pro.md)
  establishes `kimi-k3-1-pro` as the direct invocation ID and records the dated
  `261024` spelling as an internal response-only identifier, not a direct API
  alias. The refresh route is not admitted; `volcengine@default/kimi-k3-1-pro`
  remains the reviewed ID, with its output ceiling still unresolved.
- `openai/gpt-6-astra-healthcare`, `openai/gpt-6.1-sol-healthcare`,
  `openai/gpt-6.2-astra-healthcare`, and `openai/gpt-6.2-sol-healthcare`:
  neither the [OpenAI model index](https://developers.openai.com/api/docs/models)
  nor its Markdown export mentions a `healthcare` variant. A draft is not an
  OpenAI public-API contract and none is admitted.
- Six retained Volcengine entries received upstream `reasoning_effort_options`
  narrowing. The deep-thinking reference states that every supported model
  accepts all seven tiers and maps the rest, so these edits are not a
  documented capability change; the previously reviewed lists are restored.
- `mistral/labs-leanstral-1-5-1`, `openai/gpt-realtime-2.1`, and
  `xiaomi/mimo-v2.5-pro-ultraspeed` are preserved, including the
  `xiaomi@token-plan` route registration: a model vanishing from the
  models.dev snapshot is not by itself a retirement contract.

The refreshed `models.dev` snapshot, artifact, and refresh summary are sampled
evidence for this review and are not part of the patch; only reviewed catalog
entries and their ledgers are committed. The supplement still records the
sampled payload revision in `upstream_revision` so the review stays traceable
to the payload it read, while the checked-in snapshot and artifact keep the
previously committed pin until a reviewed snapshot refresh lands together with
them.

## Incremental review: 2026-11-27

The November 27 Beijing cycle re-sampled the official Tencent TokenHub pages:
the [Messages guide](https://cloud.tencent.com/document/product/1823/130051) and
the [thinking/effort reference](https://cloud.tencent.com/document/product/1823/135874)
both returned HTTP 200. They document Anthropic Messages serving for the
TokenHub language-model table, including `thinking.type` and
`output_config.effort`.

The `tencent-tokenhub@messages` route baseline was refreshed from the reviewed
Chat facts for the same models. Published Chat limits and documented
reasoning/vision support carry over per model; capacities without affirmative
evidence stay `unknown` with an owner, date, reason, and recheck entry rather
than being inferred from another protocol. The `@responses` routes keep their
conservative compatibility facts.

For `opencode-go`, default turn selection moves to `@messages/minimax-m3`
because the previously recorded public
[Go endpoint table](https://opencode.ai/docs/console/go/) and
[Go model listing](https://opencode.ai/inference/go/v1/models) publish one
per-model table across protocols. This review adds no new capability or limit
facts; only the preferred route changes.

## Incremental review: 2026-11-26

The November 26 Beijing cycle re-sampled 71 official Volcengine and other
special-endpoint sources. The relevant Volcengine sources were all HTTP 200:
the [model list](https://ark.volcengine.com/region:cn-beijing/docs/model-list.md),
[general deprecation notice](https://ark.volcengine.com/region:cn-beijing/docs/model-deprecation-notice.md),
[Coding Plan deprecation notice](https://ark.volcengine.com/region:cn-beijing/docs/coding-plan-personal-model-deprecation.md),
[Agent Plan deprecation notice](https://ark.volcengine.com/region:cn-beijing/docs/agent-plan-personal-model-deprecation-announcement.md),
and [Coding Plan overview](https://ark.volcengine.com/region:cn-beijing/docs/coding-plan-personal-plan-overview.md).

The notices confirm the following route-level changes:

- Remove the `doubao-seed-2-0-code-preview-260215` default, Coding Plan, and
  Agent Plan routes after its **November 24, 2026 14:00 UTC+8** EOS.
- Remove the Coding Plan route for `doubao-seed-2-0-lite-260215` and the
  Agent Plan routes for `doubao-seed-2-0-lite-260215` and
  `doubao-seed-2-0-mini-260215`; their EOS was **October 22, 2026 14:00
  UTC+8**.
- Remove `kimi-k3` from Coding Plan and Agent Plan after its **November 25,
  2026 14:00 UTC+8** EOS. The dated `doubao-seed-2-0-pro-260215` routes remain
  because their separately published EOS is **January 22, 2027 14:00 UTC+8**.

The Coding Plan overview newly lists `glm-5.4` with **1024K context** and
**128K maximum output**. Those exact limits are recorded only for
`volcengine@coding/glm-5.4`; the existing Agent Plan route remains conservative
with unknown exact capacity. No general API route, default route, or unrelated
subscription route inherits these limits.

## Incremental review: 2026-11-25

The November 25 Beijing cycle sampled the official
[Qwen4-Max-Preview page](https://help.aliyun.com/zh/model-studio/qwen4-max-preview)
at SHA256
`183fb985b5a7c18f3a9a37351cefed1e2072faf19e3d4dc60ef0681db35f78b9`.
Its published window changed from **November 25, 2026 at 24:00 UTC+8** in
the prior sample to **November 25, 2026 at 10:00 UTC+8**, and still says the
model goes offline after the preview.

A post-boundary recheck at 10:03 UTC+8 sampled the same page again (Chinese
SHA256 `c61465a00a2edec1d9c66210e9207a0a379dbdf5c248f9ab620ce1989e36637c`,
English SHA256
`198c3e84651f00cb5a2c09f50d7e04e4a66c20346e5708b9f3a392af52a06429`). The
extracted page text is unchanged from the 04:00 sample; the raw bytes differ
only in analytics beacon tokens. Both language versions still bound the
preview to 10:00 UTC+8 on the same date and still say the model is retired
afterwards, so the removal rests on an elapsed published deadline rather than
on a later listing change. The personal and team Token Plan tables still
showed the preview entitlement at that hour; that documentation lag is
recorded as such instead of being read as continued availability. The formal
Qwen4 model and its Token Plan route are unaffected.

## Incremental review: 2026-11-24

The November 24 Beijing review tested models.dev sample
`d6cd7d0ed36ab4d77a34a28f8b9467d645d9a652867da336892a6ae6f1b6cf1b`
against `f6f9cff42`. Refresh and validation passed, but the coverage gate
caught the preview refresh dropping `mistral@default/labs-leanstral-1-5-1`
from the supplement. We could not verify retirement with Mistral, so we
retain the prior snapshot, artifact, supplement, and refresh report rather
than remove that route or weaken the gate. The preview refresh also changed
the Gemini Flash Latest description and found two new Together upstream
candidates; neither was used to change a shipped route.

- Volcengine's [Agent Plan table](https://ark.volcengine.com/region:cn-beijing/docs/agent-plan-personal-plan-overview.md)
  shows `1024K` context and `128K` maximum output. Its
  [OpenCode examples](https://ark.volcengine.com/region:cn-beijing/docs/agent-plan-personal-opencode.md)
  use `1024000` and `65536` in client configuration and list text and image
  input on the Responses model. Do not convert table abbreviations into
  exact hard limits or treat client settings as provider defaults.
  Keep output default, context and output ceiling unknown; no reasoning
  effort levels or parallel tool calls are claimed.
- The [general Volcengine Responses reference](https://ark.volcengine.com/region:cn-beijing/docs/create-model-responses-api.md)
  now describes `max`, not `high`, as the default effort for
  `glm-5-2-260617`. That does not describe a plan alias. The
  [Qianfan Chat reference](https://cloud.baidu.com/doc/qianfan-api/s/wmwbl48n4)
  now says the omitted `thinking.type` default depends on the model,
  not that it is always `disabled`. This establishes no new per-model
  capability or effort levels.
- The [Gemini 4 Neon model card](https://aistudio.google.com/docs/models/gemini-4-neon#pricing)
  now spells out standard pricing separately from batch, other tiers and tool
  fees. Do not use those rows to change the synchronous route's capacity.
  The official Codex model list was byte-identical to the previous sample.
  No credential, account entitlement, or live inference test was performed.

## Incremental review: 2026-11-23

The November 23 Beijing cycle pins the November 22, 2026 20:31 UTC
models.dev sample at
`4fe96995535dc6490a940773570609cdb71bf3b635f047fdecdfa25ec32301da`,
against main `03cd2e504`. Its Holon projection adds one Chutes model
and modifies six unreviewed records; those changes do not grant new
routes. OpenCode Go is reviewed from its own service, not from that sample.

- The public [Go catalog](https://opencode.ai/inference/go/v1/models)
  and [Chat-base catalog](https://opencode.ai/inference/go/openai/v1/models)
  returned identical bytes (SHA256
  `4130db462960d3244ff95f94b4106c79459452d318048a95c2cf3eb73da478c4`).
  For exact `id=longcat-2.5`, `api.chat-completions.base_url` identifies
  the registered Go Chat base, `limit.context=1000000`,
  `limit.output=262144`, and `modalities` is text/image input, text
  output. Reasoning and tools are listed, but the reasoning toggle
  is not a list of effort levels. No output default, translated route,
  explicit cache policy, or subscriber eligibility is inferred.
- The public [Go plan page](https://opencode.ai/docs/console/go/)
  (SHA256 `79849218f6933afed74d7783c19e61772c34710f5ce238b47bf31f83fa9ae6fc`)
  gives workspace privacy and tier-specific usage constraints. These
  are not runtime model limits or persistent API prices. No
  authenticated inference or account entitlement test was performed.

## Incremental review: 2026-11-22

Pinned models.dev SHA256
`14061cdeb6e453b851411c23deb135cd5f4a7b4892687c360ac09cfe61a241b9`,
sampled **November 21, 2026 20:32 UTC**, against main `c6e91ec84b`.
Three reviewed records are removed this cycle — the OpenCode Go
`glm-5.2` default, messages, and responses routes (642 records remain)
— and every other reviewed record is byte-identical in the refresh
coverage delta.

- OpenCode Go `glm-5.2` three-day removal chain: public [model
  listing](https://opencode.ai/inference/go/v1/models) at 31 models with
  only `glm-5.3`/`glm-5.3-flash` on November 19, 20, and 21 (SHA256
  `f5af4fda…`, `33aa8f2c…`, `82b21090…`); [detail
  probe](https://opencode.ai/inference/go/v1/models/glm-5.2) 404 on
  November 20 and 21; [console data-retention
  table](https://opencode.ai/docs/console/go/) row deletion November 21
  (`f2d03804…` → `babeff1a…`, sole edit in the 65 KB page);
  [llms.txt](https://opencode.ai/docs/llms.txt) byte-identical with zero
  glm entries and no changelog (`7fdbad26…`).
- Corroborating samples with no metadata effect: NVIDIA public listing
  byte-identical at 33 models; z-ai `glm-5.2` NIM reference still live;
  MiniMax retired-model tables and M Plan pages unchanged; Moonshot
  dual-site K2 window unchanged; Codex models catalog byte-identical
  (`d50b6749…`). Upstream `family` field rollout, openrouter billing
  edits, and Venice reasoning-options expansions all land on unreviewed
  entries.

## Incremental review: 2026-11-21

Pinned models.dev SHA256
`2e27cd6ba2500aff8229e7ac17094faab080a9dd1a0227f4a0669bad16694b81`,
sampled **November 20, 2026 20:31 UTC**, against main `3413f4d8`.
No reviewed capacity or metadata record changed; zero reviewed records
appeared in the refresh coverage delta. Two lifecycle boundaries are
registered without route or metadata edits:

- Qianfan `deepseek-v4-flash-0731` retirement row (notice 2026-11-04,
  retirement 2026-12-04, replacement `deepseek-v4.1-flash-1017`):
  [retirement mechanism page](https://cloud.baidu.com/doc/qianfan/s/zmh4stou3),
  sampled 20:35:13 UTC, HTTP 200, SHA256
  `b6357c80ff422e4a7d873a6fc18dcde16c038a72124e7f57f97e5565718e8733`.
- Moonshot K2 end-of-December shutdown, dual-site: [China models
  list](https://platform.moonshot.cn/docs/models.md), 20:41:37 UTC, SHA256
  `21418a87b2990f9f43a9ac549d71ae1019eab0a55e3abd7d5c6bb51f28141cbf`;
  [China pricing page](https://platform.moonshot.cn/docs/pricing/chat.md),
  20:41:36 UTC, SHA256
  `9e0e32590e671bc5478fd350107f4ca9b40949e1e631352cd1f626fe688d95d0`;
  [international models list](https://platform.moonshot.ai/docs/models.md),
  20:41:39 UTC, SHA256
  `ea4ea54487c283ae304e7da20660efe21e7b9b45c38fdfc14168fe5f1e16e194`.

Corroborating samples with no metadata effect: NVIDIA public listing
32→33 entries (+`fastino/gliner2-pii`, non-chat tool model),
[sample](https://integrate.api.nvidia.com/v1/models) 20:41:38 UTC, SHA256
`f6408d63795f970ed8f96a7ef2643d1eb9890a2ef7f2e05a8a2927e693c150fe`;
OpenCode Go listing timestamp-only churn with `glm-5.2` still absent,
[sample](https://opencode.ai/inference/go/v1/models) 20:41:41 UTC, SHA256
`33aa8f2c99d4845b2f901d5821a16525a80e1265429a503051c3430158dcb0f2`.
Volcengine Agent Plan opencode sample output 32000→65536 and image quota
tier Small, [sample](https://ark.volcengine.com/region:cn-beijing/docs/agent-plan-personal-opencode.md)
20:35:17 UTC, SHA256
`463fae09ead08f0de1e55c61c7db75d0e655f2897bf0f85f6790508725e4b789`;
sample-level edits, no route capacity change. See the
[endpoint review](endpoint-review.md#2026-11-21-incremental-review).

## Incremental review: 2026-11-20

`gemini@default/gemini-4-neon`: the native `generateContent` API supports text
and image input with text output and function calling. Keep only the inputs
and capabilities already implemented in the Holon transport. The unified
context is **1,048,576**, and the default and ceiling for one direct
non-streaming REST request without continuation are **65,536**. The four
thinking levels are model metadata; the transport does not send a level
override, so Google applies its default (`high`). The prompt budget of
996,147 is Holon's 95% policy, not a vendor input limit.

- [Exact model card](https://aistudio.google.com/docs/models/gemini-4-neon),
  November 19, 2026 20:35:44 UTC, SHA256 `1ba63d467f68138528c75610a69977555f339170c4e1b2261d1f6d79b1e2ea01`.
- [Neon guide](https://aistudio.google.com/docs/whats-new-gemini-4-neon),
  20:37:00 UTC, SHA256 `42a17b8f84840f9f03b68b98a21337e5516542b6c0ef4023909add13b3728618`.
- [GenerateContent long-decode guide](https://aistudio.google.com/docs/long-decode?generate-content=true),
  20:37:01 UTC, SHA256 `cbe313080aec5003687aca40dc946a1d329f003950047ab62061bfa3feda2bb3`.

The four retired `minimax@default` routes no longer have active metadata
records. Their absence is endpoint-specific, not a change to the
capacities of MiniMax models on unrelated routes. The sampled
[international FAQ](https://platform.minimax.io/docs/faq/models.md)
has SHA256 `0183792f121a53fe2ad6bb724a4fc464b20543959175d85a707025884f37a96d`;
the [China FAQ](https://platform.minimax.cn/docs/faq/models.md)
has SHA256 `ad27a06064bd5ea1130bc38ed6c95383a363e1e9485174c96310dde2c664d3dc`.
See the [endpoint review](endpoint-review.md#2026-11-20-incremental-review)
for the date and subscription boundary.

## Incremental review: 2026-11-19

Pinned models.dev SHA256
`53fe4bbc0f0911bf07abb49956b71302d1cd269817cfac0ace5ea540bd8fad97`,
sampled **November 18, 2026 20:38:31 UTC**, against main `50a4e1e2`.
Upstream still supplies 256000 context and output for the exact
`volcengine/doubao-seed-character-260628` ID. This conflicts with the official
[model list](https://ark.volcengine.com/region:cn-beijing/docs/model-list.md):
128K context/input, 32K answer, 32K reasoning, and 4K answer default.
The list was sampled at **20:39:19 UTC**, HTTP 200, SHA256
`5ea6928ba2e4226d70279ba03ba5e97e914eb90e88e927deecbb61bea8274f4e`.
The previous sample listed 96K input and 128K reasoning; today's corrections
do not establish exact integer token counts.

The independently sampled
[Responses API contract](https://ark.volcengine.com/region:cn-beijing/docs/create-model-responses-api.md)
(20:39:19 UTC, HTTP 200, SHA256
`72a998bc7ae8178ff93a34693d3ad8bda5ebfd67abe23b275ac214816f3ac8ed`)
defines `max_output_tokens` as answer plus reasoning tokens. It establishes
131072 as the three DeepSeek Flash IDs' default, not as Seed Character's
default or a universal hard ceiling. No precise total-output default/ceiling
is established for Seed Character by the separate abbreviated answer and
reasoning maxima.

The
[plan overview](https://ark.volcengine.com/region:cn-beijing/docs/agent-plan-personal-plan-overview.md)
(20:39:19 UTC, HTTP 200, SHA256
`191734f14310b9377457b434088f73ed1d31f08fdd66cca66114f9cf510ad10b`)
does not establish independent capacity for that exact dated ID.
The shared projection withdraws the conflicting context/output values and
derived auto-compaction from both retained routes, without inferring plan
eligibility or importing another model's limits. Unknown capacity must remain
distinct from runtime fallback execution budgets.

The exact-provider/date regression includes adjacent-date and other-provider
controls, and a catalog integration regression covers both final routes.
Strict complete-object assertions passed: only the two retained Seed Character
routes change, while the other 646 complete objects and ledger records remain
unchanged. Only the matching ledger entries are reviewed as unknown; local
128000 prompt / 8192 execution-output fallback budgets are not provider limits.
Final fixed regeneration, validation, 648-route coverage, strict assertions,
224 catalog tests (one ignored), 51 domain tests, 516 provider tests,
formatting and both warning-gated all-target checks passed.
The complete lib-c run remains non-green: 804 passed, four failed, seven ignored.
Two non-IPv6 failures each passed two exact isolated reruns; the original
concurrent failures and two listener address/network errors remain recorded.
Independent seven-file production/evidence review found no confirmed findings.
Neither that review nor the initial unchanged coverage replaces full acceptance.
The [endpoint review](endpoint-review.md#2026-11-19-incremental-review)
records all other contract changes and unresolved boundaries.

## Incremental review: 2026-11-18

Pinned models.dev SHA256
`3a6ced626e1b3e47270eb82c15ed55ab967ae74948634d46e6f7b3c7a0e4c4de`,
sampled **November 17, 2026 20:35:16 UTC**, against main `6198b476`.
Public contracts are separate from account qualification and live inference.
Unchanged fields are preserved, not newly certified.

| Exact route / field | Reviewed contract and boundary | Primary evidence sampled November 17 UTC |
|---|---|---|
| `openai/gpt-6.2-sol`, `openai/gpt-6.2-astra` | Ordinary API context 1,050,000, maximum input 922,000, output ceiling 128,000; image/text input and function calling. Do not transfer these limits to Codex. Base prices have separate long-context/cache billing conditions. | [Sol](https://developers.openai.com/api/docs/models/gpt-6.2-sol), [Astra](https://developers.openai.com/api/docs/models/gpt-6.2-astra) |
| `openai-codex/gpt-6.2-sol`, `gpt-6.2-astra`, `gpt-6.1-sol` | Default contexts 500,000 / 272,000 / 500,000, respectively. 872,000 is an opt-in maximum, not the default. New IDs preserve unknown output and explicit auto-compaction limits; expose low/medium/high/xhigh/max without adopting ultra's automatic delegation. No account-access or client-version guarantee. | [Pinned official Codex inventory](https://github.com/openai/codex/blob/8011b92bc82d4cc1b6dc3f35c0cd28768c797c97/codex-rs/models-manager/models.json), blob `56e0f43cb66259e3b8d5a59d8ff12f41e1c8be06`, SHA256 `d50b6749506d97e5f334dbabcb666eb1689f423cf3e88cfabdcf3c536b873068` |
| `tencent-tokenhub@default`, `@messages`, `@responses` / `minimax-m2.7` | Retired November 17, 23:59:59 UTC+8; remove all three routes and keep the alternate `minimax-m-2-7` absent. Account-qualified M3 migration is not continued access to the old model. Do not extend this notice to another provider or plan. | [TokenHub/CloudBase notice 2511](https://cloud.tencent.com/announce/detail/2511), independently fetched 20:44:09 UTC |
| DashScope Qwen4 API / Token Plan | Formal API adds Batch support, not a new agent request protocol. Preview remains a time-limited Token Plan entitlement. Team preview no longer lists the personal page's additional night discount; keep pricing/eligibility independent. Messages output defaults and explicit cache qualification remain unknown. | [Formal API](https://help.aliyun.com/zh/model-studio/qwen4-max), [personal Token Plan](https://help.aliyun.com/zh/model-studio/token-plan-personal-overview), [team Token Plan](https://help.aliyun.com/zh/model-studio/token-plan-team-overview) |

The eleven-prefix evidence group archived 50 successful official responses;
the fifteen-prefix group archived 77 responses (72 successful, five failed).
Failed/empty pages are not evidence of retirement or lack of support. The four
DashScope prefixes and Codex were independently sampled by the implementation
agent. All 30 tracked prefixes have a scoped decision; no group claims
all-field recertification or live account qualification.

- [Qianfan Flash model](https://cloud.baidu.com/doc/qianfan/s/6mh4stoyf)
  and [current text-generation API](https://cloud.baidu.com/doc/qianfan-api/s/wmwbl48n4)
  now establish mandatory thinking, fixed `high`, and unsupported
  `thinking_budget` / `thinking_strategy`. Omission of effort preserves the
  fixed service behavior; unsupported explicit efforts must be rejected before
  networking. The remaining admission blocker is exact-route implementation
  and construction-path verification, not missing public reasoning/tool facts.
- [MiniMax FAQ](https://platform.minimax.io/docs/faq/models.md) states
  November 18 for four ordinary API retirements without a timezone/hour.
  Its historical retired-table/date conflict is already present in the baseline.
  Do not infer a new state transition at this UTC November 17 sample or remove
  M Plan, another region's nonexistent entries, or aggregator compatibility IDs.
- [Go model inventory](https://opencode.ai/inference/go/v1/models) confirms
  Qwen4 Messages existence, tools/images, context 1,000,000, output ceiling
  262,144, and advertised effort capabilities. It does not specify an executable
  Messages JSON reasoning field; admission remains deferred. The fifteen-prefix
  group did not perform a previous-day full-object Go hash diff and makes no
  blanket unchanged-object claim.

Final pinned refresh, validation, 648-route coverage, strict complete-object
comparison, related crate/integration tests, formatting, and `-D warnings`
all-targets checks passed. The complete local root lib-c run remains
1081 passed / 4 failed / 7 ignored: two IPv6 listener failures and two channel
failures; each non-IPv6 test passed two subsequent exact reruns. Independent
review of the 13-file frozen change (61 hunks), including final generated data
and verification documents, found no confirmed finding. Subsequent
review-status-only documentation edits were checked separately before
publication; these results do not certify account access or all inherited
metadata.

## Incremental review: 2026-11-17

Pinned models.dev SHA256
`82eb03a35fac1b36ca09218a3c64126dbf8f1bc08ddd879c5f59fd1987780282`,
sampled **November 16, 2026 22:35:28 UTC**, against main `3841ea0f`.
This is the November 17 Beijing cycle. Public material was sampled separately
for all 30 special prefixes and Codex; account qualification was not exercised.
Existing unchanged fields are preserved, not newly certified.

| Exact route / field | Reviewed contract and boundary | Primary evidence sampled November 16 UTC |
|---|---|---|
| `dashscope@default/qwen4-max`; `dashscope@token-plan/qwen4-max` | Context 1,000,000; thinking output ceiling 262,144; image/tools; efforts low/high/xhigh. Messages output default unknown. Medium maps to high and runtime max to xhigh only for this exact DashScope model. | [Formal model](https://help.aliyun.com/zh/model-studio/qwen4-max), 22:37:24, SHA256 `762d7ff7fbc3f2441f284e0f60fb54c5ed9d98d46ced4d30e2ab72aa89765c79`; current Messages/deep-thinking references linked there. |
| `dashscope@token-plan/qwen4-max-preview` | Exact context unknown ("1M"); output ceiling 393,216, default unknown; low/medium/xhigh. Runtime high/max map to xhigh. Preview stays out of default/Coding endpoints; explicit Token Plan cache disabled. | [Preview model](https://help.aliyun.com/zh/model-studio/qwen4-max-preview), 22:37:25, SHA256 `68eda18f3b6fd8e6a91236d806f07082cb7d57d54e524ee2d9c647c81be1d11c`; [personal Token Plan](https://help.aliyun.com/zh/model-studio/token-plan-personal-overview), 22:36:10, `6033bb6128d0a28765f2c9de802e7a795882474071aaadffec226aab56b21d32`. |
| Both exact Qwen4 DashScope Messages models | Send `output_config.effort`, not `thinking.budget_tokens`; omission preserves distinct service defaults. This source does not certify Go's request fields. | [Messages API](https://help.aliyun.com/zh/model-studio/anthropic-api-messages), current model-specific controls plus the two model pages above. |
| `openai-codex@default/gpt-daybreak-blue-latest`, `gpt-daybreak-red-latest` | Default contexts 272,000 / 372,000; output default/ceiling and auto-compaction unknown; parallel tools, image and ordinary low/medium/high/xhigh/max supported. Blue experimental 872,000 maximum is not the default; delegation ultra excluded. Ordinary API metadata unchanged. | [Official Codex immutable models blob](https://api.github.com/repos/openai/codex/git/blobs/489ebe3f2483348641a16160ce8491dd077eabca), 22:59:06, SHA256 `1384625c0b6b3e67d3c60da29becea2b017f2c283fc1e2d05b8edafb4698eb10`; Git blob SHA1 independently checked. |
| `volcengine@default/doubao-seed-2-1-pro-260628`, `@plan` | Clear exact context/derived auto-compaction rather than accept 1,024,000/972,800. The dated model row says 256K, not an exact integer; 1024K is another version or dotted Plan alias. No output-default recertification. | [Dated model list](https://ark.volcengine.com/region:cn-beijing/docs/model-list.md), [Agent Plan](https://ark.volcengine.com/region:cn-beijing/docs/agent-plan-personal-plan-overview.md), sampled and re-fetched at 22:56–22:57 with unchanged SHA256. |
| `opencode-go@default/hy4-flash-free` | Native Chat context 1,048,576, output ceiling 65,536; default unknown; image/tools and top-level reasoning_effort none/high. Native API/reasoning objects match existing Hy4; no Messages/Responses capability transfer. | [Go model listing](https://opencode.ai/inference/go/v1/models), 22:37:58; [Go endpoint table](https://opencode.ai/v2/docs/console/go/). |
| Go native `kimi-k3`, `kimi-k3.1-pro` | Output ceiling 1,048,576; keep defaults 131,072 / unknown and existing effort options. Translated route limits/defaults unchanged. | The same exact Go listing objects, not Zen or native Moonshot fields. |
| `opencode-go@messages/qwen4-max` (deferred) | Listing establishes context 1,000,000, ceiling 262,144, effort labels low/high/xhigh, toggle/budget labels, 5m/1h cache. It does not identify serialized thinking controls; neither enabled/budget_tokens nor output_config.effort is certified. No route added. | Go listing/table and [official Inference docs source](https://raw.githubusercontent.com/anomalyco/opencode/dev/services/site/src/docs/content/console/api/inference.mdx); supplementary official SDK inspection distinguishes the two serialization shapes but does not prove backend acceptance. |
| `tencent-tokenhub@default,messages,responses/hy4-flash` | All three eligible with independent vision evidence. Unknown context/default/ceiling. Only Chat advertises high/no_think; other protocol reasoning remains conservative, not declared impossible. | [Hy guide](https://cloud.tencent.com/document/product/1823/132252), [thinking](https://cloud.tencent.com/document/product/1823/131208), 22:38:40; independent protocol matrix and model table. |
| `qianfan@default/ernie-light-dt-1.0` | Default output 65,536, ceiling 131,072, context unknown; tools/parallel; low/high/max. Optional thinking defaults enabled; unsupported thinking_budget omitted. | [Exact model parameter table](https://cloud.baidu.com/doc/qianfan/s/6mh4stoyf), 22:47:44, SHA256 `07341a44f58804be82972b8b1b969129dd93077033f4d0986bcf1a1e9007599f`. |
| `qianfan@default/ernie-5.5-flash-preview` (deferred) | Tools/parallel and always-on reasoning confirmed; effort is fixed high, not an adjustable menu. Abbreviated context/default/ceiling do not establish exact integers. Generic unrestricted effort handling not admitted. | Same model-specific parameter table and current function-calling model lists. |
| `xiaomi@default/mimo-v2.6-flash`; `xiaomi@token-plan/mimo-v2.6-flash` | Existing Responses hosts only. Default/ceiling 131,072; context unknown; vision/tools/reasoning; no distinct effort menu. Pro's context remains advisory client configuration, but its output fields now have direct schema evidence. | [Responses contract](https://mimo.mi.com/docs/en-US/api/chat/responses), 22:38:48, SHA256 `b6caf7f3627cf019050b241e688b7655f4a227829c41b54c55cc3466f8ee6ccf`; independent model and subscription pages. |
| Xiaomi existing default/Token Plan Responses transport | `background`, `previous_response_id`, `context_management` unsupported. Use full history; disable remote compaction. Standard request already omits background. Exact canonical provider/endpoint matching, not model-prefix stripping. | Same Responses compatibility limitations; real paid backend exercise remains outside this review. |
| `nvidia@default/nvidia/nemotron-3-super-120b-a12b` | Exact hosted max_tokens default 16,384 / ceiling 32,768; reasoning_effort none/low/high. Existing context not newly certified by this schema. | [Exact hosted schema](https://docs.api.nvidia.com/nim/reference/nvidia-nemotron-3-super-120b-a12b-infer). |
| `nvidia@default/z-ai/glm-5.2`; `moonshotai/kimi-k2.6` | Hosted default/ceiling 16,384/32,768 and 16,384/65,536 respectively. No Nemotron effort inheritance. | Each model's embedded NVIDIA OpenAPI; Kimi's raw schema includes the default even when the HTML parameter view omits it. |
| NVIDIA `minimaxai/minimax-m2.7`, `minimaxai/minimax-m3` | Hosted default/ceiling 8,192/16,384 each; not manufacturer limits or manufacturer retirement scope. | Exact model-specific NVIDIA OpenAPI, sources independently sampled in this cycle. |
| `nvidia@default/minimaxai/minimax-m3.1-flash` | Hosted default/ceiling 16,384/65,536, image/tools/reasoning; total context and standard effort menu unknown. Published input-sequence length 1,000,000 does not certify an input+output total window. | Exact NVIDIA model card and OpenAPI, not a claim that this model was first released this cycle. |
| `fireworks@default/accounts/fireworks/models/minimax-m3p1-flash` | Ready, Serverless, function tools/image/reasoning; integer context 1,048,576 from the same model's index entry. Output default/ceiling and effort menu unknown. | [Exact service model](https://fireworks.ai/models/fireworks/minimax-m3p1-flash), [official model index](https://fireworks.ai/models); do not convert display "1040k"/"1M" or inherit manufacturer 1,000,000/524,288. |
| `gemini@default/gemini-3.5-live-translate-preview` (not admitted) | Live audio input and audio/transcript output are not a GenerateContent agent text route. Block both new drafting and previous-supplement retention; do not generalize this filter to aggregators. | [Exact Live model card](https://aistudio.google.com/docs/models/gemini-3.5-live-translate-preview), 22:51:11, SHA256 `578390c7351f29a7946b5116a5a9857aa7b9fd949055510771ba8b0f2eeea23b`. |

The [endpoint sweep](endpoint-review.md#special-endpoint-sweep-and-retained-boundaries)
records independently reviewed subscription, domestic/international, retirement,
and dynamic-only boundaries. In particular, MiniMax's November 18 API retirement
does not remove November 17 subscription/aggregator routes. Kimi Coding's
high-versus-max default effort contradiction remains unresolved. The preview
discount's exact expiry is recorded there, not turned into permanent pricing.

Verification and complete-object delta approval are still pending; the earlier
192/327 passing crate totals cover only the earlier Qwen/Live patch stage.

## Incremental review: 2026-11-13

Pinned models.dev payload:
`0fd23a4d9e4a865c3a785fb69375356ce6bf73692985f9e3ae04732ff2f0faf0`,
sampled November 12 at 20:49:19 UTC. Review is for the November 13 Beijing
cycle, not a claim of fresh account entitlement.

| Exact route | Reviewed facts | Primary source and UTC sample |
|---|---|---|
| `gemini@default/gemini-4-hydrogen` | Unified context 1,048,576; direct synchronous REST default/upper output 65,536; function calling, structured output and image input; thinking low/medium/high/xhigh, default high. Text output only. | [Model page](https://aistudio.google.com/docs/models/gemini-4-hydrogen), November 12 20:56:27 UTC, SHA256 `330de74c5fb4dfbc5ec53cd9297d6c52c405281c4f1ab0e6ea82d47b1a54dea2`; [migration](https://aistudio.google.com/docs/whats-new-gemini-4-hydrogen), 20:57:43 UTC, `276991da517da8d3c8a97a74a9c470805c5821441e01ee5deafd094bce07aff3`. |
| `gemini@default/gemini-4-carbon` | Correct default/upper output 65,536→32,768 for Holon's direct non-streaming REST without continuation. Context and all capabilities/efforts unchanged. Argon already uses 32,768. | [GenerateContent long decode](https://aistudio.google.com/docs/long-decode?generate-content=true), November 12 21:04:13 UTC, SHA256 `23096646574d1911f3647e91b8a77c8547ad3493f0691988189cfffd81a8eb6c`. |

The wire-specific guide explicitly says Carbon/Argon `generateContent`
defaults to 32,768 and values above 32,768 without `continuation_token`
return HTTP 400. This supersedes the November 11 decision based on the
less-specific [Carbon model page](https://aistudio.google.com/docs/models/gemini-4-carbon),
which still says 65,536 synchronous (resampled November 12 21:02:46 UTC,
SHA256 `5ce69ebb4d7f122f4dd5e0020418b3a20975897fdd7134601d63f64625327b58`).
That statement applies to other invocation modes and is not evidence that
Holon's bare REST request supports 64K.

Hydrogen's migration guide rejects `minimal`, defaults to `high`, supports
implicit but not explicit caching, and tells clients to omit custom
temperature/top-p/top-k. Holon's existing request shape omits these fields,
does not select thinking effort, and does not implement continuation.
Advertising available effort choices is not a claim that this transport
currently sends a selected thinking level. Audio/video/PDF support in the
vendor model is not added to Holon's text/image transport by this change.

The 30-prefix special-endpoint review used fresh November 12 UTC samples:
group one archived 48 source responses and 158 files; group two archived
57 responses and 253 files. The parent checked both complete SHA256 manifests.
Their full-object comparisons use the original 635→636 refresh inputs,
not the later Carbon correction. All 332 + 142 group objects match those
initial inputs; `route_ref` is split at its first slash without dropping keys.

Source report SHA256 values:

- First group: `77b0b98039ce616918cd3f40b48ddad8a2f331b0ac97d5049893d7228f0f9af9`.
- Second group: `80d3bfbc2fcb5e92d4a8e4c809ac7983b3c7bdd0d7efcb2977803e78e04a38db`.

The [endpoint review](endpoint-review.md#special-endpoint-review-and-retained-boundaries)
records changed public contracts and unresolved eligibility separately from
static equality. Qwen4 Messages has a required output field, not an unknown
omitted default. Kimi Coding public model information now exists but default
effort sources conflict. Moonshot's future account-scoped retirement notice
is not permission to delete all current routes.

## Incremental review: 2026-11-12

Pinned models.dev payload:
`5a4aee967f0a0586ca3bd638129ff4e39bb71518f48e0ad8385fe38212426aac`,
sampled November 11 at 21:03:40 UTC. The snapshot bytes are fixed for refresh,
validation and comparison; changing upstream metadata is not permission to
extend subscription or Codex access.

The official [Create model response contract](https://ark.volcengine.com/region:cn-beijing/docs/create-model-responses-api.md),
sampled November 11 at 21:06:24 UTC, explicitly gives `max_output_tokens`
default **131072 (128K)** for `deepseek-v4-1-flash-261017`,
`deepseek-v4-1-flash-260910`, and `deepseek-v4-1-flash-economy-261017`.
The archived response SHA256 is
`c6ed8ef3fd592be440bda379a7cd8812c95e93356916c26daffadb4a51019fcc`.
The explicit integer establishes a default only. Their exact context and
output hard upper limits remain unknown, and no subscription route inherits it.
The output budget includes both reasoning and answer tokens. K3.1's independent
output conflict is not resolved by this evidence.

Alibaba's [personal Token Plan](https://help.aliyun.com/zh/model-studio/token-plan-personal-overview)
and [team Token Plan](https://help.aliyun.com/zh/model-studio/token-plan-team-overview)
list `qwen4-max-preview` and callable alias `qwen4.0-max-preview`. The
[Messages API contract](https://help.aliyun.com/zh/model-studio/anthropic-api-messages)
explicitly limits this new model to Token Plan and documents default thinking,
effort low/medium/xhigh (high/max map to xhigh), and strict structured output.
The preview window ends November 25, 2026 at 24:00 UTC+8, equivalent to
November 26 at 00:00 UTC+8.

The subsequent [Qwen4 model card](https://help.aliyun.com/zh/model-studio/qwen4-max-preview),
sampled November 11 at 21:32:29 UTC, explicitly confirms Function Calling,
text/image/video input and output hard limit **393216**, including reasoning.
Its archived SHA256 is
`49f27b8d94a4f15d1a8eb8006ed7a81d947f21cdb5846d917d0abc956de611f4`.
The separate [Chat API contract](https://help.aliyun.com/zh/model-studio/qwen-api-via-openai-chat-completions),
sampled at 21:35:21 UTC, says the non-GLM default equals the model's maximum
output, supporting a Chat default of 393,216. Its archived SHA256 is
`f327747bd215da4c9b98a0071bf6c01e9c9adc4a60044e33b46f42ca1645f71a`.
These sources supersede the earlier tool/output evidence gap, not the deferral:
context remains only `1M Token`, and Messages/Responses defaults, runtime
request compatibility, cache details and real account eligibility remain open.
Do not invent an exact context integer or transfer the Chat default across
protocols. No runtime route or request adaptation is admitted here.

The [endpoint review](endpoint-review.md#2026-11-12-incremental-review)
records accepted and deferred changes separately. The 635-route pre-correction
complete-object comparison, including 474 objects across 30 special endpoints,
does not close historical official-field or dynamic-account evidence gaps.

## Incremental review: 2026-11-11

The Carbon-specific 65,536 projection decision below is superseded by the
November 13 direct non-streaming REST evidence above.

Pinned models.dev payload:
`f312cd2d4640b2876c8ac0b1f1878a6727f893ff38fd2a56b09fc8cb086dd433`,
sampled November 10 at 21:05:47 UTC. The
[endpoint review](endpoint-review.md#2026-11-11-incremental-review) records
the independently checked route boundary and unresolved evidence.

The native [Carbon model card](https://aistudio.google.com/docs/models/gemini-4-carbon)
and [migration guide](https://aistudio.google.com/docs/whats-new-gemini-4-carbon)
confirm the exact `gemini-4-carbon` ID, 1,048,576-token unified context,
65,536-token synchronous output, image input, text output, function calling,
structured outputs, and always-on thinking with low/medium/high levels
(default medium). Neither image generation nor explicit context caching is
supported. Long decode beyond 65,536 needs a separate continuation/background
protocol; it is not enabled by this update. Native Google projection corrects
the snapshot's stale 32,768 output value only for this exact model. Argon,
preview suffixes, resellers, and Go do not inherit the correction.

The model and migration page SHA-256 values are respectively:

- `41d56d4c27341f265c1fa822c2981fbfa8da3e53545aea5c698a3c322c1f0b5c`
- `2e036561544f22805bb165cfa0a9efe494f40f064aed53750277415c3f7d313e`

The [public OpenRouter model list](https://openrouter.ai/api/v1/models),
sampled November 10 at 22:09:29 UTC, has SHA-256
`16452f62718c997cc42c9c52ee0f6b25977416a55ef410a93213c0a01ca247e0`.
It corroborates the new OpenRouter discovery IDs and changed output limits.
Its overall `context_length` agrees with the snapshot for Qwen3.8-27B
(1,048,575), but its `top_provider.context_length` is only 262,144; this remains
an aggregator/provider distinction, not a certified limit for every backend.
The discovery-only removal of `stealth/crouton-alpha` and OpenCode's newly
deprecated Crouton metadata do not prove a checked-in route retired.

The freshly sampled [active Codex catalog](https://github.com/openai/codex/blob/126a0ee92ed2c5e73cd8a8f7e37563e8527552d7/codex-rs/models-manager/models.json)
is unchanged from the previous cycle (SHA-256
`1384625c0b6b3e67d3c60da29becea2b017f2c283fc1e2d05b8edafb4698eb10`).
The retired `core/models.json` location is not the active source.

## Incremental review: 2026-11-10

Pinned payload:
`b93c6e319c6ccec47273ecbee54934fbdaf1e1863407fd19e7cd42a833e23496`,
sampled November 9 at 21:00:28 UTC. The
[endpoint review](endpoint-review.md#2026-11-10-incremental-review) separates
accepted increments from preserved unknowns and incomplete source evidence.

The native [Fable 5.2 overview](https://platform.claude.com/docs/en/models/fable-5-2/overview)
confirms the exact `claude-fable-5-2` API ID, 1M/128K limits, always-on
adaptive thinking, unsupported forced tool choice, and omitted sampling
parameters. It also explicitly requires 30-day retention, with ZDR access
only when separately authorized. The
[effort contract](https://platform.claude.com/docs/en/build-with-claude/effort)
confirms five levels and default `high`. The sampled model overview,
thinking and effort bodies have SHA-256 respectively:

- `a6b6ea43f997802dc8b34aeaaaade72592cb872b8acb692f7a15240c06a3d85f`
- `71025f38bd32896e07b04226ea0116a55b6cb4618e03c8bbc95be3e9e39c6b5c`
- `87c3900847cb21bd1b44f466831fd97a9d19f689e65400da4157b6302a4ee55f`

The exact LongCat ID is independently listed in
[Go](https://opencode.ai/inference/go/v1/models) and
[Zen](https://opencode.ai/inference/openai/v1/models). Both objects identify
native `chat-completions`, but their base URLs differ:
`https://opencode.ai/inference/go/openai/v1` versus
`https://opencode.ai/inference/openai/v1`. Root `id` supplies the wire model;
the API object has no `id` override. `canonical_id=meituan/longcat-2.5`
is not the request ID. Published fields are text/image input, text output,
tools/reasoning true, toggle-only reasoning, context 1,000,000, output
262,144, and `reasoning_content` compatibility. The free Go offer is
time-limited. Neither the ceiling nor a reasoning toggle establishes a
service output default or effort enumeration. Messages/Responses remain
Holon translations with explicit conservative route overrides.

The [ordinary Ark list](https://ark.volcengine.com/region:cn-beijing/docs/model-list.md)
and [K3.1 card](https://ark.volcengine.com/models/kimi-k3-1-pro.md) already
disagreed on 4k versus 131,072 output default. Re-reading only the card
does not resolve that conflict; keep the existing unknown and 8,192 runtime
fallback. No ordinary-API default is projected into Coding/Agent Plan.

Codex's catalog is byte-identical to the preceding sample. DeepSeek pricing
and Responses text hashes are unchanged:
`b5491191b386267f90608fbb1d1667d76e3c16c4896f49f55872aff4faa707f5`
and `eb3a72042cfdfc9cbd6d182055e0f5f00719c10ea5945a41c598ed2c83ad69c4`.
Preserve endpoint-specific protocol/region qualification and existing cache
semantics. The full historical field set is preserved rather than newly
certified; recorded source/qualification gaps remain outstanding.

## Incremental review: 2026-11-09

The fixed models.dev payload is
`06f904263b196dae1281b28f95963fa2fec04f0cba6d8205af13827746833412`,
sampled November 8 at 20:35:16 UTC for the November 9 Beijing cycle.
The [endpoint audit](endpoint-review.md#2026-11-09-incremental-review)
records the two affirmative Fireworks Serverless retirements and all
30 special endpoints.

The independently sampled
[OpenRouter listing](https://openrouter.ai/api/v1/models) agrees with these
five discovery output projections; both imported output fields change, without
changing reviewed static defaults or certifying a server-side request default:

| OpenRouter ID | Previous | Current |
| --- | ---: | ---: |
| `deepseek/deepseek-v4.1-flash-1017` | 393216 | 943718 |
| `meta-llama/llama-3.1-8b-instruct` | 117964 | 16384 |
| `meta-llama/llama-3.2-3b-instruct` | 72000 | 117964 |
| `qwen/qwen3.6-27b` | 65536 | 81920 |
| `z-ai/glm-5.3-flash` | 943717 | 131072 |

Three Mercury records are absent from both listings. Four Fireworks discovery
records are absent from models.dev and appear in the official November 7
Serverless retirement table: GPT OSS 120B, Inkling, Nemotron 3 Ultra and
Nemotron 3.5 Lightning. Only the first and third had static public registrations.
Missing discovery records do not themselves revoke static routes.

The two new Fireworks artifact records remain `remote_discovered`:

- [Kimi K3.1 Pro](https://fireworks.ai/models/fireworks/kimi-k3p1-pro):
  the exact card/index corroborates public Serverless, context 1048576,
  tools and image. It does not substantiate the raw output 131072 or the
  reasoning/toggle/effort claims for this exact model. The already-reviewed
  static route keeps unknown output default/ceiling and unverified reasoning.
  The runtime 8192 fallback is not a provider default.
- [Ultra-fast Preview](https://docs.fireworks.ai/serverless/serverless-modes):
  the exact router ID and Chat API endpoint are documented. Raw context
  1000000 differs from the
  [base-model card/index](https://fireworks.ai/models/deepseek-ai/deepseek-v4p1-flash-1017)
  value 1048576; the router guide gives no independent capacity. Raw output
  384000 and a request default are not established. Do not copy those fields
  or series-level reasoning rules into a static router contract.

Six raw Fireworks records only drop `budget_tokens` with minimum 1024:
Ember 1, Kimi K3, and the `kimi-fast-latest`, `kimi-k3-fast`, `kimi-k3-spot`,
`kimi-latest` routers. Their other complete raw fields are unchanged.
Generic Chat schema budget support is not exact-model evidence, so it does not
justify restoring these options. The Kimi K3 API's Low/High/Max semantics
also do not imply four independent native tiers merely because medium is
accepted and promoted to high. Existing static effort/defaults are unchanged.

OpenCode's Frantic entry is Zen-only raw evidence, not Go protocol admission.
The two independently fetched Zen envelopes differ in all 81 `created`
timestamps but otherwise match; neither contains the exact candidate ID.
All unrelated generated objects and the remaining 630 reviewed effective
facts, raw inputs and status fields are protected by complete-object comparison.

## Incremental review: 2026-11-08

The fixed models.dev payload is
`6a3f0abfcc9a357d8f29230659697e4ba1a3793ebebb3d9838ecd4160e6f84a6`,
sampled November 7 at 20:37:27 UTC for the November 8 Beijing cycle.
The [endpoint review](endpoint-review.md#2026-11-08-incremental-review)
records the separate 30-endpoint audit; none needs a new static route.

The [official OpenRouter listing](https://openrouter.ai/api/v1/models),
raw SHA-256
`4a3fd5723e060683708fbd53caf5475d95ad496dab64e9b73b7c8c6936550f28`,
independently agrees with these models.dev discovery projections:

| OpenRouter model ID | Reviewed projection |
| --- | --- |
| `liquid/lfm-3-1.7b` | New text-only discovery record; context 262144, output ceiling 8192, tools and reasoning. |
| `liquid/lfm-3-1.7b:free` | Separate free discovery record with the same capacity/modality fields. |
| `minimax/minimax-m2.5` | Output projection 32768 → 58982 from `top_provider.max_completion_tokens`; context unchanged. |
| `moonshotai/kimi-k2.5` | Output projection 235929 → 65536 from the same provider-local field; context unchanged. |

The existing adapter also populates `default_max_output_tokens` from that
output ceiling. This remains a discovery projection, not newly established
request-omission behavior or a subscription entitlement. Liquid's listing
warns that prompts and outputs may be retained and used; discovery does not
change provider selection or account settings.

For `venice/deepseek-v4-1-flash-1017-ultrafast`, the fixed models.dev object
adds `image` to input modalities. Only the remote discovery record's
`image_input` changes to true; capacity, effort, tools and defaults are
unchanged. No independent authenticated Venice qualification or inference
was performed, and this does not certify another provider's DeepSeek route.

### Correct Crouton review provenance without changing facts

The two pre-existing `opencode-go@default/crouton-alpha-free` and
`opencode-go@messages/crouton-alpha-free` review annotations accidentally
described native Chat Hy4 and translated Messages/Responses. Correct only
their reason and review date: Crouton is native **Responses**, while
**Chat/Messages** remain conservative translations. The newly sampled
[Go listing](https://opencode.ai/inference/go/v1/models) still has the same 30 IDs,
and its Crouton object still publishes the exact Responses base URL, image
input, context 1048576, output ceiling 270000 and
`minimal/low/medium/high/xhigh/max` efforts. The service default is unknown.

All 632 stored facts, inputs, status classifications, unknown fields and
execution budgets are retained. Regenerate the summary through the real
refresh command; do not edit its explanation separately. Neither correction
grants the translations capacity, vision, reasoning or agent-turn support.

## Incremental review: 2026-11-07

The fixed models.dev payload is
`91a77f08f7e88368aa75455a33e7074abcc04c330b1cb7b41c1778961c75a312`,
sampled November 6 UTC for the November 7 Beijing cycle. The
[endpoint review](endpoint-review.md#2026-11-07-incremental-review) records
the separate 30-endpoint evidence audit and preserved regional/plan boundaries.
The first four output-capacity projections below agree with the
[official listing](https://openrouter.ai/api/v1/models), sampled November 6
at 20:34:21 UTC, raw SHA-256
`6c6a59e12e87011eb5c4b1a26c0dde46ca10b8cca639fa011faaa9750239f6e3`:

| OpenRouter model ID | Reviewed projection |
| --- | --- |
| `deepseek/deepseek-chat` | Top-provider output 16,000 → 16,384. |
| `deepseek/deepseek-v4-flash-vision-exp` | Top-provider output 262,144 → 943,717. |
| `deepseek/deepseek-v4-pro` | Top-provider output 393,216 → 384,000. |
| `nvidia/nemotron-3-super-120b-a12b` | Top-provider output 262,144 → 16,384. |
| `ricursiveai/ripple-65b-preview` | Fixed models.dev display name becomes `Ripple 65B Preview`; the official listing names it `Ricursive: Ripple 65B Preview`. No capability or capacity change. |
| `nvidia/nemotron-3.5-content-safety:free` | Missing from both new discovery sources; remove only its remote projection, not static endpoint routes. |

Global context fields are unchanged even where `top_provider.context_length`
differs: the adapter uses the listing's global context. The five newly listed
OpenRouter `:batch` IDs are absent from the fixed models.dev payload and are
not admitted as real-time agent routes. These remote output projections are
not independent certifications of service defaults.

The fixed Venice source adds `deepseek-v4-1-flash-1017-ultrafast` as a
discovery-only record: context 1,000,000, output projection 131,072,
text input, reasoning and tools, effort `none/low/high/max`. It is not a
special-plan grant or a separately exercised native service contract.
Supplemental membership and all existing static/default mappings are preserved.

### Go native Crouton versus conservative translations

The [official Go model object](https://opencode.ai/inference/go/v1/models)
(November 6, 20:35:11 UTC; raw SHA-256
`cbc5fe208831cde8ffe71d425079e038dbe1ae5ea9c0a204dbc2acef82792e18`)
publishes exact ID `crouton-alpha-free`, name `Crouton Alpha Free`, and only
`api.responses`. Its base URL matches the registered Go Responses endpoint.
This independently supports the provider-local native route:
context 1,048,576; output ceiling 270,000; image input, tools and reasoning;
effort `minimal/low/medium/high/xhigh/max`. Do not invent a service output
default, cache control, parallel tool use, video/PDF certification or identity
with another provider's Crouton model.

The two existing-policy translations use `opencode-go@default` and
`@messages`; capacity and output defaults/ceilings stay unknown, image input
and reasoning stay false, effort stays empty, explicit cache control stays
false, and native tool metadata does not certify translated agent turns.
All previous preferred model/route selections must remain byte-for-byte
equivalent; only the new model gains its own Responses preferred mapping.

Codex's fixed upstream revision and model body are unchanged. DeepSeek's
slashless pricing request returned a home-page body despite HTTP 200;
the canonical trailing-slash pricing body and Responses documentation
were separately verified unchanged. A fallback response is not evidence
for deleting pricing or capability fields.

## Incremental review: 2026-11-06

The immutable models.dev payload is
`3f019fca55828f87d462e6140e635dc0548a5961f66e9f059026521912214ebc`,
sampled November 5 UTC for the November 6 Beijing cycle.
The [official OpenRouter listing](https://openrouter.ai/api/v1/models),
sampled November 5 at 20:34:06 UTC (454 records; raw SHA-256
`c82b1a41012f7bf702d57523bcfb78b7e033eec393a3806d482d2138bb9f114e`),
independently supports the following discovery-local changes:

| OpenRouter model ID | Reviewed projection |
| --- | --- |
| `google/gemini-omni-1.1-flash`, `google/gemini-omni-1.2-flash` | New discovery records; global context 131,072, top-provider output ceiling 65,536, image input, reasoning. The fixed models.dev objects specify `low/high` effort and explicitly disable tool calls. |
| `inclusionai/ling-3.0-tiny` | New discovery record; global context 262,144, top-provider output ceiling 250,000, text-only input, reasoning and tools. Toggle reasoning does not establish an effort enum. |
| `minimax/minimax-01`, `minimax/minimax-m2`, `minimax/minimax-m2-her`, `minimax/minimax-m2.1` | Absent from both fresh discovery sources; remove only their remote projections. Existing static routes are not retired by a listing omission. |
| `meta-llama/llama-3.3-70b-instruct`, `meta-llama/llama-4-maverick` | Top-provider output ceiling 16,384 → 32,768. |
| `openai/gpt-oss-20b` | Top-provider output ceiling 32,768 → 117,964. |
| `qwen/qwen3-235b-a22b-2507` | Top-provider output ceiling 16,384 → 117,964. |
| `qwen/qwen3-next-80b-a3b-instruct` | Top-provider output ceiling 235,929 → 16,384. |
| `google/gemma-4-26b-a4b-it` | Top-provider output ceiling 32,768 → 235,929. |
| `reflection/beam-1.0-501b-a23b` | Top-provider output ceiling 131,072 → 943,718. |
| `inference-net/schematron-v2-small` | Top-provider output ceiling 4,096 → 8,192. |
| `minimax/minimax-m2.7` | Top-provider output ceiling 131,072 → 176,947. |
| `ricursiveai/ripple-65b-preview` | Global context 16,384 → 1,048,576 and top-provider output ceiling 14,745 → 131,072. The 95% compact threshold follows the global context. |

These are aggregator discovery projections, not new static agent routes or
subscription entitlements. Output ceilings populate both discovery output
fields under the existing projection contract; they are not newly certified
vendor defaults. Global `context_length` is not replaced by
`top_provider.context_length`: several top-provider contexts changed without
changing the corresponding global context. The official-only `openrouter/auto-code`
record is not in the fixed models.dev source and does not change Kilo auto
mapping. No audio/video execution or tool capability is inferred from Omni's
name or description. In particular, the discovery projector's existing
`agent_turn` field is not certification that these tool-less Omni models can
execute agent turns, and does not grant a new static route.

The same three additions are present in Kilo's non-auto discovery listing,
not in any of its five auto routing pools. Both Omni objects omit tools;
Ling's tool parameters remain aggregator-local evidence. Kilo's existing
decoder can expose these candidates with inherited capability defaults,
which is not static admission, native endpoint support or live certification.
The five complete auto objects are unchanged. Fireworks' Ripple index and
[model card](https://fireworks.ai/models/fireworks/ripple-65b-preview) confirm
Function Calling and explicitly publish the base-model resource path
`accounts/fireworks/models/ripple-65b-preview`. The index sets `serverless=false`
and `serverlessApi=false`; the card also marks Serverless unsupported and
offers On-demand deployment only. A published base-model path does not establish
direct callability on the registered public serverless endpoint, so no static
route is admitted. Its abbreviated marketing capacities are not copied into
other providers.

The artifact changes from 1,076 to 1,075 models. Its complete route, alias and
preferred/default collections remain identical. All 55 retained supplemental
models, the complete built-in snapshot, and every fact, protected input and
status in the 629-record metadata review baseline remain unchanged. Mapped
upstream changes outside these OpenRouter limits are price fields, not
endpoint-specific capability evidence.

The [official Codex catalog at the fixed revision](https://github.com/openai/codex/blob/126a0ee92ed2c5e73cd8a8f7e37563e8527552d7/codex-rs/models-manager/models.json)
was sampled November 5 at 20:34:02 UTC, raw SHA-256
`1384625c0b6b3e67d3c60da29becea2b017f2c283fc1e2d05b8edafb4698eb10`.
All 12 objects are byte-for-byte unchanged; generic API additions do not
establish Codex access.
[DeepSeek pricing](https://api-docs.deepseek.com/quick_start/pricing/) and
[Responses](https://api-docs.deepseek.com/guides/responses_api/) were freshly
sampled at 20:34:04/05 UTC; normalized bodies match the previous cycle exactly.
No capacity, effort, endpoint or account-access change is inferred.

## Incremental review: 2026-11-05

The immutable models.dev payload is
`a032bd9630156a5a601e8097d13005838c9be0822e37b1e0cb035af10e6e79ca`.
The [official OpenRouter listing](https://openrouter.ai/api/v1/models),
sampled November 4 at 20:34:48 UTC (raw SHA-256
`91afc2ddc6864809142b8ae100f26ea641936681a69790a62ffc587bf54e4b9e`),
supports these endpoint-local discovery projection changes:

| OpenRouter model ID | Field | Previous | Current |
| --- | --- | ---: | ---: |
| `meta-llama/llama-3.3-70b-instruct` | output ceiling | 128,000 | 16,384 |
| `nvidia/nemotron-3.5-super-vl` | output ceiling | 235,929 | 943,718 |
| `openai/gpt-oss-20b` | output ceiling | 117,964 | 32,768 |
| `qwen/qwen3-235b-a22b-2507` | output ceiling | 117,964 | 16,384 |
| `z-ai/glm-5.3-flash` | output ceiling | 131,072 | 943,717 |
| `xiaomi/mimo-v2.5` | model-level context | 1,050,000 | 1,000,000 |

The existing remote projection also uses these output ceilings as defaults;
this does not independently certify an omitted-request service default.
GLM's model-level context is `1048576`, while its provider-level context is
`1048575`; neither is substituted for the other. MiMo's compaction projection
changes from `997500` to `950000` with its model-level context.

Five new remote records are `chutes/tencent/Hy4`,
`openrouter/ricursiveai/ripple-65b-preview`,
`openrouter/stealth/crouton-alpha`, `openrouter/tencent/hy4`, and
`together/moonshotai/Kimi-K3.1-Pro`. These remain discovery metadata, not
static entitlement or independent certification of every upstream field.
The two missing `openrouter/thinkingmachines/inkling:free` and
`openrouter/thinkingmachines/inkling-small:free` records are removed only
from the generated discovery artifact, not interpreted as provider-wide EOS.

### DashScope Messages and Tencent Hy4

The [DashScope Messages contract](https://help.aliyun.com/zh/model-studio/anthropic-api-messages)
(raw SHA-256 `eb2d5c64ed1a790daf2423632d63c509e78fbaf3c460ea140623f185a7afdf39`)
adds exact `kimi-k3.1-pro`, default-on thinking and
`output_config.effort=low/medium/high/max` (service default `max`).
The [Kimi deployment guide](https://help.aliyun.com/zh/model-studio/kimi-api)
independently certifies text/image input, not video. Only the ordinary
DashScope Messages endpoint is eligible; no Token Plan or Coding Plan
entitlement, integer capacity, output default or explicit cache breakpoint
support is inferred. Effort must be sent as `output_config.effort`, not
translated into an Anthropic thinking-token budget.

Tencent's [protocol matrix](https://cloud.tencent.com/document/product/1823/130079)
and [Hy4 guide](https://cloud.tencent.com/document/product/1823/132252)
(raw SHA-256 `6132e8361d25a0f7cc461ddf20f56565ff56fae6899f30e8cd75626280c91622`)
certify exact `hy4` in Chat, Messages and Responses, including image input
independently for all three protocols. The
[thinking contract](https://cloud.tencent.com/document/product/1823/131208)
(raw SHA-256 `3d02637b55382a09f151ba923f6a70a22d504a66838f98d0d49a14365116d098`)
certifies Chat `high/no_think`. Messages/Responses retain conservative
reasoning=false and no effort controls without separate protocol evidence;
that restriction must not erase their independently certified image input.
Abbreviated `1024k/1M/960k/64k` are not exact integer budgets or defaults.

The same exact Chat contract replaces `none` with `no_think` for
`hy4-preview` and `hy3`, and adds `none` to exact `deepseek-v4-pro`.
It does not change similarly prefixed/suffixed IDs or another provider.
Provider configuration and final route/model validation are separate:
accepting Tencent Chat's `no_think` must not relax OpenAI's generic
vocabulary or bypass the selected model's allowlist. The old spelling was
not tested against a paid service. `hy4-preview` remains a distinct ID.

### Go and Fireworks provider-local additions

The [Go listing](https://opencode.ai/inference/go/v1/models), sampled
November 4 at 20:35:12 UTC (raw SHA-256
`b0f53924e8d397bb5c2d55040f642012b9dedbf71b2c4b772b99d03374adae75`),
adds exact `hy4` alongside `hy4-preview`. Native Chat context is `1048576`,
input limit `983010`, output ceiling `65536`, image/tools/reasoning true,
and effort `none/high`; omitted-request output default remains unknown.
Messages/Responses are translated text routes, not separately certified
native metadata: budgets remain unknown, image/reasoning and effort are
disabled, and the new translated routes do not claim agent-turn support.
Preview's privacy and training statements are not transferred to Hy4.

The [Fireworks index](https://fireworks.ai/models) independently publishes
integer `contextLength="1048576"` and image input for exact
`accounts/fireworks/models/kimi-k3p1-pro`. Its
[deployment card](https://fireworks.ai/models/fireworks/kimi-k3p1-pro)
(raw SHA-256 `0b26b7527390c47b1e7ea2920ac67f1b0127797b87f4ebed0abe617e6d5caf4e`)
confirms serverless availability and Function Calling, not an account's
quota or successful inference. Output default/ceiling and model-specific
effort remain unknown; reasoning is not promoted without independent
evidence. Input-cache pricing is not an explicit cache-write contract.

Together's [K3.1 card](https://www.together.ai/models/kimi-k3-1-pro)
only establishes the exact `moonshotai/Kimi-K3.1-Pro` deployment,
text/image and abbreviated `1M`. It remains discovery-only; no Fireworks,
Moonshot or Go budgets or effort are copied into a static Together route.

## Incremental review: 2026-11-04

The frozen models.dev payload is
`0d6995e11f1174c560cf6dd7bf7458e53258ea0b4de19dc8072e9b3e972051c8`.
The [official OpenRouter listing](https://openrouter.ai/api/v1/models),
sampled on November 3 at 20:34 UTC (raw SHA-256
`c690e60e063d18d7e69556ba2e1fb06ff47dff6f54e0254ee3e0b7d4fa293bef`),
independently supports six provider-level output projection changes:

| OpenRouter model ID | Previous | Current |
| --- | ---: | ---: |
| `google/gemma-4-26b-a4b-it` | 235,929 | 32,768 |
| `meta-llama/llama-3.1-70b-instruct` | 16,384 | 8,192 |
| `meta-llama/llama-3.2-3b-instruct` | 117,964 | 72,000 |
| `meta-llama/llama-3.3-70b-instruct` | 16,384 | 128,000 |
| `qwen/qwen3-235b-a22b-2507` | 16,384 | 117,964 |
| `qwen/qwen3-next-80b-a3b-instruct` | 16,384 | 235,929 |

The existing remote projection uses these ceilings as both default and upper
bound; this is not a newly certified omitted-request default. Model-level
context and `top_provider.context_length` remain separate. New Crouton and
Grok batch records in the public listing do not themselves add static routes.

Ten Venice output projections also change in the upstream payload:
six exact DeepSeek IDs (`deepseek-v4-1-flash[-1017]`,
`deepseek-v4-flash[-0731]`, `deepseek-v4-pro[-0813]`) now report 262,144;
the two Gemma 4 26B/31B IDs report 16,384; `minimax-m3-preview` reports
131,072; and `nvidia-nemotron-3-5-super-vl-120b-a12b` reports 102,400.
**These ten changes have models.dev provenance only in this cycle.**
Both public Venice model-list URLs and the independent official model-list
and reasoning documentation failed with connection resets on November 3.
Keep the records `remote_discovered`, with this first-party verification
debt explicit; do not certify them as native-vendor hard limits, change a
static route, or transfer them to another endpoint. Existing remote default
projection behavior is unchanged.

The upstream `xai/grok-imagine-image-quality` remote record disappears, but
the independent [official migration notice](https://docs.x.ai/developers/migration/imagine-image-quality-nov-2)
expressly preserves requests to that slug after November 2 by redirecting
generation and editing to `grok-imagine-image-2.0` with `quality: "low"`.
It preserves request/response shapes and reports the serving model in the
response. Keep the existing reviewed static route; deletion of the remote
record does not remove that compatible alias or add a quality selector.
This is a compatibility redirect for a retired model slug, not continued
service by the original model or a promise of its old pricing. The explicit
shape-and-parameter compatibility guarantee supports the existing capability
subset; it does not admit new editing or quality controls.
The notice was sampled on November 3 at 20:45 UTC, raw SHA-256
`b0d61b1bf32f97b2e1dfccf47fbd063ac234464d42b47d7333bde345931422db`.

### Exact Tencent TokenHub retirements

The [protocol matrix](https://cloud.tencent.com/document/product/1823/130079)
and [DeepSeek guide](https://cloud.tencent.com/document/product/1823/132248)
removed the two old bare Flash IDs on November 3. Independent final service
notices, not model-table omissions, confirm their retirement and reveal
previously missed historical retirements:

| Exact TokenHub ID(s) | Final cutoff, Beijing time | Official notice |
| --- | --- | --- |
| `deepseek-v3.2` | July 16, 2026, 00:00 | [2327](https://cloud.tencent.com/announce/detail/2327) |
| `minimax-m2.5` | August 7, 2026, 00:00 | [2362](https://cloud.tencent.com/announce/detail/2362) |
| `hy3-preview` | August 31, 2026, 00:00 | [2391](https://cloud.tencent.com/announce/detail/2391) |
| `kimi-k2.5` | August 31, 2026, 00:00 | [2414](https://cloud.tencent.com/announce/detail/2414) |
| `qwen3.5-flash`, `qwen3.5-plus` | September 8, 2026, 00:00 | [2427](https://cloud.tencent.com/announce/detail/2427) |
| `deepseek-v4-flash` | September 27, 2026, 00:00 | [2451](https://cloud.tencent.com/announce/detail/2451) |
| `glm-5`, `glm-5-turbo`, `glm-5.1` | October 9, 2026, 00:00 | [2469](https://cloud.tencent.com/announce/detail/2469) |
| `youtu-vita` | October 15, 2026, 00:00 | [2447](https://cloud.tencent.com/announce/detail/2447) |
| `mimo-v2.5-pro` | October 20, 2026, 23:59:59 | [2494](https://cloud.tencent.com/announce/detail/2494) |
| `glm-5v-turbo` | October 30, 2026, 23:59:59 | [2479](https://cloud.tencent.com/announce/detail/2479) |
| `deepseek-v4-flash-0731` | October 31, 2026, 00:00 | [2496](https://cloud.tencent.com/announce/detail/2496) |

All cutoffs precede the November 3 sample. The two Flash IDs account for six
current routes; the other twelve IDs account for 27 historical omissions,
not 27 newly retired November 4 routes. Limit removal to the fourteen exact
`tencent-tokenhub` model IDs and their 33 existing routes (14 Chat,
14 Messages, five Responses). The official [model list](https://cloud.tencent.com/document/product/1823/130051)
links the MiMo display name to its lowercase call ID. Conditional upgrades
for eligible accounts, sometimes with changed billing, do not certify the
old model or guarantee that every account's old request still succeeds.
Some notices also describe automatic switching, but do not provide the
equivalent request/response-shape and accepted-parameter guarantee above.
YT-VITA availability on a different image-recognition API is not TokenHub
availability.

Retain native-direct prefixed/suffixed Flash IDs, other providers' models,
and Tencent M3/M3.1, Pro and V4.1. In particular, the
[M2.7 cutoff](https://cloud.tencent.com/announce/detail/2511) is
November 17, 2026, 23:59:59 Beijing time, still in the future.

The exact V4.1 Chat IDs `deepseek-v4.1-flash` and
`deepseek-v4.1-flash-1017` have thinking instructions and the
`low/high/max` effort set in the DeepSeek guide; `medium/xhigh` are
compatibility mappings to `high`, not additional strengths. Enable only
their reviewed Chat reasoning and effort policy; keep Messages/Responses
reasoning explicitly disabled rather than inheriting the model flag.
Capacity abbreviations such as 1M/384K do not provide unambiguous integer
capacities or omitted-request defaults, so those unknowns remain null.
The guide's sampled raw SHA-256 is
`4b67e9cb864cc52d705e94b0a9ac8f154ea0f99293218984ba7c690620d6ce9a`.

MiniMax M3.1 `open_weights` changes are upstream descriptive metadata, not
new subscription entitlement, protocol support or runtime capability.

## Incremental review: 2026-11-03

The frozen models.dev payload is
`dbfacaf2b8140dadc0be5a1354bb4a4284c24d01814e3370865817d727e2d76a`.
The [official OpenRouter listing](https://openrouter.ai/api/v1/models),
sampled on November 2 at 20:36 UTC, independently supports these remote
projection changes:

| OpenRouter model ID | Field | Previous | Current |
| --- | --- | ---: | ---: |
| `meta/muse-spark-open` | Provider output ceiling | 131,072 | 943,718 |
| `qwen/qwen3.8-27b` | Model-level context | 1,000,000 | 1,024,000 |

The existing projection uses the Muse provider ceiling as both its default
and upper bound; this is not a newly certified omitted-request default.
Qwen's existing 95% auto-compaction rule gives 972,800 instead of 950,000.
Model-level and provider-level capacities are not interchangeable.

The new `openrouter/z-ai/glm-5.3-flashx-legal` remote discovery record has
exact-ID support for context 1,048,576, provider output 131,072, image input,
tools, reasoning and the `low/high/max` effort set. It adds no static route
or subscription entitlement. Its advertised video input does not add a
runtime video capability. OpenRouter's Hermes 3 405B/70B and Venice's Hermes
3 405B records disappeared from the snapshot; removing those remote records
does not establish retirement of a reviewed static route.

Two independent official
[Coding Plan](https://ark.volcengine.com/region:cn-beijing/docs/coding-plan-personal-model-deprecation.md)
and [Agent Plan](https://ark.volcengine.com/region:cn-beijing/docs/agent-plan-personal-model-deprecation-announcement.md)
notices were re-read on November 2 at 20:34 UTC. Both retain the final
MiniMax M3 shutdown time of **November 2, 2026, 14:00 Beijing time
(06:00 UTC)**, already past at this sample. Remove only
`volcengine@coding/minimax-m3` and `volcengine@plan/minimax-m3`, and prevent
old supplemental routes from restoring them. Do not infer ordinary-API,
Tencent or Go retirement. Keep the separately supported `minimax-latest`
and `kimi-latest` aliases; their old example mappings alone do not retire
the aliases. Surviving route metadata and provider defaults stay unchanged.

The Coding notice's raw SHA-256 is
`6b89ef9880ae40162f809109053e615dd17c705a777ab9ff214808cd7d9afa30`;
the Agent notice's is
`805264fec5c9fd73f7b5e91341a48ece7e8c392dc9f46b540f49904c829bfbc2`.
Both returned HTTP 200. These are affirmative endpoint-specific notices,
not a conclusion drawn from a missing list entry.

Codex's immutable upstream catalog and normalized DeepSeek pricing/Responses
documentation are unchanged from the previous sample. Preserve the exact
OpenRouter Mistral Large 4.0 `none/high` exception and the unresolved native
version/default limits; generic API changes do not certify Codex or plan
eligibility.

## Incremental review: 2026-11-02

The frozen models.dev payload is
`a2e417bd2a17eb0839af84dcc16280542da492809502f2faedf86ba0a52cc911`.
The [official OpenRouter listing](https://openrouter.ai/api/v1/models),
sampled on November 1 at 20:42 UTC, independently confirms two changed
provider output ceilings:

| OpenRouter model ID | Previous projection | New projection |
| --- | ---: | ---: |
| `openai/gpt-oss-20b` | 32,768 | 117,964 |
| `~deepseek/deepseek-v4-flash-latest` | 131,072 | 943,718 |

The existing remote projection uses each ceiling as both its default and
upper bound; this cycle does not introduce a new defaulting policy or
certify an omitted-request default. Model-level context fields, static
route budgets, aliases and preferred mappings remain unchanged.

The same listing explicitly gives `mistralai/mistral-large-4-0` the effort
set `high/none`. The frozen upstream instead changed its effort values
from `none/high` to `low/medium/high`. Preserve the endpoint's reviewed
`none/high` contract at the shared projection boundary, for this exact
OpenRouter model only. Do not mutate the raw payload or infer a native
Mistral, other-gateway, or future-version contract from this exception.

Independent native Mistral evidence partly recovered through a browser
transport while all 14 local Mistral URL reads reset. The
[native reasoning reference](https://docs.mistral.ai/studio/conversations/reasoning)
gives Large 4 `low/medium/high` and Small 4 `none/high`; neither overrides
the separately sampled OpenRouter contract. The
[Large 4 family card](https://docs.mistral.ai/models/mistral-large-4-0)
does not establish the exact `mistral-large-4-0-8` binding or its output
default/ceiling. Keep that candidate gated and the raw snapshot intact.
Browser excerpt hashes attest only to the saved excerpts, not complete
upstream response bytes. No new native Mistral capacity is certified here.

The immutable [Codex model catalog](https://github.com/openai/codex/blob/126a0ee92ed2c5e73cd8a8f7e37563e8527552d7/codex-rs/models-manager/models.json)
remains byte-identical, with 12 slugs. DeepSeek's
[pricing](https://api-docs.deepseek.com/quick_start/pricing/) and
[Responses guide](https://api-docs.deepseek.com/guides/responses_api)
have unchanged extracted public text. No generic API field is copied to
Codex or an unrelated protocol, region or subscription endpoint.

## Incremental review: 2026-11-01

The frozen models.dev payload is
`30f6fb19affa533339b2930bafacbc59fb4ee2c4e034288e8e972f31a82d5e9a`.
Only eight remote-discovered OpenRouter records change; all other artifact
fields and every route, alias and preferred mapping are unchanged. The 55
supplement models, 16 explicit supplement routes and 656 reviewed route
projections remain unchanged. These are artifact refreshes, not new static
endpoint eligibility or runtime output-default policies.

The [official public listing](https://openrouter.ai/api/v1/models), sampled
again on October 31 at 20:43 UTC, independently confirms these output ceilings:

| OpenRouter model ID | Previous artifact | Frozen artifact / official resample |
| --- | ---: | ---: |
| `deepseek/deepseek-v4-pro-0813` | 393,216 | 943,718 |
| `qwen/qwen3.6-27b` | 81,920 | 65,536 |
| `minimax/minimax-m2.5` | 131,072 | 32,768 |
| `~deepseek/deepseek-v4-flash-latest` | 943,718 | 131,072 |

Both the frozen upstream and the official listing omit
`poolside/laguna-s-2.1`, `poolside/laguna-s-2.1:free`,
`poolside/laguna-xs-2.1` and `poolside/laguna-xs-2.1:free`.
Remove only their generated remote-discovered records. Absence is not
affirmative model-wide retirement evidence; no static route or user
configuration is deleted.

Preserve the sampling distinction: the earlier 20:35 UTC official listing
still gave Flash Latest a 943,718 ceiling; the 20:43 resample agrees with
the frozen upstream's 131,072. Both samples give M2.5 a model-level
`context_length` of 204,800 and a `top_provider.context_length` of 198,000.
These are different aggregation levels, not a temporal context reduction.
The unchanged artifact retains the model-level 204,800; a provider-level
value neither rewrites that field nor certifies every provider's capacity.
The [Flash Latest endpoints response](https://openrouter.ai/api/v1/models/~deepseek/deepseek-v4-flash-latest/endpoints)
has no endpoints; this does not establish alias retirement.

The immutable [Codex model catalog](https://github.com/openai/codex/blob/126a0ee92ed2c5e73cd8a8f7e37563e8527552d7/codex-rs/models-manager/models.json)
is byte-identical to the previous sample, including all 12 slugs.
DeepSeek's [pricing](https://api-docs.deepseek.com/quick_start/pricing/) and
[Responses reference](https://api-docs.deepseek.com/api/create-response)
also have unchanged extracted public text. No generic API field is copied
to Codex or an unrelated protocol, region or subscription endpoint.

## Incremental review: 2026-10-31

The frozen models.dev payload is
`490b395ef18abff5b3fadfeffef6604ffbc79e1523d111eb0710335c63bc59e3`.
The existing `mistral-large-4` alias changes only its reasoning enum:
`none`/`high` becomes `low`/`medium`/`high`. The official
[Large 4 family page](https://docs.mistral.ai/models/mistral-large-4-0) and
[reasoning reference](https://docs.mistral.ai/capabilities/reasoning/)
agree on the latter values. Preserve all previously reviewed capacity,
modality and output-policy fields; this is not renewed certification of
those unchanged fields.

The new `mistral-large-4-0-8` candidate is not yet admitted. The public
family page does not expose that exact wire ID and gives only abbreviated
1M / 256k capacities, insufficient to independently confirm the candidate's
1,048,576 / 262,144 integers. Retain the raw snapshot/artifact record and
defer both newly drafted and locally retained unreviewed instances through
`endpoint_review_required`. The existing alias is not removed or replaced.
The previously deferred [DeepSeek candidate](https://docs.mistral.ai/models/deepseek-v4-flash-1017)
now explicitly lists text/image input, superseding the earlier text-only
evidence; its unresolved exact capacities and effort enum still prevent
admission. Neither deferral is an unsupported/retirement claim.

Five changed OpenRouter audit records agree with its independently sampled
[public listing](https://openrouter.ai/api/v1/models): output ceilings are
147,456 for DeepSeek V3.2, 81,920 for Qwen3.6 27B, 131,072 for Qwen3.8
2.4T A95B and GLM-5.3-Flash, and 235,929 for Qwen3.8 27B. Context fields
also match. These artifact projections do not overwrite static routes or
establish output defaults. NEAR AI's three additions, Venice's removed
Sonnet ID and changed MiniMax description do not establish native endpoint
eligibility or retirement.

The [Go Models API](https://opencode.ai/inference/go/v1/models) now publishes
complete native records, not merely ID availability. Of 28 public IDs,
27 match registered native protocols and base URLs. These confirm 22
existing-route differences, not 22 new routes:

| Native endpoint / IDs | Newly confirmed fields |
| --- | --- |
| Chat `kimi-k3.1-pro` | context 1,048,576; output ceiling 131,072; image input; reasoning |
| Chat `iceman-contributor-free` | context 262,144; output ceiling 131,072; reasoning; still text-only |
| Messages `minimax-m3` | output ceiling 131,072, not MiniMax's ordinary API ceiling |
| Chat `deepseek-v4.1-flash`, `glm-5.3`, `glm-5.3-flash`, `kimi-k3.1-pro` | effort `low/high/max` |
| Chat `deepseek-v4-pro`, `glm-5.2` | effort `high/max` |
| Chat `hy3` | effort `none/low/high` |
| Chat `hy4-preview` | effort `none/high` |
| Chat `kimi-k3` | effort `max` |
| Chat `minimax-m3.1-flash`, `beam-free` | effort `low/medium/high/xhigh/max` |
| Chat `step-5-preview` | effort `low/medium/high` |
| Messages `claude-haiku-5-5` | effort `low/medium/high/xhigh/max` |
| Messages `qwen3.8-max`, `qwen3.8-flash` | effort `low/medium/xhigh` |
| Responses `grok-4.7` | effort `low/medium/high/xhigh` |
| Responses `muse-spark-1.2-contributor`, `muse-spark-1.3-contributor` | effort `minimal/low/medium/high/xhigh` |
| Responses `gpt-5.6-luna`, `gpt-6-luna` | effort `none/low/medium/high/xhigh/max` |

Preserve all existing output defaults/runtime policies, preferred routes,
unmentioned fields and historical IDs. New ceilings are not omitted-request
defaults. Apply discovered fields only when `api` names the model's
registered native protocol and exact base URL. The two translated protocols
must retain unknown capacity and conservative capabilities. Gemini's native
`generate-content` record does not establish native metadata for any of its
registered translated routes. Missing/mismatched records stay conservative;
cache billing fields do not establish explicit request controls.

Step router's backend and 64K prose, and BytePlus's three resolved Dola
wire IDs, are described in the [current endpoint review](endpoint-review.md#2026-10-31-incremental-review).
No guessed Step integer or client-config-only BytePlus service limit is
certified. These changes supersede earlier unresolved-ID/all-models-listed
and 250K descriptions without rewriting the historical samples.

## Incremental review: 2026-10-30

The [endpoint review](endpoint-review.md#2026-10-30-incremental-review)
records six affirmative Qianfan retirements and one exact ordinary Volcengine
capacity change. The [K3.1 card](https://ark.volcengine.com/models/kimi-k3-1-pro.md)
specifies a 1,048,576 output ceiling; the
[ordinary model list](https://ark.volcengine.com/region:cn-beijing/docs/model-list.md)
now agrees on the maximum, resolving the earlier conflict. Set only that
route's ceiling, not its default, max input, runtime output policy or the
independent subscription limits. The 4k versus 131,072 default conflict
remains unresolved.

The [Qianfan retirement table](https://cloud.baidu.com/doc/qianfan/s/zmh4stou3)
names the six removed IDs and applies to the registered V2 Chat service.
Do not infer retirement of the unlisted experimental ERNIE ID or other
providers' identically named DeepSeek offerings. Existing unmodified facts
remain preserved, not newly certified. Native DeepSeek image support and
Codex metadata already match the current evidence; Mistral's single pending
candidate still lacks complete endpoint-specific exact metadata.

The second endpoint group also rechecked Fireworks' model-specific
[Qwen3.8 effort controls](https://docs.fireworks.ai/api-reference/post-chatcompletions.md).
Both models and the Qwen router are raw-only candidates, not static routes.
Confirmed model controls do not establish router binding, precise capacity
or general serverless eligibility. Go's conflicting listing/documentation
and BytePlus's display-name versus exact wire-ID evidence remain unresolved;
neither changes static capacity fields or proves a retirement.

## Incremental review: 2026-10-29

### Native DeepSeek compatibility coverage (#3788)

Independently reviewed the native Messages and Responses endpoints using the
[Anthropic compatibility reference](https://api-docs.deepseek.com/guides/anthropic_api/),
[Responses reference](https://api-docs.deepseek.com/guides/responses_api/), and
[pricing/model table](https://api-docs.deepseek.com/quick_start/pricing/).
Both endpoints support the current `deepseek-flash` ID and the retained
`deepseek-v4-flash` / `deepseek-v4-pro` IDs. The frozen native models.dev node
provides 1,048,576 context and 393,216 output candidates; the existing reviewed
1,000,000 / 384,000 runtime ceilings remain conservative and unchanged.
These differences remain visible rather than being silently copied or waived.

The unpinned `deepseek@default/deepseek-flash` compatibility route is now
enumerated explicitly by a reviewed association, while Responses remains
preferred. Its capacity and capability sources remain model-level; no pinned
route or new runtime behavior is manufactured for this audit. The current
Messages reference explicitly supports image content (base64, URL, and file),
so this review does not assert that Messages is text-only. Reasoning effort
options still resolve separately for Messages and Responses. Native evidence
does not establish Token Plan or reseller entitlement, limits, or capabilities.
No paid inference was run.

The new Mistral `deepseek-v4-1-flash-1017` candidate remains in the frozen
snapshot/artifact, not the admitted supplement. Its
[native model page](https://docs.mistral.ai/models/deepseek-v4-flash-1017)
identifies text and function calling, but abbreviated 1M/128k figures do not
establish exact 1048576/128000 integers or the upstream
`none`/`low`/`high`/`max` effort values. Defer this single candidate with
`endpoint_review_required`; preserve all 55 previously admitted supplement
models. This is incomplete metadata review, not evidence of unavailability.

The [endpoint review](endpoint-review.md#2026-10-29-incremental-review)
records affirmative, endpoint-scoped retirement evidence, not a family-wide
ban. Volcengine's Coding and Agent Plan exact `kimi-k2.7-code` IDs ended on
2026-10-28 at 14:00 UTC+8; ordinary API and other providers remain independent.
Retained supplement routes must not resurrect either retired subscription ID.
Existing `kimi-latest` forwarding is uncertain, not proven retired.

Fireworks' public `accounts/fireworks/models/kimi-k2p6`, `kimi-k2p7-code`
and `glm-5p2` IDs ended serverless service on 2026-09-25, while on-demand
deployments remain supported. Public catalog retirement is not permission
to delete user deployment identities, inherit those deployments' limits,
or retire native Moonshot/GLM and other providers' routes.
Unknown/contradictory deployment availability and M3 image evidence stay
unresolved rather than being converted into model-family capability claims.

Current Go discovery lists 30 IDs; eight historical IDs are absent but not
affirmatively retired. Preserve previously reviewed three-protocol access
and unknown translated-route fields. BytePlus's 13 historical plan routes
are retained without claiming all thirteen are newly certified by current
public documentation. Codex, DeepSeek and other reviewed endpoint fields
have no newly confirmed capacity change; runtime defaults remain distinct.

## Incremental review: 2026-10-28

The previous Codex admission gap is now resolved by endpoint-specific evidence:
OpenAI's [bundled Codex catalog at the reviewed revision](https://github.com/openai/codex/blob/126a0ee92ed2c5e73cd8a8f7e37563e8527552d7/codex-rs/models-manager/models.json)
adds `gpt-6.1-terra`. Its default context is **500000**, not the general API's
**1050000** or the opt-in maximum **872000**. Output default and ceiling are
not specified; retain unknown capacities and the independent 8192-token runtime
fallback. The metadata explicitly lists text/image input, parallel tools,
shell execution, low verbosity, and `low/medium/high/xhigh/max/ultra`.
It does not establish image generation or account-specific availability.
Register this reviewed Codex model explicitly; do not relax the supplement's
requirement for independent admission of future API-to-Codex candidates.

OpenCode's [Go catalog](https://opencode.ai/v2/docs/console/go/) and
[harness integration guide](https://opencode.ai/v2/docs/console/harnesses/)
now distinguish native API formats from translated access. All 30 current
Go text IDs have access to the existing Chat, Messages, and Responses endpoints,
including the exact `gemini-4-argon` ID. This text eligibility is not evidence
that translated routes inherit native vision, reasoning controls, cache
controls, or token capacities. Preserve existing native-route metadata and
preferences; narrow newly translated routes conservatively. Keep historical
names independently registered rather than renaming or expanding them from
their absence in the current table. The harness guide requires a stable
`x-opencode-session`; this catalog review does not verify live session setup.

The [Volcengine Responses effort matrix](https://ark.volcengine.com/region:cn-beijing/docs/responses-api-deep-thinking.md)
now describes K3.1 `none/minimal` as disabling thinking while also saying
thinking is always enabled. The [model card](https://ark.volcengine.com/models/kimi-k3-1-pro.md)
still specifies always-on thinking and `low/high/max`; the
[Responses schema](https://ark.volcengine.com/region:cn-beijing/docs/create-model-responses-api.md)
adds conflicting sampling descriptions. Do not add disabling effort values
or resolve the existing output-capacity conflict by inference.

The independently reviewed endpoint sets and future EOS cutoffs are recorded
in [the endpoint audit](endpoint-review.md). No paid inference, credentials,
account qualification, or deployment was used as evidence.

## Incremental review: 2026-10-27

The official [GPT-6.1 Terra API model page](https://developers.openai.com/api/docs/models/gpt-6.1-terra)
confirms a 1,050,000-token context window, a 128,000-token output ceiling,
text/image input, and `none`/`low`/`medium`/`high`/`xhigh`/`max` reasoning.
Tool calling requires Responses; Holon's built-in `openai@default` already
uses that transport. Its supplement keeps the existing 95% prompt policy
(997,500 tokens) and conservative parallel/image-generation/interactive flags.
The output default is an explicit runtime policy, not a separate capacity claim.

The public Codex model metadata checked this cycle does not list
`gpt-6.1-terra`. That absence is not retirement evidence, but it is insufficient
to admit a new ChatGPT-sign-in route. New OpenAI-to-Codex supplement aliases
therefore require endpoint review; previously reviewed aliases retain their
sticky admission, subject to the existing affirmative retirement/modality filters.
At the Terra-only checkpoint, the API route was the sole field-review addition
and all 600 previous projections were unchanged. The separate Volcengine
repairs below require their own review; that checkpoint is not their approval.
No account-specific availability or paid inference was tested.

### Volcengine native Responses qualifications and EOS

The [ordinary API retirement notice](https://ark.volcengine.com/region:cn-beijing/docs/model-deprecation-notice.md)
has model-specific exceptions: DeepSeek V3.2 `251201` reached EOS on
July 30, 2026, not the batch's September 21 date; Seed 2.0 Lite/Mini `260215`
reached EOS on October 22, not the batch's November 24 date. These ordinary
API notices do not remove independently registered coding/plan routes.
Supplement models always imply a default API route, so their ordinary
retirement filter must reject new and retained copies without deleting
subscription-only built-in registrations.

The [model matrix](https://ark.volcengine.com/region:cn-beijing/docs/model-list.md)
and [Responses effort matrix](https://ark.volcengine.com/region:cn-beijing/docs/responses-api-deep-thinking.md)
confirm Seed 2.1 Pro/Lite `260915` and DeepSeek 4.1 Flash
`261017`/`260910`/Economy `261017`, with image input and reasoning.
`minimal/low/medium/high` and `none/low/high/max`, respectively, are actual
effort levels; compatibility aliases do not add levels. Native `k` shorthand
does not certify exact context, server output default, or output ceiling.
Unknown values continue to use independent internal runtime-budget fallback.

The [K3.1 native card](https://ark.volcengine.com/models/kimi-k3-1-pro.md)
confirms the direct ID `kimi-k3-1-pro`, Responses, image input,
`low/high/max`, and exact context 1,048,576. Its output default/ceiling
conflict with the general matrix, so both remain unknown. The dotted plan ID
and the dated internal response ID are not additional direct API aliases.
Implicit caching and native Responses cache controls do not establish
Anthropic explicit `cache_control`.

Other endpoint rechecks, source restrictions, future retirement dates, and
unresolved exact capacities are retained in [the endpoint audit](endpoint-review.md).
The second independent group found no new code-level delta across its 14
registered endpoints; this does not newly certify previously unknown limits.

## Accepted missing-field updates

All numbers below are integer tokens. None of these changes populates
`default_max_output_tokens` from an output ceiling.

### DashScope Beijing default Messages endpoint

The [Messages allowlist](https://help.aliyun.com/zh/model-studio/anthropic-api-messages)
and exact model-card sections support the following `dashscope@default` IDs.
They do not establish limits for overseas/custom URLs or subscription endpoints.
All have context capacity **1000000**.

| Exact ID | Output ceiling | Official model card |
|---|---:|---|
| `qwen-plus-latest` | 32768 | [Qwen Plus, dynamic latest section](https://help.aliyun.com/zh/model-studio/qwen-plus) |
| `qwen-flash-2025-07-28` | 32768 | [Qwen Flash, dated snapshot](https://help.aliyun.com/zh/model-studio/qwen-flash) |
| `qwen3.5-flash-2026-02-23` | 65536 | [Qwen 3.5 Flash](https://help.aliyun.com/zh/model-studio/qwen3-5-flash) |
| `qwen3.5-plus-2026-02-15` | 65536 | [Qwen 3.5 Plus](https://help.aliyun.com/zh/model-studio/qwen3-5-plus) |
| `qwen3.5-plus-2026-04-20` | 65536 | [Qwen 3.5 Plus, separate April snapshot](https://help.aliyun.com/zh/model-studio/qwen3-5-plus) |
| `qwen3.6-flash-2026-04-16` | 65536 | [Qwen 3.6 Flash](https://help.aliyun.com/zh/model-studio/qwen3-6-flash) |
| `qwen3.6-plus-2026-04-02` | 65536 | [Qwen 3.6 Plus](https://help.aliyun.com/zh/model-studio/qwen3-6-plus) |
| `qwen3.7-flash-2026-07-15` | 131072 | [Qwen 3.7 Flash](https://help.aliyun.com/zh/model-studio/qwen3-7-flash) |

`latest` describes a mutable model, but its current published capacity is known
on the review date. Recheck that exact section after upstream alias changes.
Input-only and thinking-token limits are not total context or output ceilings.
Existing capability flags and default generation policy are unchanged.

### Beijing Token Plan

`dashscope@token-plan/deepseek-v4.1-flash-1017` receives reviewed advisory
context/output capacities **1000000 / 384000**, from the exact
`alibaba-token-plan-cn` record in [snapshot.json](snapshot.json).
The [official plan page](https://help.aliyun.com/zh/model-studio/token-plan-personal-overview)
supports Beijing endpoint identity and exact-model eligibility, but is not an
independent confirmation of both integer hard limits.

`alibaba-token-plan` is the Singapore provider. Equal numbers in the current
snapshot do not make its region interchangeable with Beijing. The original
`00800363` snapshot already contained the dated model under the CN provider;
the international provider did not contain it at that time.
The review-only [endpoint association](../crates/holon-model-catalog/data/endpoint-mappings.json) therefore binds
only the CN provider. `auto` remains a dynamic selector without a reviewed
uniform numeric capacity; no underlying model's limits are copied into it.

### DeepSeek Responses

`deepseek@responses/deepseek-flash` receives **1000000 / 384000**, preserving
the existing conservative reviewed ceiling in
[`deepseek_v1.json`](../crates/holon-model-catalog/src/models_dev/manifests/deepseek_v1.json).
No builtin default-endpoint eligibility is added.

The [native model page](https://api-docs.deepseek.com/quick_start/pricing/)
identifies Flash with the dated model and describes 1M/384K. The
[Chat API](https://api-docs.deepseek.com/api/create-chat-completion/)
explicitly defines 384K as **393216**, unlike the conservative **384000**.
The snapshot contains **1048576 / 393216**. These larger native candidates are
not silently substituted for Responses policy. Manifest validation currently
warns about excess; it is not a runtime clamp. Raising the reviewed ceiling
requires a separate exact-endpoint review. Neither the native context integer
nor Chat API defaults are inferred from a shorthand unit or another protocol.

### OpenAI output-only updates

The official [GPT-5.4](https://developers.openai.com/api/docs/models/gpt-5.4)
and [GPT-5.4 Mini](https://developers.openai.com/api/docs/models/gpt-5.4-mini)
cards support **128000** output tokens. Existing conservative context values
**272000 / 128000**, default generation policy, and route eligibility remain
unchanged; larger public context windows are not copied into local Codex policy.

## Incremental review: 2026-10-26

The [Fireworks MiniMax M3 card](https://fireworks.ai/models/fireworks/minimax-m3)
states that generation can use the full context window, reducing `max_tokens`
when the prompt would exceed it. The same serverless model in the
[official model index](https://fireworks.ai/models) has
`slug=fireworks/minimax-m3` and integer `contextLength="512000"`.
Together these support a reviewed advisory output ceiling of **512000** for
`fireworks@default/accounts/fireworks/models/minimax-m3`, not a universal
deployment guarantee. Preserve the absent Holon default and runtime fallback
**8192**; neither the capacity nor the FAQ's service default **2048** becomes
the Holon generation budget.

The [Tencent Kimi Chat comparison](https://cloud.tencent.com/document/product/1823/132232)
independently publishes **131072** default / **1048576** maximum output for
`kimi-k3`, `kimi-k3.1-pro`, and `kimi-k3.1-pro-highspeed`.
It gives **32768** default output for `kimi-k2.8-preview` and the two
`kimi-k2.7-code*` models; retain the latter's existing **262144** ceiling.
These are exact Chat-route fields, not Messages/Responses capacities.
No exact context integer or contradictory default effort is accepted.
The three K3 Chat routes require `max_completion_tokens`, not `max_tokens`;
the adapter selects this field by exact provider/endpoint/model identity for both
request construction and effective-budget clipping. Other Chat routes retain
`max_tokens`. Local wire tests cover default, explicit small and context-clipped
budgets; no paid request or observed service-side alias rejection is claimed.
Automatic preferred models/routes also honor endpoint capability narrowing;
the TokenHub Responses default remains the previously reviewed `hy3`.

The [Qianfan model table](https://cloud.baidu.com/doc/qianfan/s/rmh4stp0j)
and [v2 Chat reference](https://cloud.baidu.com/doc/qianfan-api/s/3m7of64lb)
support five additional exact DeepSeek IDs with output ceiling **393216**,
two ERNIE thinking IDs and four Qwen 3.5 IDs with **65536**, and four GLM IDs
with **131072**. Their default output and abbreviated context remain unknown.
The table contradicts the old **248832** context for ERNIE 5.0/5.1/thinking
preview and **121856** for X1.1: it reports **128k** and **64k**, respectively.
Clear those unsupported integers instead of selecting a `k` conversion or
substituting maximum-input lengths. Missing raw context uses the existing
internal fallback; that fallback is not a newly verified vendor capacity.
No Baidu subscription endpoint or historical model retirement is inferred.

## Remaining original builtin candidates

The other 18 candidates have exact snapshot numbers but no completed
same-endpoint output-capacity review in this batch:

- Chutes: `unsloth/Mistral-Nemo-Instruct-2407-TEE`; verify the TEE deployment.
- Fireworks: `accounts/fireworks/models/{gpt-oss-120b,nemotron-3-ultra-nvfp4}`;
  verify each hosted variant, not native weights or another MiniMax version.
- Hugging Face: `openai/gpt-oss-120b`; an unspecified inference provider is not
  proof of a single deployment ceiling.
- NVIDIA: `moonshotai/kimi-k2.6`; the service reference did not establish the
  exact output integer.
- StepFun: `step-3.5-flash`, `step-3.5-flash-2603`, `step-3.7-flash`; verify
  dated IDs and both default/plan endpoints; 256000 is not 262144.
- Together: `MiniMaxAI/MiniMax-M2.7`, `MiniMaxAI/MiniMax-M3`,
  `Qwen/Qwen3.5-9B`, `meta-llama/Llama-3.3-70B-Instruct-Turbo`,
  `nvidia/nemotron-3-ultra-550b-a55b`, `openai/gpt-oss-120b`, `zai-org/GLM-5.2`;
  require hosted output evidence, preserve unusual snapshot integers and
  existing differing context policies.
- Volcengine: `doubao-seed-evolving`; generic PAYG evidence does not establish
  either coding or plan capacity and must not create a default route.
- xAI: `grok-4.3`, `grok-4.5`; current docs did not confirm exact output integers.

The two remaining original candidates, `xai/grok-imagine-image` and
`xai/grok-imagine-image-quality`, are image generation, not missing text-context
specifications. Snapshot context 16000/output 0 is not filled into text budgets.
Unconfirmed does not mean unsupported or retired. Review owners and recheck
conditions for all remaining missing fields belong in the route baseline.
