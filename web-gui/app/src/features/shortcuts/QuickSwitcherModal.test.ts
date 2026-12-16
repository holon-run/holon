import { describe, expect, it } from "vitest";

import type { AgentSummary } from "../../runtime/types";
import type { FoldedSubagentsState } from "../../runtime/runtime-store";
import type { BriefReadSummary } from "../../lib/keyboard-shortcuts";
import {
  buildQuickSwitcherSections,
  resolveQuickSwitcherActiveIndex,
  type QuickSwitcherCommandItem,
} from "./QuickSwitcherModal";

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

const sampleCommands: QuickSwitcherCommandItem[] = [
  {
    kind: "command",
    key: "cmd:dashboard",
    section: "commands",
    id: "dashboard",
    label: "Go to Dashboard",
    keywords: "dashboard home",
    icon: "dashboard",
    onRun: () => {},
  },
  {
    kind: "command",
    key: "cmd:providers",
    section: "commands",
    id: "providers",
    label: "Settings · Model Providers",
    keywords: "providers api key",
    icon: "providers",
    onRun: () => {},
  },
  {
    kind: "command",
    key: "cmd:shortcuts",
    section: "commands",
    id: "shortcuts",
    label: "Keyboard shortcuts",
    keywords: "shortcuts help",
    icon: "shortcuts",
    onRun: () => {},
  },
];

describe("buildQuickSwitcherSections", () => {
  it("prioritizes attention/unread then MRU recent agents and pushes current agent out of slot 0", () => {
    const a = makeAgent("agent-a", { name: "Alpha" });
    const b = makeAgent("agent-b", { name: "Beta" });
    const c = makeAgent("agent-c", {
      name: "Gamma",
      operatorAttention: { kind: "waiting_for_operator", reason: "Needs reply", since: "2026-12-15T10:00:00Z" },
    });
    const d = makeAgent("agent-d", { name: "Delta" });

    const sections = buildQuickSwitcherSections({
      query: "",
      agents: [a, b, c, d],
      foldedByRootId: {},
      displayNameById: new Map(),
      briefReadStateByAgentId: { "agent-d": { unread_count: 3 } as BriefReadSummary },
      recentAgentIds: ["agent-a", "agent-b"],
      currentAgentId: "agent-a",
      commands: sampleCommands,
      formatViaLabel: (name) => `via ${name}`,
    });

    expect(sections.map((section) => section.section)).toEqual([
      "attention",
      "recent",
      "agents",
      "commands",
    ]);

    // Attention section: operatorAttention first, then unread
    expect(sections[0].items.map((item) => item.kind === "agent" && item.agentId)).toEqual(["agent-c", "agent-d"]);
    // Recent section: skips currentAgentId (agent-a), surfaces agent-b immediately
    expect(sections[1].items.map((item) => item.kind === "agent" && item.agentId)).toEqual(["agent-b"]);
    // Current agent is pushed into Agents section with isCurrent: true
    expect(sections[2].items[0]).toMatchObject({ kind: "agent", agentId: "agent-a", isCurrent: true });
  });

  it("orders attention rows by newest operator signal rather than input roster order", () => {
    const older = makeAgent("agent-older", {
      name: "Alpha",
      operatorAttention: {
        kind: "deletion_needs_attention",
        reason: "agent deletion needs attention",
        since: "2026-10-01T00:00:00Z",
      },
    });
    const newer = makeAgent("agent-newer", {
      name: "Zeta",
      operatorAttention: {
        kind: "waiting_for_operator",
        reason: "Needs reply",
        since: "2026-12-15T10:00:00Z",
      },
    });
    const tied = makeAgent("agent-tied", {
      name: "Beta",
      operatorAttention: {
        kind: "waiting_for_operator",
        reason: "Needs reply",
        since: "2026-10-01T00:00:00Z",
      },
    });
    const unread = makeAgent("agent-unread", { name: "Unread" });

    const sections = buildQuickSwitcherSections({
      query: "",
      agents: [newer, unread, tied, older],
      foldedByRootId: {},
      displayNameById: new Map(),
      briefReadStateByAgentId: { "agent-unread": { unread_count: 2 } as BriefReadSummary },
      recentAgentIds: [],
      commands: sampleCommands,
      formatViaLabel: (name) => `via ${name}`,
    });

    expect(sections[0].section).toBe("attention");
    expect(sections[0].items.map((item) => item.kind === "agent" && item.agentId)).toEqual([
      "agent-newer",
      "agent-older",
      "agent-tied",
      "agent-unread",
    ]);
  });

  it("supports subsequence matching, folded subagent search, and message search fallback", () => {
    const root = makeAgent("holon-qa", { name: "Holon QA", workspaceSummary: { id: "ws1", name: "holon" } as AgentSummary["workspaceSummary"] });
    const foldedByRootId: Record<string, FoldedSubagentsState> = {
      "holon-qa": {
        loaded: true,
        loading: false,
        stale: false,
        nextCursor: null,
        items: [
          {
            agentId: "pr-reviewer-99",
            name: "PR Reviewer",
            incarnation: 2,
            directSupervisorAgentId: "holon-qa",
            latestBriefPreview: "Reviewed #5400",
            postureReason: "idle",
            status: "idle",
            posture: "sleeping",
            updatedAt: "2026-12-15T10:00:00Z",
          },
        ],
      },
    };

    const subseq = buildQuickSwitcherSections({
      query: "hqa",
      agents: [root],
      foldedByRootId,
      displayNameById: new Map([["holon-qa", "Holon QA"]]),
      briefReadStateByAgentId: {},
      recentAgentIds: [],
      commands: sampleCommands,
      formatViaLabel: (name) => `via ${name}`,
    });
    expect(subseq[0].section).toBe("agents");
    expect(subseq[0].items[0]).toMatchObject({ kind: "agent", agentId: "holon-qa" });
    expect(subseq.at(-1)?.items[0]).toMatchObject({ kind: "search_messages", query: "hqa" });

    const foldedMatch = buildQuickSwitcherSections({
      query: "reviewer",
      agents: [root],
      foldedByRootId,
      displayNameById: new Map([["holon-qa", "Holon QA"]]),
      briefReadStateByAgentId: {},
      recentAgentIds: [],
      commands: sampleCommands,
      formatViaLabel: (name) => `via ${name}`,
    });
    expect(foldedMatch[0].items[0]).toMatchObject({
      kind: "agent",
      agentId: "pr-reviewer-99",
      incarnation: 2,
      fromAgentId: "holon-qa",
    });
  });

  it("switches to command-only filtering when query starts with >", () => {
    const sections = buildQuickSwitcherSections({
      query: "> provider",
      agents: [makeAgent("openai-agent")],
      foldedByRootId: {},
      displayNameById: new Map(),
      briefReadStateByAgentId: {},
      recentAgentIds: [],
      commands: sampleCommands,
      formatViaLabel: (name) => `via ${name}`,
    });

    expect(sections).toHaveLength(1);
    expect(sections[0].section).toBe("commands");
    expect(sections[0].items).toHaveLength(1);
    expect(sections[0].items[0]).toMatchObject({ kind: "command", id: "providers" });
  });

  it("preserves selection by stable item key across equal-length reorders and clamps when removed", () => {
    const before = [{ key: "agent:a" }, { key: "agent:b" }, { key: "agent:c" }];
    const reordered = [{ key: "agent:c" }, { key: "agent:a" }, { key: "agent:b" }];
    expect(resolveQuickSwitcherActiveIndex(before, "agent:b", 1)).toBe(1);
    // Equal-length live reorder moves agent:b from index 1 -> 2; stable key keeps agent:b active
    expect(resolveQuickSwitcherActiveIndex(reordered, "agent:b", 1)).toBe(2);
    // When active key disappears, fall back safely within bounds
    expect(resolveQuickSwitcherActiveIndex([{ key: "agent:a" }, { key: "agent:c" }], "agent:b", 2)).toBe(1);
    expect(resolveQuickSwitcherActiveIndex([], "agent:b", 1)).toBe(0);
  });
});
