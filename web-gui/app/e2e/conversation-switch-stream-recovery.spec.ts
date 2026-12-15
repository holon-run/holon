import { expect, test, type Page, type APIRequestContext, type TestInfo } from "@playwright/test";

import { sessionFor } from "./test-session";

const AGENT_A = "alpha-agent";
const AGENT_B = "beta-agent";
const BUDGET_MS = 10_000;
const HEALTHY_RESPONSE_CEILING_MS = 100;

interface TimelineEntry {
  atMs: number;
  kind: string;
  detail: string;
}

interface Http503FieldRecord {
  atMs: number;
  target: string;
  status: number;
  retryAfter: string | null;
  code: string | null;
  retryable: boolean | null;
  operation: string | null;
  persistenceCertainty: string | null;
  parseError?: string;
}

interface TargetRecord {
  atMs: number;
  method: string;
  path: string;
  status?: number;
  durationMs?: number;
  retryAfter?: string | null;
  lastEventId?: string | null;
  failure?: string;
}

interface StreamTelemetryRecord {
  id: number;
  agentId: string;
  openedAt: number;
  afterCheckpoint: string | null;
  afterSeq: number | null;
  firstEvent: string | null;
  lastCheckpoint: string | null;
  throughSeq: number | null;
  endReason: string;
}

interface RecoveryDiagnosticsCollector {
  mark(kind: string, detail: string): void;
  record503(entry: Http503FieldRecord): void;
  targets: TargetRecord[];
  http503s: Http503FieldRecord[];
  versions: Record<string, unknown>;
  attachOnFailure(
    failed: boolean,
    testInfo: TestInfo,
    page: Page,
    request: APIRequestContext,
    control: (path: string) => string,
  ): Promise<void>;
}

function createDiagnostics(page: Page): RecoveryDiagnosticsCollector {
  const startedAt = performance.now();
  const timeline: TimelineEntry[] = [];
  const targets: TargetRecord[] = [];
  const http503s: Http503FieldRecord[] = [];
  const versions: Record<string, unknown> = {
    protocol: "missing: handshake not observed",
    schemaVersion: "missing: summary not observed",
    queryVersion: "missing: summary not observed",
    eventContractVersion: "missing: event response not observed",
  };
  const requestStart = new WeakMap<object, number>();
  const pendingReads: Promise<void>[] = [];

  const mark = (kind: string, detail: string) => {
    timeline.push({ atMs: Math.round(performance.now() - startedAt), kind, detail });
  };

  page.on("request", (req) => {
    const url = new URL(req.url());
    if (!url.pathname.startsWith("/api/")) return;
    requestStart.set(req, performance.now());
    const lastEventId = req.headers()["last-event-id"] ?? null;
    targets.push({
      atMs: Math.round(performance.now() - startedAt),
      method: req.method(),
      path: `${url.pathname}${url.search}`,
      lastEventId,
    });
  });

  page.on("response", (res) => {
    const req = res.request();
    const url = new URL(res.url());
    if (!url.pathname.startsWith("/api/")) return;
    const start = requestStart.get(req);
    const durationMs = start === undefined ? undefined : Math.round(performance.now() - start);
    const retryAfter = res.headers()["retry-after"] ?? null;
    const eventVersion = res.headers()["x-holon-event-contract-version"];
    if (eventVersion) versions.eventContractVersion = eventVersion;
    targets.push({
      atMs: Math.round(performance.now() - startedAt),
      method: req.method(),
      path: `${url.pathname}${url.search}`,
      status: res.status(),
      durationMs,
      retryAfter,
    });
    if (url.pathname === "/api/handshake" && res.status() === 200) {
      pendingReads.push(res.json().then((body) => {
        versions.protocol = body?.protocol ?? "missing: handshake.protocol";
      }).catch(() => {}));
    }
    if (/^\/api\/agents\/[^/]+\/conversation$/.test(url.pathname) && res.status() === 200) {
      pendingReads.push(res.json().then((body) => {
        if (body?.schema_version !== undefined) versions.schemaVersion = body.schema_version;
        if (body?.query_version !== undefined) versions.queryVersion = body.query_version;
      }).catch(() => {}));
    }
    if (res.status() === 503) {
      pendingReads.push(res.text().then((text) => {
        try {
          const body = JSON.parse(text);
          http503s.push({
            atMs: Math.round(performance.now() - startedAt),
            target: `${req.method()} ${url.pathname}`,
            status: 503,
            retryAfter,
            code: typeof body?.code === "string" ? body.code : null,
            retryable: typeof body?.retryable === "boolean" ? body.retryable : null,
            operation: typeof body?.context?.operation === "string" ? body.context.operation : null,
            persistenceCertainty: typeof body?.context?.persistence_certainty === "string"
              ? body.context.persistence_certainty : null,
          });
        } catch (error) {
          http503s.push({
            atMs: Math.round(performance.now() - startedAt),
            target: `${req.method()} ${url.pathname}`,
            status: 503,
            retryAfter,
            code: null,
            retryable: null,
            operation: null,
            persistenceCertainty: null,
            parseError: String(error),
          });
        }
      }).catch(() => {}));
    }
  });

  page.on("requestfailed", (req) => {
    const url = new URL(req.url());
    if (!url.pathname.startsWith("/api/")) return;
    const failure = req.failure()?.errorText ?? "unknown";
    targets.push({
      atMs: Math.round(performance.now() - startedAt),
      method: req.method(),
      path: `${url.pathname}${url.search}`,
      failure,
    });
    mark("requestfailed", `${req.method()} ${url.pathname} ${failure}`);
  });

  return {
    mark,
    record503(entry) {
      http503s.push(entry);
    },
    targets,
    http503s,
    versions,
    async attachOnFailure(failed, testInfo, targetPage, request, control) {
      if (!failed && testInfo.status === testInfo.expectedStatus) return;
      await Promise.allSettled(pendingReads);
      let hook: unknown = "missing: page evaluation unavailable";
      try {
        hook = await targetPage.evaluate(({ agentA, agentB }) => {
          const bridge = window.__HOLON_E2E__;
          if (!bridge) return "missing: window.__HOLON_E2E__ not installed";
          return {
            snapshot: bridge.snapshot(),
            conversations: {
              [agentA]: bridge.conversation(agentA),
              [agentB]: bridge.conversation(agentB),
            },
          };
        }, { agentA: AGENT_A, agentB: AGENT_B });
      } catch (error) {
        hook = `missing: hook evaluation failed (${String(error)})`;
      }
      let streams: unknown = "missing: stream telemetry unavailable";
      try {
        const response = await request.get(control("/__e2e__/stream-telemetry"));
        streams = response.ok() ? await response.json() : `missing: HTTP ${response.status()}`;
      } catch (error) {
        streams = `missing: stream telemetry fetch failed (${String(error)})`;
      }
      await testInfo.attach("recovery-diagnostics", {
        contentType: "application/json",
        body: JSON.stringify({
          timeline,
          versions,
          targets,
          hook,
          http503Fields: http503s.length > 0 ? http503s : "missing: no 503 observed",
          streams,
        }, null, 2),
      });
    },
  };
}

function makeTurn(options: {
  turnId: string;
  turnIndex: number;
  messageId: string;
  promptPreview: string;
  briefId: string;
}) {
  return {
    turn_id: options.turnId,
    key: { turn_id: options.turnId, turn_index: options.turnIndex },
    revision: 1,
    presentation_class: "operator",
    inputs: [{ message_id: options.messageId, preview: options.promptPreview }],
    execution: { kind: "terminal", outcome: "completed" },
    result: { kind: "available" },
    settled: true,
    attention: null,
    detail_coverage: { kind: "complete" },
    brief_ids: [options.briefId],
  };
}

function makeBrief(agentId: string, id: string, text: string) {
  return {
    id,
    agent_id: agentId,
    workspace_id: "holon",
    kind: "result",
    text,
    created_at: "2026-12-14T15:00:00Z",
    content_source: { kind: "inline" },
    attachments: null,
    related_message_id: null,
    related_task_id: null,
  };
}

async function seedDistinctAgents(
  request: APIRequestContext,
  control: (path: string) => string,
  extraBriefs: Record<string, ReturnType<typeof makeBrief>> = {},
) {
  await request.post(control("/__e2e__/configure"), {
    data: {
      visibleAgentIds: [AGENT_A, AGENT_B],
      briefsById: {
        "brief-a-1": makeBrief(AGENT_A, "brief-a-1", "Alpha existing body"),
        "brief-b-1": makeBrief(AGENT_B, "brief-b-1", "Beta existing body"),
        ...extraBriefs,
      },
    },
  });
  // Give B a distinct incarnation so A and B differ in both agent_id and incarnation.
  await request.post(control("/__e2e__/right-panel"), {
    data: { agentId: AGENT_B, incarnation: 2 },
  });
  await request.post(control("/__e2e__/conversation"), {
    data: {
      agentId: AGENT_A,
      turns: [
        makeTurn({
          turnId: "turn-a-1",
          turnIndex: 1,
          messageId: "msg-a-1",
          promptPreview: "Alpha original prompt",
          briefId: "brief-a-1",
        }),
      ],
    },
  });
  const seededB = await request.post(control("/__e2e__/conversation"), {
    data: {
      agentId: AGENT_B,
      turns: [
        makeTurn({
          turnId: "turn-b-1",
          turnIndex: 1,
          messageId: "msg-b-1",
          promptPreview: "Beta original prompt",
          briefId: "brief-b-1",
        }),
      ],
    },
  });
  return await seededB.json() as { head: number; checkpoint: string };
}

async function agentConversation(page: Page, agentId: string) {
  return await page.evaluate(
    (id) => window.__HOLON_E2E__?.conversation(id) ?? null,
    agentId,
  );
}

test("cold switch to B recovers from a single retryable 503 on B state within 10s without reusing A ready", async ({
  page,
  context,
  request,
}, info) => {
  const session = sessionFor(info, "cold-switch-503");
  const control = (path: string) => `${path}?session=${encodeURIComponent(session)}`;
  const diagnostics = createDiagnostics(page);
  let testFailed = false;

  try {
    await context.addCookies([{ name: "holon_e2e_session", value: session, domain: "127.0.0.1", path: "/" }]);
    await seedDistinctAgents(request, control);

    // Track B state attempts and inject ONLY the first B state as a retryable 503
    // with no Retry-After header; healthy responses stay <= 100ms.
    let bStateAttempts = 0;
    const bStateStatuses: number[] = [];
    const healthyDurationsMs: number[] = [];
    await page.route(`**/api/agents/${AGENT_B}/state`, async (route) => {
      bStateAttempts += 1;
      if (bStateAttempts === 1) {
        bStateStatuses.push(503);
        diagnostics.mark("inject_503", `GET /api/agents/${AGENT_B}/state attempt=1`);
        await route.fulfill({
          status: 503,
          contentType: "application/json",
          body: JSON.stringify({
            ok: false,
            code: "runtime_db_busy",
            error: "runtime db busy during observer publication",
            retryable: true,
            context: {
              operation: "observer publication",
              persistence_certainty: "definitely_not_committed",
            },
          }),
        });
        return;
      }
      const started = performance.now();
      const response = await route.fetch();
      const duration = performance.now() - started;
      bStateStatuses.push(response.status());
      healthyDurationsMs.push(duration);
      expect(response.headers()["retry-after"]).toBeUndefined();
      await route.fulfill({ response });
    });

    // Start on A and verify A identity, ready, and existing content.
    await page.goto(`/agents/${AGENT_A}/conversation`);
    await expect.poll(() => agentConversation(page, AGENT_A)).toMatchObject({
      status: "ready",
      turnIds: ["turn-a-1"],
    });
    await expect(page.getByText("Alpha existing body", { exact: true })).toBeVisible();
    await expect(page.locator(`[data-conversation-anchor="input:msg-a-1"]`)).toBeVisible();

    const unexpectedRequestFailures: string[] = [];
    const cancelledARequests: string[] = [];
    page.on("requestfailed", (req) => {
      const url = new URL(req.url());
      if (!url.pathname.startsWith("/api/")) return;
      const failure = req.failure()?.errorText ?? "unknown";
      // Normal cancellation of A's requests when switching away is not a fault.
      if (url.pathname.startsWith(`/api/agents/${AGENT_A}/`) && failure === "net::ERR_ABORTED") {
        cancelledARequests.push(`${req.method()} ${url.pathname}`);
        return;
      }
      unexpectedRequestFailures.push(`${req.method()} ${url.pathname} ${failure}`);
    });

    // Cold switch to B (no manual refresh, no clicking Retry).
    const clickAt = performance.now();
    diagnostics.mark("click_agent_b", AGENT_B);
    await page.locator(`.agent-row[title*="${AGENT_B}"]`).click();

    // Wait for B's first state 503 and verify A's ready is not reused for B.
    await expect.poll(() => bStateAttempts, { timeout: 3_000 }).toBeGreaterThanOrEqual(1);
    expect(bStateStatuses[0]).toBe(503);
    expect((await agentConversation(page, AGENT_B))?.status).not.toBe("ready");

    // Must recover within 10s from click with B's retry succeeding, B's identity,
    // B's ready state, and B's existing content visible.
    await expect.poll(async () => {
      const convB = await agentConversation(page, AGENT_B);
      return {
        bStateSucceeded: bStateStatuses.includes(200),
        selectedUrl: new URL(page.url()).pathname,
        status: convB?.status ?? null,
        turnIds: convB?.turnIds ?? [],
      };
    }, { timeout: BUDGET_MS }).toEqual({
      bStateSucceeded: true,
      selectedUrl: `/agents/${AGENT_B}/conversation`,
      status: "ready",
      turnIds: ["turn-b-1"],
    });

    await expect(page.locator(`.agent-row.is-selected[title*="${AGENT_B}"]`)).toBeVisible();
    await expect(page.locator('[data-turn-id="turn-b-1"]')).toHaveCount(1);
    await expect(page.getByText("Beta existing body", { exact: true })).toBeVisible();
    await expect(page.getByText("Beta original prompt", { exact: true })).toBeVisible();
    await expect(page.getByText("Alpha existing body", { exact: true })).toHaveCount(0);

    const elapsedMs = Math.round(performance.now() - clickAt);
    diagnostics.mark("b_recovered", `elapsedMs=${elapsedMs} attempts=${bStateAttempts} cancelledA=${cancelledARequests.length}`);
    info.annotations.push({ type: "timing", description: `cold-switch-503 clickToReadyMs=${elapsedMs}` });
    expect(elapsedMs).toBeLessThanOrEqual(BUDGET_MS);
    expect(bStateAttempts).toBeGreaterThanOrEqual(2);
    expect(healthyDurationsMs.every((ms) => ms <= HEALTHY_RESPONSE_CEILING_MS)).toBe(true);
    expect(unexpectedRequestFailures).toEqual([]);
  } catch (error) {
    testFailed = true;
    throw error;
  } finally {
    await diagnostics.attachOnFailure(testFailed, info, page, request, control);
  }
});

test("abrupt open stream body interruption on B recovers by checkpoint N, applies gap event once, delivers live event, and preserves A", async ({
  page,
  context,
  request,
}, info) => {
  const session = sessionFor(info, "stream-body-abort");
  const control = (path: string) => `${path}?session=${encodeURIComponent(session)}`;
  const diagnostics = createDiagnostics(page);
  let testFailed = false;

  try {
    await context.addCookies([{ name: "holon_e2e_session", value: session, domain: "127.0.0.1", path: "/" }]);
    await seedDistinctAgents(request, control, {
      "brief-b-cp": makeBrief(AGENT_B, "brief-b-cp", "Beta checkpoint N body"),
      "brief-b-gap": makeBrief(AGENT_B, "brief-b-gap", "Beta gap event body"),
      "brief-b-live": makeBrief(AGENT_B, "brief-b-live", "Beta live event body"),
    });

    const bStreamRequests: Array<{ atMs: number; lastEventId: string | null }> = [];
    const bSummaryRequests: Array<{ atMs: number; status?: number }> = [];
    const bStreamFailures: string[] = [];
    const postAbortHealthyDurationsMs: number[] = [];
    let abortStarted = false;
    const reqStart = new WeakMap<object, number>();
    const started = performance.now();

    page.on("request", (req) => {
      const url = new URL(req.url());
      if (url.pathname.startsWith("/api/")) reqStart.set(req, performance.now());
      if (url.pathname === `/api/agents/${AGENT_B}/conversation/stream`) {
        bStreamRequests.push({
          atMs: Math.round(performance.now() - started),
          lastEventId: req.headers()["last-event-id"] ?? url.searchParams.get("after") ?? null,
        });
      }
      if (url.pathname === `/api/agents/${AGENT_B}/conversation`) {
        bSummaryRequests.push({ atMs: Math.round(performance.now() - started) });
      }
    });
    page.on("response", (res) => {
      if (!abortStarted) return;
      const url = new URL(res.url());
      if (!url.pathname.startsWith(`/api/agents/${AGENT_B}/`)) return;
      if (res.status() === 200) {
        expect(res.headers()["retry-after"]).toBeUndefined();
        const t = reqStart.get(res.request());
        if (t !== undefined) postAbortHealthyDurationsMs.push(performance.now() - t);
      }
    });
    page.on("requestfailed", (req) => {
      const url = new URL(req.url());
      if (url.pathname === `/api/agents/${AGENT_B}/conversation/stream`) {
        bStreamFailures.push(req.failure()?.errorText ?? "unknown");
      }
    });

    // Start on A first so A is seeded and visited, with verifiable original message ID and body.
    await page.goto(`/agents/${AGENT_A}/conversation`);
    await expect.poll(() => agentConversation(page, AGENT_A)).toMatchObject({
      status: "ready",
      turnIds: ["turn-a-1"],
    });
    await expect(page.locator('[data-conversation-anchor="input:msg-a-1"]')).toBeVisible();
    await expect(page.getByText("Alpha original prompt", { exact: true })).toBeVisible();
    await expect(page.getByText("Alpha existing body", { exact: true })).toBeVisible();

    // Switch to B and wait for B's existing content + open SSE stream.
    await page.locator(`.agent-row[title*="${AGENT_B}"]`).click();
    await expect.poll(() => agentConversation(page, AGENT_B)).toMatchObject({
      status: "ready",
      turnIds: ["turn-b-1"],
    });
    await expect(page.getByText("Beta existing body", { exact: true })).toBeVisible();
    await expect.poll(async () => {
      const telemetry = await request.get(control("/__e2e__/stream-telemetry")).then((r) => r.json()) as {
        activeStreamAgentIds: string[];
      };
      return telemetry.activeStreamAgentIds.includes(AGENT_B);
    }).toBe(true);

    // Advance B through an open stream batch so B applies consecutive checkpoint N.
    const cpRes = await request.post(control("/__e2e__/conversation"), {
      data: {
        agentId: AGENT_B,
        appendTurns: [
          makeTurn({
            turnId: "turn-b-cp",
            turnIndex: 2,
            messageId: "msg-b-cp",
            promptPreview: "Beta checkpoint N prompt",
            briefId: "brief-b-cp",
          }),
        ],
      },
    });
    const checkpointN = await cpRes.json() as { head: number; checkpoint: string };
    await expect.poll(() => agentConversation(page, AGENT_B)).toMatchObject({
      status: "ready",
      throughSeq: checkpointN.head,
      turnIds: ["turn-b-1", "turn-b-cp"],
    });
    await expect(page.getByText("Beta checkpoint N body", { exact: true })).toBeVisible();

    const summaryCountBeforeAbort = bSummaryRequests.length;
    const streamCountBeforeAbort = bStreamRequests.length;

    // Continuously watch DOM mutations during recovery to guarantee B's existing body
    // never drops out and A's content never leaks into B's view.
    await page.evaluate(() => {
      const state = { bBodyLost: false, aContentLeaked: false };
      const check = () => {
        const text = document.querySelector(".message-list")?.textContent ?? "";
        if (!text.includes("Beta existing body")) state.bBodyLost = true;
        if (text.includes("Alpha existing body") || text.includes("Alpha original prompt")) {
          state.aContentLeaked = true;
        }
      };
      check();
      const observer = new MutationObserver(check);
      observer.observe(document.body, { childList: true, subtree: true, characterData: true });
      (window as unknown as Record<string, unknown>).__recoveryWatch = {
        stop() {
          check();
          observer.disconnect();
          return state;
        },
      };
    });

    // Abruptly interrupt B's already-open chunked SSE response body and immediately
    // commit one successor gap event while disconnected. Subsequent requests stay healthy.
    abortStarted = true;
    const abortAt = performance.now();
    diagnostics.mark("abort_b_stream", `checkpointN=${checkpointN.head}`);
    const aborted = await request.post(control("/__e2e__/abort-conversation-stream"), {
      data: { agentId: AGENT_B, partialFrame: true },
    }).then((r) => r.json()) as { aborted: number };
    expect(aborted.aborted).toBe(1);

    const gapRes = await request.post(control("/__e2e__/conversation"), {
      data: {
        agentId: AGENT_B,
        appendTurns: [
          makeTurn({
            turnId: "turn-b-gap",
            turnIndex: 3,
            messageId: "msg-b-gap",
            promptPreview: "Beta gap event prompt",
            briefId: "brief-b-gap",
          }),
        ],
      },
    });
    const gapBatch = await gapRes.json() as { head: number; checkpoint: string };
    diagnostics.mark("committed_gap_event", `throughSeq=${gapBatch.head}`);

    // While recovering, B's existing content stays mounted and A never leaks in.
    await expect.poll(() => bStreamFailures.length, { timeout: 3_000 }).toBeGreaterThanOrEqual(1);
    expect(bStreamFailures.at(-1)).toBe("net::ERR_INCOMPLETE_CHUNKED_ENCODING");
    await expect(page.getByText("Beta existing body", { exact: true })).toBeVisible();
    await expect(page.getByText("Beta checkpoint N body", { exact: true })).toBeVisible();
    await expect(page.getByText("Alpha existing body", { exact: true })).toHaveCount(0);

    // Do NOT stop at SDK's early `ready`: verify checkpoint-N stream reconnect,
    // B ready, gap event applied exactly once, and throughSeq advanced to gapBatch.head.
    await expect.poll(async () => {
      const convB = await agentConversation(page, AGENT_B);
      const reconnectReq = bStreamRequests.slice(streamCountBeforeAbort).at(-1);
      return {
        status: convB?.status ?? null,
        throughSeq: convB?.throughSeq ?? null,
        gapCountInState: convB?.turnIds.filter((id) => id === "turn-b-gap").length ?? 0,
        reconnectAfter: reconnectReq?.lastEventId ?? null,
      };
    }, { timeout: BUDGET_MS }).toEqual({
      status: "ready",
      throughSeq: gapBatch.head,
      gapCountInState: 1,
      reconnectAfter: checkpointN.checkpoint,
    });

    await expect(page.locator('[data-turn-id="turn-b-gap"]')).toHaveCount(1);
    await expect(page.getByText("Beta gap event body", { exact: true })).toBeVisible();
    await expect(page.getByText("Beta existing body", { exact: true })).toBeVisible();
    await expect(page.getByText("Alpha existing body", { exact: true })).toHaveCount(0);
    // Checkpoint recovery must resume the stream without falling back to a full summary refetch.
    expect(bSummaryRequests.length).toBe(summaryCountBeforeAbort);

    // Commit one live event after recovery and verify it arrives within the same 10s budget.
    const liveRes = await request.post(control("/__e2e__/conversation"), {
      data: {
        agentId: AGENT_B,
        appendTurns: [
          makeTurn({
            turnId: "turn-b-live",
            turnIndex: 4,
            messageId: "msg-b-live",
            promptPreview: "Beta live event prompt",
            briefId: "brief-b-live",
          }),
        ],
      },
    });
    const liveBatch = await liveRes.json() as { head: number; checkpoint: string };
    diagnostics.mark("committed_live_event", `throughSeq=${liveBatch.head}`);

    const remainingBudgetMs = Math.max(250, BUDGET_MS - Math.round(performance.now() - abortAt));
    await expect.poll(async () => {
      const convB = await agentConversation(page, AGENT_B);
      return {
        status: convB?.status ?? null,
        throughSeq: convB?.throughSeq ?? null,
        turnIds: convB?.turnIds ?? [],
      };
    }, { timeout: remainingBudgetMs }).toEqual({
      status: "ready",
      throughSeq: liveBatch.head,
      turnIds: ["turn-b-1", "turn-b-cp", "turn-b-gap", "turn-b-live"],
    });
    await expect(page.locator('[data-turn-id="turn-b-live"]')).toHaveCount(1);
    await expect(page.getByText("Beta live event body", { exact: true })).toBeVisible();

    const totalRecoveryAndLiveMs = Math.round(performance.now() - abortAt);
    diagnostics.mark("recovery_and_live_complete", `elapsedMs=${totalRecoveryAndLiveMs}`);
    info.annotations.push({ type: "timing", description: `stream-body-abort totalRecoveryAndLiveMs=${totalRecoveryAndLiveMs}` });
    expect(totalRecoveryAndLiveMs).toBeLessThanOrEqual(BUDGET_MS);
    expect(postAbortHealthyDurationsMs.length).toBeGreaterThan(0);
    expect(postAbortHealthyDurationsMs.every((ms) => ms <= HEALTHY_RESPONSE_CEILING_MS)).toBe(true);

    const watchResult = await page.evaluate(() =>
      (window as unknown as { __recoveryWatch: { stop(): { bBodyLost: boolean; aContentLeaked: boolean } } })
        .__recoveryWatch.stop(),
    );
    expect(watchResult).toEqual({ bBodyLost: false, aContentLeaked: false });

    // Verify server stream telemetry saw checkpoint N on reconnect.
    const telemetry = await request.get(control("/__e2e__/stream-telemetry")).then((r) => r.json()) as {
      streams: StreamTelemetryRecord[];
    };
    const bStreams = telemetry.streams.filter((stream) => stream.agentId === AGENT_B);
    expect(bStreams.length).toBeGreaterThanOrEqual(2);
    expect(bStreams.at(-2)?.endReason).toBe("abrupt_body_abort");
    expect(bStreams.at(-1)?.afterCheckpoint).toBe(checkpointN.checkpoint);
    expect(bStreams.at(-1)?.throughSeq).toBe(liveBatch.head);

    // Switch back to A and verify A's original message ID and body are intact without B leakage.
    await page.locator(`.agent-row[title*="${AGENT_A}"]`).click();
    await expect.poll(() => agentConversation(page, AGENT_A)).toMatchObject({
      status: "ready",
      turnIds: ["turn-a-1"],
    });
    await expect(page.locator('[data-conversation-anchor="input:msg-a-1"]')).toBeVisible();
    await expect(page.getByText("Alpha original prompt", { exact: true })).toBeVisible();
    await expect(page.getByText("Alpha existing body", { exact: true })).toBeVisible();
    await expect(page.getByText("Beta existing body", { exact: true })).toHaveCount(0);
    await expect(page.getByText("Beta gap event body", { exact: true })).toHaveCount(0);
    await expect(page.getByText("Beta live event body", { exact: true })).toHaveCount(0);
  } catch (error) {
    testFailed = true;
    throw error;
  } finally {
    await diagnostics.attachOnFailure(testFailed, info, page, request, control);
  }
});
