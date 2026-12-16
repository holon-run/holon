import { expect, test, type Page } from "@playwright/test";
import { sessionFor } from "./test-session";

async function setupMultiAgentFixture(page: Page) {
  await page.route("**/api/agents/snapshot", async (route) => {
    const response = await route.fetch();
    const roster = await response.json();
    const baseEntry = roster.agents[0];
    if (!baseEntry) {
      await route.fulfill({ json: roster });
      return;
    }

    const cloneEntry = (
      id: string,
      name: string,
      latestBriefAt: string,
      workspaceName: string,
      attention?: { kind: string; reason: string; since: string },
    ) => ({
      ...baseEntry,
      agent: {
        ...baseEntry.agent,
        identity: {
          ...baseEntry.agent.identity,
          agent_id: id,
        },
        display_name: name,
        latest_brief_at: latestBriefAt,
        active_workspace_entry: {
          workspace_id: `ws-${id}`,
          name: workspaceName,
          path: `/tmp/${workspaceName}`,
        },
        ...(attention ? { operator_attention: attention } : {}),
      },
      latest_brief: {
        created_at: latestBriefAt,
        preview: `${name} ready`,
      },
    });

    await route.fulfill({
      json: {
        ...roster,
        agents: [
          cloneEntry("bootstrap-agent", "Holon Alpha", "2026-12-15T10:00:00Z", "holon"),
          cloneEntry(
            "holon-qa",
            "Holon QA",
            "2026-12-15T09:30:00Z",
            "qa-suite",
            {
              kind: "waiting_for_operator",
              reason: "Awaiting PR approval",
              since: "2026-12-15T09:35:00Z",
            },
          ),
          cloneEntry("ops-runner", "Ops Runner", "2026-12-15T09:00:00Z", "infra"),
        ],
      },
    });
  });

  // Fulfill state, projection-snapshot, and control detail for synthetic agents by rewriting bootstrap-agent fixture responses
  for (const syntheticId of ["holon-qa", "ops-runner"]) {
    const displayName = syntheticId === "holon-qa" ? "Holon QA" : "Ops Runner";
    await page.route(`**/api/control/agents/${syntheticId}/**`, async (route) => {
      const url = route.request().url().replace(`/api/control/agents/${syntheticId}/`, "/api/control/agents/bootstrap-agent/");
      const response = await route.fetch({ url });
      const raw = await response.text();
      const rewritten = raw.replaceAll("bootstrap-agent", syntheticId);
      const parsed = JSON.parse(rewritten);
      if (parsed?.display_name) parsed.display_name = displayName;
      await route.fulfill({ status: response.status(), json: parsed });
    });

    await page.route(`**/api/agents/${syntheticId}/**`, async (route) => {
      if (route.request().url().includes("/stream")) {
        await route.fulfill({
          status: 200,
          contentType: "text/event-stream",
          body: "",
        });
        return;
      }
      const url = route.request().url().replace(`/api/agents/${syntheticId}/`, "/api/agents/bootstrap-agent/");
      const response = await route.fetch({ url });
      const contentType = response.headers()["content-type"] ?? "";
      if (!contentType.includes("application/json")) {
        await route.fulfill({ response });
        return;
      }
      const raw = await response.text();
      const rewritten = raw.replaceAll("bootstrap-agent", syntheticId);
      const parsed = JSON.parse(rewritten);
      if (parsed?.agent) {
        parsed.agent.id = syntheticId;
        parsed.agent.name = displayName;
      }
      if (parsed?.projection?.agent) {
        parsed.projection.agent.id = syntheticId;
        parsed.projection.agent.name = displayName;
      }
      await route.fulfill({ status: response.status(), json: parsed });
    });
  }
}

test.beforeEach(async ({ context }, info) => {
  await context.addCookies([
    { name: "holon_e2e_session", value: sessionFor(info, "shortcuts"), domain: "127.0.0.1", path: "/" },
  ]);
});

test.afterEach(async ({ page }) => {
  await page.unrouteAll({ behavior: "ignoreErrors" });
});

test("Quick Switcher finds and switches agents, respects clear/option Tab+Enter focus, and restores focus on close", async ({ page }) => {
  await setupMultiAgentFixture(page);
  await page.setViewportSize({ width: 1440, height: 960 });
  await page.goto("/agents/bootstrap-agent/conversation");
  await expect(page.locator(".sidebar .agent-row")).toHaveCount(3);

  // Open Quick Switcher with Cmd/Ctrl+K
  await page.keyboard.press("ControlOrMeta+k");
  const dialog = page.getByRole("dialog", { name: "Quick switcher" });
  await expect(dialog).toBeVisible();
  const input = dialog.getByRole("combobox");
  await expect(input).toBeFocused();
  // Attention agent (holon-qa) is surfaced at slot 0 ahead of current agent
  await expect(dialog.locator('[data-switcher-active="true"]')).toHaveAttribute("data-switcher-agent-id", "holon-qa");

  // Press Enter in combobox to jump straight to holon-qa and auto-focus its composer
  await page.keyboard.press("Enter");
  await expect(dialog).toBeHidden();
  await expect(page).toHaveURL(/\/agents\/holon-qa\/conversation/);
  await expect(page.locator(".composer textarea")).toBeFocused();

  // Open Quick Switcher while focused in composer -> type "ops" -> Tab to clear button -> Enter only clears query
  await page.keyboard.press("ControlOrMeta+k");
  await expect(dialog).toBeVisible();
  await expect(input).toBeFocused();
  await input.fill("ops");
  const clearButton = dialog.locator(".quick-switcher-clear");
  await expect(clearButton).toBeVisible();
  await page.keyboard.press("Tab");
  await expect(clearButton).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(dialog).toBeVisible();
  await expect(input).toHaveValue("");
  await expect(input).toBeFocused();
  await expect(page).toHaveURL(/\/agents\/holon-qa\/conversation/);

  // Type "ops", Tab past clear button to the ops-runner option, and press Enter for native option activation
  await input.fill("ops");
  await page.keyboard.press("Tab");
  await expect(clearButton).toBeFocused();
  await page.keyboard.press("Tab");
  const opsOption = dialog.locator('[role="option"][data-switcher-agent-id="ops-runner"]');
  await expect(opsOption).toBeFocused();
  await expect(opsOption).toHaveAttribute("aria-selected", "true");
  await page.keyboard.press("Enter");
  await expect(dialog).toBeHidden();
  await expect(page).toHaveURL(/\/agents\/ops-runner\/conversation/);
  await expect(page.locator(".composer textarea")).toBeFocused();

  // Escape clears search first, then closes modal on second press and restores focus to composer
  await page.keyboard.press("ControlOrMeta+k");
  await input.fill("nonexistent-xyz");
  await expect(dialog.locator('[data-switcher-action="search-messages"]')).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(input).toHaveValue("");
  await expect(dialog).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(dialog).toBeHidden();
  await expect(page.locator(".composer textarea")).toBeFocused();

  // Toggling Quick Switcher closed with a second Cmd/Ctrl+K also restores previous focus
  await page.keyboard.press("ControlOrMeta+k");
  await expect(dialog).toBeVisible();
  await page.keyboard.press("ControlOrMeta+k");
  await expect(dialog).toBeHidden();
  await expect(page.locator(".composer textarea")).toBeFocused();

  // Command mode with > jumps directly to Settings -> Model Providers
  await page.keyboard.press("ControlOrMeta+k");
  await input.fill("> providers");
  await expect(dialog.locator('[data-switcher-active="true"]')).toHaveAttribute("data-switcher-command", "providers");
  await page.keyboard.press("Enter");
  await expect(page).toHaveURL(/\/settings\?tab=providers/);
});

test("Quick Switcher message search fallback handles consecutive searches without leaving /search and does not replay stale query after manual search + leave + return", async ({ page }) => {
  await setupMultiAgentFixture(page);
  const recordedSearchQueries: string[] = [];
  await page.route("**/api/search", async (route) => {
    const payload = route.request().postDataJSON() as { query?: string } | null;
    const query = payload?.query ?? "";
    recordedSearchQueries.push(query);
    await route.fulfill({
      status: 200,
      json: {
        query,
        limit: 20,
        results: [
          {
            agent_id: "bootstrap-agent",
            result_type: "message",
            kind: "message",
            preview: `match for ${query}`,
            created_at: "2026-12-15T10:00:00Z",
            locator: {
              evidence_id: `ev-${query}`,
              source_ref: `message:${query}`,
            },
          },
        ],
        index_status: {
          freshness: "fresh",
          cursor: 1,
          high_watermark: 1,
          lag: 0,
          indexing_needed: false,
          results_may_be_incomplete: false,
          consumption_was_limited: false,
          skipped_error_count: 0,
        },
      },
    });
  });

  await page.setViewportSize({ width: 1440, height: 960 });
  await page.goto("/agents/bootstrap-agent/conversation");
  await expect(page.locator(".sidebar .agent-row")).toHaveCount(3);

  // 1. Trigger message search fallback for query A ("alpha-query") from Quick Switcher
  await page.keyboard.press("ControlOrMeta+k");
  const dialog = page.getByRole("dialog", { name: "Quick switcher" });
  const switcherInput = dialog.getByRole("combobox");
  await expect(switcherInput).toBeFocused();
  await switcherInput.fill("alpha-query");
  await expect(dialog.locator('[data-switcher-active="true"]')).toHaveAttribute("data-switcher-action", "search-messages");
  await page.keyboard.press("Enter");

  await expect(dialog).toBeHidden();
  await expect(page).toHaveURL(/\/search\?q=alpha-query/);
  const searchInput = page.locator(".search-query input");
  await expect(searchInput).toHaveValue("alpha-query");
  await expect(page.locator(".search-result-card")).toContainText("match for alpha-query");
  await expect.poll(() => recordedSearchQueries.length).toBe(1);
  expect(recordedSearchQueries).toEqual(["alpha-query"]);

  // 2. Without leaving /search, trigger a second consecutive Quick Switcher search ("omega-query")
  await page.keyboard.press("ControlOrMeta+k");
  await expect(dialog).toBeVisible();
  await expect(switcherInput).toBeFocused();
  await switcherInput.fill("omega-query");
  await expect(dialog.locator('[data-switcher-active="true"]')).toHaveAttribute("data-switcher-action", "search-messages");
  await page.keyboard.press("Enter");

  await expect(dialog).toBeHidden();
  await expect(page).toHaveURL(/\/search\?q=omega-query/);
  await expect(searchInput).toHaveValue("omega-query");
  await expect(page.locator(".search-result-card")).toContainText("match for omega-query");
  await expect.poll(() => recordedSearchQueries.length).toBe(2);
  expect(recordedSearchQueries).toEqual(["alpha-query", "omega-query"]);

  // 3. Manually search B ("beta-query")
  await searchInput.fill("beta-query");
  await searchInput.press("Enter");
  await expect(page).toHaveURL(/\/search\?q=beta-query/);
  await expect(page.locator(".search-result-card")).toContainText("match for beta-query");
  await expect.poll(() => recordedSearchQueries.length).toBe(3);
  expect(recordedSearchQueries).toEqual(["alpha-query", "omega-query", "beta-query"]);

  // 4. Leave SearchPage to an agent, then return via Cmd/Ctrl+Shift+F -> no replay of earlier Quick Switcher queries
  await page.locator('.sidebar .agent-row[data-sidebar-agent-id="holon-qa"]').click();
  await expect(page).toHaveURL(/\/agents\/holon-qa\/conversation/);

  await page.keyboard.press("ControlOrMeta+Shift+f");
  await expect(page).toHaveURL(/\/search\?q=beta-query/);
  await expect(page.locator(".search-query input")).toHaveValue("beta-query");
  await expect(page.locator(".search-result-card")).toContainText("match for beta-query");
  // Wait briefly to confirm no delayed replay of "alpha-query" or "omega-query" occurs
  await page.waitForTimeout(150);
  expect(recordedSearchQueries).toEqual(["alpha-query", "omega-query", "beta-query"]);
});

test("Alt+Up/Down preserves editable native input, cycles agents outside inputs, sidebar filter guards modifiers & exposes active item, and dialogs block Cmd/Ctrl+K", async ({ page }) => {
  await setupMultiAgentFixture(page);
  await page.setViewportSize({ width: 1440, height: 960 });
  await page.goto("/agents/bootstrap-agent/conversation");
  await expect(page.locator(".sidebar .agent-row")).toHaveCount(3);

  // Inside composer textarea, Alt+Arrow and Alt+Shift+Arrow must NOT switch agents or preventDefault
  const composer = page.locator(".composer textarea");
  await composer.fill("first line\nsecond line");
  await composer.focus();
  await page.evaluate(() => {
    const recorded: Array<{ key: string; altKey: boolean; shiftKey: boolean; defaultPrevented: boolean }> = [];
    (window as unknown as { __recordedEditableAltKeys?: typeof recorded }).__recordedEditableAltKeys = recorded;
    window.addEventListener("keydown", (event) => {
      if (event.altKey && (event.key === "ArrowUp" || event.key === "ArrowDown")) {
        recorded.push({
          key: event.key,
          altKey: event.altKey,
          shiftKey: event.shiftKey,
          defaultPrevented: event.defaultPrevented,
        });
      }
    });
  });

  await page.keyboard.press("Alt+ArrowDown");
  await page.keyboard.press("Alt+ArrowUp");
  await page.keyboard.press("Alt+Shift+ArrowDown");
  await page.keyboard.press("Alt+Shift+ArrowUp");

  await expect(page).toHaveURL(/\/agents\/bootstrap-agent\/conversation/);
  await expect(composer).toBeFocused();
  const recordedAltKeys = await page.evaluate(
    () => (window as unknown as { __recordedEditableAltKeys: Array<{ key: string; defaultPrevented: boolean }> }).__recordedEditableAltKeys,
  );
  expect(recordedAltKeys).toHaveLength(4);
  expect(recordedAltKeys.every((entry) => entry.defaultPrevented === false)).toBe(true);

  // Outside editable targets, Alt+ArrowDown and Alt+Shift+ArrowDown cycle agents normally.
  // Sidebar root order ranks operator attention first, then coarse brief activity buckets:
  // holon-qa (attention) -> bootstrap-agent (10:00) -> ops-runner (09:00).
  await composer.blur();
  await page.keyboard.press("Alt+ArrowDown");
  await expect(page).toHaveURL(/\/agents\/ops-runner\/conversation/);
  await expect(composer).toBeFocused();

  await composer.blur();
  await page.keyboard.press("Alt+ArrowDown");
  await expect(page).toHaveURL(/\/agents\/holon-qa\/conversation/);

  await composer.blur();
  await page.keyboard.press("Alt+Shift+ArrowDown");
  await expect(page).toHaveURL(/\/agents\/holon-qa\/conversation/);

  // Cmd/Ctrl+B toggles left sidebar collapse; Cmd/Ctrl+\ toggles right panel
  const shell = page.locator(".app-shell");
  await expect(shell).toHaveAttribute("data-nav-collapsed", "false");
  await page.keyboard.press("ControlOrMeta+b");
  await expect(shell).toHaveAttribute("data-nav-collapsed", "true");
  await page.keyboard.press("ControlOrMeta+b");
  await expect(shell).toHaveAttribute("data-nav-collapsed", "false");

  const initialPanel = await shell.getAttribute("data-panel");
  await page.keyboard.press("ControlOrMeta+\\");
  await expect(shell).toHaveAttribute("data-panel", initialPanel === "open" ? "closed" : "open");

  // Shift+Escape focuses composer even after focus moved elsewhere
  const sidebarFilter = page.locator(".sidebar .agent-filter");
  await sidebarFilter.focus();
  await sidebarFilter.blur();
  await page.keyboard.press("Shift+Escape");
  await expect(composer).toBeFocused();

  // Cmd/Ctrl+/ opens Shortcut Cheatsheet; Cmd/Ctrl+K must NOT bypass open dialog; Cmd/Ctrl+/ closes and restores focus
  await page.keyboard.press("ControlOrMeta+/");
  const cheatsheet = page.getByRole("dialog", { name: "Keyboard shortcuts" });
  await expect(cheatsheet).toBeVisible();
  await page.keyboard.press("ControlOrMeta+k");
  await expect(page.getByRole("dialog", { name: "Quick switcher" })).toBeHidden();
  await expect(cheatsheet).toBeVisible();
  await page.keyboard.press("ControlOrMeta+/");
  await expect(cheatsheet).toBeHidden();
  await expect(composer).toBeFocused();

  // Sidebar .agent-filter ignores Alt/Shift+ArrowDown, exposes active item via aria-activedescendant on ArrowDown, and Enter navigates
  await sidebarFilter.focus();
  await page.keyboard.press("Alt+ArrowDown");
  await page.keyboard.press("Shift+ArrowDown");
  await expect(sidebarFilter).not.toHaveAttribute("aria-activedescendant", /.+/);

  await page.keyboard.press("ArrowDown");
  const activeDescendantId = await sidebarFilter.getAttribute("aria-activedescendant");
  expect(activeDescendantId).toBeTruthy();
  await expect(page.locator(`#${activeDescendantId}`)).toHaveAttribute("data-kb-active", "true");

  await sidebarFilter.fill("ops");
  await sidebarFilter.press("Enter");
  await expect(page).toHaveURL(/\/agents\/ops-runner\/conversation/);
  await expect(sidebarFilter).toHaveValue("");

  // Cmd/Ctrl+Shift+F opens full message search page
  await page.keyboard.press("ControlOrMeta+Shift+f");
  await expect(page).toHaveURL(/\/search/);
});
