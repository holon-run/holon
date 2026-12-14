import i18next from "i18next";
import { describe, expect, it } from "vitest";

import "../i18n";
import { projectRosterAgents, type AgentRosterSnapshotDto } from "../runtime/client";
import { formatAgentDriverDisplay, formatAgentModelDisplay } from "./agent-runtime-display";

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

  it("infers ACP executionDriver from runtime_model when legacy execution_driver is omitted", () => {
    const snapshot = {
      contract_version: "agents.roster-snapshot.v1",
      runtime_id: "rt-1",
      event_log_epoch: 1,
      visibility_scope_id: "scope-1",
      agents: [
        {
          agent: {
            identity: { agent_id: "acp-no-driver", name: "ACP Only", can_rename: true, incarnation: 1 },
            status: "idle",
            scheduling_posture: { posture: "idle", reason: "ready" },
            lifecycle: "accepts_external_messages",
            pending: 0,
            model: {
              source: "runtime_default",
              effective_model: "openai@default/gpt-5.4",
              runtime_default_model: "openai@default/gpt-5.4",
            },
            runtime_model: {
              kind: "acp",
              acp: {
                source: "harness_default",
                current_model: "gemini-2.5-pro",
                choices: [],
              },
            },
          },
          event_window: { event_head_seq: 3, oldest_retained_seq: 1 },
        },
      ],
    } as unknown as AgentRosterSnapshotDto;

    const [agent] = projectRosterAgents(snapshot);
    expect(agent.executionDriver).toEqual({ kind: "acp" });
    expect(agent.acpModel?.current_model).toBe("gemini-2.5-pro");
    expect(formatAgentDriverDisplay(agent, i18next.t.bind(i18next))).toBe("ACP");
    expect(formatAgentModelDisplay(agent, i18next.t.bind(i18next))).toBe("gemini-2.5-pro");
  });
});
