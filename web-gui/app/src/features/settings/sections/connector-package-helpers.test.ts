import { describe, expect, it } from "vitest";

import type {
  ConnectorCatalogEntry,
  ConnectorSwitchConfirmations,
  ConnectorSwitchDiff,
  CredentialProfileStatus,
  InstalledConnectorPackage,
} from "../../../runtime/types";
import {
  buildMcpPackageInstanceDefinition,
  buildPackageInstanceDefinition,
  buildCustomImportRequest,
  validateImportHttpUrl,
  validateImportPackageId,
  validateImportPackageVersion,
  buildSwitchRequest,
  canCommitSwitch,
  compatibleBearerProfiles,
  compatibleHttpProfiles,
  compatibleOAuthProfiles,
  compatibleMcpProfiles,
  defaultPackageInstanceId,
  emptySwitchConfirmationDraft,
  initialMcpConfigValues,
  isMcpPackageProtocol,
  isMcpStdioPackage,
  isRemoteMcpPackage,
  isGraphqlPackage,
  isJsonrpcPackage,
  packageBranchKind,
  isSupportedPackageAuth,
  isSwitchPlanStale,
  localUpgradeTargets,
  packageDefinitionOf,
  rollbackTargets,
  switchPlanSnapshot,
  unsupportedSwitchAuthType,
  upgradeTargets,
  validateImportDocumentUrl,
  UNSUPPORTED_PACKAGE_AUTH_ERROR,
} from "./connector-package-helpers";

const billingCatalogEntry: ConnectorCatalogEntry = {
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
    {
      version: "2.0.0",
      protocol: "openapi3",
      baseUrl: "https://billing-v2.example",
      authType: "bearer",
      capabilities: ["http", "openapi3"],
      operations: [
        { method: "GET", path: "/invoices", operationId: "listInvoices" },
        { method: "POST", path: "/invoices", operationId: "createInvoice" },
      ],
    },
  ],
};

function installed(overrides: Partial<InstalledConnectorPackage> = {}): InstalledConnectorPackage {
  return {
    source: "official",
    id: "billing",
    version: "1.0.0",
    name: "Billing API",
    summary: "Invoices and payments",
    protocol: "openapi3",
    baseUrl: "https://billing.example",
    authType: "bearer",
    capabilities: ["http", "openapi3"],
    files: 3,
    installedAt: "2026-12-15T10:00:00Z",
    lockError: null,
    ...overrides,
  };
}

describe("connector package helpers", () => {
  it("builds package instance definitions with separated configuration and auth", () => {
    const pkg = installed({ authType: "bearer" });
    expect(
      buildPackageInstanceDefinition({ connectorId: "billing", pkg }).error,
    ).toBe("A bearer token credential profile is required for bearer packages.");

    const built = buildPackageInstanceDefinition({
      connectorId: " billing ",
      pkg,
      credentialProfile: " billing-bearer ",
      description: "Billing on v1",
    });
    expect(built.connectorId).toBe("billing");
    expect(built.definition).toEqual({
      transport: "package",
      source: "official",
      id: "billing",
      version: "1.0.0",
      enabled: true,
      description: "Billing on v1",
      credential_profile: "billing-bearer",
    });
    // Registration carries no tool grants or bindings.
    expect(built.definition).not.toHaveProperty("tools");
    expect(built.definition).not.toHaveProperty("bindings");
  });

  it("keeps anonymous packages free of credential profiles", () => {
    const pkg = installed({ authType: "none", id: "public-feed" });
    expect(
      buildPackageInstanceDefinition({
        connectorId: "public-feed",
        pkg,
        credentialProfile: "any-profile",
      }).error,
    ).toBe("An anonymous package cannot reference a credential profile.");

    const built = buildPackageInstanceDefinition({ connectorId: "public-feed", pkg });
    expect(built.definition).toEqual({
      transport: "package",
      source: "official",
      id: "public-feed",
      version: "1.0.0",
      enabled: true,
    });
    expect(built.definition).not.toHaveProperty("credential_profile");
  });

  it("rejects auth types the GUI cannot configure instead of treating them as none", () => {
    expect(isSupportedPackageAuth("none")).toBe(true);
    expect(isSupportedPackageAuth("bearer")).toBe(true);
    expect(isSupportedPackageAuth("oauth")).toBe(true);
    expect(isSupportedPackageAuth("apikey")).toBe(false);

    const pkg = installed({
      protocol: "mcp",
      authType: "oauth",
      capabilities: ["mcp", "mcp-streamable-http"],
      remoteMcp: { transport: "streamable_http", permissions: ["tools"] },
    });
    const withProfile = buildPackageInstanceDefinition({
      connectorId: "social",
      pkg,
      credentialProfile: "any-profile",
    });
    expect(withProfile.error).toBeUndefined();
    expect(withProfile.definition).toBeDefined();

    // A remote MCP oauth package still requires a profile reference.
    const missingProfile = buildPackageInstanceDefinition({ connectorId: "social", pkg });
    expect(missingProfile.error).toBe(
      "A credential profile is required for oauth packages.",
    );
    expect(missingProfile.definition).toBeUndefined();

    expect(
      buildPackageInstanceDefinition({
        connectorId: "social",
        pkg: installed({ authType: "apikey" }),
      }).definition,
    ).toBeUndefined();
  });

  it("rejects invalid connector ids and suggests non-conflicting instance ids", () => {
    expect(buildPackageInstanceDefinition({ connectorId: "  ", pkg: installed() }).error).toBeTruthy();
    expect(defaultPackageInstanceId("billing", [])).toBe("billing");
    expect(defaultPackageInstanceId("billing", ["billing"])).toBe("billing-2");
    expect(defaultPackageInstanceId("billing", ["billing", "billing-2"])).toBe("billing-3");
  });

  it("only offers newer catalog versions for upgrade and installed versions for rollback", () => {
    expect(upgradeTargets("1.0.0", billingCatalogEntry).map((entry) => entry.version)).toEqual([
      "2.0.0",
    ]);
    expect(upgradeTargets("2.0.0", billingCatalogEntry)).toEqual([]);
    expect(upgradeTargets("1.0.0", undefined)).toEqual([]);

    const packages = [
      installed({ version: "1.0.0" }),
      installed({ version: "2.0.0", baseUrl: "https://billing-v2.example" }),
      installed({ version: "3.0.0", lockError: "damaged lock" }),
      installed({ id: "other", version: "1.0.0" }),
      installed({ source: "custom", version: "1.0.0" }),
    ];
    expect(
      rollbackTargets({ source: "official", id: "billing", version: "2.0.0" }, packages).map(
        (pkg) => pkg.version,
      ),
    ).toEqual(["1.0.0"]);
  });

  it("splits custom-source switches between newer and older imported versions", () => {
    const current = { source: "custom", id: "billing", version: "1.0.1" };
    const packages = [
      installed({ source: "custom", version: "1.0.1" }),
      installed({ source: "custom", version: "1.0.2", baseUrl: "https://billing-custom.example" }),
      installed({ source: "custom", version: "1.0.0" }),
      installed({ source: "custom", version: "3.0.0", lockError: "damaged lock" }),
      installed({ source: "official", version: "1.0.2" }),
      installed({ id: "other", source: "custom", version: "9.9.9" }),
    ];
    expect(localUpgradeTargets(current, packages).map((pkg) => pkg.version)).toEqual(["1.0.2"]);
    expect(rollbackTargets(current, packages).map((pkg) => pkg.version)).toEqual(["1.0.0"]);
  });

  it("filters bearer profiles to configured bearer_token entries", () => {
    const profiles: CredentialProfileStatus[] = [
      { profile: "billing-bearer", kind: "bearer_token", configured: true, hasMaterial: true },
      { profile: "draft-bearer", kind: "bearer_token", configured: false },
      { profile: "oauth", kind: "oauth", configured: true },
    ];
    expect(compatibleBearerProfiles(profiles).map((profile) => profile.profile)).toEqual([
      "billing-bearer",
    ]);
  });

  it("filters oauth profiles to configured host-managed OAuth entries", () => {
    const profiles: CredentialProfileStatus[] = [
      { profile: "todoist-oauth", kind: "oauth", configured: true, hasOauth: true },
      { profile: "draft-oauth", kind: "oauth", configured: false, hasOauth: true },
      { profile: "bearer-token", kind: "bearer_token", configured: true, hasMaterial: true },
      { profile: "fielded-oauth", kind: "oauth", configured: true, hasOauth: true, fieldKeys: ["x"] },
    ];
    expect(compatibleOAuthProfiles(profiles).map((profile) => profile.profile)).toEqual([
      "todoist-oauth",
    ]);
    expect(
      compatibleHttpProfiles(profiles, "oauth").map((profile) => profile.profile),
    ).toEqual(["todoist-oauth"]);
  });

  it("requires item-by-item confirmations before a commit request is built", () => {
    const confirmations: ConnectorSwitchConfirmations = {
      target: true,
      auth: true,
      credential: true,
      allowOperations: ["createInvoice", "updateInvoice"],
    };
    const diff: ConnectorSwitchDiff = {
      connectorId: "billing",
      fromVersion: "1.0.0",
      toVersion: "2.0.0",
      targetChange: { from: "https://billing.example", to: "https://billing-v2.example" },
      authChange: { from: "none", to: "bearer" },
      commandChange: null,
      permissionsChange: null,
      credentialSlotsChange: null,
      configChange: null,
      operationsAdded: [{ method: "POST", path: "/invoices" }],
      operationsRemoved: [],
      operationsChanged: [],
      newlyCoveredOperations: ["createInvoice", "updateInvoice"],
      grantsBecomingInert: [],
      bindings: [{ agentId: "*", tools: ["*"], wildcard: true }],
    };

    const draft = emptySwitchConfirmationDraft();
    expect(canCommitSwitch(confirmations, draft)).toBe(false);

    const partial = {
      confirmTarget: true,
      confirmAuth: true,
      credentialProfile: "billing-bearer",
      allowedOperations: ["createInvoice"],
    };
    expect(canCommitSwitch(confirmations, partial)).toBe(false);

    const complete = {
      ...partial,
      allowedOperations: ["updateInvoice", "createInvoice"],
    };
    expect(canCommitSwitch(confirmations, complete)).toBe(true);

    expect(
      buildSwitchRequest({ targetVersion: "2.0.0", confirm: false, draft: complete }),
    ).toEqual({ to: "2.0.0", latest: false, confirm: false });

    expect(
      buildSwitchRequest({
        targetVersion: "2.0.0",
        confirm: true,
        diff,
        confirmations,
        draft: complete,
      }),
    ).toEqual({
      to: "2.0.0",
      latest: false,
      confirm: true,
      confirmTarget: "https://billing-v2.example",
      confirmAuth: "bearer",
      credential: "billing-bearer",
      allowOperations: ["createInvoice", "updateInvoice"],
    });

    // Once a compatible profile exists, a commit never silently swaps it.
    const noCredentialConfirm = buildSwitchRequest({
      targetVersion: "2.0.0",
      confirm: true,
      diff,
      confirmations: { ...confirmations, credential: false },
      draft: complete,
    });
    expect(noCredentialConfirm).not.toBeNull();
    expect(noCredentialConfirm?.credential).toBeUndefined();
  });

  it("never builds a confirming switch request for unsupported auth, with or without an auth change", () => {
    expect(unsupportedSwitchAuthType("none", "bearer")).toBeNull();
    expect(unsupportedSwitchAuthType(null, null)).toBeNull();
    // Same unsupported type on both sides: no authChange, still rejected.
    expect(unsupportedSwitchAuthType("apikey", "apikey")).toBe("apikey");
    expect(unsupportedSwitchAuthType("none", "apikey")).toBe("apikey");
    expect(unsupportedSwitchAuthType("apikey", "none")).toBe("apikey");

    const confirmations: ConnectorSwitchConfirmations = {
      target: true,
      auth: false,
      credential: false,
      allowOperations: [],
    };
    const sameTypeDiff: ConnectorSwitchDiff = {
      connectorId: "social",
      fromVersion: "1.0.0",
      toVersion: "2.0.0",
      targetChange: { from: "https://social.example", to: "https://social-v2.example" },
      authChange: null,
      commandChange: null,
      permissionsChange: null,
      credentialSlotsChange: null,
      configChange: null,
      operationsAdded: [],
      operationsRemoved: [],
      operationsChanged: [],
      newlyCoveredOperations: [],
      grantsBecomingInert: [],
      bindings: [],
    };
    const draft = emptySwitchConfirmationDraft();

    // Previews stay read-only for unsupported auth.
    expect(
      buildSwitchRequest({
        targetVersion: "2.0.0",
        confirm: false,
        draft,
        currentAuthType: "apikey",
        targetAuthType: "apikey",
      }),
    ).toEqual({ to: "2.0.0", latest: false, confirm: false });

    // A confirming request cannot be built, even without an authChange.
    expect(
      buildSwitchRequest({
        targetVersion: "2.0.0",
        confirm: true,
        diff: sameTypeDiff,
        confirmations,
        draft: { ...draft, confirmTarget: true },
        currentAuthType: "apikey",
        targetAuthType: "apikey",
      }),
    ).toBeNull();

    // Supported auth still builds the exact confirming request.
    expect(
      buildSwitchRequest({
        targetVersion: "2.0.0",
        confirm: true,
        diff: sameTypeDiff,
        confirmations,
        draft: { ...draft, confirmTarget: true },
        currentAuthType: "bearer",
        targetAuthType: "none",
      }),
    ).toEqual({
      to: "2.0.0",
      latest: false,
      confirm: true,
      allowOperations: [],
      confirmTarget: "https://social-v2.example",
    });
  });

  it("invalidates a reviewed plan when the instance moved", () => {
    const planned = switchPlanSnapshot({
      version: "1.0.0",
      credentialProfile: "billing-bearer",
      bindings: [{ agentId: "*", tools: ["*"], events: [] }],
    });
    expect(
      isSwitchPlanStale(
        planned,
        switchPlanSnapshot({
          version: "1.0.0",
          credentialProfile: "billing-bearer",
          bindings: [{ agentId: "*", tools: ["*"], events: [] }],
        }),
      ),
    ).toBe(false);
    expect(
      isSwitchPlanStale(
        planned,
        switchPlanSnapshot({
          version: "2.0.0",
          credentialProfile: "billing-bearer",
          bindings: [{ agentId: "*", tools: ["*"], events: [] }],
        }),
      ),
    ).toBe(true);
    expect(
      isSwitchPlanStale(
        planned,
        switchPlanSnapshot({
          version: "1.0.0",
          credentialProfile: null,
          bindings: [{ agentId: "*", tools: ["*"], events: [] }],
        }),
      ),
    ).toBe(true);
    expect(
      isSwitchPlanStale(
        planned,
        switchPlanSnapshot({
          version: "1.0.0",
          credentialProfile: "billing-bearer",
          bindings: [
            { agentId: "*", tools: ["*"], events: [] },
            { agentId: "code-reviewer", tools: ["listInvoices"], events: [] },
          ],
        }),
      ),
    ).toBe(true);
  });

  it("extracts package references only from package-backed definitions", () => {
    expect(
      packageDefinitionOf({
        transport: "package",
        source: "official",
        id: "billing",
        version: "1.0.0",
        enabled: true,
      }),
    ).toEqual({ source: "official", id: "billing", version: "1.0.0" });
    expect(
      packageDefinitionOf({ transport: "openapi", url: "https://billing.example", enabled: true }),
    ).toBeNull();
    expect(packageDefinitionOf(null)).toBeNull();
  });
});

describe("custom import helpers", () => {
  function importError(result: ReturnType<typeof buildCustomImportRequest>): string | null {
    return "error" in result ? result.error : null;
  }

  it("mirrors the host's package id segment rules", () => {
    expect(validateImportPackageId("billing")).toBeNull();
    expect(validateImportPackageId("billing-v2")).toBeNull();
    expect(validateImportPackageId("billing2")).toBeNull();
    expect(validateImportPackageId("")).toBe("invalid_import_package_id");
    expect(validateImportPackageId("Billing")).toBe("invalid_import_package_id");
    expect(validateImportPackageId("-billing")).toBe("invalid_import_package_id");
    expect(validateImportPackageId("billing-")).toBe("invalid_import_package_id");
    expect(validateImportPackageId("billing--v2")).toBe("invalid_import_package_id");
    expect(validateImportPackageId("billing.v2")).toBe("invalid_import_package_id");
    expect(validateImportPackageId("b".repeat(129))).toBe("invalid_import_package_id");
  });

  it("mirrors the host's locked MAJOR.MINOR.PATCH version rule", () => {
    expect(validateImportPackageVersion("1.0.0")).toBeNull();
    expect(validateImportPackageVersion("10.20.30")).toBeNull();
    expect(validateImportPackageVersion("1.0")).toBe("invalid_import_package_version");
    expect(validateImportPackageVersion("1.0.0.0")).toBe("invalid_import_package_version");
    expect(validateImportPackageVersion("1.0.x")).toBe("invalid_import_package_version");
    expect(validateImportPackageVersion("v1.0.0")).toBe("invalid_import_package_version");
    expect(validateImportPackageVersion("1.0.1234567890")).toBe("invalid_import_package_version");
  });

  it("accepts only anonymous HTTPS or loopback HTTP targets without query or fragment", () => {
    expect(validateImportHttpUrl("https://billing.example")).toBeNull();
    expect(validateImportHttpUrl("https://billing.example/invoices")).toBeNull();
    expect(validateImportHttpUrl("http://127.0.0.1:8080/openapi.json")).toBeNull();
    expect(validateImportHttpUrl("http://localhost:8080/openapi.json")).toBeNull();
    expect(validateImportHttpUrl("http://billing.example")).toBe("invalid_import_url");
    expect(validateImportHttpUrl("https://user:pass@billing.example")).toBe("invalid_import_url");
    expect(validateImportHttpUrl("https://billing.example?token=1")).toBe("invalid_import_url");
    expect(validateImportHttpUrl("https://billing.example#section")).toBe("invalid_import_url");
    expect(validateImportHttpUrl("ftp://billing.example")).toBe("invalid_import_url");
    expect(validateImportHttpUrl("not a url")).toBe("invalid_import_url");
    expect(validateImportHttpUrl("")).toBe("invalid_import_url");
  });

  it("allows query and fragment on import document URLs while base URLs stay strict", () => {
    expect(validateImportDocumentUrl("https://cdn.example/billing.json?token=1#section")).toBeNull();
    expect(validateImportDocumentUrl("http://127.0.0.1:8080/openapi.json?refresh=1")).toBeNull();
    expect(validateImportDocumentUrl("http://localhost:8080/openapi.json#x")).toBeNull();
    expect(validateImportDocumentUrl("http://billing.example/doc.json")).toBe(
      "invalid_import_document_url",
    );
    expect(validateImportDocumentUrl("https://user:pass@billing.example")).toBe(
      "invalid_import_document_url",
    );
    expect(validateImportDocumentUrl("not a url")).toBe("invalid_import_document_url");
    expect(validateImportDocumentUrl("")).toBe("invalid_import_document_url");
    // Base URLs keep rejecting query and fragment, mirroring the host.
    expect(validateImportHttpUrl("https://billing.example?token=1")).toBe("invalid_import_url");
    expect(validateImportHttpUrl("https://billing.example#section")).toBe("invalid_import_url");
  });

  it("builds a paste import with trimmed fields and defaults", () => {
    const built = buildCustomImportRequest({
      id: " billing ",
      version: "1.0.0",
      baseUrl: "https://billing.example",
      authType: "none",
      entrance: "paste",
      document: '{ "openapi": "3.0.0" }',
      name: "  ",
      summary: " Invoices ",
    });
    expect(built).toEqual({
      id: "billing",
      version: "1.0.0",
      baseUrl: "https://billing.example",
      authType: "none",
      entrance: "paste",
      document: '{ "openapi": "3.0.0" }',
      summary: "Invoices",
    });
  });

  it("builds a URL import and rejects an invalid import URL", () => {
    expect(
      buildCustomImportRequest({
        id: "billing",
        version: "1.0.0",
        baseUrl: "https://billing.example",
        authType: "bearer",
        entrance: "url",
        url: "https://cdn.example/billing.json",
      }),
    ).toEqual({
      id: "billing",
      version: "1.0.0",
      baseUrl: "https://billing.example",
      authType: "bearer",
      entrance: "url",
      url: "https://cdn.example/billing.json",
    });
    expect(
      buildCustomImportRequest({
        id: "billing",
        version: "1.0.0",
        baseUrl: "https://billing.example",
        authType: "bearer",
        entrance: "url",
        url: "https://cdn.example/billing.json?token=1#section",
      }),
    ).toEqual({
      id: "billing",
      version: "1.0.0",
      baseUrl: "https://billing.example",
      authType: "bearer",
      entrance: "url",
      url: "https://cdn.example/billing.json?token=1#section",
    });
    expect(
      importError(
        buildCustomImportRequest({
          id: "billing",
          version: "1.0.0",
          baseUrl: "https://billing.example",
          authType: "none",
          entrance: "url",
          url: "http://billing.example/doc.json",
        }),
      ),
    ).toBe("invalid_import_document_url");
  });

  it("sends file and paste documents verbatim so trailing newlines match URL and CLI imports", () => {
    const sourceDocument = 'openapi: 3.0.0\ninfo:\n  title: Billing API\n  version: "1.0.0"\n';
    const expected = {
      id: "billing",
      version: "1.0.0",
      baseUrl: "https://billing.example",
      authType: "none" as const,
      document: sourceDocument,
    };
    for (const entrance of ["file", "paste"] as const) {
      expect(
        buildCustomImportRequest({
          id: "billing",
          version: "1.0.0",
          baseUrl: "https://billing.example",
          authType: "none",
          entrance,
          document: sourceDocument,
        }),
      ).toEqual({ ...expected, entrance });
    }
  });

  it("requires non-whitespace document text for paste and file entrances", () => {
    for (const document of ["", " \n\t\n"]) {
      for (const entrance of ["file", "paste"] as const) {
        expect(
          importError(
            buildCustomImportRequest({
              id: "billing",
              version: "1.0.0",
              baseUrl: "https://billing.example",
              authType: "none",
              entrance,
              document,
            }),
          ),
        ).toBe("import_document_required");
      }
    }
  });

  it("identifies MCP stdio packages and matches compatible credentials without reading legacy basic profiles", () => {
    expect(isMcpPackageProtocol("mcp")).toBe(true);
    expect(isMcpPackageProtocol("openapi3")).toBe(false);
    expect(isMcpPackageProtocol(null)).toBe(false);
    expect(isMcpPackageProtocol(undefined)).toBe(false);

    const profiles: CredentialProfileStatus[] = [
      { profile: "gh-bearer", kind: "bearer_token", configured: true, hasMaterial: true },
      {
        profile: "email-basic-legacy",
        kind: "api_key",
        configured: true,
        hasUsername: true,
        hasPassword: true,
      },
      {
        profile: "email-fields",
        kind: "api_key",
        configured: true,
        fieldKeys: ["emailUsername", "emailPassword"],
      },
      {
        profile: "oauth-prof",
        kind: "oauth2",
        configured: true,
        hasOauth: true,
        hasMaterial: true,
      },
      {
        profile: "http-header-prof",
        kind: "api_key",
        configured: true,
        hasMaterial: true,
        headerKeys: ["X-Api-Key"],
      },
    ];

    expect(
      compatibleMcpProfiles(profiles, {
        credentials: [{ name: "botToken", sensitive: true, env: "TELEGRAM_BOT_TOKEN", required: true }],
      }).map((p) => p.profile),
    ).toEqual(["gh-bearer"]);

    expect(
      compatibleMcpProfiles(profiles, {
        credentials: [
          { name: "emailUsername", sensitive: true, env: "EMAIL_USERNAME", required: true },
          { name: "emailPassword", sensitive: true, env: "EMAIL_PASSWORD", required: true },
        ],
      }).map((p) => p.profile),
    ).toEqual(["email-fields"]);
  });

  it("validates typed MCP config fields and always saves with allow_launch=false", () => {
    const emailPkg = {
      source: "official" as const,
      id: "agentinbox-email-mcp",
      version: "0.1.0",
      mcp: {
        transport: "stdio",
        command: "npx",
        args: ["-y", "@holon-run/agentinbox-plugin-email@0.1.0"],
        config: [
          {
            name: "emailProvider",
            type: "enum" as const,
            env: "EMAIL_PROVIDER",
            required: true,
            values: ["imap"],
            default: "imap",
          },
          { name: "imapHost", type: "string" as const, env: "EMAIL_IMAP_HOST", required: true },
          {
            name: "imapPort",
            type: "integer" as const,
            env: "EMAIL_IMAP_PORT",
            required: false,
            default: "993",
          },
        ],
        credentials: [
          { name: "emailUsername", sensitive: true, env: "EMAIL_USERNAME", required: true },
          { name: "emailPassword", sensitive: true, env: "EMAIL_PASSWORD", required: true },
        ],
        permissions: ["tools" as const],
      },
    };

    expect(initialMcpConfigValues(emailPkg.mcp)).toEqual({
      emailProvider: "imap",
      imapHost: "",
      imapPort: "993",
    });

    expect(
      buildMcpPackageInstanceDefinition({
        connectorId: "email-official",
        pkg: emailPkg,
        configValues: { emailProvider: "jmap", imapHost: "imap.example.test", imapPort: "993" },
      }).error,
    ).toContain("emailProvider");
    expect(
      buildMcpPackageInstanceDefinition({
        connectorId: "email-official",
        pkg: emailPkg,
        configValues: { emailProvider: "imap", imapHost: "imap.example.test", imapPort: "abc" },
      }).error,
    ).toContain("imapPort");

    const built = buildMcpPackageInstanceDefinition({
      connectorId: "email-official",
      pkg: emailPkg,
      configValues: { emailProvider: "imap", imapHost: "imap.example.test", imapPort: "993" },
      credentialProfile: "email-fields",
    });
    expect(built.error).toBeUndefined();
    expect(built.definition).toEqual({
      transport: "package",
      source: "official",
      id: "agentinbox-email-mcp",
      version: "0.1.0",
      protocol: "mcp",
      config: { emailProvider: "imap", imapHost: "imap.example.test", imapPort: "993" },
      allow_launch: false,
      enabled: true,
      credential_profile: "email-fields",
    });
  });

  it("gates and builds MCP version switch confirmations accurately", () => {
    const confirmations: ConnectorSwitchConfirmations = {
      target: false,
      auth: false,
      credential: false,
      allowOperations: [],
      command: true,
      permissions: ["tools", "resources"],
      credentials: true,
      bindings: ["default"],
    };
    const empty = emptySwitchConfirmationDraft();
    expect(canCommitSwitch(confirmations, empty)).toBe(false);
    const confirmed = {
      ...empty,
      confirmCommand: true,
      confirmPermissions: true,
      confirmCredentials: true,
      confirmBindings: true,
    };
    expect(canCommitSwitch(confirmations, confirmed)).toBe(true);
    const req = buildSwitchRequest({
      targetVersion: "0.2.0",
      confirm: true,
      isMcp: true,
      confirmations,
      draft: confirmed,
      diff: {
        connectorId: "gh",
        fromVersion: "0.1.0",
        toVersion: "0.2.0",
        targetChange: null,
        authChange: null,
        commandChange: {
          fromCommand: "npx",
          fromArgs: ["-y", "@holon-run/agentinbox-plugin-github@0.1.0"],
          toCommand: "npx",
          toArgs: ["-y", "@holon-run/agentinbox-plugin-github@0.2.0"],
        },
        permissionsChange: null,
        credentialSlotsChange: null,
        configChange: null,
        operationsAdded: [],
        operationsRemoved: [],
        operationsChanged: [],
        newlyCoveredOperations: [],
        grantsBecomingInert: [],
        bindings: [],
      },
    });
    expect(req).toMatchObject({
      to: "0.2.0",
      confirm: true,
      confirmCommand: "npx",
      confirmArgs: ["-y", "@holon-run/agentinbox-plugin-github@0.2.0"],
      confirmPermissions: ["tools", "resources"],
      confirmCredentials: true,
      confirmBindings: ["default"],
    });
  });

  it("distinguishes Remote MCP, GraphQL, and JSON-RPC package branches and builds accurate definitions", () => {
    const remoteMcp = installed({
      id: "demo-remote-mcp",
      protocol: "mcp",
      transport: "streamable_http",
      baseUrl: "https://mcp.example.com/v1/mcp",
      authType: "bearer",
      capabilities: ["mcp", "mcp-streamable-http"],
      remoteMcp: { transport: "streamable_http", permissions: ["tools"] },
    });
    const graphql = installed({
      id: "demo-graphql",
      protocol: "graphql",
      baseUrl: "https://api.example.com/graphql",
      authType: "none",
      capabilities: ["http", "graphql"],
    });
    const jsonrpc = installed({
      id: "demo-jsonrpc",
      protocol: "jsonrpc",
      baseUrl: "https://rpc.example.com/v2/rpc",
      apiSchema: "openrpc.json",
      authType: "bearer",
      capabilities: ["http", "jsonrpc"],
    });

    expect(isRemoteMcpPackage(remoteMcp)).toBe(true);
    expect(isMcpStdioPackage(remoteMcp)).toBe(false);
    expect(packageBranchKind(remoteMcp)).toBe("mcp_streamable_http");
    expect(isGraphqlPackage(graphql.protocol)).toBe(true);
    expect(packageBranchKind(graphql)).toBe("graphql");
    expect(isJsonrpcPackage(jsonrpc.protocol)).toBe(true);
    expect(packageBranchKind(jsonrpc)).toBe("jsonrpc");

    const remoteBuilt = buildPackageInstanceDefinition({
      connectorId: "remote-mcp-inst",
      pkg: remoteMcp,
      credentialProfile: "remote-bearer",
    });
    expect(remoteBuilt.error).toBeUndefined();
    expect(remoteBuilt.definition).toEqual({
      transport: "package",
      source: "official",
      id: "demo-remote-mcp",
      version: "1.0.0",
      protocol: "mcp",
      mcp_transport: "streamable_http",
      enabled: true,
      credential_profile: "remote-bearer",
    });
    expect(remoteBuilt.definition).not.toHaveProperty("allow_launch");
    expect(remoteBuilt.definition).not.toHaveProperty("config");

    const gqlBuilt = buildPackageInstanceDefinition({
      connectorId: "gql-inst",
      pkg: graphql,
    });
    expect(gqlBuilt.error).toBeUndefined();
    expect(gqlBuilt.definition).toEqual({
      transport: "package",
      source: "official",
      id: "demo-graphql",
      version: "1.0.0",
      protocol: "graphql",
      enabled: true,
    });

    const rpcBuilt = buildPackageInstanceDefinition({
      connectorId: "rpc-inst",
      pkg: jsonrpc,
      credentialProfile: "rpc-bearer",
    });
    expect(rpcBuilt.error).toBeUndefined();
    expect(rpcBuilt.definition).toEqual({
      transport: "package",
      source: "official",
      id: "demo-jsonrpc",
      version: "1.0.0",
      protocol: "jsonrpc",
      enabled: true,
      credential_profile: "rpc-bearer",
    });

    // Reject basic/headers auth on the three new protocols.
    expect(
      buildPackageInstanceDefinition({
        connectorId: "bad-gql",
        pkg: installed({ protocol: "graphql", authType: "basic" }),
        credentialProfile: "some-basic",
      }).error,
    ).toBeTruthy();

    // Dynamic remote switches gate on bindings confirmation and snapshot toolsUnknown/schemaChange.
    const dynamicConfirmations: ConnectorSwitchConfirmations = {
      target: true,
      auth: false,
      credential: false,
      allowOperations: [],
      bindings: ["agent-a", "agent-b"],
    };
    const draft = emptySwitchConfirmationDraft();
    expect(canCommitSwitch(dynamicConfirmations, draft)).toBe(false);
    expect(
      canCommitSwitch(dynamicConfirmations, {
        ...draft,
        confirmTarget: true,
        confirmBindings: false,
      }),
    ).toBe(false);
    expect(
      canCommitSwitch(dynamicConfirmations, {
        ...draft,
        confirmTarget: true,
        confirmBindings: true,
      }),
    ).toBe(true);

    const diffBase: ConnectorSwitchDiff = {
      connectorId: "gql-inst",
      fromVersion: "1.0.0",
      toVersion: "2.0.0",
      targetChange: { from: "https://api.example.com/graphql", to: "https://api.example.com/v2/graphql" },
      authChange: null,
      commandChange: null,
      permissionsChange: null,
      credentialSlotsChange: null,
      configChange: null,
      toolsUnknown: true,
      schemaChange: null,
      operationsAdded: [],
      operationsRemoved: [],
      operationsChanged: [],
      newlyCoveredOperations: [],
      grantsBecomingInert: [],
      bindings: [{ agentId: "agent-a", tools: ["*"], wildcard: true }],
    };
    const switchReq = buildSwitchRequest({
      targetVersion: "2.0.0",
      confirm: true,
      confirmations: dynamicConfirmations,
      draft: { ...draft, confirmTarget: true, confirmBindings: true },
      diff: diffBase,
    });
    expect(switchReq).toMatchObject({
      to: "2.0.0",
      confirm: true,
      confirmTarget: "https://api.example.com/v2/graphql",
      confirmBindings: ["agent-a", "agent-b"],
    });
    expect(
      isSwitchPlanStale(
        switchPlanSnapshot({ version: "1.0.0", credentialProfile: "tok", bindings: [] }),
        switchPlanSnapshot({ version: "1.0.0", credentialProfile: "tok-2", bindings: [] }),
      ),
    ).toBe(true);
  });
});
