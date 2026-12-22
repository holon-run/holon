import { expect, test } from "@playwright/test";
import { sessionFor } from "./test-session";

interface MutableAgent {
  id: string;
  name: string | null;
  incarnation: number;
  can_rename: boolean;
  status: string;
  posture: string;
  postureReason: string;
  lifecycle_attachment: "independent" | "supervision_attached";
  direct_supervisor_agent_id: string | null;
  root_supervisor_agent_id: string | null;
  operator_attention: {
    kind: "waiting_for_operator" | "blocked" | "cleanup_required" | "deletion_needs_attention";
    reason: string;
    since: string;
  } | null;
  folded_subagent_count: number;
  latest_brief_at?: string | null;
  inHotRoster: boolean;
}

function toListEntry(agent: MutableAgent) {
  return {
    identity: {
      agent_id: agent.id,
      name: agent.name,
      incarnation: agent.incarnation,
      can_rename: agent.can_rename,
      status: "active",
    },
    status: agent.status,
    scheduling_posture: {
      posture: agent.posture,
      reason: agent.postureReason,
    },
    pending: 0,
    current_run_id: agent.status === "awake_running" ? `run-${agent.id}` : null,
    lifecycle_attachment: agent.lifecycle_attachment,
    direct_supervisor_agent_id: agent.direct_supervisor_agent_id,
    root_supervisor_agent_id: agent.root_supervisor_agent_id,
    operator_attention: agent.operator_attention,
    folded_subagent_count: agent.folded_subagent_count,
  };
}

function toAgentState(agent: MutableAgent) {
  return {
    agent: {
      identity: {
        agent_id: agent.id,
        name: agent.name,
        incarnation: agent.incarnation,
        can_rename: agent.can_rename,
        kind: "named",
        status: "active",
        is_default_agent: false,
      },
      agent: {
        id: agent.id,
        status: agent.status,
        current_work_item_id: null,
      },
      scheduling_posture: {
        posture: agent.posture,
        reason: agent.postureReason,
      },
      lifecycle: {
        accepts_external_messages: true,
      },
      closure: {},
      active_task_count: 0,
    },
    session: {
      pending_count: 0,
      current_run_id: agent.status === "awake_running" ? `run-${agent.id}` : null,
    },
    workspace: { workspaces: [] },
    tasks: [],
    timers: [],
    waits: [],
    work_items: [],
  };
}

test("sidebar activity ordering, inline attention, unified 1-level subagent list with 5-row cap, and subagent rename", async ({
  page,
  context,
}, info) => {
  const session = sessionFor(info, "sidebar-subagents");
  await context.addCookies([{ name: "holon_e2e_session", value: session, domain: "127.0.0.1", path: "/" }]);
  await page.addInitScript(() => {
    localStorage.setItem("holon.webGui.languageMode.v1", "en");
  });
  await page.setViewportSize({ width: 1440, height: 900 });

  const agents = new Map<string, MutableAgent>([
    [
      "root-alpha",
      {
        id: "root-alpha",
        name: "Alpha Lead",
        incarnation: 1,
        can_rename: true,
        status: "awake_idle",
        posture: "idle",
        postureReason: "idle",
        lifecycle_attachment: "independent",
        direct_supervisor_agent_id: null,
        root_supervisor_agent_id: null,
        operator_attention: null,
        folded_subagent_count: 1,
        latest_brief_at: "2026-12-13T08:00:00Z",
        inHotRoster: true,
      },
    ],
    [
      "root-beta",
      {
        id: "root-beta",
        name: "Beta Lead",
        incarnation: 1,
        can_rename: true,
        status: "awake_idle",
        posture: "idle",
        postureReason: "idle",
        lifecycle_attachment: "independent",
        direct_supervisor_agent_id: null,
        root_supervisor_agent_id: null,
        operator_attention: null,
        folded_subagent_count: 6,
        latest_brief_at: "2026-12-13T09:00:00Z",
        inHotRoster: true,
      },
    ],
    ...Array.from({ length: 6 }, (_, index): [string, MutableAgent] => [
      `sub-beta-folded-${index + 1}`,
      {
        id: `sub-beta-folded-${index + 1}`,
        name: `beta/archived-${index + 1}`,
        incarnation: 1,
        can_rename: true,
        status: "asleep",
        posture: "idle",
        postureReason: "completed",
        lifecycle_attachment: "supervision_attached",
        direct_supervisor_agent_id: "root-beta",
        root_supervisor_agent_id: "root-beta",
        operator_attention: null,
        folded_subagent_count: 0,
        inHotRoster: false,
      },
    ]),
    [
      "sub-1",
      {
        id: "sub-1",
        name: "pr/5182:lead",
        incarnation: 1,
        can_rename: true,
        status: "awake_running",
        posture: "active_turn",
        postureReason: "implementing",
        lifecycle_attachment: "supervision_attached",
        direct_supervisor_agent_id: "root-alpha",
        root_supervisor_agent_id: "root-alpha",
        operator_attention: null,
        folded_subagent_count: 0,
        inHotRoster: true,
      },
    ],
    [
      "sub-2",
      {
        id: "sub-2",
        name: "test:runner",
        incarnation: 1,
        can_rename: true,
        status: "awake_running",
        posture: "active_turn",
        postureReason: "running tests",
        lifecycle_attachment: "supervision_attached",
        direct_supervisor_agent_id: "sub-1",
        root_supervisor_agent_id: "root-alpha",
        operator_attention: null,
        folded_subagent_count: 0,
        inHotRoster: true,
      },
    ],
    [
      "sub-folded-1",
      {
        id: "sub-folded-1",
        name: "pr/5180:done",
        incarnation: 2,
        can_rename: true,
        status: "asleep",
        posture: "idle",
        postureReason: "completed",
        lifecycle_attachment: "supervision_attached",
        direct_supervisor_agent_id: "root-alpha",
        root_supervisor_agent_id: "root-alpha",
        operator_attention: null,
        folded_subagent_count: 0,
        inHotRoster: false,
      },
    ],
  ]);

  const subagentRequests: string[] = [];
  const deleteRequests: Array<{ agentId: string; body: unknown }> = [];

  await page.route("**/api/control/agents/*", async (route) => {
    if (route.request().method() !== "DELETE") {
      await route.fallback();
      return;
    }
    const url = new URL(route.request().url());
    const match = url.pathname.match(/\/api\/control\/agents\/([^/]+)$/);
    const agentId = match ? decodeURIComponent(match[1]) : "";
    const target = agents.get(agentId);
    const body = route.request().postDataJSON();
    deleteRequests.push({ agentId, body });
    if (target) {
      agents.delete(agentId);
      if (target.root_supervisor_agent_id) {
        const root = agents.get(target.root_supervisor_agent_id);
        if (root && !target.inHotRoster && root.folded_subagent_count > 0) {
          root.folded_subagent_count -= 1;
        }
      }
    }
    await route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify({
        ok: true,
        created: true,
        identity: { agent_id: agentId, status: "deleting" },
        job: {
          deletion_id: `del-${agentId}`,
          status: "completed",
          phase: "completed",
          attempts: 1,
          created_at: "2026-12-13T10:00:00Z",
          updated_at: "2026-12-13T10:00:01Z",
          completed_at: "2026-12-13T10:00:01Z",
        },
      }),
    });
  });

  await page.route("**/api/agents/snapshot", async (route) => {
    const hot = [...agents.values()].filter((agent) => agent.inHotRoster);
    await route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify({
        contract_version: 1,
        runtime_id: "e2e-runtime",
        event_log_epoch: "e2e-epoch",
        visibility_scope_id: "e2e-scope",
        agents: hot.map((agent) => ({
          agent: toListEntry(agent),
          event_window: { event_head_seq: 1, oldest_retained_seq: 0 },
          latest_brief: agent.latest_brief_at
            ? {
                brief_id: `brief-${agent.id}`,
                created_at: agent.latest_brief_at,
                created_event_seq: 1,
                preview: "Latest update",
              }
            : null,
        })),
      }),
    });
  });

  await page.route("**/api/agents/*/subagents*", async (route) => {
    const url = new URL(route.request().url());
    subagentRequests.push(`${url.pathname}${url.search}`);
    const match = url.pathname.match(/\/api\/agents\/([^/]+)\/subagents$/);
    const rootId = match ? decodeURIComponent(match[1]) : "";
    const folded = [...agents.values()].filter(
      (agent) => !agent.inHotRoster && agent.root_supervisor_agent_id === rootId,
    );
    await route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify({
        limit: 20,
        next_cursor: null,
        subagents: folded.map((agent) => ({
          identity: toListEntry(agent).identity,
          direct_supervisor_agent_id: agent.direct_supervisor_agent_id,
          status: agent.status,
          scheduling_posture: { posture: agent.posture, reason: agent.postureReason },
          updated_at: "2026-12-13T09:00:00Z",
          latest_brief: {
            brief_id: `brief-${agent.id}`,
            created_at: "2026-12-13T09:00:00Z",
            created_event_seq: 1,
            preview: "Finished verification",
          },
        })),
      }),
    });
  });

  await page.route("**/api/control/agents/*/detail", async (route) => {
    const url = new URL(route.request().url());
    const match = url.pathname.match(/\/api\/control\/agents\/([^/]+)\/detail$/);
    const agentId = match ? decodeURIComponent(match[1]) : "";
    const agent = agents.get(agentId);
    if (!agent) {
      await route.fulfill({ status: 404, contentType: "application/json", body: JSON.stringify({ error: "not_found" }) });
      return;
    }
    await route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify({
        identity: toListEntry(agent).identity,
        display_name: agent.name ?? agent.id,
        canonical_relations: {
          agent_id: agent.id,
          resolution: "resolved",
          supervision: agent.direct_supervisor_agent_id
            ? {
                supervision_id: `sup-${agent.id}`,
                supervisor_agent_id: agent.direct_supervisor_agent_id,
                child_agent_id: agent.id,
                state: "active",
                delegated_from_task_id: `task-${agent.id}`,
              }
            : null,
        },
      }),
    });
  });

  await page.route("**/api/control/agents/*/name", async (route) => {
    const url = new URL(route.request().url());
    const match = url.pathname.match(/\/api\/control\/agents\/([^/]+)\/name$/);
    const agentId = match ? decodeURIComponent(match[1]) : "";
    const agent = agents.get(agentId);
    const body = route.request().postDataJSON() as { name?: string };
    if (!agent || !body?.name) {
      await route.fulfill({ status: 400, contentType: "application/json", body: JSON.stringify({ error: "bad_request" }) });
      return;
    }
    agent.name = body.name;
    await route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify({
        identity: toListEntry(agent).identity,
        display_name: agent.name,
        canonical_relations: {},
      }),
    });
  });

  await page.route("**/api/agents/*/state", async (route) => {
    const url = new URL(route.request().url());
    const match = url.pathname.match(/\/api\/agents\/([^/]+)\/state$/);
    const agentId = match ? decodeURIComponent(match[1]) : "";
    const agent = agents.get(agentId);
    if (!agent) {
      await route.fulfill({ status: 404, contentType: "application/json", body: JSON.stringify({ error: "not_found" }) });
      return;
    }
    await route.fulfill({
      status: 200,
      contentType: "application/json",
      headers: {
        "x-holon-agent-id": agent.id,
        "x-holon-agent-incarnation": String(agent.incarnation),
      },
      body: JSON.stringify(toAgentState(agent)),
    });
  });

  await page.goto("/agents/root-alpha/conversation", { waitUntil: "domcontentloaded" });
  const alphaGroup = page.locator('.agent-root-group[data-root-agent-id="root-alpha"]');
  await expect(alphaGroup).toBeVisible();

  // 1. No duplicated Needs You section or secondary Folded toggle exists.
  //    Active root (root-alpha) auto-expands and loads its 1 idle subagent into the same unified list,
  //    while collapsed idle-only root (root-beta) makes zero subagent requests until clicked.
  await expect(page.locator(".needs-you-section")).toHaveCount(0);
  await expect(page.locator(".agent-folded-toggle")).toHaveCount(0);
  await expect.poll(() => subagentRequests).toEqual(["/api/agents/root-alpha/subagents?filter=folded&limit=20"]);

  // 2. Running subagents stay in-place without jumping ahead of a root with a newer brief (root-beta > root-alpha);
  //    total counts live in toggle metadata/tooltip (no visible number).
  await expect
    .poll(() =>
      page
        .locator(".agent-root-group")
        .evaluateAll((els) => els.map((el) => el.getAttribute("data-root-agent-id"))),
    )
    .toEqual(["root-beta", "root-alpha"]);
  await expect(alphaGroup.locator(".agent-subtree-toggle")).toHaveAttribute("data-subagent-count", "3");
  await expect(alphaGroup.locator(".agent-subtree-toggle")).toHaveText("");

  const alphaTree = alphaGroup.locator(".agent-subagent-tree");
  await expect(alphaTree).toHaveCount(1);
  await expect(alphaTree.locator(".agent-subagent-tree")).toHaveCount(0);
  const activeSubEntries = alphaTree.locator('.agent-list-entry[data-subagent-depth="1"]');
  await expect(activeSubEntries).toHaveCount(2);
  await expect(activeSubEntries.nth(0)).toContainText("pr/5182:lead");
  await expect(activeSubEntries.nth(1)).toContainText("test:runner");
  await expect(activeSubEntries.nth(1)).toContainText("via pr/5182:lead");
  // Idle subagent sits directly beneath active subagents in the same single list.
  const alphaIdleRow = alphaTree.locator(".agent-folded-row");
  await expect(alphaIdleRow).toHaveCount(1);
  await expect(alphaIdleRow).toContainText("pr/5180:done");

  // Idle roots hide the redundant ready checkmark; running subagents still show their status dot.
  await expect(alphaGroup.locator('> .agent-list-entry .agent-row-status-dot')).toHaveCount(0);
  await expect(activeSubEntries.nth(0).locator(".agent-row-status-dot")).toHaveCount(1);

  // 3. Surface operator_attention on sub-2:
  //    - When root-alpha is collapsed, root-alpha displays an aggregated attention badge (`1 waiting`).
  //    - When root-alpha is expanded, the badge surfaces directly on sub-2 at Level 1.
  agents.get("sub-2")!.operator_attention = {
    kind: "waiting_for_operator",
    reason: "Approve deploy",
    since: "2026-12-13T09:10:00Z",
  };
  agents.get("sub-2")!.posture = "waiting_for_operator";
  // Leave the agent conversation to exercise the collapsed aggregate
  // attention state without selecting another root (which would expand it).
  await page.goto("/", { waitUntil: "domcontentloaded" });
  await expect(alphaGroup).toBeVisible();

  await expect(page.locator(".needs-you-section")).toHaveCount(0);
  // Fresh child operator_attention (09:10 > root-beta's 09:00) bubbles root-alpha ahead of root-beta.
  await expect
    .poll(() =>
      page
        .locator(".agent-root-group")
        .evaluateAll((els) => els.map((el) => el.getAttribute("data-root-agent-id"))),
    )
    .toEqual(["root-alpha", "root-beta"]);
  await alphaGroup.locator(".agent-subtree-toggle").click();
  await expect(alphaGroup.locator(".agent-subagent-tree")).toHaveCount(0);
  const alphaToggle = alphaGroup.locator(".agent-subtree-toggle");
  await expect(alphaToggle).toHaveAttribute("data-child-attention-count", "1");
  await expect(alphaToggle).toHaveAttribute("data-child-attention-tone", "attention");
  await expect(alphaToggle).toHaveAttribute("aria-label", /1 waiting/);
  await expect(alphaToggle.locator(".agent-subtree-attention-dot")).toHaveCount(1);
  await expect(alphaGroup.locator(".needs-you-badge")).toHaveCount(0);

  await alphaToggle.click();
  await expect(alphaToggle.locator(".agent-subtree-attention-dot")).toHaveCount(0);
  const sub2Entry = alphaGroup.locator('.agent-subagent-tree .agent-list-entry[data-subagent-depth="1"]').filter({
    hasText: "test:runner",
  });
  await expect(sub2Entry).toHaveCount(1);
  await expect(sub2Entry).toHaveAttribute("data-attention-tone", "attention");
  await expect(sub2Entry.locator(".agent-row-status-dot")).toHaveAttribute("data-tone", "attention");
  await expect(sub2Entry.locator(".agent-row-meta")).toContainText("Approve deploy");
  await expect(sub2Entry.locator(".agent-row-meta.is-attention")).toHaveCount(0);
  await expect(sub2Entry).toContainText("via pr/5182:lead");
  await expect(sub2Entry.locator(".needs-you-badge")).toHaveCount(0);

  // Clicking the Level 1 attention subagent opens its conversation directly with back-to-parent header.
  await sub2Entry.locator(".agent-row").click();
  await expect(page).toHaveURL(/\/agents\/sub-2\/conversation/);
  await expect(page.getByRole("link", { name: "Back to parent agent", exact: true })).toBeVisible();
  await expect(page.locator(".composer textarea")).toBeEnabled();

  // Clearing operator_attention removes the attention tone completely.
  agents.get("sub-2")!.operator_attention = null;
  agents.get("sub-2")!.posture = "active_turn";
  await page.reload({ waitUntil: "domcontentloaded" });
  await expect(alphaGroup).toBeVisible();
  await expect(alphaGroup.locator("[data-attention-tone]")).toHaveCount(0);
  await expect(alphaGroup.locator(".agent-subtree-attention-dot")).toHaveCount(0);

  // 4. Idle-only root (root-beta, 6 subagents) stays collapsed until clicked, caps at 5 rows + `Show more (1)`.
  const betaGroup = page.locator('.agent-root-group[data-root-agent-id="root-beta"]');
  await expect(betaGroup.locator(".agent-subtree-toggle")).toHaveAttribute("aria-expanded", "false");
  await expect(betaGroup.locator(".agent-subtree-toggle")).toHaveAttribute("data-subagent-count", "6");
  await expect(betaGroup.locator(".agent-subtree-toggle")).toHaveText("");
  expect(subagentRequests.some((req) => req.includes("/root-beta/"))).toBe(false);

  await betaGroup.locator(".agent-subtree-toggle").click();
  await expect.poll(() => subagentRequests.some((req) => req === "/api/agents/root-beta/subagents?filter=folded&limit=20")).toBe(true);
  await expect(betaGroup.locator(".agent-folded-row")).toHaveCount(5);
  const showMoreBtn = betaGroup.getByRole("button", { name: "Show more (1)" });
  await expect(showMoreBtn).toBeVisible();
  await showMoreBtn.click();
  await expect(betaGroup.locator(".agent-folded-row")).toHaveCount(6);
  await expect(betaGroup.locator(".agent-folded-more")).toHaveCount(0);

  // 5. Open root-alpha's idle subagent directly from its unified list and rename it with `/` and `:`.
  const foldedRow = alphaGroup.locator(".agent-folded-row");
  await expect(foldedRow).toHaveCount(1);
  await expect(foldedRow).toContainText("pr/5180:done");
  await foldedRow.click();
  await expect(page).toHaveURL(/\/agents\/sub-folded-1\/conversation/);

  if (!(await page.locator(".side-panel").isVisible())) {
    await page.getByRole("button", { name: "Context side panel", exact: true }).click();
  }
  await page.getByRole("button", { name: "Rename agent", exact: true }).click();
  const renameInput = page.getByRole("textbox", { name: "Name", exact: true });
  await renameInput.fill("pr/5182:folded/check");
  await page.getByRole("button", { name: "Save", exact: true }).click();

  await expect(page.locator(".topbar")).toContainText("pr/5182:folded/check");
  await expect(alphaGroup.locator(".agent-folded-row")).toContainText("pr/5182:folded/check");

  // 6. Regression: active subagents finishing while the root auto-collapses must invalidate the cached
  //    folded list so expanding the root refreshes and shows all newly folded subagents (no missing entries).
  agents.get("sub-1")!.inHotRoster = false;
  agents.get("sub-1")!.status = "asleep";
  agents.get("sub-1")!.posture = "idle";
  agents.get("sub-2")!.inHotRoster = false;
  agents.get("sub-2")!.status = "asleep";
  agents.get("sub-2")!.posture = "idle";
  agents.get("root-alpha")!.folded_subagent_count = 3;

  // Trigger an in-SPA roster refresh via Dashboard Refresh (keeping in-memory foldedSubagentsByRootId alive).
  await page.getByRole("navigation", { name: "Global navigation" }).getByRole("button", { name: "Dashboard", exact: true }).click();
  await page.getByRole("button", { name: "Refresh", exact: true }).click();

  // root-alpha auto-collapses because it now has 0 active children and shows total count 3 in metadata.
  await expect(alphaGroup.locator(".agent-subtree-toggle")).toHaveAttribute("data-subagent-count", "3");
  await expect(alphaGroup.locator(".agent-subtree-toggle")).toHaveAttribute("aria-expanded", "false");

  const requestsBeforeExpand = subagentRequests.length;
  await alphaGroup.locator(".agent-subtree-toggle").click();
  await expect.poll(() => subagentRequests.length).toBeGreaterThan(requestsBeforeExpand);
  await expect(alphaGroup.locator(".agent-folded-row")).toHaveCount(3);
  await expect(alphaGroup.locator(".agent-subagent-tree")).toContainText("pr/5182:lead");
  await expect(alphaGroup.locator(".agent-subagent-tree")).toContainText("test:runner");
  await expect(alphaGroup.locator(".agent-subagent-tree")).toContainText("pr/5182:folded/check");

  // 7. Folded/idle subagents expose Manage agent with 1-click delete confirmation (no name typing or cascade checkbox),
  //    defaulting to cascade_supervised_children: true.
  await alphaGroup.locator(".agent-folded-row").filter({ hasText: "pr/5182:folded/check" }).click();
  await expect(page).toHaveURL(/\/agents\/sub-folded-1\/conversation/);
  if (!(await page.locator(".side-panel").isVisible())) {
    await page.getByRole("button", { name: "Context side panel", exact: true }).click();
  }
  const manageSummary = page.locator(".side-panel summary").filter({ hasText: "Manage agent" });
  await expect(manageSummary).toBeVisible();
  await manageSummary.click();
  await page.locator(".side-panel .lifecycle-delete").click();

  const deleteDialog = page.locator(".side-panel .delete-confirm");
  await expect(deleteDialog).toBeVisible();
  await expect(deleteDialog.locator("input")).toHaveCount(0);
  await deleteDialog.getByRole("button", { name: "Delete", exact: true }).click();

  await expect.poll(() => deleteRequests).toEqual([
    { agentId: "sub-folded-1", body: { cascade_supervised_children: true } },
  ]);
  await expect(alphaGroup.locator(".agent-folded-row")).toHaveCount(2);
  await expect(alphaGroup.locator(".agent-subagent-tree")).not.toContainText("pr/5182:folded/check");
});
