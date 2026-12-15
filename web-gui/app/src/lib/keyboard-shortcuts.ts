import {
  SIDEBAR_SUBAGENT_INITIAL_LIMIT,
  deriveSidebarSubtreeState,
  type SidebarRosterModel,
} from "../app/sidebar-roster";
import type { AgentSummary } from "../runtime/types";

export interface BriefReadSummary {
  unread_count: number;
}

export type ShortcutCategory = "switch" | "navigation" | "layout" | "help";

export type GlobalShortcutId =
  | "quickSwitcher"
  | "prevAgent"
  | "nextAgent"
  | "prevAttentionAgent"
  | "nextAttentionAgent"
  | "messageSearch"
  | "focusComposer"
  | "toggleSidebar"
  | "toggleRightPanel"
  | "shortcutHelp";

export type DisplayShortcutId = GlobalShortcutId | "toggleRightPanelMode";

export interface ShortcutDefinition {
  id: DisplayShortcutId;
  category: ShortcutCategory;
  labelKey: string;
  macKeys: string[];
  nonMacKeys: string[];
  secondaryKeys?: string[];
  allowInEditable: boolean;
}

export const SHORTCUT_DEFINITIONS: readonly ShortcutDefinition[] = [
  {
    id: "quickSwitcher",
    category: "switch",
    labelKey: "shortcuts.quickSwitcher",
    macKeys: ["⌘", "K"],
    nonMacKeys: ["Ctrl", "K"],
    allowInEditable: true,
  },
  {
    id: "prevAgent",
    category: "switch",
    labelKey: "shortcuts.prevAgent",
    macKeys: ["⌥", "↑"],
    nonMacKeys: ["Alt", "↑"],
    allowInEditable: true,
  },
  {
    id: "nextAgent",
    category: "switch",
    labelKey: "shortcuts.nextAgent",
    macKeys: ["⌥", "↓"],
    nonMacKeys: ["Alt", "↓"],
    allowInEditable: true,
  },
  {
    id: "prevAttentionAgent",
    category: "switch",
    labelKey: "shortcuts.prevAttentionAgent",
    macKeys: ["⌥", "⇧", "↑"],
    nonMacKeys: ["Alt", "Shift", "↑"],
    allowInEditable: true,
  },
  {
    id: "nextAttentionAgent",
    category: "switch",
    labelKey: "shortcuts.nextAttentionAgent",
    macKeys: ["⌥", "⇧", "↓"],
    nonMacKeys: ["Alt", "Shift", "↓"],
    allowInEditable: true,
  },
  {
    id: "messageSearch",
    category: "navigation",
    labelKey: "shortcuts.messageSearch",
    macKeys: ["⌘", "⇧", "F"],
    nonMacKeys: ["Ctrl", "Shift", "F"],
    allowInEditable: true,
  },
  {
    id: "focusComposer",
    category: "navigation",
    labelKey: "shortcuts.focusComposer",
    macKeys: ["⇧", "Esc"],
    nonMacKeys: ["Shift", "Esc"],
    secondaryKeys: ["/"],
    allowInEditable: true,
  },
  {
    id: "toggleSidebar",
    category: "layout",
    labelKey: "shortcuts.toggleSidebar",
    macKeys: ["⌘", "B"],
    nonMacKeys: ["Ctrl", "B"],
    allowInEditable: true,
  },
  {
    id: "toggleRightPanel",
    category: "layout",
    labelKey: "shortcuts.toggleRightPanel",
    macKeys: ["⌘", "\\"],
    nonMacKeys: ["Ctrl", "\\"],
    allowInEditable: true,
  },
  {
    id: "toggleRightPanelMode",
    category: "layout",
    labelKey: "shortcuts.toggleRightPanelMode",
    macKeys: ["⌘", "."],
    nonMacKeys: ["Ctrl", "."],
    allowInEditable: true,
  },
  {
    id: "shortcutHelp",
    category: "help",
    labelKey: "shortcuts.shortcutHelp",
    macKeys: ["⌘", "/"],
    nonMacKeys: ["Ctrl", "/"],
    secondaryKeys: ["?"],
    allowInEditable: true,
  },
];

const SHORTCUT_BY_ID = new Map<DisplayShortcutId, ShortcutDefinition>(
  SHORTCUT_DEFINITIONS.map((def) => [def.id, def]),
);

export function isApplePlatform(nav?: Pick<Navigator, "platform" | "userAgent">): boolean {
  const source = nav ?? (typeof navigator !== "undefined" ? navigator : undefined);
  if (!source) return false;
  const platform = (source.platform || source.userAgent || "").toLowerCase();
  return platform.includes("mac") || platform.includes("iphone") || platform.includes("ipad");
}

export function getShortcutKeys(id: DisplayShortcutId, apple = isApplePlatform()): string[] {
  const def = SHORTCUT_BY_ID.get(id);
  if (!def) return [];
  return apple ? def.macKeys : def.nonMacKeys;
}

export function formatShortcutHint(id: DisplayShortcutId, apple = isApplePlatform()): string {
  const keys = getShortcutKeys(id, apple);
  return apple ? keys.join("") : keys.join("+");
}

export function isImeComposing(event: {
  isComposing?: boolean;
  keyCode?: number;
  nativeEvent?: { isComposing?: boolean; keyCode?: number };
}): boolean {
  return Boolean(
    event.isComposing
    || event.nativeEvent?.isComposing
    || event.keyCode === 229
    || event.nativeEvent?.keyCode === 229,
  );
}

export function isEditableTarget(target: EventTarget | null): boolean {
  if (!target || typeof target !== "object") return false;
  const element = target as Partial<HTMLElement>;
  const tagName = element.tagName?.toUpperCase();
  if (tagName === "INPUT" || tagName === "TEXTAREA" || tagName === "SELECT") {
    return true;
  }
  if (element.isContentEditable) return true;
  if (typeof element.getAttribute === "function") {
    const contentEditable = element.getAttribute("contenteditable");
    if (contentEditable === "" || contentEditable === "true") return true;
    if (element.getAttribute("role") === "textbox") return true;
  }
  if (typeof element.closest === "function") {
    return Boolean(element.closest('[contenteditable="true"], [contenteditable=""], [role="textbox"]'));
  }
  return false;
}

export function hasOpenDialog(root: Pick<Document, "querySelector"> | undefined = typeof document !== "undefined" ? document : undefined): boolean {
  return Boolean(root?.querySelector('[role="dialog"]'));
}

export function matchGlobalShortcut(
  event: Pick<
    KeyboardEvent,
    "key" | "code" | "metaKey" | "ctrlKey" | "altKey" | "shiftKey" | "isComposing" | "keyCode" | "target"
  >,
): GlobalShortcutId | null {
  if (isImeComposing(event)) return null;

  const primaryMod = (event.metaKey || event.ctrlKey) && !event.altKey;
  const altOnly = event.altKey && !event.metaKey && !event.ctrlKey;
  const noMod = !event.metaKey && !event.ctrlKey && !event.altKey;
  const keyLower = event.key.toLowerCase();
  const editable = isEditableTarget(event.target);

  // Cmd/Ctrl + K -> Quick Switcher
  if (primaryMod && !event.shiftKey && keyLower === "k") {
    return "quickSwitcher";
  }

  // Cmd/Ctrl + Shift + F -> Full message search
  if (primaryMod && event.shiftKey && keyLower === "f") {
    return "messageSearch";
  }

  // Cmd/Ctrl + B -> Toggle left sidebar
  if (primaryMod && !event.shiftKey && keyLower === "b") {
    return "toggleSidebar";
  }

  // Cmd/Ctrl + \ -> Toggle right context panel
  if (primaryMod && !event.shiftKey && (event.key === "\\" || event.code === "Backslash")) {
    return "toggleRightPanel";
  }

  // Cmd/Ctrl + / -> Keyboard shortcuts cheatsheet
  if (primaryMod && !event.shiftKey && (event.key === "/" || event.code === "Slash")) {
    return "shortcutHelp";
  }

  // Alt + Shift + ArrowUp / ArrowDown -> Next / previous attention or unread agent
  if (altOnly && event.shiftKey && event.key === "ArrowUp") {
    return "prevAttentionAgent";
  }
  if (altOnly && event.shiftKey && event.key === "ArrowDown") {
    return "nextAttentionAgent";
  }

  // Alt + ArrowUp / ArrowDown -> Previous / next agent in sidebar order
  if (altOnly && !event.shiftKey && event.key === "ArrowUp") {
    return "prevAgent";
  }
  if (altOnly && !event.shiftKey && event.key === "ArrowDown") {
    return "nextAgent";
  }

  // Shift + Escape -> Focus composer (safe inside or outside inputs)
  if (noMod && event.shiftKey && event.key === "Escape") {
    return "focusComposer";
  }

  // Single-key shortcuts only outside editable elements
  if (!editable && noMod) {
    if (!event.shiftKey && event.key === "/") {
      return "focusComposer";
    }
    if (event.key === "?") {
      return "shortcutHelp";
    }
  }

  return null;
}

const RECENT_AGENTS_STORAGE_KEY = "holon.webGui.recentAgents.v1";
const RECENT_AGENTS_MAX = 25;

export function readRecentAgentIds(storage?: Pick<Storage, "getItem">): string[] {
  const store = storage ?? (typeof sessionStorage !== "undefined" ? sessionStorage : undefined);
  if (!store) return [];
  try {
    const raw = store.getItem(RECENT_AGENTS_STORAGE_KEY);
    if (!raw) return [];
    const parsed = JSON.parse(raw);
    if (!Array.isArray(parsed)) return [];
    return parsed.filter((item): item is string => typeof item === "string" && item.length > 0).slice(0, RECENT_AGENTS_MAX);
  } catch {
    return [];
  }
}

export function recordRecentAgentId(
  current: readonly string[],
  agentId: string,
  storage?: Pick<Storage, "setItem">,
): string[] {
  const trimmed = agentId.trim();
  if (!trimmed) return [...current];
  const next = [trimmed, ...current.filter((id) => id !== trimmed)].slice(0, RECENT_AGENTS_MAX);
  const store = storage ?? (typeof sessionStorage !== "undefined" ? sessionStorage : undefined);
  if (store) {
    try {
      store.setItem(RECENT_AGENTS_STORAGE_KEY, JSON.stringify(next));
    } catch {
      // Ignore storage quota or private-mode failures.
    }
  }
  return next;
}

export interface NavigableAgentTarget {
  agentId: string;
  incarnation?: number;
  fromAgentId?: string;
}

export function flattenSidebarNavigableAgents(
  roster: SidebarRosterModel,
  options: {
    subtreeOpenByRootId?: Readonly<Record<string, boolean>>;
    subagentLimitByRootId?: Readonly<Record<string, number>>;
    navCompact?: boolean;
  } = {},
): NavigableAgentTarget[] {
  const targets: NavigableAgentTarget[] = [];
  const seen = new Set<string>();
  const push = (target: NavigableAgentTarget) => {
    if (seen.has(target.agentId)) return;
    seen.add(target.agentId);
    targets.push(target);
  };

  for (const group of roster.roots) {
    const rootId = group.root.id;
    push({ agentId: rootId });

    const subtree = deriveSidebarSubtreeState(group, {
      openOverride: options.subtreeOpenByRootId?.[rootId],
      visibleLimit: options.subagentLimitByRootId?.[rootId] ?? SIDEBAR_SUBAGENT_INITIAL_LIMIT,
      navCompact: options.navCompact,
    });

    if (subtree.showSubtree) {
      for (const child of group.activeChildren) {
        push({
          agentId: child.agent.id,
          incarnation: child.agent.incarnation,
          fromAgentId: child.agent.directSupervisorAgentId ?? rootId,
        });
      }
      for (const folded of subtree.visibleFoldedChildren) {
        push({
          agentId: folded.item.agentId,
          incarnation: folded.item.incarnation,
          fromAgentId: folded.item.directSupervisorAgentId ?? rootId,
        });
      }
    }
  }

  for (const orphan of roster.orphanSubagents) {
    push({
      agentId: orphan.agent.id,
      incarnation: orphan.agent.incarnation,
      fromAgentId: orphan.agent.directSupervisorAgentId ?? orphan.agent.rootSupervisorAgentId ?? undefined,
    });
  }

  return targets;
}

export function stepAgentSelection<T extends { agentId: string }>(
  targets: readonly T[],
  currentAgentId: string | undefined,
  direction: 1 | -1,
): T | undefined {
  if (targets.length === 0) return undefined;
  const currentIndex = currentAgentId
    ? targets.findIndex((target) => target.agentId === currentAgentId)
    : -1;
  if (currentIndex < 0) {
    return direction > 0 ? targets[0] : targets[targets.length - 1];
  }
  const nextIndex = (currentIndex + direction + targets.length) % targets.length;
  return targets[nextIndex];
}

export function agentHasUnreadOrAttention(
  agent: Pick<AgentSummary, "id" | "operatorAttention">,
  briefReadStateByAgentId: Readonly<Record<string, BriefReadSummary | undefined>>,
): boolean {
  return Boolean(agent.operatorAttention) || (briefReadStateByAgentId[agent.id]?.unread_count ?? 0) > 0;
}

export function stepAttentionAgentSelection(
  orderedAgents: readonly AgentSummary[],
  currentAgentId: string | undefined,
  direction: 1 | -1,
  briefReadStateByAgentId: Readonly<Record<string, BriefReadSummary | undefined>>,
): AgentSummary | undefined {
  const flagged = orderedAgents
    .filter((agent) => agentHasUnreadOrAttention(agent, briefReadStateByAgentId))
    .sort((left, right) => {
      const leftAttention = left.operatorAttention ? 0 : 1;
      const rightAttention = right.operatorAttention ? 0 : 1;
      return leftAttention - rightAttention;
    });
  if (flagged.length === 0) return undefined;
  const targets = flagged.map((agent) => ({ agentId: agent.id, agent }));
  return stepAgentSelection(targets, currentAgentId, direction)?.agent;
}
