---
title: CLI reference
summary: Holon's command-line interface — verified against holon --help (v0.61.0).
order: 10
---
<!-- maintenance: regenerate from `holon --help` output when commands change. Last regenerated against v0.61.0. -->

# CLI Reference

Holon's command-line interface. All commands accept `--help` for detailed flag documentation.

For scripting guidance, stability levels, and support policy, see
[CLI stability policy](./cli-stability-policy.md) and
[CLI contract inventory](./cli-contract-inventory.md).

## Agent output observation

`holon tail --agent <id> --limit 20` retains the default JSON brief snapshot.
Opt in to persisted assistant text progress and bounded observation:

```bash
holon tail --agent child --include-progress
holon tail --agent child --include-progress --follow --timeout-ms 5000 \
  --max-events 100 --max-bytes 65536
holon tail --agent child --include-progress --follow --cursor '<checkpoint>'
```

Opt-in output is NDJSON: progress/brief/turn-status records followed by an `end`
receipt with cursor, stop reason, record count and timestamped runtime status.
Follow has a whole-operation deadline (default 5 s, maximum 30 s), record budget
(default 100, maximum 1000, excluding the final receipt), and serialized byte
budget (default 64 KiB, maximum 1 MiB, including the receipt). `--follow` alone
follows briefs; `--cursor` resumes after a conversation stream checkpoint without
replaying the initial text snapshot. Reset/gap requires a fresh snapshot.

`holon tail` accepts the top-level global `--json` flag before or after the
subcommand. The brief snapshot is a JSON array and opt-in observation is NDJSON
with or without it; nothing is wrapped in an extra envelope. When the `end`
receipt reports `stop_reason: reset_required`, the process exits with code `1`,
so a reset is detectable from the receipt or from the exit status alone.

Reads select output types, not tasks: one agent's tasks may be mixed. They do not
expose raw transcript, reasoning or tool trace, but are not an isolation or
redaction guarantee. Reads never prompt/wake/stop the observed agent or consume
task results. EOF or an `end` receipt does not mean a task completed. Use
`holon task status <TASK_ID>` (`TaskStatus` for models) for lifecycle and
`WaitFor(wake=task_result, resource=<task_id>, delivery=...)` for result re-entry.
The runtime must advertise `agents.conversation-read.v1` for opt-in observation;
the existing default brief snapshot remains available without it.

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
│   │   ├── bind           Bind an instance to an agent, optionally limiting exposure
│   │   ├── unbind         Remove all or part of an agent's binding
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

### Connection profiles and remote CLI

Named connection profiles live in `$HOLON_HOME/profiles.toml` and store only
connection metadata (canonical `scheme://host[:port]` origin, optional
`$HOLON_HOME/credentials.json` reference, per-profile LAN HTTP confirmation,
and per-creation `instance_id`). Raw tokens, pairing tickets, and session
secrets are never written to `profiles.toml`. A built-in `local` profile is
always available and cannot be overwritten or deleted.

Pass the root `--profile <NAME>` flag **before** the subcommand to route CLI
reads, writes, streams, messaging, or `tui` to a remote daemon:

```bash
# Manage profiles offline
holon profile add server https://server.example.com --credential server-token
holon profile pair lab [--session-store system|file]
holon profile list
holon profile show lab
holon profile check lab
holon profile remove lab

# Authenticate, verify identity, and sign out
holon --profile cloud login [--device] [--session-store system|file]
holon --profile lab whoami
holon --profile lab logout

# Run remote CLI commands
holon --profile lab agent list
holon --profile lab agent get worker
holon --profile lab tail --agent worker --include-progress --follow
holon --profile lab prompt --agent worker "Summarize status"
holon --profile lab agent send --from peer-a peer-b "Check status"
holon --profile lab agent invoke --from peer-a --agent peer-b "Audit PR"
holon --profile lab agent invocation <INVOCATION_ID> --wait-ms 10000
holon --profile lab agent enqueue --agent peer-b "Continue verification"
```

- **Profile management (`holon profile`):** `add NAME URL [--credential <CREDENTIAL_PROFILE>]`
  registers a profile; `list` and `show NAME` inspect metadata offline;
  `check NAME` probes connectivity, `/api/auth/method` discovery, auth, and
  required handshake capabilities without starting a local daemon; `remove NAME`
  deletes the profile and clears its local session while preserving shared
  credentials in `credentials.json`; `pair NAME [--session-store system|file]`
  reads a one-time pairing link (`<origin>/login#pair=<ticket>`) via hidden
  terminal input, confirms the normalized target (and LAN HTTP risk if
  applicable), and redeems it through `POST /api/auth/pairing/redeem/native`.
  Root `--profile` cannot be combined with `holon profile` subcommands.
- **OIDC login (`holon --profile NAME login`):** Authenticates against an
  `auth.mode = "oidc"` server with a configured `redirect_uri`. By default, the
  CLI opens a browser and binds an ephemeral loopback callback on `127.0.0.1`;
  `--device` uses cross-device browser authorization for SSH or headless
  terminals without opening a browser or binding a port. The server advertises
  support via `native_oidc_loopback` and `device_login` on `GET /api/auth/method`.
  `login` refuses `local` and static-token profiles.
- **Identity and logout (`whoami`, `logout`):** `whoami` queries the server's
  actual authenticated identity (`GET /api/auth/session/me`). `logout` attempts
  remote session revocation (`POST /api/auth/session/logout`) and removes the
  local session copy as separate steps; even if remote revocation fails, the
  local copy is cleared with a warning. `logout` never modifies static tokens
  or other profiles.
- **Shared session store:** Sessions are isolated per
  `(HOLON_HOME, profile, canonical origin, instance_id)` so profiles never
  cross-use sessions and recreating a removed profile does not inherit an old
  session. System secure storage (macOS Keychain or Linux Secret Service) is
  used by default and never silently degrades to a file. Opt in explicitly to
  the restricted file store (`$HOLON_HOME/sessions.json`, mode `0600`) via
  `--session-store file`, `[session_store] backend = "file"` in
  `profiles.toml`, or `HOLON_SESSION_STORE=file`. Same-user CLI and TUI
  processes share login per profile without copying secrets to env vars,
  `AgentHome`, or workspaces.
- **Remote targeting and compatibility rules:**
  - Single-agent remote commands require an explicit target (`--agent`,
    `<AGENT_ID>`, or `--from`) and reject `self`.
  - Remote `prompt` runs as the profile's authenticated operator principal.
    When a local caller declaration (`HOLON_CALLER_AGENT_ID`) is present, it is
    recorded only as trace metadata and never authenticates the prompt or
    switches identity. With such a declaration, the CLI first verifies that the
    daemon can confirm prompt provenance (matching clean Git build, or stable remote
    daemon `>= 0.66.0`); otherwise the prompt is not sent.
  - Remote `agent send` and `agent invoke` accept an explicit `--from <ID>`,
    which names the sender or delegator resolved on the remote daemon while the
    authenticated profile principal is audited separately. For an existing
    target, omitting `--from` sends a cross-node message or invocation from the
    authenticated profile principal instead of falling back to a local caller:

    ```bash
    holon --profile lab agent send peer-b "Record this"
    holon --profile lab agent invoke --agent peer-b "Reply with the status"
    holon --profile lab agent invocation <INVOCATION_ID>
    ```

    Cross-node send rejects `--from self` and peer routing, correlation, or
    idempotency options. Cross-node invoke without `--from` accepts only an
    existing target and returns an `invocation_id`; an invoke with explicit
    `--from` keeps the agent-to-agent path and returns a task handle. For a
    principal-bound invocation, wait separately with
    `holon --profile lab agent invocation <INVOCATION_ID> --wait-ms <MS>`.
    `--new-subagent` and `--reply-timeout-ms` still require explicit `--from`.
    `agent invocation` works only with a nonlocal `--profile` and the same
    authenticated principal: unknown, unauthorized, deleted, or recreated
    targets have no available handle. `--wait-ms` polls in the foreground up to
    the budget, leaves `status` as `pending` on timeout, and never resends work
    or cancels it; a `replied` result is a response, not proof that the
    requested work finished.
  - Remote `agent enqueue` requires explicit `--agent` and checks
    `GET /api/control/runtime/status` before sending any write: the remote
    daemon must report `control_protocol_version >= 1` and product compatibility
    with `>= v0.64.0-beta.20261224` (or `> 0.64.0` / an exact build match);
    older builds are rejected before delivery.
  - Purely static commands (`docs`, `commands`, `config schema`) stay local
    without contacting the network even when `--profile` is set.
- **Local-only rejections (exit code `2`):** Commands that manage local
  processes, local SQLite databases, local secrets, or ambiguous relative
  daemon-interpreted paths are rejected with exit code `2` before reading local
  files, databases, secrets, or opening network connections. Representative
  examples include `context`, `serve`, `onboard`, `run`, `solve`,
  `memory-index rebuild`, `models-dev *`, `events tail --offline`,
  `daemon start|restart|prepare-update|logs|validate-startup` (and bare
  `daemon quarantine` without `--retry`), `debug latency|runtime-db *|scheduler-*`,
  `config get|list|doctor|web-providers|models refresh|providers doctor`,
  `config credentials --offline|oauth|import|set --package`, and relative paths
  on `workspace attach|repair|switch --path`, `workspace worktree create|remove --path`,
  `task run --workdir`, `skills add|install` (without `--remote`), and
  `config connector import --file`.
- **Transport and retry safety:** Profile URLs require bare origins only
  (`scheme://host[:port]`; paths, userinfo, query strings, fragments, `0.0.0.0`,
  and `::` are rejected). Requests and reconnects pin validated DNS IPs, require
  per-profile confirmation for plaintext LAN HTTP, refuse HTTP redirects without
  forwarding credentials, never fall back to the local socket or local config,
  and never automatically retry interrupted non-idempotent writes.

### Quick one-shot

```bash
holon run "Explain Rust ownership"
holon run --json "List files"                          # JSON output
holon run --authority-class external-evidence "User query"  # set authority class
```

### Create and use an agent

```bash
holon agent create reviewer --template code-reviewer
holon agent create reviewer-acp --driver acp --harness-profile antigravity --acp-model <MODEL>
holon agent repair reviewer
holon run --agent reviewer "Review src/runtime/turn.rs"
```

### Template catalog

```bash
holon template catalog
holon template show user_global:code-reviewer
```

`holon template catalog` returns the same read-only catalog as
`GET /templates/catalog`: user-global library entries plus synced remote
sources, with the hidden builtin `holon-default` excluded. `holon template
show <catalog_id>` returns one entry's detail from
`GET /templates/catalog/{catalog_id}`. Both commands only read; they do not
sync, install, remove, or create agents.

### Agent discovery: relation filters and lineage tree

Holon exposes two complementary Agent query commands aligned with the canonical lineage and supervision axes:

```bash
# Default hot roster (all independent agents + currently hot supervised children)
holon agent list

# Include still-alive non-hot visible entries (excludes deleted/retired)
holon agent list --all

# Direct canonical lineage children (same source as `agent tree`; never returns supervision-only children)
holon agent list --parent reviewer
holon agent list --parent self --all

# Direct supervision children (non-recursive; always includes alive idle/non-hot supervised children)
holon agent list --supervisor reviewer
holon agent list --supervisor self --output text

# Canonical operator lineage tree across all active agents (operator mode only)
holon agent tree
holon agent tree --output text
```

- `holon agent list [--parent <AGENT_ID>] [--supervisor <AGENT_ID>] [--all] [--output auto|json|text]` queries `GET /api/agents/list` using explicit `lineage_parent`, `supervisor_id`, and `all` query parameters:
  - `--parent <AGENT_ID>` (`self` in agent mode) matches **canonical lineage parent only** (`lineage_parent`), keeping the same lineage source as `holon agent tree` and never returning supervision-only children.
  - `--supervisor <AGENT_ID>` (`self` in agent mode) matches **direct supervision children only** (`supervisor_id`), is non-recursive (even for root agents), and includes alive non-hot/idle supervised children instead of dropping them via hot-roster filtering.
  - `--all` includes still-alive visible entries outside the default hot roster within the caller's existing read authorization; deleted/retired identities are never returned.
  - Both human (`--output text` or interactive TTY) and JSON (`--json`, `--output json`, or non-TTY default) outputs use the same relationship fields (`attachment`, `lineage_parent`, `supervisor`, `folded_subagents`) and total count.
- `holon agent tree [--output auto|json|text]` reads `GET /api/control/agents/tree` and returns the canonical recursive `AgentTreeProjection` (`{ "roots": [...] }`) in JSON mode or an indented tree in text mode. It is restricted to operator mode and explicitly rejected in agent mode.
- Observer clients that need the folded-drawer roster pagination projection keep using `GET /api/agents/{agent_id}/subagents` (`filter=folded|active|all`); there is no standalone `holon agent subagents` CLI command.

### Agent lifecycle

```bash
holon agent start reviewer
holon agent stop reviewer
holon agent abort reviewer
holon agent delete reviewer --yes
```

> **Deprecated:** The `holon control` command has been replaced by
> `holon agent start`, `holon agent stop`, and `holon agent abort`.
> The old `control` command is kept for backward compatibility only; see
> [CLI stability policy](./cli-stability-policy.md#deprecated-holon-control)
> for the compatibility and removal criteria.

`holon agent delete` permanently removes an agent and its associated data.
Pass `--dry-run` for a read-only preview without writing, fencing, or waking
the target (safe cleanup preflight by default, force-delete impact preview with
`--force`, or policy-migration preflight with `--resolve migrate-handoff-policy`;
cannot be combined with `--wait` or `--timeout`).
Pass `--cascade-supervised-children` (legacy alias `--cascade-private-children`)
to also remove attached supervised child agents (`Active` or `CleanupRequired`
supervision with `SupervisionAttached` lifecycle; independent agents are never
cascaded even if they retain lineage),
`--archive` to export private history and AgentHome before cleanup, and `--wait`
to block until the deletion job completes. It requires `--yes` in
non-interactive mode (unnecessary with `--dry-run`).

Pass `--force` to explicitly force-delete any non-default agent through
control-plane admission; the configured default agent and default-kind targets
remain forbidden. Before aborting any live turn, the runtime validates target
eligibility, cascade requirements, existing-job policy conflicts, confirmation
scope, and non-abortable live blockers, so a rejected request never stops work.
Force delete cancels unexpired sleep, timers, queued wakes or inputs, and open
waits, archives user deliverables by default (`--no-archive` opts out; cannot
combine with `--archive`), and writes a durable
`agent_force_delete_requested` audit record queryable via
`holon agent deletions --deletion-id <JOB>`. Preview first with
`holon agent delete <AGENT_ID> --force --dry-run` to inspect impact and obtain
a scope-bound `confirmation_token`, then execute with
`--force --expected-incarnation <N> --yes --reason <REASON>` and optional
`--confirmation-token <TOKEN>` (interactive runs preview and bind confirmation
automatically; widened descendants or pending impact invalidate the token and
require a fresh preview). Non-interactive `--force --yes` requires
`--expected-incarnation <N>`.

If a force-delete job reaches its logical terminal state while physical cleanup
cannot be proven (for example, retained residue or a blocked phase), it parks in
`quarantined` rather than being rescheduled automatically. Unlike
`needs_attention` (a stopped deletion waiting on an operator ownership or
cleanup decision before continuing), a `quarantined` job is logically terminal:
the identity is no longer admitted and is hidden from the normal roster, while
blocker evidence stays durable for operator recovery. For stopped or stuck
deletion jobs (`needs_attention`, `quarantined`, `retryable_failed`) or
orphaned `Deleting`/`Deleted` state, `--force` takes over the existing job in
place on its original `deletion_id` and records a `force_delete_takeover` audit
entry. It still rejects an in-flight job with a different policy, a stopped
archive-enabled `Archive` job, and `--no-archive` against an archive-enabled
job. Conflicting workspace-root registrations are isolated as retained
resources, and an AgentHome containing linked Git checkouts is retained rather
than deleted; if that retained directory still exists when the released ID is
recreated, the runtime moves it into the agent quarantine directory before
bootstrapping the new incarnation.

If a deletion job stops in `needs_attention` or `quarantined`, resolve it
explicitly with `--resolve <DECISION>`:

- `abandon`: gives up on the stopped deletion and returns the identity to
  `Active`. This works only **before** the irreversible cleanup boundary. Once
  cleanup has passed `index` (entering `home` or `finalize`), or once the
  runtime has observed the private-history purge proof while the job is still
  in `index`, the runtime rejects `abandon` with `409 Conflict`
  (`irreversible_cleanup_started`), and the identity can never return to
  `Active`. Past that boundary, check `required_input`: for
  `retry_quarantined`, run `--resolve retry-quarantined`; for
  `repair_reconcile`, run `holon agent deletion-repair`.
- `quarantine-worktree` (requires `--execution-root-id <ID>`): preserves files
  and branches and resolves an exact blocked registration on legacy jobs or
  completed-deletion residue.
- `resume-workspace` (requires `--expected-incarnation <N>`, `--deletion-id <JOB>`,
  and `--execution-root-id <ID>`): retains an unowned registration and resumes
  one verified Workspace stop after confirming absence on disk and in Git.
- `retain-conflicting-root` (requires `--expected-incarnation <N>`,
  `--deletion-id <JOB>`, and `--execution-root-id <ID>`): isolates a
  conflicting root registration as a retained resource untouched without
  mutating Git or disk and releases only proven stopped-target references so
  the original job can continue.
- `reverify-workspace` (requires `--expected-incarnation <N>` and
  `--deletion-id <JOB>`): re-verifies a stopped Workspace occupancy conflict or
  legacy occupancy timestamp false-positive on the original job against current
  evidence without skipping phases or resetting the retry budget.
- `migrate-handoff-policy` (requires `--expected-incarnation <N>` and
  `--deletion-id <JOB>`): migrates a paused pre-handoff Workspace deletion job
  from an identifiable handoff policy version to a newer version without
  skipping Workspace (`--from-policy-version`, default `1`;
  `--target-policy-version`, default `2`). Run the read-only preflight first
  with `--resolve migrate-handoff-policy --expected-incarnation <N> --deletion-id <JOB> --dry-run`
  to obtain an evidence-bound `confirmation_token`, then submit the migration
  with `--reason <REASON> --confirmation-token <TOKEN>`.
- `retry-archive` (requires `--expected-incarnation <N>` and
  `--deletion-id <JOB>`): retries a failed archive phase on the original job
  without changing its archive destination.
- `retry-quarantined` (requires `--expected-incarnation <N>` and
  `--deletion-id <JOB>`): explicitly retries a force-delete job parked in
  `quarantined`.

For new jobs, acceptance is not completion. `--wait` waits for identity deletion,
not Git. Once the identity is deleted the name is reusable. The runtime checks
each external worktree once, keeps branches, and retains unsafe trees. A retained
tree becoming clean does not schedule another attempt. The original parent can
see counts on its authorized receipt, not root details.

Authenticated operators can list stopped `needs_attention` jobs (the default) or
`quarantined` force-delete jobs (`--status quarantined`; only `needs-attention`
and `quarantined` are accepted), read one durable deletion record (including
force-delete audit and policy-migration metadata) with `--deletion-id <JOB>`,
list unresolved resources, inspect a specific deletion even after name reuse, or
request a retry of one eligible root:

```bash
holon agent deletions --json
holon agent deletions --status quarantined --json
holon agent deletions --deletion-id <JOB> --json
holon agent deletions --resources --json
holon agent deletions --resources --include-incomplete --json
holon agent deletions --resources --execution-root-id <ROOT> --json
holon agent deletions --resources --deletion-id <JOB> --incarnation <N>
holon agent deletions --resources --deletion-id <JOB> --incarnation <N> --retry-root <ROOT> --expected-version <VERSION>
```

Default `--resources` queries list only unresolved resources after identity
completion. Pass `--resources --include-incomplete` to include handed-off
resources whose identity deletion has not yet completed; this view is strictly
read-only, and resource disposal or retries remain forbidden until identity
completion. Pass `--resources --execution-root-id <ROOT>` to filter the view
to one exact execution root. Check `reason`, `retryable` and `next_step` first.
Retry acceptance does not guarantee removal. There is no force option; an
outdated version is rejected. Task-retained trees remain the task's
responsibility.

For legacy jobs, to **continue** a Workspace ownership stop, or resolve residue of a completed
deletion, inspect `holon workspace reconcile <WORKSPACE_ID>` and run
`holon agent delete <AGENT_ID> --resolve quarantine-worktree --execution-root-id <ID>`.
This operator decision preserves files and branches. It tombstones an unowned
registration or a checkout mismatch; for a matching checkout with only an orphan
occupancy, it releases the occupancy and leaves normal removal checks in place.
The `agent_deletion_worktree_resolved` audit event records the operator, job,
root, time, reason and any checkout difference. Repeat for separate blockers.
Quarantine requires a durable relation: registration by the agent, authorization
or a matching occupancy acquired during this incarnation, no earlier than
registration and no later than deletion, still held or released during deletion.

If the sole remaining linked worktree was selected by a **released occupancy
predating registration**, use deletion status to identify the stopped job:
`holon agent delete <AGENT_ID> --resolve resume-workspace --expected-incarnation <N> --deletion-id <JOB> --execution-root-id <ID>`.
This operator decision retains the unowned registration. It requires a settled
Workspace ownership stop, no live references or removal intent, and absence
both on disk and in a fresh Git inventory. On conflict, check the exact IDs,
occupancy times, registered path and `git worktree list --porcelain` read-only.
Replaying the same decision returns its receipt; changed evidence before
consumption parks the job again. Check deletion status for completion.
If `workspace_resume.invalidated_at` is set, the decision is no longer valid.
Replaying it cannot resume this job. Before the irreversible cleanup boundary,
use `--resolve abandon` to return the stopped identity to `Active` before
considering a new deletion; past that boundary, inspect with
`holon agent deletion-repair <AGENT_ID>` instead.

`holon agent deletion-repair <AGENT_ID>` inspects or repairs historical
deletion limbo, such as an identity left `Active` after the irreversible
cleanup boundary or a stopped deletion job eligible for repair. Without
`--apply`, the command performs a read-only inspection and prints a diagnostic
snapshot with the evidence fields and, when repair is safe, a confirmation
token:

```bash
# 1. Read-only inspection (prints the current evidence and confirmation token)
holon agent deletion-repair <AGENT_ID>

# 2. Apply using the exact evidence from the inspection
holon agent deletion-repair <AGENT_ID> --apply \
  --expected-incarnation <N> \
  --deletion-id <JOB> \
  --observed-phase <PHASE> \
  --identity-revision <N> \
  --job-revision <N> \
  --evidence-revision <N> \
  --evidence-hash <HASH> \
  --confirmation-token <TOKEN>
```

`--all-stopped` inspects every stopped deletion job (`needs_attention` and
`quarantined`) instead of one agent. An optional `--reason-filter <SUBSTR>`
limits the set with a case-insensitive substring match over the job's last
error, phase, or required input. Dry-run output classifies eligible, blocked,
and drifted entries and prints a snapshot-bound
`batch_deletion_repair:<count>:<sha256>` token:

```bash
holon agent deletion-repair --all-stopped --reason-filter repair_reconcile
holon agent deletion-repair --all-stopped --apply \
  --reason-filter repair_reconcile \
  --confirmation-token batch_deletion_repair:<count>:<sha256>
```

Applying a batch requires the token from a matching snapshot and the same
`--reason-filter` value used for the dry run, because the filter is part of the
token; each eligible repair runs in its own short transaction. A stale snapshot
fails closed; blocked entries are reported without being applied.
`--all-stopped` cannot be combined with an agent ID or single-agent evidence
fields.

`--observed-phase` accepts `fence`, `quiesce`, `ingress`, `scheduler`,
`workspace`, `archive`, `index`, `home`, or `finalize`. Applying a repair sets
the identity to `Deleting` and returns the deletion job to `pending` at its
current phase without moving the phase backward. Repair never restores
`Active` or bypasses Workspace handoff. It fails closed when evidence has
changed (`stale_repair_evidence`) or blockers remain
(`deletion_repair_blocked`), such as an active runtime, an unsettled Workspace
handoff, residual tasks, or queued entries. Repeating `--apply` with the same
evidence and token is idempotent (`idempotent: true`) while runtime presence
is unchanged.

Pass `--expected-incarnation <N>` to select the shared generation-fenced safe
cleanup path. It uses the same entry point, durable deletion job, and
idempotency behavior as the `DeleteAgent` tool. If the target's current
incarnation does not match `N` (for example, when the agent was deleted and
recreated with a new incarnation), the delete is rejected instead of removing
the newer incarnation. Without `--force`, `--expected-incarnation` cannot be combined with
`--cascade-supervised-children` or `--archive`; the CLI rejects the combination
before sending any control-plane request. The shared path accepts only
parent-supervised child agents, so passing `--expected-incarnation` for an
independent agent or any other ineligible agent fails with
`agent_delete_forbidden` ("safe cleanup only applies to parent-supervised
child agents"). When all three flags are omitted, the CLI detects
parent-supervised child agents automatically and routes them through the shared
path with their current incarnation; other agents keep the operator delete path.
Shared-admission failures are returned as errors and never fall back silently to
the operator delete path.

`holon agent repair <AGENT_ID>` retries incomplete post-create template,
runtime, workspace, model, and initial-message steps. It does not recreate the
Agent or overwrite conflicting user-managed state.

`holon agent rename [AGENT_ID] --name <NAME>` updates the display name of an
active Agent, including a subagent, and echoes the updated details. In an
Agent shell, omit `AGENT_ID` or pass `self` to rename the current Agent.
Outside an Agent shell, pass the target ID. Display names can repeat and
may contain `/`, `\`, or `:`; renaming never changes the Agent ID.

`holon agent promote <AGENT_ID> [--name <NAME>]` atomically promotes a
supervised subagent in place to an independent persistent Agent (`SelfOwned +
Persistent + Independent`) while closing its active supervision edge and
removing the former supervisor's cleanup responsibility and derived
supervision-parent send grant. It preserves the original `agent_id`,
`incarnation`, creation lineage, `AgentHome`, conversation history, memory,
WorkItems, workspace bindings, capability policy (without expanding tool
permissions), and any subagents supervised by the target.

```bash
# Keep the current display name
holon agent promote subagent_abc123

# Update only the display name while keeping agent_id and incarnation unchanged
holon agent promote subagent_abc123 --name "Release Reviewer"

# If the target is executing, has an in-flight invocation, or has an unsettled
# task result, the command rejects with `agent_promote_blocked` and names the
# blocker without cancelling work, settling results, or queueing auto-promotion.
# Wait for the blocker to clear, then retry explicitly:
holon agent status subagent_abc123
holon agent promote subagent_abc123 --name "Release Reviewer"
```

Omitting `--name` keeps the existing display name. Retrying the same completed
promotion returns `already_promoted: true` with no side effects (it will not
re-close supervision or overwrite a subsequent rename). Promoting an ordinary
independent Agent or a recreated/mismatched identity is rejected with
`agent_promote_forbidden`. Like other control commands, `<AGENT_ID>` is
explicit and any declared caller context (`HOLON_CALLER_AGENT_ID`) is recorded
for tracing only—it never grants or restricts authorization, and malformed
caller declarations fail closed.

### Agent messaging, invocation, and internal enqueue

```bash
holon agent send reviewer "Please check PR #42" --from coordinator
holon agent invoke --agent reviewer "Audit the latest diff" --from coordinator --reply-timeout-ms 60000
holon agent invoke --new-subagent "Run targeted tests" --from coordinator --driver acp --workspace-mode worktree
holon agent enqueue "Verify follow-up checks" --priority next
```

- `holon agent send <TARGET_AGENT_ID> [<MESSAGE>] [--stdin] [--from <AGENT_ID>] [--forward] [--reply-context-id <ID>] [--correlation-id <ID>] [--idempotency-key <KEY>] [--output auto|json|text]` sends a direct agent-to-agent message via `POST /api/control/agents/{agent_id}/send-message` (matching `SendAgentMessage`), preserving the caller agent identity and inherited authority class instead of submitting an operator prompt.
- `holon agent invoke` calls `POST /api/control/agents/{agent_id}/invoke` (matching `InvokeAgent`) with either `--agent <TARGET_AGENT_ID>` (`[--reply-timeout-ms <MS>]`) or `--new-subagent` (`[--template <ID>] [--name <NAME>] [--workspace-mode inherit|worktree] [--model <SPEC>] [--driver native|acp] [--acp-profile <PROFILE>] [--acp-role <ROLE>] [--acp-model <MODEL>]`), returning an `AgentInvocationReceipt` whose `task_handle.task_id` can be observed with `holon task status`.
- `holon agent enqueue [<TEXT>] [--stdin] [--agent <AGENT_ID>] [--priority interject|next|normal|background] [--output auto|json|text]` calls `POST /api/control/agents/{agent_id}/enqueue` (matching `Enqueue`) to enqueue an `InternalFollowup` continuation subject to the `for_self_enqueue()` authority cap and control-plane provenance tracking. Use `holon agent enqueue` only for internal follow-up continuations (omit `--agent` in agent mode to target self); use `SendAgentMessage` / `holon agent send` for cross-agent messaging.
- In agent mode (including ACP subagents without `HOLON_CALLER_SOURCE_*`), `holon agent send` / `holon agent invoke` default `--from` to `HOLON_CALLER_AGENT_ID` and `holon agent enqueue` defaults `--agent` to `HOLON_CALLER_AGENT_ID`. Outside agent mode, `holon agent send` and `holon agent invoke` **require** explicit `--from <AGENT_ID>` (exiting `2` rather than falling back to the configured default agent; use `holon prompt [--agent <target>]` for human operator instructions); over a non-local profile, targeting an existing agent as the authenticated principal does not require `--from`. `holon agent enqueue` keeps the configured default-agent fallback when `--agent` is omitted. All three commands fail closed on malformed `HOLON_CALLER_*` contexts and never allow privilege escalation via flags or headers.
- Over a nonlocal `--profile`, `holon agent send <TARGET> <TEXT>` and `holon agent invoke --agent <TARGET> <TEXT>` without `--from` run as the authenticated operator principal and return a delivery receipt or a pollable `invocation_id`; query it with `holon agent invocation <INVOCATION_ID> [--wait-ms <MS>]`. Local caller declarations are trace metadata only, and explicit `--from` keeps the agent-to-agent path.

```bash
holon inbox webhook --agent reviewer list
holon inbox webhook --agent reviewer url --name default
holon inbox webhook --agent reviewer rotate --name default
holon inbox webhook --agent reviewer revoke --name default
```

Use `holon inbox webhook` (`list`, `url`, `rotate`, `revoke`) to inspect,
provision, rotate, or revoke Event Inbox webhook URLs (pass `--agent <ID>`
before the subcommand, or omit it in agent mode to target the calling agent;
`--name` defaults to `default`). The legacy `holon agent trigger`
(`status`/`url`/`rotate`/`revoke`) and `holon agent reset-callback` commands
remain deprecated compatibility aliases.

### Model selection

```bash
holon config set model.default "deepseek-anthropic@default/deepseek-v4-pro"
holon agent model set "anthropic@default/claude-sonnet-4-6" reviewer
holon agent model set "openai@default/gpt-5.4" reviewer --reasoning-effort high --service-tier fast
holon agent model set "openai@default/gpt-6.2-sol" reviewer --service-tier ultrafast
holon agent model set "openai@default/gpt-5.4" reviewer --reasoning-effort clear --service-tier clear
holon agent model get reviewer
holon agent model clear reviewer
```

On `holon agent model set`, omitting `--reasoning-effort` or `--service-tier`
keeps the agent's current override, passing a value replaces it, and `clear` removes it.

For ACP-driven agents, inspect and configure per-agent harness model and
thinking-level overrides with `holon agent acp-model`:

```bash
holon agent acp-model get reviewer-acp
holon agent acp-model set reviewer-acp --model <MODEL>
holon agent acp-model set reviewer-acp --thinking-level high
holon agent acp-model set reviewer-acp --model <MODEL> --thinking-level high
holon agent acp-model clear reviewer-acp --target model
holon agent acp-model clear reviewer-acp --target thinking-level
holon agent acp-model clear reviewer-acp --target all
holon agent acp-model refresh reviewer-acp
```

- `get [AGENT_ID]` prints the ACP agent's current model, thinking level, active
  overrides, and advertised choices.
- `set [AGENT_ID] --model <MODEL> --thinking-level <LEVEL>` stores a per-agent
  ACP model and/or thinking-level override (at least one flag is required; an
  omitted flag keeps the existing override).
- `clear [AGENT_ID] --target all|model|thinking-level` clears the chosen
  override (`--target` defaults to `model`).
- `refresh [AGENT_ID]` probes the agent's configured ACP harness profile in an
  isolated, read-only process and refreshes cached selectable model and
  thinking-level choices without activating the agent.

`[AGENT_ID]` defaults to `HOLON_CALLER_AGENT_ID` in agent mode or the
configured default agent in operator mode. `holon agent acp-model` manages the
same per-agent override as `--acp-model` (on `holon agent create` and
`holon agent invoke --new-subagent`), the Web GUI composer controls, and
`POST /api/control/agents/:id/acp-model`: an agent-level override takes
precedence over the harness profile's `model` or `thinking_level` setting, and
clearing falls back to the profile value or the harness default.

Executable model selections use canonical
`provider@endpoint/model` route refs. Legacy `provider/model` input remains
accepted. Inspect or rewrite persisted legacy values with:

```bash
holon config migrate-model-routes          # dry-run
holon config migrate-model-routes --write  # validated canonical rewrite
```

### models.dev provider mapping

Holon ships a checked-in [models.dev](https://models.dev) snapshot and a
versioned provider mapping manifest that reconciles upstream model metadata
with Holon provider/route identities. The `holon models-dev` subcommands
audit, validate, and refresh this snapshot:

```bash
holon models-dev validate        # validate the checked-in snapshot and artifact
holon models-dev audit           # audit provider mappings against the snapshot
holon models-dev audit --json    # machine-readable mapping audit report
holon models-dev refresh         # fetch upstream and regenerate the artifact
holon models-dev validate --json # one result object instead of the text summary
holon --json models-dev refresh  # the global flag may precede the subcommand
```

`validate` and `refresh` accept the top-level global `--json` flag. They then
print one result object to stdout and send progress lines such as the fetch
notice to stderr. The object reports `valid: true`, model and provider mapping
counts, and a `warnings` array: a models.dev ID that Holon still maps but the
snapshot no longer lists appears there with `code: stale_mapping`, and neither
generation nor validation fails because of it. A failed fetch, parse, or
validation exits non-zero without printing a result object.

`refresh` and `validate` target the repository's checked-in `models.dev/`
files and are intended for Holon development and release automation. See
[Supported Models](./models.md) for the runtime model catalog.

### Memory search and source fetch

Search the read-only runtime memory index and fetch bounded content by `source_ref`:

```bash
holon memory search "goroutine" --limit 10
holon memory search "goroutine" --agent agent-a --agent agent-b --type message
holon memory search "goroutine" --include-all-workspaces
holon memory get message:msg-123 --agent agent-a --max-chars 4000
```

`holon memory search` calls the same read-only `POST /api/search` route used by
the HTTP API and prints the same JSON payload (`query`, `limit`, `results`,
`index_status`, and `index_status_by_agent` when present). There is no
all-agents flag: `/api/search` has no all-agents scope. In agent mode, omitting
`--agent` searches only the declared caller; `--agent` may be repeated to
search exactly those agents without appending the caller. Operator mode
without `--agent` omits `agent_ids` and keeps the `/api/search` default scope
of the default agent only. Workspace filtering follows the HTTP route: it uses
the default agent's active workspace unless `--include-all-workspaces` is
passed. `--type` maps to the `types` filter.
`holon memory get <SOURCE_REF> [--agent <AGENT_ID>]` calls
`POST /api/memory/get` and prints the same `MemoryGetResult` JSON payload. In
agent mode, omitting `--agent` targets the declared caller; operator mode
without `--agent` keeps the default-agent target; explicit `--agent` targets
that agent's read-only storage with self-agent ownership, so unknown targets
error and sources owned by another agent are reported as missing.
`--max-chars` accepts `1..=50000`. Both commands support
`--output auto|json|text` (`auto` chooses compact JSON for non-TTY or
agent-mode invocations and human text otherwise), never cold-activate dormant
agents or write memory state, and fail closed on malformed `HOLON_CALLER_*`
context. A missing source exits `1` with a structured `not_found` error in JSON
modes. `holon memory-index rebuild` remains available for index maintenance.

### Memory index management

Manage the local vector/full-text memory search index for agents and workspaces:

```bash
holon memory-index rebuild                      # submit a full rebuild to background indexer
holon memory-index rebuild --agent <AGENT>      # rebuild index for a specific agent
holon memory-index rebuild --workspace <WS>     # rebuild index for a specific workspace
holon memory-index rebuild --offline            # run directly without submitting to daemon
```

### Debug utilities

Holon provides operational and diagnostic subcommands under `holon debug` for inspecting runtime metrics, traces, and database health:

```bash
# Performance, latency, and traces
holon debug latency
holon debug performance
holon debug trace <trace_id>

# Runtime database audit, compact, and repair
holon debug runtime-db audit
holon debug runtime-db compact
holon debug runtime-db retention
holon debug runtime-db agent-relations
holon debug runtime-db wait-final-brief-publication --dry-run
holon debug runtime-db turn-settlement

# Scheduler diagnostic inspection
holon debug scheduler-recovery
holon debug scheduler-fixture
```

### Daemon management

```bash
holon daemon start
holon daemon start --port 8787 --access tunnel
holon daemon status
holon daemon logs
holon daemon restart
holon daemon stop
```

#### Machine-readable output

Every daemon subcommand shares one machine interface through the daemon-level
`--json` flag, which may appear before or after the subcommand:

```bash
holon daemon --json status
holon daemon logs --json --tail 40
```

JSON mode writes exactly one `{ schema_version, command, status, data, error }`
envelope to stdout and nothing else, with `status` equal to `ok`, `failed`, or
`blocked`. Without `--json`, the same result renders as bounded, redacted human
text. Both modes share daemon exit codes `0`, `1`, `20`, `21`, and the reserved
`22`; see [CLI exit codes](./cli-exit-codes.md) and
[agent troubleshooting](../guides/troubleshooting.md) for daemon diagnostics.
There is no compatibility mode for the previous unwrapped daemon JSON output:
scripts must switch to `--json` and read `data`.

`daemon logs` also reports a `log_source` field in both human and JSON output
that states where the tail comes from: `managed` (the running daemon writes the
canonical `run/daemon.log`), `unmanaged` (the daemon inherits stdout/stderr, so
read the launcher's stream, such as `docker logs` or `journalctl`), `stale`
(the canonical log predates the running daemon, so no tail is shown), `unknown`
(the log source or daemon state could not be verified, so no tail is shown), and
`history` (no daemon was running at inspection time; any tail and log health
are historical).

Lifecycle command JSON includes `process_created`: true only when the command
created the returned daemon process. An idempotent Start that reuses an existing
daemon reports false; success alone does not establish process ownership.
During shutdown, the stop path rechecks process liveness with a short delay and
treats zombie processes (state Z or X) as exited rather than running daemons,
preventing spurious TERM+KILL failures when system reaping lags behind process
termination. `holon daemon status` reports readiness with bounded diagnostic
checks and avoids waiting on a busy runtime database.
The daemon binds its listeners before startup recovery completes, so `holon daemon status`
responds immediately with structured `startup` progress instead of refusing connections.

`last_failure` is a daemon-local summary persisted across restarts. It covers
only startup, shutdown, and runtime-turn failures that the daemon recorded
itself; an empty field does not establish that no public agent failed. The
summary may come from an earlier daemon generation: a restart under an
external supervisor retains it, human output appends `(previous run)`, and
JSON reports `last_failure_from_previous_run`. A successful
`holon daemon start` clears the retained summary once the new runtime is up,
and `holon daemon stop` removes it with the other run state when it stops a
running daemon.

`holon daemon quarantine` reads the last recorded startup quarantine report
directly from disk without contacting a running daemon, so operators can inspect
isolated agent startup faults even when the daemon is offline.

```bash
holon daemon quarantine
```

For an agent quarantined during construction because current provider recovery
evidence could not be verified, an operator can retry against the running
daemon with `holon daemon quarantine --retry AGENT`. The retry uses the normal
constructor and bootstrap validation; it does not repair evidence. The agent
stays quarantined if validation still fails.

`holon daemon validate-startup` checks whether the current binary can start
against the existing runtime library without starting the daemon. It is
read-only by default (opening the database read-only and exiting with `22` when
`migration_required`); pass `--migrate` when the daemon is stopped to apply
pending schema migrations and backfills before running the same checks.
Other read-only offline CLI inspection commands follow the same rule and never
apply database schema migrations implicitly.

```bash
holon daemon validate-startup
holon daemon validate-startup --migrate
```

#### Persistent serve options

`serve`, `daemon start`, and `daemon restart` inherit accepted serve options
from `HOLON_HOME/daemon/serve_profile.json`, even after clean shutdown removes
`run/daemon.json`. Stop and prepare-update do not remove this profile.
Explicit CLI options take precedence over explicit startup environment inputs,
then the profile, validated legacy metadata (migration only), and defaults.
`HOLON_HTTP_ADDR` and `HOLON_CONTROL_TOKEN` are explicit environment overrides;
an unset variable is not an override. Startup logs name the configuration source
and overridden fields / environment variables without printing credential values.
For `serve`, `daemon start`, and `daemon restart`, a numeric `PORT` variable
(the container-platform convention) is honored as a wildcard listen default
(`0.0.0.0:$PORT`) below `HOLON_HTTP_ADDR` and explicit CLI flags but above the
inherited profile, so a persistent `HOLON_HOME` cannot pin an old port across
redeployments. An invalid `PORT` fails startup instead of silently falling
back to the loopback default.
Service managers that keep passing flags or environment inputs keep overriding
the saved configuration; inspect these diagnostics when troubleshooting.

Token-file and web-dist paths are saved as absolute paths. Token contents are
never saved. Inline or environment tokens save only an `external_required`
authentication marker: subsequent startup requires an explicit token or token
file, even for loopback. A missing or empty token file fails instead of falling
back to unauthenticated access. Authentication-only overrides preserve the
network and desktop settings.

Use `--reset-serve-options` on serve/start/restart to explicitly discard
inherited options and resolve CLI, environment and defaults again:

```bash
holon daemon restart --reset-serve-options --access local
```

Invalid options, credential reads, foreign runtime identity, or conflicting
idempotent Start do not replace the profile or stop the current daemon.
Once valid intent is accepted, a later bind/readiness failure retains that
intent; it does not mean startup succeeded. Inspect daemon status and logs.
A corrupt or unsupported profile fails rather than silently selecting defaults.
Stop and prepare-update can still safely stop an identified daemon without
reading or replacing that profile.
Old binaries cannot inherit this profile; supply explicit flags and credentials
when downgrading. Options already deleted by an old version cannot be recovered.

### Onboarding

`holon onboard` is the fastest way to configure Holon for the first time or
repair a broken provider/model configuration. It has two modes:

- **Interactive TUI** (default on a terminal): walks you through provider
  selection, model choice, search settings, and credential input — without
  echoing secret material to the screen.
- **JSON diagnostics** (`--json` or non-TTY): prints a secret-safe diagnostic
  report with actionable next steps, suitable for scripts and CI.

```bash
holon onboard                    # Interactive setup wizard (TTY)
holon onboard --json             # Secret-safe diagnostic report (JSON)
```

The TUI flow guides you through:

1. **Provider** — select from built-in and custom providers
2. **Credential** — for OpenAI Codex: browser-based OAuth login; for other
   providers: enter your API key (input never echoed or stored in logs)
3. **Model** — pick a default model for your provider, or enter a custom model id
4. **Search** — enable managed web search (keyless fallback chain), model-native search, or disable
5. **Apply** — writes config, stores credentials, and prints a summary

The JSON report includes `status`, `sections` (home, agent, model_provider,
search, credentials), and `next_actions`. It is secret-safe by design: no
credential material ever appears in the report.

### Configuration inspection

```bash
holon config list                # All current config
holon config schema              # All keys with types and defaults
holon config doctor              # Full health check
holon config providers list      # All registered providers (configuration plane)
holon config model-providers list # Resolved providers with availability and media capability
holon config models list         # Ready selectable models (--all shows the full catalog)
holon config credentials list    # Stored credential profiles
holon config connector list      # Configured connector instances
```

Stable script-facing JSON contracts currently cover `holon config schema`,
`holon config providers remove`, and `holon config credentials set/list/remove`.
Other configuration commands emit JSON too, including `holon config connector`
(`list` returns `{instances}`, `show` returns `{instance, bindings}`, and
`remove` reports `removed_bindings`), but remain experimental until their
provider/runtime DTO ownership is fully stabilized. `config connector` JSON
uses `connector_id` wherever it returns a connector identifier. For example,
`holon config connector bind --agent demo-agent --connector demo-connector`
returns `{"agent_id":"demo-agent","connector_id":"demo-connector","bound":true}`.
Human-readable help and prose output are separate from these JSON contracts.

When switching `auth.mode` (for example from `local` to `oidc`), sequential
`holon config set auth.*` updates are rejected fail-closed so intermediate
states never break config loading. Replace the full `auth` section atomically:

```bash
holon config set auth --file auth-section.json
```

### Embedded manuals

```bash
holon docs                       # List embedded operational topics
holon docs models                # Read one topic offline (cli, skills, apps, agents, workspace, agent-home, models)
holon docs models --json         # Structured JSON output (also --output json)
```

### Credential setup

`holon config credentials set/import/list/remove` require an authorized local
daemon for the same home and config path. Use a Unix socket or a loopback IP
literal such as `127.0.0.1`, not a hostname. Writes wait for runtime reload;
if a write was committed but not applied, inspect the stored profile and reload
status before retrying. No error triggers an offline fallback.

For local maintenance, stop the daemon first and use, for example,
`holon config credentials --offline list`. This mode requires the exclusive
maintenance lock and never requests a reload. OAuth remains a local workflow
(available to all callers without caller-based gating) and does not accept
`--offline`; provider authorization still happens at the OAuth provider (use
`oauth start` / `oauth complete` in headless environments).

For an installed HTTP package, pipe the credential values as JSON from a
trusted secret manager into
`holon config credentials --offline set <PROFILE> --kind api_key --package <ID>@<VERSION> --fields-json-stdin`.
Holon validates the values against the installed package and stores only the
values, with no terminal confirmation prompt. The verified package declaration
determines the request target and header mapping, and multiple instances may
reuse the same profile ID across different HTTP package targets.

For manual OpenAPI or JSON-RPC custom `headers` bindings, pipe JSON into
`holon config credentials --offline set billing-local --kind api_key --fields-json-stdin`
with `http_binding.target` (an informational HTTPS or loopback HTTP base URL),
`http_binding.auth` (the complete `headers` declaration), and `fields` (one
value per named field). Do not supply additional `headers`, material, or values
on the command line. Confirm the displayed target and templates on the
controlling terminal (`yes`), or pass `--confirm-binding` in non-interactive
runs. Without `--confirm-binding` and without a controlling terminal, the CLI
exits `1`, writes nothing, and prints a redacted retry command. The stored
target does not restrict reusing that profile across HTTP targets, while
`http_binding` profiles remain incompatible with non-HTTP consumers (model
providers, OAuth refresh, and MCP connectors). Selecting a profile on an
instance and granting agent access are separate steps.

```bash
holon config credentials set --kind api_key --stdin deepseek
# Paste key, press Enter, then Ctrl+D
holon config credentials remove deepseek

# Import an existing GitHub CLI token as a bearer_token profile
holon config credentials import github --from gh
holon config credentials import github-ent --from gh --hostname github.example.com

# OAuth login (opens a temporary loopback callback on 127.0.0.1 by default)
holon config credentials oauth login team-mcp --endpoint https://mcp.example.com/mcp

# Headless PKCE OAuth login (15-minute one-time session)
holon config credentials oauth start team-mcp \
  --endpoint https://mcp.example.com/mcp \
  --redirect-uri https://app.example.com/callback
holon config credentials oauth complete team-mcp --session-id <SESSION_ID>

# Device Code login through dynamic client registration
holon config credentials oauth login team-mcp \
  --endpoint https://mcp.example.com/mcp \
  --flow device_code \
  --scope mcp \
  --registration-redirect-uri http://127.0.0.1:8765/callback

# Refresh or remove local OAuth state
holon config credentials oauth refresh team-mcp
holon config credentials oauth logout team-mcp
```

`import --from gh` runs `gh auth token` for the selected host and stores the
token explicitly; `gh` must already be authenticated. `oauth login` also
supports `--redirect-uri` (prompts for the callback URL instead of listening on
loopback), `--flow device_code`, and `--flow client_credentials`, plus
`--scope`, `--client-id`, `--client-secret-stdin`, and
`--registration-redirect-uri`. When `--scope` is omitted, `oauth login` (across
`authorization_code`, `device_code`, and `client_credentials`) and `oauth start`
request `scopes_supported` from protected-resource metadata, falling back to
authorization-server metadata, and omit the `scope` parameter if neither
declares scopes; when `--scope` is passed, Holon requests only the specified
scopes without merging metadata scopes. Because a shared authorization server
may advertise scopes broader than the target resource needs—especially for
non-interactive `--flow client_credentials`—pass `--scope` explicitly when you
want least-privilege access. `oauth complete` reads
the callback URL or code from stdin when `--authorization-response` is omitted
(prefer the full callback URL so `state` and issuer validation run).
`oauth refresh` requires a refresh token, and `oauth logout` removes only local
profile and session state without revoking consent at the provider.

With `--flow device_code` and no `--client-id`, `oauth login` registers the
client dynamically. `--registration-redirect-uri` adds a registration-only
`redirect_uris` entry for providers that reject a registration without one; when
it is supplied and discovered `response_types_supported` explicitly includes
`"code"`, dynamic registration sends `response_types: ["code"]` (otherwise `[]`)
while keeping public `none` authentication and `device_code` + `refresh_token`
grants. It does not open a callback listener or switch to the authorization code
flow. Without `--registration-redirect-uri`, the device code registration
request sends no `redirect_uris` and keeps `response_types: []`.

### Connector configuration

```bash
holon config connector add team-events \
  --http https://mcp.example.com/mcp \
  --credential team-mcp \
  --description "Team event source"
holon config connector sync team-events
holon config connector bind --agent main --connector team-events \
  --tool lookup_item \
  --event example.events \
  --allow-arg repo=example/project
holon config connector show team-events
holon config connector disable team-events
holon config connector enable team-events
holon config connector unbind --agent main --connector team-events --tool lookup_item
holon config connector remove team-events
```

All `config connector` commands (alias `config mcp`) use the running daemon.
Writes fail if the daemon is unreachable; the CLI neither edits local
configuration nor queues the write. See [Connectors in the control-plane
reference](./http-control-plane.md#connectors) for admission rules. Select
one transport on `add`:

- `--stdio <PROGRAM>` or `--http <URL>` for MCP
- `--openapi <BASE_URL>` (with optional `--schema-url` and `--header KEY=VALUE`)
- `--graphql <URL>`
- `--jsonrpc <URL>` (typically with `--schema-url <OPENRPC_DOC>`)

Only MCP transports support events. `--arg` and `--env KEY=TEMPLATE` apply to
`--stdio` only, and session-pooling flags (`--idle-ttl-secs`, `--session-scope`,
`--exclusive-key`) apply to MCP transports only. For enabled manual `--stdio`
connectors, `add` and `enable` verify before committing that `<PROGRAM>` exists
and is an executable file (checking paths directly and bare commands against
the daemon's `PATH`), failing with `connector_command_unavailable` without
saving or flipping `enabled` when unavailable; pass `--disabled` on `add` to
save a connector before installing its command. `add` writes config
transactionally and, for enabled MCP instances, attempts one schema sync into
`$HOLON_HOME/connectors/<connector-id>/` (a sync failure warns without rolling
back the write); re-running `add` replaces the stored definition while keeping
the `enabled` flag and existing bindings. `sync` materializes public schemas
under `$HOLON_HOME/connectors/<connector-id>/` (without an ID, it syncs all
enabled instances), prints every per-connector JSON row—including a secret-free
`error: { code, message }` object whenever `synced` is `false`—and exits
non-zero if any row failed while preserving successful catalogs on bulk sync
(syncing zero enabled targets exits `0`). `remove` deletes the instance, its
bindings, and its schema cache (including legacy `$HOLON_HOME/mcp/` caches). See
[Connect MCP event sources and tools](../guides/connect-mcp-event-sources.md)
and [Connectors](./configuration.md#connectors) for full workflow and
configuration details.

### Connector packages

The official connector catalog is published at
`https://holon.run/connectors/` with a versioned index and searchable catalog
pages. It publishes OpenAPI packages (such as `billing`) and six official MCP
stdio packages: `agentinbox-github-mcp`, `agentinbox-telegram-mcp`, and
`agentinbox-feishu-mcp` at version `0.3.0` (with `0.2.0` still published), plus
`agentinbox-email-mcp` at version `0.2.0`, and `agentinbox-wecom-mcp` and
`agentinbox-gitea-mcp` at version `0.1.0`. `holon config connector catalog`
fetches the index from that catalog origin without installing or launching
anything.

```bash
# Discover packages published in the catalog
holon config connector catalog
holon config connector catalog --id billing

# Download and verify one exact version into the local package store
holon config connector install billing --version 1.0.0
holon config connector install agentinbox-github-mcp --version 0.3.0

# Import a custom OpenAPI 3 document from a file, a paste, or a URL
holon config connector import billing-custom --version 1.0.0 \
  --base-url https://api.billing.example.com --auth bearer \
  --file ./billing-openapi.yaml
curl -s https://partner.example.com/openapi.yaml | \
  holon config connector import billing-custom --version 1.0.0 \
    --base-url https://api.billing.example.com --auth bearer --stdin
holon config connector import billing-custom --version 1.0.0 \
  --base-url https://api.billing.example.com --auth bearer \
  --url 'https://partner.example.com/openapi.yaml'

# Export the secret-free definition files of a custom package for contribution
holon config connector export billing-custom --version 1.0.0 --out ./contrib

# List installed packages (local store only, no network access)
holon config connector installed

# Register an HTTP package instance, then bind it explicitly
holon config connector add billing-api \
  --package billing@1.0.0 \
  --credential billing-prod
holon config connector bind --agent main --connector billing-api --tool listInvoices

# Register an MCP stdio package instance, review, approve launch, sync, and bind
holon config connector add github \
  --package agentinbox-github-mcp@0.3.0 \
  --credential github-token
holon config connector show github
holon config connector approve-launch github
holon config connector sync github
holon config connector bind --agent main --connector github --tool <TOOL_NAME>

# Register an instance from an imported custom package
holon config connector add billing-partner \
  --package billing-custom@1.0.0 --source custom \
  --credential billing-partner

# Review the upgrade diff, then commit it
holon config connector upgrade billing-api --to 2.0.0
holon config connector upgrade billing-api --to 2.0.0 \
  --confirm \
  --allow-operation createInvoice

# Switch back to an installed older version
holon config connector rollback billing-api --to 1.0.0 --confirm

# Remove an installed version once no instance references it
holon config connector uninstall billing --version 1.0.0
```

Connector packages are installed under
`$HOLON_HOME/connector-packages/<source>/<id>/<version>/` with a local
`package-lock.json` that pins the origin, the exact version, and the per-file
digests. Installing a package grants nothing and launches nothing: registering
the instance, configuring its credential profile, and binding an agent are
separate steps. `upgrade` without `--confirm` only stages the target and
returns the diff plus required confirmations. For HTTP packages, target URL
or header-mapping changes alone do not require extra confirmation or replacing
the credential profile (`--confirm-target` and `--confirm-auth` remain optional
assertions); every new operation an existing binding would cover (including
wildcard grants) still requires `--allow-operation`, and `--credential <PROFILE>`
is required only when the target version needs auth and the instance has no
compatible profile. A rejected or failed switch keeps the old version active,
and the old package stays installed so `rollback` can restore it. `uninstall`
is refused while any instance still references that version and never deletes
credential profiles. For HTTP package credentials, `bearer` packages require a
token-only `bearer_token` profile, `none` packages cannot reference a profile,
and `basic` or `headers` packages accept a compatible `api_key` profile
(create one offline with
`holon config credentials --offline set <PROFILE> --kind api_key --package <ID>@<VERSION> --fields-json-stdin`,
which validates against the package and stores only the values). One profile ID
may be reused across different HTTP package targets; the verified package
declaration determines the request target and header mapping. Before reusing a
local package or switching versions, Holon re-verifies the installed files
against their recorded digests and fails if the copy is corrupted; reinstall
the version to recover.

For MCP stdio packages, `add <connector_id> --package <id>@<ver> [--config KEY=VALUE] [--credential <profile>]`
registers the instance with launch approval off (`allow_launch` starts `false`),
never starts the command, and rejects `--env` and HTTP-bound or OAuth
credential profiles (use a non-HTTP-bound profile stored in Holon credentials,
such as `bearer_token` for a single credential slot or a named-fields profile
for multiple slots). Re-running `add` for an existing MCP package instance resets
launch approval to off and evicts active sessions and subscription workers
until launch is approved again. `show <connector_id>` prints the secret-free
launch preview (source, exact command, itemized args, config and credential
`env` mappings, permissions, and local-execution warning).
`approve-launch <connector_id>` verifies the installed package, command/args,
required typed config, and compatible credential profile without spawning a
subprocess; pass `--revoke` to clear approval and evict active pooled sessions
and subscription workers. Run `sync <connector_id>` for handshake and tool
discovery, then `bind`. MCP stdio package instances launch with a clean
environment: a minimal platform base, the connector temp directory, and the
declared config and credential `env` mappings only. Holon never reads
same-named parent shell variables and fails closed when a required value is
missing; manual `stdio` connectors keep inherited shell behavior. On `upgrade`
and `rollback`, the preview diffs command/args, permissions, credential
mappings, and config; commit with `--confirm`, `--confirm-command <COMMAND>`,
`--confirm-arg <ARG>` (repeated in exact order, requires `--confirm-command`),
`--confirm-permission <PERMISSION>` (repeated), `--confirm-credentials`,
`--confirm-binding <AGENT_ID>` (repeated when command/args, credential mapping,
or permissions change while agent bindings exist), and optional
`--config KEY=VALUE`. A switch that changes command, args, config, credential
mapping or profile, or permissions resets launch approval; approve launch again
before syncing.

Custom imports land in `$HOLON_HOME/connector-packages/custom/<id>/<version>/`
with the same digest lock: re-importing the same content is a no-op, the same
version with different content is rejected, and changes import as a new
version. The document must be a single OpenAPI 3 file with in-document
references only; external `$ref` targets are rejected with their position.
URL imports follow the host outbound rules (HTTPS, or loopback HTTP for
tests), never follow redirects, never send credentials, and never persist URL
parameters. Importing grants nothing, custom packages support only `none` or
`bearer` auth, and a registered instance ID cannot be re-pointed at another
package — same-name custom and official packages coexist under separate
instance IDs. Version switches of a custom instance resolve the target from
the imported local versions, never from the catalog. `export` re-verifies the
package and writes only the declarative files: no lock file, profiles, grants,
or bindings.

### Custom provider

```bash
holon config providers set my-proxy \
  --transport anthropic_messages \
  --base-url "https://my-proxy.example.com" \
  --credential-source env \
  --credential-env "MY_PROXY_API_KEY" \
  --credential-kind api_key
```

Manage non-sensitive static request headers without replacing the rest of a provider entry:

```bash
holon config providers headers set my-proxy --header "X-Custom=value"
holon config providers headers unset my-proxy --name X-Custom
```

`holon config providers` writes use the local daemon configuration API and
schedule a hot reload when the daemon is reachable. When no daemon is running,
provider writes fall back to the offline store. Credential commands do not.

### HTTP server

```bash
holon serve --port 8787
holon serve --port 8787 --token "secret"
holon serve --access tunnel
```

### Queue management

Inspect and manage pending queue entries, settled dispositions, and dead
letters for a target agent. All `holon queue` subcommands require `--agent
<AGENT_ID>` (and reject `--agent self` on remote profiles) and emit JSON.

```bash
holon queue messages --agent worker
holon queue messages --agent worker --priority normal --origin-kind webhook --limit 20
holon queue inspect <MESSAGE_ID> --agent worker
holon queue promote <MESSAGE_ID> --agent worker
holon queue inject <MESSAGE_ID> --agent worker --expected-turn-id <TURN_ID>
holon queue discard <MESSAGE_ID> --agent worker --reason "superseded"
holon queue discard <MESSAGE_ID> --agent worker --reason "operator cancelled" --confirm
holon queue dispositions --agent worker --disposition dead-lettered --limit 20
holon queue dead-letter ack <MESSAGE_ID> --agent worker --incarnation 1
```

- `messages --agent <AGENT_ID> [--priority interject|next|normal|background] [--origin-kind <KIND>] [--created-before <RFC3339>] [--cursor <CURSOR>] [--limit <N>]`:
  lists pending queue entries in dispatch order via
  `GET /api/agents/{agent_id}/queue/messages`. Returns metadata only (priority,
  status, kind, origin kind, authority class, `waiting_ms`,
  `position_in_priority`); message bodies are never returned.
- `inspect <MESSAGE_ID> --agent <AGENT_ID>`: inspects one pending message via
  `GET /api/agents/{agent_id}/queue/messages/{message_id}`, returning barriers
  and diagnostic notes, the durable dispatch-order hint (`message_seq`),
  `position_in_priority`, any pending `injection_request`, and
  `available_actions` (`promote`, `inject`, `discard`).
- `promote <MESSAGE_ID> --agent <AGENT_ID>`: durably rewrites the
  dispatch-order hint via `POST /api/agents/{agent_id}/queue/messages/{message_id}/promote`
  so a `normal` or `background` entry moves to the head of the `next` class.
  Idempotent (reports `at_head` if already at head), never touches `interject`
  entries (`interject_not_promotable`), and never interrupts a running turn.
- `inject <MESSAGE_ID> --agent <AGENT_ID> [--expected-turn-id <TURN_ID>]`:
  records a durable safe-point injection request for the currently open turn
  via `POST /api/agents/{agent_id}/queue/messages/{message_id}/inject`.
  Consumed exactly once by queue admission and never retargeted across turns;
  rejected with stable codes `no_active_turn`, `turn_changed`, or
  `not_injectable`.
- `discard <MESSAGE_ID> --agent <AGENT_ID> --reason <REASON> [--confirm]`:
  discards one unclaimed pending entry via
  `POST /api/agents/{agent_id}/queue/messages/{message_id}/discard`. `--reason`
  is required and recorded in the body-free audit trail. Operator-submitted
  input keeps the withdrawal contract (`--confirm` required, deletes the body,
  returns `confirm_required` or `already_claimed` on conflict); other unclaimed
  entries transition to `dropped` while retaining the body for audit. Barrier
  entries are rejected with stable codes: `timer_wake` (cancel the timer
  instead), `task_result_barrier`, and `recovery_barrier`.
- `dispositions --agent <AGENT_ID> [--disposition degraded|dead-lettered] [--include-acknowledged] [--cursor <CURSOR>] [--limit <N>]`:
  lists settled degraded or dead-lettered queue dispositions via
  `GET /api/control/agents/{agent_id}/queue/dispositions`.
- `dead-letter ack <MESSAGE_ID> --agent <AGENT_ID> --incarnation <N>`:
  acknowledges one dead-lettered entry for a specific agent incarnation via
  `POST /api/control/agents/{agent_id}/queue/dead-letters/{message_id}/ack`.

### Background tasks

```bash
holon task list
holon task list --limit 20 --agent builder
holon task run "Build project" --cmd "cargo build"
holon task status <TASK_ID>
holon task input <TASK_ID> --text "continue\n"
holon task stop <TASK_ID>
```

`holon task list` lists recent tasks for the target agent (`--limit` defaults
to `50`, `--agent` optional) and prints JSON. Task lifecycle commands default to
the configured default agent (or the declared caller in agent mode). Pass
`--agent <AGENT>` to inspect or control a task owned by a different public
agent. All task lifecycle commands print the corresponding JSON control-plane
or read-model response.

The former `holon task output` command and model tool `TaskOutput` are removed,
including their `block`/`timeout_ms` current-turn short wait. They are not
replaced by tail polling. Use the status response's runtime-confirmed command
file path for bounded reads, for example:

```bash
dd if="$CONFIRMED_OUTPUT_PATH" bs=1 skip=0 count=8192 status=none
```

Set the variable to the exact returned path; never derive it from an agent home
or task id. Capture can retain only a head/tail and rewrite the file at
termination. EOF is not completion; wait for a terminal task before relying on
a stable final log. Observe agent progress with bounded
[`holon tail --agent`](#agent-output-observation), which does not promise
task-exclusive output. The underlying HTTP task-output route and runtime
capture/result services remain available.

### WorkItems

```bash
holon work-item list
holon work-item list --filter open --limit 10 --agent planner
holon work-item list --filter runnable --output json
holon work-item get <WORK_ITEM_ID>
holon work-item get <WORK_ITEM_ID> --agent planner
holon work-item create "Triage failing CI"
holon work-item pick <WORK_ITEM_ID> --reason "unblock release"
holon work-item complete <WORK_ITEM_ID>
```

`list` and `get` are read-only. `holon work-item list` queries
`/agents/:agent_id/work-items?limit=<N>&filter=<FILTER>&format=result` (`--limit`
defaults to `50`) and returns the tool-shaped result object (`work_items` plus
`context`, `filter`, `returned`, `total_matching`, and `limit`). Pass
`--filter <FILTER>` to narrow results (`all`, `current`, `open`, `completing`,
`completed`, `queued`, `yielded`, `blocked`, `waiting_for_operator`, or
`runnable`; default `all`) and `--output <auto|json|text>` (default `auto`):
`auto` prints `id<TAB>objective` lines on a terminal and pretty JSON otherwise;
`text` always prints the lines, and `json` always prints JSON. `holon work-item
get` prints the `WorkItemRecord` JSON returned by
`/agents/:agent_id/work-items/:work_item_id`. The `create`, `update`, `pick`,
and `complete` subcommands mutate WorkItem state and return the corresponding
control-plane response.

### Timers

```bash
holon timer create --after-ms 60000 --title "Heartbeat" --instruction "Run heartbeat check"
holon timer create --at 2026-12-23T15:30:00Z --reason "Follow up on deploy"
holon timer list
holon timer get <TIMER_ID>
holon timer pause <TIMER_ID>
holon timer resume <TIMER_ID>
holon timer edit <TIMER_ID> --title "Heartbeat (updated)"
holon timer cancel <TIMER_ID>
```

`holon timer` manages delayed, absolute, or recurring timers for an agent.
Timer commands follow the same peer control-plane routing as other commands:
outside agent mode they use the configured default agent unless you pass
`--agent <AGENT>`; in agent mode, omitting `--agent` targets the declared
caller, and passing `--agent <AGENT>` targets that agent without changing
caller provenance. Malformed caller context (`HOLON_CALLER_*`) fails closed
before any request is sent.

On `holon timer create`, supply one schedule: `--after-ms <MS>` (alias
`--duration-ms`), `--at <RFC3339>`, or `--calendar-expression <CRON>` with
`--timezone <TZ>`. `--at` schedules a one-shot timer at a future RFC3339
timestamp in UTC or with an explicit offset. It cannot be combined with another
schedule (`--after-ms`, `--every-ms`, or `--calendar-expression`) or with
`--timezone`. For fixed-interval timers, use `--every-ms <MS>` (also accepted
as `--interval-ms`). `--title` sets an optional display label, and
`--instruction` (alias `--reason`; `--summary` remains a legacy alias) sets the
prompt delivered when the timer fires. A timer created in agent mode uses the
caller's inherited authority instead of assuming operator authority, and fails
before sending a request if that declaration is missing or malformed. The
legacy `holon timer --after-ms <MS>` form still works, but does not accept
`--at`, `--title`, `--instruction`, or the `create` aliases (`--duration-ms`,
`--interval-ms`, `--reason`).

`holon timer get <TIMER_ID> [--agent <AGENT>] [--output auto|json|text]` reads
one timer through `/agents/:agent_id/timers/:timer_id` and returns the same
`TimerRecord` JSON as that HTTP route (`--output auto` chooses compact JSON for
non-TTY or agent-mode invocations and human text otherwise). A missing timer
exits `1`: JSON output modes (including `--output auto` when it selects JSON)
emit a structured `timer_not_found` error on stderr, while `--output text` and
TTY `auto` print a human-readable error to stderr (malformed caller context
emits `invalid_caller_context` in JSON modes before any request).
`edit` updates `--title` / `--clear-title` and
`--instruction` / `--clear-instruction` in place without changing the timer's
schedule or wakes already queued.

`pause` and `resume` print a `TimerRecord` as JSON, just like `cancel`. Pausing
sets the status to `paused` and clears `next_fire_at`. Resuming sets the status
to `active` and restores `next_fire_at`. Pausing an already paused timer
preserves its frozen delay; resuming an already active timer preserves its
schedule. Both commands fail with a conflict and a nonzero exit code for
cancelled or completed timers.

### Workspace management

```bash
holon workspace status --agent reviewer
holon workspace status --agent reviewer --include-removed --git-status
holon workspace switch --agent reviewer --workspace-id ws_1234567890
holon workspace switch --agent reviewer --execution-root-id git_worktree_root:ws_1:/repo/path
holon workspace switch --agent reviewer --path /home/user/src/project --cwd /home/user/src/project/crates
holon workspace worktree list --agent reviewer
holon workspace worktree create --agent reviewer --workspace-id ws_1234567890 --branch fix-issue --base-ref origin/main
holon workspace worktree create --agent reviewer --workspace-id ws_1234567890 --branch fix-issue --base-ref origin/main --no-activate --on-existing error
holon workspace worktree remove --agent reviewer --execution-root-id git_worktree_root:ws_1:/repo/path --return-to agent_home
holon workspace worktree remove --agent reviewer --path /home/user/worktrees/project/fix-issue --branch-policy delete-if-merged --merged-into origin/main
```

`holon workspace status` reads the target agent's workspace state through
`GET /api/control/agents/{agent_id}/workspace/state` and prints the same
`WorkspaceStateResult` payload as the `GetWorkspaceState` built-in tool
(attached workspaces, active projection, execution roots, occupancies). By
default it omits historical soft-deleted (`removed`) execution-root tombstones
(except an active projection tombstone that is visible to the agent) and skips
live `git status` checks on linked worktrees. `--include-removed` includes
those historical tombstones, `--git-status` runs the live per-worktree checks,
and `--refresh` bypasses the host's short-lived read-only Git display cache.
`--refresh` alone refreshes worktree inventory and marker scans without running
`git status`.
`holon workspace switch` activates an attached workspace, a registered
execution root, or a path inside an attached workspace through
`POST /api/control/agents/{agent_id}/workspace/switch` with the same runtime
validation as the `SwitchWorkspace` tool: exactly one of `--workspace-id`,
`--execution-root-id`, or `--path`, with optional `--cwd`. A relative `--path`
resolves from the CLI working directory, never the daemon's. The built-in tools
are not removed by these commands.

`holon workspace worktree list` reads the read-only worktree task summary
route (`GET /api/agents/{agent_id}/worktree-summary`, `{agent_id, summary}`);
it summarizes worktree-backed tasks, not the registered-worktree registry.
`holon workspace worktree create` mirrors the `CreateWorktree` tool over
`POST /api/control/agents/{agent_id}/worktrees`: `--workspace-id`,
`--branch`, and `--base-ref` are required; the new worktree is activated by
default (`--no-activate` opts out); `--on-existing reuse` (default) safely
reuses one unambiguous live worktree for the branch without resetting it,
while `--on-existing error` fails closed on any existing worktree.
`holon workspace worktree remove` mirrors the `RemoveWorktree` tool over
`POST /api/control/agents/{agent_id}/worktrees/remove` with exactly one of
`--execution-root-id` or `--path`, an optional `--return-to` (required when
removing the active root), and `--branch-policy keep` (default) or
`delete-if-merged` (which may set `--merged-into`). Removal keeps refusing
dirty, locked, unregistered, canonical, or occupied roots and retains
unmerged branches.

All five commands accept `--agent <AGENT_ID>` (in agent mode, omitting it
targets the declared caller) and `--output auto|json|text` (`auto` chooses
JSON for non-TTY or agent-mode invocations and human text otherwise). They
are peer control-plane commands: a declared caller is a trace, not an
authorization grant, and admission is independent of the declaration.
Malformed `HOLON_CALLER_*` context fails closed before any request is sent.

### Events

```bash
holon events tail --limit 20
holon events tail --order asc
holon events tail --agent benchmark-run --order asc --offline
holon events stream --after-seq 42 --max-events 100
```

`events tail --offline` reads the same stable event envelope from the local
runtime database without requiring a running daemon. Both online and offline
pages return raw event envelopes; display-level filtering belongs in clients.

### Agent inbox

```bash
holon inbox status
holon inbox read --limit 20
holon inbox read <ENTRY_ID>
holon inbox read --ack-through 42 --limit 20
holon inbox context 42 --before 5 --after 5
holon inbox lookup --operation-key <KEY>
holon inbox ack --id <ENTRY_ID>
holon inbox ack --through 42
holon inbox webhook url --policy coalesced --quiet-window-ms 5000 --max-hold-ms 30000
holon inbox webhook list
holon inbox webhook rotate
holon inbox webhook revoke
holon inbox sub [--agent ID] add <EVENT_NAME> [--connector ID] [--arg KEY=VALUE]... [--args-json JSON] [--policy coalesced|quiet] [--quiet-window-ms MS] [--max-hold-ms MS] [--delivery auto|poll|stream|push] [--retire-on-terminal true|false] [--ttl DURATION] [--receive-filter JSON] [--wake-filter JSON]
holon inbox sub [--agent ID] list
holon inbox sub [--agent ID] status <BINDING_ID>
holon inbox sub [--agent ID] doctor [BINDING_ID]
holon inbox sub [--agent ID] remove <BINDING_ID>
holon inbox subscribe <EVENT_NAME> ...
holon inbox follow <CONNECTOR> --list [--agent ID]
holon inbox follow <CONNECTOR> <TEMPLATE> <TARGET> [--dry-run] [--agent ID]
holon inbox follow-pr <OWNER/REPO#NUMBER> [--connector ID] [--agent ID]
```

`holon inbox` reads an agent's persisted inbox ledger and manages dedicated
inbox webhook bindings and MCP event subscriptions. `holon inbox status`
aggregates inbox watermarks, available connector access, and active
subscriptions in one view. `holon inbox follow <CONNECTOR> --list` calls the
connector's read-only `follow_list` tool and returns its follow catalog
(`{version, templates}`); template names and target syntax are defined by the
connector. With both `<TEMPLATE>` and `<TARGET>`, `holon inbox follow` calls
`follow_expand` and applies the resulting v1 plan of 1–16 subscriptions on that
connector. Holon validates the plan, requires event access for every feed, and
rejects duplicate feeds; with `--dry-run` it prints the planned `create`,
`resume`, or `reuse` actions without changing subscriptions. Applying the plan
reuses compatible active subscriptions, resumes matching paused or degraded
ones, and creates missing ones. Multiple existing matches for one feed, or
incompatible settings on an active or degraded match, fail before any change;
on partial failure, only subscriptions created by that call are rolled back.
`holon inbox follow-pr OWNER/REPO#NUMBER` is the GitHub pull-request shorthand:
it requires connector access and creates or reuses only the two narrow per-PR
subscriptions (`github.pr.activity` and `github.pr.checks_settled`), with the
same conflict and rollback behavior. Omit `--agent <AGENT>` to
target the calling agent in agent subprocess mode (malformed `HOLON_CALLER_*`
variables fail closed) or the configured default agent in operator mode. An
explicit target takes precedence. Webhook management requires the target's
`ExternalTrigger` capability. On `webhook` and `sub`, pass
`--agent <ID>` before the leaf subcommand (for example
`holon inbox sub --agent reviewer list`).

`read` accepts `--binding <ID>`, `--group <KEY>`, `--group-by-key`,
`--after <POSITION>`, `--ack-through <POSITION>`, `--limit <N>` (default 50,
max 200), and `--include-acked`. `webhook url|rotate|revoke` default `--name`
to `"default"`; `url` defaults `--policy` to `coalesced` (`coalesced` or
`quiet`) and defaults `--quiet-window-ms` and `--max-hold-ms` to `0`.

`context <POSITION>` is read-only. It returns the anchor plus up to `N`
preceding and following entries from the same recorded conversation (`--before`
and `--after`, range `0–50`, default `10`), in ascending position order, without
acknowledging entries. The response contains `anchor_position`, `scope`,
`before`, `after`, `entries`, and `retained_floor_position`. When the anchor has
no reliable conversation key, `scope` is `anchor_only_no_reliable_key`, the
window contains only the anchor, and both boundaries are `uncertain`.
Otherwise `scope` is `same_conversation`. `before` is `more`,
`retention_truncated` (the window reached a pruned prefix), `natural_end`, or
`uncertain`; `after` is `more`, `natural_end`, or `uncertain`. A boundary is
`uncertain` when a recorded binding gap or an older generation without intact
history leaves it unproven. A missing or expired anchor returns `404`.

`lookup` requires exactly one of `--entity-key <KEY>` or
`--operation-key <KEY>`. It is read-only and returns retained delivery metadata
in ascending position order, including acknowledged entries. `--after <POSITION>`
defaults to `retained_floor_position`, and `--limit <N>` defaults to `50` (max
`200`). The response contains `entries`, `next_after_position`, `has_more`, and
`retained_floor_position`. Business keys are optional structured values
supplied by trusted event plugins: a `v1:`-prefixed key of at most `512`
encoded bytes. They are never inferred from payload text, arrival time,
delivery ID, or subscription name, and malformed keys are rejected. A miss does
not prove an operation never occurred. The built-in webhook and the current MCP
decode path do not guarantee business keys, so `lookup` can return an empty
page even for events that were delivered.

`sub add` opens or idempotently resumes an MCP event subscription. Defaults:
`--policy coalesced`, `--delivery auto` (prefers streaming, otherwise `poll`),
and `--retire-on-terminal true`. On `--delivery` (both here and on
`holon config connector bind`), `push` is accepted as a standard alias for
`stream`; both select the JSON-RPC `events/stream` streaming delivery mode. `--ttl` accepts positive durations with
`ms`, `s`, `m`, `h`, or `d` suffixes (for example `500ms`, `30s`, `15m`, `2h`,
`1d`); bare numbers are interpreted as seconds. Repeating `sub add` for the
same agent, installation, event name, and canonical arguments is idempotent and
returns `binding_id`, `connector_id`, `event_name`, `delivery_mode`,
`status`, `generation`, `start_position`, and `created`. Incoming subscription
events are written to the agent's inbox and consumed with `holon inbox read`
and `holon inbox ack`. `subscribe` is a top-level shorthand equivalent to
`sub add` and accepts the same options.

`--receive-filter` and `--wake-filter` on `sub add` (and `webhook url`) each
accept one JSON object `{"include": {...}, "exclude": {...}}`. A match object
may contain `group_key` and `event_name` string arrays. Matching is exact,
case-sensitive, and untrimmed: values within a field are ORed, every field
present in the match object must match (AND), a specified field matches only
when the event carries that metadata, `{}` matches every event, and an empty
array matches nothing. `exclude` takes precedence, and omitting `include`
allows any event not excluded. `receive` controls retention and `wake` controls
whether a retained event may trigger an unsolicited wake; an omitted layer has
no rule. `sub add` and webhook ensure submit the full filter configuration, so
omitting both flags clears any existing rules.

`sub doctor [BINDING_ID]` runs a read-only health check on one subscription or,
when `BINDING_ID` is omitted, on all subscriptions for the target agent. It
prints a human-readable summary by default and structured JSON with `--json`.
The diagnostic view returns only binding ID, generation, status, checkpoint
presence, gap state, and diagnosis fields; it never includes subscription
arguments, checkpoint tokens, or raw worker error messages.

`sub remove <BINDING_ID>` fences the binding generation and cancels armed wait
claims before stopping the worker so late events cannot be re-admitted after
shutdown.

### Connector tools

```bash
holon connector list [--agent ID]
holon connector tools <CONNECTOR_ID> [--agent ID]
holon connector call <CONNECTOR_ID> <TOOL_NAME> [--arg KEY=VALUE]... [--args-json JSON] [--args-stdin] [--timeout DURATION] [--agent ID]
holon connector sessions <CONNECTOR_ID> [--agent ID]
holon connector session kill <CONNECTOR_ID> <SESSION_KEY>
holon connector restart-sessions <CONNECTOR_ID>
```

`holon connector` (alias `holon mcp`) inspects and invokes tools on bound
instances through the runtime host without handing raw credentials to agent shells,
and manages pooled MCP tool sessions on a running daemon.

- `list` returns enabled instances bound to the target agent.
- `tools <CONNECTOR_ID>` lists the tools exposed by the agent's bindings.
- `call <CONNECTOR_ID> <TOOL_NAME>` executes an exposed tool on the host.
  Each `--arg KEY=VALUE` parses `VALUE` as a JSON literal (number, boolean,
  array, object, or `null`) when valid and otherwise treats it as a plain
  string. `--args-json` must be a JSON object; any `--arg` key overrides the
  same key in `--args-json`. `--args-stdin` reads one JSON object from stdin
  and is mutually exclusive with `--arg` and `--args-json`.
  **Beta** (since `v0.66.0-beta.20270101`): `holon connector call` now waits for the
  connector’s `request_timeout_ms` instead of timing out after 10 seconds
  without a response. Pass `--timeout <DURATION>` (for
  example `500ms`, `30s`, or `2m`) to cap the client wait for this call only.
  Failures before the request is sent report `control_request_not_sent`. If a
  client timeout, EOF, or connection error occurs after the request is sent,
  the in-flight request is cancelled on disconnect and the command reports
  `connector_call_result_unknown`; check upstream state before retrying.
- `sessions <CONNECTOR_ID> [--agent ID]` lists active pooled MCP tool sessions
  for that connector (optionally filtered by `--agent`). Each item includes
  `session_key`, `connector_id`, `scope`, `transport`, `idle`, `in_flight`,
  `idle_ttl_secs`, `idle_for_secs`, `last_activity_at`, `reuse_count`, and
  optional `agent_id`, `child_pid`, and `exclusive_keys`.
- `session kill <CONNECTOR_ID> <SESSION_KEY>` terminates one active pooled
  session by `session_key`. Empty keys are rejected; an unknown session returns
  `session_not_found`.
- `restart-sessions <CONNECTOR_ID>` evicts all pooled sessions for that
  connector and cancels and rebuilds its active subscription workers while
  preserving binding generations, remote checkpoints, and connector
  configuration. Returns `evicted_pooled_sessions`,
  `stopped_subscription_workers`, and `restarted_subscription_workers`.

Returned MCP `image` blocks are decoded and written to
`$AGENT_HOME/tmp/mcp-<uuid>.<ext>` (`png`, `jpg`, `webp`, or `gif`; other MIME
types use `.bin`), then replaced in the tool result with
`{ "type": "image", "mime_type": "...", "byte_len": N, "saved_path": "..." }`.
Text blocks are returned unchanged.

Only the selected agent's bindings apply, regardless of caller.
An unbound instance or a tool name outside the
binding is rejected with `403 mcp_grant_denied` (or `404 source_unavailable`
when the instance is missing or disabled).
The `connectors.bindings[].tools` list limits catalog exposure and invocation
by tool name; it is not a parameter-level authorization policy. Requires a
running runtime.

### Terminal UI

```bash
holon tui
holon tui --no-alt-screen
holon --profile lab tui
holon tui --connect http://remote:8787 --token "secret"
```

### Multi-turn tasks

```bash
holon run --max-turns 5 "Write a Rust function with tests"
holon run --workspace-root /path/to/project "Analyze this codebase"
holon run --agent builder --workspace-root /path/to/project "Fix build errors"
```

## Key Options Reference

### `holon run` options

| Option | Description |
|--------|-------------|
| `--agent <AGENT>` | Target a specific agent |
| `--create-agent` | Create agent if not exists |
| `--template <TEMPLATE>` | Agent template for new agents |
| `--authority-class <CLASS>` | Authority class: `operator-instruction`, `runtime-instruction`, `integration-signal`, `external-evidence` (alias: `--trust`) |
| `--json` | Machine-readable JSON output |
| `--max-turns <N>` | Limit agent turns |
| `--no-wait-for-tasks` | Don't block on background tasks |
| `--workspace-root <PATH>` | Workspace root directory |
| `--cwd <PATH>` | Working directory |
| `--home <PATH>` | Holon home directory |

### `holon serve` options

| Option | Description |
|--------|-------------|
| `--port <PORT>` | Listen port |
| `--host <HOST>` | Bind host |
| `--listen <ADDR>` | Listen address |
| `--access <MODE>` | `local`, `tunnel`, `cloudflare`, `lan`, `tailnet` |
| `--token <TOKEN>` | Bearer token for auth |
| `--token-file <PATH>` | Read token from file |
| `--advertise <URL>` | Advertised URL |
| `--cloudflare-token-file <PATH>` | Named Tunnel connector token file; requires `cloudflare` access and an HTTPS advertised hostname |
| `--web-dist <PATH>` | Web assets directory; persisted as an absolute path |
| `--reset-serve-options` | Discard inherited serve intent; resolve explicit CLI/env and defaults |
| `--desktop-integration[=true\|false]` | Allow authorized Finder actions on the daemon host; macOS only, independent of LAN/Serve; default off |
| `--desktop-integration-if-unconfigured` | Enable desktop integration only if no profile or valid legacy intent exists when accepted under the lifecycle lock; explicit desktop options win; cannot combine with reset |

### `holon daemon start` options

| Option | Description |
|--------|-------------|
| `--port <PORT>` | Daemon port |
| `--access <MODE>` | Access mode (same as serve) |
| `--host <HOST>` | Bind host |
| `--listen <ADDR>` | Listen address |
| `--token <TOKEN>` | Auth token |
| `--token-file <PATH>` | Read token from a file; persist only its absolute path |
| `--advertise <URL>` | Advertised URL |
| `--cloudflare-token-file <PATH>` | Same as serve; persists the absolute path, not the connector token |
| `--web-dist <PATH>` | Web assets directory |
| `--reset-serve-options` | Same as serve; also available on daemon restart |
| `--desktop-integration[=true\|false]` | Same as serve; restart inherits the setting unless explicitly overridden |
| `--desktop-integration-if-unconfigured` | Same as serve; also available on restart; a request-only first-launch hint, not a persistent override |

### `holon agent create` options

| Option | Description |
|--------|-------------|
| `--template <TEMPLATE>` | Built-in or path template |
| `--driver <native\|acp>` | Execution driver override for the template's `[execution]` section (default: `native`) |
| `--harness-profile <PROFILE>` | ACP harness profile (requires `--driver acp`) |
| `--acp-role <ROLE>` | Role text for the ACP harness (requires `--driver acp`) |
| `--acp-model <MODEL>` | Model for the ACP harness (requires `--driver acp`; saved as a per-agent ACP model request) |

When `holon agent create` runs without an explicit initial message, the CLI
derives a one-time response-language hint from the caller's locale
(`LC_ALL`, then `LC_MESSAGES`, then `LANG`) so the new agent's first default
bootstrap reply matches the terminal language. The hint only shapes that first
reply; it is not persisted as an agent preference, and an unmapped or missing
locale simply omits it.

### `holon solve` options

| Flag | Type | Default | Description |
|------|------|---------|-------------|
| `REF` (positional) | string | (required) | GitHub URL, `owner/repo#NN`, or `#NN` |
| `--repo` | string | — | Repository for numeric-only refs |
| `--base` | string | `main` | Base branch for fix branches |
| `--goal` | string | — | Override the agent's reading of the target |
| `--role` | string | — | Extra role context passed to the agent |
| `--agent` | string | `github-solve` | Agent ID to use or create |
| `--template` | string | `github-solver` | Template for the agent |
| `--model` | string | — | Override the configured model |
| `--max-turns` | integer | — | Maximum agent turns before a forced stop |
| `--authority-class` (alias `--trust`) | string | `operator-instruction` | Trust level for the run |
| `--json` | flag | false | Print JSON instead of text |
| `--home` | path | `~/.holon` | Holon home directory |
| `--workspace` | path | — | Working directory for the agent |
| `--cwd` | path | — | Current working directory for the agent |
| `--input` | path | — | Input context directory |
| `--output` | path | — | Output artifacts directory |

## See Also

- [Configuration Reference](/reference/configuration.md) — Config keys and credential management
- [HTTP Control Plane](/reference/http-control-plane.md) — HTTP API design philosophy
- [Getting Started](/getting-started/first-agent.md) — Setup tutorial
- [Guides](/guides/) — Task-oriented workflows and verification steps
