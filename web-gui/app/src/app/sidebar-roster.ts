import type { AgentSummary, OperatorAttention, SubagentSummary } from "../runtime/types";
import type { FoldedSubagentsState } from "../runtime/runtime-store";

export interface NeedsYouEntry {
  agent: AgentSummary;
  attention: OperatorAttention;
  /** Resolved semantic display name of the direct/root supervisor for subagents. */
  viaLabel?: string;
}

export interface SidebarSubagentEntry {
  agent: AgentSummary;
  /** Present when direct supervisor differs from the Level 0 root (multi-hop flattened to 1 level). */
  viaLabel?: string;
}

export interface SidebarFoldedSubagentEntry {
  item: SubagentSummary;
  /** Present when direct supervisor differs from the Level 0 root (multi-hop flattened to 1 level). */
  viaLabel?: string;
}

export interface SidebarRootGroup {
  root: AgentSummary;
  activeChildren: SidebarSubagentEntry[];
  foldedCount: number;
  foldedState?: FoldedSubagentsState;
  foldedChildren: SidebarFoldedSubagentEntry[];
  /** True when the root only matched the active search filter via one of its children. */
  matchedByChild: boolean;
}

export interface SidebarRosterModel {
  displayNameById: Map<string, string>;
  needsYou: NeedsYouEntry[];
  roots: SidebarRootGroup[];
  orphanSubagents: SidebarSubagentEntry[];
  /** Total Level 0 independent roots before text/workspace filtering. */
  totalRootCount: number;
}

export interface SidebarRosterOptions {
  filterText?: string;
  workspaceMatcher?: (agent: AgentSummary) => boolean;
  navCollapsed?: boolean;
  mobileNavOpen?: boolean;
  foldedByRootId?: Record<string, FoldedSubagentsState>;
  extraAgents?: ReadonlyArray<AgentSummary | undefined>;
}

export function isSupervisionAttachedAgent(agent: Pick<AgentSummary, "lifecycleAttachment">): boolean {
  return agent.lifecycleAttachment === "supervision_attached";
}

function compareStableAgentOrder(left: Pick<AgentSummary, "id">, right: Pick<AgentSummary, "id">): number {
  if (left.id === right.id) return 0;
  if (left.id === "default") return -1;
  if (right.id === "default") return 1;
  return left.id.localeCompare(right.id);
}

function compareAttentionSince(left: NeedsYouEntry, right: NeedsYouEntry): number {
  const leftMs = Date.parse(left.attention.since);
  const rightMs = Date.parse(right.attention.since);
  const leftValid = Number.isFinite(leftMs);
  const rightValid = Number.isFinite(rightMs);
  if (leftValid && rightValid && leftMs !== rightMs) return leftMs - rightMs;
  if (leftValid !== rightValid) return leftValid ? -1 : 1;
  return compareStableAgentOrder(left.agent, right.agent);
}

export function buildDisplayNameLookup(
  agents: readonly AgentSummary[],
  foldedByRootId?: Record<string, FoldedSubagentsState>,
  extraAgents?: ReadonlyArray<AgentSummary | undefined>,
): Map<string, string> {
  const map = new Map<string, string>();
  const register = (id: string, name?: string) => {
    const trimmed = name?.trim();
    if (trimmed) map.set(id, trimmed);
    else if (!map.has(id)) map.set(id, id);
  };
  if (foldedByRootId) {
    for (const state of Object.values(foldedByRootId)) {
      for (const item of state.items) {
        register(item.agentId, item.name);
      }
    }
  }
  if (extraAgents) {
    for (const agent of extraAgents) {
      if (agent) register(agent.id, agent.name);
    }
  }
  for (const agent of agents) {
    register(agent.id, agent.name);
  }
  return map;
}

export function resolveAgentDisplayName(
  agentId: string | null | undefined,
  displayNameById: ReadonlyMap<string, string>,
): string | undefined {
  if (!agentId) return undefined;
  return displayNameById.get(agentId) ?? agentId;
}

function matchesAgentText(agent: AgentSummary, query: string): boolean {
  if (!query) return true;
  return `${agent.name ?? ""} ${agent.id} ${agent.workspaceSummary?.name ?? agent.workspace} ${agent.operatorAttention?.reason ?? ""}`
    .toLowerCase()
    .includes(query);
}

function matchesSubagentText(item: SubagentSummary, query: string): boolean {
  if (!query) return true;
  return `${item.name ?? ""} ${item.agentId} ${item.latestBriefPreview ?? ""}`
    .toLowerCase()
    .includes(query);
}

export function buildSidebarRosterModel(
  agents: readonly AgentSummary[],
  options: SidebarRosterOptions = {},
): SidebarRosterModel {
  const applyFilters = !(options.navCollapsed && !options.mobileNavOpen);
  const query = applyFilters ? (options.filterText ?? "").trim().toLowerCase() : "";
  const workspaceMatcher = applyFilters ? options.workspaceMatcher : undefined;
  const foldedByRootId = options.foldedByRootId ?? {};
  const displayNameById = buildDisplayNameLookup(agents, foldedByRootId, options.extraAgents);

  // Separate Level 0 independent roots from supervision-attached subagents.
  // Parked `Deleting + NeedsAttention` subagents surface in `Needs You` only
  // and are never folded into a supervisor subtree.
  const independentRoots: AgentSummary[] = [];
  const attachedActive: AgentSummary[] = [];
  for (const agent of agents) {
    if (isSupervisionAttachedAgent(agent)) {
      if (agent.lifecycle.toLowerCase() !== "deleting") {
        attachedActive.push(agent);
      }
    } else {
      independentRoots.push(agent);
    }
  }
  independentRoots.sort(compareStableAgentOrder);
  attachedActive.sort(compareStableAgentOrder);

  const rootById = new Map(independentRoots.map((root) => [root.id, root]));
  const activeByRootId = new Map<string, SidebarSubagentEntry[]>();
  const orphanSubagents: SidebarSubagentEntry[] = [];

  for (const child of attachedActive) {
    const rootId = child.rootSupervisorAgentId ?? child.directSupervisorAgentId ?? undefined;
    if (rootId && rootById.has(rootId)) {
      const viaId =
        child.directSupervisorAgentId && child.directSupervisorAgentId !== rootId
          ? child.directSupervisorAgentId
          : undefined;
      const entry: SidebarSubagentEntry = {
        agent: child,
        viaLabel: resolveAgentDisplayName(viaId, displayNameById),
      };
      const bucket = activeByRootId.get(rootId);
      if (bucket) bucket.push(entry);
      else activeByRootId.set(rootId, [entry]);
    } else {
      const viaId = child.directSupervisorAgentId ?? child.rootSupervisorAgentId ?? undefined;
      orphanSubagents.push({
        agent: child,
        viaLabel: resolveAgentDisplayName(viaId, displayNameById),
      });
    }
  }

  // Needs You: flat 0-indent floating section strictly backed by server `operatorAttention`.
  const needsYou: NeedsYouEntry[] = [];
  for (const agent of agents) {
    if (!agent.operatorAttention) continue;
    const rootForWorkspace =
      isSupervisionAttachedAgent(agent) && agent.rootSupervisorAgentId
        ? rootById.get(agent.rootSupervisorAgentId)
        : undefined;
    if (workspaceMatcher && !workspaceMatcher(agent) && !(rootForWorkspace && workspaceMatcher(rootForWorkspace))) {
      continue;
    }
    if (!matchesAgentText(agent, query)) continue;
    const viaId = isSupervisionAttachedAgent(agent)
      ? (agent.directSupervisorAgentId ?? agent.rootSupervisorAgentId ?? undefined)
      : undefined;
    needsYou.push({
      agent,
      attention: agent.operatorAttention,
      viaLabel: resolveAgentDisplayName(viaId, displayNameById),
    });
  }
  needsYou.sort(compareAttentionSince);

  // Build Level 0 root groups with strictly 1-level children (active + on-demand folded).
  const roots: SidebarRootGroup[] = [];
  for (const root of independentRoots) {
    const allActive = activeByRootId.get(root.id) ?? [];
    const activeIds = new Set(allActive.map((entry) => entry.agent.id));
    const foldedState = foldedByRootId[root.id];
    const allFolded: SidebarFoldedSubagentEntry[] = (foldedState?.items ?? [])
      .filter((item) => !activeIds.has(item.agentId))
      .map((item) => {
        const viaId =
          item.directSupervisorAgentId && item.directSupervisorAgentId !== root.id
            ? item.directSupervisorAgentId
            : undefined;
        return {
          item,
          viaLabel: resolveAgentDisplayName(viaId, displayNameById),
        };
      });

    const rootMatchesWorkspace = !workspaceMatcher || workspaceMatcher(root);
    const matchingActive = allActive.filter(
      (entry) =>
        (rootMatchesWorkspace || !workspaceMatcher || workspaceMatcher(entry.agent))
        && matchesAgentText(entry.agent, query),
    );
    const matchingFolded = rootMatchesWorkspace
      ? allFolded.filter((entry) => matchesSubagentText(entry.item, query))
      : [];
    const rootMatchesDirect = rootMatchesWorkspace && matchesAgentText(root, query);

    if (!rootMatchesDirect && matchingActive.length === 0 && matchingFolded.length === 0) {
      continue;
    }

    roots.push({
      root,
      activeChildren: rootMatchesDirect ? allActive : matchingActive,
      foldedCount: root.foldedSubagentCount ?? 0,
      foldedState,
      foldedChildren: rootMatchesDirect ? allFolded : matchingFolded,
      matchedByChild: !rootMatchesDirect,
    });
  }

  const filteredOrphans = orphanSubagents.filter(
    (entry) =>
      (!workspaceMatcher || workspaceMatcher(entry.agent))
      && matchesAgentText(entry.agent, query),
  );

  return {
    displayNameById,
    needsYou,
    roots,
    orphanSubagents: filteredOrphans,
    totalRootCount: independentRoots.length,
  };
}
