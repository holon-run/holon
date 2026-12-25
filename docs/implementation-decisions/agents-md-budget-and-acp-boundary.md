# AGENTS.md Budget Enforcement And ACP Boundary

## Choice

Implement workspace truncation, deterministic `agent_home/AGENTS.md`
self-compaction reminders, and `user_global` read-only notices on Holon's
native system-prompt path (`crates/holon-context/src/system_prompt.rs`) while
leaving the external ACP harness prompt handoff unchanged for now, tracked as a
follow-up architecture review item rather than adding ad-hoc runtime notices to
`session/prompt`.

## Reason

Under `docs/rfcs/external-acp-agent-harness.md` (§3.2), `AcpTurnDriver`
deliberately sends only task-level handoff text (plus negotiated persona/role
and session-rotation handoff when needed) and never injects Holon's internal
context envelope, runtime projections, or workspace `AGENTS.md` contents:

- External ACP harnesses (such as `agy acp`) load `agent_home/AGENTS.md` and
  workspace `AGENTS.md` directly from the filesystem rather than through
  `holon-context`.
- Holon cannot truncate what an external harness reads directly from disk; a
  Holon-side truncation notice would not match what the harness actually loaded.
- Prepending Holon-computed budget/compaction reminders into ACP `session/prompt`
  would expand the ACP turn-context attachment contract defined in §3.2, which
  requires explicit RFC review before implementation.

## Preserved Boundary And Tradeoff

- **Preserved boundary**: ACP harness turns stay strictly isolated from Holon's
  internal prompt framing and context envelope until the ACP RFC explicitly
  defines a structured runtime-notice channel (or harness-side budget signal).
- **Tradeoff**: ACP-driven agents do not yet receive Holon's inline
  `agent_home/AGENTS.md` self-compaction reminder automatically inside
  `session/prompt`; operators and supervisors still observe the agent's
  `truncated`/`total_chars` metadata and deduplicated server-side `WARN` logs
  from Holon's resource refresh and `LoadedAgentsMdView`. Follow-up RFC review
  is tracked in `#5914` (split from `#5904`).
