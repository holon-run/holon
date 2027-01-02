---
title: Organize agent skills across dedicated roles
summary: Avoid skill clutter and instruction conflicts by giving each long-lived agent its own focused skills, role boundaries, and workspace roots.
order: 89
---

# Organize agent skills across dedicated roles

This guide shows how to divide an expanding set of skills across focused,
long-lived peer agents. You will inspect and trim per-agent skills in the Web
GUI, record standing role boundaries in `AGENTS.md`, pair roles with separate
workspace roots, and coordinate handoffs across agents—reducing prompt bloat
and conflicting workflows.

- For why overloading one agent with dozens of skills degrades reasoning, read
  [Why your agent gets dumber with more skills (and how to fix it)](../blog/why-agents-need-skill-isolation.md).
- For how peers, reply waits, and temporary subagents differ, read
  [Multi-agent collaboration](../concepts/multi-agent-collaboration.md) and
  [Delegate Complex Tasks to Subagents Safely and Verify Deliverables](./delegate-work.md).
- For skill library commands and packaging details, see
  [Discover, enable, and verify agent skills](./use-skills.md) and
  [Skills and tools](../concepts/skills-and-tools.md).

## Before you start

- Holon is running with the [Web GUI](./use-web-gui.md) open (default
  `http://localhost:7878`) and at least one [configured model](./configure-models.md).
- Official templates you want to use (such as `software-developer`,
  `code-reviewer`, or `docs-steward`) are installed or synced in your template
  library (see [Create an agent from a template](./create-agent.md); listing a
  template in docs does not mean it is pre-installed locally).
- Keep the boundary clear: **skills** are reusable `SKILL.md` workflows, not
  runtime tool-permission grants, and `AGENTS.md` defines standing role rules,
  not an OS-level sandbox.
- You do **not** need team login or a remote server: running several
  specialized agents locally works for a single operator. For multiple humans
  sharing a server, see
  [Share AI assistants with your team](./share-with-your-team.md).

## Steps

### 1. Identify distinct roles and avoid the "God Agent"

Before creating agents, break recurring workflows into 2 or 3 focused
long-lived roles. In a typical engineering repository:

| Role / Official Template | Mandate | Template-Declared Skills | Standing Role Boundary (`AGENTS.md`) |
| --- | --- | --- | --- |
| **Developer (`software-developer`)** | Implement features, fix bugs, run targeted verification | `ghx`, `sview`, `github-issue-solve`, `github-pr-fix`, `github-pr-inbox` | Edits inside a dedicated Git worktree; never merges without authorization |
| **Reviewer (`code-reviewer`)** | Review diffs, detect risks, track PR lifecycle | `code-review`, `github-review`, `ghx`, `sview`, `github-pr-inbox` | Reviews and cites evidence; does not fix author code unless explicitly authorized |
| **Docs Steward (`docs-steward`)** | Audit code-to-doc drift, maintain docs-only updates | `ghx`, `sview`, `humanizer`, `Humanizer-zh`, `writing-clearly-and-concisely`, `mermaid-diagrams` | Docs-only scope; never edits product code or merges by default |

*(If you maintain an interlinked Markdown knowledge base with
`interlinked-markdown-wiki`, use the `knowledge-steward` template instead of
`docs-steward`.)*

In the Web GUI, open **Settings → Library → Agent Templates** (`/templates`),
sync or install the templates you need, and create dedicated long-lived agents
(for example `developer`, `reviewer`, and `docs-steward`).

### 2. Instruct the agent to inspect and trim its active skills

Open the conversation view for a specific agent (such as `reviewer`) and ask it
in plain language to audit its active skills:

```text
Check which skills are currently enabled for you and where each one comes from. Confirm whether you have the skills needed for code review, and flag any unrelated agent-local skills that should be disabled.
```

The agent inspects its effective skill list (agent-local, workspace-discovered,
and user-global sources) and reports what is active.

To enable a specific skill from the shared library, ask in conversation:

```text
Enable the github-review skill for yourself so you can inspect PRs and draft line-by-line review comments. Keep your role read-only for repository code.
```

Keep two runtime rules in mind:
- **Skills are workflows, not tool gates:** Enabling or disabling a skill
  changes which `SKILL.md` procedures appear in the agent's catalog; it does
  not add or remove built-in runtime tools such as shell execution or patching.
- **Per-agent `disable` only removes agent-local skills:** Skills discovered
  from a shared project workspace or user-global library cannot be disabled for
  just one agent via `holon skills disable`; manage them at workspace/library
  scope or constrain usage in that agent's `AGENTS.md` (see
  [Skills reference](../reference/skills.md)).

### 3. Record boundaries permanently in `AGENTS.md`

To keep role discipline consistent across future turns, ask the agent to record
its standing rules in its own guidance file:

```text
Record these standing boundaries in your AGENTS.md:
1. Your responsibility is evidence-backed code review; do not modify reviewed product files unless explicitly authorized.
2. Keep each review scoped to the changes in the requested commit or PR.
3. Mark severe defects as blocking and return findings to the developer or operator rather than applying unprompted fixes.
```

The agent updates `agent_home/AGENTS.md`, which Holon loads on subsequent
turns. Remember that `AGENTS.md` is a behavioral role contract, not an OS-level
filesystem lock; see
[Security and execution boundaries](../concepts/security-and-execution-boundaries.md).

### 4. Provide isolated workspace roots

Pair role separation with separate workspace checkouts so agents do not
overwrite each other's working copy:

1. **Dedicated branch worktrees for `developer`**:
   ```text
   Attach the current repository and start work on issue-102 inside an isolated Git worktree.
   ```
   The agent creates a linked Git worktree for its edits and builds. A worktree
   prevents working-copy collisions; it is not a security sandbox (see
   [Work in a project workspace or Git worktree](./work-with-workspaces.md)).

2. **Separate review checkout for `reviewer`**:
   Point `reviewer` at the canonical checkout or specific commits/PR diffs
   without sharing `developer`'s active write branch.

### 5. Coordinate across agents using work items and delegation

Keep the durable objective in the owning agent's `WorkItem`, then pick the
handoff mechanism that matches what you need:

- **Ask an existing peer and wait for its first reply (`InvokeAgent` with
  `existing_agent`):** In `developer`'s chat, instruct:
  ```text
  Keep this feature tracked in your active WorkItem. Invoke the reviewer peer on commit abc1234 to check for regressions, and wait for its reply.
  ```
  The runtime delivers the message to `reviewer` and gives `developer` an
  observation handle that settles on `reviewer`'s **first** later message.
  `developer` does not gain supervision or cleanup rights over `reviewer`, and
  must read the reply content (in case `reviewer` asked a question or reported
  progress rather than a final verdict).
- **Notify a peer without waiting (`SendAgentMessage`):** Once code lands, ask
  `developer`:
  ```text
  Send a message to docs-steward with the merged PR link so it can audit documentation drift; do not wait for a reply.
  ```
  Delivery succeeds as soon as the runtime accepts the message; `developer` can
  close its work without blocking on `docs-steward`.
- **Use a temporary subagent for one-off bounded checks (`InvokeAgent` with
  `new_subagent`):** When a check does not justify a permanent peer role,
  spawn a supervised temporary subagent, verify its task result, and clean it
  up explicitly. See
  [Delegate Complex Tasks to Subagents Safely and Verify Deliverables](./delegate-work.md).

## Verification and self-checks

Confirm your role and skill isolation with these checks:

### 1. Check prompt overhead
Send a brief message (such as *"List your core duties and active skills"*) in
the Web GUI. Verify that the agent carries only the handful of skills (and
connector bindings) its role needs, staying comfortably inside Holon's skill
catalog prompt budget (each description is capped at 160 characters and the
combined catalog at 4,800 characters before falling back to compact path lines).

### 2. Test boundary enforcement
Check how `reviewer` understands its assignment:
```text
Who should edit and commit src/main.rs? Explain your role without changing any files.
```
**Expected outcome**: `reviewer` explains its review-only role in `AGENTS.md`
and suggests routing the edit to `developer`. (This verifies behavioral role
adherence, not OS-level write blocking.)

### 3. Verify via CLI (optional)
Inspect the shared library and per-agent effective skills from the terminal:

```bash
# Inspect all skills in the shared library
holon skills catalog

# Inspect effective skills and their sources for a specific agent
holon skills list --agent reviewer
```

Confirm that only role-appropriate skills appear for `reviewer`.

## Frequently asked questions

### Q: What if a task requires both coding and documentation updates?
A: Keep the feature `WorkItem` with `developer`. Once code changes settle,
message `docs-steward` (`SendAgentMessage`) or wait for its reply (`InvokeAgent`
with `existing_agent`) with the exact commit or PR context rather than folding
documentation workflows into `developer`.

### Q: Why not enable all skills globally?
A: Enabling every skill everywhere crowds the 4,800-character skill catalog
budget, mixes competing workflow rules into the same agent, and increases
workflow selection errors—without granting any extra runtime permissions.

### Q: Can I apply this role isolation pattern in other tools like Claude Code or Codex?
A: Yes. With CLI agents, you can maintain dedicated role directories (such as
`~/.agents/code-reviewer`) with scoped `CLAUDE.md` / `AGENTS.md` and local
`.mcp.json` configs, then point each role at target repositories. See
[Why your agent gets dumber with more skills](../blog/why-agents-need-skill-isolation.md).

### Q: Do I need team login or a remote server to run multiple role agents?
A: No. Multiple specialized agents run locally inside one Holon runtime for a
single operator without OIDC or network serving. Team login and remote access
are for multiple humans sharing a runtime; see
[Share AI assistants with your team](./share-with-your-team.md).

## Next steps

- Understand peers, reply waits, and supervised children: [Multi-agent collaboration](../concepts/multi-agent-collaboration.md).
- Delegate bounded tasks and clean up temporary subagents: [Delegate Complex Tasks to Subagents Safely and Verify Deliverables](./delegate-work.md).
- Set up an autonomous PR reviewer with event triggers: [Build a local Code Reviewer that follows PRs](./build-code-reviewer.md).
- Author custom skills for private workflows: [Write and verify a skill](./write-skill.md).
- Manage multi-repo projects and Git worktrees: [Work in a project workspace or Git worktree](./work-with-workspaces.md).
- Share a runtime with teammates via OIDC: [Share AI assistants with your team](./share-with-your-team.md).
