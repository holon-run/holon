// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, describe, expect, it, vi } from "vitest";

import "../../i18n";
import type { AgentInboxSubscriptionSummary, RuntimeConnection } from "../../runtime/types";
import {
  AgentConnectorManagerPanel,
  AgentConnectorsOverviewSection,
  classifyAgentConnectorBinding,
  isNormalStoppedSubscription,
  isSubscriptionDegradedOrError,
  shouldCollapseSubscriptionToHistory,
  subscriptionStatusTone,
} from "./AgentConnectorManagerPanel";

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

describe("AgentConnectorManagerPanel", () => {
  it.each(["Edit scope", "Add direct override"])(
    "%s retries a rejected grant and refreshes the agent's effective tools and events",
    async (action) => {
      const inherited = action === "Add direct override";
      const agent = "https://runtime.example/api/control/agents/agent-1";
      const path = `${agent}/connectors/github/binding`;
      const grants = { tools: ["list_issues"], events: [{ event_name: "issue_opened" }] };
      let updated = false;
      const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        if (url === `${agent}/inbox/subscriptions`) return jsonResponse({ items: [] });
        if (url === `${agent}/connectors`) {
          return jsonResponse({
            items: [{
              connector_id: "github",
              transport: "stdio",
              granted_tools: updated ? ["list_issues"] : ["*"],
              granted_events: updated ? ["issue_opened"] : [],
            }],
          });
        }
        if (url === "https://runtime.example/api/control/connectors/github") {
          const original = { agent_id: inherited ? "*" : "agent-1", tools: ["*"], events: [] };
          const direct = { agent_id: "agent-1", ...grants };
          return jsonResponse({
            instance: { connector_id: "github", transport: "stdio", enabled: true },
            definition: { transport: "stdio", program: "bridge-server" },
            bindings: updated ? (inherited ? [original, direct] : [direct]) : [original],
            catalog: { synced: true, tools: [{ name: "list_issues" }], events: [{ name: "issue_opened" }] },
          });
        }
        if (url === path && init?.method === "PUT") {
          updated = true;
          return jsonResponse({ agent_id: "agent-1", connector_id: "github", bound: true });
        }
        throw new Error(`Unexpected request: ${url}`);
      });
      vi.stubGlobal("fetch", fetchMock);
      vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
      const container = document.body.appendChild(document.createElement("div"));
      const root = createRoot(container);
      async function click(text: string) {
        const button = Array.from(container.querySelectorAll("button")).find((b) => b.textContent?.trim() === text);
        expect(button, text).toBeDefined();
        await act(async () => button!.click());
      }
      function input(text: string) {
        const label = Array.from(container.querySelectorAll("label")).find((l) => l.textContent?.trim() === text);
        return label!.querySelector("input")!;
      }
      try {
        await act(async () => root.render(<AgentConnectorManagerPanel agentId="agent-1" connection={connection} />));
        if (inherited) {
          expect(container.textContent).toContain("Inherited (*)");
          expect(container.textContent).not.toContain("Unbind");
        }
        fetchMock.mockClear();
        await click(action);
        expect(input("All tools (*)").checked).toBe(true);
        await act(async () => input("Selected tools").click());
        await click("Save binding");
        expect(container.textContent).toContain("Select at least one tool or event scope.");
        expect(fetchMock).not.toHaveBeenCalled();

        await act(async () => input("list_issues").click());
        await act(async () => input("issue_opened").click());
        fetchMock.mockResolvedValueOnce(jsonResponse({ error: "grant rejected" }, 400));
        await click("Save binding");
        expect(container.textContent).toContain("grant rejected");
        expect(input("list_issues").checked).toBe(true);
        expect(input("issue_opened").checked).toBe(true);
        await click("Save binding");
        const writes = fetchMock.mock.calls.filter(([, init]) => init?.method === "PUT");
        expect(writes).toHaveLength(2);
        for (const [url, init] of writes) {
          expect(url).toBe(path);
          expect(JSON.parse(String(init?.body))).toEqual(grants);
        }
        expect(container.textContent).toContain("Updated binding for github.");
        expect(container.textContent).toContain("1 tools · 1 events");
        expect(container.textContent).toContain("0 subscriptions");
        expect(container.textContent).not.toContain("Save binding");
        expect(container.textContent).not.toContain("grant rejected");
        expect(container.textContent).toContain("Direct");
        if (inherited) expect(container.textContent).toContain("Inherited (*)");
        await click("Edit scope");
        expect(input("Selected tools").checked).toBe(true);
        expect(input("list_issues").checked).toBe(true);
        expect(input("issue_opened").checked).toBe(true);
      } finally {
        await act(async () => root.unmount());
        container.remove();
      }
    },
  );

  it("classifies direct vs wildcard bindings and maps subscription status tones", () => {
    expect(subscriptionStatusTone("active")).toBe("success");
    expect(subscriptionStatusTone("degraded")).toBe("danger");
    expect(subscriptionStatusTone("paused")).toBe("warning");
    expect(subscriptionStatusTone("paused", "retired_on_terminal")).toBe("muted");
    expect(subscriptionStatusTone("paused", "expired")).toBe("muted");
    expect(subscriptionStatusTone("paused", "authorization_revoked")).toBe("danger");
    expect(subscriptionStatusTone("revoked", "revoked")).toBe("muted");
    expect(subscriptionStatusTone("revoked")).toBe("muted");

    const baseSub: AgentInboxSubscriptionSummary = {
      bindingId: "sub-base",
      ownerAgentId: "agent-1",
      connectorId: "github",
      eventName: "github.pr.activity",
      deliveryMode: "poll",
      status: "active",
      stopReason: null,
      generation: 1,
      notifyPolicy: "coalesced",
      gapDetected: false,
      lastError: null,
      remoteCheckpoint: null,
      createdAt: "2026-12-13T00:00:00Z",
      updatedAt: "2026-12-13T00:10:00Z",
      expiresAt: null,
    };

    // Normal stopped items are not issues and collapse unless gapDetected is set.
    for (const sub of [
      { ...baseSub, status: "paused" as const, stopReason: "retired_on_terminal" as const },
      { ...baseSub, status: "paused" as const, stopReason: "expired" as const },
      { ...baseSub, status: "revoked" as const, stopReason: "revoked" as const },
      { ...baseSub, status: "revoked" as const, stopReason: null },
    ]) {
      expect(isNormalStoppedSubscription(sub)).toBe(true);
      expect(isSubscriptionDegradedOrError(sub)).toBe(false);
      expect(shouldCollapseSubscriptionToHistory(sub)).toBe(true);
      expect(shouldCollapseSubscriptionToHistory({ ...sub, gapDetected: true })).toBe(false);
    }

    // Authorization revoked, degraded, and unknown paused with error are issues and stay visible.
    for (const sub of [
      { ...baseSub, status: "paused" as const, stopReason: "authorization_revoked" as const },
      {
        ...baseSub,
        status: "paused" as const,
        stopReason: "authorization_revoked" as const,
        lastError: "revoked: grant removed or installation unavailable",
      },
      { ...baseSub, status: "degraded" as const, lastError: "HTTP 503" },
      // Frontend must NOT parse lastError strings to guess retirement when stopReason is null.
      {
        ...baseSub,
        status: "paused" as const,
        stopReason: null,
        lastError: "retired: terminal lifecycle event",
      },
    ]) {
      expect(isNormalStoppedSubscription(sub)).toBe(false);
      expect(isSubscriptionDegradedOrError(sub)).toBe(true);
      expect(shouldCollapseSubscriptionToHistory(sub)).toBe(false);
    }

    const cls = classifyAgentConnectorBinding("agent-1", {
      instance: {} as never,
      definition: {} as never,
      bindings: [
        { agentId: "agent-1", tools: ["*"], events: [] },
        { agentId: "*", tools: ["read_only"], events: [] },
      ],
      catalog: null,
    });
    expect(cls.hasDirect).toBe(true);
    expect(cls.hasWildcard).toBe(true);
  });

  it("renders direct vs inherited (*) bindings, on-demand tools, and inbox subscription diagnostics", async () => {
    const fetchMock = vi.fn((input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.endsWith("/api/control/agents/agent-1/connectors")) {
        return Promise.resolve(
          jsonResponse({
            agent_id: "agent-1",
            items: [
              {
                connector_id: "github",
                transport: "stdio",
                has_credential_profile: true,
                granted_tools: ["*"],
                granted_events: ["github.pr.activity"],
              },
              {
                connector_id: "shared-docs",
                transport: "openapi",
                has_credential_profile: false,
                granted_tools: ["search_docs"],
                granted_events: [],
              },
            ],
          }),
        );
      }
      if (url.endsWith("/api/control/agents/agent-1/inbox/subscriptions")) {
        return Promise.resolve(
          jsonResponse({
            agent_id: "agent-1",
            items: [
              {
                binding_id: "sub-1",
                owner_agent_id: "agent-1",
                connector_id: "github",
                event_name: "github.pr.activity",
                delivery_mode: "poll",
                status: "degraded",
                generation: 2,
                notify_policy: "coalesced",
                gap_detected: true,
                last_error: "GitHub API rate limit exceeded",
                remote_checkpoint: null,
                created_at: "2026-12-13T00:00:00Z",
                updated_at: "2026-12-13T00:10:00Z",
                expires_at: null,
              },
            ],
          }),
        );
      }
      if (url.endsWith("/api/control/connectors/github")) {
        return Promise.resolve(
          jsonResponse({
            instance: {
              connector_id: "github",
              enabled: true,
              description: null,
              transport: "stdio",
              credential_profile: "github",
              env_keys: ["GITHUB_TOKEN"],
              has_cached_catalog: true,
              cached_tool_count: 2,
              cached_event_count: 1,
              binding_count: 1,
            },
            definition: { enabled: true, transport: "stdio", program: "npx" },
            bindings: [{ agent_id: "agent-1", tools: ["*"], events: [] }],
            catalog: { synced: true, tool_count: 2, event_count: 1, tools: [], events: [] },
          }),
        );
      }
      if (url.endsWith("/api/control/connectors/shared-docs")) {
        return Promise.resolve(
          jsonResponse({
            instance: {
              connector_id: "shared-docs",
              enabled: true,
              description: null,
              transport: "openapi",
              credential_profile: null,
              env_keys: [],
              has_cached_catalog: true,
              cached_tool_count: 1,
              cached_event_count: 0,
              binding_count: 1,
            },
            definition: { enabled: true, transport: "openapi", url: "https://docs.example.com" },
            bindings: [{ agent_id: "*", tools: ["search_docs"], events: [] }],
            catalog: { synced: true, tool_count: 1, event_count: 0, tools: [], events: [] },
          }),
        );
      }
      if (url.endsWith("/api/control/agents/agent-1/connectors/github/tools")) {
        return Promise.resolve(
          jsonResponse({
            agent_id: "agent-1",
            connector_id: "github",
            tools: [
              {
                name: "reply_issue",
                title: "Reply Issue",
                description: "Post a comment on an issue",
                input_schema: { type: "object", properties: { body: { type: "string" } } },
              },
            ],
          }),
        );
      }
      if (
        url.endsWith("/api/control/agents/agent-1/connectors/github/binding")
        && init?.method === "DELETE"
      ) {
        return Promise.resolve(
          jsonResponse({ agent_id: "agent-1", connector_id: "github", bound: false }),
        );
      }
      return Promise.resolve(jsonResponse({}));
    });

    vi.stubGlobal("fetch", fetchMock);
    vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

    const onOpenSettings = vi.fn();
    const container = document.createElement("div");
    document.body.appendChild(container);
    const root = createRoot(container);

    try {
      await act(async () => {
        root.render(
          <AgentConnectorManagerPanel
            agentId="agent-1"
            connection={connection}
            onOpenConnectorSettings={onOpenSettings}
          />,
        );
      });

      // Both direct and inherited connectors rendered
      expect(container.textContent).toContain("github");
      expect(container.textContent).toContain("Direct");
      expect(container.textContent).toContain("shared-docs");
      expect(container.textContent).toContain("Inherited (*)");
      expect(container.textContent).toContain("Manage * in Settings");

      // Only the direct connector has an Unbind button
      const unbindButtons = Array.from(container.querySelectorAll("button")).filter((btn) =>
        btn.textContent?.includes("Unbind"),
      );
      expect(unbindButtons.length).toBe(1);

      // Subscription diagnostics rendered read-only
      expect(container.textContent).toContain("github.pr.activity");
      expect(container.textContent).toContain("poll");
      expect(container.textContent).toContain("degraded");
      expect(container.textContent).toContain("Gap detected");
      expect(container.textContent).toContain("GitHub API rate limit exceeded");

      // Tools endpoint is NOT fetched until expanded on demand
      expect(
        fetchMock.mock.calls.some(([u]) => String(u).includes("/connectors/github/tools")),
      ).toBe(false);

      const toolsButtons = Array.from(container.querySelectorAll("button")).filter(
        (btn) => btn.textContent?.trim() === "Tools",
      );
      expect(toolsButtons.length).toBe(2);

      await act(async () => {
        toolsButtons[0].click();
      });

      expect(
        fetchMock.mock.calls.some(([u]) => String(u).includes("/connectors/github/tools")),
      ).toBe(true);
      expect(container.textContent).toContain("reply_issue");
      expect(container.textContent).toContain("Post a comment on an issue");

      const sync = Array.from(container.querySelectorAll(".agent-connector-card"))
        .find((card) => card.querySelector("code")?.textContent === "github")!;
      const syncButton = Array.from(sync.querySelectorAll("button")).find((b) => b.textContent?.trim() === "Sync")!;
      const syncPath = "https://runtime.example/api/control/agents/agent-1/connectors/github/sync";
      fetchMock.mockClear();
      fetchMock.mockResolvedValueOnce(jsonResponse({ error: "catalog unavailable" }, 400));
      await act(async () => syncButton.click());
      expect(fetchMock).toHaveBeenCalledExactlyOnceWith(syncPath, expect.objectContaining({ method: "POST" }));
      expect(container.textContent).toContain("catalog unavailable");

      fetchMock.mockResolvedValueOnce(jsonResponse({
        instances: [{
          connector_id: "github",
          synced: false,
          error: {
            code: "connector_command_unavailable",
            message: "MCP stdio runtime command '/missing' for connector 'github' was not found",
          },
        }],
      }));
      await act(async () => syncButton.click());
      expect(fetchMock).toHaveBeenNthCalledWith(2, syncPath, expect.objectContaining({ method: "POST" }));
      expect(container.textContent).toContain("github");
      expect(container.textContent).toContain(
        "MCP stdio runtime command '/missing' for connector 'github' was not found",
      );
      expect(container.textContent).not.toContain("Synced github");

      fetchMock.mockResolvedValueOnce(jsonResponse({
        instances: [{ connector_id: "github", synced: true, skipped_operations: { write: "unsupported" } }],
      }));
      await act(async () => syncButton.click());
      expect(fetchMock).toHaveBeenNthCalledWith(3, syncPath, expect.objectContaining({ method: "POST" }));
      expect(fetchMock).toHaveBeenCalledWith(
        "https://runtime.example/api/control/agents/agent-1/connectors", expect.anything(),
      );
      expect(container.textContent).toContain("Synced github (1 skipped).");
      expect(container.textContent).not.toContain("catalog unavailable");
      expect(container.textContent).not.toContain("was not found");

      // Unbind direct binding fires DELETE
      await act(async () => {
        unbindButtons[0].click();
      });
      expect(
        fetchMock.mock.calls.some(
          ([u, init]) =>
            String(u).includes("/control/agents/agent-1/connectors/github/binding")
            && init?.method === "DELETE",
        ),
      ).toBe(true);
    } finally {
      await act(async () => root.unmount());
      container.remove();
    }
  });

  it("supports quick + Bind connector against configured host connectors", async () => {
    const fetchMock = vi.fn((input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.endsWith("/api/control/agents/agent-1/connectors")) {
        return Promise.resolve(jsonResponse({ agent_id: "agent-1", items: [] }));
      }
      if (url.endsWith("/api/control/agents/agent-1/inbox/subscriptions")) {
        return Promise.resolve(jsonResponse({ agent_id: "agent-1", items: [] }));
      }
      if (url.endsWith("/api/control/connectors")) {
        return Promise.resolve(
          jsonResponse({
            instances: [
              {
                connector_id: "telegram",
                enabled: true,
                description: "Telegram bot",
                transport: "stdio",
                credential_profile: "telegram",
                env_keys: ["TELEGRAM_BOT_TOKEN"],
                has_cached_catalog: true,
                cached_tool_count: 5,
                cached_event_count: 1,
                binding_count: 0,
              },
            ],
          }),
        );
      }
      if (url.endsWith("/api/control/connectors/telegram")) {
        return Promise.resolve(
          jsonResponse({
            instance: {
              connector_id: "telegram",
              enabled: true,
              description: "Telegram bot",
              transport: "stdio",
              credential_profile: "telegram",
              env_keys: ["TELEGRAM_BOT_TOKEN"],
              has_cached_catalog: true,
              cached_tool_count: 5,
              cached_event_count: 1,
              binding_count: 0,
            },
            definition: { enabled: true, transport: "stdio", program: "npx" },
            bindings: [],
            catalog: { synced: true, tool_count: 5, event_count: 1, tools: [], events: [] },
          }),
        );
      }
      if (
        url.endsWith("/api/control/agents/agent-1/connectors/telegram/binding")
        && init?.method === "PUT"
      ) {
        return Promise.resolve(
          jsonResponse({ agent_id: "agent-1", connector_id: "telegram", bound: true }),
        );
      }
      return Promise.resolve(jsonResponse({}));
    });

    vi.stubGlobal("fetch", fetchMock);
    vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

    const container = document.createElement("div");
    document.body.appendChild(container);
    const root = createRoot(container);

    try {
      await act(async () => {
        root.render(<AgentConnectorManagerPanel agentId="agent-1" connection={connection} />);
      });

      const bindBtn = Array.from(container.querySelectorAll("button")).find((btn) =>
        btn.textContent?.includes("Bind connector"),
      );
      expect(bindBtn).toBeTruthy();

      await act(async () => {
        bindBtn!.click();
      });

      expect(container.textContent).toContain("telegram (stdio)");

      const saveBtn = Array.from(container.querySelectorAll("button")).find((btn) =>
        btn.textContent?.includes("Save binding"),
      );
      expect(saveBtn).toBeTruthy();

      await act(async () => {
        saveBtn!.click();
      });

      const putCall = fetchMock.mock.calls.find(
        ([u, init]) =>
          String(u).includes("/control/agents/agent-1/connectors/telegram/binding")
          && init?.method === "PUT",
      );
      expect(putCall).toBeTruthy();
      expect(JSON.parse(String(putCall![1]?.body))).toEqual({ tools: ["*"], events: [] });
    } finally {
      await act(async () => root.unmount());
      container.remove();
    }
  });

  it("unifies degradedCount, hasSubError, error icons, collapsible history, and independent alerts across mixed subscriptions", async () => {
    const mixedSubs = [
      // Connector 1 ("github-clean"): only active + normal stopped history (plus one normal retired WITH gap)
      {
        binding_id: "sub-active",
        owner_agent_id: "agent-1",
        connector_id: "github-clean",
        event_name: "github.pr.active",
        delivery_mode: "poll",
        status: "active",
        stop_reason: null,
        generation: 1,
        notify_policy: "coalesced",
        gap_detected: false,
        last_error: null,
        remote_checkpoint: "c-1",
        created_at: "2026-12-13T00:00:00Z",
        updated_at: "2026-12-13T00:10:00Z",
        expires_at: null,
      },
      {
        binding_id: "sub-retired",
        owner_agent_id: "agent-1",
        connector_id: "github-clean",
        event_name: "github.pr.terminal_done",
        delivery_mode: "poll",
        status: "paused",
        stop_reason: "retired_on_terminal",
        generation: 1,
        notify_policy: "coalesced",
        gap_detected: false,
        last_error: null,
        remote_checkpoint: "c-2",
        created_at: "2026-12-13T00:00:00Z",
        updated_at: "2026-12-13T00:11:00Z",
        expires_at: null,
      },
      {
        binding_id: "sub-expired",
        owner_agent_id: "agent-1",
        connector_id: "github-clean",
        event_name: "github.pr.expired",
        delivery_mode: "poll",
        status: "paused",
        stop_reason: "expired",
        generation: 1,
        notify_policy: "coalesced",
        gap_detected: false,
        last_error: null,
        remote_checkpoint: null,
        created_at: "2026-12-13T00:00:00Z",
        updated_at: "2026-12-13T00:12:00Z",
        expires_at: "2026-12-13T00:12:00Z",
      },
      {
        binding_id: "sub-revoked",
        owner_agent_id: "agent-1",
        connector_id: "github-clean",
        event_name: "github.pr.removed",
        delivery_mode: "poll",
        status: "revoked",
        stop_reason: "revoked",
        generation: 2,
        notify_policy: "coalesced",
        gap_detected: false,
        last_error: null,
        remote_checkpoint: null,
        created_at: "2026-12-13T00:00:00Z",
        updated_at: "2026-12-13T00:13:00Z",
        expires_at: null,
      },
      {
        binding_id: "sub-legacy-revoked",
        owner_agent_id: "agent-1",
        connector_id: "github-clean",
        event_name: "github.pr.legacy_removed",
        delivery_mode: "poll",
        status: "revoked",
        stop_reason: null,
        generation: 2,
        notify_policy: "coalesced",
        gap_detected: false,
        last_error: null,
        remote_checkpoint: null,
        created_at: "2026-12-13T00:00:00Z",
        updated_at: "2026-12-13T00:14:00Z",
        expires_at: null,
      },
      {
        binding_id: "sub-retired-with-gap",
        owner_agent_id: "agent-1",
        connector_id: "github-clean",
        event_name: "github.pr.retired_gap",
        delivery_mode: "poll",
        status: "paused",
        stop_reason: "retired_on_terminal",
        generation: 1,
        notify_policy: "coalesced",
        gap_detected: true,
        last_error: null,
        remote_checkpoint: "c-gap",
        created_at: "2026-12-13T00:00:00Z",
        updated_at: "2026-12-13T00:15:00Z",
        expires_at: null,
      },
      // Connector 2 ("github-alert"): authorization_revoked + real degraded error
      {
        binding_id: "sub-auth-revoked",
        owner_agent_id: "agent-1",
        connector_id: "github-alert",
        event_name: "github.pr.auth_revoked",
        delivery_mode: "poll",
        status: "paused",
        stop_reason: "authorization_revoked",
        generation: 1,
        notify_policy: "coalesced",
        gap_detected: false,
        last_error: "revoked: grant removed or installation unavailable",
        remote_checkpoint: null,
        created_at: "2026-12-13T00:00:00Z",
        updated_at: "2026-12-13T00:16:00Z",
        expires_at: null,
      },
      {
        binding_id: "sub-degraded",
        owner_agent_id: "agent-1",
        connector_id: "github-alert",
        event_name: "github.pr.degraded",
        delivery_mode: "stream",
        status: "degraded",
        stop_reason: null,
        generation: 1,
        notify_policy: "coalesced",
        gap_detected: false,
        last_error: "HTTP 503 upstream failure",
        remote_checkpoint: null,
        created_at: "2026-12-13T00:00:00Z",
        updated_at: "2026-12-13T00:17:00Z",
        expires_at: null,
      },
    ];

    const fetchMock = vi.fn((input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith("/api/control/agents/agent-1/connectors")) {
        return Promise.resolve(
          jsonResponse({
            agent_id: "agent-1",
            items: [
              {
                connector_id: "github-clean",
                transport: "stdio",
                has_credential_profile: true,
                granted_tools: ["*"],
                granted_events: ["github.pr.active"],
              },
              {
                connector_id: "github-alert",
                transport: "stdio",
                has_credential_profile: true,
                granted_tools: ["*"],
                granted_events: ["github.pr.degraded"],
              },
            ],
          }),
        );
      }
      if (url.endsWith("/api/control/agents/agent-1/inbox/subscriptions")) {
        return Promise.resolve(jsonResponse({ agent_id: "agent-1", items: mixedSubs }));
      }
      if (url.endsWith("/api/control/connectors/github-clean")) {
        return Promise.resolve(
          jsonResponse({
            instance: { connector_id: "github-clean", enabled: true, transport: "stdio" },
            definition: { enabled: true, transport: "stdio", program: "mcp" },
            bindings: [{ agent_id: "agent-1", tools: ["*"], events: [] }],
            catalog: { synced: true, tools: [], events: [] },
          }),
        );
      }
      if (url.endsWith("/api/control/connectors/github-alert")) {
        return Promise.resolve(
          jsonResponse({
            instance: { connector_id: "github-alert", enabled: true, transport: "stdio" },
            definition: { enabled: true, transport: "stdio", program: "mcp" },
            bindings: [{ agent_id: "agent-1", tools: ["*"], events: [] }],
            catalog: { synced: true, tools: [], events: [] },
          }),
        );
      }
      return Promise.resolve(jsonResponse({}));
    });

    vi.stubGlobal("fetch", fetchMock);
    vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

    const overviewContainer = document.body.appendChild(document.createElement("div"));
    const overviewRoot = createRoot(overviewContainer);
    const managerContainer = document.body.appendChild(document.createElement("div"));
    const managerRoot = createRoot(managerContainer);

    try {
      // 1. Overview card badge & per-connector error badge (degradedCount & hasSubError)
      await act(async () => {
        overviewRoot.render(
          <AgentConnectorsOverviewSection
            agentId="agent-1"
            connection={connection}
            onOpenConnectorManager={vi.fn()}
          />,
        );
      });
      const toggleCardBtn = overviewContainer.querySelector("button");
      expect(toggleCardBtn).toBeTruthy();
      await act(async () => {
        toggleCardBtn!.click();
      });

      // Exactly 2 issues: authorization_revoked + degraded (NOT retired/expired/revoked/gap)
      expect(overviewContainer.textContent).toContain("2 issue(s)");
      const overviewRows = Array.from(overviewContainer.querySelectorAll("li"));
      const cleanRow = overviewRows.find((li) => li.textContent?.includes("github-clean"))!;
      const alertRow = overviewRows.find((li) => li.textContent?.includes("github-alert"))!;
      expect(cleanRow.textContent).toContain("Ready");
      expect(cleanRow.textContent).toContain("1 active");
      expect(cleanRow.textContent).not.toContain("degraded");
      expect(alertRow.textContent).toContain("Ready");
      expect(alertRow.textContent).toContain("2 degraded");

      // 2. Manager panel: normal stopped history collapsed by default; alerts & gap visible!
      await act(async () => {
        managerRoot.render(
          <AgentConnectorManagerPanel agentId="agent-1" connection={connection} />,
        );
      });

      const cards = Array.from(managerContainer.querySelectorAll(".agent-connector-card"));
      const cleanCard = cards.find((c) => c.querySelector("code")?.textContent === "github-clean")!;
      const alertCard = cards.find((c) => c.querySelector("code")?.textContent === "github-alert")!;

      // Clean connector: active + retired_gap are visible; 4 normal history items are collapsed!
      expect(cleanCard.textContent).toContain("github.pr.active");
      expect(cleanCard.textContent).toContain("github.pr.retired_gap");
      expect(cleanCard.textContent).toContain("Gap detected");
      expect(cleanCard.textContent).not.toContain("github.pr.terminal_done");
      expect(cleanCard.textContent).not.toContain("github.pr.expired");
      expect(cleanCard.textContent).not.toContain("github.pr.removed");
      expect(cleanCard.textContent).not.toContain("github.pr.legacy_removed");
      expect(cleanCard.querySelectorAll(".agent-connector-sub-error")).toHaveLength(0);

      // Expand stopped history on clean connector -> all 4 items appear with ZERO error alerts/icons
      const historyBtn = cleanCard.querySelector(".agent-connector-sub-history-toggle") as HTMLButtonElement;
      expect(historyBtn).toBeTruthy();
      expect(historyBtn.getAttribute("aria-expanded")).toBe("false");
      expect(historyBtn.textContent).toContain("Stopped history (4)");

      await act(async () => {
        historyBtn.click();
      });
      expect(historyBtn.getAttribute("aria-expanded")).toBe("true");
      expect(cleanCard.textContent).toContain("github.pr.terminal_done");
      expect(cleanCard.textContent).toContain("retired on terminal");
      expect(cleanCard.textContent).toContain("github.pr.expired");
      expect(cleanCard.textContent).toContain("expired");
      expect(cleanCard.textContent).toContain("github.pr.removed");
      expect(cleanCard.textContent).toContain("github.pr.legacy_removed");
      expect(cleanCard.querySelectorAll(".agent-connector-sub-error")).toHaveLength(0);

      // Alert connector: authorization_revoked + degraded are both visible immediately with alert boxes
      expect(alertCard.textContent).toContain("github.pr.auth_revoked");
      expect(alertCard.textContent).toContain("authorization revoked");
      expect(alertCard.textContent).toContain("revoked: grant removed or installation unavailable");
      expect(alertCard.textContent).toContain("github.pr.degraded");
      expect(alertCard.textContent).toContain("HTTP 503 upstream failure");
      expect(alertCard.querySelectorAll(".agent-connector-sub-error")).toHaveLength(2);
    } finally {
      await act(async () => overviewRoot.unmount());
      await act(async () => managerRoot.unmount());
      overviewContainer.remove();
      managerContainer.remove();
    }
  });

  it("renders narrow right-panel Connectors card with access badges, Migrated indicator, catalog counts, and separate subscription summaries", async () => {
    const onOpenConnectorManager = vi.fn();
    const fetchMock = vi.fn((input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith("/api/control/agents/agent-1/connectors")) {
        return Promise.resolve(
          jsonResponse({
            agent_id: "agent-1",
            items: [
              {
                connector_id: "github-work",
                transport: "stdio",
                has_credential_profile: true,
                granted_tools: ["*"],
                granted_events: ["*"],
                source: "canonical",
                access_scope: "direct",
              },
              {
                connector_id: "team-legacy",
                transport: "streamable_http",
                has_credential_profile: false,
                granted_tools: ["*"],
                granted_events: ["*"],
                source: "legacy_migrated",
                access_scope: "inherited",
              },
            ],
          }),
        );
      }
      if (url.endsWith("/api/control/agents/agent-1/inbox/subscriptions")) {
        return Promise.resolve(
          jsonResponse({
            agent_id: "agent-1",
            items: [
              {
                binding_id: "mcp:1",
                owner_agent_id: "agent-1",
                connector_id: "github-work",
                event_name: "github.pr.activity",
                delivery_mode: "poll",
                status: "active",
                stop_reason: null,
                generation: 1,
                notify_policy: "coalesced",
                gap_detected: false,
                last_error: null,
                remote_checkpoint: null,
                created_at: "2026-12-20T00:00:00Z",
                updated_at: "2026-12-20T00:00:00Z",
                expires_at: null,
              },
              {
                binding_id: "mcp:2",
                owner_agent_id: "agent-1",
                connector_id: "github-work",
                event_name: "github.pr.checks_settled",
                delivery_mode: "poll",
                status: "active",
                stop_reason: null,
                generation: 1,
                notify_policy: "coalesced",
                gap_detected: false,
                last_error: null,
                remote_checkpoint: null,
                created_at: "2026-12-20T00:00:00Z",
                updated_at: "2026-12-20T00:00:00Z",
                expires_at: null,
              },
            ],
          }),
        );
      }
      if (url.endsWith("/api/control/connectors/github-work")) {
        return Promise.resolve(
          jsonResponse({
            instance: {
              connector_id: "github-work",
              enabled: true,
              transport: "stdio",
              cached_tool_count: 14,
              cached_event_count: 4,
            },
            definition: { enabled: true, transport: "stdio", program: "github-mcp" },
            bindings: [{ agent_id: "agent-1", tools: ["*"], events: [], source: "canonical", access_scope: "direct" }],
            catalog: {
              synced: true,
              tools: [{ name: "list_prs" }, { name: "get_pr" }, { name: "comment_pr" }],
              events: [{ name: "github.pr.activity" }, { name: "github.pr.checks_settled" }],
              events_enumerated: true,
            },
          }),
        );
      }
      if (url.endsWith("/api/control/connectors/team-legacy")) {
        return Promise.resolve(
          jsonResponse({
            instance: {
              connector_id: "team-legacy",
              enabled: true,
              transport: "streamable_http",
              cached_tool_count: 5,
              cached_event_count: 2,
            },
            definition: { enabled: true, transport: "streamable_http", url: "https://mcp.example" },
            bindings: [{ agent_id: "*", tools: ["*"], events: [], source: "legacy_migrated", access_scope: "inherited" }],
            catalog: null,
          }),
        );
      }
      return Promise.resolve(jsonResponse({}));
    });

    vi.stubGlobal("fetch", fetchMock);
    vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

    const container = document.body.appendChild(document.createElement("div"));
    const root = createRoot(container);
    try {
      await act(async () => {
        root.render(
          <AgentConnectorsOverviewSection
            agentId="agent-1"
            connection={connection}
            onOpenConnectorManager={onOpenConnectorManager}
          />,
        );
      });
      await act(async () => {
        container.querySelector("button")!.click();
      });

      const rows = Array.from(container.querySelectorAll("li"));
      expect(rows).toHaveLength(2);

      const githubRow = rows.find((li) => li.textContent?.includes("github-work"))!;
      expect(githubRow.textContent).toContain("Direct");
      expect(githubRow.textContent).not.toContain("Migrated");
      expect(githubRow.textContent).toContain("3 tools · 2 events");
      expect(githubRow.textContent).toContain("2 active");
      // Narrow card must not expand individual tool/event names.
      expect(githubRow.textContent).not.toContain("list_prs");
      expect(githubRow.textContent).not.toContain("github.pr.activity");

      const legacyRow = rows.find((li) => li.textContent?.includes("team-legacy"))!;
      expect(legacyRow.textContent).toContain("Inherited (*)");
      expect(legacyRow.textContent).toContain("Migrated");
      expect(legacyRow.textContent).toContain("Ready");
      expect(legacyRow.textContent).toContain("5 tools · 2 events");
      // Zero subscriptions must be shown separately without marking connector unavailable.
      expect(legacyRow.textContent).toContain("0 subscriptions");
      expect(legacyRow.textContent).not.toContain("degraded");

      await act(async () => {
        githubRow.querySelector("button")!.click();
      });
      expect(onOpenConnectorManager).toHaveBeenCalledTimes(1);
    } finally {
      await act(async () => root.unmount());
      container.remove();
    }
  });
});
