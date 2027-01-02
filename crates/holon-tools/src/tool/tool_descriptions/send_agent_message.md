Send one durable asynchronous message to an existing agent (`agent_id` required unless `remote_reply: true`; local peers across trees are reachable by default unless denied or unavailable; delivery may wake the target and grants no management rights).

For an admitted remote invocation marked `remote_reply`, set `remote_reply: true`, omit `agent_id`, and do not set `forward` (only the first reply is stored; never address a remote declaration as a local agent).

Optional `reply_context_id` selects an admitted original agent-message ID from the current live turn (implicit when one route is eligible; required when multiple exist—ambiguity errors list eligible IDs; unknown, foreign-turn, or terminal selectors are rejected; pure task results create no agent-message route). Set `forward: true` only to relay the selected incoming message to another agent; without it, unrelated sends start a direct route.

Returns a persistent delivery receipt (not a task handle, reply wait, or business completion). Caller identity, provenance, authority, and idempotency are runtime-bound and not request fields.
