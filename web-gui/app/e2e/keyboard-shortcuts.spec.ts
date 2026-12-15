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

test("Quick Switcher finds and switches agents, auto-focuses composer, and supports commands and search fallback", async ({ page }) => {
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
  await page.screenshot({ path: "/tmp/holon-quick-switcher.png" });

  // Press Enter to jump straight to holon-qa and auto-focus its composer
  await page.keyboard.press("Enter");
  await expect(dialog).toBeHidden();
  await expect(page).toHaveURL(/\/agents\/holon-qa\/conversation/);
  await expect(page.locator(".composer textarea")).toBeFocused();

  // Open Quick Switcher again while still focused in composer -> search subsequence "ops" -> Enter
  await page.keyboard.press("ControlOrMeta+k");
  await expect(dialog).toBeVisible();
  await input.fill("ops");
  await expect(dialog.locator('[data-switcher-active="true"]')).toHaveAttribute("data-switcher-agent-id", "ops-runner");
  await page.keyboard.press("Enter");
  await expect(page).toHaveURL(/\/agents\/ops-runner\/conversation/);
  await expect(page.locator(".composer textarea")).toBeFocused();

  // Escape clears search first, then closes modal on second press
  await page.keyboard.press("ControlOrMeta+k");
  await input.fill("nonexistent-xyz");
  await expect(dialog.locator('[data-switcher-action="search-messages"]')).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(input).toHaveValue("");
  await expect(dialog).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(dialog).toBeHidden();

  // Command mode with > jumps directly to Settings -> Model Providers
  await page.keyboard.press("ControlOrMeta+k");
  await input.fill("> providers");
  await expect(dialog.locator('[data-switcher-active="true"]')).toHaveAttribute("data-switcher-command", "providers");
  await page.keyboard.press("Enter");
  await expect(page).toHaveURL(/\/settings\?tab=providers/);
});

test("Alt+Up/Down cycles agents, Alt+Shift+Down jumps to attention, layout & help shortcuts work, and sidebar filter supports Enter", async ({ page }) => {
  await setupMultiAgentFixture(page);
  await page.setViewportSize({ width: 1440, height: 960 });
  await page.goto("/agents/bootstrap-agent/conversation");
  await expect(page.locator(".sidebar .agent-row")).toHaveCount(3);

  // Focus composer first, then verify Alt+ArrowDown still cycles to the next agent seamlessly
  await page.locator(".composer textarea").focus();
  await page.keyboard.press("Alt+ArrowDown");
  await expect(page).toHaveURL(/\/agents\/holon-qa\/conversation/);
  await expect(page.locator(".composer textarea")).toBeFocused();

  // Alt+ArrowDown again moves to ops-runner
  await page.keyboard.press("Alt+ArrowDown");
  await expect(page).toHaveURL(/\/agents\/ops-runner\/conversation/);

  // Alt+Shift+ArrowDown jumps straight to attention agent (holon-qa)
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
  await page.locator(".sidebar .agent-filter").focus();
  await page.locator(".sidebar .agent-filter").blur();
  await page.keyboard.press("Shift+Escape");
  await expect(page.locator(".composer textarea")).toBeFocused();

  // Cmd/Ctrl+/ opens Shortcut Cheatsheet modal and Escape closes it
  await page.keyboard.press("ControlOrMeta+/");
  const cheatsheet = page.getByRole("dialog", { name: "Keyboard shortcuts" });
  await expect(cheatsheet).toBeVisible();
  await page.screenshot({ path: "/tmp/holon-shortcut-cheatsheet.png" });
  await page.keyboard.press("Escape");
  await expect(cheatsheet).toBeHidden();

  // Sidebar .agent-filter supports typing + Enter to jump and clear filter
  const sidebarFilter = page.locator(".sidebar .agent-filter");
  await sidebarFilter.fill("ops");
  await sidebarFilter.press("Enter");
  await expect(page).toHaveURL(/\/agents\/ops-runner\/conversation/);
  await expect(sidebarFilter).toHaveValue("");

  // Cmd/Ctrl+Shift+F opens full message search page
  await page.keyboard.press("ControlOrMeta+Shift+f");
  await expect(page).toHaveURL(/\/search/);
});
