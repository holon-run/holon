import { expect, test } from "@playwright/test";
import { fetchJsonRoute, sessionFor } from "./test-session";

test("ACP model menu escapes the composer, scrolls only results, and fits a narrow viewport", async ({ page, context }, info) => {
  const width = 360;
  const height = 600;
  await page.setViewportSize({ width, height });
  await context.addCookies([{ name: "holon_e2e_session", value: sessionFor(info, "acp-model"), domain: "127.0.0.1", path: "/" }]);
  const choices = [
    { id: "alpha", name: "Alpha Model" },
    { id: "beta", name: "Beta Model" },
    ...Array.from({ length: 18 }, (_, i) => ({ id: `other-${i}`, name: `Other Model ${i + 1}` })),
  ];
  let saved: string | undefined;
  const writes: unknown[] = [];
  await page.route("**/api/agents/bootstrap-agent/state", async (route) => {
    await fetchJsonRoute(route, (state) => {
      state.agent.execution_driver = { kind: "acp", harness_profile: "antigravity" };
      state.agent.agent.acp_model = {
        choices, source: saved ? "agent" : "harness", current_model: "alpha",
        requested_model: saved, attempt: saved ? "pending" : undefined,
      };
      return state;
    }, "none");
  });
  await page.route("**/api/control/agents/bootstrap-agent/acp-model", async (route) => {
    const body = route.request().postDataJSON();
    writes.push(body);
    saved = body.model_id;
    await route.fulfill({ json: { ok: true, agent_id: "bootstrap-agent" } });
  });

  await page.goto("/agents/bootstrap-agent/conversation");
  await page.getByRole("button", { name: "Model: Alpha Model" }).click();
  const dialog = page.getByRole("dialog", { name: "Switch agent model" });
  const search = dialog.getByRole("textbox", { name: "Search models" });
  await expect(search).toBeFocused();
  expect(await dialog.evaluate((node) => node.parentElement === document.body)).toBe(true);
  const bounds = (await dialog.boundingBox())!;
  expect(bounds.x).toBeGreaterThanOrEqual(0);
  expect(bounds.y).toBeGreaterThanOrEqual(0);
  expect(bounds.x + bounds.width).toBeLessThanOrEqual(width);
  expect(bounds.y + bounds.height).toBeLessThanOrEqual(height);
  await expect(dialog.getByText("next turn")).toHaveCount(0);
  await expect(page.locator('a[href*="/issues/4873"]')).toHaveCount(0);

  // Only the results region scrolls; the dialog itself stays single-scroll and .model-option has padding.
  const layout = await dialog.evaluate((node) => {
    const results = node.querySelector<HTMLElement>(".model-browser-results")!;
    const defaultBtn = node.querySelector<HTMLElement>(".model-option")!;
    const defaultStyle = window.getComputedStyle(defaultBtn);
    return {
      dialogOverflows: node.scrollHeight > node.clientHeight + 1,
      resultsScrolls: results.scrollHeight > results.clientHeight,
      paddingLeft: Number.parseFloat(defaultStyle.paddingLeft),
      paddingRight: Number.parseFloat(defaultStyle.paddingRight),
    };
  });
  expect(layout.dialogOverflows).toBe(false);
  expect(layout.resultsScrolls).toBe(true);
  expect(layout.paddingLeft).toBeGreaterThanOrEqual(10);
  expect(layout.paddingRight).toBeGreaterThanOrEqual(10);

  // Arrow key moves keyboard focus with a visible focus ring without submitting.
  await page.keyboard.press("ArrowDown");
  const firstChoice = dialog.locator("button[data-model-choice]").first();
  await expect(firstChoice).toBeFocused();
  const focusOutlineWidth = await firstChoice.evaluate((el) => Number.parseFloat(window.getComputedStyle(el).outlineWidth));
  expect(focusOutlineWidth).toBeGreaterThan(0);
  expect(writes).toEqual([]);

  // Filter and select a distant option.
  await search.fill("Other Model 10");
  await dialog.locator("button[data-model-choice]", { hasText: "Other Model 10" }).click();
  expect(writes).toEqual([{ action: "set", model_id: "other-9" }]);
  await expect(dialog).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Model: Other Model 10" })).toBeVisible();
});

test("ACP model picker refreshes choices on demand and preserves cached choices when refresh fails", async ({ page, context }, info) => {
  await context.addCookies([{ name: "holon_e2e_session", value: sessionFor(info, "acp-refresh"), domain: "127.0.0.1", path: "/" }]);
  let choices: Array<{ id: string; name: string }> = [];
  let choicesSource: "live" | "cached" | undefined;
  let refreshCount = 0;

  await page.route("**/api/agents/bootstrap-agent/state", async (route) => {
    await fetchJsonRoute(route, (state) => {
      state.agent.execution_driver = { kind: "acp", harness_profile: "antigravity" };
      state.agent.agent.acp_model = {
        choices,
        choices_source: choicesSource,
        can_refresh_choices: true,
        source: "harness",
      };
      return state;
    }, "none");
  });
  await page.route("**/api/control/agents/bootstrap-agent/acp-model/refresh", async (route) => {
    refreshCount += 1;
    if (refreshCount === 1) {
      choices = [
        { id: "gemini-4-neon", name: "Gemini 4 Neon" },
        { id: "gemini-4-carbon", name: "Gemini 4 Carbon" },
      ];
      choicesSource = "cached";
      await route.fulfill({ json: { ok: true, agent_id: "bootstrap-agent", profile: "antigravity", choices } });
    } else {
      await route.fulfill({ status: 502, json: { error: "probe timed out" } });
    }
  });

  await page.goto("/agents/bootstrap-agent/conversation");
  await page.getByRole("button", { name: "Model: Default" }).click();
  const dialog = page.getByRole("dialog", { name: "Switch agent model" });
  expect(refreshCount).toBe(0);
  await expect(dialog.getByText("click Refresh")).toBeVisible();

  await dialog.getByRole("button", { name: "Refresh" }).click();
  expect(refreshCount).toBe(1);
  await expect(dialog.getByText("Cached from a previous session")).toBeVisible();
  await expect(dialog.locator("button[data-model-choice]", { hasText: "Gemini 4 Neon" })).toBeVisible();

  // Second refresh fails: alert appears while cached choices remain visible.
  await dialog.getByRole("button", { name: "Refresh" }).click();
  expect(refreshCount).toBe(2);
  await expect(dialog.getByRole("alert")).toContainText("probe timed out");
  await expect(dialog.locator("button[data-model-choice]", { hasText: "Gemini 4 Carbon" })).toBeVisible();
});
