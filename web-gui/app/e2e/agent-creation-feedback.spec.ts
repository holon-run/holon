import { expect, test, type Page } from "@playwright/test";
import { fetchJsonRoute, sessionFor } from "./test-session";

function bootstrap(status: "pending" | "succeeded" | "failed") {
  const step = { status, attempts: 1, updated_at: "2026-10-25T00:00:00Z", last_error: "SQL /home/private credential=secret" };
  return {
    status: status === "succeeded" ? "ready" : "degraded",
    template: step, runtime: step, workspace: step, model: step, initial_message: step,
  };
}

async function openCreate(page: Page, id: string) {
  await page.getByRole("button", { name: "Create agent from template", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "Create agent from template" });
  await dialog.getByRole("textbox", { name: "Agent ID" }).fill(id);
  await dialog.getByRole("combobox", { name: "Template" }).selectOption("test-template");
  return dialog;
}

test.beforeEach(async ({ page, context }, info) => {
  await context.addCookies([{
    name: "holon_e2e_session", value: sessionFor(info, "creation"),
    domain: "127.0.0.1", path: "/",
  }]);
  await page.route("**/api/templates/catalog", (route) => route.fulfill({ json: {
    catalog: [{ catalog_id: "test-template", template: "test-template", name: "Test template" }],
  } }));
});

for (const selection of ["acp", "native", "auto"] as const) {
  test(`creation submits only ${selection} settings after editing ACP`, async ({ page }) => {
    await page.route("**/api/control/runtime/config", (route) => route.fulfill({ json: {
      runtime_surface: selection === "auto" ? {} : {
        available_acp_harness_profiles: ["codex", "claude-code"],
        default_acp_harness_profile: selection === "acp" ? "codex" : undefined,
      },
    } }));
    const endpoint = "**/api/control/agents/driver-agent/create";
    await page.route(endpoint, (route) => route.fulfill({ status: 400, json: { error: "test" } }));
    await page.goto("/");
    const dialog = await openCreate(page, "driver-agent");
    const driver = dialog.getByRole("combobox", { name: "Execution driver" });
    await expect(driver).toHaveValue("auto");
    await driver.selectOption("acp");
    const model = dialog.getByRole("textbox", { name: /ACP model/ });
    if (selection === "auto") {
      // Older runtimes do not advertise a profile list.
      const profile = dialog.getByRole("textbox", { name: "Harness profile" });
      await expect(profile).toHaveAttribute("placeholder", "Enter a profile name");
      await profile.fill("codex");
    } else {
      const profile = dialog.getByRole("combobox", { name: "Harness profile" });
      await expect(profile.locator("option:checked")).toHaveText(
        selection === "acp" ? "Runtime default (codex)" : "No default set — select a profile",
      );
      await model.fill("previous-model");
      await profile.selectOption("claude-code");
      await expect(model).toHaveValue("");
    }
    await model.fill("  harness-model-x  ");
    if (selection !== "acp") {
      await driver.selectOption(selection);
      await expect(model).toHaveCount(0);
    }
    const post = page.waitForRequest(endpoint);
    await dialog.getByRole("button", { name: "Create", exact: true }).click();
    const body = (await post).postDataJSON();
    expect(body.template).toBe("test-template");
    if (selection === "acp") {
      expect(body.execution_driver).toEqual({ kind: "acp", harness_profile: "claude-code" });
      expect(body.acp_model).toBe("harness-model-x");
    } else {
      expect(body).not.toHaveProperty("acp_model");
      if (selection === "native") expect(body.execution_driver).toEqual({ kind: "native" });
      else expect(body).not.toHaveProperty("execution_driver");
    }
  });
}

for (const outcome of ["ready", "degraded", "lost-job"] as const) {
  test(`202 navigates before initialization; ${outcome} remains separate from creation`, async ({ page, request }, info) => {
    const session = sessionFor(info, "creation");
    const id = "new-feedback-agent";
    let posted = 0;
    let finished = false;
    const state = () => bootstrap(!finished ? "pending" : outcome === "degraded" ? "failed" : "succeeded");
    await page.route(`**/api/control/agents/${id}/detail`, async (route) => {
      await fetchJsonRoute(route, (json) => ({ ...json, bootstrap: state() }), "response");
    });
    await page.route("**/api/jobs/job-create", (route) => outcome === "lost-job" && finished
      ? route.fulfill({ status: 404, json: { error: "lost in-memory job" } })
      : route.fulfill({ json: { job: { id: "job-create", status: !finished ? "running" : outcome === "degraded" ? "failed" : "completed" } } }));
    await page.route(`**/api/control/agents/${id}/create`, async (route) => {
      posted += 1;
      await request.post(`/__e2e__/configure?session=${encodeURIComponent(session)}`, {
        data: { visibleAgentIds: ["bootstrap-agent", id] },
      });
      await route.fulfill({ status: 202, json: {
        identity: { agent_id: id, incarnation: 1, status: "active" },
        receipt: { receipt_id: "receipt-1", agent_id: id, stage: "provisioning", job_id: "job-create", bootstrap: state() },
      } });
    });
    await page.goto("/");
    const dialog = await openCreate(page, id);
    await dialog.getByRole("button", { name: "Create", exact: true }).click();
    await expect(dialog).not.toBeVisible();
    await expect(page).toHaveURL(new RegExp(`/agents/${id}/conversation\\?incarnation=1`));
    await expect(page.getByText("Initializing", { exact: true })).toBeVisible();
    expect(posted).toBe(1);
    finished = true;
    await expect(page.getByText(outcome === "degraded" ? "Initialization incomplete" : "Initialization complete", { exact: true })).toBeVisible();
    await expect(page.locator(".agent-creation-status")).not.toContainText("SQL");
    await expect(page.locator(".agent-creation-status")).not.toContainText("/home/private");
    if (outcome !== "degraded") {
      await request.post(`/__e2e__/conversation?session=${encodeURIComponent(session)}`, { data: {
        agentId: id,
        turns: [{
          turn_id: "budget-failed", key: { turn_index: 1, turn_id: "budget-failed" }, revision: 1,
          presentation_class: "operator", inputs: [{ message_id: "initial-message", preview: "Initialize" }],
          execution: { kind: "terminal", outcome: "baseline_over_budget" },
          result: { kind: "none", reason: { kind: "reducer_only", reason: "failed" } },
          settled: true, attention: null, detail_coverage: { kind: "complete" }, brief_ids: [],
        }],
      } });
      await expect(page.getByText(/Run failed: the prompt baseline/)).toBeVisible();
      await expect(page.getByText("Initialization complete", { exact: true })).toBeVisible();
    }
    expect(posted).toBe(1);
    if (outcome === "ready") {
      expect((await request.post(`/__e2e__/configure?session=${encodeURIComponent(session)}`, {
        data: { runtimeId: "replacement-runtime", visibilityScopeId: "replacement-scope" },
      })).ok()).toBe(true);
      // Runtime replacement is discovered through the roster, not the conversation stream.
      expect((await request.post(`/__e2e__/emit-agent?session=${encodeURIComponent(session)}`)).ok()).toBe(true);
      await expect(page.locator(".agent-creation-status")).not.toBeVisible();
    }
  });
}

test("composer follows new agent state without reopening the conversation", async ({ page, request }, info) => {
  const session = sessionFor(info, "creation");
  const id = "composer-feedback-agent";
  let initializing = true;
  let lifecycle: "stopped" | "sleeping" = "stopped";
  let reads = 0;
  let starts = 0;
  await page.route(`**/api/control/agents/${id}/create`, async (route) => {
    await request.post(`/__e2e__/configure?session=${encodeURIComponent(session)}`, {
      data: { visibleAgentIds: ["bootstrap-agent", id] },
    });
    await route.fulfill({ status: 202, json: {
      identity: { agent_id: id, incarnation: 1, status: "active" },
      receipt: { receipt_id: "receipt-composer", agent_id: id, stage: "provisioning",
        job_id: "job-composer", bootstrap: bootstrap("pending") },
    } });
  });
  await page.route("**/api/jobs/job-composer", (route) => route.fulfill({
    json: { job: { id: "job-composer", status: initializing ? "running" : "completed" } },
  }));
  await page.route(`**/api/control/agents/${id}/detail`, async (route) => {
    await fetchJsonRoute(route, (json) => ({ ...json, bootstrap: bootstrap(initializing ? "pending" : "succeeded") }), "response");
  });
  await page.route(`**/api/agents/${id}/state`, async (route) => {
    const fulfilled = await fetchJsonRoute(route, (state) => {
      state.agent.agent.status = lifecycle === "stopped" ? "stopped" : "asleep";
      state.agent.lifecycle = lifecycle === "stopped"
        ? { accepts_external_messages: false, operator_hint: "agent is administratively stopped; start before new prompts or wakes" }
        : { accepts_external_messages: true };
      return state;
    }, "response");
    if (fulfilled) reads++;
  });
  await page.route(`**/api/control/agents/${id}/control`, async (route) => {
    expect(route.request().postDataJSON()).toEqual({ action: "start" });
    starts++;
    lifecycle = "sleeping";
    await route.fulfill({ json: {} });
  });
  const sent: unknown[] = [];
  await page.route(`**/api/control/agents/${id}/prompt`, async (route) => {
    sent.push(route.request().postDataJSON());
    await route.fulfill({ json: { message_id: "follow-up" } });
  });
  await page.goto("/");
  const dialog = await openCreate(page, id);
  await dialog.getByRole("button", { name: "Create", exact: true }).click();
  await expect(page).toHaveURL(new RegExp(`/agents/${id}/conversation\\?incarnation=1`));
  await expect(page.getByText("Initializing", { exact: true })).toBeVisible();
  await expect.poll(() => reads).toBeGreaterThan(1);
  const notice = page.locator(".composer-input-notice");
  const textarea = page.locator(".composer textarea");
  const send = page.locator(".composer .send-button");
  await textarea.fill("Follow-up draft");
  await expect(notice.getByRole("status")).toHaveText("This agent cannot receive messages right now.");
  await expect(notice.getByRole("button", { name: "Start", exact: true })).toHaveCount(0);
  await expect(send).toBeDisabled();

  lifecycle = "sleeping";
  initializing = false;
  await page.evaluate(() => window.dispatchEvent(new Event("focus")));
  await expect(page.getByText("Initialization complete", { exact: true })).toBeVisible();
  await expect(send).toBeEnabled();
  await expect(notice).toHaveCount(0);

  lifecycle = "stopped";
  await page.evaluate(() => window.dispatchEvent(new Event("focus")));
  await expect(notice.getByRole("status")).toHaveText("This agent is stopped. Start it to send messages.");
  await expect(send).toBeDisabled();
  await expect(textarea).toHaveValue("Follow-up draft");
  expect(sent).toEqual([]);

  await notice.getByRole("button", { name: "Start", exact: true }).click();
  await expect(notice).toHaveCount(0);
  expect(starts).toBe(1);
  await expect(send).toBeEnabled();
  await send.click();
  await expect.poll(() => sent).toEqual([expect.objectContaining({ text: "Follow-up draft", expected_incarnation: 1 })]);
});

test("200 bootstrapped navigates immediately with initialization complete", async ({ page, request }, info) => {
  const session = sessionFor(info, "creation");
  const id = "bootstrapped-feedback-agent";
  let posted = 0;
  await page.route(`**/api/control/agents/${id}/create`, async (route) => {
    posted += 1;
    await request.post(`/__e2e__/configure?session=${encodeURIComponent(session)}`, {
      data: { visibleAgentIds: ["bootstrap-agent", id] },
    });
    await route.fulfill({ status: 200, json: {
      identity: { agent_id: id, incarnation: 1, status: "active" },
      receipt: { receipt_id: "receipt-bootstrapped", agent_id: id, stage: "bootstrapped", bootstrap: bootstrap("succeeded") },
    } });
  });
  await page.goto("/");
  const dialog = await openCreate(page, id);
  await dialog.getByRole("button", { name: "Create", exact: true }).click();
  await expect(dialog).not.toBeVisible();
  await expect(page).toHaveURL(new RegExp(`/agents/${id}/conversation\\?incarnation=1`));
  await expect(page.getByText("Initialization complete", { exact: true })).toBeVisible();
  expect(posted).toBe(1);
});

test("409 is an operation error with an explicit verified existing-agent entry", async ({ page }) => {
  let posted = 0;
  await page.route("**/api/control/agents/bootstrap-agent/create", (route) => {
    posted += 1;
    return route.fulfill({ status: 409, json: { code: "already_exists", error: "SQL /home/private credential=secret" } });
  });
  await page.goto("/");
  const dialog = await openCreate(page, "bootstrap-agent");
  await dialog.getByRole("button", { name: "Create", exact: true }).click();
  await expect(dialog.getByRole("alert")).toContainText("ID or display name is already in use");
  await expect(dialog.getByRole("alert")).toContainText("HTTP 409");
  await expect(dialog).not.toContainText("/home/private");
  await expect(dialog.getByRole("textbox", { name: "Agent ID" })).toHaveValue("bootstrap-agent");
  await expect(dialog.getByRole("combobox", { name: "Template" })).toHaveValue("test-template");
  await expect(dialog.getByRole("button", { name: "Open existing agent" })).not.toBeVisible();
  await dialog.getByRole("button", { name: "Check existing agent" }).click();
  await dialog.getByRole("button", { name: "Open existing agent" }).click();
  await expect(page).toHaveURL(/\/agents\/bootstrap-agent\/conversation\?incarnation=1/);
  expect(posted).toBe(1);
});

test("scope replacement dismisses an old verified existing-identity entry", async ({ page, request }, info) => {
  await page.route("**/api/control/agents/bootstrap-agent/create", (route) => route.fulfill({
    status: 409, json: { code: "already_exists" },
  }));
  await page.goto("/");
  const dialog = await openCreate(page, "bootstrap-agent");
  await dialog.getByRole("button", { name: "Create", exact: true }).click();
  await dialog.getByRole("button", { name: "Check existing agent" }).click();
  await expect(dialog.getByRole("button", { name: "Open existing agent" })).toBeVisible();
  const session = sessionFor(info, "creation");
  await request.post(`/__e2e__/configure?session=${encodeURIComponent(session)}`, {
    data: { visibilityScopeId: "replacement-scope" },
  });
  // Exercise a roster refresh while the modal remains open; the overlay
  // intentionally prevents a pointer click on the dashboard underneath.
  await page.getByRole("button", { name: "Refresh", exact: true }).dispatchEvent("click");
  await expect(dialog).not.toBeVisible();
  await expect(page.getByRole("button", { name: "Open existing agent" })).not.toBeVisible();
  await openCreate(page, "bootstrap-agent");
  await expect(dialog.getByRole("button", { name: "Open existing agent" })).not.toBeVisible();
});

test("network uncertainty blocks duplicate POST and can open a verified committed identity", async ({ page }) => {
  let posted = 0;
  await page.route("**/api/control/agents/bootstrap-agent/create", (route) => {
    posted += 1;
    return route.abort("failed");
  });
  await page.goto("/");
  const dialog = await openCreate(page, "bootstrap-agent");
  await dialog.getByRole("button", { name: "Create", exact: true }).click();
  await expect(dialog.getByRole("alert")).toContainText("Creation result is not confirmed");
  await expect(dialog.getByRole("button", { name: "Create", exact: true })).toBeDisabled();
  await expect(dialog.getByRole("textbox", { name: "Agent ID" })).toBeDisabled();
  await dialog.locator("form").evaluate((form: HTMLFormElement) => form.requestSubmit());
  expect(posted).toBe(1);
  await dialog.getByRole("button", { name: "Check existing agent" }).click();
  await dialog.getByRole("button", { name: "Open existing agent" }).click();
  await expect(page).toHaveURL(/\/agents\/bootstrap-agent\/conversation\?incarnation=1/);
  expect(posted).toBe(1);
});

test("500 retains form inputs and provides safe diagnostics guidance instead of a fixed create failure", async ({ page }) => {
  await page.route("**/api/control/agents/reused-agent/create", (route) => route.fulfill({
    status: 500, json: { error: "private history cleanup proof is missing /home/private SQL", code: "private_internal_code" },
  }));
  await page.goto("/");
  const dialog = await openCreate(page, "reused-agent");
  await dialog.getByRole("button", { name: "Create", exact: true }).click();
  await expect(dialog.getByRole("alert")).toContainText("deletion status");
  await expect(dialog.getByRole("alert")).toContainText("HTTP 500");
  await expect(dialog).not.toContainText("private_internal_code");
  await expect(dialog).not.toContainText("/home/private");
  await expect(dialog.getByRole("textbox", { name: "Agent ID" })).toHaveValue("reused-agent");
  await expect(dialog.getByRole("combobox", { name: "Template" })).toHaveValue("test-template");
});

test("300 a settled successful turn retires the creation banner", async ({ page, request }, info) => {
  const session = sessionFor(info, "creation");
  const id = "successful-turn-agent";
  let finished = false;
  const state = () => bootstrap(!finished ? "pending" : "succeeded");
  await page.route(`**/api/control/agents/${id}/detail`, async (route) => {
    await fetchJsonRoute(route, (json) => ({ ...json, bootstrap: state() }), "response");
  });
  await page.route("**/api/jobs/job-create", (route) => route.fulfill({ json: {
    job: { id: "job-create", status: !finished ? "running" : "completed" },
  } }));
  await page.route(`**/api/control/agents/${id}/create`, async (route) => {
    await request.post(`/__e2e__/configure?session=${encodeURIComponent(session)}`, {
      data: { visibleAgentIds: ["bootstrap-agent", id] },
    });
    await route.fulfill({ status: 202, json: {
      identity: { agent_id: id, incarnation: 1, status: "active" },
      receipt: { receipt_id: "receipt-success", agent_id: id, stage: "provisioning", job_id: "job-create", bootstrap: state() },
    } });
  });
  await page.goto("/");
  const dialog = await openCreate(page, id);
  await dialog.getByRole("button", { name: "Create", exact: true }).click();
  await expect(dialog).not.toBeVisible();
  await expect(page.getByText("Initializing", { exact: true })).toBeVisible();
  finished = true;
  await expect(page.getByText("Initialization complete", { exact: true })).toBeVisible();
  await request.post(`/__e2e__/conversation?session=${encodeURIComponent(session)}`, { data: {
    agentId: id,
    turns: [{
      turn_id: "first-response", key: { turn_index: 1, turn_id: "first-response" }, revision: 1,
      presentation_class: "operator", inputs: [{ message_id: "initial-message", preview: "Initialize" }],
      execution: { kind: "terminal", outcome: "completed" },
      result: { kind: "available" },
      settled: true, attention: null, detail_coverage: { kind: "complete" }, brief_ids: ["brief-1"],
    }],
  } });
  await expect(page.locator(".agent-creation-status")).not.toBeVisible();
});
