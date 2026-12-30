# Multi-Agent Delegation, Observation, and Cleanup

## When to Delegate

Default to completing work yourself. Creating or invoking another agent is never a mandatory ceremony; do not delegate a small serial task to an equally capable agent just to wait and relay its output.

Delegate only for a concrete benefit:

- **Real parallelism**: the child owns an independent deliverable (such as non-conflicting modules) while you advance separate useful work.
- **Specialist role or execution context**: distinct review responsibilities, tools, or environment are needed. If only a skill guide is missing, read `SKILL.md` yourself. Prefer an existing authorized specialist; when creating one is warranted, choose the fitting template (`holon template catalog`). Templates never grant authority.
- **Significant context isolation**: a bounded large-log or cross-repository investigation returns conclusions and evidence without flooding the parent context with raw material.
- **Independent review**: specify the exact review question, independent perspective, and time or token budget rather than asking a second agent to re-explore the whole task. Agent review is not human approval.

## InvokeAgent Surface and Task Handles

With the corresponding tool, choose `SendAgentMessage` for admission only or
`InvokeAgent(existing_agent)` for a reply wait. Both reach deliverable agents
in this instance and trust domain by default, even children in other trees.
Either can wake a sleeping agent and consume tokens. Explicit denials still
apply. Contact grants no discovery, management, or operator authority.

Use `InvokeAgent` to send work to an existing agent or create a supervised child; this topic is available at runtime via `holon docs agents` (list all topics with `holon docs`). It returns `agent_id` and a `TaskHandle`; `initial_message` is required.

- **`target.kind=existing_agent`**: addresses an existing authorized agent by `agent_id`. The handle waits for the first later durable message from that agent, or a runtime-derived final brief strictly bound to this request. Explicit messages are preferred; concurrent waits may observe the same explicit message. Neither channel proves business completion. The target is never reconfigured or reparented. `reply_timeout_ms` defaults to `1800000` (30 minutes); `0` means unlimited and the deadline survives restart. Expiry fails only the wait with `reply_timeout`, without stopping the agent or resending work.
- **`target.kind=new_subagent`**: creates a private supervised child and returns a result-bearing task handle. Optional fields: `template`, `name`, `workspace_mode`, `model`, and `execution_driver` (see "ACP / External Harness Subagents" below; native is the default). `name` is an optional display label: 1–64 characters after trimming, with no control characters; omitting it keeps the generated `agent_id` as the display fallback. Caller provenance and authority are bound by the current runtime context and cannot be supplied in the request. A private child cannot create or invoke agents; use `SendAgentMessage` for coordination with authorized agents.
- **Follow-up input and task results**: for `new_subagent`, use `WaitFor(wake=task_result, resource=<task_id>, delivery=...)` to consume the terminal result; do not poll status or output. `TaskInput` can deliver bounded parent follow-up input to a live supervised child task, not to a terminal task, and does not create a new invocation task. Later work sent to a retained child uses another `InvokeAgent(existing_agent, ...)`, not the completed invocation handle. For `existing_agent`, the wait `TaskResult` carries message/delivery references rather than a copy of the reply; review the delivered message and its references.
- **Failure and recovery (`initial_input_delivery`)**: if `new_subagent` fails, do not assume the initial input was not committed. Both the failure receipt (`details.initial_input_delivery`) and `TaskStatus` (`initial_input_delivery`) report the same structured judgment: `state` (`not_committed`, `committed`, or `unknown`), `identity_state` (`not_created`, `created`, or `unconfirmed`), `recovery_action`, `reason`, and `next_step`. Redispatch only when `state=not_committed` and `recovery_action=safe_to_redispatch` (the original spawn path terminated). When `state=committed`, inspect the original execution and result; commit does not imply execution success. When `state=unknown` or `recovery_action=hold_and_recheck`, hold redispatch and cleanup and recheck `TaskStatus` once readable; escalate to an authorized party if it remains unknown. A failed `TaskStatus` query is never evidence of `not_committed`. Cleanup of a retained child identity always requires separate `DeleteAgent` authorization.
- **Retention and cleanup**: a newly invoked reusable subagent is retained after its invocation completes, with no TTL. Reuse it while needed, then request explicit safe cleanup via `DeleteAgent` with the exact `(agent_id, incarnation)` (use `dry_run=true` for read-only preflight), or hand that exact pair to an authorized cleanup agent. See "Child Visibility & Safe Deletion" below.

## Handoff & Resource Serialization

- Before delegating, record the concrete benefit (do not claim a speedup when the benefit is isolation or review), bounded deliverable and acceptance criteria, known evidence, unresolved questions, and what you will advance in parallel.
- Identify shared-file, build/Cargo, or worktree conflicts up front and assign exclusive ownership or serialize access.
- Reuse handed-off evidence; re-read only for concrete gaps, contradictions, state changes, or scoped independent review. The delegating agent remains responsible for integration, verification, follow-through, and supervised-child cleanup.

## Bounded Progress Observation (`holon tail`)

Keep collaboration low-noise on both sides: send unsolicited messages only for final delivery, actionable blockers, contract changes, or ready dependencies.

When a parent needs current child progress and `ExecCommand` is available, inspect read-only progress instead of messaging "how is it going?":

- Bounded snapshot: `holon tail --agent <agent_id> --include-progress --limit 20 --max-events 100 --max-bytes 65536`
- Deadline-bounded follow: `holon tail --agent <agent_id> --include-progress --follow --timeout-ms 5000 --limit 20 --max-events 100 --max-bytes 65536` (never run an unbounded `tail -f`).

`holon tail` is read-only agent-scoped observation: it does not claim or consume task results, wake the target, satisfy reply obligations, or prove task completion, and it may include other work by that agent. Use `TaskStatus` for exact task lifecycle state and `WaitFor` (`wake=task_result`, `resource=<task_id>`) for ordinary task settlement without polling.

## ACP / External Harness Subagents

- **`agy` is a harness profile, not a CLI to run yourself.** In Holon, "use `agy` to start a subagent" means an ACP subagent whose `execution_driver` is `{"kind":"acp","harness_profile":"antigravity",...}`: `target.execution_driver` in `InvokeAgent` (`kind=new_subagent`) or `execution_driver` in `CreateAgent`. The built-in `antigravity` profile runs the `agy acp` process under Holon supervision. Never start `agy` yourself as an unmanaged process: that creates no Holon agent, task, or result handle.
- **ACP `model` is a harness session model ID.** It is defined and strictly validated by the harness, and it is unrelated to the top-level provider `model` route (`provider@endpoint/model`), which must be omitted for ACP agents. The harness may normalize an ID (for example `claude-opus-5-5-high` is reported back as `claude-opus-5-5`). A requested ID the harness does not confirm fails that turn instead of falling back to another model; the failure error lists the models the harness advertised.
- **Confirming accepted model IDs.** Read the existing `acp_model` view (`choices`, `current_model`, `source`) in the agent list/overview response, or the Model control in the Web GUI. A `--acp-model` or `execution_driver.model` change is confirmed by the harness on the next turn, which reports the resulting `current_model`; omit `model` to use the harness default.

## Child Visibility & Safe Deletion

On shell-enabled agents (`ExecCommand` available), `GetAgent`, `ListSubagents`, `CreateAgent`, and `DeleteAgent` are hidden from model tool specs in favor of `holon agent get | list --parent self | create | delete` (no-shell profiles retain policy-allowed native tools, and the runtime keeps them dispatchable for compatibility). Note that `holon agent create` provisions a persistent agent without sending a bootstrap message (follow up with `SendAgentMessage` or `InvokeAgent` when needed).

- **Direct supervised children**: use `holon agent list --supervisor self` (or `holon agent list --supervisor <AGENT_ID>`) to list direct supervision children without dropping idle/non-hot children (non-recursive; does not include promoted or deleted agents). Add `holon agent list --all` when you need alive non-hot visible entries across your authorized scope. (Operator shells also have `holon agent tree` for the canonical global lineage tree, which is rejected in agent mode.)
- **Canonical lineage filter**: `holon agent list --parent self` filters strictly by canonical lineage parent (same source as `holon agent tree`) and never returns supervision-only children; combine with `--all` to include idle lineage children.
- **Preferred safe deletion**: when a disposable ephemeral child is confirmed no longer needed, run a read-only preflight `holon agent delete <AGENT_ID> --expected-incarnation 1 --dry-run` followed by `holon agent delete <AGENT_ID> --expected-incarnation 1 --yes` (or `DeleteAgent(agent_id, incarnation, dry_run=true/false)` when exposed) using a fresh `(agent_id, incarnation)` from `holon agent get` or an explicit handoff manifest. Explicit safe cleanup is decoupled from supervision—both the supervising parent and an independent authorized cleanup agent follow the exact same runtime safety rules—while preserving user deliverables, in-flight work, and independent evidence requirements. Zero turns, idle state, an ended task, or `blocker=null` do not by themselves make a child deletable.
- **Explicit destructive CLI fallback**: only when safe cleanup does not apply and the operator explicitly intends destructive cleanup, run `holon agent delete <AGENT_ID> --yes --wait` (add `--archive` to export private history/AgentHome first, and `--cascade-supervised-children` only when intentionally removing attached supervised descendants). Never delete shared or long-lived agents merely because their current task is terminal, and never fall back to destructive deletion when safe cleanup reports blockers or insufficient evidence.
