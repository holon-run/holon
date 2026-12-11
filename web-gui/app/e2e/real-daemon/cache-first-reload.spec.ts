import http from "node:http";
import type { Page } from "@playwright/test";
import type { ConversationSummaryResponse } from "@holon/conversation-sdk";

import { captureFailedPromptSends, createAgentReady, expect, test } from "./daemon-fixture";

const MARKER = "real daemon persisted reload cache-first marker";
const BUDDY_ID = "persisted-reload-buddy";
const BOOTSTRAP_URL = /\/api\/(?:handshake|agents\/list)(?:\?|$)/;
const IDENTITY_URL = /\/api\/control\/agents\/default\/detail(?:\?|$)/;
const STATE_URL = /\/api\/agents\/default\/state(?:\?|$)/;
const SESSION_URL = /\/api\/auth\/session\/me(?:\?|$)/;
const PROMPT_URL = /\/api\/control\/agents\/default\/prompt(?:\?|$)/;

interface CacheDaemon {
  baseUrl: string;
  token: string;
  api(pathname: string, init?: RequestInit): Promise<Response>;
  enqueue(text: string): Promise<string>;
}

function conversationStatus(page: Page) {
  return page.evaluate(() => window.__HOLON_E2E__?.snapshot().conversationStatus?.kind);
}

// Only this case replaces the fixture's rejecting model provider. The prompt,
// execution lifecycle, and committed history all come from the real daemon.
const admissionTest = test.extend<{ completingProvider: string }>({
  completingProvider: async ({}, use) => {
    let sequence = 0;
    const server = http.createServer((request, response) => {
      request.resume();
      const id = ++sequence;
      response.writeHead(200, { "Content-Type": "application/json" });
      response.end(JSON.stringify({
        id: `resp_cache_first_${id}`,
        status: "completed",
        output: [{
          id: `msg_cache_first_${id}`,
          type: "message",
          status: "completed",
          role: "assistant",
          content: [{ type: "output_text", text: "Cache-first seed completed." }],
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
      if (!address || typeof address === "string") throw new Error("seed provider port unavailable");
      await use(`http://127.0.0.1:${address.port}/v1`);
    } finally {
      server.closeAllConnections();
      await new Promise<void>((resolve) => server.close(() => resolve()));
    }
  },
});

async function readJson<T>(daemon: CacheDaemon, path: string): Promise<T> {
  const response = await daemon.api(path);
  expect(response.status, `real daemon GET ${path}`).toBe(200);
  return await response.json() as T;
}

function admissionIdentity(daemon: CacheDaemon) {
  return Promise.all([
    readJson<{ user_id: string; auth_method: string }>(daemon, "/auth/session/me")
      .then(({ user_id, auth_method }) => ({ user_id, auth_method })),
    readJson<{ identity: { agent_id: string; incarnation: number } }>(
      daemon, "/control/agents/default/detail",
    ).then(({ identity }) => ({ agentId: identity.agent_id, incarnation: identity.incarnation })),
  ]);
}

function historyScope(summary: ConversationSummaryResponse) {
  return [summary.runtime_id, summary.event_log_epoch, summary.visibility_scope_id];
}

function completedOperatorTurn(summary: ConversationSummaryResponse, messageId: string) {
  return summary.turns.find((turn) =>
    turn.execution.kind === "terminal" && turn.execution.outcome === "completed" &&
    turn.brief_ids.length > 0 && !turn.content_deleted && turn.presentation_class === "operator" &&
    turn.inputs.some((input) =>
      input.message_id === messageId && input.presentation_class === "operator" && !input.interjected &&
      (input.preview === MARKER || (input.preview.startsWith("{") && JSON.parse(input.preview).text === MARKER))));
}

function readPersistedSummary(page: Page, remoteKey: string, agentId: string) {
  return page.evaluate(async ({ remoteKey, agentId }) => {
    const db = await new Promise<IDBDatabase>((resolve, reject) => {
      const request = indexedDB.open("holon-webgui-cache");
      request.onsuccess = () => resolve(request.result);
      request.onerror = () => reject(request.error);
    });
    try {
      if (!db.objectStoreNames.contains("snapshots")) return null;
      return await new Promise<ConversationSummaryResponse | null>((resolve, reject) => {
        const request = db.transaction("snapshots", "readonly").objectStore("snapshots").get([remoteKey, agentId]);
        request.onsuccess = () => resolve(request.result?.summary ?? null);
        request.onerror = () => reject(request.error);
      });
    } finally {
      db.close();
    }
  }, { remoteKey, agentId });
}

async function seedCommittedOperatorMessage(page: Page, daemon: CacheDaemon) {
  await page.addInitScript((token) => {
    sessionStorage.setItem("holon.webGui.activeRuntimeConnection.v1", JSON.stringify({
      mode: "local", token,
    }));
  }, daemon.token);
  await page.goto(`${daemon.baseUrl}/agents/default/conversation`);
  const composer = page.locator(".composer textarea");
  await expect(composer).toBeEnabled();
  await expect.poll(() => conversationStatus(page)).toBe("ready");
  await expect.poll(async () => (
    await readJson<{ agent: { agent: { current_run_id: string | null; pending: number } } }>(
      daemon, "/agents/default/state",
    )).agent.agent, { message: "agent must be idle before sending the seed" })
    .toMatchObject({ current_run_id: null, pending: 0 });

  const identity = await admissionIdentity(daemon);
  const [user, agent] = identity;
  expect(user.user_id).toBeTruthy();
  expect(user.auth_method).toBeTruthy();
  expect(agent).toEqual({ agentId: "default", incarnation: expect.any(Number) });
  const readHistory = () => readJson<ConversationSummaryResponse>(daemon, "/agents/default/conversation?limit=30");
  const scope = historyScope(await readHistory());

  await composer.fill(MARKER);
  const [sent] = await Promise.all([
    page.waitForResponse((response) =>
      PROMPT_URL.test(response.url()) && response.request().method() === "POST"),
    page.locator(".composer .send-button").click(),
  ]);
  expect(sent.status()).toBe(200);
  expect(sent.request().postDataJSON()).toMatchObject({ text: MARKER, expected_incarnation: agent.incarnation });
  const { message_id: messageId } = await sent.json() as { message_id: string };
  expect(messageId).toBeTruthy();

  const readCommittedTurnId = async () => {
    const summary = await readHistory();
    expect(historyScope(summary), "same daemon conversation scope").toEqual(scope);
    return completedOperatorTurn(summary, messageId)?.turn_id;
  };
  let turnId: string | undefined;
  await expect.poll(async () => {
    turnId = await readCommittedTurnId();
    return turnId;
  }, { message: "operator seed must complete in daemon history" }).toEqual(expect.any(String));

  const row = page.locator(`[data-turn-id=${JSON.stringify(turnId)}]`);
  const anchor = JSON.stringify(`input:${messageId}`);
  const bubble = row.locator(`.conversation-input-line[data-conversation-anchor=${anchor}]`);
  const body = bubble.getByText(MARKER, { exact: true });

  // Read only the persistent partition for the confirmed local user and agent generation.
  const remoteKey = `local#${JSON.stringify([user.auth_method, user.user_id])}#incarnation:${agent.incarnation}`;
  await expect.poll(async () => {
    const summary = await readPersistedSummary(page, remoteKey, agent.agentId);
    return summary && completedOperatorTurn(summary, messageId)?.turn_id === turnId
      ? historyScope(summary) : null;
  }, { message: "identity-scoped snapshot must persist the completed operator input" }).toEqual(scope);
  expect(await admissionIdentity(daemon)).toEqual(identity);
  await expect(body, "committed operator body is visible without expanding details").toBeVisible();

  const observe = async () => ({
    projection: await page.evaluate(() => window.__HOLON_E2E__?.conversation("default")),
    rowCount: await row.count(),
    bubbleCount: await bubble.count(),
    bodyVisible: await body.isVisible(),
  });
  const before = await observe();
  return {
    body,
    async attachRetentionEvidence() {
      // Keep authority and DOM evidence distinct; a failed read is not proof of DOM clearing.
      const [afterIdentity, afterTurn, after] = await Promise.allSettled([
        admissionIdentity(daemon), readCommittedTurnId(), observe(),
      ]);
      await test.info().attach("committed-operator-retention", {
        contentType: "application/json",
        body: JSON.stringify({
          messageId, turnId, before, after,
          identity: afterIdentity.status === "fulfilled"
            ? JSON.stringify(afterIdentity.value) === JSON.stringify(identity) ? "same" : "changed"
            : String(afterIdentity.reason),
          history: afterTurn.status === "fulfilled" ? afterTurn.value ?? "input missing or replaced"
            : String(afterTurn.reason),
        }),
      });
    },
  };
}

async function warmPersistentCache(page: Page, daemon: CacheDaemon): Promise<void> {
  await page.addInitScript((token) => {
    sessionStorage.setItem("holon.webGui.activeRuntimeConnection.v1", JSON.stringify({
      mode: "local", token,
    }));
  }, daemon.token);
  await createAgentReady(daemon, BUDDY_ID, {
    authority_class: "operator_instruction", template: null,
  });
  await daemon.enqueue(MARKER);
  await page.goto(`${daemon.baseUrl}/agents/default/conversation`);
  await expect(page.locator(".message-list")).toContainText(MARKER);
  await expect(page.locator(`.agent-row[title*="${BUDDY_ID}"]`)).toBeVisible();
  await expect(page.locator(".composer textarea")).toBeEnabled();
  await expect.poll(() => conversationStatus(page)).toBe("ready");

  // Observe the persisted data, rather than assuming a debounce has fired.
  // The subsequent reload must restore both roster and history from disk.
  await expect.poll(() => page.evaluate(async ({ marker, buddyId }) => {
    return await new Promise<boolean>((resolve, reject) => {
      const request = indexedDB.open("holon-webgui-cache");
      request.onerror = () => reject(request.error);
      request.onsuccess = () => {
        const db = request.result;
        if (!db.objectStoreNames.contains("agentPresentations")
          || !db.objectStoreNames.contains("snapshots")) {
          db.close();
          resolve(false);
          return;
        }
        const tx = db.transaction(["agentPresentations", "snapshots"], "readonly");
        const presentations = tx.objectStore("agentPresentations").getAll();
        const snapshots = tx.objectStore("snapshots").getAll();
        tx.oncomplete = () => {
          db.close();
          const hasRoster = presentations.result.some((entry) =>
            entry.agents.some((agent: { id: string }) => agent.id === buddyId)
            && entry.agents.some((agent: { id: string }) => agent.id === "default"));
          const hasHistory = snapshots.result.some((entry) =>
            entry.agentId === "default" && JSON.stringify(entry.summary).includes(marker));
          resolve(hasRoster && hasHistory);
        };
        tx.onabort = () => { db.close(); reject(tx.error); };
      };
    });
  }, { marker: MARKER, buddyId: BUDDY_ID })).toBe(true);
}

async function holdRealResponse(page: Page, url: RegExp) {
  let release!: () => void;
  const gate = new Promise<void>((resolve) => { release = resolve; });
  const probe = { requests: 0, responses: 0, release: () => release() };
  page.on("response", (response) => {
    if (url.test(response.url())) probe.responses++;
  });
  await page.route(url, async (route) => {
    probe.requests++;
    await gate;
    await route.continue();
  });
  return probe;
}

function observeReadWrites(page: Page): string[] {
  const writes: string[] = [];
  page.on("request", (request) => {
    if (request.method() === "POST"
      && /\/api\/agents\/default\/brief-read-cursor(?:\?|$)/.test(request.url())) {
      writes.push(request.url());
    }
  });
  return writes;
}

async function expectReadonlyCache(page: Page): Promise<void> {
  await expect(page.locator(`.agent-row[title*="${BUDDY_ID}"]`)).toBeVisible();
  await expect(page.locator('.agent-row[title*="default"]')).toBeVisible();
  await expect(page.locator(".message-list")).toContainText(MARKER);
  await expect(page.getByText("Loading agent…", { exact: true })).toHaveCount(0);
  await expect(page.locator(".composer textarea")).toBeEnabled();
  await page.locator(".composer textarea").fill("Draft while real access is pending");
  // A cached summary for the confirmed subject keeps the composer usable; the
  // send itself is the server's decision and is covered by the callers below.
  await expect(page.locator(".composer .send-button")).toBeEnabled();
}

test("reload restores persisted roster and conversation before real bootstrap and access responses", async ({
  daemonFactory, page,
}, testInfo) => {
  const daemon = await daemonFactory({ webDist: "dist-e2e" });
  await warmPersistentCache(page, daemon);
  const sends = await captureFailedPromptSends(page);
  const bootstrap = await holdRealResponse(page, BOOTSTRAP_URL);
  const identity = await holdRealResponse(page, IDENTITY_URL);
  const state = await holdRealResponse(page, STATE_URL);
  const readWrites = observeReadWrites(page);
  try {
    const started = performance.now();
    // A real document reload removes all kept-alive scopes and JS store state.
    await page.reload();
    await expectReadonlyCache(page);
    const cachedHistoryVisibleMs = performance.now() - started;
    await expect.poll(() => bootstrap.requests).toBeGreaterThan(0);
    await expect.poll(() => identity.requests).toBeGreaterThan(0);
    await expect.poll(() => state.requests).toBeGreaterThan(0);
    expect([bootstrap.responses, identity.responses, state.responses]).toEqual([0, 0, 0]);
    expect(readWrites).toEqual([]);
    // The draft alone neither submits nor marks the conversation read.
    expect(sends).toEqual([]);
    // An explicit send from the cached preview is allowed and asks the server
    // to decide for the pinned generation; the failure keeps the draft.
    await page.locator(".composer .send-button").click();
    await expect(page.locator(".composer-status[role='alert']")).toBeVisible();
    expect(sends).toHaveLength(1);
    expect(sends[0]).toMatchObject({
      text: "Draft while real access is pending",
      expected_incarnation: 1,
    });
    await expect(page.locator(".composer textarea")).toHaveValue("Draft while real access is pending");
    expect(readWrites).toEqual([]);
    await testInfo.attach("persisted-reload-preview", {
      body: JSON.stringify({
        cachedHistoryVisibleMs,
        bootstrapRequests: bootstrap.requests,
        identityRequests: identity.requests,
        stateRequests: state.requests,
        readMarkerWritesBeforeValidation: readWrites.length,
        realResponsesHeldUntilAfterCacheVisible: true,
      }, null, 2),
      contentType: "application/json",
    });

    bootstrap.release();
    await expect.poll(() => bootstrap.responses).toBeGreaterThan(0);
    await expectReadonlyCache(page);
    expect(readWrites).toEqual([]);
    identity.release();
    state.release();
    await expect(page.locator(".composer .send-button")).toBeEnabled();
    await expect(page.locator(".composer textarea")).toHaveValue("Draft while real access is pending");
    await expect.poll(() => conversationStatus(page)).toBe("ready");
    await expect(page.locator(".message-list")).toContainText(MARKER);
    // The failed send is not retried on its own after real admission arrives.
    expect(sends).toHaveLength(1);
    await expect(page.locator(".composer textarea")).toHaveValue("Draft while real access is pending");
  } finally {
    bootstrap.release();
    identity.release();
    state.release();
  }
});

test("reload keeps private caches hidden until session confirmation even while bootstrap is pending", async ({
  daemonFactory, page,
}) => {
  const daemon = await daemonFactory({ webDist: "dist-e2e" });
  await warmPersistentCache(page, daemon);
  const sends = await captureFailedPromptSends(page);
  const session = await holdRealResponse(page, SESSION_URL);
  const bootstrap = await holdRealResponse(page, BOOTSTRAP_URL);
  const identity = await holdRealResponse(page, IDENTITY_URL);
  const state = await holdRealResponse(page, STATE_URL);
  const readWrites = observeReadWrites(page);
  try {
    await page.reload();
    await expect.poll(() => session.requests).toBeGreaterThan(0);
    // Give accidental asynchronous IDB hydration a chance to reveal private data.
    await page.waitForTimeout(300);
    await expect(page.getByText(MARKER, { exact: false })).toHaveCount(0);
    await expect(page.locator(`.agent-row[title*="${BUDDY_ID}"]`)).toHaveCount(0);
    await expect(page.locator('.agent-row[title*="default"]')).toHaveCount(0);
    expect(session.responses).toBe(0);
    expect(bootstrap.requests).toBe(0);
    expect(readWrites).toEqual([]);
    expect(sends).toEqual([]);

    session.release();
    await expect.poll(() => session.responses).toBeGreaterThan(0);
    await expectReadonlyCache(page);
    await expect.poll(() => bootstrap.requests).toBeGreaterThan(0);
    await expect.poll(() => identity.requests).toBeGreaterThan(0);
    await expect.poll(() => state.requests).toBeGreaterThan(0);
    expect([bootstrap.responses, identity.responses, state.responses]).toEqual([0, 0, 0]);
    expect(readWrites).toEqual([]);
    // Confirmed admission revalidates in the background; the composer stays
    // usable and a draft only sends when the operator explicitly submits it.
    expect(sends).toEqual([]);
    await page.locator(".composer .send-button").click();
    await expect(page.locator(".composer-status[role='alert']")).toBeVisible();
    expect(sends).toHaveLength(1);
    expect(sends[0]).toMatchObject({
      text: "Draft while real access is pending",
      expected_incarnation: 1,
    });
    await expect(page.locator(".composer textarea")).toHaveValue("Draft while real access is pending");
    expect(readWrites).toEqual([]);

    bootstrap.release();
    identity.release();
    state.release();
    await expect(page.locator(".composer .send-button")).toBeEnabled();
    await expect(page.locator(".composer textarea")).toHaveValue("Draft while real access is pending");
    await expect.poll(() => conversationStatus(page)).toBe("ready");
    await expect(page.locator(".message-list")).toContainText(MARKER);
    expect(sends).toHaveLength(1);
    await expect(page.locator(".composer textarea")).toHaveValue("Draft while real access is pending");
  } finally {
    session.release();
    bootstrap.release();
    identity.release();
    state.release();
  }
});

admissionTest("verified admission survives transient background state failures but not identity denial", async ({
  daemonFactory, page, completingProvider,
}) => {
  test.setTimeout(60_000);
  const daemon = await daemonFactory({
    webDist: "dist-e2e",
    env: { HOLON_OPENAI_BASE_URL: completingProvider },
  });
  const seed = await test.step("prepare a committed operator message and its persisted snapshot",
    () => seedCommittedOperatorMessage(page, daemon));
  let failures = 0;
  await page.route(STATE_URL, async (route) => {
    failures++;
    await route.fulfill({
      status: 503,
      contentType: "application/json",
      body: JSON.stringify({ error: "temporary state service outage" }),
    });
  });
  const delayed = page.getByText("Agent status refresh is delayed", { exact: false });
  try {
    // Only a real background poll on this still-mounted route may retain
    // admission: no navigation, reload, or explicit retry is involved.
    await expect.poll(() => failures, { timeout: 15_000 }).toBeGreaterThan(0);
    await expect(delayed).toBeVisible({ timeout: 15_000 });
    await expect(page.locator(".composer textarea")).toBeEnabled();
    await expect(page.getByText("Access could not be verified", { exact: false })).toHaveCount(0);
    try {
      await expect(seed.body).toBeVisible();
    } catch (error) {
      await seed.attachRetentionEvidence();
      throw error;
    }

    const recovered = page.waitForResponse(
      (response) => STATE_URL.test(response.url()) && response.status() === 200,
      { timeout: 20_000 },
    );
    await page.unroute(STATE_URL);
    await recovered;
    await expect(delayed).toHaveCount(0, { timeout: 15_000 });
    await expect(page.locator(".composer textarea")).toBeEnabled();
    await expect.poll(() => conversationStatus(page)).toBe("ready");
    await expect(seed.body).toBeVisible();

    let denials = 0;
    await page.route(IDENTITY_URL, async (route) => {
      denials++;
      await route.fulfill({
        status: 403,
        contentType: "application/json",
        body: JSON.stringify({ error: "agent access denied" }),
      });
    });
    await expect.poll(() => denials, { timeout: 15_000 }).toBeGreaterThan(0);
    await expect(page.locator(".composer textarea:enabled")).toHaveCount(0);
    await expect(page.getByText(MARKER, { exact: false })).toHaveCount(0);
  } finally {
    await page.unroute(STATE_URL);
    await page.unroute(IDENTITY_URL);
  }
});
