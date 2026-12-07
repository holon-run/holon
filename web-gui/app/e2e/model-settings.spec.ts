import { expect, test, type Locator, type Page } from "@playwright/test";
import { sessionFor } from "./test-session";

const primary = "openai@default/shared-model";
const alternative = "dashscope@coding/shared-model";
const provider = (id: string, configured: boolean) => ({ id, transport: "openai_responses", base_url: "https://example.test/v1", api_key_supported: true, oauth_supported: false, credential_source: "credential_profile", credential_kind: "api_key", credential_profile: `${id}:default`, credential_configured: configured, configured_in_config: configured });
const providers = [provider("openai", true), provider("dashscope-coding-plan", true), provider("deepseek", false), ...Array.from({ length: 40 }, (_, i) => provider(`custom-${i}`, false))];
const models = [
  { model: "openai/shared-model", provider: "openai", provider_family: "openai", route_provider: "openai", endpoint: "default", display_name: "Shared Model", available: true, resolved_capabilities: { endpoint: { accepted_parameters: [{ name: "service_tier", allowed_values: ["default", "fast"] }] } }, policy: { reasoning_effort_options: ["low", "medium", "high", "xhigh", "max"], capabilities: { image_input: true, image_generation: true } } },
  { model: "dashscope/shared-model", provider: "dashscope", provider_family: "dashscope", route_provider: "dashscope-coding-plan", endpoint: "coding", display_name: "Shared Model", available: true },
  { model: "deepseek/hidden-model", provider: "deepseek", endpoint: "default", display_name: "Unavailable Model", available: false, unavailable_reason: "Missing credentials" },
];
async function setup(page: Page, routeDefaultTier?: string, rejection?: string) {
  let selection = primary;
  let source = "runtime_default";
  let tier: string | undefined;
  let effort: string | undefined;
  const posts: unknown[] = [];
  const updates: { key: string; value?: unknown }[] = [];
  const modelState = () => ({ active_model: primary, effective_model: selection, runtime_default_model: primary, source, override_service_tier: tier, effective_service_tier: selection === primary ? tier ?? routeDefaultTier : undefined, override_reasoning_effort: effort });
  await page.route("**/api/models", (route) => route.fulfill({ json: { available_models: models.slice(0, 2), model_availability: models } }));
  await page.route("**/api/control/runtime/config", async (route) => {
    const batch: { key: string; value?: unknown }[] = route.request().method() === "PATCH" ? route.request().postDataJSON().updates : [];
    updates.push(...batch);
    const surface = { model_default: primary, model_fallbacks: [], providers, web_search_providers: [] };
    await route.fulfill({
      json: rejection
        ? { ok: true, changed: false, results: batch.map((entry) => ({ key: entry.key, effect: "rejected", reason: rejection })), runtime_surface: surface }
        : { ok: true, changed: true, runtime_surface: surface },
    });
  });
  await page.route("**/api/agents/snapshot", async (route) => {
    const response = await route.fetch(); const roster = await response.json();
    for (const entry of roster.agents) { entry.agent.model = modelState(); entry.agent.current_run_id = "active-run"; }
    await route.fulfill({ json: roster });
  });
  await page.route("**/api/agents/bootstrap-agent/projection-snapshot", async (route) => {
    const response = await route.fetch(); const snapshot = await response.json();
    if (snapshot.projection) { snapshot.projection.agent.model = modelState(); snapshot.projection.agent.current_run_id = "active-run"; }
    await route.fulfill({ json: snapshot, status: response.status() });
  });
  await page.route("**/api/agents/bootstrap-agent/state", async (route) => {
    const response = await route.fetch();
    const state = await response.json();
    state.agent.model = modelState();
    state.session.current_run_id = "active-run";
    await route.fulfill({ json: state });
  });
  await page.route("**/api/control/agents/bootstrap-agent/model", async (route) => {
    const body = route.request().postDataJSON(); posts.push(body); selection = body.model; source = "agent_override"; tier = body.service_tier; effort = body.reasoning_effort;
    await route.fulfill({ json: { model: modelState() } });
  });
  await page.route("**/api/control/agents/bootstrap-agent/model/clear", async (route) => {
    selection = primary; source = "runtime_default"; tier = undefined; effort = undefined;
    await route.fulfill({ json: { model: modelState() } });
  });
  return { posts, updates };
}
test.beforeEach(async ({ context }, info) => {
  await context.addCookies([{ name: "holon_e2e_session", value: sessionFor(info, "models"), domain: "127.0.0.1", path: "/" }]);
});

test("provider directory searches aliases, edits one service and preserves drafts", async ({ page }) => {
  await setup(page);
  await page.setViewportSize({ width: 1440, height: 1000 });
  await page.goto("/settings");
  await page.locator("#settings-tab-providers").click();
  const directory = page.locator(".provider-directory");
  await expect(directory.locator("[data-provider]")).toHaveCount(2);
  await page.screenshot({ path: "/tmp/holon-model-settings.png" });
  await expect(page.locator(".model-services-card .settings-provider-editor")).toHaveCount(0);
  await page.getByRole("button", { name: "Connect a service", exact: true }).click();
  const catalog = page.getByRole("dialog", { name: "Connect a service" });
  await expect(catalog).toBeVisible();
  await expect(catalog.locator("[data-provider]")).toHaveCount(43);
  const catalogSearch = catalog.getByRole("textbox", { name: "Search service name or alias…" });
  await expect(catalogSearch).toBeFocused();
  await catalogSearch.fill("百炼");
  await expect(catalog.locator("[data-provider]")).toHaveCount(1);
  await catalog.locator("[data-provider]").click();
  await expect(catalog).toBeHidden();
  await expect(page.locator(".model-services-card .settings-provider-editor")).toHaveCount(1);
  const key = page.locator(".model-services-card .settings-provider-editor").getByLabel("API Key", { exact: true });
  await key.fill("test-draft-only");
  await page.getByRole("button", { name: "Back to services" }).click();
  const dashscopeRow = directory.locator('[data-provider="dashscope-coding-plan"]');
  await dashscopeRow.click();
  await expect(key).toHaveValue("test-draft-only");
  await page.getByRole("button", { name: "Back to services" }).click();
  await expect(dashscopeRow).toBeFocused();
  await page.screenshot({ path: "/tmp/holon-model-services.png", fullPage: true });
});

test("model search keeps routes distinct, persists favorites and next-run selection", async ({ page }) => {
  const { posts } = await setup(page);
  await page.goto("/agents/bootstrap-agent/conversation");
  await page.locator(".model-button").click();
  const dialog = page.getByRole("dialog", { name: "Switch agent model" });
  await expect(dialog.getByRole("textbox", { name: "Search models or services…" })).toBeFocused();
  await expect(dialog.getByText("Unavailable Model", { exact: true })).toHaveCount(0);
  await dialog.getByRole("textbox").fill("shared");
  await expect(dialog.locator("[data-model-choice]")).toHaveCount(2);
  const alternativeRow = dialog.locator(".model-browser-row").filter({ hasText: "Coding Plan" });
  await alternativeRow.getByRole("button", { name: /^Favorite / }).click();
  await alternativeRow.getByRole("button", { name: /^Details for / }).click();
  await expect(alternativeRow.locator("input[readonly]")).toHaveValue(alternative);
  await alternativeRow.locator("[data-model-choice]").click();
  await expect.poll(() => posts.length).toBe(1);
  expect(posts[0]).toMatchObject({ model: alternative });
  await page.reload();
  await page.locator(".model-button").click();
  await expect(dialog.locator(".model-next-selection")).toHaveAttribute("title", alternative);
  await expect(dialog.getByRole("button", { name: /^Unfavorite / })).toHaveCount(1);
  await page.screenshot({ path: "/tmp/holon-model-picker.png" });
  await page.keyboard.press("Escape");
  await expect(dialog).toBeHidden();
  await expect(page.locator(".model-button")).toBeFocused();
  await page.locator(".model-button").click();
  await dialog.getByRole("button", { name: /Runtime default/ }).click();
  await page.locator(".model-button").click();
  await expect(dialog.getByRole("button", { name: /Runtime default/ })).toBeDisabled();
});

test("model search keeps the icon gutter so the placeholder text stays clear", async ({ page }) => {
  await setup(page);
  await page.goto("/agents/bootstrap-agent/conversation");
  await page.locator(".model-button").click();
  const dialog = page.getByRole("dialog", { name: "Switch agent model" });
  await expect(dialog.getByRole("textbox", { name: "Search models or services…" })).toBeFocused();
  // Regression after the #4641 restyle: a later same-specificity rule collapsed
  // the search input's left padding onto the absolute-positioned search icon.
  const chatGutter = await measureSearchGutter(dialog);
  expect(chatGutter.iconRight).toBeLessThan(chatGutter.textLeft);
  await page.keyboard.press("Escape");
  await page.goto("/settings");
  await page.locator("#settings-tab-models").click();
  await page.locator(".model-select-trigger").first().click();
  await expect(page.locator(".model-select-panel").getByRole("textbox", { name: "Search models or services…" })).toBeVisible();
  const settingsGutter = await measureSearchGutter(page.locator(".model-select-panel").filter({ visible: true }));
  expect(settingsGutter.iconRight).toBeLessThan(settingsGutter.textLeft);
});

async function measureSearchGutter(scope: Locator) {
  return await scope.evaluate((root) => {
    const input = root.querySelector<HTMLInputElement>(".model-browser-search-field input");
    const icon = root.querySelector<SVGSVGElement>(".model-browser-search-icon");
    if (!input || !icon) throw new Error("model search field not found");
    const inputRect = input.getBoundingClientRect();
    const iconRect = icon.getBoundingClientRect();
    const style = getComputedStyle(input);
    return { iconRight: iconRect.right - inputRect.left, textLeft: parseFloat(style.borderLeftWidth) + parseFloat(style.paddingLeft) };
  });
}

test("model management opens Model Providers regardless of the remembered settings tab", async ({ page }) => {
  await setup(page);
  await page.addInitScript(() => localStorage.setItem("holon.webGui.settingsTab.v1", "advanced"));
  await page.goto("/agents/bootstrap-agent/conversation");
  await page.locator(".model-button").click();
  const manage = page.locator(".model-browser-more");
  await expect(manage).toHaveAttribute("href", "/settings?tab=providers");
  await manage.click();
  await expect(page.locator("#settings-tab-providers")).toHaveAttribute("aria-selected", "true");
  await expect(page.locator(".provider-directory")).toBeVisible();
});

test("global defaults and image settings share search with capability filtering", async ({ page }) => {
  const { updates } = await setup(page);
  await page.goto("/settings");
  await page.locator("#settings-tab-models").click();
  await page.locator(".model-select-trigger").first().click();
  const panel = page.locator(".model-select-panel");
  await panel.getByRole("textbox", { name: "Search models or services…" }).fill("百炼");
  await panel.locator("[data-model-choice]").click();
  await page.locator(".settings-model-defaults").getByRole("button", { name: "Save", exact: true }).click();
  await expect.poll(() => updates.find((update) => update.key === "model.default")?.value).toBe(alternative);
  await page.getByRole("tab", { name: "Image", exact: true }).click();
  await page.locator(".model-select-trigger").filter({ visible: true }).first().click();
  await expect(page.locator(".model-select-panel").filter({ visible: true }).locator("[data-model-choice]")).toHaveCount(1);
  await page.setViewportSize({ width: 390, height: 844 });
  await expect(page.locator(".model-select-panel").filter({ visible: true }).getByRole("textbox", { name: "Search models or services…" })).toBeVisible();
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)).toBe(true);
  await page.screenshot({ path: "/tmp/holon-model-settings-mobile.png", fullPage: true });
});

test("favorites synchronize between tabs and remain shortcuts rather than availability filters", async ({ page, context }) => {
  await setup(page);
  await page.goto("/agents/bootstrap-agent/conversation");
  await page.locator(".model-button").click();
  const second = await context.newPage();
  await setup(second);
  await second.goto("/agents/bootstrap-agent/conversation");
  await second.locator(".model-button").click();
  const firstPicker = page.locator(".model-menu");
  const secondPicker = second.locator(".model-menu");
  await firstPicker.getByRole("textbox", { name: "Search models or services…" }).fill("百炼");
  await firstPicker.getByRole("button", { name: /^Favorite / }).click();
  await expect(secondPicker.getByRole("button", { name: /^Unfavorite / })).toHaveCount(1);
  await secondPicker.getByRole("textbox", { name: "Search models or services…" }).fill("OpenAI");
  await expect(secondPicker.locator("[data-model-choice]")).toHaveCount(1);
  await second.close();
});

test("failed model changes keep selection and do not enter recent history", async ({ page }) => {
  await setup(page);
  await page.route("**/api/control/agents/bootstrap-agent/model", (route) => route.fulfill({ status: 400, json: { error: "Model route rejected" } }));
  await page.goto("/agents/bootstrap-agent/conversation");
  await page.locator(".model-button").click();
  const picker = page.locator(".model-menu");
  await picker.getByRole("textbox", { name: "Search models or services…" }).fill("百炼");
  await picker.locator("[data-model-choice]").click();
  await expect(picker.locator("[data-model-choice]")).toBeEnabled();
  expect(await page.evaluate(() => Object.entries(localStorage).some(([key, value]) => key.startsWith("holon.webGui.modelPreferences.") && JSON.parse(value).recent.length > 0))).toBe(false);
  await picker.getByRole("textbox", { name: "Search models or services…" }).fill("OpenAI");
  await expect(picker.locator("[data-model-choice]")).toHaveAttribute("aria-pressed", "true");
});

for (const kind of ["bearer_token", "api_key"] as const) {
  test(`${kind} provider accepts, replaces and removes a stored key without changing credential kind`, async ({ page }, info) => {
    await setup(page);
    const id = kind === "bearer_token" ? "vercel-ai-gateway" : "deepseek";
    const profile = `${id}:default`;
    let current = { ...provider(id, false), transport: "anthropic_messages", credential_kind: kind,
      credential_source: "env", credential_env: "TEST_PROVIDER_KEY", credential_profile: "" };
    let stored: { profile: string; kind: string; configured: boolean } | undefined;
    let rejectKey = true;
    const mutations: { method: string; body?: any }[] = [];
    const patches: { key: string; value?: unknown }[][] = [];
    await page.route("**/api/control/runtime/config", async (route) => {
      if (route.request().method() === "PATCH") {
        const updates = route.request().postDataJSON().updates;
        patches.push(updates);
        for (const [configKey, field] of [["base_url", "base_url"], ["auth.source", "credential_source"], ["auth.kind", "credential_kind"], ["auth.env", "credential_env"], ["auth.profile", "credential_profile"]]) {
          const update = updates.find((item: any) => item.key === `providers.${id}.${configKey}`);
          if (update) current = { ...current, [field]: update.value };
        }
      }
      await route.fulfill({ json: { ok: true, changed: true, runtime_surface: { model_default: primary, model_fallbacks: [],
        providers: [{ ...current, credential_configured: Boolean(stored) }], web_search_providers: [] } } });
    });
    await page.route("**/api/control/runtime/credentials", (route) => route.fulfill({ json: { profiles: stored ? [stored] : [] } }));
    await page.route("**/api/control/runtime/credentials/*", async (route) => {
      expect(decodeURIComponent(new URL(route.request().url()).pathname.split("/").at(-1)!)).toBe(profile);
      const method = route.request().method();
      mutations.push({ method, ...(method === "PUT" ? { body: route.request().postDataJSON() } : {}) });
      if (method === "PUT" && rejectKey) {
        await route.fulfill({ status: 400, json: { error: "Test credential store failure" } }); return;
      }
      stored = method === "DELETE" ? undefined : { profile, kind, configured: true };
      await route.fulfill({ json: { profile: stored ?? { profile, kind, configured: false }, reload_generation: 0 } });
    });
    await page.goto("/settings");
    await page.locator("#settings-tab-providers").click();
    await page.getByRole("button", { name: "Connect a service", exact: true }).click();
    await page.getByRole("dialog", { name: "Connect a service" }).locator(`[data-provider="${id}"]`).click();
    const editor = page.locator(".model-services-card .settings-provider-editor");
    const key = editor.getByLabel("API Key", { exact: true });
    const save = editor.getByRole("button", { name: `Save ${id}`, exact: true });
    await expect(key).toBeVisible();
    await expect(key).toHaveAttribute("type", "password");
    await expect(editor).not.toContainText("This provider uses");
    await page.screenshot({ path: info.outputPath("provider-key-input.png") });
    // Editing another setting with no new key must keep environment authentication.
    await save.click();
    await expect.poll(() => patches.length).toBe(1);
    expect(patches[0]).toContainEqual({ key: `providers.${id}.auth.source`, value: "env" });
    expect(patches[0]).toContainEqual({ key: `providers.${id}.auth.env`, value: "TEST_PROVIDER_KEY" });
    expect(mutations).toHaveLength(0);
    await key.fill("test-key-not-a-secret");
    await save.click();
    await expect(editor).toContainText("Failed to save API key.");
    expect(patches).toHaveLength(1);
    await expect(key).toHaveValue("test-key-not-a-secret");
    rejectKey = false;
    await save.click();
    await expect.poll(() => patches.length).toBe(2);
    expect(mutations.at(-1)).toEqual({ method: "PUT", body: { kind, material: "test-key-not-a-secret" } });
    for (const [field, value] of [["source", "credential_profile"], ["kind", kind], ["env", ""], ["profile", profile]]) {
      expect(patches[1]).toContainEqual({ key: `providers.${id}.auth.${field}`, value });
    }
    expect(JSON.stringify(patches)).not.toContain("test-key-not-a-secret");
    await expect(key).toHaveValue("");
    await expect(editor.getByRole("button", { name: "Remove Key", exact: true })).toBeVisible();
    await page.reload();
    await page.locator(`[data-provider="${id}"]`).click();
    await expect(key).toHaveValue("");
    await key.fill("replacement-test-key");
    await save.click();
    await expect.poll(() => patches.length).toBe(3);
    expect(mutations.at(-1)).toEqual({ method: "PUT", body: { kind, material: "replacement-test-key" } });
    await editor.getByRole("button", { name: "Remove Key", exact: true }).click();
    await expect.poll(() => mutations.at(-1)?.method).toBe("DELETE");
    await expect(editor.getByRole("button", { name: "Remove Key", exact: true })).toHaveCount(0);
  });
}


test("fast stays on the selected route and reasoning changes preserve it", async ({ page }) => {
  const { posts } = await setup(page);
  await page.goto("/agents/bootstrap-agent/conversation");
  const speed = page.getByRole("button", { name: /^Speed:/ });
  const chooseSpeed = async (label: string) => {
    await speed.click();
    await page.getByRole("dialog", { name: "Speed", exact: true }).getByRole("button", { name: label, exact: true }).click();
  };
  await expect(speed).toHaveAccessibleName("Speed: Auto");
  await chooseSpeed("Fast");
  await expect(speed).toHaveAccessibleName("Speed: Fast");
  expect(posts.at(-1)).toMatchObject({ model: primary, service_tier: "fast" });
  await page.locator(".thinking-button").click();
  await page.getByRole("button", { name: "High", exact: true }).click();
  await expect.poll(() => posts.at(-1)).toMatchObject({ model: primary, reasoning_effort: "high", service_tier: "fast" });
  await page.reload();
  await expect(speed).toHaveAccessibleName("Speed: Fast");
  await chooseSpeed("Standard");
  await expect(speed).toHaveAccessibleName("Speed: Standard");
  expect(posts.at(-1)).toMatchObject({ model: primary, service_tier: "default", reasoning_effort: "high" });
  await chooseSpeed("Fast");
  await expect(speed).toHaveAccessibleName("Speed: Fast");
  await page.locator(".model-button").click();
  await page.locator(".model-browser-row").filter({ hasText: "Coding Plan" }).locator("[data-model-choice]").click();
  await expect(speed).toHaveCount(0);
  expect(posts.at(-1)).toMatchObject({ model: alternative });
  expect(posts.at(-1)).not.toHaveProperty("service_tier");
  await page.locator(".model-button").click();
  await page.locator(".model-browser-row").filter({ hasText: "OpenAI" }).locator("[data-model-choice]").click();
  await expect(speed).toHaveAccessibleName("Speed: Auto");
  expect(posts.at(-1)).not.toHaveProperty("service_tier");
});


test("thinking level options stay distinct when a model offers xhigh and max", async ({ page }) => {
  const { posts } = await setup(page);
  await page.goto("/agents/bootstrap-agent/conversation");
  await page.locator(".thinking-button").click();
  const thinkingDialog = page.getByRole("dialog", { name: "Thinking level", exact: true });
  await expect(thinkingDialog).toBeVisible();
  for (const label of ["Auto", "Low", "Medium", "High", "Extra High", "Max"]) {
    await expect(thinkingDialog.getByRole("button", { name: label, exact: true })).toHaveCount(1);
  }
  await thinkingDialog.getByRole("button", { name: "Max", exact: true }).click();
  await expect.poll(() => posts.at(-1)).toMatchObject({ model: primary, reasoning_effort: "max" });
});


test("speed shares thinking popover interactions and Auto clears only the speed override", async ({ page }, info) => {
  const { posts } = await setup(page, "fast");
  await page.setViewportSize({ width: 1440, height: 1000 });
  await page.goto("/agents/bootstrap-agent/conversation");
  const speed = page.getByRole("button", { name: /^Speed:/ });
  const thinking = page.locator(".thinking-button");
  const dialog = page.getByRole("dialog", { name: "Speed", exact: true });
  await expect(speed).toHaveAccessibleName("Speed: Auto");
  await speed.click();
  const auto = dialog.getByRole("button", { name: "Auto", exact: true });
  await expect(auto).toHaveAttribute("aria-pressed", "true");
  await expect(auto).toBeFocused();
  await expect(dialog).toContainText("Auto follows the default for this model route.");
  await page.keyboard.press("Escape");
  await expect(dialog).toBeHidden();
  await expect(speed).toBeFocused();
  await speed.click();
  await page.locator(".message-list").click({ position: { x: 10, y: 10 } });
  await expect(dialog).toBeHidden();
  expect(posts).toHaveLength(0);
  await speed.click();
  await thinking.click();
  await expect(dialog).toBeHidden();
  const thinkingDialog = page.getByRole("dialog", { name: "Thinking level", exact: true });
  await expect(thinkingDialog).toBeVisible();
  await thinkingDialog.getByRole("button", { name: "High", exact: true }).click();
  await speed.click();
  await dialog.getByRole("button", { name: "Standard", exact: true }).click();
  await expect(speed).toHaveAccessibleName("Speed: Standard");
  await speed.click();
  await auto.click();
  await expect(speed).toHaveAccessibleName("Speed: Auto");
  expect(posts.at(-1)).toMatchObject({ model: primary, reasoning_effort: "high" });
  expect(posts.at(-1)).not.toHaveProperty("service_tier");
  await speed.click();
  await dialog.getByRole("button", { name: "Fast", exact: true }).click();
  await expect(speed).toHaveAccessibleName("Speed: Fast");
  await page.screenshot({ path: info.outputPath("speed-desktop.png") });
  await speed.click();
  await page.screenshot({ path: info.outputPath("speed-popover-desktop.png") });
  await page.setViewportSize({ width: 390, height: 844 });
  await expect.poll(() => page.locator(".sidebar").evaluate((element) => element.getBoundingClientRect().right)).toBeLessThanOrEqual(0);
  await expect(dialog).toBeVisible();
  await dialog.getByRole("button", { name: "Fast", exact: true }).click({ trial: true });
  const box = await dialog.boundingBox();
  expect(box!.x).toBeGreaterThanOrEqual(0);
  expect(box!.x + box!.width).toBeLessThanOrEqual(390);
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)).toBe(true);
  await page.screenshot({ path: info.outputPath("speed-popover-mobile.png") });
  await page.keyboard.press("Escape");
  await page.screenshot({ path: info.outputPath("speed-mobile.png") });
  await speed.click();
  await page.locator(".model-button").click();
  await expect(dialog).toBeHidden();
  await expect(page.getByRole("dialog", { name: "Switch agent model" })).toBeVisible();
  await page.evaluate(() => localStorage.setItem("holon.webGui.languageMode.v1", "zh-CN"));
  await page.reload();
  await page.getByRole("button", { name: "速度：Fast", exact: true }).click();
  const chineseDialog = page.getByRole("dialog", { name: "速度", exact: true });
  await expect(chineseDialog.getByRole("button", { name: "自动", exact: true })).toBeVisible();
  await expect(chineseDialog).toContainText("自动跟随此模型路由的默认速度");
  await page.screenshot({ path: info.outputPath("speed-popover-mobile-zh.png") });
});

test("failed speed changes retain the previous selection", async ({ page }) => {
  await setup(page);
  await page.route("**/api/control/agents/bootstrap-agent/model", (route) => route.fulfill({ status: 400, json: { error: "Speed rejected" } }));
  await page.goto("/agents/bootstrap-agent/conversation");
  const speed = page.getByRole("button", { name: /^Speed:/ });
  await speed.click();
  await page.getByRole("dialog", { name: "Speed", exact: true }).getByRole("button", { name: "Fast", exact: true }).click();
  await expect(speed).toBeEnabled();
  await expect(speed).toHaveAccessibleName("Speed: Auto");
  await speed.click();
  await expect(page.getByRole("dialog", { name: "Speed", exact: true }).getByRole("button", { name: "Auto", exact: true })).toHaveAttribute("aria-pressed", "true");
});

test("provider discovery kind, path and decoder persist from the settings editor", async ({ page }) => {
  const { updates } = await setup(page);
  await page.setViewportSize({ width: 1440, height: 1000 });
  await page.goto("/settings");
  await page.locator("#settings-tab-providers").click();
  await page.locator('.provider-directory [data-provider="openai"]').click();
  const editor = page.locator(".model-services-card .settings-provider-editor");
  await editor.locator("summary", { hasText: "Advanced" }).first().click();
  await editor.getByLabel("Model discovery").selectOption("openai_models");
  await editor.getByLabel("Discovery path").fill("/v1/models");
  await editor.getByLabel("Decoder").selectOption("magpie");
  await editor.getByRole("button", { name: "Save openai", exact: true }).click();
  await expect.poll(() => updates.length).toBeGreaterThan(0);
  expect(updates).toContainEqual({ key: "providers.openai.discovery.kind", value: "openai_models" });
  expect(updates).toContainEqual({ key: "providers.openai.discovery.path", value: "/v1/models" });
  expect(updates).toContainEqual({ key: "providers.openai.discovery.decoder", value: "magpie" });
});

test("add provider declares a custom provider in one batch", async ({ page }) => {
  const { updates } = await setup(page);
  await page.setViewportSize({ width: 1440, height: 1000 });
  await page.goto("/settings");
  await page.locator("#settings-tab-providers").click();
  await page.getByRole("button", { name: "Connect a service", exact: true }).click();
  const catalog = page.getByRole("dialog", { name: "Connect a service" });
  await catalog.getByRole("button", { name: "Custom provider", exact: true }).click();
  const form = page.locator(".provider-catalog-modal .settings-provider-editor");
  await form.getByLabel("Provider id", { exact: true }).fill("self-hosted-gw");
  await form.getByRole("combobox", { name: "Transport" }).selectOption("openai_chat_completions");
  await form.getByLabel("Base URL", { exact: true }).fill("https://gw.example/v1");
  await form.getByRole("combobox", { name: "Model discovery" }).selectOption("openai_models");
  await form.getByLabel("Discovery path", { exact: true }).fill("/v1/models");
  await form.getByRole("button", { name: "Create provider", exact: true }).click();
  await expect.poll(() => updates.length).toBeGreaterThan(0);
  // Transport declares the provider, so the batch carries it with base_url and
  // an explicit none/none auth when no key was entered.
  expect(updates).toEqual([
    { key: "providers.self-hosted-gw.transport", value: "openai_chat_completions" },
    { key: "providers.self-hosted-gw.base_url", value: "https://gw.example/v1" },
    { key: "providers.self-hosted-gw.auth.source", value: "none" },
    { key: "providers.self-hosted-gw.auth.kind", value: "none" },
    { key: "providers.self-hosted-gw.discovery.kind", value: "openai_models" },
    { key: "providers.self-hosted-gw.discovery.path", value: "/v1/models" },
  ]);
  await expect(page.locator(".model-services-card .settings-save-message")).toContainText("self-hosted-gw");
  await page.screenshot({ path: "/tmp/holon-model-add-provider.png", fullPage: true });
});

test("add provider blocks invalid input before writing config", async ({ page }) => {
  const { updates } = await setup(page);
  await page.setViewportSize({ width: 1440, height: 1000 });
  await page.goto("/settings");
  await page.locator("#settings-tab-providers").click();
  await page.getByRole("button", { name: "Connect a service", exact: true }).click();
  await page.getByRole("dialog", { name: "Connect a service" }).getByRole("button", { name: "Custom provider", exact: true }).click();
  const form = page.locator(".provider-catalog-modal .settings-provider-editor");
  await form.getByLabel("Provider id", { exact: true }).fill("Bad Id");
  await form.getByLabel("Base URL", { exact: true }).fill("not-a-url");
  await form.getByRole("button", { name: "Create provider", exact: true }).click();
  await expect(form.locator(".settings-save-message")).toContainText("lowercase letters");
  expect(updates).toHaveLength(0);

  await form.getByLabel("Provider id", { exact: true }).fill("good-id");
  await form.getByRole("button", { name: "Create provider", exact: true }).click();
  await expect(form.locator(".settings-save-message")).toContainText("absolute http or https URL");
  expect(updates).toHaveLength(0);

  await form.getByLabel("Base URL", { exact: true }).fill("https://gw.example/v1");
  await form.getByRole("combobox", { name: "Model discovery" }).selectOption("disabled");
  await expect(form.getByLabel("Discovery path", { exact: true })).toBeDisabled();
  expect(updates).toHaveLength(0);
});

test("add provider surfaces a rejected batch and keeps the directory unchanged", async ({ page }) => {
  const rejection = "provider orphan was created by this update batch but requires providers.orphan.base_url";
  await setup(page, undefined, rejection);
  await page.setViewportSize({ width: 1440, height: 1000 });
  await page.goto("/settings");
  await page.locator("#settings-tab-providers").click();
  const directory = page.locator(".provider-directory");
  await expect(directory.locator("[data-provider]")).toHaveCount(2);
  await page.getByRole("button", { name: "Connect a service", exact: true }).click();
  const catalog = page.getByRole("dialog", { name: "Connect a service" });
  await expect(catalog.locator("[data-provider]")).toHaveCount(43);
  await catalog.getByRole("button", { name: "Custom provider", exact: true }).click();
  const form = page.locator(".provider-catalog-modal .settings-provider-editor");
  await form.getByLabel("Provider id", { exact: true }).fill("orphan");
  await form.getByLabel("Base URL", { exact: true }).fill("https://gw.example/v1");
  await form.getByRole("button", { name: "Create provider", exact: true }).click();
  await expect(form.locator(".settings-save-message")).toContainText("requires providers.orphan.base_url");
  await expect(directory.locator("[data-provider]")).toHaveCount(2);
  await expect(form).toHaveCount(1);
});

test("connect a service dialog groups categories, folds brand variants, and toggles hide configured", async ({ page }) => {
  const richProviders = [
    provider("openai", true),
    provider("anthropic", true),
    provider("openai-codex", false),
    provider("github-copilot", false),
    provider("github-copilot-chat-completions", false),
    provider("deepseek", false),
    provider("dashscope", false),
    provider("dashscope-coding-plan", true),
    provider("dashscope-token-plan", false),
    provider("volcengine", false),
    provider("volcengine-coding", false),
    provider("openrouter", false),
    { ...provider("ollama", false), credential_kind: "none", credential_source: "none" },
  ];
  await setup(page);
  await page.route("**/api/control/runtime/config", async (route) => {
    await route.fulfill({
      json: {
        ok: true,
        changed: false,
        runtime_surface: {
          model_default: primary,
          model_fallbacks: [],
          providers: richProviders,
          web_search_providers: [],
        },
      },
    });
  });
  await page.setViewportSize({ width: 1440, height: 1000 });
  await page.goto("/settings");
  await page.locator("#settings-tab-providers").click();
  await expect(page.locator(".provider-directory [data-provider]")).toHaveCount(3);
  await page.getByRole("button", { name: "Connect a service", exact: true }).click();
  const catalog = page.getByRole("dialog", { name: "Connect a service" });
  await expect(catalog.getByRole("heading", { name: "Subscriptions" })).toBeVisible();
  await expect(catalog.getByRole("heading", { name: "Model vendors" })).toBeVisible();
  await expect(catalog.getByRole("heading", { name: "Gateways & relays" })).toBeVisible();
  await expect(catalog.getByRole("heading", { name: "Local & self-hosted" })).toBeVisible();
  // DashScope variants fold into one multi-variant card with individual variant chips.
  await expect(catalog.locator('[data-provider="dashscope-coding-plan"]')).toHaveClass(/is-connected/);
  await expect(catalog.locator('[data-provider="dashscope-token-plan"]')).toBeVisible();
  await page.screenshot({ path: "/tmp/holon-provider-catalog-rich.png" });

  // Hide configured removes already-connected providers and chips.
  await catalog.getByRole("button", { name: "Hide configured", exact: true }).click();
  await expect(catalog.locator('[data-provider="openai"]')).toHaveCount(0);
  await expect(catalog.locator('[data-provider="dashscope-coding-plan"]')).toHaveCount(0);
  await expect(catalog.locator('[data-provider="dashscope-token-plan"]')).toBeVisible();

  // Escape clears search first, then closes dialog.
  const search = catalog.getByRole("textbox", { name: "Search service name or alias…" });
  await search.fill("deepseek");
  await expect(catalog.locator('[data-provider="deepseek"]')).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(search).toHaveValue("");
  await expect(catalog).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(catalog).toBeHidden();
});
