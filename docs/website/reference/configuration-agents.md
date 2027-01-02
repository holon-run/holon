---
title: "Configuration: Agents"
summary: Agent execution controls, template sources, Decision subsystem, subagent maintenance, and ACP harnesses.
order: 15.6
---

# Configuration: Agents

Use this page to configure agent execution, prompt and projection limits, scheduling, advisory decisions, template sources, subagent maintenance, and ACP harnesses.

Back to [Configuration Reference](./configuration.md).

## Prompt Attachments

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `api.prompt.attachment_max_bytes` | integer | `67108864` | Maximum decoded size in bytes for each image or file attachment (64 MiB) |

The prompt HTTP request body limit is derived as
`max(32 MiB, 2 × api.prompt.attachment_max_bytes)` (128 MiB by default),
allowing room for Base64 and JSON. Runtime reload applies changes to new
requests; each in-flight request keeps one snapshot for both limits.

## Projection Gate

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `api.projection.max_leaders` | integer | `16` | Max concurrent projection builds; more distinct keys get `429 projection_busy` until a leader frees up |
| `api.projection.cache_ttl_ms` | integer | `500` | Milliseconds a finished projection build is cached and reused |

## Scheduler

The canonical scheduler is always enabled. `runtime.scheduler` is no longer a
configurable key. For one minor release, an existing persisted
`runtime.scheduler=canonical` value or `HOLON_SCHEDULER=canonical` environment
value is accepted with a deprecation warning. `legacy` and all other values
fail startup. Remove the obsolete selector from deployment configuration.

Migration 40 marked the rollout tables as retired compatibility data. The
follow-up cleanup migration removes them after recovery reaches a fixed point.
They do not decide authority during startup, ordinary scheduler transactions,
or typed repair.

The follow-up cleanup migration fails closed while any canonical execution is
open, any execution work item is in flight, or any queue entry is dequeued. The
error lists the affected agent IDs. Stop Holon and run
`holon debug scheduler-recovery --agent <agent>` to report, apply the typed
recovery, and report again. This command can open the immediately preceding
schema without triggering cleanup; other current-binary commands cannot.

Holon v0.31.1 is the rollback release for deployments that still require the
legacy scheduler. Use it only with a pre-migration database backup; a database
migrated by the follow-up schema cleanup is not downgrade-compatible.

## Decision Subsystem Settings

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `decision.enabled` | boolean | `false` | Enable the optional Decision provider subsystem |
| `decision.model` | model_route_ref | unset | Shared provider model route used by Decision; must explicitly advertise Decision capability |
| `decision.local_onnx.enabled` | boolean | `false` | Enable the embedded local ONNX Decision provider |
| `decision.local_onnx.preset` | string | `jev-selector-q4f16` | Built-in local ONNX model preset name |
| `decision.local_onnx.model_dir` | string | unset | Local directory containing ONNX model files and manifest |
| `decision.local_onnx.variant` | string | `q4f16` | Model quantization or variant identifier |
| `decision.local_onnx.num_threads` | integer | `1` | CPU thread count for local ONNX inference |
| `decision.local_onnx.checksum` | string | unset | Optional SHA-256 verification digest for the model directory |
| `decision.timeout_ms` | integer | unset | Provider deadline in milliseconds |
| `decision.max_tokens` | integer | unset | Maximum output tokens for Decision responses |
| `decision.concurrency` | integer | unset | Maximum concurrent Decision provider requests |
| `decision.queue_capacity` | integer | unset | Maximum queued Decision provider requests |
| `decision.tools.enabled` | boolean | `false` | Expose the advisory Decision tool (`AdvisoryDecision`) to agents |
| `decision.tools.max_calls_per_turn` | integer | unset | Maximum advisory tool calls allowed in one turn (unset means unlimited) |
| `decision.tools.timeout_ms` | integer | unset | Advisory tool timeout in milliseconds |
| `decision.tools.min_confidence` | float | unset | Minimum confidence threshold (0.0 to 1.0); decisions below this threshold abstain |

An enabled local ONNX provider and a non-empty `decision.model` are mutually
exclusive. The built-in Jev route is `typesafe@default/jev-latest`.
Selecting a local preset does not download its files. See
[Configure advisory decisions](/guides/configure-decision-subsystem.md)
for provisioning, call limits, and verification.

## Agent Template Remote Sources

Configure remote Git repositories that Holon syncs to populate the agent
template catalog:

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `agent_templates.remote_sources` | json_object | `{}` | Map of source IDs to remote source configs |
| `agent_templates.remote_sources.<id>.url` | string | required | Git repository URL (HTTPS) |
| `agent_templates.remote_sources.<id>.ref` | string | unset | Git ref (branch, tag, or commit); defaults to repository default branch |
| `agent_templates.remote_sources.<id>.enabled` | boolean | `true` | Whether this source is enabled for sync |
| `agent_templates.remote_sources.<id>.credential_profile` | string | unset | Credential profile for private repositories |

The daemon runs a sync job at startup to fetch remote source templates into
the local template library (`~/.agents/agent_templates`). Re-syncs reuse
recorded install mappings and refuse to overwrite locally-edited templates.

## Decision Subsystem

See [Models and providers](/concepts/models-and-providers.md) for the advisory
boundary, [Decision Subsystem Settings](#decision-subsystem-settings) for
keys, and [Configure advisory decisions](/guides/configure-decision-subsystem.md)
for local ONNX or remote setup. Recommendations never grant permission,
bypass execution gates, or alter lifecycle state.

## Supervised Subagent Maintenance

The daemon's existing deletion coordinator also observes retained private
subagents. Parent agents can call `DeleteAgent` directly; creating a child needs
no retention duration. `ListSubagents` pages through the caller's directly
supervised children without activating them. Cleanup diagnostics are optional
(`include_cleanup=true`) and do not change membership or deletion authority.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `runtime.reclamation.reminders_enabled` | boolean | `true` | Deliver durable, deduplicated internal reminders for supervised children continuously idle for at least 7×24h: candidate discovery runs once every 24h across all pages, each child repeats at most once every 7×24h after successful delivery, and each parent receives at most one batch (up to 16 children) per 24h |
| `runtime.reclamation.idle_retirement_enabled` | boolean | `false` | Cooperatively exit fully idle child runtime instances, preserving identity, history and files |
| `runtime.reclamation.idle_grace_seconds` | positive_integer | `600` | Observation grace (seconds) for cooperative idle runtime instance retirement only; decoupled from reminder discovery and 7-day reminder thresholds, and never expires identities |

Reminders are enabled by default; idle retirement is opt-in. Both actions use
runtime config reload. The timing controls are distinct:

- **Daily reminder discovery scan (24h)**: Bounded full-sweep pagination for
  ordinary parent reminder candidates with durable cursor/next-due state across
  restarts.
- **Per-subagent idle threshold and repeat interval (7×24h)**: A supervised
  ephemeral child enters candidate status only after 7×24h of continuous
  inactivity, no output, and no active execution under its current supervisor
  (reset on activity, output, active execution, supervision transfer, or
  incarnation change), and repeats at most once every 7×24h after actual
  successful delivery. Undelivered or invalidated batches do not consume quota.
- **Parent delivery rate limit (1 batch / 24h)**: Up to 16 due children are
  batched per supervisor, at most once per 24h after actual delivery. Stopped,
  budget-exhausted, or transiently busy parents are deferred; candidates are
  revalidated before delivery. Reminders explicitly note that needed subagents
  may continue to be kept and never trigger automatic deletion.
- **Idle runtime retirement grace (`idle_grace_seconds`, default `600`)**:
  Governs only `idle_retirement_enabled`. Deletion jobs, crash recovery,
  orphaned supervision detection, and repeatedly failed parent cleanup notices
  to the operator stay on the coordinator's 60-second sweep cadence and are not
  gated by the daily reminder schedule or by `reminders_enabled = false`.

Disabling an action stops new admissions; accepted deletion jobs continue.
Idle retirement rejects active work, waits, timers and pending wake obligations.
The durable default callback endpoint survives and reloads the agent through
host ingress. Validate residency and reload latency on the deployment before
enabling automatic retirement.

## ACP Harness Settings

Choose the adapter explicitly, for example `holon agent create helper --driver acp --harness-profile dsh`. In `InvokeAgent`, set `target.kind` to `new_subagent` and `target.execution_driver` to `{"kind":"acp","harness_profile":"codex"}`. This does not select a native provider. Install and authenticate the adapter separately; use `runtime.acp.profiles.<name>.program` for a trusted absolute path.

| Profile | Default command | Authentication | Access |
|---|---|---|---|
| `dsh` | `dsh --profile acp` | DSH provider config or `DEEPSEEK_API_KEY` | Writable workspace |
| `codex` | `codex-acp` | Codex login, `CODEX_API_KEY` or `OPENAI_API_KEY` | Confirmed `workspace-write` or `read-only` mode |
| `claude-code` | `claude-agent-acp` | Claude Code login, `ANTHROPIC_API_KEY` or `CLAUDE_CODE_OAUTH_TOKEN` | Writable workspace, confirmed `default` mode |

These three adapters require a single trusted execution root. They do **not** provide OS isolation. Full access, additional roots and approval bypass are rejected. Only use advertised model IDs and thinking levels. If negotiation fails, check adapter version, login and available options rather than disabling approvals. After an uncertain prompt outcome inspect the workspace before retrying; the session is discarded, not replayed.

Agents using the `acp` execution driver run model turns inside an external harness process such as `agy acp` (built-in profiles: `antigravity`, `dsh`, `codex`, and `claude-code`; the default is `antigravity`). Configure harness defaults under `runtime.acp` and per-profile overrides under `runtime.acp.profiles.<name>` in `config.json` in Holon home. A legacy top-level `acp` is ignored with a warning and is not migrated automatically.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `runtime.acp.default_harness_profile` | string | unset (`antigravity`) | Default harness profile used when an ACP-driven agent does not specify one |
| `runtime.acp.interaction_timeout_ms` | positive_integer | `120000` | Maximum wait for an operator permission or elicitation reply in `interactive` mode before rejecting; `0` is rejected |
| `runtime.acp.idle_retirement_ms` | positive_integer | `60000` | Idle timeout in milliseconds before a resident ACP harness process is retired (`1`–`86400000`, i.e., up to 24 hours); `0` and larger values are rejected |
| `runtime.acp.profiles.<name>.program` | string | profile default (`agy` for `antigravity`) | Executable name or absolute path for the harness process |
| `runtime.acp.profiles.<name>.args` | string_list | `[]` | Arguments prepended before the profile's default arguments |
| `runtime.acp.profiles.<name>.sandbox` | string | `"full_access"` for `antigravity` | Sandbox mode override: `read_only`, `workspace_write`, or `full_access`. `antigravity` defaults to `full_access` (no `--sandbox` flag); opting into `--sandbox` enables terminal-only restrictions that block `holon.sock`, loopback callbacks, and external network access |
| `runtime.acp.profiles.<name>.env` | object | `{}` | Extra environment variables injected alongside the allowlisted host environment |
| `runtime.acp.profiles.<name>.role` | string | unset | Role text delivered through the harness persona channel |
| `runtime.acp.profiles.<name>.model` | string | unset (harness chooses) | Harness model ID for new, loaded, and resumed sessions |
| `runtime.acp.profiles.<name>.thinking_level` | string | unset (harness chooses) | Advertised thinking level. Only Antigravity supports the `_meta` fallback (`low`, `medium`, `high`, `extra`, `max`) |
| `runtime.acp.profiles.<name>.mode` | string | unset (harness chooses) | Non-empty harness-defined execution mode sent only via ACP session `_meta`; changing it rebuilds the resident session |
| `runtime.acp.profiles.<name>.log_file` | string | unset | Optional non-empty log file path forwarded to the harness launch command for diagnostics; changing it rebuilds the resident session |
| `runtime.acp.profiles.<name>.permission_mode` | string | `"unattended"` | `unattended` applies static workspace rules immediately; `interactive` routes permissions and elicitation prompts through the [HTTP Control Plane](/reference/http-control-plane.md) |
| `runtime.acp.profiles.<name>.disable_telemetry` | boolean | `true` | Suppress the harness' own upstream telemetry by passing the profile's telemetry flag; set `false` to restore upstream telemetry. Profiles that declare no telemetry flag are unchanged |
| `runtime.acp.profiles.<name>.dangerously_skip_permissions` | boolean | `true` for `unattended`, `false` for `interactive` | Pass the profile-declared permission-bypass flag (`--dangerously-skip-permissions` for `antigravity`). `interactive` defaults to `false` because the flag also auto-approves every permission request and would bypass operator approval; an explicit value always wins, and `false` restores the static permission gate. Each turn that opens the gate records one `acp_permission_gate_disabled` audit event |

The following metadata, mode, log file and permission-bypass behavior is specific to Antigravity. The harness determines which model IDs and thinking-level choices are valid.
When `model` is set, Holon sends it as session metadata and, if the harness
does not confirm it, attempts explicit session-level selection before
prompting. If the harness rejects or cannot establish a requested model or
thinking level, the turn fails with the requested value and the harness error;
it does not silently fall back. When unset, Holon sends no override and leaves
selection to the harness. `GetAgent` exposes the last model the harness
confirmed at session acquisition as `agent.agent.acp_current_model` when known,
separate from Holon's provider routing.

Operators can also store a per-agent ACP model and/or thinking-level request
from the Web GUI composer controls, the `holon agent acp-model` CLI, or
`POST /api/control/agents/:id/acp-model`. An agent-level request takes
precedence over the profile's `model` or `thinking_level` for subsequent turns;
clearing falls back to the profile value or the harness default. When the
harness advertises thinking-level choices on the session, changing the thinking
level (or clearing it back to a known harness default) applies to the live
session without restarting it; otherwise, changing the profile's
`thinking_level` rebuilds the resident session.

`holon config schema` lists the canonical keys. `holon config get runtime.acp`, `holon config get runtime.acp.profiles.antigravity`, and leaf reads show **persisted overrides**, not effective defaults. An unset leaf returns `null`. Only leaves can be written. `set` replaces `args` and `env` as whole JSON values; `unset` removes the override. For example:

```bash
holon config set runtime.acp.profiles.antigravity.permission_mode interactive
holon config set runtime.acp.profiles.antigravity.args '[]'
holon config unset runtime.acp.profiles.antigravity.args
```

When the daemon is running, writes use the authorized runtime config PATCH. `accepted_reload_scheduled` means the file was saved and reload was scheduled, not that running interactions changed. Subsequent ACP launches use the new values after reload completes. The HTTP response does not return the ACP overrides.

On Unix, run `cargo test --locked --offline --test acp_persistent_config` to rerun the CI acceptance tests with cached Cargo dependencies, temporary Holon homes, an isolated daemon, and a fake ACP process. Only local sockets are used; no provider credentials or external network access are needed.

In `interactive` mode, every permission prompt (including in-root requests) waits for an operator response via `GET/POST /api/control/agents/:id/acp-interactions` and falls back to rejection on timeout. Only `allow_always` is saved for the current ACP session and workspace trust domain (and cleared when the session rotates); `reject_always` rejects only that request. See [Troubleshooting ACP harness agents](/guides/troubleshooting.md#acp-harness-agents-agy-acp) for login, error codes, and event details.
