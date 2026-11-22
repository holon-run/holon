---
title: "RFC: MCP Tasks Protocol MVP"
date: 2026-10-24
status: experimental
---

# MCP Tasks Protocol MVP

## Scope

This records two implementation gates for the extension discussion: validate
an existing protocol/SDK, then exercise fake CI through the runtime's existing
command-task wait path. It is not approval of a public plugin contract or a
roadmap commitment.

The runtime currently exposes built-in tool dispatch and external waiting,
but not a general MCP extension host. Existing boundaries remain unchanged:

- [Tool surface layering](tool-surface-layering.md): stable capabilities do
  not depend on the origin of an arriving message.
- [Waiting plane](waiting-plane-and-reactivation.md): waiting is not command
  execution or high-level work identity.
- [Runtime transition commit contract](runtime-transition-commit-contract.md):
  durable state precedes effects and notifications.

An open-issue search for MCP on 2026-10-24 returned #2904 (OpenAI Agents API
northbound compatibility), not an existing general MCP host implementation.
The experiment therefore lives outside `src/` and introduces no runtime API,
configuration schema, ingress grant or scheduling transition.

## Experiment

[`examples/mcp-tasks-mvp`](../../examples/mcp-tasks-mvp/README.md) is an
independently locked Cargo package. `make mcp-tasks-mvp` runs real child-process
stdio tests using the official Rust SDK on both sides.

Pin `rmcp` to `3.7.0`, MCP to `2026-07-28`, and use the official
`io.modelcontextprotocol/tasks` extension. Current terminal task results are
embedded in `tasks/get`; do not combine this revision with older examples
using `tasks/result` or a legacy initialization handshake.

The fixture implements ordinary `ci.get` and `ci.watch` tools. The latter
binds a full fake-CI run identity and returns a standard task handle.
Application idempotency and resource identity are tool arguments, not custom
JSON-RPC methods. A background observer reads a test-controlled local file.

SQLite state is fixture-owned. The SDK's supplied in-memory `TaskManager`
cannot by itself satisfy process restart recovery, so the fixture implements
the standard task handlers against a small durable repository. This is not
a proposal to use that repository inside Holon.

The acceptance suite covers normal completion, already-terminal CI failure,
lost creation reply after commit, duplicate/conflicting registration, process
restart, retained results, cancellation and two-task isolation, stale resource
identity, timeout during downtime, and capability/argument errors.

## Runtime vertical slice

`make mcp-tasks-wait-mvp` additionally builds an experimental observer command
and runs four opt-in integration tests against a real `RuntimeHost` with a
scripted provider. The provider invokes the actual `ExecCommand` and `WaitFor`
tools. A running observer is promoted into a Holon command task owned by the
original WorkItem; **that Holon ID**, not the MCP ID, is the wait resource.

The observer is an ordinary trusted local command. It hosts an official MCP
client, launches the fixture over real stdio, and polls `tasks/get` without
model turns. Its terminal JSON carries the detailed MCP task and CI result.
Canonical command-task settlement then supplies the `task_result` evidence to
Holon's existing admission/continuation path. Production scheduling, source
classification, and tool registration remain unchanged.

Tests release fake CI only after the wait is durably active. They assert one
canonical result satisfying that exact wait, the original WorkItem resuming in
a new turn, full CI identity/conclusion reaching the provider, CI failure
remaining failure, command cancellation resisting a late local CI update, and
an unrelated CI result not waking the target wait. They do not prove all
exactly-once or stale-evidence properties of a future extension host.

The protocol suite's client/server restart test concerns its fixture DB only.
The runtime slice does not implement or verify Holon restart, MCP reconnect,
lost-create-reply recovery in the observer, remote cancellation propagation,
wait replacement, or duplicate-result injection. Cancelling a Holon command
must not be presented as cancelling a remote CI run.

## Decision boundary

Passing these gates establishes SDK/stdio/Tasks feasibility for a **local
trusted fixture**, plus command-mediated `WaitFor` continuation for the tested
cases. It does not establish a production MCP extension host, general
exactly-once continuation, plugin permission enforcement, safe untrusted
execution, production retention, live GitHub integration, or the original
installation and maintenance UX.

A production extension integration still must persist extension identity,
task ID, wait scope and generation **before** external effects; reconcile lost replies;
validate current grants and evidence; and enter through canonical admission.
Task completion is evidence, not authority to wake an arbitrary execution.
Existing default external ingress must not be revoked to implement a wait.

No live subscriptions, credentials or third-party extensions are involved in
this experiment. Downloaded build dependencies are ordinary Cargo dependencies.

## Primary references

- [Official Rust SDK](https://github.com/modelcontextprotocol/rust-sdk)
  (`rmcp` 3.7.0: `tests/test_task.rs`, `src/model/task.rs`,
  `src/service/client.rs`, `src/task_manager.rs`).
- [MCP 2026-07-28](https://modelcontextprotocol.io/specification/2026-07-28).
- [Official Tasks extension](https://modelcontextprotocol.io/extensions/tasks/overview).

The executable compatibility assertions, rather than claims about an
unversioned `latest` document, are the acceptance evidence for this gate.
