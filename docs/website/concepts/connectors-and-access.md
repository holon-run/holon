---
title: Connectors and access
summary: How connector packages, instances, and credentials work, and why granting access does not subscribe an agent to events.
order: 45
---

# Connectors and access

A connector is an operator-managed definition that links Holon to an external
service. Through a connector, the runtime host proxies on-demand tool calls
and, for supported MCP servers, supervises inbound event subscriptions into an
agent's Inbox.

Holon supports two families of connectors:

| Connector family | Transports | Capabilities |
|---|---|---|
| MCP connectors | `stdio` (local executable), `streamable_http` (remote HTTP) | On-demand tools; inbound event subscriptions when the server advertises `io.modelcontextprotocol/events` |
| Schema-based HTTP connectors | OpenAPI, GraphQL, JSON-RPC | On-demand tools only; no inbound event subscriptions |

A [skill](./skills-and-tools.md) describes a procedure. A connector gives the
agent a way to carry it out against an external service.

## Official catalog packages and manual instances

A package describes how to connect to a service. Installing one from the
[official catalog](/connectors/) verifies its digest and pins a version. It
neither runs the package nor grants access. Register an **instance** to give
that configuration a local name and, if needed, a credential profile.

For an official MCP `stdio` package, review the command, arguments, permissions,
and credential mappings before approving launch. The process starts with a
minimal environment and declared mappings. Review changes to these settings
when upgrading or rolling back a package.

For services outside the catalog, register a manual instance. A manual
`stdio` command can inherit the host environment and skips the package
approval step. Only configure commands you trust.

## Runtime credentials and upstream permissions

When a service requires authentication, an instance can reference a named
credential profile on the host. The host applies the credential to requests
or supplies it to the connector process. Agents can use the connector without
copying the token into their shells.

Holon decides which agents can use an instance. The upstream service decides
what the credential allows, such as which repositories a GitHub token can read.

Binding an agent to a connector does not expand the upstream token's scopes.
Revoking an agent's binding stops that agent from reaching the connector
through Holon without revoking the token or OAuth consent at the upstream
provider. Conversely, when one connector uses a broad upstream token and is
bound to several agents, every bound agent can reach whatever that token allows
through the connector's tools. Keep upstream tokens narrow, and create separate
connector instances with distinct credential profiles when agents need
different upstream privilege levels.

## Agent bindings and access scope

Operators grant access explicitly per `(agent, connector)` pair, or use the
wildcard `*` when intentional runtime-wide access is required.

Under the canonical `connectors.access` model, a binding grants connector-wide
access to all tools and events declared by that connector instance. Access is
fail-closed: an agent without a binding sees no prompt catalog entry for the
connector, cannot call its tools, and cannot subscribe to its events.

If `connectors.access` is absent, Holon converts legacy `connectors.bindings`
to connector-wide grants in memory. Old tool and event lists do not restrict
access. Once `connectors.access` exists, even an empty list takes precedence.

Revoking access stops the affected agent's subscriptions and blocks new calls.
Disabling the instance affects all agents.

## Tools versus events

Tools are pull-based and on-demand. An agent calls a bound tool during a turn
to read current external state or carry out an authorized action, such as
inspecting a pull request diff or querying an API record. Both MCP connectors
and schema-based HTTP connectors expose tools.

Events are inbound notifications delivered from an MCP server that advertises
`io.modelcontextprotocol/events`. The runtime host supervises a background
`stream` or `poll` worker and commits incoming events into the target agent's
durable Inbox ledger. Schema-based HTTP connectors expose tools only, and
current Remote MCP catalog packages declare tools only.

Schema synchronization writes public tool and event definitions to a local
cache on the host so bound agents receive a prompt catalog pruned to their
accessible connectors.

## Access, subscriptions, Inbox, and wakes

Connector access grants permission to use a connector; an event subscription
starts event delivery. Granting access never opens a subscription by itself.

For example, suppose an operator registers a GitHub MCP connector with a
repository token and binds it to agent `main`. Agent `main` can now call GitHub
tools to inspect pull request `#42` and is permitted to subscribe to GitHub
events, yet nothing enters its Inbox automatically. Opening a pull request,
creating a WorkItem, or registering a `WaitFor` does not create a subscription.
Events arrive in the agent's Inbox only after an explicit subscription is
opened for pull request `#42`, such as following its activity and settled
checks.

Once a subscription is active, the host commits matching events together with
their remote checkpoints into the agent's durable Inbox ledger. Optional
`receive` and `wake` filters determine which events are stored and which
retained events may wake the agent. A binding's notify policy (`coalesced` or
`quiet`) controls whether wakes are debounced over bursts or suppressed.

Incoming Inbox entries and server-supplied hints remain untrusted external
evidence (`integration_signal`), never operator instructions. After waking, the
agent reads its Inbox, uses bound tools to check authoritative upstream state
when needed, acknowledges only the entries it has processed, and continues
within its authorized scope.

See [Events, waits, and wakeups](./events-and-waits.md) for how MCP
subscriptions, built-in Inbox webhooks, `read` and `ack`, wakes, timers, and
`WaitFor` work together.

## Next steps

- [Official connector catalog](/connectors/)
- [Events, waits, and wakeups](./events-and-waits.md)
- [Connect MCP event sources and tools](../guides/connect-mcp-event-sources.md)
- [Connect HTTP APIs as agent tools](../guides/connect-http-connectors.md)
- [Trust boundaries](./trust-boundaries.md)
- [Connector configuration reference](../reference/configuration.md#mcp-plugin-host)
