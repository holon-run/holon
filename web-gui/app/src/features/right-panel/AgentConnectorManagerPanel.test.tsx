// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, describe, expect, it, vi } from "vitest";

import "../../i18n";
import type { RuntimeConnection } from "../../runtime/types";
import {
  AgentConnectorManagerPanel,
  classifyAgentConnectorBinding,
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
  it("classifies direct vs wildcard bindings and maps subscription status tones", () => {
    expect(subscriptionStatusTone("active")).toBe("success");
    expect(subscriptionStatusTone("degraded")).toBe("danger");
    expect(subscriptionStatusTone("paused")).toBe("warning");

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
});
