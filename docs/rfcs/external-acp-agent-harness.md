---
title: "RFC: External ACP Agent Harness Integration"
date: 2026-11-25
status: draft
related_issue: 4531
---

# RFC: External ACP Agent Harness Integration

Handle: `rfc-external-acp-agent-harness`

## Summary

Holon should be able to start and supervise an external coding-agent harness
that speaks the Agent Client Protocol (ACP, wire v1) over a single `stdio`
stream, and expose it to callers as an ordinary bounded subagent.

Google Antigravity CLI (`agy acp`) remains the default. DSH, Codex and Claude
Code are explicit built-in choices on the same client (§4.7).

The integration lives in the agent execution-engine layer as a turn driver. It
does not become a model provider, does not add a second control-plane tool
surface, and does not change Holon's agent identity, delegation, or waiting
contracts. Those remain defined by
[Unified Agent Identity, Relations, And Message Delivery](./agent-identity-relations-and-message-delivery.md)
and
[Subagent Residency And Reclamation](./subagent-residency-and-reclamation.md).

## Status And Precedence

This RFC is a draft contract for ACP client integration. It is normative for
Holon-side semantics: layering, object mapping, capability policy, prompt
layering, event projection, permission decisions, and cancellation.

It is not normative for the ACP wire schema itself. Method names and payload
shapes follow upstream ACP wire v1; if upstream changes a field shape, the wire
shape follows upstream while the runtime semantics in this document still
apply. Unknown or future `session/update` variants are preserved as evidence
rather than rejected.

Scope is a local `stdio` child process bound to one managed execution root.
Remote HTTP or WebSocket ACP transport is out of scope. So is using ACP as a
general peer-to-peer orchestration protocol between Holon agents.

## 1. Layering And Responsibility Boundary

### 1.1 Turn drivers sit beside the provider, not inside it

| Layer | Component | Responsibility |
| --- | --- | --- |
| Control plane | Holon runtime tools | `CreateAgent`, `SendAgentMessage`, `InvokeAgent`, `WaitFor(wake=task_result)`, `TaskStop` |
| Execution engine | `NativeTurnDriver` | Drive one physical turn through `holon-provider` inference plus `holon-tools` dispatch |
| Execution engine | `AcpTurnDriver` | Spawn and supervise the harness process, handshake, session lifecycle, prompt dispatch, event projection, permission mediation, cancellation |
| Inference | `holon-provider` | One-step model inference contract: fully assembled prompt, supplied tool specs, per-`ToolUse` local dispatch |

`AcpTurnDriver` and `NativeTurnDriver` are peers. Both turn an admitted run into
physical turns and settle it through the same runtime surfaces. They differ only
in who owns the inner loop:

- `NativeTurnDriver` owns it: Holon assembles the prompt, supplies `ToolSpec`s,
  dispatches every managed tool call locally, and closes the round.
- The external harness owns it: the harness assembles its own base prompt, runs
  its own multi-step tool loop, persists its own session, and returns one final
  message per `session/prompt`.

### 1.2 Why ACP harnesses do not become `AgentProvider`

An ACP harness must not be modeled as an `AgentProvider` or a new
`ProviderTransportKind`:

- The provider contract assumes Holon owns the prompt and the tool loop. An ACP
  harness owns both; forcing it into the provider contract creates two competing
  tool loops and a double tool-execution surface.
- The provider contract assumes Holon can rebuild prompt prefixes for cache
  reuse and round accounting. An ACP harness owns its own context construction
  and compaction, so Holon cannot honor that contract on its behalf.
- The provider contract assumes Holon decides each round's closure. An ACP
  harness returns one terminal message per prompt; treating its internal steps
  as provider rounds would break `WaitFor` closure and task settlement.
- Consumer or CLI login state must stay behind an explicit process/ACP boundary
  rather than being mixed into an HTTP provider, following
  [`065-xai-grok-api-and-login-boundary`](../implementation-decisions/065-xai-grok-api-and-login-boundary.md).

The harness owns, and Holon must not duplicate or override:

- model selection and model-side parameters used inside the harness;
- internal retries, backoff, and failure handling inside the harness;
- internal context compaction and harness-side token budgeting;
- the harness's own tool definitions and their execution.

Holon does not wrap the harness in the `holon-provider` HTTP fallback chain.
Cross-profile or cross-model retry inside one physical turn is not a Holon
behavior. A harness-level failure surfaces as a structured `RuntimeError` on the
current task unless this RFC defines a session-level recovery (§2.4).

### 1.3 Orthogonality with Holon As An ACP Server (#768)

#768 is the dual direction: Holon exposing itself as an ACP Agent for editors.
This RFC is Holon acting as an ACP Client toward an external harness. They are
independent:

- neither side may assume the other exists or is reachable;
- sharing wire types or a protocol crate is allowed, but must not couple the two
  runtime surfaces;
- neither direction changes agent identity, queue, scheduling, or authority
  semantics.

### 1.4 No second control-plane surface

The harness is reached exclusively through existing runtime operations. A new
`AgentProvider`-style or ACP-specific tool family must not be added.

| Caller intent | Existing operation | ACP-side effect |
| --- | --- | --- |
| Create a bounded child backed by a harness | `CreateAgent` / `InvokeAgent(new_subagent)` with an ACP driver profile | No process or session until first work needs it |
| Ask for more work | `SendAgentMessage` or `InvokeAgent(existing_agent)` | One new physical turn, `session/prompt` |
| Wait for outcome | `WaitFor(wake=task_result)` | Task settles on turn or task completion, not on transport events |
| Stop work | `TaskStop` | `session/cancel` plus pending-permission resolution (§4.4) |
| Reclaim an idle child | Parent lifecycle operation | Process exit, identity and durable state retained |

Driver selection is configuration, not protocol. An agent template or runtime
profile selects `driver = acp` and a harness profile name; callers never address
a session or a process directly. On creation an explicit driver replaces the
template's `[execution]` binding; absent both, the driver is `native`. The
runtime applies this choice and any ACP model request before the first
message. Repeating `CreateAgent` does not reconfigure a live identity.

`CreateAgent` and `InvokeAgent` (`target.kind = new_subagent`) accept
`execution_driver: { kind: "acp", harness_profile?, role?, model? }` or
`{ kind: "native" }`. The separate provider `model` object is native-only,
including when a template selects ACP. HTTP agent creation uses the same
driver selection with the harness model in a sibling `acp_model` field.
For example: `holon agent create helper --driver acp --harness-profile
antigravity --acp-model harness-model-x`.

For creation pickers, `GET /api/control/runtime/config` exposes supported
registry names in `runtime_surface.available_acp_harness_profiles` and the
configured `default_acp_harness_profile` when set. This is not an installation
or authentication check. It exposes no profile launch arguments or environment.
Selecting the runtime default omits `harness_profile`; automatic driver
selection omits both `execution_driver` and `acp_model`.

## 2. Object And Lifecycle Mapping

### 2.1 Objects

| Holon object | ACP object | Cardinality and ownership |
| --- | --- | --- |
| `AgentIdentity.agent_id` | none | ACP has no agent identity; the Holon agent is the only routing and audit key |
| `acp_session_state` | one ACP session (`sessionId`) | One per agent incarnation while the session is retained; owned by agent durable state |
| Physical Turn | one `session/prompt` request/response pair | Strictly one-to-one |
| `TaskKind::ActorInvocation` | none | One invocation task spans zero or more physical turns |
| Workspace binding / bound execution root | harness process `cwd` and sandbox scope | Bound at session creation; immutable for that session |
| `WorkItem` | none | Scheduling, memory, and continuation remain Holon-owned |

`acp_session_state` contains at least:

```text
acp_session_state
  profile                 # harness profile, e.g. antigravity
  resume_session_id?      # opaque, rotatable ACP session identifier
  bound_execution_root    # execution root or worktree the session was created in
  bound_additional_dirs   # attached workspace directories bound at session start
  capability_snapshot     # what this client advertised for this connection
  session_grants          # session-scoped permission grants (§4.3)
```

### 2.2 `agent_id` is not `acp_session_id`

This is a hard invariant:

1. `agent_id` is the canonical routing, audit, and authority key. It never
   changes when the ACP session changes.
2. `acp_session_id` is an opaque, rotatable resume credential. It is never a
   routing key, never a task or `WorkItem` identifier, and never a source of
   authority.
3. A new session may replace the credential without creating a new agent, and a
   deleted agent may discard the credential without notifying the harness.
4. ACP sessions are never shared between agents. Two agents never point at one
   session id.

### 2.3 One prompt is one physical turn, one session is not one turn

- One `session/prompt` round trip is one Holon physical turn. The harness may do
  many internal steps inside it; Holon sees one request and one final response.
- One ACP session is the continuation credential for one bounded subagent, not
  one turn. Reusing the session preserves the harness's exploration context,
  remote cache, session mode, and session-scoped grants across follow-ups,
  review-fix loops, and `elicitation` answers.
- One actor invocation task spans one or more physical turns. Task lifecycle is
  Holon state; it never depends on transport events alone.
- A one-shot delegation naturally degrades to a single-turn session with no
  extra retention cost.

Concurrency is serialized at the session: at most one in-flight
`session/prompt` per session. Additional admitted work waits in Holon's queue
and is not sent to the harness until the prior prompt settles.

### 2.4 Session lifecycle and state transitions

```text
create agent with driver=acp
            |
            v
     Uninitialized ---- initialize (handshake) ----> Ready
            |                                          |
            |                                    session/new
            |                                          v
            |                                      Active <-----+
            |                                       |  |         |
            |                                       |  +-- session/prompt round trip
            |                                       |            |
            |                                 turn settled, process resident
            |                                       v            |
            |                                     Idle ----------+
            |                                       |
            |                          Idle Retirement (process exit)
            |                                       v
            |                                   Retired
            |                                       |
            |                     next work: resume / drained load
            |                                       v
            |                                   Resuming
            |                                  /        \
            |                    resume/load ok    -32002 or unsupported
            |                              |                  |
            |                           Active        Rebuild (session/new)
            |
            +-- handshake or auth failure --> Failed (structured RuntimeError)
```

| Transition | Trigger | Guard | Effect |
| --- | --- | --- | --- |
| Uninitialized -> Ready | First admitted turn | Profile resolves to a launchable command | Spawn process, `initialize`, record capability snapshot |
| Ready -> Active | First prompt | Bound execution root exists and policy permits execution | `session/new`, persist `resume_session_id`, `session/prompt` |
| Active -> Active | Subsequent prompt | Session still bound to the same root and additional dirs | `session/prompt` on the existing session |
| Active -> Idle | Turn settled | No in-flight prompt, process still healthy | Keep process resident while reuse is expected |
| Idle -> Retired | Idle retirement policy | No owned execution, no active wake obligation | Exit process, keep identity and durable session state |
| Retired -> Resuming | New work arrives | Same agent incarnation and same bound workspace set | Spawn process, `initialize`, then attempt `session/resume` (or `session/load` if resume is undeclared) |
| Resuming -> Active | Resume or drained load accepted | Peer declared `session/resume`, or declared `loadSession` and replay stream was drained | Continue on the same logical session |
| Resuming -> Rebuild | `-32002` (unknown session) or neither `resume` nor `loadSession` declared (`UnsupportedByPeer`) | None | Discard credential, `session/new`, include bounded task-level handoff summary |
| Resuming -> Failed | Auth (`-32000`) or repeated transport failure | None | Structured `RuntimeError` with recovery hint; no silent model fallback |
| Active -> Failed | Process crash or protocol violation | None | Mark session retired after process reaping; next turn re-enters Resuming |
| Any -> Deleted | Agent deletion | Lifecycle fences satisfied | Terminate process, discard credential, retain only required evidence |

Rules for rebuild and recovery:

- `session/resume` is preferred over `session/load`. In ACP wire v1, `session/resume`
  restores the peer's persisted session without streaming historical updates,
  whereas `session/load` causes the peer to stream historical `session/update`
  notifications back to the client before returning.
- `session/load` is used only when `session/resume` is undeclared and `loadSession`
  is declared. While `session/load` runs (and before the next `session/prompt`
  starts), the client must drain and discard all replayed `session/update`
  notifications so historical blocks are never re-appended to Holon's ledger or
  mistaken for updates of the next turn.
- If the peer declares neither `session/resume` nor `loadSession`, or if resume/load
  returns `-32002` (session not found), the runtime treats it as an expected
  recovery signal rather than a task failure: it discards `resume_session_id`,
  calls `session/new`, and supplies bounded task-level handoff summary content
  (never the internal context envelope). A failure of that rebuild attempt
  surfaces as a structured turn error.
- Operators can request a session model per ACP agent incarnation or clear the
  request. Saving does not contact the harness. Holon snapshots the request
  before preparing a prompt, using the profile default only when there is no
  explicit request, and the harness decides whether to accept it. Holon uses
  the profile's metadata mapping for new, loaded, and resumed sessions and
  verifies or requests selection in the same session before prompting. Failure
  prevents the prompt without rotating the session; clearing without a profile
  default leaves selection to the harness. A legacy acknowledgement is not a
  confirmation. The control plane distinguishes the request, its outcome, and
  the harness's report; Web only offers models advertised by the live session.
- Idle retirement follows
  [Subagent Residency And Reclamation](./subagent-residency-and-reclamation.md):
  the retired instance keeps identity, supervision, conversation, workspace, and
  artifacts; retirement never deletes the agent. A new invocation loads an
  instance, read-only inspection does not.
- Changing the agent's bound execution root or `attached_workspaces` set does not
  silently rebind an existing session. The session must be retired and rebuilt
  against the new workspace binding, or the runtime rejects the turn with a
  binding conflict.
- Launch decisions are part of the binding. The telemetry and permission-bypass
  switches, like the interactive capability snapshot, are fixed at process start.
  A hot config reload that changes any of them retires and rebuilds the resident
  process on the next turn, instead of keeping a process whose argv and audit
  evidence no longer match the configuration.

## 3. Handshake Capability Trimming And Prompt Layering

### 3.1 Default capability set

The client advertises a deliberately minimal capability set during
`initialize`. Omission means unsupported; the client must never advertise a
capability whose handler is absent.

| Capability | Default | Later opt-in | Boundary |
| --- | --- | --- | --- |
| `fs.readTextFile` / `fs.writeTextFile` | Not declared | No | The harness executes file tools natively inside the bound root; a second file path through Holon would bypass execution policy and create two mutation surfaces |
| `terminal` | Not declared | No | Avoids double process execution, and avoids reliance on the client terminal surface that ACP v2 is retiring |
| `plan` | Not declared | Optional | Observation only: plan updates are recorded as evidence, never executed by Holon |
| `subagents` | Not declared | Optional, read-only | Progress observation only; grants no cross-protocol delegation, messaging, or authority |
| `elicitation.form` | Not declared | Optional | Only when the parent execution can actually wait for an answer; answers are turn-scoped input, not operator authority |

Capability rules:

- The snapshot is fixed for the life of the process connection. Changing it
  requires a new connection, and therefore a session rebuild.
- The client must not infer a capability from a successful method call; it
  decides from its own advertised set.
- Because `fs.*` and `terminal` are not declared, the harness must use its own
  native tools. That is the intended single execution surface.
- Optional capabilities are enabled per profile only after the corresponding
  projection and waiting behavior exists. The default deployment stays minimal.

### 3.2 Prompt layering

| Content | Send to harness? | Boundary |
| --- | --- | --- |
| Clean task handoff: objective, acceptance, constraints, workspace boundary | Yes, first prompt of the session | Task-level content only; no runtime framing |
| Incremental follow-up messages in the same session | Yes | Normal continuation, still task-level |
| Holon internal context envelope, memory projections, runtime refs | Never | Leaks internal provenance/framing and duplicates harness assembly |
| Holon tool-use prompt or `ToolSpec` text | Never | The harness owns its own tool loop and prompt |
| Workspace `AGENTS.md` contents | Never re-injected | `agy acp` loads workspace instructions from `cwd` natively; re-injecting causes drift and duplication |
| Persona or role instructions | Yes, through negotiated channels only | See §3.3 |
| Prior transcript replay | Only after session loss, and only task-level content | Never internal framing; never a second copy of the same handoff |
| AgentHome `AGENTS.md` over-budget maintenance reminder (sole runtime-notice exception, #5914) | Conditional: independent, fixed, brief, non-authorizing text block on normal `session/prompt`, at most once per resident session | Only when this agent's refreshed, trusted `agent_home/AGENTS.md` strictly exceeds 16,000 characters (Unicode scalar values, not bytes); never in §3.3 role channel, `session/new`, `session/resume`, `session/load`, or recovery summary |

Interim user-visible text in the task handoff must be the same content Holon
would give a native subagent, expressed without internal refs. Paths in prompts
are execution-host absolute paths inside the bound root.

Rules for the sole AgentHome `AGENTS.md` maintenance-reminder exception (#5914):

- **Fixed, non-authorizing payload**: Attached as an independent trailing text
  block on a normal `session/prompt`, stating only that the agent's own
  AgentHome `AGENTS.md` exceeds Holon's recommended character budget and may be
  compacted when current permissions and task scope allow. It is not a user
  task, grants no additional authority, and makes no claim about whether the
  harness loaded or truncated the file. It must never carry file contents,
  absolute paths, internal references, context projections, tool hints, or
  arbitrary dynamic text.
- **Trigger boundary**: Evaluated from this agent's refreshed, trusted
  AgentHome `AGENTS.md` single-file character count (`chars().count() > 16,000`,
  strictly greater than 16,000 characters, not bytes). Absent or unreadable
  state is treated as unknown: skip without consuming the session's reminder
  opportunity. Workspace truncation/oversize notices, `user_global` notices,
  and combined multi-layer budget notices remain native-only.
- **Delivery and consumption**: Carried only on an already-scheduled normal
  `session/prompt` (whether over budget on the first turn or observed crossing
  the threshold mid-session); never wakes the agent, never issues an extra
  request, and never triggers proactive rotation. The single per-resident-session
  opportunity is consumed when actually initiating the `session/prompt` carrying
  the reminder: constructing prompt blocks without sending does not consume it,
  and a failed send does not retry the reminder within the same resident
  session. Continued growth, fingerprint changes, or dropping below and
  re-crossing the threshold do not re-trigger within the same resident session.
  Rebuilding the resident session (restart recovery, idle retirement followed
  by resume/load, or session rotation) creates a fresh in-memory session state
  that may remind once again; cross-process exactly-once delivery is not
  guaranteed and server-side `WARN` fingerprint deduplication is not reused.
- **Channel isolation**: Must never occupy §3.3 persona channels (`systemPrompt`
  or `--agent`) and must never be placed in `session/new`, `session/resume`,
  `session/load`, or recovery handoff summaries. Existing task handoff text,
  attachments, persona negotiation, permission gating, recovery summaries,
  native behavior, and logging policy remain unchanged.

### 3.3 Persona injection precedence

Choose at most one dedicated persona channel:

1. Negotiated `systemPrompt (append)` over the wire (`session/new` /
   `session/resume`), when the peer declares
   `agentCapabilities.sessionCapabilities.systemPrompt` with append semantics
   verified not to replace the harness base prompt. This is preferred for
   runtime-supplied role instructions because it creates no filesystem or Git
   worktree side effects.
2. Pre-existing `--agent <role>`, when the profile or template references a named
   agent already configured in the workspace or on the host. The runtime must
   never materialize temporary `agent.md` files inside a target Git workspace or
   managed worktree (which would pollute `detect_changed_files`, block clean
   `RemoveWorktree`, or risk accidental commits) and must never mutate
   host-global user directories such as `~/.gemini/config/agents/`.
3. Neither available: express role expectations as ordinary handoff prose in the
   first prompt. Do not fall back to sending a Holon system prompt.

Never combine 1 and 2 for the same session. Never send a full replacement system
prompt.

## 4. Event Projection, Permission Gating, And Cancellation

### 4.1 `session/update` projection

ACP streams `session/update` notifications while a prompt is in flight. They are
projected into the append-only ledger and, where applicable, into model blocks.
They never trigger local tool dispatch.

| ACP `session/update` variant | Model projection | Ledger | Brief | Local dispatch |
| --- | --- | --- | --- | --- |
| Agent message chunk | Accumulated as one canonical `ModelBlock::Text` per physical turn at settlement; raw chunks also recorded | Append | Final text feeds `BriefRecord` | No |
| Agent thought / reasoning chunk | `ModelBlock::ReasoningText` | Append | Never | No |
| Tool call | `ModelBlock::ProviderToolUse` with `provider_data.format = "acp_v1"` | Append | No | Never |
| Tool call update | `ModelBlock::ProviderToolResult` for terminal status, or a status update on the existing provider tool block | Append, referencing the same `tool_call_id` | No | Never |
| Plan update | No model block; typed plan snapshot evidence | Append | No | No |
| Usage update (`usage_update`) | No model block; session context-window occupancy (`used` / `size`) and optional cost evidence | Append | No | No |
| Available commands update | No model block; capability evidence | Append | No | No |
| Unknown or future variant | No model block; opaque evidence carrying `format = "acp_v1"` | Append | No | No |

Projection rules:

- The ledger is append-only. An update produces a new entry; it must not rewrite
  an earlier block.
- `ReasoningText` is never rendered as user-visible assistant text and is never
  re-sent as prompt content.
- `ProviderToolUse` and `ProviderToolResult` are audit and verbose-display
  evidence. They must never be dispatched to `holon-tools` or counted as managed
  tool calls in Holon round accounting.
- Per-turn block order follows arrival order. Settlement finalizes exactly one
  canonical `Text` block for the turn, which is what replay and briefing use.
- `usage_update` reports session-level context-window occupancy (`used` / `size`)
  and optional cumulative `cost`; it is recorded as context/cost telemetry and
  must not be summed as per-turn `input_tokens` / `output_tokens` deltas. Per-turn
  token counts are recorded only when explicitly reported by the peer; absent
  counts remain absent (`None`), never flattened to zero.
- ACP `stopReason` maps to existing settlement categories: normal completion,
  truncation evidence, refusal evidence, cancellation, or structured runtime
  error.
- Final answer text enters the standard result path: `BriefRecord` plus task
  result, subject to
  [Result Closure](./result-closure.md) and
  [Runtime Object And Reference Model](./runtime-object-and-reference-model.md).
  Intermediate messages do not create briefs.

### 4.2 Permission requests are policy decisions, not harness authority

`session/request_permission` is the harness asking Holon for approval of a tool
call it wants to execute itself. Holon is the deciding client. The request is
evidence, never authority: harness-provided titles or arguments never justify
approval on their own.

Decision inputs:

- the session's bound execution root or worktree and the resulting
  `EffectiveExecution` boundary;
- Holon execution policy for the requesting agent;
- the agent's authority and the current task's scope;
- active session grants;
- whether the parent execution can actually wait for operator input.

### 4.3 Decision model and scopes

| Situation | Decision | Scope |
| --- | --- | --- |
| Target paths and commands are inside the bound `EffectiveExecution` and policy allows the tool kind | `allow_once` (default) | Single request only |
| Same tool kind and path scope repeat within the session, and the profile permits pre-approval | `allow_always` | Session-scoped grant, stored in `acp_session_state.session_grants` |
| Request leaves the bound root, crosses into an unapproved root, or escalates process/network/secret scope | `reject_once` plus structured evidence | Does not fail the session by itself |
| Request is destructive or irreversible and policy requires confirmation | Deny unless an operator approval path is available and the parent execution can wait | Approval is turn-scoped |
| No matching option exists in the request | Cancel the request | Never leave it pending |

Grant rules:

- `allow_always` is scoped to one session and one tool-kind/path scope. It is
  revoked on rebuild, retirement-to-new-session, or agent deletion, and is never
  transferred to another session or agent.
- Grants are recorded in the ledger. A grant never overrides a later policy
  change; policy is re-checked per request.
- A denied request must produce actionable evidence. If the turn cannot proceed,
  it settles as a structured `RuntimeError`, not a silent hang.

### 4.4 Cancellation and deadlock avoidance

Cancellation must never deadlock on a permission request that the harness is
waiting for while Holon is also waiting for the same harness.

On `TaskStop` or any cancellation of the current turn:

1. Persist the cancellation intent on the task before touching transport state.
2. Immediately resolve every pending `session/request_permission` for that
   session with `cancelled` (or the protocol's reject option), and stop issuing
   new permission decisions for that turn.
3. Send `session/cancel` for the in-flight prompt.
4. Wait for the harness to flush in-flight state, bounded by a profile timeout.
   Do not block on further permission requests during this window.
5. Settle the task as cancelled with evidence. Late updates that arrive after
   settlement are appended as post-cancel evidence and never reopen the turn.
6. If the harness does not exit or acknowledge within the timeout, terminate its
   process group, mark the session retired, and rebuild on the next turn.

Additional rules:

- Cancellation is idempotent; repeated stops do not re-send unbounded cancels.
- A cancelled turn still records the partial assistant text and any tool evidence
  it produced before cancellation.
- Deleting the agent while a turn is in flight uses the same cancel sequence,
  followed by process reaping and credential discard.

### 4.5 Antigravity (`agy acp`) first profile

| Field | Contract |
| --- | --- |
| Launch | `agy acp` over `stdio`, one process per session |
| Role injection | Negotiated `systemPrompt (append)` for runtime-supplied role text; `--agent <role>` only for pre-existing named agents (§3.3); never write temporary `agent.md` files into target worktrees or `~/.gemini/config` |
| Working directory | The bound execution root or worktree; never the Holon process cwd by default |
| Additional directories | Map `EffectiveExecution.attached_workspaces` to repeated `--add-dir <path>` flags; changing the attached set requires retiring and rebuilding the session (§2.4) |
| Sandbox | `antigravity` defaults to `full_access` (does not pass `--sandbox` automatically), because `agy --sandbox` is terminal-only and blocks Holon's local control socket (`holon.sock`), loopback callbacks, and external network access. Operators can opt in via `runtime.acp.profiles.antigravity.sandbox` (`workspace_write` or `read_only`); hot-reloading `sandbox` retires and rebuilds the resident process on the next turn. When no sandbox mode is available, the runtime must not claim confinement |
| Telemetry | Upstream harness telemetry is suppressed by default: a profile that declares `disable_telemetry_arg` receives that flag on every launch. `runtime.acp.profiles.<name>.disable_telemetry = false` restores upstream telemetry; a profile that declares no telemetry flag is never given one |
| Permission bypass | The profile-declared permission-bypass flag (`--dangerously-skip-permissions` for `antigravity`) is passed by default for `unattended` turns, so they are not blocked by the harness' own per-call permission prompts. `interactive` approval keeps the flag closed unless `runtime.acp.profiles.<name>.dangerously_skip_permissions = true` opens it explicitly, because the same flag also auto-approves every permission request; an explicit value always wins. A bypass argument that is not the profile-declared flag is always rejected; every turn that opens the gate records one `acp_permission_gate_disabled` audit event (§4.6) |
| Authentication | Reuse the host's existing `agy acp --login` state or explicitly configured/allowlisted environment credentials (`GEMINI_API_KEY`, `GOOGLE_API_KEY`, and for Vertex/Enterprise `agent-platform` ADC: `GOOGLE_APPLICATION_CREDENTIALS`, `GOOGLE_CLOUD_PROJECT`, `GOOGLE_CLOUD_LOCATION`, `AGY_ADC_AUTH`). A login state alone does not satisfy `agy acp` on a clean host, so when `session/new`, `session/resume`, or `session/load` answers `-32000`, the client sends one ACP `authenticate` for the first advertised `authMethods` entry that a non-empty credential in the harness launch environment satisfies (`gemini-api-key` for either API key variable, `agent-platform` for any ADC variable), then repeats the rejected request once (issue #5555). Only variable names are inspected and the credential never travels over the connection; the attempt happens at most once per connection and never starts an interactive or OAuth login flow |
| Controlled Holon identity env | On top of the exclusive allowlisted environment (`env_clear()`, #4937), `spawn_harness` strips any profile-forged `HOLON_*` keys and injects only this agent's non-sensitive control-plane identity and non-empty runtime deployment endpoints: `HOLON_RUNTIME=1`, `HOLON_HOME` (plus `HOLON_SOCKET_PATH` and `HOLON_HTTP_ADDR` when configured and non-empty), `HOLON_AGENT_ID`, `HOLON_AGENT_HOME`, `HOLON_CALLER_AGENT_ID`, `HOLON_CALLER_AUTHORITY_CLASS` (from the current turn's `effective_authority_class()`), and `HOLON_EXTERNAL_TRIGGER_URL` only when the agent already has an active default external trigger (a bearer capability scoped strictly to waking/enqueuing this agent; read-only lookup, never implicitly created). `HOLON_CONTROL_TOKEN`, `HOLON_CONTROL_AUTH_MODE`, `HOLON_EXTERNAL_TRIGGER_{SCOPE,DELIVERY_MODE}`, and per-turn `HOLON_CALLER_SOURCE_*` keys are never injected. Caller-aware CLI commands that resolve `control_caller()` / `control_target()` (`holon context`, `holon inbox`, `holon connector`, `holon agent trigger`, etc.) default to this agent without `--agent`; commands that still fall back to `config.default_agent_id` (such as `holon timer`, `holon workspace`, `holon agent abort`) continue to require an explicit `--agent`. Changing effective `authority_class` or the agent's default external trigger URL (create/rotate/revoke) retires and rebuilds the resident harness process before resuming the session (#5267) |
| Default temporary directory (`TMPDIR`) | On every new or rebuilt harness process, `spawn_harness` strips host-forwarded `TMPDIR`, `TMP`, and `TEMP` on top of `ProcessEnvPolicy::Exclusive` so the host temp directory is never inherited. Explicit keys in `runtime.acp.profiles.<name>.env` win per key (case-insensitively on Windows); any missing platform key (`TMPDIR` on Unix; `TMPDIR`, `TMP`, `TEMP` on Windows) receives the absolute path of `<agent_home>/tmp` derived from the runtime's current `agent_home` (#5515). Before spawning when any default key is injected, Holon creates `<agent_home>/tmp` if missing, tightens Unix permissions to `0700`, and rejects symlinks, Windows reparse points, and non-directories without touching external link targets; preparation failures return a diagnosable error, do not start the harness, and never fall back to the system temp directory. Explicitly configured external temp directories are never created, chmodded, or cleaned by Holon. Descendant processes inherit the harness environment naturally without downstream interception. Valid long `<agent_home>/tmp` paths are injected verbatim with no path-length warning or automatic short-path fallback; when a tool inside the harness hits Unix Domain Socket `SUN_LEN` limits (104/108 bytes), configure a short private directory explicitly via `runtime.acp.profiles.<name>.env.TMPDIR` (for example `"/tmp/holon-short"`). Long-lived ACP agents may still accumulate uncleaned harness temp files under `<agent_home>/tmp` until periodic cleanup lands (`#2838`) |
| Credential files | Never parse, copy, or scrape private harness session files |
| `-32000` authentication required | After the single environment-backed `authenticate` attempt described above, or at once when no advertised method can be satisfied from the harness launch environment, a structured `RuntimeError` of kind `auth_error` names the harness, lists the auth methods the peer advertised, carries the harness' own recovery hint (log in or provide credentials), and names the method that was tried when `authenticate` was rejected or did not unlock the session; provider credential wording never applies here; no retry loop, no fallback model |
| `-32002` session not found | Rebuild the session per §2.4 |
| Capabilities | Default trimmed set per §3.1; no `fs.*`, no `terminal` |
| Model choice cache & refresh | Advertised model choices and per-model `thought_level` capabilities from live handshakes or explicit `POST /api/control/agents/{agent_id}/acp-model/refresh` probes are persisted in an advisory file-backed cache (`<home_dir>/acp-model-cache.json`, outside `runtime.db`, with 7-day TTL and 64-entry LRU eviction; the retired SQLite `acp_profile_model_choices` table is tracked for batch removal in `#5642`) keyed by `(profile_name, config_fingerprint)` (SHA-256 over configured program string, args, sandbox mode plus execution root when restricted, profile env overrides, and credential/home/proxy host env vars — never storing plaintext secrets). During an explicit refresh probe, after `session/new` the probe enumerates remaining advertised models via `session/set_config_option` in the same temporary read-only session (bounded, with per-model error tolerance) so each model records its own `thinking_choices` (including explicit empty lists for models without `thought_level`, such as Orchestrator). When a live session is resident, its `choices` are authoritative, and its `thinking_choices` are authoritative only while the live session's active model matches the target model; when the operator has requested a different model (or when cold with a known target model), `thinking_choices` strictly come from `by_model[target_model]` and never borrow another model's tiers (returning empty if unprobed). Only when no target model is known yet does a cold projection fall back to `default_choices`. Setting an explicit `thinking_level` via `POST /api/control/agents/{agent_id}/acp-model` rejects unsupported values with `400 Bad Request` whenever the target model's choices are known in live state or `by_model`, and switching `model_id` auto-clears incompatible agent-level `thinking_level` overrides. Explicit refresh runs a single-flight, bounded read-only probe under `ProcessEnvPolicy::Exclusive` that never activates the agent or mutates its session state and always reaps its process group on completion, error, timeout, or cancellation; failed probes and `session/new` responses that omit advertisements preserve existing cached entries, while explicit empty advertisements clear stale entries. Cached choices remain advisory; `select_session_model` / `select_session_thinking_level` on actual turn execution remain authoritative (#5366) |
| Unsupported request | Reject with evidence; never emulate an unsupported client capability |

### 4.6 Launch defaults and permission-bypass evidence

Persist operator overrides in `config.json` in Holon home, under
`runtime.acp` and `runtime.acp.profiles.<name>`. A top-level `acp` section
is ignored with a warning and is not migrated. `holon config get` reads
persisted overrides, not resolved launches. Online writes use the authorized
runtime config PATCH; new launches read the updated snapshot after reload.

Two launch decisions change harness-side behaviour and are therefore part of
the contract rather than an implementation detail:

- **Telemetry.** Harness telemetry is suppressed by default. A profile that
  declares `disable_telemetry_arg` receives the flag on every launch;
  `runtime.acp.profiles.<name>.disable_telemetry = false` restores the harness' own
  telemetry. A profile that declares no telemetry flag is never given one.
- **Permission bypass.** The profile-declared permission-bypass flag is passed
  by default for `unattended` turns, so the harness' own per-call permission
  prompts do not block them. `interactive` approval keeps the flag closed unless
  the profile opens it explicitly, because the same flag auto-approves every
  harness permission request and would silently bypass the operator. The
  decision is explicit and auditable rather than a silent bypass: an explicit
  `runtime.acp.profiles.<name>.dangerously_skip_permissions` value always wins, a
  bypass argument that is not the profile-declared flag is rejected even when
  the switch is open, and every turn that opens the gate records one
  `acp_permission_gate_disabled` audit event carrying the profile, the turn,
  the permission mode, and the decision source (`profile_default`,
  `interactive_default`, or `config`).

Opening the gate is a launch decision, not an authorization mechanism. Holon
does not treat the harness' silent auto-approval as consent for any later
policy decision. An operator-facing authorization path for ACP harnesses is
separate work and must not be inferred from this switch.

### 4.7 Single-root profiles

The registry, not the executable basename, selects policy. `program`, leading
`args` and allowlisted `env` customize a built-in, never register a new one.
The three additional profiles pass only the active execution root. They
reject secondary roots, bypass, full access and unsupported read-only
requirements. None provides OS isolation. In particular a trusted operator
must vet project settings and hooks before launching an external agent.

| Profile | Launch | Credential source | Required permission negotiation |
|---|---|---|---|
| `dsh` | `dsh --profile acp` | DSH provider configuration or `DEEPSEEK_API_KEY` | Writable workspace only; no permission-mode override |
| `codex` | `codex-acp` | Codex login or `CODEX_API_KEY` / `OPENAI_API_KEY`; activate only advertised `api-key` on auth challenge | Confirm `mode=workspace-write` or `read-only` (user, on-request approvals) |
| `claude-code` | `claude-agent-acp` | Claude login, `ANTHROPIC_API_KEY` or `CLAUDE_CODE_OAUTH_TOKEN` | Confirm `mode=default`; writable workspace only |

Use the negotiated role channel (§3.3) and session options, not Antigravity
flags, auth IDs or `_meta`. Resolve the model before the thought level
(`reasoning_effort` is one possible option ID). Require advertised choices;
do not prompt on a missing selection or a lost permission-mode echo. A
protocol mismatch is a failure, not a reason to launch a different profile.

After retirement, resume or load only a settled session with the same profile
and execution binding. Continuity does not imply replay. Otherwise use the
existing disclosed fresh-session path. For these profiles remove durable
resume state before sending input and restore it only after settlement.
A prompt error, transport loss or cancellation can leave work queued: report
an uncertain outcome, retire the process and do not redeliver the prompt.
This is a local session rule, not a guarantee of upstream cancellation or a
change to task settlement.

#### Opt-in compatibility check

Use an isolated account/container with trusted configuration, an installed
adapter and explicit spend approval. Record `command -v` and `--version` for
the adapter and any separate CLI, then run once per profile:

```sh
HOLON_TEST_ACP_PROFILE=dsh HOLON_LIB_TEST_SHARD=a \
  cargo test --manifest-path crates/holon-runtime/Cargo.toml --lib \
  builtin_profile_live_smoke -- --ignored --nocapture
```

The smoke uses temporary agent and workspace directories, two real prompts
and explicit retirement. Do not run it in regular CI. Initial live matrix:
`dsh`, `codex-acp` and `claude-agent-acp` **BLOCKED** (executables absent;
no version, output or process-retirement evidence). The keyless Python
stdio tests verify the wire contract only, not vendor compatibility.

## 5. Non-Goals

- No Rust runtime, protocol, or `crates/**` change is defined by this RFC; the
  implementing units are tracked separately under #4530.
- No remote HTTP or WebSocket ACP transport.
- No use of ACP as a general peer-to-peer orchestration protocol between Holon
  agents.
- No new agent identity, delegation, waiting, or control-plane tool semantics.
- No attempt to make Holon mirror or re-implement harness-internal model choice,
  retry, or compaction.

## 6. Acceptance

- Layering is explicit: `AcpTurnDriver` is an execution-engine turn driver,
  parallel to `NativeTurnDriver`, and is not an `AgentProvider`.
- Every object relation and state transition in §2 is unambiguous, including
  `agent_id != acp_session_id`, resume-before-load, `-32002` rebuild, idle
  retirement, and workspace rebinding.
- Capability trimming and prompt layering are testable statements, including all
  three "never send" rules and the persona precedence order.
- The `session/update` projection matrix, permission decision table, and
  cancellation sequence cover normal, denied, cancelled, crashed, and
  authentication-failed paths.
- Terminology matches
  [Agent Identity, Relations, And Message Delivery](./agent-identity-relations-and-message-delivery.md)
  and
  [Subagent Residency And Reclamation](./subagent-residency-and-reclamation.md).

## Related Documents

- [Agent Identity, Relations, And Message Delivery](./agent-identity-relations-and-message-delivery.md)
- [Subagent Residency And Reclamation](./subagent-residency-and-reclamation.md)
- [Execution Policy And Virtual Execution Boundary](./execution-policy-and-virtual-execution-boundary.md)
- [Agent Delegation Tool Plane](./agent-delegation-tool-plane.md)
- [Result Closure](./result-closure.md)
- [Runtime Object And Reference Model](./runtime-object-and-reference-model.md)
- [Workspace Binding And Execution Roots](./workspace-binding-and-execution-roots.md)
- [External Login And Process Boundary Decision](../implementation-decisions/065-xai-grok-api-and-login-boundary.md)
- [Tracker #4530](https://github.com/holon-run/holon/issues/4530)
- [Holon As ACP Server (#768)](https://github.com/holon-run/holon/issues/768)
