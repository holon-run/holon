// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, onTestFinished, vi } from "vitest";

import "../../../i18n";
import type {
  ConnectorSummary,
  CredentialStoreState,
  RuntimeConnection,
} from "../../../runtime/types";
import { clearConnectorCatalogCache } from "./connector-catalog-cache";
import { ConnectorsSettingsSection } from "./ConnectorsSettingsSection";

const connection: RuntimeConnection = {
  mode: "remote",
  source: "http",
  summary: "remote",
  baseUrl: "https://runtime.example",
};

const control = "https://runtime.example/api/control";

const credentialStore: CredentialStoreState = {
  profiles: [
    { profile: "billing-bearer", kind: "bearer_token", configured: true, hasMaterial: true },
  ],
};

function summary(overrides: Partial<ConnectorSummary>): ConnectorSummary {
  return {
    connectorId: "bridge",
    transport: "openapi",
    enabled: true,
    description: null,
    credentialProfile: null,
    envKeys: [],
    minPollIntervalMs: null,
    connectTimeoutMs: null,
    requestTimeoutMs: null,
    closeTimeoutMs: null,
    idleTtlSecs: null,
    hasCachedCatalog: false,
    cachedToolCount: 0,
    cachedEventCount: 0,
    bindingCount: 0,
    ...overrides,
  };
}

const manualConnector = summary({
  connectorId: "bridge",
  transport: "openapi",
  description: "Manual OpenAPI connector",
});

const packageConnector = summary({
  connectorId: "billing",
  transport: "package",
  description: "Billing instance",
  credentialProfile: "billing-bearer",
  bindingCount: 1,
});

const catalogBody = {
  origin: "https://holon.run",
  connectors: [
    {
      id: "billing",
      name: "Billing API",
      summary: "Invoices and payments",
      latest_version: "2.0.0",
      versions: [
        {
          version: "1.0.0",
          protocol: "openapi3",
          base_url: "https://billing.example",
          auth_type: "bearer",
          capabilities: ["http", "openapi3"],
          operations: [{ method: "GET", path: "/invoices", operation_id: "listInvoices" }],
        },
        {
          version: "2.0.0",
          protocol: "openapi3",
          base_url: "https://billing-v2.example",
          auth_type: "bearer",
          capabilities: ["http", "openapi3"],
          operations: [
            { method: "GET", path: "/invoices", operation_id: "listInvoices" },
            { method: "POST", path: "/invoices", operation_id: "createInvoice" },
          ],
        },
      ],
    },
  ],
};

const installedBilling = {
  source: "official",
  id: "billing",
  version: "1.0.0",
  name: "Billing API",
  summary: "Invoices and payments",
  protocol: "openapi3",
  base_url: "https://billing.example",
  auth_type: "bearer",
  capabilities: ["http", "openapi3"],
  files: 3,
  installed_at: "2026-12-15T10:00:00Z",
  lock_error: null,
};

async function mountSection(
  connectors: ConnectorSummary[],
  options?: {
    onOpenCatalog?: () => void;
    initialBindingsConnectorId?: string | null;
    onClearInitialBindingsConnectorId?: () => void;
  },
) {
  const requests: { method: string; url: string }[] = [];
  const fetchMock = vi.fn<typeof fetch>(async (input, init) => {
    const url = String(input);
    const method = init?.method ?? "GET";
    requests.push({ method, url });
    if (url === `${control}/connectors/bridge` && method === "GET") {
      return Response.json({
        instance: { connector_id: "bridge", enabled: true, transport: "openapi" },
        definition: { transport: "openapi", url: "https://bridge.example/api", enabled: true },
        bindings: [],
        catalog: null,
      });
    }
    if (url === `${control}/connectors/billing` && method === "GET") {
      return Response.json({
        instance: {
          connector_id: "billing",
          enabled: true,
          transport: "package",
          credential_profile: "billing-bearer",
          binding_count: 1,
        },
        definition: {
          transport: "package",
          source: "official",
          id: "billing",
          version: "1.0.0",
          enabled: true,
          credential_profile: "billing-bearer",
        },
        bindings: [{ agent_id: "*", tools: ["*"], events: [] }],
        catalog: null,
      });
    }
    if (url === `${control}/connectors/fs-mcp` && method === "GET") {
      return Response.json({
        instance: {
          connector_id: "fs-mcp",
          enabled: true,
          transport: "package",
          credential_profile: "fs-cred",
          binding_count: 0,
          allow_launch: false,
        },
        definition: {
          transport: "package",
          source: "official",
          id: "filesystem-tools",
          version: "1.0.0",
          enabled: true,
          credential_profile: "fs-cred",
          allow_launch: false,
        },
        bindings: [],
        catalog: null,
        launch_preview: {
          source: "official",
          package_id: "filesystem-tools",
          version: "1.0.0",
          origin: "https://holon.run",
          command: "npx",
          args: ["-y", "@acme/mcp-filesystem@1.2.0", "--mode", "read only"],
          config_mappings: [
            {
              name: "root",
              type: "string",
              env: "MCP_FS_ROOT",
              required: true,
              configured: true,
              effective_value: "/srv/docs",
            },
          ],
          credential_mappings: [
            {
              name: "api_key",
              env: "MCP_FS_API_KEY",
              required: true,
              credential_profile: "fs-cred",
            },
          ],
          permissions: ["tools", "resources"],
          allow_launch: false,
          execution_warning:
            "Approving launch runs the declared local command directly without a shell; depending on the command, it may access the network and execute local code.",
        },
      });
    }
    if (url === `${control}/connectors/fs-mcp/launch-approval` && method === "PUT") {
      const body = JSON.parse(String(init?.body ?? "{}")) as { allow_launch?: boolean };
      return Response.json({
        connector_id: "fs-mcp",
        enabled: true,
        transport: "package",
        credential_profile: "fs-cred",
        binding_count: 0,
        allow_launch: Boolean(body.allow_launch),
      });
    }
    if (url === `${control}/connectors/legacy-mcp` && method === "GET") {
      return Response.json({
        instance: {
          connector_id: "legacy-mcp",
          enabled: true,
          transport: "package",
          credential_profile: null,
          binding_count: 0,
          allow_launch: false,
        },
        definition: {
          transport: "package",
          source: "official",
          id: "legacy-tools",
          version: "1.0.0",
          enabled: true,
          allow_launch: false,
        },
        bindings: [],
        catalog: null,
        launch_preview_error:
          "legacy MCP package definition using 'plugin' is incompatible with the command/args contract; uninstall and reinstall an updated package version",
      });
    }
    if (url === `${control}/connector-packages/catalog` && method === "GET") {
      return Response.json(catalogBody);
    }
    if (url === `${control}/connector-packages/catalog?id=billing` && method === "GET") {
      return Response.json(catalogBody);
    }
    if (url === `${control}/connector-packages` && method === "GET") {
      return Response.json({ packages: [installedBilling] });
    }
    return Response.json({ error: `unexpected fixture request: ${method} ${url}` }, { status: 404 });
  });
  vi.stubGlobal("fetch", fetchMock);
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

  const refresh = vi.fn(async (): Promise<void> => {});
  const container = document.body.appendChild(document.createElement("div"));
  const root = createRoot(container);
  onTestFinished(async () => {
    await act(async () => root.unmount());
    container.remove();
  });
  await act(async () => {
    root.render(
      <ConnectorsSettingsSection
        connection={connection}
        connectors={connectors}
        connectorsLoading={false}
        credentialStore={credentialStore}
        agents={[]}
        onRefreshConnectors={refresh}
        onSetCredential={vi.fn(async () => ({ reloadGeneration: 1 }))}
        onOpenCredentials={() => undefined}
        onOpenCatalog={options?.onOpenCatalog}
        initialBindingsConnectorId={options?.initialBindingsConnectorId}
        onClearInitialBindingsConnectorId={options?.onClearInitialBindingsConnectorId}
      />,
    );
  });
  await flush();

  async function flush() {
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
  }

  function rowFor(marker: string): HTMLElement {
    const row = Array.from(container.querySelectorAll<HTMLElement>(".settings-provider-row")).find(
      (item) =>
        item.textContent?.includes(marker) &&
        Array.from(item.querySelectorAll("button")).some(
          (button) => button.textContent?.trim() === "Delete",
        ),
    );
    expect(row, marker).toBeTruthy();
    return row!;
  }

  function rowButtons(marker: string): string[] {
    return Array.from(rowFor(marker).querySelectorAll("button"))
      .map((button) => button.textContent?.trim() ?? "")
      .filter(Boolean);
  }

  async function clickButton(text: string, scope: ParentNode = container) {
    const buttons = Array.from(scope.querySelectorAll("button")).filter(
      (button) => button.textContent?.trim() === text,
    );
    expect(buttons, text).toHaveLength(1);
    await act(async () => {
      buttons[0].click();
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
  }

  return { container, requests, refresh, rowFor, rowButtons, clickButton, flush };
}

beforeEach(() => {
  clearConnectorCatalogCache();
  onTestFinished(() => {
    clearConnectorCatalogCache();
    vi.unstubAllGlobals();
  });
});

afterEach(() => {
  document.body.innerHTML = "";
});

describe("ConnectorsSettingsSection package integration", () => {
  it("keeps manual connectors editable while package instances show version badges and version management", async () => {
    const section = await mountSection([manualConnector, packageConnector]);

    expect(section.container.textContent).toContain("billing@1.0.0");
    expect(section.rowButtons("bridge")).toContain("Edit");
    expect(section.rowButtons("bridge")).not.toContain("Versions");
    expect(section.rowButtons("billing")).toContain("Versions");
    expect(section.rowButtons("billing")).not.toContain("Edit");
    expect(section.rowButtons("billing")).toContain("Delete");
    expect(section.rowButtons("billing")).toContain("Bindings");
    expect(section.requests.some((request) => request.url.includes("/connector-packages"))).toBe(false);

    const toggle = Array.from(section.container.querySelectorAll("button")).find(
      (button) => button.textContent?.trim() === "Official catalog",
    )!;
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    await act(async () => {
      toggle.click();
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
    expect(toggle.getAttribute("aria-expanded")).toBe("true");
    expect(section.container.textContent).toContain("Official connector catalog");
    expect(section.container.textContent).toContain("Billing API");
    expect(section.requests.filter((request) => request.url.includes("/connector-packages"))).toHaveLength(2);
    expect(section.container.textContent).toContain("Add instance");
    expect(section.container.textContent).toContain("billing (v1.0.0 → v2.0.0)");
    // Manual connector actions stay untouched with the catalog panel open.
    expect(section.rowButtons("bridge")).toContain("Edit");
  });

  it("opens the version manager from a package instance and loads the same host state", async () => {
    const section = await mountSection([packageConnector]);

    await section.clickButton("Versions", section.rowFor("billing"));
    const dialog = section.container.querySelector('[role="dialog"]')!;
    expect(dialog).toBeTruthy();
    expect(dialog.textContent).toContain("Manage package version");
    expect(dialog.textContent).toContain("Current v1.0.0");
    expect(
      section.requests.filter(
        (request) => request.url === `${control}/connector-packages/catalog?id=billing`,
      ),
    ).toHaveLength(1);
    expect(
      section.requests.filter((request) => request.url === `${control}/connector-packages`),
    ).toHaveLength(1);

    const close = dialog.querySelector<HTMLButtonElement>('button[aria-label="Close"]')!;
    await act(async () => {
      close.click();
    });
    expect(section.container.querySelector('[role="dialog"]')).toBeNull();
  });

  it("displays MCP stdio launch preview and legacy reinstall diagnostics without exposing secrets", async () => {
    const mcpConnector = summary({
      connectorId: "fs-mcp",
      transport: "package",
      description: "MCP filesystem instance",
      credentialProfile: "fs-cred",
      allowLaunch: false,
    });
    const legacyConnector = summary({
      connectorId: "legacy-mcp",
      transport: "package",
      description: "Legacy plugin MCP instance",
      allowLaunch: false,
    });

    const section = await mountSection([mcpConnector, legacyConnector]);

    const mcpRow = section.rowFor("fs-mcp");
    expect(mcpRow.textContent).toContain("Launch approval required");
    expect(mcpRow.textContent).toContain("npx");
    expect(mcpRow.textContent).toContain("@acme/mcp-filesystem@1.2.0");
    expect(mcpRow.textContent).toContain("read only");
    expect(mcpRow.textContent).toContain("MCP_FS_ROOT");
    expect(mcpRow.textContent).toContain("/srv/docs");
    expect(mcpRow.textContent).toContain("MCP_FS_API_KEY");
    expect(mcpRow.textContent).toContain("fs-cred");
    expect(mcpRow.textContent).toContain("tools, resources");
    expect(mcpRow.textContent).toContain("without a shell");

    const legacyRow = section.rowFor("legacy-mcp");
    expect(legacyRow.textContent).toContain("incompatible with the command/args contract");
    expect(legacyRow.textContent).toContain("uninstall and reinstall");

    // Approve launch explicitly via the shared launch-approval endpoint
    const syncBtn = Array.from(mcpRow.querySelectorAll("button")).find(
      (btn) => btn.textContent?.trim() === "Sync",
    )!;
    expect(syncBtn.disabled).toBe(true);
    await section.clickButton("Approve launch", mcpRow);
    const approvalReqs = section.requests.filter(
      (req) => req.url === `${control}/connectors/fs-mcp/launch-approval` && req.method === "PUT",
    );
    expect(approvalReqs).toHaveLength(1);
    expect(section.container.textContent).toContain("Launch approved for fs-mcp.");
  });

  it("collapses MCP launch preview inside a disclosure once launch is approved", async () => {
    const approvedMcp = summary({
      connectorId: "fs-mcp",
      transport: "package",
      description: "Approved MCP filesystem instance",
      credentialProfile: "fs-cred",
      allowLaunch: true,
    });
    const section = await mountSection([approvedMcp]);
    const mcpRow = section.rowFor("fs-mcp");
    const disclosure = mcpRow.querySelector("details.connector-disclosure");
    expect(disclosure).toBeTruthy();
    expect(disclosure?.hasAttribute("open")).toBe(false);
    expect(disclosure?.textContent).toContain("Command: npx");
    expect(disclosure?.textContent).toContain("@acme/mcp-filesystem@1.2.0");
  });

  it("delegates Official catalog triggers to the global Library catalog when onOpenCatalog is provided", async () => {
    const onOpenCatalog = vi.fn();
    const section = await mountSection([manualConnector, packageConnector], { onOpenCatalog });

    const headerCatalogBtn = Array.from(section.container.querySelectorAll("button")).find(
      (button) => button.textContent?.trim() === "Official catalog",
    )!;
    expect(headerCatalogBtn.getAttribute("aria-expanded")).toBeNull();
    await act(async () => {
      headerCatalogBtn.click();
    });
    expect(onOpenCatalog).toHaveBeenCalledTimes(1);
    expect(section.container.textContent).not.toContain("Official connector catalog");
    expect(section.requests.some((request) => request.url.includes("/connector-packages"))).toBe(false);

    // Preset picker modal's registry CTA also routes to the global Library entry.
    await section.clickButton("Add connector");
    const dialog = section.container.querySelector('[role="dialog"]')!;
    expect(dialog).toBeTruthy();
    await section.clickButton("Official catalog", dialog);
    expect(onOpenCatalog).toHaveBeenCalledTimes(2);
    expect(section.container.querySelector('[role="dialog"]')).toBeNull();
  });

  it("opens bindings automatically when navigated with initialBindingsConnectorId", async () => {
    const onClearInitialBindingsConnectorId = vi.fn();
    const section = await mountSection([packageConnector], {
      initialBindingsConnectorId: "billing",
      onClearInitialBindingsConnectorId,
    });

    expect(onClearInitialBindingsConnectorId).toHaveBeenCalledTimes(1);
    const dialog = section.container.querySelector('[role="dialog"]')!;
    expect(dialog).toBeTruthy();
    expect(dialog.textContent).toContain("billing");
  });

  it("checks for package updates and opens the version manager pre-selected to the latest version", async () => {
    const section = await mountSection([packageConnector]);
    expect(section.rowButtons("billing")).not.toContain("Upgrade to v2.0.0");

    await section.clickButton("Check updates");
    expect(section.container.textContent).toContain("1 package connector(s) can be upgraded.");
    expect(section.rowButtons("billing")).toContain("Upgrade to v2.0.0");

    await section.clickButton("Upgrade to v2.0.0", section.rowFor("billing"));
    const dialog = section.container.querySelector('[role="dialog"]')!;
    expect(dialog).toBeTruthy();
    expect(dialog.textContent).toContain("Manage package version");
    const targetSelect = dialog.querySelector<HTMLSelectElement>("select")!;
    expect(targetSelect.value).toBe("2.0.0");
  });
});
