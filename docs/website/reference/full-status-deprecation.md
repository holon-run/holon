---
title: Full status deprecation
summary: Deprecation and migration guide for detail=full agent status reads (#5336).
order: 26
---
<!-- maintenance: hand-written; update when the removal version is scheduled or a dedicated query replaces a listed gap. Introduced with #5336. -->

# Full status deprecation

The full agent status read model is deprecated (#5336). On agents with large
history queues the full projection is unbounded: a single read has been
observed to take 75–92 seconds and build a payload the 10-second client idle
timeout cannot carry. The default and explicit `compact` detail levels are the
supported path; `full` is kept only for a deprecation window.

## What is deprecated

- HTTP: `detail=full` on `GET /agents/{agent_id}/status`,
  `GET /agents/{agent_id}`, and the default-agent alias `GET /status`.
- CLI: `--detail full` on `holon agent status` and `holon agent get`.
- Client SDK: the full-detail methods (`agent_status`, `get_agent` in the Rust
  local client) are marked `#[deprecated]`; use `agent_status_compact` /
  `get_agent_compact` plus the dedicated queries below.

## What is unchanged

- The default (no `detail` parameter) and explicit `detail=compact` responses
  keep returning the lightweight `SlimAgentDto` projection. They never build
  or encode the full read model, for both loaded and unloaded agents.
- Authorization, no-wake behavior, error mapping, and incarnation semantics on
  every affected route are unchanged.

## Deprecation-window contract

During the deprecation window `full` still returns the complete `AgentSummary`
exactly as before — same fields, same JSON structure. The only additions are
signals, never payload changes:

- The CLI prints a migration warning on **stderr** when `--detail full` is
  used; stdout stays parseable JSON for scripts.
- The server logs a `holon::http` warning for every served `detail=full`
  request so operators can find remaining callers.
- OpenAPI descriptions and the interface inventories mark `detail=full` as
  deprecated.

## Replacement queries

| Need (full field) | Replacement |
|---|---|
| `identity` | compact `identity` |
| `agent.status`, `agent.pending`, `agent.current_run_id` | compact `agent.*` — equivalent for running, pending, and idle judgments |
| `scheduling_posture`, `lifecycle`, `active_task_count` | compact fields |
| `model` | `GET /agents/{id}/model` (identical object; CLI: `holon agent model get`) |
| active tasks | `GET /agents/{id}/tasks` |
| work items | `GET /agents/{id}/work-items` |
| timers | `GET /agents/{id}/timers` |
| `recent_brief_count`, recent briefs | `GET /agents/{id}/briefs?limit=N` (bounded) |
| transcript | `GET /agents/{id}/transcript` |
| `skills` | `GET /agents/{id}/skills` |
| `active_wait_conditions` | `GET /agents/{id}/state` → `waits` (slim subset: no `waiting_for`, `wake_sources` derivation, or continuation payloads) |
| `active_external_triggers` | `GET /agents/{id}/state` → `external_triggers` |
| `execution` workspace data | `GET /agents/{id}/state` → `workspace` (slim workspace list) |
| `active_children` | `GET /agents/list?supervisor_id=<id>` (control-plane direct supervision; observer roster drawer: `GET /agents/{id}/subagents`); CLI: `holon agent list --supervisor <id\|self>` for direct supervised children (including idle children), `holon agent list --parent <id\|self>` for canonical lineage children, `holon agent list --all` for alive non-hot visible entries, or `holon agent tree` (operator mode only) for the canonical lineage tree (compact `active_children` is always empty) |
| `closure` | compact `closure` (subset: no `work_signal` / `evidence` details) |
| `provider_cooldown_wait` | compact `agent.provider_cooldown_wait` |
| queue dispositions behind the summary build | `GET /control/agents/{id}/queue/dispositions` (paginated, control auth) |
| `recent_operator_notifications` | `GET /notifications/recent` (recipient inbox; control auth) |
| `recent_event_count` | `GET /agents/{id}/events` pages (bounded; no exact total) |

## Fields without a dedicated replacement yet

- `token_usage` — cumulative input/output tokens, model rounds, and last-turn
  usage. No dedicated query exists at deprecation time.
- `active_workspace_occupancy` — occupancy records (`holder_agent_id`,
  `access_mode`, `acquired_at`, …) have no dedicated query at deprecation
  time; the state route's `workspace` block only lists slim workspaces.
- `loaded_agents_md` — the AGENTS.md provenance view. Inspect the agent's
  workspace files (and `template-provenance.json`) instead.
- Exact `recent_brief_count` / `recent_event_count` totals — the replacement
  lists and pages are bounded windows, not counters.

Callers that need these fields should keep using `detail=full` during the
deprecation window and file an issue so a dedicated query can be added before
removal.

## Removal conditions

`detail=full` is removed only in a release that is explicitly allowed to break
HTTP/CLI compatibility. At removal:

- explicit `detail=full` / `--detail full` requests fail with a typed error
  that names the replacement queries — they never silently return compact;
- omitting `detail` keeps meaning `compact`, exactly as today.

## In-repo consumer status

The repository's own production consumers already migrated: the tail command
and TUI use the compact projection, and the web GUI reads dedicated routes.
Readiness observers in the test suite and the startup-readiness benchmark
poll compact status. Remaining in-repo `detail=full` reads are intentional:
the deprecation-contract tests exercise the full window,
`tests/daemon_provider_recovery.rs` asserts the full-only
`agent.model_override` field, and the model-override suites
(`tests/support/http_control.rs`,
`crates/holon-http-api/src/http/agent_model_tests.rs`) assert the full-only
`agent.model_override` / `model` fields. The CLI `--detail full` path itself
remains as the deprecation-window entry point.
