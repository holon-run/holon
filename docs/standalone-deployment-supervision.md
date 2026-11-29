# Standalone deployment supervision (KeepAlive)

Guidance for keeping a standalone `holon serve` daemon available across
unexpected exits, including the worker-thread panic class observed in
#4697 (`JoinHandle polled after completion`, tokio 1.53.1) where the daemon
exited silently with no graceful-shutdown lines and nothing restarted it.

This document covers only supervision for standalone host-local
deployments (`holon serve` without an external platform supervisor).
Platform-hosted deployments (Railway, container orchestrators) already get
restart semantics from the platform; see `deployment-railway.md`.

## What the runtime already does

- **Panic capture (`diagnostics/panics/`)**: the daemon installs a process
  panic hook at startup that chains onto the default stderr hook and writes
  one panic report file per panic (message, thread, location, and a forced
  backtrace that does not depend on `RUST_BACKTRACE` being set in the
  environment). After an unexplained exit, look there first:
  `<agent_home>/diagnostics/panics/panic-*.log`. Reports are capped at 256
  files per process run so a panicking loop cannot fill the disk.
- **Single-await task joins (`JoinOnce`)**: shared task registries and drain
  paths join spawned tasks through a consumable wrapper that makes
  re-polling a completed `JoinHandle` structurally impossible; a violated
  future contract degrades to parking the caller with an error log instead
  of panicking the worker thread.
- **Durability**: the runtime database is crash-safe across a hard exit;
  startup recovery replays interrupted turns. Recovery defects after a crash
  are tracked separately (see the companion issues referenced in #4697).

What the runtime deliberately does **not** do is restart itself: a process
that has exited cannot supervise itself. That is the supervisor's job.

## Choosing a supervisor

| Environment | Supervisor | Notes |
| --- | --- | --- |
| macOS (launchd) | `LaunchAgent`/`LaunchDaemon` plist with `KeepAlive` | The environment #4697 was observed in |
| Linux (systemd) | user or system unit with `Restart=always` | `Type=simple`, `holon serve` in foreground |
| Minimal shells | loop around `holon serve` | Last resort; no backoff, no logging integration |

General requirements for any choice:

1. Run `holon serve` in the foreground so the supervisor owns the process.
2. Keep stderr visible (journal/Unified Logging) — the default panic hook
   still prints the panic there before the report file is written.
3. Add restart backoff so a fast-crash loop does not spin the CPU.
4. Do not use `panic=abort`-dependent tricks to "clean up": the runtime
   relies on unwinding for the panic hook to run.

## macOS: launchd example

`~/Library/LaunchAgents/dev.holon.serve.plist` (single-user, agent session):

```xml
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN"
  "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>dev.holon.serve</string>
  <key>ProgramArguments</key>
  <array>
    <string>/usr/local/bin/holon</string>
    <string>serve</string>
  </array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key>
  <dict>
    <key>SuccessfulExit</key><false/>
    <key>Crashed</key><true/>
  </dict>
  <key>ThrottleInterval</key><integer>10</integer>
  <key>StandardErrorPath</key><string>/tmp/holon-serve.stderr.log</string>
</dict>
</plist>
```

Load with `launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/dev.holon.serve.plist`.
`KeepAlive.Crashed` restarts after a non-zero exit (a panic-exit is
non-zero); `SuccessfulExit=false` keeps a deliberate `holon daemon stop`
from being restarted.

## Linux: systemd example

`~/.config/systemd/user/holon-serve.service`:

```ini
[Unit]
Description=Holon standalone daemon

[Service]
ExecStart=/usr/local/bin/holon serve
Restart=always
RestartSec=10

[Install]
WantedBy=default.target
```

Enable with `systemctl --user enable --now holon-serve.service`.

## Verifying the setup

1. Confirm the daemon is supervised: `launchctl print`/`systemctl status`
   shows the job, and killing the process (do this only on a disposable
   deployment) brings it back within the throttle interval.
2. Confirm panic evidence lands: the panic reports from any future crash
   appear under `<agent_home>/diagnostics/panics/`; the backtrace there is
   what a bug report against a recurrence of #4697 needs.

## Boundaries

- This is in-repo guidance only; no deployment is reconfigured by the
  repository.
- The panic report directory and its retention policy are process-level
  behavior; the supervisor examples above do not manage report cleanup.
- Hotfix priority for the panic class itself is a maintainer decision;
  supervision guidance does not promise a fix timeline.
