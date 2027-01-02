---
title: "Reference: CLI commands, config, and runtime APIs"
summary: Current-contract reference for Holon's CLI commands, runtime configuration, HTTP control plane, and tool schemas.
order: 40
---

# Reference: CLI commands, config, and runtime APIs

Reference pages describe Holon's current public surface as it actually behaves —
not as it is planned or promised. They are verified against the compiled runtime
(`holon --help`, `holon config schema`, route inventory) where applicable, and
pages that document a tool or feature name their maintenance source. They are
the authoritative single source of truth for syntax and options.

## What is covered

- **Command-line interface:** Command tree, flags, parameters, and exit codes.
- **Configuration:** Configuration files, schema validation, and environment variables.
- **HTTP control plane:** REST endpoints, authentication tokens, and payload definitions.
- **Models & tools:** Provider catalogs, model support, and built-in tool schemas.

Tutorials and step-by-step instructions belong in [Guides](/guides/). Internal engine mechanics belong in [Runtime specs](/spec/).

> **Stability note:** The runtime is pre-1.0. CLI shapes, config keys, and HTTP
> endpoints may change without prior notice. Each reference page records the
> version it was last regenerated against where applicable. See the repository
> [RFC index](https://github.com/holon-run/holon/tree/main/docs/rfcs) for design direction and stability status.

## Hand-written pages vs generated baselines

Hand-written pages are verified against a runtime artifact and record the
version they were last checked against. Generated pages and machine-readable
baselines are refreshed from source instead of edited here.

| Page | Source of truth | Refresh |
|---|---|---|
| `cli.md` | `holon --help` | regenerate when the command tree changes |
| `configuration.md` | `holon config schema`, `holon config list` | re-verify when config keys change |
| `http-control-plane.md`, `http-control-plane-*.md` | Axum route tree, OpenAPI 3.1 schema (`openapi.json`) | re-verify when routes or payloads change |
| `models.md` | generated from `crates/holon-model-catalog/src/lib.rs` | `cargo run --bin holon-docgen -- models > docs/website/reference/models.md`, then `python3 docs/website/.tools/sync-generated-pages.py` |
| `*-inventory.md`, `*-inventory.json` | generated JSON baselines | `make snapshots-refresh`, then review the diff |

<!-- INDEX:START -->

- [CLI reference](./cli.md)
  Find commands, flags, and examples by task. The command tree is based on v0.61.0.
  <!-- mdorigin:index kind=article -->

- [CLI: Agents](./cli-agents.md)
  CLI commands and key flags for creating, discovering, running, observing, messaging, and managing Holon agents.
  <!-- mdorigin:index kind=article -->

- [CLI: Tasks, queues, and timers](./cli-tasks.md)
  CLI commands for agent queues, background tasks, WorkItems, timers, and multi-turn runs.
  <!-- mdorigin:index kind=article -->

- [CLI: Workspaces and worktrees](./cli-workspace.md)
  CLI commands for inspecting and switching agent workspaces and managing worktrees.
  <!-- mdorigin:index kind=article -->

- [CLI: Connectors, events, and inbox](./cli-connectors.md)
  CLI commands for connector configuration and packages, runtime events, agent inbox operations, and connector tool calls.
  <!-- mdorigin:index kind=article -->

- [CLI: Runtime, daemon, and profiles](./cli-runtime.md)
  CLI commands and key flags for connection profiles, remote CLI access, daemon management, the HTTP server, TUI, and debug utilities.
  <!-- mdorigin:index kind=article -->

- [CLI: Models, configuration, and memory](./cli-models.md)
  CLI commands for model selection, providers, credentials, runtime configuration, onboarding, memory search, and offline manuals.
  <!-- mdorigin:index kind=article -->

- [CLI contract inventory](./cli-contract-inventory.md)
  First-pass stability inventory for Holon's command-line parameters, outputs, and follow-up contract work.
  <!-- mdorigin:index kind=article -->

- [CLI stability policy](./cli-stability-policy.md)
  Support policy for Holon's command-line surfaces and machine-readable output contracts.
  <!-- mdorigin:index kind=article -->

- [CLI exit codes](./cli-exit-codes.md)
  Exit-code and stream-routing contract for Holon's command-line interface.
  <!-- mdorigin:index kind=article -->

- [Configuration](./configuration.md)
  Holon configuration files, keys, credentials, environment variables, and diagnostics.
  <!-- mdorigin:index kind=article -->

- [Configuration: Models and providers](./configuration-models.md)
  Model routes, provider setup and OAuth login, catalog overrides, and per-agent model selection.
  <!-- mdorigin:index kind=article -->

- [Configuration: Credentials](./configuration-credentials.md)
  Credential profiles, CLI imports, OAuth login profiles, and provider environment variables.
  <!-- mdorigin:index kind=article -->

- [Configuration: Security and HTTP](./configuration-security.md)
  Authentication, session lifetimes, CORS and origin protection, and HTTP addressing for the control API.
  <!-- mdorigin:index kind=article -->

- [Configuration: Connectors](./configuration-connectors.md)
  Connector instances, agent access grants, and migration from legacy bindings.
  <!-- mdorigin:index kind=article -->

- [Configuration: Runtime](./configuration-runtime.md)
  Daemon storage, retention, resource safeguards, observability, TUI, and web tool settings.
  <!-- mdorigin:index kind=article -->

- [Configuration: Agents](./configuration-agents.md)
  Agent execution controls, template sources, Decision subsystem, subagent maintenance, and ACP harnesses.
  <!-- mdorigin:index kind=article -->

- [HTTP control plane](./http-control-plane.md)
  Find HTTP endpoints by task and check authentication requirements and trust boundaries.
  <!-- mdorigin:index kind=article -->

- [HTTP: Agents](./http-control-plane-agents.md)
  HTTP endpoints for inspecting agents, reading briefs and event streams, and creating, repairing, or deleting agents.
  <!-- mdorigin:index kind=article -->

- [HTTP: Messages, queues, and operator bindings](./http-control-plane-messages.md)
  HTTP endpoints for public enqueue, prompts, send and invoke, cross-node delivery, queue operations, message shapes, and operator transport bindings.
  <!-- mdorigin:index kind=article -->

- [HTTP: Tasks, work items, and timers](./http-control-plane-tasks.md)
  HTTP endpoints for command tasks, durable work items, and agent timers.
  <!-- mdorigin:index kind=article -->

- [HTTP: Inbox, webhooks, and callbacks](./http-control-plane-inbox.md)
  HTTP endpoints for the agent Event Inbox, inbox webhooks, MCP subscriptions, and webhook or callback wakeups.
  <!-- mdorigin:index kind=article -->

- [HTTP: Connectors and authorization](./http-control-plane-connectors.md)
  HTTP endpoints for connector packages and instances, OAuth authorization flows, pooled MCP sessions, and agent connector bindings.
  <!-- mdorigin:index kind=article -->

- [HTTP: Workspaces, worktrees, and desktop integration](./http-control-plane-workspace.md)
  HTTP endpoints for agent workspaces, managed Git worktrees, file reference resolution, and desktop integration.
  <!-- mdorigin:index kind=article -->

- [HTTP: Runtime, models, ACP, and Local Apps](./http-control-plane-runtime.md)
  HTTP endpoints for runtime health, configuration, diagnostics, models, ACP controls, and Local Apps.
  <!-- mdorigin:index kind=article -->

- [API contract inventory](./api-contract-inventory.md)
  Post-baseline stability inventory for Holon's HTTP control-plane API parameters, responses, and Phase 2 contract work.
  <!-- mdorigin:index kind=article -->

- [Full status deprecation](./full-status-deprecation.md)
  Deprecation and migration guide for detail=full agent status reads (#5336).
  <!-- mdorigin:index kind=article -->

- [Model tool schema inventory](./model-tool-schema-inventory.md)
  Versioned inventory for Holon's model-facing built-in tool schemas, result envelopes, and stability labels.
  <!-- mdorigin:index kind=article -->

- [Runtime status enum inventory](./runtime-status-enum-inventory.md)
  Machine-readable baseline for stable serialized runtime lifecycle and status enums.
  <!-- mdorigin:index kind=article -->

- [Workspaces and execution environments](./workspaces.md)
  Workspace, execution root, and worktree binding, switching, and isolation contracts.
  <!-- mdorigin:index kind=article -->

- [Agent templates](./agent-templates.md)
  Template catalog, selection rules, and the AGENTS.md, template.toml, and skills.toml schema used to initialize agents.
  <!-- mdorigin:index kind=article -->

- [Skills](./skills.md)
  Skill sources, CLI commands, and API endpoints for installation, enablement, updates, and verification.
  <!-- mdorigin:index kind=article -->

- [TUI](./tui.md)
  Terminal UI reference — slash commands, keyboard shortcuts, panels, and connection controls.
  <!-- mdorigin:index kind=article -->

- [Work items](./work-items.md)
  Work item fields, statuses, lifecycle operations, and the CLI and HTTP surfaces that act on them.
  <!-- mdorigin:index kind=article -->

- [Events and timers](./events-and-timers.md)
  Callback routes, delivery modes, timer fields, and explicit wait contracts.
  <!-- mdorigin:index kind=article -->

- [Observability](./observability.md)
  Trace export, protected metrics endpoints, OTLP fields, and runtime performance snapshot contracts.
  <!-- mdorigin:index kind=article -->

- [Web tools](./web-tools.md)
  WebFetch and WebSearch parameters, extract modes, search providers, truncation, and source handling.
  <!-- mdorigin:index kind=article -->

- [Image observation](./view-image.md)
  Image observation tool inputs, vision model selection, response metadata, and compatibility limits.
  <!-- mdorigin:index kind=article -->

- [Image generation](./image-generation.md)
  Image generation tool parameters, supported models, output sizes and formats, and error behavior.
  <!-- mdorigin:index kind=article -->

- [Local App reference](./local-apps.md)
  Manifest fields, browser SDK methods, event scope, and hosting limits for agent-owned apps.
  <!-- mdorigin:index kind=article -->

- [Supported Models](./models.md)
  Complete reference of all built-in models and providers supported by Holon.
  <!-- mdorigin:index kind=article -->

<!-- INDEX:END -->
