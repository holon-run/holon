import { describe, expect, it } from "vitest";

import { buildSidebarRosterModel } from "../app/sidebar-roster";
import type { AgentSummary } from "../runtime/types";
import {
  SHORTCUT_DEFINITIONS,
  flattenSidebarNavigableAgents,
  formatShortcutHint,
  handleDialogTabTrap,
  hasOpenDialog,
  isApplePlatform,
  matchGlobalShortcut,
  readRecentAgentIds,
  recordRecentAgentId,
  stepAgentSelection,
  stepAttentionAgentSelection,
  type BriefReadSummary,
} from "./keyboard-shortcuts";

function makeKeyEvent(overrides: Partial<KeyboardEvent> = {}) {
  return {
    key: "",
    code: "",
    metaKey: false,
    ctrlKey: false,
    altKey: false,
    shiftKey: false,
    isComposing: false,
    keyCode: 0,
    target: null,
    ...overrides,
  };
}

function makeAgent(id: string, overrides: Partial<AgentSummary> = {}): AgentSummary {
  return {
    id,
    name: id,
    incarnation: 1,
    lifecycle: "running",
    workspace: "/tmp/ws",
    focusSummary: "active",
    ...overrides,
  } as AgentSummary;
}

describe("keyboard-shortcuts", () => {
  it("matches global shortcuts cleanly and separates Alt+Up from Alt+Shift+Up", () => {
    expect(matchGlobalShortcut(makeKeyEvent({ key: "k", metaKey: true }))).toBe("quickSwitcher");
    expect(matchGlobalShortcut(makeKeyEvent({ key: "K", ctrlKey: true }))).toBe("quickSwitcher");
    expect(matchGlobalShortcut(makeKeyEvent({ key: "f", metaKey: true, shiftKey: true }))).toBe("messageSearch");
    expect(matchGlobalShortcut(makeKeyEvent({ key: "f", metaKey: true }))).toBeNull();
    expect(matchGlobalShortcut(makeKeyEvent({ key: "b", ctrlKey: true }))).toBe("toggleSidebar");
    expect(matchGlobalShortcut(makeKeyEvent({ key: "\\", metaKey: true }))).toBe("toggleRightPanel");
    expect(matchGlobalShortcut(makeKeyEvent({ key: "/", metaKey: true }))).toBe("shortcutHelp");
    expect(matchGlobalShortcut(makeKeyEvent({ key: "ArrowUp", altKey: true }))).toBe("prevAgent");
    expect(matchGlobalShortcut(makeKeyEvent({ key: "ArrowDown", altKey: true }))).toBe("nextAgent");
    expect(matchGlobalShortcut(makeKeyEvent({ key: "ArrowUp", altKey: true, shiftKey: true }))).toBe("prevAttentionAgent");
    expect(matchGlobalShortcut(makeKeyEvent({ key: "ArrowDown", altKey: true, shiftKey: true }))).toBe("nextAttentionAgent");
    expect(matchGlobalShortcut(makeKeyEvent({ key: "Escape", shiftKey: true }))).toBe("focusComposer");
  });

  it("blocks IME composition, defaultPrevented events, single-key shortcuts, and Alt/Alt+Shift arrow shortcuts inside editable targets", () => {
    const textarea = { tagName: "TEXTAREA" } as unknown as EventTarget;
    const input = { tagName: "INPUT" } as unknown as EventTarget;
    const select = { tagName: "SELECT" } as unknown as EventTarget;
    const contentEditable = {
      tagName: "DIV",
      isContentEditable: true,
      getAttribute: (name: string) => (name === "contenteditable" ? "true" : null),
    } as unknown as EventTarget;
    const roleTextbox = {
      tagName: "DIV",
      isContentEditable: false,
      getAttribute: (name: string) => (name === "role" ? "textbox" : null),
    } as unknown as EventTarget;

    expect(matchGlobalShortcut(makeKeyEvent({ key: "k", metaKey: true, isComposing: true }))).toBeNull();
    expect(matchGlobalShortcut(makeKeyEvent({ key: "k", metaKey: true, keyCode: 229 }))).toBeNull();
    expect(matchGlobalShortcut({ ...makeKeyEvent({ key: "ArrowDown", altKey: true }), defaultPrevented: true })).toBeNull();
    expect(matchGlobalShortcut({ ...makeKeyEvent({ key: "k", metaKey: true }), defaultPrevented: true })).toBeNull();

    // Single-key shortcuts blocked in editable targets
    expect(matchGlobalShortcut(makeKeyEvent({ key: "/", target: textarea }))).toBeNull();
    expect(matchGlobalShortcut(makeKeyEvent({ key: "?", shiftKey: true, target: textarea }))).toBeNull();

    // Alt+Arrow and Alt+Shift+Arrow must preserve native editing behavior in all editable targets
    for (const target of [textarea, input, select, contentEditable, roleTextbox]) {
      expect(matchGlobalShortcut(makeKeyEvent({ key: "ArrowUp", altKey: true, target }))).toBeNull();
      expect(matchGlobalShortcut(makeKeyEvent({ key: "ArrowDown", altKey: true, target }))).toBeNull();
      expect(matchGlobalShortcut(makeKeyEvent({ key: "ArrowUp", altKey: true, shiftKey: true, target }))).toBeNull();
      expect(matchGlobalShortcut(makeKeyEvent({ key: "ArrowDown", altKey: true, shiftKey: true, target }))).toBeNull();
    }

    // Metadata reflects non-editable restriction for Alt arrow navigation
    for (const id of ["prevAgent", "nextAgent", "prevAttentionAgent", "nextAttentionAgent"] as const) {
      expect(SHORTCUT_DEFINITIONS.find((def) => def.id === id)?.allowInEditable).toBe(false);
    }

    // Single-key and Alt arrow shortcuts still work outside editable targets
    expect(matchGlobalShortcut(makeKeyEvent({ key: "/" }))).toBe("focusComposer");
    expect(matchGlobalShortcut(makeKeyEvent({ key: "?", shiftKey: true }))).toBe("shortcutHelp");
    expect(matchGlobalShortcut(makeKeyEvent({ key: "ArrowUp", altKey: true }))).toBe("prevAgent");
    expect(matchGlobalShortcut(makeKeyEvent({ key: "ArrowDown", altKey: true }))).toBe("nextAgent");
    expect(matchGlobalShortcut(makeKeyEvent({ key: "ArrowUp", altKey: true, shiftKey: true }))).toBe("prevAttentionAgent");
    expect(matchGlobalShortcut(makeKeyEvent({ key: "ArrowDown", altKey: true, shiftKey: true }))).toBe("nextAttentionAgent");

    // Primary modifier shortcuts and Shift+Escape remain active inside editable targets
    expect(matchGlobalShortcut(makeKeyEvent({ key: "k", metaKey: true, target: textarea }))).toBe("quickSwitcher");
    expect(matchGlobalShortcut(makeKeyEvent({ key: "f", ctrlKey: true, shiftKey: true, target: textarea }))).toBe("messageSearch");
    expect(matchGlobalShortcut(makeKeyEvent({ key: "Escape", shiftKey: true, target: textarea }))).toBe("focusComposer");
  });

  it("detects visible dialogs and ignores hidden dialogs", () => {
    const visibleDialog = { closest: () => null } as unknown as Element;
    const hiddenDialog = { closest: () => ({}) } as unknown as Element;
    const FakeElement = globalThis.Element;
    // Plain object fallback (non-DOM env) reports dialog presence when returned
    expect(hasOpenDialog({ querySelectorAll: () => [visibleDialog] as unknown as NodeListOf<Element> })).toBe(true);
    expect(hasOpenDialog({ querySelectorAll: () => [] as unknown as NodeListOf<Element> })).toBe(false);
    if (FakeElement) {
      Object.setPrototypeOf(hiddenDialog, FakeElement.prototype);
      expect(hasOpenDialog({ querySelectorAll: () => [hiddenDialog] as unknown as NodeListOf<Element> })).toBe(false);
    }
    expect(handleDialogTabTrap({ key: "Enter", shiftKey: false, preventDefault: () => {} }, null)).toBe(false);
  });

  it("formats platform-appropriate shortcut hints", () => {
    expect(isApplePlatform({ platform: "MacIntel", userAgent: "" })).toBe(true);
    expect(isApplePlatform({ platform: "Linux x86_64", userAgent: "" })).toBe(false);
    expect(formatShortcutHint("quickSwitcher", true)).toBe("⌘K");
    expect(formatShortcutHint("quickSwitcher", false)).toBe("Ctrl+K");
    expect(formatShortcutHint("messageSearch", true)).toBe("⌘⇧F");
    expect(formatShortcutHint("messageSearch", false)).toBe("Ctrl+Shift+F");
    expect(formatShortcutHint("nextAttentionAgent", true)).toBe("⌥⇧↓");
    expect(formatShortcutHint("nextAttentionAgent", false)).toBe("Alt+Shift+↓");
  });

  it("tracks MRU agent history with deduplication and bounded length", () => {
    const memory = new Map<string, string>();
    const storage = {
      getItem: (key: string) => memory.get(key) ?? null,
      setItem: (key: string, value: string) => {
        memory.set(key, value);
      },
    };
    let history = recordRecentAgentId([], "agent-a", storage);
    history = recordRecentAgentId(history, "agent-b", storage);
    history = recordRecentAgentId(history, "agent-a", storage);
    expect(history).toEqual(["agent-a", "agent-b"]);
    expect(readRecentAgentIds(storage)).toEqual(["agent-a", "agent-b"]);
  });

  it("flattens visible sidebar agents in display order and steps across them with wrap-around", () => {
    const rootA = makeAgent("root-a", { latestBriefAt: "2026-12-15T10:00:00Z" });
    const childA1 = makeAgent("child-a1", {
      lifecycleAttachment: "supervision_attached",
      directSupervisorAgentId: "root-a",
      rootSupervisorAgentId: "root-a",
    });
    const rootB = makeAgent("root-b", { latestBriefAt: "2026-12-15T09:00:00Z" });
    const roster = buildSidebarRosterModel([rootA, childA1, rootB]);

    const targets = flattenSidebarNavigableAgents(roster);
    expect(targets.map((entry) => entry.agentId)).toEqual(["root-a", "child-a1", "root-b"]);

    expect(stepAgentSelection(targets, "root-a", 1)?.agentId).toBe("child-a1");
    expect(stepAgentSelection(targets, "root-b", 1)?.agentId).toBe("root-a");
    expect(stepAgentSelection(targets, "root-a", -1)?.agentId).toBe("root-b");
    expect(stepAgentSelection(targets, undefined, 1)?.agentId).toBe("root-a");
    expect(stepAgentSelection(targets, undefined, -1)?.agentId).toBe("root-b");

    // Collapsing root-a hides its child from flat sidebar stepping
    const collapsedTargets = flattenSidebarNavigableAgents(roster, {
      subtreeOpenByRootId: { "root-a": false },
    });
    expect(collapsedTargets.map((entry) => entry.agentId)).toEqual(["root-a", "root-b"]);
  });

  it("cycles across attention and unread agents prioritizing operatorAttention first", () => {
    const a = makeAgent("a");
    const b = makeAgent("b");
    const c = makeAgent("c", {
      operatorAttention: { kind: "waiting_for_operator", reason: "Needs approval", since: "2026-12-15T10:00:00Z" },
    });
    const readState: Record<string, BriefReadSummary> = {
      b: { unread_count: 2 },
    };

    expect(stepAttentionAgentSelection([a, b, c], "a", 1, readState)?.id).toBe("c");
    expect(stepAttentionAgentSelection([a, b, c], "c", 1, readState)?.id).toBe("b");
    expect(stepAttentionAgentSelection([a, b, c], "b", 1, readState)?.id).toBe("c");
    expect(stepAttentionAgentSelection([a], "a", 1, {})).toBeUndefined();
  });

  it("orders multiple attention agents by newest operator signal", () => {
    const older = makeAgent("older", {
      name: "Alpha",
      operatorAttention: {
        kind: "deletion_needs_attention",
        reason: "agent deletion needs attention",
        since: "2026-10-01T00:00:00Z",
      },
    });
    const newer = makeAgent("newer", {
      name: "Zeta",
      operatorAttention: {
        kind: "waiting_for_operator",
        reason: "Needs reply",
        since: "2026-12-15T10:00:00Z",
      },
    });

    // Input order puts the older signal first; selection should surface the newest.
    expect(stepAttentionAgentSelection([older, newer], undefined, 1, {})?.id).toBe("newer");
    expect(stepAttentionAgentSelection([older, newer], undefined, -1, {})?.id).toBe("older");
  });
});
