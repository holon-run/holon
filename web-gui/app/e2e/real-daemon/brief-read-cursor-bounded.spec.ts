import http from "node:http";

import type { Request } from "@playwright/test";
import type { ConversationSummaryResponse } from "@holon/conversation-sdk";

import { expect, test as base } from "./daemon-fixture";
import { readDaemonJsonWithRetry } from "./read-daemon-json";

// Unlike the default rejecting provider, this local provider ends every model
// call without retries or tools. Holon still queues, runs and commits the inputs.
const test = base.extend<{ completingProvider: string }>({
  completingProvider: async ({}, use) => {
    let sequence = 0;
    const server = http.createServer((request, response) => {
      request.resume();
      const id = ++sequence;
      response.writeHead(200, { "Content-Type": "application/json" });
      response.end(JSON.stringify({
        id: `resp_read_cursor_${id}`,
        status: "completed",
        output: [{
          id: `msg_read_cursor_${id}`,
          type: "message",
          status: "completed",
          role: "assistant",
          content: [{ type: "output_text", text: "Read-cursor fixture completed." }],
        }],
        usage: { input_tokens: 1, output_tokens: 1 },
      }));
    });
    await new Promise<void>((resolve, reject) => {
      server.once("error", reject);
      server.listen(0, "127.0.0.1", resolve);
    });
    try {
      const address = server.address();
      if (!address || typeof address === "string") throw new Error("read-cursor provider port unavailable");
      await use(`http://127.0.0.1:${address.port}/v1`);
    } finally {
      server.closeAllConnections();
      await new Promise<void>((resolve) => server.close(() => resolve()));
    }
  },
});

type CursorPost = {
  requestAtMs: number;
  requestedSeq: number | null;
  responseAtMs?: number;
  status?: number;
  confirmedSeq?: number;
  responseHeadSeq?: number;
  error?: string;
};

// The runtime-store fake-clock test owns the exact debounce bound (#3851).
// Here we exercise the real page, daemon, and cursor write over a finite burst.
test("brief-read-cursor advance POSTs stay bounded for a finite input burst", async ({
  completingProvider, daemonFactory, page,
}, testInfo) => {
  const daemon = await daemonFactory({
    webDist: "dist-e2e",
    env: { HOLON_OPENAI_BASE_URL: completingProvider },
  });
  await page.addInitScript((token) => {
    sessionStorage.setItem("holon.webGui.activeRuntimeConnection.v1", JSON.stringify({
      mode: "local", token,
    }));
  }, daemon.token);

  const agentId = daemon.agentId;
  await page.goto(`${daemon.baseUrl}/agents/${agentId}/conversation`);
  await expect(page.locator(".composer textarea")).toBeEnabled();
  const readPage = () => page.evaluate((id) => ({
    conversation: window.__HOLON_E2E__?.conversation(id),
    observedHeadSeq: window.__HOLON_E2E__?.readState(id)?.event_head_seq,
  }), agentId);
  const deadline = { timeout: testInfo.timeout }; // Playwright also caps each poll at the remaining test time.
  await expect.poll(async () => (await readPage()).conversation?.status, deadline).toBe("ready");
  const baseline = (await readPage()).conversation?.throughSeq ?? 0;

  const cursorUrl = `${daemon.baseUrl}/api/agents/${agentId}/brief-read-cursor`;
  const posts = new Map<Request, CursorPost>();
  const startedAt = performance.now();
  const elapsedMs = () => performance.now() - startedAt;
  page.on("request", (request) => {
    if (request.method() !== "POST" || request.url() !== cursorUrl) return;
    const post: CursorPost = { requestAtMs: elapsedMs(), requestedSeq: null };
    posts.set(request, post);
    try {
      post.requestedSeq = request.postDataJSON()?.read_through_event_seq ?? null;
    } catch (error) {
      post.error = String(error);
    }
  });
  page.on("response", async (response) => {
    const post = posts.get(response.request());
    if (!post) return;
    post.responseAtMs = elapsedMs();
    post.status = response.status();
    if (!response.ok()) return;
    try {
      const { state } = await response.json();
      post.confirmedSeq = state.read_through_event_seq;
      post.responseHeadSeq = state.event_head_seq;
    } catch (error) {
      post.error = String(error);
    }
  });
  page.on("requestfailed", (request) => {
    const post = posts.get(request);
    if (post) post.error = request.failure()?.errorText;
  });

  const inputIds: string[] = [];
  let H: number | undefined;
  let epoch: string | undefined;
  let terminalInputIds: string[] = [];
  let pageBoundary: Awaited<ReturnType<typeof readPage>> | undefined;
  const timeline = () => JSON.stringify({
    baseline, H, epoch, inputIds, terminalInputIds, pageBoundary, posts: [...posts.values()],
  }, null, 2);
  try {
    for (let i = 0; i < 6; i += 1) {
      inputIds.push(await daemon.enqueue(`read-cursor bound churn ${i}`));
    }

    // Take H from the daemon snapshot that accounts for every input in a
    // terminal turn; enqueue acknowledgements alone do not prove completion.
    await expect.poll(async () => {
      const summary = await readDaemonJsonWithRetry<ConversationSummaryResponse>(
        daemon, `/agents/${agentId}/conversation?limit=30`, testInfo.timeout,
      );
      terminalInputIds = summary.turns.filter((turn) => turn.execution.kind === "terminal")
        .flatMap((turn) => turn.inputs.map((input) => input.message_id));
      if (summary.active_turns.length || summary.pending_inputs.length
        || !inputIds.every((id) => terminalInputIds.includes(id))) return false;
      H = summary.snapshot_through_seq;
      epoch = summary.event_log_epoch;
      return true;
    }, { ...deadline, message: "six burst inputs must reach committed terminal turns" }).toBe(true);
    expect(H, "terminal snapshot must advance beyond the pre-burst page").toBeGreaterThan(baseline);

    await expect.poll(async () => {
      pageBoundary = await readPage();
      const conversation = pageBoundary.conversation;
      return conversation?.status === "ready"
        && conversation.eventLogEpoch === epoch
        && (conversation.throughSeq ?? -1) >= H!
        && [...posts.values()].some((post) => (post.confirmedSeq ?? -1) >= H!);
    }, { ...deadline, message: "page and successful cursor POST must both reach H" }).toBe(true);

    const writes = [...posts.values()];
    expect(writes.length).toBeGreaterThanOrEqual(1);
    expect(writes.length).toBeLessThanOrEqual(3);
    for (const post of writes) {
      expect(post.requestedSeq).toEqual(expect.any(Number));
      // Requests can overlap responses. Compare only confirmations already
      // observed when this request was sent, not future responses.
      const previouslyConfirmed = Math.max(-1, ...writes
        .filter((other) => (other.responseAtMs ?? Infinity) <= post.requestAtMs)
        .map((other) => other.confirmedSeq ?? -1));
      expect(post.requestedSeq, "a later POST must advance past the last confirmed cursor")
        .toBeGreaterThan(previouslyConfirmed);
    }
  } catch (error) {
    throw new Error(timeline(), { cause: error });
  } finally {
    await testInfo.attach("brief-read-cursor-burst", { body: timeline(), contentType: "application/json" });
  }
});
