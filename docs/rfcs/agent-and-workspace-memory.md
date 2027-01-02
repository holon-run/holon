---
title: RFC: Agent and Workspace Memory
date: 2026-04-28
status: draft
---

# RFC: Agent and Workspace Memory

## Summary

Holon should define memory around durable identity scopes rather than around
provider sessions.

The first memory model has four primary surfaces:

1. `agent_home/AGENTS.md` is the agent's loaded identity and operating memory.
2. Agent-scoped memory under `agent_home` records durable facts about the
   agent itself that are not tied to any workspace.
3. Episode, brief, and work-item evidence is automatically indexed with the
   relevant `workspace_id`.
4. Workspace profile and workspace-scoped generated memory summarize and route
   knowledge for a shared workspace.

This RFC defines the high-level boundaries. It intentionally does not define
the final storage schema, exact file names for all memory artifacts, the search
ranking algorithm, or the complete consolidation pipeline.

## Context

Holon already has three relevant accepted or draft contracts:

- `agent_home` is the agent identity root.
- `workspace_id` and `workspace_anchor` are stable workspace identity, while
  `execution_root` and `cwd` are projections used for tools.
- long-lived context memory already captures working memory and episode memory
  from durable runtime evidence.

The missing layer is the relationship between these pieces:

- what belongs to the agent rather than the workspace?
- what should be automatically loaded?
- what should be searchable but not always injected?
- what should be shared across agents through a workspace?
- how should Holon avoid making a session transcript the memory boundary?

## Goals

- Separate agent identity memory from workspace memory.
- Keep `agent_home/AGENTS.md` as the primary loaded agent guidance file.
- Make workspace identity the durable key for project-scoped recall.
- Index runtime evidence without requiring every message to be re-analyzed by
  a model.
- Support multi-agent use of the same workspace without requiring agents to
  directly edit shared memory files.
- Provide a clear place for workspace profile and generated workspace memory
  without making either one the sole source of truth.

## Non-Goals

- This RFC does not specify a `MemoryWrite` or `Remember` tool contract.
- This RFC does not require LLM-based extraction for every turn or every
  message.
- This RFC does not define vector search or embedding provider configuration.
- This RFC does not define a complete conflict-resolution algorithm for
  generated memory.
- This RFC does not replace the existing long-lived context memory RFC.

## Core Principles

### Memory is scoped before it is searched

Every durable memory item should have an explicit scope:

- agent scope
- workspace scope
- work-item or episode scope
- global or operator scope, if added later

Search may cross scopes, but storage and provenance should not be ambiguous.
The active workspace should be the default search scope for workspace-related
tasks, while agent-scoped memory should remain available across workspaces.

### Instructions are not the same as memory

Holon should treat instructions, memory, and evidence as different kinds of
state:

- instructions guide behavior and may be loaded into prompt context;
- memory summarizes durable facts, preferences, and lessons;
- evidence records what happened and remains available for audit and search.

An item can move between these layers over time, but the runtime should not
collapse them into one file or one prompt blob.

For v0.14 the boundary is:

- `agent_home/AGENTS.md` is loaded durable behavior guidance. It shapes every
  run, but it is not a searchable memory source returned by `MemorySearch`.
- `agent_home/memory/self.md` and `agent_home/memory/operator.md` are curated
  durable memory. They are explicit Markdown memory sources with
  agent-scoped provenance.
- runtime evidence such as briefs, work items, and context episodes is indexed
  as evidence. It can be searched and retrieved, but it keeps runtime-evidence
  provenance and must not be treated as curated durable memory.
- working memory and request projections are model-facing continuity
  projections derived from runtime state. They are not durable memory writes.
- local, turn-local, or provider remote compaction output may bound a request
  window. It cannot silently write or redefine durable memory.

### Workspace identity comes from the runtime

Workspace-scoped memory must be keyed by `workspace_id`, not by a transient
shell cwd, worktree path, or session id.

Managed worktrees and isolated execution roots are projections of a workspace.
They must not create separate workspace memory identities unless the runtime
has intentionally attached a different workspace.

### Generated projections are not the source of truth

Workspace profiles, summaries, and generated Markdown memory are projections.
They should be rebuildable from stronger sources:

- workspace registry entries;
- loaded instruction files;
- repo manifests and docs;
- runtime ledger records;
- briefs, work items, and episodes;
- explicit operator or agent notes.

Ordinary workspace Markdown is not Holon memory merely because it lives under a
workspace root. Agents should inspect workspace files through filesystem tools
or explicit workspace profiles. A Markdown file becomes a Holon memory source
only through a governed memory surface such as curated agent memory, a future
explicit workspace-memory authoring flow, or runtime-indexed evidence with
preserved provenance.

Durable memory writes must be explicit and scoped. A runtime compaction summary,
tool trace, implementation plan, or provider-owned opaque compaction item must
not be copied into curated durable memory unless a future memory-writing
contract names the target scope, authority, and source evidence.

## Memory Surfaces

### 1. Agent identity memory: `agent_home/AGENTS.md`

`agent_home/AGENTS.md` is the loaded durable guidance for one agent.

It should carry:

- role definition;
- responsibilities;
- collaboration style;
- persistent operating habits;
- agent-specific constraints and expectations;
- agent-specific skill usage expectations.

This file is automatically loaded through the instruction-loading contract. It
is the right place for memory that must shape the agent's behavior every time
the agent runs.

It is not the right place for:

- current task progress;
- workspace-specific project facts;
- raw history;
- large experience logs;
- details that should only be recalled on demand.

### 2. Agent-scoped Markdown memory under `agent_home`

An agent may also need memory about itself that is not appropriate for
`AGENTS.md`.

Examples:

- personal long-term notes that are useful across workspaces but should not be
  loaded every turn;
- recurring mistakes or lessons that do not belong to one project;
- durable preferences about how this agent manages its own workflow;
- links to agent-local skills or runbooks;
- summaries of capabilities the agent has learned to use.

An agent may also need durable memory about the operator it works with:

- stable collaboration preferences;
- preferred level of autonomy;
- recurring delivery expectations;
- communication style;
- cross-workspace habits that should not be duplicated into every workspace
  profile.

This memory should live under `agent_home` and be treated as agent-scoped. The
key principle is that this memory belongs to the relationship between one
agent identity and its operator, not to any single workspace.

Phase 1 should use two Markdown files:

```text
agent_home/
  memory/
    self.md
    operator.md
```

`memory/self.md` is for the agent's own durable self model: role lessons,
cross-workspace workflow habits, recurring mistakes, capability notes, and
agent-local operating preferences that are too detailed for `AGENTS.md`.

`memory/operator.md` is for the agent's durable model of the operator: stable
preferences, collaboration patterns, autonomy expectations, communication
style, and cross-workspace rules that should influence future work but are not
mandatory enough to live in `AGENTS.md`.

Curated topics are flat `memory/<topic>.md` files (for example `general.md` or
`release-channels.md`). Stems match `[a-z0-9][a-z0-9_-]{0,63}` in full and
must not begin with a `YYYY-MM` date. Discovery and live reads accept only
direct regular files, never symlinks on the directory or files. Empty files and
unchanged initial templates do not enter search. Additional topics are not
automatically included in the system prompt.

The derived index scans up to 256 directory entries. It reserves the first
slots for self and operator, then selects by ASCII filename order within the
scan, up to 32 files. Projection skips whole files larger than 4 MiB
(`file_bytes`); this does not restrict live reads. It splits on top-level `## ` headings outside backtick
and tilde fences, preserving a nonempty preamble (excluding a leading title)
or a headingless body. Parts contain at most 4,000 Unicode characters, preferring
boundaries outside fences, then lines, then scalar boundaries for long lines.
There is no duplicate whole-file search row. The title and `metadata.heading`
use at most the first 128 Unicode characters of the normalized heading, with
`heading_truncated: true` when shortened. The full heading determines identity.
At 128 parts or 256,000 indexed characters (titles plus bodies) per agent,
indexing stops before the next over-budget part.
These are index limits, not write limits: `quota_truncated` and `quota_reason`
on result metadata indicate partial coverage, not transient `stale_reasons`.

Projection version 2 replaces the old whole-file rows in the derived index,
without a runtime database migration. Incremental repair reconciles the complete
agent Markdown set in one transaction, including confirmed deletions. A failed
directory scan is not an empty set. Unreadable topics retain their last known
rows and leave a durable retry marker; other topics can still be refreshed.
Resumable rebuild uses the same document projection. The daemon also checks
idle agents on its fallback cadence for external edits without outbox events.
Live reads open only the named topic and can report the last scan's coverage.

Only compact, high-priority slices should be loaded by default. The rest should
be searchable and retrievable on demand.

### 3. Workspace-indexed runtime evidence

Holon should automatically index runtime evidence produced during normal work:

- work items;
- work plans;
- briefs;
- context episodes;
- selected user messages;
- selected tool observations;
- verification evidence;
- result closure records.

Each indexed item should carry workspace metadata whenever the runtime can
determine it:

- `workspace_id`;
- `workspace_anchor`;
- `execution_root_id`, when relevant;
- `cwd`;
- work item id;
- episode id;
- timestamp;
- touched paths or artifacts, when known.

This index should use sanitized projections, not raw prompt text. It should
exclude system prompts, developer instructions, tool schemas, secrets, and long
raw tool outputs.

This layer should exist before any LLM-based memory consolidation. It covers
most recall needs cheaply because Holon already records work items, briefs, and
episodes as durable runtime state.

### 4. Workspace profile and workspace-generated memory

A workspace profile is the short, structured summary of a workspace.

It should answer:

- what workspace is this?
- what aliases and repo identity does it have?
- where are the instruction roots?
- what languages, frameworks, manifests, and docs matter?
- which commands are commonly used?
- what high-level conventions or gotchas are known?
- which memory or episode refs should be searched for deeper context?

Workspace-generated memory is a richer, retrievable layer around the profile.
It may contain:

- project-specific lessons;
- repeated failure modes;
- verified workflows;
- workspace-specific user preferences;
- durable decisions that are not already better represented in repo docs;
- pointers to relevant episodes and evidence.

The profile should stay small enough to support routing and prompt projection.
The generated memory may be larger, but should be retrieved on demand rather
than injected wholesale.

## Loading And Recall

### Loaded by default

The default prompt projection should load:

- runtime/base instructions;
- `agent_home/AGENTS.md`;
- workspace-scoped `AGENTS.md` for the active workspace;
- selected working memory and hot turn context;
- compact workspace profile information when relevant and within budget.

The runtime should not load all agent memory, all workspace generated memory,
or all historical episodes by default.

### Retrieved on demand

The following should be searchable and retrievable:

- agent-scoped self memory;
- workspace-generated memory;
- episode and brief index entries;
- work-item history;
- selected ledger projections;
- longer workspace memory notes.

The agent-facing recall surface should prefer one search tool plus one exact
expansion tool. Search applies the active workspace as the default scope and
returns provenance; exact expansion fetches one known source by `source_ref`.

Phase 1 exposes this as `MemorySearch` and `MemoryGet`. `MemorySearch` returns
enough provenance for follow-up (`kind`, `source_ref`, scope, workspace, source
path, title, snippet, score, timestamp, and metadata). `MemoryGet(source_ref,
max_chars?)` returns the same provenance plus bounded exact source text and a
`truncated` flag. The `source_ref` is an opaque handle copied from
`MemorySearch` results, not a file path, skill path, URL, or identifier the
model should construct.

## Indexing Model

The first implementation should be allowed to use inexpensive indexing:

- exact keyword search;
- path and identifier search;
- FTS over sanitized projections;
- workspace-scoped filters and boosts.

The phase-1 implementation uses a rebuildable SQLite FTS5 index under
`agent_home/.holon/indexes/memory.sqlite3`. The index stores Holon-owned memory
records and curated projections only:

- curated `agent_home/memory/<topic>.md` files, including self and operator;
- briefs;
- context episodes;
- work items.

The workspace registry is not a memory source. Registering or updating a
workspace does not enqueue index work, and search and exact reads do not
expose legacy `workspace_profile` projections derived from the registry.
Workspace IDs still scope runtime records that already use workspace visibility.

Tool executions are not a memory source either. Running any tool, including
`ExecCommand`, `ExecCommandBatch`, and `MemorySearch` itself, does not enqueue
index work, so a search result is never re-indexed as its own input. Search and
exact index reads do not return legacy projections of any kind an older runtime
indexed for a tool execution (`tool_command_receipt`, `tool_command_output`,
`tool_execution_output`, and their `*_preview` variants), and a rebuild prunes
them. `MemoryGet` still resolves every
`tool_execution:<id>[:batch_item:<n>]:{cmd,stdout,stderr,output}` ref directly
from the tool execution record.

The derived SQLite index stores both original source text and indexed text.
Search uses the indexed projection, including CJK bigram expansion. `MemoryGet`
uses the original source body, so exact expansion does not leak tokenizer helper
terms into the agent context.

Workspace scoping is source-record owned. Runtime records that can become
workspace evidence, including briefs, context episodes, and work items, persist
their `workspace_id` at write time. Indexing reads that field directly rather
than inferring scope from `workspace_entered` or `workspace_used` events.
An agent without an active workspace entry writes its briefs with the canonical
`agent_home:<agent_id>` id, which is also the default search scope of that
agent.

Normal workspace Markdown such as `README.md`, `docs/`, research notes, issue
drafts, and arbitrary `*.md` files are not indexed by `MemorySearch`.

SQLite's default tokenizer is not enough for Chinese and mixed CJK/Latin text,
so indexed text and query text are expanded with bounded CJK bigrams before FTS
matching.

The SQLite file is derived state. Runtime writes to indexed ledgers mark the
index dirty, successful controlled file writes repair known memory Markdown
paths when they are touched, and `MemorySearch` performs bounded stale repair
before querying. If the index is missing or dirty, it is rebuilt from the
source-of-truth records.

### Bounded rebuild convergence

A full rebuild must be resumable and bounded at every expensive boundary. The
runtime persists one rebuild job per agent, scans each source family with a
keyset cursor, writes only a bounded page in one index transaction, prunes old
documents in bounded pages, and finalizes checkpoints separately. The job and
its seen-document set are derived state in the shared index database, so daemon
restart resumes the current phase instead of restarting an unbounded scan.

Prune pages candidates by document key, not only the documents absent from the
seen set. An all-seen page still consumes the slice budget and persists its
cursor. Healthy FTS removal uses the document-to-rowid map. If that map is
incomplete, `prune_repair` scans FTS rowid candidates in bounded pages before
`prune_repaired` resumes document cleanup; it never repeats an unindexed FTS-key
scan for each stale document.

The legacy `finalize` phase first transitions to `cleanup_pending`, which pages
pending candidates by document key, and then `cleanup_seen`, which removes only
a bounded page of the current generation's seen set. `finalize_commit` publishes
checkpoints, metadata, the monotonic applied cursor, and job completion in one
short index transaction. Existing jobs persisted at `finalize` enter the same
cleanup path after restart.

Maintenance batches release the per-path writer coordinator after each commit,
so queued foreground writers can run before the next batch. Candidate pages are
capped at 64 rows; document/FTS mutation loops also yield at a cooperative
25-millisecond budget. This is not preemption of an individual SQLite statement
or commit, nor a hard wall-clock latency guarantee. The foreground five-second
queue/retry deadline is unchanged.

These bounds cover shared-index writer turns. The `holon-memory-index` crate
coordinates refresh, rebuild completion, and outbox acknowledgment. Runtime
supplies scoped source reads, curated Markdown paths, and its outbox
repository. Best-effort outbox GC runs through that repository after the
index commits the contiguous applied prefix or the rebuild checkpoint.

The rebuild captures the runtime outbox produced watermark at start. Finalize
advances the applied cursor monotonically to at least that watermark and only
acknowledges pending index rows that predate the rebuild. Writes after the
snapshot remain pending for normal incremental consumption. The dirty marker is
consumed when the job starts; a new dirty marker created while the job runs is
not cleared by finalize and therefore schedules another self-heal pass.

An agent with an active rebuild temporarily defers its own incremental drain,
but one bounded slice returns control to the daemon's serial round so other
agents can advance before that rebuild completes. Search remains available over
the mixed old/new derived projection and reports `rebuild_in_progress` plus the
current phase and last-progress timestamp. A daemon watchdog warns while an
individual agent slice is still blocked; it is observability, not an unsafe
attempt to cancel a running SQLite or blocking-thread operation.

LLM extraction should not be required for every message. If Holon adds
LLM-based extraction later, it should be boundary-triggered:

- work item completion;
- episode finalization;
- wait boundary;
- compaction boundary;
- explicit operator request to remember something;
- workspace profile refresh.

This keeps memory costs bounded and avoids turning background memory into a
hidden second full conversation pass.

## Multi-Agent Workspace Sharing

Workspaces are shared host-owned resources. A workspace profile or
workspace-generated memory should not be directly edited by multiple agents at
the same time.

The preferred rule is:

- many agents may produce evidence and candidate memory facts;
- one workspace-scoped consolidation path materializes profile and memory
  projections;
- generated files are rebuildable from underlying evidence;
- conflict handling belongs to consolidation, not ordinary file editing.

This RFC does not define the consolidation lock or job schema, but the design
should preserve the ability to have one writer per `workspace_id` while
allowing different workspaces to consolidate independently.

## Relationship To Markdown

Markdown memory remains useful because it is readable and editable. It should
not become Holon's only memory source.

Recommended posture:

- `agent_home/AGENTS.md` is loaded guidance, not a general memory dump.
- `agent_home/memory/<topic>.md` files should be searched and selectively
  loaded rather than injected wholesale.
- workspace-generated memory may be materialized as Markdown, but should be
  treated as a projection over evidence.
- current task state belongs in work items, briefs, and episodes, not in
  Markdown memory.

If a memory becomes a mandatory workspace rule, it should be promoted to
workspace instructions or repo documentation rather than staying only in a
generated memory note.

## Coverage

This model covers most expected memory needs:

- agent identity and behavior: `agent_home/AGENTS.md`;
- agent-local self knowledge: `agent_home/memory/self.md`;
- operator collaboration memory: `agent_home/memory/operator.md`;
- current and past task evidence: work items, briefs, episodes, and ledger
  projections indexed by workspace;
- project-specific recall: workspace profile plus workspace-generated memory;
- cross-agent workspace reuse: shared `workspace_id`-scoped memory and profile.

The model intentionally leaves advanced features for later:

- explicit memory write tools;
- semantic vector search;
- automatic long-term promotion;
- conflict-aware workspace memory editing;
- retention, decay, and forgetting policy.

## Open Questions

- Should workspace-generated memory be stored only in runtime state, only as
  Markdown, or both?
- When should Holon promote `memory/self.md` or `memory/operator.md` content
  into separate topic files?
- What is the minimum `MemorySearch` result shape needed for agents to cite
  retrieved memory safely?
- Should an explicit `Remember` tool be added in the first implementation, or
  only after indexing and search are stable?
- What token and job budgets should govern any future LLM-based extraction?

## Relationship To Other RFCs

- `agent-initialization-and-template.md` defines `agent_home` and
  `agent_home/AGENTS.md`.
- `instruction-loading.md` defines how agent and workspace instructions load.
- `workspace-binding-and-execution-roots.md` defines workspace identity and
  execution roots.
- `long-lived-context-memory.md` defines working memory and episode memory.
- This RFC defines how those pieces compose into agent-scoped and
  workspace-scoped memory.
