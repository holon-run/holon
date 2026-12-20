Invoke an agent and return its `agent_id` and `TaskHandle`.

Use `kind=existing_agent` with `agent_id` to address an existing agent, or
`kind=new_subagent` with optional `template`, `name`, `workspace_mode`, and
`model`; `initial_message` is required. New subagents cannot create nested
subagents; use `SendAgentMessage` for coordination. Existing-agent waits use
the requested `reply_timeout_ms` and return a durable task handle.

For `new_subagent`, optional `target.execution_driver` replaces the template's
`[execution]` (default: native). Use `{"kind":"native"}` or
`{"kind":"acp","harness_profile":"antigravity","role":"reviewer","model":"harness-model-x"}`.
Only `kind` is required; the other driver fields are ACP-only. `agy` is the common
name of the built-in `antigravity` harness profile (Holon runs `agy acp`); do not
start the `agy` CLI yourself. An ACP `model` is a harness-defined session model ID
that the harness validates: a rejected ID fails the turn without fallback. For ACP,
including via a template, omit the provider `target.model`; use
`target.execution_driver.model` or `/acp-model`.

For `existing_agent`, the handle waits for the first later durable message from
that agent, or a runtime-derived final brief strictly bound to this request.
Explicit messages remain preferred; concurrent waits may observe the same
explicit message. Neither channel proves business completion. The target is
never reconfigured or reparented. `target.reply_timeout_ms` defaults to 1800000
(30 minutes); 0 means unlimited. The deadline survives restart. Expiry fails
only the wait with `reply_timeout`, without stopping the agent or resending work.

For `new_subagent`, the handle remains a result-bearing supervised child task.
Caller provenance and authority are bound by the current runtime context and
cannot be supplied in the request.
`target.name` is an optional display label. Use a short, descriptive name
for a child that will be reused, such as `PR #5160 · wait-fence`. After
trimming, the name must contain 1–64 characters and no control characters.
Omitting it keeps the generated `agent_id` as the display fallback.

A newly invoked reusable subagent is retained after its invocation completes.
Reuse it while needed, then request explicit safe cleanup via `DeleteAgent`
(with `dry_run=true` for read-only preflight) using the exact `(agent_id, incarnation)`,
or hand off the explicit `(agent_id, incarnation)` list to an authorized cleanup agent.
Creation requires no TTL.

If `new_subagent` fails, do not assume the initial input was not committed.
Both the failure receipt (`details.initial_input_delivery`) and `TaskStatus`
(`initial_input_delivery`) report the same structured judgment (`not_committed`,
`committed`, or `unknown`) and whether the child identity is `not_created`,
`created`, or `unconfirmed`. Redispatch only when `state=not_committed` (original
path terminated); inspect original execution when `state=committed` (commit does
not imply execution success); hold redispatch and cleanup when `state=unknown`
and recheck `TaskStatus` once readable. Cleanup always requires separate
`DeleteAgent` authorization.
