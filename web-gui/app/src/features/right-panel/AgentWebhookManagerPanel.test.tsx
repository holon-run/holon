// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, describe, expect, it, vi } from "vitest";

import "../../i18n";
import type { RuntimeConnection } from "../../runtime/types";
import {
  AgentWebhookManagerPanel,
  AgentWebhooksOverviewSection,
  isLoopbackWebhookUrl,
  webhookStatusTone,
} from "./AgentWebhookManagerPanel";

const connection: RuntimeConnection = {
  mode: "remote",
  source: "http",
  summary: "remote",
  baseUrl: "https://runtime.example",
};

afterEach(() => {
  vi.unstubAllGlobals();
});

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json" },
  });
}

describe("AgentWebhookManagerPanel", () => {
  it("maps webhook status tones and detects loopback URLs", () => {
    expect(webhookStatusTone("active")).toBe("success");
    expect(webhookStatusTone("revoked")).toBe("danger");
    expect(webhookStatusTone("degraded")).toBe("danger");
    expect(webhookStatusTone("paused")).toBe("warning");
    expect(webhookStatusTone("opening")).toBe("accent");

    expect(isLoopbackWebhookUrl("http://127.0.0.1:7878/api/inbox/webhooks/tok")).toBe(true);
    expect(isLoopbackWebhookUrl("http://localhost:7878/api/inbox/webhooks/tok")).toBe(true);
    expect(isLoopbackWebhookUrl("https://holon.example/api/inbox/webhooks/tok")).toBe(false);
  });

  it("lazy-loads AgentWebhooksOverviewSection only when expanded", async () => {
    const fetchMock = vi.fn((input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith("/api/control/agents/agent-1/inbox/webhooks")) {
        return Promise.resolve(
          jsonResponse({
            ok: true,
            agent_id: "agent-1",
            callback_base_url_is_loopback: false,
            items: [
              {
                binding_id: "wh:1",
                webhook_name: "deploy-hook",
                status: "active",
                generation: 1,
                notify_policy: "coalesced",
                quiet_window_ms: 2000,
                max_hold_ms: 10000,
                token_fingerprint: "iwh_fp_12345678",
                callback_base_url_is_loopback: false,
                gap_detected: false,
                last_error: null,
              },
            ],
          }),
        );
      }
      return Promise.resolve(jsonResponse({}, 404));
    });
    vi.stubGlobal("fetch", fetchMock);

    const host = document.createElement("div");
    document.body.appendChild(host);
    const root = createRoot(host);
    const onOpenManager = vi.fn();

    await act(async () => {
      root.render(
        <AgentWebhooksOverviewSection
          agentId="agent-1"
          connection={connection}
          onOpenWebhookManager={onOpenManager}
        />,
      );
    });

    // Collapsed card must make zero requests on mount.
    expect(fetchMock).not.toHaveBeenCalled();

    const details = host.querySelector<HTMLDetailsElement>("details.collapsible-inspector-card");
    expect(details).not.toBeNull();
    await act(async () => {
      details!.open = true;
      details!.dispatchEvent(new Event("toggle"));
    });

    expect(fetchMock).toHaveBeenCalledTimes(1);
    expect(host.textContent).toContain("deploy-hook");
    expect(host.textContent).toContain("iwh_fp_12345678");

    await act(async () => {
      root.unmount();
    });
    host.remove();
  });

  it("supports creating, copying one-time URL, rotating, and revoking inbox webhooks", async () => {
    let items = [
      {
        binding_id: "wh:default",
        webhook_name: "default",
        status: "active",
        generation: 1,
        notify_policy: "coalesced",
        quiet_window_ms: 2000,
        max_hold_ms: 10000,
        token_fingerprint: "iwh_existing_fp1",
        callback_base_url_is_loopback: true,
        gap_detected: false,
        last_error: null,
      },
    ];

    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, "clipboard", {
      value: { writeText },
      configurable: true,
    });

    const fetchMock = vi.fn((input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      const method = init?.method ?? "GET";
      if (url.endsWith("/api/control/agents/agent-1/inbox/webhooks") && method === "GET") {
        return Promise.resolve(
          jsonResponse({
            ok: true,
            agent_id: "agent-1",
            callback_base_url_is_loopback: true,
            items,
          }),
        );
      }
      if (url.endsWith("/api/control/agents/agent-1/inbox/webhooks/ensure") && method === "POST") {
        const body = JSON.parse(String(init?.body ?? "{}"));
        items = [
          ...items,
          {
            binding_id: "wh:ci",
            webhook_name: body.name ?? "default",
            status: "active",
            generation: 1,
            notify_policy: body.policy ?? "coalesced",
            quiet_window_ms: body.quiet_window_ms ?? 2000,
            max_hold_ms: body.max_hold_ms ?? 10000,
            token_fingerprint: "iwh_created_fp01",
            callback_base_url_is_loopback: true,
            gap_detected: false,
            last_error: null,
          },
        ];
        return Promise.resolve(
          jsonResponse({
            ok: true,
            agent_id: "agent-1",
            binding_id: "wh:ci",
            webhook_name: body.name ?? "default",
            webhook_url: "http://127.0.0.1:7878/api/inbox/webhooks/iwh_one_time_secret_1",
            status: "active",
            generation: 1,
            token_fingerprint: "iwh_created_fp01",
            rotated: false,
          }),
        );
      }
      if (url.endsWith("/api/control/agents/agent-1/inbox/webhooks/rotate") && method === "POST") {
        const body = JSON.parse(String(init?.body ?? "{}"));
        items = items.map((item) =>
          item.webhook_name === body.name
            ? { ...item, generation: item.generation + 1, token_fingerprint: "iwh_rotated_fp02" }
            : item,
        );
        return Promise.resolve(
          jsonResponse({
            ok: true,
            agent_id: "agent-1",
            binding_id: "wh:ci",
            webhook_name: body.name,
            webhook_url: "http://127.0.0.1:7878/api/inbox/webhooks/iwh_rotated_secret_2",
            status: "active",
            generation: 2,
            token_fingerprint: "iwh_rotated_fp02",
            rotated: true,
          }),
        );
      }
      if (url.endsWith("/api/control/agents/agent-1/inbox/webhooks/revoke") && method === "POST") {
        const body = JSON.parse(String(init?.body ?? "{}"));
        items = items.map((item) =>
          item.webhook_name === body.name
            ? { ...item, status: "revoked", generation: item.generation + 1 }
            : item,
        );
        return Promise.resolve(
          jsonResponse({
            ok: true,
            agent_id: "agent-1",
            binding_id: "wh:ci",
            webhook_name: body.name,
            status: "revoked",
            generation: 3,
          }),
        );
      }
      return Promise.resolve(jsonResponse({}, 404));
    });
    vi.stubGlobal("fetch", fetchMock);

    const host = document.createElement("div");
    document.body.appendChild(host);
    const root = createRoot(host);

    await act(async () => {
      root.render(<AgentWebhookManagerPanel agentId="agent-1" connection={connection} />);
    });

    // Initial list displays fingerprint and loopback warning, never a secret URL.
    expect(host.textContent).toContain("default");
    expect(host.textContent).toContain("iwh_existing_fp1");
    expect(host.textContent).toContain("loopback");
    expect(host.querySelector(".agent-webhook-secret-card")).toBeNull();

    // Open create form and submit new webhook.
    const createToggle = Array.from(host.querySelectorAll("button")).find((btn) =>
      btn.textContent?.includes("New webhook"),
    );
    expect(createToggle).toBeDefined();
    await act(async () => {
      createToggle!.click();
    });

    const nameInput = host.querySelector<HTMLInputElement>('input[type="text"]');
    expect(nameInput).not.toBeNull();
    await act(async () => {
      const setter = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, "value")?.set;
      setter?.call(nameInput, "ci-alerts");
      nameInput!.dispatchEvent(new Event("input", { bubbles: true }));
    });

    const form = host.querySelector("form");
    expect(form).not.toBeNull();
    await act(async () => {
      form!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    });

    // One-time secret URL card appears with copy button.
    const secretCard = host.querySelector(".agent-webhook-secret-card");
    expect(secretCard).not.toBeNull();
    expect(secretCard!.textContent).toContain(
      "http://127.0.0.1:7878/api/inbox/webhooks/iwh_one_time_secret_1",
    );

    const copyBtn = Array.from(secretCard!.querySelectorAll("button")).find((btn) =>
      btn.textContent?.includes("Copy URL"),
    );
    expect(copyBtn).toBeDefined();
    await act(async () => {
      copyBtn!.click();
    });
    expect(writeText).toHaveBeenCalledWith(
      "http://127.0.0.1:7878/api/inbox/webhooks/iwh_one_time_secret_1",
    );

    // Rotate ci-alerts via inline confirmation.
    const ciCard = Array.from(host.querySelectorAll("section.agent-connector-card")).find((el) =>
      el.textContent?.includes("ci-alerts"),
    );
    expect(ciCard).toBeDefined();
    const rotateBtn = Array.from(ciCard!.querySelectorAll("button")).find((btn) =>
      btn.textContent?.includes("Rotate"),
    );
    await act(async () => {
      rotateBtn!.click();
    });
    const confirmRotateBtn = Array.from(ciCard!.querySelectorAll("button")).find((btn) =>
      btn.textContent?.includes("Confirm rotate"),
    );
    expect(confirmRotateBtn).toBeDefined();
    await act(async () => {
      confirmRotateBtn!.click();
    });
    expect(host.querySelector(".agent-webhook-secret-card")!.textContent).toContain(
      "http://127.0.0.1:7878/api/inbox/webhooks/iwh_rotated_secret_2",
    );

    // Revoke ci-alerts via inline confirmation; secret card for ci-alerts clears.
    const revokeBtn = Array.from(ciCard!.querySelectorAll("button")).find((btn) =>
      btn.textContent?.includes("Revoke"),
    );
    await act(async () => {
      revokeBtn!.click();
    });
    const confirmRevokeBtn = Array.from(ciCard!.querySelectorAll("button")).find((btn) =>
      btn.textContent?.includes("Confirm revoke"),
    );
    expect(confirmRevokeBtn).toBeDefined();
    await act(async () => {
      confirmRevokeBtn!.click();
    });

    expect(host.querySelector(".agent-webhook-secret-card")).toBeNull();
    expect(ciCard!.textContent).toContain("revoked");
    expect(ciCard!.textContent).toContain("Reactivate");

    await act(async () => {
      root.unmount();
    });
    host.remove();
  });
});
