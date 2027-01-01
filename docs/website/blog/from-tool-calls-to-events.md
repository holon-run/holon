---
title: "The Other Half of Agent Connectivity: From Calling Tools to Receiving Events"
summary: "A pull request gets several review comments and a dozen CI results. When should the agent wake up? We trace how UXC and AgentInbox became part of Holon and how the runtime batches events before resuming work."
socialImage: "/assets/from-tool-calls-to-events-cover.webp"
order: 67
date: 2026-12-27
---

# The Other Half of Agent Connectivity: From Calling Tools to Receiving Events

<img src="/assets/from-tool-calls-to-events-cover.svg" width="1200" height="630" alt="A bidirectional connection between an agent and an app, showing tool calls, incoming events, and the work, wait, and wake loop." decoding="async" fetchpriority="high">

Agents interact with external systems across two channels running in opposite directions.

The first is **`Agent -> App`**: while working on a task, an agent discovers an external interface on demand, makes a call, and gets a result back. The second is **`App -> Agent`**: the outside world keeps changing—commits land on GitHub, a dozen CI checks finish one after another, customer emails arrive, someone `@`-mentions a bot in Feishu/Lark or Telegram—and the system needs an agent to track those changes continuously and pick up its work at the right moment.

Early agent usage was mostly **user-driven**: a person asked for something in a chat box, the agent called a few tools, returned an answer, and the interaction ended. One-way tool calling was enough for that workflow, which is why most industry discussion around MCP and CLIs focused on the first channel. Once **always-on agents** started running continuously, people expected them to follow up proactively rather than wait to be nudged, turning continuous external event intake into a core runtime problem.

Until recently, we explored the two halves as separate projects: **UXC** unified tool discovery and invocation across protocols, while **AgentInbox** collected external events outside the runtime and woke agents up. Starting in **Holon v0.64.0**, both lines move directly into the runtime kernel:

- An embedded `UXC` protocol engine paired with a new **official Connector Catalog**, supporting OpenAPI 3, GraphQL, JSON-RPC, and local or remote MCP connectors under one model;
- A built-in, durable **Event Inbox** supporting both zero-plugin Inbox Webhooks and structured event subscriptions via **MCP Events (`SEP-3415`)**;
- `AgentInbox` retires its standalone daemon and becomes a collection of standard MCP Events plugins (launching in the official catalog with GitHub, Email, Feishu / Lark, and Telegram packages).

You no longer need to install and stitch together `holon`, `uxc`, and `agentinbox` as three separate processes on a host. Calling external tools and perceiving ongoing external events now run inside a single runtime loop.

## 1. Why event intake for always-on agents takes more than a cron job or a raw webhook

Three patterns show up frequently across current attempts to make agents reactive to external changes. Each hits a wall once you apply it to **stateful agents that carry unfinished work across hours or days**:

1. **Heartbeat / cron polling:** Wake the model every few minutes to check external APIs. It is simple to wire up, but most checks find nothing new and burn tokens anyway; short intervals waste compute, while long intervals feel sluggish.
2. **Piping webhooks straight into the session queue:** Expose a `/webhook` endpoint and turn every incoming payload into a message that immediately triggers a model turn. Stateless backends handle a webhook in milliseconds, whereas an agent has active working context and high per-turn inference cost. When we first wired GitHub webhooks directly into an agent, a single push followed by comments, status updates, and a dozen CI transitions flooded the context window and repeatedly interrupted active reasoning and test runs. Worse, many client-side agents run on laptops or private workstations where exposing a public webhook endpoint is awkward in the first place.
3. **One event, one static workflow run:** Trigger a predefined graph for every incoming event, like traditional workflow automation. That works for fixed SOP pipelines, but fits poorly for role-based agents—for example, a coding agent holding an active [WorkItem](./why-work-items.md) that needs to **dynamically subscribe to the single PR it just opened**, follow several rounds of review and fixes, and retire that temporary subscription once the PR merges.

To work around those limits, we built `AgentInbox` as a separate service over six months ago: a background daemon fetched upstream changes and filtered them into per-agent inboxes. Early on, before tools like `Codex` or `Claude Code` had any inbound trigger API, it even woke agents by locating their `tmux` or `iTerm` panes and typing a reminder; later it sent lightweight `wake_hint` callbacks to Holon over HTTP.

That external setup proved out multi-agent collaboration, but months of heavy daily use exposed the friction of stitching separate services together:

- **Split state across two ledgers:** Standalone `AgentInbox` and the Holon runtime each maintained their own cursors, queues, and acknowledgement (`ACK`) state, making it hard to align delivery progress with expiring wait windows across processes.
- **Configuration and glue scattered in three places:** Operators had to manage `uxc` auth bindings, `agentinbox` source definitions, and Holon wake URLs separately, while embedding cross-tool fetch-and-ack instructions inside role templates.

That experience shaped a clear architectural split: **event buffering, subscription state, and wake scheduling belong inside the runtime kernel, while provider-specific adaptation belongs outside a standard protocol boundary.**

## 2. One protocol boundary, two halves of connectivity

Holon aligns outbound tool calls and inbound event streams under one connector system by embedding the protocol kernel in the host, packaging integrations declaratively, and separating high-frequency event receipt from the on-demand Agent Loop:

![Two Directions, Two Loops: External apps deliver changes via MCP Events or built-in Webhooks into Holon's Event Inbox with zero LLM calls; coalesced wakes activate the Agent Loop to read bounded batches and invoke outbound tools via embedded UXC.](/assets/event-mcp-agent-loop-en.svg)

### 1. Outbound (`Agent -> App`): Embedded UXC and the multi-protocol Connector Catalog

Many external services already publish clean OpenAPI, GraphQL, or OpenRPC (JSON-RPC) schemas and do not need an extra MCP server wrapper just so an agent can call them. Where stateful sessions or duplex communication make more sense, MCP (`stdio` and `streamable_http`) fits naturally.

Holon embeds `UXC`'s protocol and auth engine directly as an in-process Rust library and ships **over 30 connector packages** at `holon.run/connectors/` (spanning Notion, Slack, Matrix, Playwright, Chrome DevTools, Context7, DeepWiki, and on-chain or market data APIs):

- **Multi-protocol out of the box:** HTTP schema APIs (OpenAPI 3 / GraphQL / JSON-RPC) and local or remote MCP servers can be installed from the official catalog via the Web GUI or CLI, alongside custom schema imports.
- **Host-managed auth shared across agents:** API keys and remote MCP OAuth token refreshes are managed centrally by the Holon host. When an agent invokes `holon connector call`, the host injects authentication and forwards the call, so multiple agents can share a connector without duplicating key setup.
- **Progressive disclosure without standing context bloat:** Dumping dozens of connector schemas into every turn quickly degrades model reliability (see [Why your agent gets dumber with more skills (and how to fix it)](./why-agents-need-skill-isolation.md)). Holon keeps connector operations out of the model's standing `tools[]` array, generating a scoped local index per agent that can be inspected and called on demand.

### 2. Inbound (`App -> Agent`): MCP Events plugins and built-in Inbox Webhooks

While schemas standardize outbound calls, inbound events lacked an equivalent protocol contract for a long time.

The early `notifications/resources/updated` mechanism in MCP was hard to use for real event-driven workflows: it offered no filter arguments on subscribe, carried no structured event payload, and depended on an unbroken live connection—if the connection dropped or a local agent went to sleep, notifications disappeared.

The **MCP Events extension proposal (`io.modelcontextprotocol/events`, `SEP-3415`)** fills that gap. Servers expose self-describing event contracts and subscription argument schemas through `events/list`, rely on opaque cursors for exact resumption after disconnects, and define **`Poll`**, **`Push`**, and **`Webhook`** delivery modes.

Building on this contract, we archived the standalone `AgentInbox` runtime after `v1.15.0` and reshaped the project into **standard MCP Events plugins**. Four event connector packages ship in the official catalog today:

- **`agentinbox-github-mcp`**: Repository activity, PR review events, settled CI check outcomes, and comment replies;
- **`agentinbox-email-mcp`**: IMAP / JMAP / Gmail / Graph mail intake and replies;
- **`agentinbox-feishu-mcp`**: Feishu / Lark bot `@`-mentions, group message streams (WebSocket Push), and thread context lookup;
- **`agentinbox-telegram-mcp`**: Telegram Bot update streams, attachment reads, and replies.

The division of labor is straightforward. Each plugin talks to its upstream platform, handles pagination or persistent sockets, emits deterministic replayable cursors, and performs domain-level coalescing at the edge (for example, collapsing a dozen GitHub Actions transitions from one push into a single `github.pr.checks_settled` event). It knows nothing about which agents subscribed or how delivery queues work, and any other host supporting MCP Events can run the same plugins directly.

We maintain these `AgentInbox` plugins today because the official MCP servers from platforms like GitHub and Feishu do not support MCP Events yet, so we wrap their existing APIs with a standard event layer. Once upstream official MCP servers add native MCP Events support, Holon can switch directly to them without changing subscription or inbox logic in the host.

Meanwhile, simple third-party alerts or custom scripts do not need an MCP plugin just to send a callback. Holon's Event Inbox offers two intake paths side by side:

- **Structured MCP Events subscriptions** for parameterized filtering, cursor-based resumption, multi-agent source sharing, and two-way workflows that pair event intake with tool replies;
- **Zero-plugin built-in Inbox Webhooks** that mint a dedicated inbox callback URL per agent with built-in delivery deduplication, quiet-window coalesced wakes, and batched acknowledgements.

## 3. What the runtime kernel handles once events arrive

A protocol standardizes how events reach the host. Keeping bursts from overwhelming the model, and coordinating multiple always-on agents against shared accounts, depends on three mechanisms inside the runtime kernel:

### 1. Separating event receipt from waking the model

Triggering an LLM turn on every inbound event leaves agents vulnerable to traffic spikes; collapsing everything into a stateless wake ping loses intermediate events whenever an agent is already busy.

Holon stores inbox entries in a dedicated durable ledger (`inbox.db`) separate from the core scheduler database:

- **Zero inference cost on receipt:** Webhook bursts and continuous MCP event streams commit to disk, deduplicate, and advance cursors with **zero LLM calls** and no disruption to in-flight tasks;
- **Quiet-window coalesced wakes:** Depending on subscription policy (`coalesced` with a quiet window, or silent `quiet` / `record_only` archival), the scheduler folds bursts of activity into at most one pending wake notice;
- **Zero standing prompt overhead:** Ordinary turns carry no inbox instructions in their system prompt. Only when an inbox watermark actually wakes an agent does the turn envelope include the unread count, watermark position, and exact `holon inbox read` / `holon inbox ack --through <pos>` commands for bounded batch consumption at a safe point.

### 2. Shared upstream polling and fan-out for exclusive connections

On a personal workstation or a shared team server, several specialized agents often watch the same external account:

- For verified replayable polling sources (such as repository and PR feeds in the official GitHub MCP plugin), subscriptions sharing identical upstream arguments and aligned cursors automatically share a single upstream fetch inside the daemon, conserving API rate limits;
- Even more common are **exclusive upstream sources** such as a Telegram Bot (`getUpdates`) or a Feishu app WebSocket, where the platform permits only one active consumer and running two processes causes dropped updates or disconnects. Holon manages an **Exclusive Source Host** that holds one upstream connection and fans events out internally across each agent's filters and inbox ledger, with independent wake rules and `ack` cursors per agent.

### 3. Standing watches, ephemeral follow-ups, and plugin-defined aggregation

Not every subscription should live forever. Alongside standing watches, such as a reviewer monitoring new PRs across a repository or an assistant watching Feishu `@`-mentions, agents can **dynamically attach temporary follow-ups scoped to a single task**.

In practice, following a unit of work rarely maps to one raw event stream. When a coding agent opens a PR and follows it through, it needs two signals with different cadences: discussion and inline review comments benefit from a quiet window so consecutive remarks batch together, whereas CI checks should wait until the suite converges (`github.pr.checks_settled`); once the PR merges or closes, both listeners should retire automatically (`retire-on-terminal`) so months of work leave no orphaned subscriptions behind.

Subsequent versions added general-purpose follow templates and a Gitea connector. Domain knowledge about which event streams belong together, how wide each aggregation window should be, and what counts as a terminal state does not need to be hardcoded in the runtime kernel. Connector plugins can declare those combinations as read-only follow templates, while the host validates access, expands the plan into standard subscriptions, and manages their lifecycle. The same mechanism that follows a pull request on GitHub or Gitea can extend to an issue ticket or an active incident without adding platform-specific rules to the core runtime.

## 4. From one-off tool calls to continuous multi-role collaboration

With connectors and the Event Inbox built into the runtime, a single external connection can back multiple always-on roles working in concert:

- **One connector, role-specific slices:** Granting an agent access to a connector never floods it with the entire upstream feed by default. Sharing one GitHub connector, a review agent can watch for newly opened PRs across the repository (as described in [Beyond a one-time review](./one-pr-one-work-item.md)) while a coding agent follows only the PR it just opened; sharing a Feishu or email connector, different assistants can subscribe to distinct chat groups or subject lines.
- **Silent archival versus active wakeups:** With `receive-filter` and `wake-filter`, routine progress updates can land quietly in the inbox for later reference while only actionable milestones—settled checks, new review comments, or direct mentions—wake the agent from sleep.
- **Routine follow-through paired with human decisions:** External events drive day-to-day follow-up inside an agent's role—adding missing tests, checking logs, verifying context, or drafting replies in the background. When an update crosses outside its standing authority, such as modifying a public API, merging a high-risk change, or sending a formal external reply, the agent gathers the impact analysis or draft first and pauses for your call.

Moving from user-driven prompts that call a tool once to always-on agents that perceive external changes, advance routine work on their own, and check back at key decision points requires both directions of connectivity inside one runtime kernel. That is the foundation Holon's unified connector and Event Inbox architecture puts in place.

---

**Related guides and further reading:**

- [Connect MCP event sources and tools](../guides/connect-mcp-event-sources.md) (install official GitHub / Email / Feishu / Telegram MCP event packages and manage subscriptions)
- [Connect HTTP APIs as agent tools](../guides/connect-http-connectors.md) (register OpenAPI, GraphQL, and JSON-RPC connectors)
- [From Request-Response to Event-Driven: Designing the Kernel for Long-Lived Agents](./event-driven-kernel.md)
