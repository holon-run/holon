# Find an agent and choose how to contact it

For a remote runtime, [verify the profile](remote.md) first. For example:

```bash
holon --profile lab agent list --json
holon --profile lab agent get worker --json
holon --profile lab agent status worker --json
```

Replace `worker` with a verified agent ID. For local discovery only, omit
`--profile lab`. Listing an agent doesn't authorize sending it work.

## Local operator instruction

From an external shell in operator mode, use `prompt` for a user-authorized
instruction. Specify the scope, constraints and evidence needed. For example:

```bash
holon prompt --agent worker \
  "Review the last failed build. Report the failing step and log excerpt. Don't edit files."
```

Check [progress](tasks.md) on `worker`. This doesn't give you a remote
invocation ID. A local `agent send` or `agent invoke` in an external shell
without a declared caller needs a sender. Don't pick one just to get a reply.

## Remote login

Choose one of these alternatives. Without `--from`, `send` and `invoke` use
the authenticated remote identity. Neither accepts `--idempotency-key` in
this mode. Keep the receipt before doing anything else.

One-way update:

```bash
holon --profile lab agent send worker "Build 42 finished." --json
```

Request a reply:

```bash
holon --profile lab agent invoke --agent worker \
  "Which step failed in build 42? Reply with the log reference." --json
```

Use the returned `invocation_id` to [retrieve the reply](tasks.md).
Don't add `--reply-timeout-ms` or `--new-subagent` to this request.
If the user specifically intends a remote operator instruction, use
`holon --profile lab prompt --agent worker "…"` instead.

## Agent-to-agent calls

Use `--from` only when authorized to act for that particular Holon agent.
On a remote profile it names an agent **on the server**. This changes the
delivery model: an invocation returns a task handle owned by the caller,
not an `invocation_id` for the remote login.

`holon context` describes local caller mode. Never set, copy or print
`HOLON_CALLER_*` variables. A caller declaration is not authentication, and
`--agent` selects a target, not a new identity. Don't use `agent enqueue`
for cross-agent delivery.
