import { deriveAgentStatusProjection } from "../runtime/agent-status";
import type { AgentSummary, SubagentSummary } from "../runtime/types";
import type { AgentRosterActivity, FoldedSubagentsState } from "../runtime/runtime-store";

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
  roots: SidebarRootGroup[];
  orphanSubagents: SidebarSubagentEntry[];
  /** Total Level 0 independent roots before text/workspace filtering. */
  totalRootCount: number;
}

/**
 * Resolve the Level 0 root that owns an agent in the flattened sidebar.
 * Returns undefined for detached/orphan subagents and agents outside the
 * current filtered roster.
 */
export function resolveSidebarAgentRootId(
  roster: SidebarRosterModel,
  agentId: string,
): string | undefined {
  for (const group of roster.roots) {
    if (group.root.id === agentId) return group.root.id;
    if (group.activeChildren.some((entry) => entry.agent.id === agentId)) return group.root.id;
    if (group.foldedChildren.some((entry) => entry.item.agentId === agentId)) return group.root.id;
  }
  return undefined;
}

export interface SidebarRosterOptions {
  filterText?: string;
  workspaceMatcher?: (agent: AgentSummary) => boolean;
  navCollapsed?: boolean;
  mobileNavOpen?: boolean;
  foldedByRootId?: Record<string, FoldedSubagentsState>;
  rosterActivityByAgentId?: Record<string, AgentRosterActivity>;
  extraAgents?: ReadonlyArray<AgentSummary | undefined>;
}

export const SIDEBAR_SUBAGENT_INITIAL_LIMIT = 5;
export const SIDEBAR_SUBAGENT_LOAD_STEP = 15;

export interface SidebarSubtreeViewState {
  hasActiveChildren: boolean;
  hasFolded: boolean;
  hasSubtree: boolean;
  subtreeCollapsed: boolean;
  showSubtree: boolean;
  /** True when an active search filter forces this subtree open so collapsing it is disabled. */
  lockedOpenByFilter: boolean;
  /** True when the expanded list has room for idle subagents that have not been fetched yet. */
  needsFoldedLoad: boolean;
  /** Idle subagents visible within the current limit cap (after all active children). */
  visibleFoldedChildren: SidebarFoldedSubagentEntry[];
  /** Number of remaining subagents hidden behind the "Show more" control. */
  remainingCount: number;
  /** True when clicking "Show more" can reveal more loaded items or fetch another page. */
  hasMore: boolean;
  /** True when clicking "Show more" should fetch the next server page (`append: true`). */
  shouldFetchNextPageOnMore: boolean;
  /** Aggregated attention indicator surfaced on the root row while its active subagents are collapsed. */
  collapsedChildAttention?: {
    count: number;
    tone: "attention" | "danger";
  };
  /** Total subagents under this root (active + idle). */
  badgeCount: number;
}

export function deriveSidebarSubtreeState(
  group: SidebarRootGroup,
  options: {
    openOverride?: boolean;
    visibleLimit?: number;
    navCompact?: boolean;
  } = {},
): SidebarSubtreeViewState {
  const hasActiveChildren = group.activeChildren.length > 0;
  const idleCount = Math.max(group.foldedCount, group.foldedChildren.length);
  const hasFolded =
    idleCount > 0
    || Boolean(group.foldedState?.loading || group.foldedState?.error);
  const hasSubtree = hasActiveChildren || hasFolded;
  const badgeCount = group.activeChildren.length + idleCount;
  const lockedOpenByFilter = group.matchedByChild;
  const isExpanded = lockedOpenByFilter ? true : (options.openOverride ?? hasActiveChildren);
  const subtreeCollapsed = !isExpanded;
  const showSubtree = hasSubtree && isExpanded && !options.navCompact;

  const baseLimit = Math.max(1, options.visibleLimit ?? SIDEBAR_SUBAGENT_INITIAL_LIMIT);
  const foldedSlots = lockedOpenByFilter
    ? group.foldedChildren.length
    : Math.max(0, baseLimit - group.activeChildren.length);
  const visibleFoldedChildren = group.foldedChildren.slice(0, foldedSlots);

  const foldedLoaded = Boolean(group.foldedState?.loaded);
  const foldedStale = Boolean(group.foldedState?.stale);
  const foldedLoading = Boolean(group.foldedState?.loading);
  const foldedErrored = Boolean(group.foldedState?.error);
  const needsFoldedLoad =
    showSubtree
    && !lockedOpenByFilter
    && group.foldedCount > 0
    && foldedSlots > 0
    && (!foldedLoaded || foldedStale)
    && !foldedLoading
    && !foldedErrored;

  const unshownLoadedFolded = Math.max(0, group.foldedChildren.length - visibleFoldedChildren.length);
  const hasUnloadedFolded =
    (!foldedLoaded && group.foldedCount > 0)
    || Boolean(group.foldedState?.nextCursor);
  const hasMore = showSubtree && !lockedOpenByFilter && (unshownLoadedFolded > 0 || hasUnloadedFolded);
  const shownCount = group.activeChildren.length + visibleFoldedChildren.length;
  const remainingCount = hasMore ? Math.max(0, badgeCount - shownCount) : 0;

  const nextLimitAfterMore = Math.max(baseLimit, group.activeChildren.length) + SIDEBAR_SUBAGENT_LOAD_STEP;
  const nextFoldedSlots = Math.max(0, nextLimitAfterMore - group.activeChildren.length);
  const shouldFetchNextPageOnMore =
    foldedLoaded
    && Boolean(group.foldedState?.nextCursor)
    && nextFoldedSlots > group.foldedChildren.length;

  let collapsedChildAttention: SidebarSubtreeViewState["collapsedChildAttention"];
  if (subtreeCollapsed && hasActiveChildren) {
    let count = 0;
    let tone: "attention" | "danger" = "attention";
    for (const child of group.activeChildren) {
      const attention = child.agent.operatorAttention;
      if (!attention) continue;
      count += 1;
      if (attention.kind === "blocked" || attention.kind === "deletion_needs_attention") {
        tone = "danger";
      }
    }
    if (count > 0) {
      collapsedChildAttention = { count, tone };
    }
  }

  return {
    hasActiveChildren,
    hasFolded,
    hasSubtree,
    subtreeCollapsed,
    showSubtree,
    lockedOpenByFilter,
    needsFoldedLoad,
    visibleFoldedChildren,
    remainingCount,
    hasMore,
    shouldFetchNextPageOnMore,
    collapsedChildAttention,
    badgeCount,
  };
}

export function isSupervisionAttachedAgent(agent: Pick<AgentSummary, "lifecycleAttachment">): boolean {
  return agent.lifecycleAttachment === "supervision_attached";
}

function parseTimestampMs(value: string | null | undefined): number {
  if (!value) return Number.NEGATIVE_INFINITY;
  const parsed = Date.parse(value);
  return Number.isFinite(parsed) ? parsed : Number.NEGATIVE_INFINITY;
}

function isStoppedAgent(agent: AgentSummary): boolean {
  return !agent.operatorAttention && deriveAgentStatusProjection(agent, true).kind === "stopped";
}

function agentSortTier(agent: AgentSummary): number {
  return isStoppedAgent(agent) ? 1 : 0;
}

/**
 * Coarse bucket for routine agent activity (ephemeral turn briefs). Comparing
 * timestamps inside a bucket would reorder the roster on every brief, so only
 * crossing into a newer bucket may move a non-operator row.
 */
const ROSTER_ACTIVITY_BUCKET_MS = 10 * 60 * 1000;

interface RosterRankKey {
  /** Operator-facing signal: direct operator chat or an outstanding attention item. */
  operatorMs: number;
  /** Coarse bucket of routine brief activity; only used for non-operator rows. */
  activityBucket: number;
}

function operatorSignalMs(
  agent: AgentSummary,
  activityByAgentId: Readonly<Record<string, AgentRosterActivity>>,
): number {
  const activity = activityByAgentId[agent.id];
  return Math.max(
    parseTimestampMs(activity?.operatorAt),
    parseTimestampMs(agent.operatorAttention?.since),
  );
}

function agentRankKey(
  agent: AgentSummary,
  activityByAgentId: Readonly<Record<string, AgentRosterActivity>>,
): RosterRankKey {
  const activity = activityByAgentId[agent.id];
  const latestBriefMs = Math.max(
    parseTimestampMs(activity?.briefAt),
    parseTimestampMs(agent.latestBriefAt),
  );
  return {
    operatorMs: operatorSignalMs(agent, activityByAgentId),
    activityBucket: Number.isFinite(latestBriefMs)
      ? Math.floor(latestBriefMs / ROSTER_ACTIVITY_BUCKET_MS)
      : Number.NEGATIVE_INFINITY,
  };
}

/**
 * Only bubble persistent operator-facing signals (attention or direct operator chat)
 * from active children to their Level 0 root. Ignoring ephemeral child briefs avoids
 * bouncing the root up right before a subagent folds back into the idle list.
 */
function childBubbledOperatorMs(
  child: AgentSummary,
  activityByAgentId: Readonly<Record<string, AgentRosterActivity>>,
): number {
  return operatorSignalMs(child, activityByAgentId);
}

function compareDisplayOrder(
  left: Pick<AgentSummary, "id" | "name">,
  right: Pick<AgentSummary, "id" | "name">,
): number {
  const leftLabel = (left.name?.trim() || left.id).toLowerCase();
  const rightLabel = (right.name?.trim() || right.id).toLowerCase();
  const labelOrder = leftLabel.localeCompare(rightLabel);
  if (labelOrder !== 0) return labelOrder;
  return left.id.localeCompare(right.id);
}

function compareRank(
  leftTier: number,
  leftKey: RosterRankKey,
  leftAgent: Pick<AgentSummary, "id" | "name">,
  rightTier: number,
  rightKey: RosterRankKey,
  rightAgent: Pick<AgentSummary, "id" | "name">,
): number {
  if (leftTier !== rightTier) return leftTier - rightTier;
  const leftHasOperator = Number.isFinite(leftKey.operatorMs);
  const rightHasOperator = Number.isFinite(rightKey.operatorMs);
  if (leftHasOperator !== rightHasOperator) return leftHasOperator ? -1 : 1;
  if (leftKey.operatorMs !== rightKey.operatorMs) {
    return leftKey.operatorMs > rightKey.operatorMs ? -1 : 1;
  }
  if (leftKey.activityBucket !== rightKey.activityBucket) {
    return leftKey.activityBucket > rightKey.activityBucket ? -1 : 1;
  }
  return compareDisplayOrder(leftAgent, rightAgent);
}

/**
 * Shared roster ranking for agent lists outside the sidebar (quick switch,
 * attention navigation): operator-facing signal first, then coarse activity
 * bucket, then display order. Keeps secondary lists consistent with the sidebar.
 */
export function compareAgentsByRosterRank(
  left: AgentSummary,
  right: AgentSummary,
  activityByAgentId: Readonly<Record<string, AgentRosterActivity>> = {},
): number {
  return compareRank(
    agentSortTier(left),
    agentRankKey(left, activityByAgentId),
    left,
    agentSortTier(right),
    agentRankKey(right, activityByAgentId),
    right,
  );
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
  const activityByAgentId = options.rosterActivityByAgentId ?? {};
  const displayNameById = buildDisplayNameLookup(agents, foldedByRootId, options.extraAgents);

  // Separate Level 0 independent roots from supervision-attached subagents.
  // Supervision-attached entries (including Deleting+NeedsAttention) stay under
  // their living Level 0 root and bubble the root group up; only detached or
  // parentless subagents fall back to `orphanSubagents` at Level 0.
  const independentRoots: AgentSummary[] = [];
  const attachedActive: AgentSummary[] = [];
  for (const agent of agents) {
    if (isSupervisionAttachedAgent(agent)) {
      attachedActive.push(agent);
    } else {
      independentRoots.push(agent);
    }
  }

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

  for (const bucket of activeByRootId.values()) {
    bucket.sort((left, right) =>
      compareAgentsByRosterRank(left.agent, right.agent, activityByAgentId),
    );
  }
  orphanSubagents.sort((left, right) =>
    compareAgentsByRosterRank(left.agent, right.agent, activityByAgentId),
  );

  // Build Level 0 root groups with strictly 1-level children (active + on-demand folded),
  // then rank each root group by operator-facing signal first (attention or direct
  // operator chat, newest first), then by a coarse routine-activity bucket, then by
  // display name (stopped last; running state stays in-place to avoid list oscillation).
  const rankedRoots: Array<{ group: SidebarRootGroup; tier: number; rankKey: RosterRankKey }> = [];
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

    const activeChildren = rootMatchesDirect ? allActive : matchingActive;
    let tier = agentSortTier(root);
    const rankKey = agentRankKey(root, activityByAgentId);
    for (const child of activeChildren) {
      tier = Math.min(tier, agentSortTier(child.agent));
      rankKey.operatorMs = Math.max(
        rankKey.operatorMs,
        childBubbledOperatorMs(child.agent, activityByAgentId),
      );
    }

    rankedRoots.push({
      group: {
        root,
        activeChildren,
        foldedCount: root.foldedSubagentCount ?? 0,
        foldedState,
        foldedChildren: rootMatchesDirect ? allFolded : matchingFolded,
        matchedByChild: !rootMatchesDirect,
      },
      tier,
      rankKey,
    });
  }

  rankedRoots.sort((left, right) =>
    compareRank(left.tier, left.rankKey, left.group.root, right.tier, right.rankKey, right.group.root),
  );

  const filteredOrphans = orphanSubagents.filter(
    (entry) =>
      (!workspaceMatcher || workspaceMatcher(entry.agent))
      && matchesAgentText(entry.agent, query),
  );

  return {
    displayNameById,
    roots: rankedRoots.map((entry) => entry.group),
    orphanSubagents: filteredOrphans,
    totalRootCount: independentRoots.length,
  };
}
