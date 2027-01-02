---
title: Events, waits, and wakeups
summary: How messages, task results, timers, Inbox events, and waits let an agent pause and resume authorized work.
order: 70
aliases:
  - /concepts/external-triggers
  - /concepts/external-triggers.md
---

<a id="external-triggers"></a>
<a id="the-trigger-model"></a>

# Events, waits, and wakeups

An event gives the runtime something to handle. A wait records what an agent
expects before it can continue. A wake lets the runtime reconsider or resume
work. These are separate parts of the same workflow.

For example, an agent fixing a build can start CI, record a wait for that run,
and pause. A CI event delivered through its Inbox can wake it. The agent must
still inspect the run's status and decide whether the original objective is
satisfied.

## Sources of new work and evidence

An operator message can start or redirect work. A command result can resume
work that was waiting for a test. A timer can make a scheduled check due.
External events can announce changes outside Holon through MCP subscriptions
or built-in Inbox webhooks. Agents can also enqueue their own follow-up work.

These inputs retain their origins. A timer firing is not a new human request;
an Inbox entry or webhook does not replace the operator's scope. Scheduling
urgency and instruction authority remain separate.

## External event paths

Holon receives external events into an agent's built-in Event Inbox through two
paths:

| Path | How events enter Holon | When to use it |
|---|---|---|
| MCP event subscriptions | Runtime host runs a background `stream` or `poll` worker against a bound MCP connector (`io.modelcontextprotocol/events`) and commits events with checkpoints into the agent's Inbox. | When an official catalog package or MCP server provides structured feeds, replayable cursors, and matching tools. |
| Built-in Inbox webhooks | External services POST to an agent's named capability-token Inbox webhook URL. Holon buffers payloads durably, deduplicates by delivery ID, and coalesces wakes. | When CI systems, monitoring tools, or custom services send HTTP webhooks directly without an MCP server. |

MCP event subscriptions depend on an operator-registered connector and an
explicit agent binding, described in
[Connectors and access](./connectors-and-access.md). Binding an agent grants
permission to subscribe; it does not start event delivery until a subscription
is opened. Both MCP subscriptions and built-in Inbox webhooks support optional
`receive` and `wake` filters and `coalesced` or `quiet` notify policies.
Task-scoped MCP subscriptions can also retire automatically on terminal
lifecycle events or TTL expiry, and persisted active subscriptions resume on
daemon startup.

For setup steps, start with
[Receive external events in the Event Inbox](../guides/connect-event-inbox.md),
or go straight to
[Connect MCP event sources and tools](../guides/connect-mcp-event-sources.md),
the [official connector catalog](/connectors/), or
[Connect external events](../guides/connect-external-events.md).

<a id="the-agents-waitfor-cycle"></a>

## Registering a wait

The agent uses a wait operation (`WaitFor`) to identify the expected condition:
a task result, a timer, an external object, or operator input. For task and
timer waits, the resource is the actual runtime handle. For an external wait,
it identifies the outside object, such as a pull request or CI run.

Registering a wait does not subscribe an external service, provision a webhook,
start a timer, or make a task run. Those resources must exist separately. It
also does not mean the agent must always yield: if the requested task result is
already available, the runtime can return it for use in the same turn.

An explicit wait can resume its matching continuation while the WorkItem
still has an independent business blocker. That resumption does not remove
the blocker or authorize unrelated work. Cancellation, stop, and completion
can also make an old continuation ineligible.

## Inbox consumption, wakes, and WaitFor

External intake through the Event Inbox separates durable storage, agent wakes,
and WorkItem waits:

| Mechanism | Role |
|---|---|
| Inbox commit, `read`, and `ack` | Holon stores retained events even while the agent is parked. Reading does not acknowledge them. Use `ack --id` for individual entries. `ack --through` covers **every** entry up to that position, including entries from other sources. |
| Asynchronous `wake` | Evaluates committed Inbox entries through the Inbox wake bridge using the binding's notify policy (`coalesced` or `quiet`), any `wake` filter, and advisory wake-class hints (`immediate`, `windowed`, or `record_only`). A `quiet` policy suppresses unsolicited wakes regardless of upstream hints. |
| Explicit `WaitFor` | Records why a specific WorkItem is paused so the turn can yield cleanly. It never creates an MCP subscription, provisions a webhook, or configures an external sender. |

For standing intake, wake-eligible Inbox events activate the agent
automatically without a `WaitFor`. For a paused WorkItem, Inbox wakes are
agent-scoped and do not automatically clear a `WaitFor(wake="external")`
blocker. When woken, the agent reads its Inbox, matches the evidence to the
waiting WorkItem, checks authoritative external state when needed, clears the
blocker explicitly once satisfied, and acknowledges the reviewed Inbox entries.

<a id="delivery-modes"></a>
<a id="callback-endpoints"></a>
<a id="example-wake-callback"></a>
<a id="example-enqueue-callback"></a>

## Wake hints and messages

In the runtime wake model, external notifications fall into two conceptual
delivery modes:

| Mode | What the agent receives |
|---|---|
| `wake_hint` | A signal to recheck outside state or inspect buffered Inbox entries. Raw webhook or event payloads are not delivered as model-visible conversation messages. |
| `enqueue_message` | A queued message carrying external content with provenance preserved, as defined in the wake specification. |

Use a wake signal when the source of truth can be queried, such as CI status.
When payload details matter, buffer them in the built-in Event Inbox through an
MCP subscription or Inbox webhook and read them explicitly rather than
injecting raw HTTP bodies straight into the conversation queue. In every case,
receiving a notification is evidence of delivery, not proof that the external
operation succeeded.

For Event Inbox and webhook setup, see
[Receive external events in the Event Inbox](../guides/connect-event-inbox.md),
[Connect external events](../guides/connect-external-events.md), and
[Events and timers reference](../reference/events-and-timers.md).

<a id="default-ingress-capability"></a>

An agent's named Inbox webhook can be reused across objectives. Individual
WorkItems record their own waits. There is no need to create and revoke a
webhook for each ordinary wait cycle.

<a id="scheduled-timers"></a>

## Timers and fallback checks

A timer schedules a future wake; creating it does not pause the current turn.
If the current work must wait for that timer, the agent records a timer wait.
Repeating timers remain a scheduling responsibility until cancelled.
Cancelling an active timer also releases any waits that depended on it. The
WorkItem stays blocked until a new wait or operator action.

In addition to relative delays and fixed intervals, timers support calendar
scheduling with standard five-field cron expressions and an IANA timezone.
Calendar schedules follow the specified timezone, including daylight-saving
changes.

A fallback recheck deadline on a wait serves a different purpose: reconsider
that specific wait if no matching wake arrives. It is not a substitute for
an independently managed recurring schedule.

<a id="integration-patterns"></a>
<a id="cicd-pipeline"></a>
<a id="github-webhooks"></a>

## A complete CI continuation

The operator asks an agent to fix a build and verify CI. The agent records the
objective in a WorkItem, starts the run, ensures an event path is active (such
as an MCP subscription for that pull request or an Inbox webhook for the
repository), and records an external wait with a fallback deadline. When a
wake arrives, the agent reads its Inbox, checks the actual run and commit
revision through its tools, and acknowledges the reviewed Inbox entries. Once
the run has finished, it clears the wait blocker and either inspects the
failure within the approved scope or checks the remaining acceptance criteria
before completing the objective.

No step requires the operator to keep a client window open while the daemon
continues running. A stopped daemon or interrupted process is a separate
recovery case; see [Context continuity](./context-continuity.md).

<a id="security-model"></a>
<a id="reset-callback-token"></a>
<a id="cancelling-triggers"></a>

## Access and authority

Inbox webhook URLs contain capability secrets. Possession allows delivering
events to that endpoint, so keep them out of public reports, chat transcripts,
and source control. The URL does not grant the sender operator authority, and
every Inbox entry or server hint remains untrusted external evidence
(`integration_signal`). Rotate or revoke a webhook URL when access should end,
rather than using revocation as routine wait cleanup.

<a id="agent-stop-auto-revocation"></a>

Stopping an agent pauses wake handling without revoking its built-in Inbox
webhooks; revoke a webhook explicitly to stop deliveries. Deleting an agent
removes its Inbox entries and webhooks and cancels its active MCP subscription
workers. Revoking connector access stops subscriptions that depend on that
connector. See [Connect external events](../guides/connect-external-events.md)
and [Events and timers reference](../reference/events-and-timers.md) for
lifecycle details.

<a id="see-also"></a>

## Next steps

- [Connectors and access](./connectors-and-access.md)
- [Official connector catalog](/connectors/)
- [Receive external events in the Event Inbox](../guides/connect-event-inbox.md)
- [Connect MCP event sources and tools](../guides/connect-mcp-event-sources.md)
- [Connect external events](../guides/connect-external-events.md)
- [Schedule one-time or recurring work](../guides/schedule-agent-work.md)
- [Events and timers reference](../reference/events-and-timers.md)
- [HTTP control plane reference](../reference/http-control-plane.md)
- [Wake and continuation specification](../spec/wake-and-continuation.md)
