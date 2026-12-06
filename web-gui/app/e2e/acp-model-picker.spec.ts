import { expect, test } from "@playwright/test";
import { sessionFor } from "./test-session";

test("ACP model menu escapes the composer and fits a narrow viewport", async ({ page, context }, info) => {
  const width = 360;
  const height = 600;
  await page.setViewportSize({ width, height });
  await context.addCookies([{ name: "holon_e2e_session", value: sessionFor(info, "acp-model"), domain: "127.0.0.1", path: "/" }]);
  const choices = [
    { id: "alpha", name: "Alpha Model" },
    { id: "beta", name: "Beta Model" },
    ...Array.from({ length: 10 }, (_, i) => ({ id: `other-${i}`, name: `Other Model ${i + 1}` })),
  ];
  let saved: string | undefined;
  const writes: unknown[] = [];
  await page.route("**/api/agents/bootstrap-agent/state", async (route) => {
    const response = await route.fetch();
    const state = await response.json();
    state.agent.execution_driver = { kind: "acp", harness_profile: "antigravity" };
    state.agent.agent.acp_model = {
      choices, source: saved ? "agent" : "harness", current_model: "alpha",
      requested_model: saved, attempt: saved ? "pending" : undefined,
    };
    await route.fulfill({ json: state });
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
  await expect(dialog).toBeFocused();
  expect(await dialog.evaluate((node) => node.parentElement === document.body)).toBe(true);
  const bounds = (await dialog.boundingBox())!;
  expect(bounds.x).toBeGreaterThanOrEqual(0);
  expect(bounds.y).toBeGreaterThanOrEqual(0);
  expect(bounds.x + bounds.width).toBeLessThanOrEqual(width);
  expect(bounds.y + bounds.height).toBeLessThanOrEqual(height);
  await expect(dialog.getByText("next turn")).toHaveCount(0);
  await expect(page.locator('a[href*="/issues/4873"]')).toHaveCount(0);
  await dialog.getByRole("button", { name: "Other Model 10", exact: true }).click();
  expect(writes).toEqual([{ action: "set", model_id: "other-9" }]);
  await expect(dialog).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Model: Other Model 10" })).toBeVisible();
});
