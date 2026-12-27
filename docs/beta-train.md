# Daily beta train

Every day a beta build of `main` is cut, verified as an upgrade on the demo
environment, observed on a live holon node for 24 hours, and — if it stays
healthy — promoted to a stable release. The whole loop is automatic; there is
no human confirmation gate.

## Channel contract

Publishing to a channel is itself the upgrade signal for machines on that
channel:

| Channel | What it is | Who installs it |
|---|---|---|
| beta | A `vX.Y.Z-beta.<date>` GitHub **prerelease**. It is only tagged after the Release E2E attestation for the candidate SHA is green, and the beta release additionally requires the `[smoke: passed]` marker in the release body (written by the real-library smoke, or by the startup-only smoke when the candidate does not change the runtime database schema). | `demo.holon.run` (Railway), upgraded by the release orchestrator |
| stable | A normal GitHub release, cut only after the previous day's beta passed the 24h live-node observation gate, with the standard dual verification (Release E2E attestation + main CI) and full channel verification. | The operator's own machines, one stage behind the canary |

The rollout order (beta upgrade verification first, owner machines after
promotion) is enforced by the channels, not by machine-to-machine
communication. `demo.holon.run` (Railway) is the always-on upgrade-verification
target; the 24h observation gate runs on the live holon node `holon-ops`
upgrades to each published beta, so the gate reflects real usage. A workstation
that may be powered off (the Mac) is deliberately not part of the gate.

## Daily timeline (Beijing = UTC+8)

The train is **not** on a GitHub cron. The release orchestrator
(`holon-release`) owns a daily timer that fires after the scheduled E2E and
dispatches the train, so every triggered run is downstream of a green nightly
E2E.

| Time | Actor | Action |
|---|---|---|
| 02:00 Beijing (18:00 UTC) | E2E Scheduler Nightly (`0 18 * * *`) | Scheduled E2E runs (~20-30 min). GitHub can delay scheduled runs by hours; the train tolerates that via the 36h freshness gate below. The nightly full-sweep CI (`40 2 * * *`, 10:40 Beijing) stays on UTC and is not a train gate. |
| 02:40 Beijing (18:40 UTC) | `holon-release` timer | 24h promotion gate for yesterday's beta (below). Pass → standard prep PR → dual verification → stable tag → Release workflow → channel verification. |
| 03:00 Beijing (19:00 UTC) | `holon-release` timer | Dispatch `beta-train.yml` (`workflow_dispatch`). Preflight refuses to run unless the latest scheduled E2E run is green and less than 36h old; then requires no open `priority:critical` (P0) issues, new commits on `main` in the last 24h, the tag free, main push CI green on HEAD, and no queued/running Release workflow (milestone releases keep the stable slot). Dispatches the Release E2E attestation (`candidate_ref` = main HEAD, `release_tag` = the beta tag, `previous_ref` = latest stable). Discovery tolerates GitHub's run-index lag for ~16 minutes via `scripts/beta_train_attestation_discover.sh`, which cross-checks the REST list and `gh run list` but still binds every candidate to `created_at >= dispatch_at`; the attestation artifact remains the identity gate. |
| ~03:10–06:00 Beijing (19:10Z–22:00Z) | `beta-train.yml` | When the attestation is green and its artifact is bound to this candidate SHA + tag, tags `vX.Y.Z-beta.<date>` on main HEAD, then dispatches the Release workflow on that tag (a `GITHUB_TOKEN` tag push does not trigger the tag-push workflow). Release runs in **beta mode**: CLI binaries + GHCR `:beta` + `:<version>` image, GitHub prerelease, no latest/Homebrew/appcast/mobile apps. An interrupted train resumes: an existing tag without a prerelease is re-dispatched instead of skipped, and Release updates the existing prerelease in place. |
| after publish | `scripts/beta-real-lib-smoke.sh` (runs on the real-library Linux host) | Snapshots the live daemon home's runtime database (consistent sqlite `VACUUM INTO` of `state/runtime.sqlite`; unlike `.backup`, concurrent daemon writes do not restart the copy, so a large live home still completes) into a zero-credential sandbox — no `config.json`, `credentials.json`, or model-discovery cache is copied, and the serve environment is scrubbed (`env -i`), so no agent in the sandbox can make a model call or take any external action while the real database shape is still what gets migrated — then boots the published beta against it and flips the release-body marker to `[smoke: passed]`. A pre-made offline copy can be passed with `--db`/`SMOKE_DB_PATH` to skip the snapshot step. When the candidate changes no runtime database schema/migration, run it with `--startup-only --schema-base <N>` instead: it boots the beta against a fresh credential-free database, requires the fresh `schema_migrations` max version to still be `N`, and flips the marker to `[smoke: passed] <stamp> startup-only smoke (fresh database schema <N> unchanged; linux-amd64)`. A newer or older schema version exits 2 without touching the marker and requires the full real-library snapshot smoke. |
| after publish | `scripts/demo-trial.sh run --image ghcr.io/holon-run/holon:<version-tag>` | Requires the candidate beta version (explicit `--expect-version` or a version-bearing image tag), points the Railway demo service at the beta image, waits for **this** deployment (bound to the new deployment id, not the mutable source image) to succeed, verifies the running daemon reports that `product_version`, and a live agent round-trip. This is an immediate upgrade verification (pass/fail), not a 24h window; the 24h observation clock starts when `holon-ops` upgrades the live holon node to this beta. |
| after publish | `holon-ops` | Upgrades the live holon node (tailnet `holon.service`) to the published beta through its controlled upgrade path. The 24h observation clock starts at the upgraded daemon's `control/runtime/status` `started_at`. |
| next day 02:40 Beijing | `holon-release` timer | Promotion gate: attestation green, the demo upgrade verification passed, and the live holon node ran the beta for 24h (from the upgrade's `started_at`) with unchanged `started_at`/`pid` (`MainPID`), `NRestarts=0`, `healthy=true`, real agent/work activity, no release-blocking failure, no open `priority:critical` issue, stable slot free. Pass → stable promotion. Fail → the beta dies; the next train restarts from the new `main`. |
| after stable verification | owner machine(s) | `channel-upgrade.sh` installs the new stable and restarts. |

The real-library smoke's port wait is migration-aware: `SMOKE_STARTUP_WAIT_SECS`
(default 600) is an inactivity window that ongoing work refreshes (new
migration log lines, log growth, or advancing CPU time), so a multi-minute
migration of a large live database is a pass, not a "did not open port"
timeout. Timeout messages distinguish a dead or aborting daemon from one that
is still migrating.

Smoke scope (operator decision, 2026-12-20): the full real-library snapshot
smoke is required when the candidate changes the runtime database schema or
migrations. A candidate with no schema change since the last smoke-verified
beta runs the startup-only smoke instead, keyed to the `schema_migrations`
version the last real-library smoke produced: the fresh database must still
reach exactly that version and stay healthy through the settle window. Any
change to `crates/holon-storage/src/schema.rs`,
`crates/holon-storage/src/migrations.rs`, `crates/holon-storage/src/migrations/`,
or `crates/holon-runtime/src/runtime_db/migrations.rs` (or any new migration
entry) is a schema change and takes the full path. Missing or unreadable
schema versions fail closed to the full smoke.

## Operator release principles

Two operator-set gates (2026-11-24) apply to every daily beta:

1. **An open P0 blocks the train.** While any issue labeled `priority:critical`
   (the repository's P0 equivalent) is open, the preflight skips the day and the
   train waits until the issue is resolved.
2. **A red main push CI is work, not a skip.** When the push CI run on the HEAD
   commit fails, the preflight skips the day and `holon-release` diagnoses the
   failure: a real regression is fixed (dispatching a developer agent for
   release-blocking fixes) before the next train is dispatched; only a proven
   infrastructure flake unblocks the train without a code fix. Scheduled-only
   coverage is not a release gate: the iOS daemon/simulator/UI tier runs on the
   schedule, ships in no release artifact, and its failures are filed as issues
   instead of blocking the train.

**Docs-only HEAD inherits the last green main CI.** `ci.yml` triggers on a
positive paths whitelist, so a docs-only commit on `main` produces no CI run at
all. The preflight therefore classifies four main-CI states separately
(`success`, `pending`, `blocked`, `missing`) and only lets `missing` through
when `scripts/beta_train_ci_gate.sh` proves that every file changed since the
last green main CI is outside `ci.yml`'s push paths. Inheritance replaces only
that one evidence point; attestation, tagging, and the Release handoff are
unchanged.

## Demo upgrade verification (Railway)

`demo.holon.run` is the always-on upgrade-verification target: a Railway
service built from this repository's `Dockerfile` with one persistent volume,
so the beta runs against the same real library that a user would upgrade. It
verifies that the published artifact upgrades and serves correctly; it is not
the 24h observation gate. Requirements:

- `RAILWAY_TOKEN` for the workspace that owns the demo service (discovery is by
  the `demo.holon.run` custom domain, so no project IDs are hardcoded).
- `DEMO_CONTROL_TOKEN` and `DEMO_AGENT_ID` for the round-trip probe: the
  verifier prompts that agent and waits for a brief containing the probe.

`upgrade` pins the service's source image to the published reference and
redeploys; it never builds or pushes a derived image. The GitHub release tag
keeps its `v` prefix, the GHCR image tag does not. Record the deployment's
`meta.imageDigest` and require it to match the digest published for that tag;
which digest that is depends on how the image is referenced.

Which digest the deployment reports depends on how the image is referenced. A
digest reference (`ghcr.io/holon-run/holon@sha256:...`) reports the
`linux/amd64` manifest digest: the publish job's `docker buildx imagetools
create` re-tag produces a fresh index digest, so compare the platform
manifest, not the index. A tag reference
(`ghcr.io/holon-run/holon:0.64.0-beta.20261214`) reports the image index
digest, so compare it with the published index digest. In the tag-reference
case, also confirm that the published index's `linux/amd64` child manifest
equals the published `linux/amd64` manifest digest. Compare the reported
value literally in both cases: any other value fails the upgrade verification,
because a rebuilt or derived image produces a digest that matches no published
tag.

```bash
scripts/demo-trial.sh discover            # project/environment/service for demo.holon.run
scripts/demo-trial.sh upgrade --image ghcr.io/holon-run/holon:0.62.0-beta.20261124
scripts/demo-trial.sh verify --expect-version 0.62.0-beta.20261124
scripts/demo-trial.sh run --image ghcr.io/holon-run/holon:0.62.0-beta.20261124 \
  --expect-version 0.62.0-beta.20261124
```

`verify` fails loudly on an unhealthy control status, a different
`product_version`, or no agent reply inside the probe budget. The demo is the
upgrade-verification target, not the promotion gate; the 24h observation gate
runs on the live holon node.

## Live holon node 24h observation gate

The 24h observation gate runs on the live holon node `holon-ops` operates (a
tailnet `holon.service` node that carries real agent/work traffic), not on the
demo. After each beta publish, `holon-ops` upgrades the node to the published
beta through its controlled upgrade path. The upgrade restarts the daemon and
interrupts in-flight turns/tasks; timing and protection are ops' call.

The observation window is the 24h starting at the upgraded daemon's
`control/runtime/status` `started_at`. At the gate the release orchestrator
verifies:

- `product_version` equals the candidate beta's full label including the
  commit short SHA (for example `0.65.0-beta.20261227 (15fcc5e1a53b)`);
- `started_at` and `pid` (matched against systemd `MainPID`) are unchanged,
  with `NRestarts=0` and `healthy=true`;
- the window carried real agent/work activity and no release-blocking failure;
- no open `priority:critical` issue and the stable slot is free.

PASS → `holon-ops` cross-confirms and promotes `last_good` to that beta, and
stable promotion proceeds. FAIL → the beta dies; the next train restarts from
the new `main`.

## Machine setup

Owner machines run `scripts/channel-upgrade.sh` from a scheduler. Install it
anywhere (for example `/usr/local/bin` or `~/bin`); it needs `bash`, `curl`,
`jq`, and (optionally, for heartbeat reporting) an authenticated `gh`.

### Linux (stable channel): systemd user units

`~/.config/systemd/user/holon-upgrade.service`:

```ini
[Unit]
Description=Holon stable channel upgrader

[Service]
Type=oneshot
Environment=HOLON_CHANNEL=stable
Environment=HOLON_HEARTBEAT_ISSUE=<heartbeat issue number>
ExecStart=%h/bin/channel-upgrade.sh
```

`~/.config/systemd/user/holon-upgrade.timer`:

```ini
[Unit]
Description=Check the Holon stable channel every 2 hours

[Timer]
OnCalendar=*-*-* 09/2:30:00
Persistent=true

[Install]
WantedBy=timers.target
```

Restart handling defaults to `systemctl --user restart holon.service`; the
daemon must be a systemd user unit for the default health check to work.

### macOS (optional beta channel): launchd

Not part of the release gate: the Mac may be powered off, so it must never be
the canary. Use it only as an extra beta-channel observer.

`~/Library/LaunchAgents/run.holon.channel-upgrade.plist`:

```xml
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>Label</key><string>run.holon.channel-upgrade</string>
  <key>ProgramArguments</key>
  <array><string>/bin/bash</string><string>%/path/to/channel-upgrade.sh</string></array>
  <key>EnvironmentVariables</key>
  <dict>
    <key>HOLON_CHANNEL</key><string>beta</string>
    <key>HOLON_RESTART_CMD</key><string>&lt;command that restarts the Mac daemon&gt;</string>
    <key>HOLON_HEARTBEAT_ISSUE</key><string>&lt;heartbeat issue number&gt;</string>
    <key>PATH</key><string>/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin</string>
  </dict>
  <key>StartCalendarInterval</key>
  <array>
    <dict><key>Hour</key><integer>13</integer><key>Minute</key><integer>30</integer></dict>
    <dict><key>Hour</key><integer>15</integer><key>Minute</key><integer>30</integer></dict>
    <dict><key>Hour</key><integer>17</integer><key>Minute</key><integer>30</integer></dict>
  </array>
  <key>StandardOutPath</key><string>/tmp/holon-channel-upgrade.log</string>
  <key>StandardErrorPath</key><string>/tmp/holon-channel-upgrade.log</string>
</dict></plist>
```

macOS has no safe default daemon restart: set `HOLON_RESTART_CMD` to the
`launchctl kickstart -k gui/$(id -u)/<service-label>` line (or whatever
restarts the Mac daemon). The previous binary is always kept at
`$(dirname holon)/holon.prev` for manual rollback.

## Failure handling

- Attestation red or LLM quota exhausted → no beta is tagged that day; the
  train reports to the heartbeat issue and the stable channel is untouched.
- Real-library or startup-only smoke failure (including a schema version that
  differs from the recorded baseline) → the marker stays `[smoke: pending]`,
  beta machines never upgrade, and the failure needs a fix before any
  promotion.
- Demo upgrade verification failed, or the demo is unhealthy / cannot complete
  the agent round-trip → the beta is not promoted; owner machines stay on the
  last verified stable.
- Live holon node observation gate failed (identity mismatch, unexpected
  restart, or a release-blocking failure during the 24h window) → no stable
  promotion; owner machines stay on the last verified stable.
- Beta binaries may contain forward schema migrations: a node that took a
  migration cannot simply downgrade. Rollback for beta machines means
  restoring the pre-upgrade backup, not swapping the binary back.
