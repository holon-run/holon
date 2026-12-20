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
const defaultOption = () => menu()!.querySelector<HTMLButtonElement>(".model-option")!;
const choiceButtons = () => Array.from(menu()!.querySelectorAll<HTMLButtonElement>("button[data-model-choice]"));
const choiceOption = (name: string) => choiceButtons()
  .find((button) => button.querySelector("strong")?.textContent === name)!;
const searchInput = () => menu()?.querySelector<HTMLInputElement>(".model-browser-search input") ?? null;
const open = () => act(async () => trigger().click());

async function render(
  agent: AgentSummary,
  onSetAcpModel?: (model: string | null) => Promise<void>,
  onRefreshAcpModels?: () => Promise<void>,
  onSetAcpThinkingLevel?: (level: string | null) => Promise<void>,
) {
  await act(async () => root.render(<AgentPage
    agent={agent}
    detail={null}
    sendingPrompt={false}
    modelCatalog={catalog}
    modelCatalogLoading={false}
    conversationReady
    onRefreshModels={vi.fn(async () => {})}
    onSetAcpModel={onSetAcpModel}
    onSetAcpThinkingLevel={onSetAcpThinkingLevel}
    onRefreshAcpModels={onRefreshAcpModels}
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
  it("shows a single ACP entry and a neutral empty catalog without refresh controls when no choices exist", async () => {
    await render(acpAgent);
    expect(trigger().textContent).toContain("Model: Default");
    expect(host.querySelectorAll(".model-picker button")).toHaveLength(1);
    expect(host.textContent).not.toContain("override-model");
    expect(host.querySelector('a[href*="/issues/4873"]')).toBeNull();
    await open();
    expect(menu()?.parentElement).toBe(document.body);
    expect(menu()?.querySelector(".acp-model-empty")?.textContent).toContain("No models are available");
    expect(menu()?.querySelector('[role="alert"]')).toBeNull();
    expect(menu()?.querySelector("button, select, a, input")).toBeNull();
    expect(menu()?.textContent).not.toContain("next turn");
    expect(menu()?.textContent?.toLowerCase()).not.toContain("refresh");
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
    expect(defaultOption().querySelector("strong")?.textContent).toBe("Default");
    expect(defaultOption().querySelector("small")?.textContent).toBe("Alpha Model");
    expect(defaultOption().disabled).toBe(true);
    expect(choiceButtons().map((button) => button.querySelector("strong")?.textContent))
      .toEqual(["Alpha Model", "Beta Model"]);
    expect(choiceButtons().map((button) => button.querySelector("span")?.textContent))
      .toEqual(["alpha", "beta"]);
    expect(document.activeElement).toBe(searchInput());
    await act(async () => choiceOption("Beta Model").click());
    expect(save).toHaveBeenCalledExactlyOnceWith("beta");
    expect(menu()).toBeNull();
    expect(trigger().textContent).toContain("Model: Beta Model");
    expect(host.textContent).not.toContain("next turn");
  });

  it("filters advertised choices by name or id, shows a distinct no-match state, and moves focus with arrow keys without submitting", async () => {
    const save = vi.fn(async (_id: string | null) => {});
    const manyChoices = [
      { id: "gemini-4-neon", name: "Gemini 4 Neon" },
      { id: "gemini-4-carbon", name: "Gemini 4 Carbon" },
      { id: "orch-argon", name: "Orchestrator (Argon)" },
    ];
    await render({
      ...acpAgent,
      acpModel: { source: "agent", requested_model: "gemini-4-carbon", choices: manyChoices, attempt: "confirmed" },
    }, save);
    await open();

    // Selected model appears first under Selected model, remaining under Available models.
    const sectionHeadings = Array.from(menu()!.querySelectorAll(".model-browser-results h3"), (h) => h.textContent);
    expect(sectionHeadings).toEqual(["Selected model", "Available models"]);
    expect(choiceButtons().map((button) => button.querySelector("strong")?.textContent))
      .toEqual(["Gemini 4 Carbon", "Gemini 4 Neon", "Orchestrator (Argon)"]);
    expect(defaultOption().disabled).toBe(false);
    expect(defaultOption().querySelector("small")?.textContent).toBe("Clear agent override");

    // Arrow keys move focus only and never invoke onSelect; Enter in search input does not submit.
    const input = searchInput()!;
    const enterEvent = new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true });
    await act(async () => input.dispatchEvent(enterEvent));
    expect(enterEvent.defaultPrevented).toBe(true);
    await act(async () => input.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true })));
    expect(document.activeElement).toBe(choiceButtons()[0]);
    await act(async () => choiceButtons()[0].dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true })));
    expect(document.activeElement).toBe(choiceButtons()[1]);
    await act(async () => choiceButtons()[1].dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowUp", bubbles: true })));
    expect(document.activeElement).toBe(choiceButtons()[0]);
    expect(save).not.toHaveBeenCalled();

    // Filter by model id.
    await act(async () => {
      const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
      setter.call(input, "orch-argon");
      input.dispatchEvent(new Event("input", { bubbles: true }));
    });
    expect(choiceButtons().map((button) => button.querySelector("strong")?.textContent))
      .toEqual(["Orchestrator (Argon)"]);

    // No-match filter is distinct from empty-session and alert error states.
    await act(async () => {
      const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
      setter.call(input, "nonexistent-model");
      input.dispatchEvent(new Event("input", { bubbles: true }));
    });
    expect(choiceButtons()).toHaveLength(0);
    expect(menu()?.querySelector(".acp-model-empty")).toBeNull();
    expect(menu()?.querySelector('[role="alert"]')).toBeNull();
    expect(menu()?.querySelector(".model-browser-results [role=\"status\"]")?.textContent)
      .toContain("No matching models");
    expect(save).not.toHaveBeenCalled();
  });

  it("keeps header, default row, and search outside the scrollable results region for long lists", async () => {
    const longList = Array.from({ length: 24 }, (_, idx) => ({
      id: `model-${idx + 1}`,
      name: `Model Option ${idx + 1}`,
    }));
    await render({
      ...acpAgent,
      acpModel: { source: "harness", choices: longList, current_model: "model-1" },
    }, vi.fn(async () => {}));
    await open();

    const dialog = menu()!;
    const browser = dialog.querySelector<HTMLDivElement>(":scope > .model-browser");
    const results = browser?.querySelector<HTMLDivElement>(":scope > .model-browser-results");
    expect(browser).not.toBeNull();
    expect(results).not.toBeNull();
    expect(results?.contains(dialog.querySelector(".model-menu-header"))).toBe(false);
    expect(results?.contains(defaultOption())).toBe(false);
    expect(results?.contains(searchInput())).toBe(false);
    expect(results?.querySelectorAll("button[data-model-choice]")).toHaveLength(24);
  });

  it("keeps the previous choice and lets the user retry a failed preference write", async () => {
    const save = vi.fn<(id: string | null) => Promise<void>>()
      .mockRejectedValueOnce(new Error("network failure")).mockResolvedValueOnce(undefined);
    await render({
      ...acpAgent,
      acpModel: { source: "agent", requested_model: "alpha", choices, attempt: "confirmed" },
    }, save);
    await open();
    await act(async () => choiceOption("Beta Model").click());
    expect(menu()?.querySelector('[role="alert"]')?.textContent).toContain("Couldn't save the model choice");
    expect(menu()?.textContent).not.toContain("next turn");
    expect(trigger().textContent).toContain("Model: Alpha Model");
    await act(async () => choiceOption("Beta Model").click());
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
    expect(menu()?.querySelector(".acp-model-empty")?.textContent).toContain("No models are available");
    expect(menu()?.querySelector(".model-browser")).toBeNull();
    await act(async () => defaultOption().click());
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

  it("exposes Refresh only when server advertises capability, shows cached hint, and preserves cached choices on refresh error", async () => {
    const save = vi.fn(async (_id: string | null) => {});
    const refresh = vi.fn<() => Promise<void>>()
      .mockResolvedValueOnce(undefined)
      .mockRejectedValueOnce(new Error("harness auth failed"));

    await render({
      ...acpAgent,
      acpModel: { source: "harness", choices: [], can_refresh_choices: true },
    }, save, refresh);
    await open();

    // Opening must not implicitly spawn a probe.
    expect(refresh).not.toHaveBeenCalled();
    const refreshBtn = menu()?.querySelector<HTMLButtonElement>(".model-menu-header button");
    expect(refreshBtn?.textContent).toBe("Refresh");
    expect(menu()?.querySelector(".acp-model-empty")?.textContent).toContain("click Refresh");

    await act(async () => refreshBtn!.click());
    expect(refresh).toHaveBeenCalledTimes(1);

    // Rerender with cached choices and simulate a failing refresh: error displays while cached choices remain usable.
    await render({
      ...acpAgent,
      acpModel: {
        source: "harness",
        choices,
        choices_source: "cached",
        can_refresh_choices: true,
      },
    }, save, refresh);
    expect(menu()?.textContent).toContain("Cached from a previous session");
    await act(async () => menu()?.querySelector<HTMLButtonElement>(".model-menu-header button")!.click());
    expect(menu()?.querySelector('[role="alert"]')?.textContent).toContain("harness auth failed");
    expect(choiceButtons()).toHaveLength(2);
    await act(async () => choiceOption("Alpha Model").click());
    expect(save).toHaveBeenCalledExactlyOnceWith("alpha");
  });

  it("shows ACP thinking level picker when thinking_choices exist, distinguishes default vs override, switches/clears, and hides when model removes thought_level", async () => {
    const saveThinking = vi.fn(async (_level: string | null) => {});
    const fourTiers = [
      { value: "low", name: "Low" },
      { value: "medium", name: "Medium" },
      { value: "high", name: "High" },
      { value: "xhigh", name: "Extra" },
    ];

    // 1. Harness default state: shows "Default (High)" without override indicator.
    await render(
      {
        ...acpAgent,
        acpModel: {
          source: "harness",
          choices,
          current_model: "alpha",
          thinking_source: "harness",
          current_thinking_level: "high",
          thinking_choices: fourTiers,
        },
      },
      undefined,
      undefined,
      saveThinking,
    );
    const thinkingBtn = () => host.querySelector<HTMLButtonElement>(".thinking-button");
    expect(thinkingBtn()).not.toBeNull();
    expect(thinkingBtn()?.classList.contains("is-override")).toBe(false);
    expect(thinkingBtn()?.textContent).toContain("Default (High)");

    // Open popover, inspect all 4 choices + Default, and pick "Extra" (value: "xhigh").
    await act(async () => thinkingBtn()!.click());
    const popover = () => host.querySelector<HTMLDivElement>(".thinking-popover");
    const optionButtons = () => Array.from(popover()!.querySelectorAll<HTMLButtonElement>(".reasoning-options button"));
    expect(optionButtons().map((btn) => btn.textContent)).toEqual([
      "Default (High)",
      "Low",
      "Medium",
      "High",
      "Extra",
    ]);
    await act(async () => optionButtons()[4].click());
    expect(saveThinking).toHaveBeenCalledWith("xhigh");
    expect(thinkingBtn()?.classList.contains("is-override")).toBe(true);
    expect(thinkingBtn()?.textContent).toBe("Extra");

    // 2. Server confirms Agent override state, then user clears back to Default.
    await render(
      {
        ...acpAgent,
        acpModel: {
          source: "harness",
          choices,
          current_model: "alpha",
          thinking_source: "agent",
          requested_thinking_level: "xhigh",
          thinking_attempt: "confirmed",
          current_thinking_level: "xhigh",
          thinking_choices: fourTiers,
        },
      },
      undefined,
      undefined,
      saveThinking,
    );
    expect(thinkingBtn()?.classList.contains("is-override")).toBe(true);
    expect(thinkingBtn()?.textContent).toBe("Extra");
    await act(async () => thinkingBtn()!.click());
    await act(async () => optionButtons()[0].click());
    expect(saveThinking).toHaveBeenLastCalledWith(null);
    expect(thinkingBtn()?.classList.contains("is-override")).toBe(false);

    // 3. Switching to a model without thought_level (e.g. Orchestrator) hides the picker completely.
    await render(
      {
        ...acpAgent,
        acpModel: {
          source: "agent",
          requested_model: "gemini-pro-orchestrator",
          choices,
          current_model: "gemini-pro-orchestrator",
          thinking_choices: [],
        },
      },
      undefined,
      undefined,
      saveThinking,
    );
    expect(thinkingBtn()).toBeNull();
  });

  it("hides stale current_thinking_level during pending model switches and hides thinking picker while a model switch is in flight", async () => {
    let resolveModelSwitch!: () => void;
    const saveModel = vi.fn(
      (_id: string | null) =>
        new Promise<void>((resolve) => {
          resolveModelSwitch = resolve;
        }),
    );
    const saveThinking = vi.fn(async (_level: string | null) => {});
    const threeTiers = [
      { value: "low", name: "Low" },
      { value: "medium", name: "Medium" },
      { value: "high", name: "High" },
    ];
    const fourTiers = [...threeTiers, { value: "xhigh", name: "Extra" }];

    // Pending model switch: live session is still on alpha (xhigh), but user selected beta (3 tiers).
    // Default label must NOT show alpha's stale `Extra`/`xhigh` level.
    await render(
      {
        ...acpAgent,
        acpModel: {
          source: "agent",
          requested_model: "beta",
          current_model: "alpha",
          choices,
          thinking_source: "harness",
          current_thinking_level: "xhigh",
          thinking_choices: threeTiers,
        },
      },
      saveModel,
      undefined,
      saveThinking,
    );
    const thinkingBtn = () => host.querySelector<HTMLButtonElement>(".thinking-button");
    expect(thinkingBtn()?.textContent).toBe("Default");
    expect(thinkingBtn()?.textContent).not.toContain("xhigh");
    expect(thinkingBtn()?.textContent).not.toContain("Extra");

    // While an in-flight model switch is running from alpha (4 tiers) to beta, hide the stale thinking picker.
    await render(
      {
        ...acpAgent,
        acpModel: {
          source: "agent",
          requested_model: "alpha",
          current_model: "alpha",
          choices,
          thinking_source: "harness",
          current_thinking_level: "high",
          thinking_choices: fourTiers,
        },
      },
      saveModel,
      undefined,
      saveThinking,
    );
    expect(thinkingBtn()).not.toBeNull();
    await act(async () => host.querySelector<HTMLButtonElement>(".model-button")!.click());
    const betaChoice = Array.from(document.querySelectorAll<HTMLButtonElement>("button[data-model-choice]"))
      .find((btn) => btn.textContent?.includes("Beta"))!;
    await act(async () => betaChoice.click());
    expect(saveModel).toHaveBeenCalledWith("beta");
    // While saving is in flight, the thinking button is disabled; once saved and awaiting
    // the new projection for beta, stale choices from alpha are hidden completely.
    expect(thinkingBtn()?.disabled).toBe(true);
    await act(async () => resolveModelSwitch());
    expect(thinkingBtn()).toBeNull();
  });

  it("shows thinking save failure feedback and disables thinking button while saving", async () => {
    let resolveSave!: () => void;
    let rejectFirst = true;
    const saveThinking = vi.fn((_level: string | null) => {
      if (rejectFirst) {
        rejectFirst = false;
        return Promise.reject(new Error("network down"));
      }
      return new Promise<void>((resolve) => {
        resolveSave = resolve;
      });
    });
    const fourTiers = [
      { value: "low", name: "Low" },
      { value: "medium", name: "Medium" },
      { value: "high", name: "High" },
      { value: "xhigh", name: "Extra" },
    ];
    await render(
      {
        ...acpAgent,
        acpModel: {
          source: "harness",
          choices,
          current_model: "alpha",
          thinking_source: "harness",
          current_thinking_level: "high",
          thinking_choices: fourTiers,
        },
      },
      vi.fn(async () => {}),
      undefined,
      saveThinking,
    );

    const thinkingBtn = () => host.querySelector<HTMLButtonElement>(".thinking-button")!;
    const openThinking = () => act(async () => thinkingBtn().click());

    // First click fails -> displays failure message inside popover and keeps default state.
    await openThinking();
    await act(async () => {
      host.querySelectorAll<HTMLButtonElement>(".thinking-popover .reasoning-options button")[1].click();
    });
    expect(thinkingBtn().classList.contains("is-override")).toBe(false);
    await openThinking();
    expect(host.querySelector(".thinking-popover .composer-option-description")?.textContent)
      .toContain("Couldn't save the thinking level");

    // Second click stays in-flight -> button is disabled until promise resolves.
    await act(async () => {
      host.querySelectorAll<HTMLButtonElement>(".thinking-popover .reasoning-options button")[4].click();
    });
    expect(thinkingBtn().disabled).toBe(true);
    await act(async () => {
      resolveSave();
    });
    expect(thinkingBtn().disabled).toBe(false);
    expect(thinkingBtn().classList.contains("is-override")).toBe(true);
    expect(thinkingBtn().textContent).toBe("Extra");
  });

  it("shows an error banner with one-click clear when thinking_attempt fails and dismisses on recovery", async () => {
    const saveThinking = vi.fn(async (_level: string | null) => {});
    const threeTiers = [
      { value: "low", name: "Low" },
      { value: "medium", name: "Medium" },
      { value: "high", name: "High" },
    ];
    const failureMessage = 'Thinking level "xhigh" is not offered for model "Gemini 4 Carbon". Available: low, medium, high';

    await render(
      {
        ...acpAgent,
        acpModel: {
          source: "agent",
          requested_model: "gemini-4-carbon",
          current_model: "gemini-4-carbon",
          choices,
          thinking_source: "agent",
          requested_thinking_level: "xhigh",
          thinking_attempt: "failed",
          thinking_failure: failureMessage,
          current_thinking_level: "high",
          thinking_choices: threeTiers,
        },
      },
      undefined,
      undefined,
      saveThinking,
    );

    const banner = () => host.querySelector<HTMLDivElement>(".acp-model-error");
    expect(banner()).not.toBeNull();
    expect(banner()?.querySelector('[role="alert"]')?.textContent).toContain(failureMessage);
    const clearButton = banner()?.querySelector<HTMLButtonElement>("button");
    expect(clearButton?.textContent).toBe("Clear agent override");
    expect(clearButton?.disabled).toBe(false);

    // Dropdown description retains the existing failure hint.
    await act(async () => host.querySelector<HTMLButtonElement>(".thinking-button")!.click());
    expect(host.querySelector(".thinking-popover .composer-option-description")?.textContent).toContain(failureMessage);

    // Clicking one-click clear invokes onSetAcpThinkingLevel(null) and removes the banner.
    await act(async () => clearButton!.click());
    expect(saveThinking).toHaveBeenCalledExactlyOnceWith(null);
    expect(banner()).toBeNull();
    expect(host.querySelector<HTMLButtonElement>(".thinking-button")?.classList.contains("is-override")).toBe(false);
    expect(host.querySelector<HTMLButtonElement>(".thinking-button")?.textContent).toContain("Default (High)");

    // Fresh projection after recovery keeps the banner hidden.
    await render(
      {
        ...acpAgent,
        acpModel: {
          source: "agent",
          requested_model: "gemini-4-carbon",
          current_model: "gemini-4-carbon",
          choices,
          thinking_source: "harness",
          current_thinking_level: "high",
          thinking_choices: threeTiers,
        },
      },
      undefined,
      undefined,
      saveThinking,
    );
    expect(banner()).toBeNull();
  });

  it("allows one-click clear even when thinking_choices is empty and lets the user retry after a clear failure", async () => {
    const saveThinking = vi.fn<(level: string | null) => Promise<void>>()
      .mockRejectedValueOnce(new Error("network failure"))
      .mockResolvedValueOnce(undefined);
    const failureMessage = 'Thinking level "xhigh" is not supported by this model.';

    // Missing thinking_failure does not render the banner.
    await render(
      {
        ...acpAgent,
        acpModel: {
          source: "agent",
          requested_model: "gemini-pro-orchestrator",
          current_model: "gemini-pro-orchestrator",
          choices,
          thinking_source: "agent",
          requested_thinking_level: "xhigh",
          thinking_attempt: "failed",
          thinking_choices: [],
        },
      },
      undefined,
      undefined,
      saveThinking,
    );
    const banner = () => host.querySelector<HTMLDivElement>(".acp-model-error");
    expect(banner()).toBeNull();

    await render(
      {
        ...acpAgent,
        acpModel: {
          source: "agent",
          requested_model: "gemini-pro-orchestrator",
          current_model: "gemini-pro-orchestrator",
          choices,
          thinking_source: "agent",
          requested_thinking_level: "xhigh",
          thinking_attempt: "failed",
          thinking_failure: failureMessage,
          thinking_choices: [],
        },
      },
      undefined,
      undefined,
      saveThinking,
    );

    expect(host.querySelector(".thinking-button")).toBeNull();
    expect(banner()?.querySelector('[role="alert"]')?.textContent).toContain(failureMessage);

    // First clear attempt fails -> banner remains visible with save-error feedback for retry.
    await act(async () => banner()!.querySelector<HTMLButtonElement>("button")!.click());
    expect(saveThinking).toHaveBeenCalledTimes(1);
    expect(saveThinking).toHaveBeenLastCalledWith(null);
    expect(banner()?.querySelector('[role="alert"]')?.textContent).toContain(failureMessage);
    expect(banner()?.querySelector('[role="alert"]')?.textContent).toContain("Couldn't save the thinking level");
    expect(banner()?.querySelector<HTMLButtonElement>("button")?.disabled).toBe(false);

    // Retry succeeds -> banner disappears.
    await act(async () => banner()!.querySelector<HTMLButtonElement>("button")!.click());
    expect(saveThinking).toHaveBeenCalledTimes(2);
    expect(saveThinking).toHaveBeenLastCalledWith(null);
    expect(banner()).toBeNull();
  });
});
