import { useEffect, useMemo, useRef, useState } from "react";
import {
  ArrowRight,
  Cpu,
  KeyRound,
  Keyboard,
  LayoutDashboard,
  PanelLeft,
  PanelRight,
  Plus,
  Search,
  Settings,
  Sparkles,
  Terminal,
  X,
} from "lucide-react";
import { useTranslation } from "react-i18next";

import {
  compareAgentsByRosterRank,
  resolveAgentDisplayName,
} from "../../app/sidebar-roster";
import { AgentAvatar } from "../../components/ui/AgentAvatar";
import { AgentStatusIndicator } from "../../components/ui/StatusChip";
import {
  agentHasUnreadOrAttention,
  formatShortcutHint,
  handleDialogTabTrap,
  isApplePlatform,
  isImeComposing,
  type BriefReadSummary,
} from "../../lib/keyboard-shortcuts";
import { deriveAgentAvatarExpression, deriveAgentDisplayStatus } from "../../runtime/agent-status";
import type { AgentRosterActivity, FoldedSubagentsState } from "../../runtime/runtime-store";
import type { AgentSummary, SubagentSummary } from "../../runtime/types";
import type { SettingsTabKey } from "../settings/settings-preferences";

export type QuickSwitcherSectionKey = "attention" | "recent" | "agents" | "commands" | "search";

export interface QuickSwitcherAgentItem {
  kind: "agent";
  key: string;
  section: QuickSwitcherSectionKey;
  agentId: string;
  name: string;
  subtitle?: string;
  workspace?: string;
  agent?: AgentSummary;
  foldedItem?: SubagentSummary;
  incarnation?: number;
  fromAgentId?: string;
  isCurrent: boolean;
  hasAttention: boolean;
  attentionTone?: "attention" | "danger";
  unreadCount: number;
}

export interface QuickSwitcherCommandItem {
  kind: "command";
  key: string;
  section: QuickSwitcherSectionKey;
  id: string;
  label: string;
  keywords: string;
  shortcutHint?: string;
  icon: "dashboard" | "search" | "create" | "sidebar" | "panel" | "settings" | "providers" | "models" | "shortcuts" | "command";
  onRun: () => void;
}

export interface QuickSwitcherSearchFallbackItem {
  kind: "search_messages";
  key: string;
  section: "search";
  query: string;
}

export type QuickSwitcherItem =
  | QuickSwitcherAgentItem
  | QuickSwitcherCommandItem
  | QuickSwitcherSearchFallbackItem;

export interface QuickSwitcherSection {
  section: QuickSwitcherSectionKey;
  items: QuickSwitcherItem[];
}

interface QuickSwitcherModalProps {
  open: boolean;
  agents: readonly AgentSummary[];
  agentStateIsCurrent: boolean;
  foldedByRootId: Readonly<Record<string, FoldedSubagentsState>>;
  displayNameById: ReadonlyMap<string, string>;
  briefReadStateByAgentId: Readonly<Record<string, BriefReadSummary | undefined>>;
  recentAgentIds: readonly string[];
  rosterActivityByAgentId?: Readonly<Record<string, AgentRosterActivity>>;
  currentAgentId?: string;
  onAgentPage: boolean;
  onSelectAgent: (agentId: string, context?: { incarnation?: number; fromAgentId?: string }) => void;
  onSearchMessages: (query: string) => void;
  onNavigateDashboard: () => void;
  onOpenCreateAgent: () => void;
  onOpenSettingsTab: (tab: SettingsTabKey) => void;
  onToggleSidebar: () => void;
  onToggleRightPanel: () => void;
  onOpenShortcutHelp: () => void;
  onClose: () => void;
}

function isSubsequence(needle: string, haystack: string): boolean {
  if (!needle) return true;
  let ni = 0;
  for (let hi = 0; hi < haystack.length && ni < needle.length; hi += 1) {
    if (haystack[hi] === needle[ni]) ni += 1;
  }
  return ni === needle.length;
}

function scoreAgentQuery(
  query: string,
  name: string,
  id: string,
  extraText: string,
): number {
  const q = query.trim().toLowerCase();
  if (!q) return 1;
  const nameLower = name.toLowerCase();
  const idLower = id.toLowerCase();
  const combined = `${nameLower} ${idLower} ${extraText.toLowerCase()}`;

  if (idLower === q || nameLower === q) return 120;
  if (nameLower.startsWith(q) || idLower.startsWith(q)) return 90;

  const words = q.split(/\s+/).filter(Boolean);
  if (words.every((word) => combined.includes(word))) {
    const inPrimary = words.every((word) => nameLower.includes(word) || idLower.includes(word));
    return inPrimary ? 65 : 40;
  }

  const compact = q.replace(/\s+/g, "");
  if (compact.length >= 2 && (isSubsequence(compact, idLower) || isSubsequence(compact, nameLower))) {
    return 20;
  }

  return 0;
}

function scoreCommandQuery(query: string, label: string, keywords: string): number {
  const q = query.trim().toLowerCase();
  if (!q) return 1;
  const labelLower = label.toLowerCase();
  const combined = `${labelLower} ${keywords.toLowerCase()}`;
  if (labelLower.startsWith(q)) return 80;
  const words = q.split(/\s+/).filter(Boolean);
  if (words.every((word) => combined.includes(word))) return 45;
  return 0;
}

export function buildQuickSwitcherSections(params: {
  query: string;
  agents: readonly AgentSummary[];
  foldedByRootId: Readonly<Record<string, FoldedSubagentsState>>;
  displayNameById: ReadonlyMap<string, string>;
  briefReadStateByAgentId: Readonly<Record<string, BriefReadSummary | undefined>>;
  recentAgentIds: readonly string[];
  rosterActivityByAgentId?: Readonly<Record<string, AgentRosterActivity>>;
  currentAgentId?: string;
  commands: readonly QuickSwitcherCommandItem[];
  formatViaLabel: (parentName: string) => string;
}): QuickSwitcherSection[] {
  const rawTrimmed = params.query.trim();
  const commandMode = rawTrimmed.startsWith(">");
  const effectiveQuery = commandMode ? rawTrimmed.slice(1).trim() : rawTrimmed;

  if (commandMode) {
    const matched = params.commands
      .map((cmd) => ({ cmd, score: scoreCommandQuery(effectiveQuery, cmd.label, cmd.keywords) }))
      .filter((entry) => entry.score > 0)
      .sort((a, b) => b.score - a.score)
      .map((entry) => ({ ...entry.cmd, section: "commands" as const }));
    return matched.length > 0 ? [{ section: "commands", items: matched }] : [];
  }

  const recentRank = new Map<string, number>(
    params.recentAgentIds.map((id, index) => [id, index]),
  );

  const makeLiveItem = (agent: AgentSummary, section: QuickSwitcherSectionKey): QuickSwitcherAgentItem => {
    const name = agent.name?.trim() || agent.id;
    const parentId = agent.directSupervisorAgentId ?? agent.rootSupervisorAgentId;
    const parentName = parentId ? resolveAgentDisplayName(parentId, params.displayNameById) : undefined;
    const viaText = parentName ? params.formatViaLabel(parentName) : undefined;
    const workspace = agent.workspaceSummary?.name || undefined;
    const subtitleParts = [
      viaText,
      name !== agent.id ? agent.id : undefined,
      agent.currentWork?.objective || agent.operatorAttention?.reason,
    ].filter(Boolean);
    const attentionKind = agent.operatorAttention?.kind;
    const attentionTone = attentionKind
      ? (attentionKind === "blocked" || attentionKind === "deletion_needs_attention" ? "danger" : "attention")
      : undefined;

    return {
      kind: "agent",
      key: `agent:${agent.id}`,
      section,
      agentId: agent.id,
      name,
      subtitle: subtitleParts.join(" · ") || undefined,
      workspace,
      agent,
      incarnation: agent.incarnation,
      fromAgentId: parentId ?? undefined,
      isCurrent: Boolean(params.currentAgentId && params.currentAgentId === agent.id),
      hasAttention: Boolean(agent.operatorAttention),
      attentionTone,
      unreadCount: params.briefReadStateByAgentId[agent.id]?.unread_count ?? 0,
    };
  };

  if (!effectiveQuery) {
    const sections: QuickSwitcherSection[] = [];
    const placed = new Set<string>();

    // 1. Attention / unread (excluding currently viewed agent so slot 0 switches somewhere useful)
    const attentionItems = params.agents
      .filter(
        (agent) =>
          agent.id !== params.currentAgentId
          && agentHasUnreadOrAttention(agent, params.briefReadStateByAgentId),
      )
      .sort((a, b) => {
        const aAtt = a.operatorAttention ? 0 : 1;
        const bAtt = b.operatorAttention ? 0 : 1;
        if (aAtt !== bAtt) return aAtt - bAtt;
        // Without a total order here, rows jumped around whenever the input
        // roster order shifted. Reuse the sidebar roster ranking so attention
        // rows surface newest operator signal first and stay deterministic.
        return compareAgentsByRosterRank(a, b, params.rosterActivityByAgentId ?? {});
      })
      .map((agent) => {
        placed.add(agent.id);
        return makeLiveItem(agent, "attention");
      });

    if (attentionItems.length > 0) {
      sections.push({ section: "attention", items: attentionItems });
    }

    // 2. Recent MRU agents (excluding current agent and already placed)
    const agentById = new Map(params.agents.map((agent) => [agent.id, agent]));
    const recentItems: QuickSwitcherAgentItem[] = [];
    for (const id of params.recentAgentIds) {
      if (id === params.currentAgentId || placed.has(id)) continue;
      const agent = agentById.get(id);
      if (!agent) continue;
      placed.add(id);
      recentItems.push(makeLiveItem(agent, "recent"));
      if (recentItems.length >= 5) break;
    }

    if (recentItems.length > 0) {
      sections.push({ section: "recent", items: recentItems });
    }

    // 3. Remaining agents (putting current agent last so top items are quick switch targets)
    const remaining = params.agents.filter((agent) => !placed.has(agent.id));
    remaining.sort((a, b) => {
      const aCurrent = a.id === params.currentAgentId ? 1 : 0;
      const bCurrent = b.id === params.currentAgentId ? 1 : 0;
      return aCurrent - bCurrent;
    });
    const remainingItems = remaining.map((agent) => makeLiveItem(agent, "agents"));
    if (remainingItems.length > 0) {
      sections.push({ section: "agents", items: remainingItems });
    }

    // 4. Compact quick commands
    const compactCommands = params.commands
      .filter((cmd) => ["dashboard", "search", "create-agent", "settings", "shortcuts"].includes(cmd.id))
      .map((cmd) => ({ ...cmd, section: "commands" as const }));
    if (compactCommands.length > 0) {
      sections.push({ section: "commands", items: compactCommands });
    }

    return sections;
  }

  // Search query mode: score live agents + loaded folded subagents + commands
  const seenAgentIds = new Set<string>();
  const scoredAgents: Array<{ item: QuickSwitcherAgentItem; score: number }> = [];

  for (const agent of params.agents) {
    seenAgentIds.add(agent.id);
    const name = agent.name?.trim() || agent.id;
    const parentId = agent.directSupervisorAgentId ?? agent.rootSupervisorAgentId;
    const parentName = parentId ? resolveAgentDisplayName(parentId, params.displayNameById) ?? "" : "";
    const extra = `${agent.workspaceSummary?.name ?? agent.workspace ?? ""} ${parentName} ${agent.operatorAttention?.reason ?? ""} ${agent.currentWork?.objective ?? ""}`;
    const baseScore = scoreAgentQuery(effectiveQuery, name, agent.id, extra);
    if (baseScore <= 0) continue;

    let bonus = 0;
    if (agentHasUnreadOrAttention(agent, params.briefReadStateByAgentId)) bonus += 8;
    const mru = recentRank.get(agent.id);
    if (mru !== undefined) bonus += Math.max(1, 6 - mru);
    if (agent.id === params.currentAgentId) bonus -= 4;

    scoredAgents.push({
      item: makeLiveItem(agent, "agents"),
      score: baseScore + bonus,
    });
  }

  for (const [rootId, state] of Object.entries(params.foldedByRootId)) {
    for (const folded of state.items) {
      if (seenAgentIds.has(folded.agentId)) continue;
      seenAgentIds.add(folded.agentId);
      const name = folded.name?.trim() || folded.agentId;
      const parentId = folded.directSupervisorAgentId ?? rootId;
      const parentName = resolveAgentDisplayName(parentId, params.displayNameById) ?? parentId;
      const extra = `${parentName} ${folded.latestBriefPreview ?? ""}`;
      const baseScore = scoreAgentQuery(effectiveQuery, name, folded.agentId, extra);
      if (baseScore <= 0) continue;

      const viaText = params.formatViaLabel(parentName);
      const subtitle = [
        viaText,
        name !== folded.agentId ? folded.agentId : undefined,
        folded.latestBriefPreview,
      ]
        .filter(Boolean)
        .join(" · ");

      scoredAgents.push({
        item: {
          kind: "agent",
          key: `folded:${folded.agentId}`,
          section: "agents",
          agentId: folded.agentId,
          name,
          subtitle: subtitle || undefined,
          foldedItem: folded,
          incarnation: folded.incarnation,
          fromAgentId: parentId,
          isCurrent: Boolean(params.currentAgentId && params.currentAgentId === folded.agentId),
          hasAttention: false,
          unreadCount: 0,
        },
        score: baseScore - 2,
      });
    }
  }

  scoredAgents.sort((a, b) => b.score - a.score);

  const sections: QuickSwitcherSection[] = [];
  if (scoredAgents.length > 0) {
    sections.push({
      section: "agents",
      items: scoredAgents.map((entry) => entry.item),
    });
  }

  const matchedCommands = params.commands
    .map((cmd) => ({ cmd, score: scoreCommandQuery(effectiveQuery, cmd.label, cmd.keywords) }))
    .filter((entry) => entry.score > 0)
    .sort((a, b) => b.score - a.score)
    .map((entry) => ({ ...entry.cmd, section: "commands" as const }));

  if (matchedCommands.length > 0) {
    sections.push({ section: "commands", items: matchedCommands });
  }

  sections.push({
    section: "search",
    items: [
      {
        kind: "search_messages",
        key: `search:${effectiveQuery}`,
        section: "search",
        query: effectiveQuery,
      },
    ],
  });

  return sections;
}

function CommandIcon({ icon }: { icon: QuickSwitcherCommandItem["icon"] }) {
  switch (icon) {
    case "dashboard":
      return <LayoutDashboard size={15} aria-hidden="true" />;
    case "search":
      return <Search size={15} aria-hidden="true" />;
    case "create":
      return <Plus size={15} aria-hidden="true" />;
    case "sidebar":
      return <PanelLeft size={15} aria-hidden="true" />;
    case "panel":
      return <PanelRight size={15} aria-hidden="true" />;
    case "settings":
      return <Settings size={15} aria-hidden="true" />;
    case "providers":
      return <KeyRound size={15} aria-hidden="true" />;
    case "models":
      return <Cpu size={15} aria-hidden="true" />;
    case "shortcuts":
      return <Keyboard size={15} aria-hidden="true" />;
    default:
      return <Terminal size={15} aria-hidden="true" />;
  }
}

export function resolveQuickSwitcherActiveIndex(
  items: readonly Pick<QuickSwitcherItem, "key">[],
  activeKey: string | null,
  fallbackIndex: number,
): number {
  if (items.length === 0) return 0;
  if (activeKey !== null) {
    const matchedIndex = items.findIndex((item) => item.key === activeKey);
    if (matchedIndex >= 0) return matchedIndex;
  }
  return Math.min(Math.max(0, fallbackIndex), items.length - 1);
}

export function QuickSwitcherModal({
  open,
  agents,
  agentStateIsCurrent,
  foldedByRootId,
  displayNameById,
  briefReadStateByAgentId,
  recentAgentIds,
  rosterActivityByAgentId,
  currentAgentId,
  onAgentPage,
  onSelectAgent,
  onSearchMessages,
  onNavigateDashboard,
  onOpenCreateAgent,
  onOpenSettingsTab,
  onToggleSidebar,
  onToggleRightPanel,
  onOpenShortcutHelp,
  onClose,
}: QuickSwitcherModalProps) {
  const { t } = useTranslation();
  const [query, setQuery] = useState("");
  const [selection, setSelection] = useState<{ key: string | null; index: number }>({ key: null, index: 0 });
  const dialogCardRef = useRef<HTMLDivElement>(null);
  const inputRef = useRef<HTMLInputElement>(null);
  const listRef = useRef<HTMLDivElement>(null);
  const previousFocusRef = useRef<HTMLElement | null>(null);
  const wasOpenRef = useRef(false);
  const skipRestoreFocusRef = useRef(false);
  const apple = useMemo(() => isApplePlatform(), []);

  const commands = useMemo<QuickSwitcherCommandItem[]>(() => {
    const items: QuickSwitcherCommandItem[] = [
      {
        kind: "command",
        key: "cmd:dashboard",
        section: "commands",
        id: "dashboard",
        label: t("shortcuts.cmdDashboard"),
        keywords: "dashboard home overview 概览 首页",
        icon: "dashboard",
        onRun: onNavigateDashboard,
      },
      {
        kind: "command",
        key: "cmd:search",
        section: "commands",
        id: "search",
        label: t("shortcuts.cmdMessageSearch"),
        keywords: "search messages history memory 搜索 消息 历史",
        shortcutHint: formatShortcutHint("messageSearch", apple),
        icon: "search",
        onRun: () => onSearchMessages(""),
      },
      {
        kind: "command",
        key: "cmd:create-agent",
        section: "commands",
        id: "create-agent",
        label: t("shortcuts.cmdCreateAgent"),
        keywords: "create new agent add 新建 创建 智能体",
        icon: "create",
        onRun: onOpenCreateAgent,
      },
      {
        kind: "command",
        key: "cmd:toggle-sidebar",
        section: "commands",
        id: "toggle-sidebar",
        label: t("shortcuts.toggleSidebar"),
        keywords: "sidebar navigation collapse expand 侧边栏 折叠 展开",
        shortcutHint: formatShortcutHint("toggleSidebar", apple),
        icon: "sidebar",
        onRun: onToggleSidebar,
      },
    ];

    if (onAgentPage) {
      items.push({
        kind: "command",
        key: "cmd:toggle-right-panel",
        section: "commands",
        id: "toggle-right-panel",
        label: t("shortcuts.toggleRightPanel"),
        keywords: "right panel context inspector overview files 右侧 面板 详情",
        shortcutHint: formatShortcutHint("toggleRightPanel", apple),
        icon: "panel",
        onRun: onToggleRightPanel,
      });
    }

    items.push(
      {
        kind: "command",
        key: "cmd:settings",
        section: "commands",
        id: "settings",
        label: t("shortcuts.cmdSettings"),
        keywords: "settings preferences config 设置 配置",
        icon: "settings",
        onRun: () => onOpenSettingsTab("general"),
      },
      {
        kind: "command",
        key: "cmd:providers",
        section: "commands",
        id: "providers",
        label: t("shortcuts.cmdModelProviders"),
        keywords: "providers api key openai anthropic 模型 服务商 密钥",
        icon: "providers",
        onRun: () => onOpenSettingsTab("providers"),
      },
      {
        kind: "command",
        key: "cmd:models",
        section: "commands",
        id: "models",
        label: t("shortcuts.cmdLanguageModels"),
        keywords: "models default fallback 语言模型 默认模型",
        icon: "models",
        onRun: () => onOpenSettingsTab("models"),
      },
      {
        kind: "command",
        key: "cmd:connectors",
        section: "commands",
        id: "connectors",
        label: t("shortcuts.cmdConnectors"),
        keywords: "connectors mcp openapi graphql bindings 连接器 绑定",
        icon: "command",
        onRun: () => onOpenSettingsTab("connectors"),
      },
      {
        kind: "command",
        key: "cmd:skills",
        section: "commands",
        id: "skills",
        label: t("shortcuts.cmdSkills"),
        keywords: "skills catalog 技能",
        icon: "command",
        onRun: () => onOpenSettingsTab("skills"),
      },
      {
        kind: "command",
        key: "cmd:templates",
        section: "commands",
        id: "templates",
        label: t("shortcuts.cmdTemplates"),
        keywords: "templates agent 模板",
        icon: "command",
        onRun: () => onOpenSettingsTab("templates"),
      },
      {
        kind: "command",
        key: "cmd:connector-catalog",
        section: "commands",
        id: "connector-catalog",
        label: t("shortcuts.cmdConnectorCatalog"),
        keywords: "connector catalog registry packages mcp openapi 连接器 目录 包",
        icon: "command",
        onRun: () => onOpenSettingsTab("connectorCatalog"),
      },
      {
        kind: "command",
        key: "cmd:shortcuts",
        section: "commands",
        id: "shortcuts",
        label: t("shortcuts.shortcutHelp"),
        keywords: "keyboard shortcuts hotkeys help cheatsheet 快捷键 帮助",
        shortcutHint: formatShortcutHint("shortcutHelp", apple),
        icon: "shortcuts",
        onRun: onOpenShortcutHelp,
      },
    );

    return items;
  }, [
    apple,
    onAgentPage,
    onNavigateDashboard,
    onOpenCreateAgent,
    onOpenSettingsTab,
    onOpenShortcutHelp,
    onSearchMessages,
    onToggleRightPanel,
    onToggleSidebar,
    t,
  ]);

  const sections = useMemo(
    () =>
      buildQuickSwitcherSections({
        query,
        agents,
        foldedByRootId,
        displayNameById,
        briefReadStateByAgentId,
        recentAgentIds,
        rosterActivityByAgentId,
        currentAgentId,
        commands,
        formatViaLabel: (parentName) => t("app.viaAgent", { name: parentName }),
      }),
    [
      agents,
      briefReadStateByAgentId,
      commands,
      currentAgentId,
      displayNameById,
      foldedByRootId,
      query,
      recentAgentIds,
      rosterActivityByAgentId,
      t,
    ],
  );

  const flatItems = useMemo(
    () => sections.flatMap((section) => section.items),
    [sections],
  );

  const activeIndex = resolveQuickSwitcherActiveIndex(flatItems, selection.key, selection.index);
  const activeItem = flatItems[activeIndex];

  useEffect(() => {
    if (open) {
      if (!wasOpenRef.current) {
        previousFocusRef.current = document.activeElement instanceof HTMLElement ? document.activeElement : null;
        skipRestoreFocusRef.current = false;
        setQuery("");
        setSelection({ key: null, index: 0 });
        inputRef.current?.focus();
      }
      wasOpenRef.current = true;
      return undefined;
    }
    if (wasOpenRef.current) {
      wasOpenRef.current = false;
      const target = previousFocusRef.current;
      previousFocusRef.current = null;
      const shouldRestore = !skipRestoreFocusRef.current;
      skipRestoreFocusRef.current = false;
      if (shouldRestore && target && target.isConnected) {
        target.focus();
      }
    }
    return undefined;
  }, [open]);

  useEffect(() => {
    if (!open) return;
    const nextKey = activeItem?.key ?? null;
    if (selection.key !== nextKey || selection.index !== activeIndex) {
      setSelection({ key: nextKey, index: activeIndex });
    }
  }, [activeIndex, activeItem?.key, open, selection.index, selection.key]);

  useEffect(() => {
    if (!open) return;
    const activeEl = listRef.current?.querySelector<HTMLElement>('[data-switcher-active="true"]');
    activeEl?.scrollIntoView({ block: "nearest" });
  }, [activeIndex, activeItem?.key, open, flatItems.length]);

  if (!open) return null;

  function stepSelection(delta: 1 | -1) {
    if (flatItems.length === 0) return;
    const nextIdx = (activeIndex + delta + flatItems.length) % flatItems.length;
    const nextItem = flatItems[nextIdx];
    setSelection({ key: nextItem?.key ?? null, index: nextIdx });
  }

  function clearQueryAndFocusInput() {
    setQuery("");
    setSelection({ key: null, index: 0 });
    inputRef.current?.focus();
  }

  function executeItem(item: QuickSwitcherItem) {
    skipRestoreFocusRef.current = true;
    onClose();
    if (item.kind === "agent") {
      onSelectAgent(item.agentId, {
        incarnation: item.incarnation,
        fromAgentId: item.fromAgentId,
      });
      return;
    }
    if (item.kind === "search_messages") {
      onSearchMessages(item.query);
      return;
    }
    item.onRun();
  }

  const sectionLabelKey: Record<QuickSwitcherSectionKey, string> = {
    attention: "shortcuts.sectionAttention",
    recent: "shortcuts.sectionRecent",
    agents: "shortcuts.sectionAgents",
    commands: "shortcuts.sectionCommands",
    search: "shortcuts.sectionSearch",
  };

  let runningIndex = 0;

  return (
    <div
      className="modal-overlay quick-switcher-overlay"
      role="dialog"
      aria-modal="true"
      aria-label={t("shortcuts.quickSwitcher")}
      onClick={(event) => {
        if (event.target === event.currentTarget) onClose();
      }}
      onKeyDown={(event) => {
        if (event.defaultPrevented || isImeComposing(event)) return;
        if (event.key === "Tab") {
          handleDialogTabTrap(event, dialogCardRef.current);
          return;
        }
        if (event.key === "Escape") {
          event.preventDefault();
          event.stopPropagation();
          if (query.trim()) {
            clearQueryAndFocusInput();
          } else {
            onClose();
          }
        }
      }}
    >
      <div className="modal-card quick-switcher-modal" ref={dialogCardRef}>
        <div className="quick-switcher-input-bar">
          <Search size={16} className="quick-switcher-search-icon" aria-hidden="true" />
          <input
            ref={inputRef}
            type="text"
            role="combobox"
            aria-expanded="true"
            aria-controls="quick-switcher-listbox"
            aria-activedescendant={activeItem ? `qs-option-${activeIndex}` : undefined}
            aria-label={t("shortcuts.quickSwitcherPlaceholder")}
            placeholder={t("shortcuts.quickSwitcherPlaceholder")}
            value={query}
            onChange={(event) => {
              setQuery(event.target.value);
              setSelection({ key: null, index: 0 });
            }}
            onKeyDown={(event) => {
              if (event.defaultPrevented || isImeComposing(event)) return;
              const noMod = !event.altKey && !event.ctrlKey && !event.metaKey && !event.shiftKey;
              const ctrlOnly = event.ctrlKey && !event.metaKey && !event.altKey && !event.shiftKey;
              if ((noMod && event.key === "ArrowDown") || (ctrlOnly && event.key.toLowerCase() === "n")) {
                if (flatItems.length === 0) return;
                event.preventDefault();
                stepSelection(1);
                return;
              }
              if ((noMod && event.key === "ArrowUp") || (ctrlOnly && event.key.toLowerCase() === "p")) {
                if (flatItems.length === 0) return;
                event.preventDefault();
                stepSelection(-1);
                return;
              }
              if (noMod && event.key === "Enter") {
                if (!activeItem) return;
                event.preventDefault();
                executeItem(activeItem);
              }
            }}
          />
          {query ? (
            <button
              type="button"
              className="quick-switcher-clear"
              aria-label={t("modelUi.clearSearch")}
              onClick={clearQueryAndFocusInput}
            >
              <X size={14} aria-hidden="true" />
            </button>
          ) : (
            <kbd className="quick-switcher-esc-hint" aria-hidden="true">Esc</kbd>
          )}
        </div>

        <div
          id="quick-switcher-listbox"
          className="quick-switcher-list"
          role="listbox"
          ref={listRef}
        >
          {sections.length === 0 ? (
            <div className="quick-switcher-empty">
              <Sparkles size={16} aria-hidden="true" />
              <span>{t("shortcuts.quickSwitcherEmpty")}</span>
            </div>
          ) : (
            sections.map((section) => (
              <div className="quick-switcher-section" key={section.section}>
                <div className="quick-switcher-section-label">{t(sectionLabelKey[section.section])}</div>
                {section.items.map((item) => {
                  const idx = runningIndex;
                  runningIndex += 1;
                  const isActive = idx === activeIndex;

                  if (item.kind === "agent") {
                    const liveStatus = item.agent
                      ? deriveAgentDisplayStatus(item.agent, t, agentStateIsCurrent)
                      : undefined;
                    return (
                      <button
                        key={item.key}
                        id={`qs-option-${idx}`}
                        type="button"
                        role="option"
                        aria-selected={isActive}
                        data-switcher-active={isActive ? "true" : "false"}
                        data-switcher-agent-id={item.agentId}
                        className={`quick-switcher-item${isActive ? " is-active" : ""}`}
                        onMouseMove={() => {
                          if (selection.key !== item.key || activeIndex !== idx) {
                            setSelection({ key: item.key, index: idx });
                          }
                        }}
                        onFocus={() => {
                          if (selection.key !== item.key || activeIndex !== idx) {
                            setSelection({ key: item.key, index: idx });
                          }
                        }}
                        onClick={() => executeItem(item)}
                      >
                        <AgentAvatar
                          agentId={item.agentId}
                          expression={
                            item.agent
                              ? deriveAgentAvatarExpression(item.agent, agentStateIsCurrent)
                              : "sleeping"
                          }
                        />
                        <span className="quick-switcher-item-main">
                          <span className="quick-switcher-item-title">
                            <strong>{item.name}</strong>
                            {item.workspace ? (
                              <span className="quick-switcher-workspace">{item.workspace}</span>
                            ) : null}
                            {item.isCurrent ? (
                              <span className="quick-switcher-current-pill">{t("shortcuts.currentAgent")}</span>
                            ) : null}
                          </span>
                          {item.subtitle ? (
                            <span className="quick-switcher-item-sub">{item.subtitle}</span>
                          ) : null}
                        </span>
                        <span className="quick-switcher-item-meta">
                          {item.unreadCount > 0 ? (
                            <span className="quick-switcher-unread">{item.unreadCount > 99 ? "99+" : item.unreadCount}</span>
                          ) : null}
                          {item.hasAttention ? (
                            <span className={`quick-switcher-attention tone-${item.attentionTone ?? "attention"}`}>
                              {t("shortcuts.needsAttention")}
                            </span>
                          ) : liveStatus && liveStatus.kind !== "ready" ? (
                            <AgentStatusIndicator status={liveStatus} />
                          ) : null}
                          {isActive ? <ArrowRight size={14} className="quick-switcher-enter-arrow" aria-hidden="true" /> : null}
                        </span>
                      </button>
                    );
                  }

                  if (item.kind === "search_messages") {
                    return (
                      <button
                        key={item.key}
                        id={`qs-option-${idx}`}
                        type="button"
                        role="option"
                        aria-selected={isActive}
                        data-switcher-active={isActive ? "true" : "false"}
                        data-switcher-action="search-messages"
                        className={`quick-switcher-item is-command${isActive ? " is-active" : ""}`}
                        onMouseMove={() => {
                          if (selection.key !== item.key || activeIndex !== idx) {
                            setSelection({ key: item.key, index: idx });
                          }
                        }}
                        onFocus={() => {
                          if (selection.key !== item.key || activeIndex !== idx) {
                            setSelection({ key: item.key, index: idx });
                          }
                        }}
                        onClick={() => executeItem(item)}
                      >
                        <span className="quick-switcher-cmd-icon">
                          <Search size={15} aria-hidden="true" />
                        </span>
                        <span className="quick-switcher-item-main">
                          <span className="quick-switcher-item-title">
                            <strong>{t("shortcuts.searchMessagesFor", { query: item.query })}</strong>
                          </span>
                        </span>
                        <span className="quick-switcher-item-meta">
                          <kbd className="quick-switcher-kbd">{formatShortcutHint("messageSearch", apple)}</kbd>
                        </span>
                      </button>
                    );
                  }

                  return (
                    <button
                      key={item.key}
                      id={`qs-option-${idx}`}
                      type="button"
                      role="option"
                      aria-selected={isActive}
                      data-switcher-active={isActive ? "true" : "false"}
                      data-switcher-command={item.id}
                      className={`quick-switcher-item is-command${isActive ? " is-active" : ""}`}
                      onMouseMove={() => {
                        if (selection.key !== item.key || activeIndex !== idx) {
                          setSelection({ key: item.key, index: idx });
                        }
                      }}
                      onFocus={() => {
                        if (selection.key !== item.key || activeIndex !== idx) {
                          setSelection({ key: item.key, index: idx });
                        }
                      }}
                      onClick={() => executeItem(item)}
                    >
                      <span className="quick-switcher-cmd-icon">
                        <CommandIcon icon={item.icon} />
                      </span>
                      <span className="quick-switcher-item-main">
                        <span className="quick-switcher-item-title">
                          <strong>{item.label}</strong>
                        </span>
                      </span>
                      {item.shortcutHint ? (
                        <span className="quick-switcher-item-meta">
                          <kbd className="quick-switcher-kbd">{item.shortcutHint}</kbd>
                        </span>
                      ) : null}
                    </button>
                  );
                })}
              </div>
            ))
          )}
        </div>

        <div className="quick-switcher-footer">
          <span>
            <kbd>↑</kbd><kbd>↓</kbd> {t("shortcuts.footerNavigate")}
          </span>
          <span>
            <kbd>↵</kbd> {t("shortcuts.footerSelect")}
          </span>
          <span>
            <kbd>&gt;</kbd> {t("shortcuts.footerCommands")}
          </span>
          <span>
            <kbd>Esc</kbd> {t("shortcuts.footerClose")}
          </span>
        </div>
      </div>
    </div>
  );
}
