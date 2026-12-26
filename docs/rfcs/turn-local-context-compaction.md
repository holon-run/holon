---
title: RFC: Turn-Local Context Compaction
date: 2026-04-24
status: draft
---

# Turn-Local Context Compaction For Holon

> Historical surface note (#3534 M2): `TaskOutput` in the sample recap below
> records a former tool name; `TaskOutputResult` remains a runtime/HTTP DTO,
> not an active model tool. Apply the command-family recap rules to retained
> historical records as well. Current observation and completion follow
> [Agent output observation](agent-output-observation.md): `TaskStatus`, bounded
> runtime-confirmed file reads, bounded `holon tail --agent` progress, and
> `WaitFor(wake=task_result, resource=<task_id>, delivery=...)` / re-entry.
> The former model/CLI current-turn output short wait is no longer provided.

This note describes a focused compaction design for one specific failure mode:

- the agent stays inside one runtime turn
- the provider/tool loop runs for many rounds
- the provider conversation grows too large before the turn ends

This is different from Holon's existing cross-turn compaction.

Existing cross-turn context projection is assembled before provider execution
through [`crates/holon-runtime/src/context/mod.rs`](../../crates/holon-runtime/src/context/mod.rs) `build_context()`.
That logic bounds and projects durable history. It does **not** compact the
in-memory provider conversation built inside
[`crates/holon-runtime/src/runtime/turn/execution.rs`](../../crates/holon-runtime/src/runtime/turn/execution.rs)
`run_agent_loop()`.

The result is that Holon can still exceed context inside a single turn even if
long-lived session memory is already under control.

## 1. Problem Shape

The current turn loop behaves roughly like this:

1. start round 1 with one rendered context attachment
2. send the prompt to the provider
3. append assistant blocks to in-memory `conversation`
4. execute tools
5. append tool results to in-memory `conversation`
6. build the next continuation request from the full accumulated conversation

Relevant code paths today are
[`crates/holon-runtime/src/context/mod.rs`](../../crates/holon-runtime/src/context/mod.rs) and
[`crates/holon-runtime/src/runtime/turn/execution.rs`](../../crates/holon-runtime/src/runtime/turn/execution.rs).

So the dangerous growth is not mainly:

- append-only durable logs
- old operator messages
- old cross-turn session context

The dangerous growth is:

- assistant tool-planning text repeated over many rounds
- repeated tool result reinjection inside the same turn
- command-family previews and task outputs that are individually bounded but
  still accumulate over many rounds

## 2. New Assumption

This design assumes two other contracts are already in place:

1. tool returns are standardized at the outer envelope layer
2. command-family large outputs are already bounded inside their own result
   payloads

That means a tool result now has stable machine-readable anchors such as:

- `tool_name`
- `status`
- `summary_text`
- structured `result`
- structured `error`

And command-family payloads can expose bounded fields such as:

- preview text
- `truncated`
- artifact references
- artifact indices

This is what makes deterministic turn-local compaction practical. Without this,
the runtime would be compacting opaque strings.

## 3. Goal

The goal is:

> Keep one logical runtime turn alive across many provider/tool rounds by
> compacting older in-turn conversation into deterministic round summaries,
> while preserving the most recent exact interaction tail.

This implies:

- no extra LLM compaction call
- no mutation of durable audit history
- no need to restart the turn just because it grew large
- no requirement that every tool family implement the same truncation contract

## 4. Scope

This design is specifically for:

- in-memory provider conversation inside one `run_agent_loop()`

The runtime owns the completed round ledger, checkpoint lifecycle, and
provider dispatch. The `holon-context` crate builds the bounded projection
from those captured rounds, the current prompt budget, and a borrowed
checkpoint anchor. It uses the same tool result projection as immediate
delivery.

It is not the design for:

- cross-turn message compaction
- working memory / episode memory
- transcript archival
- operator-facing session reset

Those remain covered by:

- `docs/rfcs/long-lived-context-memory.md`
- `docs/single-agent-context-compression.md`

## 5. Design Summary

Turn-local compaction should introduce two representations of the current turn:

1. a canonical in-turn ledger
2. a bounded provider projection

The canonical ledger stores the complete semantic record of completed rounds
inside the current turn.

The provider projection is what gets sent back to the model on continuation
requests.

The runtime should stop treating `conversation` as both:

- the canonical source of truth
- the model-visible continuation payload

Those two roles should be separated.

## 6. Canonical Turn Ledger

The turn loop should accumulate a typed record per completed provider/tool
round.

Suggested shape:

```rust
struct TurnRoundRecord {
    round: usize,
    assistant_text_blocks: Vec<String>,
    tool_calls: Vec<ToolCall>,
    tool_results: Vec<ToolOutputEnvelope>,
    output_limit_recovery_continuation: bool,
    stop_reason: Option<String>,
}
```

`output_limit_recovery_continuation` is set only when the runtime's
`max_output_tokens_recovery` branch pushes an explicit output-limit continuation
round; generic `runtime_control_texts` written by other control protocols (such
as `WaitFor` or completion-report corrective prompts) do not set it.

This does not need to replace durable storage. It only needs to exist for the
life of one runtime turn.

Important detail:

- the ledger should keep typed tool results, not only rendered provider strings
- the ledger should group by completed round, not by individual appended
  message fragment

Round is the right compaction unit because the provider typically sees one
logical cycle:

- assistant response
- tool calls
- tool results

Compacting raw blocks independently would break that meaning.

### 6.1 Retirement Of Synchronous Private Checkpoint Rounds & In-Round State Protocols

Earlier iterations requested a dedicated synchronous private checkpoint round
(`round_purpose = "runtime_checkpoint"`, `visibility = "runtime_private"`) at
every compaction boundary. That extra blocking LLM round is now retired from
the default compaction path:

- Historical persisted transcripts and audit logs keep wire/schema
  compatibility for `"runtime_checkpoint"` / `"runtime_private"` entries.
- Active turns emit zero extra blocking checkpoint LLM rounds and do not use
  `build_checkpoint_resume_round` or `operator_delivery_pending` follow-up
  prompting.
- The retired in-round state-anchor notice/extraction protocol is removed.
  Active turns do not append private reminder text, parse assistant prose for
  state-anchor tags, or carry extracted anchor text between compaction epochs.
  Assistant output is treated as ordinary visible text and is preserved
  transparently when it enters a recap.

Briefs and assistant rounds remain non-bijective. One turn may produce multiple
briefs, including WorkItem completion reports, and no rule here introduces a
single terminal-brief assumption.

## 7. Bounded Provider Projection (`ActiveCompactionCut`)

`completed_rounds: Vec<TurnRoundRecord>` stays strictly append-only as the
canonical in-turn ledger. Rather than rewriting the recap on every round after
crossing a threshold, `run_agent_loop` maintains an in-memory frozen cursor:

```rust
struct ActiveCompactionCut {
    cut_round: usize,
    epoch: u64,
    frozen_recap: String,
}
```

Each continuation projection is built from:

1. initial rendered context attachment
2. one byte-frozen deterministic 3-part `frozen_recap` covering `rounds[..cut_round]`
3. preserved real operator follow-ups from `rounds[..cut_round]`
4. the uncompressed exact active tail `rounds[cut_round..]`

Conceptually:

```text
initial context
+ byte-frozen 3-part recap (rounds[..cut_round])
+ preserved operator follow-ups (rounds[..cut_round])
+ active exact tail (rounds[cut_round..], append-only until next trigger)
```

Until a watermark trigger is crossed again (or reactive recovery tightens
`TurnLocalCompactionConstraints`), `frozen_recap` stays 100% byte-identical and
new rounds purely append to `rounds[cut_round..]`, preserving rolling KV cache
prefixes across 15–25 rounds per epoch.

## 8. Compaction Unit And Dual-Watermark Hysteresis

The compaction unit is one completed round. Continuation bounds use unified
post-deduction units: the hard bound takes
`min(request_prompt_budget, output_headroom_input_ceiling)` minus tool-schema
overhead, `CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS`, and any single-request
reliable positive calibration delta (`calibrated_positive_delta_tokens`), while
the soft trigger deducts the same fixed overhead and calibrated delta from
`min(compaction_trigger_budget, raw_hard_prompt_budget)`.

Advancement uses dual-watermark hysteresis across both trigger sources:

- **Total context watermark (`estimated_tokens_exceeded_trigger`)**: default
  `trigger = 85%` of `prompt_budget_estimated_tokens`, base low watermark
  `target = min(55% of raw_hard_prompt_budget, 65% of min(compaction_trigger_budget, raw_hard_prompt_budget))`
  minus fixed tool/safety overhead and single-request calibrated positive delta.
  - *Small-window target inversion*: when `base_prompt_target` falls at or below
    `estimated_baseline_tokens` (or minimum baseline + last round) while
    `minimum_projection_estimated_tokens < effective_budget_estimated_tokens`,
    derive a reachable low watermark from the available space above baseline
    (`baseline + 55% * (effective_budget - baseline)`).
  - *Saturated soft line*: when `baseline + minimum_tail` already meets or
    exceeds the soft trigger line, do not fabricate an unreachable `< trigger`
    target or churn `epoch` on every round. While the existing `active_cut`
    stays within hard bounds and below the active-tail tool-output trigger,
    preserve `active_cut` byte-frozen so the exact tail can grow; when a hard
    bound or tool-output trigger is crossed, fold toward
    `baseline + 55% * (hard_effective_budget - baseline)`.
  - When triggered, advance `cut_round` to the smallest `new_cut > old_cut`
    that brings projected usage to `<= active_target_ceiling` (or to the maximum
    legal cut `rounds.len() - 1`, leaving the last 1 exact round, if even that
    remains above target). If `current_cut` is already at `rounds.len() - 1`
    and fits `hard_effective_budget`, preserve `active_cut` without fabricating
    a no-op epoch advance.
- **Output-limit continuation two-round tail preference**: when the latest
  completed round carries `output_limit_recovery_continuation == true` and
  `rounds.len() >= 2`, projection prefers keeping at least the last 2 completed
  rounds in the exact tail (`cut_round <= rounds.len() - 2`) whenever doing so
  neither violates an already-committed `active_cut` nor explicit
  `TurnLocalCompactionConstraints`, and fits `hard_effective_budget` and the
  active-tail tool-output ceiling. When 2 rounds do not fit or explicit
  constraints cap the tail to 1 round, projection degrades cleanly to
  `rounds.len() - 1` without blocking strict recovery. Note that after two
  consecutive empty truncations, the last 2 rounds are both empty recovery
  rounds and are not guaranteed to carry earlier raw tool blocks.
- **Active-tail tool output watermark (`tool_output_budget_exceeded`)**: counts
  cumulative tool-result tokens only across the uncompressed tail
  `rounds[cut_round..]` (requiring `rounds.len() >= 2`), using default
  `tool_output_trigger = min(40,000, max(12,000, prompt_budget * 25%))` and
  `tool_output_target = 55% of tool_output_trigger`. When triggered, advance
  `cut_round` in one step so remaining active-tail tool outputs drop to
  `<= tool_output_target`.
- **Reactive recovery constraint alignment vs pre-send temporary tail capping**:
  when pre-stream HTTP 400/413 recovery tightens
  `TurnLocalCompactionConstraints` (`min_compacted_rounds`,
  `max_exact_tail_rounds`, `round_tool_output_budgets`), `ActiveCompactionCut`
  monotonically advances (`recovery_constraint_tail_cap`), rebuilds
  `frozen_recap` once, increments `epoch`, and retains `max_exact_tail_rounds`
  for the rest of the turn. By contrast, pre-send soft-trigger or
  output-headroom compaction (including temporary Stage-2 `strict_constraints`)
  may limit the tail for that single dispatch evaluation, but commits
  `current_constraints.max_exact_tail_rounds` unchanged—preserving the advanced
  `min_compacted_rounds`, tightened `round_tool_output_budgets`, and any
  reprojected `recent_turns` without latching `Some(1)` onto future rounds or
  clearing an existing reactive cap.

## 9. Deterministic 3-Part `frozen_recap`

Whenever `cut_round` advances from `old_cut` to `new_cut`, the runtime builds
and freezes one deterministic 3-part recap:

1. **Assistant text continuity (untrusted model text, blockquote-framed
   `> ...`)**: preserve the last 1–2 non-empty `AssistantBlock::Text`
   segments in `rounds[old_cut..new_cut]` (combined `<= 1,200` chars), with
   control characters removed. Text is not parsed for private state tags and
   literal protocol-looking text remains visible.
2. **Bounded changed files and WorkItem footprint**: deterministic,
   budget-bounded summary over all compacted rounds `rounds[..new_cut]` listing
   deduplicated file paths modified by successful `ApplyPatch` calls (capped at
   the latest 24 paths) and successful `WorkItem` mutation tool receipts
   (capped at the latest 12 receipts; `Error`/`Deferred` calls excluded),
   budgeted independently so an oversized footprint never evicts the state
   continuity anchor.
3. **Reverse-prioritized, forward-rendered round tool receipt stream**:
   deterministic per-round receipts over `rounds[..new_cut]` that drop the
   oldest rounds first under tight budgets while preserving `error.recovery_hint`
   and `output_ref`.

The single `frozen_recap` block shares a hard upper bound of
`MAX_FROZEN_RECAP_BUDGET_TOKENS = 16,000` estimated tokens across header,
continuity anchor, footprint, omission notice, and receipt lines. Under fixed
calibration, `recap_budget` is monotonically non-increasing in `fixed_plus_tail`
(`active_target_ceiling.saturating_sub(fixed_plus_tail).min(16_000)`), avoiding
upward step cliffs across `effective_budget_estimated_tokens` and acting as an
upper bound rather than a reservation (allowing an empty recap when budget
headroom is tight).

The recap should not preserve:

- full preview bodies already replaced by artifact refs
- repeated bounded stdout/stderr previews from old rounds
- verbose assistant narration beyond the bounded continuity anchor

## 10. Trigger, Calibration, And OpenAI Remote Compaction Mutual Exclusion

Turn-local compaction is budget-driven with hysteresis and epoch-scoped
calibration:

- `InputBudgetSample` stores `compaction_epoch: u64` (`0` when uncompacted,
  `cut.epoch` after advancing `ActiveCompactionCut`). `for_request` validates
  `self.compaction_epoch == current_epoch` alongside `model_ref`, `transport`,
  and prompt/tool `template`.
- On the boundary round where `cut_round` advances, the old epoch's sample does
  not match (falling back to the `+30%` text margin for that single request).
  Once that round succeeds, the response's actual normalized input tokens
  immediately anchor a new sample for `cut.epoch`, restoring
  `"previous_actual_input"` delta calibration for all subsequent append-only
  rounds in the epoch.
- When pre-send continuation compaction runs on a request that already has a
  reliable measured positive delta (`provider_counted_input_tokens` such as
  `llamacpp_tokenize`, or same-epoch `previous_actual_input`), that positive
  delta is deducted once from the projection's effective bounds for that single
  request—never reused across epochs, never treating the uncalibrated `+30%`
  `unknown_tokenizer_text_margin` as a measured delta, and never double-deducted.
  When `!output_headroom_insufficient`, pre-send re-evaluation stops after
  Stage-1 hysteresis projection (leaving the request unchanged without
  re-counting when Stage 1 suppresses a baseline-saturated soft trigger while
  hard bounds hold), reserving Stage-2 strict tail/tool caps and Stage-3
  `recent_turns` reprojection strictly for `output_headroom_insufficient`.
  Final pre-send admission still relies on re-counting / wire preview.
- **OpenAI `/responses/compact` coordination**:
  - Anthropic `clear_tool_uses_20250919` remains off by default.
  - When an OpenAI Responses route returns HTTP `404` (excluding
    `non_persisted_item_id`) or `501` (or `405`/`410`) from `/responses/compact`
    (on either pre-send or post-response paths, including when `dispatch_guard`
    is present), the provider records a process-wide in-memory negative cache
    keyed by `(provider, compact_url, model, account_scope)` with a 30-minute
    TTL so later rounds and later turns on that route/model/account skip remote
    compaction and use standard local `85% -> 55%` `ActiveCompactionCut`
    without failing the primary inference request.
  - On supported, non-negatively-cached OpenAI Responses routes with an active
    in-turn `OpenAiProviderWindow` (and unchanged tool shape), remote compaction
    triggers at `80%` of `prompt_budget_estimated_tokens` (capped at
    `compaction_trigger_estimated_tokens`; `0` disables both state reporting and
    triggering), the local active-tail tool-output trigger is disabled, and the
    local hard floor is raised to
    `92%` of `prompt_budget_estimated_tokens`. Remote compaction reports
    `remote_window_effective_tokens` back to the turn loop; while effective
    remote input remains `< 92%`, local compaction never rewrites `conversation`
    (preserving strict append-only continuation). Only on remote failure,
    404/501 negative caching, cross-lineage fallback, or post-remote usage still
    `>= 92%` does local `ActiveCompactionCut` advance and explicitly reset
    `OpenAiContinuationState`.
- Extreme last-round degradation may trim only `AssistantBlock::Text` and must
  never raw-truncate `ToolResultBlock` JSON payloads.

## 11. Command-Family Specific Rule

Since the main token pressure comes from command-family outputs, the recap
builder should understand command-family payloads explicitly.

For `ExecCommandResult` and `TaskOutputResult`:

- keep `summary_text`
- keep stable task ids and artifact indices
- keep a short preview only in the exact recent tail
- omit old preview text once a round has been compacted into recap form

That means older command-family rounds should collapse toward:

- outcome summary
- exit status when important
- task handle or artifact path when needed
- error and recovery hint when present

not:

- old stdout/stderr preview text
- repeated task output preview text

## 12. Projection Algorithm

Suggested runtime algorithm:

### Step 1: Accumulate canonical round records

After each provider round and tool execution phase, append a `TurnRoundRecord`
to a turn-local ledger.

### Step 2: Mark retained exact tail

Select the newest `turn_local_keep_recent_rounds` completed rounds as the exact
tail.

### Step 3: Compact older completed rounds

If token estimate is too large, convert older completed rounds into one recap
text block.

The recap should be regenerated from the canonical ledger, not incrementally
edited in place.

### Step 4: Rebuild provider conversation

The provider continuation payload should be rebuilt fresh from:

- initial user context attachment
- optional synthetic recap text
- exact assistant/tool interaction blocks for the retained tail

### Step 5: Retry estimate

If still above target:

- reduce retained tail size only if above the configured minimum
- otherwise apply stricter preview budgets to retained command-family results
- if still above target, fail with an explicit runtime error instead of sending
  an oversized request

## 13. Synthetic Message Placement

The synthetic recap should be inserted as a runtime-authored user text block
ahead of the recent exact tail.

It should be clearly marked, for example:

```text
[Runtime-generated turn-local recap]
The following rounds occurred earlier in this same turn and were compacted to
keep the continuation within context budget:
...
```

This is important because the model should not mistake the recap for a fresh
operator message.

## 14. Why This Is Simpler Than Full Generic Projection

A fully generic tool-result compaction framework is possible, but it is not the
best first implementation.

The immediate pressure is narrower:

- provider conversation overflow inside one turn
- dominated by command-family outputs

So the first implementation should stay focused:

- canonical round ledger
- round-based recap
- command-family aware recap extraction
- exact recent tail retention

This gives most of the value without requiring every tool family to implement a
large-output projector immediately.

## 15. Relationship To Existing Holon Memory Model

This design fits the existing long-lived memory direction:

- cross-turn memory remains in working memory and episode memory
- turn-local compaction is only for the current hot loop

That means the hierarchy becomes:

- cross-turn compaction: `maybe_compact_agent()` and long-lived memory
- in-turn compaction: round recap inside `run_agent_loop()`

These two layers should not be merged.

## 16. Suggested Implementation Boundary

Keep the first implementation small.

Suggested boundary:

1. introduce `TurnRoundRecord`
2. introduce `build_turn_local_recap()`
3. introduce `project_turn_conversation()`
4. estimate tokens before continuation requests
5. compact older rounds only when needed
6. add tests for long multi-round command-heavy turns

Avoid in the first pass:

- provider-specific in-turn compaction behavior
- LLM-generated recap
- generalized per-tool family compaction plugins
- cross-turn memory redesign

## 17. Expected Benefits

If implemented correctly, this should:

- prevent most single-turn `context_length_exceeded` failures
- preserve immediate continuity better than dropping old raw blocks
- make long coding turns viable without forcing a new turn boundary
- keep recap deterministic and testable
- work especially well once command-family outputs are already standardized and
  bounded
- on an explicit pre-stream HTTP 400/413 provider context rejection, recover
  within the same turn only when safety conditions hold (see Section 17.1).
  Try bounded local compaction (multi-round recap, stronger structured
  tool-result receipts without raw JSON truncation, and eligible recent-history
  trimming), send at most one smaller, full-request-preview-verified request
  per turn without re-executing completed tools, and retain the resulting
  compaction constraints for subsequent tool rounds in the same turn.
  Compacting for the retry does not turn an ordinary agent reply into a private
  checkpoint. Otherwise end the turn with a handoff based on recorded results,
  not another model call.
- Settle an explicit pre-stream HTTP 400/413 context rejection as a failed
  request, not a failed route. The dispatch still counts against its original
  episode budget, and any retry goes through ordinary admission. If admission
  refuses the retry, hand off from the recorded results without another
  provider request. A canonical overflow from local preflight or an already-opened
  response stream (including HTTP 200 SSE empty output with
  `stop_reason=model_context_window_exceeded`) still gets the context-specific
  handoff without automatic replay or fallback retry.
- Attach request budget counts and estimate provenance to the existing
  request-finished audit record, keyed by its request ID; do not emit a
  separate event or record prompt content.

### 17.1 Context-Overflow Recovery Contract

1. **Pre-stream normalization and safety gates.** Transport adapters normalize
   only explicit pre-stream HTTP 400/413 input-context-overflow rejections into
   canonical `context_length_exceeded` (e.g., Anthropic `prompt is too long`,
   OpenAI/Codex `context_length_exceeded`, MiniMax `context window exceeds limit (2013)`
   without a standalone `code`, DeepSeek explicit `maximum context length`
   over-limit messages, BigModel `1210` paired with explicit combined
   input+output token overflow, and DashScope messages proving actual input
   length exceeds the upper bound). Adapters never normalize from status code,
   bare numeric codes, ambiguous or lower-bound range messages, ordinary
   parameter errors, auth/quota errors, or echoed request text. Recovery
   requires single dispatched attempt, fail-fast contract outcome, confirmed
   pre-stream state (`response_stream_started == false`), no provider message
   ID, and zero output/reasoning tokens; incomplete evidence forbids retrying.
2. **Mid-stream and 200 SSE overflow semantics.** Once a response stream has
   started, Holon never replays or switches routes for context overflow. An
   HTTP 200 SSE completion with empty content and
   `stop_reason=model_context_window_exceeded` maps to fail-fast
   `context_length_exceeded` (not retryable `empty_response`) so the turn emits
   a context-overflow diagnostic and handoff with zero retries. When a 200 SSE
   response with `stop_reason=model_context_window_exceeded` already carries
   content blocks, existing output semantics are preserved without replay.
3. **Bounded local shrinkage verified before dispatch.** Before sending a
   recovery retry, the runtime runs a bounded local search across multi-round
   recap folding, stronger structured tool-result receipts via
   `semantic_projection` (never raw JSON truncation), and bounded `recent_turns`
   reprojection—recording the tightest structurally projectable Stage-2 tool cap
   so Stage-3 `recent_turns` reprojection composes with it without poisoning
   from unprojectable tighter steps—without re-executing tools and while
   preserving tool-call pairing, references/citations, real operator follow-ups,
   and non-trimmable blocks. Candidate acceptance requires same-metric full wire
   request preview verification (`preview_context_retry`) proving strict
   shrinkage and fit within the active route's budget; otherwise zero retry is
   sent and no speculative state is committed.
4. **Per-turn quota and turn-scoped constraint retention.** All tool rounds and
   recovery entry points within one turn share at most one extra dispatch for
   context-overflow recovery. Route reselection recalculates budgets for the
   new route without resetting this quota. Once recovery succeeds, the turn
   retains its in-memory compaction constraints—folded history boundary
   (`min_compacted_rounds`), exact-tail cap (`max_exact_tail_rounds`),
   per-round structured tool-output caps (`round_tool_output_budgets`), and any
   reduced `recent_turns` projection—across subsequent tool rounds of that turn.
   Subsequent rounds may compress further and may grow with new inputs, but
   never re-expand already-compacted history. Durable history is never mutated
   and constraints never carry over into the next turn. Terminal overflow
   diagnostics distinguish `not_retried`, `recovery_retry_failed`, and
   `post_recovery_overflow` (when recovery succeeded earlier in the turn and
   later new input overflowed again).

## 18. Open Questions

- Should the exact retained tail be 2 rounds by default, or 3 for coding-heavy
  models?
- Should recap include short assistant intent summaries, or only tool/result
  summaries?
- Should the recap text itself be stored in the turn transcript for debugging,
  or remain a derived ephemeral projection?

## 19. Recommendation

Implement turn-local context compaction as a deterministic round-based provider
projection inside `run_agent_loop()`.

Do not wait for a fully generic all-tool projection framework.

The first pass should target the real pressure point:

- standardize the outer tool result contract
- keep command-family outputs bounded
- compact older in-turn rounds into a runtime-authored recap
- keep the newest exact interaction tail uncompressed
