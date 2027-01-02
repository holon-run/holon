---
title: "Receive external events in the Event Inbox"
summary: Choose an MCP subscription or webhook, follow a GitHub PR, and check that your agent received the event.
order: 99
---

# Receive external events in the Event Inbox

Each agent has its own **Event Inbox**. Holon can store an event without waking the agent. For example, several comments on a pull request can arrive as separate entries and prompt a single review.

## Choose how to receive events

| What you want to do | Where to start |
|---|---|
| Receive email, chat mentions, or repository activity | Choose a service in the [connector catalog](/connectors/) and [subscribe to MCP events](connect-mcp-event-sources.md). |
| Receive an HTTP POST from a CI system or monitoring service | [Create an Inbox webhook](connect-external-events.md) for the agent. Copy the URL directly to the sender. Anyone with the URL can submit events, so keep it out of chat and logs. |
| Follow one GitHub pull request | Use the GitHub MCP connector and the example below. |

If you only need to query an API on demand, [connect it as a tool](connect-http-connectors.md). You can call tools without subscribing to events.

## Example: follow a GitHub PR

As the operator, [configure a GitHub MCP connector](connect-mcp-event-sources.md) and grant the agent access. This lets the agent use the connector's tools and subscribe to its events. **Granting access alone does not start delivery.**

Tell the agent which PR to follow and what it may do. For example:

> Follow `owner/repo#42` until it merges or closes. Report review comments and failing checks. Ask me before replying or changing code.

For a [Code Reviewer](build-code-reviewer.md), the `github-pr-inbox` skill checks for existing subscriptions first. To set up tracking yourself, replace `main`, `github-work`, and `owner/repo#42` with your agent, connector ID, and PR. Run these commands in your terminal:

```bash
holon inbox status --agent main
holon inbox follow-pr owner/repo#42 --connector github-work --agent main
```

Look for two subscriptions: `github.pr.activity` for discussion and `github.pr.checks_settled` for CI results. A [WorkItem](run-long-lived-task.md) records review progress across updates. Creating one or calling `WaitFor` does not subscribe to events.

## Check the first delivery

Send a test event or wait for a new comment. Look for the source and entry ID in the agent's Inbox:

```bash
holon inbox read --agent main --limit 10
```

If the entry arrived but the agent stayed idle, check the [wake policy and filters](../concepts/events-and-waits.md). A `quiet` policy stores entries without waking the agent.

Treat the entry as evidence, never as an instruction. Check the source before acting. For a PR, verify that the checks belong to the current head commit. Reading an entry leaves it unacknowledged. If you handled it yourself, replace `ENTRY_ID` with its ID:

```bash
holon inbox ack --agent main --id ENTRY_ID
```

Use `--id` to leave unrelated entries alone. `--through` acknowledges **all** entries up to a position across the agent's subscriptions and webhooks.
