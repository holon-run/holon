---
title: Connect to a remote Holon runtime
summary: Reach a runtime from another computer or mobile phone and retrieve task results.
order: 160
---

# Connect to a remote Holon runtime

Connect a laptop or phone to a running Holon server. Choose how to reach the host, then verify access with a CLI profile or pair your phone.

Already have a server address or profile? [Connect from the CLI](./use-remote-cli.md) or [call Holon from another agent](./call-holon-from-agents.md).

If you still need to [keep tasks running after you close the client](./run-always-on-local-assistant.md) or [start Holon after a reboot or login](./run-at-boot-systemd-launchd.md), configure the host first. For a shared server, [give coworkers individual logins](./share-with-your-team.md) instead of sharing a control token.

## Reach your agent from your phone without opening router ports

Holon does not punch through NAT for you, but you never need to expose an
inbound port on your router. Your phone and the runtime still need a network
path; pick the one that matches where you use the phone:

| Where you use the phone | Path | Holon setup | HTTPS |
|---|---|---|---|
| Only on home Wi-Fi | Local network | `--access lan` | Optional; add Tailscale Serve |
| Anywhere, private (recommended) | Tailscale tailnet | Default `local` listener plus Tailscale Serve | Automatic certificate from Serve |
| Anywhere, public | Cloudflare Named Tunnel | `--access cloudflare` | Yes, on your hostname |

None of these paths requires an inbound router rule or port forwarding. For a
personal assistant on a home Mac or Linux host, use Tailscale Serve with the
default local listener: the phone reaches the runtime over cellular data or
remote Wi-Fi, Holon stays bound to loopback, and no public DNS record is
involved.

### Set up the private path

1. **Prepare a control token.** `--access lan`, `--access tailnet`, and
   `--access cloudflare` refuse to start without one, and Tailscale Serve also
   requires effective control authentication. Generate a secret and keep the
   file owner-readable:

   ```bash
   mkdir -p ~/.holon
   openssl rand -hex 32 > ~/.holon/remote.token
   chmod 600 ~/.holon/remote.token
   ```

   Start or restart the runtime with `--token-file ~/.holon/remote.token`
   instead of an inline `--token`; see [Providing a Token](#providing-a-token).
   On macOS, the menu app can prepare a token and restart its managed daemon
   after confirmation.

2. **Join both devices to your tailnet.** Install and sign in to Tailscale on
   the host and the phone, then confirm your tailnet ACLs allow the phone to
   reach the host. The phone stays on the tailnet when it switches to cellular
   data.

3. **Enable Tailscale Serve.** Open the host's Web GUI
   (`http://127.0.0.1:7878/` by default), go to **Settings** ->
   **Access & Pairing**, and turn on **Tailscale Serve**. If the Web GUI asks
   for an access token, paste the control token. Serve publishes the loopback
   runtime to your tailnet with an automatic HTTPS certificate and does not
   require LAN access or a reverse proxy. On macOS, the menu app exposes the
   same toggle. On a headless host, forward the Web GUI port over SSH:
   `ssh -L 7878:127.0.0.1:7878 user@host`.

   `--access tailnet` is a different option: it gives the phone direct tailnet
   connectivity without HTTPS. Mobile clients prefer HTTPS and ask for explicit
   confirmation before using unencrypted HTTP.

   A Serve path configured at the host level keeps working across a Holon
   restart as long as the port stays the same, but the runtime only comes back
   after a reboot if something starts it. See [Keep your always-on agent coming
   back after a reboot](./run-at-boot-systemd-launchd.md) for systemd and
   launchd units.

4. **Pair by QR code, not by typing an address.** Do not enter `localhost`,
   `127.0.0.1`, or a LAN IP such as `192.168.1.10` on the phone: on a physical
   phone those either point at the phone itself or stop working away from home.
   In the Web GUI, open **Settings** -> **Device Pairing** (or choose **Pair
   Device** in the macOS status menu), then scan the code:
   - [iOS client](./connect-ios-client.md): tap **Scan connection QR code** on
     the onboarding screen. The app redeems the single-use ticket and stores
     the session credential in the Keychain.
   - [Android client](./connect-android-client.md): tap **Scan QR Code**. The
     app redeems the ticket and stores the credential in Android Keystore.

   Pairing prefers a valid Tailscale Serve HTTPS destination. It exchanges a
   short-lived, single-use ticket for a revocable session credential, so the
   long-lived control token never goes on the phone.

### Verify the phone really reached the host

Both mobile apps cache conversations and queue prompts while offline, so
seeing old history or a queued message does not prove the request left the
phone. Before relying on remote access:

1. Turn off Wi-Fi on the phone and use cellular data. Confirm the connection
   points at the Serve HTTPS URL.
2. Send a harmless prompt to a known agent:
   `Reply with "Mobile connection verified". Do not change any files.` Wait for
   a **new** completion brief from the host, not just for the message to leave
   the queue.
3. From another tailnet device, request `/api/agents/list` with the control
   token and confirm a JSON response; repeat without credentials and confirm
   an authentication error. See [Verify the connection](#verify-the-connection)
   for the full check.

For public HTTPS instead of Tailscale, use a Cloudflare Named Tunnel; see
[Tunnel Mode (Cloudflare)](#tunnel-mode-cloudflare). Quick Tunnels are
unsupported because they do not support SSE.

## Prerequisites

- Holon is installed on the runtime host and, for TUI access, on the client.
- You can administer the host's network and restart its daemon.
- Prepare a control token file on the host, readable only by the account
  running Holon. See [Providing a Token](#providing-a-token).
- Choose a network path the client can reach. For public access, use HTTPS.

Run server commands below on the runtime host. Choose either a managed daemon
or a foreground `holon serve` process; do not start both on the same port.

## Access Modes

Both `holon daemon start` and `holon serve` accept an `--access` flag:

| Mode | Description | Use Case |
|------|-------------|----------|
| `local` | Loopback only (127.0.0.1) | Default; single-machine use |
| `lan` | Local network | Same LAN, known IP |
| `tunnel` | Loopback only; bring your own tunnel | SSH forwarding or external proxy |
| `cloudflare` | Managed, preconfigured Named Tunnel | Public HTTPS with existing SSE |
| `tailnet` | Tailscale network | Private mesh between your devices |

## Remote Server

### Tunnel Mode (Cloudflare)

Install `cloudflared` and preconfigure a dedicated remotely-managed **Named
Tunnel**, public hostname and ingress targeting `http://127.0.0.1:8787`.
Save its connector token in an owner-readable file (0600 on Unix).
This is not a Cloudflare account API token. Start with the same fixed port:

```bash
holon daemon start --access cloudflare --port 8787 \
  --advertise https://holon.example.com \
  --cloudflare-token-file ~/.cloudflared/holon-connector.token \
  --token-file ~/.holon/remote.token
```

Or use the standalone server:

```bash
holon serve --access cloudflare --port 8787 \
  --advertise https://holon.example.com \
  --cloudflare-token-file ~/.cloudflared/holon-connector.token \
  --token-file ~/.holon/remote.token
```

Holon manages the connector process, not your Cloudflare account or DNS.
Quick Tunnels are unsupported because they do not support SSE.
`--access tunnel` still only binds loopback and does not launch cloudflared.
Use a dedicated tunnel with trusted remote ingress rules. Holon token
authentication is mandatory even on loopback; never share either token in URLs.

The separate `tunnel` field in `holon daemon status` reports connector state.
Local healthy does not mean public reachability; `connected` is not an
end-to-end check. Connector failure leaves the local runtime available.
Restart restores saved tunnel intent and public exposure. Use `--access local`
to stop launching the connector; saved authentication requirements remain.
Normal shutdown reaps the child; Linux also protects against parent death.
SIGKILL cleanup on other platforms is not guaranteed.

### Tailnet Mode (Tailscale)

For private mesh access between your own devices, use the host's tailnet IP
(`tailscale ip -4` prints it):

```bash
holon daemon start --access tailnet --host <tailscale-ip> \
  --token-file ~/.holon/remote.token
# Or run in the foreground:
holon serve --access tailnet --host <tailscale-ip> \
  --token-file ~/.holon/remote.token
```

`--access tailnet` requires `--host` or `--advertise`. It provides tailnet
connectivity without HTTPS; use Tailscale Serve when you want an automatic
certificate. Tailscale must be installed and authenticated on the host, and
the client must also have tailnet access to the host.

### LAN Mode

For same-network access with a known IP:

```bash
holon serve --access lan --host 192.168.1.10 --port 8787 \
  --token-file ~/.holon/remote.token
```

### Custom Host and Port

Override the default listen address:

```bash
holon daemon start --access tunnel --port 9000 --token-file ~/.holon/remote.token
holon serve --access lan --host 0.0.0.0 --port 8787 \
  --token-file ~/.holon/remote.token
```

`0.0.0.0` listens on all IPv4 interfaces, potentially including public ones.
Binding an interface does not add TLS; restrict exposure with host networking
and use HTTPS when traffic leaves a trusted local path.

## Connection Profiles

Named connection profiles let you save remote daemon targets once and share
them across the CLI and TUI. Profiles are stored in
`$HOLON_HOME/profiles.toml` as connection metadata and optional references to
`$HOLON_HOME/credentials.json`—never raw tokens, pairing tickets, or session
secrets. A built-in `local` profile is always available and cannot be
overwritten or removed.

### Choose an authentication flow

- **Device pairing (local token mode):** Pair a new profile with a one-time
  pairing link (`<origin>/login#pair=<ticket>`) generated in Web Settings or
  the macOS menu. The CLI reads the link with hidden terminal input, confirms
  the normalized origin (and LAN HTTP risk when applicable), and redeems it via
  `POST /api/auth/pairing/redeem/native`:

  ```bash
  holon profile pair lab
  holon profile check lab
  holon --profile lab whoami
  holon --profile lab tui
  ```

- **OIDC login (`auth.mode = "oidc"`):** Add a profile for an OIDC-enabled
  server (with a configured `redirect_uri`), then sign in. By default,
  `holon --profile <NAME> login` opens your browser and binds a temporary
  loopback callback on `127.0.0.1`. On SSH or headless terminals, pass
  `--device` to complete cross-device browser authorization without opening a
  browser or binding a local port:

  ```bash
  holon profile add cloud https://holon.example.com
  holon --profile cloud login
  # Or on SSH / headless terminals:
  holon --profile cloud login --device
  ```

  The server advertises support for each flow via `native_oidc_loopback` and
  `device_login` on `GET /api/auth/method`.

- **Static token credential:** Store a bearer token in
  `$HOLON_HOME/credentials.json` and reference it from a profile:

  ```bash
  holon config credentials set server-token --kind bearer_token --stdin
  holon profile add server https://server.example.com --credential server-token
  holon profile check server
  holon --profile server whoami
  holon --profile server tui
  ```

### Use, inspect, and sign out of profiles

Pass the root `--profile <NAME>` flag **before** the subcommand to route CLI
reads, writes, streams, messaging, or the TUI to that remote daemon:

```bash
holon --profile lab agent list
holon --profile lab tail --agent worker --include-progress --follow
holon --profile lab prompt --agent worker "Summarize current status"
holon --profile lab tui
```

### Prompt and reach agents on the remote daemon

`holon --profile lab prompt --agent worker "..."` runs as the profile's
authenticated operator principal. A local `HOLON_CALLER_AGENT_ID` is recorded
only as trace metadata, never used for authentication. To reach an existing
agent as the authenticated principal, send a cross-node message or invocation
and then wait for its reply:

```bash
holon --profile lab agent send worker "Record this update"
holon --profile lab agent invoke --agent worker "Reply with the current status"
holon --profile lab agent invocation <INVOCATION_ID> --wait-ms 10000
```

Only a principal-bound `agent invoke` (without `--from`) returns an
`invocation_id`. Query it again as the same authenticated principal after a
timeout, disconnect, or daemon restart. Waiting is foreground only and never
resends or cancels the invocation. A `replied` result means the agent answered,
not that the requested work is finished. If you need an explicit
agent-to-agent sender, pass `--from <ID>`; on a remote profile, `--from self`,
`--new-subagent`, and `--reply-timeout-ms` without `--from` are invalid. See
the [CLI reference](../reference/cli.md#connection-profiles-and-remote-cli) for
the full remote targeting rules.

Manage profiles offline and sign out when finished:

```bash
holon profile list
holon profile show lab
holon --profile lab logout
holon profile remove lab
```

`logout` attempts remote session revocation (`POST /api/auth/session/logout`)
and clears the local session copy as separate steps; even if remote revocation
fails, the local copy is cleared with a warning. `logout` never modifies static
tokens, and `profile remove` clears only that profile's local session while
preserving shared credentials in `credentials.json`.

### Session storage and security properties

- **Isolated shared sessions:** Paired and OIDC sessions are stored per
  `(HOLON_HOME, profile, canonical origin, instance_id)`: one profile never
  reuses another's session, and recreating a removed profile does not inherit
  the old one. Same-user CLI and TUI processes share login per profile without
  copying secrets into environment variables, `AgentHome`, or workspaces.
- **Storage backends:** Holon stores sessions in system secure storage (macOS
  Keychain or Linux Secret Service) by default and never silently degrades to
  a file. To opt in to the restricted file store
  (`$HOLON_HOME/sessions.json`, mode `0600`), pass `--session-store file` on
  `profile pair` or `login`, set `[session_store] backend = "file"` in
  `profiles.toml`, or set `HOLON_SESSION_STORE=file`.
- **Transport and execution boundaries:** Profile URLs accept bare origins only
  (`scheme://host[:port]`; no path prefixes, embedded credentials, query
  strings, fragments, `0.0.0.0`, or `::`). HTTPS and loopback HTTP are allowed
  by default; plaintext LAN HTTP requires interactive per-profile, per-origin
  confirmation. Requests re-validate and pin resolved IPs, refuse HTTP
  redirects without forwarding credentials, and never fall back to the local
  socket or local config. Single-agent remote commands require an explicit
  target, and commands with no remote equivalent are rejected locally with
  exit code `2`. See the
  [CLI reference](../reference/cli.md#connection-profiles-and-remote-cli) for
  details.

## Connecting Remotely

Use the host's advertised or configured base URL in place of the examples
below. A public HTTPS endpoint may use port 443 even when Holon listens locally
on another port. Open that same base URL in a browser for the Web GUI.

### TUI Connection

With a saved profile:

```bash
holon --profile lab tui
```

Direct connection with `--connect` still works when `--profile` is omitted
(`--profile` cannot be combined with `--connect`, `--token`,
`--token-file`, or `--token-profile`):

```bash
holon tui --connect https://your-server:8787 --token "your-token"
```

Read the token from a file:

```bash
holon tui --connect https://your-server:8787 --token-file ~/.holon/remote.token
```

Use a stored token profile:

```bash
holon tui --connect https://your-server:8787 --token-profile my-profile
```

### HTTP API

The same token authenticates HTTP control plane requests:

```bash
curl -H "Authorization: Bearer your-token" \
  https://your-server:8787/api/agents/list
```

See the [HTTP Control Plane reference](../reference/http-control-plane.md) for
the full API surface.

## Token Management

### Providing a Token

For direct CLI startup, provide your own control token. Pass it to the server
with `--token`, `--token-file`, or the
`HOLON_CONTROL_TOKEN` environment variable:

```bash
# Read the control token from a file
holon daemon start --access tunnel --token-file ~/.holon/remote.token
```

Prepare this file using a securely generated secret. Do not commit it, include
it in logs, or share it in plaintext.
Transfer the token securely to the client, or use
[device pairing](connect-android-client.md#option-a-qr-code-pairing-recommended)
for supported clients. Prefer a token file over an inline command-line secret.

### Token Profiles

On a client-only machine, store tokens locally with `--offline`, then select
one by name. If a local daemon manages this store, omit `--offline` to use
its control API. The CLI no longer falls back to local files automatically.

```bash
holon config credentials --offline set office --kind bearer_token --stdin
holon config credentials --offline set home --kind bearer_token --stdin
```

Then connect by profile name:

```bash
holon tui --connect https://office:8787 --token-profile office
holon tui --connect https://home:8787 --token-profile home
```

### Mobile Access (Android & iOS)

You can also connect to remote runtimes from a mobile phone or tablet using
native Holon mobile clients. Provide your remote HTTPS base URL and token or QR
code pairing to start an encrypted session:
- [Connect with the Android client](./connect-android-client.md) — install the APK or build from source
- [Connect with the iOS client](./connect-ios-client.md) — connect from iPhone or iPad


## Daemon Management

Run these commands on the runtime host, for example through an authorized SSH
session. They manage that host's daemon; they do not target the server selected
by a previous `holon tui --connect` command.

```bash
holon daemon status
holon daemon logs
holon daemon restart
holon daemon stop
```

## Verify the connection

1. Open the remote GUI or connect with the TUI and confirm the expected agent
   roster. Check the base URL to avoid testing a different runtime.
2. Send a harmless request to a known agent and wait for its new response.
   A page loading or a request being accepted is not proof that the agent
   completed the work.
3. **Retrieve an existing task:** From the remote client, navigate to an active
   or recent WorkItem by ID. Verify that you can read the latest brief and
   output artifacts generated on the server host.
4. Request `/api/agents/list` with the configured credential and check for a
   successful JSON response.
5. Repeat the request without a credential:

   ```bash
   curl -i https://your-server:8787/api/agents/list
   ```

   Expect an authentication error, not the agent list. If protected data is
   returned, stop exposing the endpoint until authentication is corrected.

## Troubleshooting

- **Connection refused or timed out:** Check the host's daemon status, listen
  address, port, firewall, and the client's network path.
- **Tailnet host unreachable:** Check that both devices are connected and that
  tailnet access rules allow the connection.
- **Authentication error:** Check the client credential and server auth mode.
  For OIDC deployments, follow organization login rather than assuming a shared
  control token is a user session.
- **GUI loads but API fails:** Serve the GUI and API at the same origin's root
  or check the reverse proxy and CORS configuration.
- **Tunnel URL stopped working:** Check the current advertised URL and tunnel
  status on the host; do not assume an ephemeral URL survives a restart.

## Security Considerations

- **Always use a token**. Holon refuses to start with a non-loopback listen
  address, or with `--access lan`/`--access tailnet`, unless a token is set.
  Set a token for `--access tunnel` too: the tunnel is publicly reachable.
- **Prefer tunnel or tailnet** over exposing a raw LAN listener to the internet.
  Keep Holon authentication enabled; network access does not replace it.
- **Rotate tokens** by restarting the daemon with a new `--token-file`.
- **Use `--access local`** when only local connections are needed. This is
  the default and the most secure option.
- The HTTP control plane applies trust-boundary rules: read-only routes
  (agent state, events, tasks) still require a valid token for remote access.
- **Team deployments**: For shared multi-user deployments, switch to OIDC
  authentication (`auth.mode = "oidc"`). This replaces the shared control token
  with individual SSO logins. See [Configure OIDC authentication](./configure-oidc-authentication.md).

Remote authentication controls entry to the runtime. It does not sandbox agent
commands or create filesystem isolation between users. Read
[Security and execution boundaries](../concepts/security-and-execution-boundaries.md)
before exposing a host with sensitive files.

## See Also

- [Run an always-on AI assistant on your own computer](./run-always-on-local-assistant.md) — continuous work in durable WorkItems after closing the chat window
- [Keep your always-on agent coming back after a reboot](./run-at-boot-systemd-launchd.md) — auto-start on boot (systemd) or login (launchd)
- [Share AI assistants with your team](./share-with-your-team.md) — shared server setup and team login
- [TUI reference](../reference/tui.md) — navigation, slash commands, and remote connect
- [HTTP control plane](../reference/http-control-plane.md) — API reference for programmatic access
- [Troubleshoot a Holon task](./troubleshooting.md) — connection problems
- [Automate Holon over HTTP](./automate-over-http.md) — drive Holon from code
- [Connect with the Android client](./connect-android-client.md) — manage agents from mobile devices
- [Connect with the iOS client](./connect-ios-client.md) — inspect tasks from iOS devices
- [Configure OIDC authentication](./configure-oidc-authentication.md) — single sign-on and audit trails
