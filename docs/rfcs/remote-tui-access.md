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
