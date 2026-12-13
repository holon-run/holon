// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, describe, expect, it, vi } from "vitest";

import "../../../i18n";
import type { ConnectorSummary, CredentialStoreState, RuntimeConnection } from "../../../runtime/types";
import { ConnectorsSettingsSection } from "./ConnectorsSettingsSection";

const connection: RuntimeConnection = {
  mode: "remote",
  source: "http",
  summary: "remote",
  baseUrl: "https://runtime.example",
};

const baseConnectors: ConnectorSummary[] = [
  {
    connectorId: "github-mcp",
    transport: "stdio",
    enabled: true,
    description: "GitHub MCP bridge",
    credentialProfile: "missing-profile",
    envKeys: ["GITHUB_TOKEN"],
    minPollIntervalMs: null,
    connectTimeoutMs: null,
    requestTimeoutMs: null,
    closeTimeoutMs: null,
    idleTtlSecs: null,
    hasCachedCatalog: true,
    cachedToolCount: 12,
    cachedEventCount: 3,
    bindingCount: 1,
  },
];

const credentialStore: CredentialStoreState = {
  profiles: [
    {
      profile: "valid-token",
      kind: "bearer",
      configured: true,
      hasMaterial: true,
    },
  ],
};

afterEach(() => {
  vi.unstubAllGlobals();
});

describe("ConnectorsSettingsSection", () => {
  it("renders connector status, missing credential warning, and loads verbatim env when editing", async () => {
    const fetchMock = vi.fn((input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith("/control/connectors/github-mcp")) {
        return Promise.resolve(
          new Response(
            JSON.stringify({
              instance: {
                connector_id: "github-mcp",
                enabled: true,
                description: "GitHub MCP bridge",
                transport: "stdio",
                credential_profile: "missing-profile",
                env_keys: ["GITHUB_TOKEN"],
                has_cached_catalog: true,
                cached_tool_count: 12,
                cached_event_count: 3,
                binding_count: 1,
              },
              definition: {
                enabled: true,
                transport: "stdio",
                program: "npx",
                args: ["-y", "@holon-run/agentinbox-plugin-github"],
                env: { GITHUB_TOKEN: "ghp_editable_verbatim" },
                credential_profile: "missing-profile",
              },
              bindings: [
                {
                  agent_id: "agent-a",
                  tools: ["*"],
                  events: [{ event_name: "github.issue_opened", allowed_arguments: {} }],
                },
              ],
              catalog: {
                synced: true,
                tool_count: 12,
                event_count: 3,
                tools: [{ name: "list_issues", description: "List issues" }],
                events: [{ name: "github.issue_opened", description: "Issue opened" }],
              },
            }),
            { status: 200, headers: { "content-type": "application/json" } },
          ),
        );
      }
      return Promise.resolve(new Response("{}", { status: 200 }));
    });
    vi.stubGlobal("fetch", fetchMock);
    vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

    const container = document.createElement("div");
    document.body.appendChild(container);
    const root = createRoot(container);

    try {
      await act(async () => {
        root.render(
          <ConnectorsSettingsSection
            connection={connection}
            connectors={baseConnectors}
            connectorsLoading={false}
            credentialStore={credentialStore}
            agents={[{ id: "agent-a", name: "Agent A", status: "running" } as never]}
            onRefreshConnectors={async () => undefined}
            onSetCredential={async () => undefined}
            onOpenCredentials={() => undefined}
          />,
        );
      });

      expect(container.textContent).toContain("github-mcp");
      expect(container.textContent).toContain("12 tools · 3 events cached");
      expect(container.textContent).toContain("missing-profile");

      // Click Edit and confirm verbatim env is loaded into the editor modal
      const editBtn = Array.from(container.querySelectorAll("button")).find((btn) =>
        btn.textContent?.includes("Edit"),
      );
      expect(editBtn).toBeTruthy();

      await act(async () => {
        editBtn!.click();
      });

      expect(fetchMock).toHaveBeenCalledWith(
        "https://runtime.example/api/control/connectors/github-mcp",
        expect.anything(),
      );
      const inputs = Array.from(container.querySelectorAll("input"));
      expect(inputs.some((input) => input.value === "GITHUB_TOKEN")).toBe(true);
      expect(inputs.some((input) => input.value === "ghp_editable_verbatim")).toBe(true);
    } finally {
      await act(async () => root.unmount());
      container.remove();
    }
  });

  it("opens bindings modal and submits updated binding", async () => {
    const fetchMock = vi.fn((input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.endsWith("/control/connectors/github-mcp") && (!init?.method || init.method === "GET")) {
        return Promise.resolve(
          new Response(
            JSON.stringify({
              instance: {
                connector_id: "github-mcp",
                enabled: true,
                description: "GitHub MCP bridge",
                transport: "stdio",
                credential_profile: "missing-profile",
                env_keys: ["GITHUB_TOKEN"],
                has_cached_catalog: true,
                cached_tool_count: 1,
                cached_event_count: 1,
                binding_count: 0,
              },
              definition: { enabled: true, transport: "stdio", program: "npx" },
              bindings: [],
              catalog: {
                synced: true,
                tool_count: 1,
                event_count: 1,
                tools: [{ name: "list_issues", description: "List issues" }],
                events: [{ name: "github.issue_opened", description: "Issue opened" }],
              },
            }),
            { status: 200, headers: { "content-type": "application/json" } },
          ),
        );
      }
      if (url.endsWith("/control/agents/agent-a/connectors/github-mcp/binding") && init?.method === "PUT") {
        return Promise.resolve(
          new Response(
            JSON.stringify({
              agent_id: "agent-a",
              connector_id: "github-mcp",
              bound: true,
            }),
            { status: 200, headers: { "content-type": "application/json" } },
          ),
        );
      }
      return Promise.resolve(new Response("{}", { status: 200 }));
    });
    vi.stubGlobal("fetch", fetchMock);
    vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

    const onRefreshConnectors = vi.fn(async () => undefined);
    const container = document.createElement("div");
    document.body.appendChild(container);
    const root = createRoot(container);

    try {
      await act(async () => {
        root.render(
          <ConnectorsSettingsSection
            connection={connection}
            connectors={baseConnectors}
            connectorsLoading={false}
            credentialStore={credentialStore}
            agents={[{ id: "agent-a", name: "Agent A", status: "running" } as never]}
            onRefreshConnectors={onRefreshConnectors}
            onSetCredential={async () => undefined}
            onOpenCredentials={() => undefined}
          />,
        );
      });

      const bindingsBtn = Array.from(container.querySelectorAll("button")).find((btn) =>
        btn.textContent?.includes("Bindings"),
      );
      expect(bindingsBtn).toBeTruthy();

      await act(async () => {
        bindingsBtn!.click();
      });

      expect(container.textContent).toContain("Bindings for github-mcp");

      // Select agent-a and submit default all-tools (*) binding
      const select = container.querySelector("select") as HTMLSelectElement;
      await act(async () => {
        select.value = "agent-a";
        select.dispatchEvent(new Event("change", { bubbles: true }));
      });

      const saveBindingBtn = Array.from(container.querySelectorAll("button")).find((btn) =>
        btn.textContent?.includes("Save binding"),
      );
      expect(saveBindingBtn).toBeTruthy();

      await act(async () => {
        saveBindingBtn!.click();
      });

      const putCall = fetchMock.mock.calls.find(
        ([u, init]) => String(u).includes("/control/agents/agent-a/connectors/github-mcp/binding") && init?.method === "PUT",
      );
      expect(putCall).toBeTruthy();
      expect(JSON.parse(String(putCall![1]?.body))).toEqual({ tools: ["*"], events: [] });
      expect(onRefreshConnectors).toHaveBeenCalled();
    } finally {
      await act(async () => root.unmount());
      container.remove();
    }
  });

  it("opens preset picker on Add connector and shows guided Feishu MCP setup with unified save", async () => {
    vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
    const fetchMock = vi.fn(() => Promise.resolve(new Response("{}", { status: 200 })));
    vi.stubGlobal("fetch", fetchMock);
    const onSetCredential = vi.fn(async () => ({
      appliedVia: "runtime",
      reloadGeneration: 1,
      credential: { profile: "feishu", kind: "api_key", configured: true },
    }));

    const container = document.createElement("div");
    document.body.appendChild(container);
    const root = createRoot(container);

    try {
      await act(async () => {
        root.render(
          <ConnectorsSettingsSection
            connection={connection}
            connectors={baseConnectors}
            connectorsLoading={false}
            credentialStore={credentialStore}
            agents={[]}
            onRefreshConnectors={async () => undefined}
            onSetCredential={onSetCredential}
            onOpenCredentials={() => undefined}
          />,
        );
      });

      const addBtn = Array.from(container.querySelectorAll("button")).find((btn) =>
        btn.textContent?.includes("Add connector"),
      );
      expect(addBtn).toBeTruthy();

      await act(async () => {
        addBtn!.click();
      });

      expect(container.textContent).toContain("Choose a connector preset");
      expect(container.textContent).toContain("Feishu / Lark MCP");

      const feishuCard = Array.from(container.querySelectorAll<HTMLButtonElement>(".connector-preset-card")).find((btn) =>
        btn.textContent?.includes("Feishu / Lark MCP"),
      );
      expect(feishuCard).toBeTruthy();

      await act(async () => {
        feishuCard!.click();
      });

      // Guided view shows friendly App ID / App Secret and collapses raw runtime settings
      expect(container.textContent).toContain("Add Feishu / Lark MCP");
      expect(container.textContent).toContain("App ID");
      expect(container.textContent).toContain("App Secret");
      expect(container.textContent).toContain("Runtime & command settings (Advanced)");

      const inputs = Array.from(container.querySelectorAll("input"));
      expect(inputs.some((input) => input.value === "feishu")).toBe(true);
      // Raw env key inputs are hidden until Runtime & command settings is expanded
      expect(inputs.some((input) => input.value === "FEISHU_APP_ID")).toBe(false);
    } finally {
      await act(async () => root.unmount());
      container.remove();
    }
  });
});
