# AGENTS.md Budget Enforcement And ACP Boundary

## Choice

Keep workspace truncation/oversize notices, `user_global` read-only notices, and
combined multi-layer budget notices strictly on Holon's native system-prompt
path (`crates/holon-context/src/system_prompt.rs`). On the external ACP harness
path (`crates/holon-runtime/src/runtime/acp.rs`), allow only the narrow §3.2
exception decided in `#5914` (Option A): attach one independent, fixed, brief,
non-authorizing maintenance-reminder text block to a normal `session/prompt` at
most once per resident session (`AcpResidentSession`) when this agent's
refreshed, trusted `agent_home/AGENTS.md` strictly exceeds `16,000` characters
(counted by Unicode scalar values, not bytes).

## Reason

Under `docs/rfcs/external-acp-agent-harness.md` (§3.2), `AcpTurnDriver`
deliberately sends task-level handoff text (plus negotiated persona/role and
session-rotation handoff when needed) and never injects Holon's internal context
envelope, runtime projections, or workspace `AGENTS.md` contents:

- External ACP harnesses (such as `agy acp`) load `agent_home/AGENTS.md` and
  workspace `AGENTS.md` directly from the filesystem rather than through
  `holon-context`.
- Holon cannot truncate or verify what an external harness reads directly from
  disk, so workspace truncation/oversize, `user_global`, and combined-layer
  notices would not reflect harness-side loading and remain native-only.
- However, an ACP agent still owns its own `agent_home/AGENTS.md`. Passing a
  single, fixed, non-authorizing maintenance reminder per resident session on a
  normal `session/prompt` alerts long-lived ACP agents to compact their own
  `AGENTS.md` without turning §3.2 into a general runtime-notice channel,
  leaking paths/contents/projections, waking idle agents, or adding extra RPCs.

## Preserved Boundary And Tradeoff

- **Preserved boundary**: ACP harness turns remain strictly isolated from
  Holon's internal context envelope, projections, file contents, absolute paths,
  internal references, tool hints, dynamic notice text, and §3.3 persona
  channels. The reminder never appears in `session/new`, `session/resume`,
  `session/load`, or recovery handoff summaries, never claims the harness loaded
  or truncated the file, and never triggers wakes, extra requests, or proactive
  rotation.
- **Tradeoff**: The reminder state lives only in resident-session memory and is
  consumed on the actual `session/prompt` send attempt (no retry on send failure
  within the same resident session; no re-send on growth, fingerprint change, or
  drop-and-re-cross). Rebuilding the resident session (restart recovery, idle
  retirement, or rotation) resets the in-memory flag and may remind once again,
  trading cross-process exactly-once delivery for simplicity and zero database
  or protocol changes. Workspace, `user_global`, and combined-layer budget
  enforcement remain native-only, while operators continue to observe
  `truncated`/`total_chars` metadata and deduplicated server-side `WARN` logs
  from Holon's resource refresh and `LoadedAgentsMdView`.
