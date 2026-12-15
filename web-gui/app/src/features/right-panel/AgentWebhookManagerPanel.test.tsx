// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import i18n from "i18next";

import "../../i18n";
import type { AgentSummary, RuntimeConnection } from "../../runtime/types";
import { ClipboardProvider } from "../../components/ClipboardProvider";
import { RightSidePanel } from "./RightSidePanel";
import {
  AgentWebhookManagerPanel,
  AgentWebhooksOverviewSection,
  formatWebhookTimestamp,
  isLoopbackWebhookUrl,
  sanitizeWebhookErrorMessage,
  webhookStatusTone,
} from "./AgentWebhookManagerPanel";

const connectionA: RuntimeConnection = {
  mode: "remote",
  source: "http",
  summary: "remote-a",
  baseUrl: "https://runtime-a.example",
};

const connectionB: RuntimeConnection = {
  mode: "remote",
  source: "http",
  summary: "remote-b",
  baseUrl: "https://runtime-b.example",
};

interface Deferred<T> {
  promise: Promise<T>;
  resolve: (value: T) => void;
  reject: (reason?: unknown) => void;
}

function deferred<T>(): Deferred<T> {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json" },
  });
}

function makeBinding(overrides: Record<string, unknown> = {}) {
  return {
    binding_id: "wh:default",
    webhook_name: "default",
    status: "active",
    generation: 1,
    notify_policy: "coalesced",
    quiet_window_ms: 2000,
    max_hold_ms: 10000,
    token_fingerprint: "iwh_existing_fp1",
    callback_base_url_is_loopback: false,
    gap_detected: false,
    last_error: null,
    created_at: "2026-12-14T11:14:53Z",
    updated_at: "2026-12-14T11:20:00Z",
    ...overrides,
  };
}

function setInputValue(input: HTMLInputElement, value: string) {
  const setter = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, "value")?.set;
  setter?.call(input, value);
  input.dispatchEvent(new Event("input", { bubbles: true }));
}

function findButton(root: ParentNode, text: string): HTMLButtonElement | undefined {
  return Array.from(root.querySelectorAll("button")).find((btn) =>
    btn.textContent?.includes(text),
  );
}

let mountedHosts: Array<{ host: HTMLDivElement; root: Root }> = [];

async function mount(element: React.ReactElement) {
  const host = document.createElement("div");
  document.body.appendChild(host);
  const root = createRoot(host);
  mountedHosts.push({ host, root });
  await act(async () => {
    root.render(element);
  });
  return { host, root };
}

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
});

afterEach(async () => {
  for (const entry of mountedHosts) {
    await act(async () => {
      entry.root.unmount();
    });
    entry.host.remove();
  }
  mountedHosts = [];
  await act(async () => {
    await i18n.changeLanguage("en");
  });
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe("AgentWebhookManagerPanel", () => {
  it("maps status tones, loopback URLs, timestamps, and sanitizes sensitive errors", () => {
    expect(webhookStatusTone("active")).toBe("success");
    expect(webhookStatusTone("revoked")).toBe("danger");
    expect(webhookStatusTone("degraded")).toBe("danger");
    expect(webhookStatusTone("paused")).toBe("warning");
    expect(webhookStatusTone("opening")).toBe("accent");

    expect(isLoopbackWebhookUrl("http://127.0.0.1:7878/api/inbox/webhooks/tok")).toBe(true);
    expect(isLoopbackWebhookUrl("http://localhost:7878/api/inbox/webhooks/tok")).toBe(true);
    expect(isLoopbackWebhookUrl("https://holon.example/api/inbox/webhooks/tok")).toBe(false);

    const validTs = formatWebhookTimestamp("2026-12-14T11:14:53Z");
    expect(validTs.dateTime).toBe("2026-12-14T11:14:53Z");
    expect(validTs.display).not.toBe("—");
    expect(formatWebhookTimestamp(null)).toEqual({ display: "—" });
    expect(formatWebhookTimestamp(undefined)).toEqual({ display: "—" });
    expect(formatWebhookTimestamp("")).toEqual({ display: "—" });
    expect(formatWebhookTimestamp("not-a-timestamp")).toEqual({ display: "—" });
    expect(formatWebhookTimestamp("2026-02-30T11:14:53Z")).toEqual({ display: "—" });

    const leaked = new Error(
      "POST https://host.example/api/inbox/webhooks/iwh_top_secret_99 failed with Bearer tok_abc123 and ?token=xyz",
    );
    const sanitized = sanitizeWebhookErrorMessage(leaked, "fallback", [
      "https://host.example/api/inbox/webhooks/iwh_top_secret_99",
    ]);
    expect(sanitized).not.toContain("iwh_top_secret_99");
    expect(sanitized).not.toContain("tok_abc123");
    expect(sanitized).not.toContain("xyz");
    expect(sanitized).toContain("[redacted]");
  });

  it("lazy-loads AgentWebhooksOverviewSection, enters loading immediately on expand, and distinguishes error from empty", async () => {
    const firstLoad = deferred<Response>();
    let callCount = 0;
    const fetchMock = vi.fn(() => {
      callCount += 1;
      if (callCount === 1) return firstLoad.promise;
      if (callCount === 2) {
        return Promise.resolve(
          jsonResponse({ ok: true, agent_id: "agent-1", callback_base_url_is_loopback: false, items: [] }),
        );
      }
      return Promise.resolve(
        jsonResponse({
          ok: true,
          agent_id: "agent-1",
          callback_base_url_is_loopback: false,
          items: [makeBinding({ binding_id: "wh:1", webhook_name: "deploy-hook", token_fingerprint: "iwh_fp_12345678" })],
        }),
      );
    });
    vi.stubGlobal("fetch", fetchMock);

    const { host } = await mount(
      <AgentWebhooksOverviewSection
        agentId="agent-1"
        connection={connectionA}
        onOpenWebhookManager={vi.fn()}
      />,
    );

    expect(fetchMock).not.toHaveBeenCalled();

    // First expand immediately enters loading and never flashes "none configured".
    const details = host.querySelector<HTMLDetailsElement>("details.collapsible-inspector-card")!;
    await act(async () => {
      details.open = true;
      details.dispatchEvent(new Event("toggle"));
    });
    expect(fetchMock).toHaveBeenCalledTimes(1);
    expect(host.textContent).toContain("Loading");
    expect(host.textContent).not.toContain("No inbox webhooks are configured");

    // Failure shows sanitized error + Retry, never "none configured".
    await act(async () => {
      firstLoad.reject(new Error("failed at https://runtime-a.example/api/inbox/webhooks/iwh_leak_1"));
    });
    expect(host.textContent).toContain("[redacted]");
    expect(host.textContent).not.toContain("iwh_leak_1");
    expect(host.textContent).not.toContain("No inbox webhooks are configured");

    // Retry succeeds with empty list -> now shows "none configured".
    const retryBtn = findButton(host, "Retry")!;
    expect(retryBtn).toBeDefined();
    await act(async () => {
      retryBtn.click();
    });
    expect(host.textContent).toContain("No inbox webhooks are configured");

    // Manual refresh loads items.
    const refreshBtn = findButton(host, "Refresh")!;
    await act(async () => {
      refreshBtn.click();
    });
    expect(host.textContent).toContain("deploy-hook");
    expect(host.textContent).toContain("iwh_fp_12345678");
  });

  it("enters loading immediately on manager mount, preserves error state until retry, and renders valid/missing/invalid timestamps", async () => {
    const initialLoad = deferred<Response>();
    let listCalls = 0;
    const fetchMock = vi.fn(() => {
      listCalls += 1;
      if (listCalls === 1) return initialLoad.promise;
      if (listCalls === 2) {
        return Promise.resolve(
          jsonResponse({ ok: true, agent_id: "agent-1", callback_base_url_is_loopback: false, items: [] }),
        );
      }
      return Promise.resolve(
        jsonResponse({
          ok: true,
          agent_id: "agent-1",
          callback_base_url_is_loopback: false,
          items: [
            makeBinding({
              binding_id: "wh:new",
              webhook_name: "with-ts",
              created_at: "2026-12-14T11:14:53Z",
              updated_at: "2026-12-14T12:30:00Z",
            }),
            makeBinding({
              binding_id: "wh:legacy",
              webhook_name: "legacy-no-ts",
              created_at: undefined,
              updated_at: undefined,
            }),
            makeBinding({
              binding_id: "wh:bad",
              webhook_name: "invalid-ts",
              created_at: "not-a-date",
              updated_at: "2026-02-30T00:00:00Z",
            }),
          ],
        }),
      );
    });
    vi.stubGlobal("fetch", fetchMock);

    const { host } = await mount(
      <AgentWebhookManagerPanel agentId="agent-1" connection={connectionA} />,
    );

    // Before first fetch resolves: loading is shown, empty copy is NOT shown.
    expect(host.textContent).toContain("Loading");
    expect(host.textContent).not.toContain("No inbox webhooks are configured");

    // Reject first fetch with a sensitive token inside the error.
    await act(async () => {
      initialLoad.reject(new Error("upstream failed iwh_secret_err_001"));
    });
    expect(host.textContent).toContain("[redacted]");
    expect(host.textContent).not.toContain("iwh_secret_err_001");
    expect(host.textContent).not.toContain("No inbox webhooks are configured");

    // Retry returns empty -> now shows empty state.
    await act(async () => {
      findButton(host, "Retry")!.click();
    });
    expect(host.textContent).toContain("No inbox webhooks are configured");

    // Refresh loads 3 bindings with valid, missing, and invalid timestamps.
    await act(async () => {
      findButton(host, "Refresh")!.click();
    });
    const cards = Array.from(host.querySelectorAll("section.agent-connector-card"));
    expect(cards).toHaveLength(3);

    const withTsCard = cards.find((c) => c.textContent?.includes("with-ts"))!;
    const createdTime = withTsCard.querySelector('[data-webhook-timestamp="created"] time');
    const updatedTime = withTsCard.querySelector('[data-webhook-timestamp="updated"] time');
    expect(createdTime?.getAttribute("dateTime")).toBe("2026-12-14T11:14:53Z");
    expect(updatedTime?.getAttribute("dateTime")).toBe("2026-12-14T12:30:00Z");

    const legacyCard = cards.find((c) => c.textContent?.includes("legacy-no-ts"))!;
    expect(legacyCard.querySelector('[data-webhook-timestamp="created"]')?.textContent).toBe("—");
    expect(legacyCard.querySelector('[data-webhook-timestamp="updated"]')?.textContent).toBe("—");

    const invalidCard = cards.find((c) => c.textContent?.includes("invalid-ts"))!;
    expect(invalidCard.querySelector('[data-webhook-timestamp="created"]')?.textContent).toBe("—");
    expect(invalidCard.querySelector('[data-webhook-timestamp="updated"]')?.textContent).toBe("—");
  });

  it("distinguishes reused vs freshly issued tokens in EN and ZH-CN without 'shown only once' promises and preserves loopback warnings", async () => {
    let items = [
      makeBinding({
        binding_id: "wh:existing",
        webhook_name: "existing",
        generation: 1,
        token_fingerprint: "iwh_reused_fp001",
        callback_base_url_is_loopback: true,
      }),
    ];

    const fetchMock = vi.fn((input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      const method = init?.method ?? "GET";
      if (url.endsWith("/inbox/webhooks") && method === "GET") {
        return Promise.resolve(
          jsonResponse({ ok: true, agent_id: "agent-1", callback_base_url_is_loopback: true, items }),
        );
      }
      if (url.endsWith("/inbox/webhooks/ensure") && method === "POST") {
        const body = JSON.parse(String(init?.body ?? "{}"));
        if (body.name === "existing") {
          return Promise.resolve(
            jsonResponse({
              ok: true,
              agent_id: "agent-1",
              binding_id: "wh:existing",
              webhook_name: "existing",
              webhook_url: "http://127.0.0.1:7878/api/inbox/webhooks/iwh_reused_token_1",
              status: "active",
              generation: 1,
              token_fingerprint: "iwh_reused_fp001",
              rotated: false,
            }),
          );
        }
        items = [
          ...items,
          makeBinding({
            binding_id: "wh:brandnew",
            webhook_name: body.name,
            generation: 1,
            token_fingerprint: "iwh_issued_fp002",
            callback_base_url_is_loopback: true,
          }),
        ];
        return Promise.resolve(
          jsonResponse({
            ok: true,
            agent_id: "agent-1",
            binding_id: "wh:brandnew",
            webhook_name: body.name,
            webhook_url: "http://127.0.0.1:7878/api/inbox/webhooks/iwh_issued_token_2",
            status: "active",
            generation: 1,
            token_fingerprint: "iwh_issued_fp002",
            rotated: true,
          }),
        );
      }
      return Promise.resolve(jsonResponse({}, 404));
    });
    vi.stubGlobal("fetch", fetchMock);

    const { host } = await mount(
      <AgentWebhookManagerPanel agentId="agent-1" connection={connectionA} />,
    );

    // EN copy removes "shown only once" and preserves loopback warning.
    expect(host.textContent?.toLowerCase()).not.toContain("shown only once");
    expect(host.textContent?.toLowerCase()).not.toContain("one-time");
    expect(host.textContent).toContain("loopback");

    // Submit existing name -> rotated: false -> reused token badge & message + inline loopback warning.
    await act(async () => {
      findButton(host, "Create or update webhook")!.click();
    });
    expect(host.textContent).toContain("not a read-only query");
    await act(async () => {
      setInputValue(host.querySelector<HTMLInputElement>('input[type="text"]')!, "existing");
    });
    await act(async () => {
      host.querySelector("form")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    });
    expect(host.textContent).toContain("Existing token reused");
    expect(host.textContent).toContain("reused its existing token");
    expect(host.textContent).toContain("Loopback URL");
    expect(host.textContent?.toLowerCase()).not.toContain("shown only once");

    // Switch to zh-CN and submit a brand-new name -> rotated: true -> newly issued token badge & message.
    await act(async () => {
      await i18n.changeLanguage("zh-CN");
    });
    expect(host.textContent).not.toContain("仅展示一次");
    expect(host.textContent).not.toContain("仅在创建或轮换时展示一次");
    expect(host.textContent).toContain("不能当作只读查询");

    await act(async () => {
      findButton(host, "创建或更新 Webhook")!.click();
    });
    await act(async () => {
      setInputValue(host.querySelector<HTMLInputElement>('input[type="text"]')!, "brandnew");
    });
    await act(async () => {
      host.querySelector("form")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    });
    expect(host.textContent).toContain("新签发令牌");
    expect(host.textContent).toContain("签发新令牌");
    expect(host.textContent).toContain("本机回环 URL");
    expect(host.textContent).not.toContain("仅展示一次");
  });

  it("enforces synchronous panel-wide mutex for same-frame double clicks, cross-binding mutations, and manual refresh", async () => {
    const rotateDeferred = deferred<Response>();
    const postRotateListDeferred = deferred<Response>();
    let getCount = 0;
    let rotateCalls = 0;
    let revokeCalls = 0;

    const items = [
      makeBinding({ binding_id: "wh:a", webhook_name: "hook-a", generation: 1, token_fingerprint: "iwh_fp_a_1111111" }),
      makeBinding({ binding_id: "wh:b", webhook_name: "hook-b", generation: 1, token_fingerprint: "iwh_fp_b_1111111" }),
    ];

    const fetchMock = vi.fn((input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      const method = init?.method ?? "GET";
      if (url.endsWith("/inbox/webhooks") && method === "GET") {
        getCount += 1;
        if (getCount === 1) {
          return Promise.resolve(
            jsonResponse({ ok: true, agent_id: "agent-1", callback_base_url_is_loopback: false, items }),
          );
        }
        return postRotateListDeferred.promise;
      }
      if (url.endsWith("/inbox/webhooks/rotate") && method === "POST") {
        rotateCalls += 1;
        return rotateDeferred.promise;
      }
      if (url.endsWith("/inbox/webhooks/revoke") && method === "POST") {
        revokeCalls += 1;
        return Promise.resolve(jsonResponse({}, 200));
      }
      return Promise.resolve(jsonResponse({}, 404));
    });
    vi.stubGlobal("fetch", fetchMock);

    const { host } = await mount(
      <AgentWebhookManagerPanel agentId="agent-1" connection={connectionA} />,
    );

    const cardA = Array.from(host.querySelectorAll("section.agent-connector-card")).find((el) =>
      el.textContent?.includes("hook-a"),
    )!;
    const cardB = Array.from(host.querySelectorAll("section.agent-connector-card")).find((el) =>
      el.textContent?.includes("hook-b"),
    )!;

    await act(async () => {
      findButton(cardA, "Rotate")!.click();
    });
    const confirmRotateA = findButton(cardA, "Confirm rotate")!;
    const refreshBtn = findButton(host, "Refresh")!;
    const rotateB = findButton(cardB, "Rotate")!;

    // Same-frame double click on Confirm rotate A + cross-binding click on B + Refresh click.
    await act(async () => {
      confirmRotateA.click();
      confirmRotateA.click();
      rotateB.click();
      refreshBtn.click();
    });

    expect(rotateCalls).toBe(1);
    expect(revokeCalls).toBe(0);
    expect(getCount).toBe(1);
    // All buttons across panel are disabled while mutation is in flight.
    expect(findButton(cardB, "Rotate")!.disabled).toBe(true);
    expect(findButton(cardB, "Revoke")!.disabled).toBe(true);
    expect(findButton(host, "Refresh")!.disabled).toBe(true);
    expect(findButton(host, "Create or update webhook")!.disabled).toBe(true);

    // Resolve rotate write -> post-rotate list refresh starts, mutex MUST STILL be held!
    await act(async () => {
      rotateDeferred.resolve(
        jsonResponse({
          ok: true,
          agent_id: "agent-1",
          binding_id: "wh:a",
          webhook_name: "hook-a",
          webhook_url: "https://runtime-a.example/api/inbox/webhooks/iwh_rot_a_2",
          status: "active",
          generation: 2,
          token_fingerprint: "iwh_fp_a_2222222",
          rotated: true,
        }),
      );
    });
    expect(getCount).toBe(2);
    // Secret card must NOT appear yet before post-rotate list verification completes!
    expect(host.querySelector(".agent-webhook-secret-card")).toBeNull();
    // Mutex still blocks manual refresh & cross-binding operations during post-rotate refresh.
    expect(findButton(host, "Refresh")!.disabled).toBe(true);
    expect(findButton(cardB, "Rotate")!.disabled).toBe(true);

    await act(async () => {
      postRotateListDeferred.resolve(
        jsonResponse({
          ok: true,
          agent_id: "agent-1",
          callback_base_url_is_loopback: false,
          items: [
            makeBinding({ binding_id: "wh:a", webhook_name: "hook-a", generation: 2, token_fingerprint: "iwh_fp_a_2222222" }),
            items[1],
          ],
        }),
      );
    });

    // Now verified secret card appears and mutex is released.
    expect(host.querySelector(".agent-webhook-secret-card")?.textContent).toContain("iwh_rot_a_2");
    expect(findButton(host, "Refresh")!.disabled).toBe(false);
    expect(findButton(cardB, "Rotate")!.disabled).toBe(false);
  });

  it("handles write-succeeded + refresh-failed distinctly, retries only list, and never resurrects discarded secret card", async () => {
    let listCalls = 0;
    let ensureCalls = 0;
    const fetchMock = vi.fn((input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      const method = init?.method ?? "GET";
      if (url.endsWith("/inbox/webhooks") && method === "GET") {
        listCalls += 1;
        if (listCalls === 1) {
          return Promise.resolve(
            jsonResponse({ ok: true, agent_id: "agent-1", callback_base_url_is_loopback: false, items: [] }),
          );
        }
        if (listCalls === 2) {
          return Promise.reject(
            new Error("list timeout while checking https://runtime-a.example/api/inbox/webhooks/iwh_secret_drop"),
          );
        }
        return Promise.resolve(
          jsonResponse({
            ok: true,
            agent_id: "agent-1",
            callback_base_url_is_loopback: false,
            items: [
              makeBinding({
                binding_id: "wh:ci",
                webhook_name: "ci",
                generation: 1,
                token_fingerprint: "iwh_secret_drop0",
              }),
            ],
          }),
        );
      }
      if (url.endsWith("/inbox/webhooks/ensure") && method === "POST") {
        ensureCalls += 1;
        return Promise.resolve(
          jsonResponse({
            ok: true,
            agent_id: "agent-1",
            binding_id: "wh:ci",
            webhook_name: "ci",
            webhook_url: "https://runtime-a.example/api/inbox/webhooks/iwh_secret_drop",
            status: "active",
            generation: 1,
            token_fingerprint: "iwh_secret_drop0",
            rotated: true,
          }),
        );
      }
      return Promise.resolve(jsonResponse({}, 404));
    });
    vi.stubGlobal("fetch", fetchMock);

    const { host } = await mount(
      <AgentWebhookManagerPanel agentId="agent-1" connection={connectionA} />,
    );

    await act(async () => {
      findButton(host, "Create or update webhook")!.click();
    });
    await act(async () => {
      setInputValue(host.querySelector<HTMLInputElement>('input[type="text"]')!, "ci");
    });
    await act(async () => {
      host.querySelector("form")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    });

    expect(ensureCalls).toBe(1);
    expect(listCalls).toBe(2);
    // Dedicated write-succeeded / refresh-failed message, sanitized, no secret card, no "none configured".
    expect(host.textContent).toContain("The change to webhook ci succeeded, but refreshing the webhook list failed");
    expect(host.textContent).not.toContain("iwh_secret_drop");
    expect(host.querySelector(".agent-webhook-secret-card")).toBeNull();
    expect(host.textContent).not.toContain("No inbox webhooks are configured");

    // Clicking Retry ONLY refreshes the list (does NOT replay POST /ensure) and does NOT resurrect secret card.
    await act(async () => {
      findButton(host, "Retry")!.click();
    });
    expect(ensureCalls).toBe(1);
    expect(listCalls).toBe(3);
    expect(host.textContent).toContain("ci");
    expect(host.querySelector(".agent-webhook-secret-card")).toBeNull();
  });

  it("handles ensure/rotate/revoke failures, reactivate flow, and clears old secret card on mutation start", async () => {
    let items = [
      makeBinding({
        binding_id: "wh:ops",
        webhook_name: "ops",
        status: "revoked",
        generation: 2,
        token_fingerprint: "iwh_old_revoked1",
      }),
    ];
    let failRotate = true;
    let failRevoke = true;
    let failEnsure = false;

    const fetchMock = vi.fn((input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      const method = init?.method ?? "GET";
      if (url.endsWith("/inbox/webhooks") && method === "GET") {
        return Promise.resolve(
          jsonResponse({ ok: true, agent_id: "agent-1", callback_base_url_is_loopback: false, items }),
        );
      }
      if (url.endsWith("/inbox/webhooks/ensure") && method === "POST") {
        if (failEnsure) {
          return Promise.resolve(jsonResponse({ ok: false, error: "ensure rejected" }, 403));
        }
        items = [
          makeBinding({
            binding_id: "wh:ops",
            webhook_name: "ops",
            status: "active",
            generation: 3,
            token_fingerprint: "iwh_reactivated3",
          }),
        ];
        return Promise.resolve(
          jsonResponse({
            ok: true,
            agent_id: "agent-1",
            binding_id: "wh:ops",
            webhook_name: "ops",
            webhook_url: "https://runtime-a.example/api/inbox/webhooks/iwh_reactivated3_secret",
            status: "active",
            generation: 3,
            token_fingerprint: "iwh_reactivated3",
            rotated: true,
          }),
        );
      }
      if (url.endsWith("/inbox/webhooks/rotate") && method === "POST") {
        if (failRotate) {
          return Promise.resolve(jsonResponse({ ok: false, error: "rotate failed" }, 500));
        }
      }
      if (url.endsWith("/inbox/webhooks/revoke") && method === "POST") {
        if (failRevoke) {
          return Promise.resolve(jsonResponse({ ok: false, error: "revoke failed" }, 500));
        }
      }
      return Promise.resolve(jsonResponse({}, 404));
    });
    vi.stubGlobal("fetch", fetchMock);

    const { host } = await mount(
      <AgentWebhookManagerPanel agentId="agent-1" connection={connectionA} />,
    );

    // Reactivate revoked webhook succeeds and displays new token URL.
    await act(async () => {
      findButton(host, "Reactivate")!.click();
    });
    expect(host.textContent).toContain("Reactivated webhook ops with a new token");
    expect(host.querySelector(".agent-webhook-secret-card")?.textContent).toContain(
      "iwh_reactivated3_secret",
    );

    // Rotate failure clears the previously revealed secret card immediately and surfaces error.
    await act(async () => {
      findButton(host, "Rotate")!.click();
    });
    await act(async () => {
      findButton(host, "Confirm rotate")!.click();
    });
    expect(host.querySelector(".agent-webhook-secret-card")).toBeNull();
    expect(host.textContent).toContain("rotate failed");

    // Revoke failure surfaces error cleanly.
    await act(async () => {
      findButton(host, "Revoke")!.click();
    });
    await act(async () => {
      findButton(host, "Confirm revoke")!.click();
    });
    expect(host.textContent).toContain("revoke failed");

    // Ensure failure surfaces error cleanly.
    failEnsure = true;
    await act(async () => {
      findButton(host, "Create or update webhook")!.click();
    });
    await act(async () => {
      host.querySelector("form")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    });
    expect(host.textContent).toContain("ensure rejected");
    failRotate = false;
    failRevoke = false;
  });

  it("reconciles revealed card on refresh (retains degraded match, clears external rotate/revoke/missing/failure, blocks copy during refresh, respects dismiss and late copy callbacks)", async () => {
    let currentItems = [
      makeBinding({
        binding_id: "wh:ci",
        webhook_name: "ci",
        status: "active",
        generation: 1,
        token_fingerprint: "iwh_fp_ci_000001",
      }),
    ];
    let pendingRefresh: Deferred<Response> | null = null;
    let failNextList = false;

    const copyDeferred = deferred<void>();
    let copyMode: "pending" | "fail-leak" = "pending";
    const writeText = vi.fn(() => {
      if (copyMode === "pending") return copyDeferred.promise;
      return Promise.reject(
        new Error("clipboard denied for https://runtime-a.example/api/inbox/webhooks/iwh_ci_secret_1"),
      );
    });
    Object.defineProperty(navigator, "clipboard", {
      value: { writeText },
      configurable: true,
    });

    const fetchMock = vi.fn((input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      const method = init?.method ?? "GET";
      if (url.endsWith("/inbox/webhooks") && method === "GET") {
        if (pendingRefresh) return pendingRefresh.promise;
        if (failNextList) {
          failNextList = false;
          return Promise.reject(new Error("refresh failed"));
        }
        return Promise.resolve(
          jsonResponse({ ok: true, agent_id: "agent-1", callback_base_url_is_loopback: false, items: currentItems }),
        );
      }
      if (url.endsWith("/inbox/webhooks/ensure") && method === "POST") {
        return Promise.resolve(
          jsonResponse({
            ok: true,
            agent_id: "agent-1",
            binding_id: "wh:ci",
            webhook_name: "ci",
            webhook_url: "https://runtime-a.example/api/inbox/webhooks/iwh_ci_secret_1",
            status: "active",
            generation: 1,
            token_fingerprint: "iwh_fp_ci_000001",
            rotated: false,
          }),
        );
      }
      return Promise.resolve(jsonResponse({}, 404));
    });
    vi.stubGlobal("fetch", fetchMock);

    const { host } = await mount(
      <AgentWebhookManagerPanel agentId="agent-1" connection={connectionA} />,
    );

    // Ensure to reveal the secret card.
    await act(async () => {
      findButton(host, "Create or update webhook")!.click();
    });
    await act(async () => {
      setInputValue(host.querySelector<HTMLInputElement>('input[type="text"]')!, "ci");
    });
    await act(async () => {
      host.querySelector("form")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    });
    expect(host.querySelector(".agent-webhook-secret-card")).not.toBeNull();

    // Start a clipboard copy, then start a manual Refresh before copy resolves.
    await act(async () => {
      findButton(host.querySelector(".agent-webhook-secret-card")!, "Copy URL")!.click();
    });
    pendingRefresh = deferred<Response>();
    await act(async () => {
      findButton(host, "Refresh")!.click();
    });
    // During refresh, Copy URL button MUST be disabled!
    expect(findButton(host.querySelector(".agent-webhook-secret-card")!, "Copy URL")!.disabled).toBe(true);

    // Late copy resolution from before refresh must NOT flip state to Copied!
    await act(async () => {
      copyDeferred.resolve(undefined);
    });
    expect(host.querySelector(".agent-webhook-secret-card")?.textContent).not.toContain("Copied");

    // Refresh resolves with status="degraded" and same binding/gen/fingerprint -> card MUST be retained!
    currentItems = [
      makeBinding({
        binding_id: "wh:ci",
        webhook_name: "ci",
        status: "degraded",
        generation: 1,
        token_fingerprint: "iwh_fp_ci_000001",
      }),
    ];
    const refreshToResolve = pendingRefresh;
    pendingRefresh = null;
    await act(async () => {
      refreshToResolve.resolve(
        jsonResponse({ ok: true, agent_id: "agent-1", callback_base_url_is_loopback: false, items: currentItems }),
      );
    });
    expect(host.querySelector(".agent-webhook-secret-card")).not.toBeNull();

    // Copy failure shows sanitized error without leaking secret URL/token.
    copyMode = "fail-leak";
    await act(async () => {
      findButton(host.querySelector(".agent-webhook-secret-card")!, "Copy URL")!.click();
    });
    const copyAlert = host.querySelector('[role="alert"]');
    expect(copyAlert?.textContent).toContain("[redacted]");
    expect(copyAlert?.textContent).not.toContain("iwh_ci_secret_1");

    // External CLI rotation (generation changed to 2) -> manual refresh clears revealed card.
    currentItems = [
      makeBinding({
        binding_id: "wh:ci",
        webhook_name: "ci",
        status: "active",
        generation: 2,
        token_fingerprint: "iwh_fp_ci_000002",
      }),
    ];
    await act(async () => {
      findButton(host, "Refresh")!.click();
    });
    expect(host.querySelector(".agent-webhook-secret-card")).toBeNull();

    // External CLI revoke (status becomes revoked) -> manual refresh clears revealed card.
    currentItems = [
      makeBinding({
        binding_id: "wh:ci",
        webhook_name: "ci",
        status: "active",
        generation: 1,
        token_fingerprint: "iwh_fp_ci_000001",
      }),
    ];
    await act(async () => {
      findButton(host, "Create or update webhook")!.click();
    });
    await act(async () => {
      setInputValue(host.querySelector<HTMLInputElement>('input[type="text"]')!, "ci");
    });
    await act(async () => {
      host.querySelector("form")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    });
    expect(host.querySelector(".agent-webhook-secret-card")).not.toBeNull();

    currentItems = [
      makeBinding({
        binding_id: "wh:ci",
        webhook_name: "ci",
        status: "revoked",
        generation: 1,
        token_fingerprint: "iwh_fp_ci_000001",
      }),
    ];
    await act(async () => {
      findButton(host, "Refresh")!.click();
    });
    expect(host.querySelector(".agent-webhook-secret-card")).toBeNull();

    // Binding disappears externally -> manual refresh clears revealed card.
    currentItems = [
      makeBinding({
        binding_id: "wh:ci",
        webhook_name: "ci",
        status: "active",
        generation: 1,
        token_fingerprint: "iwh_fp_ci_000001",
      }),
    ];
    await act(async () => {
      findButton(host, "Create or update webhook")!.click();
    });
    await act(async () => {
      setInputValue(host.querySelector<HTMLInputElement>('input[type="text"]')!, "ci");
    });
    await act(async () => {
      host.querySelector("form")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    });
    expect(host.querySelector(".agent-webhook-secret-card")).not.toBeNull();

    currentItems = [];
    await act(async () => {
      findButton(host, "Refresh")!.click();
    });
    expect(host.querySelector(".agent-webhook-secret-card")).toBeNull();

    // Re-reveal with matching gen 1, then test Dismiss while manual refresh is in-flight -> never resurrects!
    currentItems = [
      makeBinding({
        binding_id: "wh:ci",
        webhook_name: "ci",
        status: "active",
        generation: 1,
        token_fingerprint: "iwh_fp_ci_000001",
      }),
    ];
    await act(async () => {
      findButton(host, "Create or update webhook")!.click();
    });
    await act(async () => {
      setInputValue(host.querySelector<HTMLInputElement>('input[type="text"]')!, "ci");
    });
    await act(async () => {
      host.querySelector("form")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    });
    expect(host.querySelector(".agent-webhook-secret-card")).not.toBeNull();

    pendingRefresh = deferred<Response>();
    await act(async () => {
      findButton(host, "Refresh")!.click();
    });
    // Dismiss while refresh is in-flight.
    const dismissBtn = host.querySelector<HTMLButtonElement>(".agent-webhook-dismiss")!;
    await act(async () => {
      dismissBtn.click();
    });
    expect(host.querySelector(".agent-webhook-secret-card")).toBeNull();

    const dismissRefresh = pendingRefresh;
    pendingRefresh = null;
    await act(async () => {
      dismissRefresh.resolve(
        jsonResponse({ ok: true, agent_id: "agent-1", callback_base_url_is_loopback: false, items: currentItems }),
      );
    });
    // Card MUST NOT resurrect!
    expect(host.querySelector(".agent-webhook-secret-card")).toBeNull();

    // Re-reveal, then test refresh failure clears card!
    await act(async () => {
      findButton(host, "Create or update webhook")!.click();
    });
    await act(async () => {
      setInputValue(host.querySelector<HTMLInputElement>('input[type="text"]')!, "ci");
    });
    await act(async () => {
      host.querySelector("form")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    });
    expect(host.querySelector(".agent-webhook-secret-card")).not.toBeNull();

    failNextList = true;
    await act(async () => {
      findButton(host, "Refresh")!.click();
    });
    expect(host.querySelector(".agent-webhook-secret-card")).toBeNull();
    expect(host.textContent).toContain("refresh failed");
  });

  it("isolates state across agent switches, same-agent connection switches, out-of-order responses, stale finally, and unmount", async () => {
    const connAList2 = deferred<Response>();
    const connBList1 = deferred<Response>();
    const agent2List1 = deferred<Response>();
    let connAListCalls = 0;

    const fetchMock = vi.fn((input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      const method = init?.method ?? "GET";
      if (url.startsWith("https://runtime-a.example") && url.endsWith("/agents/agent-1/inbox/webhooks") && method === "GET") {
        connAListCalls += 1;
        if (connAListCalls <= 2) {
          return Promise.resolve(
            jsonResponse({
              ok: true,
              agent_id: "agent-1",
              callback_base_url_is_loopback: false,
              items: [makeBinding({ binding_id: "wh:conn-a", webhook_name: "conn-a-hook", token_fingerprint: "iwh_fp_conna_001" })],
            }),
          );
        }
        return connAList2.promise;
      }
      if (url.startsWith("https://runtime-a.example") && url.endsWith("/agents/agent-1/inbox/webhooks/ensure") && method === "POST") {
        return Promise.resolve(
          jsonResponse({
            ok: true,
            agent_id: "agent-1",
            binding_id: "wh:conn-a",
            webhook_name: "conn-a-hook",
            webhook_url: "https://runtime-a.example/api/inbox/webhooks/iwh_secret_conn_a",
            status: "active",
            generation: 1,
            token_fingerprint: "iwh_fp_conna_001",
            rotated: false,
          }),
        );
      }
      if (url.startsWith("https://runtime-b.example") && url.endsWith("/agents/agent-1/inbox/webhooks") && method === "GET") {
        return connBList1.promise;
      }
      if (url.startsWith("https://runtime-b.example") && url.endsWith("/agents/agent-2/inbox/webhooks") && method === "GET") {
        return agent2List1.promise;
      }
      return Promise.resolve(jsonResponse({}, 404));
    });
    vi.stubGlobal("fetch", fetchMock);

    const { host, root } = await mount(
      <AgentWebhookManagerPanel agentId="agent-1" connection={connectionA} />,
    );

    // Reveal a secret URL on connectionA / agent-1.
    await act(async () => {
      findButton(host, "Create or update webhook")!.click();
    });
    await act(async () => {
      setInputValue(host.querySelector<HTMLInputElement>('input[type="text"]')!, "conn-a-hook");
    });
    await act(async () => {
      host.querySelector("form")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    });
    expect(host.querySelector(".agent-webhook-secret-card")?.textContent).toContain("iwh_secret_conn_a");

    // Trigger a slow manual Refresh on connectionA / agent-1.
    await act(async () => {
      findButton(host, "Refresh")!.click();
    });

    // Switch to connectionB with the SAME agentId ("agent-1")!
    await act(async () => {
      root.render(<AgentWebhookManagerPanel agentId="agent-1" connection={connectionB} />);
    });

    // Old secret card and old bindings MUST be cleared immediately, and new scope is loading.
    expect(host.querySelector(".agent-webhook-secret-card")).toBeNull();
    expect(host.textContent).not.toContain("conn-a-hook");
    expect(host.textContent).not.toContain("iwh_secret_conn_a");
    expect(host.textContent).toContain("Loading");
    expect(findButton(host, "Refresh")!.disabled).toBe(true);

    // Stale error + finally from connectionA's in-flight refresh MUST NOT overwrite connectionB's loading/lock!
    await act(async () => {
      connAList2.reject(new Error("stale conn-a error"));
    });
    expect(host.textContent).not.toContain("stale conn-a error");
    expect(host.textContent).toContain("Loading");
    expect(findButton(host, "Refresh")!.disabled).toBe(true);

    // Switch to agent-2 on connectionB before connectionB/agent-1 resolves.
    await act(async () => {
      root.render(<AgentWebhookManagerPanel agentId="agent-2" connection={connectionB} />);
    });

    // Stale success + finally from connectionB/agent-1 MUST NOT overwrite agent-2!
    await act(async () => {
      connBList1.resolve(
        jsonResponse({
          ok: true,
          agent_id: "agent-1",
          callback_base_url_is_loopback: false,
          items: [makeBinding({ binding_id: "wh:b1", webhook_name: "wrong-agent-hook" })],
        }),
      );
    });
    expect(host.textContent).not.toContain("wrong-agent-hook");
    expect(host.textContent).toContain("Loading");

    // Resolve agent-2's list.
    await act(async () => {
      agent2List1.resolve(
        jsonResponse({
          ok: true,
          agent_id: "agent-2",
          callback_base_url_is_loopback: false,
          items: [makeBinding({ binding_id: "wh:b2", webhook_name: "agent2-hook" })],
        }),
      );
    });
    expect(host.textContent).toContain("agent2-hook");
    expect(host.textContent).not.toContain("wrong-agent-hook");
    expect(host.querySelector(".agent-webhook-secret-card")).toBeNull();

    // Unmount cleanly while a refresh is in-flight.
    const unmountRefresh = deferred<Response>();
    fetchMock.mockImplementationOnce(() => unmountRefresh.promise);
    await act(async () => {
      findButton(host, "Refresh")!.click();
    });
    await act(async () => {
      root.unmount();
    });
    await act(async () => {
      unmountRefresh.resolve(
        jsonResponse({ ok: true, agent_id: "agent-2", callback_base_url_is_loopback: false, items: [] }),
      );
    });
  });

  it("resets RightSidePanel webhook manager view when switching connections for the same agent and loads new session data on reopen", async () => {
    const fetchMock = vi.fn((input: RequestInfo | URL) => {
      const url = String(input);
      if (url.startsWith("https://runtime-a.example")) {
        return Promise.resolve(
          jsonResponse({
            ok: true,
            agent_id: "agent-1",
            callback_base_url_is_loopback: false,
            items: [makeBinding({ binding_id: "wh:a", webhook_name: "conn-a-only" })],
          }),
        );
      }
      return Promise.resolve(
        jsonResponse({
          ok: true,
          agent_id: "agent-1",
          callback_base_url_is_loopback: false,
          items: [makeBinding({ binding_id: "wh:b", webhook_name: "conn-b-only" })],
        }),
      );
    });
    vi.stubGlobal("fetch", fetchMock);

    const agent: AgentSummary = {
      id: "agent-1",
      incarnation: 1,
      badge: "A",
      profile: "",
      lifecycle: "idle",
      focusSummary: "",
      workspace: "/tmp/ws",
      attention: "",
      model: "test-model",
      footer: "",
      subtitle: "",
      lastBrief: "",
      lastTurnTime: "",
      pending: 0,
      activeTaskCount: 0,
      waitingCount: 0,
      posture: "idle",
      postureReason: "",
    };

    const panelProps = {
      agent,
      open: true,
      mode: "normal" as const,
      full: false,
      width: 360,
      onResize: vi.fn(),
      onToggleMode: vi.fn(),
      onOpenWorkItemDetail: vi.fn(),
      onOpenTask: vi.fn(),
      onRefreshAgentSkills: vi.fn(),
      onRefreshAvailableSkills: vi.fn(),
      onEnableAgentSkill: vi.fn(),
      onDisableAgentSkill: vi.fn(),
      onOpenSkill: vi.fn(),
      onShowAgentOverview: vi.fn(),
      onNavigateBack: vi.fn(),
      onSelectView: vi.fn(),
      onBrowseFiles: vi.fn(),
      onClose: vi.fn(),
    };

    const { host, root } = await mount(
      <ClipboardProvider>
        <RightSidePanel {...panelProps} connection={connectionA} />
      </ClipboardProvider>,
    );

    // Open webhook manager from overview section.
    const manageBtn = findButton(host, "Manage webhooks")!;
    expect(manageBtn).toBeDefined();
    await act(async () => {
      manageBtn.click();
    });
    expect(host.textContent).toContain("Inbox webhooks");
    expect(host.textContent).toContain("conn-a-only");
    expect(findButton(host, "Create or update webhook")).toBeDefined();

    // Switch connection while agent.id stays "agent-1" -> webhook manager closes/resets.
    await act(async () => {
      root.render(
        <ClipboardProvider>
          <RightSidePanel {...panelProps} connection={connectionB} />
        </ClipboardProvider>,
      );
    });
    expect(findButton(host, "Create or update webhook")).toBeUndefined();
    expect(findButton(host, "Manage webhooks")).toBeDefined();

    // Reopen webhook manager on connectionB -> loads connectionB's bindings, never connectionA's.
    await act(async () => {
      findButton(host, "Manage webhooks")!.click();
    });
    expect(host.textContent).toContain("conn-b-only");
    expect(host.textContent).not.toContain("conn-a-only");
  });

  it("hides unverified secret on post-write list mismatch and ignores late copy rejection after dismiss", async () => {
    let listCalls = 0;
    const lateCopyReject = deferred<void>();
    Object.defineProperty(navigator, "clipboard", {
      value: { writeText: vi.fn(() => lateCopyReject.promise) },
      configurable: true,
    });

    const fetchMock = vi.fn((input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      const method = init?.method ?? "GET";
      if (url.endsWith("/inbox/webhooks") && method === "GET") {
        listCalls += 1;
        if (listCalls === 1) {
          return Promise.resolve(
            jsonResponse({
              ok: true,
              agent_id: "agent-1",
              callback_base_url_is_loopback: false,
              items: [makeBinding({ binding_id: "wh:race", webhook_name: "race", generation: 1, token_fingerprint: "iwh_fp_race_0001" })],
            }),
          );
        }
        if (listCalls === 2) {
          // Concurrent external rotation bumped generation to 3 before our list read.
          return Promise.resolve(
            jsonResponse({
              ok: true,
              agent_id: "agent-1",
              callback_base_url_is_loopback: false,
              items: [makeBinding({ binding_id: "wh:race", webhook_name: "race", generation: 3, token_fingerprint: "iwh_fp_race_0003" })],
            }),
          );
        }
        return Promise.resolve(
          jsonResponse({
            ok: true,
            agent_id: "agent-1",
            callback_base_url_is_loopback: false,
            items: [makeBinding({ binding_id: "wh:race", webhook_name: "race", generation: 4, token_fingerprint: "iwh_fp_race_0004" })],
          }),
        );
      }
      if (url.endsWith("/inbox/webhooks/rotate") && method === "POST") {
        const gen = listCalls === 1 ? 2 : 4;
        const fp = gen === 2 ? "iwh_fp_race_0002" : "iwh_fp_race_0004";
        return Promise.resolve(
          jsonResponse({
            ok: true,
            agent_id: "agent-1",
            binding_id: "wh:race",
            webhook_name: "race",
            webhook_url: `https://runtime-a.example/api/inbox/webhooks/iwh_race_secret_${gen}`,
            status: "active",
            generation: gen,
            token_fingerprint: fp,
            rotated: true,
          }),
        );
      }
      return Promise.resolve(jsonResponse({}, 404));
    });
    vi.stubGlobal("fetch", fetchMock);

    const { host } = await mount(
      <AgentWebhookManagerPanel agentId="agent-1" connection={connectionA} />,
    );

    // First rotate returns gen 2, but post-rotate list has gen 3 -> secret card MUST stay hidden.
    await act(async () => {
      findButton(host, "Rotate")!.click();
    });
    await act(async () => {
      findButton(host, "Confirm rotate")!.click();
    });
    expect(host.querySelector(".agent-webhook-secret-card")).toBeNull();
    expect(host.textContent).not.toContain("iwh_race_secret_2");
    expect(host.textContent).toContain("no longer matches the latest server state");

    // Second rotate returns gen 4 matching list gen 4 -> card appears.
    await act(async () => {
      findButton(host, "Rotate")!.click();
    });
    await act(async () => {
      findButton(host, "Confirm rotate")!.click();
    });
    const secretCard = host.querySelector(".agent-webhook-secret-card")!;
    expect(secretCard).not.toBeNull();

    // Start copy, dismiss card before clipboard rejects -> late rejection MUST NOT render actionError!
    await act(async () => {
      findButton(secretCard, "Copy URL")!.click();
    });
    await act(async () => {
      host.querySelector<HTMLButtonElement>(".agent-webhook-dismiss")!.click();
    });
    await act(async () => {
      lateCopyReject.reject(new Error("late clipboard error"));
    });
    expect(host.querySelector('[role="alert"]')).toBeNull();
  });

  it("clears AgentWebhooksOverviewSection state immediately when switching connection for the same agent", async () => {
    const connBDeferred = deferred<Response>();
    const connARefreshDeferred = deferred<Response>();
    let connACalls = 0;

    const fetchMock = vi.fn((input: RequestInfo | URL) => {
      const url = String(input);
      if (url.startsWith("https://runtime-a.example")) {
        connACalls += 1;
        if (connACalls === 1) {
          return Promise.resolve(
            jsonResponse({
              ok: true,
              agent_id: "agent-1",
              callback_base_url_is_loopback: false,
              items: [makeBinding({ binding_id: "wh:a", webhook_name: "alpha-hook" })],
            }),
          );
        }
        return connARefreshDeferred.promise;
      }
      return connBDeferred.promise;
    });
    vi.stubGlobal("fetch", fetchMock);

    const { host, root } = await mount(
      <AgentWebhooksOverviewSection
        agentId="agent-1"
        connection={connectionA}
        onOpenWebhookManager={vi.fn()}
      />,
    );

    const details = host.querySelector<HTMLDetailsElement>("details.collapsible-inspector-card")!;
    await act(async () => {
      details.open = true;
      details.dispatchEvent(new Event("toggle"));
    });
    expect(host.textContent).toContain("alpha-hook");

    // Start slow refresh on connectionA, then switch to connectionB with the same agentId.
    await act(async () => {
      findButton(host, "Refresh")!.click();
    });
    await act(async () => {
      root.render(
        <AgentWebhooksOverviewSection
          agentId="agent-1"
          connection={connectionB}
          onOpenWebhookManager={vi.fn()}
        />,
      );
    });
    expect(host.textContent).not.toContain("alpha-hook");
    expect(host.textContent).toContain("Loading");

    // Stale error + finally from connectionA must not overwrite connectionB.
    await act(async () => {
      connARefreshDeferred.reject(new Error("stale connA overview error"));
    });
    expect(host.textContent).not.toContain("stale connA overview error");
    expect(host.textContent).toContain("Loading");

    await act(async () => {
      connBDeferred.resolve(
        jsonResponse({
          ok: true,
          agent_id: "agent-1",
          callback_base_url_is_loopback: false,
          items: [makeBinding({ binding_id: "wh:b", webhook_name: "beta-hook" })],
        }),
      );
    });
    expect(host.textContent).toContain("beta-hook");
    expect(host.textContent).not.toContain("alpha-hook");
  });

  it("preserves revealed secret card and in-flight write result across UI language switches without refetching", async () => {
    let items = [
      makeBinding({
        binding_id: "wh:lang",
        webhook_name: "lang-hook",
        generation: 1,
        token_fingerprint: "iwh_fp_lang_0001",
      }),
    ];
    let listCalls = 0;
    const rotateDeferred = deferred<Response>();

    const fetchMock = vi.fn((input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      const method = init?.method ?? "GET";
      if (url.endsWith("/inbox/webhooks") && method === "GET") {
        listCalls += 1;
        return Promise.resolve(
          jsonResponse({ ok: true, agent_id: "agent-1", callback_base_url_is_loopback: false, items }),
        );
      }
      if (url.endsWith("/inbox/webhooks/ensure") && method === "POST") {
        return Promise.resolve(
          jsonResponse({
            ok: true,
            agent_id: "agent-1",
            binding_id: "wh:lang",
            webhook_name: "lang-hook",
            webhook_url: "https://runtime-a.example/api/inbox/webhooks/iwh_lang_secret_1",
            status: "active",
            generation: 1,
            token_fingerprint: "iwh_fp_lang_0001",
            rotated: false,
          }),
        );
      }
      if (url.endsWith("/inbox/webhooks/rotate") && method === "POST") {
        return rotateDeferred.promise;
      }
      return Promise.resolve(jsonResponse({}, 404));
    });
    vi.stubGlobal("fetch", fetchMock);

    const { host } = await mount(
      <AgentWebhookManagerPanel agentId="agent-1" connection={connectionA} />,
    );
    expect(listCalls).toBe(1);

    // Reveal URL via ensure.
    await act(async () => {
      findButton(host, "Create or update webhook")!.click();
    });
    await act(async () => {
      setInputValue(host.querySelector<HTMLInputElement>('input[type="text"]')!, "lang-hook");
    });
    await act(async () => {
      host.querySelector("form")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    });
    expect(listCalls).toBe(2);
    expect(host.querySelector(".agent-webhook-secret-card")?.textContent).toContain("iwh_lang_secret_1");

    // Switching language while a secret card is shown MUST NOT reset state or refetch the list.
    await act(async () => {
      await i18n.changeLanguage("zh-CN");
    });
    expect(listCalls).toBe(2);
    expect(host.querySelector(".agent-webhook-secret-card")?.textContent).toContain("iwh_lang_secret_1");
    expect(host.querySelector(".agent-webhook-secret-card")?.textContent).toContain("复用现有令牌");

    // Start a rotate mutation, then switch language back to EN while the rotate is still in-flight!
    await act(async () => {
      findButton(host, "轮换")!.click();
    });
    await act(async () => {
      findButton(host, "确认轮换")!.click();
    });
    await act(async () => {
      await i18n.changeLanguage("en");
    });
    // No extra list fetch caused by language switch.
    expect(listCalls).toBe(2);

    // Resolve rotate + post-rotate list: the in-flight write result MUST NOT be dropped!
    items = [
      makeBinding({
        binding_id: "wh:lang",
        webhook_name: "lang-hook",
        generation: 2,
        token_fingerprint: "iwh_fp_lang_0002",
      }),
    ];
    await act(async () => {
      rotateDeferred.resolve(
        jsonResponse({
          ok: true,
          agent_id: "agent-1",
          binding_id: "wh:lang",
          webhook_name: "lang-hook",
          webhook_url: "https://runtime-a.example/api/inbox/webhooks/iwh_lang_secret_2",
          status: "active",
          generation: 2,
          token_fingerprint: "iwh_fp_lang_0002",
          rotated: true,
        }),
      );
    });
    expect(listCalls).toBe(3);
    expect(host.querySelector(".agent-webhook-secret-card")?.textContent).toContain("iwh_lang_secret_2");
    expect(host.textContent).toContain("Rotated webhook lang-hook and issued a new token (gen 2).");
  });

  it("does not trigger redundant overview fetches on UI language switch", async () => {
    let calls = 0;
    const fetchMock = vi.fn(() => {
      calls += 1;
      return Promise.resolve(
        jsonResponse({
          ok: true,
          agent_id: "agent-1",
          callback_base_url_is_loopback: false,
          items: [makeBinding({ binding_id: "wh:ov", webhook_name: "ov-hook" })],
        }),
      );
    });
    vi.stubGlobal("fetch", fetchMock);

    const { host } = await mount(
      <AgentWebhooksOverviewSection
        agentId="agent-1"
        connection={connectionA}
        onOpenWebhookManager={vi.fn()}
      />,
    );
    const details = host.querySelector<HTMLDetailsElement>("details.collapsible-inspector-card")!;
    await act(async () => {
      details.open = true;
      details.dispatchEvent(new Event("toggle"));
    });
    expect(calls).toBe(1);

    await act(async () => {
      await i18n.changeLanguage("zh-CN");
    });
    expect(calls).toBe(1);
    expect(host.textContent).toContain("ov-hook");
  });

  it("covers successful clipboard copy, revoke success flow, and clearing stale pendingConfirm on refresh", async () => {
    let items = [
      makeBinding({
        binding_id: "wh:live",
        webhook_name: "live-hook",
        status: "active",
        generation: 1,
        token_fingerprint: "iwh_fp_live_0001",
      }),
    ];
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, "clipboard", {
      value: { writeText },
      configurable: true,
    });

    const fetchMock = vi.fn((input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      const method = init?.method ?? "GET";
      if (url.endsWith("/inbox/webhooks") && method === "GET") {
        return Promise.resolve(
          jsonResponse({ ok: true, agent_id: "agent-1", callback_base_url_is_loopback: false, items }),
        );
      }
      if (url.endsWith("/inbox/webhooks/ensure") && method === "POST") {
        return Promise.resolve(
          jsonResponse({
            ok: true,
            agent_id: "agent-1",
            binding_id: "wh:live",
            webhook_name: "live-hook",
            webhook_url: "https://runtime-a.example/api/inbox/webhooks/iwh_live_secret_1",
            status: "active",
            generation: 1,
            token_fingerprint: "iwh_fp_live_0001",
            rotated: false,
          }),
        );
      }
      if (url.endsWith("/inbox/webhooks/revoke") && method === "POST") {
        items = [
          makeBinding({
            binding_id: "wh:live",
            webhook_name: "live-hook",
            status: "revoked",
            generation: 2,
            token_fingerprint: "iwh_fp_live_0001",
          }),
        ];
        return Promise.resolve(
          jsonResponse({
            ok: true,
            agent_id: "agent-1",
            binding_id: "wh:live",
            webhook_name: "live-hook",
            status: "revoked",
            generation: 2,
          }),
        );
      }
      return Promise.resolve(jsonResponse({}, 404));
    });
    vi.stubGlobal("fetch", fetchMock);

    const { host } = await mount(
      <AgentWebhookManagerPanel agentId="agent-1" connection={connectionA} />,
    );

    // Reveal URL and copy successfully.
    await act(async () => {
      findButton(host, "Create or update webhook")!.click();
    });
    await act(async () => {
      setInputValue(host.querySelector<HTMLInputElement>('input[type="text"]')!, "live-hook");
    });
    await act(async () => {
      host.querySelector("form")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    });
    const secretCard = host.querySelector(".agent-webhook-secret-card")!;
    await act(async () => {
      findButton(secretCard, "Copy URL")!.click();
    });
    expect(writeText).toHaveBeenCalledWith(
      "https://runtime-a.example/api/inbox/webhooks/iwh_live_secret_1",
    );
    expect(secretCard.textContent).toContain("Copied");

    // Open Rotate confirm, then simulate external revoke + manual Refresh -> stale confirm MUST clear!
    await act(async () => {
      findButton(host, "Rotate")!.click();
    });
    expect(findButton(host, "Confirm rotate")).toBeDefined();

    items = [
      makeBinding({
        binding_id: "wh:live",
        webhook_name: "live-hook",
        status: "revoked",
        generation: 2,
        token_fingerprint: "iwh_fp_live_0001",
      }),
    ];
    await act(async () => {
      findButton(host, "Refresh")!.click();
    });
    expect(findButton(host, "Confirm rotate")).toBeUndefined();
    expect(findButton(host, "Reactivate")).toBeDefined();

    // Reset back to active and test the full Revoke success flow.
    items = [
      makeBinding({
        binding_id: "wh:live",
        webhook_name: "live-hook",
        status: "active",
        generation: 1,
        token_fingerprint: "iwh_fp_live_0001",
      }),
    ];
    await act(async () => {
      findButton(host, "Refresh")!.click();
    });
    await act(async () => {
      findButton(host, "Revoke")!.click();
    });
    await act(async () => {
      findButton(host, "Confirm revoke")!.click();
    });
    expect(host.querySelector(".agent-webhook-secret-card")).toBeNull();
    expect(host.textContent).toContain("Revoked webhook live-hook.");
    expect(host.textContent).toContain("revoked");
    expect(findButton(host, "Reactivate")).toBeDefined();
  });
});
