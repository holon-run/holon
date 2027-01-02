---
title: "CLI: Agents"
summary: CLI commands and key flags for creating, discovering, running, observing, messaging, and managing Holon agents.
order: 10.1
---

# CLI: Agents

CLI commands and key flags for creating, discovering, running, observing, messaging, and managing Holon agents.

See the [CLI reference](./cli.md) for the command tree.

## Quick one-shot

```bash
holon run "Explain Rust ownership"
holon run --json "List files"                          # JSON output
holon run --authority-class external-evidence "User query"  # set authority class
```

## Create and use an agent

```bash
holon agent create reviewer --template code-reviewer
holon agent create reviewer-acp --driver acp --harness-profile antigravity --acp-model <MODEL>
holon agent repair reviewer
holon run --agent reviewer "Review src/runtime/turn.rs"
```

## Template catalog

```bash
holon template catalog
holon template show user_global:code-reviewer
```

`holon template catalog` returns the same read-only catalog as
`GET /templates/catalog`: user-global library entries plus synced remote
sources, with the hidden builtin `holon-default` excluded. `holon template
show <catalog_id>` returns one entry's detail from
`GET /templates/catalog/{catalog_id}`. Both commands only read; they do not
sync, install, remove, or create agents.

## Agent discovery: relation filters and lineage tree

Holon exposes two complementary Agent query commands aligned with the canonical lineage and supervision axes:

```bash
# Default hot roster (all independent agents + currently hot supervised children)
holon agent list

# Include still-alive non-hot visible entries (excludes deleted/retired)
holon agent list --all

# Direct canonical lineage children (same source as `agent tree`; never returns supervision-only children)
holon agent list --parent reviewer
holon agent list --parent self --all

# Direct supervision children (non-recursive; always includes alive idle/non-hot supervised children)
holon agent list --supervisor reviewer
holon agent list --supervisor self --output text

# Canonical operator lineage tree across all active agents (operator mode only)
holon agent tree
holon agent tree --output text
```

- `holon agent list [--parent <AGENT_ID>] [--supervisor <AGENT_ID>] [--all] [--output auto|json|text]` queries `GET /api/agents/list` using explicit `lineage_parent`, `supervisor_id`, and `all` query parameters:
  - `--parent <AGENT_ID>` (`self` in agent mode) matches **canonical lineage parent only** (`lineage_parent`), keeping the same lineage source as `holon agent tree` and never returning supervision-only children.
  - `--supervisor <AGENT_ID>` (`self` in agent mode) matches **direct supervision children only** (`supervisor_id`), is non-recursive (even for root agents), and includes alive non-hot/idle supervised children instead of dropping them via hot-roster filtering.
  - `--all` includes still-alive visible entries outside the default hot roster within the caller's existing read authorization; deleted/retired identities are never returned.
  - Both human (`--output text` or interactive TTY) and JSON (`--json`, `--output json`, or non-TTY default) outputs use the same relationship fields (`attachment`, `lineage_parent`, `supervisor`, `folded_subagents`) and total count.
- `holon agent tree [--output auto|json|text]` reads `GET /api/control/agents/tree` and returns the canonical recursive `AgentTreeProjection` (`{ "roots": [...] }`) in JSON mode or an indented tree in text mode. It is restricted to operator mode and explicitly rejected in agent mode.
- Observer clients that need the folded-drawer roster pagination projection keep using `GET /api/agents/{agent_id}/subagents` (`filter=folded|active|all`); there is no standalone `holon agent subagents` CLI command.

## Agent lifecycle

```bash
holon agent start reviewer
holon agent stop reviewer
holon agent abort reviewer
holon agent delete reviewer --yes
```

> **Deprecated:** The `holon control` command has been replaced by
> `holon agent start`, `holon agent stop`, and `holon agent abort`.
> The old `control` command is kept for backward compatibility only; see
> [CLI stability policy](./cli-stability-policy.md#deprecated-holon-control)
> for the compatibility and removal criteria.

`holon agent delete` permanently removes an agent and its associated data.
Pass `--dry-run` for a read-only preview without writing, fencing, or waking
the target (safe cleanup preflight by default, force-delete impact preview with
`--force`, or policy-migration preflight with `--resolve migrate-handoff-policy`;
cannot be combined with `--wait` or `--timeout`).
Pass `--cascade-supervised-children` (legacy alias `--cascade-private-children`)
to also remove attached supervised child agents (`Active` or `CleanupRequired`
supervision with `SupervisionAttached` lifecycle; independent agents are never
cascaded even if they retain lineage),
`--archive` to export private history and AgentHome before cleanup, and `--wait`
to block until the deletion job completes. It requires `--yes` in
non-interactive mode (unnecessary with `--dry-run`).

Pass `--force` to explicitly force-delete any non-default agent through
control-plane admission; the configured default agent and default-kind targets
remain forbidden. Before aborting any live turn, the runtime validates target
eligibility, cascade requirements, existing-job policy conflicts, confirmation
scope, and non-abortable live blockers, so a rejected request never stops work.
Force delete cancels unexpired sleep, timers, queued wakes or inputs, and open
waits, archives user deliverables by default (`--no-archive` opts out; cannot
combine with `--archive`), and writes a durable
`agent_force_delete_requested` audit record queryable via
`holon agent deletions --deletion-id <JOB>`. Preview first with
`holon agent delete <AGENT_ID> --force --dry-run` to inspect impact and obtain
a scope-bound `confirmation_token`, then execute with
`--force --expected-incarnation <N> --yes --reason <REASON>` and optional
`--confirmation-token <TOKEN>` (interactive runs preview and bind confirmation
automatically; widened descendants or pending impact invalidate the token and
require a fresh preview). Non-interactive `--force --yes` requires
`--expected-incarnation <N>`.

If a force-delete job reaches its logical terminal state while physical cleanup
cannot be proven (for example, retained residue or a blocked phase), it parks in
`quarantined` rather than being rescheduled automatically. Unlike
`needs_attention` (a stopped deletion waiting on an operator ownership or
cleanup decision before continuing), a `quarantined` job is logically terminal:
the identity is no longer admitted and is hidden from the normal roster, while
blocker evidence stays durable for operator recovery. For stopped or stuck
deletion jobs (`needs_attention`, `quarantined`, `retryable_failed`) or
orphaned `Deleting`/`Deleted` state, `--force` takes over the existing job in
place on its original `deletion_id` and records a `force_delete_takeover` audit
entry. It still rejects an in-flight job with a different policy, a stopped
archive-enabled `Archive` job, and `--no-archive` against an archive-enabled
job. Conflicting workspace-root registrations are isolated as retained
resources, and an AgentHome containing linked Git checkouts is retained rather
than deleted; if that retained directory still exists when the released ID is
recreated, the runtime moves it into the agent quarantine directory before
bootstrapping the new incarnation.

If a deletion job stops in `needs_attention` or `quarantined`, resolve it
explicitly with `--resolve <DECISION>`:

- `abandon`: gives up on the stopped deletion and returns the identity to
  `Active`. This works only **before** the irreversible cleanup boundary. Once
  cleanup has passed `index` (entering `home` or `finalize`), or once the
  runtime has observed the private-history purge proof while the job is still
  in `index`, the runtime rejects `abandon` with `409 Conflict`
  (`irreversible_cleanup_started`), and the identity can never return to
  `Active`. Past that boundary, check `required_input`: for
  `retry_quarantined`, run `--resolve retry-quarantined`; for
  `repair_reconcile`, run `holon agent deletion-repair`.
- `quarantine-worktree` (requires `--execution-root-id <ID>`): preserves files
  and branches and resolves an exact blocked registration on legacy jobs or
  completed-deletion residue.
- `resume-workspace` (requires `--expected-incarnation <N>`, `--deletion-id <JOB>`,
  and `--execution-root-id <ID>`): retains an unowned registration and resumes
  one verified Workspace stop after confirming absence on disk and in Git.
- `retain-conflicting-root` (requires `--expected-incarnation <N>`,
  `--deletion-id <JOB>`, and `--execution-root-id <ID>`): isolates a
  conflicting root registration as a retained resource untouched without
  mutating Git or disk and releases only proven stopped-target references so
  the original job can continue.
- `reverify-workspace` (requires `--expected-incarnation <N>` and
  `--deletion-id <JOB>`): re-verifies a stopped Workspace occupancy conflict or
  legacy occupancy timestamp false-positive on the original job against current
  evidence without skipping phases or resetting the retry budget.
- `migrate-handoff-policy` (requires `--expected-incarnation <N>` and
  `--deletion-id <JOB>`): migrates a paused pre-handoff Workspace deletion job
  from an identifiable handoff policy version to a newer version without
  skipping Workspace (`--from-policy-version`, default `1`;
  `--target-policy-version`, default `2`). Run the read-only preflight first
  with `--resolve migrate-handoff-policy --expected-incarnation <N> --deletion-id <JOB> --dry-run`
  to obtain an evidence-bound `confirmation_token`, then submit the migration
  with `--reason <REASON> --confirmation-token <TOKEN>`.
- `retry-archive` (requires `--expected-incarnation <N>` and
  `--deletion-id <JOB>`): retries a failed archive phase on the original job
  without changing its archive destination.
- `retry-quarantined` (requires `--expected-incarnation <N>` and
  `--deletion-id <JOB>`): explicitly retries a force-delete job parked in
  `quarantined`.

For new jobs, acceptance is not completion. `--wait` waits for identity deletion,
not Git. Once the identity is deleted the name is reusable. The runtime checks
each external worktree once, keeps branches, and retains unsafe trees. A retained
tree becoming clean does not schedule another attempt. The original parent can
see counts on its authorized receipt, not root details.

Authenticated operators can list stopped `needs_attention` jobs (the default) or
`quarantined` force-delete jobs (`--status quarantined`; only `needs-attention`
and `quarantined` are accepted), read one durable deletion record (including
force-delete audit and policy-migration metadata) with `--deletion-id <JOB>`,
list unresolved resources, inspect a specific deletion even after name reuse, or
request a retry of one eligible root:

```bash
holon agent deletions --json
holon agent deletions --status quarantined --json
holon agent deletions --deletion-id <JOB> --json
holon agent deletions --resources --json
holon agent deletions --resources --include-incomplete --json
holon agent deletions --resources --execution-root-id <ROOT> --json
holon agent deletions --resources --deletion-id <JOB> --incarnation <N>
holon agent deletions --resources --deletion-id <JOB> --incarnation <N> --retry-root <ROOT> --expected-version <VERSION>
```

Default `--resources` queries list only unresolved resources after identity
completion. Pass `--resources --include-incomplete` to include handed-off
resources whose identity deletion has not yet completed; this view is strictly
read-only, and resource disposal or retries remain forbidden until identity
completion. Pass `--resources --execution-root-id <ROOT>` to filter the view
to one exact execution root. Check `reason`, `retryable` and `next_step` first.
Retry acceptance does not guarantee removal. There is no force option; an
outdated version is rejected. Task-retained trees remain the task's
responsibility.

For legacy jobs, to **continue** a Workspace ownership stop, or resolve residue of a completed
deletion, inspect `holon workspace reconcile <WORKSPACE_ID>` and run
`holon agent delete <AGENT_ID> --resolve quarantine-worktree --execution-root-id <ID>`.
This operator decision preserves files and branches. It tombstones an unowned
registration or a checkout mismatch; for a matching checkout with only an orphan
occupancy, it releases the occupancy and leaves normal removal checks in place.
The `agent_deletion_worktree_resolved` audit event records the operator, job,
root, time, reason and any checkout difference. Repeat for separate blockers.
Quarantine requires a durable relation: registration by the agent, authorization
or a matching occupancy acquired during this incarnation, no earlier than
registration and no later than deletion, still held or released during deletion.

If the sole remaining linked worktree was selected by a **released occupancy
predating registration**, use deletion status to identify the stopped job:
`holon agent delete <AGENT_ID> --resolve resume-workspace --expected-incarnation <N> --deletion-id <JOB> --execution-root-id <ID>`.
This operator decision retains the unowned registration. It requires a settled
Workspace ownership stop, no live references or removal intent, and absence
both on disk and in a fresh Git inventory. On conflict, check the exact IDs,
occupancy times, registered path and `git worktree list --porcelain` read-only.
Replaying the same decision returns its receipt; changed evidence before
consumption parks the job again. Check deletion status for completion.
If `workspace_resume.invalidated_at` is set, the decision is no longer valid.
Replaying it cannot resume this job. Before the irreversible cleanup boundary,
use `--resolve abandon` to return the stopped identity to `Active` before
considering a new deletion; past that boundary, inspect with
`holon agent deletion-repair <AGENT_ID>` instead.

`holon agent deletion-repair <AGENT_ID>` inspects or repairs historical
deletion limbo, such as an identity left `Active` after the irreversible
cleanup boundary or a stopped deletion job eligible for repair. Without
`--apply`, the command performs a read-only inspection and prints a diagnostic
snapshot with the evidence fields and, when repair is safe, a confirmation
token:

```bash
# 1. Read-only inspection (prints the current evidence and confirmation token)
holon agent deletion-repair <AGENT_ID>

# 2. Apply using the exact evidence from the inspection
holon agent deletion-repair <AGENT_ID> --apply \
  --expected-incarnation <N> \
  --deletion-id <JOB> \
  --observed-phase <PHASE> \
  --identity-revision <N> \
  --job-revision <N> \
  --evidence-revision <N> \
  --evidence-hash <HASH> \
  --confirmation-token <TOKEN>
```

`--all-stopped` inspects every stopped deletion job (`needs_attention` and
`quarantined`) instead of one agent. An optional `--reason-filter <SUBSTR>`
limits the set with a case-insensitive substring match over the job's last
error, phase, or required input. Dry-run output classifies eligible, blocked,
and drifted entries and prints a snapshot-bound
`batch_deletion_repair:<count>:<sha256>` token:

```bash
holon agent deletion-repair --all-stopped --reason-filter repair_reconcile
holon agent deletion-repair --all-stopped --apply \
  --reason-filter repair_reconcile \
  --confirmation-token batch_deletion_repair:<count>:<sha256>
```

Applying a batch requires the token from a matching snapshot and the same
`--reason-filter` value used for the dry run, because the filter is part of the
token; each eligible repair runs in its own short transaction. A stale snapshot
fails closed; blocked entries are reported without being applied.
`--all-stopped` cannot be combined with an agent ID or single-agent evidence
fields.

`--observed-phase` accepts `fence`, `quiesce`, `ingress`, `scheduler`,
`workspace`, `archive`, `index`, `home`, or `finalize`. Applying a repair sets
the identity to `Deleting` and returns the deletion job to `pending` at its
current phase without moving the phase backward. Repair never restores
`Active` or bypasses Workspace handoff. It fails closed when evidence has
changed (`stale_repair_evidence`) or blockers remain
(`deletion_repair_blocked`), such as an active runtime, an unsettled Workspace
handoff, residual tasks, or queued entries. Repeating `--apply` with the same
evidence and token is idempotent (`idempotent: true`) while runtime presence
is unchanged.

Pass `--expected-incarnation <N>` to select the shared generation-fenced safe
cleanup path. It uses the same entry point, durable deletion job, and
idempotency behavior as the `DeleteAgent` tool. If the target's current
incarnation does not match `N` (for example, when the agent was deleted and
recreated with a new incarnation), the delete is rejected instead of removing
the newer incarnation. Without `--force`, `--expected-incarnation` cannot be combined with
`--cascade-supervised-children` or `--archive`; the CLI rejects the combination
before sending any control-plane request. The shared path accepts only
parent-supervised child agents, so passing `--expected-incarnation` for an
independent agent or any other ineligible agent fails with
`agent_delete_forbidden` ("safe cleanup only applies to parent-supervised
child agents"). When all three flags are omitted, the CLI detects
parent-supervised child agents automatically and routes them through the shared
path with their current incarnation; other agents keep the operator delete path.
Shared-admission failures are returned as errors and never fall back silently to
the operator delete path.

`holon agent repair <AGENT_ID>` retries incomplete post-create template,
runtime, workspace, model, and initial-message steps. It does not recreate the
Agent or overwrite conflicting user-managed state.

`holon agent rename [AGENT_ID] --name <NAME>` updates the display name of an
active Agent, including a subagent, and echoes the updated details. In an
Agent shell, omit `AGENT_ID` or pass `self` to rename the current Agent.
Outside an Agent shell, pass the target ID. Display names can repeat and
may contain `/`, `\`, or `:`; renaming never changes the Agent ID.

`holon agent promote <AGENT_ID> [--name <NAME>]` atomically promotes a
supervised subagent in place to an independent persistent Agent (`SelfOwned +
Persistent + Independent`) while closing its active supervision edge and
removing the former supervisor's cleanup responsibility and derived
supervision-parent send grant. It preserves the original `agent_id`,
`incarnation`, creation lineage, `AgentHome`, conversation history, memory,
WorkItems, workspace bindings, capability policy (without expanding tool
permissions), and any subagents supervised by the target.

```bash
# Keep the current display name
holon agent promote subagent_abc123

# Update only the display name while keeping agent_id and incarnation unchanged
holon agent promote subagent_abc123 --name "Release Reviewer"

# If the target is executing, has an in-flight invocation, or has an unsettled
# task result, the command rejects with `agent_promote_blocked` and names the
# blocker without cancelling work, settling results, or queueing auto-promotion.
# Wait for the blocker to clear, then retry explicitly:
holon agent status subagent_abc123
holon agent promote subagent_abc123 --name "Release Reviewer"
```

Omitting `--name` keeps the existing display name. Retrying the same completed
promotion returns `already_promoted: true` with no side effects (it will not
re-close supervision or overwrite a subsequent rename). Promoting an ordinary
independent Agent or a recreated/mismatched identity is rejected with
`agent_promote_forbidden`. Like other control commands, `<AGENT_ID>` is
explicit and any declared caller context (`HOLON_CALLER_AGENT_ID`) is recorded
for tracing only—it never grants or restricts authorization, and malformed
caller declarations fail closed.

## Agent messaging, invocation, and internal enqueue

```bash
holon agent send reviewer "Please check PR #42" --from coordinator
holon agent invoke --agent reviewer "Audit the latest diff" --from coordinator --reply-timeout-ms 60000
holon agent invoke --new-subagent "Run targeted tests" --from coordinator --driver acp --workspace-mode worktree
holon agent enqueue "Verify follow-up checks" --priority next
```

- `holon agent send <TARGET_AGENT_ID> [<MESSAGE>] [--stdin] [--from <AGENT_ID>] [--forward] [--reply-context-id <ID>] [--correlation-id <ID>] [--idempotency-key <KEY>] [--output auto|json|text]` sends a direct agent-to-agent message via `POST /api/control/agents/{agent_id}/send-message` (matching `SendAgentMessage`), preserving the caller agent identity and inherited authority class instead of submitting an operator prompt.
- `holon agent invoke` calls `POST /api/control/agents/{agent_id}/invoke` (matching `InvokeAgent`) with either `--agent <TARGET_AGENT_ID>` (`[--reply-timeout-ms <MS>]`) or `--new-subagent` (`[--template <ID>] [--name <NAME>] [--workspace-mode inherit|worktree] [--model <SPEC>] [--driver native|acp] [--acp-profile <PROFILE>] [--acp-role <ROLE>] [--acp-model <MODEL>]`), returning an `AgentInvocationReceipt` whose `task_handle.task_id` can be observed with `holon task status`.
- `holon agent enqueue [<TEXT>] [--stdin] [--agent <AGENT_ID>] [--priority interject|next|normal|background] [--output auto|json|text]` calls `POST /api/control/agents/{agent_id}/enqueue` (matching `Enqueue`) to enqueue an `InternalFollowup` continuation subject to the `for_self_enqueue()` authority cap and control-plane provenance tracking. Use `holon agent enqueue` only for internal follow-up continuations (omit `--agent` in agent mode to target self); use `SendAgentMessage` / `holon agent send` for cross-agent messaging.
- In agent mode (including ACP subagents without `HOLON_CALLER_SOURCE_*`), `holon agent send` / `holon agent invoke` default `--from` to `HOLON_CALLER_AGENT_ID` and `holon agent enqueue` defaults `--agent` to `HOLON_CALLER_AGENT_ID`. Outside agent mode, `holon agent send` and `holon agent invoke` **require** explicit `--from <AGENT_ID>` (exiting `2` rather than falling back to the configured default agent; use `holon prompt [--agent <target>]` for human operator instructions); over a non-local profile, targeting an existing agent as the authenticated principal does not require `--from`. `holon agent enqueue` keeps the configured default-agent fallback when `--agent` is omitted. All three commands fail closed on malformed `HOLON_CALLER_*` contexts and never allow privilege escalation via flags or headers.
- Over a nonlocal `--profile`, `holon agent send <TARGET> <TEXT>` and `holon agent invoke --agent <TARGET> <TEXT>` without `--from` run as the authenticated operator principal and return a delivery receipt or a pollable `invocation_id`; query it with `holon agent invocation <INVOCATION_ID> [--wait-ms <MS>]`. Local caller declarations are trace metadata only, and explicit `--from` keeps the agent-to-agent path.

```bash
holon inbox webhook --agent reviewer list
holon inbox webhook --agent reviewer url --name default
holon inbox webhook --agent reviewer rotate --name default
holon inbox webhook --agent reviewer revoke --name default
```

Use `holon inbox webhook` (`list`, `url`, `rotate`, `revoke`) to inspect,
provision, rotate, or revoke Event Inbox webhook URLs (pass `--agent <ID>`
before the subcommand, or omit it in agent mode to target the calling agent;
`--name` defaults to `default`). The legacy `holon agent trigger`
(`status`/`url`/`rotate`/`revoke`) and `holon agent reset-callback` commands
remain deprecated compatibility aliases.

## Agent output observation

`holon tail --agent <id> --limit 20` retains the default JSON brief snapshot.
Opt in to persisted assistant text progress and bounded observation:

```bash
holon tail --agent child --include-progress
holon tail --agent child --include-progress --follow --timeout-ms 5000 \
  --max-events 100 --max-bytes 65536
holon tail --agent child --include-progress --follow --cursor '<checkpoint>'
```

Opt-in output is NDJSON: progress/brief/turn-status records followed by an `end`
receipt with cursor, stop reason, record count and timestamped runtime status.
Follow has a whole-operation deadline (default 5 s, maximum 30 s), record budget
(default 100, maximum 1000, excluding the final receipt), and serialized byte
budget (default 64 KiB, maximum 1 MiB, including the receipt). `--follow` alone
follows briefs; `--cursor` resumes after a conversation stream checkpoint without
replaying the initial text snapshot. Reset/gap requires a fresh snapshot.

`holon tail` accepts the top-level global `--json` flag before or after the
subcommand. The brief snapshot is a JSON array and opt-in observation is NDJSON
with or without it; nothing is wrapped in an extra envelope. When the `end`
receipt reports `stop_reason: reset_required`, the process exits with code `1`,
so a reset is detectable from the receipt or from the exit status alone.

Reads select output types, not tasks: one agent's tasks may be mixed. They do not
expose raw transcript, reasoning or tool trace, but are not an isolation or
redaction guarantee. Reads never prompt/wake/stop the observed agent or consume
task results. EOF or an `end` receipt does not mean a task completed. Use
`holon task status <TASK_ID>` (`TaskStatus` for models) for lifecycle and
`WaitFor(wake=task_result, resource=<task_id>, delivery=...)` for result re-entry.
The runtime must advertise `agents.conversation-read.v1` for opt-in observation;
the existing default brief snapshot remains available without it.

## `holon run` options

| Option | Description |
|--------|-------------|
| `--agent <AGENT>` | Target a specific agent |
| `--create-agent` | Create agent if not exists |
| `--template <TEMPLATE>` | Agent template for new agents |
| `--authority-class <CLASS>` | Authority class: `operator-instruction`, `runtime-instruction`, `integration-signal`, `external-evidence` (alias: `--trust`) |
| `--json` | Machine-readable JSON output |
| `--max-turns <N>` | Limit agent turns |
| `--no-wait-for-tasks` | Don't block on background tasks |
| `--workspace-root <PATH>` | Workspace root directory |
| `--cwd <PATH>` | Working directory |
| `--home <PATH>` | Holon home directory |

## `holon agent create` options

| Option | Description |
|--------|-------------|
| `--template <TEMPLATE>` | Built-in or path template |
| `--driver <native\|acp>` | Execution driver override for the template's `[execution]` section (default: `native`) |
| `--harness-profile <PROFILE>` | ACP harness profile (requires `--driver acp`) |
| `--acp-role <ROLE>` | Role text for the ACP harness (requires `--driver acp`) |
| `--acp-model <MODEL>` | Model for the ACP harness (requires `--driver acp`; saved as a per-agent ACP model request) |

When `holon agent create` runs without an explicit initial message, the CLI
derives a one-time response-language hint from the caller's locale
(`LC_ALL`, then `LC_MESSAGES`, then `LANG`) so the new agent's first default
bootstrap reply matches the terminal language. The hint only shapes that first
reply; it is not persisted as an agent preference, and an unmapped or missing
locale simply omits it.

## `holon solve` options

| Flag | Type | Default | Description |
|------|------|---------|-------------|
| `REF` (positional) | string | (required) | GitHub URL, `owner/repo#NN`, or `#NN` |
| `--repo` | string | — | Repository for numeric-only refs |
| `--base` | string | `main` | Base branch for fix branches |
| `--goal` | string | — | Override the agent's reading of the target |
| `--role` | string | — | Extra role context passed to the agent |
| `--agent` | string | `github-solve` | Agent ID to use or create |
| `--template` | string | `github-solver` | Template for the agent |
| `--model` | string | — | Override the configured model |
| `--max-turns` | integer | — | Maximum agent turns before a forced stop |
| `--authority-class` (alias `--trust`) | string | `operator-instruction` | Trust level for the run |
| `--json` | flag | false | Print JSON instead of text |
| `--home` | path | `~/.holon` | Holon home directory |
| `--workspace` | path | — | Working directory for the agent |
| `--cwd` | path | — | Current working directory for the agent |
| `--input` | path | — | Input context directory |
| `--output` | path | — | Output artifacts directory |
