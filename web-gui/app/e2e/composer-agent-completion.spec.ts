import { expect, test } from "@playwright/test";
import { fetchJsonRoute, sessionFor } from "./test-session";

test.use({ hasTouch: true });

test.beforeEach(async ({ page, context, request }, info) => {
  const session = sessionFor(info, "agent-completion");
  await context.addCookies([{
    name: "holon_e2e_session", value: session, domain: "127.0.0.1", path: "/",
  }]);
  const response = await request.post(`/__e2e__/configure?session=${encodeURIComponent(session)}`, {
    data: { visibleAgentIds: ["bootstrap-agent", "holon-web", "holon-dev"] },
  });
  expect(response.ok()).toBe(true);
  await page.route("**/api/agents/snapshot*", async (route) => {
    await fetchJsonRoute(route, (body) => {
      body.agents[1].agent.identity.name = "界面";
      return body;
    });
  });
  await page.goto("/agents/bootstrap-agent/conversation");
  await expect(page.locator(".composer textarea")).toBeEnabled();
});

test("completes at the caret and sends only plain text to the current agent", async ({ page }) => {
  const input = page.locator(".composer textarea");
  const prompts: { path: string; body: unknown }[] = [];
  await page.route("**/api/control/agents/*/prompt", async (route) => {
    prompts.push({ path: new URL(route.request().url()).pathname, body: route.request().postDataJSON() });
    await route.fulfill({ json: { message_id: "sent" } });
  });
  await input.fill("请和  核对");
  await input.evaluate((el: HTMLTextAreaElement) => el.setSelectionRange(3, 3));
  await input.pressSequentially("@HOL");
  const options = page.locator(".composer").getByRole("option");
  await expect(options).toHaveCount(2);
  const secondId = await options.nth(1).locator("strong").innerText();
  await input.press("ArrowDown");
  await expect(options.nth(1)).toHaveAttribute("aria-selected", "true");
  await input.press("Enter");
  await expect(input).toHaveValue(`请和 @agent:${secondId} 核对`);
  await page.keyboard.insertText("和 @界");
  await expect(options).toHaveCount(1);
  await options.getByText("holon-web").click();
  const text = `请和 @agent:${secondId} 和 @agent:holon-web 核对`;
  await expect(input).toHaveValue(text);
  await expect(input).toBeFocused();
  expect(prompts).toEqual([]);
  await page.reload();
  await expect(input).toHaveValue(text);
  await input.press("Enter");
  await expect(input).toHaveValue("");
  expect(prompts).toEqual([{
    path: "/api/control/agents/bootstrap-agent/prompt",
    body: expect.objectContaining({ text, attachments: [] }),
  }]);
});

test("dismissal, selection and IME leave the draft editable; tap accepts without sending", async ({ page }) => {
  const input = page.locator(".composer textarea");
  const menu = page.locator(".composer").getByRole("listbox");
  await page.locator(".composer-file-input").setInputFiles({
    name: "draft.txt", mimeType: "text/plain", buffer: Buffer.from("notes"),
  });
  await expect(page.locator(".composer-attachment")).toContainText("draft.txt");
  await input.fill("@");
  await expect(menu).toBeVisible();
  await input.press("Escape");
  await expect(menu).toBeHidden();
  await expect(input).toHaveValue("@");
  await input.pressSequentially("web");
  await input.press("Shift+ArrowLeft");
  await expect(menu).toBeHidden();
  await input.fill("@hol");
  await input.dispatchEvent("compositionstart");
  await expect(menu).toBeHidden();
  await input.dispatchEvent("keydown", { key: "Enter", isComposing: true });
  await input.dispatchEvent("compositionend");
  await expect(menu).toBeVisible();
  await input.press("Shift+Enter");
  await expect(input).toHaveValue("@hol\n");
  await input.pressSequentially("@web");
  await menu.getByRole("option").tap();
  await expect(input).toHaveValue("@hol\n@agent:holon-web ");
  await expect(page.locator(".composer-attachment")).toContainText("draft.txt");
  await page.keyboard.insertText("请和@dev");
  await input.press("Tab");
  await expect(input).toHaveValue("@hol\n@agent:holon-web 请和@agent:holon-dev ");
});

test("keeps punctuation and line breaks adjacent to the completed ID", async ({ page }) => {
  const input = page.locator(".composer textarea");
  for (const suffix of ["，请核对", "\n下一行"]) {
    await input.fill(suffix);
    await input.evaluate((el: HTMLTextAreaElement) => el.setSelectionRange(0, 0));
    await input.pressSequentially("@web");
    await input.press("Tab");
    await expect(input).toHaveValue(`@agent:holon-web${suffix}`);
  }
});
