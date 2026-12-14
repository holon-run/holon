---
title: RFC: Skill Discovery and Activation
date: 2026-04-21
status: accepted
issue:
  - 63
---

# RFC: Skill Discovery and Activation

## Summary

Holon should keep skill discovery separate from skill activation.

Phase-1 skill behavior should be:

- file-based and inspectable
- rooted in stable agent and workspace locations
- explicitly activated rather than auto-selected
- preserved across compaction and resume

## Discovery Roots

Agent-scope discovery searches these roots under `agent_home`, in declaration
order:

- `skills`
- `.agents/skills`
- `.codex/skills`
- `.claude/skills`

Workspace-scope discovery is limited to the three hidden compatibility roots:

- `.agents/skills`
- `.codex/skills`
- `.claude/skills`

User-global discovery likewise remains limited to the three hidden
compatibility roots and does not search a bare `~/skills` directory.

Discovery searches agent scope and workspace scope separately. Within one
scope, discovery considers all physically distinct roots. If multiple
configured paths resolve to the same physical directory, it keeps the first
path in the order above and scans that directory only once.

## Root Selection

### Agent Scope

Agent-scoped discovery is rooted under `agent_home`.

### Workspace Scope

Workspace-scoped discovery is rooted under the agent's active
`execution_root`. A canonical projection therefore reads the canonical
workspace, while a Git worktree projection reads that worktree.

Worktree discovery does not merge or fall back to `workspace_anchor`: a skill
removed from the worktree must not reappear from the canonical checkout, and an
untracked canonical skill must not leak into the worktree. Skill discovery
should not drift with shell cwd.

A distinct bare `skills/` root at the workspace root is a distribution
library, not a discovery source: it is available only for explicit installs
and never contributes discoverable skills, regardless of whether the hidden
roots contain valid entries. This filter applies before name precedence and
also governs attachments and the projection of existing activations, so a
distribution skill cannot shadow a same-name skill from another source until
it is explicitly installed. A whole-root alias retains curated visibility
without changing its existing root or skill IDs. The filter does not apply
when AgentHome is the current execution root. The agent skills list API
reports the excluded `skills/` root with reason `distribution_library` in
`catalog_only_roots`; the diagnostic is not shown to the model and does not
register anything in the Skill Library.

This is a compatibility change. Repositories that relied on the previous
implicit fallback — where a bare `skills/` directory was still discovered
while the hidden roots yielded no valid entries — should move the skills they
want discovered into `.agents/skills/`, or link the whole root (or an
individual skill) from one of the hidden roots. Generic role capabilities can
instead be distributed through role templates or imported explicitly with
`holon skills add` and `holon skills enable`.

Skills created or changed during a turn become available on the next runtime
skill-view or prompt-context build; Holon does not mutate an already-built
system prompt.

Agent-scoped detail lookup uses the target agent as execution-root/version
context:

`GET /agents/{agent_id}/skills/{skill_id}`

Skill content is not an agent isolation boundary. A caller with remote-access
permission may read another public agent's effective skill detail, while each
agent's own catalog and prompt still load only its active execution root.

## Catalog Precedence

When multiple scopes provide a skill with the same declared name, the catalog
keeps the highest-precedence entry:

1. workspace
2. agent
3. user-global

This precedence only selects the effective skill catalog entry. Skill content
does not gain authority over system, developer, or operator instructions.

## Visibility Rules

- agent scope may expose user-level skill libraries to the default agent
- workspace scope may expose project-local skills
- discovery does not imply activation

## Activation Model

Phase-1 activation should be explicit and inspectable. Discovery alone only
means a skill's catalog metadata is available to prompt context; it must not
emit activation events or mark the skill active.

Holon records one user-visible activation event, `skill_activated`, when a
discovered skill is touched in a way that loads or uses the skill:

- which skill ids were activated
- which skill name was activated
- which path triggered activation
- which `SKILL.md` entrypoint the activated skill came from
- whether activation came from agent scope or workspace scope
- why the skill was loaded (`read_skill_md`, `run_skill_script`, or the
  reserved `prompt_injection`)
- the turn index and current run id when available

In the event payload, `path` is the triggering path. For
`load_reason=read_skill_md`, it is the discovered `SKILL.md`. For
`load_reason=run_skill_script`, it is the matching `scripts/*` path when the
runtime can identify one, otherwise the skill's `scripts` directory.
`entrypoint_path` always points at the skill's `SKILL.md`.

The v1 runtime monitors:

- tool reads of a discovered skill's `SKILL.md`
- successful shell commands that reference a discovered skill's `SKILL.md`
- successful shell command-batch items that completed and reference a
  discovered skill's `SKILL.md`
- successful shell commands, including completed command-batch items, that reference
  `scripts/*` under a discovered skill root

Successful turn completion promotes current `turn_active` skills to
`session_active` in state only; it does not emit a second user-visible
promotion event.

## Prompt And Resume Behavior

Activated skills should contribute guidance through normal prompt assembly and
should survive compaction and resume as durable activation records.

## Remote GitHub Acquisition

Skill acquisition and the two Rust template acquisition paths share an internal
GitHub foundation for authentication, thin blocking/async HTTP adapters, and
typed upstream rate-limit classification. Discovery, package/ref selection,
archive extraction, registry state, and credential-profile loading remain in
their respective business modules; the shared module does not depend on them.

Authentication is resolved once per operation, without a permanent token cache:

- Skills and blocking template tarballs: `GITHUB_TOKEN`, then `GH_TOKEN`.
- Async templates: an explicit credential profile, then `HOLON_GITHUB_TOKEN`,
  `GITHUB_TOKEN`, and `GH_TOKEN`.
- A non-empty configured or environment token that is invalid as an HTTP header
  stops credential fallback and selects anonymous access; lower-priority tokens
  and `gh` are not tried.
- Empty values are skipped. When no configured token is available, all three
  paths may use `gh auth token -h github.com`, non-interactively with a five-second
  deadline and child-process cleanup. Missing, unsuccessful, empty, or invalid
  output permits anonymous public access. An HTTP authentication failure never
  triggers token replacement or another attempt.

The blocking `gh` fallback uses Unix nonblocking pipes, covering the current
Linux and macOS release targets. Non-Unix blocking callers retain environment
authentication and anonymous access, without launching `gh`.

Authorization headers are sensitive. Requests attach credentials only to the
configured GitHub API origin or validated HTTPS raw GitHub downloads; redirects
must not forward them to unrelated hosts. Skill downloads retain their existing
`raw.githubusercontent.com` allowlist. The module does not introduce a new
production skill API-base override or expand credential-profile access.

API failures capture status and rate-limit headers before reading bounded error
bodies. A `403` with zero remaining quota or an explicit GitHub primary/secondary
rate-limit message, and any `429`, produce a common typed rate-limit source.
An ordinary `403`, a `Retry-After` header alone, or rate-limit wording in an
unrelated raw-file response is not sufficient. Malformed or absent deadlines
are ignored. No automatic retries or extra discovery probes are introduced.
Typed limits survive contents-to-tree fallback and template ref probing; they
must not be replaced by "not found" or "no valid ref" failures.

HTTP boundaries project upstream limits as `429`, with
`remote_skill_rate_limited` for skills and `github_rate_limited` for templates.
The compatible `ok/error/code/hint` envelope adds `retryable=true` and allowlisted
status, authentication-source, limit-kind, and optional waiting-deadline scalars.
Recovery hints prefer Retry-After, then an absolute UTC reset time, otherwise
waiting without a promised deadline. Only anonymous access suggests configuring
a daemon-visible token or authenticated `gh`. Public limit errors never include
upstream bodies, token material, or `gh` output. Other failure codes and statuses
remain unchanged; CLI operational errors still exit with code 1.

Unclassified remote skill archive failures retain typed archive context and the
original source chain rather than impersonating an installer subprocess failure.
Their public summaries include a bounded, single-line, redacted package and cause.
Only typed request timeouts and connection failures are retryable; unclassified
I/O, invalid archives, and archive safety/size limits are not assumed transient.
Hints identify network recovery versus local-resource or source-content checks.
This metadata does not introduce automatic retries or additional requests.

For these failures, new-subagent admission keeps `agent_invocation_failed` and
the failed task ID, while preserving the archive summary, retryability, and hint
in tool and failed-task diagnostics. HTTP keeps `502/remote_skill_install_failed`,
the package and empty exit status/stdout compatibility fields, with only a safe
cause in stderr plus explicit retryability and recovery hint. Existing typed
HTTP, rate-limit, and legacy installer status/timeout mappings remain unchanged.

## Related Historical Notes

Supersedes and absorbs:

- `docs/archive/skill-discovery-and-activation.md`
