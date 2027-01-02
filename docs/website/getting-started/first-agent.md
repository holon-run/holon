---
title: Create your first agent
summary: Install Holon, configure a model, and get a verified result from a named agent.
order: 20
aliases:
  - /guides/quick-examples
  - /guides/quick-examples.md
---

<a id="run-your-first-holon-task"></a>

<a id="create-your-first-agent"></a>

# Create your first agent

This walkthrough ends with a named agent answering one small request. Configure
a model before sending that request, then use the same agent from the terminal
or browser.

<a id="prerequisites"></a>

## Prerequisites

You need a terminal and access to a supported model provider. For a local
provider, its model server must be reachable. You do not need a template,
project workspace, or external event integration for this first task.

<a id="step-1-install-holon"></a>

## Step 1: Install Holon

<a id="option-a-homebrew-recommended"></a>

### Option A: Homebrew (recommended)

```bash
brew tap holon-run/tap
brew install holon
```

<a id="option-b-one-command-installer"></a>

### Option B: One-command installer (`install.sh`)

```bash
curl -fsSL https://get.holon.run/install.sh | sh
```

Supports Linux amd64 and macOS (Intel and Apple Silicon); `https://github.com/holon-run/holon/releases/latest/download/install.sh` serves the same script. It downloads the latest stable archive, checks its SHA-256 checksum, and installs `holon` into `~/.local/bin` without `sudo`. Pass `--prefix <dir>` or set `HOLON_INSTALL_DIR` to change the target directory, set `HOLON_DOWNLOAD_BASE` to use a mirror, or pass `--version vX.Y.Z` to pin a release. On macOS without the Homebrew cask, an interactive run also offers to install `Holon.app` (`--yes` and `--no-app` control this prompt).

<a id="option-c-npm"></a>

### Option C: npm (`@holon-run/holon`)

Requires Node.js 18 or newer:

```bash
npm i -g @holon-run/holon
```

npm installs the matching platform binary package (`@holon-run/holon-darwin-arm64`, `@holon-run/holon-darwin-x64`, or `@holon-run/holon-linux-x64-gnu`) through `optionalDependencies` without install-time scripts or extra downloads. Linux requires glibc 2.35 or newer; musl (Alpine), Linux arm64, and Windows are not supported yet.

<a id="option-d-direct-binary-download"></a>

### Option D: Direct binary download

Download the Linux amd64, macOS amd64, or macOS arm64 binary from
[GitHub Releases](https://github.com/holon-run/holon/releases/latest), make it
executable if needed, and place it on your `PATH`. On macOS 13 or later, you
can also install `Holon-<version>.dmg` from the same release page. The menu
bar app controls the same daemon and can install its bundled CLI into
`~/.local/bin` without overwriting an existing installation.

<a id="option-e-build-from-source"></a>

### Option E: Build from source

If you are changing Holon itself, follow the
[local build workflow](../maintainers/local-runtime.md).

<a id="verify-the-install"></a>

### Verify the install

```bash
holon --help
```

If the command is missing, fix your `PATH` before continuing.

<a id="update-channels"></a>

### Update channels

Each install method updates within its own channel and does not overwrite another channel's files:

- **Homebrew and npm**: update with `brew upgrade holon` or `npm i -g @holon-run/holon@latest`.
- **`install.sh`**: re-run the installer for the latest stable release, or pass `--version vX.Y.Z` to pin a version.
- **`Holon.app` (macOS)**: updates itself via Sparkle against stable releases using the runtime bundled inside `Contents/Resources/bin/holon`. CLI updates never modify the app bundle, so the app and the CLI can report different versions while talking to the same daemon.

**Upgrading a large runtime database:** When an upgrade changes the runtime
database schema, the first start runs schema migrations and any one-time
backfill of historical input evidence (messages, turns, tool executions,
briefs, transcripts, and execution-protocol records) before the daemon serves
requests; evidence that cannot be proven is marked degraded rather than aborting
the upgrade. Each migration step commits as it finishes, so an interrupted step
rolls back and retries on the next start while completed steps stay applied. In
release testing on a 97 GB frozen snapshot starting at schema v124, migrating
through to v136 took 10 hours 25 minutes for the full migration chain and 14
hours 17 minutes from `serve` startup until the service was ready. Migration
v133 alone took 3 hours 41 minutes (about 3 hours 27 minutes for reclaim scan
and apply, and about 14 minutes for commit). Plan a maintenance window at that
scale: the daemon does not serve requests until migration finishes, and duration
varies with database size, starting schema, and disk throughput.

- **Before upgrading:** Stop the daemon and copy `$HOLON_HOME` (`~/.holon` by
  default) to a separate location. At minimum, copy the runtime database
  (`state/runtime.sqlite` by default) together with its `-wal` and `-shm`
  sidecar files. Confirm you have enough disk space for both that copy and the
  automatic pre-upgrade backup, and keep the previous binary or note how to
  reinstall it. Before modifying an existing schema, the new binary writes a
  verified backup next to the database at
  `state/runtime.sqlite.schema-upgrade.<timestamp>.bak` and keeps the 3 most
  recent backups. Because that backup sits on the same disk as the database, it
  does not replace your own copy.
- **Check and migrate:** With the daemon stopped, run
  `holon daemon validate-startup` before starting the new version. It opens the
  existing runtime database in read-only mode and checks whether the new binary
  can start, exiting with code `22` when a schema migration is required. To
  apply the upgrade during the maintenance window instead of on first start, run
  `holon daemon validate-startup --migrate` while the daemon is stopped; it
  applies pending migrations and backfills, after which you can start the
  daemon. Other offline CLI inspection commands do not implicitly migrate an
  existing schema; they fail with an upgrade hint instead.
- **Monitoring:** `holon daemon logs` records when each migration starts and
  finishes. The slow v133 migration also logs every phase as it starts
  (`reclaim`, `reclaim_identities`, `current_scan`, `current_apply`,
  `cold_scan`, `cold_apply`, `cold_check_index`, `cold_create_index`,
  `drop_view`, `drop_table`, `register`, and `commit`), naming the table,
  index, agent, or family it is working on and the time elapsed since the
  migration started. Phases that process rows log a matching
  `finished v133 phase` line with `processed_candidates` and `reclaimed_rows`,
  and the heartbeat repeats the current phase about every 30 seconds. Neither
  kind of line estimates a completion percentage or remaining time. At this
  scale, a single phase taking several hours is normal; do not interrupt it.
- **Rolling back:** Stop the daemon, restore your pre-upgrade backup, and run
  the previous binary. An older binary cannot open a database whose schema is
  newer than it supports, so replacing the binary alone is not a rollback.

<a id="step-5-configure-models"></a>
<a id="recommended-quick-setup-with-holon-onboard"></a>
<a id="7-set-up-api-credentials"></a>

<a id="step-2-configure-a-model"></a>

## Step 2: Configure a model

```bash
holon onboard
holon config doctor
```

The wizard selects a provider, configures credentials, and chooses a model.
Follow the [onboarding walkthrough](onboarding.md) if you need help with the
prompts. Resolve missing credentials or an unavailable model before proceeding;
never paste credentials into an agent conversation.

<a id="step-2-start-the-holon-runtime"></a>
<a id="option-b-daemon-mode-recommended-for-agents"></a>
<a id="4-run-as-a-background-daemon"></a>

<a id="step-3-start-the-runtime"></a>

## Step 3: Start the runtime

```bash
holon daemon start
holon daemon status
```

<a id="verify-the-daemon-is-running"></a>

### Verify the daemon is running

Check that status reports the expected running daemon. The daemon hosts agents
and their work while clients connect and disconnect.

<a id="step-4-create-an-agent"></a>
<a id="2-create-an-agent"></a>

<a id="step-4-create-a-named-agent"></a>

## Step 4: Create a named agent

Choose an unused ID; this example uses `first-helper`:

```bash
holon agent create first-helper
holon agent list
holon run --agent first-helper "Explain Rust ownership in three sentences. Do not change any files."
```

Confirm that the list contains `first-helper` and that the request produces an
answer. An agent appearing in the list proves creation, not that its model can
answer; the small request checks both. If it fails, inspect the error and run
`holon config doctor` again.

<a id="the-default-agent"></a>

### The default agent

A new runtime also provides `main`. You can use it instead of creating a named
agent. A named agent helps separate a continuing responsibility from other work;
see [Agents and guidance](../concepts/agents.md).

<a id="create-a-named-agent"></a>
<a id="list-agents"></a>
<a id="step-3-connect-with-the-tui"></a>
<a id="5-use-the-terminal-ui-tui"></a>

<a id="step-5-continue-in-a-client"></a>

## Step 5: Continue in a client

<a id="start-the-tui"></a>

### Start the TUI

```bash
holon tui
```

<a id="tui-basics"></a>

### TUI basics

Select `first-helper` before sending another request. Type `/` for the command
menu and `/help` for the current shortcuts. See [TUI reference](../reference/tui.md)
for navigation and commands.

<a id="basic-navigation"></a>
<a id="switch-agents-in-the-tui"></a>

You can also use the [Web GUI](../guides/use-web-gui.md). Confirm the selected
agent ID in either client so the follow-up goes to the same agent.

<a id="option-a-cli-mode-quick-start"></a>
<a id="1-one-shot-question"></a>

<a id="run-a-one-shot-question-instead"></a>

## Run a one-shot question instead

For a bounded request without a persistent daemon session:

```bash
holon run "Explain Rust ownership in three sentences"
```

A one-shot run may use several model/tool turns before it finishes. Do not use
it as a substitute for tracking work that must wait on CI or a later decision;
see [Run a long-lived task](../guides/run-long-lived-task.md).

<a id="stop-the-daemon"></a>

### Stop the daemon

After all work has finished, `holon daemon stop` stops the local daemon. Do not
stop it merely to close a client: other agents may still be working.

<a id="next-steps"></a>

## Next steps

Try the handoff below, or [choose another workflow](./README.md#after-your-first-agent-responds) and check its result.

### Try a handoff between two agents

Give your first agent these two sample messages:

> “Can I close the web client while a task runs?” and “If I shut down the server, will the agent keep working?” What’s the common question? Explain how the two situations differ.

[Create a second agent](../guides/create-agent.md) to write the FAQ. Paste both messages and the first agent’s notes into its conversation, then ask:

> Draft one FAQ entry. The runtime runs on the server. Closing the web client leaves it running, but shutting down the server stops it. Don’t publish anything.

Check that the answer distinguishes closing the client from stopping the host. You decide whether to use it.

For recurring work, [give each agent a dedicated role](../guides/organize-agent-skills-and-roles.md). For a one-time check, [delegate to a temporary subagent](../guides/delegate-work.md).

### Share an agent with coworkers

If several people need to work with the same agent, [set up a shared server and team login](../guides/share-with-your-team.md). You can skip this when you run multiple agents on your own.

### More setup options

<a id="use-a-template"></a>
- [Create an agent from a template](../guides/create-agent.md) covers finding
  and preparing a role template before creating another agent.

<a id="3-switch-models"></a>
<a id="manual-setup-alternative"></a>
<a id="configuration-layers"></a>
<a id="set-provider-credentials"></a>
<a id="option-a-environment-variables-quick-start"></a>
<a id="option-b-credential-store-recommended-for-persistent-config"></a>
<a id="set-the-default-model"></a>
<a id="agent-level-model-override"></a>
<a id="verify-model-configuration"></a>
<a id="8-inspect-configuration"></a>
- [Configure models](../guides/configure-models.md) covers manual credentials,
  per-agent model choices, fallback, and configuration inspection.

<a id="remote-tui-optional"></a>
- [Use the CLI from another computer](../guides/use-remote-cli.md) or
  [call Holon from another agent](../guides/call-holon-from-agents.md).
- [Connect to a remote runtime](../guides/connect-remote-runtime.md) covers
  access modes, authentication, and remote clients.

<a id="6-start-the-http-server"></a>
- [Automate over HTTP](../guides/automate-over-http.md) covers submitting and
  following work through the API.

<a id="9-run-a-multi-turn-task"></a>
<a id="10-create-an-agent-with-a-custom-workspace"></a>
- [Work with workspaces](../guides/work-with-workspaces.md) covers project
  selection and isolated changes. [Run a long-lived task](../guides/run-long-lived-task.md)
  covers goals that need durable progress and waits.

<a id="see-also"></a>

<a id="troubleshooting"></a>

## Troubleshooting

<a id="daemon-wont-start"></a>

### Daemon won't start

Check `holon daemon status` and `holon daemon logs`. Resolve the reported startup
error rather than deleting runtime state or repeatedly starting another daemon.

<a id="tui-cant-connect"></a>

### TUI can't connect

Confirm that the daemon is running on the host you intend to use. For a remote
connection, follow the remote guide above rather than assuming the local socket
can reach another machine.

<a id="model-errors"></a>

### Model errors

Run `holon config doctor`. Check the chosen model and credentials with the
model-configuration guide above. See [Troubleshooting](../guides/troubleshooting.md)
for diagnosing a request that was accepted but failed or stopped making progress.
