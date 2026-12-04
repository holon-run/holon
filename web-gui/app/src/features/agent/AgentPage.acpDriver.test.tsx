// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { AgentSummary, RuntimeModelCatalog } from "../../runtime/types";
import "../../i18n";
import { AgentPage } from "./AgentPage";

vi.mock("./ConversationTimeline", () => ({
  ConversationSyncStatus: () => null,
  ConversationTimeline: () => null,
}));
vi.mock("./CurrentWorkBar", () => ({ CurrentWorkBar: () => null }));

const baseAgent = {
  id: "acp-agent",
  model: "holon/override-model",
  modelSource: "agent_override",
  modelSelection: "holon/override-model",
  currentRunId: "run-1",
} as AgentSummary;

const catalog: RuntimeModelCatalog = {
  source: "fixture",
  options: [
    {
      model: "override-model",
      routeRef: "holon/override-model",
      provider: "holon",
      providerFamily: "holon",
      endpoint: "https://example.invalid",
      routeProvider: "holon",
      displayName: "Override Model",
      available: true,
      supportsImageInput: false,
      supportsImageGeneration: false,
      supportsReasoningEffort: true,
      reasoningEffortOptions: ["low", "high"],
      serviceTierOptions: ["default", "fast"],
    },
  ],
};

let root: Root;
let host: HTMLDivElement;

class TestResizeObserver {
  constructor(_callback: ResizeObserverCallback) {}
  observe() {}
  unobserve() {}
  disconnect() {}
}

async function render(agent: AgentSummary) {
  await act(async () => root.render(<AgentPage
    agent={agent}
    detail={null}
    sendingPrompt={false}
    modelCatalog={catalog}
    modelCatalogLoading={false}
    conversationReady
    onRefreshModels={vi.fn(async () => {})}
    onSetModel={vi.fn(async () => {})}
    onClearModel={vi.fn(async () => {})}
    onRetrySync={vi.fn()}
    onSendPrompt={vi.fn(async () => {})}
    onAbortCurrentRun={vi.fn(async () => {})}
    onConversationRead={() => true}
    onOpenWorkItem={vi.fn()}
    onOpenTask={vi.fn()}
  />));
}

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("ResizeObserver", TestResizeObserver);
  vi.spyOn(window, "requestAnimationFrame").mockReturnValue(1);
  vi.spyOn(window, "cancelAnimationFrame").mockImplementation(() => {});
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
});

afterEach(async () => {
  await act(async () => root.unmount());
  host.remove();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("AgentPage ACP execution driver composer gating", () => {
  it("hides model/speed/thinking controls for ACP agents and shows the read-only harness label", async () => {
    await render({ ...baseAgent, executionDriver: { kind: "acp", harnessProfile: "antigravity" } });

    const hint = host.querySelector<HTMLElement>(".acp-driver-hint");
    expect(hint).not.toBeNull();
    expect(hint?.textContent).toContain("chosen by ACP harness (antigravity)");
    expect(hint?.querySelector("a")?.getAttribute("href")).toBe("https://github.com/holon-run/holon/issues/4873");

    expect(host.querySelector(".model-button")).toBeNull();
    // No model-button, speed, or thinking triggers inside the model picker.
    expect(host.querySelectorAll(".model-picker button").length).toBe(0);
    // No "next run" promise for ACP sessions, and no model menu portal.
    expect(host.textContent ?? "").not.toContain("Next run selection");
    expect(document.body.textContent ?? "").not.toContain("Next run selection");
    // A historical Holon model override must not surface as the effective model.
    expect(host.textContent ?? "").not.toContain("Override Model");
  });

  it("keeps native model, speed, and thinking controls when no ACP driver is present", async () => {
    await render({ ...baseAgent, executionDriver: { kind: "native" } });

    expect(host.querySelector(".acp-driver-hint")).toBeNull();
    expect(host.querySelector(".model-button")).not.toBeNull();
    expect(host.querySelectorAll(".model-picker .model-button").length).toBe(1);
    expect(host.textContent ?? "").toContain("override-model");
  });
});
