---
title: Tools
summary: Current model-facing tool families, authority boundaries, input/result contracts, and deprecated surfaces.
order: 60
---

# Tools

This page defines the current contract for Holon's model-facing tool surface:
tool families, authority classification, schema/dispatch alignment, and
result envelope conventions.

The machine-readable inventory for built-in model-facing tools is
[`model-tool-schema-inventory.json`](../reference/model-tool-schema-inventory.json);
its versioning policy and refresh workflow are documented in the
[model tool schema inventory reference](../reference/model-tool-schema-inventory.md).

> **Last verified:** 2026-05-27 against `crates/holon-runtime/src/types.rs`
> `ToolCapabilityFamily`, `crates/holon-tools/src/tool/tools/mod.rs` `builtin_tool_definitions()`,
> `crates/holon-tools/src/tool/spec.rs`, `crates/holon-runtime/src/tool/dispatch.rs`.

## Source RFCs

- [Tool Surface Layering](https://github.com/holon-run/holon/blob/main/docs/rfcs/tool-surface-layering.md)
- [Tool Contract Consistency](https://github.com/holon-run/holon/blob/main/docs/rfcs/tool-contract-consistency.md)
- [Tool Result Envelope](https://github.com/holon-run/holon/blob/main/docs/rfcs/tool-result-envelope.md)
- [Task Surface Narrowing](https://github.com/holon-run/holon/blob/main/docs/rfcs/task-surface-narrowing.md)
- [Command Tool Family](https://github.com/holon-run/holon/blob/main/docs/rfcs/command-tool-family.md)
- [Apply Patch Unified Diff Contract](https://github.com/holon-run/holon/blob/main/docs/rfcs/apply-patch-unified-diff-contract.md)
- [Exec Command Batch](https://github.com/holon-run/holon/blob/main/docs/rfcs/exec-command-batch.md)

## Tool families (`ToolCapabilityFamily`)

Tools are grouped by capability family for authority gating:

| Family | Tools | Authority |
|--------|-------|-----------|
| `CoreAgent` | `WaitFor`, `GetAgent`, `SendAgentMessage`, `Enqueue`, `CreateTimer`, `ListTimers`, `GetTimer`, `CancelTimer`, `ListTasks`, `TaskStatus`, `TaskInput`, `TaskStop`, WorkItem tools, `MemorySearch`, `MemoryGet` | All agent profiles |
| `LocalEnvironment` | `ExecCommand`, `ExecCommandBatch`, `ApplyPatch`, `ViewImage`, `GenerateImage`, `GetWorkspaceState`, `SwitchWorkspace`, `CreateWorktree` | All profiles |
| `AuthorityExpanding` | `AttachWorkspace`, `DetachWorkspace`, `RemoveWorktree` | Public named agents |
| `Web` | `WebFetch`, `WebSearch`, `XSearch` | All profiles |
| `AgentCreation` | `CreateAgent`, `InvokeAgent`, `DeleteAgent`, `ListSubagents` | Public named agents |
| `ExternalTrigger` | _(no model-facing tools; capability gate for Event Inbox webhooks and legacy trigger routes)_ | All profiles |

Operator notification records, delivery callbacks, and UI rendering remain
runtime-owned capabilities. They are not part of the model-facing tool
inventory; `NotifyOperator` is intentionally absent from the built-in tool
registry and machine-readable schema inventory. The legacy
`CreateExternalTrigger` and `CancelExternalTrigger` tools have been retired in
favor of Event Inbox webhooks (`holon inbox webhook`) and MCP event
subscriptions (`holon inbox sub`).

### Shell-enabled tool surface

When an agent profile allows shell access (`ToolCapabilityFamily::LocalEnvironment`),
22 CLI-backed management tools are omitted from the model-visible tool surface,
and the equivalent `holon` CLI commands are used instead:

| Domain | Hidden tools | Equivalent `holon` CLI commands |
|--------|--------------|---------------------------------|
| Timer | `CreateTimer`, `ListTimers`, `GetTimer`, `EditTimerContent`, `CancelTimer` | `holon timer create`, `list`, `get`, `edit`, `cancel` |
| Workspace & worktree | `GetWorkspaceState`, `AttachWorkspace`, `DetachWorkspace`, `SwitchWorkspace`, `CreateWorktree`, `RemoveWorktree` | `holon workspace status`, `attach`, `detach`, `switch`; `holon workspace worktree create`, `remove` |
| Agent introspection & identity | `GetAgent`, `ListSubagents`, `CreateAgent`, `DeleteAgent` | `holon agent get`, `list --parent self`, `create`, `delete` |
| Task & self follow-up | `ListTasks`, `TaskStatus`, `TaskInput`, `TaskStop`, `Enqueue` | `holon task list`, `status`, `input`, `stop`; `holon agent enqueue` |
| WorkItem (read-only) | `ListWorkItems`, `GetWorkItem` | `holon work-item list`, `get` |

Profiles without shell access keep the native tools allowed by their capability
policy. All 22 tools remain registered and executable in the runtime for replay
compatibility, with the agent's capability policy still enforced on dispatch.

## Complete tool listing

### WorkItem plane

| Tool | Purpose |
|------|---------|
| `CreateWorkItem` | Create a new open WorkItem |
| `UpdateWorkItem` | Mutate objective, plan_status, todo_list |
| `PickWorkItem` | Set current focus |
| `GetWorkItem` | Read single WorkItem with plan preview |
| `ListWorkItems` | Query with filters |
| `CompleteWorkItem` | Complete an owned target by ID; promote same-round assistant text as its canonical completion report |
| `WaitFor` | Record task, external, or operator waiting state and yield |

### Task control plane

| Tool | Purpose |
|------|---------|
| `ExecCommand` | Start a shell command |
| `ExecCommandBatch` | Run bounded sequential command batch |
| `ListTasks` | Compact active-task digest with bounded output |
| `TaskStatus` | Single-task lifecycle snapshot |
| `TaskInput` | Send input to interactive task |
| `TaskStop` | Stop a running task |

`TaskOutput` and `holon task output` are retired model/CLI surfaces, including
their `block`/`timeout_ms` current-turn short wait. Use `TaskStatus` for lifecycle,
bounded reads of runtime-confirmed command files for output, and bounded
`holon tail --agent <id> --include-progress` for agent-scoped progress. Tail does
not consume results or wake the producer and does not promise task-exclusive
output; EOF is not completion. Use `WaitFor(wake=task_result, resource=<task_id>,
delivery=...)` for completion/re-entry. The underlying HTTP output route and
runtime result/capture services remain. See [Tasks](tasks.md).

### Agent plane

| Tool | Purpose |
|------|---------|
| `GetAgent` | Read one agent’s compact status |
| `ListSubagents` | Page through directly supervised children and lightweight status/task references; cleanup diagnostics are opt-in |
| `WaitFor` | Signal turn-end after recording explicit wait state |
| `Enqueue` | Schedule self-follow-up message |
| `CreateAgent` | Create a long-lived, addressable agent |
| `SendAgentMessage` | Durably send an asynchronous message to an authorized agent |
| `InvokeAgent` | Send and wait for an existing-agent message, or create a result-bearing supervised child |

### Timer plane

| Tool | Purpose |
|------|---------|
| `CreateTimer` | Create an independent or repeating timer |
| `ListTimers` | List this agent's recent timers |
| `GetTimer` | Read one timer by id |
| `CancelTimer` | Cancel an active timer |

### Model routing & inspection

Model and provider catalog discovery (`ListModelProviders`, `ListProviderModels`) and web-provider listing (`ListWebSearchProviders`, `ListWebFetchProviders`) remain dispatchable for compatibility/replay, while model-facing turns inspect configured routes via `holon config providers list`, `holon config model-providers list`, `holon config models list`, and `holon config web-providers` (or receive bounded candidate routes directly in structured `ToolError` `details` when an explicit override fails).

### Image plane

| Tool | Purpose |
|------|---------|
| `GenerateImage` | Generate one image from a text prompt |
| `ViewImage` | Validate a local image and record its metadata |

### Workspace plane

| Tool | Purpose |
|------|---------|
| `GetWorkspaceState` | Read bindings, active projection, worktrees, and occupancy |
| `AttachWorkspace` | Attach a workspace binding without switching |
| `DetachWorkspace` | Detach a binding; active targets fall back to agent home |
| `SwitchWorkspace` | Activate an existing workspace or execution root |
| `CreateWorktree` | Create or safely reuse a linked worktree |
| `RemoveWorktree` | Safely remove a registered clean worktree |
| `ApplyPatch` | Apply unified diff patch to files |

### Memory plane

| Tool | Purpose |
|------|---------|
| `MemorySearch` | Search agent memory sources |
| `MemoryGet` | Fetch exact memory content by source_ref |

### Web plane

| Tool | Purpose |
|------|---------|
| `WebFetch` | Fetch HTTP/HTTPS URL |
| `WebSearch` | Web search |
| `XSearch` | Search public X posts |

## Tool definition contract

Each tool is defined by a `BuiltinToolDefinition`:

```text
BuiltinToolDefinition {
    family: ToolCapabilityFamily,
    spec: ToolSpec { name, description, input_schema, freeform_grammar },
}
```

**Key contract:**

- Tool schemas must match the runtime type used for argument parsing.
- `serde(deny_unknown_fields)` is enforced on tool argument structs.
- The `description` field in `ToolSpec` is the model-visible guidance text.
- Prompt-level tool guidance (in AGENTS.md or system prompt) must not
  contradict the tool's own description.

## Command output safety

`max_output_tokens` controls only the model-visible projection of command
output. Managed command tasks separately enforce a finite combined artifact
retention limit, a higher emitted-byte execution quota, and a filesystem
free-space waterline.

Retention overflow keeps a bounded raw-byte head and tail and continues
draining stdout/stderr. Execution quota, low disk, and persistence failures are
typed terminal failures. `TaskStatus` exposes the frozen policy,
byte counters, dropped-byte evidence, and capture truncation through
`output_capture`. Retained command files can be read in bounded ranges at the
exact runtime-confirmed path. The retained HTTP output DTO's `output_truncated`
remains an independent API preview-truncation flag, not a model tool contract.

See [Command Task Output Safety](https://github.com/holon-run/holon/blob/main/docs/rfcs/command-task-output-safety.md).

## Input/result separation

Holon strictly separates tool **startup input** from **result metadata**:

- Startup input: `cmd`, `workdir`, `shell`, `login`, `tty`,
  `duplicate_policy`, `accepts_input`, `yield_time_ms`, `max_output_tokens`.
- Result metadata (not valid in startup input): `status`, `task_handle`,
  `disposition`, `exit_status`, `output_preview`.

**Key contract:**

- Passing result fields as startup input is an error.
- The model must not confuse the two surfaces. Prompt guidance explicitly
  documents the distinction via valid/invalid startup examples.

## Result envelope

Tool execution returns a `ToolResult` that may be serialized as JSON or
rendered as a human-readable receipt:

- **Canonical result:** structured JSON with `content` (array of
  text/tool_use blocks) and optional `artifacts`.
- **Human-readable receipt:** rendered text shown to the model; may omit
  internal fields but must preserve semantically meaningful content.

`ExecCommand` results carry additional fields: `disposition`, `exit_status`,
`initial_output_preview`, and `task_handle` (when promoted to `command_task`).
For completed commands, stdout and stderr streams up to 1,024 characters stay
inline in `stdout_preview` and `stderr_preview`; larger streams spill the
captured raw UTF-8 output to
`tool-artifacts/exec-command-{stdout|stderr}-<uuid>.log`. The current-round
model view renders from the in-memory capture under the output token
budget (default 2,500 tokens) using an exit-code adaptive head/tail split
(70/30 on exit status `0`, 25/75 on non-zero exit), aligned to complete line
boundaries with `lines A-B of Total` headers (ultra-long single lines fall back
to partial-line character ranges). When output exceeded the retention budget,
the model view falls back to the head preview with exact totals and the
artifact pointer. Persisted envelopes trim spilled preview fields to 512
characters and record total line and character counts
(`stdout_total_lines`, `stdout_total_chars`, `stderr_total_lines`,
`stderr_total_chars`).

## WaitFor delivery modes and wait ownership

`WaitFor` records explicit wait state and yields the turn. Every invocation must
explicitly choose a delivery mode:

- **`delivery=final`**: The turn must publish a non-empty operator-facing
  assistant final brief before waiting. The runtime commits the wait condition,
  and the assistant responds with final text only without further tool calls.
- **`delivery=silent`**: No operator-facing brief is needed; the runtime settles
  the wait directly without an extra model round.

**Key contracts:**

- **Parameters**: `delivery` (`final` or `silent`) is required. `wake`
  (`task_result`, `operator_input`, `external`, `timer`, or `system`) and
  `reason` are optional.
- **Wake resolution**: An explicit `wake` takes precedence, except that an
  explicit `task_result` or `timer` paired with a reserved ID prefix of the
  other kind is rejected. When `wake` is omitted, Holon infers it from
  `resource`:
  - an existing task owned by the agent resolves to `task_result`;
  - an existing timer owned by the agent resolves to `timer`;
  - an existing external trigger owned by the agent resolves to `external`;
  - an omitted `resource` defaults to `external`;
  - a `task_`, `timer_`, or `trigger_` prefix or an owned entity that does not
    exist returns a not-found error;
  - a `resource` that matches more than one owned entity kind fails with
    `ambiguous_resource` (pass `wake` explicitly to disambiguate).
- **Reason resolution**: When `reason` is omitted, Holon generates one from the
  resolved wait target: `waiting for task <id>`, `waiting for timer <id>`,
  `waiting for external signal: <locator>`, `waiting for external signal`,
  `waiting for operator input`, or `waiting for system tick`.
- **Receipt fields**: The `WaitFor` receipt reports the resolved `wake`,
  `wake_resolution` (`explicit`, `inferred_from_resource`, or
  `default_external`), `reason_resolution` (`explicit` or `generated`), and
  `wait_reason`.
- **Atomic settlement**: The runtime commits the chosen delivery mode, wait
  registration, tool evidence, turn terminal, and queue terminal together in one
  atomic transaction. A stale task, execution binding, WorkItem revision, wake,
  or interjection cannot publish an obsolete waiting report.
- **Task-result wait ownership**: For `wake=task_result`, wait ownership resolves
  strictly from the task's captured owner. Switching WorkItem focus (via
  `PickWorkItem` or `CreateWorkItem`) never migrates a task or bypasses its
  captured ownership boundary.

## Known gaps

- Tool description text is hand-maintained in Rust source; drift between
  description and actual behavior is possible without automated validation.
- `ExecCommandBatch` and individual `ExecCommand` calls share fields but
  have different valid field subsets; no structural schema prevents passing
  batch-only fields to single `ExecCommand` at the type level.
