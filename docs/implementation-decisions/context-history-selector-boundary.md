# Context history selector boundary

## Decision

Online context snapshot acquisition uses a single `WorkItemScoped` history path
(retired the online `HOLON_CONTEXT_HISTORY_SELECTOR_*` rollout overrides and
second-pass prompt reprojection in `#5565`):

- When a `current_work_item` is active and has owned `TurnRecord` history,
  snapshot acquisition selects that WorkItem's owned turns (default window `64`,
  configurable via `HOLON_CONTEXT_WORK_ITEM_SCOPED_WINDOW_MESSAGES`, capped at
  `512`) and hydrates only evidence referenced by those turns.
- When `current_work_item` has exactly 1 owned turn (with `window_limit >= 2`)
  and `turn_index - 1` is an agent-level turn (`AgentLifecycle` or
  `Conversation` without a `current_work_item_id`), that single pre-creation
  turn is included for smooth continuity across WorkItem creation.
- When no `current_work_item` is active (`fallback_reason =
  "no_current_work_item"`) or the active WorkItem has no owned turns yet
  (`fallback_reason = "no_owned_turn_records"`), acquisition falls back directly
  to `agent_recent` (`config.recent_messages`, default `12`).

Explicit `recent_turns` vs `work_item_scoped` selector comparison remains
available exclusively as an offline `projection_eval` diagnostic helper.

## Preserved boundary

Selector evaluation is model-free and must not mutate scheduler, queue,
settlement, replay, audit, or persisted transcript state. Comparing selectors
must not issue a second provider request or compare provider outputs. Snapshot
acquisition reads and renders one history path per turn without dual global +
scoped acquisition or post-assembly reprojection. Owner-scoped output remains
subject to the same turn projection token budget, and projection diagnostics
record the selected window, fallback outcome, and evaluated safety invariants.
