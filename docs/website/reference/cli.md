---
title: CLI reference
summary: Find commands, flags, and examples by task. The command tree is based on v0.61.0.
order: 10
---
<!-- maintenance: regenerate from `holon --help` output when commands change. Last regenerated against v0.61.0. -->

# CLI Reference

Run `holon --help` to see the commands and global options in your installed
version. For subcommand flags, run `holon <COMMAND> --help`.

| Task | Reference |
|---|---|
| Create or run an agent, send messages, or inspect output | [Agents](./cli-agents.md) |
| Inspect a queue, track a background task, or set a timer | [Tasks, queues, and timers](./cli-tasks.md) |
| Switch workspaces or create a worktree | [Workspaces and worktrees](./cli-workspace.md) |
| Bind a connector, call a tool, or subscribe to events | [Connectors, events, and inbox](./cli-connectors.md) |
| Connect remotely, manage the daemon, or start the HTTP server | [Runtime, daemon, and profiles](./cli-runtime.md) |
| Switch models, configure credentials, or search memory | [Models, configuration, and memory](./cli-models.md) |

For scripting guidance, stability levels, and support policy, see
[CLI stability policy](./cli-stability-policy.md) and
[CLI contract inventory](./cli-contract-inventory.md).
## Command Tree

```text
holon (v0.61.0)
├── context      Show the declared caller context
├── commands     Show machine-readable CLI command metadata
├── profile      Manage named remote connection profiles
│   ├── add      Add a named remote connection profile
│   ├── list     List built-in `local` and configured connection profiles offline
│   ├── show     Show metadata for one connection profile offline
│   ├── check    Probe target connectivity, authentication, and capabilities
│   ├── remove   Remove a connection profile and clear its local session
│   └── pair     Pair a new connection profile from a hidden pairing link
├── login        Authenticate a remote OIDC profile (loopback or `--device`)
├── whoami       Query the real server identity for the selected profile
├── logout       Revoke the selected profile's Holon Session and clear local copy
├── docs         Read versioned embedded Holon operational manuals offline
├── serve        Start HTTP control plane server
├── onboard      Interactive setup wizard or secret-safe diagnostics
├── daemon       Background daemon lifecycle
│   ├── start    Start the daemon
│   ├── prepare-update Stop the daemon without altering desired auto-start state
│   ├── stop     Stop the daemon
│   ├── status   Check daemon status
│   ├── quarantine Read the last startup quarantine report, or explicitly retry one quarantined agent
│   ├── validate-startup Validate startup compatibility offline
│   ├── restart  Restart the daemon
│   └── logs     View daemon logs
├── config       Runtime configuration
│   ├── get      Read a config key
│   ├── set      Write a config key
│   ├── unset    Remove a config key
│   ├── providers Provider management
│   │   ├── headers Manage non-sensitive static headers without replacing provider settings
│   │   │   ├── set   Set static request headers for a provider or endpoint
│   │   │   └── unset Remove static request headers from a provider or endpoint
│   │   ├── set    Add/update a provider
│   │   ├── get    Show a provider
│   │   ├── list   List all providers
│   │   ├── remove Remove a provider
│   │   └── doctor Provider credential check
│   ├── credentials Credential storage
│   │   ├── set    Store a credential
│   │   ├── list   List stored credentials
│   │   ├── remove Remove a credential
│   │   ├── import Import a credential from an external CLI
│   │   └── oauth  OAuth credential flows
│   │       ├── login    Authenticate and store an OAuth credential profile
│   │       ├── start    Start a headless PKCE OAuth login session
│   │       ├── complete Complete a headless PKCE OAuth login session
│   │       ├── refresh  Refresh an OAuth credential profile
│   │       └── logout   Remove a local OAuth profile and pending login sessions
│   ├── connector  Manage connector instances and bindings (alias: mcp)
│   │   ├── add            Register or replace a connector instance
│   │   ├── sync           Materialize public tool and event schemas
│   │   ├── list           List configured connector instances
│   │   ├── show           Show a connector instance and its bindings
│   │   ├── enable         Enable a connector instance
│   │   ├── disable        Disable a connector instance
│   │   ├── approve-launch Approve or revoke launching an MCP stdio package command
│   │   ├── remove         Remove a connector instance, its bindings, and schema cache
│   │   ├── bind           Grant an agent access to the entire connector
│   │   ├── unbind         Revoke connector-wide access
│   │   ├── catalog        List connector packages published in the catalog
│   │   ├── install        Download and verify a catalog package into the local package store
│   │   ├── import         Import a custom OpenAPI 3 document into the custom package store
│   │   ├── export         Export an installed package's secret-free definition files
│   │   ├── installed      List locally installed connector packages
│   │   ├── uninstall      Remove an installed package once no instance references it
│   │   ├── upgrade        Show the upgrade diff for a package-backed instance; commit with --confirm
│   │   └── rollback       Switch a package-backed instance back to an installed older version
│   ├── models  Model catalog and discovery
│   │   ├── list    List available models
│   │   └── refresh Refresh discovered models for a provider
│   ├── migrate-model-routes  Inspect/rewrite legacy model selections
│   ├── list     List all current config
│   ├── schema   Show all config keys with types and defaults
│   └── doctor   Full system health check
├── prompt       Send a prompt to an agent (lightweight)
├── tail         Read recent briefs or bounded agent progress
├── transcript   Show conversation transcript
├── events       Read stable runtime event envelopes
│   ├── tail     Fetch a bounded page of event envelopes
│   └── stream   Stream event envelopes as newline-delimited JSON
├── queue        Inspect and manage pending agent queue entries and dispositions
│   ├── messages     List pending queue entries in dispatch order (metadata only)
│   ├── inspect      Inspect one pending queue message with diagnostics
│   ├── promote      Promote a pending message to the head of the `next` class
│   ├── inject       Request safe-point injection into the currently open turn
│   ├── discard      Discard a pending message (operator input requires `--confirm`)
│   ├── dispositions List settled degraded or dead-lettered queue dispositions
│   └── dead-letter  Manage dead-lettered queue entries
│       └── ack      Acknowledge one dead-lettered queue entry
├── task         Run a command as a background task
│   ├── list     List tasks
│   ├── run      Run a command as a managed background task
│   ├── status   Show task lifecycle status
│   ├── input    Send text input to a task
│   └── stop     Stop a task
├── work-item    Inspect and manage WorkItems
│   ├── list     List WorkItems
│   ├── get      Show a WorkItem
│   ├── create   Create a WorkItem
│   ├── pick     Pick a WorkItem as current focus
│   ├── update   Update a WorkItem
│   └── complete Complete a WorkItem
├── timer        Create, list, pause, resume, or cancel timers
│   ├── create   Create a delayed or recurring timer
│   ├── list     List active timers
│   ├── get      Show one timer by id
│   ├── pause    Pause a timer
│   ├── resume   Resume a paused timer
│   ├── edit     Edit a timer's title or trigger instruction
│   └── cancel   Cancel an active timer
├── control      [deprecated] use `holon agent start|stop|abort`
├── agent        Agent management
│   ├── list     List all agents
│   ├── get      Show canonical agent detail
│   ├── status   Show agent status
│   ├── create   Create a new agent
│   ├── rename   Rename a public self-owned agent
│   ├── repair   Retry incomplete post-create bootstrap steps
│   ├── deletion-repair Inspect or explicitly repair historical deletion limbo
│   ├── start    Start an agent
│   ├── stop     Stop an agent
│   ├── delete   Permanently delete an agent and its data
│   ├── deletions List stopped identity jobs or inspect/retry retained deletion resources
│   ├── abort    Abort current run
│   ├── reset-callback [compatibility] Rotate the external trigger callback for an agent
│   ├── trigger  Manage an agent's external trigger ingress (url/status/rotate/revoke)
│   │   ├── url     Ensure the default external trigger exists and print its wake URL
│   │   ├── status  Print sanitized external trigger status
│   │   ├── rotate  Rotate the default external trigger
│   │   └── revoke  Revoke the default or an explicit external trigger
│   ├── model    Per-agent model configuration
│   │   ├── get  Get agent model override
│   │   ├── set  Set agent model override
│   │   └── clear Clear agent model override
│   ├── acp-model Inspect or configure an ACP agent's harness model and thinking level
│   │   ├── get     Inspect an ACP agent's current model, thinking level, and choices
│   │   ├── set     Set the ACP harness model and/or thinking level override for an agent
│   │   ├── clear   Clear ACP model and/or thinking level overrides for an agent
│   │   └── refresh Probe the agent's ACP harness profile to refresh cached model and thinking choices
│   ├── send     Send a direct message to another agent as the caller agent
│   ├── invoke   Invoke an existing agent or spawn and invoke a supervised subagent
│   └── enqueue  Enqueue an internal follow-up message for an agent
├── inbox        Read and acknowledge an agent's inbox
│   ├── status   Show inbox watermarks, unread totals, and binding health
│   ├── read     Read one inbox entry or page through entries
│   ├── context  Read entries around a position in the same recorded conversation
│   ├── lookup   Look up retained deliveries by one exact business key (read-only)
│   ├── ack      Acknowledge explicit entry IDs or all entries through a position
│   ├── webhook  Manage dedicated inbox webhook capability bindings
│   │   ├── url     Print the capability webhook URL (idempotent ensure)
│   │   ├── list    List sanitized webhook bindings (no tokens)
│   │   ├── rotate  Rotate a webhook token and print the new URL
│   │   └── revoke  Revoke a webhook binding
│   ├── sub      Manage MCP event subscriptions feeding this agent's inbox
│   │   ├── add     Open or idempotently resume an MCP event subscription
│   │   ├── list    List MCP event subscriptions for this agent
│   │   ├── status  Show status and health for one MCP event subscription
│   │   ├── doctor  Diagnose MCP event subscription health (read-only)
│   │   └── remove  Remove an MCP event subscription
│   ├── subscribe  Open or idempotently resume an MCP event subscription (shorthand for sub add)
│   ├── follow     List a connector's follow templates or expand one into inbox subscriptions
│   └── follow-pr  Follow a GitHub pull request by creating or resuming narrow PR subscriptions (requires connector access)
├── connector    Discover and invoke host-managed connector tools (alias: mcp)
│   ├── list     List connector instances bound to an agent
│   ├── tools    List exposed tools on a bound connector
│   ├── call     Invoke an exposed tool through the runtime host
│   ├── sessions List active pooled MCP sessions for a connector
│   ├── session  Manage an individual connector MCP session
│   │   └── kill Terminate one active pooled MCP session by session key
│   └── restart-sessions Evict pooled MCP sessions and restart active subscription workers for a connector
├── skills         Manage skills
│   ├── catalog    List Skill Library catalog
│   ├── add        Add a skill to the library
│   ├── remove     Remove a skill from the library
│   ├── check      Check library consistency
│   ├── reconcile  Reconcile library with lock file
│   ├── list       List agent enabled skills
│   ├── enable     Enable a skill for an agent
│   ├── disable    Disable a skill for an agent
│   ├── update     Fetch and update skills from remote sources
│   ├── refresh    Rescan local roots
│   ├── install    [deprecated] Compatibility alias
│   └── uninstall  [deprecated] Compatibility alias
├── template       Read-only Agent template catalog queries
│   ├── catalog    List visible Agent templates
│   └── show       Show one template catalog entry with full detail
├── run          One-shot agent interaction
├── solve        Solve a GitHub issue or similar target
├── workspace    Workspace management (status, switch, list, repair, attach, exit, detach, worktree)
│   ├── list     List bindings or the visible daemon registry
│   ├── repair   Repair one unreferenced legacy workspace registration
│   ├── attach   Attach to an existing workspace
│   ├── exit     Exit current workspace
│   ├── detach   Detach from a workspace
│   ├── status   Show workspace state for an agent
│   ├── switch   Switch an agent's active workspace projection
│   └── worktree Managed worktree operations
│       ├── list     Show the worktree task summary
│       ├── create   Create or safely reuse a managed worktree
│       └── remove   Remove a registered worktree
├── tui          Launch interactive terminal UI
├── memory       Search runtime memory sources and fetch bounded content
│   ├── search   Search runtime memory sources
│   └── get      Fetch bounded memory content by source_ref
├── memory-index Memory indexing management
│   └── rebuild  Rebuild the memory search index
├── models-dev   models.dev snapshot refresh, validation, and audit
│   ├── refresh  Fetch the snapshot and regenerate the artifact
│   ├── validate Validate the checked-in snapshot and artifact
│   └── audit    Audit provider mappings against a snapshot
├── debug        Debug utilities
│   ├── prompt   Debug-mode prompt
│   ├── latency  Show latency metrics
│   ├── performance  Show performance metrics
│   ├── trace    Show end-to-end trace by id or search
│   ├── runtime-db   Runtime database audit, retention, and maintenance
│   │   ├── agent-relations Report or backfill canonical agent relation records
│   │   ├── audit    Audit runtime database invariants
│   │   ├── retention Run retention cleanup on old database records
│   │   ├── compact  Compact the runtime database
│   │   ├── wait-final-brief-publication Prepare or apply a repair for WaitFor final brief publication linkage
│   │   ├── turn-settlement Audit or apply a fingerprint-fenced historical Turn settlement repair
│   │   └── conversation-input-assignment-rollback Preflight or rollback v66 repair marker
│   ├── scheduler-recovery  Inspect/apply scheduler recovery
│   └── scheduler-fixture Generate scheduler fixture data
└── help         Print help
```

> **Note:** This reference is maintained from the checked CLI snapshot. If you
> are running a source build from `main`, some commands or flags may differ.
> Always run `holon --help` and `holon <COMMAND> --help` for the live command
> reference of your installed version.

## Common Workflows

- <a id="agent-output-observation"></a>[Agent output observation](./cli-agents.md#agent-output-observation)

- <a id="connection-profiles-and-remote-cli"></a>[Connection profiles and remote CLI](./cli-runtime.md#connection-profiles-and-remote-cli)
- <a id="quick-one-shot"></a>[Quick one-shot](./cli-agents.md#quick-one-shot)
- <a id="create-and-use-an-agent"></a>[Create and use an agent](./cli-agents.md#create-and-use-an-agent)
- <a id="template-catalog"></a>[Template catalog](./cli-agents.md#template-catalog)
- <a id="agent-discovery-relation-filters-and-lineage-tree"></a>[Agent discovery: relation filters and lineage tree](./cli-agents.md#agent-discovery-relation-filters-and-lineage-tree)
- <a id="agent-lifecycle"></a>[Agent lifecycle](./cli-agents.md#agent-lifecycle)
- <a id="agent-messaging-invocation-and-internal-enqueue"></a>[Agent messaging, invocation, and internal enqueue](./cli-agents.md#agent-messaging-invocation-and-internal-enqueue)
- <a id="model-selection"></a>[Model selection](./cli-models.md#model-selection)
- <a id="modelsdev-provider-mapping"></a>[models.dev provider mapping](./cli-models.md#modelsdev-provider-mapping)
- <a id="memory-search-and-source-fetch"></a>[Memory search and source fetch](./cli-models.md#memory-search-and-source-fetch)
- <a id="memory-index-management"></a>[Memory index management](./cli-models.md#memory-index-management)
- <a id="debug-utilities"></a>[Debug utilities](./cli-runtime.md#debug-utilities)
- <a id="daemon-management"></a>[Daemon management](./cli-runtime.md#daemon-management)
  - <a id="machine-readable-output"></a>[Machine-readable output](./cli-runtime.md#machine-readable-output)
  - <a id="persistent-serve-options"></a>[Persistent serve options](./cli-runtime.md#persistent-serve-options)
- <a id="onboarding"></a>[Onboarding](./cli-models.md#onboarding)
- <a id="configuration-inspection"></a>[Configuration inspection](./cli-models.md#configuration-inspection)
- <a id="embedded-manuals"></a>[Embedded manuals](./cli-models.md#embedded-manuals)
- <a id="credential-setup"></a>[Credential setup](./cli-models.md#credential-setup)
- <a id="connector-configuration"></a>[Connector configuration](./cli-connectors.md#connector-configuration)
- <a id="connector-packages"></a>[Connector packages](./cli-connectors.md#connector-packages)
- <a id="custom-provider"></a>[Custom provider](./cli-models.md#custom-provider)
- <a id="http-server"></a>[HTTP server](./cli-runtime.md#http-server)
- <a id="queue-management"></a>[Queue management](./cli-tasks.md#queue-management)
- <a id="background-tasks"></a>[Background tasks](./cli-tasks.md#background-tasks)
- <a id="workitems"></a>[WorkItems](./cli-tasks.md#workitems)
- <a id="timers"></a>[Timers](./cli-tasks.md#timers)
- <a id="workspace-management"></a>[Workspace management](./cli-workspace.md#workspace-management)
- <a id="events"></a>[Events](./cli-connectors.md#events)
- <a id="agent-inbox"></a>[Agent inbox](./cli-connectors.md#agent-inbox)
- <a id="connector-tools"></a>[Connector tools](./cli-connectors.md#connector-tools)
- <a id="terminal-ui"></a>[Terminal UI](./cli-runtime.md#terminal-ui)
- <a id="multi-turn-tasks"></a>[Multi-turn tasks](./cli-tasks.md#multi-turn-tasks)

## Key Options Reference

- <a id="holon-run-options"></a>[`holon run` options](./cli-agents.md#holon-run-options)
- <a id="holon-serve-options"></a>[`holon serve` options](./cli-runtime.md#holon-serve-options)
- <a id="holon-daemon-start-options"></a>[`holon daemon start` options](./cli-runtime.md#holon-daemon-start-options)
- <a id="holon-agent-create-options"></a>[`holon agent create` options](./cli-agents.md#holon-agent-create-options)
- <a id="holon-solve-options"></a>[`holon solve` options](./cli-agents.md#holon-solve-options)

## See Also

- [Configuration Reference](/reference/configuration.md) — Config keys and credential management
- [HTTP Control Plane](/reference/http-control-plane.md) — HTTP API design philosophy
- [Getting Started](/getting-started/first-agent.md) — Setup tutorial
- [Guides](/guides/) — Task-oriented workflows and verification steps
