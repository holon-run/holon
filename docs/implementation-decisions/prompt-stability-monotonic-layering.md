# Prompt Stability-Monotonic Layering (#5562)

## Choice

Place all cacheable `AgentScoped` context sections (`agent` 10,
`execution_environment` 20, `worktree_session` 25, `skills_catalog` 30,
`agent_home_notes_catalog` 35, `context_contract` 40) contiguously before all
`TurnScoped` context sections (`45..=195`), move `event_turn` (46) and
`constrained_repair` (47) out of `system_sections` into pinned `TurnScoped`
context sections before `current_work_item` (50), relabel volatile sections
(`workspace_recovery`, `active_tasks`, `relevant_episode_memory`,
`active_skills`) to `TurnScoped`, and assign `recovered_operator_inputs` an
explicit `render_order` of `194` (between `recovery_input_batches` at `192` and
`current_live_input_batches` at `195`).

## Reason

Interleaving `TurnScoped` sections ahead of `AgentScoped` sections in either
`system_sections` or `context_sections` invalidated cross-turn KV caches
(`prompt_cache_key`, Anthropic's second `system` breakpoint, and OpenAI / Gemini
contiguous prompt prefixes) whenever background tasks changed, episode ranking
shifted, or an agent alternated between ordinary operator turns and
`event_turn`.

## Preserved Boundaries and Trade-offs

- **Physical order vs. semantic/budget priority (`agent_home_notes_catalog`)**:
  Rendering `agent_home_notes_catalog` at `render_order = 35` precedes
  `current_work_item` (`50`) physically so static notes metadata stays inside
  the cacheable `AgentScoped` prefix. Its low priority remains enforced by
  `RetentionPriority::Low` / `DropTier::Early` (dropped before pinned or
  higher-priority sections under budget pressure), its own explicit
  `"low-priority reference index"` / `"never override"` notice, and
  `context_contract`'s rule that interpretation priority is independent of
  physical section ordering.
- **Active-turn override directives (`event_turn`, `constrained_repair`)**:
  Moving these from `system_sections` to pinned `TurnScoped` context sections
  keeps `system_sections` 100% cacheable (`Stable` / `AgentScoped`) and adds
  their token cost to `pinned_minimum`. Both retain explicit active-turn
  override precedence wording in `authority_and_trust` and in the sections
  themselves; `response_language` stays fixed as the final `Stable` footer of
  `system_sections` per `docs/rfcs/shared-system-prompt-prefix.md`.
- **Cacheability monotonicity scope**:
  `is_stability_monotonic` enforces that once any `TurnScoped` section appears
  across `system_sections.iter().chain(context_sections.iter())`, no
  non-`TurnScoped` (`Stable` or `AgentScoped`) section may follow. It does not
  forbid `response_language` (`Stable`, `ScopedSuffix`) from remaining at the
  end of `system_sections`.
