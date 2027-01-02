import { expect, test } from "@playwright/test";
import type { ConversationActivity, ConversationTurnSummary } from "@holon/conversation-sdk";
import { sessionFor } from "./test-session";

const agentId = "bootstrap-agent";
const turn = (id: string, index: number, overrides: Partial<ConversationTurnSummary> = {}): ConversationTurnSummary => ({
  turn_id: id, key: { turn_id: id, turn_index: index }, revision: 1,
  presentation_class: "operator", inputs: [{ message_id: `input-${id}`, preview: `Message ${index}` }],
  execution: { kind: "active" }, result: { kind: "pending" }, settled: false,
  attention: null, detail_coverage: { kind: "complete" }, brief_ids: [], ...overrides,
});
const activity = (index: number, summary: string): ConversationActivity => ({
  kind: "assistant", id: `assistant:${index}`, key: { event_seq: index, activity_id: `assistant:${index}` },
  revision: 1, summary,
});

test("agent mentions switch conversations in place and preserve the sender's draft", async ({ page, context, request }, info) => {
  const session = sessionFor(info, "mentions");
  const control = (path: string) => `${path}?session=${encodeURIComponent(session)}`;
  await context.addCookies([{ name: "holon_e2e_session", value: session, domain: "127.0.0.1", path: "/" }]);
  const target = "holon-web";
  expect((await request.post(control("/__e2e__/configure"), { data: { visibleAgentIds: [agentId, target] } })).ok()).toBe(true);
  for (const [id, preview] of [[agentId, "请联系@agent:holon-web。"], [target, "Target conversation"]]) {
    expect((await request.post(control("/__e2e__/conversation"), { data: {
      agentId: id, turns: [turn(id, 1, { inputs: [{ message_id: `msg-${id}`, preview }] })],
    } })).ok()).toBe(true);
  }
  await page.goto(`/agents/${agentId}/conversation`);
  const draft = page.locator(".composer textarea");
  await draft.fill("unsent");
  const link = page.getByRole("link", { name: "@agent:holon-web" });
  await expect(link).toHaveAttribute("href", `/agents/${target}/conversation`);
  const navigations: string[] = [];
  page.on("request", (req) => { if (req.isNavigationRequest()) navigations.push(req.url()); });
  await link.click();
  await expect(page.getByText("Target conversation", { exact: true })).toBeVisible();
  await expect(draft).toHaveValue("");
  await page.goBack();
  await expect(link).toBeVisible();
  await expect(draft).toHaveValue("unsent");
  expect(navigations).toEqual([]);
});

for (const targetState of ["deleted", "replaced"] as const) {
  test(`retained parent task output does not open a ${targetState} target conversation`, async ({ page, context, request }, info) => {
    const session = sessionFor(info, "parent-task-result");
    const control = (path: string) => `${path}?session=${encodeURIComponent(session)}`;
    await context.addCookies([{ name: "holon_e2e_session", value: session, domain: "127.0.0.1", path: "/" }]);
    const taskId = "historical-delegation";
    const targetId = "e2e-agent";
    const originalIncarnation = 7;
    const targetHref = `/agents/${targetId}/conversation?incarnation=${originalIncarnation}&from=${agentId}`;
    const retainedOutput = "This output belongs to the original delegation.";
    const deliveryReceipt = "Agent reply received; see message original-reply.";
    const replacementText = "This message belongs to the replacement agent.";
    expect((await request.post(control("/__e2e__/conversation"), { data: { agentId, turns: [
      turn("delegation-result", 1, {
        presentation_class: "task",
        inputs: [{
          message_id: "task-delivered", preview: "", presentation_class: "task",
          task_result: { task_id: taskId, status: "completed", summary: "Delegated work", preview: "", response_message_id: "original-reply" },
        }],
        execution: { kind: "terminal", outcome: "completed" }, settled: true,
        result: { kind: "none", reason: { kind: "reducer_only", reason: "task_result_without_model_reentry" } },
      }),
    ] } })).ok()).toBe(true);
    expect((await request.post(control("/__e2e__/conversation"), { data: { agentId: targetId, turns: [
      turn("replacement-message", 1, { inputs: [{ message_id: "replacement-input", preview: replacementText }] }),
    ] } })).ok()).toBe(true);

    const taskPath = `/api/agents/${agentId}/tasks/${taskId}`;
    await page.route((url) => url.pathname === taskPath, (route) => route.fulfill({ json: {
      task_id: taskId, status: "completed", kind: "agent_message_wait",
      target: { kind: "agent_message_wait", agent_id: targetId, incarnation: originalIncarnation },
    } }));
    await page.route((url) => url.pathname === `${taskPath}/output`, (route) => route.fulfill({ json: {
      status: "completed",
      output: `${deliveryReceipt}\n`,
      task: { id: taskId, status: "completed", result_summary: deliveryReceipt, output_preview: retainedOutput },
    } }));
    await page.route(`**/api/control/agents/${targetId}/detail`, (route) => route.fulfill({ json: {
      identity: {
        agent_id: targetId,
        incarnation: targetState === "deleted" ? originalIncarnation : originalIncarnation + 1,
        status: targetState === "deleted" ? "deleted" : "active",
      },
    } }));
    const targetContentRequests: string[] = [];
    page.on("request", (outgoing) => {
      const path = new URL(outgoing.url()).pathname;
      if (path.startsWith(`/api/agents/${targetId}/`)
        && (path.includes("/conversation") || outgoing.method() === "POST")) {
        targetContentRequests.push(path);
      }
    });

    const parentUrl = `/agents/${agentId}/conversation`;
    const openResult = async () => {
      const turn = page.locator('[data-turn-id="delegation-result"]');
      await turn.getByRole("button", { name: "Execution details", exact: true }).click();
      await turn.getByRole("button", { name: "Open task result", exact: true }).click();
      const result = page.locator(".task-detail");
      await expect(result).toContainText(deliveryReceipt);
      await result.getByRole("tab", { name: "Output", exact: true }).click();
      await expect(result).toContainText(retainedOutput);
      await expect(result.getByRole("link", { name: "Open agent conversation" })).toHaveAttribute("href", targetHref);
    };
    await page.goto(parentUrl);
    await openResult();
    await page.locator(".task-detail").getByRole("link", { name: "Open agent conversation" }).click();
    await expect(page).toHaveURL(targetHref);
    await expect(page.getByRole("region", { name: "Agent conversation", exact: true }))
      .toContainText(targetState === "deleted"
        ? "This agent has been deleted. Its parent task result is still available."
        : "This link belongs to an earlier agent identity");
    await expect(page.locator(".message-list, .composer")).toHaveCount(0);
    await expect(page.getByText(replacementText, { exact: true })).toHaveCount(0);
    await page.goto(parentUrl);
    await openResult();
    expect(targetContentRequests).toEqual([]);
  });
}

test("live process folds only after a readable result; manual expansion and failure remain visible", async ({ page, context, request }, info) => {
  const session = sessionFor(info, "presentation");
  const control = (path: string) => `${path}?session=${encodeURIComponent(session)}`;
  await context.addCookies([{ name: "holon_e2e_session", value: session, domain: "127.0.0.1", path: "/" }]);
  const historical = turn("history", 1, {
    execution: { kind: "terminal", outcome: "completed" }, result: { kind: "available" }, settled: true, brief_ids: ["history-brief"],
  });
  let current = turn("current", 2);
  const update = async (activities = [activity(2, "Checking the conversation layout.")]) => {
    const response = await request.post(control("/__e2e__/conversation"), {
      data: { agentId, turns: [historical, current], activitiesByTurnId: { current: activities } },
    });
    expect(response.ok()).toBe(true);
  };
  const brief = (id: string, text: string) => ({
    id, agent_id: agentId, workspace_id: "holon", kind: "result", text,
    created_at: "2026-09-15T14:30:00Z", content_source: { kind: "inline" },
  });
  await request.post(control("/__e2e__/configure"), { data: { briefsById: {
    "history-brief": brief("history-brief", "Historical result."),
    "current-brief": brief("current-brief", "The layout is ready."),
  } } });
  await update();
  await page.goto(`/agents/${agentId}/conversation`);
  const history = page.locator('[data-turn-id="history"]');
  const live = page.locator('[data-turn-id="current"]');
  const disclosure = live.locator(".conversation-detail-toggle");
  await expect(live.getByText("Checking the conversation layout.")).toBeVisible();
  await expect(history.locator(".conversation-detail-toggle")).toHaveAttribute("aria-expanded", "false");
  await expect(page.locator(".side-panel")).not.toBeVisible();
  const requests = await request.get(control("/__e2e__/requests")).then((r) => r.json());
  expect(requests.requests.some((url: string) => url.includes("/turns/history/activities"))).toBe(false);

  // Execution can end before the result arrives.
  current = { ...current, revision: 2, execution: { kind: "terminal", outcome: "completed" } };
  await update();
  await expect(live.getByText("Execution ended, waiting for the result…")).toBeVisible();
  await expect(disclosure).toHaveAttribute("aria-expanded", "true");
  // A readable brief is sufficient to fold; transport settlement can arrive later.
  current = { ...current, revision: 3, result: { kind: "available" }, settled: false, brief_ids: ["current-brief"] };
  await update();
  await expect(live.getByText("The layout is ready.")).toBeVisible();
  await expect(disclosure).toHaveAttribute("aria-expanded", "false");
  await expect(live.getByText("Finishing result delivery…")).not.toBeVisible();

  // Historical expansion is explicit and remains stable on summary updates.
  await disclosure.click();
  current = { ...current, revision: 4 };
  await update();
  await expect(disclosure).toHaveAttribute("aria-expanded", "true");
  current = { ...current, revision: 5, execution: { kind: "terminal", outcome: "aborted" }, attention: { kind: "interrupted" } };
  await update();
  await expect(live.getByText("This turn was stopped")).toBeVisible();
  await disclosure.click();
  await expect(live.getByText("This turn was stopped")).toBeVisible();
  await expect(live.getByText("The layout is ready.")).toBeVisible();
});

test("live growth follows the bottom but preserves history reading, including on a narrow screen", async ({ page, context, request }, info) => {
  const session = sessionFor(info, "scroll");
  const control = (path: string) => `${path}?session=${encodeURIComponent(session)}`;
  await context.addCookies([{ name: "holon_e2e_session", value: session, domain: "127.0.0.1", path: "/" }]);
  const history = Array.from({ length: 12 }, (_, i) => turn(`history-${i}`, i + 1, {
    execution: { kind: "terminal", outcome: "completed" }, settled: true,
    result: { kind: "none", reason: { kind: "reducer_only", reason: "done" } },
  }));
  const current = turn("live", 13);
  const activities: ConversationActivity[] = [activity(100, "Reading the source.")];
  const update = () => request.post(control("/__e2e__/conversation"), { data: {
    agentId, turns: [...history, current], activitiesByTurnId: { live: activities },
  } });
  await update();
  await page.goto(`/agents/${agentId}/conversation`);
  await expect(page.getByText("Reading the source.")).toBeVisible();
  const list = page.locator(".message-list");
  const bottomGap = () => list.evaluate((el) => el.scrollHeight - el.scrollTop - el.clientHeight);
  activities.push(activity(101, "Checking changes.\n\n".repeat(12)));
  await update();
  await expect(page.getByText("Checking changes.", { exact: true }).first()).toBeVisible();
  await expect.poll(bottomGap).toBeLessThan(5);

  await list.hover();
  await page.mouse.wheel(0, -650);
  await expect(page.getByRole("button", { name: "Back to latest" })).toBeVisible();
  // Deliver more activity while the reader is in the history.
  await expect.poll(() => list.evaluate((el) => el.scrollTop)).toBeGreaterThan(0);
  const top = await list.evaluate((el) => el.scrollTop);
  activities.push(activity(102, "More live progress.\n\n".repeat(12)));
  await update();
  await expect(page.getByText("More live progress.", { exact: true }).first()).toBeAttached();
  await expect.poll(() => list.evaluate((el) => el.scrollTop)).toBeCloseTo(top, 0);
  await page.getByRole("button", { name: "Back to latest" }).click();
  await expect.poll(bottomGap).toBeLessThan(5);

  const process = page.locator('[data-turn-id="live"] .conversation-detail-toggle');
  await process.click();
  await expect(process).toHaveAttribute("aria-expanded", "false");
  const geometry = await process.evaluateHandle((button) => {
    const list = button.closest<HTMLElement>(".message-list")!;
    const collapse = button.closest("[data-turn-id]")!.querySelector(".conversation-detail-collapse")!;
    const clip = collapse.querySelector(".conversation-detail-clip")!;
    const sample = () => ({
      buttonY: button.getBoundingClientRect().top,
      listY: list.getBoundingClientRect().top,
      scrollTop: list.scrollTop,
      maxScrollTop: list.scrollHeight - list.clientHeight,
      clipHeight: clip.getBoundingClientRect().height,
    });
    type Sample = ReturnType<typeof sample>;
    async function settledFrames(expanded: boolean, frames: Sample[] = []) {
      let previous: Sample | undefined;
      let stableFrames = 0;
      while (stableFrames < 3) {
        // Sample after rendering so the app's ResizeObserver has had its
        // chance to restore the reading anchor before this frame is measured.
        const current = await new Promise<Sample>((resolve) => {
          requestAnimationFrame(() => {
            const channel = new MessageChannel();
            channel.port1.onmessage = () => {
              channel.port1.close();
              channel.port2.close();
              resolve(sample());
            };
            channel.port2.postMessage(null);
          });
        });
        frames.push(current);
        const changingLayout = collapse.getAnimations().some((animation) =>
          animation instanceof CSSTransition && animation.transitionProperty === "grid-template-rows");
        const atEndpoint = button.getAttribute("aria-expanded") === String(expanded)
          && (expanded ? current.clipHeight > 0 : current.clipHeight === 0)
          && !changingLayout;
        const unchanged = previous && Object.keys(current).every((key) =>
          current[key as keyof Sample] === previous![key as keyof Sample]);
        stableFrames = !atEndpoint ? 0 : unchanged ? stableFrames + 1 : 1;
        previous = current;
      }
      return frames;
    }
    let expansion: Promise<Sample[]>;
    return {
      async armExpansion() {
        const collapsed = await settledFrames(false);
        // Start at the actual click, before the app updates the disclosure.
        expansion = new Promise((resolve) => {
          button.addEventListener("click", () => resolve(settledFrames(true, [sample()])),
            { capture: true, once: true });
        });
        return collapsed;
      },
      expandedFrames: () => expansion,
    };
  });
  const collapsed = await geometry.evaluate((probe) => probe.armExpansion());
  await process.click();
  await expect(process).toHaveAttribute("aria-expanded", "true");
  const expanded = await geometry.evaluate((probe) => probe.expandedFrames());
  await geometry.dispose();
  await info.attach("disclosure-anchor-frames", {
    body: JSON.stringify({ collapsed, expanded }, null, 2),
    contentType: "application/json",
  });
  const triggerTop = collapsed.at(-1)!.buttonY;
  for (const [frame, { buttonY }] of expanded.entries()) {
    expect(buttonY, `disclosure anchor at expansion frame ${frame}`).toBeCloseTo(triggerTop, 0);
  }

  await page.setViewportSize({ width: 390, height: 844 });
  await expect(page.locator("form.composer")).toBeVisible();
  const overflow = await page.evaluate(() => document.documentElement.scrollWidth > window.innerWidth);
  expect(overflow).toBe(false);
  const input = page.locator(".composer textarea");
  expect((await input.boundingBox())!.width).toBeGreaterThan(200);
});

test("an invalidated active process refreshes before its brief and opens the existing tool renderer in one click", async ({ page, context, request }, info) => {
  const session = sessionFor(info, "details");
  const control = (path: string) => `${path}?session=${encodeURIComponent(session)}`;
  await context.addCookies([{ name: "holon_e2e_session", value: session, domain: "127.0.0.1", path: "/" }]);
  const current = turn("live-detail", 1);
  const tool: ConversationActivity = { kind: "tool", id: "tool:exec-live", key: { event_seq: 2, activity_id: "tool:exec-live" }, revision: 1, summary: "ExecCommand · success" };
  await request.post(control("/__e2e__/configure"), { data: { toolExecutionsById: {
    "exec-live": { id: "exec-live", agent_id: agentId, tool_name: "ExecCommand", status: "success",
      input: { cmd: "printf live-marker" }, output: { stdout: "live-marker", exit_status: 0 }, summary: "command completed" },
  } } });
  const update = (activities: ConversationActivity[]) => request.post(control("/__e2e__/conversation"), { data: {
    agentId, turns: [current], activitiesByTurnId: { "live-detail": activities }, invalidateOnly: true,
  } });
  await update([activity(1, "Starting the live check.")]);
  await page.goto(`/agents/${agentId}/conversation`);
  await expect(page.getByText("Starting the live check.")).toBeVisible();
  await update([activity(1, "Starting the live check."), activity(3, ""), tool]);
  const toolRow = page.locator('[data-activity-id="tool:exec-live"] button');
  await expect(toolRow).toContainText("printf live-marker");
  await expect(toolRow).toContainText("ExecCommand · success");
  await expect(page.locator('[data-activity-id="assistant:3"]')).toHaveCount(0);
  await expect(page.getByText("Activity summary unavailable", { exact: true })).toHaveCount(0);
  await expect(page.locator('[data-turn-id="live-detail"] .conversation-brief')).toHaveCount(0);
  await toolRow.click();
  await expect(page.locator(".side-panel")).toBeVisible();
  await expect(page.locator(".side-panel").getByText("printf live-marker", { exact: true })).toBeVisible();
  await expect(page.locator(".side-panel").getByText("live-marker", { exact: true })).toBeVisible();
  const toolRequests = async () => (await request.get(control("/__e2e__/requests")).then((r) => r.json())).requests
    .filter((url: string) => url.includes("/tool-executions/exec-live"));
  // The row hydrates once; explicitly opening its inspector revalidates once.
  await expect.poll(toolRequests).toHaveLength(2);
  // The same canonical record changes while mounted; both preview and open inspector refresh.
  await request.post(control("/__e2e__/configure"), { data: { toolExecutionsById: {
    "exec-live": { id: "exec-live", agent_id: agentId, tool_name: "ExecCommand", status: "error",
      input: { cmd: "printf live-marker" }, output: { stderr: "updated failure", exit_status: 1 }, duration_ms: 1250 },
  } } });
  await update([activity(1, "Starting the live check."), { ...activity(3, "Tool output received."), revision: 2 },
    { ...tool, revision: 2, summary: "ExecCommand · error" }]);
  await expect(page.locator('[data-activity-id="assistant:3"]')).toContainText("Tool output received.");
  await expect(toolRow).toContainText("ExecCommand · error · 1.3s");
  await expect(page.locator(".side-panel").getByText("updated failure", { exact: true })).toBeVisible();
  expect(await toolRequests()).toHaveLength(3);
  await page.getByRole("button", { name: "Close side panel", exact: true }).click();
  await page.getByText("Starting the live check.", { exact: true }).click();
  await expect(page.locator(".side-panel").getByText("Starting the live check.", { exact: true }).first()).toBeVisible();
});

test("advisory decisions emphasize the question and recommendation instead of tool JSON", async ({ page, context, request }, info) => {
  const session = sessionFor(info, "advisory-decision");
  const control = (path: string) => `${path}?session=${encodeURIComponent(session)}`;
  await context.addCookies([{ name: "holon_e2e_session", value: session, domain: "127.0.0.1", path: "/" }]);
  const tools: ConversationActivity[] = ["choice", "abstain"].map((id, index) => ({
    kind: "tool", id: `tool:decision-${id}`,
    key: { event_seq: index + 1, activity_id: `tool:decision-${id}` }, revision: 1,
    summary: "AdvisoryDecision · success",
  }));
  await request.post(control("/__e2e__/configure"), { data: { toolExecutionsById: {
    "decision-choice": {
      id: "decision-choice", tool_name: "AdvisoryDecision", status: "success",
      input: { question: "Which recovery path should run?", options: ["Retry probe", "Ask operator"] },
      output: { envelope: { result: { outcome: "select", choice: "Retry probe", confidence: 0.86,
        abstain: false, provider: "typesafe", model: "jev-latest", latency_ms: 142 } } },
    },
    "decision-abstain": {
      id: "decision-abstain", tool_name: "AdvisoryDecision", status: "success",
      input: { question: "Should the runtime continue automatically?", options: ["Continue", "Pause"] },
      output: { envelope: { result: { outcome: "abstain", choice: null, confidence: 0.31, abstain: true,
        reason: "low_confidence: provider confidence is below the threshold", provider: "typesafe", model: "jev-latest" } } },
    },
  } } });
  await request.post(control("/__e2e__/conversation"), { data: {
    agentId, turns: [turn("advisory-decision", 1)], activitiesByTurnId: { "advisory-decision": tools },
  } });

  await page.goto(`/agents/${agentId}/conversation`);
  const choice = page.locator('[data-activity-id="tool:decision-choice"]');
  await expect(choice.locator(".conversation-decision-content")).toHaveClass(/is-choice/);
  await expect(choice).toContainText("Advisory decision");
  await expect(choice).toContainText("Which recovery path should run?");
  await expect(choice).toContainText("Retry probe");
  await expect(choice).toContainText("86% confidence");
  await expect(choice).toContainText("typesafe · jev-latest · 142ms");
  await expect(choice).not.toContainText("AdvisoryDecision · success");

  const abstain = page.locator('[data-activity-id="tool:decision-abstain"]');
  await expect(abstain.locator(".conversation-decision-content")).toHaveClass(/is-abstain/);
  await expect(abstain).toContainText("Should the runtime continue automatically?");
  await expect(abstain).toContainText("provider confidence is below the threshold");
});

test("tool summaries load only for visible expanded rows and failed loads remain inspectable", async ({ page, context, request }, info) => {
  const session = sessionFor(info, "tool-preview");
  const control = (path: string) => `${path}?session=${encodeURIComponent(session)}`;
  await context.addCookies([{ name: "holon_e2e_session", value: session, domain: "127.0.0.1", path: "/" }]);
  const tools: ConversationActivity[] = Array.from({ length: 10 }, (_, i) => ({
    kind: "tool", id: `tool:preview-${i}`, key: { event_seq: i, activity_id: `tool:preview-${i}` },
    revision: 1, summary: "ExecCommand · success",
  }));
  await request.post(control("/__e2e__/configure"), { data: { toolExecutionsById: Object.fromEntries(tools.slice(0, 9).map((_, i) => [
    `preview-${i}`, { id: `preview-${i}`, tool_name: "ExecCommand", status: "success", input: { cmd: `echo ${i}` } },
  ])) } });
  await request.post(control("/__e2e__/conversation"), { data: {
    agentId, turns: [turn("history", 1, { execution: { kind: "terminal", outcome: "completed" }, settled: true,
      result: { kind: "none", reason: { kind: "reducer_only", reason: "done" } } })],
    activitiesByTurnId: { history: tools },
  } });
  const toolRequests = async () => (await request.get(control("/__e2e__/requests")).then((r) => r.json())).requests
    .filter((url: string) => url.includes("/tool-executions/"));
  await page.goto(`/agents/${agentId}/conversation`);
  const toggle = page.locator(".conversation-detail-toggle");
  await expect(toggle).toHaveAttribute("aria-expanded", "false");
  expect(await toolRequests()).toHaveLength(0);
  await toggle.click();
  await expect(page.getByText("echo 8", { exact: true })).toBeVisible();
  await expect.poll(async () => (await toolRequests()).length).toBe(8);
  await expect(page.locator('[data-activity-id="tool:preview-9"] button')).toBeEnabled();
  await page.getByRole("button", { name: "Show earlier activity" }).click();
  await expect(page.getByText("echo 0", { exact: true })).toBeVisible();
  expect(await toolRequests()).toHaveLength(10);
  await toggle.click();
  await expect(page.locator(".conversation-activity")).toHaveCount(0);
  await toggle.click();
  await expect(page.getByText("echo 8", { exact: true })).toBeVisible();
  expect(await toolRequests()).toHaveLength(10);
});

test("turn clock survives refresh, hides while waiting for a brief, and opens a flush-aligned process", async ({ page, context, request }, info) => {
  const session = sessionFor(info, "timing");
  const control = (path: string) => `${path}?session=${encodeURIComponent(session)}`;
  await context.addCookies([{ name: "holon_e2e_session", value: session, domain: "127.0.0.1", path: "/" }]);
  const start = Date.parse("2026-09-16T00:00:00Z");
  await page.clock.install({ time: new Date(start + 23000) });
  await page.clock.pauseAt(new Date(start + 24000));
  let current = turn("timed", 1, { started_at: new Date(start).toISOString() });
  const update = () => request.post(control("/__e2e__/conversation"), { data: {
    agentId, turns: [current], activitiesByTurnId: { timed: [activity(1, "Checking elapsed time.")] },
  } });
  await update();
  await page.goto(`/agents/${agentId}/conversation`);
  const card = page.locator('[data-turn-id="timed"]');
  const clock = card.locator(".conversation-turn-elapsed");
  const disclosure = card.locator(".conversation-detail-toggle");
  const turnStatus = card.locator(".conversation-turn-header-status");
  await expect(clock).toHaveText("0:24");
  await page.clock.runFor(2000);
  await expect(clock).toHaveText("0:26");
  await page.reload();
  await expect(clock).toHaveText("0:26");
  await expect(disclosure).toHaveAttribute("aria-expanded", "true");

  current = { ...current, revision: 2, execution: { kind: "terminal", outcome: "completed" },
    completed_at: new Date(start + 85000).toISOString(), duration_ms: 83000 };
  await update();
  await expect(turnStatus).toHaveText("Waiting for result");
  // Waiting for result hides the live clock entirely; nothing ticks while the brief is pending.
  await expect(clock).toHaveCount(0);
  await page.clock.runFor(10000);
  await expect(clock).toHaveCount(0);
  await expect(disclosure).toHaveAttribute("aria-expanded", "true");

  await request.post(control("/__e2e__/configure"), { data: { briefsById: {
    "timed-brief": { id: "timed-brief", agent_id: agentId, workspace_id: "holon", kind: "result",
      text: "Timing is ready.", created_at: new Date(start + 100000).toISOString(), content_source: { kind: "inline" } },
  } } });
  current = { ...current, revision: 3, result: { kind: "available" }, settled: true, brief_ids: ["timed-brief"] };
  await update();
  await expect(card.getByText("Timing is ready.")).toBeVisible();
  await expect(turnStatus).toHaveCount(0);
  // The clock returns with the frozen terminal duration, not the advanced wall clock.
  await expect(clock).toHaveText("1:23");
  await expect(disclosure).toHaveAttribute("aria-expanded", "false");
  await disclosure.click();
  await page.clock.runFor(250);
  await expect(card.getByText("Checking elapsed time.")).toBeVisible();
  const process = (await card.locator(".conversation-detail").boundingBox())!;
  const result = (await card.locator(".conversation-brief").boundingBox())!;
  expect(process.x).toBe(result.x);
  expect(process.width).toBe(result.width);
  current = { ...current, revision: 4 };
  await update();
  await expect(disclosure).toHaveAttribute("aria-expanded", "true");
  await page.reload();
  await expect(clock).toHaveText("1:23");
  await expect(disclosure).toHaveAttribute("aria-expanded", "false");
});

test("a delivered brief replaces only the duplicate final activity, including after reload", async ({ page, context, request }, info) => {
  const session = sessionFor(info, "dedup");
  const control = (path: string) => `${path}?session=${encodeURIComponent(session)}`;
  await context.addCookies([{ name: "holon_e2e_session", value: session, domain: "127.0.0.1", path: "/" }]);
  let current = turn("dedup", 1);
  const result = "The final answer is ready.";
  const progress = Array.from({ length: 8 }, (_, index) => activity(index, `Progress step ${index}.`));
  const update = () => request.post(control("/__e2e__/conversation"), { data: {
    agentId, turns: [current], activitiesByTurnId: { dedup: [...progress, activity(9, result)] },
  } });
  await update();
  await page.goto(`/agents/${agentId}/conversation`);
  const card = page.locator('[data-turn-id="dedup"]');
  const disclosure = card.locator(".conversation-detail-toggle");
  const turnStatus = card.locator(".conversation-turn-header-status");
  const finalActivity = card.locator('[data-activity-id="assistant:9"]');
  await expect(finalActivity).toContainText(result);
  current = { ...current, revision: 2, execution: { kind: "terminal", outcome: "completed" } };
  await update();
  await expect(turnStatus).toContainText("Waiting for result");
  await expect(finalActivity).toBeVisible();

  // Delay the actual brief response so result metadata alone cannot hide the output.
  let releaseBrief!: () => void;
  const briefReady = new Promise<void>((resolve) => { releaseBrief = resolve; });
  await page.route(/\/briefs(?:\/|:)/, async (route) => {
    await briefReady;
    await route.continue();
  });
  await request.post(control("/__e2e__/configure"), { data: { briefsById: {
    "dedup-brief": { id: "dedup-brief", agent_id: agentId, workspace_id: "holon", kind: "result",
      text: result, created_at: "2026-09-16T00:00:00Z", content_source: { kind: "inline" } },
  } } });
  current = { ...current, revision: 3, result: { kind: "available" }, settled: true, brief_ids: ["dedup-brief"] };
  await update();
  await expect(card.locator(".conversation-brief")).toBeVisible();
  await expect(finalActivity).toBeVisible();
  releaseBrief();
  await expect(card.locator(".conversation-brief")).toContainText(result);
  await expect(disclosure).toHaveAttribute("aria-expanded", "false");
  await disclosure.click();
  await expect(finalActivity).toHaveCount(0);
  await expect(card.getByText(result, { exact: true })).toHaveCount(1);
  // Deduplication precedes the recent-eight limit so no real progress is displaced.
  await expect(card.locator(".conversation-activity")).toHaveCount(8);
  await expect(card.getByText("Progress step 0.", { exact: true })).toBeVisible();
  await expect(card.getByRole("button", { name: "Show earlier activity" })).toHaveCount(0);
  await page.reload();
  await expect(card.locator(".conversation-brief")).toContainText(result);
  await disclosure.click();
  await expect(card.locator(".conversation-activity")).toHaveCount(8);
  await expect(finalActivity).toHaveCount(0);
  await expect(card.getByText(result, { exact: true })).toHaveCount(1);
});

test("queued task results are compact events above the latest turn while operator input stays below", async ({ page, context, request }, info) => {
  const session = sessionFor(info, "pending-events");
  const control = (path: string) => `${path}?session=${encodeURIComponent(session)}`;
  await context.addCookies([{ name: "holon_e2e_session", value: session, domain: "127.0.0.1", path: "/" }]);
  const pending = [
    { message_id: "a-new", revision: 1, state: "queued", presentation_class: "task", created_at: "2026-09-16T01:01:00Z", preview: "Second task finished" },
    { message_id: "z-old", revision: 1, state: "queued", presentation_class: "task", created_at: "2026-09-16T01:00:00Z", preview: "First task finished\n\n" + "Detailed command output\n".repeat(100) },
    { message_id: "operator", revision: 1, state: "queued", presentation_class: "operator", created_at: "2026-09-16T01:02:00Z", preview: "Please continue checking" },
  ];
  let current = turn("current", 1);
  const update = () => request.post(control("/__e2e__/conversation"), { data: {
    agentId, turns: [current], pending_inputs: pending, activitiesByTurnId: { current: [activity(1, "Working on the request.")] },
  } });
  await update();
  await page.goto(`/agents/${agentId}/conversation`);
  const events = page.locator(".conversation-pending-events");
  await expect(events.locator(".conversation-pending-count")).toHaveText("2");
  await expect(events).not.toHaveAttribute("open", "");
  await expect(page.locator(".conversation-pending-chip")).toHaveCount(1);
  await expect(page.locator(".conversation-pending-chip")).toContainText("Please continue checking");
  const card = page.locator('[data-turn-id="current"]');
  expect((await events.boundingBox())!.y).toBeLessThan((await card.boundingBox())!.y);
  expect((await page.locator(".conversation-pending-chip").boundingBox())!.y).toBeGreaterThan((await card.boundingBox())!.y);
  await events.locator(":scope > summary").click();
  const rows = events.locator(".conversation-pending-event");
  await expect(rows.first()).toContainText("First task finished");
  await expect(rows.last()).toContainText("Second task finished");
  await rows.first().locator("summary").click();
  await expect(rows.first().locator(".conversation-event-link")).toBeVisible();
  expect((await rows.first().locator(".conversation-event-link").boundingBox())!.height).toBeLessThanOrEqual(260);
  await page.setViewportSize({ width: 390, height: 844 });
  expect(await page.evaluate(() => document.documentElement.scrollWidth > window.innerWidth)).toBe(false);
  // Turn assignment atomically removes the pending presentation even if an older queue snapshot remains.
  current = { ...current, revision: 2, presentation_class: "task", inputs: pending.slice(0, 2).map(({ message_id, preview }) => ({ message_id, preview })) };
  await update();
  await expect(events).toHaveCount(0);
  await expect(page.locator(".conversation-pending-chip")).toHaveCount(1);
});

test("empty executed turns stay compact with accessible icon controls", async ({ page, context, request }, info) => {
  const session = sessionFor(info, "icon-header");
  await context.addCookies([{ name: "holon_e2e_session", value: session, domain: "127.0.0.1", path: "/" }]);
  await request.post(`/__e2e__/conversation?session=${encodeURIComponent(session)}`, { data: { agentId,
    turns: [1, 2].map((index) => turn(`receipt-${index}`, index, {
      presentation_class: "task",
      inputs: [{ message_id: `receipt-input-${index}`, preview: "Task trigger",
        task_result: { task_id: `task-${index}`, status: "completed", summary: "Background command",
          preview: "", response_message_id: null, runtime_only: false } }],
      execution: { kind: "terminal", outcome: "completed" },
      result: { kind: "none", reason: { kind: "reducer_only", reason: "done" } }, settled: true,
    })),
  } });
  await page.goto(`/agents/${agentId}/conversation`);
  const first = page.locator('[data-turn-id="receipt-1"]');
  const second = page.locator('[data-turn-id="receipt-2"]');
  for (const viewport of [{ width: 1280, height: 800 }, { width: 390, height: 800 }, { width: 844, height: 390 }]) {
    await page.setViewportSize(viewport);
    await expect(first).toHaveClass(/is-compact/);
    await expect.poll(async () => (await first.boundingBox())?.height ?? Infinity).toBeLessThanOrEqual(40);
    const a = await first.boundingBox();
    const b = await second.boundingBox();
    expect(a!.height).toBeLessThanOrEqual(40);
    expect(b!.y - a!.y - a!.height).toBeLessThanOrEqual(16);
    const header = first.locator(".conversation-turn-header");
    await expect(header).not.toContainText("Task result");
    await expect(header).not.toContainText("Execution details");
    await expect(header.getByRole("button", { name: "Task result: Open full event details" })).toHaveAttribute("title", "Task result");
    const toggle = header.locator(".conversation-detail-toggle");
    await expect(toggle).toHaveAccessibleName("Execution details");
    await expect(toggle).toHaveAttribute("aria-expanded", "false");
    const target = await toggle.boundingBox();
    expect(target!.width).toBeGreaterThanOrEqual(28);
    expect(target!.height).toBeGreaterThanOrEqual(28);
    await toggle.focus();
    await page.keyboard.press("Enter");
    await expect(first).not.toHaveClass(/is-compact/);
    await expect(toggle).toHaveAttribute("aria-expanded", "true");
    await expect(toggle).toHaveAccessibleName("Hide execution process");
    await toggle.click();
    await expect(first).toHaveClass(/is-compact/);
  }
});

test("truncated operator messages expand on demand without hovering or opening execution details", async ({ page, context, request }, info) => {
  const session = sessionFor(info, "long-input");
  await context.addCookies([{ name: "holon_e2e_session", value: session, domain: "127.0.0.1", path: "/" }]);
  const body = { type: "text", text: `${"长消息正文。".repeat(500)}\n\n**End of input**` };
  await request.post(`/__e2e__/conversation?session=${encodeURIComponent(session)}`, { data: { agentId,
    turns: [turn("long", 1, {
      inputs: [{ message_id: "long-input", preview: JSON.stringify(body).slice(0, 690) }],
      execution: { kind: "terminal", outcome: "completed" },
      result: { kind: "none", reason: { kind: "reducer_only", reason: "done" } }, settled: true,
    })],
  } });
  const requested: string[] = [];
  await page.route("**/api/agents/bootstrap-agent/messages:batchGet", async (route) => {
    requested.push(...route.request().postDataJSON().message_ids);
    await route.fulfill({ json: { messages: [{ id: "long-input", agent_id: agentId, body }], missing_message_ids: [] } });
  });
  await page.goto(`/agents/${agentId}/conversation`);
  const bubble = page.locator('[data-turn-id="long"] .conversation-input-line');
  const expand = bubble.getByRole("button", { name: "Show full message" });
  await expect(expand).toHaveAttribute("aria-expanded", "false");
  await expect(bubble.locator(".conversation-input-actions")).toHaveCSS("opacity", "1");
  expect(requested).toEqual([]);
  await expand.click();
  await expect(bubble.locator("strong")).toHaveText("End of input");
  await bubble.getByRole("button", { name: "Collapse message" }).click();
  await expect(bubble).not.toContainText("End of input");
  await expand.click();
  await expect(bubble).toContainText("End of input");
  expect(requested).toEqual(["long-input"]);
});

test("collapsed source inspection is independent from the compact execution disclosure", async ({ page, context, request }, info) => {
  const session = sessionFor(info, "compact-header");
  await context.addCookies([{ name: "holon_e2e_session", value: session, domain: "127.0.0.1", path: "/" }]);
  await request.post(`/__e2e__/conversation?session=${encodeURIComponent(session)}`, { data: { agentId,
    turns: ["system", "task"].map((source, index) => turn(source, index + 1, {
      presentation_class: source as "system" | "task",
      inputs: [{ message_id: `${source}-trigger`, preview: `Original ${source} trigger`,
        ...(source === "task" ? { task_result: { task_id: "inspectable-task", status: "completed" as const,
          summary: "Peer result", preview: "", response_message_id: null, runtime_only: false } } : {}) },
        { message_id: `${source}-steering`, preview: "Later steering", interjected: true }],
      execution: { kind: "terminal", outcome: "completed" },
      result: { kind: "none", reason: { kind: "reducer_only", reason: "done" } }, settled: true,
    })),
  } });
  const requested: string[] = [];
  await page.route("**/api/agents/bootstrap-agent/messages:batchGet", async (route) => {
    const id = route.request().postDataJSON().message_ids[0];
    requested.push(id);
    await route.fulfill({ json: { messages: [{ id, agent_id: agentId,
      body: { type: "text", text: `Full ${id} payload` } }], missing_message_ids: [] } });
  });
  await page.goto(`/agents/${agentId}/conversation`);
  for (const source of ["system", "task"]) {
    const card = page.locator(`[data-turn-id="${source}"]`);
    const toggle = card.locator(".conversation-turn-header .conversation-detail-toggle");
    await expect(toggle).toHaveAttribute("aria-expanded", "false");
    await expect(card.locator(".conversation-turn-header-status")).toHaveCount(0);
    await card.locator(".conversation-turn-source-button").click();
    await expect(page.locator(".side-panel .inspector-detail pre")).toContainText(`Full ${source}-trigger payload`);
    await expect(toggle).toHaveAttribute("aria-expanded", "false");
    await page.getByRole("button", { name: "Close side panel", exact: true }).click();
    await toggle.click();
    await expect(toggle).toHaveAttribute("aria-expanded", "true");
    await expect(card.getByRole("button", {
      name: source === "task" ? "Open full event details" : `Original ${source} trigger`, exact: source === "task",
    })).toBeVisible();
  }
  expect(requested).toEqual(["system-trigger", "task-trigger"]);
});

test("wake and task JSON open full canonical messages in the inspector", async ({ page, context, request }, info) => {
  const session = sessionFor(info, "event-inspector");
  await context.addCookies([{ name: "holon_e2e_session", value: session, domain: "127.0.0.1", path: "/" }]);
  const preview = JSON.stringify({ type: "text", text: 'wake hint: {"activationId":"truncated...' });
  await request.post(`/__e2e__/conversation?session=${encodeURIComponent(session)}`, { data: { agentId,
    turns: [turn("wake", 1, { presentation_class: "system", inputs: [{ message_id: "wake-message", preview }] }),
      turn("task", 2, { presentation_class: "task", inputs: [{ message_id: "task-message", preview: JSON.stringify({ type: "json", value: { summary: "Task completed", task_id: "t" } }) }] })],
    activitiesByTurnId: Object.fromEntries(["wake", "task"].map((id) => [id, [
      { kind: "operator", id: `operator:${id}-message`, key: { event_seq: 1, activity_id: `operator:${id}-message` }, revision: 1, summary: preview },
      activity(2, `${id} progress`),
    ]])),
  } });
  const requested: string[] = [];
  await page.route("**/api/agents/bootstrap-agent/messages:batchGet", async (route) => {
    const id = route.request().postDataJSON().message_ids[0]; requested.push(id);
    const body = { type: "json", value: { summary: id === "wake-message" ? "Pull request merged" : "Task completed", result: "Complete event tail: " + "long payload ".repeat(200) + "END OF MESSAGE" } };
    await route.fulfill({ json: { messages: [{ id, agent_id: agentId,
      body: { type: "text", text: "wake hint: truncated..." }, metadata: { wake_hint: { body } },
    }], missing_message_ids: [] } });
  });
  await page.goto(`/agents/${agentId}/conversation`);
  for (const id of ["wake", "task"]) {
    const block = page.locator(`[data-turn-id="${id}"]`);
    await expect(block.getByText(`${id} progress`, { exact: true })).toBeVisible();
    await expect(block.locator(".conversation-activity.is-operator")).toHaveCount(0);
  }
  // Machine inputs live inside the execution details; active turns render them expanded.
  const wakeEvent = page.locator('[data-turn-id="wake"] .conversation-event-link');
  await expect(wakeEvent).toContainText("Wake notification");
  await expect(wakeEvent).not.toContainText("activationId");
  expect(requested).toHaveLength(0);
  await wakeEvent.click();
  const panel = page.locator(".side-panel");
  await expect(panel).toBeVisible();
  await expect(panel.getByRole("heading", { name: "Pull request merged", exact: true })).toBeVisible();
  await expect(panel.locator(".inspector-detail pre")).toContainText("END OF MESSAGE");
  const taskEvent = page.locator('[data-turn-id="task"] .conversation-event-link');
  await taskEvent.click();
  await expect(panel.getByRole("heading", { name: "Task completed", exact: true })).toBeVisible();
  expect(requested).toEqual(["wake-message", "task-message"]);
  await page.screenshot({ path: "/tmp/holon-event-inspector.png" });
});

test("operator interjections survive admission, folding, refresh and interrupted turns in a system wake", async ({ page, context, request }, info) => {
  const session = sessionFor(info, "interjections");
  const control = (path: string) => `${path}?session=${encodeURIComponent(session)}`;
  await context.addCookies([{ name: "holon_e2e_session", value: session, domain: "127.0.0.1", path: "/" }]);
  const source = { message_id: "wake-input", preview: "Scheduled deployment check", presentation_class: "system" as const };
  const steer = (id: string, seq: number, preview: string) => ({ message_id: id, preview, presentation_class: "operator" as const,
    interjected: true, activity_key: { event_seq: seq, activity_id: `operator:${id}` } });
  const first = steer("steer-a", 2, "Do not restart the service");
  const second = steer("steer-b", 4, "Check the logs first");
  let current = turn("steered", 1, { presentation_class: "system", inputs: [source], started_at: "2026-09-16T00:00:00Z" });
  const progress = [activity(1, "Inspecting configuration."), activity(3, "Checking without a restart."), activity(5, "Reading service logs.")];
  const update = (pending_inputs: unknown[] = []) => request.post(control("/__e2e__/conversation"), { data: {
    agentId, turns: [current], pending_inputs, activitiesByTurnId: { steered: [...progress,
      { kind: "operator", id: "operator:steer-a", key: first.activity_key, revision: 1, summary: first.preview },
      { kind: "operator", id: "operator:steer-b", key: second.activity_key, revision: 1, summary: second.preview },
    ] },
  } });
  await request.post(control("/__e2e__/configure"), { data: { briefsById: { "steered-result": {
    id: "steered-result", agent_id: agentId, workspace_id: "holon", kind: "result", text: "Checked the logs; no restart performed.",
    created_at: "2026-09-16T00:02:00Z", content_source: { kind: "inline" },
  } } } });
  await update([{ ...first, revision: 1, state: "queued" }]);
  await page.goto(`/agents/${agentId}/conversation`);
  await expect(page.getByLabel("Pending inputs").getByText(first.preview, { exact: true })).toBeVisible();
  const live = page.locator('[data-turn-id="steered"]');
  current = { ...current, revision: 2, inputs: [source, first, second] };
  await update();
  await expect(page.locator(".conversation-pending-chip")).toHaveCount(0);
  await expect(page.getByText(first.preview, { exact: true })).toHaveCount(1);
  await expect(live.locator(".conversation-input-line")).toHaveCount(2);
  const order = () => live.locator(".conversation-activities > li").allTextContents();
  // The keyless originating input keeps its position after keyed entries.
  const expectedOrder = [progress[0].summary, first.preview, progress[1].summary, second.preview, progress[2].summary,
    `Scheduled deployment checkOpen full event details`];
  await expect.poll(order).toEqual(expectedOrder);
  await expect(live.locator(".conversation-detail-toggle")).toHaveCount(1);
  await page.reload();
  await expect.poll(order).toEqual(expectedOrder);
  current = { ...current, revision: 3, execution: { kind: "terminal", outcome: "completed" }, result: { kind: "available" },
    brief_ids: ["steered-result"], settled: true, completed_at: "2026-09-16T00:02:00Z", duration_ms: 120000 };
  await update();
  await expect(live.getByText("Checked the logs; no restart performed.")).toBeVisible();
  await expect(live.locator(".conversation-detail-toggle")).toHaveAttribute("aria-expanded", "false");
  await expect.poll(order).toEqual([first.preview, second.preview]);
  await page.reload();
  await expect.poll(order).toEqual([first.preview, second.preview]);
  await live.locator(".conversation-detail-toggle").click();
  await expect.poll(order).toEqual(expectedOrder);
  current = { ...current, revision: 4, execution: { kind: "terminal", outcome: "interrupted" }, attention: { kind: "interrupted" } };
  await update();
  await live.locator(".conversation-detail-toggle").click();
  await expect.poll(order).toEqual([first.preview, second.preview]);
  await expect(live.getByText("This turn was stopped")).toBeVisible();
  await page.screenshot({ path: "/tmp/holon-interjections-collapsed.png", fullPage: true });
  await live.locator(".conversation-detail-toggle").click();
  await page.screenshot({ path: "/tmp/holon-interjections-expanded.png", fullPage: true });
});

test("message senders survive history, pending input, live interjection and reload", async ({ page, context, request }, info) => {
  const session = sessionFor(info, "senders");
  const control = (path: string) => `${path}?session=${encodeURIComponent(session)}`;
  await context.addCookies([{ name: "holon_e2e_session", value: session, domain: "127.0.0.1", path: "/" }]);
  const initial = { message_id: "alice", preview: "Review the plan", presentation_class: "operator" as const, actor_display_name: "Alice" };
  let current = turn("senders", 1, { inputs: [initial, { message_id: "local", preview: "Local control message" }] });
  const pending = { message_id: "queued", preview: "Next task", presentation_class: "operator", actor_display_name: "Carol", revision: 1, state: "queued" };
  const update = () => request.post(control("/__e2e__/conversation"), { data: { agentId, turns: [current], pending_inputs: [pending] } });
  expect((await update()).ok()).toBe(true);
  await page.goto(`/agents/${agentId}/conversation`);
  const sender = (id: string) => page.locator(`[data-conversation-anchor="input:${id}"] .conversation-input-sender`);
  await expect(sender("alice")).toHaveText("Alice");
  await expect(sender("queued")).toHaveText("Carol");
  await expect(sender("local")).toHaveCount(0);
  current = { ...current, revision: 2, inputs: [...current.inputs, {
    message_id: "bob", preview: "Also check the tests", presentation_class: "operator", actor_display_name: "Bob", interjected: true,
    activity_key: { event_seq: 5, activity_id: "operator:bob" },
  }] };
  expect((await update()).ok()).toBe(true);
  await expect(sender("bob")).toHaveText("Bob");
  await page.locator(".conversation-detail-toggle").click();
  await expect(sender("bob")).toBeVisible();
  await page.reload();
  await expect(sender("alice")).toHaveText("Alice");
  await expect(sender("bob")).toHaveText("Bob");
  await expect(sender("queued")).toHaveText("Carol");
  await page.setViewportSize({ width: 390, height: 844 });
  expect(await page.evaluate(() => document.documentElement.scrollWidth > window.innerWidth)).toBe(false);
});

test("a byte-truncated operator input renders as readable text instead of internal JSON", async ({ page, context, request }, info) => {
  const session = sessionFor(info, "long-operator-input");
  const control = (path: string) => `${path}?session=${encodeURIComponent(session)}`;
  await context.addCookies([{ name: "holon_e2e_session", value: session, domain: "127.0.0.1", path: "/" }]);
  const fullText = "Investigation result\n\n" + "A complete explanation. ".repeat(300) + "END OF MESSAGE";
  const preview = JSON.stringify({ type: "text", text: fullText }).slice(0, 2048);
  expect((await request.post(control("/__e2e__/conversation"), { data: {
    agentId, turns: [turn("long-operator-input", 1, { inputs: [
      { message_id: "long-operator-message", preview, presentation_class: "operator" },
    ] })],
  } })).ok()).toBe(true);

  await page.goto(`/agents/${agentId}/conversation`);
  const input = page.locator('[data-conversation-anchor="input:long-operator-message"]');
  await expect(input).toContainText("Investigation result");
  await expect(input).toContainText("A complete explanation.");
  await expect(input).toContainText("…");
  await expect(input).not.toContainText('{"type":"text"');
});

test("operator input preserves line breaks without adding an extra blank line", async ({ page, context, request }, info) => {
  const session = sessionFor(info, "operator-input-line-breaks");
  const control = (path: string) => `${path}?session=${encodeURIComponent(session)}`;
  await context.addCookies([{ name: "holon_e2e_session", value: session, domain: "127.0.0.1", path: "/" }]);
  expect((await request.post(control("/__e2e__/conversation"), { data: {
    agentId, turns: [turn("operator-input-line-breaks", 1, { inputs: [
      { message_id: "operator-input-soft-break", preview: "First line\nSecond line", presentation_class: "operator" },
      { message_id: "operator-input-paragraph-break", preview: "First paragraph\n\nSecond paragraph", presentation_class: "operator" },
    ] })],
  } })).ok()).toBe(true);

  await page.goto(`/agents/${agentId}/conversation`);
  const softBreak = page.locator('[data-conversation-anchor="input:operator-input-soft-break"] .markdown-content p');
  await expect(softBreak).toHaveCount(1);
  const softBreakLayout = await softBreak.evaluate((paragraph) => ({
    height: paragraph.getBoundingClientRect().height,
    lineHeight: Number.parseFloat(getComputedStyle(paragraph).lineHeight),
  }));
  expect(softBreakLayout.height).toBeGreaterThan(softBreakLayout.lineHeight * 1.5);
  expect(softBreakLayout.height).toBeLessThan(softBreakLayout.lineHeight * 2.5);

  const paragraphBreak = page.locator('[data-conversation-anchor="input:operator-input-paragraph-break"] .markdown-content');
  await expect(paragraphBreak.locator("p")).toHaveCount(2);
  const paragraphBreakLayout = await paragraphBreak.locator("p").evaluateAll((paragraphs) => {
    const first = paragraphs[0].getBoundingClientRect();
    const second = paragraphs[1].getBoundingClientRect();
    return {
      gap: second.top - first.bottom,
      lineHeight: Number.parseFloat(getComputedStyle(paragraphs[0]).lineHeight),
    };
  });
  expect(paragraphBreakLayout.gap).toBeLessThan(paragraphBreakLayout.lineHeight);
});

test("unmatched historical input opens complete text and does not repeat represented input after completion or reload", async ({ page, context, request }, info) => {
  const session = sessionFor(info, "long-input");
  const control = (path: string) => `${path}?session=${encodeURIComponent(session)}`;
  await context.addCookies([{ name: "holon_e2e_session", value: session, domain: "127.0.0.1", path: "/" }]);
  const fullText = "Investigation result\n\n" + "A complete explanation. ".repeat(300) + "END OF MESSAGE";
  const preview = JSON.stringify({ type: "text", text: fullText }).slice(0, 120);
  let current = turn("long-input", 1, { presentation_class: "system", inputs: [
    { message_id: "initial", preview, presentation_class: "system" },
  ], inputs_truncated: true });
  const inputActivity = (id: string, seq: number): ConversationActivity => ({ kind: "operator", id: `operator:${id}`,
    key: { event_seq: seq, activity_id: `operator:${id}` }, revision: 1, summary: preview });
  const update = () => request.post(control("/__e2e__/conversation"), { data: {
    agentId, turns: [current], activitiesByTurnId: { "long-input": [inputActivity("initial", 1), inputActivity("overflow", 2), activity(3, "Checking the result.")] },
  } });
  const requested: string[] = [];
  await page.route("**/api/agents/bootstrap-agent/messages:batchGet", async (route) => {
    const id = route.request().postDataJSON().message_ids[0]; requested.push(id);
    await route.fulfill({ json: { messages: [{ id, agent_id: agentId, body: { type: "text", text: fullText },
      origin: { kind: "system", subsystem: "tasks" } }], missing_message_ids: [] } });
  });
  expect((await update()).ok()).toBe(true);
  await page.goto(`/agents/${agentId}/conversation`);
  const block = page.locator('[data-turn-id="long-input"]');
  const fallback = block.locator('[data-activity-id="operator:overflow"]');
  const verify = async () => {
    await expect(block.getByText("Checking the result.", { exact: true })).toBeVisible();
    await expect(block.locator('[data-activity-id="operator:initial"]')).toHaveCount(0);
    await expect(fallback).toContainText("Structured event");
    await expect(fallback.locator(".lucide-user")).toHaveCount(0);
    await expect(fallback).not.toContainText('"type":"text"');
  };
  await verify();
  await fallback.getByRole("button").click();
  const panel = page.locator(".side-panel");
  await expect(panel.getByRole("heading", { name: "Investigation result", exact: true })).toBeVisible();
  await expect(panel.locator(".inspector-detail pre")).toHaveText(fullText);
  await expect(panel.locator(".inspector-detail pre")).not.toContainText('"type":"text"');
  expect(requested).toEqual(["overflow"]);
  await page.getByRole("button", { name: "Close side panel", exact: true }).click();
  // Closing the inspector can restore focus to the activity and keep the process open.
  await block.locator(".conversation-detail-toggle").click();
  await expect(block.locator(".conversation-detail-toggle")).toHaveAttribute("aria-expanded", "false");
  current = { ...current, revision: 2, execution: { kind: "terminal", outcome: "completed" }, settled: true,
    result: { kind: "none", reason: { kind: "reducer_only", reason: "done" } } };
  expect((await update()).ok()).toBe(true);
  await expect(block.locator(".conversation-detail-toggle")).toHaveAttribute("aria-expanded", "false");
  await block.locator(".conversation-detail-toggle").click();
  await verify();
  await page.reload();
  await block.locator(".conversation-detail-toggle").click();
  await verify();
  await fallback.getByRole("button").click();
  await expect(panel.locator(".inspector-detail pre")).toHaveText(fullText);
  await page.screenshot({ path: info.outputPath("event-detail.png") });
});


test("completed turns without briefs stay quiet and keep their execution details accessible", async ({ page, context, request }, info) => {
  const session = sessionFor(info, "no-brief");
  const control = (path: string) => `${path}?session=${encodeURIComponent(session)}`;
  await context.addCookies([{ name: "holon_e2e_session", value: session, domain: "127.0.0.1", path: "/" }]);
  const turns = (["operator", "timer", "external"] as const).map((source, index) => turn(source, index + 1, {
    presentation_class: source,
    inputs: [{ message_id: `input-${source}`, preview: `Original ${source} input`, presentation_class: source }],
    execution: { kind: "terminal", outcome: "completed" }, settled: true,
    result: { kind: "none", reason: { kind: "aborted" } },
  }));
  expect((await request.post(control("/__e2e__/conversation"), { data: { agentId, turns } })).ok()).toBe(true);
  await page.goto(`/agents/${agentId}/conversation`);
  for (const viewport of [{ width: 1280, height: 900 }, { width: 390, height: 844 }]) {
    await page.setViewportSize(viewport);
    for (const source of ["operator", "timer", "external"]) {
      const card = page.locator(`[data-turn-id="${source}"]`);
      await expect(card).toBeVisible();
      await expect(card.locator(".conversation-turn-notice")).toHaveCount(0);
      await expect(card.locator(".conversation-brief")).toHaveCount(0);
      if (source === "operator") {
        await expect(card.getByText("Original operator input", { exact: true })).toBeVisible();
        await expect(card).not.toHaveClass(/is-compact/);
      } else {
        await expect(card).toHaveClass(/is-compact/);
      }
      const disclosure = card.getByRole("button", { name: /^(Execution details|Hide execution process)$/ });
      await expect(disclosure).toHaveAttribute("aria-expanded", "false");
      await disclosure.click();
      await expect(disclosure).toHaveAttribute("aria-expanded", "true");
      await disclosure.click();
    }
  }
});

test("task results fold into receipt processes with lazy source reads on desktop and mobile", async ({ page, context, request }, info) => {
  const session = sessionFor(info, "task-result-cards");
  const control = (path: string) => `${path}?session=${encodeURIComponent(session)}`;
  await context.addCookies([{ name: "holon_e2e_session", value: session, domain: "127.0.0.1", path: "/" }]);
  const input = (id: string, status: "completed" | "failed" | "cancelled" | "interrupted", summary: string) => ({
    message_id: id, preview: "raw task output", presentation_class: "task" as const,
    task_result: { task_id: `task-${id}`, status, summary, preview: "Useful bounded output. " + "detail ".repeat(30), response_message_id: null },
  });
  const resultTurn = (id: string, index: number, status: "completed" | "failed" | "cancelled" | "interrupted", summary: string) => turn(id, index, {
    presentation_class: "task", inputs: [input(id, status, summary)], started_at: "2026-10-10T04:00:00Z",
    execution: { kind: "terminal", outcome: "completed" }, settled: true,
    result: { kind: "none", reason: { kind: "reducer_only", reason: "task_result_without_model_reentry" } },
  });
  const turns: ConversationTurnSummary[] = [resultTurn("command", 1, "completed", "Command verification"),
    resultTurn("failed-task", 2, "failed", "Build failed"), resultTurn("cancelled-task", 3, "cancelled", "Stopped by operator"),
    resultTurn("interrupted-task", 4, "interrupted", "Interrupted run"),
    { ...resultTurn("model-result", 5, "completed", "Review source"), brief_ids: ["model-brief"], result: { kind: "available" as const } },
    { ...resultTurn("legacy-runtime", 6, "completed", "Historical command result"),
      inputs: [{ ...input("legacy-runtime", "completed", "Historical command result"), task_result: {
        ...input("legacy-runtime", "completed", "Historical command result").task_result, runtime_only: true,
      } }], brief_ids: ["legacy-brief"], result: { kind: "available" as const } }];
  turns.push({ ...resultTurn("reference", 7, "completed", "Peer review received"), inputs: [{ ...input("reference", "completed", "Peer review received"), task_result: { ...input("reference", "completed", "Peer review received").task_result, response_message_id: "original-reply" } }] });
  await request.post(control("/__e2e__/configure"), { data: { briefsById: { "model-brief": {
    id: "model-brief", agent_id: agentId, workspace_id: "holon", kind: "result", text: "Reviewed: ready to merge.",
    related_task_id: null, related_message_id: "model-result", created_at: "2026-10-10T04:00:00Z", content_source: { kind: "inline" },
  }, "legacy-brief": {
    id: "legacy-brief", agent_id: agentId, workspace_id: "holon", kind: "result", text: "Historical synthetic result",
    related_task_id: null, related_message_id: "legacy-runtime", created_at: "2026-10-10T04:00:00Z", content_source: { kind: "inline" },
  } } } });
  await request.post(control("/__e2e__/conversation"), { data: { agentId, turns, pending_inputs: [
    { ...input("pending-task", "completed", "Background verification"), revision: 1, state: "queued", created_at: "2026-10-10T04:00:00Z" },
  ] } });
  const sourceRequests: string[] = [];
  await page.route("**/api/agents/bootstrap-agent/messages:batchGet", async (route) => {
    const data = route.request().postDataJSON() as { message_ids: string[] };
    sourceRequests.push(...data.message_ids);
    await route.fulfill({ json: { messages: data.message_ids.map((id) => ({ id, agent_id: agentId, kind: "task_result",
      body: { type: "text", text: id === "original-reply" ? "ORIGINAL PEER REPLY" : "COMPLETE OUTPUT AVAILABLE IN INSPECTOR" } })), missing_message_ids: [] } });
  });
  await page.goto(`/agents/${agentId}/conversation`);
  // Completed receipts without model re-entry no longer occupy a turn block.
  await expect(page.locator('[data-turn-id="command"]')).toHaveCount(0);
  const model = page.locator('[data-turn-id="model-result"]');
  await expect(model.locator(".conversation-detail-toggle")).toHaveAttribute("aria-expanded", "false");
  await expect(model.locator(".conversation-task-result-row")).toHaveCount(0);
  await expect(model.locator(".conversation-task-result-preview")).toHaveCount(0);
  await expect(page.getByText("Reviewed: ready to merge.", { exact: true })).toHaveCount(1);
  await expect(page.locator(".conversation-pending-events")).toContainText("Background verification");
  const legacy = page.locator('[data-turn-id="legacy-runtime"]');
  await expect(legacy.locator(".conversation-task-result-row")).toHaveCount(0);
  await expect(legacy.locator(".conversation-response")).toHaveCount(0);
  await expect(page.getByText("Historical synthetic result", { exact: true })).toHaveCount(0);
  // Attention-worthy receipts stay inspectable, but task failure hints belong
  // inside execution details rather than the compact turn header.
  for (const status of ["failed", "cancelled", "interrupted"]) {
    const card = page.locator(`[data-turn-id="${status}-task"]`);
    await expect(card).toHaveCount(1);
    await expect(card.locator(".conversation-task-summary")).toHaveCount(0);
    await card.locator(".conversation-detail-toggle").click();
    const hint = status === "cancelled" ? ".conversation-task-cancelled-hint" : ".conversation-task-failure-hint";
    await expect(card.locator(`.conversation-task-summary ${hint}`)).toBeVisible();
    await card.locator(".conversation-detail-toggle").click();
    await expect(card.locator(".conversation-task-summary")).toHaveCount(0);
  }
  expect(sourceRequests).toEqual([]);
  await model.locator(".conversation-detail-toggle").click();
  await expect(model.locator(".conversation-task-result-preview")).toContainText("Useful bounded output.");
  expect(sourceRequests).toEqual([]);
  await model.getByRole("button", { name: "Open full event details", exact: true }).click();
  await expect(page.locator(".side-panel")).toContainText("COMPLETE OUTPUT AVAILABLE IN INSPECTOR");
  await page.getByRole("button", { name: "Close side panel", exact: true }).click();
  await expect.poll(() => sourceRequests).toContain("model-result");
  const reference = page.locator('[data-turn-id="reference"]');
  await reference.locator(".conversation-detail-toggle").click();
  await expect(reference.locator(".conversation-task-result-preview")).toHaveCount(0);
  await reference.getByRole("button", { name: "View original reply" }).click();
  await expect(page.locator(".side-panel")).toContainText("ORIGINAL PEER REPLY");
  expect(sourceRequests).toContain("original-reply");
  expect(sourceRequests).not.toContain("reference");
  await page.getByRole("button", { name: "Close side panel", exact: true }).click();
  await model.locator(".conversation-detail-toggle").click();
  await page.screenshot({ path: info.outputPath("task-results-desktop.png"), fullPage: true, animations: "disabled" });
  await page.setViewportSize({ width: 390, height: 844 });
  await page.reload();
  await expect(model.locator(".conversation-detail-toggle")).toHaveAttribute("aria-expanded", "false");
  // click retries across hydration remounts and scrolls the control into view.
  await model.locator(".conversation-detail-toggle").click();
  await expect(model.locator(".conversation-task-result-preview")).toBeInViewport();
  expect(await page.evaluate(() => document.documentElement.scrollWidth > window.innerWidth)).toBe(false);
  await expect(page.locator("form.composer")).toBeVisible();
  await page.screenshot({ path: info.outputPath("task-results-mobile.png"), fullPage: true, animations: "disabled" });
});
