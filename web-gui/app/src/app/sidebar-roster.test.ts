import { describe, expect, it } from "vitest";

import { buildSidebarRosterModel } from "./sidebar-roster";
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
  it("hides Needs You when no agent carries server operatorAttention", () => {
    const model = buildSidebarRosterModel([
      makeAgent("root-b", { pending: 3, waitingCount: 2 }),
      makeAgent("root-a"),
    ]);

    expect(model.needsYou).toHaveLength(0);
    expect(model.roots.map((g) => g.root.id)).toEqual(["root-a", "root-b"]);
  });

  it("keeps Level 0 independent roots in stable order (default first, then id ascending) regardless of input order", () => {
    const model = buildSidebarRosterModel([
      makeAgent("zeta"),
      makeAgent("alpha"),
      makeAgent("default", { name: "Main" }),
      makeAgent("beta"),
    ]);

    expect(model.roots.map((g) => g.root.id)).toEqual(["default", "alpha", "beta", "zeta"]);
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
    });
    const sub2 = makeAgent("sub-2", {
      name: "test:runner",
      lifecycleAttachment: "supervision_attached",
      directSupervisorAgentId: "sub-1",
      rootSupervisorAgentId: "root-1",
      lifecycle: "awake-running",
      posture: "active-turn",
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

  it("floats independent agents, subagents, and parked Deleting+NeedsAttention entries into Needs You ordered by since ascending", () => {
    const root = makeAgent("root-1", {
      name: "Release Lead",
      operatorAttention: {
        kind: "blocked",
        reason: "CI credentials missing",
        since: "2026-12-13T08:05:00Z",
      },
    });
    const subWaiting = makeAgent("sub-wait", {
      name: "deploy/prod",
      lifecycleAttachment: "supervision_attached",
      directSupervisorAgentId: "root-1",
      rootSupervisorAgentId: "root-1",
      operatorAttention: {
        kind: "waiting_for_operator",
        reason: "Approve rollout",
        since: "2026-12-13T08:01:00Z",
      },
    });
    const parkedDeleting = makeAgent("sub-del", {
      name: "old/worker",
      lifecycle: "deleting",
      lifecycleAttachment: "supervision_attached",
      directSupervisorAgentId: null,
      rootSupervisorAgentId: null,
      operatorAttention: {
        kind: "deletion_needs_attention",
        reason: "agent deletion needs attention",
        since: "2026-12-13T08:03:00Z",
      },
    });

    const model = buildSidebarRosterModel([root, parkedDeleting, subWaiting]);

    expect(model.needsYou.map((n) => n.agent.id)).toEqual(["sub-wait", "sub-del", "root-1"]);
    expect(model.needsYou[0].viaLabel).toBe("Release Lead");
    expect(model.needsYou[2].viaLabel).toBeUndefined();
    // Parked deleting subagent is never mounted under root's active subtree.
    expect(model.roots[0].activeChildren.map((c) => c.agent.id)).toEqual(["sub-wait"]);
    expect(model.orphanSubagents).toHaveLength(0);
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
});
