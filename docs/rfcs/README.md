# Holon RFCs

This directory holds the current RFC set for Holon's long-lived runtime and
public contract.

For a short architecture map and reading path, see
[Holon Architecture Overview](../architecture-overview.md).

## Current runtime specs

RFCs are design records and historical decisions. For the current
implementation-facing runtime contract, see the spec pages under
[`docs/website/spec/`](../website/spec/). Specs are extracted from RFCs once
the design stabilizes into runtime behavior and are verified against
implementation and tests.

## Runtime And Work Model

- [Agent Control Plane Model](./agent-control-plane-model.md)
- [Agent Actor And Invocation Model](./agent-actor-invocation-model.md)
- [Agent Lifecycle Control Posture](./agent-lifecycle-control-posture.md)
- [Subagent Residency And Reclamation (draft)](./subagent-residency-and-reclamation.md)
- [External ACP Agent Harness Integration (draft)](./external-acp-agent-harness.md)
- [Agent State Model And Runtime Projection](./agent-state-model.md)
- [Agent Runtime State and Context Snapshots](./agent-runtime-state-and-context-snapshots.md)
- [Versioned Key-Value Evidence Cache and Decoupled Control Residency (draft)](./versioned-kv-context-cache.md)
- [Agent Status Display Projection](./agent-status-display-projection.md)
- [Agent Profile Model](./agent-profile-model.md)
- [Canonical Agent Create Contract](./agent-create-contract.md)
- [Unified Agent Identity, Relations, And Message Delivery](./agent-identity-relations-and-message-delivery.md)
- [Runtime Scheduler Contract](./runtime-scheduler-contract.md)
- [Deterministic Scheduler Decision Hooks](./deterministic-scheduler-decision-hooks.md)
- [Scheduler Cutover Simplification](./scheduler-cutover-simplification.md)
- [Scheduler–WorkItem Unified Execution Protocol](./scheduler-work-item-unified-execution-protocol.md)
- [Agent-Owned Execution and WorkItem Attribution (draft)](./agent-owned-execution-and-work-item-attribution.md)
- [Agent Activation, Settlement, and Dispatch](./agent-activation-settlement-and-dispatch.md)
- [Result Closure](./result-closure.md)
- [Task Result Content and Presentation](./task-result-content-and-presentation.md)
- [Continuation Trigger](./continuation-trigger.md)
- [Objective, Delta, and Acceptance Boundary](./objective-delta-and-acceptance-boundary.md)
- [Work Item Runtime Model](./work-item-runtime-model.md)
- [Work Item Centered Agent Runtime](./work-item-centered-agent-runtime.md)
- [Work Item Continuation Stack](./work-item-continuation-stack.md)
- [Long-Lived Context Memory](./long-lived-context-memory.md)
- [Agent and Workspace Memory](./agent-and-workspace-memory.md)
- [Runtime Ref Resolution and MemoryGet](./runtime-ref-resolution-and-memory-get.md)
- [Runtime Object and Reference Model](./runtime-object-and-reference-model.md)
- [Turn-Local Context Compaction](./turn-local-context-compaction.md)
- [OpenAI Remote Compaction Boundary](./openai-remote-compaction.md)
- [Turn Model Lineage And Recovery](./turn-model-lineage-and-recovery.md)
- [Continuation Anchor](./continuation-anchor.md)
- [Turn-Based Context Projection](./turn-based-context-projection.md)
- [Deterministic Projection Evaluation Phase 0](./projection-evaluation-phase-0.md)
- [Operator Interjection Safe Points](./operator-interjection-safe-points.md)
- [Operator Notification and Intervention](./operator-wait-and-intervention.md)
- [Waiting Plane And Reactivation](./waiting-plane-and-reactivation.md)
- [Scheduler Wait State And Recoverable Agent Continuation](./scheduler-wait-state.md)
- [External Trigger Capability And Providerless Ingress](./external-trigger-capability.md)
- [Holon Event Inbox and Coalesced External Ingress (draft)](./holon-event-inbox.md)
- [MCP Event Plugin Contract and UXC Embedded Host (draft)](./mcp-event-plugin-contract.md)
- [Runtime ID Generation](./runtime-id-generation.md)
- [Runtime Ledger Sequences and Object Revisions](./runtime-ledger-sequences-and-revisions.md)
- [Runtime Ledger Files and Relations](./runtime-ledger-files-and-relations.md)
- [Runtime Transition Commit Contract](./runtime-transition-commit-contract.md)
- [Runtime Host Activation Admission And Read Projections](./runtime-host-activation-admission-and-read-projections.md)
- [Runtime SQLite Retention And Space Reclamation](./runtime-db-retention.md)
- [WorkItem Current Focus Canonical Fact](./work-item-current-focus.md)

## Provenance, Policy, And Execution

- [Provenance, Admission, and Authority](./default-trust-auth-and-control.md)
- [Session-First Authentication](./session-first-authentication.md)
- [Remote Operator Transport and Delivery](./remote-operator-transport-and-delivery.md)
- [Execution Policy and Virtual Execution Boundary](./execution-policy-and-virtual-execution-boundary.md)
- [Runtime Configuration Surface](./runtime-configuration-surface.md)
- [Extensible Model And Provider Configuration](./extensible-model-provider-configuration.md)
- [First-Class Ollama Provider](./first-class-ollama-provider.md)
- [Model Capability Resolution](./model-capability-resolution.md)
- [Model Metadata Precedence](./model-metadata-precedence.md)

## Workspace And Instruction Surface

- [Agent Initialization and Template](./agent-initialization-and-template.md)
- [Agent Home Directory Layout](./agent-home-directory-layout.md)
- [Workspace Binding and Execution Roots](./workspace-binding-and-execution-roots.md)
- [Instruction Loading](./instruction-loading.md)
- [Shared System Prompt Prefix](./shared-system-prompt-prefix.md)
- [Prompt Single-Owner Architecture and Tool Surface Convergence (draft)](./prompt-ownership-and-tool-surface-convergence.md)
- [Agent Workspace Switching](./workspace-entry-and-projection.md)
- [Agent Workspace Tool Surface](./agent-workspace-tool-surface.md)
- [Execution Root Registry](./workspace-execution-root-registry.md)
- [Output Delivery and File Reference Contract](./output-delivery-and-file-reference-contract.md)
- [Skill Discovery and Activation](./skill-discovery-and-activation.md)

## Eventing And Client Surface

- [Event Stream Interface Design](./event-stream-interface.md)
- [End-to-End Tracing And Performance Observability](./end-to-end-tracing-and-performance-observability.md)
- [macOS Menu App And Daemon Lifecycle](./macos-menu-app-and-daemon-lifecycle.md)
- [Event-Ledger Web Synchronization and Browser-Local Read State](./observer-sync-agent-summary-and-read-markers.md)
- [Debug Prompt JSON Envelope](./debug-prompt-json-envelope.md)
- [Operator Display Levels and Event Presentation](./operator-display-levels-and-event-presentation.md)

## Tools And Delegation

- [Tool Surface Layering](./tool-surface-layering.md)
- [Command Tool Family](./command-tool-family.md)
- [Interactive Command Continuation](./interactive-command-continuation.md)
- [Agent Delegation Tool Plane](./agent-delegation-tool-plane.md)
- [Task Surface Narrowing](./task-surface-narrowing.md)
- [Tool Contract Consistency](./tool-contract-consistency.md)
- [Tool Result Envelope](./tool-result-envelope.md)
- [ApplyPatch Unified Diff Contract](./apply-patch-unified-diff-contract.md)

## Notes

- RFCs in this directory are architectural proposals and contract documents,
  not implementation status reports.
- The tools RFC series is intentionally split into multiple focused documents
  so command execution, delegation, and contract quality can evolve
  independently.
- Cross-plane and shared object-model decisions should prefer an RFC in this
  directory over a top-level note in `docs/`.
