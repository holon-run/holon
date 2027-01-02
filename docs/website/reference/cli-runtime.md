---
title: "CLI: Runtime, daemon, and profiles"
summary: CLI commands and key flags for connection profiles, remote CLI access, daemon management, the HTTP server, TUI, and debug utilities.
order: 10.5
---

# CLI: Runtime, daemon, and profiles

CLI commands and key flags for connection profiles, remote CLI access, daemon management, the HTTP server, TUI, and debug utilities.

See the [CLI reference](./cli.md) for the command tree.

## Connection profiles and remote CLI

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

## Debug utilities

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

## Daemon management

```bash
holon daemon start
holon daemon start --port 8787 --access tunnel
holon daemon status
holon daemon logs
holon daemon restart
holon daemon stop
```

### Machine-readable output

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

### Persistent serve options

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

## HTTP server

```bash
holon serve --port 8787
holon serve --port 8787 --token "secret"
holon serve --access tunnel
```

## Terminal UI

```bash
holon tui
holon tui --no-alt-screen
holon --profile lab tui
holon tui --connect http://remote:8787 --token "secret"
```

## `holon serve` options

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

## `holon daemon start` options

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
