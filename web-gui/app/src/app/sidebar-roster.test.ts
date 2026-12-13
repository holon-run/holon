import { describe, expect, it } from "vitest";

import { buildSidebarRosterModel, deriveSidebarSubtreeState } from "./sidebar-roster";
import type { AgentSummary, SubagentSummary } from "../runtime/types";
import type { FoldedSubagentsState } from "../runtime/runtime-store";

function makeAgent(id: string, overrides: Partial<AgentSummary> = {}): AgentSummary {
  return {
    id,
    badge: id.slice(0, 2).toUpperCase(),
    profile: "public",
    lifecycle: "awake-idle",
    focusSummary: "idle",
    workspace: "default",
    attention: "",
    model: "test-model",
    footer: "awake-idle · idle",
    subtitle: "awake-idle · default",
    lastBrief: "",
    lastTurnTime: "",
    pending: 0,
    activeTaskCount: 0,
    waitingCount: 0,
    posture: "idle",
    postureReason: "idle",
    lifecycleAttachment: "independent",
    directSupervisorAgentId: null,
    rootSupervisorAgentId: null,
    operatorAttention: null,
    foldedSubagentCount: 0,
    ...overrides,
  };
}

function makeFolded(agentId: string, overrides: Partial<SubagentSummary> = {}): SubagentSummary {
  return {
    agentId,
    directSupervisorAgentId: "root-a",
    status: "asleep",
    posture: "idle",
    postureReason: "idle",
    updatedAt: "2026-12-13T08:00:00Z",
    ...overrides,
  };
}

describe("buildSidebarRosterModel", () => {
  it("orders Level 0 roots by running first, then recent activity/attention descending, then stopped last, without pinning default", () => {
    const model = buildSidebarRosterModel(
      [
        makeAgent("default", { latestBriefAt: "2026-12-10T00:00:00Z" }),
        makeAgent("stopped-recent", {
          lifecycle: "stopped",
          posture: "stopped",
          latestBriefAt: "2026-12-13T15:00:00Z",
        }),
        makeAgent("old-attention", {
          latestBriefAt: "2026-12-01T00:00:00Z",
          operatorAttention: {
            kind: "waiting_for_operator",
            reason: "Stale question",
            since: "2026-12-02T00:00:00Z",
          },
        }),
        makeAgent("fresh-attention", {
          latestBriefAt: "2026-12-05T00:00:00Z",
          operatorAttention: {
            kind: "blocked",
            reason: "Just blocked",
            since: "2026-12-13T14:00:00Z",
          },
        }),
        makeAgent("recent-idle", { latestBriefAt: "2026-12-13T12:00:00Z" }),
        makeAgent("running-now", {
          lifecycle: "awake-running",
          posture: "active-turn",
          latestBriefAt: "2026-12-09T00:00:00Z",
        }),
        makeAgent("never-used"),
      ],
      {
        rosterActivityByAgentId: {
          "recent-idle": { operatorAt: "2026-12-13T13:00:00Z" },
        },
      },
    );

    expect(model.roots.map((g) => g.root.id)).toEqual([
      "running-now",
      "fresh-attention",
      "recent-idle",
      "default",
      "old-attention",
      "never-used",
      "stopped-recent",
    ]);
  });

  it("bubbles a Level 0 root up when its supervised subagent is running or has recent attention, keeping the subagent at Level 1", () => {
    const quietRoot = makeAgent("root-quiet", { latestBriefAt: "2026-12-13T12:00:00Z" });
    const parentOfRunning = makeAgent("root-with-running-child", {
      latestBriefAt: "2026-12-01T00:00:00Z",
    });
    const runningChild = makeAgent("sub-running", {
      lifecycle: "awake-running",
      posture: "active-turn",
      lifecycleAttachment: "supervision_attached",
      directSupervisorAgentId: "root-with-running-child",
      rootSupervisorAgentId: "root-with-running-child",
    });
    const parentOfAttention = makeAgent("root-with-fresh-attention-child", {
      latestBriefAt: "2026-12-01T00:00:00Z",
    });
    const attentionChild = makeAgent("sub-attention", {
      lifecycleAttachment: "supervision_attached",
      directSupervisorAgentId: "root-with-fresh-attention-child",
      rootSupervisorAgentId: "root-with-fresh-attention-child",
      operatorAttention: {
        kind: "waiting_for_operator",
        reason: "Approve rollout",
        since: "2026-12-13T14:00:00Z",
      },
    });

    const model = buildSidebarRosterModel([
      quietRoot,
      parentOfRunning,
      runningChild,
      parentOfAttention,
      attentionChild,
    ]);

    expect(model.roots.map((g) => g.root.id)).toEqual([
      "root-with-running-child",
      "root-with-fresh-attention-child",
      "root-quiet",
    ]);
    expect(model.roots[0].activeChildren.map((c) => c.agent.id)).toEqual(["sub-running"]);
    expect(model.roots[1].activeChildren.map((c) => c.agent.id)).toEqual(["sub-attention"]);
    expect(model.orphanSubagents).toHaveLength(0);
  });

  it("flattens multi-hop supervision (Root -> Sub1 -> Sub2) strictly to Level 1 with via label", () => {
    const root = makeAgent("root-1", { name: "Coordinator", foldedSubagentCount: 2 });
    const sub1 = makeAgent("sub-1", {
      name: "pr/5182",
      lifecycleAttachment: "supervision_attached",
      directSupervisorAgentId: "root-1",
      rootSupervisorAgentId: "root-1",
      lifecycle: "awake-running",
      posture: "active-turn",
      latestBriefAt: "2026-12-13T10:00:00Z",
    });
    const sub2 = makeAgent("sub-2", {
      name: "test:runner",
      lifecycleAttachment: "supervision_attached",
      directSupervisorAgentId: "sub-1",
      rootSupervisorAgentId: "root-1",
      lifecycle: "awake-running",
      posture: "active-turn",
      latestBriefAt: "2026-12-13T09:00:00Z",
    });

    const model = buildSidebarRosterModel([sub2, root, sub1]);

    expect(model.roots).toHaveLength(1);
    const group = model.roots[0];
    expect(group.root.id).toBe("root-1");
    expect(group.foldedCount).toBe(2);
    expect(group.activeChildren.map((c) => c.agent.id)).toEqual(["sub-1", "sub-2"]);
    expect(group.activeChildren[0].viaLabel).toBeUndefined();
    expect(group.activeChildren[1].viaLabel).toBe("pr/5182");
  });

  it("keeps Deleting+NeedsAttention subagents at Level 1 when their root exists, and surfaces parentless ones as Level 0 orphans", () => {
    const root = makeAgent("root-1", { name: "Release Lead", latestBriefAt: "2026-12-10T00:00:00Z" });
    const attachedDeleting = makeAgent("sub-del-attached", {
      name: "stuck/worker",
      lifecycle: "deleting",
      posture: "stopped",
      lifecycleAttachment: "supervision_attached",
      directSupervisorAgentId: "root-1",
      rootSupervisorAgentId: "root-1",
      operatorAttention: {
        kind: "deletion_needs_attention",
        reason: "agent deletion needs attention",
        since: "2026-12-13T08:03:00Z",
      },
    });
    const orphanDeleting = makeAgent("sub-del-orphan", {
      name: "old/worker",
      lifecycle: "deleting",
      posture: "stopped",
      lifecycleAttachment: "supervision_attached",
      directSupervisorAgentId: null,
      rootSupervisorAgentId: null,
      operatorAttention: {
        kind: "deletion_needs_attention",
        reason: "agent deletion needs attention",
        since: "2026-12-13T08:05:00Z",
      },
    });

    const model = buildSidebarRosterModel([root, attachedDeleting, orphanDeleting]);

    expect(model.roots).toHaveLength(1);
    expect(model.roots[0].activeChildren.map((c) => c.agent.id)).toEqual(["sub-del-attached"]);
    expect(model.orphanSubagents.map((c) => c.agent.id)).toEqual(["sub-del-orphan"]);
  });

  it("deduplicates folded subagents that woke up into the hot active list and annotates multi-hop folded items", () => {
    const root = makeAgent("root-a", { name: "Alpha", foldedSubagentCount: 2 });
    const woken = makeAgent("sub-hot", {
      name: "Woken",
      lifecycleAttachment: "supervision_attached",
      directSupervisorAgentId: "root-a",
      rootSupervisorAgentId: "root-a",
    });
    const foldedByRootId: Record<string, FoldedSubagentsState> = {
      "root-a": {
        loaded: true,
        loading: false,
        nextCursor: "cursor-2",
        items: [
          makeFolded("sub-hot", { name: "Woken" }),
          makeFolded("sub-mid", { name: "Middle", directSupervisorAgentId: "root-a" }),
          makeFolded("sub-leaf", { name: "Leaf", directSupervisorAgentId: "sub-mid" }),
        ],
      },
    };

    const model = buildSidebarRosterModel([root, woken], { foldedByRootId });
    const group = model.roots[0];
    expect(group.activeChildren.map((c) => c.agent.id)).toEqual(["sub-hot"]);
    expect(group.foldedChildren.map((c) => c.item.agentId)).toEqual(["sub-mid", "sub-leaf"]);
    expect(group.foldedChildren[0].viaLabel).toBeUndefined();
    expect(group.foldedChildren[1].viaLabel).toBe("Middle");
  });

  it("keeps a root visible with matchedByChild when filter matches one of its subagents", () => {
    const root = makeAgent("root-1", { name: "Planner" });
    const sub = makeAgent("sub-1", {
      name: "issue/5182",
      lifecycleAttachment: "supervision_attached",
      directSupervisorAgentId: "root-1",
      rootSupervisorAgentId: "root-1",
    });
    const other = makeAgent("root-2", { name: "Unrelated" });

    const model = buildSidebarRosterModel([root, sub, other], { filterText: "5182" });
    expect(model.roots).toHaveLength(1);
    expect(model.roots[0].root.id).toBe("root-1");
    expect(model.roots[0].matchedByChild).toBe(true);
    expect(model.roots[0].activeChildren.map((c) => c.agent.id)).toEqual(["sub-1"]);
  });

  it("uses display name then id as deterministic tie-breaker when activity is absent", () => {
    const model = buildSidebarRosterModel([
      makeAgent("z-id", { name: "Alpha" }),
      makeAgent("default", { name: "Charlie" }),
      makeAgent("a-id", { name: "Bravo" }),
    ]);

    expect(model.roots.map((g) => g.root.id)).toEqual(["z-id", "a-id", "default"]);
  });
});

describe("deriveSidebarSubtreeState", () => {
  it("collapses folded-only roots by default and expands directly in one click without a nested toggle", () => {
    const model = buildSidebarRosterModel([
      makeAgent("holon-dev", { foldedSubagentCount: 52 }),
    ]);
    const group = model.roots[0];

    const closed = deriveSidebarSubtreeState(group, { foldedExpanded: false });
    expect(closed.hasSubtree).toBe(true);
    expect(closed.foldedOnly).toBe(true);
    expect(closed.subtreeCollapsed).toBe(true);
    expect(closed.showSubtree).toBe(false);
    expect(closed.showFoldedSectionToggle).toBe(false);
    expect(closed.badgeCount).toBe(52);

    const opened = deriveSidebarSubtreeState(group, { foldedExpanded: true });
    expect(opened.foldedOnly).toBe(true);
    expect(opened.subtreeCollapsed).toBe(false);
    expect(opened.showSubtree).toBe(true);
    expect(opened.foldedExpanded).toBe(true);
    expect(opened.showFoldedSectionToggle).toBe(false);
  });

  it("shows active children immediately and keeps a secondary folded toggle when both active and folded subagents exist", () => {
    const root = makeAgent("holon-dev", { foldedSubagentCount: 10 });
    const active = makeAgent("sub-1", {
      lifecycleAttachment: "supervision_attached",
      directSupervisorAgentId: "holon-dev",
      rootSupervisorAgentId: "holon-dev",
      lifecycle: "awake-running",
      posture: "active-turn",
    });
    const group = buildSidebarRosterModel([root, active]).roots[0];

    const state = deriveSidebarSubtreeState(group, { collapsed: false, foldedExpanded: false });
    expect(state.foldedOnly).toBe(false);
    expect(state.subtreeCollapsed).toBe(false);
    expect(state.showSubtree).toBe(true);
    expect(state.showFoldedSectionToggle).toBe(true);
    expect(state.foldedExpanded).toBe(false);
    expect(state.badgeCount).toBe(1);
    expect(state.collapsedChildAttention).toBeUndefined();
  });

  it("surfaces aggregated child attention on the root only while collapsed, elevating danger tone", () => {
    const root = makeAgent("holon-ops");
    const waitingChild = makeAgent("sub-wait", {
      lifecycleAttachment: "supervision_attached",
      directSupervisorAgentId: "holon-ops",
      rootSupervisorAgentId: "holon-ops",
      operatorAttention: {
        kind: "waiting_for_operator",
        reason: "Need approval",
        since: "2026-12-13T10:00:00Z",
      },
    });
    const blockedChild = makeAgent("sub-blocked", {
      lifecycleAttachment: "supervision_attached",
      directSupervisorAgentId: "holon-ops",
      rootSupervisorAgentId: "holon-ops",
      operatorAttention: {
        kind: "blocked",
        reason: "Missing secret",
        since: "2026-12-13T10:01:00Z",
      },
    });
    const group = buildSidebarRosterModel([root, waitingChild, blockedChild]).roots[0];

    const expanded = deriveSidebarSubtreeState(group, { collapsed: false });
    expect(expanded.collapsedChildAttention).toBeUndefined();

    const collapsed = deriveSidebarSubtreeState(group, { collapsed: true });
    expect(collapsed.subtreeCollapsed).toBe(true);
    expect(collapsed.collapsedChildAttention).toEqual({ count: 2, tone: "danger" });
  });

  it("locks subtree toggles when a search filter matches only via folded children", () => {
    const root = makeAgent("root-a", { name: "Alpha", foldedSubagentCount: 1 });
    const foldedByRootId: Record<string, FoldedSubagentsState> = {
      "root-a": {
        loaded: true,
        loading: false,
        nextCursor: null,
        items: [makeFolded("sub-old", { name: "needle-task" })],
      },
    };
    const group = buildSidebarRosterModel([root], {
      filterText: "needle",
      foldedByRootId,
    }).roots[0];

    const state = deriveSidebarSubtreeState(group, { foldedExpanded: false });
    expect(state.lockedOpenByFilter).toBe(true);
    expect(state.foldedExpanded).toBe(true);
    expect(state.showSubtree).toBe(true);
    expect(state.showFoldedSectionToggle).toBe(false);
  });
});
