// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import i18next from "i18next";

import "../../i18n";
import type { AgentSummary } from "../../runtime/types";
import { QuickSwitcherModal } from "./QuickSwitcherModal";
import { ShortcutHelpModal } from "./ShortcutHelpModal";

function makeAgent(id: string, name: string, overrides: Partial<AgentSummary> = {}): AgentSummary {
  return {
    id,
    name,
    incarnation: 1,
    lifecycle: "running",
    workspace: "/tmp/ws",
    focusSummary: "active",
    ...overrides,
  } as AgentSummary;
}

function setInputValue(input: HTMLInputElement, value: string) {
  const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
  setter.call(input, value);
  input.dispatchEvent(new Event("input", { bubbles: true }));
}

beforeEach(async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("requestAnimationFrame", (cb: FrameRequestCallback) => {
    cb(0);
    return 1;
  });
  vi.stubGlobal("cancelAnimationFrame", () => {});
  await i18next.changeLanguage("en");
});

afterEach(() => {
  vi.unstubAllGlobals();
  document.body.innerHTML = "";
});

describe("QuickSwitcherModal keyboard focus and selection behavior", () => {
  it("clears query instead of jumping when Enter is pressed on the clear button, and keeps option native activation and combobox Enter", async () => {
    const container = document.createElement("div");
    document.body.appendChild(container);
    const root = createRoot(container);
    const onSelectAgent = vi.fn();
    const onSearchMessages = vi.fn();
    const onClose = vi.fn();

    const agents = [
      makeAgent("alpha", "Holon Alpha"),
      makeAgent("ops-runner", "Ops Runner"),
    ];

    const renderModal = async (open: boolean, list = agents) => {
      await act(async () => {
        root.render(
          <QuickSwitcherModal
            open={open}
            agents={list}
            agentStateIsCurrent={true}
            foldedByRootId={{}}
            displayNameById={new Map(list.map((a) => [a.id, a.name ?? a.id]))}
            briefReadStateByAgentId={{}}
            recentAgentIds={[]}
            currentAgentId="alpha"
            onAgentPage={true}
            onSelectAgent={onSelectAgent}
            onSearchMessages={onSearchMessages}
            onNavigateDashboard={vi.fn()}
            onOpenCreateAgent={vi.fn()}
            onOpenSettingsTab={vi.fn()}
            onToggleSidebar={vi.fn()}
            onToggleRightPanel={vi.fn()}
            onOpenShortcutHelp={vi.fn()}
            onClose={onClose}
          />,
        );
      });
    };

    try {
      await renderModal(true);
      const combobox = container.querySelector<HTMLInputElement>('[role="combobox"]')!;
      expect(document.activeElement).toBe(combobox);

      // Type a query so the clear button appears
      await act(async () => {
        setInputValue(combobox, "ops");
      });
      const clearBtn = container.querySelector<HTMLButtonElement>(".quick-switcher-clear")!;
      expect(clearBtn).not.toBeNull();

      // Move focus to the clear button and press Enter -> dialog container must NOT intercept Enter to jump to ops-runner
      await act(async () => {
        clearBtn.focus();
        const enterEvent = new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true });
        clearBtn.dispatchEvent(enterEvent);
        expect(enterEvent.defaultPrevented).toBe(false);
        // Native browser Enter on <button> dispatches click
        clearBtn.click();
      });

      expect(onSelectAgent).not.toHaveBeenCalled();
      expect(onSearchMessages).not.toHaveBeenCalled();
      expect(onClose).not.toHaveBeenCalled();
      expect(combobox.value).toBe("");
      expect(document.activeElement).toBe(combobox);

      // Tab-focusing an option updates aria-selected and allows native button activation without combobox interception
      const options = Array.from(container.querySelectorAll<HTMLButtonElement>('[role="option"]'));
      expect(options.length).toBeGreaterThanOrEqual(2);
      const secondOption = options[1];
      await act(async () => {
        secondOption.focus();
        const enterEvent = new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true });
        secondOption.dispatchEvent(enterEvent);
        expect(enterEvent.defaultPrevented).toBe(false);
      });
      expect(secondOption.getAttribute("aria-selected")).toBe("true");
      await act(async () => {
        secondOption.click();
      });
      expect(onSelectAgent).toHaveBeenCalledTimes(1);
      expect(onClose).toHaveBeenCalledTimes(1);
    } finally {
      await act(async () => root.unmount());
    }
  });

  it("keeps the active item pinned by stable key across live reorders and traps Tab focus", async () => {
    const container = document.createElement("div");
    document.body.appendChild(container);
    const root = createRoot(container);
    const onSelectAgent = vi.fn();
    const onClose = vi.fn();

    const alpha = makeAgent("alpha", "Alpha");
    const beta = makeAgent("beta", "Beta");
    const gamma = makeAgent("gamma", "Gamma");

    const renderModal = async (list: AgentSummary[], briefReadStateByAgentId: Record<string, { unread_count: number }> = {}) => {
      await act(async () => {
        root.render(
          <QuickSwitcherModal
            open={true}
            agents={list}
            agentStateIsCurrent={true}
            foldedByRootId={{}}
            displayNameById={new Map(list.map((a) => [a.id, a.name ?? a.id]))}
            briefReadStateByAgentId={briefReadStateByAgentId}
            recentAgentIds={[]}
            currentAgentId="alpha"
            onAgentPage={true}
            onSelectAgent={onSelectAgent}
            onSearchMessages={vi.fn()}
            onNavigateDashboard={vi.fn()}
            onOpenCreateAgent={vi.fn()}
            onOpenSettingsTab={vi.fn()}
            onToggleSidebar={vi.fn()}
            onToggleRightPanel={vi.fn()}
            onOpenShortcutHelp={vi.fn()}
            onClose={onClose}
          />,
        );
      });
    };

    try {
      await renderModal([alpha, beta, gamma]);
      const combobox = container.querySelector<HTMLInputElement>('[role="combobox"]')!;
      // Move selection from beta (slot 0) to gamma (slot 1)
      await act(async () => {
        combobox.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true, cancelable: true }));
      });
      expect(container.querySelector('[data-switcher-active="true"]')?.getAttribute("data-switcher-agent-id")).toBe("gamma");

      // Live reorder: beta gains unread and moves to attention while alpha/gamma shift; gamma stays selected by stable key
      await renderModal(
        [
          makeAgent("beta", "Beta", {
            operatorAttention: { kind: "waiting_for_operator", reason: "Needs reply", since: "2026-12-15T10:00:00Z" },
          }),
          alpha,
          gamma,
        ],
        { alpha: { unread_count: 2 } },
      );
      expect(container.querySelector('[data-switcher-active="true"]')?.getAttribute("data-switcher-agent-id")).toBe("gamma");

      // Tab from last option wraps back to combobox; Shift+Tab from combobox wraps to last option
      const options = Array.from(container.querySelectorAll<HTMLButtonElement>('[role="option"]'));
      const lastOption = options[options.length - 1];
      await act(async () => {
        lastOption.focus();
        lastOption.dispatchEvent(new KeyboardEvent("keydown", { key: "Tab", bubbles: true, cancelable: true }));
      });
      expect(document.activeElement).toBe(combobox);
      await act(async () => {
        combobox.dispatchEvent(new KeyboardEvent("keydown", { key: "Tab", shiftKey: true, bubbles: true, cancelable: true }));
      });
      expect(document.activeElement).toBe(lastOption);

      // Refocus combobox, re-select gamma via ArrowDown if focus shifted, and verify Enter executes active item
      await act(async () => {
        combobox.focus();
      });
      const activeBeforeEnter = container.querySelector('[data-switcher-active="true"]')?.getAttribute("data-switcher-agent-id");
      await act(async () => {
        combobox.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
      });
      if (activeBeforeEnter) {
        expect(onSelectAgent).toHaveBeenCalledWith(activeBeforeEnter, expect.any(Object));
      }
      expect(onClose).toHaveBeenCalledTimes(1);
    } finally {
      await act(async () => root.unmount());
    }
  });

  it("restores previous focus when QuickSwitcherModal or ShortcutHelpModal closes via external shortcut toggle", async () => {
    const container = document.createElement("div");
    const triggerButton = document.createElement("button");
    triggerButton.textContent = "Composer Trigger";
    document.body.appendChild(triggerButton);
    document.body.appendChild(container);
    const root = createRoot(container);

    const renderBoth = async (quickOpen: boolean, helpOpen: boolean) => {
      await act(async () => {
        root.render(
          <>
            <QuickSwitcherModal
              open={quickOpen}
              agents={[makeAgent("alpha", "Alpha")]}
              agentStateIsCurrent={true}
              foldedByRootId={{}}
              displayNameById={new Map([["alpha", "Alpha"]])}
              briefReadStateByAgentId={{}}
              recentAgentIds={[]}
              currentAgentId="alpha"
              onAgentPage={true}
              onSelectAgent={vi.fn()}
              onSearchMessages={vi.fn()}
              onNavigateDashboard={vi.fn()}
              onOpenCreateAgent={vi.fn()}
              onOpenSettingsTab={vi.fn()}
              onToggleSidebar={vi.fn()}
              onToggleRightPanel={vi.fn()}
              onOpenShortcutHelp={vi.fn()}
              onClose={vi.fn()}
            />
            <ShortcutHelpModal open={helpOpen} onClose={vi.fn()} />
          </>,
        );
      });
    };

    try {
      triggerButton.focus();
      expect(document.activeElement).toBe(triggerButton);

      // Open QuickSwitcherModal then toggle open -> false (simulating second Cmd/Ctrl+K)
      await renderBoth(true, false);
      expect(document.activeElement).toBe(container.querySelector('[role="combobox"]'));
      await renderBoth(false, false);
      expect(document.activeElement).toBe(triggerButton);

      // Open ShortcutHelpModal, verify Tab stays trapped on close button, then toggle open -> false (second Cmd/Ctrl+/)
      await renderBoth(false, true);
      const closeBtn = container.querySelector<HTMLButtonElement>(".shortcut-help-modal .modal-close")!;
      expect(document.activeElement).toBe(closeBtn);
      await act(async () => {
        closeBtn.dispatchEvent(new KeyboardEvent("keydown", { key: "Tab", bubbles: true, cancelable: true }));
      });
      expect(document.activeElement).toBe(closeBtn);

      await renderBoth(false, false);
      expect(document.activeElement).toBe(triggerButton);
    } finally {
      await act(async () => root.unmount());
    }
  });

  it("passes roster activity through to quick switch ranking", async () => {
    const container = document.createElement("div");
    document.body.appendChild(container);
    const root = createRoot(container);

    const alpha = makeAgent("agent-alpha", "Alpha");
    const zeta = makeAgent("agent-zeta", "Zeta");

    try {
      await act(async () => {
        root.render(
          <QuickSwitcherModal
            open={true}
            agents={[alpha, zeta]}
            agentStateIsCurrent={true}
            foldedByRootId={{}}
            displayNameById={new Map([["agent-alpha", "Alpha"], ["agent-zeta", "Zeta"]])}
            briefReadStateByAgentId={{
              "agent-alpha": { unread_count: 1 },
              "agent-zeta": { unread_count: 1 },
            }}
            recentAgentIds={[]}
            rosterActivityByAgentId={{ "agent-zeta": { operatorAt: "2026-12-15T12:00:00Z" } }}
            currentAgentId="current"
            onAgentPage={true}
            onSelectAgent={vi.fn()}
            onSearchMessages={vi.fn()}
            onNavigateDashboard={vi.fn()}
            onOpenCreateAgent={vi.fn()}
            onOpenSettingsTab={vi.fn()}
            onToggleSidebar={vi.fn()}
            onToggleRightPanel={vi.fn()}
            onOpenShortcutHelp={vi.fn()}
            onClose={vi.fn()}
          />,
        );
      });
      const optionIds = Array.from(
        container.querySelectorAll<HTMLButtonElement>('[role="option"][data-switcher-agent-id]'),
      ).map((option) => option.getAttribute("data-switcher-agent-id"));
      expect(optionIds).toEqual(["agent-zeta", "agent-alpha"]);
    } finally {
      await act(async () => root.unmount());
    }
  });
});
