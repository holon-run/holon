import { describe, expect, it, vi } from "vitest";

import { createRuntimeClient } from "./client";

const base = "https://runtime.example/api";
const control = `${base}/control`;

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json" },
  });
}

function requestOf(fetchMock: ReturnType<typeof vi.fn<typeof fetch>>, index = 0) {
  const [input, init] = fetchMock.mock.calls[index];
  return {
    url: String(input),
    method: init?.method ?? "GET",
    body: init?.body ? JSON.parse(String(init.body)) : undefined,
  };
}

function installedPackageDto(overrides: Record<string, unknown> = {}) {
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

const planResponse = {
  committed: false,
  connector_id: "billing",
  from_version: "1.0.0",
  to_version: "2.0.0",
  target_change: { from: "https://billing.example", to: "https://billing-v2.example" },
  auth_change: null,
  command_change: {
    from_command: "npx",
    from_args: ["-y", "@acme/mcp-server@1.2.0"],
    to_command: "npx",
    to_args: ["-y", "@acme/mcp-server@1.3.0"],
  },
  permissions_change: {
    from: ["fs.list"],
    to: ["fs.list", "fs.read"],
    added: ["fs.read"],
    removed: ["fs.write"],
  },
  credential_slots_change: {
    from: ["legacy"],
    to: ["token"],
    added: ["token"],
    removed: ["legacy"],
    mapping_changed: true,
  },
  config_change: { added: ["root"], removed: ["tmpdir"], changed: ["timeout"] },
  operations_added: [
    {
      method: "POST",
      path: "/invoices",
      parameters: [{ name: "idempotency_key", in: "header", required: true }],
      request_body: {
        required: true,
        content: { "application/json": { schema: { type: "object" } } },
      },
    },
  ],
  operations_removed: [
    {
      method: "DELETE",
      path: "/drafts/{id}",
      parameters: [{ name: "id", in: "path", required: true }],
      request_body: null,
    },
  ],
  operations_changed: [
    {
      operation_id: "listInvoices",
      fields: ["parameters", "request_body"],
      from: {
        method: "GET",
        path: "/invoices",
        parameters: [{ name: "limit", in: "query" }],
        request_body: null,
      },
      to: {
        method: "GET",
        path: "/invoices",
        parameters: [
          { name: "limit", in: "query" },
          { name: "currency", in: "query", required: true },
        ],
        request_body: { required: false },
      },
    },
  ],
  newly_covered_operations: ["createInvoice"],
  grants_becoming_inert: ["legacy_invoice_export"],
  bindings: [{ agent_id: "*", tools: ["*"], wildcard: true }],
  confirmations_required: {
    target: true,
    auth: false,
    credential: false,
    allow_operations: ["createInvoice"],
  },
};

describe("connector package client methods", () => {
  it("discovers the official catalog and supports a host-side id filter", async () => {
    const fetchMock = vi.fn<typeof fetch>(async () =>
      jsonResponse({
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
            ],
          },
        ],
      }),
    );
    const client = createRuntimeClient({ baseUrl: "https://runtime.example", fetchImpl: fetchMock });

    const catalog = await client.getConnectorCatalog();
    expect(requestOf(fetchMock)).toEqual({
      url: `${control}/connector-packages/catalog`,
      method: "GET",
      body: undefined,
    });
    expect(catalog).toEqual({
      origin: "https://holon.run",
      connectors: [
        {
          id: "billing",
          name: "Billing API",
          summary: "Invoices and payments",
          latestVersion: "2.0.0",
          versions: [
            {
              version: "1.0.0",
              protocol: "openapi3",
              baseUrl: "https://billing.example",
              authType: "bearer",
              capabilities: ["http", "openapi3"],
              operations: [{ method: "GET", path: "/invoices", operationId: "listInvoices" }],
            },
          ],
        },
      ],
    });

    fetchMock.mockClear();
    await client.getConnectorCatalog("billing");
    expect(requestOf(fetchMock).url).toBe(
      `${control}/connector-packages/catalog?id=billing`,
    );
  });

  it("installs an exact catalog version without sending credentials", async () => {
    const fetchMock = vi.fn<typeof fetch>(async () =>
      jsonResponse({ ...installedPackageDto(), outcome: "installed" }),
    );
    const client = createRuntimeClient({
      baseUrl: "https://runtime.example",
      token: "operator-token",
      fetchImpl: fetchMock,
    });

    const result = await client.installConnectorPackage({ id: "billing", version: "1.0.0" });
    const request = requestOf(fetchMock);
    expect(request).toEqual({
      url: `${control}/connector-packages/install`,
      method: "POST",
      body: { id: "billing", version: "1.0.0" },
    });
    expect(result).toMatchObject({
      source: "official",
      id: "billing",
      version: "1.0.0",
      baseUrl: "https://billing.example",
      authType: "bearer",
      files: 3,
      lockError: null,
      outcome: "installed",
    });
  });

  it("lists installed packages from the local store", async () => {
    const fetchMock = vi.fn<typeof fetch>(async () =>
      jsonResponse({
        packages: [
          installedPackageDto(),
          installedPackageDto({
            source: "custom",
            id: "billing",
            version: "2.0.0",
            auth_type: "none",
            lock_error: "unreadable lock",
          }),
        ],
      }),
    );
    const client = createRuntimeClient({ baseUrl: "https://runtime.example", fetchImpl: fetchMock });

    const packages = await client.listConnectorPackages();
    expect(requestOf(fetchMock)).toEqual({
      url: `${control}/connector-packages`,
      method: "GET",
      body: undefined,
    });
    expect(packages).toHaveLength(2);
    expect(packages[0]).toMatchObject({
      source: "official",
      id: "billing",
      baseUrl: "https://billing.example",
      authType: "bearer",
      installedAt: "2026-12-15T10:00:00Z",
      lockError: null,
    });
    expect(packages[1]).toMatchObject({
      source: "custom",
      version: "2.0.0",
      authType: "none",
      lockError: "unreadable lock",
    });
  });

  it("uninstalls one exact package version and surfaces host reference errors", async () => {
    const fetchMock = vi.fn<typeof fetch>(async () =>
      jsonResponse({ source: "official", id: "billing", version: "1.0.0", removed: true }),
    );
    const client = createRuntimeClient({ baseUrl: "https://runtime.example", fetchImpl: fetchMock });

    const result = await client.uninstallConnectorPackage("official", "billing", "1.0.0");
    expect(requestOf(fetchMock)).toEqual({
      url: `${control}/connector-packages/official/billing/1.0.0`,
      method: "DELETE",
      body: undefined,
    });
    expect(result).toEqual({ source: "official", id: "billing", version: "1.0.0", removed: true });

    fetchMock.mockResolvedValueOnce(
      jsonResponse(
        {
          error:
            "package official/billing/1.0.0 is referenced by connector instance(s) billing; remove or re-point them before uninstalling",
          code: "package_in_use",
        },
        409,
      ),
    );
    await expect(
      client.uninstallConnectorPackage("official", "billing", "1.0.0"),
    ).rejects.toThrow(/referenced by connector instance\(s\) billing/);
  });

  it("maps upgrade plans and confirmed rollback requests to host contracts", async () => {
    const fetchMock = vi.fn<typeof fetch>(async () => jsonResponse(planResponse));
    const client = createRuntimeClient({ baseUrl: "https://runtime.example", fetchImpl: fetchMock });

    const plan = await client.upgradeConnectorPackage("billing", {
      to: "2.0.0",
      confirm: false,
    });
    expect(requestOf(fetchMock)).toEqual({
      url: `${control}/connectors/billing/upgrade`,
      method: "POST",
      body: {
        to: "2.0.0",
        latest: false,
        confirm: false,
        confirm_target: null,
        confirm_auth: null,
        credential: null,
        allow_operations: [],
        config: null,
        confirm_command: null,
        confirm_args: null,
        confirm_permissions: [],
        confirm_credentials: false,
        confirm_bindings: [],
      },
    });
    expect(plan.committed).toBe(false);
    expect(plan.diff.targetChange).toEqual({
      from: "https://billing.example",
      to: "https://billing-v2.example",
    });
    expect(plan.diff.operationsAdded).toEqual([
      {
        method: "POST",
        path: "/invoices",
        parameters: [{ name: "idempotency_key", in: "header", required: true }],
        requestBody: {
          required: true,
          content: { "application/json": { schema: { type: "object" } } },
        },
      },
    ]);
    expect(plan.diff.operationsRemoved).toEqual([
      {
        method: "DELETE",
        path: "/drafts/{id}",
        parameters: [{ name: "id", in: "path", required: true }],
        requestBody: null,
      },
    ]);
    expect(plan.diff.operationsChanged).toEqual([
      {
        operationId: "listInvoices",
        fields: ["parameters", "request_body"],
        from: {
          method: "GET",
          path: "/invoices",
          parameters: [{ name: "limit", in: "query" }],
          requestBody: null,
        },
        to: {
          method: "GET",
          path: "/invoices",
          parameters: [
            { name: "limit", in: "query" },
            { name: "currency", in: "query", required: true },
          ],
          requestBody: { required: false },
        },
      },
    ]);
    expect(plan.diff.commandChange).toEqual({
      fromCommand: "npx",
      fromArgs: ["-y", "@acme/mcp-server@1.2.0"],
      toCommand: "npx",
      toArgs: ["-y", "@acme/mcp-server@1.3.0"],
    });
    expect(plan.diff.permissionsChange).toEqual({
      from: ["fs.list"],
      to: ["fs.list", "fs.read"],
      added: ["fs.read"],
      removed: ["fs.write"],
    });
    expect(plan.diff.credentialSlotsChange).toEqual({
      from: ["legacy"],
      to: ["token"],
      added: ["token"],
      removed: ["legacy"],
      mappingChanged: true,
    });
    expect(plan.diff.configChange).toEqual({
      added: ["root"],
      removed: ["tmpdir"],
      changed: ["timeout"],
    });
    expect(plan.confirmationsRequired).toEqual({
      target: true,
      auth: false,
      credential: false,
      allowOperations: ["createInvoice"],
    });

    fetchMock.mockResolvedValueOnce(
      jsonResponse({
        ...planResponse,
        committed: true,
        from_version: "2.0.0",
        to_version: "1.0.0",
        target_change: { from: "https://billing-v2.example", to: "https://billing.example" },
        command_change: null,
        permissions_change: null,
        credential_slots_change: null,
        config_change: null,
        confirmations_required: null,
      }),
    );
    fetchMock.mockClear();
    const committed = await client.rollbackConnectorPackage("billing", {
      to: "1.0.0",
      confirm: true,
      confirmTarget: "https://billing.example",
      confirmAuth: "bearer",
      credential: "billing-bearer",
      allowOperations: ["createInvoice"],
    });
    expect(requestOf(fetchMock)).toEqual({
      url: `${control}/connectors/billing/rollback`,
      method: "POST",
      body: {
        to: "1.0.0",
        latest: false,
        confirm: true,
        confirm_target: "https://billing.example",
        confirm_auth: "bearer",
        credential: "billing-bearer",
        allow_operations: ["createInvoice"],
        config: null,
        confirm_command: null,
        confirm_args: null,
        confirm_permissions: [],
        confirm_credentials: false,
        confirm_bindings: [],
      },
    });
    expect(committed.committed).toBe(true);
    expect(committed.confirmationsRequired).toBeNull();
    expect(committed.diff.commandChange).toBeNull();
    expect(committed.diff.permissionsChange).toBeNull();
    expect(committed.diff.credentialSlotsChange).toBeNull();
    expect(committed.diff.configChange).toBeNull();
    expect(committed.diff.fromVersion).toBe("2.0.0");
    expect(committed.diff.toVersion).toBe("1.0.0");
  });

  it("imports custom packages through the paste and URL entrances", async () => {
    const fetchMock = vi.fn<typeof fetch>(async () =>
      jsonResponse({
        ...installedPackageDto({ source: "custom", auth_type: "none", protocol: "openapi3" }),
        outcome: "installed",
      }),
    );
    const client = createRuntimeClient({ baseUrl: "https://runtime.example", fetchImpl: fetchMock });

    const pasted = await client.importConnectorPackage({
      id: "billing",
      version: "1.0.0",
      baseUrl: "https://billing.example",
      authType: "none",
      entrance: "paste",
      document: '{ "openapi": "3.0.0" }',
      summary: "Invoices",
    });
    expect(requestOf(fetchMock)).toEqual({
      url: `${control}/connector-packages/import`,
      method: "POST",
      body: {
        id: "billing",
        version: "1.0.0",
        baseUrl: "https://billing.example",
        authType: "none",
        document: '{ "openapi": "3.0.0" }',
        name: null,
        summary: "Invoices",
      },
    });
    expect(pasted.source).toBe("custom");
    expect(pasted.outcome).toBe("installed");
    expect(pasted.authType).toBe("none");

    fetchMock.mockClear();
    await client.importConnectorPackage({
      id: "billing",
      version: "1.1.0",
      baseUrl: "https://billing.example",
      authType: "bearer",
      entrance: "url",
      url: "https://cdn.example/billing.json",
    });
    expect(requestOf(fetchMock).body).toEqual({
      id: "billing",
      version: "1.1.0",
      baseUrl: "https://billing.example",
      authType: "bearer",
      url: "https://cdn.example/billing.json",
      name: null,
      summary: null,
    });
  });

  it("surfaces host import rejections verbatim for operator repair", async () => {
    const fetchMock = vi.fn<typeof fetch>(async () =>
      jsonResponse(
        {
          ok: false,
          error:
            "external reference at '/paths/~1invoices/get/responses/200/$ref' ('other.json') is rejected: custom packages accept one document with in-document references only",
          code: "bad_request",
        },
        400,
      ),
    );
    const client = createRuntimeClient({ baseUrl: "https://runtime.example", fetchImpl: fetchMock });
    await expect(
      client.importConnectorPackage({
        id: "billing",
        version: "1.0.0",
        baseUrl: "https://billing.example",
        authType: "none",
        entrance: "paste",
        document: '{ "openapi": "3.0.0" }',
      }),
    ).rejects.toThrow(/external reference at .* is rejected/);
  });

  it("approves and revokes MCP package launch and forwards MCP switch confirmations", async () => {
    const fetchMock = vi.fn<typeof fetch>(async (input) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.toString() : input.url;
      if (url.endsWith("/launch-approval")) {
        return jsonResponse({
          connector_id: "tg-official",
          enabled: true,
          transport: "package",
          credential_profile: "tg-cred",
          binding_count: 0,
          allow_launch: true,
        });
      }
      return jsonResponse({
        ...planResponse,
        committed: true,
        confirmations_required: null,
      });
    });
    const client = createRuntimeClient({ baseUrl: "https://runtime.example", fetchImpl: fetchMock });

    const approved = await client.setConnectorLaunchApproval("tg-official", true);
    expect(requestOf(fetchMock, 0)).toEqual({
      url: `${control}/connectors/tg-official/launch-approval`,
      method: "PUT",
      body: { allow_launch: true },
    });
    expect(approved.allowLaunch).toBe(true);

    await client.upgradeConnectorPackage("tg-official", {
      to: "0.2.0",
      confirm: true,
      confirmCommand: "npx",
      confirmArgs: ["-y", "@holon-run/agentinbox-plugin-telegram@0.2.0"],
      confirmPermissions: ["tools"],
      confirmCredentials: true,
      confirmBindings: ["default"],
    });
    expect(requestOf(fetchMock, 1).body).toMatchObject({
      to: "0.2.0",
      confirm: true,
      confirm_command: "npx",
      confirm_args: ["-y", "@holon-run/agentinbox-plugin-telegram@0.2.0"],
      confirm_permissions: ["tools"],
      confirm_credentials: true,
      confirm_bindings: ["default"],
    });
  });

  it("maps upgrade_notice, multi-protocol catalog fields, tools_unknown, and schema_change", async () => {
    const fetchMock = vi.fn<typeof fetch>(async (input) => {
      const url = String(input);
      if (url.endsWith("/connector-packages/catalog")) {
        return jsonResponse({
          origin: "https://holon.run",
          connectors: [
            {
              id: "demo-remote-mcp",
              name: "Demo Remote MCP",
              summary: "Remote streamable HTTP MCP",
              protocol: "mcp",
              latest_version: "1.0.0",
              versions: [
                {
                  version: "1.0.0",
                  protocol: "mcp",
                  transport: "streamable_http",
                  base_url: "https://mcp.example/v1/mcp",
                  auth_type: "bearer",
                  capabilities: ["mcp", "mcp-streamable-http"],
                  operations: [],
                  permissions: ["tools"],
                },
              ],
            },
            {
              id: "demo-jsonrpc",
              name: "Demo JSON-RPC",
              summary: "OpenRPC methods",
              protocol: "jsonrpc",
              latest_version: "1.0.0",
              versions: [
                {
                  version: "1.0.0",
                  protocol: "jsonrpc",
                  base_url: "https://rpc.example/v1/rpc",
                  api_schema: "openrpc.json",
                  auth_type: "none",
                  capabilities: ["http", "jsonrpc"],
                  operations: [],
                  methods: ["math.add", "math.sub"],
                },
              ],
            },
          ],
          upgrade_notice: "Upgrade Holon to view newer connector protocols.",
        });
      }
      return jsonResponse({
        ...planResponse,
        tools_unknown: true,
        schema_change: {
          from_file: "openrpc.json",
          from_sha256: "aaaa",
          to_file: "openrpc-v2.json",
          to_sha256: "bbbb",
        },
        confirmations_required: {
          target: false,
          auth: false,
          credential: false,
          allow_operations: [],
          bindings: ["agent-1"],
        },
      });
    });
    const client = createRuntimeClient({ baseUrl: "https://runtime.example", fetchImpl: fetchMock });

    const catalog = await client.getConnectorCatalog();
    expect(catalog.upgradeNotice).toBe("Upgrade Holon to view newer connector protocols.");
    expect(catalog.connectors[0].versions[0]).toMatchObject({
      protocol: "mcp",
      transport: "streamable_http",
      permissions: ["tools"],
    });
    expect(catalog.connectors[1].versions[0]).toMatchObject({
      protocol: "jsonrpc",
      apiSchema: "openrpc.json",
      methods: ["math.add", "math.sub"],
    });

    const plan = await client.upgradeConnectorPackage("demo-remote-mcp", {
      to: "2.0.0",
      confirm: false,
    });
    expect(plan.diff.toolsUnknown).toBe(true);
    expect(plan.diff.schemaChange).toEqual({
      fromFile: "openrpc.json",
      fromSha256: "aaaa",
      toFile: "openrpc-v2.json",
      toSha256: "bbbb",
    });
    expect(plan.confirmationsRequired?.bindings).toEqual(["agent-1"]);
  });

  it("maps catalog icons and fetches PNG bytes through the authenticated control route", async () => {
    const fetchMock = vi
      .fn<typeof fetch>()
      .mockResolvedValueOnce(
        jsonResponse({
          origin: "https://holon.run",
          connectors: [
            {
              id: "billing",
              name: "Billing API",
              summary: "Invoices and payments",
              icon_url: "/control/connector-packages/catalog/billing/icon",
              latest_version: "1.0.0",
              versions: [],
            },
          ],
        }),
      )
      .mockResolvedValueOnce(
        new Response(new Blob([new Uint8Array([0x89, 0x50, 0x4e, 0x47])], { type: "image/png" }), {
          status: 200,
          headers: { "content-type": "image/png" },
        }),
      );
    const client = createRuntimeClient({
      baseUrl: "https://runtime.example",
      token: "operator-token",
      fetchImpl: fetchMock,
    });

    const catalog = await client.getConnectorCatalog();
    expect(catalog.connectors[0].iconUrl).toBe("/control/connector-packages/catalog/billing/icon");

    const icon = await client.getConnectorCatalogIcon("billing");
    expect(icon.blob.type).toBe("image/png");
    const iconRequest = requestOf(fetchMock, 1);
    expect(iconRequest.url).toBe(`${control}/connector-packages/catalog/billing/icon`);
    expect(new Headers(fetchMock.mock.calls[1][1]?.headers).get("authorization")).toBe("Bearer operator-token");
    expect(new Headers(fetchMock.mock.calls[1][1]?.headers).get("accept")).toBe("image/png");
  });

  it("probes, starts, and cancels connector package OAuth Device Code login", async () => {
    const fetchMock = vi
      .fn<typeof fetch>()
      .mockResolvedValueOnce(
        jsonResponse({
          supported: true,
          issuer: "https://auth.example.com",
          scopes_supported: ["mcp", "read"],
        }),
      )
      .mockResolvedValueOnce(
        jsonResponse({
          ok: true,
          login_id: "job_dev1",
          profile: "weibo-oauth",
          verification_uri: "https://auth.example.com/device",
          verification_uri_complete: "https://auth.example.com/device?user_code=ABCD-1234",
          user_code: "ABCD-1234",
          interval: 5,
          expires_at: "2026-12-28T12:00:00Z",
          job: {
            id: "job_dev1",
            kind: "connector_package.oauth.device_login",
            status: "running",
            phase: "waiting_for_user",
          },
        }, 202),
      )
      .mockResolvedValueOnce(
        jsonResponse({
          ok: true,
          cancelled: true,
          job: {
            id: "job_dev1",
            kind: "connector_package.oauth.device_login",
            status: "failed",
            phase: "cancelled",
            error: "OAuth device authorization was cancelled.",
          },
        }),
      );
    const client = createRuntimeClient({
      baseUrl: "https://runtime.example",
      fetchImpl: fetchMock,
    });

    const caps = await client.getConnectorPackageOAuthDeviceCapabilities(
      "official",
      "weibo-mcp",
      "0.1.0",
    );
    expect(caps).toEqual({
      supported: true,
      issuer: "https://auth.example.com",
      scopesSupported: ["mcp", "read"],
      defaultScopes: undefined,
      defaultRegistrationRedirectUri: null,
    });
    expect(requestOf(fetchMock, 0)).toMatchObject({
      method: "GET",
      url: `${control}/connector-packages/official/weibo-mcp/0.1.0/oauth/device`,
    });

    const started = await client.startConnectorPackageOAuthDeviceLogin(
      "official",
      "weibo-mcp",
      "0.1.0",
      {
        profile: "weibo-oauth",
        scopes: ["mcp"],
        registrationRedirectUri: "https://callback.invalid/complete",
      },
    );
    expect(started).toEqual({
      ok: true,
      loginId: "job_dev1",
      profile: "weibo-oauth",
      verificationUri: "https://auth.example.com/device",
      verificationUriComplete: "https://auth.example.com/device?user_code=ABCD-1234",
      userCode: "ABCD-1234",
      interval: 5,
      expiresAt: "2026-12-28T12:00:00Z",
      jobId: "job_dev1",
    });
    expect(requestOf(fetchMock, 1)).toEqual({
      method: "POST",
      url: `${control}/connector-packages/official/weibo-mcp/0.1.0/oauth/device/start`,
      body: {
        profile: "weibo-oauth",
        scopes: ["mcp"],
        registration_redirect_uri: "https://callback.invalid/complete",
      },
    });

    const cancelled = await client.cancelConnectorPackageOAuthDeviceLogin("job_dev1");
    expect(cancelled).toEqual({
      ok: true,
      cancelled: true,
      jobId: "job_dev1",
      status: "failed",
      phase: "cancelled",
      error: "OAuth device authorization was cancelled.",
    });
    expect(requestOf(fetchMock, 2)).toEqual({
      method: "POST",
      url: `${control}/connector-packages/oauth/device/job_dev1/cancel`,
      body: {},
    });
  });

  it("checks, starts, and completes connector package OAuth Authorization Code login and preserves stable error codes", async () => {
    const fetchMock = vi
      .fn<typeof fetch>()
      .mockResolvedValueOnce(
        jsonResponse({
          supported: true,
          provider_supported: true,
          callback_configured: true,
          callback_base_url_is_loopback: false,
          redirect_uri: "https://holon.example.com/oauth/callback",
          issuer: "https://api.app.membase.com",
          scopes_supported: ["read", "write"],
        }),
      )
      .mockResolvedValueOnce(
        jsonResponse({
          ok: true,
          session_id: "0123456789abcdef0123456789abcdef",
          profile: "membase-oauth",
          authorization_url:
            "https://api.app.membase.com/oauth/authorize?response_type=code&state=st1",
          redirect_uri: "https://holon.example.com/oauth/callback",
          scopes: ["read", "write"],
          expires_at: "2026-12-31T12:15:00Z",
        }),
      )
      .mockResolvedValueOnce(
        jsonResponse({
          ok: true,
          profile: "membase-oauth",
          kind: "oauth",
          configured: true,
          scopes: ["read", "write"],
          expires_at: "2026-12-31T13:00:00Z",
          reload_generation: 3,
        }),
      )
      .mockResolvedValueOnce(
        jsonResponse(
          {
            code: "oauth_state_mismatch",
            error: "OAuth callback state does not match the session",
          },
          400,
        ),
      );

    const client = createRuntimeClient({
      baseUrl: "https://runtime.example",
      fetchImpl: fetchMock,
    });

    const caps = await client.getConnectorPackageOAuthAuthorizationCodeCapabilities(
      "official",
      "membase-mcp",
      "0.1.1",
    );
    expect(caps).toEqual({
      supported: true,
      providerSupported: true,
      callbackConfigured: true,
      callbackBaseUrlIsLoopback: false,
      redirectUri: "https://holon.example.com/oauth/callback",
      unavailableCode: null,
      unavailableReason: null,
      issuer: "https://api.app.membase.com",
      scopesSupported: ["read", "write"],
    });
    expect(requestOf(fetchMock, 0)).toMatchObject({
      method: "GET",
      url: `${control}/connector-packages/official/membase-mcp/0.1.1/oauth/authorization-code`,
    });

    const started = await client.startConnectorPackageOAuthAuthorizationCodeLogin(
      "official",
      "membase-mcp",
      "0.1.1",
      {
        profile: "membase-oauth",
        scopes: ["read", "write"],
      },
    );
    expect(started).toEqual({
      ok: true,
      sessionId: "0123456789abcdef0123456789abcdef",
      profile: "membase-oauth",
      authorizationUrl:
        "https://api.app.membase.com/oauth/authorize?response_type=code&state=st1",
      redirectUri: "https://holon.example.com/oauth/callback",
      scopes: ["read", "write"],
      expiresAt: "2026-12-31T12:15:00Z",
    });
    expect(requestOf(fetchMock, 1)).toEqual({
      method: "POST",
      url: `${control}/connector-packages/official/membase-mcp/0.1.1/oauth/authorization-code/start`,
      body: {
        profile: "membase-oauth",
        scopes: ["read", "write"],
      },
    });

    const completed = await client.completeConnectorPackageOAuthAuthorizationCodeLogin(
      "official",
      "membase-mcp",
      "0.1.1",
      {
        sessionId: "0123456789abcdef0123456789abcdef",
        profile: "membase-oauth",
        authorizationResponse:
          "https://holon.example.com/oauth/callback?code=abc&state=st1",
      },
    );
    expect(completed).toEqual({
      ok: true,
      profile: "membase-oauth",
      kind: "oauth",
      configured: true,
      scopes: ["read", "write"],
      expiresAt: "2026-12-31T13:00:00Z",
      reloadGeneration: 3,
    });
    expect(requestOf(fetchMock, 2)).toEqual({
      method: "POST",
      url: `${control}/connector-packages/official/membase-mcp/0.1.1/oauth/authorization-code/complete`,
      body: {
        session_id: "0123456789abcdef0123456789abcdef",
        profile: "membase-oauth",
        authorization_response:
          "https://holon.example.com/oauth/callback?code=abc&state=st1",
      },
    });

    await expect(
      client.completeConnectorPackageOAuthAuthorizationCodeLogin(
        "official",
        "membase-mcp",
        "0.1.1",
        {
          sessionId: "0123456789abcdef0123456789abcdef",
          profile: "membase-oauth",
          authorizationResponse:
            "https://holon.example.com/oauth/callback?code=abc&state=wrong",
        },
      ),
    ).rejects.toMatchObject({
      status: 400,
      code: "oauth_state_mismatch",
      message: expect.stringContaining("OAuth callback state does not match the session"),
    });
  });
});
