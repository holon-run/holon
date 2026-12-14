import i18next from "i18next";
import { describe, expect, it } from "vitest";

import "../i18n";
import {
  projectAgent,
  projectRosterAgents,
  type AgentRosterSnapshotDto,
} from "../runtime/client";
import { formatAgentDriverDisplay, formatAgentModelDisplay } from "./agent-runtime-display";

function snapshotWithAgent(agent: Record<string, unknown>): AgentRosterSnapshotDto {
  return {
    contract_version: "agents.roster-snapshot.v1",
    runtime_id: "rt-1",
    event_log_epoch: 1,
    visibility_scope_id: "scope-1",
    agents: [
      {
        agent: {
          identity: { agent_id: "agent-1", name: "Agent One", can_rename: true, incarnation: 1 },
          status: "idle",
          scheduling_posture: { posture: "idle", reason: "ready" },
          lifecycle: "accepts_external_messages",
          pending: 0,
          ...agent,
        },
        event_window: { event_head_seq: 3, oldest_retained_seq: 1 },
      },
    ],
  } as unknown as AgentRosterSnapshotDto;
}

describe("agent-runtime-display and roster projection", () => {
  it("projects execution_driver and runtime_model from roster snapshot into AgentSummary", () => {
    const snapshot = {
      contract_version: "agents.roster-snapshot.v1",
      runtime_id: "rt-1",
      event_log_epoch: 1,
      visibility_scope_id: "scope-1",
      agents: [
        {
          agent: {
            identity: { agent_id: "agy-sub", name: "AGY", can_rename: true, incarnation: 1 },
            status: "idle",
            scheduling_posture: { posture: "idle", reason: "ready" },
            lifecycle: "accepts_external_messages",
            pending: 0,
            model: {
              source: "runtime_default",
              effective_model: "openai@default/gpt-5.4",
              runtime_default_model: "openai@default/gpt-5.4",
            },
            execution_driver: {
              kind: "acp",
              harness_profile: "antigravity",
              role: "worker",
            },
            runtime_model: {
              kind: "acp",
              acp: {
                source: "agent",
                requested_model: "gemini-2.5-pro",
                last_confirmed_model: "claude-sonnet-4-6",
                attempt: "pending",
                choices: [],
              },
            },
          },
          event_window: { event_head_seq: 10, oldest_retained_seq: 1 },
        },
        {
          agent: {
            identity: { agent_id: "native-1", can_rename: true, incarnation: 1 },
            status: "idle",
            scheduling_posture: { posture: "idle", reason: "ready" },
            lifecycle: "accepts_external_messages",
            pending: 0,
            model: {
              source: "runtime_default",
              effective_model: "openai@default/gpt-5.4",
              runtime_default_model: "openai@default/gpt-5.4",
            },
            execution_driver: { kind: "native" },
            runtime_model: {
              kind: "native",
              native: {
                source: "runtime_default",
                effective_model: "openai@default/gpt-5.4",
                runtime_default_model: "openai@default/gpt-5.4",
              },
            },
          },
          event_window: { event_head_seq: 5, oldest_retained_seq: 1 },
        },
      ],
    } as unknown as AgentRosterSnapshotDto;

    const agents = projectRosterAgents(snapshot);
    expect(agents).toHaveLength(2);

    const [acpAgent, nativeAgent] = agents;
    expect(acpAgent.executionDriver).toEqual({
      kind: "acp",
      harnessProfile: "antigravity",
      role: "worker",
    });
    expect(acpAgent.acpModel?.last_confirmed_model).toBe("claude-sonnet-4-6");
    expect(formatAgentDriverDisplay(acpAgent, i18next.t.bind(i18next))).toBe("ACP · antigravity");
    expect(formatAgentModelDisplay(acpAgent, i18next.t.bind(i18next))).toBe(
      "claude-sonnet-4-6 (next: gemini-2.5-pro)",
    );

    expect(nativeAgent.executionDriver).toEqual({
      kind: "native",
      harnessProfile: undefined,
      role: undefined,
    });
    expect(formatAgentDriverDisplay(nativeAgent, i18next.t.bind(i18next))).toBe("Native");
    expect(formatAgentModelDisplay(nativeAgent, i18next.t.bind(i18next))).toBe("openai/gpt-5.4");
  });

  it("infers both ACP and native drivers from runtime_model when execution_driver is omitted", () => {
    const [acpAgent] = projectRosterAgents(
      snapshotWithAgent({
        identity: { agent_id: "acp-no-driver", name: "ACP Only", can_rename: true, incarnation: 1 },
        model: {
          source: "runtime_default",
          effective_model: "openai@default/gpt-5.4",
          runtime_default_model: "openai@default/gpt-5.4",
        },
        runtime_model: {
          kind: "acp",
          acp: {
            source: "harness",
            current_model: "gemini-2.5-pro",
            choices: [],
          },
        },
      }),
    );

    expect(acpAgent.executionDriver).toEqual({ kind: "acp" });
    expect(acpAgent.acpModel?.current_model).toBe("gemini-2.5-pro");
    expect(formatAgentDriverDisplay(acpAgent, i18next.t.bind(i18next))).toBe("ACP");
    expect(formatAgentModelDisplay(acpAgent, i18next.t.bind(i18next))).toBe("gemini-2.5-pro");

    const [nativeAgent] = projectRosterAgents(
      snapshotWithAgent({
        identity: { agent_id: "native-no-driver", name: "Native Only", can_rename: true, incarnation: 1 },
        model: {
          source: "runtime_default",
          effective_model: "legacy@default/old-model",
          runtime_default_model: "legacy@default/old-model",
        },
        runtime_model: {
          kind: "native",
          native: {
            source: "agent_override",
            effective_model: "anthropic@default/claude-sonnet-4-6",
            runtime_default_model: "openai@default/gpt-5.4",
          },
        },
      }),
    );

    expect(nativeAgent.executionDriver).toEqual({ kind: "native" });
    expect(nativeAgent.acpModel).toBeUndefined();
    expect(formatAgentDriverDisplay(nativeAgent, i18next.t.bind(i18next))).toBe("Native");
    expect(formatAgentModelDisplay(nativeAgent, i18next.t.bind(i18next))).toBe(
      "anthropic/claude-sonnet-4-6",
    );
  });

  it("treats true legacy payloads without execution_driver or runtime_model as Unknown driver", () => {
    const [withLegacyModel] = projectRosterAgents(
      snapshotWithAgent({
        identity: { agent_id: "legacy-with-model", can_rename: true, incarnation: 1 },
        model: {
          source: "runtime_default",
          effective_model: "openai@default/gpt-5.4",
          runtime_default_model: "openai@default/gpt-5.4",
        },
      }),
    );

    expect(withLegacyModel.executionDriver).toBeUndefined();
    expect(withLegacyModel.acpModel).toBeUndefined();
    expect(formatAgentDriverDisplay(withLegacyModel, i18next.t.bind(i18next))).toBe("Unknown");
    expect(formatAgentModelDisplay(withLegacyModel, i18next.t.bind(i18next))).toBe("openai/gpt-5.4");

    const [withoutLegacyModel] = projectRosterAgents(
      snapshotWithAgent({
        identity: { agent_id: "legacy-no-model", can_rename: true, incarnation: 1 },
      }),
    );

    expect(withoutLegacyModel.executionDriver).toBeUndefined();
    expect(withoutLegacyModel.model).toBe("");
    expect(formatAgentDriverDisplay(withoutLegacyModel, i18next.t.bind(i18next))).toBe("Unknown");
    expect(formatAgentModelDisplay(withoutLegacyModel, i18next.t.bind(i18next))).toBe("Unknown");

    const zhT = i18next.getFixedT("zh-CN");
    expect(formatAgentDriverDisplay(withoutLegacyModel, zhT)).toBe("未知");
    expect(formatAgentModelDisplay(withoutLegacyModel, zhT)).toBe("未知");
  });

  it("never echoes unknown driver kinds and ignores conflicting runtime_model branches", () => {
    const [unknownExplicitWithAcpBranch] = projectRosterAgents(
      snapshotWithAgent({
        execution_driver: { kind: "codex_v9" },
        model: {
          source: "runtime_default",
          effective_model: "openai@default/gpt-5.4",
        },
        runtime_model: {
          kind: "acp",
          acp: {
            source: "agent",
            current_model: "gemini-2.5-pro",
            choices: [],
          },
        },
      }),
    );
    expect(unknownExplicitWithAcpBranch.executionDriver).toEqual({ kind: "codex_v9" });
    expect(unknownExplicitWithAcpBranch.acpModel).toBeUndefined();
    expect(formatAgentDriverDisplay(unknownExplicitWithAcpBranch, i18next.t.bind(i18next))).toBe(
      "Unknown",
    );
    expect(formatAgentDriverDisplay(unknownExplicitWithAcpBranch, i18next.t.bind(i18next))).not.toContain(
      "codex_v9",
    );
    expect(formatAgentModelDisplay(unknownExplicitWithAcpBranch, i18next.t.bind(i18next))).toBe(
      "openai/gpt-5.4",
    );

    const [unknownRuntimeOnlyNoLegacyModel] = projectRosterAgents(
      snapshotWithAgent({
        runtime_model: {
          kind: "future_driver",
          native: { effective_model: "openai@default/gpt-5.4" },
          acp: { source: "harness", current_model: "gemini-2.5-pro", choices: [] },
        },
      }),
    );
    expect(unknownRuntimeOnlyNoLegacyModel.executionDriver).toEqual({ kind: "future_driver" });
    expect(unknownRuntimeOnlyNoLegacyModel.acpModel).toBeUndefined();
    expect(formatAgentDriverDisplay(unknownRuntimeOnlyNoLegacyModel, i18next.t.bind(i18next))).toBe(
      "Unknown",
    );
    expect(formatAgentModelDisplay(unknownRuntimeOnlyNoLegacyModel, i18next.t.bind(i18next))).toBe(
      "Unknown",
    );

    const [nativeWithConflictingAcp] = projectRosterAgents(
      snapshotWithAgent({
        execution_driver: { kind: "native" },
        model: {
          source: "runtime_default",
          effective_model: "openai@default/gpt-5.4",
        },
        runtime_model: {
          kind: "acp",
          acp: { source: "agent", current_model: "gemini-2.5-pro", choices: [] },
        },
      }),
    );
    expect(nativeWithConflictingAcp.executionDriver?.kind).toBe("native");
    expect(nativeWithConflictingAcp.acpModel).toBeUndefined();
    expect(formatAgentDriverDisplay(nativeWithConflictingAcp, i18next.t.bind(i18next))).toBe("Native");
    expect(formatAgentModelDisplay(nativeWithConflictingAcp, i18next.t.bind(i18next))).toBe(
      "openai/gpt-5.4",
    );

    const [acpWithConflictingNative] = projectRosterAgents(
      snapshotWithAgent({
        execution_driver: { kind: "acp", harness_profile: "antigravity" },
        runtime_model: {
          kind: "native",
          native: { source: "agent_override", effective_model: "openai@default/gpt-5.4" },
        },
      }),
    );
    expect(acpWithConflictingNative.executionDriver).toEqual({
      kind: "acp",
      harnessProfile: "antigravity",
      role: undefined,
    });
    expect(acpWithConflictingNative.acpModel).toBeUndefined();
    expect(formatAgentDriverDisplay(acpWithConflictingNative, i18next.t.bind(i18next))).toBe(
      "ACP · antigravity",
    );
    expect(formatAgentModelDisplay(acpWithConflictingNative, i18next.t.bind(i18next))).toBe(
      "Harness default",
    );
  });

  it("prefers runtime_model.native as a whole group over legacy model without field mixing and prefers state over list", () => {
    const [nativePriority] = projectRosterAgents(
      snapshotWithAgent({
        execution_driver: { kind: "native" },
        model: {
          source: "runtime_default",
          effective_model: "legacy@default/stale-model",
          active_model: "legacy@default/stale-active",
          runtime_default_model: "legacy@default/default",
          override_reasoning_effort: "high",
          effective_service_tier: "fast",
        },
        runtime_model: {
          kind: "native",
          native: {
            source: "agent_override",
            effective_model: "openai@default/gpt-5.4",
            runtime_default_model: "openai@default/gpt-5.0",
          },
        },
      }),
    );

    expect(nativePriority.model).toBe("openai@default/gpt-5.4");
    expect(nativePriority.modelSource).toBe("agent_override");
    expect(nativePriority.modelSelection).toBe("openai@default/gpt-5.4");
    expect(nativePriority.runtimeDefaultModel).toBe("openai@default/gpt-5.0");
    // Must not mix fields from legacy `model` into `runtime_model.native`.
    expect(nativePriority.modelReasoningEffort).toBeUndefined();
    expect(nativePriority.modelServiceTier).toBeUndefined();
    expect(formatAgentModelDisplay(nativePriority, i18next.t.bind(i18next))).toBe("openai/gpt-5.4");

    // When both compatible state and list entry are provided, state wins as a whole.
    const statePreferred = projectAgent(
      {
        identity: { agent_id: "agent-1", incarnation: 1 },
        execution_driver: { kind: "native" },
        model: {
          source: "runtime_default",
          effective_model: "list@default/older",
          override_reasoning_effort: "low",
        },
      },
      {
        agent: {
          identity: { agent_id: "agent-1", incarnation: 1 },
          agent: { id: "agent-1", status: "idle" },
          closure: {},
          execution_driver: { kind: "native" },
          runtime_model: {
            kind: "native",
            native: {
              source: "agent_override",
              effective_model: "state@default/newer",
              runtime_default_model: "openai@default/gpt-5.4",
            },
          },
          model: {
            source: "runtime_default",
            effective_model: "state@default/legacy-ignored",
            active_model: "state@default/legacy-active-ignored",
          },
        },
      } as unknown as Parameters<typeof projectAgent>[1],
    );
    expect(statePreferred.model).toBe("state@default/newer");
    expect(statePreferred.modelSource).toBe("agent_override");
    expect(statePreferred.modelReasoningEffort).toBeUndefined();
  });
});
