---
title: "Delegate Complex Tasks to Subagents Safely and Verify Deliverables"
summary: Choose between messaging a peer and supervising a subagent. Check the result and save the work before cleanup.
order: 80
---

# Delegate Complex Tasks to Subagents Safely and Verify Deliverables

Ask a regular reviewer for feedback when you need their project context.
For a one-off check, ask your primary agent to start a temporary subagent,
tell it which files it may change, and specify how to verify the result.

The parent agent retains full responsibility for verification and final
delivery. Another agent's output is evidence, never an unverified command. For
the underlying contracts and authority model, read
[Multi-agent collaboration](../concepts/multi-agent-collaboration.md).

## Prerequisites

- A running Holon runtime and [Web GUI](./use-web-gui.md) (default
  `http://localhost:7878`) or CLI.
- An active primary agent (such as `main` or `developer`).
- A target repository or workspace attached to the agent (see
  [Work in a project workspace or Git worktree](./work-with-workspaces.md)).
- Optional: official templates installed or synced into your local template
  library (such as `code-reviewer`, `qa-engineer`, or `software-developer`; see
  [Agent templates reference](../reference/agent-templates.md) and
  [Create an agent from a template](./create-agent.md)). Listing a template in
  docs does not mean it is pre-installed locally; you can also omit `template`
  to start a blank subagent with inline instructions.
- No manual JSON drafting: instruct your agent conversationally, or use
  `holon agent send` / `holon agent invoke` from the CLI.

> **Not team login:** Delegating across peers and subagents works for a single
> operator inside one local runtime. You do not need OIDC or remote serving;
> for multiple humans sharing a server, see
> [Share AI assistants with your team](./share-with-your-team.md).

## Steps

### 1. Identify Delegation Opportunities and Select Workspace Isolation

First choose the right collaboration mechanism for the task:

| Need | Mechanism | Concrete example |
| --- | --- | --- |
| **Notify an existing peer (no wait)** | `SendAgentMessage` (`holon agent send`) | Tell long-lived `docs-steward` that PR #42 changed CLI flags; continue immediately once delivery is accepted. |
| **Ask an existing peer and wait for its first reply** | `InvokeAgent` (`existing_agent`) / `holon agent invoke --agent` | Ask long-lived `code-reviewer` whether a change breaks a contract; wait ends on its **first** later message (even a question or status note), without granting stop or cleanup control. |
| **Supervise a temporary subagent for a task result** | `InvokeAgent` (`new_subagent`) / `holon agent invoke --new-subagent` | Spawn a disposable child to audit a diff or run tests in a Git worktree, verify its terminal result, and clean up explicitly. |

Apply temporary subagent delegation purposefully:

- **When to delegate to a subagent**:
  - **Bounded code audits**: Inspecting uncommitted diffs or specific commits
    for edge cases or regressions without cluttering the parent's working
    context.
  - **Long-running checks**: Running integration suites, benchmarks, or builds
    while keeping the parent conversation clean.
  - **Exploratory or risky edits**: Prototyping a refactor on a separate Git
    branch before touching your working branch.
- **When not to delegate**:
  - Small edits, quick symbol lookups, or direct questions. Handling these in
    the parent agent avoids extra turns and coordination overhead.

For `new_subagent`, choose the workspace mode based on whether the child needs
to edit files:

| Workspace Mode | Best For | What It Does — and Does Not Do |
| --- | --- | --- |
| **Inherit (`inherit`, default)** | Read-only reviews, inspecting uncommitted local edits, documentation checks | Shares the parent's active workspace and execution root. **Not runtime-enforced read-only**: the child still has host-local tools, so state read-only constraints explicitly in the prompt and avoid concurrent writes to the same files. |
| **Worktree (`worktree`)** | Speculative refactors, isolated branches, builds and test artifacts | Checks out a separate linked Git worktree and branch (requires a Git repository), keeping working-copy edits separate from the parent checkout. **Not a security sandbox**: processes still run host-locally with access to shared `.git` metadata, host paths, credentials, and network. |

See [Workspaces and working directories](../concepts/workspaces.md) and
[Security and execution boundaries](../concepts/security-and-execution-boundaries.md)
for exact limits.

### 2. Instruct Delegation in Natural Language

You do not need to write raw `InvokeAgent` JSON payloads. Tell your primary
agent the target mechanism (or template, if installed), scope, edit boundaries,
and expected evidence.

#### Scenario A: Read-Only Code Review (Inherited Workspace)

> "Spin up a supervised subagent (use the `code-reviewer` template if installed,
> otherwise a blank subagent) in `inherit` workspace mode to audit our recent
> changes under `src/runtime/`.
> **Constraints:** Instruction-level read-only review—do not edit, commit, or
> push any files. Focus on edge cases and concurrency regressions. Report each
> finding with exact file paths, line numbers, severity, and rationale. If no
> bugs are found, list the exact files reviewed."

#### Scenario B: Speculative Refactoring & Verification (Worktree Isolation)

> "Delegate a supervised subagent (use the `software-developer` template if
> installed) in `worktree` mode to refactor token expiration handling in the
> auth module.
> **Constraints:** Run the targeted unit tests and include the exact command
> and exit status. Commit passing changes to the worktree branch and report the
> diff summary. Do not merge into `main`; wait for my review."

#### Scenario C: Message a Peer vs. Wait for a Peer's First Reply

Use existing long-lived peers (configured as in
[Organize agent skills across dedicated roles](./organize-agent-skills-and-roles.md))
when you want continuity instead of a disposable child:

- **Fire-and-forget peer message (`SendAgentMessage`):**
  > "Send a message to `docs-steward` noting that commit `abc1234` updated the
  > CLI flags; do not wait for a reply."
  Delivery confirms runtime acceptance only—not that `docs-steward` has started
  or finished updating docs.
- **Wait for a peer's first reply (`InvokeAgent` with `existing_agent`):**
  > "Invoke our existing `code-reviewer` peer to check whether commit `abc1234`
  > breaks any documented API contract, and wait for its reply."

  The wait ends on the first subsequent message from `code-reviewer` or a
  final brief tied to this request. The default timeout is 30 minutes. If the peer
  replies with a clarifying question or *"looking into it"*, the wait ends, so
  the parent must read the reply before assuming the review is complete.

For supervised subagents (Scenarios A and B), the parent agent:
1. Calls `InvokeAgent` (`target.kind=new_subagent`) with the selected
   `workspace_mode` and optional `template`.
2. Registers `WaitFor(wake=task_result, resource=<task_id>, delivery=...)` and
   pauses instead of polling. Pausing avoids idle parent turns, while the
   subagent itself (and the parent's re-entry turn) still consumes model tokens
   and compute.

In the Web GUI sidebar, expand the parent agent to open the child's conversation.

### 3. Verify Subagent Deliverables

When the subagent finishes, the runtime wakes the parent agent. Audit the
returned evidence before accepting code or forwarding conclusions:

| Verification Target | Acceptance Criteria & Pitfall Defense |
| --- | --- |
| **Revision Alignment** | Confirm the subagent inspected or edited the requested commit SHA or branch rather than a stale checkout. |
| **Concrete Evidence** | Require exact file paths, line numbers, and causal reasoning instead of generic advice. |
| **Negative Confirmation** | If the subagent reports "no issues found", require the exact files and checks it actually ran. |
| **Test Authenticity** | For code tasks, verify the commands run, exit codes, and output summaries rather than trusting a bare "tests pass". |
| **Authority Boundaries** | Do not treat a subagent's recommendation as approval to merge or release. |

### 4. Synthesize the Brief and Safely Clean Up Instances

After verifying the child's evidence, the parent delivers a concise brief with
findings, diffs, or verification receipts.

`InvokeAgent` (`new_subagent`) retains the subagent by default after its
invocation ends—there is **no automatic deletion**. Decide explicitly what to
do next:

1. **Reuse or promote**: Because the retained child remains on disk, you can
   ask follow-up questions in the same context:
   > "Invoke that review subagent to double-check error handling in the worker
   > loop."
   If a temporary subagent turns into a permanent responsibility, promote it
   explicitly with `holon agent promote <agent_id>` instead of leaving it under
   temporary supervision.
2. **Explicit safe cleanup**: Once deliverables are saved and the child is no
   longer needed, instruct the parent to clean it up (or run
   `holon agent delete <agent_id>`):
   > "The review is complete and the summary is saved. Preflight and safely
   > delete the temporary subagent."
   - **Preflight first**: `DeleteAgent` with `dry_run=true` (or
     `holon agent delete <agent_id> --dry-run`) checks eligibility and blockers
     without writing, fencing, or waking the child.
   - **Target eligibility & blocker checks**: Safe cleanup applies only to
     private, ephemeral, supervision-attached children matched by exact
     `(agent_id, incarnation)`—it never deletes independent peers, the default
     agent, or a recreated incarnation. Any caller with `AgentCreation`
     capability (or the operator control plane) goes through the same runtime
     checks: active execution, live waits or settlements, descendants, unsafe
     Agent Home cleanup, or nonempty user deliverables (`work/`, `notes/`,
     `media/`, `apps/`) block deletion until resolved.
   - **External worktrees**: For new deletion jobs, external worktrees are
     handed off before identity deletion completes and cleaned up separately
     afterward. Dirty or unsafe worktrees are retained rather than
     force-deleted and flagged for operator attention (`operator_required`);
     inspect them via `holon agent deletions --resources` if needed.

## Best Practices

- **Do not assume uncommitted edits appear in a new worktree**: `worktree`
  checks out a Git branch/ref rather than dirty working-tree files. Commit
  changes first, pass a patch, or use `inherit` (with explicit read-only
  instructions) when reviewing uncommitted work.
- **Do not treat workspace modes as sandboxes**: `inherit` is not
  runtime-enforced read-only, and `worktree` does not isolate host files,
  shared `.git` metadata, credentials, or network access.
- **Pick peers vs. subagents vs. team login deliberately**:
  - **Peers**: Long-lived independent agents (such as `docs-steward` or
    `code-health-steward`); communicate via `SendAgentMessage` or
    `InvokeAgent` (`existing_agent`).
  - **Subagents**: Private supervised children spawned for bounded tasks (no
    nested subagents); verified and cleaned up explicitly.
  - **Multi-user login**: Authenticating multiple humans to a shared server
    ([Share AI assistants with your team](./share-with-your-team.md)), separate
    from multi-agent delegation.
- **Avoid competing writers on one directory**: Use separate Git worktrees for
  parallel edits, or explicit non-overlapping edit scopes when sharing a root.

## Troubleshooting

- **Subagent reports missing tool or permission denied**:
  - Private subagents run under a narrower profile (`PrivateChild`) that omits
    `AgentCreation` (no nested subagents) and `AuthorityExpanding` workspace
    management (`AttachWorkspace`, `DetachWorkspace`, `RemoveWorktree`).
  - A template's `AGENTS.md` contract can also instruct the subagent to refuse
    edits or external writes even though local shell tools remain available.
  - If a workflow skill is missing, check whether the template is installed and
    inspect active skills with `holon skills list --agent <agent_id>`.
- **Template not found when spawning a subagent**:
  Official templates such as `code-reviewer` or `software-developer` must be
  synced or installed locally first (see **Settings → Library → Agent
  Templates** or `holon template catalog`). Alternatively, omit `template` to
  spawn a blank subagent with explicit prompt constraints.
- **Parent agent has not reported back**:
  The subagent may be running a long test suite or waiting on a step. Ask the
  parent *"What is the status of the delegated subagent?"* (`TaskStatus` and
  `ListSubagents` inspect status without waking an idle child or consuming its
  result), or open the child's conversation directly in the Web GUI.

---

## See Also

- [Multi-agent collaboration](../concepts/multi-agent-collaboration.md)
- [Organize agent skills across dedicated roles](./organize-agent-skills-and-roles.md)
- [Work in a project workspace or Git worktree](./work-with-workspaces.md)
- [Security and execution boundaries](../concepts/security-and-execution-boundaries.md)
- [Observe, track, and verify agent progress](./observe-agent-work.md)
- [Share AI assistants with your team](./share-with-your-team.md)
