// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { beforeEach, describe, expect, it, onTestFinished, vi } from "vitest";

import "../../../i18n";
import { createRuntimeClient } from "../../../runtime/client";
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

beforeEach(() => {
  onTestFinished(() => { vi.unstubAllGlobals(); });
});

const control = "https://runtime.example/api/control";
const connectorPath = `${control}/connectors/bridge`;

async function renderSettings() {
  const fetchMock = vi.fn<typeof fetch>();
  vi.stubGlobal("fetch", fetchMock);
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  const client = createRuntimeClient(connection);
  const container = document.body.appendChild(document.createElement("div"));
  const root = createRoot(container);
  onTestFinished(async () => {
    await act(async () => root.unmount());
    container.remove();
  });

  const refresh = vi.fn(async (): Promise<void> => {});
  function render(connectors: ConnectorSummary[]) {
    root.render(
      <ConnectorsSettingsSection
        connection={connection}
        connectors={connectors}
        connectorsLoading={false}
        credentialStore={credentialStore}
        agents={[]}
        onRefreshConnectors={refresh}
        onSetCredential={client.setCredential}
        onOpenCredentials={() => undefined}
      />,
    );
  }
  await act(async () => render([]));
  refresh.mockClear();

  async function click(text: string, scope: ParentNode = container) {
    const buttons = Array.from(scope.querySelectorAll("button")).filter((b) => b.textContent?.trim() === text);
    expect(buttons, text).toHaveLength(1);
    await act(async () => buttons[0].click());
  }
  async function fill(placeholder: string, value: string) {
    const input = container.querySelector<HTMLInputElement>(`input[placeholder="${placeholder}"]`)!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, value);
      input.dispatchEvent(new Event("input", { bubbles: true }));
    });
  }
  async function select(value: string) {
    const field = container.querySelector<HTMLOptionElement>(`option[value="${value}"]`)!.closest("select")!;
    await act(async () => {
      field.value = value;
      field.dispatchEvent(new Event("change", { bubbles: true }));
    });
  }
  async function startCreate() {
    await click("Add connector", container.querySelector(".settings-inline-actions")!);
    await click("Blank custom connector");
    await fill("github-work", "bridge");
  }
  function expectRequest(method: string, url: string, body?: unknown) {
    expect(fetchMock.mock.calls.filter(([, init]) => init?.method && init.method !== "GET"))
      .toHaveLength(method === "GET" ? 0 : 1);
    const [input, init] = fetchMock.mock.calls[0];
    expect([init?.method ?? "GET", String(input)]).toEqual([method, url]);
    if (body !== undefined) expect(JSON.parse(String(init?.body))).toEqual(body);
    fetchMock.mockClear();
  }
  return { container, fetchMock, refresh, render, click, fill, select, startCreate, expectRequest };
}

describe("ConnectorsSettingsSection", () => {
  it.each(["stdio", "streamable_http", "openapi", "graphql", "jsonrpc"] as const)(
    "creates, inspects, edits, toggles, syncs and deletes a connector (%s)",
    async (transport) => {
      const { container, fetchMock, refresh, render, click, fill, select, startCreate, expectRequest } =
        await renderSettings();
      const summary = {
        ...baseConnectors[0], connectorId: "bridge", transport, credentialProfile: null, description: null, envKeys: [],
      };
      const instance = { connector_id: "bridge", enabled: true, transport, binding_count: 1 };
      const stdio = transport === "stdio";
      const endpoint = stdio ? "bridge-server" : "https://bridge.example/api";
      const field = stdio ? "npx" : "https://api.example.com/mcp";
      const definition = { enabled: true, transport, ...(stdio ? { program: endpoint } : { url: endpoint }) };
      fetchMock.mockImplementation(async () => Response.json({ instance, definition }));

      await startCreate();
      await select(transport);
      await fill(field, endpoint);
      fetchMock.mockResolvedValueOnce(Response.json(instance));
      refresh.mockImplementationOnce(async () => render([summary]));
      await click("Save");
      expectRequest("PUT", connectorPath, definition);
      expect(container.textContent).toContain("Connector bridge saved.");
      expect(container.querySelector('[role="dialog"]')).toBeNull();

      await click("Edit");
      expectRequest("GET", connectorPath);
      expect(container.querySelector<HTMLInputElement>(`input[placeholder="${field}"]`)?.value).toBe(endpoint);
      expect(container.querySelector<HTMLOptionElement>(`option[value="${transport}"]`)?.selected).toBe(true);
      await fill(field, `${endpoint}-v2`);
      fetchMock.mockResolvedValueOnce(Response.json(instance));
      await click("Save");
      expectRequest("PUT", connectorPath, {
        ...definition,
        [stdio ? "program" : "url"]: `${endpoint}-v2`,
      });
      expect(container.querySelector('[role="dialog"]')).toBeNull();

      for (const enabled of [false, true]) {
        fetchMock.mockResolvedValueOnce(Response.json({ ...instance, enabled }));
        refresh.mockImplementationOnce(async () => render([{ ...summary, enabled }]));
        await click(enabled ? "Enable" : "Disable");
        expectRequest("PUT", `${connectorPath}/enabled`, { enabled });
        expect(container.textContent).toContain(enabled ? "Disable" : "Enable");
      }

      fetchMock.mockResolvedValueOnce(Response.json({
        instances: [{ connector_id: "bridge", synced: true, skipped_operations: { write: "unsupported" } }],
      }));
      await click("Sync");
      expectRequest("POST", `${control}/connectors`, { connector_id: "bridge" });
      expect(container.textContent).toContain("Sync complete: 1 succeeded, 0 failed, 1 skipped.");

      await click("Delete");
      const dialog = container.querySelector('[role="dialog"]')!;
      expect(dialog.textContent).toContain('Delete connector "bridge"? This will also remove 1 agent binding(s).');
      expect(fetchMock).not.toHaveBeenCalled();
      fetchMock.mockResolvedValueOnce(Response.json({ connector_id: "bridge", removed: true, removed_bindings: 1 }));
      refresh.mockImplementationOnce(async () => render([]));
      await click("Delete", dialog);
      expectRequest("DELETE", connectorPath);
      expect(container.querySelector('[role="dialog"]')).toBeNull();
      expect(container.textContent).toContain("Deleted connector bridge (1 binding(s) removed).");
      expect(container.textContent).toContain("No connectors configured");
    },
  );

  it("keeps the form open after a failed save and leaves the row intact after rejected actions", async () => {
    const { container, fetchMock, refresh, render, click, startCreate, fill, expectRequest } = await renderSettings();
    const reject = (error: string) => fetchMock.mockResolvedValueOnce(Response.json({ error }, { status: 400 }));
    await startCreate();
    await fill("npx", "bridge-server");
    reject("invalid program");
    await click("Save");
    expectRequest("PUT", connectorPath, { enabled: true, transport: "stdio", program: "bridge-server" });
    expect(container.querySelector('[role="dialog"]')?.textContent).toContain("invalid program");
    await click("Cancel");

    fetchMock.mockResolvedValueOnce(Response.json({
      instance: { connector_id: "bridge", transport: "stdio" },
      definition: { transport: "stdio", program: "bridge-server" },
    }));
    await act(async () => render([{ ...baseConnectors[0], connectorId: "bridge" }]));
    fetchMock.mockClear();
    reject("inspect failed");
    await click("Edit");
    expectRequest("GET", connectorPath);
    expect(container.textContent).toContain("inspect failed");
    expect(container.querySelector('[role="dialog"]')).toBeNull();
    reject("still enabled");
    await click("Disable");
    expectRequest("PUT", `${connectorPath}/enabled`, { enabled: false });
    expect(container.textContent).toContain("still enabled");
    expect(container.textContent).toContain("Disable");
    reject("sync unavailable");
    await click("Sync");
    expectRequest("POST", `${control}/connectors`, { connector_id: "bridge" });
    expect(container.textContent).toContain("sync unavailable");
    await click("Delete");
    const dialog = container.querySelector('[role="dialog"]')!;
    reject("delete refused");
    await click("Delete", dialog);
    expectRequest("DELETE", connectorPath);
    expect(container.textContent).toContain("delete refused");
    await click("Cancel", dialog);
    expect(container.querySelector('[role="dialog"]')).toBeNull();
    expect(container.textContent).toContain("bridge");
    expect(fetchMock).not.toHaveBeenCalled();
    expect(refresh).not.toHaveBeenCalled();
  });

  it("adds and removes a wildcard binding with specific catalog tool and event grants", async () => {
    const { container, fetchMock, render, click, select, expectRequest } = await renderSettings();
    const detail = {
      instance: { connector_id: "bridge", transport: "stdio", enabled: true },
      definition: { transport: "stdio", program: "bridge-server" },
      bindings: [],
      catalog: { synced: true, tools: [{ name: "list_issues" }], events: [{ name: "issue_opened" }] },
    };
    fetchMock.mockImplementation(async () => Response.json(detail));
    await act(async () => render([{ ...baseConnectors[0], connectorId: "bridge", bindingCount: 0 }]));
    fetchMock.mockClear();
    await click("Bindings");
    expectRequest("GET", connectorPath);
    expect(container.textContent).toContain("No agents are bound");
    expect(container.querySelector<HTMLOptionElement>('option[value="*"]')?.selected).toBe(true);
    await select("selected");
    await click("Save binding");
    expect(container.textContent).toContain("Select at least one tool or event scope.");
    expect(fetchMock).not.toHaveBeenCalled();

    await act(async () => container.querySelector<HTMLInputElement>('.connector-checklist-box input[type="checkbox"]')!.click());
    await click("issue_opened");
    const path = `${control}/agents/*/connectors/bridge/binding`;
    const grants = { tools: ["list_issues"], events: [{ event_name: "issue_opened" }] };
    fetchMock.mockResolvedValueOnce(Response.json({ error: "binding denied" }, { status: 400 }));
    await click("Save binding");
    expectRequest("PUT", path, grants);
    expect(container.textContent).toContain("binding denied");
    expect(container.textContent).toContain("No agents are bound");

    fetchMock.mockResolvedValueOnce(Response.json({ bound: true }))
      .mockResolvedValueOnce(Response.json({ ...detail, bindings: [{ agent_id: "*", ...grants }] }));
    await click("Save binding");
    expectRequest("PUT", path, grants);
    expect(container.textContent).toContain("Tools: list_issues");
    expect(container.textContent).toContain("Events: issue_opened");
    fetchMock.mockResolvedValueOnce(Response.json({ unbound: true }));
    await click("Unbind");
    expectRequest("DELETE", path, { tools: [], events: [] });
    expect(container.textContent).toContain("No agents are bound");
    expect(container.textContent).not.toContain("Unbind");
  });

  it("retries inline credential creation and saves only the selected profile on the connector", async () => {
    const { container, fetchMock, click, fill, startCreate, expectRequest } = await renderSettings();
    await startCreate();
    await fill("npx", "bridge-server");
    await click("Create credential inline");
    await fill("github-pat", "bridge-key");
    await fill("Paste token or API key", "test-material");
    const profile = container.querySelector<HTMLSelectElement>('select[aria-label="Credential profile"]')!;
    const payload = { kind: "bearer_token", material: "test-material" };
    fetchMock.mockResolvedValueOnce(Response.json({ error: "store locked" }, { status: 400 }));
    await click("Save & select credential");
    expectRequest("PUT", `${control}/runtime/credentials/bridge-key`, payload);
    expect(container.textContent).toContain("store locked");
    expect(profile.value).toBe("");

    fetchMock.mockResolvedValueOnce(Response.json({ profile: { profile: "bridge-key", configured: true } }));
    await click("Save & select credential");
    expectRequest("PUT", `${control}/runtime/credentials/bridge-key`, payload);
    expect(profile.value).toBe("bridge-key");
    expect(container.textContent).not.toContain("New credential profile");
    fetchMock.mockResolvedValueOnce(Response.json({ connector_id: "bridge", transport: "stdio" }));
    await click("Save");
    expectRequest("PUT", connectorPath, {
      enabled: true, transport: "stdio", program: "bridge-server", credential_profile: "bridge-key",
    });
    expect(container.textContent).toContain("Connector bridge saved.");
  });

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
      // Hardcoded official creation cards are removed; picker redirects to the shared Official catalog
      // while retaining the five generic manual protocol templates and legacy instance recognition.
      expect(container.textContent).toContain("Official integrations (GitHub, Telegram, Feishu / Lark, Email)");
      const presetCards = Array.from(
        container.querySelectorAll<HTMLButtonElement>(".connector-preset-card"),
      );
      expect(presetCards).toHaveLength(5);
      expect(presetCards.some((btn) => btn.textContent?.includes("@holon-run/agentinbox-plugin-"))).toBe(
        false,
      );

      const stdioCard = presetCards.find((btn) => btn.textContent?.includes("MCP Stdio Server"));
      expect(stdioCard).toBeTruthy();

      await act(async () => {
        stdioCard!.click();
      });

      const inputs = Array.from(container.querySelectorAll("input"));
      expect(inputs.some((input) => input.value === "mcp-server")).toBe(true);
    } finally {
      await act(async () => root.unmount());
      container.remove();
    }
  });

  it("displays structured sync failure messages and refreshes successful catalogs on mixed bulk sync", async () => {
    const { container, fetchMock, refresh, render, click, expectRequest } = await renderSettings();
    const goodConnector = { ...baseConnectors[0], connectorId: "good-api", transport: "openapi" };
    const badConnector = { ...baseConnectors[0], connectorId: "bad-stdio", transport: "stdio" };
    await act(async () => render([goodConnector, badConnector]));
    fetchMock.mockClear();

    // Single connector sync failure renders connector + message without a success summary.
    fetchMock.mockResolvedValueOnce(
      Response.json({
        instances: [
          {
            connector_id: "bad-stdio",
            synced: false,
            error: {
              code: "connector_command_unavailable",
              message: "MCP stdio runtime command '/missing' for connector 'bad-stdio' was not found",
            },
          },
        ],
      }),
    );
    const syncButtons = Array.from(container.querySelectorAll("button")).filter(
      (b) => b.textContent?.trim() === "Sync",
    );
    await act(async () => syncButtons[1].click());
    expectRequest("POST", `${control}/connectors`, { connector_id: "bad-stdio" });
    expect(container.textContent).toContain("bad-stdio");
    expect(container.textContent).toContain(
      "MCP stdio runtime command '/missing' for connector 'bad-stdio' was not found",
    );
    expect(container.textContent).not.toContain("Sync complete:");
    expect(refresh).not.toHaveBeenCalled();

    // Bulk mixed sync refreshes successful catalogs while keeping the failure message visible.
    fetchMock.mockResolvedValueOnce(
      Response.json({
        instances: [
          { connector_id: "good-api", synced: true, skipped_operations: { write: "unsupported" } },
          {
            connector_id: "bad-stdio",
            synced: false,
            error: {
              code: "connector_command_unavailable",
              message: "MCP stdio runtime command '/missing' for connector 'bad-stdio' was not found",
            },
          },
        ],
      }),
    );
    await click("Sync all");
    expectRequest("POST", `${control}/connectors`, {});
    expect(refresh).toHaveBeenCalledTimes(1);
    expect(container.textContent).toContain("Sync complete: 1 succeeded, 1 failed, 1 skipped.");
    expect(container.textContent).toContain("bad-stdio");
    expect(container.textContent).toContain(
      "MCP stdio runtime command '/missing' for connector 'bad-stdio' was not found",
    );
  });
});
