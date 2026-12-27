import { expect, test } from "@playwright/test";
import { sessionFor } from "./test-session";

test("Agent connector binding checks effective access after saving", async ({ page, context }, info) => {
  const agentId = "bootstrap-agent";
  const agentPath = `/api/control/agents/${agentId}/connectors`;
  const instances = [
    { connector_id: "offline", enabled: false, transport: "stdio" },
    { connector_id: "pending", enabled: true, transport: "package", allow_launch: false },
    { connector_id: "global", enabled: true, transport: "stdio" },
    { connector_id: "demo", enabled: true, transport: "stdio" },
  ];
  const items = [{ ...instances[2], access_scope: "inherited" }];
  const writes: string[] = [];
  await context.addCookies([{
    name: "holon_e2e_session", value: sessionFor(info), domain: "127.0.0.1", path: "/",
  }]);
  await page.route((url) => url.pathname.startsWith(agentPath), async (route) => {
    const path = new URL(route.request().url()).pathname;
    if (path === agentPath) return route.fulfill({ json: { agent_id: agentId, items } });
    if (route.request().method() === "PUT") {
      writes.push(path);
      const connector_id = path.split("/").at(-2);
      return route.fulfill({ json: { bound: true, agent_id: agentId, connector_id } });
    }
    return route.fallback();
  });
  await page.route("**/api/control/connectors", (route) => route.fulfill({ json: { instances } }));
  await page.route("**/api/control/connectors/*", (route) => {
    const instance = instances.find((item) => route.request().url().endsWith(`/${item.connector_id}`));
    return route.fulfill({ json: { instance, bindings: [], definition: {} } });
  });
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.goto(`/agents/${agentId}/conversation`);
  const panel = page.locator(".side-panel");
  if (!(await panel.isVisible())) await page.getByRole("button", { name: "Context side panel", exact: true }).click();
  await panel.getByText("Connectors", { exact: true }).click();
  await panel.getByRole("button", { name: "Manage connectors" }).click();
  const manager = panel.locator(".agent-connector-manager");
  const bind = manager.getByRole("button", { name: "Bind connector" });
  await bind.click();
  const picker = manager.getByRole("combobox");
  await expect(picker).toHaveValue("demo");
  for (const reason of ["Disabled", "Approval pending", "Already accessible"]) {
    await expect(picker.locator("option").filter({ hasText: reason })).toHaveJSProperty("disabled", true);
  }
  const save = manager.getByRole("button", { name: "Save binding" });
  await save.click();
  await expect(manager.getByRole("alert")).toContainText("demo");
  await expect(manager.getByRole("status")).toHaveCount(0);
  expect(writes).toEqual([`${agentPath}/demo/binding`]);

  await bind.click();
  await expect(picker).toHaveValue("demo");
  items.push({ ...instances[3], access_scope: "direct" });
  await save.click();
  await expect(manager.getByRole("status")).toContainText("Updated binding for demo.");
  await expect(manager.locator(".agent-connector-list")).toContainText("demo");
  await bind.click();
  await expect(manager).toContainText("No new connectors available");
  await expect(save).toHaveCount(0);
  expect(writes).toEqual(Array(2).fill(`${agentPath}/demo/binding`));
});
