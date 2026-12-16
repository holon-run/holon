import { describe, expect, it } from "vitest";

import type {
  ConnectorCatalogEntry,
  ConnectorSwitchConfirmations,
  ConnectorSwitchDiff,
  CredentialProfileStatus,
  InstalledConnectorPackage,
} from "../../../runtime/types";
import {
  buildPackageInstanceDefinition,
  buildSwitchRequest,
  canCommitSwitch,
  compatibleBearerProfiles,
  defaultPackageInstanceId,
  emptySwitchConfirmationDraft,
  isSupportedPackageAuth,
  isSwitchPlanStale,
  packageDefinitionOf,
  rollbackTargets,
  switchPlanSnapshot,
  unsupportedSwitchAuthType,
  upgradeTargets,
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
    expect(isSupportedPackageAuth("oauth")).toBe(false);
    expect(isSupportedPackageAuth("apikey")).toBe(false);

    const pkg = installed({ authType: "oauth" });
    const withProfile = buildPackageInstanceDefinition({
      connectorId: "social",
      pkg,
      credentialProfile: "any-profile",
    });
    expect(withProfile.error).toBe(UNSUPPORTED_PACKAGE_AUTH_ERROR);
    expect(withProfile.definition).toBeUndefined();

    // Without any profile the package still never registers as anonymous.
    const anonymousLooking = buildPackageInstanceDefinition({ connectorId: "social", pkg });
    expect(anonymousLooking.error).toBe(UNSUPPORTED_PACKAGE_AUTH_ERROR);
    expect(anonymousLooking.definition).toBeUndefined();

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
    expect(unsupportedSwitchAuthType("oauth", "oauth")).toBe("oauth");
    expect(unsupportedSwitchAuthType("none", "oauth")).toBe("oauth");
    expect(unsupportedSwitchAuthType("oauth", "none")).toBe("oauth");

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
        currentAuthType: "oauth",
        targetAuthType: "oauth",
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
        currentAuthType: "oauth",
        targetAuthType: "oauth",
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
