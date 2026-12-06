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

const acpAgent: AgentSummary = {
  ...baseAgent,
  currentRunId: undefined,
  executionDriver: { kind: "acp", harnessProfile: "antigravity" },
};
const choices = [{ id: "alpha", name: "Alpha Model" }, { id: "beta", name: "Beta Model" }];
const trigger = () => host.querySelector<HTMLButtonElement>(".model-button")!;
const menu = () => document.body.querySelector<HTMLDivElement>(".model-menu");
const option = (name: string) => Array.from(menu()!.querySelectorAll<HTMLButtonElement>(".model-option"))
  .find((button) => button.textContent === name)!;
const open = () => act(async () => trigger().click());

async function render(agent: AgentSummary, onSetAcpModel?: (model: string | null) => Promise<void>) {
  await act(async () => root.render(<AgentPage
    agent={agent}
    detail={null}
    sendingPrompt={false}
    modelCatalog={catalog}
    modelCatalogLoading={false}
    conversationReady
    onRefreshModels={vi.fn(async () => {})}
    onSetAcpModel={onSetAcpModel}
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
  vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(
    () => new DOMRect(20, 200, 80, 30),
  );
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
  it("shows a single ACP entry and an empty catalog in the same portal as the native picker", async () => {
    await render(acpAgent);
    expect(trigger().textContent).toContain("Model: Default");
    expect(host.querySelectorAll(".model-picker button")).toHaveLength(1);
    expect(host.textContent).not.toContain("override-model");
    expect(host.querySelector('a[href*="/issues/4873"]')).toBeNull();
    await open();
    expect(menu()?.parentElement).toBe(document.body);
    expect(menu()?.textContent).toContain("No models are available");
    expect(menu()?.querySelector("button, select, a")).toBeNull();
    expect(menu()?.textContent).not.toContain("next turn");
    await act(async () => menu()?.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true })));
    expect(menu()).toBeNull();
    expect(document.activeElement).toBe(trigger());
  });

  it("saves an advertised model with one click and shows the choice before a fresh projection", async () => {
    const save = vi.fn(async (_id: string | null) => {});
    await render({
      ...acpAgent,
      currentRunId: "run-1",
      acpModel: { source: "profile", requested_model: "alpha", choices, attempt: "pending", current_model: "old" },
    }, save);
    expect(trigger().textContent).toContain("Model: Alpha Model");
    expect(host.textContent).not.toContain("next turn");
    await open();
    expect(menu()?.textContent).toContain("Your selection applies on the next turn");
    expect(Array.from(menu()!.querySelectorAll(".model-option"), (button) => button.textContent))
      .toEqual(["Default", "Alpha Model", "Beta Model"]);
    await act(async () => option("Beta Model").click());
    expect(save).toHaveBeenCalledExactlyOnceWith("beta");
    expect(menu()).toBeNull();
    expect(trigger().textContent).toContain("Model: Beta Model");
    expect(host.textContent).not.toContain("next turn");
  });

  it("keeps the previous choice and lets the user retry a failed preference write", async () => {
    const save = vi.fn<(id: string | null) => Promise<void>>()
      .mockRejectedValueOnce(new Error("network failure")).mockResolvedValueOnce(undefined);
    await render({
      ...acpAgent,
      acpModel: { source: "agent", requested_model: "alpha", choices, attempt: "confirmed" },
    }, save);
    await open();
    await act(async () => option("Beta Model").click());
    expect(menu()?.querySelector('[role="alert"]')?.textContent).toContain("Couldn't save the model choice");
    expect(menu()?.textContent).not.toContain("next turn");
    expect(trigger().textContent).toContain("Model: Alpha Model");
    await act(async () => option("Beta Model").click());
    expect(menu()).toBeNull();
    expect(trigger().textContent).toContain("Model: Beta Model");
  });

  it("explains an execution-time rejection and allows resetting even without choices", async () => {
    const save = vi.fn(async (_id: string | null) => {});
    await render({
      ...acpAgent,
      acpModel: { source: "agent", requested_model: "alpha", choices: [], attempt: "failed" },
    }, save);
    expect(host.querySelector(".acp-model-error")?.textContent).toContain("wasn't sent to the model");
    await act(async () => host.querySelector<HTMLButtonElement>(".acp-model-error button")!.click());
    expect(menu()?.textContent).toContain("No models are available");
    await act(async () => option("Default").click());
    expect(save).toHaveBeenCalledExactlyOnceWith(null);
    expect(host.querySelector(".acp-model-error")).toBeNull();
    expect(trigger().textContent).toContain("Model: Default");
    await render({
      ...acpAgent,
      acpModel: { source: "harness", choices: [], current_model: "peer-echo" },
    });
    expect(trigger().textContent).toContain("Model: peer-echo");
  });

  it("keeps native model, speed, and thinking controls when no ACP driver is present", async () => {
    await render({ ...baseAgent, executionDriver: { kind: "native" } });

    expect(host.querySelector(".model-button")).not.toBeNull();
    expect(host.querySelectorAll(".model-picker .model-button").length).toBe(1);
    expect(host.querySelectorAll(".composer-option-button")).toHaveLength(2);
    expect(host.textContent ?? "").toContain("override-model");
  });
});
