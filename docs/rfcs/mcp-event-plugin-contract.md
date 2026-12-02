---
title: "RFC: MCP Event Plugin Contract and UXC Embedded Host"
date: 2026-12-03
status: draft
issue:
  - 4772
---

# RFC: MCP Event Plugin Contract and UXC Embedded Host

## Summary

An **event plugin** is a standard MCP server (`2026-07-28`) that advertises the
MCP Events extension (`io.modelcontextprotocol/events`,
[SEP-3415](https://modelcontextprotocol.io/seps/3415-events-extension)) and
delivers individual inbound occurrences. Holon acts as the MCP client host and
commits accepted occurrences into the [Holon Event Inbox](./holon-event-inbox.md)
(`inbox.db`).

The plugin **never** implements a Holon mailbox, agent routing table, wake
notification policy, consumer ACK ledger, or `WaitFor` matcher—all of those
belong to `holon-inbox` and the runtime scheduler. Conversely, Holon core never
embeds vendor-specific SaaS schemas (GitHub, Feishu/Lark, JMAP/IMAP email,
Telegram).

To avoid maintaining duplicate MCP transport and OAuth credential machinery,
Holon embeds **`uxc::mcp::McpClient`** (`holon-run/uxc#481`, via a lightweight
feature/subcrate free of SQLite and gRPC link dependencies) for in-process
`stdio` and `StreamableHttp` MCP sessions, while splitting credential ownership
cleanly:

1. **`uxc` owns secret material storage & protocol refresh** (`~/.uxc/credentials.json`,
   OAuth2 token refresh, request signers, and child-env materialization), shared
   between **inbound** event subscriptions (`uxc::mcp` inside Holon) and
   **outbound** context/reply tool calls (`uxc <plugin>-mcp-cli` in agent shell
   sessions).
2. **Holon owns installation registration & per-agent operator grants** (which
   plugin installation may bind which named `uxc` credential profile, which
   agents may subscribe to it, and which concrete resource arguments are
   permitted). Agents never handle raw credentials or select ungranted `uxc`
   profiles.

---

## Relationship to Companion Planes (Events vs. Tools vs. Tasks)

Replacing the standalone `AgentInbox` daemon (`holon-run/agentinbox#293`) uses
two standard capabilities on each connector MCP server—without introducing a
second asynchronous task scheduler into `holon-runtime`:

| Capability Plane | Protocol Surface | Role in Holon |
| :--- | :--- | :--- |
| **Inbound Event Stream** | `io.modelcontextprotocol/events` (`events/list`, `events/poll`, `events/stream`, optional signed `events/subscribe`) | Host-driven background intake through embedded `uxc::mcp` into `inbox.db` (`BindingKind::McpSubscription`). Zero LLM turns on intake; wakes are gated by `holon-inbox`. |
| **Context Query & Outbound Reply** | Standard MCP `tools/call` (e.g. `get_message_context`, `save_attachment`, `read_message_body`, `send_reply`) | Invoked on demand after an agent wakes via `uxc <plugin>-mcp-cli <tool>` (following [Prompt Single-Owner Architecture and Tool Surface Convergence](./prompt-ownership-and-tool-surface-convergence.md) so low-frequency adapter tools do not bloat standing `tools[]`). |
| **One-Shot Long RPC Jobs (`MCP Tasks`)** | `io.modelcontextprotocol/tasks` | **Out of scope for `holon-runtime` core.** Standing/ephemeral event watching (including PR CI rollup) uses `MCP Events` + `holon-inbox`; occasional long-running tool RPCs run via `uxc` CLI inside Holon's existing background `ExecCommand` + `WaitFor(wake = "task_result")`. |

---

## Transport Host & Credential Ownership Boundary

### 1. Embedded `uxc::mcp` Transport (`holon-run/uxc#481`)

Holon connects to configured MCP event plugins in-process through `uxc::mcp`
without spawning a `uxc` CLI wrapper or requiring the `uxc` background daemon:

- **Dependency isolation**: Holon depends on `uxc`'s lightweight embedded MCP
  surface (`embedded-mcp` feature / `uxc-mcp` subcrate) with **no** transitive
  `rusqlite` (`libsqlite3-sys`) or `tonic` gRPC dependencies, preserving single
  SQLite linkage and bounded CI compile times.
- **Supported transports**:
  - `McpEndpoint::Stdio`: executes an operator-registered binary with literal
    `argv` (never through a shell), bounded timeouts, and deterministic child
    reap on `close()`.
  - `McpEndpoint::StreamableHttp`: connects to an explicit `http`/`https` MCP
    endpoint with redacted transport errors (`McpError` never leaks raw URLs,
    headers, or credentials into logs or agent-visible errors).

### 2. Credential Material vs. Operator Grant Split

| Responsibility | Owner | Why |
| :--- | :--- | :--- |
| **Secret storage, multi-field signing & OAuth refresh** | **`uxc` Credential Store** (`~/.uxc/credentials.json` / OS keychain) | Configured once via `uxc auth` (e.g. `uxc auth credential import github --from gh` or OAuth login). Both Holon's embedded inbound `McpClient` and the agent's outbound `uxc <plugin>-mcp-cli` share one credential record and one OAuth refresh lifecycle—preventing double configuration and refresh-token split-brain. (Future Holon Web GUI credential forms delegate reads/writes to the same `uxc` store API.) |
| **Plugin installation, profile binding & per-agent resource grants** | **Holon Control Plane** | Operators register trusted plugin installations, bind an installation to a specific named `uxc` credential profile (for HTTP headers or controlled `Stdio` env injection), and grant concrete `(agent_id, installation_id, event_name, allowed_arguments)` scopes. |

An agent caller (`HOLON_CALLER_*`) can only subscribe through an operator-granted
`installation_id`; it **cannot** supply arbitrary executable paths, arbitrary
HTTP URLs, or arbitrary `uxc` credential profile names.

---

## Discovery, Grant Intersection, and Ambiguity Rules

### 1. Discovering Scope Is Not Granting Access

1. At installation registration or reconnect, Holon inspects handshake
   capabilities (`McpDiscovery.capabilities.events`) for
   `io.modelcontextprotocol/events` (`MCP 2026-07-28`, pinned reference revision
   [`SEP-3415`](https://github.com/modelcontextprotocol/ext-events/blob/c77b84395eff0ae32f53b0516c2214fe276ed050/specification/beta/events/events.mdx)).
   If absent, Holon rejects event operations without falling back to private RPC
   methods.
2. Holon pages through `events/list` (bounded page count), recording each
   `EventDescriptor`'s `name`, `inputSchema`, `payloadSchema`, and advertised
   `delivery` modes (`poll`, `stream`, `webhook`).
3. Before opening any subscription, Holon validates `arguments` against both the
   descriptor's `inputSchema` and the **local operator grant**:
   - An argument schema of `"type": "string"` for `repo` is **not** permission
     to subscribe to arbitrary repositories.
   - A grant for `repo = "holon-run/holon"` admits `{ "repo": "holon-run/holon" }`
     and rejects `{ "repo": "other/repo" }`, wildcards, or omitted required
     scopes.
   - An upstream `401`/`403` refusal is recorded on the binding and surfaced as
     an authentication/permission error—never a trigger to silently try another
     account.

### 2. Deterministic Binding When Plugins Overlap

Event names are local to an MCP server. Subscription creation resolves against
eligible **(installed plugin instance + bound credential profile + operator
grant)** tuples:

- **Zero matches**: return `source_unavailable`.
- **Exactly one match**: bind automatically.
- **Multiple matches** (e.g. `github-work` and `github-personal` both grant the
  event): return `ambiguous_source` listing safe candidate `installation_id`
  handles without opening network delivery—never pick an implicit install-order
  winner, fail over silently, or fan out implicitly.

Repeating the identical `(owner_agent_id, installation_id, event_name, canonical_arguments)`
subscription while active is idempotent and returns the existing `InboxBinding`
and its `position`. Regrants or incompatible schema changes fence the previous
`inbox_bindings.generation`.

---

## Delivery Modes, Wake-Gate Hints, and Auto-Retirement

### 1. Phased Delivery Modes into `inbox.db`

Holon selects only from delivery modes advertised by the `EventDescriptor` and
enabled by host policy:

| Phase & Mode | Establishment and Transport | `inbox.db` Durable Receipt & Recovery |
| :--- | :--- | :--- |
| **Stage 1: Poll (`poll`)** | Host worker calls `McpClient::poll_events_once` with `(name, arguments, cursor, max_events)`. Initial `cursor: None` starts from subscription activation (`opening` -> `active` once initial checkpoint commits). Drains `has_more` within local rate budgets, otherwise sleeps `max(next_poll_ms, min_poll_interval)`. **Zero model turns.** | Commits the entire returned page + `BatchProgress { remote_checkpoint, gap_detected: truncated }` in **one** `InboxStore::ingest_batch` transaction. Failed local commits never advance `remote_checkpoint`. |
| **Stage 2: Stream (`stream`)** | Host opens `events/stream` via `uxc::mcp` with `(name, arguments, optional cursor)`, routing `notifications/events/active`, `/event`, and `/heartbeat` per stream request. | Marks binding `active` on `/active`; commits each occurrence (or micro-batch) and safe `cursor` into `inbox.db`; reconnects with the last committed `remote_checkpoint` on disconnect. |
| **Stage 3 (Optional): Signed Webhook (`webhook`)** | Host prepares a dedicated MCP Events receiver route (separate from `/api/inbox/webhooks/{token}` and `/api/callbacks/wake/{token}`), calls `events/subscribe`, echoes verified challenge frames, and refreshes before `refreshBefore`. | Verifies Standard Webhooks signatures over raw bytes; returns HTTP `2xx` **only** after `inbox.db` commits (including idempotent duplicates). |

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

- `holon inbox sub add` accepts `--retire-on-terminal` (default `true` when the
  descriptor advertises lifecycle termination) and optional `--ttl <duration>`.
- When an occurrence commits with `_meta["io.holon.inbox"].lifecycle.terminal == true`
  (e.g. `PullRequestEvent.closed`) or `--ttl` expires:
  1. The final occurrence(s) commit to `inbox.db` and trigger any matching
     `WaitClaim` or wake gate normally;
  2. The host stops the poll/stream worker (or calls `events/unsubscribe`),
     transitions the `InboxBinding` out of `active` with a terminal reason, and
     retains previously received `inbox_entries` under normal retention.

---

## CLI Surface (`holon inbox sub`)

Subscription management extends the `holon inbox` CLI introduced in `#4778`
without adding standing model tools (`prompt_topology_inventory.json` remains
unchanged until explicit agent-facing docs rollout):

- `holon inbox sub add <event_name> [--installation <id>] [--arg key=value]... [--args-json <json>] [--policy coalesced|quiet] [--quiet-window-ms <ms>] [--max-hold-ms <ms>] [--retire-on-terminal] [--ttl <dur>] [--agent <id>]`
  Validates grant + schema, opens intake, and returns `{ binding_id, installation_id, status: "opening" | "active", start_position }` (`start_position` is captured before intake opens for TOCTOU-free `WaitFor(after_position)`).
- `holon inbox sub list [--agent <id>]`
- `holon inbox sub status <binding_id> [--agent <id>]`
- `holon inbox sub remove <binding_id> [--agent <id>]`
  Fences `inbox_bindings.generation` and cancels armed `WaitClaim`s **before**
  stopping the worker or calling remote unsubscribe so cleanup retries never
  re-admit late events.

Under `HOLON_CALLER_*` / `x-holon-caller-agent-id`, an agent subprocess may
manage subscriptions **only** for `self` and only within operator-granted
installations (fail closed).

---

## Rollout & Migration Path (`#4772`)

1. **`uxc` Embedded Prerequisite (`holon-run/uxc#481`)**: Ship conflict-free
   `embedded-mcp` / `uxc-mcp` packaging, `Stdio` credential-profile injection,
   `_meta` preservation, and `events/stream`.
2. **Holon `McpSubscription` Poll Host**: Embed `uxc::mcp::McpClient` in
   `holon-runtime`, implement operator installation/grant config, `poll` worker
   scheduling into `InboxStore::ingest_batch`, `retire_on_terminal`, and
   `holon inbox sub <add|list|status|remove>`.
3. **Connector Plugin Extraction (`holon-run/agentinbox#293`)**: Migrate
   `github` + `github_ci`, `feishu`, `email`, and `telegram` into standalone
   `SEP-3415 Events` + `MCP Tools` servers backed by `uxc` auth profiles, then
   retire the external `AgentInbox` daemon and legacy wake-callback glue.

---

## Acceptance Criteria

| Case | Required Behavior |
| :--- | :--- |
| **Capability & grant enforcement** | Server without `io.modelcontextprotocol/events` is rejected without calling `events/*`; ungranted `repo` or ungranted `installation_id` fails closed with zero network traffic to upstream. |
| **Overlapping installations** | Two granted installations offering the same `event_name` return `ambiguous_source` with candidate handles when `--installation` is omitted; explicit `--installation` binds deterministically. |
| **Atomic `poll` page + checkpoint** | `poll_events_once` commits all page entries and `remote_checkpoint` in one `inbox.db` transaction; simulated storage failure or quota backpressure leaves `remote_checkpoint` unchanged for clean retry; `truncated = true` sets `gap_detected = 1`. |
| **Wake-gate hints & terminal auto-retire** | `_meta` `record_only` / `windowed` / `immediate` drive `inbox_agent_state` watermarks without overriding `Quiet` policy or owner scope; `lifecycle.terminal == true` commits the final event, wakes/matches once, and stops further polling. |
| **Clean child lifecycle & credential safety** | Removing a `Stdio` subscription or shutting down `RuntimeHost` closes and reaps child processes within `McpTimeouts::close`; `McpError` and binding `last_error` never leak credential secrets or raw auth headers. |
