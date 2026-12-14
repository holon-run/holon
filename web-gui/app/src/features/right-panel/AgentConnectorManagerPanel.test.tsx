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
        expect(container.textContent).toContain("Tools: list_issues · Events: issue_opened");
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
        instances: [{ connector_id: "github", synced: true, skipped_operations: { write: "unsupported" } }],
      }));
      await act(async () => syncButton.click());
      expect(fetchMock).toHaveBeenNthCalledWith(2, syncPath, expect.objectContaining({ method: "POST" }));
      expect(fetchMock).toHaveBeenCalledWith(
        "https://runtime.example/api/control/agents/agent-1/connectors", expect.anything(),
      );
      expect(container.textContent).toContain("Synced github (1 skipped).");
      expect(container.textContent).not.toContain("catalog unavailable");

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
