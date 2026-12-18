# Local Operator Troubleshooting

This document defines the recommended local troubleshooting workflow for
`Holon`.

The goal is to give operators one repeatable path instead of guessing between
`run`, `serve`, `daemon`, `agent status`, and `tui`.

## First Principle

Pick the troubleshooting entry point based on the runtime shape you are using:

- use `holon run` when you want a one-shot reproduction or a single coding /
  analysis turn
- use `holon daemon status` first when you are troubleshooting a long-lived
  local runtime
- use `holon daemon logs` second when `daemon status` or a lifecycle command
  already indicates failure
- use `holon tui` after the runtime is confirmed healthy and you want to watch
  or drive live agent state
- use `holon serve` directly only when you intentionally want the runtime in
  the foreground, such as local development or debugging startup behavior

## Recommended Order Of Inspection

For a long-lived local runtime, inspect in this order:

1. `holon daemon status`
2. `holon daemon logs`
3. `holon agent status`, `holon tail`, or `holon transcript`
4. `holon tui`
5. `holon daemon restart` or a foreground `holon serve`

This order is deliberate:

- `daemon status` is the cheapest health check
- `daemon logs` is the explicit follow-up for lifecycle or local runtime
  failures
- agent-scoped state comes after runtime health is known
- `tui` is for live observation and interaction, not the first place to debug
  whether the daemon is even healthy

## Machine-Readable Daemon Output

`holon daemon` has one machine interface for every subcommand:

```bash
holon daemon --json status
holon daemon --json logs --tail 40
holon daemon --json start --listen 127.0.0.1:7878
```

`--json` is a `daemon`-level flag, so it also works after the subcommand
(`holon daemon status --json`). JSON mode writes exactly one object to stdout
and nothing else:

```json
{
  "schema_version": 1,
  "command": "daemon.status",
  "status": "blocked",
  "data": null,
  "error": {
    "kind": "daemon_unavailable",
    "code": "daemon_not_running",
    "message": "the daemon should be running but is not; start it with `holon daemon start`",
    "retryable": true
  }
}
```

Contract rules:

- `command` is the normalized dot path (`daemon.start`, `daemon.logs`, ...).
- `status` is `ok`, `failed`, or `blocked`; success sets `data` and leaves
  `error` null, while failures set `data` null and fill `error`.
- `error.code` is a stable snake_case code. `error.message` is bounded and
  redacted; it never carries raw anyhow chains, SQL, secrets, control tokens,
  or callback URL credentials.
- Relevant filesystem paths appear only in fields that exist for that purpose,
  never in `error.message`.
- Human output is the default. It is bounded, starts with
  `status: ok|failed|blocked`, and ends with one next action on failure. Human
  wording is not a machine contract.

Both modes share one exit-code mapping:

| Exit | Meaning |
| --- | --- |
| `0` | `status: ok` |
| `1` | usage/parse error or unexpected internal error |
| `20` | expected domain failure |
| `21` | blocked or retryable daemon/precondition state (`daemon_unavailable`, `daemon_running`, `daemon_lease_held`, stale or unresponsive runtimes) |
| `22` | `daemon validate-startup` read-only mode reporting `migration_required` |

`daemon status` therefore exits `21` when a runtime was supposed to be running
but is not reachable; an explicitly stopped daemon stays a successful `0`.
There is no compatibility layer for the previous unwrapped daemon JSON output:
scripts that parsed it must switch to `--json` and read `data`.

`holon daemon validate-startup` (tracked separately) uses the same envelope:
its phases, database/agent/quarantine summaries, warnings, and failures stay
its `data` payload, and its approved failure codes and `20/21/22` meanings are
preserved.

## One-Shot Reproduction

Use `holon run` when you need a fresh, bounded reproduction:

```bash
cargo run -- run "analyze this workspace" --json
cargo run -- run "reproduce the failure" --workspace-root /path/to/repo --json
```

Use it when:

- the failure does not require a long-lived agent
- you want structured output for one run
- you want per-run token usage and provider diagnostics without attaching to an
  existing daemon-managed agent

`holon run --json` is the recommended first step for:

- prompt-level reproduction
- provider failure reproduction
- verifying whether a problem is tied to one agent's persisted state or to the
  model / workspace / tool path itself

When provider diagnostics are available, inspect:

- `token_usage`
- `provider_attempt_timeline`
- `holon debug latency --agent <id> --limit 10`
- the final error summary

These surfaces tell you:

- whether the provider retried
- whether it failed fast on a contract or auth error
- whether fallback advanced to another configured provider
- whether time was spent waiting in queue, building context, waiting on the
  provider, executing tools, or finishing turn cleanup

## Long-Lived Runtime Health

Start with:

```bash
cargo run -- daemon status
```

Use `daemon status` to answer:

- is there a healthy runtime for this `HOLON_HOME`
- is it `idle`, `waiting`, or `processing`
- how many public agents and tasks are active
- is there a recent daemon-persisted startup, shutdown, or runtime-turn failure
  summary

`daemon status` never opens the runtime database or scans agent directories, so
lock contention on `state/runtime.sqlite` cannot stall it. Its `last_failure`
field covers only failures the daemon persisted locally (`failure_diagnostics`
reports `persisted_daemon_only` scope and availability); it is not a guarantee
that no public agent failed. Use `daemon logs` or `agent status` for full
failure diagnostics.

A retained summary can predate the running daemon: an external supervisor
restart keeps `last_failure.json`, while an explicit `daemon start` or
`daemon stop` clears it. Check `last_failure_from_previous_run` (the human
output appends `(previous run)`) before treating the failure as the current
daemon's state; only a `false` value describes the process answering now.

Interpretation:

- `idle`: the runtime is healthy and has no visible active or waiting work
- `waiting`: the runtime is healthy but visible work is blocked on a future
  event or task result
- `processing`: at least one public agent is actively running

If `daemon status` already reports a failure summary, go to `daemon logs`
before opening TUI.

## Logs And Failure Details

Use:

```bash
cargo run -- daemon logs
```

`daemon logs` is the stable local inspection surface for:

- the source of daemon logs and, when available, a bounded tail of `run/daemon.log`
- recent startup failure summary
- recent shutdown failure summary
- persisted runtime metadata and last-failure paths

The log source is also available as `log_source` in JSON output:

| Source | Meaning |
| --- | --- |
| `managed` | The current daemon uses the canonical log sink. |
| `unmanaged` | The current daemon inherits stdout/stderr. Read output from the launcher (for example, `docker logs` or `journalctl`), not `run/daemon.log`. |
| `stale` | The current daemon uses the canonical sink, but the canonical log predates it. The old tail is not shown. |
| `unknown` | The current log source or daemon state could not be verified. No tail is shown. |
| `history` | No daemon was running at inspection time. Any canonical tail and log health shown are historical. |

Use it when:

- `daemon start` or `daemon stop` fails
- `daemon status` reports a recent failure
- you need to inspect daemon-local failure details without guessing filesystem
  paths

## Agent State And Live Observation

Once the runtime is healthy, inspect agent state:

```bash
cargo run -- status
cargo run -- tail --limit 20
cargo run -- transcript --limit 50
```

Use these surfaces to answer:

- which agent is paused, waiting, failed, or completed
- what the last user-facing `brief` was
- what the raw transcript shows for the most recent provider turns
- whether token usage and provider-attempt diagnostics were preserved

Then use:

```bash
cargo run -- tui
```

Use `tui` when:

- you want to watch live state after confirming the runtime is up
- you want to interact with the running agent directly
- you want a chat-first operator surface with transcript / task overlays

Do not use TUI as the first health probe for a suspected daemon lifecycle
failure. Check `daemon status` first.

## When To Use `serve`

Use `holon serve` directly when:

- you are developing the runtime locally
- you want foreground logs immediately in one terminal
- you are debugging startup or control-surface behavior without the daemon
  wrapper

Do not treat `serve` as a different product mode. It is the same long-lived
runtime that `daemon` manages in the background.

For LAN or tailnet access, prefer `--token-file` over putting a token directly
on the command line:

```bash
holon serve --access lan --host 192.168.1.10 --port 7878 --token-file ~/.config/holon/remote.token
holon daemon start --access lan --host 192.168.1.10 --port 7878 --token-file ~/.config/holon/remote.token
holon daemon restart --access lan --host 192.168.1.10 --port 7878 --token-file ~/.config/holon/remote.token
```

`daemon restart` is an explicit stop/start cycle. It accepts the same access
options as `daemon start`; if no options are supplied, it restarts with the
configured local defaults.

## Safe Local Recovery

If the local runtime state seems stale:

1. run `holon daemon status`
2. inspect `holon daemon logs` if a failure is reported
3. try `holon daemon stop`
4. then `holon daemon start`
5. use `holon daemon restart` when you explicitly want a stop/start cycle

Current recovery contract:

- stale local runtime files under `<holon_home>/run/` are recoverable
- `daemon start` cleans stale local state when it is safe to do so
- stale daemon pid files that point to already-exited processes are also
  recoverable; `daemon restart` should clean and continue instead of failing on
  missing-process `kill`
- occupied socket paths owned by unrelated processes fail closed
- `daemon stop` prefers graceful runtime shutdown before fallback cleanup

If you need to debug startup itself, run `holon serve` in the foreground
instead of repeatedly guessing from background behavior alone.

## ACP Harness Agents (`agy acp`)

An agent whose execution driver is `acp` does not run Holon's model loop. A
separate `agy acp` process owns the model turn, its tools, and its context.
Holon supervises the process, decides permission requests, and projects the
observable updates into its ledger.

### Installation and login

1. Check the binary: `agy --version`.
2. Log in once on the host: `agy acp --login`.
3. Without a terminal login, provide an explicit allowlisted credential:
   - Gemini API: `GEMINI_API_KEY` or `GOOGLE_API_KEY`
   - Vertex / Enterprise ADC: `GOOGLE_APPLICATION_CREDENTIALS`,
     `GOOGLE_CLOUD_PROJECT`, `GOOGLE_CLOUD_LOCATION`, and `AGY_ADC_AUTH`

Never copy or scrape `agy` private session files. Holon passes only allowlisted
environment variables to the harness process.

`agy acp` does not activate an API key from the environment on its own: the
client has to call ACP `authenticate` first. When `session/new`,
`session/resume`, or `session/load` is rejected with `-32000`, Holon sends
`authenticate` once for the first advertised method that a non-empty
credential in the harness environment satisfies (`gemini-api-key` for either
API key variable, `agent-platform` for the ADC variables), then repeats the
request once. If the harness still rejects the session, the turn settles as
`auth_error` naming the method that was tried; log in or fix the credential
instead of retrying in a loop.

### Manual real-model smoke test

The nightly schedule that used to run this probe is disabled (issue #5555),
so run it by hand when upgrading `agy` or changing ACP code. Run this from a
clean Holon checkout on a host with `agy` on `PATH`, existing Antigravity
authentication or `GEMINI_API_KEY` / `GOOGLE_API_KEY` in the environment,
network access, and model quota. The probe uses the built-in Antigravity
profile and may consume quota. It skips by default without starting `agy` or
checking its login:

```sh
HOLON_ACP_REAL_AGY=1 cargo test --locked \
  --manifest-path crates/holon-runtime/Cargo.toml --lib \
  runtime::acp::real_agy_smoke::real_agy_acp_smoke -- --exact --nocapture
```

The test allows at most two model turns and five minutes from test start
(excluding compilation), including cleanup, with no automatic retry. It
checks the exact bytes of a file in a temporary workspace, retires the first
peer, verifies that it has exited, then requires a successful ACP
`session/resume` response from the new peer and recall of a marker that is
absent from the second prompt. `session/load`, a new session, and a correct
model reply without a successful `session/resume` do not pass.

The probe records both peers on the temporary Holon host because Holon may
replace the agent runtime between turns. It checks the text sent in the
second ACP `session/prompt`, not just the input to Holon: a recovery handoff
that includes the marker would invalidate the recall check.

Use the printed verdict: `PASS` means both turns and cleanup passed;
`SKIPPED` means not enabled; `BLOCKED` means an environmental prerequisite
was positively identified (for example, missing `agy` or explicit
authentication rejection); `FAIL` includes protocol or assertion failures
and errors without established environmental cause. `BLOCKED` and `FAIL`
both exit unsuccessfully. The first turn's `RunOnceResponse.changed_files`
is recorded for comparison only: real ACP writes are not included in that
projection. The file criterion is the on-disk bytes, not tool updates or the
projection. `handshakes` gives the protocol and capabilities per observed peer.
`second_turn_session_paths` records the runtime's selected branches and
observed outcomes; an empty list means no path was observed, not that no
request was sent. Share only the sanitized evidence line, not raw logs or
session identifiers.

### Error codes

- `-32000` authentication required: the peer has no usable credential. Log in
  with `agy acp --login` or configure the environment variables above. Holon
  settles the turn as a structured runtime error; it does not retry in a loop
  and does not fall back to another model.
- `-32002` session not found: the persisted ACP session no longer exists. Holon
  rebuilds the session with `session/new` and records an
  `acp_session_rotated` audit event with reason `resume_session_not_found` or
  `load_session_not_found`. Session-scoped `allow_always` grants are dropped
  with the old session.

### Permission modes

The default `unattended` mode never waits for a human. Requests that stay
inside the bound execution root are allowed once; anything outside the root, a
read-only workspace write, or a disallowed process execution is rejected with
recorded evidence.

`interactive` mode surfaces requests through the control plane and waits up to
`acp.interaction_timeout_ms` (default 120000). Configure it per harness profile:

```json
{
  "acp": {
    "interaction_timeout_ms": 120000,
    "profiles": {
      "antigravity": { "permission_mode": "interactive" }
    }
  }
}
```

List pending requests and answer them:

```sh
curl -H "Authorization: Bearer $HOLON_CONTROL_TOKEN" \
  "$HOLON_BASE_URL/api/control/agents/<agent_id>/acp-interactions"
curl -H "Authorization: Bearer $HOLON_CONTROL_TOKEN" \
  -H 'content-type: application/json' \
  -d '{"decision":"allow_once"}' \
  "$HOLON_BASE_URL/api/control/agents/<agent_id>/acp-interactions/<interaction_id>"
curl -H "Authorization: Bearer $HOLON_CONTROL_TOKEN" \
  -H 'content-type: application/json' \
  -d '{"action":"accept","content":{"answer":"yes"}}' \
  "$HOLON_BASE_URL/api/control/agents/<agent_id>/acp-interactions/<interaction_id>"
```

All routes require `Authorization: Bearer <control-token>`. Permission
decisions are `allow_once`, `allow_always`, `reject_once`, and `reject_always`.
Elicitation actions are `accept` (with optional `content`), `decline`, and
`cancel`.

`allow_always` is scoped to the current ACP session and workspace trust domain
(the bound execution root plus attached directories), and to the same tool kind
and path set. It is re-checked against policy on every request and is dropped
when the session is rebuilt, rotated, or the agent is deleted. It is never a
global or cross-agent approval. A timeout, cancelled interaction, or closed
channel falls back to rejection instead of hanging the turn.

`reject_always` is not remembered session-wide: it rejects only the current
request, so the same tool call asks again next time. Only `allow_always`
carries a session grant.

Interactive mode is deliberately stricter than unattended: even a request that
stays inside the bound execution root waits for an operator and is rejected if
the interaction times out. In unattended mode the same in-root request is
allowed once immediately.

A pending interaction leaves the list as soon as it settles. Answering an id
that already timed out, was cancelled, or was answered returns `409` with a
`settled_reason` (`timed_out`, `cancelled`, or `resolved`); an id that never
existed returns `404`. A late answer never grants authority after the fallback.

### Observability

The event stream carries one audit event per observable ACP family:

- `acp_plan_updated`: the harness plan snapshot.
- `acp_subagents_updated`: a read-only patch for a harness-internal child
  session. It is display evidence only and never enters Holon's supervision
  tree.
- `acp_usage_updated`: session context-window occupancy (`used` / `size`) and
  optional cumulative cost. It is not a per-turn token delta.
- `acp_interaction_requested` / `acp_interaction_resolved`: the operator
  approval lifecycle.

Plan, subagent, and usage events are emitted once per turn when the turn
settles. Within a long turn they are buffered, so treat them as turn-level
snapshots rather than a live stream.

### Agent temporary directories (`<agent_home>/tmp` and `TMPDIR`)

`ExecCommand` (including PTY), `ExecCommandBatch`, and ACP harness subprocesses
automatically default to `<agent_home>/tmp` (`TMPDIR` on Unix; `TMPDIR`, `TMP`,
and `TEMP` on Windows) rather than the host system `/tmp`.

- **Pre-launch failure (`agent_temp_dir_unavailable` or ACP temp directory error):**
  Before launching a command or harness process that uses the default temp
  directory, Holon verifies `<agent_home>/tmp` is a real private directory
  (`0700` on Unix) and rejects symlinks, Windows reparse points, and
  non-directories without falling back to `/tmp`. Inspect `ls -ld <agent_home>/tmp`
  (or Windows reparse attributes), fix ownership/permissions or replace a
  misplaced file/link with a real private directory, and retry.
- **Unix Domain Socket path length errors (`SUN_LEN` 104/108 bytes):**
  Holon injects valid long `<agent_home>/tmp` paths verbatim without warnings or
  automatic fallback. If a tool (`ssh-agent`, test IPC sockets, browser helpers)
  fails to bind a socket under `$TMPDIR`, override `TMPDIR` explicitly to a
  short private directory you manage (Holon will not create, chmod, or clean
  explicitly configured external directories):

  ```sh
  # Single shell command override
  mkdir -m 0700 -p /tmp/holon-short
  TMPDIR=/tmp/holon-short <command>
  ```

  ```json
  {
    "runtime": {
      "acp": {
        "profiles": {
          "antigravity": {
            "env": {
              "TMPDIR": "/tmp/holon-short"
            }
          }
        }
      }
    }
  }
  ```

- **Disk growth on long-lived agents:**
  Temporary agents remove `<agent_home>/tmp` when deleted, and deletion archives
  exclude `tmp/`. Long-lived agents, however, can accumulate leaked temporary
  files from external ACP harnesses or test commands under `<agent_home>/tmp`
  until periodic lifecycle cleanup (`#2838`) is available. Inspect per-agent
  usage with `du -sh "$HOLON_HOME"/agents/*/tmp` and clean stale files only
  after confirming no active command or ACP turn is using them.

## Recommended Quick Paths

If one prompt failed:

1. run `holon run --json`
2. inspect `token_usage` and `provider_attempt_timeline`
3. run `holon debug latency --agent <id> --limit 3` for recent long-lived
   agent turn timing

If the long-lived runtime seems unhealthy:

1. run `holon daemon status`
2. run `holon daemon logs`

If the runtime is healthy but work seems stuck:

1. run `holon agent status`
2. run `holon transcript --limit 50`
3. open `holon tui`

If local lifecycle state looks stale:

1. run `holon daemon stop`
2. run `holon daemon start`
3. if needed, run foreground `holon serve`

## Explicit Safe Cleanup & Case-by-Case Disposal Guide (#5526)

Explicit safe cleanup is decoupled from supervision: both the supervising parent
and an independent cleanup agent (or authenticated operator CLI/HTTP caller)
apply the exact same runtime target judgment without transferring supervision,
impersonating the parent, editing SQLite, or falling back to destructive delete.

> **Production Safety Boundary**: Never run cleanup against production
> historical identities (such as the nine retained historical `incarnation=1`
> subagent identities documented in #5526) without explicit operator
> authorization, and never hand-edit SQLite.

### Per-Target `(agent_id, incarnation)` Verification & Disposal Workflow

For each handed-off `(agent_id, incarnation)` pair, process one target at a time:

1. **Verify current identity & incarnation (read-only, does not wake the target)**:
   - Agent tool: `GetAgent(agent_id="<AGENT_ID>")` (check `identity.incarnation`, `identity.status`, `agent.status`, `active_task_count`, `agent.pending`).
   - CLI / HTTP: `holon agent status <AGENT_ID> --json` (or `GET /api/control/agents/<AGENT_ID>/detail`).
   - Confirm the observed `identity.incarnation` equals the handed-off `incarnation`. If they differ, stop and report stale incarnation—do not guess or substitute another incarnation.
2. **Run read-only safe cleanup preflight (no writes, no fence, no wake)**:
   - Agent tool: `DeleteAgent(agent_id="<AGENT_ID>", incarnation=<N>, dry_run=true)`
   - CLI: `holon agent delete <AGENT_ID> --expected-incarnation <N> --dry-run --json`
   - HTTP: `GET /api/control/agents/<AGENT_ID>/cleanup-preflight?expected_incarnation=<N>`
3. **Act strictly according to `preflight.verdict`**:
   - **`eligible` (`safe_to_submit=true`)**:
     Submit explicit safe cleanup using the exact `(agent_id, incarnation)`:
     - Agent tool: `DeleteAgent(agent_id="<AGENT_ID>", incarnation=<N>)`
     - CLI: `holon agent delete <AGENT_ID> --expected-incarnation <N> --yes --json`
     - HTTP: `DELETE /api/control/agents/<AGENT_ID>` with `{"expected_incarnation": <N>}`
     Record the returned `deletion_id` (replaying the same request is idempotent and returns the same job).
   - **`existing_job` (`safe_to_submit=true`)**:
     Do not create a new job or escalate to destructive deletion. Follow the
     existing job (`preflight.existing_job.deletion_id`, `status`, `phase`) via
     `holon agent status <AGENT_ID> --json` or
     `GET /api/control/agents/<AGENT_ID>/delete-status`. If `status=needs_attention`,
     triage via `holon agent deletions --status needs_attention --json` and the
     explicit `--resolve` workflow; never confuse unrelated `needs_attention`
     jobs with rejected cleanup admissions.
   - **`blocked` (`safe_to_submit=false`)**:
     Retain the target. Inspect `preflight.blocker` (e.g. `runtime_execution_or_wake`,
     `active_task`, `inbound_invocation`, `queued_or_claimed_input`,
     `accepted_delivery`, `wait`, `pending_result_settlement`, `open_execution`,
     `descendant_responsibility`, `protected_artifact`, `unknown_runtime_state`,
     `unregistered_home_artifact`, `protected_home_deliverables`). Wait for live
     work to settle or preserve user deliverables before re-running preflight;
     never force-stop valid work or delete user files blindly.
   - **`insufficient_evidence` (`safe_to_submit=false`)**:
     Retain the target and record `preflight.missing_evidence` (e.g.
     `delegated_task_missing`, `conflicting_child_task_binding`,
     `ambiguous_delegated_task_attribution`, `delegated_task_interrupted_unsettled`,
     `initial_input_evidence_unconfirmed:*`, `initial_input_not_proven_uncommitted`).
     Inspect the parent's `TaskStatus` and `initial_input_delivery` evidence.
     Never treat `unknown` as `not_committed`, never infer disposability from
     zero turns / idle / ended task / `blocker=null`, never fabricate relations,
     and never fall back to destructive deletion.
   - **`not_applicable` (`safe_to_submit=false`)**:
     Retain the target (public, independent, persistent, default, self, or
     missing identity). Do not retry safe cleanup or substitute destructive
     deletion without explicit operator approval.
   - **`stale_incarnation` (`safe_to_submit=false`)**:
     Stop for this `(agent_id, incarnation)` entry. Do not retry the stale
     incarnation; re-verify the current manifest before taking any action.
4. **Post-submission verification (for `eligible` / `existing_job` targets)**:
   - Re-check `holon agent status <AGENT_ID> --json` or `GET /api/control/agents/<AGENT_ID>/delete-status` until `job.status == "completed"` and `identity.status == "deleted"`.
   - Confirm `holon agent deletions --status needs_attention --json` and `holon daemon status --json` (`needs_attention_deletion_count`) did not gain unexpected unrelated failures.
   - Confirm no unrelated agents or deletion jobs were modified.
