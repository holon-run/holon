---
title: RFC: Command Task Output Safety
date: 2026-09-15
updated: 2026-12-13
status: accepted
issue:
  - 2984
---

# RFC: Command Task Output Safety

## Summary

Command task output has three independent safety boundaries:

1. a finite combined on-disk retention limit;
2. a higher execution output quota that terminates runaway producers;
3. the existing model-visible `max_output_tokens` projection budget.

These limits must not share one value. Retention protects host storage,
execution quota limits producer behavior, and token projection limits model
context.

Free-space monitoring is a separate daemon health concern, not a fourth
command output limit. Captured stdout and stderr do not account for writes a
child makes directly to files, caches, or other mounts. A filesystem sample
does not reserve space. Polling on the output path cannot enforce a storage
quota for the child.

## Bounded artifact

Each command task freezes its effective output policy when it starts. The
default policy is:

- `8 MiB` combined retained bytes;
- `64 MiB` combined emitted-byte execution quota.

`holon-system` reads each pipe, incrementally decodes text, and retains raw
bytes for the combined artifact. When a foreground command becomes a managed
task, its pending raw buffer is transferred to the file once. Runtime keeps
the preview, counts emitted bytes, enforces the execution quota, and owns
cancellation and terminal settlement.

Before truncation, stdout and stderr chunks are appended in collection order.
After the retention limit is reached, the runtime continues draining both
pipes but keeps only a bounded head and rolling tail. At terminal settlement it
rewrites the artifact as:

```text
bounded head
explicit truncation marker with dropped_bytes
bounded tail
```

The marker is reserved inside the retention limit, so the complete artifact
never exceeds that limit. The retained artifact stores bounded raw command
bytes. Text projections decode those bytes lossily at the API boundary.

## Typed evidence

Command task status and output projections expose an optional
`output_capture` snapshot:

- `emitted_bytes`: original bytes drained from stdout and stderr;
- `decoded_bytes`: bytes in the UTF-8 lossy text used for summaries;
- `retained_bytes`: original command payload bytes retained in the bounded
  artifact, excluding the runtime truncation marker;
- `dropped_bytes`: `emitted_bytes - retained_bytes`;
- the frozen retention and execution limits;
- an explicit truncation flag;
- an optional typed failure code.

The retained HTTP task-output DTO's `output_truncated` field describes only API
preview truncation, not a model tool contract. The former model tool
`TaskOutput` and CLI `holon task output` are removed; see
[Agent output observation](agent-output-observation.md).
Capture-time loss is reported independently through
`output_capture.truncated`.

## Failure behavior

Crossing the retention limit does not terminate the command. The runtime keeps
draining output and allows the process to finish normally.

Crossing the execution quota terminates the producer and settles the task with
`output_limit_exceeded`.

The command capture path does not probe filesystem free space. A daemon
low-space warning does not reject or terminate a command or change its result.
An output open, write, seek, or flush failure settles the task with
`output_persistence_failed`, except that an actual `ENOSPC` from output
persistence is classified as `low_disk_space`. Previously recorded
`low_disk_space` outcomes and disk-waterline evidence remain readable; new
capture does not produce predictive waterline evidence.

Once an output failure occurs, the runtime stops further persistence attempts
but continues draining already-open pipes for the bounded post-exit drain
period. Process exit status and output persistence evidence remain separate.
If the artifact is unavailable, the runtime output projection falls back to the
bounded in-memory command summary. Command receipts expose confirmed file
availability or explicit unavailability with bounded fallback; readers must not
guess a path. Use `TaskStatus` for lifecycle and bounded file reads for retained
output, not the retired model/CLI output short wait. The HTTP output route and
internal capture/result services remain.

## Command output configuration

The runtime-mutable configuration keys are:

- `runtime.command_task_output_retention_bytes`;
- `runtime.command_task_output_quota_bytes`.

The effective execution quota is never lower than the retention limit.
Configuration reloads affect future command tasks only; an in-progress task
keeps its frozen policy.

## Daemon disk monitoring

The daemon samples free space on startup and then periodically in its health
loop, independently of command activity. It monitors the local filesystems
backing the runtime state store and the command output artifact root. Resolve
these storage locations to filesystem identities and sample each distinct
filesystem once per cycle, even if both locations share it. A sample gets
user-available bytes and total bytes from the same filesystem query. Do not
overlap sampling cycles or block command capture on a sample. If the artifact
directory has not been created, sample its nearest existing parent and
resolve the location again on the next cycle.

### Configuration and compatibility

The runtime-mutable monitor keys are:

| Key | Default |
| --- | --- |
| `runtime.daemon_disk_monitor_enabled` | `true` |
| `runtime.daemon_disk_monitor_interval_secs` | `60` (positive integer) |
| `runtime.daemon_disk_warn_free_bytes` | `5368709120` (`5 GiB`; nonnegative integer) |
| `runtime.daemon_disk_warn_free_percent` | `0` (integer from `0` to `100`; `0` turns this component off) |

Resolve each threshold component independently: an explicit new value wins,
otherwise use the corresponding explicitly configured legacy
`runtime.command_task_min_free_disk_bytes` or
`runtime.command_task_min_free_disk_percent`, otherwise use the new default.
An explicit zero overrides a legacy value and disables that component. Use the
effective configured values after normal config precedence, not the old
compiled-in `512 MiB` or `5%` defaults. Legacy keys remain accepted as
compatibility inputs for this monitor only; they no longer affect commands.
Reloads apply to the daemon monitor, not to frozen command output limits.

With neither threshold component configured (including via legacy keys), the
per-filesystem threshold is the smaller of 5 GiB and 10% of total bytes
(rounded up). With either component explicitly configured, the threshold
remains the greater of the resolved byte threshold and the resolved
percentage of total bytes (rounded up). Free space strictly below the
effective threshold is low; free space at or above it is healthy. Disabling
the monitor stops sampling and does not imply recovery. Setting both
components to zero leaves sampling on but disables low-space warnings.

### Health and notification delivery

Expose monitor status through daemon health/status: enabled state, interval,
effective threshold components and their sources (new key, legacy key, or
default), and each monitored filesystem's storage roles, latest sample time
and result, available and total bytes, effective threshold, and pressure
state. An unsuccessful probe is observable as a failed or stale sample; it
does not fabricate a low-space or recovery transition.

Emit one structured low-space event when a filesystem first samples low or
transitions into low space, and one recovery event when a later successful
sample is healthy after being low. Do not repeat notifications for an
unchanged state. Deduplication is per filesystem for the running daemon; a
restart may report existing low space once.

Write each transition to structured daemon logs whether or not agent delivery
succeeds. Route a best-effort `SystemTick` from `daemon_disk_monitor` to the
configured `default_agent_id`, with runtime-instruction authority, the event
type, storage roles, sampled time, available bytes, and effective threshold.
Use ordinary background queue admission to schedule a turn for each alert;
do not interrupt a running turn or coalesce transitions. The alert is a normal
turn input, not a separate conversation notice. Do not fall back to another
agent when the default is unset or unavailable (including stopped). Attempt
delivery in order outside the sampling loop, with a bounded in-memory backlog
and a bounded wait for the target to be ready. Daemon shutdown cancels this
best-effort delivery. Record delivery failure, including a full backlog, in
daemon diagnostics; a full disk can prevent durable message delivery, so logs
and health/status remain independent signals. Do not replay a failed delivery
on every sample.

### Non-goals

The monitor does not evict, clean up, reject commands, or enforce storage
quotas. It does not discover arbitrary workspace, cache, or remote execution
mounts. Operators that need to bound direct writes by subprocesses must use
filesystem quotas or storage isolation. Alerts do not have an acknowledgment
or resolution lifecycle and are not sent to an inbox or external channel.

## Verification

- With an injected filesystem sampler and clock, verify startup sampling,
  the interval, mount deduplication, disable/reload behavior, threshold
  equality, precedence including explicit zero and legacy-only overrides, and
  the capacity-scaled threshold without explicit overrides.
- Verify healthy → low → low → failed sample → healthy yields exactly one
  low-space and one recovery event. Check first-sample-low, no configured
  agent, and delivery failure; transition logs must remain independent of
  delivery, and delivered alerts must queue without interrupting busy agents.
- With the daemon reporting low space, verify command output keeps flowing
  until the normal retention or execution limits apply. Capture, truncation,
  and quota settlement must not call the filesystem sampler.
- Inject actual `ENOSPC` and a non-`ENOSPC` persistence error to verify
  `low_disk_space` and `output_persistence_failed` respectively, together with
  the bounded output fallback. Use test doubles rather than filling a real
  disk.
