// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, onTestFinished, vi } from "vitest";

import i18n from "i18next";
import "../../../i18n";
import type {
  ConnectorCatalog,
  CredentialMutationResult,
  CredentialStoreState,
  RuntimeConnection,
} from "../../../runtime/types";
import {
  clearConnectorCatalogCache,
  writeCachedConnectorCatalog,
} from "./connector-catalog-cache";
import { ConnectorCatalogPanel } from "./ConnectorCatalogPanel";

const connection: RuntimeConnection = {
  mode: "remote",
  source: "http",
  summary: "remote",
  baseUrl: "https://runtime.example",
};

const control = "https://runtime.example/api/control";

const catalogResponse = {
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
    {
      id: "public-feed",
      name: "Public Feed",
      summary: "Anonymous read-only feed",
      latest_version: "1.0.0",
      versions: [
        {
          version: "1.0.0",
          protocol: "openapi3",
          base_url: "https://feed.example",
          auth_type: "none",
          capabilities: ["http", "openapi3"],
          operations: [{ method: "GET", path: "/items", operation_id: "listItems" }],
        },
      ],
    },
  ],
};

function packageDto(overrides: Record<string, unknown> = {}) {
  return {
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
    ...overrides,
  };
}

interface RecordedRequest {
  method: string;
  url: string;
  body: unknown;
}

interface HarnessOptions {
  catalog?: Record<string, unknown>;
  packages?: Record<string, unknown>[];
  existingConnectorIds?: string[];
  packageInstances?: Array<{
    connectorId: string;
    source: "official" | "custom";
    id: string;
    version: string;
  }>;
  credentialStore?: CredentialStoreState;
  onOpenConnectors?: () => void;
  onInstalledCountChange?: (count: number) => void;
  onInstall?: (body: { id: string; version?: string | null }) => { status?: number; body: unknown };
  onUninstall?: (url: string) => { status?: number; body: unknown };
  onImport?: (body: Record<string, unknown>) => { status?: number; body: unknown };
  onPutConnector?: (connectorId: string, body: Record<string, unknown>) => unknown;
  onGetConnector?: (connectorId: string) => unknown;
  onOAuthDeviceCapabilities?: (url: string) => { status?: number; body: unknown };
  onOAuthDeviceStart?: (
    url: string,
    body: Record<string, unknown>,
  ) => { status?: number; body: unknown };
  onOAuthDeviceCancel?: (jobId: string) => { status?: number; body: unknown };
  onOAuthAuthCodeCapabilities?: (url: string) => { status?: number; body: unknown };
  onOAuthAuthCodeStart?: (
    url: string,
    body: Record<string, unknown>,
  ) => { status?: number; body: unknown };
  onOAuthAuthCodeComplete?: (
    url: string,
    body: Record<string, unknown>,
  ) => { status?: number; body: unknown };
  onGetJob?: (jobId: string) => { status?: number; body: unknown };
}

async function mountPanel(options: HarnessOptions = {}) {
  const state = { packages: [...(options.packages ?? [])] };
  const requests: RecordedRequest[] = [];
  const fetchMock = vi.fn<typeof fetch>(async (input, init) => {
    const url = String(input);
    const method = init?.method ?? "GET";
    const body = init?.body ? JSON.parse(String(init.body)) : undefined;
    requests.push({ method, url, body });
    if (url.startsWith(`${control}/connector-packages/catalog`) && method === "GET") {
      return Response.json(options.catalog ?? catalogResponse);
    }
    if (url === `${control}/connector-packages` && method === "GET") {
      return Response.json({ packages: state.packages });
    }
    if (url === `${control}/connector-packages/install` && method === "POST") {
      const result = options.onInstall?.(body as { id: string; version?: string | null });
      if (result) {
        return Response.json(result.body, { status: result.status ?? 200 });
      }
      const version = (body as { version: string }).version;
      const base =
        version === "2.0.0"
          ? { base_url: "https://billing-v2.example" }
          : version === "1.0.0"
            ? { base_url: "https://billing.example" }
            : { base_url: "https://feed.example", auth_type: "none", id: "public-feed", name: "Public Feed" };
      const installed = packageDto({
        ...base,
        version,
        ...((body as { id: string }).id !== "billing" ? { id: (body as { id: string }).id } : {}),
      });
      state.packages.push(installed);
      return Response.json({ ...installed, outcome: "installed" });
    }
    if (url === `${control}/connector-packages/import` && method === "POST") {
      const result = options.onImport?.(body as Record<string, unknown>);
      if (result) {
        if ((result.status ?? 200) < 300) {
          state.packages.push(result.body as Record<string, unknown>);
        }
        return Response.json(result.body, { status: result.status ?? 200 });
      }
      const imported = packageDto({
        source: "custom",
        id: (body as Record<string, unknown>).id as string,
        version: (body as Record<string, unknown>).version as string,
        base_url: (body as Record<string, unknown>).baseUrl as string,
        auth_type: ((body as Record<string, unknown>).authType as string) ?? "none",
        protocol: "openapi3",
      });
      state.packages.push(imported);
      return Response.json({ ...imported, outcome: "installed" });
    }
    if (url.startsWith(`${control}/connector-packages/`) && method === "DELETE") {
      const result = options.onUninstall?.(url);
      if (result) {
        if ((result.status ?? 200) < 300) {
          const parts = url.split("/");
          const source = parts[6];
          const id = parts[7];
          const version = parts[8];
          state.packages = state.packages.filter(
            (pkg) => !(pkg.source === source && pkg.id === id && pkg.version === version),
          );
        }
        return Response.json(result.body, { status: result.status ?? 200 });
      }
      return Response.json({ source: "official", id: "billing", version: "1.0.0", removed: true });
    }
    if (url.startsWith(`${control}/connectors/`) && method === "GET" && options.onGetConnector) {
      const connectorId = decodeURIComponent(url.slice(`${control}/connectors/`.length));
      return Response.json(options.onGetConnector(connectorId));
    }
    if (url.startsWith(`${control}/connectors/`) && method === "PUT") {
      const connectorId = decodeURIComponent(url.slice(`${control}/connectors/`.length));
      const response = options.onPutConnector?.(connectorId, body as Record<string, unknown>) ?? {
        connector_id: connectorId,
        enabled: true,
        transport: (body as Record<string, unknown>)?.transport ?? "package",
      };
      return Response.json(response);
    }
    if (url.endsWith("/oauth/device") && method === "GET" && options.onOAuthDeviceCapabilities) {
      const result = options.onOAuthDeviceCapabilities(url);
      return Response.json(result.body, { status: result.status ?? 200 });
    }
    if (url.endsWith("/oauth/device/start") && method === "POST" && options.onOAuthDeviceStart) {
      const result = options.onOAuthDeviceStart(url, (body ?? {}) as Record<string, unknown>);
      return Response.json(result.body, { status: result.status ?? 202 });
    }
    if (
      url.endsWith("/oauth/authorization-code") &&
      method === "GET" &&
      options.onOAuthAuthCodeCapabilities
    ) {
      const result = options.onOAuthAuthCodeCapabilities(url);
      return Response.json(result.body, { status: result.status ?? 200 });
    }
    if (
      url.endsWith("/oauth/authorization-code/start") &&
      method === "POST" &&
      options.onOAuthAuthCodeStart
    ) {
      const result = options.onOAuthAuthCodeStart(url, (body ?? {}) as Record<string, unknown>);
      return Response.json(result.body, { status: result.status ?? 200 });
    }
    if (
      url.endsWith("/oauth/authorization-code/complete") &&
      method === "POST" &&
      options.onOAuthAuthCodeComplete
    ) {
      const result = options.onOAuthAuthCodeComplete(url, (body ?? {}) as Record<string, unknown>);
      return Response.json(result.body, { status: result.status ?? 200 });
    }
    if (
      url.startsWith(`${control}/connector-packages/oauth/device/`) &&
      url.endsWith("/cancel") &&
      method === "POST" &&
      options.onOAuthDeviceCancel
    ) {
      const jobId = decodeURIComponent(
        url
          .slice(`${control}/connector-packages/oauth/device/`.length)
          .slice(0, -"/cancel".length),
      );
      const result = options.onOAuthDeviceCancel(jobId);
      return Response.json(result.body, { status: result.status ?? 200 });
    }
    if (url.startsWith("https://runtime.example/api/jobs/") && method === "GET" && options.onGetJob) {
      const jobId = decodeURIComponent(url.slice("https://runtime.example/api/jobs/".length));
      const result = options.onGetJob(jobId);
      return Response.json(result.body, { status: result.status ?? 200 });
    }
    return Response.json({ error: `unexpected fixture request: ${method} ${url}` }, { status: 404 });
  });
  vi.stubGlobal("fetch", fetchMock);
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

  const refresh = vi.fn(async (): Promise<void> => {});
  const onRefreshCredentialStore = vi.fn(async (): Promise<void> => {});
  const onSetCredential = vi.fn(
    async (): Promise<CredentialMutationResult> => ({ reloadGeneration: 1 }),
  );
  const onOpenCredentials = vi.fn();
  const onOpenBindings = vi.fn();
  const container = document.body.appendChild(document.createElement("div"));
  const root = createRoot(container);
  onTestFinished(async () => {
    await act(async () => root.unmount());
    container.remove();
  });

  await act(async () => {
    root.render(
      <ConnectorCatalogPanel
        connection={connection}
        existingConnectorIds={options.existingConnectorIds ?? []}
        packageInstances={options.packageInstances}
        credentialStore={
          options.credentialStore ?? {
            profiles: [
              { profile: "billing-bearer", kind: "bearer_token", configured: true, hasMaterial: true },
            ],
          }
        }
        onSetCredential={onSetCredential}
        onRefreshCredentialStore={onRefreshCredentialStore}
        onRefreshConnectors={refresh}
        onOpenCredentials={onOpenCredentials}
        onOpenConnectors={options.onOpenConnectors}
        onOpenBindings={onOpenBindings}
        onInstalledCountChange={options.onInstalledCountChange}
      />,
    );
  });
  await flush();

  async function flush() {
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
  }

  async function click(text: string, scope: ParentNode = container) {
    const buttons = Array.from(scope.querySelectorAll("button")).filter(
      (button) => button.textContent?.trim() === text,
    );
    expect(buttons, text).toHaveLength(1);
    await act(async () => {
      buttons[0].click();
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
  }

  async function fill(selector: string, value: string) {
    const input = container.querySelector<HTMLInputElement>(selector);
    expect(input, selector).not.toBeNull();
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, value);
      input!.dispatchEvent(new Event("input", { bubbles: true }));
    });
  }

  async function select(value: string, scope: ParentNode = container) {
    const option = Array.from(scope.querySelectorAll("option")).find(
      (item) => item.value === value,
    );
    expect(option, value).toBeTruthy();
    const selectElement = option!.closest("select")!;
    await act(async () => {
      selectElement.value = value;
      selectElement.dispatchEvent(new Event("change", { bubbles: true }));
    });
  }

  async function clickInRow(marker: string, text: string) {
    const rows = Array.from(container.querySelectorAll(".settings-provider-row")).filter(
      (row) => row.textContent?.includes(marker),
    );
    const buttons = rows
      .flatMap((row) => Array.from(row.querySelectorAll("button")))
      .filter((button) => button.textContent?.trim() === text);
    expect(buttons, `${marker} / ${text}`).toHaveLength(1);
    await act(async () => {
      buttons[0].click();
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
  }

  async function openInstalledTab() {
    const tab = Array.from(container.querySelectorAll("button")).find((button) =>
      button.textContent?.includes("Local packages"),
    )!;
    expect(tab, "Local packages tab").toBeTruthy();
    await act(async () => {
      tab.click();
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
  }

  return {
    container,
    fetchMock,
    requests,
    refresh,
    onRefreshCredentialStore,
    onSetCredential,
    onOpenCredentials,
    onOpenBindings,
    click,
    fill,
    select,
    clickInRow,
    openInstalledTab,
    flush,
  };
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

describe("ConnectorCatalogPanel", () => {
  it("discovers the official catalog, prepares an exact version into configure modal, and refresh never upgrades", async () => {
    const panel = await mountPanel();
    expect(panel.requests.map((request) => `${request.method} ${request.url}`)).toEqual([
      `GET ${control}/connector-packages/catalog`,
      `GET ${control}/connector-packages`,
    ]);
    expect(panel.container.textContent).toContain("Official connector catalog");
    expect(panel.container.textContent).toContain("Catalog origin: https://holon.run");
    expect(panel.container.textContent).toContain("Billing API");
    expect(panel.container.textContent).toContain("GET /invoices (listInvoices)");
    expect(panel.container.textContent).toContain("POST /invoices (createInvoice)");

    await panel.clickInRow("Billing API", "Use v1.0.0");
    const installRequests = panel.requests.filter(
      (request) => request.url === `${control}/connector-packages/install`,
    );
    expect(installRequests).toHaveLength(1);
    expect(installRequests[0].method).toBe("POST");
    expect(installRequests[0].body).toEqual({ id: "billing", version: "1.0.0" });
    expect(JSON.stringify(installRequests[0].body)).not.toMatch(/token|secret|credential|profile/i);
    // Preparing automatically opens the configure modal, without registering or granting anything yet.
    const dialog = panel.container.querySelector('[role="dialog"]')!;
    expect(dialog).toBeTruthy();
    expect(dialog.textContent).toContain("Configure connector instance");
    expect(dialog.textContent).toContain("billing v1.0.0");
    await panel.click("Cancel", dialog);
    expect(panel.container.querySelector('[role="dialog"]')).toBeNull();
    expect(panel.container.textContent).toContain("billing v1.0.0: installed");
    expect(panel.container.textContent).toContain("Installed");
    // Preparing stored only the package: no instance registration and no grant.
    expect(panel.requests.some((request) => request.url.startsWith(`${control}/connectors`))).toBe(false);
    expect(panel.requests.some((request) => request.url.includes("/binding"))).toBe(false);
    expect(panel.refresh).not.toHaveBeenCalled();

    const beforeRefresh = panel.requests.length;
    await panel.click("Refresh catalog");
    const refreshRequests = panel.requests.slice(beforeRefresh);
    expect(refreshRequests.every((request) => request.method === "GET")).toBe(true);
    expect(refreshRequests.some((request) => request.url.endsWith("/connector-packages/catalog"))).toBe(true);
    expect(refreshRequests.some((request) => request.url.endsWith("/connector-packages/install"))).toBe(false);
    expect(refreshRequests.some((request) => request.url.includes("/upgrade"))).toBe(false);
    // v1.0.0 remains locally locked; latest v2.0.0 is still an explicit action.
    const billingRow = Array.from(panel.container.querySelectorAll(".settings-provider-row")).find(
      (row) =>
        row.textContent?.includes("Billing API") &&
        row.textContent?.includes("Invoices and payments"),
    )!;
    const billingButtons = Array.from(billingRow.querySelectorAll("button")).map((button) =>
      button.textContent?.trim(),
    );
    expect(billingButtons).toContain("Add instance");
    expect(billingButtons).toContain("Use v1.0.0");
    expect(billingRow.textContent).toContain("Installed");
  });

  it("registers an anonymous package instance without a credential profile", async () => {
    const panel = await mountPanel({
      packages: [
        packageDto({
          id: "public-feed",
          name: "Public Feed",
          summary: "Anonymous read-only feed",
          base_url: "https://feed.example",
          auth_type: "none",
          version: "1.0.0",
        }),
      ],
    });

    await panel.openInstalledTab();
    await panel.click("Configure instance");
    const dialog = panel.container.querySelector('[role="dialog"]')!;
    expect(dialog).toBeTruthy();
    expect(dialog.textContent).toContain("Configure connector instance");
    expect(dialog.textContent).toContain("No auth");
    expect(dialog.textContent).toContain("must not reference a credential profile");
    expect(dialog.querySelector("select")).toBeNull();

    await panel.click("Register instance", dialog);
    const put = panel.requests.filter((request) => request.method === "PUT");
    expect(put).toHaveLength(1);
    expect(put[0].url).toBe(`${control}/connectors/public-feed`);
    expect(put[0].body).toEqual({
      transport: "package",
      source: "official",
      id: "public-feed",
      version: "1.0.0",
      enabled: true,
    });
    expect(JSON.stringify(put[0].body)).not.toContain("credential_profile");
    expect(panel.container.querySelector('[role="dialog"]')).toBeNull();
    expect(panel.container.textContent).toContain(
      "Connector instance public-feed registered for public-feed v1.0.0. No agent is authorized yet.",
    );
    expect(panel.refresh).toHaveBeenCalledTimes(1);
    expect(panel.requests.some((request) => request.url === `${control}/connector-packages/install`)).toBe(false);
    expect(panel.requests.some((request) => request.url.includes("/binding"))).toBe(false);
  });

  it.each(["basic", "headers"])("collects %s values separately and registers only the chosen ID", async (authType) => {
    const basic = authType === "basic";
    const headers = basic
      ? [{ name: "Authorization", template: "Basic base64({{username}}:{{password}})" }]
      : [{ name: "Authorization", template: "Bearer {{token}}" }, { name: "X-App-Key", template: "{{appKey}}" }];
    const panel = await mountPanel({
      packages: [packageDto({
        auth_type: authType,
        http_auth: { target: "https://billing.example", auth_type: authType, headers },
      })],
      credentialStore: { profiles: [{
        profile: "shared", kind: "api_key", configured: true,
        ...(basic ? { hasUsername: true, hasPassword: true } : { fieldKeys: ["token", "appKey"] }),
      }] },
    });
    await panel.openInstalledTab();
    await panel.click("Configure instance");
    const dialog = panel.container.querySelector('[role="dialog"]')!;
    const select = dialog.querySelector("select")!;
    expect(select.value).toBe("");
    expect(select.textContent).toContain("shared");
    expect(dialog.textContent).toContain("https://billing.example");
    for (const header of headers) expect(dialog.textContent).toContain(`${header.name}: ${header.template}`);
    await panel.click("Register instance", dialog);
    expect(panel.requests.some((request) => request.method === "PUT")).toBe(false);
    const inputs = dialog.querySelectorAll<HTMLInputElement>('input[type="password"]');
    expect(inputs).toHaveLength(2);
    for (const [index, input] of Array.from(inputs).entries()) {
      await act(async () => {
        Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, `fixture-${index}`);
        input.dispatchEvent(new Event("input", { bubbles: true }));
      });
    }
    await panel.click("Save credential profile", dialog);
    expect(panel.onSetCredential).toHaveBeenCalledWith(
      `billing-${authType}`, "api_key", "",
      basic ? { username: "fixture-0", password: "fixture-1" } : { fields: { token: "fixture-0", appKey: "fixture-1" } },
    );
    expect(dialog.textContent).not.toContain("fixture-");
    for (const input of Array.from(inputs)) expect(input.value).toBe("");
    await panel.select("shared", dialog);
    await panel.click("Register instance", dialog);
    expect(panel.requests.find((r) => r.method === "PUT")?.body).toMatchObject({ credential_profile: "shared" });
    expect(JSON.stringify(panel.requests)).not.toContain("fixture-");
  });

  it.each([false, true])("uses host OAuth profiles only (configured: %s)", async (configured) => {
    const panel = await mountPanel({
      packages: [packageDto({ protocol: "mcp", transport: "streamable_http", auth_type: "oauth" })],
      credentialStore: { profiles: configured
        ? [{ profile: "host-login", kind: "oauth", configured: true, hasOauth: true }]
        : [] },
    });
    await panel.openInstalledTab();
    await panel.click("Configure instance");
    const dialog = panel.container.querySelector('[role="dialog"]')!;
    expect(dialog.textContent).toContain("Sign in with OAuth on the Holon host");
    expect(dialog.textContent).not.toContain("Save credential profile");
    expect(dialog.textContent).not.toContain("api_key");
    if (configured) await panel.select("host-login", dialog);
    await panel.click("Register instance", dialog);
    const request = panel.requests.find((r) => r.method === "PUT");
    if (configured) expect(request?.body).toMatchObject({ credential_profile: "host-login" });
    else expect(request).toBeUndefined();
  });

  it("hides Device Code sign-in when server metadata does not advertise device_authorization_endpoint", async () => {
    const panel = await mountPanel({
      packages: [
        packageDto({
          id: "todoist-mcp",
          name: "Todoist MCP",
          protocol: "mcp",
          transport: "streamable_http",
          auth_type: "oauth",
          base_url: "https://ai.todoist.net/mcp",
        }),
      ],
      credentialStore: {
        profiles: [{ profile: "todoist-existing", kind: "oauth", configured: true, hasOauth: true }],
      },
      onOAuthDeviceCapabilities: () => ({ body: { supported: false } }),
    });

    await panel.openInstalledTab();
    await panel.click("Configure instance");
    const dialog = panel.container.querySelector('[role="dialog"]')!;
    expect(dialog.textContent).not.toContain("Sign in with OAuth Device Code");
    expect(dialog.textContent).not.toContain("Sign in with Device Code");
    expect(dialog.textContent).toContain("Sign in with OAuth on the Holon host");

    // Existing profile selection still works.
    await panel.select("todoist-existing", dialog);
    await panel.click("Register instance", dialog);
    expect(panel.requests.find((r) => r.method === "PUT")?.body).toMatchObject({
      credential_profile: "todoist-existing",
    });
  });

  it("completes OAuth Authorization Code + PKCE login when Device Code is unsupported, handles recoverable/expired errors, and selects the new profile", async () => {
    let completeAttempt = 0;
    const panel = await mountPanel({
      packages: [
        packageDto({
          id: "membase-mcp",
          name: "Membase MCP",
          version: "0.1.1",
          protocol: "mcp",
          transport: "streamable_http",
          auth_type: "oauth",
          base_url: "https://api.app.membase.com/mcp-http",
        }),
      ],
      credentialStore: { profiles: [] },
      onOAuthDeviceCapabilities: () => ({ body: { supported: false } }),
      onOAuthAuthCodeCapabilities: () => ({
        body: {
          supported: true,
          provider_supported: true,
          callback_configured: true,
          callback_base_url_is_loopback: false,
          redirect_uri: "https://holon.example.com/oauth/callback",
          issuer: "https://api.app.membase.com",
          scopes_supported: ["read", "write"],
        },
      }),
      onOAuthAuthCodeStart: (_url, body) => ({
        body: {
          ok: true,
          session_id: "0123456789abcdef0123456789abcdef",
          profile: body.profile,
          authorization_url:
            "https://api.app.membase.com/oauth/authorize?response_type=code&state=st-1&redirect_uri=https%3A%2F%2Fholon.example.com%2Foauth%2Fcallback",
          redirect_uri: "https://holon.example.com/oauth/callback",
          scopes: ["read", "write"],
          expires_at: "2027-12-31T12:15:00Z",
        },
      }),
      onOAuthAuthCodeComplete: (_url, body) => {
        completeAttempt += 1;
        if (completeAttempt === 1) {
          return {
            status: 400,
            body: {
              code: "oauth_state_mismatch",
              error: "OAuth callback state does not match the session",
            },
          };
        }
        return {
          status: 200,
          body: {
            ok: true,
            profile: body.profile,
            kind: "oauth",
            configured: true,
            scopes: ["read", "write"],
            expires_at: "2027-12-31T13:00:00Z",
            reload_generation: 2,
          },
        };
      },
    });

    await panel.openInstalledTab();
    await panel.click("Configure instance");
    const dialog = panel.container.querySelector('[role="dialog"]')!;
    expect(dialog.textContent).toContain("Sign in with OAuth Authorization Code");
    expect(dialog.textContent).toContain("https://holon.example.com/oauth/callback");
    expect(dialog.textContent).not.toContain("Sign in with OAuth Device Code");

    // Start the PKCE session.
    await panel.click("Start Authorization Code sign-in", dialog);
    expect(dialog.textContent).toContain(
      "https://api.app.membase.com/oauth/authorize?response_type=code&state=st-1",
    );
    expect(dialog.textContent).toContain("2027-12-31T12:15:00Z");

    // First paste fails with recoverable state mismatch; session stays active for retry.
    const callbackSelector =
      'input[placeholder="https://holon.example.com/oauth/callback?code=...&state=..."]';
    await panel.fill(
      callbackSelector,
      "https://holon.example.com/oauth/callback?code=abc&state=wrong",
    );
    await panel.click("Complete authorization", dialog);
    expect(dialog.textContent).toContain("OAuth callback state does not match the session");
    expect(dialog.textContent).toContain("Complete authorization");

    // Correct callback URL succeeds and selects the created profile.
    await panel.fill(
      callbackSelector,
      "https://holon.example.com/oauth/callback?code=abc&state=st-1",
    );
    await panel.click("Complete authorization", dialog);
    expect(dialog.textContent).toContain(
      "Authorized and saved OAuth profile membase-mcp-oauth",
    );
    const select = dialog.querySelector("select") as HTMLSelectElement;
    expect(select.value).toBe("membase-mcp-oauth");

    // Start request never sends redirect_uri.
    const startReq = panel.requests.find((r) =>
      r.url.endsWith("/oauth/authorization-code/start"),
    );
    expect(startReq?.body).toEqual({
      profile: "membase-mcp-oauth",
      scopes: [],
    });

    // Register instance using the newly created profile.
    await panel.click("Register instance", dialog);
    expect(panel.requests.find((r) => r.method === "PUT")?.body).toMatchObject({
      credential_profile: "membase-mcp-oauth",
    });
  });

  it("shows explicit loopback callback_base_url guidance when Authorization Code is blocked on loopback", async () => {
    const panel = await mountPanel({
      packages: [
        packageDto({
          id: "membase-mcp",
          name: "Membase MCP",
          version: "0.1.1",
          protocol: "mcp",
          transport: "streamable_http",
          auth_type: "oauth",
          base_url: "https://api.app.membase.com/mcp-http",
        }),
      ],
      credentialStore: { profiles: [] },
      onOAuthDeviceCapabilities: () => ({ body: { supported: false } }),
      onOAuthAuthCodeCapabilities: () => ({
        body: {
          supported: false,
          provider_supported: true,
          callback_configured: false,
          callback_base_url_is_loopback: true,
          unavailable_code: "oauth_callback_base_url_loopback",
          unavailable_reason:
            "configured callback_base_url is loopback-only and cannot be used for non-same-host Web GUI OAuth callbacks",
        },
      }),
    });

    await panel.openInstalledTab();
    await panel.click("Configure instance");
    const dialog = panel.container.querySelector('[role="dialog"]')!;
    expect(dialog.textContent).toContain("Web GUI OAuth Authorization Code sign-in is unavailable");
    expect(dialog.textContent).toContain("HOLON_CALLBACK_BASE_URL");
    expect(dialog.textContent).toContain("loopback");
    expect(dialog.textContent).not.toContain("Start Authorization Code sign-in");
  });

  it("handles expired and denied OAuth Authorization Code completions cleanly without creating a profile", async () => {
    let completeCall = 0;
    const panel = await mountPanel({
      packages: [
        packageDto({
          id: "membase-mcp",
          name: "Membase MCP",
          version: "0.1.1",
          protocol: "mcp",
          transport: "streamable_http",
          auth_type: "oauth",
          base_url: "https://api.app.membase.com/mcp-http",
        }),
      ],
      credentialStore: { profiles: [] },
      onOAuthDeviceCapabilities: () => ({ body: { supported: false } }),
      onOAuthAuthCodeCapabilities: () => ({
        body: {
          supported: true,
          provider_supported: true,
          callback_configured: true,
          callback_base_url_is_loopback: false,
          redirect_uri: "https://holon.example.com/oauth/callback",
        },
      }),
      onOAuthAuthCodeStart: (_url, body) => ({
        body: {
          ok: true,
          session_id: "0123456789abcdef0123456789abcdef",
          profile: body.profile,
          authorization_url:
            "https://api.app.membase.com/oauth/authorize?response_type=code&state=st-2",
          redirect_uri: "https://holon.example.com/oauth/callback",
          scopes: ["read"],
          expires_at: "2027-12-31T12:15:00Z",
        },
      }),
      onOAuthAuthCodeComplete: () => {
        completeCall += 1;
        if (completeCall === 1) {
          return {
            status: 410,
            body: {
              code: "oauth_session_expired",
              error: "OAuth session expired; start a new login",
            },
          };
        }
        return {
          status: 400,
          body: {
            code: "oauth_authorization_denied",
            error: "OAuth authorization was denied",
          },
        };
      },
    });

    await panel.openInstalledTab();
    await panel.click("Configure instance");
    const dialog = panel.container.querySelector('[role="dialog"]')!;
    const callbackSelector =
      'input[placeholder="https://holon.example.com/oauth/callback?code=...&state=..."]';

    await panel.click("Start Authorization Code sign-in", dialog);
    await panel.fill(callbackSelector, "https://holon.example.com/oauth/callback?code=c&state=st-2");
    await panel.click("Complete authorization", dialog);
    expect(dialog.textContent).toContain("OAuth session expired; start a new login");
    expect(dialog.textContent).toContain("Start a new authorization session");

    await panel.click("Start a new authorization session", dialog);
    await panel.fill(
      callbackSelector,
      "https://holon.example.com/oauth/callback?error=access_denied&state=st-2",
    );
    await panel.click("Complete authorization", dialog);
    expect(dialog.textContent).toContain("OAuth authorization was denied");
    expect(dialog.textContent).toContain("Start a new authorization session");
    const select = dialog.querySelector("select") as HTMLSelectElement;
    expect(select.value).toBe("");
  });

  it("completes OAuth Device Code login, binds the new profile, and registers the instance", async () => {
    let jobPollCount = 0;
    const panel = await mountPanel({
      packages: [
        packageDto({
          id: "weibo-mcp",
          name: "Weibo MCP",
          protocol: "mcp",
          transport: "streamable_http",
          auth_type: "oauth",
          base_url: "https://mcp.weibo.example/mcp",
        }),
      ],
      credentialStore: {
        profiles: [{ profile: "existing-oauth", kind: "oauth", configured: true, hasOauth: true }],
      },
      onOAuthDeviceCapabilities: () => ({
        body: { supported: true, issuer: "https://auth.weibo.example" },
      }),
      onOAuthDeviceStart: (_url, body) => ({
        body: {
          ok: true,
          login_id: "job_weibo_1",
          profile: body.profile,
          verification_uri: "https://auth.weibo.example/verify",
          verification_uri_complete: "https://auth.weibo.example/verify?code=WB-9988",
          user_code: "WB-9988",
          interval: 0.1,
          expires_at: "2027-12-28T12:00:00Z",
          job: {
            id: "job_weibo_1",
            kind: "connector_package.oauth.device_login",
            status: "running",
            phase: "waiting_for_user",
          },
        },
      }),
      onGetJob: () => {
        jobPollCount += 1;
        if (jobPollCount === 1) {
          return {
            body: {
              ok: true,
              job: {
                id: "job_weibo_1",
                status: "running",
                phase: "waiting_for_user",
              },
            },
          };
        }
        return {
          body: {
            ok: true,
            job: {
              id: "job_weibo_1",
              status: "completed",
              phase: "completed",
              result: { profile: "weibo-mcp-oauth", kind: "oauth", configured: true },
            },
          },
        };
      },
    });

    await panel.openInstalledTab();
    await panel.click("Configure instance");
    const dialog = panel.container.querySelector('[role="dialog"]')!;
    // Existing profile option stays available alongside Device Code login.
    expect(dialog.textContent).toContain("existing-oauth");
    expect(dialog.textContent).toContain("Sign in with OAuth Device Code");

    await panel.click("Sign in with Device Code", dialog);
    expect(dialog.textContent).toContain("https://auth.weibo.example/verify");
    expect(dialog.textContent).toContain("WB-9988");
    expect(dialog.textContent).toContain("Waiting for authorization");

    for (let tick = 0; tick < 10 && !dialog.textContent?.includes("Authorized and saved OAuth profile"); tick += 1) {
      await act(async () => {
        await new Promise((resolve) => setTimeout(resolve, 120));
      });
    }
    expect(dialog.textContent).toContain("Authorized and saved OAuth profile weibo-mcp-oauth");

    const select = dialog.querySelector("select") as HTMLSelectElement;
    expect(select.value).toBe("weibo-mcp-oauth");

    await panel.click("Register instance", dialog);
    expect(panel.requests.find((r) => r.method === "PUT")?.body).toMatchObject({
      transport: "package",
      id: "weibo-mcp",
      credential_profile: "weibo-mcp-oauth",
    });
  });

  it("auto-applies scoped Weibo-like defaults without manual OAuth inputs or client_id/endpoint fields", async () => {
    const startBodies: Record<string, unknown>[] = [];
    const panel = await mountPanel({
      packages: [
        packageDto({
          id: "weibo",
          name: "Weibo",
          protocol: "mcp",
          transport: "streamable_http",
          auth_type: "oauth",
          base_url: "https://cli.weibo.example/mcp",
        }),
      ],
      credentialStore: { profiles: [] },
      onOAuthDeviceCapabilities: () => ({
        body: {
          supported: true,
          issuer: "https://cli.weibo.example",
          scopes_supported: ["mcp"],
          default_scopes: ["mcp"],
          default_registration_redirect_uri: "http://127.0.0.1:8765/callback",
        },
      }),
      onOAuthDeviceStart: (_url, body) => {
        startBodies.push(body);
        return {
          body: {
            ok: true,
            login_id: "job_weibo_auto",
            profile: body.profile,
            verification_uri: "https://open.weibo.example/verify",
            user_code: "WB-AUTO",
            interval: 0.1,
            expires_at: "2027-12-28T12:00:00Z",
            job: {
              id: "job_weibo_auto",
              kind: "connector_package.oauth.device_login",
              status: "running",
              phase: "waiting_for_user",
            },
          },
        };
      },
      onGetJob: () => ({
        body: {
          ok: true,
          job: {
            id: "job_weibo_auto",
            status: "completed",
            phase: "completed",
            result: { profile: "weibo-oauth", kind: "oauth", configured: true },
          },
        },
      }),
    });

    await panel.openInstalledTab();
    await panel.click("Configure instance");
    const dialog = panel.container.querySelector('[role="dialog"]')!;
    // GUI never adds client_id, client_secret, or arbitrary device endpoint inputs.
    expect(dialog.textContent?.toLowerCase()).not.toContain("client_id");
    expect(dialog.textContent?.toLowerCase()).not.toContain("client secret");
    expect(dialog.textContent?.toLowerCase()).not.toContain("device authorization endpoint");

    // Click login directly without opening Advanced or filling OAuth inputs.
    await panel.click("Sign in with Device Code", dialog);
    expect(startBodies).toEqual([
      {
        profile: "weibo-oauth",
        scopes: ["mcp"],
        registration_redirect_uri: "http://127.0.0.1:8765/callback",
      },
    ]);

    for (let tick = 0; tick < 10 && !dialog.textContent?.includes("Authorized and saved OAuth profile"); tick += 1) {
      await act(async () => {
        await new Promise((resolve) => setTimeout(resolve, 120));
      });
    }
    expect(dialog.textContent).toContain("Authorized and saved OAuth profile weibo-oauth");
  });

  it("keeps scopes and registration redirect URI empty for packages without scoped defaults", async () => {
    const startBodies: Record<string, unknown>[] = [];
    const panel = await mountPanel({
      packages: [
        packageDto({
          id: "generic-oauth",
          name: "Generic OAuth MCP",
          protocol: "mcp",
          transport: "streamable_http",
          auth_type: "oauth",
          base_url: "https://mcp.generic.example/mcp",
        }),
      ],
      credentialStore: { profiles: [] },
      onOAuthDeviceCapabilities: () => ({
        body: {
          supported: true,
          issuer: "https://auth.generic.example",
          scopes_supported: ["mcp", "admin"],
        },
      }),
      onOAuthDeviceStart: (_url, body) => {
        startBodies.push(body);
        return {
          body: {
            ok: true,
            login_id: "job_generic_1",
            profile: body.profile,
            verification_uri: "https://auth.generic.example/verify",
            user_code: "GEN-1",
            interval: 0.1,
            expires_at: "2027-12-28T12:00:00Z",
            job: {
              id: "job_generic_1",
              kind: "connector_package.oauth.device_login",
              status: "running",
              phase: "waiting_for_user",
            },
          },
        };
      },
      onGetJob: () => ({
        body: {
          ok: true,
          job: {
            id: "job_generic_1",
            status: "completed",
            phase: "completed",
            result: { profile: "generic-oauth-oauth", kind: "oauth", configured: true },
          },
        },
      }),
    });

    await panel.openInstalledTab();
    await panel.click("Configure instance");
    const dialog = panel.container.querySelector('[role="dialog"]')!;
    await panel.click("Sign in with Device Code", dialog);
    expect(startBodies).toEqual([
      {
        profile: "generic-oauth-oauth",
        scopes: [],
        registration_redirect_uri: null,
      },
    ]);
  });

  it("allows retrying after cancel, denial, and expiration without leaving invalid profile bindings", async () => {
    let attempt = 0;
    const panel = await mountPanel({
      packages: [
        packageDto({
          id: "weibo-mcp",
          name: "Weibo MCP",
          protocol: "mcp",
          transport: "streamable_http",
          auth_type: "oauth",
          base_url: "https://mcp.weibo.example/mcp",
        }),
      ],
      credentialStore: { profiles: [] },
      onOAuthDeviceCapabilities: () => ({ body: { supported: true } }),
      onOAuthDeviceStart: (_url, body) => {
        attempt += 1;
        return {
          body: {
            ok: true,
            login_id: `job_attempt_${attempt}`,
            profile: body.profile,
            verification_uri: "https://auth.weibo.example/verify",
            user_code: `CODE-${attempt}`,
            interval: 0.1,
            expires_at: "2027-12-28T12:00:00Z",
            job: {
              id: `job_attempt_${attempt}`,
              status: "running",
              phase: "waiting_for_user",
            },
          },
        };
      },
      onOAuthDeviceCancel: (jobId) => ({
        body: {
          ok: true,
          cancelled: true,
          job: {
            id: jobId,
            status: "failed",
            phase: "cancelled",
            error: "OAuth device authorization was cancelled.",
          },
        },
      }),
      onGetJob: (jobId) => {
        if (jobId === "job_attempt_1") {
          return { body: { ok: true, job: { id: jobId, status: "running", phase: "waiting_for_user" } } };
        }
        if (jobId === "job_attempt_2") {
          return {
            body: {
              ok: true,
              job: {
                id: jobId,
                status: "failed",
                phase: "denied",
                error: "OAuth device authorization was denied.",
              },
            },
          };
        }
        if (jobId === "job_attempt_3") {
          return {
            body: {
              ok: true,
              job: {
                id: jobId,
                status: "failed",
                phase: "expired",
                error: "OAuth device code expired. Start a new login to retry.",
              },
            },
          };
        }
        return {
          body: {
            ok: true,
            job: {
              id: jobId,
              status: "completed",
              phase: "completed",
              result: { profile: "weibo-mcp-oauth", kind: "oauth", configured: true },
            },
          },
        };
      },
    });

    await panel.openInstalledTab();
    await panel.click("Configure instance");
    const dialog = panel.container.querySelector('[role="dialog"]')!;
    const select = dialog.querySelector("select") as HTMLSelectElement;

    // 1. Cancel leaves no selected/bound profile.
    await panel.click("Sign in with Device Code", dialog);
    expect(dialog.textContent).toContain("CODE-1");
    await panel.click("Cancel authorization", dialog);
    expect(
      panel.requests.some(
        (r) =>
          r.method === "POST" &&
          r.url === `${control}/connector-packages/oauth/device/job_attempt_1/cancel`,
      ),
    ).toBe(true);
    expect(dialog.textContent).toContain("OAuth Device Code authorization was cancelled");
    expect(select.value).toBe("");
    await panel.click("Register instance", dialog);
    expect(panel.requests.some((r) => r.method === "PUT")).toBe(false);

    // 2. Denied leaves no selected/bound profile.
    await panel.click("Retry Device Code sign-in", dialog);
    for (let tick = 0; tick < 10 && !dialog.textContent?.includes("OAuth device authorization was denied."); tick += 1) {
      await act(async () => {
        await new Promise((resolve) => setTimeout(resolve, 120));
      });
    }
    expect(dialog.textContent).toContain("OAuth device authorization was denied.");
    expect(select.value).toBe("");

    // 3. Expired leaves no selected/bound profile.
    await panel.click("Retry Device Code sign-in", dialog);
    for (let tick = 0; tick < 10 && !dialog.textContent?.includes("OAuth device code expired"); tick += 1) {
      await act(async () => {
        await new Promise((resolve) => setTimeout(resolve, 120));
      });
    }
    expect(dialog.textContent).toContain("OAuth device code expired");
    expect(select.value).toBe("");

    // 4. Final retry succeeds and binds the profile cleanly.
    await panel.click("Retry Device Code sign-in", dialog);
    for (let tick = 0; tick < 10 && !dialog.textContent?.includes("Authorized and saved OAuth profile"); tick += 1) {
      await act(async () => {
        await new Promise((resolve) => setTimeout(resolve, 120));
      });
    }
    expect(dialog.textContent).toContain("Authorized and saved OAuth profile weibo-mcp-oauth");
    expect(select.value).toBe("weibo-mcp-oauth");
    await panel.click("Register instance", dialog);
    expect(panel.requests.find((r) => r.method === "PUT")?.body).toMatchObject({
      credential_profile: "weibo-mcp-oauth",
    });
  });

  it("keeps tracking and completes when cancel returns cancelled=false while host is persisting", async () => {
    let cancelReturned = false;
    const panel = await mountPanel({
      packages: [
        packageDto({
          id: "weibo-mcp",
          name: "Weibo MCP",
          protocol: "mcp",
          transport: "streamable_http",
          auth_type: "oauth",
          base_url: "https://mcp.weibo.example/mcp",
        }),
      ],
      credentialStore: { profiles: [] },
      onOAuthDeviceCapabilities: () => ({ body: { supported: true } }),
      onOAuthDeviceStart: (_url, body) => ({
        body: {
          ok: true,
          login_id: "job_persisting_1",
          profile: body.profile,
          verification_uri: "https://auth.weibo.example/verify",
          user_code: "PERSIST-1",
          interval: 0.1,
          expires_at: "2027-12-28T12:00:00Z",
          job: {
            id: "job_persisting_1",
            kind: "connector_package.oauth.device_login",
            status: "running",
            phase: "waiting_for_user",
          },
        },
      }),
      onOAuthDeviceCancel: (jobId) => {
        cancelReturned = true;
        return {
          body: {
            ok: true,
            cancelled: false,
            job: {
              id: jobId,
              status: "running",
              phase: "persisting_credentials",
            },
          },
        };
      },
      onGetJob: (jobId) => ({
        body: {
          ok: true,
          job: cancelReturned
            ? {
                id: jobId,
                status: "completed",
                phase: "completed",
                result: { profile: "weibo-mcp-oauth", kind: "oauth", configured: true },
              }
            : {
                id: jobId,
                status: "running",
                phase: "waiting_for_user",
              },
        },
      }),
    });

    await panel.openInstalledTab();
    await panel.click("Configure instance");
    const dialog = panel.container.querySelector('[role="dialog"]')!;
    const select = dialog.querySelector("select") as HTMLSelectElement;

    await panel.click("Sign in with Device Code", dialog);
    expect(dialog.textContent).toContain("PERSIST-1");

    await panel.click("Cancel authorization", dialog);
    // Must not claim cancelled when the server refused cancellation (already persisting).
    expect(dialog.textContent).not.toContain("OAuth Device Code authorization was cancelled");
    expect(dialog.textContent).toContain("Cancellation was not confirmed");
    expect(dialog.textContent).toContain("Waiting for authorization");

    for (
      let tick = 0;
      tick < 10 && !dialog.textContent?.includes("Authorized and saved OAuth profile");
      tick += 1
    ) {
      await act(async () => {
        await new Promise((resolve) => setTimeout(resolve, 120));
      });
    }
    expect(dialog.textContent).toContain("Authorized and saved OAuth profile weibo-mcp-oauth");
    expect(panel.onRefreshCredentialStore).toHaveBeenCalledTimes(1);
    expect(select.value).toBe("weibo-mcp-oauth");
  });

  it("keeps tracking and warns when cancel request fails while job is still running", async () => {
    let pollCallsAfterFailedCancel = 0;
    let cancelFailed = false;
    const panel = await mountPanel({
      packages: [
        packageDto({
          id: "weibo-mcp",
          name: "Weibo MCP",
          protocol: "mcp",
          transport: "streamable_http",
          auth_type: "oauth",
          base_url: "https://mcp.weibo.example/mcp",
        }),
      ],
      credentialStore: { profiles: [] },
      onOAuthDeviceCapabilities: () => ({ body: { supported: true } }),
      onOAuthDeviceStart: (_url, body) => ({
        body: {
          ok: true,
          login_id: "job_cancel_err_1",
          profile: body.profile,
          verification_uri: "https://auth.weibo.example/verify",
          user_code: "NETERR-1",
          interval: 0.1,
          expires_at: "2027-12-28T12:00:00Z",
          job: {
            id: "job_cancel_err_1",
            kind: "connector_package.oauth.device_login",
            status: "running",
            phase: "waiting_for_user",
          },
        },
      }),
      onOAuthDeviceCancel: () => {
        cancelFailed = true;
        return {
          status: 503,
          body: { ok: false, error: "host temporarily unreachable" },
        };
      },
      onGetJob: (jobId) => {
        if (cancelFailed) {
          pollCallsAfterFailedCancel += 1;
          if (pollCallsAfterFailedCancel >= 2) {
            return {
              body: {
                ok: true,
                job: {
                  id: jobId,
                  status: "completed",
                  phase: "completed",
                  result: { profile: "weibo-mcp-oauth", kind: "oauth", configured: true },
                },
              },
            };
          }
        }
        return {
          body: {
            ok: true,
            job: { id: jobId, status: "running", phase: "waiting_for_user" },
          },
        };
      },
    });

    await panel.openInstalledTab();
    await panel.click("Configure instance");
    const dialog = panel.container.querySelector('[role="dialog"]')!;
    const select = dialog.querySelector("select") as HTMLSelectElement;

    await panel.click("Sign in with Device Code", dialog);
    await panel.click("Cancel authorization", dialog);

    // Must NOT report cancelled on cancel request failure; stays in waiting with warning.
    expect(dialog.textContent).not.toContain("OAuth Device Code authorization was cancelled");
    expect(dialog.textContent).toContain("Could not confirm cancellation with the host");
    expect(dialog.textContent).toContain("Waiting for authorization");

    for (
      let tick = 0;
      tick < 10 && !dialog.textContent?.includes("Authorized and saved OAuth profile");
      tick += 1
    ) {
      await act(async () => {
        await new Promise((resolve) => setTimeout(resolve, 120));
      });
    }
    expect(dialog.textContent).toContain("Authorized and saved OAuth profile weibo-mcp-oauth");
    expect(panel.onRefreshCredentialStore).toHaveBeenCalledTimes(1);
    expect(select.value).toBe("weibo-mcp-oauth");
  });

  it("defers expiration to server job status even after browser clock passes expiresAt", async () => {
    let jobCalls = 0;
    const panel = await mountPanel({
      packages: [
        packageDto({
          id: "weibo-mcp",
          name: "Weibo MCP",
          protocol: "mcp",
          transport: "streamable_http",
          auth_type: "oauth",
          base_url: "https://mcp.weibo.example/mcp",
        }),
      ],
      credentialStore: { profiles: [] },
      onOAuthDeviceCapabilities: () => ({ body: { supported: true } }),
      onOAuthDeviceStart: (_url, body) => ({
        body: {
          ok: true,
          login_id: "job_clock_1",
          profile: body.profile,
          verification_uri: "https://auth.weibo.example/verify",
          user_code: "CLOCK-1",
          interval: 5,
          expires_at: "2026-12-28T12:00:10Z",
          job: {
            id: "job_clock_1",
            kind: "connector_package.oauth.device_login",
            status: "running",
            phase: "waiting_for_user",
          },
        },
      }),
      onGetJob: (jobId) => {
        jobCalls += 1;
        if (jobCalls === 1) {
          // Transient poll failure even after browser clock passed expiresAt must keep recovery path.
          return { status: 503, body: { ok: false, error: "temporary outage" } };
        }
        return {
          body: {
            ok: true,
            job: {
              id: jobId,
              status: "completed",
              phase: "completed",
              result: { profile: "weibo-mcp-oauth", kind: "oauth", configured: true },
            },
          },
        };
      },
    });

    await panel.openInstalledTab();
    await panel.click("Configure instance");
    const dialog = panel.container.querySelector('[role="dialog"]')!;
    const select = dialog.querySelector("select") as HTMLSelectElement;

    vi.useFakeTimers();
    onTestFinished(() => {
      vi.useRealTimers();
    });
    vi.setSystemTime(new Date("2026-12-28T12:00:00Z"));

    const clickWithFakeTimers = async (text: string, scope: ParentNode = panel.container) => {
      const buttons = Array.from(scope.querySelectorAll("button")).filter(
        (button) => button.textContent?.trim() === text,
      );
      expect(buttons, text).toHaveLength(1);
      await act(async () => {
        buttons[0].click();
        await vi.advanceTimersByTimeAsync(0);
      });
    };

    await clickWithFakeTimers("Sign in with Device Code", dialog);
    expect(dialog.textContent).toContain("CLOCK-1");

    // Advance browser clock well past expires_at (simulating background tab throttling).
    vi.setSystemTime(new Date("2026-12-28T12:05:00Z"));
    await act(async () => {
      await vi.advanceTimersByTimeAsync(5_000);
    });
    // Transient getJob error past expiresAt must NOT claim expired; preserves recovery.
    expect(jobCalls).toBe(1);
    expect(dialog.textContent).not.toContain("expired");
    expect(dialog.textContent).toContain("Could not reach the host to check authorization status");
    expect(dialog.textContent).toContain("Check status now");

    // Next poll (or manual Check status now) receives authoritative server completed state.
    await clickWithFakeTimers("Check status now", dialog);
    expect(jobCalls).toBe(2);
    expect(dialog.textContent).toContain("Authorized and saved OAuth profile weibo-mcp-oauth");
    expect(panel.onRefreshCredentialStore).toHaveBeenCalledTimes(1);
    expect(select.value).toBe("weibo-mcp-oauth");
  });

  it("requires a bearer credential profile in a separate step before registration", async () => {
    const panel = await mountPanel({
      packages: [packageDto()],
      credentialStore: {
        profiles: [{ profile: "other-oauth", kind: "oauth", configured: true }],
      },
    });

    await panel.openInstalledTab();
    await panel.click("Configure instance");
    const dialog = panel.container.querySelector('[role="dialog"]')!;
    expect(dialog.textContent).toContain("Bearer packages require a bearer_token profile");

    await panel.click("Register instance", dialog);
    expect(dialog.textContent).toContain(
      "A bearer token credential profile is required for bearer packages.",
    );
    expect(panel.requests.some((request) => request.method === "PUT")).toBe(false);

    await panel.fill('input[type="password"]', "billing-secret-token");
    await panel.click("Save credential profile", dialog);
    expect(panel.onSetCredential).toHaveBeenCalledTimes(1);
    expect(panel.onSetCredential).toHaveBeenCalledWith(
      "billing-bearer",
      "bearer_token",
      "billing-secret-token",
    );
    expect(dialog.textContent).toContain("Credential profile billing-bearer saved and selected.");
    expect(panel.requests.some((request) => request.method === "PUT")).toBe(false);

    await panel.click("Register instance", dialog);
    const put = panel.requests.filter((request) => request.method === "PUT");
    expect(put).toHaveLength(1);
    expect(put[0].url).toBe(`${control}/connectors/billing`);
    expect(put[0].body).toEqual({
      transport: "package",
      source: "official",
      id: "billing",
      version: "1.0.0",
      enabled: true,
      credential_profile: "billing-bearer",
    });
    // The credential value itself never enters the instance definition.
    expect(JSON.stringify(put[0].body)).not.toContain("billing-secret-token");
    expect(panel.container.textContent).toContain(
      "Connector instance billing registered for billing v1.0.0. No agent is authorized yet.",
    );
  });

  it("does not report a credential profile as saved when saving fails", async () => {
    const panel = await mountPanel({
      packages: [packageDto()],
      credentialStore: { profiles: [] },
    });

    await panel.openInstalledTab();
    await panel.click("Configure instance");
    const dialog = panel.container.querySelector('[role="dialog"]')!;
    // The runtime store resolves with undefined when saving fails.
    panel.onSetCredential.mockResolvedValueOnce(
      undefined as unknown as CredentialMutationResult,
    );
    await panel.fill('input[type="password"]', "billing-secret-token");
    await panel.click("Save credential profile", dialog);
    expect(panel.onSetCredential).toHaveBeenCalledTimes(1);
    expect(dialog.textContent).toContain("Saving the credential profile failed");
    expect(dialog.textContent).not.toContain("saved and selected");

    // Registration stays blocked: the profile was never configured.
    await panel.click("Register instance", dialog);
    expect(dialog.textContent).toContain(
      "A bearer token credential profile is required for bearer packages.",
    );
    expect(panel.requests.some((request) => request.method === "PUT")).toBe(false);
  });

  it("clears the Manage bindings action when import or uninstall replaces the status message", async () => {
    const panel = await mountPanel({
      packages: [packageDto()],
      credentialStore: { profiles: [] },
    });

    function bindNowButtons(): HTMLButtonElement[] {
      return Array.from(panel.container.querySelectorAll("button")).filter(
        (button) => button.textContent?.trim() === "Manage bindings",
      );
    }

    // Register an instance: the status message offers to manage bindings.
    await panel.openInstalledTab();
    await panel.click("Configure instance");
    let dialog = panel.container.querySelector('[role="dialog"]')!;
    await panel.fill('input[type="password"]', "billing-secret-token");
    await panel.click("Save credential profile", dialog);
    await panel.click("Register instance", dialog);
    expect(panel.container.textContent).toContain(
      "Connector instance billing registered for billing v1.0.0.",
    );
    expect(bindNowButtons()).toHaveLength(1);

    // An import replaces the status message without keeping the stale
    // binding action of the just-registered instance.
    await panel.click("Import custom package");
    dialog = panel.container.querySelector('[role="dialog"]')!;
    async function setByLabel(label: string, value: string) {
      const element = Array.from(dialog.querySelectorAll("label")).find((item) =>
        item.textContent?.includes(label),
      );
      expect(element, label).toBeTruthy();
      const field = element!.querySelector<HTMLInputElement | HTMLTextAreaElement>(
        "input, textarea",
      )!;
      await act(async () => {
        const setter = Object.getOwnPropertyDescriptor(
          field instanceof HTMLTextAreaElement
            ? HTMLTextAreaElement.prototype
            : HTMLInputElement.prototype,
          "value",
        )!.set!;
        setter.call(field, value);
        field.dispatchEvent(new Event("input", { bubbles: true }));
      });
    }
    await setByLabel("Package id", "billing");
    await setByLabel("Version", "1.0.1");
    await setByLabel("Base URL", "https://billing-custom.example");
    await setByLabel("OpenAPI document", '{ "openapi": "3.0.0" }');
    await act(async () => {
      dialog.querySelector("form")!.dispatchEvent(
        new Event("submit", { bubbles: true, cancelable: true }),
      );
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
    await panel.flush();
    expect(panel.container.textContent).toContain("billing v1.0.1: installed");
    expect(bindNowButtons()).toHaveLength(0);
    // The import modal stays open to show the result; close it before the
    // uninstall step.
    await panel.click("Close", dialog);

    // The same applies to uninstall.
    await panel.clickInRow("v1.0.0", "Uninstall");
    dialog = panel.container.querySelector('[role="dialog"]')!;
    await panel.click("Uninstall", dialog);
    expect(panel.container.textContent).toContain("Uninstalled billing v1.0.0.");
    expect(bindNowButtons()).toHaveLength(0);
  });

  it("rejects configuring an unsupported auth type instead of treating it as none", async () => {
    const panel = await mountPanel({
      packages: [packageDto({ id: "social", auth_type: "apikey", name: "Social API" })],
    });

    await panel.openInstalledTab();
    // Read-only display of the installed package stays available.
    expect(panel.container.textContent).toContain("social");

    await panel.click("Configure instance");
    const dialog = panel.container.querySelector('[role="dialog"]')!;
    expect(dialog.textContent).toContain(
      "This GUI cannot configure auth type apikey during the transition",
    );
    expect(dialog.querySelector("select")).toBeNull();

    const register = Array.from(dialog.querySelectorAll("button")).find(
      (button) => button.textContent?.trim() === "Register instance",
    )!;
    expect(register.disabled).toBe(true);

    // A direct form submission (e.g. Enter key) never reaches the host.
    const form = dialog.querySelector("form")!;
    expect(dialog.querySelectorAll(".settings-error-banner")).toHaveLength(1);
    await act(async () => {
      form.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
    // The submit handler ran and surfaced the mapped rejection error.
    expect(dialog.querySelectorAll(".settings-error-banner")).toHaveLength(2);
    expect(panel.requests.some((request) => request.method === "PUT")).toBe(false);
  });

  it("suggests a non-conflicting instance id instead of taking over an existing connector", async () => {
    const panel = await mountPanel({
      packages: [packageDto()],
      existingConnectorIds: ["billing"],
    });

    await panel.openInstalledTab();
    await panel.click("Configure instance");
    const dialog = panel.container.querySelector('[role="dialog"]')!;
    const instanceInput = dialog.querySelector<HTMLInputElement>('input[placeholder="billing"]')!;
    expect(instanceInput.value).toBe("billing-2");
    await panel.select("billing-bearer", dialog);
    await panel.click("Register instance", dialog);

    const put = panel.requests.filter((request) => request.method === "PUT");
    expect(put.map((request) => request.url)).toEqual([`${control}/connectors/billing-2`]);
    expect(put[0].body).toMatchObject({
      transport: "package",
      source: "official",
      id: "billing",
      version: "1.0.0",
      credential_profile: "billing-bearer",
    });
  });

  it("blocks uninstall while an instance references the package and removes only after release", async () => {
    let blocked = true;
    const panel = await mountPanel({
      packages: [
        packageDto({ version: "1.0.0" }),
        packageDto({ version: "2.0.0", base_url: "https://billing-v2.example" }),
      ],
      onUninstall: (url) => {
        if (blocked && url.endsWith("/official/billing/1.0.0")) {
          return {
            status: 409,
            body: {
              error:
                "package official/billing/1.0.0 is referenced by connector instance(s) billing; remove or re-point them before uninstalling",
              code: "package_in_use",
            },
          };
        }
        return { body: { source: "official", id: "billing", version: "1.0.0", removed: true } };
      },
    });

    await panel.openInstalledTab();
    await panel.clickInRow("v1.0.0", "Uninstall");
    let dialog = panel.container.querySelector('[role="dialog"]')!;
    expect(dialog.textContent).toContain("Uninstall official/billing/1.0.0?");
    await panel.click("Uninstall", dialog);
    expect(panel.requests.filter((request) => request.method === "DELETE")).toHaveLength(1);
    expect(dialog.textContent).toContain("referenced by connector instance(s) billing");
    expect(panel.container.textContent).toContain("v1.0.0");
    expect(panel.refresh).not.toHaveBeenCalled();

    blocked = false;
    await panel.click("Uninstall", dialog);
    expect(panel.requests.filter((request) => request.method === "DELETE")).toHaveLength(2);
    expect(panel.container.querySelector('[role="dialog"]')).toBeNull();
    expect(panel.container.textContent).toContain("Uninstalled billing v1.0.0.");
    const installedCard = panel.container.querySelectorAll(".settings-card")[0];
    expect(installedCard.textContent).not.toContain("v1.0.0");
    expect(installedCard.textContent).toContain("v2.0.0");
  });

  it("reports a damaged local package copy and disables registration for it", async () => {
    const panel = await mountPanel({
      packages: [packageDto({ lock_error: "package lock is unreadable" })],
    });
    await panel.openInstalledTab();
    expect(panel.container.textContent).toContain(
      "Package copy is damaged: package lock is unreadable",
    );
    const configureButtons = Array.from(panel.container.querySelectorAll("button")).filter(
      (button) => button.textContent?.trim() === "Configure instance",
    );
    expect(configureButtons).toHaveLength(1);
    expect(configureButtons[0].disabled).toBe(true);
  });

  it("imports a same-name custom package without touching instances or the official catalog", async () => {
    const panel = await mountPanel({
      packages: [packageDto({ version: "1.0.0" })],
    });
    await panel.click("Import custom package");
    const dialog = panel.container.querySelector('[role="dialog"]')!;
    expect(dialog.textContent).toContain("Import custom package");

    async function setByLabel(label: string, value: string) {
      const element = Array.from(dialog.querySelectorAll("label")).find((item) =>
        item.textContent?.includes(label),
      );
      expect(element, label).toBeTruthy();
      const field = element!.querySelector<HTMLInputElement | HTMLTextAreaElement>(
        "input, textarea",
      )!;
      await act(async () => {
        const setter = Object.getOwnPropertyDescriptor(
          field instanceof HTMLTextAreaElement
            ? HTMLTextAreaElement.prototype
            : HTMLInputElement.prototype,
          "value",
        )!.set!;
        setter.call(field, value);
        field.dispatchEvent(new Event("input", { bubbles: true }));
      });
    }

    await setByLabel("Package id", "billing");
    await setByLabel("Version", "1.0.1");
    await setByLabel("Base URL", "https://billing-custom.example");
    await setByLabel("OpenAPI document", '{ "openapi": "3.0.0" }');
    await act(async () => {
      dialog.querySelector("form")!.dispatchEvent(
        new Event("submit", { bubbles: true, cancelable: true }),
      );
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
    await panel.flush();

    const importRequests = panel.requests.filter(
      (request) => request.url === `${control}/connector-packages/import`,
    );
    expect(importRequests).toHaveLength(1);
    expect(importRequests[0].method).toBe("POST");
    expect(importRequests[0].body).toEqual({
      id: "billing",
      version: "1.0.1",
      baseUrl: "https://billing-custom.example",
      authType: "none",
      document: '{ "openapi": "3.0.0" }',
      name: null,
      summary: null,
    });

    const installedCard = panel.container.querySelectorAll(".settings-card")[0];
    expect(installedCard.textContent).toContain("Custom");
    expect(installedCard.textContent).toContain("billing");
    expect(installedCard.textContent).toContain("v1.0.1");
    // The import never registers or refreshes instances, and the official
    // catalog row keeps its own install entry.
    expect(panel.refresh).not.toHaveBeenCalled();
    expect(panel.requests.filter((request) => request.method === "PUT")).toHaveLength(0);
  });

  it("lists MCP stdio catalog entries with command/args, env mappings, warning, and rejects GUI configuration", async () => {
    const panel = await mountPanel({
      catalog: {
        origin: "https://holon.run",
        connectors: [
          {
            id: "filesystem-tools",
            name: "Filesystem Tools",
            summary: "MCP stdio filesystem tools",
            latest_version: "1.0.0",
            versions: [
              {
                version: "1.0.0",
                protocol: "mcp",
                base_url: "",
                auth_type: "",
                capabilities: ["mcp", "mcp-stdio"],
                operations: [],
                transport: "stdio",
                command: "npx",
                args: ["-y", "@acme/mcp-filesystem@1.2.0", "--mode", "read only"],
                config: [
                  {
                    name: "root",
                    type: "string",
                    env: "MCP_FS_ROOT",
                    required: true,
                  },
                ],
                credentials: [
                  {
                    name: "api_key",
                    sensitive: true,
                    env: "MCP_FS_API_KEY",
                    required: false,
                  },
                ],
                permissions: ["tools", "resources"],
              },
            ],
          },
        ],
      },
      packages: [
        packageDto({
          source: "official",
          id: "filesystem-tools",
          protocol: "mcp",
          base_url: "",
          auth_type: "",
          capabilities: ["mcp", "mcp-stdio"],
          mcp: {
            transport: "stdio",
            command: "npx",
            args: ["-y", "@acme/mcp-filesystem@1.2.0", "--mode", "read only"],
            config: [
              {
                name: "root",
                type: "string",
                env: "MCP_FS_ROOT",
                required: true,
              },
            ],
            credentials: [
              {
                name: "api_key",
                sensitive: true,
                env: "MCP_FS_API_KEY",
                required: false,
              },
            ],
            permissions: ["tools", "resources"],
          },
        }),
      ],
    });

    const catalogCard = panel.container.querySelectorAll(".settings-card")[0];
    expect(catalogCard.textContent).toContain("mcp");
    expect(catalogCard.textContent).toContain("stdio");
    expect(catalogCard.textContent).toContain("npx");
    expect(catalogCard.textContent).toContain("@acme/mcp-filesystem@1.2.0");
    expect(catalogCard.textContent).toContain("read only");
    expect(catalogCard.textContent).toContain("MCP_FS_ROOT");
    expect(catalogCard.textContent).toContain("MCP_FS_API_KEY");
    expect(catalogCard.textContent).toContain("tools, resources");
    expect(catalogCard.textContent).toContain("without a shell");
    // Each arg is rendered verbatim in its own code element, not joined into a shell string.
    const catalogCodes = Array.from(catalogCard.querySelectorAll("code")).map(
      (node) => node.textContent,
    );
    expect(catalogCodes).toContain("npx");
    expect(catalogCodes).toContain("-y");
    expect(catalogCodes).toContain("@acme/mcp-filesystem@1.2.0");
    expect(catalogCodes).toContain("--mode");
    expect(catalogCodes).toContain("read only");

    await panel.openInstalledTab();
    const installedCard = panel.container.querySelectorAll(".settings-card")[0];
    expect(installedCard.textContent).toContain("MCP");
    expect(installedCard.textContent).toContain("@acme/mcp-filesystem@1.2.0");

    await panel.clickInRow("filesystem-tools", "Configure instance");
    const dialog = panel.container.querySelector('[role="dialog"]')!;
    expect(dialog.textContent).toContain("@acme/mcp-filesystem@1.2.0");
    expect(dialog.textContent).toContain("MCP_FS_ROOT");
    expect(dialog.textContent).toContain("MCP_FS_API_KEY");
    expect(dialog.textContent).toContain("without a shell");
    expect(dialog.textContent).toContain("launch approval off");

    const rootInput = dialog.querySelector<HTMLInputElement>('input[aria-label="root"]')!;
    expect(rootInput).toBeTruthy();
    await act(async () => {
      const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")?.set;
      setter?.call(rootInput, "/srv/docs");
      rootInput.dispatchEvent(new Event("input", { bubbles: true }));
      rootInput.dispatchEvent(new Event("change", { bubbles: true }));
    });

    const profileSelect = dialog.querySelector<HTMLSelectElement>("select")!;
    await act(async () => {
      profileSelect.value = "billing-bearer";
      profileSelect.dispatchEvent(new Event("change", { bubbles: true }));
    });

    const submitButton = Array.from(dialog.querySelectorAll("button")).find(
      (button) => button.textContent?.trim() === "Register instance",
    )!;
    expect(submitButton.disabled).toBe(false);
    await act(async () => {
      submitButton.click();
      await new Promise((resolve) => setTimeout(resolve, 0));
    });

    const putRequests = panel.requests.filter((request) => request.method === "PUT");
    expect(putRequests).toHaveLength(1);
    expect(putRequests[0].url).toContain("/connectors/filesystem-tools");
    expect(putRequests[0].body).toMatchObject({
      transport: "package",
      source: "official",
      id: "filesystem-tools",
      version: "1.0.0",
      protocol: "mcp",
      config: { root: "/srv/docs" },
      credential_profile: "billing-bearer",
      allow_launch: false,
      enabled: true,
    });
  });

  it("filters catalog entries by search query, protocol, and install status and bridges back to Connectors", async () => {
    const onOpenConnectors = vi.fn();
    const onInstalledCountChange = vi.fn();
    const panel = await mountPanel({
      catalog: {
        origin: "https://holon.run",
        connectors: [
          ...catalogResponse.connectors,
          {
            id: "filesystem-tools",
            name: "Filesystem Tools",
            summary: "Local MCP stdio server",
            latest_version: "1.0.0",
            versions: [
              {
                version: "1.0.0",
                protocol: "mcp",
                base_url: "",
                auth_type: "",
                capabilities: ["mcp", "mcp-stdio"],
                operations: [],
                transport: "stdio",
                command: "npx",
                args: ["-y", "@acme/mcp-filesystem@1.0.0"],
                permissions: ["tools"],
              },
            ],
          },
        ],
      },
      packages: [packageDto({ id: "billing", version: "1.0.0" })],
      existingConnectorIds: ["billing"],
      onOpenConnectors,
      onInstalledCountChange,
    });

    expect(onInstalledCountChange).toHaveBeenCalledWith(1);

    const catalogCard = panel.container.querySelectorAll(".settings-card")[0];
    expect(catalogCard.textContent).toContain("Billing API");
    expect(catalogCard.textContent).toContain("Public Feed");
    expect(catalogCard.textContent).toContain("Filesystem Tools");

    // Filter by protocol = mcp
    await panel.select("mcp", catalogCard);
    expect(catalogCard.textContent).toContain("Filesystem Tools");
    expect(catalogCard.textContent).not.toContain("Billing API");
    expect(catalogCard.textContent).not.toContain("Public Feed");

    // Reset to all protocols and filter by installed status
    await panel.select("all", catalogCard);
    await panel.select("installed", catalogCard);
    expect(catalogCard.textContent).toContain("Billing API");
    expect(catalogCard.textContent).not.toContain("Public Feed");
    expect(catalogCard.textContent).not.toContain("Filesystem Tools");

    // Search for an unmatched term and verify Clear filters restores all entries
    await panel.fill('input[type="search"]', "nonexistent-connector");
    expect(catalogCard.textContent).toContain("No catalog connectors match the current filter.");
    await panel.click("Clear filters", catalogCard);
    expect(catalogCard.textContent).toContain("Billing API");
    expect(catalogCard.textContent).toContain("Public Feed");
    expect(catalogCard.textContent).toContain("Filesystem Tools");

    // Quick jump back to configured connectors
    const connectorsButton = Array.from(panel.container.querySelectorAll("button")).find((button) =>
      button.textContent?.includes("Configured connectors"),
    )!;
    expect(connectorsButton).toBeTruthy();
    await act(async () => {
      connectorsButton.click();
    });
    expect(onOpenConnectors).toHaveBeenCalledTimes(1);
  });

  it("serves cached official catalog immediately on remount and forces network fetch only on explicit refresh", async () => {
    const first = await mountPanel();
    expect(
      first.requests.filter((request) => request.url === `${control}/connector-packages/catalog`),
    ).toHaveLength(1);

    // Remounting with the same host reuses the fresh catalog cache with zero extra catalog GET.
    const second = await mountPanel();
    expect(second.container.textContent).toContain("Billing API");
    expect(
      second.requests.filter((request) => request.url === `${control}/connector-packages/catalog`),
    ).toHaveLength(0);

    // Explicit Refresh catalog bypasses the cache and re-fetches from the host.
    await second.click("Refresh catalog");
    expect(
      second.requests.filter((request) => request.url === `${control}/connector-packages/catalog`),
    ).toHaveLength(1);
  });

  it("opens Configure directly on Add instance and surfaces an in-card Upgrade action for outdated instances", async () => {
    const panel = await mountPanel({
      packages: [packageDto({ id: "billing", version: "1.0.0" })],
      existingConnectorIds: ["billing"],
      packageInstances: [
        { connectorId: "billing", source: "official", id: "billing", version: "1.0.0" },
      ],
      onGetConnector: (connectorId) => ({
        instance: {
          connector_id: connectorId,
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
        bindings: [],
        catalog: null,
      }),
    });

    // Public Feed is not cached yet: clicking Add instance installs it and opens Configure directly.
    await panel.clickInRow("Public Feed", "Add instance");
    let dialog = panel.container.querySelector('[role="dialog"]')!;
    expect(dialog).toBeTruthy();
    expect(dialog.textContent).toContain("Configure connector instance");
    expect(dialog.textContent).toContain("public-feed");
    await panel.click("Cancel", dialog);
    expect(panel.container.querySelector('[role="dialog"]')).toBeNull();

    // Billing API shows an in-card Upgrade prompt for the outdated billing@1.0.0 instance.
    const billingCard = Array.from(panel.container.querySelectorAll(".settings-provider-row")).find(
      (row) => row.textContent?.includes("Billing API"),
    )!;
    expect(billingCard.textContent).toContain("1 in use");
    expect(billingCard.textContent).toContain("billing (v1.0.0 → v2.0.0)");
    await panel.click("Upgrade", billingCard);
    dialog = panel.container.querySelector('[role="dialog"]')!;
    expect(dialog).toBeTruthy();
    expect(dialog.textContent).toContain("Manage package version");
    expect(dialog.textContent).toContain("Current v1.0.0");
  });

  it("displays, filters, and configures Remote MCP, GraphQL, and JSON-RPC catalog packages", async () => {
    const multiCatalog = {
      origin: "https://holon.run",
      connectors: [
        {
          id: "demo-remote-mcp",
          name: "Demo Remote MCP",
          summary: "Hosted Streamable HTTP MCP",
          protocol: "mcp",
          latest_version: "1.0.0",
          versions: [
            {
              version: "1.0.0",
              protocol: "mcp",
              transport: "streamable_http",
              base_url: "https://mcp.example.com/v1/mcp",
              auth_type: "bearer",
              capabilities: ["mcp", "mcp-streamable-http"],
              operations: [],
              permissions: ["tools"],
            },
          ],
        },
        {
          id: "demo-graphql",
          name: "Demo GraphQL",
          summary: "Hosted GraphQL API",
          protocol: "graphql",
          latest_version: "1.0.0",
          versions: [
            {
              version: "1.0.0",
              protocol: "graphql",
              base_url: "https://api.example.com/graphql",
              auth_type: "bearer",
              capabilities: ["http", "graphql"],
              operations: [],
            },
          ],
        },
        {
          id: "demo-jsonrpc",
          name: "Demo JSON-RPC",
          summary: "Pinned OpenRPC service",
          protocol: "jsonrpc",
          latest_version: "1.0.0",
          versions: [
            {
              version: "1.0.0",
              protocol: "jsonrpc",
              base_url: "https://rpc.example.com/v1/rpc",
              api_schema: "openrpc.json",
              auth_type: "none",
              capabilities: ["http", "jsonrpc"],
              operations: [],
              methods: ["math.add", "math.sub"],
            },
          ],
        },
      ],
    };

    const saved: Array<{ id: string; body: Record<string, unknown> }> = [];
    const panel = await mountPanel({
      catalog: multiCatalog,
      credentialStore: {
        profiles: [
          { profile: "remote-tok", kind: "bearer_token", configured: true, hasMaterial: true },
          {
            profile: "http-bound-tok",
            kind: "bearer_token",
            configured: true,
            hasMaterial: true,
            headerKeys: ["Authorization"],
          },
        ],
      },
      onInstall: ({ id, version }) => {
        if (id === "demo-remote-mcp") {
          return {
            body: {
              ...packageDto({
                id,
                version: version ?? "1.0.0",
                name: "Demo Remote MCP",
                protocol: "mcp",
                transport: "streamable_http",
                base_url: "https://mcp.example.com/v1/mcp",
                auth_type: "bearer",
                capabilities: ["mcp", "mcp-streamable-http"],
                remote_mcp: { permissions: ["tools"] },
              }),
              outcome: "installed",
            },
          };
        }
        if (id === "demo-graphql") {
          return {
            body: {
              ...packageDto({
                id,
                version: version ?? "1.0.0",
                name: "Demo GraphQL",
                protocol: "graphql",
                base_url: "https://api.example.com/graphql",
                auth_type: "bearer",
                capabilities: ["http", "graphql"],
              }),
              outcome: "installed",
            },
          };
        }
        return {
          body: {
            ...packageDto({
              id,
              version: version ?? "1.0.0",
              name: "Demo JSON-RPC",
              protocol: "jsonrpc",
              base_url: "https://rpc.example.com/v1/rpc",
              api_schema: "openrpc.json",
              auth_type: "none",
              capabilities: ["http", "jsonrpc"],
            }),
            outcome: "installed",
          },
        };
      },
      onPutConnector: (connectorId, body) => {
        saved.push({ id: connectorId, body });
        return { connector_id: connectorId, enabled: true, transport: "package" };
      },
    });

    expect(panel.container.textContent).toContain("Demo Remote MCP");
    expect(panel.container.textContent).toContain("Remote MCP");
    expect(panel.container.textContent).toContain("Demo GraphQL");
    expect(panel.container.textContent).toContain("GraphQL");
    expect(panel.container.textContent).toContain("Demo JSON-RPC");
    expect(panel.container.textContent).toContain("JSON-RPC");
    expect(panel.container.textContent).toContain("2 method(s)");
    expect(panel.container.textContent).toContain("Dynamic tools");

    // Filter by Remote MCP
    const catalogCard = panel.container.querySelectorAll(".settings-card")[0];
    await panel.select("mcp_remote", catalogCard);
    expect(catalogCard.textContent).toContain("Demo Remote MCP");
    expect(catalogCard.textContent).not.toContain("Demo GraphQL");
    expect(catalogCard.textContent).not.toContain("Demo JSON-RPC");

    // Install and configure Remote MCP: excludes HTTP-bound profile and omits allow_launch
    await panel.clickInRow("Demo Remote MCP", "Add instance");
    let dialog = panel.container.querySelector('[role="dialog"]')!;
    expect(dialog.textContent).toContain("without launching any local command");
    expect(dialog.textContent).toContain("remote-tok");
    expect(dialog.textContent).not.toContain("http-bound-tok");
    const select = dialog.querySelector("select") as HTMLSelectElement;
    await act(async () => {
      select.value = "remote-tok";
      select.dispatchEvent(new Event("change", { bubbles: true }));
    });
    await panel.click("Register instance", dialog);
    expect(saved[0]).toEqual({
      id: "demo-remote-mcp",
      body: {
        transport: "package",
        source: "official",
        id: "demo-remote-mcp",
        version: "1.0.0",
        protocol: "mcp",
        mcp_transport: "streamable_http",
        enabled: true,
        credential_profile: "remote-tok",
      },
    });

    // Reset protocol filter and verify GraphQL introspection auth warning during configure
    await panel.select("all", catalogCard);
    await panel.clickInRow("Demo GraphQL", "Add instance");
    dialog = panel.container.querySelector('[role="dialog"]')!;
    expect(dialog.textContent).toContain("introspection requests may send your credential");
    await panel.click("Cancel", dialog);

    // Configure anonymous JSON-RPC package
    await panel.clickInRow("Demo JSON-RPC", "Add instance");
    dialog = panel.container.querySelector('[role="dialog"]')!;
    await panel.click("Register instance", dialog);
    expect(saved[1]).toEqual({
      id: "demo-jsonrpc",
      body: {
        transport: "package",
        source: "official",
        id: "demo-jsonrpc",
        version: "1.0.0",
        protocol: "jsonrpc",
        enabled: true,
      },
    });
  });

  it("renders upgrade_notice when all catalog entries use unknown future protocols", async () => {
    const panel = await mountPanel({
      catalog: {
        origin: "https://holon.run",
        connectors: [],
        upgrade_notice: "All connectors in this catalog require a newer Holon release.",
      },
    });

    expect(panel.container.textContent).toContain("Upgrade required for newer connectors");
    expect(panel.container.textContent).toContain(
      "All connectors in this catalog require a newer Holon release.",
    );
  });

  it("filters by single-select category intersecting search/protocol, deduplicates multi-tag items, preserves order, and supports unknown valid slugs and zh-CN", async () => {
    const previousLanguage = i18n.language;
    onTestFinished(async () => {
      await i18n.changeLanguage(previousLanguage);
    });
    await i18n.changeLanguage("en");

    const panel = await mountPanel({
      catalog: {
        origin: "https://holon.run",
        connectors: [
          {
            id: "coingecko",
            name: "CoinGecko",
            summary: "Market prices",
            protocol: "openapi3",
            categories: ["finance"],
            latest_version: "1.0.0",
            versions: [
              {
                version: "1.0.0",
                protocol: "openapi3",
                base_url: "https://api.coingecko.com",
                auth_type: "none",
                capabilities: ["http", "openapi3"],
                operations: [],
              },
            ],
          },
          {
            id: "defillama",
            name: "DefiLlama",
            summary: "TVL and DeFi metrics",
            protocol: "openapi3",
            categories: ["finance", "blockchain"],
            latest_version: "1.0.0",
            versions: [
              {
                version: "1.0.0",
                protocol: "openapi3",
                base_url: "https://api.llama.fi",
                auth_type: "none",
                capabilities: ["http", "openapi3"],
                operations: [],
              },
            ],
          },
          {
            id: "playwright-mcp",
            name: "Playwright MCP",
            summary: "Browser automation",
            protocol: "mcp",
            categories: ["developer-tools"],
            latest_version: "1.0.0",
            versions: [
              {
                version: "1.0.0",
                protocol: "mcp",
                transport: "stdio",
                base_url: "",
                auth_type: "",
                capabilities: ["mcp", "mcp-stdio"],
                operations: [],
                command: "npx",
                args: ["-y", "@playwright/mcp@0.1.0"],
                permissions: ["tools"],
              },
            ],
          },
          {
            id: "future-ai",
            name: "Future AI",
            summary: "New future category connector",
            protocol: "openapi3",
            categories: ["ai-agents"],
            latest_version: "1.0.0",
            versions: [
              {
                version: "1.0.0",
                protocol: "openapi3",
                base_url: "https://ai.example.com",
                auth_type: "none",
                capabilities: ["http", "openapi3"],
                operations: [],
              },
            ],
          },
          {
            id: "uncategorized-feed",
            name: "Uncategorized Feed",
            summary: "No categories assigned",
            protocol: "openapi3",
            latest_version: "1.0.0",
            versions: [
              {
                version: "1.0.0",
                protocol: "openapi3",
                base_url: "https://feed.example.com",
                auth_type: "none",
                capabilities: ["http", "openapi3"],
                operations: [],
              },
            ],
          },
        ],
      },
    });

    const initialCatalogRequests = panel.requests.filter(
      (request) => request.url === `${control}/connector-packages/catalog`,
    ).length;
    expect(initialCatalogRequests).toBe(1);

    const catalogCard = panel.container.querySelectorAll(".settings-card")[0];
    const filterButtons = Array.from(
      catalogCard.querySelectorAll<HTMLButtonElement>("[data-category-filter]"),
    );
    // Only All (empty sentinel) + categories present in current catalog.
    expect(filterButtons.map((button) => button.dataset.categoryFilter)).toEqual([
      "",
      "finance",
      "blockchain",
      "developer-tools",
      "ai-agents",
    ]);
    expect(filterButtons.map((button) => button.textContent?.trim())).toEqual([
      "All",
      "Finance & Markets",
      "Blockchain",
      "Developer Tools",
      "ai-agents",
    ]);

    const visibleIds = () =>
      Array.from(catalogCard.querySelectorAll(".connector-catalog-card")).map(
        (card) => card.querySelector("code")?.textContent,
      );

    // Default order preserved, no duplicates, uncategorized visible under All.
    expect(visibleIds()).toEqual([
      "coingecko",
      "defillama",
      "playwright-mcp",
      "future-ai",
      "uncategorized-feed",
    ]);

    // Filter by finance: matches coingecko and defillama once in original order.
    await act(async () => {
      catalogCard
        .querySelector<HTMLButtonElement>('[data-category-filter="finance"]')!
        .click();
    });
    expect(visibleIds()).toEqual(["coingecko", "defillama"]);

    // Filter by blockchain: matches multi-tag defillama too.
    await act(async () => {
      catalogCard
        .querySelector<HTMLButtonElement>('[data-category-filter="blockchain"]')!
        .click();
    });
    expect(visibleIds()).toEqual(["defillama"]);

    // Unknown valid future slug displays raw slug text and filters cleanly.
    await act(async () => {
      catalogCard
        .querySelector<HTMLButtonElement>('[data-category-filter="ai-agents"]')!
        .click();
    });
    expect(visibleIds()).toEqual(["future-ai"]);

    // Intersection with protocol filter producing empty state + Clear filters restores All.
    await act(async () => {
      catalogCard
        .querySelector<HTMLButtonElement>('[data-category-filter="finance"]')!
        .click();
    });
    await panel.select("mcp", catalogCard);
    expect(visibleIds()).toEqual([]);
    expect(catalogCard.textContent).toContain("No catalog connectors match the current filter.");
    await panel.click("Clear filters", catalogCard);
    expect(visibleIds()).toEqual([
      "coingecko",
      "defillama",
      "playwright-mcp",
      "future-ai",
      "uncategorized-feed",
    ]);

    // Switching language to zh-CN updates category labels without re-fetching.
    await act(async () => {
      await i18n.changeLanguage("zh-CN");
    });
    const zhLabels = Array.from(
      catalogCard.querySelectorAll<HTMLButtonElement>("[data-category-filter]"),
    ).map((button) => button.textContent?.trim());
    expect(zhLabels).toEqual(["全部", "金融行情", "区块链", "开发工具", "ai-agents"]);

    // Filtering and language switch never triggered any additional catalog fetch.
    expect(
      panel.requests.filter((request) => request.url === `${control}/connector-packages/catalog`),
    ).toHaveLength(1);
  });

  it("backfills official-origin defaults for old servers and old caches without mutating cache or labeling third-party origins", async () => {
    // Seed an old cached catalog from official origin WITHOUT `categories`.
    const oldCached: ConnectorCatalog = {
      origin: "https://holon.run",
      connectors: [
        {
          id: "coingecko",
          name: "CoinGecko",
          summary: "Prices",
          latestVersion: "1.0.0",
          versions: [
            {
              version: "1.0.0",
              protocol: "openapi3",
              baseUrl: "https://api.coingecko.com",
              authType: "none",
              capabilities: ["http", "openapi3"],
              operations: [],
            },
          ],
        },
        {
          id: "playwright-mcp",
          name: "Playwright MCP",
          summary: "Browser",
          latestVersion: "1.0.0",
          versions: [
            {
              version: "1.0.0",
              protocol: "mcp",
              transport: "stdio",
              baseUrl: "",
              authType: "",
              capabilities: ["mcp", "mcp-stdio"],
              operations: [],
              command: "npx",
              args: ["-y", "@playwright/mcp@0.1.0"],
              permissions: ["tools"],
            },
          ],
        },
      ],
    };
    writeCachedConnectorCatalog(connection.baseUrl, oldCached);
    const rawBefore = window.localStorage.getItem(
      `holon.webGui.connectorCatalogCache.v1:${connection.baseUrl}`,
    );

    const officialPanel = await mountPanel();
    const officialCard = officialPanel.container.querySelectorAll(".settings-card")[0];
    expect(
      officialCard.querySelector('[data-category-filter="finance"]')?.textContent?.trim(),
    ).toBe("Finance & Markets");
    expect(
      officialCard.querySelector('[data-category-filter="developer-tools"]')?.textContent?.trim(),
    ).toBe("Developer Tools");
    // Raw cached payload in localStorage must remain untouched (display-only fallback).
    expect(
      window.localStorage.getItem(`holon.webGui.connectorCatalogCache.v1:${connection.baseUrl}`),
    ).toBe(rawBefore);

    // Third-party origin with colliding official id (`coingecko`) must NOT be backfilled.
    clearConnectorCatalogCache();
    const thirdPartyPanel = await mountPanel({
      catalog: {
        origin: "https://third-party.example",
        connectors: [
          {
            id: "coingecko",
            name: "Third-Party CoinGecko",
            summary: "Private mirror",
            protocol: "openapi3",
            latest_version: "1.0.0",
            versions: [
              {
                version: "1.0.0",
                protocol: "openapi3",
                base_url: "https://third-party.example/api",
                auth_type: "none",
                capabilities: ["http", "openapi3"],
                operations: [],
              },
            ],
          },
        ],
      },
    });
    const thirdPartyCard = thirdPartyPanel.container.querySelectorAll(".settings-card")[0];
    expect(thirdPartyCard.querySelector('[data-category-filter="finance"]')).toBeNull();
    expect(thirdPartyCard.querySelector(".connector-card-categories")).toBeNull();
    expect(thirdPartyCard.textContent).toContain("Third-Party CoinGecko");
  });

  it("distinguishes the valid unknown category slug 'all' from the unfiltered All state", async () => {
    const panel = await mountPanel({
      catalog: {
        origin: "https://third-party.example",
        connectors: [
          {
            id: "tagged-all",
            name: "Tagged All",
            summary: "Declares literal category slug 'all'",
            protocol: "openapi3",
            categories: ["all"],
            latest_version: "1.0.0",
            versions: [
              {
                version: "1.0.0",
                protocol: "openapi3",
                base_url: "https://third-party.example/a",
                auth_type: "none",
                capabilities: ["http", "openapi3"],
                operations: [],
              },
            ],
          },
          {
            id: "plain-uncat",
            name: "Plain Uncategorized",
            summary: "Has no categories",
            protocol: "openapi3",
            latest_version: "1.0.0",
            versions: [
              {
                version: "1.0.0",
                protocol: "openapi3",
                base_url: "https://third-party.example/b",
                auth_type: "none",
                capabilities: ["http", "openapi3"],
                operations: [],
              },
            ],
          },
        ],
      },
    });

    const catalogCard = panel.container.querySelectorAll(".settings-card")[0];
    const resetButton = catalogCard.querySelector<HTMLButtonElement>('[data-category-filter=""]')!;
    const literalAllButton = catalogCard.querySelector<HTMLButtonElement>(
      '[data-category-filter="all"]',
    )!;
    expect(resetButton).toBeTruthy();
    expect(literalAllButton).toBeTruthy();

    const visibleIds = () =>
      Array.from(catalogCard.querySelectorAll(".connector-catalog-card")).map(
        (card) => card.querySelector("code")?.textContent,
      );

    // Initially unfiltered: both entries visible, only the reset button is active.
    expect(visibleIds()).toEqual(["tagged-all", "plain-uncat"]);
    expect(resetButton.getAttribute("aria-pressed")).toBe("true");
    expect(literalAllButton.getAttribute("aria-pressed")).toBe("false");

    // Clicking the literal "all" category filters to tagged-all only, and only that pill is pressed.
    await act(async () => {
      literalAllButton.click();
    });
    expect(visibleIds()).toEqual(["tagged-all"]);
    expect(resetButton.getAttribute("aria-pressed")).toBe("false");
    expect(literalAllButton.getAttribute("aria-pressed")).toBe("true");

    // Clicking the unfiltered All reset button restores both entries.
    await act(async () => {
      resetButton.click();
    });
    expect(visibleIds()).toEqual(["tagged-all", "plain-uncat"]);
    expect(resetButton.getAttribute("aria-pressed")).toBe("true");
    expect(literalAllButton.getAttribute("aria-pressed")).toBe("false");
  });

  it("renders official-origin entries whose id collides with Object.prototype keys as uncategorized", async () => {
    const panel = await mountPanel({
      catalog: {
        origin: "https://holon.run",
        connectors: [
          {
            id: "constructor",
            name: "Constructor Service",
            summary: "Valid id colliding with Object.prototype.constructor",
            protocol: "openapi3",
            latest_version: "1.0.0",
            versions: [
              {
                version: "1.0.0",
                protocol: "openapi3",
                base_url: "https://api.constructor.example",
                auth_type: "none",
                capabilities: ["http", "openapi3"],
                operations: [],
              },
            ],
          },
          {
            id: "coingecko",
            name: "CoinGecko",
            summary: "Prices",
            protocol: "openapi3",
            latest_version: "1.0.0",
            versions: [
              {
                version: "1.0.0",
                protocol: "openapi3",
                base_url: "https://api.coingecko.com",
                auth_type: "none",
                capabilities: ["http", "openapi3"],
                operations: [],
              },
            ],
          },
        ],
      },
    });

    const catalogCard = panel.container.querySelectorAll(".settings-card")[0];
    const visibleIds = () =>
      Array.from(catalogCard.querySelectorAll(".connector-catalog-card")).map(
        (card) => card.querySelector("code")?.textContent,
      );

    // Panel renders cleanly; `constructor` is visible as uncategorized under All.
    expect(visibleIds()).toEqual(["constructor", "coingecko"]);
    const constructorCard = Array.from(
      catalogCard.querySelectorAll(".connector-catalog-card"),
    ).find((card) => card.querySelector("code")?.textContent === "constructor")!;
    expect(constructorCard.querySelector(".connector-card-categories")).toBeNull();

    // Selecting finance hides uncategorized `constructor` and shows only `coingecko`.
    await act(async () => {
      catalogCard
        .querySelector<HTMLButtonElement>('[data-category-filter="finance"]')!
        .click();
    });
    expect(visibleIds()).toEqual(["coingecko"]);
  });
});
