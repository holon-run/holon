---
title: RFC: Unified Agent Identity, Relations, And Message Delivery
date: 2026-09-06
status: draft
---

# RFC: Unified Agent Identity, Relations, And Message Delivery

## Summary

Holon should treat every agent as the same addressable runtime object.

`public agent` and `private agent` should no longer be product-level identity
classes. A subagent is an agent with explicit lineage, supervision, durability,
lifecycle attachment, and policy relations. It is not a hidden or lesser
runtime species.

The first agent-facing native tool surface should separate three operations
that are currently combined by `SpawnAgent` or hidden behind invocation:

1. `CreateAgent` creates an independently managed agent identity.
2. `SendAgentMessage` durably admits one asynchronous message to an existing
   authorized agent.
3. `InvokeAgent` is a convenience operation: for `existing_agent` it sends a
   message and returns a message-arrival wait handle; for `new_subagent` it
   creates a supervised child and returns a result-bearing task handle.

The runtime uses one internal `AgentMessageDeliveryService` for
`SendAgentMessage`, existing-agent invocation, operator ingress, and future
protocol adapters. None of those surfaces may create a private queue path.

Every adapter must call the same application service. Native runtime tools must
not fork the CLI to implement runtime semantics.

Message delivery is not synchronous RPC. Acceptance means that Holon durably
admitted one message under an identity-lifecycle fence. It does not mean that a
turn completed or that the target produced a result. A message-arrival wait
handle means only that a later message from the selected agent reached the
caller's durable inbox boundary; it does not represent business completion.

This RFC also defines the migration away from:

- `AgentVisibility::{Public, Private}` as an identity classification;
- `AgentOwnership::{ParentSupervised, SelfOwned}` as a bundled lifecycle model;
- `AgentProfilePreset::{PrivateChild, PublicNamed}` as a combined
  create/delegation/capability contract; and
- `SpawnAgent` as the agent-facing surface for creation and delegation.

## Status And Precedence

This RFC is the proposed parent contract for agent identity, agent relations,
and cross-agent message admission.

It preserves:

- the canonical create commit and bootstrap-repair boundary from
  `agent-create-contract.md`;
- the distinction between `Agent`, `WorkItem`, `Task`, and `Waiting` from
  `agent-control-plane-model.md`;
- the bounded delegation and workspace-isolation rules from
  `agent-delegation-tool-plane.md`;
- the asynchronous task and continuation model from
  `agent-actor-invocation-model.md`;
- the `Active -> Deleting -> Deleted` identity lifecycle and tombstone rules
  from `agent-deletion-lifecycle.md`;
- provenance, authority, and admission rules from
  `default-trust-auth-and-control.md`; and
- the tool-plane layering rules from `tool-surface-layering.md`.

When this RFC is accepted, it supersedes these narrower claims:

- `public versus private` is a primary agent lifecycle axis;
- a profile preset determines identity visibility or lifecycle ownership;
- every accepted message to an agent necessarily creates a result-bearing
  actor invocation task;
- `private_child` and `public_named` are the canonical product vocabulary; and
- `SpawnAgent` is the canonical long-term surface for both independent creation
  and supervised delegation.

Historical RFCs remain useful records. Their conflicting terms become legacy
implementation descriptions rather than the current target contract.

## Problem

Holon's current implementation has one underlying agent runtime, but its public
shape bundles several independent decisions:

```text
AgentKind
  default | named | child

AgentVisibility
  public | private

AgentOwnership
  self_owned | parent_supervised

AgentProfilePreset
  public_named | private_child
```

The preset then selects creation behavior, supervision, cleanup ownership, tool
families, result shape, and whether the agent appears as independently
addressable.

This creates four problems.

First, product vocabulary does not match the runtime object model. A supervised
child already has an agent ID, AgentHome, state, messages, tasks, and lifecycle,
but `private` suggests that it has no independent identity or operator-facing
entry.

Second, unrelated policy is inferred from names. Visibility, peer messaging,
operator discoverability, cleanup, persistence, and capability packages must be
able to evolve independently.

Third, `SpawnAgent` mixes two state machines. `private_child` means delegated
work with a supervising task, while `public_named` means independent creation
without a task handle.

Fourth, cross-agent messaging has no dedicated admission contract. Reusing
create or invocation to send a message obscures provenance, lifecycle fences,
idempotency, and result semantics.

## Goals

- make every live agent a first-class, addressable identity;
- represent subagents through explicit relations rather than a private class;
- show subagents in an operator-visible tree with independent detail and
  conversation entry points;
- keep operator discoverability separate from peer-agent authorization;
- separate independent create, pure message delivery, message-arrival waiting,
  and supervised child result settlement;
- define an asynchronous, durable, idempotent delivery receipt;
- linearize message admission against stop and delete lifecycle state;
- preserve immutable origin, trust, authority, and causation evidence;
- keep one core service per operation behind all adapters;
- migrate existing records without changing agent IDs, history, lineage,
  supervision results, or deletion tombstones; and
- remove agent-facing `SpawnAgent` when `CreateAgent` and `InvokeAgent` are
  introduced, without a versioned tool compatibility window.

## Non-Goals

- synchronous agent RPC;
- treating message acceptance as task completion;
- defining `Reply`, required-response, business-final, or runtime-owned
  request/result correlation semantics for peer messages;
- replacing `WorkItem`, `Task`, `Waiting`, or continuation semantics;
- making all CLI commands provider tools;
- implementing native tools by spawning `holon` CLI processes;
- granting peer-agent access because an agent is visible to the operator;
- arbitrary per-message tool capability changes;
- redesigning templates, skills, model precedence, or workspace projection;
- defining purge or historical evidence erasure;
- federated identity or remote A2A transport; or
- removing every legacy field in the first implementation change.

## 1. Canonical Agent Identity

Every agent has one stable technical identity:

```text
AgentIdentity
  agent_id
  display_name?
  identity_lifecycle
  created_at
  deleted_at?
```

`agent_id` is the canonical routing and audit key. A display name may be
resolved by an authorized adapter, but receipts and durable evidence always
record the resolved `agent_id`.

The canonical identity does not contain `public` or `private`.

`default` remains a deployment/configuration role: one active agent may be the
configured default ingress target. It is not a separate runtime species.

`child` becomes a derived relation:

```text
is_child(agent) = agent.lineage_parent_agent_id is not null
```

It must not independently decide visibility, lifetime, tools, or message
authority.

## 2. Orthogonal Agent Relations

The runtime should represent the following axes independently.

Canonical relation and policy state is stored as normalized, versioned records
rather than additional bundled identity classification columns. The canonical
agent detail may flatten the current records into one projection, but lineage,
supervision, lifecycle attachment, durability, capability policy, and message
policy retain independent state transitions and audit history.

### 2.1 Lineage

```text
AgentLineage
  child_agent_id
  parent_agent_id
  created_at
  creation_cause
```

Lineage is the durable historical parent-child relation used to build the
operator tree. It does not by itself grant control or message authority.

A canonical agent has at most one lineage parent. The first implementation
treats that edge as immutable historical provenance.

A child keeps its lineage if it later becomes independently managed. Reparenting
is outside the initial scope.

### 2.2 Supervision

```text
AgentSupervision
  supervision_id
  supervisor_agent_id
  child_agent_id
  delegated_from_work_item_id?
  state
```

Supervision is an active lifecycle-management relation. It defines:

- who may stop or delete the supervised child;
- who must resolve the child's lifecycle before supervision closes; and
- which parent-owned WorkItem or task created the obligation when available.

Invocation result routing, follow-up correlation, and task completion belong to
the separate `ActorInvocation` task. Lineage may outlive supervision.
Supervision must not be reconstructed only from lineage or invocation history.

The Web GUI's conversation return link uses resolved canonical supervision in
`active` or `cleanup_required` state, not legacy identity labels or creation
lineage. It verifies that the supervisor is an existing active identity before
offering navigation; missing or inaccessible supervisors do not block the
child's conversation. A historical `default` parent is not remapped to the
current default route, which may point to an unrelated agent. Closed or
unresolved supervision does not produce a return link.

The first implementation allows at most one active lifecycle-owning supervision
relation for a child. Additional observers may hold task or agent references,
but they do not become lifecycle supervisors.

If a supervisor crashes, persisted supervision remains the source of truth and
the parent may resume its decision after recovery. If a supervisor is deleted
while an attached child remains live, the child enters an explicit
`cleanup_required` posture for authorized operator or recovery handling. The
runtime must not silently promote or delete the child.

#### Direct supervision discovery

`ListSubagents` is the model-facing discovery query. Its caller is bound by the
runtime; there is no supervisor override. Membership comes from the latest
canonical direct supervision in `active` or `cleanup_required` state and an
existing, non-deleted child identity. Running, retained, stopped and
cleanup-blocked children remain discoverable. Creation lineage, past
invocations, independent agents, other supervisors and closed edges do not
grant visibility. This is neither a global browser nor a recursive tree.

The result contains `subagents`, the effective `limit`, and `next_cursor`
(`null` on the last page). Each entry contains `agent_id`, `incarnation`,
`supervision_state`, `identity_status`, committed `runtime_status` (`null`
when unavailable), and `invocation_task` (task ID and scalar status, if known).
The query reads scalar committed projections, not full child summaries, task
bodies, outputs or historical evidence. `GetAgent` and `TaskStatus` retain
their separate detail responsibilities. Listing does not load or wake children,
consume results, prove business completion or alter supervision/readiness.
The runtime bridge preserves the supervisor's publication-readiness barrier.

`limit` defaults to 20 and must be in `1..=100`; out-of-range values are errors.
Pages use stable ascending `agent_id` keyset ordering. An opaque, versioned
cursor binds the runtime ID, caller ID/incarnation and the last child's
ID/incarnation/supervision edge/revision. Every continuation rechecks current
visibility, including its anchor. Malformed, foreign and stale cursors fail
explicitly; callers restart without a cursor when an anchor has disappeared
or changed. A cursor is not authorization. An unchanged relation set traverses
without duplicates or omissions; concurrent changes are observed per page,
not as a cross-page historical snapshot.

`include_cleanup` defaults to false. Enabling it only adds `cleanup` diagnostics
and never filters members. The first database blocker is current; the optional
`observed_since` comes from the last matching identity/supervision observation
and can lag activity. These are incomplete hints, not deletion eligibility,
advice or authority. `DeleteAgent` still independently checks incarnation,
supervision, execution, files and worktrees.

Only `ListSubagents` is advertised to models. The historical
`ListSubagentCleanup` spelling remains a hidden dispatch alias to the same
query contract; stored calls and results keep their original names and bodies.
There is no second cleanup-only discovery semantics.

### 2.3 Durability

Initial values:

```text
AgentDurability
  persistent
  ephemeral
```

Durability describes the intended retention of the live agent identity after
its initiating work closes. It does not bypass the deletion lifecycle.

### 2.4 Lifecycle Attachment

Initial values:

```text
AgentLifecycleAttachment
  independent
  supervision_attached
```

An independently managed agent is stopped or deleted through its own lifecycle
surface.

A supervision-attached agent has a parent-owned lifecycle decision. Completing
or accepting one invocation does not stop or delete the agent. The parent must
explicitly choose a canonical lifecycle action:

- keep the child available for another invocation, leaving supervision active
  and the cleanup obligation unresolved;
- stop the child through the canonical stop lifecycle while retaining active
  supervision and the unresolved cleanup obligation; or
- delete the child through the canonical deletion job, fence, and tombstone
  model, closing supervision as deletion completes; or
- explicitly promote the child in place (`holon agent promote <agent_id> [--name <name>]`),
  atomically closing the active supervision edge (preserving parties,
  incarnations, closing timestamp, and `promoted` reason for auditability),
  removing its cleanup obligation and derived supervising-parent grant, and
  transitioning the same identity to `SelfOwned + Persistent + Independent`.

Neither keep/reuse nor stop is a supervision-closing transition. A kept child
remains available for invocation. A stopped child remains `ephemeral` and
`supervision_attached`; the parent retains lifecycle authority and may
explicitly start it for later reuse or delete it. The supervision relation and
cleanup obligation remain active in both cases.

Deletion completion and the combined atomic in-place promotion transition
(`ParentSupervised + ephemeral + supervision_attached` -> `SelfOwned +
persistent + independent`, closing the active supervision edge in one
transaction) are the only transitions that close supervision for an attached
child. Standalone detach without persistence (leaving an unowned ephemeral
agent), supervision transfer, automatic promotion, and reverse demotion remain
disallowed.

Promotion requires the target to have no live execution, in-flight invocation,
or unsettled task result (rejecting without cancelling work, settling on the
caller's behalf, or queueing an automatic promotion), preserves `agent_id`,
`incarnation`, `lineage`, `AgentHome`, conversation history, memory, WorkItems,
workspace bindings, capability policy, and non-derived message policy rules,
and leaves any supervised children of the promoted agent intact under the
promoted agent's own supervision.

The runtime persists the unresolved cleanup obligation and executes the chosen
transition. Stopping does not satisfy that obligation or transfer lifecycle
ownership. It must not infer deletion merely because an invocation task became
terminal, and it must not use a second archive-only lifecycle.

The persisted task recovery contract makes that choice explicit:
`ActorInvocation`, including `InvokeAgent(new_subagent)`, uses `retain`, while
the legacy one-shot `ChildAgentTask` uses `delete_on_terminal`. Only the latter
may atomically admit a canonical deletion job with terminal task/result
settlement, and only when the resolved lineage, supervision, durability, and
lifecycle-attachment records match that parent task. A terminal notification
without this disposition never implies deletion.

The default delegated child is:

```text
durability = ephemeral
lifecycle_attachment = supervision_attached
```

Giving that child an operator-visible entry does not detach it or make it
persistent. `ephemeral` expresses the parent's retention intent and cleanup
obligation; it is not an automatic task-completion deletion trigger.

### 2.5 Capability And Message Policy

Capability policy answers which stable tool families an agent may use.

Message policy answers which principals may send messages to the agent.
Discovery is separate. Admission evaluates these grants:

- authenticated operator control (including cross-node message admission);
- supervising parent;
- same-instance peer messages and invocations within one trust domain;
- explicitly authorized peer agents;
- external ingress bindings; and
- future scoped runtime capabilities.

Capability and message policy are not identity visibility.

The first migration may still use internal named packages. It must not preserve
`private_child` or `public_named` as the canonical policy model.

The initial send policy is:

| Caller evidence | Initial send decision |
|---|---|
| authenticated operator control with `agent.message.send` scope | allow unless an applicable explicit deny exists |
| active supervising parent using the supervision follow-up route | allow while that supervision remains active |
| local peer (including a lineage parent without active supervision) using `agent_message` or `agent_invocation` | allow a deliverable target by default unless an applicable explicit rule overrides it |
| any other peer-agent message | deny unless an explicit scoped allow exists |
| configured external ingress binding | allow only within that binding's target and content scope |
| any other caller | deny |

Lifecycle fences and authenticated namespace resolution run before policy
grants. Within message policy, an applicable explicit deny wins over derived or
explicit allow. A narrower principal, target, route, or ingress-binding rule
wins over a broader rule; equally scoped conflicting rules resolve to deny.
Operator control may change policy through a separate authorized management
operation, but message admission does not silently bypass an explicit deny.

An agent with the corresponding tool chooses whom to contact and how. For
example, if B supervises C and D, then independent A, sibling D and E from
another tree can each contact C directly. C can reply directly. Neither
durability nor lifecycle attachment restricts these routes. A wakeable sleeping
child can run again, consuming compute and tokens; idempotency, loop guards
and resource limits still apply. Send returns admission only. Existing-agent
invocation adds a caller-owned message wait, not a claim on C's work.

The runtime binds the sender and preserves origin and trust. Neither IDs,
declared callers nor message text confer operator authority, tools, supervision,
stop or cleanup rights. A supervisor uses its validated follow-up route, never
a peer fallback on denial. Closing supervision removes that grant, not lineage.
Local defaults do not apply to external bindings or cross-node declarations.
New receipts record `local_peer_message` or `local_peer_invocation`; historical
`persistent_independent_peer_*` evidence retains its original meaning.

## 3. Operator Tree And Independent Entry

Authenticated operator projections should expose active agents as a tree:

```text
root-agent
├── research-agent
├── implementation-agent
│   └── test-agent
└── review-agent
```

The tree is built from lineage records, not from a public/private filter.

Each visible node has an independent detail entry that can expose, subject to
existing retention and authorization rules:

- identity and lifecycle;
- parent and child lineage;
- active supervision;
- current scheduling posture;
- WorkItems and tasks;
- conversation/message history;
- artifacts and evidence;
- capability and message-policy summaries; and
- workspace projection.

The ordinary tree hides `Deleted` identities. Historical lineage, task
evidence, deletion jobs, and tombstones remain queryable through their
authorized historical surfaces.

Operator visibility does not imply peer visibility. Local peer delivery is
independent of tree visibility and grants neither enumeration nor other routes.

## 4. Operator Interaction With Subagents

An authenticated operator may send a direct message to an active subagent.

That message is admitted as operator-origin input. It must not be relabeled as:

- a parent follow-up;
- a delegated-task continuation; or
- a child task result.

The envelope may include an explicit, validated correlation to an
`ActorInvocation` task, WorkItem, or prior delivery. Correlation does not change origin or
authority.

A direct operator message does not complete, replace, or implicitly reopen the
parent's invocation task. Any effect on delegated acceptance remains explicit
in the task protocol.

If a supervision-attached ephemeral child has entered deletion, cleanup, or
tombstoned state, a direct message is rejected by the same lifecycle fence as
all other ingress.

### Existing HTTP control adapter

Authenticated `POST /api/control/agents/{id}/prompt` admits operator input to
active private children as well as public agents. It uses the canonical message
delivery service, including policy and transactional lifecycle fences, even when
the client omits `client_request_id`. Keyed retries, attachments, operator origin,
authority and interject priority keep their existing contract. Stopped agents are
not implicitly started. This does not grant external ingress or peer access,
change supervision, or settle the parent's task. Conversation/state/task reads
remain non-activating.

Clients may supply `expected_incarnation` on control prompts. Canonical queue
admission compares it with the target identity inside the admission transaction,
before idempotency replay; a mismatch returns HTTP 409 with
`code=agent_incarnation_mismatch`. Omitting it preserves legacy behavior.

Task lists, state bootstrap tasks and task detail expose optional `target` with
`kind` (`child_agent` or `agent_message_wait`), `agent_id`, and `incarnation`.
The target is persisted when the invocation's identity is established; read
projections never replace its incarnation with the current identity. Legacy
references omit incarnation and must be shown as historical/unknown, not silently
linked to a new incarnation with the same id. A task is a discovery reference to
an agent conversation, not an exclusive conversation log or a retention pin.

The Web GUI pins a loaded conversation to its resolved incarnation. Controller
scopes and persistent caches include that incarnation, and decoded conversation
responses and stream items are checked against the identity before they enter
the controller. With `agents.conversation-incarnation.v1`, the server captures
the identity in the same SQLite snapshot as the data and the SDK validates
HTTP/304 headers and every SSE frame locally. The pinned stream terminates on
replacement/deletion; cursors are incarnation-scoped. Without this exact
capability the GUI retains strict post-decode identity requests. See the
[conversation protocol](conversation-read-model.md#incarnation-bound-delivery-2026-10-16).
Identity replacement or removal stops automatic retries and
clears the controller's cached presentation. A task link to an older incarnation
never silently switches to the replacement's conversation.

`GET /api/agents/{id}/tasks` remains active-only by default. Optional
`status=terminal` returns the most recently updated terminal tasks for that owner,
newest first, with a default and hard maximum of 20; `limit=0` returns no records.
It does not consume results or fetch task output.

## 5. Agent-Facing Operations And Internal Delivery

### 5.1 `CreateAgent`

`CreateAgent` creates an independently managed agent through the canonical
create service.

Default relation values:

```text
lineage_parent_agent_id = null
supervision = none
durability = persistent
lifecycle_attachment = independent
```

Creation and first initialization remain separate internal steps. The canonical
create receipt and post-commit bootstrap/repair contract remain authoritative.

An optional initial message is part of the create request for a new identity.
It is bootstrap input, does not create a result-bearing task, and must never
turn an already-existing identity into a message target. A caller that needs a
terminal brief uses `InvokeAgent`.

### 5.2 `SendAgentMessage`

`SendAgentMessage` admits one message to an existing authorized agent. It
returns a delivery receipt, not a task handle, and never waits for a response.

The runtime binds the caller agent identity, origin, authority, turn, task, and
WorkItem provenance. The caller supplies only the target and content. A stable
tool-call idempotency key may be supplied by the adapter, but it is not a
business correlation identifier and is never interpreted as a required reply.

Two independent sends remain two deliveries even when their content is equal.
Retrying the same durable tool call reuses its idempotency key and must not
enqueue a duplicate delivery.

The recipient responds, when appropriate, by calling `SendAgentMessage` back to
the sender. There is no `Reply` operation and no requirement to carry a waiting
handle, request id, final flag, or result slot.

`SendAgentMessage` messages do not carry a runtime reply expectation.

### 5.3 `InvokeAgent`

`InvokeAgent` remains an asynchronous convenience operation with an explicit
target union, but its handle semantics depend on the target kind.

The target is an explicit discriminated union:

```text
existing_agent
  agent_id
  reply_timeout_ms? (default 1800000; 0 means unlimited)

new_subagent
  create_spec
```

For `existing_agent`, invocation does not create, reconfigure, reparent,
detach, or acquire lifecycle authority over the target. It persists an
`AgentMessageWait` task, sends one message through
`AgentMessageDeliveryService`, and anchors the wait boundary to that request's
durable delivery row. Explicit replies retain the compatibility rule: the first
later accepted message from the selected sender after the boundary may satisfy
multiple waits. A second, runtime-derived channel can return the final brief of
the execution that processed this exact request. Neither channel proves business
success, WorkItem completion, or target lifecycle completion.
Acceptance atomically binds the delivery, boundary and target incarnation to
the task before the receiver may consume the request. Recovery reuses that
binding; a missing accepted binding is not permission to resend business work.

The runtime-owned envelope for this path also carries a reply expectation with
the waiting task, request message, and delivery identifiers. The recipient sees
this expectation in the runtime `current_input` context, separately from the
message body, with an instruction that the sender is waiting for a reply.
Explicit `SendAgentMessage` remains preferred. If the recipient forgets it,
normal execution settlement may atomically persist a reply obligation carrying
its existing, nonempty final brief. This is runtime-derived content, not a fabricated
`SendAgentMessage` delivery. It retains the request/task/delivery, caller and
target incarnations, consumed input, canonical execution/turn, final assistant
round and brief references. The runtime never uses the agent's latest brief,
progress, internal output, or another request's answer.

Fallback is fail-closed: the settled execution must have one input and one
authenticated reply route for that input, a normal reply or completed-WorkItem
outcome, and one attributable final result brief linked to its operator-visible
agent-response round. Wait/continuation, failure, cancellation, replacement,
empty output, and ambiguous/multiple inputs or routes are not fallback replies.
Historical requests without caller-incarnation evidence retain explicit-only
reply behavior. A replay must independently satisfy the same binding checks.

A provider fallback may carry that unique request through runtime recovery
envelopes, but only when the canonical provider-recovery resolver proves the
entire predecessor chain and its original consumed delivery. Every source turn
and the final turn must contain only that request and the chain's infrastructure
envelopes, under the same execution owner. The final brief belongs to the current
recovery execution; the consumed request remains bound to its original execution.
Missing, forged, cyclic, ambiguous or mixed-business-input lineage fails closed.
This does not authorize replies across WaitFor or business continuations, or
select the agent's latest brief. Interrupted recovery reentry is not inferred.

An immutable per-task reply outcome arbitrates accepted explicit replies,
derived brief replies and timeout under the runtime DB writer transaction.
An already accepted eligible explicit reply wins over a proposed fallback.
The fallback outcome, its immutable content message and responding execution's
normal settlement commit atomically as a durable outbox. The existing message
wait monitor publishes the final text in the task result, committing the
terminal task, result and caller queue admission atomically. It does not enqueue
the derived content a second time as an independent caller input.
Retry/restart reuses the same outcome and message identity. A committed timeout
or terminal task fences later fallback. Explicit messages sent afterwards still
deliver normally, but cannot reopen that task or consume its result twice.
No model round or internal reminder is added to repair a missed reply.

New `existing_agent` calls accept `target.reply_timeout_ms`, defaulting to
30 minutes; `0` explicitly requests unlimited waiting. The absolute
`reply_deadline_at` is persisted once at task creation, including recovery before
request admission. Recovery never refreshes it. Historical tasks without this
field retain unlimited waiting; the new default is not applied retroactively.
At expiry, absent an explicit reply accepted by the deadline or an already
committed final-brief outbox, the wait becomes `Failed` with structured
`failure_reason: reply_timeout`. Read/write failures retain recovery
responsibility rather than being interpreted as no reply. Timeout closes only
the wait: it neither stops the target nor retries the business request.

For `new_subagent`, the same application-level operation:

- creates one agent identity;
- establishes parent-child lineage;
- establishes parent-owned lifecycle supervision;
- applies the default ephemeral, supervision-attached lifecycle policy; and
- admits the initial invocation message.

`new_subagent` returns the result-bearing `ActorInvocation` task handle used by
the existing child supervision and task-result settlement contract. Delegation
remains bounded. Workspace/worktree selection remains an execution projection
property governed by the delegation contract.

Both variants return the target `agent_id`, whether it was created by this
request, and a typed `TaskHandle`. The handle's `task_kind` distinguishes
`agent_message_wait` from `actor_invocation`; callers must not interpret a
message wait as child-task completion.

The parent may later invoke the same child through `existing_agent`. Completing
that message wait closes only the wait handle; it does not close supervision,
stop shared work, or delete the child.

### 5.4 Internal Agent Message Delivery

`AgentMessageDeliveryService` targets an existing agent identity. It does not
create, reconfigure, reparent, detach, or change the model of that agent.

The internal operation returns a delivery receipt, not a task result. It is
used by `SendAgentMessage`, `InvokeAgent(existing_agent)`, operator ingress, and
runtime adapters that have an explicitly authorized route.

A caller that needs business completion owns that interpretation above the
message layer through its own WorkItem, protocol, or application state. The
runtime does not infer completion from recipient turns, waits, later messages,
or lifecycle state.

### 5.5 Delegation Decision Guidance

The shared agent-tool prompt guidance defaults to direct execution. Creating or
invoking another agent is justified by a concrete benefit, not by a requirement
to use subagents:

| Situation | Default decision |
| --- | --- |
| Small serial change or ordinary few-file investigation | Complete it in the current agent. |
| Independent modules with useful parent work and non-conflicting resources | Delegate a bounded branch and advance the other branch in parallel. |
| Distinct specialist role/tools/environment, or a large investigation needing context isolation | Prefer a suitable authorized specialist, or create a context using the relevant template when warranted. Merely missing a skill guide calls for loading it locally. |
| Independent review of a focused question | Define the expected independent perspective and time/token budget; agent review does not replace human approval. |

Before delegation, the handoff or work record identifies the benefit,
deliverable and acceptance criteria, known evidence and unresolved questions,
parent-side parallel work (or the concrete non-parallel reason), and ownership
or serialization of shared files, Cargo/builds, and other contended resources.
Parents should not redo assigned exploration without a concrete evidence gap,
contradiction, changed state, or an explicitly scoped independent review.
Integration, verification, follow-through, and supervised-child cleanup remain
the delegating agent's responsibility.

Waiting remains valid for unavailable dependencies, shared-resource
serialization, or justified specialist/review results when no useful independent
work remains. The guidance does not require unrelated busywork, repeated
commands, or treating wait counts as evidence of inefficiency.

This is a prompt-level decision rule, not a new scheduler gate, required tool
field, capability grant, or reason to stop existing tasks. Message provenance,
authorization, task-result/WaitFor semantics, and supervision boundaries remain
unchanged. Prompt regressions verify guidance delivery; they do not establish
an efficiency improvement. Behavioral evaluation needs comparable task samples
with end-to-end time, duplicated commands, rework, model cost, and parent/child
deliverables, rather than child or wait counts alone.

## 6. Message Delivery Request

The core request is:

```text
AgentMessageSendRequest
  target_agent_id
  content
  client_idempotency_key
  correlation?
  requested_priority?
```

Trusted runtime context supplies:

```text
AgentMessageCallerContext
  caller_principal
  caller_agent_id?
  origin
  delivery_surface?
  admission_context?
  authority_class
  trust?                 # compatibility projection only
  ingress_binding?
  current_turn_id?
  current_task_id?
  current_work_item_id?
```

Caller-controlled fields must not be able to override trusted caller context.
In particular, a sender cannot claim operator origin, copy a stronger authority
class, or manufacture parent-supervision provenance.

The admitted target envelope durably preserves:

```text
AgentMessageEnvelope
  delivery_id
  caller_principal
  caller_agent_id?
  target_agent_id
  origin
  delivery_surface?
  admission_context?
  authority_class
  trust?                 # compatibility projection only
  correlation_id?
  causation_id?
  admission_evidence
```

Caller execution identifiers are provenance, not target execution bindings.
`current_turn_id`, `current_task_id`, and `current_work_item_id` remain in the
durable caller context and must not populate the target message's `turn_id`,
`task_id`, or `work_item_id`. The target runtime allocates its own turn and
derives any task or WorkItem execution binding from target-owned admission
state. During upgrade, a queued delivery may clear the legacy bindings only
when its trusted delivery ledger record proves that all present target fields
were copied exactly from a different caller agent; ordinary message metadata
is not sufficient evidence.

`admission_evidence` identifies the policy grant or active relation used for
admission and the lifecycle fence observed by the transaction. The immutable
origin, authority class, correlation, causation, and admission evidence enter
message admission, transcript storage, target prompt context, and restricted
audit evidence. Compatibility `trust` must not replace `authority_class`.

Agent sends and existing-agent invocations (including replies and forwards)
derive `RuntimeInstruction` for the new message. The durable delivery retains
the caller's original authority separately and records which rule was used to
write the message. Pre-upgrade agent deliveries without that marker still bind
against the original label; that label does not grant operator queue admission.
Direct operator ingress and runtime-owned control messages are unchanged.

Admission authority does not become execution authority. The target runtime
computes execution permission from the preserved envelope, the target agent's
capability policy, and the current execution policy. A message admitted from a
supervisor, peer, or external binding cannot make later target tool calls run
with operator authority.

`requested_priority` is only accepted where the caller is authorized and the
existing scheduler contract can represent it. It is not a general priority
escalation field.

## 7. Admission Order And Information Hiding

The service evaluates one request in this order:

1. authenticate or bind trusted caller context;
2. resolve the target within the caller's authorized namespace;
3. validate content, correlation, and idempotency key;
4. begin the atomic admission transaction and read and fence the target
   identity lifecycle;
5. authorize message admission under relation and message policy from the same
   transaction snapshot, recording any derived grant in admission evidence;
6. atomically create or reuse the delivery and queue record;
7. commit the admission transaction; and
8. trigger post-commit scheduler reconciliation.

The lifecycle fence is therefore established before any policy grant is
accepted and remains part of the same transaction that records admission.
Relation closure, lifecycle changes, or policy changes that conflict with the
transaction must force retry or rejection rather than admit against a stale
grant.

Unauthorized callers must not gain an agent enumeration oracle. Adapters may
map unauthorized and unknown targets to the same external `not_found` response
while preserving the internal rejection reason in restricted audit evidence.

## 8. Delivery Receipt And State

Domain defines delivery state transitions. Storage reads the delivery ledger,
persists receipts, compares state versions, and updates chain counters on the
caller's SQLite transaction. Runtime authorizes routes and owns the transaction
that records the delivery together with its queue and wait-task effects.

The durable receipt is:

```text
AgentMessageDeliveryReceipt
  delivery_id
  target_agent_id
  outcome
  state
  accepted_at?
  terminal_at?
  idempotent_replay
  rejection_code?
  retryable
  lifecycle_snapshot
  correlation?
```

Initial outcomes:

```text
accepted
rejected
```

Initial durable states:

```text
queued
dispatched
consumed
failed
cancelled_by_deletion
rejected
```

`accepted` means one durable queue admission exists. It does not promise:

- immediate wake;
- immediate turn execution;
- exactly-once provider execution;
- successful model output; or
- a result to the sender.

`consumed` means that the admitted message was incorporated into a target turn.
It does not mean that requested work completed successfully.

When a delivery bootstraps a result-bearing `new_subagent` invocation, queue
claim also binds the delivery to the canonical execution activation and turn in
the same transaction. The child task observes that activation's execution
outcome and continuations; it must not infer completion from the target agent's
latest turn, global idle state, or a later unrelated runtime error. Delivery
state remains the incorporation ledger: `consumed` alone is never a task
result. Existing-agent message waits do not use this result path.

Adapters may initially return only `queued` or `rejected`, while later
observation surfaces expose subsequent state.

Receipts do not include full provider traces or unrestricted message content.

The initial state machine is:

| Current state | Allowed next state | Meaning |
|---|---|---|
| no record | `queued` | admission and queue insertion committed |
| no record | `rejected` | a non-retryable rejection was terminally recorded |
| `queued` | `dispatched` | target execution claimed or observed the message |
| `queued` | `failed` | accepted delivery cannot be dispatched or recovered |
| `queued` | `cancelled_by_deletion` | deletion cutoff cancelled unconsumed work |
| `dispatched` | `consumed` | a target turn incorporated the message |
| `dispatched` | `failed` | target incorporation terminated with durable diagnostics |
| `dispatched` | `cancelled_by_deletion` | deletion won before turn incorporation committed |

`consumed`, `failed`, `cancelled_by_deletion`, and `rejected` are terminal.
States never regress. A dispatch lease expiry or restart may reissue dispatch
while retaining `dispatched`; it must not move the record back to `queued`.
Every transition uses a compare-and-set state/version check so deletion,
dispatch, and consumption have one observable winner.

Deletion racing with `dispatched` linearizes against target turn incorporation.
If incorporation commits first, the delivery is `consumed` and deletion
continues without rewriting it. If the deletion cutoff commits first, later
incorporation is fenced and the delivery becomes `cancelled_by_deletion`.

## 9. Idempotency

Idempotency is scoped to the authenticated caller principal, target agent, and
operation namespace.

For an accepted delivery or a non-retryable rejection, the service stores a
terminal idempotency record containing:

- a digest of the normalized semantic request;
- the client idempotency key;
- the resolved target `agent_id`; and
- the resulting receipt.

Repeating the same key and semantic request returns the same receipt with
`idempotent_replay = true`.

Reusing the key with different content, target, correlation, or other semantic
fields returns `idempotency_conflict`.

Retryable pre-admission rejections do not terminalize the idempotency key.
`agent_stopped` and `queue_unavailable` may be recorded as immutable attempt
audit evidence, but a later request with the same key and semantic request
re-evaluates policy, lifecycle, and queue availability. It may therefore
succeed after an authorized start or queue recovery.

The admission transaction first checks the unique idempotency scope before
inserting a delivery. If an earlier attempt committed admission but its
response was lost, retrying the same key returns that accepted delivery. If no
admission committed, the same key can be evaluated again without risking a
second queue record. Retryable rejection receipts set
`idempotent_replay = false`; only a stored terminal record is replayed.

Idempotency prevents duplicate queue admission. Post-commit wake and scheduler
reconciliation may be retried. Provider turns and external side effects remain
governed by their own delivery and execution contracts.

The first implementation adds no global ordering promise, message expiry, or
dead-letter queue. Per-target queue order follows the canonical runtime ledger
sequence. If capacity or durable queue admission is unavailable, the request is
rejected with a retryable `queue_unavailable` result rather than accepted into
an untracked backlog.

## 9.1 Message Chain Delivery Budget

Two agents that are prompted to acknowledge each other's messages can wake each
other without bound: every admitted message is one real activation. The first
guard is a shared delivery allowance per message chain inside one runtime and
one SQLite database. It is not a per-agent or global rate limit, not a
cross-runtime guarantee, and not a hop countdown on routing metadata.

`SendAgentMessage` and `InvokeAgent(existing_agent)` charge one unit per first
successful enqueue, including the first message of the chain. The first release
fixes the allowance at 16 accepted deliveries per chain, shared by every branch,
so `A -> B -> A` stays allowed until the chain allowance is spent. No tool
accepts a chain identifier, and chain membership never derives from message
bodies, caller-supplied causation/correlation values, or the target agent.

### Chain Resolution

A delivery belongs to exactly one chain. The runtime resolves it from durable
evidence in a fixed order:

1. A reply or forward inherits the canonical delivery of the source message the
   reply route already verified.
2. Otherwise the caller's live, verified activation supplies one anchor: its
   main input when that input is a chain source, else the first chain source in
   persisted admission order. Unrelated sends therefore share one anchor instead
   of opening a new allowance, and a multi-source batch does not merge distinct
   chains.
3. A precise `InvokeAgent(existing_agent)` `TaskResult` continuation, including a
   formal final-brief completion, takes the chain of the verified
   `request_delivery_id` recorded for its waiting task. The result itself is not
   charged and gains no reply route; it only constrains what that activation
   sends afterwards. Ordinary task results, operator prompts, and historical
   results that this activation did not admit are not chain sources.
4. Without a source, the delivery opens a new chain whose ID is its own runtime
   `delivery_id`. This includes an independent operator turn.

Chain membership does not propagate to timers, `Enqueue`, command or task
callbacks, subagent creation, or another runtime. A later turn inherits only by
consuming a message that is already part of the chain.

### Durable Accounting

Accepted deliveries store an internal optional `message_chain_id` inside the
existing delivery payload. The chain allowance lives in one additional table,
`agent_message_chain_budgets`, with one row per opened chain. The allowance is
written when the chain opens, so changing the default later never rewrites an
existing chain. The table adds no historical backfill, TTL, cascade delete, or
time-based refill; cancelling an already queued delivery does not return its
unit.

An accepted delivery is charged in the same write transaction that commits the
canonical delivery ledger, the target queue entry, and any reply wait. A queue
transition that does not apply is not charged. Wake and scheduler notification
still happen only after commit.

The first successful continuation of a pre-upgrade source delivery, which has no
recorded chain id, uses that source `delivery_id` as a fixed compatibility
anchor and counts it as the chain's first delivery in the same transaction. A
recorded chain id whose budget row is missing, or a missing canonical delivery
for a claimed chain source, is an internal consistency error rather than a new
allowance. Binaries that predate this contract do not enforce it.

### Exhaustion

An exhausted chain keeps the existing identity, policy, routing, and idempotency
order. Only a new delivery that would actually be enqueued is refused; a valid
replay of an accepted delivery still returns its stored receipt even at zero
remaining allowance. The refusal is recorded in the existing rejection ledger
with `message_chain_budget_exhausted` and `retryable = false`, together with the
chain id, delivery id, allowance, and reason and without the message body. The
target queue, reply waits, and wakes are untouched. Internal consistency or
database failures are never reported as an exhausted allowance.

## 10. Lifecycle Fence

Message admission linearizes in the same database transaction that validates
the target identity lifecycle and inserts the delivery/queue record.

### Active And Running

Accept when policy permits.

### Administratively Stopped

Reject with `agent_stopped`.

The first implementation must not persist a hidden backlog and must not
implicitly start or wake a stopped agent. The rejection is retryable after an
authorized start.

### Deleting

Reject with `agent_deleting`.

Deletion is irreversible, so the same identity is not a retryable target.

### Deleted Or Tombstoned

Reject with `agent_deleted` on authorized historical/control surfaces.
Ordinary or information-hiding adapters may expose the established gone/not
found mapping.

The technical agent ID is not recreated or reused.

### Delivery Accepted Before The Delete Fence

The delete transaction establishes the cutoff.

- A delivery that commits after the fence is rejected.
- A queued delivery that committed before the fence must not reactivate the
  agent after the fence.
- Deletion cleanup transitions undispatched accepted deliveries to
  `cancelled_by_deletion`.
- Already-running work follows canonical stop/delete convergence and cannot
  enqueue a new post-fence activation.

Post-commit wake is therefore a retryable hint, not the admission linearization
point.

## 11. Typed Rejections

The initial internal rejection taxonomy includes:

```text
target_not_found
message_not_authorized
invalid_message
invalid_correlation
invalid_priority
idempotency_conflict
agent_stopped
agent_deleting
agent_deleted
queue_unavailable
message_chain_budget_exhausted
```

Each adapter maps these to its protocol while preserving:

- stable machine-readable code;
- retryability;
- a bounded operator-facing message; and
- restricted audit detail.

Provider or scheduler failure after durable acceptance does not retroactively
change the admission outcome to rejected. It advances the delivery state.

## 12. Audit Evidence

Durable delivery evidence records:

- delivery ID and target agent ID;
- caller principal and caller agent ID when present;
- immutable origin, trust, and authority;
- relation used for authorization;
- idempotency-key digest and request digest;
- correlation and causation references;
- lifecycle version or equivalent fence evidence;
- acceptance/rejection decision;
- queue/message reference;
- subsequent delivery state transitions; and
- bounded failure/rejection diagnostics.

Message content follows existing retention, redaction, and access policy. Audit
requirements do not justify copying secrets into unrestricted logs.

## 13. Adapter Boundary

The application services are canonical:

```text
AgentCreationService
AgentInvocationService
AgentMessageDeliveryService
```

Adapters perform schema decoding, authentication/context binding, result
mapping, and presentation only.

### Native Tools

Keep a small typed native tool kernel for operations that depend on current
turn provenance, task supervision, yield/rejoin, workspace projection,
lifecycle fences, or scoped authority.

First-release agent-facing tools:

```text
CreateAgent
SendAgentMessage
InvokeAgent
```

Native tool names use action-first PascalCase: `VerbObject`, with additional
object qualification only when needed to distinguish the operation. Service
and domain type names may remain noun-oriented and must not define a second
tool naming convention.

`SendAgentMessage` returns a durable delivery receipt. `InvokeAgent` remains
asynchronous and returns a typed `TaskHandle`: `agent_message_wait` for an
existing agent and `actor_invocation` for a newly created supervised child.

### CLI

The CLI remains appropriate for operator administration, scripting, and
read-only control-plane queries.

Agent-mode CLI declarations such as inherited caller environment fields are
provenance declarations, not authentication capabilities. Cross-agent writes
must not be enabled through agent-mode CLI until the runtime can issue and
verify an unforgeable, scoped capability.

### HTTP

The first implementation does not add authenticated operator HTTP invoke,
general direct-message, or delivery-receipt surfaces. They may be added later
when a concrete operator client requires them. Agent-facing HTTP would require
the same scoped authorization model as native tools.

The operator control prompt endpoint (`POST /api/control/agents/{agent_id}/prompt`)
classifies outcomes strictly from typed per-request evidence (never error-string
matching and never treating activation or a prior transaction's commit as
acceptance of the current request):

- Proven uncommitted transient `MutationOwnerError::Busy` or `Replaced`: `409`
  with `retryable = true`; identity (`agent_incarnation_mismatch`) and
  idempotency (`idempotency_conflict`) conflicts remain `409` with
  `retryable = false`.
- Prior recoverable `NeedsReconcile` blocking submission while this request is
  proven uncommitted: `503 agent_reconciliation_pending` with `retryable = true`
  and `Retry-After: 1`; no automatic server-side retry loop.
- Same-incarnation, same-request authoritative `Accepted` receipt with only a
  recoverable post-commit derived publication failure: preserve `200` and the
  original `message_id`, emit a sanitized `WARN`, and wake reconciliation so
  the durable message is consumed once after recovery (without claiming
  execution or re-delivering).
- Unknown commit outcome (`runtime_db_outcome_unknown` /
  `runtime_commit_outcome_unknown`) or post-commit invariant/cross-scope
  violation (`runtime_invariant_violation`): classified `500` with
  `retryable = false`, preserving known `committed` vs `unknown` commit state.
- Keyless requests never auto-resend. Materialized prompt attachments are
  cleaned up only when newly created by the current request, proven uncommitted
  (or rejected), and confirmed unreferenced by any accepted delivery; accepted
  or unknown-outcome requests always preserve attachment files.

### Future Protocol Adapters

MCP, ACP, A2A, or other adapters may project these services. They do not define
a second lifecycle or delivery state machine.

## 14. `SpawnAgent` Retirement

`SpawnAgent` does not receive a versioned agent-facing compatibility window.
When `CreateAgent` and `InvokeAgent` are exposed, `SpawnAgent` is removed from
the native tool registry, schemas, provider exposure, prompt guidance, and
templates.

Migration of current callers follows this semantic mapping:

```text
preset = public_named
  -> CreateAgent

preset = private_child
  -> InvokeAgent(target = new_subagent)
```

During implementation phases before replacement tools are exposed, the current
code path may be routed through canonical application services to avoid a
parallel state machine. That internal transition is not a published
compatibility commitment or a deprecated tool alias.

## 15. Legacy Data Migration

Migration is additive and staged.

### Stage 1: Semantic Freeze

- mark `public/private`, `public_named/private_child`, and combined
  `SpawnAgent` semantics deprecated;
- stop adding new product behavior that depends on those labels; and
- make this RFC the target contract.

### Stage 2: Additive Canonical Records

Add canonical lineage, supervision, durability, lifecycle attachment,
capability policy, and message policy records without removing legacy fields.

All new application services write canonical fields. Readers prefer canonical
fields and fall back through one compatibility mapper.

### Stage 3: Evidence-Based Backfill

Backfill from durable evidence:

- existing parent and lineage IDs;
- delegated supervision task IDs;
- task/result routing;
- ownership and cleanup evidence;
- capability-family configuration; and
- current identity lifecycle.

Do not infer the entire new model only from a preset string. Ambiguous records
are reported and handled explicitly.

Required preservation:

- technical agent ID;
- AgentHome association;
- message and turn history;
- lineage;
- task handles and result rejoin;
- workspace/worktree ownership evidence;
- lifecycle/deletion jobs; and
- tombstones.

Migration must not recreate agents.

### Stage 4: Stop Legacy Writes

Remove legacy parameters from current-version OpenAPI, CLI, native tools, and
templates. The current native tool surface removes `SpawnAgent`; no versioned
agent-facing adapter is required.

### Stage 5: Remove Legacy Model

After backfill, rollback, and migration evidence requirements are satisfied:

- remove identity use of `AgentVisibility` as a runtime gate (completed in #5183:
  runtime routing, operator delete surface, storage roster/unread/notification/report
  queries, and cascade deletion now rely on canonical `Supervision`,
  `LifecycleAttachment`, and `Durability`, while retaining the historical SQLite
  column `agent_identities.visibility` and serde compatibility aliases for
  unmigrated database and client compatibility);
- migrate cascade deletion to `cascade_supervised_children` (`--cascade-supervised-children`,
  keeping `cascade_private_children` / `--cascade-private-children` as
  compatibility aliases), matching direct `Supervision` (`Active | CleanupRequired`)
  with `LifecycleAttachment::SupervisionAttached` and never cascading
  `Independent` agents even when `Lineage` points to the deleted parent;
- replace bundled `AgentOwnership` inference with lifecycle attachment and
  supervision;
- remove `AgentProfilePreset::{PrivateChild, PublicNamed}`;
- remove `AgentKind::Child` as an authoritative stored classification if
  lineage can derive it safely; and
- remove unreachable `SpawnAgent` implementation residue.

## 16. Compatibility Mapping

The initial mapper uses all available evidence, with these defaults only when
the record is unambiguous:

| Legacy evidence | Canonical projection |
|---|---|
| `public_named`, self-owned, no supervision task | persistent, independent |
| `private_child`, parent ID, active supervision task | ephemeral, supervision-attached |
| `AgentVisibility::Private` | no operator-tree hiding; map peer access through message policy |
| `AgentOwnership::ParentSupervised` | active supervision plus supervision-attached lifecycle |
| `AgentOwnership::SelfOwned` | independent lifecycle unless stronger evidence exists |
| `AgentKind::Child` | derive lineage child relation from parent evidence |

Defaults are not permission grants. Peer message access remains deny-by-default
unless a policy or relation authorizes it.

## 17. Implementation Sequence

Implementation should be split into independently reviewable changes.

### Phase A: Contract Types And Compatibility Projection

- add canonical relation/policy types and schema;
- add legacy-to-canonical read projection;
- preserve existing write behavior;
- add round-trip and ambiguity tests.

No tool rename, queue change, or data deletion belongs in this phase.

### Phase B: Agent Tree And Detail Projection

- expose lineage parent/children in canonical detail;
- build authenticated operator tree projection;
- allow independent navigation to supervised children;
- keep peer enumeration unchanged.

No message-send capability belongs in this phase.

### Phase C: Split Create And Invocation Services

- retain the canonical create transaction;
- extract one `AgentInvocationService`;
- add canonical create/invoke request and result types;
- route the current `SpawnAgent` implementation through the canonical services
  as a temporary internal transition.

No cross-agent message delivery belongs in this phase.

### Phase D: Delivery Repository And Lifecycle Fence

- add delivery records and state transitions;
- implement idempotency;
- atomically admit queue messages against lifecycle state;
- reconcile wake after commit;
- integrate delete cutoff and cancellation;
- persist transition diagnostics and expose an internal receipt query by
  delivery ID or idempotency scope.

This phase may use internal test adapters. It does not expose unauthenticated or
agent-mode CLI writes.

### Phase E: Native Tool And Operator Adapters

- add typed `CreateAgent`;
- add typed `InvokeAgent`;
- remove `SpawnAgent` from the agent-facing registry, schemas, provider
  exposure, prompt guidance, and templates;
- implement the initial deny-by-default message authorization matrix;
- enforce information-hiding error mapping;
- preserve current-turn provenance in native tools;
- keep delivery-receipt observation internal; and
- defer authenticated operator HTTP invoke and general direct-message
  surfaces.

### Phase F: Canonical Writes And Data Backfill

- switch create/invoke paths to canonical fields;
- run restart-safe, idempotent backfill;
- expose migration diagnostics;
- verify identity/history/lineage/tombstone preservation.

### Phase G: Legacy Surface Removal

- stop legacy writes;
- remove preset parameters from current contracts;
- remove obsolete enums, branches, and unreachable legacy code after backfill
  evidence and rollback requirements are satisfied.

Each phase requires its own review and verification. Removing legacy state must
not be combined with first introducing the replacement state.

## 18. Acceptance Matrix

### Identity And Projection

- every active supervised child appears under its lineage parent;
- operator navigation reaches the child's independent detail and conversation;
- peer agents cannot enumerate the operator tree without explicit authority;
- promoting a supervised subagent in place closes its active supervision edge
  without erasing creation lineage or expanding capability policy;
- deleted identities stay out of the ordinary tree but retain historical
  evidence.

### Create And Invocation

- independent create returns an identity/creation receipt and no supervision
  task;
- invocation of an existing agent returns its identity and an actor-invocation
  task without changing lineage or lifecycle ownership;
- invocation with `new_subagent` returns a child identity and actor-invocation
  task;
- duplicate create does not send a message or overwrite configuration;
- delegated result rejoin remains intact;
- invocation completion does not delete the target agent;
- the parent can invoke the same supervised child again; and
- first-release parent-selected supervised cleanup supports keep/reuse, stop,
  and the canonical deletion lifecycle.

### Message Delivery

- authorized active delivery creates exactly one queue admission;
- an idempotent replay returns the same receipt;
- key reuse with different semantics is rejected;
- retryable stopped/queue-unavailable rejection can succeed later with the same
  key, while a response-lost committed admission still replays one delivery;
- authenticated operator control, active supervision, lineage-only parent,
  local peer send and invocation, explicitly authorized peer, external
  binding, and unknown caller follow the initial authorization matrix;
- an applicable explicit deny overrides an allow and supervision close removes
  the derived parent grant; atomic in-place promotion closes supervision
  without recreating the derived parent grant;
- operator direct message and parent follow-up retain different provenance;
- target transcript and prompt context preserve origin, authority class,
  correlation, causation, and admission evidence;
- unauthorized/unknown mapping does not leak target existence;
- stopped targets reject without hidden queueing or wake;
- deleting/deleted targets reject;
- delete racing with send has one observable linearization order;
- pre-fence queued messages cannot reactivate a deleting agent;
- `queued`, `dispatched`, and each terminal transition follow the declared
  state table and cannot regress;
- delete racing with dispatched incorporation yields exactly one of `consumed`
  or `cancelled_by_deletion`;
- accepted failures retain durable bounded diagnostics and never become
  `rejected`;
- authorized receipt observation returns the latest durable state;
- restart recovery preserves receipt, diagnostics, and queue consistency.

### Migration

- no agent ID changes;
- no message, turn, task-result, or lineage history is recreated;
- no tombstone is removed or made reusable;
- ambiguous legacy records are reported rather than guessed;
- canonical readers work during mixed-version data;
- legacy writes stop before legacy fields are removed.

## 19. Open Questions

The following can be resolved during implementation review without reopening
the core identity decision:

1. whether the first internal receipt-query surface exposes `consumed` and
   `failed`, or only admission, consumption, and cancellation state.

The following are not open:

- subagents are first-class addressable agents;
- operator tree visibility is separate from peer authorization;
- direct operator messages preserve operator provenance;
- delegated children remain ephemeral and supervision-attached by default;
- stopping an attached child preserves parent lifecycle ownership and the
  cleanup obligation until deletion or an explicit atomic promotion transition;
- invoking an existing agent does not acquire lifecycle authority;
- invocation completion never implicitly stops or deletes its target;
- the supervising parent chooses the subagent lifecycle action and the runtime
  durably executes it;
- canonical relation and policy state uses normalized records;
- lifecycle management supports reuse, stop, delete, and the combined atomic
  in-place promotion (`holon agent promote`); standalone detach, supervision
  transfer, automatic promotion, and reverse demotion remain out of scope;
- the first native tool surface contains `CreateAgent`, `SendAgentMessage`, and
  `InvokeAgent`;
- `SpawnAgent` has no versioned agent-facing compatibility window;
- authenticated operator HTTP invoke is deferred;
- create, invocation, and internal message delivery are separate state
  machines; and
- delivery acceptance is asynchronous and lifecycle-fenced.

## Decision

Adopt one agent identity model, express subagent behavior through explicit
relations, and deprecate private/public agent classification.

Introduce a dedicated asynchronous message delivery service with idempotent
receipts and a deletion-aware lifecycle fence, and expose it through
`SendAgentMessage`.

Expose `CreateAgent`, `SendAgentMessage`, and `InvokeAgent`; remove `SpawnAgent`
from the agent-facing tool surface without a versioned compatibility window;
support only the combined atomic in-place promotion (`holon agent promote`) for
closing supervision without deletion (keeping standalone detach, supervision
transfer, automatic promotion, and reverse demotion closed); and defer
authenticated operator HTTP invoke.

An active retained child may carry `cleanup_required` supervision when its
supervisor is unavailable. This records unresolved responsibility while leaving
identity and data retained; it does not authorize automatic deletion or ownership
transfer. See [subagent reclamation](./subagent-residency-and-reclamation.md).
