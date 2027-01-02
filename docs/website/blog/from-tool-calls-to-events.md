---
title: "The Other Half of Agent Connectivity: From Calling Tools to Receiving Events"
summary: "Four comments, twelve CI jobs. When should the agent wake up, and why should it check GitHub again before replying?"
socialImage: "/assets/from-tool-calls-to-events-cover.webp"
order: 67
date: 2026-12-27
---

# The Other Half of Agent Connectivity: From Calling Tools to Receiving Events

<img src="/assets/from-tool-calls-to-events-cover.svg" width="1200" height="630" alt="A bidirectional connection between an agent and an app, showing tool calls, incoming events, and the work, wait, and wake loop." decoding="async" fetchpriority="high">

An agent opens a pull request. A reviewer leaves four comments in quick succession. Twelve CI jobs start reporting results. How many times should the agent stop what it’s doing to check GitHub?

The author wants an answer to the review and a verdict on the build. Neither requires a model call for every update. Holon separates two decisions: **which events to keep** and **when to wake the agent**.

## What wakes the reviewer?

The operator binds a GitHub MCP connector to the agent. That gives it access to tools and event sources. To follow the PR, the agent opens two subscriptions with `holon inbox follow-pr`:

- `github.pr.activity` tracks the discussion. The quiet window gives the reviewer time to finish a series of comments before the agent responds.
- `github.pr.checks_settled` reports the outcome for a commit once the checks settle. The agent can investigate failures together.

Holon stores incoming events in the **Event Inbox** without calling the model. A `receive` filter determines what reaches the Inbox. A `wake` filter determines which of those events can prompt a turn. A `quiet` subscription lets the agent read updates later without interrupting its current work.

![How Events, Connectors, and the Agent Loop Fit Together: external apps deliver updates through MCP Events or built-in Inbox Webhooks into Holon's Event Inbox with zero LLM calls; coalesced wakes trigger the Agent Loop to read bounded batches, verify state through Connector tools, and acknowledge handled entries.](/assets/event-mcp-agent-loop-en.svg)

## Why look up the PR again?

By the time the agent reads the Inbox, the author may have pushed another commit. The event tells the agent where to look. A connector tool tells it what is true now.

The agent checks the current head SHA on GitHub before reporting the build result. It matches comments against the new diff and records outstanding questions in the PR’s [WorkItem](./one-pr-one-work-item.md). It acknowledges only the entries it has handled. A request to merge in a comment carries no operator authority.

Once the PR merges or closes, the agent checks that the two subscriptions have retired. A separate repository watch for new PRs can stay active.

## The same pattern in a support queue

A colleague mentions the support bot in a chat about a delayed order. The mention arrives over MCP Events. The assistant queries the order through a [bound HTTP connector](../guides/connect-http-connectors.md) and drafts a reply. If it lacks permission to send, the draft waits for approval.

Holon runs the UXC protocol clients on the host. The host checks connector access and supplies the configured credentials when making the call. If two agents need different upstream permissions, give each a connector with appropriately scoped credentials.

For a monitoring service that already sends HTTP POST requests, an [Inbox webhook](../guides/connect-external-events.md) can deliver the alert directly. As with a PR comment, the agent checks current conditions before acting. The incident may already be resolved.

[Choose an event source and verify your first delivery](../guides/connect-event-inbox.md).
