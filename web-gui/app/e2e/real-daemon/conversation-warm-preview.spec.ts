import { createAgentReady, expect, test } from "./daemon-fixture";

test("warm history is visible before real identity/state responses and only an explicit send leaves the preview", async ({
  daemonFactory, page,
}, testInfo) => {
  const daemon = await daemonFactory({ webDist: "dist-e2e" });
  const promptPath = `/api/control/agents/${daemon.agentId}/prompt`;
  const sends: string[] = [];
  page.on("request", (request) => {
    if (request.method() === "POST" && new URL(request.url()).pathname === promptPath) {
      sends.push(request.postData() ?? "");
    }
  });
  await page.addInitScript((token) => {
    sessionStorage.setItem("holon.webGui.activeRuntimeConnection.v1", JSON.stringify({
      mode: "local", token,
    }));
  }, daemon.token);
  const buddyId = "warm-preview-buddy";
  await createAgentReady(daemon, buddyId, {
    authority_class: "operator_instruction", template: null,
  });
  const marker = "real daemon warm-cache revalidation marker";
  await daemon.enqueue(marker);
  const coldStarted = performance.now();
  await page.goto(`${daemon.baseUrl}/agents/default/conversation`);
  await expect(page.locator(".message-list")).toContainText(marker);
  const coldHistoryVisibleMs = performance.now() - coldStarted;
  await expect(page.locator(".composer textarea")).toBeEnabled();
  await expect.poll(() => page.evaluate(
    () => window.__HOLON_E2E__?.snapshot().conversationStatus?.kind,
  )).toBe("ready");
  await page.locator(`.agent-row[title*="${buddyId}"]`).click();
  await expect(page.locator(".composer textarea")).toBeEnabled();

  let release!: () => void;
  const gate = new Promise<void>((resolve) => { release = resolve; });
  let identityRequests = 0;
  let stateRequests = 0;
  const readWrites: string[] = [];
  let preview = true;
  page.on("request", (request) => {
    if (preview && request.method() === "POST"
      && request.url().includes("/agents/default/brief-read-cursor")) {
      readWrites.push(request.url());
    }
  });
  await page.route("**/api/control/agents/default/detail", async (route) => {
    identityRequests++;
    await gate;
    await route.continue();
  });
  await page.route("**/api/agents/default/state", async (route) => {
    stateRequests++;
    await gate;
    await route.continue();
  });
  try {
    const warmStarted = performance.now();
    await page.locator('.agent-row[title*="default"]').click();
    await expect(page.locator(".message-list")).toContainText(marker);
    const warmHistoryVisibleMs = performance.now() - warmStarted;
    await expect(page.getByText("Loading agent…", { exact: true })).toHaveCount(0);
    const composer = page.locator(".composer textarea");
    const send = page.locator(".composer .send-button");
    const draft = "Draft before real access resolves";
    await expect(composer).toBeEnabled();
    await composer.fill(draft);
    await expect(send).toBeEnabled();
    // Real responses have not been substituted: only their delivery is held.
    // Waiting for both requests also guards against identity -> state serialization.
    await expect.poll(() => identityRequests).toBeGreaterThan(0);
    await expect.poll(() => stateRequests).toBeGreaterThan(0);
    expect(readWrites).toEqual([]);
    expect(sends).toEqual([]);
    await testInfo.attach("warm-preview-measurements", {
      body: JSON.stringify({
        coldHistoryVisibleMs, warmHistoryVisibleMs,
        identityRequests, stateRequests, readMarkerWrites: readWrites.length,
        // Local fixture and assertion overhead are included; this is not an SLA.
        responsesHeldUntilAfterHistoryVisible: true,
      }, null, 2),
      contentType: "application/json",
    });
    // Let the real daemon decide, with both revalidation requests still held.
    const [submission] = await Promise.all([
      page.waitForResponse((response) =>
        response.request().method() === "POST" && new URL(response.url()).pathname === promptPath),
      send.click(),
    ]);
    const receipt = await submission.json();
    expect(submission.ok(), JSON.stringify(receipt)).toBe(true);
    expect(receipt.message_id).toEqual(expect.any(String));
    expect(sends.map((body) => JSON.parse(body))).toEqual([
      expect.objectContaining({ text: draft, expected_incarnation: 1 }),
    ]);
    await expect(composer).toHaveValue("");
    preview = false;
    release();
    await expect(page.locator(".message-list")).toContainText(marker);
    await expect(page.locator(".message-list")).toContainText(draft);
    expect(sends).toHaveLength(1);
  } finally {
    release();
  }
});
