import { describe, expect, it } from "vitest";

import {
  buildSidebarRosterModel,
  deriveSidebarSubtreeState,
  resolveSidebarAgentRootId,
} from "./sidebar-roster";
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
  it("resolves active and loaded folded subagents to their stable Level 0 root", () => {
    const root = makeAgent("root-a", { foldedSubagentCount: 1 });
    const active = makeAgent("sub-active", {
      lifecycleAttachment: "supervision_attached",
      directSupervisorAgentId: "root-a",
      rootSupervisorAgentId: "root-a",
    });
    const model = buildSidebarRosterModel(
      [root, active],
      {
        foldedByRootId: {
          "root-a": {
            loaded: true,
            loading: false,
            nextCursor: null,
            items: [makeFolded("sub-folded")],
          },
        },
      },
    );

    expect(resolveSidebarAgentRootId(model, "root-a")).toBe("root-a");
    expect(resolveSidebarAgentRootId(model, "sub-active")).toBe("root-a");
    expect(resolveSidebarAgentRootId(model, "sub-folded")).toBe("root-a");
    expect(resolveSidebarAgentRootId(model, "unknown")).toBeUndefined();
  });

  it("orders Level 0 roots by operator signal first, then coarse activity bucket, then display name, with stopped last, without promoting running or pinning default", () => {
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
      "fresh-attention",
      "recent-idle",
      "old-attention",
      "default",
      "running-now",
      "never-used",
      "stopped-recent",
    ]);
  });

  it("keeps routine brief activity inside the same coarse bucket from reordering rows", () => {
    const model = buildSidebarRosterModel([
      makeAgent("z-root", { name: "Alpha", latestBriefAt: "2026-12-13T12:01:00Z" }),
      makeAgent("a-root", { name: "Charlie", latestBriefAt: "2026-12-13T12:02:00Z" }),
      makeAgent("m-root", { name: "Bravo", latestBriefAt: "2026-12-13T12:09:00Z" }),
    ]);

    expect(model.roots.map((g) => g.root.id)).toEqual(["z-root", "m-root", "a-root"]);
  });

  it("moves a row ahead only when routine activity enters a newer coarse bucket", () => {
    const model = buildSidebarRosterModel([
      makeAgent("zeta", { name: "Alpha", latestBriefAt: "2026-12-13T12:09:00Z" }),
      makeAgent("alpha", { name: "Zeta", latestBriefAt: "2026-12-13T12:11:00Z" }),
    ]);

    expect(model.roots.map((g) => g.root.id)).toEqual(["alpha", "zeta"]);
  });

  it("keeps direct operator chat ahead of newer routine brief activity", () => {
    const model = buildSidebarRosterModel(
      [
        makeAgent("chatted", { name: "Chatted", latestBriefAt: "2026-12-13T12:00:00Z" }),
        makeAgent("busy", { name: "Busy", latestBriefAt: "2026-12-13T15:00:00Z" }),
      ],
      {
        rosterActivityByAgentId: {
          chatted: { operatorAt: "2026-12-13T10:00:00Z" },
        },
      },
    );

    expect(model.roots.map((g) => g.root.id)).toEqual(["chatted", "busy"]);
  });

  it("bubbles a Level 0 root up for child attention/operator chat, but keeps roots stable when a subagent only runs or emits an ephemeral brief", () => {
    const quietRoot = makeAgent("root-quiet", { latestBriefAt: "2026-12-13T12:00:00Z" });
    const parentOfRunning = makeAgent("root-with-running-child", {
      latestBriefAt: "2026-12-01T00:00:00Z",
    });
    const runningChild = makeAgent("sub-running", {
      lifecycle: "awake-running",
      posture: "active-turn",
      latestBriefAt: "2026-12-13T15:00:00Z",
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
      "root-with-fresh-attention-child",
      "root-quiet",
      "root-with-running-child",
    ]);
    expect(model.roots[0].activeChildren.map((c) => c.agent.id)).toEqual(["sub-attention"]);
    expect(model.roots[2].activeChildren.map((c) => c.agent.id)).toEqual(["sub-running"]);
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
  it("collapses idle-only roots by default with zero eager load, then caps expanded display at 5 with Show more", () => {
    const items = Array.from({ length: 20 }, (_, i) => makeFolded(`sub-${i + 1}`, { name: `sub-${i + 1}` }));
    const unloadedGroup = buildSidebarRosterModel([
      makeAgent("holon-dev", { foldedSubagentCount: 52 }),
    ]).roots[0];

    const closed = deriveSidebarSubtreeState(unloadedGroup);
    expect(closed.hasSubtree).toBe(true);
    expect(closed.subtreeCollapsed).toBe(true);
    expect(closed.showSubtree).toBe(false);
    expect(closed.needsFoldedLoad).toBe(false);
    expect(closed.badgeCount).toBe(52);

    const openedUnloaded = deriveSidebarSubtreeState(unloadedGroup, { openOverride: true });
    expect(openedUnloaded.subtreeCollapsed).toBe(false);
    expect(openedUnloaded.showSubtree).toBe(true);
    expect(openedUnloaded.needsFoldedLoad).toBe(true);

    const loadedGroup = buildSidebarRosterModel([makeAgent("holon-dev", { foldedSubagentCount: 52 })], {
      foldedByRootId: {
        "holon-dev": { loaded: true, loading: false, nextCursor: "cursor-2", items },
      },
    }).roots[0];

    const pageOneCapped = deriveSidebarSubtreeState(loadedGroup, { openOverride: true });
    expect(pageOneCapped.visibleFoldedChildren).toHaveLength(5);
    expect(pageOneCapped.hasMore).toBe(true);
    expect(pageOneCapped.remainingCount).toBe(47);
    expect(pageOneCapped.shouldFetchNextPageOnMore).toBe(false);

    const expandedTo20 = deriveSidebarSubtreeState(loadedGroup, { openOverride: true, visibleLimit: 20 });
    expect(expandedTo20.visibleFoldedChildren).toHaveLength(20);
    expect(expandedTo20.hasMore).toBe(true);
    expect(expandedTo20.remainingCount).toBe(32);
    expect(expandedTo20.shouldFetchNextPageOnMore).toBe(true);
  });

  it("auto-expands active roots, displays total count, and merges idle subagents into the same single list up to the cap", () => {
    const root = makeAgent("holon-ops", { foldedSubagentCount: 2 });
    const active = makeAgent("sub-1", {
      lifecycleAttachment: "supervision_attached",
      directSupervisorAgentId: "holon-ops",
      rootSupervisorAgentId: "holon-ops",
      lifecycle: "awake-running",
      posture: "active-turn",
    });
    const unloadedGroup = buildSidebarRosterModel([root, active]).roots[0];

    const beforeLoad = deriveSidebarSubtreeState(unloadedGroup);
    expect(beforeLoad.subtreeCollapsed).toBe(false);
    expect(beforeLoad.showSubtree).toBe(true);
    expect(beforeLoad.badgeCount).toBe(3);
    expect(beforeLoad.needsFoldedLoad).toBe(true);
    expect(beforeLoad.collapsedChildAttention).toBeUndefined();

    const loadedGroup = buildSidebarRosterModel([root, active], {
      foldedByRootId: {
        "holon-ops": {
          loaded: true,
          loading: false,
          nextCursor: null,
          items: [makeFolded("idle-1"), makeFolded("idle-2")],
        },
      },
    }).roots[0];
    const afterLoad = deriveSidebarSubtreeState(loadedGroup);
    expect(afterLoad.visibleFoldedChildren.map((c) => c.item.agentId)).toEqual(["idle-1", "idle-2"]);
    expect(afterLoad.hasMore).toBe(false);
    expect(afterLoad.remainingCount).toBe(0);
  });

  it("skips eager idle fetch when active children already fill the initial limit and exposes Show more", () => {
    const root = makeAgent("busy-root", { foldedSubagentCount: 4 });
    const actives = Array.from({ length: 6 }, (_, i) =>
      makeAgent(`sub-active-${i + 1}`, {
        lifecycleAttachment: "supervision_attached",
        directSupervisorAgentId: "busy-root",
        rootSupervisorAgentId: "busy-root",
        lifecycle: "awake-running",
        posture: "active-turn",
      }),
    );
    const group = buildSidebarRosterModel([root, ...actives]).roots[0];
    const state = deriveSidebarSubtreeState(group);
    expect(state.badgeCount).toBe(10);
    expect(state.needsFoldedLoad).toBe(false);
    expect(state.hasMore).toBe(true);
    expect(state.remainingCount).toBe(4);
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

    const expanded = deriveSidebarSubtreeState(group, { openOverride: true });
    expect(expanded.collapsedChildAttention).toBeUndefined();

    const collapsed = deriveSidebarSubtreeState(group, { openOverride: false });
    expect(collapsed.subtreeCollapsed).toBe(true);
    expect(collapsed.collapsedChildAttention).toEqual({ count: 2, tone: "danger" });
  });

  it("locks subtree toggles open without capping when a search filter matches via idle children", () => {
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

    const state = deriveSidebarSubtreeState(group, { openOverride: false });
    expect(state.lockedOpenByFilter).toBe(true);
    expect(state.showSubtree).toBe(true);
    expect(state.visibleFoldedChildren).toHaveLength(1);
    expect(state.hasMore).toBe(false);
  });

  it("triggers a refresh via needsFoldedLoad when a stale cached root is expanded after subagents folded", () => {
    const root = makeAgent("holon-ops", { foldedSubagentCount: 4 });
    const group = buildSidebarRosterModel([root], {
      foldedByRootId: {
        "holon-ops": {
          loaded: true,
          loading: false,
          stale: true,
          revision: 1,
          nextCursor: null,
          items: [makeFolded("s1"), makeFolded("s2"), makeFolded("s3")],
        },
      },
    }).roots[0];

    expect(deriveSidebarSubtreeState(group).needsFoldedLoad).toBe(false);
    expect(deriveSidebarSubtreeState(group, { openOverride: true }).needsFoldedLoad).toBe(true);
  });
});
