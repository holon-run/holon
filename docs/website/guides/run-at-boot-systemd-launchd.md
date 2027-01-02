---
title: Keep your always-on agent coming back after a reboot with systemd or launchd
summary: "Supervise holon serve with a systemd user unit on Linux or a launchd LaunchAgent on macOS, keep the same HOLON_HOME and token file, then verify three things after a real reboot: supervisor state, phone pairing, and an open WorkItem."
order: 66
---

# Keep your always-on agent coming back after a reboot with systemd or launchd

Start with a [working local assistant](./run-always-on-local-assistant.md). On Linux, enable lingering so systemd can start `holon serve` at boot without a login. On macOS, the launchd LaunchAgent starts when you log in to the desktop. Both setups restart the server after a crash.

For [remote clients](./connect-remote-runtime.md), keep the same listen address, port, `HOLON_HOME`, and token file. [Team login](./share-with-your-team.md) is a separate step for shared servers.

## Decide what the service manager should run

`holon serve` is the foreground process that owns the runtime. It creates the
unix control socket at `$HOLON_HOME/run/holon.sock` and listens on HTTP,
defaulting to `127.0.0.1:7878`. `holon daemon start` is a convenience command
that spawns `holon serve` as a child process, waits for readiness, records
process metadata, redirects output to `$HOLON_HOME/run/daemon.log`, and
returns.

That difference decides the unit: **supervise `holon serve` directly**. A unit
that runs `holon daemon start` supervises a process that exits right after
spawning its child, so systemd or launchd sees an immediate clean exit and
either marks the service stopped or restarts it in a loop.

One supervisor per `HOLON_HOME`. Before enabling the unit, stop any manually
started runtime with `holon daemon stop`, and do not run `holon daemon start`
against the same home while the unit is active.

`holon serve` still reads saved serve options from
`$HOLON_HOME/daemon/serve_profile.json` left by earlier `holon daemon start`
or `holon daemon restart` commands. Flags in the unit take precedence over the
saved profile, but a surprising port or access mode after moving to systemd
usually comes from that file. Startup logs name the source of each resolved
option without printing credential values.

## Linux: a systemd user unit

Find the absolute path to your `holon` binary:

```bash
command -v holon
```

Create `~/.config/systemd/user/holon.service`. Replace
`%h/.local/bin/holon` if `command -v holon` printed a different path.

```ini
[Unit]
Description=Holon runtime

[Service]
Type=simple
Environment=HOLON_HOME=%h/.holon
ExecStart=%h/.local/bin/holon serve --host 127.0.0.1 --port 7878 --token-file %h/.holon/remote.token
Restart=on-failure
RestartSec=5

[Install]
WantedBy=default.target
```

What each line does:

- `Type=simple` tells systemd that `ExecStart` stays in the foreground.
- `Environment=HOLON_HOME=%h/.holon` pins the data directory, where `%h` is
  your home directory.
- `ExecStart` runs the foreground server. The `--token-file` value must point
  at a file that already contains the control token; create it as described in
  [Connect to a remote runtime](./connect-remote-runtime.md). A missing or
  empty token file fails startup instead of falling back to unauthenticated
  access. If this `HOLON_HOME` never had token authentication and you only use
  the loopback listener, you can drop `--token-file`.
- `Restart=on-failure` and `RestartSec=5` restart the process five seconds
  after a non-zero exit and leave it stopped after a clean shutdown.
- `WantedBy=default.target` starts the unit with your user manager.

The user manager has no `network-online.target`, and a loopback listener does
not need one. If you bind a LAN address before its interface is ready,
`Restart=on-failure` retries until the bind succeeds.

Reload systemd, then enable and start the unit:

```bash
systemctl --user daemon-reload
systemctl --user enable --now holon.service
systemctl --user status holon.service
```

For recent logs, read the journal rather than `holon daemon logs`:

```bash
journalctl --user -u holon.service -n 50 --no-pager
```

### Keep the user manager running without a login session

A user unit belongs to the user's systemd manager, which stops when that
user's last session ends unless lingering is enabled. Without lingering, the
service does not come back at boot until you log in:

```bash
sudo loginctl enable-linger "$USER"
```

This also applies to SSH-only hosts: enabling the unit is not enough if nobody
keeps a session open.

If you run `holon daemon stop` against a systemd-managed runtime, the runtime
shuts down gracefully over the unix socket, but the unit stays enabled and
starts again on the next boot. To keep it stopped across reboots, disable it:

```bash
systemctl --user disable holon.service
```

## macOS: a launchd LaunchAgent

launchd does not expand `~` in a plist, so use absolute paths everywhere.
Create `~/Library/LaunchAgents/run.holon.serve.plist`, replacing `/Users/alice`
with your own home directory and the binary path with the output of
`command -v holon`:

```xml
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>run.holon.serve</string>

  <key>ProgramArguments</key>
  <array>
    <string>/Users/alice/.local/bin/holon</string>
    <string>serve</string>
    <string>--host</string>
    <string>127.0.0.1</string>
    <string>--port</string>
    <string>7878</string>
    <string>--token-file</string>
    <string>/Users/alice/.holon/remote.token</string>
  </array>

  <key>EnvironmentVariables</key>
  <dict>
    <key>HOLON_HOME</key>
    <string>/Users/alice/.holon</string>
  </dict>

  <key>RunAtLoad</key>
  <true/>

  <key>KeepAlive</key>
  <dict>
    <key>SuccessfulExit</key>
    <false/>
  </dict>

  <key>StandardOutPath</key>
  <string>/Users/alice/Library/Logs/holon-serve.log</string>

  <key>StandardErrorPath</key>
  <string>/Users/alice/Library/Logs/holon-serve.log</string>
</dict>
</plist>
```

`RunAtLoad` starts the server when the agent loads. `KeepAlive` with
`SuccessfulExit` set to `false` restarts the process after a crash or non-zero
exit while respecting a clean shutdown. Both log paths point at the same file,
which keeps runtime output in one place.

Load the agent and inspect its state:

```bash
launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/run.holon.serve.plist
launchctl print gui/$(id -u)/run.holon.serve
```

After editing the plist, reload it:

```bash
launchctl bootout gui/$(id -u)/run.holon.serve
launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/run.holon.serve.plist
```

`launchctl kickstart -k gui/$(id -u)/run.holon.serve` restarts the running
process without reloading the file.

A LaunchAgent runs in your GUI login session. If the Mac reboots to the login
window, launchd does not start `run.holon.serve` until someone logs in. A
headless Mac needs automatic login or a root LaunchDaemon, which is outside
this guide.

## Make the service environment match your shell

Set `HOLON_HOME` to the same directory you used interactively. Configuration,
credentials, the runtime database, the control socket, and pairing sessions
all live there. A different `HOLON_HOME` starts a clean runtime without your
agents or paired devices.

Service managers do not read `.zshrc` or `.bashrc`. Provider API keys or proxy
variables you exported in a shell are missing under systemd and launchd. Put
provider secrets in Holon's credential store, or keep needed variables in an
owner-readable file and load it explicitly: `EnvironmentFile=%h/.holon/env` in
the unit, or an `EnvironmentVariables` entry in the plist.

Keep the `--token-file` target readable only by the account running Holon
(`chmod 600`). Holon reads the token from that file and saves only its absolute
path; the token contents never go into the profile. Non-loopback listeners
require control authentication: `--access lan`, `--access tailnet`,
`--access cloudflare`, or any non-loopback `--host` fails to start without
`--token`, `--token-file`, or `HOLON_CONTROL_TOKEN`.

Service managers also use a minimal `PATH`. Keep the absolute binary path in
the unit or plist, and set `PATH` explicitly if agent tasks call tools outside
standard system directories.

## Verify after a real reboot

Restarting the service does not test lingering on Linux or login-session
behavior on macOS. Open a WorkItem you can recognize in the Web GUI or on your
phone, then reboot the machine:

```bash
sudo reboot
```

After the machine is back up, and after logging in on macOS if required, run
three checks:

1. **Supervisor and runtime health.** Run
   `systemctl --user is-active holon.service` on Linux, or
   `launchctl print gui/$(id -u)/run.holon.serve` on macOS, then run
   `holon daemon status`. Status probes `$HOLON_HOME/run/holon.sock`, so it
   reports state and health for a supervised `holon serve` process too. It
   does not know which supervisor started the process, so keep `systemctl` or
   `launchctl` as the authority on boot behavior.
2. **Phone pairing over cellular data.** Pairing exchanges a short-lived,
   single-use ticket for a revocable session credential stored in the runtime
   database under `HOLON_HOME`, not in process memory, so a reboot does not
   invalidate it. Turn off Wi-Fi on the paired phone, send a prompt, and wait
   for a new brief. A Tailscale Serve path is configured at the host level and
   survives a Holon restart as long as the Holon port did not change.
3. **Open work.** Confirm the WorkItem you opened before the reboot is still
   listed in the Web GUI or on the phone.

Durable WorkItems survive a reboot, but a shell command that was in flight
when the process stopped may have exited with it. Holon does not resume an
interrupted command mid-execution.

## When it does not come back

Work through three layers in order.

1. **Supervisor layer.** Run `systemctl --user status holon.service`, or
   `launchctl print gui/$(id -u)/run.holon.serve`, and look for a wrong
   executable path, a malformed unit or plist, or an immediate non-zero exit.
   On Linux, confirm lingering is enabled. On macOS, confirm the user is
   logged into the GUI session.
2. **Runtime layer.** Run `holon daemon status` to see whether
   `$HOLON_HOME/run/holon.sock` responds, then read the supervisor's log:
   `journalctl --user -u holon.service -n 50 --no-pager` on Linux, or
   `~/Library/Logs/holon-serve.log` on macOS. `holon daemon logs` reads
   `$HOLON_HOME/run/daemon.log`, which only `holon daemon start` writes; under
   systemd or launchd, the supervisor's log is the source of truth.
3. **Environment and authentication layer.** Confirm the service's
   `HOLON_HOME` matches the home you used interactively, that the
   `--token-file` target exists and is readable by the service account, and
   that any Tailscale Serve target still points at the Holon port. If the
   runtime is healthy but the phone cannot connect, the pairing session may
   have expired or been revoked; pair again from the Web GUI.

## Related guides

- [Run an always-on AI assistant on your own
  computer](./run-always-on-local-assistant.md) covers the initial setup and
  the acceptance test for a host that stays on.
- [Connect to a remote runtime](./connect-remote-runtime.md) covers control
  tokens, access modes, Tailscale Serve, and phone pairing.
- [Share AI assistants with your team](./share-with-your-team.md) covers
  shared servers and OIDC team login for multi-user deployments.
- [Troubleshooting](./troubleshooting.md) covers socket errors, log
  inspection, and common runtime recovery steps.
