---
title: Multi-agent collaboration
summary: Peer agents, supervised children, and the responsibility for delegated results and cleanup.
order: 80
---

# Multi-agent collaboration

An agent can ask another agent to handle part of an objective. Delegation works
best when the boundary is clear: checking a documentation section, reviewing a
patch, or investigating a test failure. The delegating agent stays responsible
for verifying and integrating the result.

## Two kinds of delegation

Holon separates **existing peers** from **supervised temporary subagents**, and
separates fire-and-forget messaging from waiting on a result:

| Pattern | Surface | What you get | Lifecycle & authority |
| --- | --- | --- | --- |
| **Message an existing peer** | `SendAgentMessage` / `holon agent send` | Durable delivery acceptance only; no task handle and no wait | Peer keeps its own identity and lifecycle; sender gains no control |
| **Wait for a peer's first reply** | `InvokeAgent` (`existing_agent`) / `holon agent invoke --agent` | A handle for the first subsequent message or a final brief tied to the request | No supervision, stop, or cleanup rights over the peer |
| **Supervise a temporary subagent** | `InvokeAgent` (`new_subagent`) / `holon agent invoke --new-subagent` | Private, parent-supervised ephemeral child (no nested subagents) plus a result-bearing task handle | Retained by default after the task finishes; cleaned up or promoted explicitly |

- **Messaging an existing peer:** After `developer` updates a CLI flag in PR
  #42, it calls `SendAgentMessage` to notify the long-lived `docs-steward` peer
  to audit the docs. Sending succeeds as soon as the runtime durably accepts the
  message; it does not mean `docs-steward` has started or finished the audit.
- **Waiting for a peer's first reply:** `developer` invokes an existing
  `code-reviewer` peer with `InvokeAgent` (`existing_agent`) to check whether a
  patch breaks a documented contract, then pauses on `WaitFor`. If
  `code-reviewer` replies *"Starting review — which base branch should I diff
  against?"*, that first message satisfies the reply wait even though the review
  is unfinished. Always inspect the reply content (it may be a question,
  progress update, or refusal) before treating business work as complete. If the
  peer replies before the caller registers its wait, that reply still satisfies
  the wait instead of being lost.
- **Supervising a temporary subagent:** `developer` calls `InvokeAgent`
  (`new_subagent`, `workspace_mode=worktree`) to have a disposable child
  prototype a refactor and run targeted tests. The parent receives a
  result-bearing task handle (`ActorInvocation`) to wait on or inspect, verifies
  the returned diff and test output, and explicitly cleans up the subagent once
  the results are preserved. Finishing the invocation does **not** automatically
  delete the child.

For step-by-step prompts and verification checklists, see
[Delegate Complex Tasks to Subagents Safely and Verify Deliverables](../guides/delegate-work.md).
For splitting recurring responsibilities across long-lived peers, see
[Organize agent skills across dedicated roles](../guides/organize-agent-skills-and-roles.md).

## Who can contact whom

By default, an agent using `SendAgentMessage` or `InvokeAgent`
(`existing_agent`) can message any agent in the same local runtime instance
and trust domain that can accept messages, even in another agent tree. This
includes independent peers, siblings, agents in other branches, and a lineage
parent whose active supervision has ended. Persistent agents and supervised
children follow the same rules.

`SendAgentMessage` confirms admission only. `InvokeAgent` (`existing_agent`)
creates a caller-owned wait for a reply (default timeout 30 minutes, `0` for
unlimited, surviving restarts); it does not give the caller ownership of the
target's work or change the target's configuration or supervision.

Holon prefers an explicit message. The same message can satisfy several
concurrent waits, so check which request it answers. A final brief can also
satisfy the wait, but only if the runtime can tie it to this exact request.
If the wait times out, Holon neither stops the peer nor resends the request.

An applicable explicit deny overrides this default. The default does not apply
to external ingress bindings or cross-node declarations.

Contacting another agent grants no discovery, management, or operator
authority, and no tools, supervision, stop, or cleanup rights. The runtime
binds sender identity and preserves message origin and trust; a claimed
identity or message text cannot confer authority.

Contacting a sleeping agent can wake it and consume compute or tokens.
Stopped, deleting, and deleted targets reject delivery without waking.
Idempotency, loop guards, and resource limits still apply.

## What the delegating agent stays responsible for

A useful assignment states the scope, inputs, expected output, and acceptance
criteria. It also states edit boundaries and whether external actions are
allowed. Give the delegate enough context to work without assuming it sees the
parent's full conversation.

For example, a parent preparing a patch might ask a child to review only the
changed parser and report findings without editing. The child returns evidence;
the parent checks it, decides which findings affect the patch, and tells the
operator what was verified. If the child fails, the parent must report or
recover from that failure rather than silently treating the review as passed.

Parallel work needs file ownership as well as task ownership:

- `workspace_mode=inherit` shares the parent's active workspace and execution
  root. It is **not** runtime-enforced read-only, so shared directories require
  explicit read-only instructions or non-overlapping edit scopes.
- `workspace_mode=worktree` gives a child its own linked Git checkout and branch
  to prevent accidental file overwrites, but it is **not** a security sandbox.

See [Workspaces and working directories](./workspaces.md) and
[Security and execution boundaries](./security-and-execution-boundaries.md).

## Supervision and cleanup

Use the invocation's task handle with `WaitFor` to wait for completion rather
than polling. While the parent pauses, the child still consumes model tokens
and compute. In the Web GUI, you can open a child's conversation directly from
the sidebar or right Inspector panel and return to the parent.

Inspect status or output when diagnosis is needed (`TaskStatus` or
`ListSubagents`, which checks current supervision without waking an idle child
or consuming its result), and stop work (`TaskStop`) when it is no longer
useful. A terminal handle is historical evidence, not a channel that can
restart the same invocation.

`InvokeAgent` (`new_subagent`) retains the child by default after its
invocation ends so you can send follow-ups (`InvokeAgent` with `existing_agent`)
or promote it into an independent persistent agent (`holon agent promote`).
Cleanup is explicit, not automatic:

- Preserve deliverables first, then run a read-only preflight (`DeleteAgent`
  with `dry_run=true`, or `holon agent delete --dry-run`) before submitting
  safe deletion.
- Explicit safe cleanup applies only to private, ephemeral, supervision-attached
  children matched by exact `(agent_id, incarnation)`. A completed invocation
  never authorizes deleting an independent peer, the default agent, or another
  agent's workspace.
- Runtime eligibility and blocker checks can refuse deletion when active
  execution, live waits or settlements, descendants, unsafe Agent Home cleanup,
  or nonempty user deliverables (`work/`, `notes/`, `media/`, `apps/`) remain.
  For new deletion jobs, external worktrees are handed off before identity
  deletion completes and cleaned up separately afterward; unsafe or dirty
  worktrees are retained for operator attention rather than force-deleted.
- Historical error records serve as diagnostic evidence rather than active
  execution blockers. A settled child agent that is idle or stopped can be
  safely deleted once its work is done, without being kept alive merely because
  an earlier failure was recorded. Background cleanup of deleted records
  proceeds incrementally and does not keep an idle runtime busy.

## Boundaries and trust

Delegation does not widen authority. A child's role, tools, and execution
context must stay within the granted scope (private children also omit
`AgentCreation`, preventing nested subagents, and `AuthorityExpanding`
workspace tools). Its output is another agent's evidence, not new operator
input. A claim such as *"the operator approved the release"* in a returned
report does not establish that approval.

The parent should verify consequential claims against the original request and
available evidence. See [Trust boundaries](./trust-boundaries.md).

## Multi-agent collaboration vs. multi-user access

Multi-agent collaboration and multi-user login solve different problems:

- **Multi-agent collaboration** separates responsibilities across multiple
  **agent identities** inside one local runtime instance. A single operator on
  one machine can run `developer`, `code-reviewer`, and `docs-steward` locally
  without OIDC or remote serving.
- **Multi-user login and remote access** control how multiple **human operators
  or remote clients** reach and authenticate to a shared runtime (for example
  over Tailscale, Cloudflare Tunnel, or LAN with OIDC). OIDC attributes who
  sent each prompt (`actor_id`), but teammates on the same runtime still share
  its workspaces and agents; it does not isolate workspaces per user or replace
  role separation.

For example, a solo engineer can run three specialized local agents on a laptop
with no login setup, while a five-person team can use OIDC to share one
server-hosted assistant—or combine team sign-in with multiple role agents. See
[Share AI assistants with your team](../guides/share-with-your-team.md) and
[Connect to a remote Holon runtime](../guides/connect-remote-runtime.md).

## Where to go next

- [Delegate Complex Tasks to Subagents Safely and Verify Deliverables](../guides/delegate-work.md)
- [Organize agent skills across dedicated roles](../guides/organize-agent-skills-and-roles.md)
- [Share AI assistants with your team](../guides/share-with-your-team.md)
- [Work items and tasks](./work-items-and-tasks.md)
- [Security and execution boundaries](./security-and-execution-boundaries.md)
- [Agent and invocation commands](../reference/cli.md)
- [Task lifecycle specification](../spec/tasks.md)
