Invoke an agent and return its `agent_id` and `TaskHandle`.

Use `kind=existing_agent` with `agent_id`, or `kind=new_subagent` with an
optional `template`, `name`, `workspace_mode`, `model`, and `execution_driver`.
`initial_message` is required. New subagents cannot create nested subagents;
use `SendAgentMessage` for coordination.

Existing-agent calls wait for a later durable message or runtime final brief.
New-subagent calls return a supervised, result-bearing task handle. The target
is not reconfigured or reparented. `reply_timeout_ms` defaults to 30 minutes;
zero means unlimited.
