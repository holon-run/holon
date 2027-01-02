---
title: "RFC: MCP Event Plugin Contract and UXC Embedded Host"
date: 2026-12-03
status: draft
issue:
  - 4772
  - 5140
  - 5471
  - 5472
  - 5582
  - 5609
  - 5632
  - 5903
---

# RFC: MCP Event Plugin Contract and UXC Embedded Host

## Summary

An **event plugin** is a standard MCP server (`2026-07-28`) that advertises the
MCP Events extension (`io.modelcontextprotocol/events`,
[SEP-3415](https://modelcontextprotocol.io/seps/3415-events-extension)) for
inbound occurrences and standard `MCP Tools` (`tools/list`, `tools/call`) for
on-demand context queries and outbound replies. Holon acts as the MCP client
host and commits accepted inbound occurrences into the
[Holon Event Inbox](./holon-event-inbox.md) (`inbox.db`).

The plugin **never** implements a Holon mailbox, agent routing table, wake
notification policy, consumer ACK ledger, or `WaitFor` matcher—all of those
belong to `holon-inbox` and the runtime scheduler. Conversely, Holon core never
embeds vendor-specific SaaS schemas (GitHub, Feishu/Lark, JMAP/IMAP email,
Telegram).

To avoid maintaining duplicate MCP transport, request signing, and OAuth2
refresh code while keeping a **single, self-contained Holon deployment**, Holon
embeds **`uxc::mcp::McpClient`** (`holon-run/uxc#481`) purely as an in-process
Rust library:

1. **Zero external `uxc` binary or `~/.uxc/` directory**: Users install only
   `holon` and configure everything through Holon CLI and Holon Web GUI. All
   plugin credentials and OAuth refresh state live in Holon's unified credential
   store (`$HOLON_HOME/credentials.json`).
2. **Host-injected credentials & OAuth refresh writeback**: `RuntimeHost`
   resolves credentials from `$HOLON_HOME/credentials.json` and injects them in
   memory into `uxc::mcp` alongside a refresh-persistence callback—`uxc::mcp`
   provides the protocol/signing/OAuth refresh engine without ever reading or
   creating `~/.uxc/`.
3. **Both `events/*` and on-demand `tools/call` execute inside `RuntimeHost`**:
   Agents invoke plugin tools on demand via `holon mcp <tools|call>` over
   `HOLON_CALLER_*`. Agent shell sandboxes never need filesystem access to
   `credentials.json` or raw tokens in their environment, and standing model
   `tools[]` stay free of plugin schema bloat.

---

## Relationship to Companion Planes (Events vs. Tools vs. Tasks)

Replacing the standalone `AgentInbox` daemon (`holon-run/agentinbox#293`) uses
two standard MCP capabilities hosted by `RuntimeHost` via embedded `uxc::mcp`—
without introducing a second asynchronous task scheduler into `holon-runtime`:

| Capability Plane | Protocol Surface | Role in Holon |
| :--- | :--- | :--- |
| **Inbound Event Stream** | `io.modelcontextprotocol/events` (`events/list`, `events/poll`, `events/stream`, optional signed `events/subscribe`) | Host-driven background intake through embedded `uxc::mcp` into `inbox.db` (`BindingKind::McpSubscription`). Zero LLM turns on intake; wakes are gated by `holon-inbox`. |
| **Context Query & Outbound Reply** | Standard MCP `tools/list` & `tools/call` (e.g. `get_message_context`, `save_attachment`, `read_message_body`, `send_reply`) | Invoked on demand after an agent wakes via **`holon mcp <tools|call>`**, proxied by `RuntimeHost` through `uxc::mcp::McpClient::call_tool` (following [Prompt Single-Owner Architecture and Tool Surface Convergence](./prompt-ownership-and-tool-surface-convergence.md) so low-frequency adapter tools do not bloat standing `tools[]`, and requiring no standalone `uxc` binary on the host). |
| **One-Shot Long RPC Jobs (`MCP Tasks`)** | `io.modelcontextprotocol/tasks` | **Out of scope for `holon-runtime` core.** Standing/ephemeral event watching (including PR CI rollup) uses `MCP Events` + `holon-inbox`; occasional slow `holon connector call` invocations run inside Holon's existing background `ExecCommand` + `WaitFor(wake = "task_result")`. |

---

## Transport Host & Unified Credential Boundary

### 1. Embedded `uxc::mcp` Transport (`holon-run/uxc#481`)

Holon connects to configured MCP plugins in-process through `uxc::mcp` without
spawning a `uxc` CLI wrapper or requiring the `uxc` background daemon:

- **Dependency isolation**: Holon depends on `uxc`'s lightweight embedded MCP
  surface (`embedded-mcp` feature / `uxc-mcp` subcrate) with **no** transitive
  `rusqlite` (`libsqlite3-sys`) or `tonic` gRPC dependencies, preserving single
  SQLite linkage and bounded CI compile times.
- **Supported transports & operations**:
  - `McpEndpoint::Stdio`: executes an operator-registered binary with literal
    `argv` (never through a shell), controlled credential-template environment
    injection for the child process only, bounded timeouts, and deterministic
    child reap on `close()`. Holon lazily creates a temp directory per
    installation under `$HOLON_HOME/tmp/connectors/` and supplies `TMPDIR`
    (`TMPDIR`, `TMP`, and `TEMP` on Windows), without overriding explicit
    connector `env` values. On Unix the managed directories are mode `0700`.
    Managed path components cannot be symbolic links or, on Windows, other
    reparse points such as directory junctions.
    Temp files survive catalog sync and upgrades, but connector removal
    deletes the managed directory. This is a default location, not a sandbox.
  - `McpEndpoint::StreamableHttp`: connects to an explicit `http`/`https` MCP
    endpoint with host-supplied auth material/refresh hooks and redacted
    transport errors (`McpError` never leaks raw URLs, headers, or credentials
    into logs or agent-visible errors).
  - **Unified client surface**: `McpClient` handles discovery, `list_events_page`,
    `poll_events_once`, `events/stream`, `list_tools`, and `call_tool`.

### 2. Unified Holon Credential Store & Operator Grants (`$HOLON_HOME`)

| Responsibility | Owner | Why |
| :--- | :--- | :--- |
| **Credential storage & configuration UX** | **Holon (`$HOLON_HOME/credentials.json`, Holon CLI & Web GUI)** | Keeps `$HOLON_HOME` completely self-contained for Docker volumes, multi-instance isolation, and single-binary installs where `uxc` CLI is absent. Extends `holon-config` `credentials.json` to support multi-field secrets and OAuth2 token/refresh state alongside LLM and web-provider profiles. |
| **Protocol signing & OAuth2 token refresh execution** | **Embedded `uxc` library (via host `CredentialProvider` callback)** | Reuses `uxc`'s battle-tested HTTP auth headers, request signers, child env template materialization, and OAuth2 refresh flow in memory; refreshed token state is persisted back to `$HOLON_HOME/credentials.json` through Holon's callback—never touching `~/.uxc/` and eliminating refresh-token split-brain across inbound `events/*` and outbound `tools/call`. |
| **Plugin installation, credential binding & per-agent grants** | **Holon Control Plane** | Operators register trusted plugin installations, bind an installation to a named Holon credential profile, and grant concrete `(agent_id, connector_id, allowed_events, allowed_tools)` scopes; `allowed_arguments` remains advisory binding metadata. |

Agent subprocesses (`HOLON_CALLER_*`) interact only with `RuntimeHost` over
local HTTP:

- An agent **never** needs filesystem read access to `$HOLON_HOME/credentials.json`
  and never receives raw plugin credentials in its shell environment.
- An agent **cannot** supply arbitrary executable paths, arbitrary HTTP URLs, or
  arbitrary credential profile names.

---

## Discovery, Grant Intersection, and Ambiguity Rules

### 1. Discovering Scope Is Not Granting Access

1. At installation registration or reconnect, Holon inspects handshake
   capabilities (`McpDiscovery.capabilities`) for `io.modelcontextprotocol/events`
   (`MCP 2026-07-28`, pinned reference revision
   [`SEP-3415`](https://github.com/modelcontextprotocol/ext-events/blob/c77b84395eff0ae32f53b0516c2214fe276ed050/specification/beta/events/events.mdx))
   and `tools`. If `events` is absent on an event operation, Holon rejects it
   without falling back to private RPC methods.
2. Holon pages through `events/list` and `tools/list` (bounded page count),
   recording each `EventDescriptor`'s `name`, `inputSchema`, `payloadSchema`,
   and advertised `delivery` modes (`push`, legacy `stream`, `poll`, `webhook`),
   plus tool schemas.
   - **Delivery mode negotiation (`#5582`)**:
     - `push` (using JSON-RPC `events/stream`) and legacy `stream` represent the
       same streaming capability across discovery, grant recheck, startup, and
       recovery. An empty `allowed_delivery` allows both poll and streaming; a
       poll-only grant (`["poll"]`) MUST NOT be relaxed to allow `push` or
       `stream`.
     - When creating a new non-exclusive binding, Holon intersects server
       capabilities (omitted/empty `EventDescriptor.delivery` defaults to
       `["poll"]`) with the agent's effective grant: `Auto` prefers streaming
       first (`push` -> legacy `stream` -> `poll`); explicit stream (`stream` or
       `push`) selects only streaming (`push` -> `stream`); explicit `poll`
       selects only `poll`. Empty intersection fails explicitly.
     - Persisted bindings recover with their persisted `delivery_mode` and
       `remote_checkpoint` without auto-switching on upgrade: persisted `poll`
       remains `poll`; persisted legacy `stream` may connect to servers
       advertising `push` or `stream`. If the persisted delivery capability is
       no longer advertised by the server, Holon fails explicitly, preserves
       `remote_checkpoint`, never falls back across modes, and never dual-reads.
     - Standard replayable sources do not require `_meta["io.holon.consumption"]`
       to connect; known or declared exclusive sources still enforce exclusive
       contract validation and route through `ExclusiveSourceHostManager`.
3. Before opening any subscription or executing `tools/call`, Holon validates
   arguments against the descriptor's `inputSchema`. Binding grants authorize
   the installation, event or tool name, and delivery mode, not individual
   argument values:
   - `events[].allowed_arguments` is advisory metadata retained for
     compatibility and operator inspection. It is readable and writable, but
     it never blocks subscription admission or ongoing delivery. A binding
     written with `repo = "holon-run/holon"` therefore admits
     `{ "repo": "other/repo" }`, wildcard strings, or an omitted key that the
     event contract marks optional.
   - Exact-agent and wildcard-agent event grants are additive. A delivery mode
     is allowed if any applicable grant for the event allows that mode; grant
     order does not affect authorization.
   - The event source's `inputSchema` remains authoritative for required and
     invalid subscription arguments.
   - An upstream `401`/`403` refusal is recorded and surfaced as an
     authentication/permission error—never a trigger to silently try another
     credential profile.

### 2. Deterministic Binding When Plugins Overlap

Event and tool names are local to an MCP server. Subscription creation resolves
against eligible **(installed plugin instance + bound Holon credential profile +
operator grant)** tuples:

- **Zero matches**: return `source_unavailable`.
- **Exactly one match**: bind automatically.
- **Multiple matches** (e.g. `github-work` and `github-personal` both grant the
  event): return `ambiguous_source` listing safe candidate `connector_id`
  handles without opening network delivery—never pick an implicit install-order
  winner, fail over silently, or fan out implicitly.

Repeating the identical `(owner_agent_id, connector_id, event_name, canonical_arguments)`
subscription while active is idempotent and returns the existing `InboxBinding`
and its `position`. Regrants or incompatible schema changes fence the previous
`inbox_bindings.generation`.

Poll workers recheck the grant on each poll, and stream workers recheck it
before committing events or heartbeat progress. The recheck covers the event
grant, installation availability, and delivery mode; advisory
`allowed_arguments` does not participate. Loss of authorization retires the
binding with a revocation reason, including when its pinned delivery mode
is no longer allowed but another mode still is. There is no automatic delivery
mode switch. If the authorization check cannot complete, the worker commits
nothing, records degraded health, and retries with backoff instead of retiring.

Replayable poll collection is owned by the daemon's **Replayable Source Stream**
scheduler (`Source Host -> Stream -> Subscription`), independent of tool
`session_scope`. New configurations, templates, CLI flags, and GUI forms do not
expose `poll_scope` or any replacement toggle:

- **Verifiable eligibility (GitHub first)**: Coalesced Stream fetching applies
  automatically only when Holon verifies **both** trusted installation
  provenance (an official Registry MCP package `github-mcp` /
  `agentinbox-github-mcp`, or an audited stdio launch of
  `agentinbox-github-mcp` / official package runner
  `@holon-run/agentinbox-plugin-github`) **and** live MCP event-source
  semantics (`io.modelcontextprotocol/events`, audited GitHub `serverInfo.name`,
  audited descriptor in `{github.repo.events, github.repo.ci_runs,
  github.pr.activity, github.pr.checks_settled}` supporting `poll`, and
  `_meta["io.holon.consumption"] = { "schemaVersion": 1, "mode": "replayable",
  "recovery": "cursor_replay" }`). Unknown sources, custom packages, disguised
  same-name binaries without verified semantics, and streaming subscriptions
  remain isolated per binding.
- **Explicit Stream boundary**: Within one daemon, a Replayable Stream is keyed
  by `(connector_id, effective_collection_config_digest, auth_boundary_digest,
  event_name, repo_scope, canonical_arguments, max_events)`. `effective_collection_config_digest`
  covers transport/package lock/env/timeouts/poll interval and excludes
  tool-only fields (`session_scope`, `idle_ttl_secs`, `exclusive_keys`).
  `auth_boundary_digest` includes connector ID, delivery mode, credential
  profile, and credential version fingerprint. Local delivery `filters`
  (`receive` / `wake`) never split a Stream.
- **Independent progress & fencing**: Within a Stream, each turn freezes a
  batch at one **equal opaque checkpoint** and fetches one page. Lagging
  subscriptions catch up from their own persisted checkpoints and re-coalesce
  once aligned. Delivery independently rechecks authorization, binding
  generation, effective config, credential version (holding
  `CredentialStoreLock`), expiry, expected checkpoint, local filters, dedup,
  quotas, ACK, and wake per binding. One failing or backpressured target never
  blocks healthy peers or advances its checkpoint from peer success. Stale
  fetches after credential rotation, revocation, or binding recreation are
  fenced and discarded without leaking secrets into diagnostics.
- **Cross-repo cursor responsibility & opaque boundary (`#5632`)**:
  - The outer `cursor` field follows the MCP Events protocol (`SEP-3415`), while
    the serialized cursor string content is owned entirely by the plugin.
  - **Plugin responsibility**: Any plugin advertising
    `io.holon.consumption = { schemaVersion: 1, mode: "replayable", recovery: "cursor_replay" }`
    MUST produce stable, canonical, repeatable cursor serializations (for
    example, canonical object key ordering and deterministic set ordering) and
    MUST emit byte-identical cursors if and only if complete recovery semantics
    are equivalent. Plugins MUST NOT encode creation-time wall-clock values
    (such as `api.now()` in `pullsBaseline`, `pullsWatermark`, or
    `issuesBaseline`) or other non-progress metadata into fields that prevent
    semantically equivalent subscriptions from converging.
  - **Runtime responsibility (opaque + full exact-match)**: Holon treats every
    cursor strictly as an opaque token and groups Replayable Stream turns solely
    by exact string equality on the full cursor. The runtime MUST NOT decode,
    inspect, guess, or merge cursors by subfields, and MUST NOT introduce
    runtime-side progress digests or plugin-specific cursor matching rules.
  - **Progress & isolation**: Different recovery progress MUST NOT merge;
    subscriptions merge only after catching up to an equal full cursor.
    Per-binding checkpoints, deduplication ledgers, delivery, ACK, recovery, and
    authorization boundaries remain strictly isolated.
  - **Legacy compatibility, rollback & capability evolution**: Older plugins
    without `_meta["io.holon.consumption"]` (such as published `0.1.0`) stay
    per-binding fail-closed and never enter Replayable Streams. Upgraded plugins
    MUST remain compatible with legacy cursors: a legacy cursor may converge
    with a canonical cursor only when the plugin can prove complete recovery
    equivalence; otherwise it preserves legacy semantics so the binding executes
    independently without guessed migration or runtime parsing, and records an
    observable compatibility diagnostic. Rollback to an older plugin or older
    host must keep cursors readable or fail closed to per-binding isolation
    without relying on guessed cursor fields. Future cursor capability changes
    MUST be negotiated through explicit, versioned cross-repo contract
    declarations rather than implicit runtime assumptions.
- **Legacy `poll_scope` migration**: Omitted and legacy `"poll_scope": "shared"`
  both use automatic verifiable Stream admission (`shared` is omitted on save).
  Legacy explicit `"poll_scope": "per_agent"` continues to read, keep the
  connector isolated per binding, and preserve `"per_agent"` across config
  round-trips, unrelated edits, and restarts without silently relaxing
  isolation. Restoring a grant does not restart a retired binding; the agent
  must subscribe explicitly.

Replayable Source Streams apply **only** to verified replayable, non-consuming
poll sources (initially GitHub). Single-consumer sources whose upstream streams
cannot be independently replayed per binding (such as Telegram Bot API
`getUpdates` and Feishu/Lark long-connection live events) MUST NOT use
Replayable Streams or per-binding `events/poll` workers; they follow the
[Exclusive Single-Consumer Event Sources (Contract v1)](#exclusive-single-consumer-event-sources-contract-v1-5471--5472)
contract below.

---

## Delivery Modes, Wake-Gate Hints, and Auto-Retirement

### 1. Phased Delivery Modes into `inbox.db`

Holon selects only from delivery modes advertised by the `EventDescriptor` and
enabled by host policy:

| Phase & Mode | Establishment and Transport | `inbox.db` Durable Receipt & Recovery |
| :--- | :--- | :--- |
| **Stage 1: Poll (`poll`)** | Host worker calls `McpClient::poll_events_once` with `(name, arguments, cursor, max_events)`, sending JSON `null` when no checkpoint is stored. Drains `has_more` within local rate budgets, otherwise sleeps `max(next_poll_ms, min_poll_interval)`. **Zero model turns.** | Commits the page, checkpoint and binding health in **one** `InboxStore::ingest_poll_page` transaction. A successful empty page activates an `opening` binding or recovers a `degraded` binding without inserting an entry or waking the agent for an event. |
| **Stage 2: Push / Stream (`push`, legacy `stream`)** | Host opens `events/stream` through `McpServerHost` backed by embedded `uxc::mcp` with `(name, arguments, optional cursor)`, routing `notifications/events/active`, `/event`, and `/heartbeat` independently per stream handle. | Marks binding `active` on `/active`; commits each occurrence and safe `cursor` atomically into `inbox.db` after generation, grant, and instance-boundary fencing; reconnects with each binding's own last committed `remote_checkpoint` and sets `gap_detected` when non-replayable or truncated/out-of-window. |
| **Stage 3 (Optional): Signed Webhook (`webhook`)** | Host prepares a dedicated MCP Events receiver route (separate from `/api/inbox/webhooks/{token}` and `/api/callbacks/wake/{token}`), calls `events/subscribe`, echoes verified challenge frames, and refreshes before `refreshBefore`. | Verifies Standard Webhooks signatures over raw bytes; returns HTTP `2xx` **only** after `inbox.db` commits (including idempotent duplicates). |

On poll replies, a nonempty `cursor` replaces the checkpoint as-is, an omitted
or `null` cursor clears it, and `""` leaves it unchanged. These rules apply to
empty pages and pages with events. After a clear commits, the next request
(including after reconnect or restart) sends `cursor: null`. This does not
promise replay from sources that do not support it. Other JSON types are
rejected with the field name and expected and actual types, not the value.

For embedded stdio polling, degraded health records a fixed diagnostic rather
than the plugin's error text. Remote errors keep the numeric JSON-RPC envelope
code. Holon recognizes only `GET_UPDATES_CONFLICT` and `AUTHENTICATION_FAILED`
from `error.data.code` as diagnostic hints for Telegram getUpdates conflict and
authentication failure, respectively. These hints are not a general plugin
error protocol or observed HTTP status. Errors that only describe a cause in
free text, or have an unrecognized category, show `unknown cause`. A local
transport or decode failure has no JSON-RPC code. The summary never includes raw
plugin error text or data.

On `events/poll` over stdio, a validated `GET_UPDATES_CONFLICT` in a `-32000`
response is retryable without reconnecting. Holon marks the subscription
`degraded`, retains the client and checkpoint, and does not commit a page or
wake the agent. For the nth consecutive conflict (starting at 1), it waits a
random duration in `[B, min(C, B × 2ⁿ)]`, where `B` is the larger of the minimum
poll interval and one second, and `C` is the larger of `B` and 60 seconds. The
wait is interruptible by cancellation. Committing the next successful page,
even an empty one, clears the error and resets conflict backoff. Other errors,
including actual transport disconnects, retain the existing retry behavior.

### 1a. `McpServerHost` Event-Connection Reuse and Isolation (`#5582`)

Non-exclusive `push`, legacy `stream`, and non-`shared_poll` `poll`
subscriptions reuse an MCP server process and event connection through
`McpServerHost` only when they fall within the exact same security boundary:

- **Event-only scope**: `McpServerHost` reuses event connections only. It never
  merges tool sessions (`McpSessionPool`), never merges permissions across
  bindings, never extends `shared_poll` (`replayable_stream.rs`), and preserves
  the exclusive single-consumer lease and commit semantics in `source_host.rs`
  (`#5554`). Legacy `shared_poll` and `McpServerHost` are mutually exclusive for
  every binding (zero dual-read). It requires no plugin storage directory or
  plugin database.
- **Poll reuse semantics**: Poll bindings on `McpServerHost` share the same
  server process and event connection within the security boundary while
  preserving independent per-binding scheduling, pagination (`hasMore`),
  rate limiting (`nextPollMs` / `min_poll_interval_ms`), `remote_checkpoint`,
  dedup, ACK, and wake. `McpServerHost` never coalesces MCP `events/poll`
  requests or shares cursors across bindings; upstream request coalescing and
  short-lived caching belong to the plugin. Poll-only sources (such as GitHub)
  stay on `events/poll` without opening `events/stream`.
- **Strict instance key**: Each `McpServerHost` instance is keyed by:
  1. Installation identity (`connector_id`),
  2. Resolved version digest (verified package lock/file digests or resolved
     executable metadata),
  3. Transport and launch configuration digest (transport kind, command/args or
     URL, env template keys/expressions, launch approval, and timeouts;
     excluding tool-only fields),
  4. Credential identity and revision digest (`credential_profile` ID plus
     SHA-256 fingerprint of the resolved credential profile; never plaintext
     secrets in keys or logs),
  5. Effective event authorization digest for the binding owner on that
     connector (separating exact per-agent grants and legacy
     `poll_scope: "per_agent"` isolation),
  6. Execution environment digest (`$HOLON_HOME`, managed connector temp dir,
     stdio env mode, and isolation boundary).
  When equivalence cannot be proven, Holon MUST use separate instances.
  Different events or arguments within the same boundary may share one process
  and one connection, while each binding retains independent authorization and
  dispatches independent `events/poll` calls or opens an independent
  `events/stream`.
- **Lifecycle, isolation, and fencing**:
  - Concurrent initial subscriptions for the same instance key start the server
    and connection once (single-flight).
  - Subscriptions hold reference-counted leases; cancelling one binding leaves
    peer bindings intact, and cancelling the last binding releases and closes
    the shared connection and child process.
  - Each stream is isolated behind a bounded per-stream buffer. A slow consumer
    never stalls peer streams; queue overflow fails only the affected stream
    explicitly and recovers according to capability (resuming from committed
    cursor or recording `gap_detected` when non-replayable or out of window).
  - Revocation, credential rotation, config/grant change, or instance
    generation change fences both late stream notifications and late in-flight
    `events/poll` responses before any `inbox.db` write (linearized under the
    persisted config read lock and credential store lock).
  - A shared connection crash or process exit triggers one unified backoff
    restart per instance; upon reconnect, each attached binding independently
    rechecks authorization and resumes from its own last committed
    `remote_checkpoint`.
- **Transport boundary**: Multi-stream `events/stream` multiplexing over one
  shared `McpClient` is provided by `uxc-mcp` (`EventStream`,
  `holon-run/uxc#517` / `#519`) for both stdio and Streamable HTTP. Each
  `open_event_stream` call returns an independent `EventStream` routed by
  `io.modelcontextprotocol/subscriptionId` whose `recv()` and `close()` do not
  hold the client lock, allowing concurrent streams and ordinary RPCs to run on
  one connection without Holon parsing MCP stdio framing or implementing a
  second protocol multiplexer. Streamable HTTP allows multiple concurrent SSE
  responses on the same `McpClient` without requiring a single TCP socket.
  Terminal states are scoped strictly: `Terminated` ends only the affected
  stream normally; `Ended(Overflow)` and `Ended(Rejected)` affect only that
  stream. A structured `Rejected` (closed `error.data.code`) may append one
  bounded, redacted `error.message` diagnostic to the fixed `last_error`
  summary of that binding under the rules in
  [Structured Errors & Redaction](#6-structured-errors--redaction); the raw
  `error.message` and every other `error.data` field are never recorded.
  Confirmed shared connection loss triggers one unified backoff reconnect per
  instance, and each binding recovers exclusively from its own transactionally
  committed `remote_checkpoint` (never from `EventStream::latest_cursor()` or
  uncommitted positions).

### 2. Optional Plugin Hints (`_meta` -> Wake Gate & Lifecycle)

Each `SEP-3415` `EventItem` carries `eventId`, `name`, `timestamp`, `data`,
optional `cursor`, and optional `_meta`. Plugins (such as the GitHub CI rollup
plugin migrated from `agentinbox#292` / `agentinbox#293`) may attach advisory
indexing and wake-gate hints under `_meta["io.holon.inbox"]`:

```json
{
  "subject": "pr:4823",
  "groupKey": "pr:4823:ci",
  "summary": "All 29 checks passed on PR #4823 (head bf10c50)",
  "wakeClass": "immediate",
  "lifecycle": {
    "terminal": false
  }
}
```

Host normalization rules:

- `subject`, `groupKey`, and bounded `summary` populate `IncomingEvent` columns
  in `inbox_entries` (falling back to deterministic defaults when omitted).
- `wakeClass` (`"immediate"` | `"windowed"` | `"record_only"`) feeds the
  [Holon Event Inbox Wake Gate](./holon-event-inbox.md#aggregation--wake-gating-responsibility-split),
  still bounded by the binding's local `notify_policy` (`Quiet` overrides all
  plugin hints to zero unsolicited wakes).
- **Strict trust boundary**: Plugin `_meta` and `data` can **never** set
  `owner_agent_id`, `binding_id`, `authority_class` (always
  `AuthorityClass::IntegrationSignal`), or bypass `inbox.db` quotas.

### 3. Ephemeral Subscription Auto-Retirement (`retire_on_terminal` & `ttl`)

Task-scoped subscriptions (for example, watching a single Pull Request until it
merges or closes) must not leak zombie pollers:

- `holon inbox sub add` accepts `--retire-on-terminal <true|false>` (default
  `true`) and optional `--ttl <duration>`.
- A terminal occurrence (`_meta["io.holon.inbox"].lifecycle.terminal == true`,
  e.g. `PullRequestEvent.closed`) commits to `inbox.db` and passes through the
  normal wake gate before retirement. Retiring the subscription does not
  suppress an eligible wake or require a `WaitFor`.
- On terminal retirement or `--ttl` expiry, the host stops the poll/stream
  worker (or detaches an exclusive subscription), keeps the existing
  `BindingStatus` enum without adding a `retired` status, updates `status`
  together with nullable persisted `stop_reason`, and retains previously
  received `inbox_entries` under normal retention:

  | Scenario | `status` | `stop_reason` / `doctor.reason_code` | `doctor.automatic_recovery` |
  | --- | --- | --- | --- |
  | `retire_on_terminal` received a terminal occurrence | `paused` | `retired_on_terminal` | `not_needed` |
  | Subscription TTL elapsed | `paused` | `expired` | `not_needed` |
  | Connector installation or event/delivery authorization revoked | `paused` | `authorization_revoked` | `not_possible` |
  | Explicit `holon inbox sub remove` | `revoked` | `revoked` | `not_needed` |
  | Real runtime failure | `degraded` | `null` (use failure diagnosis) | existing classification |

- `last_error` records real errors only. Normal terminal retirement and TTL
  expiry clear `last_error` and `mcp_failure_kind`. Explicit `sub remove`
  keeps generation-fenced revocation without physically deleting historical
  records.
- Schema upgrade from pre-`stop_reason` databases maps only exact legacy MCP
  `paused` `last_error` strings (`retired: terminal lifecycle event` →
  `retired_on_terminal` and clears `last_error`/`mcp_failure_kind`;
  `retired: ttl expired` → `expired` and clears `last_error`/`mcp_failure_kind`;
  `revoked: grant removed or installation unavailable` and
  `revoked: delivery mode no longer granted` → `authorization_revoked`),
  without prefix guessing or touching non-MCP rows or unrelated errors.
  Existing active revocations are recognized by `status = 'revoked'`.
  Re-subscribing bumps `generation` and clears prior `stop_reason`,
  `last_error`, and `mcp_failure_kind`, so late writes from an older
  generation cannot overwrite the new generation.

---

## CLI Surface (`holon inbox sub` & `holon mcp`)

Both inbound subscription management and on-demand plugin tool invocation run
through `holon` CLI -> `RuntimeHost` without requiring an external `uxc` binary
and without adding standing model tools (`prompt_topology_inventory.json`
only shifts its embedded doc char counts; the model tool inventory stays
unchanged):

- **Inbound event subscriptions (`holon inbox sub`)**:
  - `holon inbox sub add <event_name> [--connector <connector_id>] [--arg key=value]... [--args-json <json>] [--policy coalesced|quiet] [--quiet-window-ms <ms>] [--max-hold-ms <ms>] [--retire-on-terminal <true|false>] [--ttl <dur>] [--agent <id>]`
    Validates grant + schema, opens intake, and returns `{ binding_id, connector_id, status: "opening" | "active", start_position }`.
    The `start_position` captured before intake opens is an Inbox read cursor,
    not a `WaitFor` argument.
  - `holon inbox sub list [--agent <id>]`
  - `holon inbox sub status <binding_id> [--agent <id>]`
  - `holon inbox sub doctor [<binding_id>] [--json] [--agent <id>]`
    Read-only diagnosis that reuses the existing GET list/detail subscription
    routes and the same agent/permission admission; it adds no REST route.
    Without `--json` it prints compact human-readable diagnostics; with
    `--json` it prints the route JSON unchanged. `list`/`status` CLI output
    modes are unchanged.
  - `holon inbox sub remove <binding_id> [--agent <id>]`
    Fences `inbox_bindings.generation` **before** stopping the worker or
    calling remote unsubscribe so cleanup retries never re-admit late events.
- **On-demand context & outbound reply tools (`holon mcp`)**:
  - `holon connector tools <connector_id> [--agent <id>]` — lists granted tools and
    input schemas on the plugin installation.
  - `holon connector call <connector_id> <tool_name> [--arg key=value]... [--args-json <json>] [--args-stdin] [--agent <id>]` —
    executes `McpClient::call_tool` inside `RuntimeHost` using the installation's
    bound `$HOLON_HOME/credentials.json` profile after verifying the target
    agent's effective grant.

Subscription management and tool calls follow the
[peer control-plane contract](./agent-control-plane-model.md#peer-control-plane-access).
When A selects B, resolve B's connector binding and grants. Reject a missing
binding or insufficient grant even if A has its own. `HOLON_CALLER_*` and
`x-holon-caller-agent-id` neither grant access nor restrict the target to A.

#### Subscription Diagnosis and Manual Rebuild (`holon inbox sub doctor`)

`doctor` is the read-only surface for #5185: when an MCP event subscription
stops delivering, an operator or agent needs one command that says what broke,
whether the runtime will recover it by itself, and what a human must verify
before rebuilding. It reuses the `list`/`status` GET routes and opts into
the diagnosis view with `?view=diagnosis` on both collection and detail
requests. Without that query parameter, `list` and `status` retain their
existing response contracts. No worker state is mutated.

Each diagnosed binding reports `binding_id`, `generation`, `status`,
optional `stop_reason`, `has_checkpoint`, `gap_detected`, and a `diagnosis`
object with:

- `reason_code` — `healthy` when the binding is healthy; `opening` while
  opening; `retired_on_terminal`, `expired`, `authorization_revoked`, or
  `revoked` when stopped with that reason (including legacy `status = 'revoked'`
  records); otherwise one of `unknown`, `invalid_configuration`,
  `missing_reference`, `credentials_unavailable`, `temporary_network_failure`,
  `upstream_conflict`.
  `last_error` is not a fallback classifier: old or unclassified failures
  report `unknown`, not a guessed code. Normal stopped history
  (`retired_on_terminal`, `expired`, `revoked`) reports `automatic_recovery:
  not_needed`, omits `rebuild_guidance`, does not prompt troubleshooting, and
  is not misdiagnosed as `missing_reference` if the connector is later removed.
  `authorization_revoked` remains visible with `automatic_recovery:
  not_possible` and prompts verifying connector installation and grants.
  Unknown pauses, invalid configurations, real failures, and `gap_detected`
  remain diagnosed independently; stopping one subscription is never reported
  as a source connection fault.
- `automatic_recovery` — `not_needed` / `possible` / `not_possible` / `unknown`.
- `next_step` — a single human-readable sentence.
- `rebuild_guidance` — optional; when present, a single human-readable string.

The diagnosis view omits `arguments`, `remote_checkpoint`, and `last_error`
from the GET response, so neither the human-readable nor JSON `doctor` output
includes them. Subscription arguments are operator-scoped configuration,
checkpoints are opaque upstream values, and raw error text may carry
credential material.

Manual rebuild guidance (what `rebuild_guidance` conveys and what an operator
must do before re-creating a subscription):

- Check configuration and authorization first: the connector instance, the
  agent binding, and the credential profile. A rebuild over a broken
  configuration reproduces the same failure.
- Check whether a new subscription for the same event already exists before
  creating another one; the degraded binding may already have been replaced.
- An identity or `generation` change must not assume it inherits the old
  checkpoint. Provider defaults may replay or skip events across a rebuild.
- Reconcile manually against verified upstream history or the provider's
  cursor/resumption mechanism. Do not guess coverage from local state alone.
- Unknown stays `unknown`: without evidence, a diagnosis must not upgrade
  itself to `healthy` or promise automatic recovery.

`holon connector` and `holon config connector` are the protocol-neutral
spellings; the legacy `mcp` spellings remain aliases. Agent discovery requires
tool exposure on a binding and returns only matching operations; `holon config connector
sync` is the explicit operator refresh. A remote schema document must be
retrieved anonymously, even when the connector has a credential profile.
If the document cannot be obtained anonymously, Holon rejects it without
retrying with installation credentials. Holon checks the initial request
origin (scheme, host, and effective port) derived from Swagger 2.0 or the
first OpenRPC server against the installation URL. A mismatch fails before
any operation request. Holon gives UXC a private local snapshot of the
document it checked rather than fetching it again. With that snapshot,
relative OpenRPC server URLs resolve against the installation URL.

Non-MCP connector instance registration and binding reject credential profiles containing
header templates before saving the configuration. Static OpenAPI headers are
for non-sensitive metadata only. Static headers and schema-declared request
headers may not override transport-owned headers. OpenAPI operations must
use a supported HTTP method. Apply the operation checks both when building
the catalog and immediately before invoking against a checked snapshot.
Explicit sync reports skipped operations without exposing them as tools.

#### Connector instance and tool exposure boundaries

Operators register instances under `connectors.instances` and relate them to
agents through `connectors.bindings`. The previous `installations`/`grants`
keys are accepted when reading existing config but are never written back.
`holon config connector bind` exposes all tools if neither `--tool` nor
`--event` is supplied. An event-only bind adds no tool exposure. `unbind`
removes the whole binding or selected tools/events, with atomic overlap
validation.

- **Security boundary:** The runtime denies an unbound agent's calls before
  dispatch or credential use and omits the instance from that agent's prompt.
  The runtime holds credentials in `$HOLON_HOME/credentials.json`, resolves
  them on the host without publishing them to agents, and keeps secret
  values out of credential diagnostics. For schema-based HTTP connectors,
  credentialed dispatch is same-origin and does not follow redirects.
  MCP `events[].allowed_arguments` is advisory metadata retained for
  compatibility and operator inspection. It does not gate subscription
  admission or ongoing delivery authorization: a binding written with
  `repo=A` still lets that agent subscribe to `repo=B`, and the event
  source's `inputSchema` decides which arguments are required or valid.
  Operators can register the same service as independent
  instances (`github-ro`, `github-rw`), each using a least-privilege
  `credential_profile`, and bind only the needed instance to each agent.
- **Exposure and misuse guardrail:** `bindings[].tools` filters the prompt
  catalog and eligible operation names, not values passed to those operations.
  It does not guard against path traversal through parameters, gateway
  rewrites, or upstream business- or tenant-level authorization failures.
  There is no parameter-level tool policy, no `sync`-time route freeze, and
  no reverse matching of dispatched OpenAPI request paths to route templates.

Bearer and Basic calls, including GraphQL introspection, use UXC's origin-bound
transport. It checks the final request URL against the installation's scheme,
host, and effective port, rejects redirects, and does not use system proxies.
OpenAPI and OpenRPC documents are fetched without credentials and used from a
validated local snapshot. Custom credential profile headers remain unsupported.
Anonymous requests do not use the origin-bound transport: a method-preserving
redirect can forward the body and static headers, so neither should carry
secrets. MCP credential behavior is unchanged.

OpenAPI connector arguments are ordinary values, not host file paths. An
operation that declares file or binary inputs is unsupported and must be
rejected rather than opening a host file. This does not affect an operator's
ability to configure a local schema file. GraphQL calls require a grant for
the named operation and accept structured variables, not raw selection
overrides.
Only MCP installations support inbox event subscriptions.

#### OpenAPI tool invocation upstream HTTP error contract (`#5903`)

For `openapi3` tool invocations (both direct-configured and package-installed),
when `uxc-client` returns `ClientError::Upstream { status: Some(300..=599), .. }`
(including blocked `3xx` redirects under origin-bound transport, without
following redirects), Holon preserves the failure channel (`Err`, outer HTTP
`502` on `POST /api/control/agents/:id/connectors/:connector_id/tools/call`,
not the `is_error` tool-result channel) and emits a dedicated error category
carrying only the numeric `u16` status:

```json
{"ok":false,"code":"connector_upstream_http_error","error":"Upstream HTTP 500","upstream_status":500}
```

- `upstream_status` is a top-level JSON integer, and `error` contains only the
  sanitized `"Upstream HTTP <code>"` string. The CLI exits non-zero and prints
  the outer `HTTP 502`, `"Upstream HTTP <code>"`, and
  `[connector_upstream_http_error]`.
- The no-body-leak boundary remains strict: upstream response bodies, API
  business `code` fields, headers, credentials, upstream URLs, caller inputs,
  and raw transport diagnostics are never forwarded, and a response body's
  `code` field never overrides HTTP status classification.
- Discovery, success responses, GraphQL, JSON-RPC, genuine MCP transport
  failures (`502 mcp_transport_error`, no `upstream_status`), statusless or
  out-of-range upstream errors, and existing `Configuration`, `Authentication`,
  `Timeout`, and `RateLimited` mappings are unchanged; Holon never infers
  `401`/`403`, `408`/`504`, or `429` back into `upstream_status`, and never
  adds retries or retryability hints.

---

## HTTP Control-Plane Connector Surface (`#5140`)

The connector model is exposed over the HTTP control plane with the same
boundaries as the CLI (`/api/control/connectors` shared routes and
`/api/control/agents/:id/connectors` per-agent routes; see the
[HTTP control plane reference](../website/reference/http-control-plane.md)):

- **One-shot path migration.** `GET /api/control/agents/:id/mcp/installations`,
  `GET /api/control/agents/:id/mcp/connectors/:connector_id/tools`, and
  `POST /api/control/agents/:id/mcp/connectors/:connector_id/tools/call` move
  to connector-spelled paths with no compatibility aliases; retired paths fail
  closed with `404` rather than deprecating gradually.
- **Current shared-write admission.** Instance
  ensure/delete, enable/disable, and shared sync require a trusted Unix
  socket, a valid control token, or an authenticated session. Unauthenticated
  loopback TCP is not sufficient. Reads, per-agent bindings, and per-agent
  sync retain generic control admission. This describes the deployed split,
  not a feature-level rule for new APIs. Changes to loopback trust belong
  in common control admission.
- **Caller declaration is audit, not authentication.** The declared caller
  (`x-holon-caller-agent-id` over HTTP) is recorded for audit and never
  substitutes for admission, widens access, or narrows it.
- **No deferred writes while the daemon is offline.** Connector configuration
  writes commit synchronously; an unreachable daemon fails the request
  immediately instead of queueing it for replay on the next start.
- **Write audit.** Each change first appends a `prepared` intent; if that
  append fails, no configuration is published and no discovery starts. A
  separate `connector_write_outcome` references the intent via
  `prepared_event_id` and reports whether replacement happened (`applied` or
  `not_applied`). An intent without an outcome does not establish success.
  All control-plane connector audits (`connector_definition_write`,
  `connector_binding_write`, `connector_write_outcome`, and `connector_sync`,
  including per-agent bind, unbind, failed writes, and per-agent sync) are
  **host-scoped** (`agent_id = NULL`, `identity_incarnation = NULL` in
  `audit_events`). Target agent selectors appear only as redacted correlation
  metadata (`data.agent_id`), never as the row owner; per-agent event queries
  do not expose host-scoped control-plane audits, binding intents identify tool
  scope, event names, argument keys and effective delivery modes (never
  argument values or credentials), and retention follows the independent
  `"host"` audit scope rather than per-agent deletion purge.
- **Sync semantics.** `POST /api/control/connectors` runs in the daemon
  and returns per-instance results. A request without a connector selector
  syncs all enabled instances. The optional `connector_id` restricts it to
  one enabled instance. `POST /api/control/agents/:id/connectors/:connector_id/sync`
  refreshes exactly one enabled connector already bound to that agent;
  it never registers instances or creates bindings.
  CLI `add` and shared `sync` wait for discovery rather than using the
  normal response-start timeout. Connection, request write, and response
  body still time out. If a connection is lost after sending `add`, use
  `config connector show` to check the stored definition before retrying.

---

## Local Schema Materialization & Granted Prompt Catalog (`#4914`)

Public tool and event declarations are materialized once per connector under
`$HOLON_HOME/connectors/<connector_id>/` (`manifest.json`, `index.md`,
`tools/<safe_name>.json`, `events/<safe_name>.json`). Unsafe or colliding names
map to `<slug>-<8hex>.json`; replacement is an atomic staged-directory swap
under a cache write lock; no credential, URL, or environment material ever
enters a snapshot. `manifest.json` records `events_state = complete |
not_enumerated`:

- `holon config connector add` saves the installation, then attempts one sync;
  failure is non-fatal and never rolls the config write back.
  For MCP, `holon config connector sync [<connector_id>]` reconnects explicitly
  **outside the runtime session pool** and enumerates `events/list` when the
  server declares the capability. Existing installations can rebuild their
  catalogs by running `sync`; `holon config connector remove` deletes both
  the current cache and any legacy `$HOLON_HOME/mcp/<connector_id>/` cache.
- Runtime self-heal maintains **tools only** and never opens extra connections
  for events. Pooled sessions refresh through the pool (so `list_changed`
  invalidation applies, compared by digest); non-pooled calls materialize only
  when `manifest.json` is missing. Both preserve a previously materialized
  events section and its state.

Agents consume schemas through files, not through the prompt. The
`connector_usage_contract` section (`PromptStability::AgentScoped`), titled
`Bound Connectors`, is injected only
for agents bound to at least one enabled instance when `ExecCommand` is available,
is pruned to the agent's bindings, inlines entries at `<= 10` visible tools, and
folds larger sets into an index reference. With `tools = ["*"]` the global
`index.md` is referenced only when every materialized event is also granted (no
materialized events counts as satisfied); otherwise the host writes a pruned
`$AGENT_HOME/.holon/connectors/<id>/index.md` whose schema links still point at the
global JSON. Unbinding invalidates affected scoped indexes; the next prompt
rebuilds indexes still needed. Unenumerated events are listed by bound name
with a `holon config connector sync` hint instead of a
fabricated schema path. Prompt rebuilds are byte-stable: no timestamps and no
connectivity state.

`holon connector call --args-stdin` reads one JSON object from stdin (mutually
exclusive with `--arg`/`--args-json`), and returned base64 `image` blocks are
decoded into `$AGENT_HOME/tmp/mcp-<uuid>.<ext>` and replaced with
`{ type, mime_type, byte_len, saved_path }` references.

---

## Exclusive Single-Consumer Event Sources (Contract v1, #5471 / #5472)

Single-consumer event sources—such as Telegram Bot API `getUpdates` (exclusive
offset queue where concurrent pollers collide with HTTP `409`) and Feishu/Lark
application long connections (live push stream where multiple receivers split or
drop occurrences without replay)—cannot be served safely by per-binding workers
or replay-oriented `shared_poll`.

Holon adopts a three-layer separation inspired by AgentInbox's
`Host / Stream / Subscription` division, implemented natively inside Holon's
connector/runtime and `inbox.db` layers without reviving a standalone daemon,
an internal EventBus, a full historical log, or config-alias grouping:

| Layer | Owner & Invariant |
| :--- | :--- |
| **Source Host** | The plugin owns upstream authentication, stable upstream identity verification, protocol execution, live connection management, and reconnection; embedded `uxc::mcp` carries the transport. Holon owns one daemon-local exclusive lease per `(trusted_provider_id, verified_environment, verified_principal_kind, verified_principal_id)`. Connector aliases cannot bypass exclusivity, and agent authorizations are never merged across shared hosts. |
| **Stream** | Each independently advancing upstream sequence owns one intake loop, one `stream_generation` fence, one source deduplication table, one bounded pending-delivery staging buffer, and one committed checkpoint in `inbox.db`. One Telegram bot's updates and one Feishu app's live event stream are each collected once—never split per chat, per descriptor, or per agent. |
| **Subscription** | The plugin validates subscription arguments and compiles them into a bounded generic routing predicate, while collected events carry stable `sourceEventId`, `eventType`, `eligibleDescriptors`, and opaque `routingKeys`. Holon owns generic predicate evaluation, authorization intersection, generation fencing, per-target ordered delivery, wake gating, and independent ACK. A plugin can never designate target agents. |

This contract introduces no cross-daemon leader election, keeps `per_agent`
tool sessions isolated, routes verified replayable GitHub sources through the
Replayable Source Stream scheduling strategy (leaving Tier 1 webhooks and
unverified replayable sources on their isolated paths), and performs no legacy
cursor migration, dual-read, or silent fallback for exclusive sources.

### 1. Trust & Identity Ownership Boundary

Every identifier in the exclusive contract has a single authoritative owner:

| Identifier / Field | Authoritative Owner | Rules |
| :--- | :--- | :--- |
| `trusted_provider_id` | **Holon trusted installation** | Derived solely from Holon's operator-registered installation / audited catalog mapping (for example `telegram-mcp`, `feishu-mcp`). Never accepted from plugin self-reporting. |
| `connector_id` (alias), `credential_profile`, raw secrets | **Holon trusted installation** | Used only to locate configuration and inject credentials into the plugin transport. **Never** used in `exclusive_host_key` or `stream_key`, and **never** echoed in diagnostics or events. |
| `owner_agent_id`, `binding_id`, `binding_generation`, grants, `receive`/`wake` filters | **Holon control plane & `inbox.db`** | Authoritative for authorization, fan-out isolation, wake gating, and ACK. Plugins never receive or assert target agents. |
| `verifiedUpstream` (`environment`, `principalKind`, `principalId`) | **Plugin (verified against upstream)** | Verified by the plugin against the upstream API/handshake using host-injected credentials (e.g., Telegram `getMe().id`, Feishu app ID + domain). Must be stable, non-empty, and credential-free; never a token, token hash, connector alias, or chat/group ID. |
| `stream` (`streamId`, `intakeScopeDigest`, `intakeArguments`) | **Plugin (from installation scope)** | Identifies the single independent upstream sequence and canonical installation-wide intake scope (e.g. Telegram installation `allowedUpdates`). Must not embed per-subscription filters such as `chatId`. |
| `route` (`RoutePredicate`), `routingKeys`, `sourceEventId`, `eventType`, `eligibleDescriptors`, `cursor`, `gap` | **Plugin (untrusted wire output, host-validated)** | Strictly schema- and bound-checked by Holon before use; cannot widen grants, execute code, or select agents. |

### 2. Versioned Consumption Declaration (`events/list`)

An MCP event plugin declares exclusive single-consumer semantics on each
`EventDescriptor` returned by `events/list` under the standard MCP `_meta`
extension key `"io.holon.consumption"`:

```json
{
  "name": "telegram.bot.updates",
  "description": "Single-consumer Telegram bot updates stream.",
  "inputSchema": { "type": "object" },
  "payloadSchema": { "type": "object" },
  "delivery": ["poll"],
  "_meta": {
    "io.holon.consumption": {
      "schemaVersion": 1,
      "mode": "exclusive_single_consumer",
      "recovery": "offset"
    }
  }
}
```

Normative rules:

- **`schemaVersion`**: Required integer; contract v1 requires `schemaVersion == 1`.
- **`mode`**: Closed enum:
  - `"exclusive_single_consumer"` — single-consumer stream using `events/resolve`
    and `events/collect`.
  - `"replayable"` — explicit marker for replayable sources; paired with
    `"recovery": "cursor_replay"` it enables automatic Replayable Source Stream
    coalescing for audited GitHub installations without user-configured
    `poll_scope`.
- **`recovery`**:
  - Required when `mode == "exclusive_single_consumer"`; closed enum:
    - `"offset"` — upstream holds an unconfirmed queue whose progress is
      confirmed only when the next `events/collect` sends the last durably
      committed cursor (e.g., Telegram Bot API `getUpdates`).
    - `"live_only"` — upstream delivers live push events with no historical
      replay across disconnects or restarts; at-least-once delivery starts only
      after Holon commits the collected batch (e.g., Feishu long connection).
  - Optional `"cursor_replay"` for `mode == "replayable"` (required to verify
    portable cursor replay semantics for Replayable Source Stream coalescing).
- **Closed object & unknown extensions**: `_meta["io.holon.consumption"]` accepts
  only `{ "schemaVersion", "mode", "recovery" }`; extra fields or credential-like
  keys are rejected. Unrelated keys under `EventDescriptor._meta` (for example
  `_meta["com.example.trace"]`) MUST be ignored by UXC and Holon and MUST NOT be
  misrecognized as an exclusive consumption declaration.
- **Known exclusive sources fail closed**: Known exclusive sources (including
  `telegram-mcp` / `telegram.bot.updates` and `feishu-mcp` /
  `feishu.chat.messages`, `feishu.mentions`, plus any installation configured as
  exclusive) MUST declare valid v1 `"exclusive_single_consumer"` metadata. If a
  known exclusive source omits `_meta["io.holon.consumption"]`, reports an
  unsupported `schemaVersion`, supplies an invalid `mode`/`recovery`, or fails
  identity resolution, Holon MUST stop and report a structured error—never
  falling back to legacy per-binding `events/poll`, migrating old cursors, or
  dual-reading legacy state.
- **Replayable sources use `events/poll` (never exclusive `events/resolve` / `events/collect`)**:
  Verified replayable GitHub sources (`agentinbox-github-mcp`'s
  `github.repo.events`, `github.repo.ci_runs`, `github.pr.activity`, and
  `github.pr.checks_settled` declaring `mode: "replayable"` and
  `recovery: "cursor_replay"`) are scheduled by the Replayable Source Stream
  strategy over `events/poll` with per-binding checkpoints, without calling
  `events/resolve` or `events/collect`. Unverified replayable sources stay
  isolated per binding.

### 3. Side-Effect-Free Resolution (`events/resolve`)

Before acquiring a Source Host lease or attaching a subscription, Holon calls
the dedicated JSON-RPC method `events/resolve` over `uxc::mcp`:

**Request (`events/resolve` params)**:

```json
{
  "schemaVersion": 1,
  "name": "feishu.mentions",
  "arguments": {
    "openId": "ou_bot_example_01",
    "chatId": "oc_group_alpha"
  },
  "installationScope": {}
}
```

- `schemaVersion`: required `1`.
- `name`: required event descriptor name.
- `arguments`: required JSON object previously validated against
  `EventDescriptor.inputSchema`.
- `installationScope`: optional non-secret installation-level parameters (such
  as Telegram installation `allowedUpdates`). Never includes raw secrets,
  `connector_id` alias, `owner_agent_id`, or `binding_id`.

**Hard side-effect prohibition**: `events/resolve` MUST be strictly read-only
with respect to upstream event consumption. Implementing plugins MUST NOT:

- open a long-lived WebSocket, SSE, or background receiver connection;
- call `getUpdates` or pull/drain any upstream event queue;
- acknowledge or advance any upstream offset or cursor;
- start background intake timers or mutate durable state.

Read-only upstream identity verification (such as Telegram `getMe` or Feishu
app/bot identity lookup) and pure local argument compilation are permitted.
Ordinary `tools/call` invocations MUST likewise never spawn extra event
receivers.

**Response (`events/resolve` result)**:

```json
{
  "schemaVersion": 1,
  "consumption": {
    "mode": "exclusive_single_consumer",
    "recovery": "live_only"
  },
  "verifiedUpstream": {
    "environment": "open.feishu.cn",
    "principalKind": "feishu_app",
    "principalId": "cli_example_app_01"
  },
  "stream": {
    "streamId": "live_events",
    "intakeScopeDigest": "sha256:44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a",
    "intakeArguments": {}
  },
  "route": {
    "schemaVersion": 1,
    "mode": "filtered",
    "anyOf": [
      {
        "allOf": [
          { "key": "event_type", "op": "eq", "values": ["im.message.receive_v1"] },
          { "key": "chat_id", "op": "eq", "values": ["oc_group_alpha"] },
          { "key": "mention_open_id", "op": "eq", "values": ["ou_bot_example_01"] }
        ]
      }
    ]
  }
}
```

**Deterministic Host Keys**:

Holon computes both keys locally using RFC 3986 percent-encoding (bytes outside
`[A-Za-z0-9._~-]` encoded as uppercase `%HH`) over normalized segments:

```text
exclusive_host_key = host:v1:<trusted_provider_id>:<verified_environment>:<verified_principal_kind>:<verified_principal_id>
stream_key         = stream:v1:<trusted_provider_id>:<verified_environment>:<verified_principal_kind>:<verified_principal_id>:<stream_id>
```

Key and sharing invariants:

- **Same source, different connector aliases**: Two installations
  (`tg-alias-ops`, `tg-alias-dev`) whose credentials resolve to the same
  `(trusted_provider_id, environment, principalKind, principalId)` produce the
  **identical** `exclusive_host_key` and (for the same `streamId`) `stream_key`,
  and MUST share one Source Host lease.
- **Distinct sources**: Different `trusted_provider_id`, different
  `environment` (e.g. `open.feishu.cn` vs `open.larksuite.com`), or different
  `principalId` produce distinct `exclusive_host_key`s and independent Source
  Hosts.
- **Cross-descriptor sharing**: Distinct descriptors on the same app (e.g.
  `feishu.chat.messages` and `feishu.mentions`) that resolve to the same
  `verifiedUpstream` and `streamId = "live_events"` share one `exclusive_host_key`
  and one `stream_key`.
- **Conflict refusal**: If a subscription resolves to an active
  `exclusive_host_key` / `stream_key` with a conflicting `consumption.recovery`
  or conflicting `stream.intakeScopeDigest` (for example two aliases on the same
  Telegram bot configured with incompatible installation `allowedUpdates`), Holon
  MUST reject the conflicting attachment (`source_conflict`) rather than opening
  a second consumer or silently merging/widening installation scopes.
- **Identity validation**: `verifiedUpstream.environment`, `principalKind`, and
  `principalId` must each be non-empty, `1..=128` UTF-8 bytes, and free of
  whitespace, userinfo (`@`), query/fragment delimiters (`?`, `#`), or
  credential markers.
- **`events/resolve` & `intakeArguments` hygiene**: `events/resolve` requests
  carry only `{ "schemaVersion", "name", "arguments", "installationScope" }`
  (never `ownerAgentId`, `bindingId`, or `connectorId` aliases).
  `stream.intakeArguments` carries only installation-wide intake parameters and
  MUST NOT contain per-subscription filter keys (such as `chatId`, `chatIds`,
  `allChats`, `openId`, `mentionOpenId`, `agentId`, `ownerAgentId`, or
  `bindingId`).

### 4. Exclusive Intake (`events/collect`), Event Envelope, Cursor, and Gap

Holon's single Source Host collector for an active `stream_key` fetches batches
through the dedicated JSON-RPC method `events/collect`:

**Request (`events/collect` params)**:

```json
{
  "schemaVersion": 1,
  "streamId": "updates",
  "intakeArguments": {
    "allowedUpdates": ["edited_message", "message"]
  },
  "cursor": null,
  "maxEvents": 100,
  "maxAgeMs": 86400000
}
```

- `cursor` is always present on the wire: `null` when no stream cursor is
  committed, or the exact opaque string from the last **durably committed**
  `inbox.db` source-ingest transaction.
- `intakeArguments` carries ONLY installation-wide stream parameters from
  `events/resolve`, never per-subscription filters (`chatId`, `openId`, etc.).
- **Single-page confirmation rule (`offset` sources)**: Inside one
  `events/collect` RPC, an `offset` plugin (Telegram) MUST NOT perform a second
  upstream `getUpdates` call that would acknowledge uncommitted events before
  Holon commits the first batch to `inbox.db`.

**Response (`events/collect` result)**:

```json
{
  "schemaVersion": 1,
  "streamId": "updates",
  "events": [
    {
      "sourceEventId": "telegram:7700112233:9001",
      "eventType": "message",
      "eligibleDescriptors": ["telegram.bot.updates"],
      "timestamp": "2026-12-16T08:10:00Z",
      "routingKeys": {
        "chat_id": ["-1001001"],
        "update_type": ["message"]
      },
      "payload": {
        "updateId": 9001,
        "updateType": "message",
        "chatId": "-1001001",
        "messageId": 42,
        "update": { "update_id": 9001 }
      },
      "inboxHints": {
        "subject": "Telegram message",
        "groupKey": "chat:-1001001",
        "summary": "Deploy ready",
        "wakeClass": "windowed"
      }
    }
  ],
  "cursor": "tg_v1_offset_9001",
  "hasMore": false,
  "nextPollMs": 2000,
  "gap": null
}
```

**Cursor update semantics** (preserving exact wire distinction in UXC):

| `result.cursor` on wire | Committed `stream_cursor` transition |
| :--- | :--- |
| Non-empty string | Replaces `committed_cursor` atomically inside the source-ingest transaction. |
| Empty string `""` | Explicitly leaves existing `committed_cursor` unchanged (distinguishable from `null`/omitted). |
| `null` or omitted | Clears `committed_cursor` to `NULL` (next `events/collect` sends `cursor: null`). |
| Any other JSON type | Protocol error (`expected string or null, got <actual>` — never logging the value); transaction aborted and `committed_cursor` preserved. |

**Structured Gap (`result.gap`)**:

When an upstream discontinuity, retention expiry, buffer overflow, or restart
invalidates continuity, the plugin returns a structured `gap` object (or `null`
when continuous). UXC and Holon MUST NOT collapse a non-null `gap` into a
healthy empty page:

```json
{
  "kind": "live_disconnect",
  "replayable": false,
  "reason": "long_connection_reconnected",
  "sinceCursor": "feishu_v1_epoch_a_seq_18",
  "observedAt": "2026-12-16T08:15:00Z"
}
```

Allowed `gap.kind` values (all defined v1 gap kinds MUST carry
`replayable: false`; any `replayable: true` for a defined v1 gap kind is
rejected as an invalid gap object):

- `"upstream_retention_exceeded"` — `offset` source checkpoint aged past
  upstream retention (e.g., Telegram >24h); `replayable: false`.
- `"live_disconnect"` — `live_only` transport disconnected/reconnected;
  `replayable: false`.
- `"buffer_overflow"` — `live_only` plugin in-process buffer overflowed before
  host collection; `replayable: false`.
- `"process_restart"` — `live_only` plugin process or daemon restarted and
  invalidated prior epoch cursor; `replayable: false`.
- `"cursor_expired"` — upstream rejected cursor as expired/superseded;
  `replayable: false`.
- `"host_backpressure_overflow"` — host-emitted gap when a `live_only` stream
  hits hard staging capacity and cannot pause upstream without dropping live
  events; `replayable: false` (never used to skip events on `offset` sources).

`result.gap` is a closed object containing only `{ "kind", "replayable",
"reason", "sinceCursor", "observedAt" }` (`sinceCursor` is string or `null`;
`observedAt` is RFC 3339 UTC). Plugins MUST NOT fabricate replay or invent
exact dropped-event counts for non-replayable gaps.

**Collected Event Envelope vs. Agent-Visible Event**:

Every item in `events[]` is an internal **Collected Event Envelope**:

- `sourceEventId` (required non-empty string, `<= 256` bytes): stable
  provider-scoped identity for source-level deduplication within `stream_key`
  (e.g. `telegram:<bot_id>:<update_id>`, `feishu:event:<event_id>`, or
  namespaced fallback `feishu:message:<message_id>` only for safely
  identifiable message types). Missing/empty `sourceEventId` fails validation
  and is quarantined/diagnosed—never assigned a random ID.
- `eventType` (required non-empty string, `<= 128` bytes): canonical upstream
  event type.
- `eligibleDescriptors` (required non-empty array of descriptor names): the
  descriptors on this plugin that the event is eligible to satisfy.
- `timestamp` (required RFC 3339 UTC timestamp).
- `routingKeys` (required map of `string -> string[]`): opaque normalized
  multi-values evaluated by Holon (`<= 32` keys, key regex
  `^[a-z][a-z0-9_.-]{0,63}$`, `<= 128` values per key, each value `1..=256`
  UTF-8 bytes).
- `payload` (required JSON value, bounded by `runtime.inbox_max_payload_bytes`).
- `entityKey`, `operationKey` (optional validated business keys per
  [Business identity and delivery identity](./holon-event-inbox.md#business-identity-and-delivery-identity)).
- `inboxHints` and optional `descriptorHints[descriptorName]`: advisory
  `subject`, `groupKey`, `summary`, `wakeClass`, `lifecycle.terminal`.
- **Forbidden fields**: The `CollectedEvent` envelope top level (and
  `inboxHints` / `descriptorHints`) MUST NOT contain `ownerAgentId`,
  `targetAgentId`, `targetAgents`, `bindingId`, `bindingIds`, or
  `authorityClass`. Presence of any target-agent or authority-override field in
  envelope metadata is a contract violation (`forbidden_target_field`) and MUST
  be rejected. Nested keys inside opaque provider `payload` are treated
  strictly as untrusted external data and are never interpreted by Holon as
  routing targets or authority.

When Holon projects a matched event into a subscription's `inbox_entries` row,
the **Agent-Visible Event** contains ONLY that binding's projected `event_name`,
`payload`, normalized inbox metadata, and `AuthorityClass::IntegrationSignal`.
Holon NEVER exposes `routingKeys`, fan-out target lists, other bindings'
arguments/errors, unmatched stream events, or `stream_cursor` to any agent.

### 5. Bounded Generic Routing Predicates & Authorization Intersection

Plugins compile subscription arguments into a closed, bounded, non-executable
`RoutePredicate` in Disjunctive Normal Form (DNF, depth `<= 2`):

```json
{
  "schemaVersion": 1,
  "mode": "filtered",
  "anyOf": [
    {
      "allOf": [
        { "key": "event_type", "op": "in", "values": ["im.message.receive_v1"] },
        { "key": "chat_id", "op": "in", "values": ["oc_group_alpha", "oc_group_gamma"] }
      ]
    }
  ]
}
```

Evaluation and validation rules:

1. **Conjunction & Disjunction**: When `mode == "filtered"`, `anyOf` is a
   non-empty OR list of branches; each branch's `allOf` is a non-empty AND list
   of atomic terms. Empty `anyOf`, empty `allOf`, or empty `values` is invalid
   and MUST be rejected (`invalid_route_predicate`).
2. **Multi-value atomic operators** (closed enum; no regex, scripts, expressions,
   or extra keys):
   - `"eq"`: requires `len(values) == 1`; matches iff `values[0] ∈ E`, where
     `E = event.routingKeys.get(key)`. Comparison is exact UTF-8 byte equality
     (no trimming or case folding).
   - `"in"`: requires `len(values) >= 1`; matches iff `E ∩ values != ∅`.
   - `"not_in"`: requires `len(values) >= 1`; matches iff `E` is **non-empty**
     AND `E ∩ values == ∅`.
3. **Missing field fail-closed**: If `key` is absent from `event.routingKeys`
   or `event.routingKeys[key]` is empty `[]`, **every** atomic operator (`eq`,
   `in`, `not_in`) evaluates to `false`. Missing fields never relax a filter.
4. **Explicit match-all**: Matching all events for a descriptor requires
   `"mode": "match_all"` with `anyOf` omitted (supplying `anyOf`, including
   `anyOf: null`, with `mode: "match_all"` is invalid). Plugins emit
   `mode: "match_all"` only when the subscription explicitly requests it (e.g.,
   Feishu `allChats: true`, or Telegram without a `chatId` filter).
5. **Hard bounds**:
   - `1 <= len(anyOf) <= 16`
   - `1 <= len(allOf) <= 16` per branch
   - Total atomic terms across all branches `<= 64`
   - `1 <= len(values) <= 128` per term (`== 1` for `"eq"`)
   - `key` matches `^[a-z][a-z0-9_.-]{0,63}$`; each value `1..=256` UTF-8 bytes
   - Closed objects: unknown fields (such as `script`, `expr`, `regex`,
     `targetAgentId`) MUST be rejected.
6. **Authorization intersection**: A collected event `e` matches subscription
   `B` if and only if **all five** conditions hold:
   1. `B.status == "active"`, `B.generation == snapshot.binding_generation`, and
      `B.owner_agent_id` is alive.
   2. `B.owner_agent_id` holds an active Holon operator grant for
      `(B.connector_id, B.event_name, B.delivery_mode)` on an enabled
      installation bound to the verified host and compatible stream.
   3. `B.event_name ∈ e.eligibleDescriptors`.
   4. `eval(B.compiled_route, e.routingKeys) == true`.
   5. `B`'s local Holon `filters.receive` accepts the projected event.

   Neither `routingKeys` nor `mode: "match_all"` ever grants access or overrides
   operator grants, descriptor eligibility, or local `receive`/`wake` filters.

### 6. Structured Errors & Redaction

`events/resolve` and `events/collect` return standard JSON-RPC errors whose
optional `error.data` carries a closed, sanitized classification:

```json
{
  "code": -32000,
  "message": "upstream conflict",
  "data": {
    "schemaVersion": 1,
    "code": "GET_UPDATES_CONFLICT",
    "scope": "host",
    "retryable": true,
    "retryAfterMs": 2000
  }
}
```

`error.data` is a closed object accepting only `{ "schemaVersion", "code",
"scope", "retryable", "retryAfterMs" }` (`schemaVersion` must be integer `1`,
never boolean; `retryAfterMs`, when present, must be a non-negative integer).
Allowlisted `error.data.code` values: `GET_UPDATES_CONFLICT`,
`AUTHENTICATION_FAILED`, `PERMISSION_DENIED`, `INVALID_ARGUMENTS`,
`INVALID_CURSOR`, `CURSOR_EXPIRED`, `UNSUPPORTED_CONTRACT_VERSION`,
`IDENTITY_UNAVAILABLE`, `UPSTREAM_UNAVAILABLE`, `RATE_LIMITED`. Allowed `scope`
values: `"host"`, `"stream"`, `"subscription"`, `"protocol"`.

- `GET_UPDATES_CONFLICT` is handled at the **Source Host** connection level
  using the jittered backoff `[B, min(C, B * 2^n)]`, never via per-binding
  retries.
- Host diagnostics record the allowlisted `code`, numeric JSON-RPC code,
  `scope`, and sanitized fixed summaries. For an `events/stream` structured
  rejection (`#5940`) they may additionally append one diagnostic derived from
  the untrusted `error.message`: control characters are stripped and the text
  collapsed to a single line, common credentials are masked (bearer tokens,
  `token`/`api_key`/`password`/`secret` assignments, sensitive URL query
  parameters), and the text is sanitized before being truncated to at most 200
  Unicode characters including the `...` marker, inside the 200-character
  `last_error` record. The diagnostic is omitted when nothing legible remains
  and never carries the raw message, credentials, or other unvalidated
  `error.data` fields. Masking is best effort and cannot recognise unmarked
  secrets.
- The same diagnostic applies when the `events/stream` request is rejected
  before the stream becomes active: the termination of the still-opening
  binding records the sanitized snippet under the same rules, so an upstream
  open-phase rejection is not reduced to a code-only summary.
- Holon first resumes each binding's own committed checkpoint, including after
  upgrade or a historical gap. Automatic replacement requires a verified,
  admitted exclusive `standard_push` stream and explicit `CURSOR_EXPIRED` on
  a resumed request or after `/active`. Feishu (`live_only`) accepts stream
  scope; Telegram (`offset`) accepts stream or subscription scope, affecting
  only that binding. This is not a general offset reset. The transaction
  re-checks owner/binding/generation, authorization/lease/instance ownership,
  and that the rejected checkpoint is unchanged, then records a sanitized
  `degraded` + `CURSOR_EXPIRED` (`gap_detected=1`) state and clears only that
  invalid checkpoint. It never retries the expired cursor and never clears
  newer progress. If persistence fails, only persistence is retried. After
  commit, even following a crash, the absent checkpoint selects a cursorless
  stream. A committed `/active` installs its baseline and clears the current
  failure, but leaves the generation's historical gap visible. The gap alone
  never suppresses resume with a newer checkpoint. `INVALID_CURSOR`,
  authentication/argument failures, unstructured errors, and other
  sources keep their prior stop and progress-preservation behavior. A cursorless
  stream rejected with `CURSOR_EXPIRED` before `/active` stops instead of looping.
  Doctor reports `cursor_expired` with automatic recovery `possible` only
  for eligible recovery, otherwise `not_possible`. Recovery cannot replay
  events missed in the gap. Unlike legacy Collect, Telegram standard Push
  confirms upstream independently of Holon persistence. Replay is limited to
  the plugin cache; no upstream offset reset or acknowledgement is implied.
  `retryable=false` never retries the old cursor; restart backoff reuses
  `initial_restart_backoff`..`max_restart_backoff` and is only reset by stable
  operation or a committed event, not by a single `/active`.
- UXC MUST NOT downgrade a structured error or non-null `gap` into a successful
  empty page.

### 7. State Machine, Cross-Repo Cutover Order, and Explicit Rebuild

The end-to-end persistence and delivery state machine (`Resolve -> Exclusive
Lease -> Atomic Source Commit -> Per-Target Ordered Delivery -> Independent
ACK`), batch cut points, retention bounds, capacity exhaustion, and crash
recovery rules are specified normatively in
[Holon Event Inbox — Exclusive Single-Consumer Streams](./holon-event-inbox.md#exclusive-single-consumer-streams-staging-and-fan-out-5471--5472).

**Cross-Repo Cutover Sequence (`#5471`)**:

1. **Contract & Offline Vectors (`holon-run/holon` #5472)**: Lock both RFCs and
   the machine-readable positive/negative test vectors plus offline validator.
2. **UXC Transport & Holon Pin (`holon-run/uxc` -> `holon-run/holon` #5473)**:
   Add v1 descriptor `_meta["io.holon.consumption"]`, `events/resolve`,
   `events/collect`, `routingKeys`, `gap`, and structured error transport in
   `holon-run/uxc`, publish a clean upstream commit, then pin that SHA in
   Holon's `Cargo.toml` / `Cargo.lock` (passing the shared vectors across the
   real serialization boundary without local path dependencies).
3. **Inbox Exclusive Storage (`holon-run/holon` #5474, parallel with #5473/#5475)**:
   Implement stream checkpoint, source dedup, atomic batch commit, bounded
   pending deliveries, and conditional per-target drain in `crates/holon-inbox`.
4. **Source Host Lease Manager (`holon-run/holon` #5475, after #5473)**:
   Implement daemon-local exclusive host leases, generation fencing, and
   stop-before-replace lifecycle alongside `replayable_stream.rs`.
5. **Runtime Fan-Out & Diagnostics (`holon-run/holon` #5476, after #5474 & #5475)**:
   Wire `Source Host` to `holon-inbox`, enforce batch cut points and
   authorization intersection, and expose sanitized diagnostics in existing
   status/doctor views.
6. **Telegram Plugin (`holon-run/agentinbox` -> `holon-run/holon` #5477, after #5476)**:
   Upgrade `plugins/telegram-mcp` to v1 exclusive `offset` contract, verify
   against fake Bot API + Holon integration tests, and record pinned versions.
7. **Feishu Plugin (`holon-run/agentinbox` -> `holon-run/holon` #5478, after #5477)**:
   Upgrade `plugins/feishu-mcp` to v1 exclusive `live_only` contract across
   `feishu.chat.messages` and `feishu.mentions`, verify against fake long
   connection + Holon integration tests, and record pinned versions.
8. **Live Acceptance (`holon-run/holon` #5467, after #5478)**: Record sanitized
   live verification against real Telegram bot and Feishu tenant.

**Explicit Local/Test Environment Rebuild (Zero Automatic Deletion)**:

Holon never automatically deletes `inbox.db`, migrates old per-chat Telegram or
Feishu cursors, or falls back to legacy per-binding workers. To rebuild an
existing pre-release test environment onto contract v1:

1. Stop the local Holon daemon (`holon daemon stop`).
2. Before or after upgrading, explicitly remove legacy exclusive-source bindings
   (`holon inbox sub list`, then `holon inbox sub remove <binding_id>` for old
   Telegram/Feishu bindings only—leaving unrelated GitHub or webhook bindings
   intact).
3. If resetting an isolated test environment's inbox ledger from scratch,
   manually back up or remove only that isolated test `$HOLON_HOME/inbox.db`
   (alongside `inbox.db-wal` and `inbox.db-shm`) while the daemon is stopped.
4. Install/upgrade `holon` and the contract-v1 plugin binaries
   (`agentinbox-telegram-mcp`, `agentinbox-feishu-mcp`).
5. Start the daemon and run `holon config connector sync` to refresh
   materialized descriptors and confirm `_meta["io.holon.consumption"]` is
   present.
6. Re-create subscriptions with `holon inbox sub add`. Telegram resumes from
   the current unconfirmed upstream queue (no historical chat backfill); Feishu
   begins from the live tail with no historical replay.

### 8. Offline Cross-Repo Test Vectors & Validation

Credential-free, machine-readable positive and negative vectors covering
declarations, alias/distinct/cross-descriptor identity, routing/authorization
intersection, Telegram commit-before-confirm and retention gaps, Feishu
`live_only` gaps and lifecycle transitions, stale-generation fencing, and
ordinary GitHub replayable control cases live under
[tests/fixtures/exclusive-event-sources/](../../tests/fixtures/exclusive-event-sources/README.md).
Validate them offline without Rust or network access via:

```sh
make validate-exclusive-event-contract
# or directly:
python3 scripts/validate-exclusive-event-contract-test.py
python3 scripts/validate-exclusive-event-contract.py
```

---

## Rollout & Migration Path (`#4772`)

1. **`uxc` Embedded Prerequisite (`holon-run/uxc#481`)**: Ship conflict-free
   `embedded-mcp` / `uxc-mcp` packaging, host-injected `CredentialProvider` +
   OAuth refresh callback (zero `~/.uxc/` access), `McpClient::call_tool`,
   `_meta` preservation, and `events/stream`.
2. **Holon Credential Store & `McpSubscription` / `holon mcp` Host**: Extend
   `$HOLON_HOME/credentials.json` (`holon-config`) for multi-field & OAuth
   profiles, embed `uxc::mcp::McpClient` in `holon-runtime`, implement operator
   installation/grant config, `poll` worker scheduling into
   `InboxStore::ingest_batch`, `retire_on_terminal`, `holon inbox sub`, and
   `holon mcp <tools|call>`.
3. **Connector Plugin Extraction (`holon-run/agentinbox#293`)**: Migrate
   `github` + `github_ci`, `feishu`, `email`, and `telegram` into standalone
   `SEP-3415 Events` + `MCP Tools` servers hosted by Holon, then retire the
   external `AgentInbox` daemon and legacy wake-callback glue.

---

## Acceptance Criteria

| Case | Required Behavior |
| :--- | :--- |
| **Capability & grant enforcement** | Server without `io.modelcontextprotocol/events` is rejected on event ops without calling `events/*`; ungranted event, ungranted tool, or ungranted `connector_id` fails closed with zero network traffic to upstream. Advisory `allowed_arguments` values never deny a subscription; the event `inputSchema` decides argument validity. |
| **Self-contained `$HOLON_HOME` credentials** | Embedded `uxc::mcp` never reads or creates `~/.uxc/`; OAuth token refreshes persist atomically into `$HOLON_HOME/credentials.json` and are shared across `events/*` and `holon connector call`; agent subprocess environments never contain raw plugin secrets. |
| **Overlapping installations** | Two granted installations offering the same `event_name` return `ambiguous_source` with candidate handles when `--connector` is omitted; explicit `--connector` binds deterministically. |
| **Atomic `poll` page + checkpoint** | The host commits all page entries, checkpoint changes, and successful health transitions in one `inbox.db` transaction after validating current binding generation, status, and authorization. A rejected page or failed commit preserves the checkpoint and cannot mark the binding healthy; `truncated = true` sets `gap_detected = 1`. |
| **Wake-gate hints & terminal auto-retire** | `_meta` `record_only` / `windowed` / `immediate` drive `inbox_agent_state` watermarks without overriding `Quiet` policy or owner scope; `lifecycle.terminal == true` commits the final event, wakes/matches once, and stops further polling. |
| **Clean child lifecycle & credential safety** | Removing a `Stdio` subscription or shutting down `RuntimeHost` closes and reaps child processes within `McpTimeouts::close`; `McpError` and binding `last_error` never leak credential secrets or raw auth headers. |
| **Local schema materialization** | `config mcp add/sync` produce `manifest.json`, `index.md`, and per-entry JSON with sanitized names and zero secret material; `remove` deletes the cache; sync failures never roll back the config write. |
| **Granted prompt catalog** | Ungranted agents get no `connector_usage_contract`; granted agents see only granted entries, inline `<= 10` tools, folded indexes (pruned scoped index for partial event grants), byte-stable rebuilds, and sync hints instead of fabricated paths for unenumerated events. |
| **Exclusive single-consumer contract (v1, #5471/#5472)** | Known exclusive sources require valid v1 `_meta["io.holon.consumption"]` and side-effect-free `events/resolve` (fail closed without legacy fallback); same verified upstream across connector aliases or shared-stream descriptors uses one `exclusive_host_key`/`stream_key`; bounded predicates fail closed on missing fields and respect full authorization intersection; collected envelopes never leak cross-subscription data or designate target agents; ordinary replayable sources (GitHub) continue on their existing path; offline vectors pass `make validate-exclusive-event-contract`. |
| **Replayable cursor contract (`#5632`)** | Outer `cursor` follows MCP Events and remains strictly opaque in Holon (full exact-match partitioning only, zero runtime decoding/subfield merging/progress digests); replayable `cursor_replay` plugins emit canonical, byte-identical cursors iff complete recovery semantics are equivalent (excluding creation-time wall-clock values); staggered independently created equivalent subscriptions coalesce to O(1) fetches while divergent progress stays separate and re-coalesces on catch-up; legacy plugins without `io.holon.consumption` remain per-binding fail-closed; legacy cursors without proven equivalence stay independent with observable diagnostics and safe rollback across host/plugin versions. |
| **Multiplexed `McpServerHost` & standard `push` (`#5582`, `#5609`)** | Same-boundary Poll bindings share 1 process and 1 connection with N independent `events/poll` requests and 0 streams (mutually exclusive with legacy `shared_poll`); same-boundary Push/Stream bindings share 1 process, 1 connection, and N independent UXC `EventStream` handles (both stdio and Streamable HTTP) with single-flight startup, ref-counted release, bounded per-stream isolation (`Terminated`/`Overflow`/`Rejected` scoped to the affected stream without leaking raw `error.data` or credentials (a redacted `error.message` diagnostic is the only server text recorded)), unified crash backoff, per-binding grant recheck + independent committed-checkpoint recovery (never via `EventStream::latest_cursor()`), and transactional commit + fencing against late stream notifications and late poll responses after revocation/rotation; different credentials, grants, versions, or execution environments never share an instance; `push` / legacy `stream` / `poll` negotiation and persisted-mode recovery never auto-switch modes, relax poll-only grants, reset cursors, or bypass exclusive validation. |
