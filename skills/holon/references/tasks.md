# Retrieve results and recover from interruptions

## Remote invocation

Use the same profile and authenticated identity as the original invocation.
Set `INVOCATION_ID` to the value from the receipt.

```bash
holon --profile lab agent invocation "$INVOCATION_ID" --wait-ms 10000 --json
```

Check `invocation_id` and `target_agent_id` against the request. Read `status`
even when the command exits successfully:

- `pending`: the agent hasn't replied yet. The wait only affects this client.
  Query the same ID again within the user's time budget, or report it as pending.
- `replied`: read `reply`. If the agent only acknowledged the request,
  check the requested artifact or other completion evidence.
- `failed`: report the failure and ID. Don't automatically resubmit.

Omit `--wait-ms` for a single check. A `delivery_id` from a one-way message
can't retrieve a reply.

## Progress on the target

For a local prompt, check recent output and any relevant WorkItem:

```bash
holon tail --agent worker --limit 10 --include-progress
holon work-item list --agent worker --json
holon work-item get "$WORK_ITEM_ID" --agent worker --json
```

Use `get` only with a confirmed WorkItem ID. A WorkItem tracks an objective;
don't assume the newest one belongs to your request. For a remote target
keep the profile, for example:

```bash
holon --profile lab tail --agent worker --include-progress --follow --timeout-ms 5000
holon --profile lab work-item list --agent worker --json
```

## Task owned by a Holon agent

If you have a task handle, use its `task_id` and the **owner** agent. For
`agent invoke --from planner --agent worker`, that owner is `planner`.
For a local owner:

```bash
holon task list --agent planner --limit 10 --json
holon task status "$TASK_ID" --agent planner --json
```

For a remote owner use `holon --profile lab task status "$TASK_ID" --agent planner --json`.
Check the task result and any evidence it cites. A task waiting for an agent's
first reply can finish before the underlying work does.

## Errors and uncertain writes

Use stdout for JSON and stderr for diagnostics. Exit 2 indicates a usage
error; check `--help` and targeting. For exit 1, inspect the operational
error. Don't infer the business outcome from the exit code alone.

If a write timed out or the receipt was lost, delivery may have succeeded.
Check the original target, for example with
`holon --profile lab transcript --agent worker --limit 20` if authorized.
Match the request and time. If you can't establish what happened, report the
uncertainty and ask before submitting again. A stopped wait doesn't cancel work.
