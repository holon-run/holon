# Remote TUI Access

Remote TUI access is an explicit control-plane mode for connecting `holon tui`
to a `holon serve` runtime on another host. The local Unix socket remains the
default trust path for same-host use.

## Terms

- `listen`: the address the server binds, such as `127.0.0.1:7878` or
  `0.0.0.0:7878`.
- `connect`: the URL a TUI client dials, such as `http://lab:7878`.
- `advertise`: the URL the server reports to clients as its reachable endpoint.
- `callback_base_url`: the URL external callback registrations should use.

`0.0.0.0` and `::` are valid only as listen addresses. They are not valid
connect, advertise, or callback URLs because clients cannot route to them.

## Server Modes

Default local mode is loopback only:

```sh
holon serve
holon serve --access local
```

SSH tunnel mode keeps the server loopback-bound and expects the operator to
forward a port explicitly:

```sh
holon serve --access tunnel --token-file ~/.config/holon/remote.token
ssh -L 7878:127.0.0.1:7878 lab
holon tui --connect http://127.0.0.1:7878 --token-file ~/.config/holon/remote.token
```

LAN and tailnet modes are explicit remote access modes and require bearer-token
authentication:

```sh
holon serve --access lan --host 192.168.1.10 --token-file ~/.config/holon/remote.token
holon daemon start --access lan --host 192.168.1.10 --token-file ~/.config/holon/remote.token
holon tui --connect http://192.168.1.10:7878 --token-file ~/.config/holon/remote.token

holon serve --access tailnet --host lab.tailnet.ts.net --token-file ~/.config/holon/remote.token
holon daemon start --access tailnet --host lab.tailnet.ts.net --token-file ~/.config/holon/remote.token
holon tui --connect http://lab.tailnet.ts.net:7878 --token-file ~/.config/holon/remote.token
```

`holon daemon restart` accepts the same access options as `daemon start` and
uses them for the replacement background `serve` process.

The lower-level form separates bind and client-visible URLs:

```sh
holon serve \
  --listen 0.0.0.0:7878 \
  --advertise http://lab.tailnet.ts.net:7878 \
  --token-file ~/.config/holon/remote.token
```

## Connection Profiles and Shared Sessions

Named connection profiles are managed locally in `$HOLON_HOME/profiles.toml`
and shared by CLI and TUI. `profiles.toml` stores only connection metadata and
optional references to `$HOLON_HOME/credentials.json`; it never stores raw
tokens, pairing tickets, or session secrets. Built-in `local` is always
available and cannot be overwritten or deleted, and there is no persistent or
implicit profile switching.

### Profile Examples

Pair a new profile using a one-time pairing link from Web Settings or the
macOS menu (entered via hidden input; never passed on the command line):

```sh
holon profile pair lab
holon profile check lab
holon --profile lab whoami
holon --profile lab tui
holon --profile lab logout
```

Configure a profile backed by an existing static token credential in
`$HOLON_HOME/credentials.json`:

```sh
holon config credentials set server-token --kind bearer_token --stdin
holon profile add server https://server.example.com --credential server-token
holon profile check server
holon --profile server whoami
holon --profile server tui
```

Inspect or remove profiles offline (management commands never mutate remote
nodes, and `remove` clears only the profile's local session while preserving
shared credentials in `credentials.json`):

```sh
holon profile list
holon profile show lab
holon profile remove lab
```

### SSH Tunnel, Legacy Direct, and Compatibility Rules

Root `--profile NAME` must appear before the subcommand so it never captures
existing positional credential names (such as
`holon config credentials set <profile>`).

- Omitting `--profile` preserves local behavior, or legacy direct mode when
  `--connect` is passed to `holon tui`.
- Explicit `--profile NAME` (including `--profile local`) is mutually exclusive
  with `holon tui`'s `--connect`, `--token`, `--token-file`, and
  `--token-profile`.
- Legacy direct mode (`holon tui --connect <URL>`) accepts exactly one of
  `--token`, `--token-file`, or `--token-profile`.
- Conflicting flags, duplicate targets, dual credentials, and unadapted remote
  commands are rejected before reading secrets or making network calls.

SSH tunnel example (loopback HTTP is allowed by default, but never inherits
local Unix-socket daemon trust):

```sh
holon serve --access tunnel --token-file ~/.config/holon/remote.token
ssh -L 7878:127.0.0.1:7878 lab

# Legacy direct mode
holon tui --connect http://127.0.0.1:7878 --token-file ~/.config/holon/remote.token

# Profile mode
holon config credentials set lab-tunnel --kind bearer_token --stdin < ~/.config/holon/remote.token
holon profile add lab-tunnel http://127.0.0.1:7878 --credential lab-tunnel
holon --profile lab-tunnel tui
```

### Transport, LAN HTTP Confirmation, and Redirect Rules

- Profile URLs accept bare origins only (`scheme://host[:port]`); path
  prefixes, embedded credentials, query strings, fragments, and unspecified
  bind addresses (`0.0.0.0`, `::`) are rejected. Pairing links
  (`<origin>/login#pair=<ticket>`) are parsed independently per the pairing
  protocol.
- HTTPS and loopback HTTP are allowed by default.
- Plaintext LAN HTTP (RFC 1918, CGNAT/tailnet `100.64.0.0/10`, link-local,
  IPv6 ULA/link-local, including hostnames resolving solely to private/loopback
  addresses) displays the canonical origin and plaintext eavesdropping/tampering
  warning and requires explicit interactive confirmation (default reject;
  non-interactive rejected). Confirmation applies only to that exact profile
  and canonical origin; changing the URL or recreating the profile invalidates
  it.
- Every request and reconnect re-validates the resolved destination address and
  pins the validated IPs. Pure public HTTP, mixed public+private DNS, DNS drift
  to public IPs, HTTPS-to-HTTP downgrade redirects, and cross-origin redirects
  are rejected without forwarding credentials.

### Shared Session Storage and Logout Semantics

- Pairing sessions (and OIDC sessions in #5819) share one user-scoped session
  store isolated by `(profile, canonical_origin, profile_instance_id)`.
- System secure storage (macOS Keychain / Linux Secret Service) is preferred by
  default and never silently degrades to a file.
- An explicit restricted-permission file fallback (`$HOLON_HOME/sessions.json`,
  mode `0600`, regular file, current-user owned) may be opted in via
  `--session-store file` during pairing, `[session_store] backend = "file"` in
  `profiles.toml`, or `HOLON_SESSION_STORE=file`.
- Same-user operators and agents able to access that session store share login
  per profile; session secrets are never copied into environment variables,
  `AgentHome`, or workspace directories. Valid ambient caller context is sent
  for tracing only; `whoami` always queries true server identity.
- `logout` attempts remote revocation (`POST /api/auth/session/logout`) and
  clears the local session copy, reporting both results separately. Remote
  revocation failure still clears the local copy with a warning. `logout` never
  modifies static tokens or other profiles.
- After logout or session expiration/revocation (401/403), active TUI streams
  and polling terminate immediately without auto-reconnecting, opening a
  browser, switching identity, or falling back to local.

## Auth Contract

Any non-loopback TCP bind requires a configured control token. In token-required
TCP mode, all TUI-visible read, event, and write surfaces require bearer auth,
including agent lists, state snapshots, transcript/brief/task/timer views, SSE
event streams, public enqueue, and control actions.

Remote TUI mode must be explicit:

```sh
holon tui --connect http://host:7878 --token-file ~/.config/holon/remote.token
```

When `--connect` is present, the client never falls back to the local Unix
socket or local HTTP default, and it does not implicitly reuse local provider
credentials. The token must come from `--token`, `--token-file`, or
`--token-profile`.

## Handshake

Remote clients should call `GET /handshake` first. The response reports:

- control protocol name and version
- auth mode and whether bearer auth is required
- runtime capabilities
- default agent, workspace directory, home directory, listen address, and
  advertised URL when configured

Auth mismatch, unsupported URLs, missing tokens, and invalid advertise/connect
URLs should fail before silently falling back to local runtime state.

## Client Responsiveness

Remote `holon tui --connect <URL> --agent <AGENT_ID>` performs the existing
handshake, then awaits public-roster and targeted compact-status preflight
before raw mode or alternate screen. The ID must be readable and present in
the public roster; neither check replaces the other. Structured service errors
remain distinguishable from a missing agent, and no failure switches to the
local runtime or legacy `/agents/list`.

The preflight roster seeds initialization without an immediate duplicate roster
request. Until the first successful `/state` bootstrap, the explicit ID cannot
silently fall back, including if a later roster omits it. Startup failure exits
and restores the terminal. After success ordinary runtime fallback resumes.
All selection changes in an explicit session remain session-only, including
later refreshes and manual switches; remote last-selected state is not written.
Without `--agent`, startup and remembered-selection behavior are unchanged.

The first-party TUI must keep terminal input and drawing local. Remote
control-plane refreshes are allowed to update local connection state, but they
must not be awaited by the main input/render loop.

In remote mode, the TUI treats these operations as background work:

- public agent list refreshes
- selected-agent `/state` bootstrap and forced refresh
- SSE open and reconnect attempts

The main loop consumes completed background results and stream events from a
local runtime channel. A slow LAN, tailnet hop, unavailable server, or stalled
SSE connect should therefore surface as loading, stale, reconnecting, or
disconnected state instead of freezing text entry, cursor movement, or basic
redraws.

Remote HTTP request setup should use shorter connect and request-open timeouts
than same-host local control requests. Long-lived SSE reads may remain open
after the initial response has been established.

## Remote CLI Mode Matrix (#5820)

When `--profile <NAME>` targets a non-`local` profile, the CLI resolves the
profile once (transport policy, LAN HTTP confirmation, `/api/auth/method`
discovery, credential/session validation, and `/api/handshake`) and executes
every request, pagination step, job poll, and stream reconnect through that
single pinned remote `LocalClient`. It never falls back to the local Unix
socket, local HTTP default, local SQLite database, or local daemon startup.

### Remote CLI Examples

```sh
# Read & list (node-level collections vs explicit single-agent target)
holon --profile lab agent list
holon --profile lab agent get peer-b
holon --profile lab task list --agent peer-b
holon --profile lab work-item list --agent peer-b
holon --profile lab timer list --agent peer-b
holon --profile lab transcript --agent peer-b --limit 20
holon --profile lab daemon status

# Streaming & resume (locked to same profile, auth, and agent)
holon --profile lab tail --agent peer-b --include-progress --follow
holon --profile lab events tail --agent peer-b --limit 50 --order desc
holon --profile lab events stream --agent peer-b --after-seq 10 --max-events 20

# Mutations (all instances, incarnations, previews, and paths belong to remote)
holon --profile lab agent create worker-1
holon --profile lab timer create --agent peer-b --after-ms 60000 --instruction "check"
holon --profile lab agent delete worker-1 --dry-run
holon --profile lab agent delete worker-1 --yes

# Messaging & provenance (Profile selects daemon only; roles resolve on remote)
holon --profile lab prompt --agent peer-b "Summarize status"               # lab login's operator
holon --profile lab agent send --from peer-a peer-b "Check status"         # explicit --from
holon --profile lab agent invoke --from peer-a --agent peer-b "Audit PR"   # explicit --from
holon --profile lab agent invoke --from peer-a --new-subagent "Run checks" # child on remote
holon --profile lab agent enqueue --agent peer-b "Continue verification"   # explicit --agent
```

### Shared remote login (#6050)

Choose the command by who should appear as sender, not by which program
launches the CLI. A terminal, Holon or Codex using the same profile can issue
`prompt --agent peer-b` as the authenticated remote operator. The remote node
checks control access and target admission. The message records its admission
as `operator_principal` and any declared local agent ID as `declared_caller_agent_id`.
The latter is unverified tracing, not a sender, permission, or local task/turn
binding. Its absence says nothing about human authorship. Never put credentials
in message metadata. With a declaration, the CLI checks
`GET /api/control/runtime/status` before writing. It requires `ok: true`,
a nonzero control protocol version and either an exact product version match
including a clean Git build ID or a stable release >= `0.66.0`. Reject
`-dirty` IDs even when identical: the uncommitted changes can differ. Bare
`0.65.x` versions and unverified beta/nightly builds are insufficient. Upgrade an
older daemon rather than dropping the declaration or retrying the write.

Use `agent send --from peer-a` for asynchronous acceptance (not completion)
or `agent invoke --from peer-a` for delegation with its existing wait and
`--new-subagent` rules. Both roles are remote. `--from self` is invalid.

### Cross-node messages (#6054)

With an explicit nonlocal profile and an existing target, omit `--from` to
send an ordinary message, not an operator instruction:

```sh
holon --profile lab agent send peer-b "Record this"
holon --profile lab agent invoke --agent peer-b "Reply with the status"
# Copy invocation_id from the acceptance receipt before waiting.
holon --profile lab agent invocation "$id"
holon --profile lab agent invocation "$id" --wait-ms 10000
```

Only invoke returns an `invocation_id`. Query again as the same authenticated
principal after a timeout (`pending`), disconnect or daemon restart. Waiting
is foreground only; it never cancels, resends or spawns a Task. A reply is
not proof that the requested work finished. Unknown, deleted or unauthorized
handles are unavailable, including after same-name recreation. Missing support
on older servers is an error. `--new-subagent` still requires `--from`.
No command falls back to local or retries an uncertain write; inspect the
remote transcript before deciding whether to resend.

### Complete Mode Matrix (Verified Against `tests/snapshots/cli_command_tree.json`)

| Command family / leaf modes | Execution path & target rules | Input / path ownership | Failure, resume & compatibility |
|---|---|---|---|
| `docs`, `commands`, `config schema` | Static local output; never reads profiles or touches the network | Local static binary metadata | Succeeds offline even when `--profile <NAME>` is supplied |
| `profile {add,list,show,check,remove,pair}`, `whoami`, `logout`, `tui` | Profile/session/TUI lifecycle (#5817); `--profile` rejected on `profile *` | Local `profiles.toml` + shared session store | Fails closed on dual credentials, unconfirmed LAN HTTP, redirects, or revoked sessions |
| `agent`, `agent list`, `agent tree`, `agent deletions` | `GET /api/agents/list`, `/api/control/agents/tree`, `/api/control/agent-deletions*`; node-level collections do not supply a default agent | Explicit filter IDs only; `--parent self` / `--supervisor self` rejected with exit 2 on remote | Empty result returns empty without reading local DB; `agent tree` keeps operator-only guard |
| `agent {get,status,model get,acp-model get,timezone get,trigger status}` | `GET /api/agents/{id}*`, `/api/control/agents/{id}/*`; explicit `<AGENT_ID>` / `--agent` required on remote | Remote agent ID resolved on selected node | Omitted target or `self` exits 2 before network; unknown agent returns remote 404 |
| `task {list,status}`, `work-item {list,get}`, `timer {list,get}` | `GET /api/agents/{id}/{tasks,work-items,timers}*`; explicit `--agent` required on remote | Sub-resources stay scoped to explicit remote agent | Omitted `--agent` exits 2; never falls back to local default or caller |
| `transcript`, `tail` (briefs / progress / follow), `events tail` (online), `events stream` | `GET /api/agents/{id}/{transcript,briefs,conversation,conversation/stream,turns/*/activities,events,events/stream}`; explicit `--agent` required | All pages, activity refetches, brief fetches, and reconnects stay bound to the same pinned client and agent | `events stream` resumes strictly after the last flushed `event_seq` and fails on `event_log_epoch` change, sequence regression, cursor/4xx, or auth revocation; `tail --follow` commits checkpoint only after full batch flush, checks `agents.conversation-read.v1`, drops partial batches on reconnect, and reports `reset_required` cleanly |
| `agent {create,delete,deletion-repair,repair,rename,promote,start,stop,abort,model set/clear,acp-model set/clear/refresh,timezone set/clear,trigger url/rotate/revoke,reset-callback}`, `control` | `/api/control/agents/{id}/*`; explicit target required on remote (`agent rename self` rejected) | All previews, incarnations, confirmation tokens, bootstrap jobs, and deletion records belong to remote | No automatic retry on ambiguous write timeout (gives inspect guidance); local agent with same ID untouched |
| `queue {messages,inspect,promote,inject,discard,dispositions,dead-letter ack}` | `/api/agents/{id}/queue/messages*`, `/api/control/agents/{id}/queue/dispositions`, `POST .../dead-letters/{msg}/ack` | Explicit `--agent` required (`--agent self` rejected with exit 2); `discard` preserves `--reason`/`--confirm`, `dead-letter ack` preserves `--incarnation` | Non-idempotent writes (`inject`, `discard`) never auto-retry and annotate uncertain transport errors with `queue inspect` guidance |
| `task {run,input,stop}`, `work-item {create,pick,update,complete}`, `timer {create,edit,pause,resume,cancel}` | `/api/control/agents/{id}/{tasks,work-items,timers}*`; explicit `--agent` required on remote | `--report-file` / text read explicitly on client; `task run --workdir` is daemon-interpreted and rejects relative paths on remote; local `HOLON_CALLER_SOURCE_*` bindings are stripped | Preserves server admission and authority class; uncertain write timeouts never auto-replay |
| `prompt` | `POST /api/control/agents/{id}/prompt`; explicit `--agent` required on remote | Remote operator `OperatorInstruction`; valid caller is trace-only | Malformed or partial caller or missing/invalid target exits 2 before networking with empty stdout. A known caller requires provenance support before POST. |
| `agent send`, `agent invoke`, `agent invocation` | With `--from`: `POST /api/control/agents/{from}/{send-message,invoke}`; otherwise `POST /api/control/remote-messages`, `GET /api/control/remote-invocations/{id}` | Only explicit roles resolve remotely; local source bindings stripped; message read on client | `--from self`, malformed caller or invalid target exits 2; caller A + explicit `--from B` is allowed; declarations never authenticate |
| `agent enqueue` | `POST /api/control/agents/{id}/enqueue`; explicit `--agent` required on remote even when local caller env is set | Target resolves on selected remote node; local `HOLON_CALLER_SOURCE_*` stripped | Before sending any write, reads `GET /api/control/runtime/status` to verify `control_protocol_version >= 1` and `product_version` matches proven #5828 baseline `>= v0.64.0-beta.20261224` (or `> 0.64.0` / exact same post-#5820 build); older, missing, or indistinguishable `0.64.0` builds are rejected before delivery with upgrade prompt (never probed with writes or redirected to another channel) |
| `inbox *` (all 16 leaves), `connector *` (all 6 leaves) | `/api/control/agents/{id}/inbox/*`, `/api/control/agents/{id}/connectors*`, `/api/control/connectors/{id}/sessions*`; explicit `--agent` required on all agent-scoped leaves | `--args-stdin` reads explicit JSON object on client; `connector call` treated as potential remote write | Never falls back to local default or local caller; preserves remote bindings and approval/grant checks |
| `skills *` (all 12 leaves), `template {catalog,show}` | `/api/skills/*`, `/api/agents/{id}/skills`, `/api/control/agents/{id}/skills/*`, `/api/templates/catalog*`; explicit `--agent` required for agent-scoped skills | `skills add`/`install` without `--remote` never probes local filesystem: relative paths exit 2, absolute paths go to daemon, bare names on `skills install` stay `Named` | `skills update` polls `GET /api/jobs/{id}` on the same remote client |
| `workspace *` & `workspace worktree *` (all 10 leaves) | `/api/control/workspaces*`, `/api/control/agents/{id}/{workspace,worktrees}*`, `/api/agents/{id}/worktree-summary`; explicit `--agent` required (`workspace list` requires `--agent` or `--all`) | Daemon-interpreted paths (`attach`, `repair`, `switch --path`, `worktree create/remove --path`) reject relative paths with exit 2 on remote; never expanded against client `cwd` | Preserves remote occupancy, recovery confirmation, and worktree ownership checks |
| `memory {search,get}` | `POST /api/search`, `POST /api/memory/get` | `memory search` omits `agent_ids` when `--agent` is unset (never substitutes local caller); `memory get` requires explicit `--agent` and verifies response `agent_id` matches target | Rejects older daemon responses that ignore `agent_id` and return another agent's memory |
| `daemon {status,stop,quarantine --retry}` | `GET /api/control/runtime/status`, `POST /api/control/runtime/shutdown`, `POST /api/control/agents/{id}/quarantine/retry` | Node-level remote status/shutdown/quarantine retry | Never reads local PID files, local sockets, or starts a local daemon |
| `debug {performance,trace,prompt}` | `GET /api/control/runtime/{performance,traces*}`, `POST /api/control/agents/{id}/debug-prompt` (explicit `--agent` required) | Prompt preview runs on remote daemon, never local `RuntimeHost` | Explicit `--agent` required for `debug prompt` |
| `config connector *` (all 19 leaves), `config {models list,model-providers list,migrate-model-routes,set,unset}`, `config providers {list,get,set,remove,headers set/unset}`, `config credentials {list,set,remove}` (online only) | `/api/control/connectors*`, `/api/control/connector-packages*`, `/api/models/providers*`, `/api/control/runtime/config*`, `/api/control/runtime/credentials*` | `config connector export --out` writes to client output dir; `config set auth --file` / `credentials set --stdin` read explicit client inputs; `config connector import --file` rejects relative paths on remote (use absolute remote path or `--stdin`/`--url`); never reads or mutates local `config.json` or `credentials.json` | Preserves remote reload generation polling, confirmation flags, and discovery waits over pinned remote HTTP |
| **Local-only (rejected with exit 2 before side effects)**: `context`, `serve`, `onboard`, `run`, `solve`, `memory-index rebuild`, `models-dev *`, `events tail --offline`, `daemon {start,restart,prepare-update,logs,validate-startup,quarantine (no --retry)}`, `debug {latency,runtime-db *,scheduler-*}`, `config {get,list,doctor,web-providers,models refresh,providers doctor}`, `config credentials {--offline *,oauth *,import,set --package}` | No equivalent remote daemon operation, or relies on local process/OS service/SQLite/local secret store | Rejected before touching local files, DB, secrets, or network | Stderr explains why the mode is local-only and points to `--profile local` or the equivalent online remote command |

