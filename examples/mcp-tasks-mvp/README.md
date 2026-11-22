# MCP Tasks protocol MVP

An isolated, executable **protocol gate and opt-in runtime vertical slice**,
not an installed Holon extension.
It proves that an official MCP client can run a local stdio server, discover
tools, start a durable fake-CI observation, and retrieve or cancel it after
process failure. The runtime suite connects this fixture to Holon's existing
`WaitFor` through an ordinary managed command task, without adding an MCP host.

## Run

Requires Rust 1.88+ and Cargo. From the repository root:

```sh
make mcp-tasks-mvp
```

The first build downloads ordinary Cargo dependencies. Tests run entirely
locally: no model, GitHub account, network service, token, AgentInbox, UXC,
webhook, or running Holon daemon is needed. Each test creates a temporary
database and a fake CI file, launches the checked-in fixture binary with a
cleared environment, and removes its files and child processes afterwards.

Equivalent commands:

```sh
cargo fmt --manifest-path examples/mcp-tasks-mvp/Cargo.toml -- --check
RUSTFLAGS="-D warnings" cargo test --manifest-path examples/mcp-tasks-mvp/Cargo.toml --locked
RUSTFLAGS="-D warnings" cargo check --manifest-path examples/mcp-tasks-mvp/Cargo.toml --locked --all-targets
```

## Holon WaitFor vertical slice

From the repository root:

```sh
make mcp-tasks-wait-mvp
```

This first runs the protocol suite, builds both fixture binaries, then runs
[`tests/mcp_tasks_wait_bridge.rs`](../../tests/mcp_tasks_wait_bridge.rs) against
a real `RuntimeHost`. The four tests are ignored by ordinary `cargo test`
because they require the independently built package; the Make target supplies
`HOLON_MCP_TASKS_MVP_BIN_DIR` and explicitly enables them. Tests use a scripted
provider, not a live model, and need no daemon or external services.

```text
scripted provider -> ExecCommand -> holon-mcp-ci-watch -> real MCP stdio fixture
                  <- Holon command task ID                 |
                  -> WaitFor(task_result, Holon ID)          -> fake CI file
                     [durable wait; no model polling]
                  <- canonical command task_result with MCP terminal evidence
                  -> original WorkItem continuation in a new turn
```

`holon-mcp-ci-watch` takes four arguments:
`<server-binary> <database-path> <snapshot-path> <watch-args-json>`.
It negotiates the pinned protocol, calls `ci.watch`, and polls `tasks/get` in
the command process. It writes one JSON terminal report to stdout, including
`mcp_task_id` and the detailed task/result. Diagnostics use stderr. Only a
matching completed CI run with conclusion `success` and clean subprocess
shutdown exits zero. CI failure still **completes the MCP observation**, but
the command exits nonzero and Holon records it as failed.

RPCs have a one-second limit; the overall observation budget is
`timeout_ms + 1 second`, with up to 1.5 additional seconds for bounded cleanup.
The observer clears the fixture environment, closes the connection, and waits
for or force-terminates its child before exiting. This is not sandboxing.

The runtime suite does not release fake CI until the wait is committed:

| Case | Executable assertions |
| --- | --- |
| CI succeeds | Owned Holon task; one canonical result satisfies the original durable wait; the original WorkItem resumes in a new turn |
| CI fails | Holon task is failed, while the MCP payload is completed with CI conclusion `failure`; the resumed provider receives that evidence |
| Command is cancelled | Original wait receives cancellation once; writing late fake-CI success does not change the cancelled task or invoke the model again |
| Another CI task finishes first | Its result is processed without satisfying the target wait or invoking the waiting model |

Success and failure also validate the full CI resource identity and actual
MCP result payload, not just the command exit code. The model has exactly two
calls before completion and two afterwards (completion tool and final report).
Test-side state inspection and command-side MCP polling are not model polling.

**Recovery boundary:** the protocol suite recreates its own client/server and
proves fixture DB recovery. The runtime suite does **not** restart Holon,
reconnect a broken observer, recover a lost `ci.watch` reply, inject duplicate
task results, or replace a waiting WorkItem. Those are not established by the
four passing tests. Killing the command is not an MCP `tasks/cancel` RPC and
does not cancel remote CI; late-success coverage is a local file update after
command cancellation, not delivery of a delayed remote callback.

## What actually runs

```text
test host                 real child process                test-controlled file
official rmcp client <---- MCP over stdin/stdout ----> fake CI MCP server ----> ci.json
                                                     |
                                                     +--> tasks.sqlite
```

- Official Rust SDK: **`rmcp = 3.7.0`**, pinned exactly; transitive versions
  are recorded in this directory's `Cargo.lock`.
- MCP: **`2026-07-28`**, explicitly selected with `ClientLifecycleMode::Discover`.
  There is no silent fallback to a legacy `initialize` handshake.
- Tasks extension: **`io.modelcontextprotocol/tasks` (SEP-2663)**.
  `ci.watch` returns the standard `CreateTaskResult`; `tasks/get` returns the
  detailed status **and terminal result/error**; `tasks/cancel` requests cancellation.
  This revision does not use an invented RPC or the old `tasks/result` flow.
- `ci.get` is an ordinary synchronous tool; clients without Tasks can use it.
  They receive an explicit error if they try `ci.watch`.
- `ci.watch` observes exactly
  `repository/run_id/run_attempt/head_sha`, never a moving branch or rerun.
  Its ordinary tool arguments add an application idempotency key and bounded
  observation timeout; these are not MCP protocol extensions.
- Observation happens in a server-side Tokio task. The test host polls using
  the server's suggested interval, with a fixed test deadline. No model polls.

## Failure cases covered

See [`tests/stdio.rs`](tests/stdio.rs) for executable assertions:

| Case | Expected result |
| --- | --- |
| Discovery, tool list, synchronous query, asynchronous completion | SDK typed responses over real pipes |
| CI is already finished, including CI failure | MCP task completes; CI conclusion remains explicit |
| Repeated key / conflicting reuse of key | Same task ID / explicit rejection |
| Server exits **after DB commit, before creation response** | Retry same key after restart recovers the sole persisted task |
| Host session and plugin process are recreated | Existing task and terminal result survive |
| One of two simultaneous observations is cancelled | Only that task is cancelled; late success cannot overwrite it |
| Fake CI changes attempt/version | Failed observation, never success for the wrong run |
| Observation deadline passes during plugin downtime | Failed task after restart, not a renewed timeout |
| Missing Tasks support, invalid arguments, missing tool/task | Explicit error; ordinary query remains usable |

## Storage and lifecycle boundaries

The official SDK owns framing, discovery, capability metadata and all MCP
message types. The fixture implements a small SQLite-backed task repository
because the SDK's supplied `TaskManager` is in-memory; SDK protocol support
alone does not provide disk recovery.

A task record is committed **before** returning a handle or starting the
observer. Startup resumes nonterminal records. Terminal writes and cancellation
are serialized in a transaction; the first terminal write wins. The observation
deadline is persisted as an absolute time and includes downtime.

`ttl_ms` is `null`: this experiment retains records until its temporary DB is
removed. `timeout_ms` bounds observation, not result retention. There is no
production retention/acknowledgement/GC policy here. One server owns each DB;
multi-process ownership, quotas, production storage migration and hard
isolation are deliberately out of scope. A local child process is not a sandbox.

`--crash-after-create` is a **test-only fault injection** switch. Never enable
it in a real adapter. The binary's stdout is exclusively MCP; diagnostics use
stderr. Normal EOF stops the process; tests also exercise hard process kills.

## What remains unproven

- Runtime tool registration, grants, installation/configuration and supervision.
- A first-class durable binding between extension/MCP task identity and Holon
  wait scope/generation. Here only the ordinary command task is a runtime task.
- Holon restart recovery, observer reconnect, replacement, duplicate delivery,
  and stale external evidence fences for an MCP extension host.
- Actual GitHub API behavior and UXC/AgentInbox installation/maintenance UX.
- Interoperability with a different SDK or language, and `input_required` flows.

Do not treat the fixture task DB as Holon's canonical ledger or call its task
IDs directly from the existing `WaitFor(resource=...)` interface. The vertical
slice deliberately reuses canonical command-task ownership and result admission;
it is not a second scheduler or a production extension contract.

See the [experiment design record](../../docs/rfcs/mcp-tasks-protocol-mvp.md).

## Event plugin contract probe (no MCP Task required)

The companion event experiment uses the same isolated package and official SDK,
but exposes a versioned **Holon profile over standard MCP tools**, not custom
JSON-RPC methods. It is a draft contract, not a production plugin host.

```sh
# From the repository/worktree root; no credentials or live services needed.
make mcp-events-wait-mvp
```

The target runs the isolated package tests (including earlier Tasks coverage),
builds the local fixture, then runs three opt-in RuntimeHost tests. For the
older command-task bridge regression, run `make mcp-tasks-wait-mvp` separately.

The wire tools are `holon.events.describe`, `ensure`, `status`, `read`, `ack`
and `cancel` (each with the `holon.events.` prefix). `describe` identifies
profile `holon.events/0.1`, source `fake-ci`, its schemas and replay behavior.

To run the fixture manually after building:

```sh
printf '[]\n' > /path/to/events.json
examples/mcp-tasks-mvp/target/debug/holon-mcp-events \
  /path/to/plugin.sqlite /path/to/events.json
```

The file is a JSON array of event envelopes; replace it atomically to simulate
new external events. stdout is MCP only. The wire shape and review decisions
are in the [RFC draft](../../docs/rfcs/mcp-event-plugin-contract.md).

Components:

- `src/events.rs`, `src/events/store.rs`: persisted subscriptions, event IDs,
  scoped cursors, replay, receipt acknowledgement and cancellation.
- `src/event_host.rs`: host-owned handles, durable inbox and exact matching.
  Binding checks retained events in the same local transaction as registration;
  receipt validates/deduplicates and matches atomically.
- `tests/events_stdio.rs`: real stdio conformance, reconnect and isolation.
- `tests/event_host.rs`: early arrival, cancellation, duplicate receipt,
  owner/generation fences and atomic rollback.
- `../../tests/mcp_events_wait_bridge.rs`: real stdio delivery, then a trusted
  driver emits an existing external wake for one active real RuntimeHost wait.
  It checks original WorkItem ownership and preserves success/failure data.

**Important boundary:** the driver is not a production adapter. Its check and
wake submission are not one runtime transaction. Current external `WaitFor`
does not recognize or validate these local subscription handles. The probe
does not prove production crash-safe exact reentry, hostile-plugin isolation,
or external-payload provenance. No AgentInbox/UXC adapter, installer, live
service, production tool registration or new runtime API is included.
