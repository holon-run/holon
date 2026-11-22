---
title: "RFC Draft: MCP Event Plugin Contract"
date: 2026-11-08
updated: 2026-11-22
status: draft
---

# MCP event plugins: use the Events extension

**Decision proposed:** an event plugin is an MCP server that exposes event types and delivers individual occurrences. Holon is the MCP client. The plugin does not implement a Holon mailbox, notification policy, consumer ACK or wait matcher. Those belong to the [Holon event inbox](holon-event-inbox.md). This revises the private wire contract in the worktree experiment; neither RFC describes a shipped feature.

The wire reference is [SEP-3415](https://modelcontextprotocol.io/seps/3415-events-extension) and the [Events extension, Beta specification at `c77b843`](https://github.com/modelcontextprotocol/ext-events/blob/c77b84395eff0ae32f53b0516c2214fe276ed050/specification/beta/events/events.mdx). Pin a compatible revision for interop tests. MCP Tasks, MCP resource subscriptions and ordinary `tools/call` are not the event protocol.

## Discovering scope is not granting access

1. At install or reconnect, inspect `server/discover` for `io.modelcontextprotocol/events`. If absent, do not call `events/*` or silently fall back to a private protocol.
2. Page through `events/list`. For each event, record its `name`, `inputSchema` (subscription arguments), `payloadSchema` (event data), and advertised `delivery` modes. These are what the server *can offer*. No separate Holon plugin manifest or install-time subscription is required. Rediscover on catalog change or reconnect; pause affected bindings on removal or incompatible schema change.
3. Holon separately records which installation, credential connection, event names and concrete resources the operator allows a caller to use. An argument of type `string` is not a list of accessible repositories. Intersect the descriptor, the local grant and what the upstream principal can actually read; validate arguments before opening delivery. An upstream refusal is a subscription error, not a reason to switch accounts.

For example, an adapter may advertise `github.issue.opened` with a required string argument `repo`. The event name and argument are adapter-defined, not reserved by MCP. A grant for `holon-run/holon` allows `{ "repo": "holon-run/holon" }`, not another repository, `*` or an omitted repository. An indefinite stream of new issues in **one** repo is a standing subscription, not an indefinite wait. No global repository discovery or arbitrary predicate language is required.

## Binding when two plugins overlap

Event names are local to a server. Resolve against eligible **installed instance + connection + grant**, not the name alone. One candidate can be bound automatically. With none, return unavailable; with several, return `ambiguous_source` and safe candidate handles without opening any delivery. The caller can select one, or an operator can preconfigure an exact route. No install-order winner, silent failover, or implicit fan-out. Even two instances of the same plugin can see different accounts.

Persist the selected binding and its generation. Repeating the same agent subscription on that binding is idempotent. An explicit second binding is a different subscription with its own receipts and cursor. Replacement, regrant or incompatible changes that alter identity require an explicit new binding/generation; fence the old one. A plugin update does not rewrite existing routing decisions.

## Standing subscription versus `WaitFor`

| Intent | Holon operation (proposed) | What crosses the MCP boundary |
| --- | --- | --- |
| Follow every new issue in one repo | Create an agent-owned subscription; list/status/remove it without a WorkItem. | Holon opens one supported delivery mode for the bound `(name, arguments)`. The plugin is not told who is waiting. |
| Wait for the next matching inbox entry | `WaitFor(wake=external, resource=<opaque local wait resource>, delivery=…)`; the resource identifies an exact subscription generation, local position and optional exact subject. | Nothing. This is a host wait, not `events/subscribe`, a wildcard, or an MCP task. |
| Read or finish processing | Read the local entry; explicitly acknowledge consumption in Holon. | Nothing. The agent does not run a plugin CLI or advance an MCP cursor. |
| Stop following | Disable the local binding and retire its waits; keep prior entries under local retention policy. | Cancel the stream, stop the poll worker, or call `events/unsubscribe` for a webhook. |

## Delivery and receipt

The host chooses only from the modes **advertised for this event** and permitted by deployment policy. There is no universal `events/subscribe` preflight. A callback-free deployment can use a stream or poll; a webhook-only event is unavailable there. No silent downgrade from replay-required to best effort.

| Mode | Establishment and delivery | Durable receipt and recovery |
| --- | --- | --- |
| Stream (`push`) | Holon opens `events/stream` with name, arguments and optional cursor. Route `notifications/events/active`, `/event` and `/heartbeat` by the parent stream request; close/cancel to stop. | Notifications have **no per-event response**. Checkpoint a safe cursor only after preceding receipts commit. On disconnect, reopen with the committed cursor if replayable. |
| Poll (`poll`) | Holon's worker calls `events/poll` with name, arguments and cursor. Initial `null` starts from now; drain `hasMore`, otherwise respect the suggested `nextPollMs` and local budget. No model polling. | Commit a returned page and its checkpoint together; retry from the previous checkpoint after a failed commit. No plugin ACK call. |
| Webhook (`webhook`) | Holon calls `events/subscribe` with `delivery.mode=webhook`, an HTTPS receiver and a signing secret. The server verifies the endpoint, then POSTs signed deliveries. Refresh before `refreshBefore` unless no expiry was granted. | For an **event POST**, return HTTP `2xx` only after durable inbox receipt, including an already-committed duplicate. Storage failure gets a retryable non-`2xx`. Lost response → same message may be retried. This is a receipt to the MCP server, not proof to GitHub or of agent consumption. |

Each occurrence carries `eventId`, `name`, `timestamp`, `data` and an optional opaque `cursor`. The data is the adapter's event payload, not necessarily a full provider webhook. Do not require plugins to buffer an agent's backlog. A plugin still owes the transport behavior for any mode it advertises (e.g. webhook retry); durable replay requires upstream history or an equivalent source, not wishful client-side retries. Missing/null cursor means no usable replay position. A reported `truncated` result or webhook `gap` becomes a visible gap, never an ordinary issue or a successful wait. A webhook cursor is a safe watermark and can include **abandoned** deliveries; it is not proof that every earlier event entered the inbox. Do not sort opaque cursors or infer completeness from timestamps.

Use a dedicated Events webhook receiver, **not** the generic agent wake callback. Before subscribing, prepare the receiver for the signed verification challenge, even before the remote subscription ID is known. Echo a verified challenge as required; this authenticates the endpoint and does not insert an event. Bind normal POSTs to the expected route, subscription and secret; verify Standard Webhooks headers over raw bytes, timestamp freshness, size and schema. Handle control envelopes separately. Protect callback credentials, restrict egress and allowed callback destinations, and never allow data fields to supply an agent, grant, priority or wake authority.

## Example: one occurrence, two independent outcomes

1. An authorized agent chooses installation `github-work`, event `github.issue.opened`, repo `holon-run/holon`. Holon returns local handle `S`; for a local plugin it might open `events/stream` on stdio.
2. Issue 42 opens. The plugin emits one occurrence. Holon commits entry `E` under `S`, its receipt and checkpoint; no waiting model is needed. If a matching wait exists, Holon admits **that continuation only**. Otherwise `E` remains available for normal notification and reading.
3. The agent reads `E` and later ACKs it locally. Neither action sends an MCP message. With webhook instead of stream, there would have been an HTTP response in step 2, not step 3.

## Migration and verification boundary

The poll-only worktree MVP speaks MCP `2026-07-28` over local stdio:
`server/discover` → paged `events/list` → `events/poll`. A replayable test
plugin exposes `issue.opened` for one concrete repository. The host supplies a
preapproved binding and opens one specific plugin installation; overlap never
causes fallback. The host checks the advertised event name and delivery mode,
and the fixture validates its arguments. Generic JSON Schema validation,
credential/install management, catalog change handling while connected, and
other delivery modes are outside this slice.

Use `make mcp-event-inbox-mvp` (Python 3 required for the local fixture).
The fixture is not a GitHub integration and does not contact external services.

The [stdio fixture](../../examples/mcp-tasks-mvp/src/events.rs), [host matcher](../../examples/mcp-tasks-mvp/src/event_host.rs) and [RuntimeHost bridge tests](../../tests/mcp_events_wait_bridge.rs) exercise the **superseded** `holon.events/0.1` tools profile. Its `ensure/read/ack` and the previously proposed `0.2` declaration are not extension methods. Keep it as evidence for exact matching and late-result fences, not as a compatibility requirement or an adapter that implements SEP-3415. The [Tasks experiment](mcp-tasks-protocol-mvp.md) remains independent.

Historical baseline (2026-11-08): `make mcp-events-wait-mvp` passed 10 stdio, 5 inbox and 3 RuntimeHost bridge tests; the Tasks regression passed 9 protocol and 4 bridge tests. Production acceptance requires new tests against the pinned Events schema: discovery with/without capability, denied repo, ambiguous pair with no network action, explicit binding, callback-free delivery without `events/subscribe`, webhook challenge/renewal/duplicate and refused commit, replay vs gap, and the [host inbox acceptance cases](holon-event-inbox.md#acceptance-cases). Start with one advertised callback-free mode and a fixture; certify other modes independently before enabling them. This draft does not authorize installation, live subscriptions or migration of AgentInbox users.
