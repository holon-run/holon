---
title: CLI contract inventory
summary: First-pass stability inventory for Holon's command-line parameters, outputs, and follow-up contract work.
order: 11
---

# CLI Contract Inventory

This inventory captures Holon's current CLI surface as compiled from
`src/main.rs` and checked against `target/debug/holon --help` for `holon 0.39.0`.
It is a stability planning document, not a promise that every listed command is
already stable.

The current implementation keeps the CLI in one Rust binary:

- `src/main.rs` defines the Clap command tree and most CLI handlers.
- `docs/website/reference/cli.md` is the user-facing command reference.
- `docs/website/reference/cli-stability-policy.md` documents the
  user-facing support policy for stable, experimental, internal, and
  deprecated CLI surfaces.
- `docs/website/reference/configuration.md` documents config files,
  credential-related environment variables, and diagnostics.

## Stability levels

See [CLI stability policy](./cli-stability-policy.md) for the user-facing
support policy behind these labels.

| Level | Meaning | Change policy |
|---|---|---|
| `stable` | Intended public surface that users and scripts may reasonably depend on. | Avoid breaking changes; require release notes and migration path. |
| `experimental` | Publicly reachable but still being shaped. | May change before 1.0; prefer warnings or aliases before removal. |
| `internal` | Debug, runtime, or local-development surface. | Not intended for external automation; may change when internals change. |
| `deprecated` | Kept for compatibility but replaced by another surface. | Document replacement and remove only through an explicit deprecation plan. |

## Cross-cutting CLI contract

| Surface | Current behavior | Initial stability | Notes |
|---|---|---:|---|
| Command parser | Clap-derived command tree with `--help` and `--version` at the root. | `stable` | Command and flag names are the highest-value CLI contract. |
| Help text | Human-readable Clap output. | `experimental` | Useful for users; exact spacing and prose should not be treated as machine-readable. |
| Errors | Clap validation errors or `anyhow` errors rendered by the binary runtime. | `experimental` | Exit code shape needs explicit tests before declaring stable. |
| JSON output | Script-facing JSON commands pretty-print JSON to stdout via the shared `print_json` path. | `experimental` | JSON field shape usually comes from runtime/control-plane structs and needs API inventory alignment. The top-level global `--json` flag may precede or follow the subcommand; commands that already emit native JSON (`prompt`, `tail`, `transcript`, `control`) accept it without changing their output shape. |
| Human output | `run`, `solve`, `serve`, `debug latency`, `debug prompt`, and some debug/export commands write human text to stdout. | `experimental` | Do not snapshot full prose unless the command is intentionally script-facing. |
| stderr | Tracing logs, Clap errors, credential prompt, and some provider/runtime diagnostics. | `experimental` | Credential prompt intentionally writes to stderr. |
| stdin | Only `config credentials set --stdin` currently reads from stdin. | `stable` candidate | Interaction details need a focused test. |
| Config/env | Most commands load `AppConfig`; config commands use `$HOLON_HOME` for offline config paths. | `experimental` | See configuration reference for the broader env surface. |

## Command inventory

### Root

| Command | Args | Options | Output | Initial stability | Notes |
|---|---|---|---|---:|---|
| `holon --help` | none | `-h, --help`, `-V, --version` | human help to stdout | `stable` candidate | Should be covered by command-tree snapshot tests. |
| `holon <COMMAND> --help` | command-dependent | command-dependent | human help to stdout | `stable` candidate for shape; `experimental` for prose | Regenerate `cli.md` when command shape changes. |
| `holon docs` | optional `<TOPIC>` | `--json`; `--output <text\|json>` | topic index or manual content in Markdown or JSON | `experimental` | Reads compile-time embedded operational manuals offline (`cli`, `skills`, `apps`, `agents`, `workspace`, `agent-home`, `models`). |

### Server and daemon

| Command | Args | Options | Output | Initial stability | Notes |
|---|---|---|---|---:|---|
| `holon serve` | none | `--access <local\|tunnel\|lan\|tailnet>` default `local`; `--host <HOST>`; `--listen <LISTEN>`; `--port <PORT>`; `--advertise <ADVERTISE>`; `--token <TOKEN>`; `--token-file <TOKEN_FILE>` | long-running server; startup summaries on stdout; logs/tracing on stderr | `experimental` | Non-loopback/tailnet/lan access requires control token via flag, file, or `HOLON_CONTROL_TOKEN`. |
| `holon daemon start` | none | `--json`; same `ServeOptions` as `serve` | daemon envelope (`--json`) or bounded human summary | `stable` candidate | Inline token is passed to child process via env, not argv. |
| `holon daemon stop` | none | `--json` | daemon envelope (`--json`) or bounded human summary | `stable` candidate | Uses local daemon lifecycle helper. |
| `holon daemon status` | none | `--json` | daemon envelope (`--json`) or bounded human summary | `stable` candidate | Important local inspection surface. |
| `holon daemon restart` | none | `--json`; same `ServeOptions` as `serve` | daemon envelope (`--json`) or bounded human summary | `stable` candidate | Same access/token validation as `serve`. |
| `holon daemon logs` | none | `--json`; `--tail <TAIL>` default `80` | daemon envelope (`--json`) or bounded human summary | `stable` candidate | `daemon logs` is documented as a local troubleshooting surface. |
| `holon daemon validate-startup` | none | `--json`; `--migrate` | daemon envelope (`--json`) or bounded human summary | `stable` candidate | Offline read-only startup compatibility check by default (exit `22` on `migration_required`); `--migrate` applies pending migrations when stopped. |

All daemon subcommands share one `{ schema_version, command, status, data,
error }` envelope and the `0/1/20/21/22` exit-code mapping; see
[CLI exit codes](./cli-exit-codes.md).

### Offline configuration

These commands operate on persisted config or credential files directly rather
than requiring a running daemon.

| Command | Args | Options | Output | Initial stability | Notes |
|---|---|---|---|---:|---|
| `holon config get` | `<KEY>` | none | JSON value for the key | `stable` candidate | Prefers daemon runtime config API when reachable, preserving stdout shape; key set comes from the configuration contract. |
| `holon config set` | `<KEY> <VALUE>` | none | JSON value after write | `stable` candidate | Prefers daemon runtime config API when reachable, falls back offline, and reports `applied_via` on stderr; daemon rejections surface the daemon reason. |
| `holon config unset` | `<KEY>` | none | JSON `{ "key": ..., "status": "unset" }` | `stable` candidate | Prefers daemon runtime config API when reachable, falls back offline, and reports `applied_via` on stderr; status string should be locked if scripts depend on it. |
| `holon config list` | none | none | full persisted config JSON | `experimental` | Prefers daemon runtime config API when reachable, preserving stdout shape; exposes broad config file shape. |
| `holon config schema` | none | none | JSON config schema/metadata | `stable` JSON | Locked by `tests/cli_json_contract.rs`; entry objects expose `key`, `kind`, `description`, `default`, and optional `allowed_values`. |
| `holon config doctor` | none | none | JSON provider/system diagnostics | `experimental` | Diagnostic shape may evolve as providers change. |
| `holon config models list` | none | `--provider <PROVIDER>`; `--operation <view_image\|generate_image>`; `--all` | JSON array of `ProviderModelEntry` | `experimental` | Defaults to selectable models only; `--all` is the diagnostic view that skips the availability and `--operation` filters, while `--provider` still narrows the list. Elements match the `ListProviderModels` tool and `GET /api/models/providers/{provider}/models`. |
| `holon config model-providers list` | none | `--operation <view_image\|generate_image>`; `--all` | JSON array of `ModelProviderEntry` | `experimental` | Mirrors the `ListModelProviders` tool and `GET /api/models/providers`; defaults to providers whose availability is not `unavailable`, `--all` is `include_unavailable=true`, which also skips the `--operation` filter. |

### Provider configuration

Provider mutations use the same daemon discovery as `config set`. With an
explicit `HOLON_HOME` and no `HOLON_HTTP_ADDR`, discovery uses only the selected
Unix socket, not the default HTTP port. When discovery uses HTTP (either a
configured/default address or an explicit `HOLON_HTTP_ADDR`), provider mutations
target the responding daemon's config file without requiring it to match the
CLI's. `config providers list` still reads the CLI's local file.

`providers set/remove/headers` write through the reachable local daemon and report `applied_via: "daemon_api"` and `reload_generation` in stdout. Reload is asynchronous; removing a provider with no persisted entry returns `not_configured` without scheduling a new reload. When the daemon is unavailable, the commands write offline and report `applied_via: "offline_store"` without `reload_generation`. An API rejection does not trigger an offline write.

| Command | Args | Options | Output | Initial stability | Notes |
|---|---|---|---|---:|---|
| `holon config providers set` | `<PROVIDER>` | `--transport <TRANSPORT>`; `--base-url <BASE_URL>`; `--credential-source <SOURCE>` default `none`; `--credential-kind <KIND>` default `none`; `--credential-env <ENV>`; `--credential-profile <PROFILE>`; `--credential-external <COMMAND>` | JSON `{ "applied_via": ..., "provider": ..., "model_discovery": ..., "next_step": ... }` | `stable` candidate for command shape; `experimental` for provider object | Built-in providers may reject incompatible transport overrides. `model_discovery` reports the discovery cache state; `next_step` is the refresh command, or `null` when the provider does not support discovery. |
| `holon config providers get` | `<PROVIDER>` | none | JSON provider view | `experimental` | Output uses runtime provider view. |
| `holon config providers list` | none | none | JSON array/object of provider views | `experimental` | Output shape should be reconciled with API/config inventory. |
| `holon config providers remove` | `<PROVIDER>` | none | JSON `{ "applied_via": ..., "provider": ..., "status": "removed\|not_configured" }` | `stable` JSON | Locked by `tests/cli_json_contract.rs`; status strings are script-facing. |
| `holon config providers headers set/unset` | `<PROVIDER>`, `NAME=VALUE` or `NAME` (repeatable) | `--endpoint <ENDPOINT>` | JSON `{ "applied_via": ..., "provider": ..., "endpoint": ..., "header_names": ..., "status": ... }` | `stable` JSON | Applies the batch together and reports header names only. |
| `holon config providers doctor` | `<PROVIDER>` | none | JSON provider view plus model-chain diagnostics | `experimental` | Diagnostic details may evolve. |

### Credential configuration

`credentials set/import/list/remove` require local daemon control access over a Unix socket or loopback IP literal and matching home and config paths. `list` returns redacted metadata only. `import` uses the same PUT as `set`. Online writes wait for reload and report `applied_via: "daemon_api"` and `reload_generation` on success. Reload failure does not imply commit failure. No error triggers offline fallback.

After stopping the daemon, use `holon config credentials --offline <operation>` to acquire the exclusive maintenance lock. Offline writes report `applied_via: "offline_store"` without scheduling a reload or including `reload_generation`. OAuth stays local (available to all callers without caller-based gating) and rejects `--offline`.

| Command | Args | Options | Output | Initial stability | Notes |
|---|---|---|---|---:|---|
| `holon config credentials set` | `<PROFILE>` | `--offline`; required `--kind <KIND>`; `--stdin`, `--material` or structured fields such as `--fields-json-stdin`, `--package <ID@VERSION>`, `--confirm-binding` | JSON `{ "applied_via": ..., "credential": { "profile": ..., "kind": ..., "configured": true } }` | `stable` JSON | Locked by `tests/cli_json_contract.rs`; `--stdin` prompt goes to stderr; raw `--material` is intentionally discouraged for secrets; HTTP/`--package` bindings require `--offline` + piped `--fields-json-stdin` and either a controlling terminal prompt or `--confirm-binding`. |
| `holon config credentials import` | `<PROFILE>` | `--offline`; `--from gh`; `--hostname <HOSTNAME>` | Same as `set`, including `reload_generation` on online success | `experimental` | Imports a `bearer_token` only. |
| `holon config credentials list` | none | `--offline` | JSON credential profile list with `profile`, `kind`, and `configured`; credential material is never included | `stable` JSON | Locked by `tests/cli_json_contract.rs`; must not expose credential material. |
| `holon config credentials remove` | `<PROFILE>` | `--offline` | JSON `{ "applied_via": ..., "credential": { "profile": ..., "kind": ..., "configured": false } }` | `stable` JSON | Locked by `tests/cli_json_contract.rs`; missing profiles return `kind: "unknown"` and `configured: false`. |

### Agent interaction and inspection

`holon task output` has been removed, including its former `--block` and
`--timeout-ms` current-turn short wait. Use `holon task status`, bounded reads of
runtime-confirmed command output files, and `holon tail --agent <AGENT>` for
agent-scoped observation. Tail neither consumes task results nor wakes the
producer, and does not promise task-exclusive output; stream/file EOF is not
completion. Model workflows use `WaitFor(task_result)` for completion and
re-entry. The underlying HTTP task-output route remains. See the
[task contract](../spec/tasks.md) for the migration.

These commands require a reachable local control plane unless noted otherwise.

| Command | Args | Options | Output | Initial stability | Notes |
|---|---|---|---|---:|---|
| `holon prompt` | `<TEXT>` | `--agent <AGENT>`; `--json` | JSON control prompt response | `experimental` | Lightweight prompt path; response shape belongs to control-plane API inventory. |
| `holon tail` (default) | none | `--limit <LIMIT>` default `20`; `--agent <AGENT>`; `--json` | JSON recent brief snapshot | `stable` candidate | Preserves the existing brief snapshot contract; opt-in observation is a separate experimental contract below. |
| `holon tail` (opt-in observation) | none | `--include-progress`; `--follow`; `--cursor <CURSOR>`; `--timeout-ms <TIMEOUT_MS>` default `5000`; `--max-events <MAX_EVENTS>` default `100`; `--max-bytes <MAX_BYTES>` default `65536`; `--limit <LIMIT>` default `20`; `--agent <AGENT>`; `--json` | NDJSON observation records plus a final `end` receipt with cursor, stop reason, record count, and runtime status | `experimental` | `--include-progress` or `--follow` selects NDJSON; `--follow` alone follows briefs. Cursor requires follow. Whole-operation deadline: 1–30000 ms; record budget: 1–1000, excluding the receipt; serialized byte budget: 4096–1048576, including the receipt. Requires `agents.conversation-read.v1`; reset/gap requires a fresh snapshot. A `reset_required` stop reason exits `1`, leaving the `end` receipt on stdout as the diagnosis. Reads never wake the agent or consume task results; observation is not task-completion waiting. |
| `holon transcript` | none | `--limit <LIMIT>` default `50`; `--agent <AGENT>`; `--json` | JSON transcript entries | `stable` candidate | Transcript entry stability needs API inventory. |
| `holon task list` | none | `--limit <LIMIT>` default `50`; `--agent <AGENT>` | pretty JSON array of `TaskRecord` | `experimental` | Lists recent tasks for the target agent via `/agents/:agent_id/tasks?limit=<LIMIT>`. |
| `holon task run` | `<SUMMARY>` | required `--cmd <CMD>`; `--workdir <WORKDIR>`; `--shell <SHELL>`; `--login <true\|false>`; `--tty`; `--yield-time-ms <MS>`; `--max-output-tokens <N>`; `--agent <AGENT>` | pretty JSON control-plane response | `experimental` | Creates command tasks through the control plane. |
| `holon task status` | `<TASK_ID>` | `--agent <AGENT>` | pretty JSON `TaskStatusSnapshot` | `experimental` | Reads task lifecycle state through the task status API. |
| `holon task input` | `<TASK_ID>` | required `--text <TEXT>`; `--agent <AGENT>` | pretty JSON `TaskInputResult` | `experimental` | Sends trusted operator text to command-task stdin/TTY or supervised child-agent follow-up input. |
| `holon task stop` | `<TASK_ID>` | `--agent <AGENT>` | pretty JSON `TaskStopResult` | `experimental` | Requests managed-task cancellation through the control plane. |
| `holon work-item list` | none | `--limit <LIMIT>` default `50`; `--filter <all\|current\|open\|completing\|completed\|queued\|yielded\|blocked\|waiting_for_operator\|runnable>` default `all`; `--output <auto\|json\|text>` default `auto`; `--agent <AGENT>` | pretty JSON `ListWorkItemsResult` (`work_items`, `context`, `filter`, `returned`, `total_matching`, `limit`) or `id<TAB>objective` lines | `experimental` | Queries `/agents/:agent_id/work-items?limit=<LIMIT>&filter=<FILTER>&format=result`. `auto` prints `id<TAB>objective` lines on a TTY and pretty JSON otherwise; `text` always prints the lines; `json` always pretty-prints JSON. |
| `holon work-item get` | `<WORK_ITEM_ID>` | `--agent <AGENT>` | pretty JSON `WorkItemRecord` | `experimental` | Reads a single work item through `/agents/:agent_id/work-items/:work_item_id`; `create`, `pick`, `update`, and `complete` subcommands exist, but their mutation API contracts are still being stabilized. |
| `holon timer` | none | legacy create syntax: `--after-ms <MS>` or `--calendar-expression <CRON>` + `--timezone <TZ>`; `--every-ms <MS>`; `--summary <SUMMARY>`; `--agent <AGENT>` | pretty JSON `TimerRecord` | `experimental` | Backward-compatible alias for `holon timer create`; does not support `--at`, `--title`, `--instruction`, or the `create` aliases (`--duration-ms`, `--interval-ms`, `--reason`). |
| `holon timer create` | none | one of `--after-ms <MS>` (alias `--duration-ms`), `--at <RFC3339>`, or `--calendar-expression <CRON>` + `--timezone <TZ>`; `--every-ms <MS>` (alias `--interval-ms`; conflicts with `--at` and `--calendar-expression`); `--title <TITLE>`; `--instruction <TEXT>` (alias `--reason`; legacy `--summary`); `--agent <AGENT>` | pretty JSON `TimerRecord` | `experimental` | Creates a one-shot, fixed-interval, or calendar timer through the control plane. `--at` schedules a future RFC3339 one-shot (converted to `duration_ms`; conflicts with other schedule flags and `--timezone`). Uses peer control-plane routing and caller-derived `authority_class`, failing closed on malformed `HOLON_CALLER_*` context. |
| `holon timer list` | none | `--limit <LIMIT>` default `50`; `--agent <AGENT>` | pretty JSON array of `TimerRecord` | `experimental` | Reads recent timers through the agent timer API. |
| `holon timer get` | `<TIMER_ID>` | `--agent <AGENT>`; `--output <auto\|json\|text>` default `auto` | JSON `TimerRecord` (pretty for `json`; compact for `auto` in non-TTY/agent mode) or human text | `experimental` | Reads one timer through `/agents/:agent_id/timers/:timer_id`; missing timers exit 1 (structured `timer_not_found` error on stderr in JSON output modes, including `auto` when it selects JSON; human-readable stderr in text mode). |
| `holon timer pause` | `<TIMER_ID>` | `--agent <AGENT>` | pretty JSON `TimerRecord` | `experimental` | Freezes the timer; repeating the command preserves the frozen delay. Conflicts for cancelled or completed timers. |
| `holon timer resume` | `<TIMER_ID>` | `--agent <AGENT>` | pretty JSON `TimerRecord` | `experimental` | Resumes the timer; repeating the command preserves the schedule. Conflicts for cancelled or completed timers. |
| `holon timer edit` | `<TIMER_ID>` | `--title <TITLE>` \| `--clear-title`; `--instruction <TEXT>` \| `--clear-instruction` (legacy `--summary` / `--clear-summary`); `--agent <AGENT>` | pretty JSON `TimerRecord` | `experimental` | Updates display title or future trigger instruction without changing the schedule. |
| `holon timer cancel` | `<TIMER_ID>` | `--agent <AGENT>` | pretty JSON `TimerRecord` | `experimental` | Cancels an active timer; already-cancelled timers are idempotent. |

### Agent lifecycle and model selection

| Command | Args | Options | Output | Initial stability | Notes |
|---|---|---|---|---:|---|
| `holon agent` / `holon agents` | optional subcommand | none | defaults to `agent list` JSON | `stable` candidate | `agents` is an alias. |
| `holon agent list` | none | `--parent <AGENT_ID>` (`self` in agent mode); `--supervisor <AGENT_ID>` (`self` in agent mode); `--all`; `--output auto\|json\|text` (`--json` selects JSON) | `Vec<AgentListEntry>` JSON or human summary lines with matching relationship fields and `total=N` | `stable` candidate | Lists visible agents via `GET /api/agents/list`. `--parent` filters strictly by canonical `lineage_parent` (same lineage source as `agent tree`, never returning supervision-only children); `--supervisor` filters direct supervision children (`supervisor_id`, non-recursive, including alive non-hot children); `--all` includes alive non-hot visible entries within caller authorization (excludes deleted/retired). |
| `holon agent tree` | none | `--output auto\|json\|text` (`--json` selects JSON) | `AgentTreeProjection` JSON (`{ "roots": [...] }`) or indented tree text with matching relationship fields and `total=N` | `experimental` | Canonical operator lineage tree backed by `GET /api/control/agents/tree`; rejected in agent mode. |
| `holon agent status` | optional `[AGENT_ID]` | `--detail <compact\|full>` default `compact` | JSON compact agent status, or full `AgentSummary` with `--detail full` | `stable` candidate (compact); `--detail full` deprecated | Positional agent id; defaults to configured default agent. `--detail full` is deprecated (#5336): it still prints the full `AgentSummary` on stdout with a stderr migration warning during the deprecation window; see [Full status deprecation](./full-status-deprecation.md). |
| `holon agent create` | `<AGENT_ID>` | `--template <TEMPLATE>` | pretty JSON control-plane response | `stable` candidate | Template identifier contract should align with agent initialization docs. |
| `holon agent repair` | `<AGENT_ID>` | none | pretty JSON `AgentDetail` | `experimental` | Retries incomplete post-create bootstrap steps without recreating the Agent. |
| `holon agent deletion-repair` | `[<AGENT_ID>]` | `--apply`; `--expected-incarnation <N>`; `--deletion-id <JOB>`; `--observed-phase <fence\|quiesce\|ingress\|scheduler\|workspace\|archive\|index\|home\|finalize>`; `--identity-revision <N>`; `--job-revision <N>`; `--evidence-revision <N>`; `--evidence-hash <HASH>`; `--confirmation-token <TOKEN>`; `--all-stopped`; `--reason-filter <SUBSTR>` | pretty JSON `AgentDeletionRepairResponse` or batch inspection/apply report | `experimental` | Defaults to read-only inspection (`GET /api/control/agents/:id/deletion/repair`). `--apply` requires the full evidence snapshot and confirmation token, reattaches safe cleanup without ever restoring `Active`, fails closed on `stale_repair_evidence` or `deletion_repair_blocked`, and replays idempotently. `--all-stopped` inspects every `needs_attention` and `quarantined` job (optionally filtered by `--reason-filter`), returns a snapshot-bound `batch_deletion_repair` token, and applies each eligible repair in an independent short transaction. |
| `holon agent start` | optional `[AGENT_ID]` | none | JSON lifecycle control response | `stable` candidate | Replacement for deprecated `control start`. |
| `holon agent stop` | optional `[AGENT_ID]` | none | JSON lifecycle control response | `stable` candidate | Replacement for deprecated `control stop`. |
| `holon agent abort` | optional `[AGENT_ID]` | none | pretty JSON control-plane response | `stable` candidate | Replacement for deprecated `control abort`; shares the lifecycle JSON output path with start/stop. |
| `holon agent delete` | `<AGENT_ID>` | `-y`/`--yes`; `--dry-run`; `--force`; `--reason <REASON>`; `--confirmation-token <TOKEN>`; `--no-archive`; `--from-policy-version <V>`; `--target-policy-version <V>`; `--expected-incarnation <N>`; `--cascade-supervised-children` (alias `--cascade-private-children`); `--archive`; `--wait`; `--timeout <SECS>`; `--resolve <abandon\|quarantine-worktree\|resume-workspace\|retain-conflicting-root\|reverify-workspace\|migrate-handoff-policy\|retry-archive\|retry-quarantined>`; `--deletion-id <JOB>`; `--execution-root-id <ID>`; `--json` | human summary or JSON deletion job status / preview | `stable` candidate | Schedules durable deletion, runs read-only previews (`--dry-run`), executes control-plane `--force` deletion for any non-default agent, or resolves a stopped deletion in `needs_attention` or `quarantined` (including `retry-quarantined` with `--expected-incarnation` and `--deletion-id`). `--resolve abandon` is only valid before the irreversible cleanup boundary and is rejected with `irreversible_cleanup_started` once cleanup passes `index` or observes the private-history purge proof during `index` (use `retry-quarantined` or `holon agent deletion-repair` instead). `--force` takes over a stopped or stuck job in place on its original `deletion_id` and records `force_delete_takeover`, while still rejecting in-flight different-policy jobs and stopped archive-enabled archive jobs; non-interactive `--force --yes` requires `--expected-incarnation`. Parent-supervised child agents use shared generation-fenced admission by default; `--expected-incarnation` rejects stale incarnations and (without `--force`) cannot be combined with `--cascade-supervised-children` or `--archive`. |
| `holon agent deletions` | none | `--status <needs-attention\|quarantined>` default `needs-attention`; `--deletion-id <JOB>`; `--resources`; `--include-incomplete`; `--execution-root-id <ROOT>`; `--incarnation <N>`; `--retry-root <ROOT>`; `--expected-version <VERSION>`; `--json` | human summary or JSON deletion list, durable record, or resource list/retry result | `experimental` | Lists `needs_attention` (default) or `quarantined` deletion jobs (only these two filters are accepted), inspects a durable deletion record (`--deletion-id`), or inspects/retries external resources (`--resources`; `--include-incomplete` stays read-only until identity completion). |
| `holon agent model get` | optional `[AGENT_ID]` | none | JSON model override/status fragment | `stable` candidate | Reads `summary.model` from agent status. |
| `holon agent model set` | `<MODEL> [AGENT_ID]` | none | JSON model override response | `stable` candidate | Positional `AGENT_ID` is tested. |
| `holon agent model clear` | optional `[AGENT_ID]` | none | JSON model override response | `stable` candidate | Should share contract with set/get. |
| `holon agent acp-model get` | optional `[AGENT_ID]` | none | JSON `AcpModelView` | `experimental` | Reads current ACP model, thinking level, overrides, and choices from agent state. |
| `holon agent acp-model set` | optional `[AGENT_ID]` | `--model <MODEL>`; `--thinking-level <LEVEL>` | JSON `{ "ok": true, "agent_id": ... }` | `experimental` | Stores per-agent ACP model and/or thinking-level override (at least one flag required). |
| `holon agent acp-model clear` | optional `[AGENT_ID]` | `--target <all\|model\|thinking-level>` default `model` | JSON `{ "ok": true, "agent_id": ... }` | `experimental` | Clears the selected per-agent ACP override back to profile or harness default. |
| `holon agent acp-model refresh` | optional `[AGENT_ID]` | none | JSON `{ "ok": true, "agent_id": ..., "profile": ..., "choices": ..., "thinking_choices": ... }` | `experimental` | Probes the configured ACP harness profile in an isolated read-only process to refresh cached choices without activating the agent. |
| `holon agent send` | `<TARGET_AGENT_ID> [MESSAGE]` | `--stdin`; `--from <AGENT_ID>`; `--forward`; `--reply-context-id <ID>`; `--correlation-id <ID>`; `--idempotency-key <KEY>`; `--output auto\|json\|text` | `AgentMessageDeliveryReceipt` JSON or summary text | `experimental` | Mirrors `SendAgentMessage`; preserves caller agent identity and inherited authority without operator escalation. `--from` is required outside agent mode locally; on a nonlocal profile an existing-agent send may omit it for a principal-bound cross-node message, where an explicit `--from` names the sender while the remote principal is still bound separately. |
| `holon agent invoke` | `[MESSAGE]` | `--stdin`; `--from <AGENT_ID>`; `--agent <AGENT_ID>` \| `--new-subagent`; `--reply-timeout-ms <MS>`; `--template <TEMPLATE>`; `--name <NAME>`; `--workspace-mode inherit\|worktree`; `--model <SPEC>`; `--driver native\|acp`; `--acp-profile <PROFILE>`; `--acp-role <ROLE>`; `--acp-model <MODEL>`; `--output auto\|json\|text` | `AgentInvocationReceipt` JSON or summary text; `RemoteMessageReceipt` JSON or summary text for a principal-bound cross-node invoke without `--from` | `experimental` | Mirrors `InvokeAgent`; `--agent` and `--new-subagent` are mutually exclusive. `--from` is required outside agent mode locally; for an existing agent over a nonlocal profile it may be omitted, which runs under the remote profile's authenticated principal and returns a `RemoteMessageReceipt` carrying an `invocation_id` (query it with `holon agent invocation`) instead of a task handle. An agent-to-agent invoke returns a trackable `task_handle.task_id`; `--new-subagent` still requires explicit `--from` on a nonlocal profile. |
| `holon agent invocation` | `<INVOCATION_ID>` | `--wait-ms <MS>` (default `0`); `--output auto\|json\|text` | `RemoteInvocation` JSON or summary text | `experimental` | Queries a cross-node invocation on the same nonlocal profile (`GET /api/control/remote-invocations/:id`); `--wait-ms` polls while the status is `pending`, up to the wait budget, under the authenticated principal. |
| `holon agent enqueue` | `[TEXT]` | `--stdin`; `--agent <AGENT_ID>`; `--priority interject\|next\|normal\|background`; `--output auto\|json\|text` | `EnqueueResult` JSON or summary text | `experimental` | Mirrors `Enqueue`; writes `InternalFollowup` with `for_self_enqueue()` authority cap, active `work_item_id`, and control-plane provenance (not for cross-agent messaging). |
| `holon control` | `<start\|stop\|abort>` | `--agent <AGENT>`; `--json` | pretty JSON lifecycle response | `deprecated` | Use `holon agent start|stop|abort [agent-id]`. |

Deprecated `holon control` compatibility is documented in
[CLI stability policy](./cli-stability-policy.md#deprecated-holon-control).
New automation should use the `holon agent ...` lifecycle commands.

Deprecated `--detail full` on `holon agent status` and `holon agent get`
follows the #5336 deprecation window: the JSON output is unchanged, a
stderr warning points at the replacement queries, and removal happens only in
a release that may break CLI compatibility. See
[Full status deprecation](./full-status-deprecation.md).

### Skills

Skill management is split into library operations and agent enablement:

| Command | Args | Options | Output | Initial stability | Notes |
|---|---|---|---|---:|---|
| `holon skills catalog` | none | none | JSON catalog response | `experimental` | Lists all skills in the local Skill Library. |
| `holon skills refresh` | none | none | JSON catalog response | `experimental` | Refresh runtime catalog by rescanning local skill roots. Does not reconcile with lock file or fetch remote updates. |
| `holon skills add` | `<SOURCE>` | `--remote`; `--skill <SKILL>`; `--copy` | pretty JSON control-plane response | `experimental` | Adds a skill to the local Skill Library. Local paths resolved relative to cwd when directories. |
| `holon skills remove` | `<NAME>` | none | pretty JSON control-plane response | `experimental` | Removes a skill from the local Skill Library. |
| `holon skills check` | `[NAME]` | none | pretty JSON control-plane response | `experimental` | Checks Skill Library consistency against `.skill-lock.json`. |
| `holon skills reconcile` | `[NAME]` | none | pretty JSON control-plane response | `experimental` | Reconciles library entries with lock file. |
| `holon skills list` | none | `--agent <AGENT>` | JSON agent skills response | `experimental` | Lists skills enabled/effective for an agent. |
| `holon skills enable` | `<NAME>` | `--agent <AGENT>`; `--copy` | pretty JSON control-plane response | `experimental` | Enables a locally known skill for an agent. |
| `holon skills disable` | `<NAME>` | `--agent <AGENT>` | pretty JSON control-plane response | `experimental` | Uninstalls an agent-local skill installation. Fails non-zero (`409 skill_not_agent_installed`) for workspace/user-only skills without modifying files; reports remaining effective sources when another scope still provides `<NAME>`. |
| `holon skills install` | `<NAME_OR_PATH>` | `--remote`; `--skill <SKILL>`; `--copy`; `--agent <AGENT>` | pretty JSON control-plane response | `deprecated` | Compatibility alias. Prefer `skills add` for library or `skills enable` for agents. |
| `holon skills uninstall` | `<NAME>` | `--agent <AGENT>` | pretty JSON control-plane response | `deprecated` | Compatibility alias for `skills disable` (agent-local skills only). Prefer `skills remove` for library or `skills disable` for agents. |

### One-shot and solve workflows

| Command | Args | Options | Output | Initial stability | Notes |
|---|---|---|---|---:|---|
| `holon run` | `<TEXT>` | `--authority-class <AUTHORITY_CLASS>` default `operator-instruction`; `--json`; `--agent <AGENT>`; `--create-agent`; `--template <TEMPLATE>`; `--max-turns <N>`; `--no-wait-for-tasks`; `--home <HOME>`; `--workspace-root <PATH>`; `--cwd <PATH>` | human `render_text()` by default; pretty JSON with `--json` | `stable` candidate for command shape; `experimental` for output | Core user entry point. JSON response shape should be locked before stable automation guidance. |
| `holon solve` | `<REF>` | `--repo <REPO>`; `--base <BASE>`; `--goal <GOAL>`; `--role <ROLE>`; `--agent <AGENT>`; `--template <TEMPLATE>`; `--model <MODEL>`; `--max-turns <N>`; `--authority-class <AUTHORITY_CLASS>` default `operator-instruction`; `--json`; `--home <HOME>`; `--workspace <PATH>`; `--workspace-root <PATH>`; `--cwd <PATH>`; `--input <INPUT>`; `--output <OUTPUT>` | human `render_text()` by default; pretty JSON with `--json` | `experimental` | GitHub/task workflow surface. `--workspace` and `--workspace-root` are currently coalesced. |

### Workspace

| Command | Args | Options | Output | Initial stability | Notes |
|---|---|---|---|---:|---|
| `holon workspace list` | none | `--agent <AGENT>` or `--all` | JSON workspace registry view | `stable` candidate | Defaults to the ambient agent; operator mode requires an explicit view. |
| `holon workspace status` | none | `--agent <AGENT>`; `--output auto\|json\|text` | JSON `WorkspaceStateResult` or human text | `experimental` | Mirrors `GetWorkspaceState` over `GET /api/control/agents/{agent_id}/workspace/state`. |
| `holon workspace switch` | none | `--agent <AGENT>`; exactly one of `--workspace-id <ID>` / `--execution-root-id <ID>` / `--path <DIR>`; `--cwd <DIR>`; `--output auto\|json\|text` | JSON `SwitchWorkspaceResult` or human text | `experimental` | Mirrors `SwitchWorkspace` over `POST /api/control/agents/{agent_id}/workspace/switch`. |
| `holon workspace worktree list` | none | `--agent <AGENT>`; `--output auto\|json\|text` | JSON `{agent_id, summary}` or summary text | `experimental` | Reads `GET /api/agents/{agent_id}/worktree-summary`. |
| `holon workspace worktree create` | none | `--agent <AGENT>`; `--workspace-id <ID>`; `--branch <NAME>`; `--base-ref <REF>`; `--label <LABEL>`; `--path <DIR>`; `--no-activate`; `--on-existing reuse\|error`; `--output auto\|json\|text` | JSON `CreateWorktreeResult` or human text | `experimental` | Mirrors `CreateWorktree` over `POST /api/control/agents/{agent_id}/worktrees`; activates by default. |
| `holon workspace worktree remove` | none | `--agent <AGENT>`; exactly one of `--execution-root-id <ID>` / `--path <DIR>`; `--return-to <ID\|PATH>`; `--branch-policy keep\|delete-if-merged`; `--merged-into <REF>`; `--output auto\|json\|text` | JSON `RemoveWorktreeResult` or human text | `experimental` | Mirrors `RemoveWorktree` over `POST /api/control/agents/{agent_id}/worktrees/remove`; protections unchanged. |
| `holon workspace attach` | `<PATH>` | `--agent <AGENT>` | JSON attach response | `stable` candidate | Workspace identity/projection contract is central to runtime stability. |
| `holon workspace repair` | `<PATH>` | none | JSON `WorkspaceRepairResponse` | `experimental` | Repair one existing registration; relative paths use the CLI working directory. Never attaches or switches a workspace. `blocked` includes a diagnostic and exits 1. |
| `holon workspace exit` | none | `--agent <AGENT>`; `--confirm-agent-home-recovery` | JSON exit response | `stable` candidate | Operator confirmation resumes control turns, not pending work for a lost project root. |
| `holon workspace detach` | `<WORKSPACE_ID>` | `--agent <AGENT>` | JSON detach response | `stable` candidate | `WORKSPACE_ID` stability belongs to API/runtime inventory. |
| `holon workspace reconcile` | `<WORKSPACE_ID>` | `--apply` | JSON batch and per-root results | `preview` | Read-only by default. Apply only archives eligible registrations. |

### TUI

| Command | Args | Options | Output | Initial stability | Notes |
|---|---|---|---|---:|---|
| `holon tui` | none | `--no-alt-screen`; `--connect <URL>`; `--token <TOKEN>`; `--token-file <PATH>`; `--token-profile <PROFILE>` | interactive terminal UI | `experimental` | `--connect` requires exactly one token source. TUI is not the primary stable runtime contract. |

### Debug utilities

| Command | Args | Options | Output | Initial stability | Notes |
|---|---|---|---|---:|---|
| `holon debug prompt` | `<TEXT>` | `--agent <AGENT>`; `--authority-class <AUTHORITY_CLASS>` default `operator-instruction` | human prompt dump | `internal` | Debug-only prompt inspection. |
| `holon debug latency` | none | `--agent <AGENT>`; `--limit <LIMIT>` default `10`; `--events-limit <EVENTS_LIMIT>` default `5000` | human latency report | `internal` | Useful diagnostics; prose should not be machine contract. |
| `holon debug scheduler-fixture` | none | `--agent <AGENT>`; required `--output <OUTPUT>` | writes JSON/JSONL fixture files; prints export summary | `internal` | Fixture file shape may be useful for tests but should be documented separately if stabilized. |
| `holon debug scheduler-recovery` | none | `--agent <AGENT>`; `--json`; `--apply`; `--no-backup` (requires `--apply`) | read-only canonical recovery diagnosis; optional typed apply result | `internal` | Default is read-only. It is the only current-binary command permitted to open the immediately preceding scheduler schema without migrating it, so blocked cleanup migrations remain recoverable. `--json` emits `{ "report": ..., "apply": null | { "changed": ..., "backup_path": ..., "backup_policy": ..., "backup_created": ... } }`. `--apply` requires the daemon to be stopped and creates a verified SQLite backup by default. Explicit `--no-backup` skips only that backup; typed source fences, recovery commands, and audit evidence remain required. |

## Environment and config inputs touched by CLI

This is not the full configuration inventory; it lists environment variables
that visibly affect CLI behavior while invoking commands.

| Input | Used by | Current behavior | Initial stability |
|---|---|---|---:|
| `HOLON_HOME` | config/credentials and runtime config loading | Selects Holon home/config/credential paths. | `stable` candidate |
| `HOLON_HTTP_ADDR` | runtime/control-plane commands | Selects local control-plane HTTP address when loading `AppConfig`. | `stable` candidate |
| `PORT` | `serve`, daemon start resolution | Container-platform convention: without explicit CLI/`HOLON_HTTP_ADDR`, listen on `0.0.0.0:$PORT`; outranks profile inheritance. | `experimental` |
| `HOLON_CALLBACK_BASE_URL` | `serve`, runtime config | Sets callback base URL default. | `experimental` |
| `HOLON_SOCKET_PATH` | daemon/serve | Selects local control socket path. | `experimental` |
| `HOLON_WORKSPACE_DIR` | runtime commands | Sets default workspace directory. | `experimental` |
| `HOLON_AGENT_ID` | commands with optional `--agent` / `[AGENT_ID]` | Sets default agent id. | `stable` candidate |
| `HOLON_CONTROL_TOKEN` | `serve`, daemon, control-plane client config | Supplies bearer token/control auth. | `stable` candidate |
| `HOLON_CONTROL_AUTH_MODE` | control-plane config | Parses `auto`, `required`, or `disabled`. | `experimental` |
| `HOLON_MODEL` | `run`, `solve`, provider config | Sets default model; `solve --model` writes this env var for the process. | `stable` candidate |
| Provider API-key env vars | provider-backed commands | Examples include `OPENAI_API_KEY`, `ANTHROPIC_AUTH_TOKEN`, and configured custom env names. | `stable` candidate for documented provider envs |
| `RUST_LOG` and tracing env filter | all commands | Controls tracing output to stderr. | `internal` |

## Output contract gaps

1. **JSON responses now share the normalized stdout path for script-facing
   commands.** The remaining output work is assigning schema owners and
   stability levels to each response shape.
2. **Exit codes now have a baseline process contract.** See
   [CLI exit codes](./cli-exit-codes.md). Command-specific business-state
   promotion to non-zero exits remains intentionally opt-in and must be
   documented per command.
3. **Machine-readable outputs need schema owners.** CLI JSON often mirrors
   control-plane/runtime structs. The API inventory should decide which fields
   are stable, diagnostic, or internal.
4. **Human output is mixed with operational summaries.** `serve`, `run`,
   `solve`, and debug commands should clearly state whether their stdout is
   script-safe.
5. **Deprecated `control` remains reachable.** It should keep compatibility
   until a removal plan is documented.
6. **Help snapshots are manual.** `docs/website/reference/cli.md` says it is
   regenerated from `holon --help`, but there is no checked-in generator or
   snapshot test.

## Tracking issues

The initial Milestone 8 CLI/API stability follow-up work is complete. Phase 2
work remains tracked in the
[CLI/API Stability Contracts](https://github.com/holon-run/holon/milestone/8)
milestone by
[#1444](https://github.com/holon-run/holon/issues/1444):

| Priority | Issue | Scope |
|---:|---|---|
| 1 | [#1437](https://github.com/holon-run/holon/issues/1437) | Refresh API/CLI contract inventories after Milestone 8 completion. |
| 1 | [#1442](https://github.com/holon-run/holon/issues/1442) | Add JSON output schema and golden tests for stable commands. |
| 2 | [#1438](https://github.com/holon-run/holon/issues/1438) | Migrate OpenAPI baseline to `aide` route/type metadata. |
| 2 | [#1439](https://github.com/holon-run/holon/issues/1439) | Tighten OpenAPI DTO schemas for stable read models. |
| 2 | [#1440](https://github.com/holon-run/holon/issues/1440) | Add WorkItem mutation HTTP lifecycle endpoints. |
| 2 | [#1441](https://github.com/holon-run/holon/issues/1441) | Add Timer cancellation lifecycle endpoint. |
| 3 | [#1443](https://github.com/holon-run/holon/issues/1443) | Define stable operator-facing event payload subset. |

## Recommended next contract tests

| Priority | Test | Purpose |
|---:|---|---|
| 1 | Clap command tree/help snapshot with normalized whitespace | Detect accidental command/flag drift. |
| 1 | Parse tests for stable candidate positional args and aliases | Lock high-value CLI shape without over-snapshotting prose. |
| 1 | `--json` smoke tests for `run`/`solve` with a fake provider or fixture | Confirm machine-readable mode remains parseable. |
| 2 | Config command golden JSON for `get`, `set`, `unset`, `schema`, provider remove, credential list/remove | Lock offline scripting surfaces. |
| 2 | Daemon/status/log JSON shape tests | Lock local operations surfaces. |
| 2 | More error behavior tests for missing token and command-specific business states | Extend the baseline exit-code contract where commands promote domain failures to process failures. |
| 3 | Normalize or document raw HTTP-body commands (`task`, `timer`, `agent create/abort`, skills add/remove/enable/disable) | Reduce output contract drift. |

## Follow-up inventory scope

After this CLI inventory is reviewed, continue in this order:

1. CLI JSON output schemas for stable-candidate commands
   ([#1442](https://github.com/holon-run/holon/issues/1442)).
2. Control-plane DTO schemas used by CLI task/work-item/timer commands
   ([#1439](https://github.com/holon-run/holon/issues/1439)).
3. Runtime event payload subset used by tail, transcript, replay, and SSE
   ([#1443](https://github.com/holon-run/holon/issues/1443)).
4. Rust crate public API, if it is intended to be consumed externally.
