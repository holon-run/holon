// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import "../../i18n";
import { useRuntimeStore } from "../../runtime/runtime-store";
import type { AgentSummary } from "../../runtime/types";
import { AgentOverviewPanel } from "./AgentOverviewPanel";

const initial = useRuntimeStore.getState();
let root: Root;
let host: HTMLDivElement;

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  useRuntimeStore.setState({
    bootstrap: { ...initial.bootstrap, connection: { ...initial.bootstrap.connection, error: undefined } },
    discovery: { ...initial.discovery, freshness: "fresh" },
  });
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
});

afterEach(async () => {
  await act(async () => root.unmount());
  host.remove();
  useRuntimeStore.setState(initial, true);
  vi.unstubAllGlobals();
});

async function renderAgent(overrides: Partial<AgentSummary>) {
  const agent: AgentSummary = {
    id: "agy-agent",
    badge: "A",
    profile: "",
    lifecycle: "idle",
    focusSummary: "",
    workspace: "",
    attention: "",
    model: "openai@default/gpt-5.4",
    footer: "",
    subtitle: "",
    lastBrief: "",
    lastTurnTime: "",
    pending: 0,
    activeTaskCount: 0,
    waitingCount: 0,
    posture: "idle",
    postureReason: "ready",
    tasks: [],
    ...overrides,
  };
  await act(async () =>
    root.render(
      <AgentOverviewPanel
        agent={agent}
        onOpenWorkItemDetail={vi.fn()}
        onOpenTask={vi.fn()}
        onRefreshAgentSkills={vi.fn()}
        onDisableAgentSkill={vi.fn()}
        onOpenSkill={vi.fn()}
        onOpenSkillManager={vi.fn()}
        onBrowseFiles={vi.fn()}
      />,
    ),
  );
}

function inspectorFactMap(): Record<string, string> {
  const facts: Record<string, string> = {};
  for (const row of host.querySelectorAll(".inspector-facts > div")) {
    const dt = row.querySelector("dt")?.textContent?.trim();
    const dd = row.querySelector("dd")?.textContent?.trim();
    if (dt && dd != null) facts[dt] = dd;
  }
  return facts;
}

describe("AgentOverviewPanel Identity & Runtime ACP model and driver display", () => {
  it("shows native driver and compact native model route for native agents", async () => {
    await renderAgent({ executionDriver: { kind: "native" } });
    const facts = inspectorFactMap();
    expect(facts.Driver).toBe("Native");
    expect(facts.Model).toBe("openai/gpt-5.4");
  });

  it("shows ACP profile and current model label when confirmed", async () => {
    await renderAgent({
      executionDriver: { kind: "acp", harnessProfile: "antigravity" },
      acpModel: {
        source: "agent",
        requested_model: "claude-sonnet-4-6",
        current_model: "claude-sonnet-4-6",
        last_confirmed_model: "claude-sonnet-4-6",
        attempt: "confirmed",
        choices: [{ id: "claude-sonnet-4-6", name: "Claude Sonnet 4.6" }],
      },
    });
    const facts = inspectorFactMap();
    expect(facts.Driver).toBe("ACP · antigravity");
    expect(facts.Model).toBe("Claude Sonnet 4.6");
    expect(facts.Model).not.toContain("gpt-5.4");
  });

  it("shows current model with next switch hint when requested model differs", async () => {
    await renderAgent({
      executionDriver: { kind: "acp", harnessProfile: "antigravity" },
      acpModel: {
        source: "agent",
        requested_model: "gemini-2.5-pro",
        current_model: "claude-sonnet-4-6",
        attempt: "pending",
        choices: [
          { id: "claude-sonnet-4-6", name: "Claude Sonnet 4.6" },
          { id: "gemini-2.5-pro", name: "Gemini 2.5 Pro" },
        ],
      },
    });
    const facts = inspectorFactMap();
    expect(facts.Model).toBe("Claude Sonnet 4.6 (next: Gemini 2.5 Pro)");
  });

  it("falls back to last_confirmed_model when cold", async () => {
    await renderAgent({
      executionDriver: { kind: "acp", harnessProfile: "antigravity" },
      acpModel: {
        source: "harness",
        last_confirmed_model: "claude-sonnet-4-6",
        choices: [],
      },
    });
    const facts = inspectorFactMap();
    expect(facts.Model).toBe("claude-sonnet-4-6");
  });

  it("shows requested_model with pending or failed state when unconfirmed", async () => {
    await renderAgent({
      executionDriver: { kind: "acp", harnessProfile: "antigravity" },
      acpModel: {
        source: "agent",
        requested_model: "gemini-2.5-pro",
        attempt: "pending",
        choices: [],
      },
    });
    expect(inspectorFactMap().Model).toBe("gemini-2.5-pro (pending)");

    await renderAgent({
      executionDriver: { kind: "acp", harnessProfile: "antigravity" },
      acpModel: {
        source: "agent",
        requested_model: "gemini-2.5-pro",
        attempt: "failed",
        choices: [],
      },
    });
    expect(inspectorFactMap().Model).toBe("gemini-2.5-pro (failed)");
  });

  it("shows Harness default when no ACP model is requested or confirmed", async () => {
    await renderAgent({
      executionDriver: { kind: "acp", harnessProfile: "antigravity" },
      acpModel: {
        source: "harness",
        choices: [],
      },
    });
    const facts = inspectorFactMap();
    expect(facts.Driver).toBe("ACP · antigravity");
    expect(facts.Model).toBe("Harness default");
    expect(facts.Model).not.toContain("gpt-5.4");
  });

  it("shows localized Unknown for missing or unrecognized drivers without echoing raw kind", async () => {
    await renderAgent({ executionDriver: undefined, model: "openai@default/gpt-5.4" });
    expect(inspectorFactMap()).toMatchObject({
      Driver: "Unknown",
      Model: "openai/gpt-5.4",
    });

    await renderAgent({ executionDriver: undefined, model: "" });
    expect(inspectorFactMap()).toMatchObject({
      Driver: "Unknown",
      Model: "Unknown",
    });

    await renderAgent({
      executionDriver: { kind: "future_driver" },
      model: "",
      acpModel: { source: "agent", current_model: "gemini-2.5-pro", choices: [] },
    });
    const facts = inspectorFactMap();
    expect(facts.Driver).toBe("Unknown");
    expect(facts.Driver).not.toContain("future_driver");
    expect(facts.Model).toBe("Unknown");
  });
});
