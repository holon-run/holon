import type {
  ConnectorCatalogEntry,
  ConnectorCatalogVersion,
  ConnectorDefinitionConfig,
  ConnectorPackageSource,
  ConnectorSwitchConfirmations,
  ConnectorSwitchDiff,
  ConnectorSwitchRequest,
  CredentialProfileStatus,
  InstalledConnectorPackage,
} from "../../../runtime/types";
import { validateConnectorId } from "./connector-form-helpers";

export function isAnonymousPackageAuth(authType: string): boolean {
  return authType === "none";
}

/**
 * Transition guard: auth types this GUI can configure and confirm today.
 * Any other auth type must be rejected explicitly instead of silently
 * behaving like an anonymous package.
 */
export const SUPPORTED_PACKAGE_AUTH_TYPES: readonly string[] = ["none", "bearer"];

export function isSupportedPackageAuth(authType: string): boolean {
  return SUPPORTED_PACKAGE_AUTH_TYPES.includes(authType);
}

/** Sentinel error for packages whose auth type the GUI cannot configure yet. */
export const UNSUPPORTED_PACKAGE_AUTH_ERROR = "unsupported_package_auth_type";

/**
 * Transition guard for version switches: both the pinned current version and
 * the selected target must use GUI-configurable auth before a confirming
 * request can be built. Returns the offending auth type, or null when the
 * switch is confirmable. A same-type switch without an authChange is checked
 * the same way; auth types the GUI cannot observe stay backend-authoritative.
 */
export function unsupportedSwitchAuthType(
  currentAuthType: string | null | undefined,
  targetAuthType: string | null | undefined,
): string | null {
  if (currentAuthType && !isSupportedPackageAuth(currentAuthType)) return currentAuthType;
  if (targetAuthType && !isSupportedPackageAuth(targetAuthType)) return targetAuthType;
  return null;
}

export function packageRequiresBearerAuth(authType: string): boolean {
  return authType === "bearer";
}

/** Configured bearer_token profiles a package instance may reference. */
export function compatibleBearerProfiles(
  profiles: readonly CredentialProfileStatus[],
): CredentialProfileStatus[] {
  return profiles.filter((profile) => profile.configured && profile.kind === "bearer_token");
}

export function packageDefinitionOf(
  definition: ConnectorDefinitionConfig | null | undefined,
): { source: ConnectorPackageSource; id: string; version: string } | null {
  if (definition?.transport === "package") {
    return { source: definition.source, id: definition.id, version: definition.version };
  }
  return null;
}

/** Suggest an unused instance id; the host rejects conflicting instances. */
export function defaultPackageInstanceId(
  packageId: string,
  existingConnectorIds: readonly string[],
): string {
  const taken = new Set(existingConnectorIds);
  if (!taken.has(packageId)) return packageId;
  for (let index = 2; index < 100; index += 1) {
    const candidate = `${packageId}-${index}`;
    if (!taken.has(candidate)) return candidate;
  }
  return `${packageId}-${existingConnectorIds.length + 1}`;
}

export interface PackageInstanceBuildResult {
  connectorId: string;
  definition?: ConnectorDefinitionConfig;
  error?: string;
}

/**
 * Build the instance registration definition for an installed package.
 * Installing or registering never grants tools; credentials stay referenced
 * by profile name only, and anonymous packages must not reference a profile.
 */
export function buildPackageInstanceDefinition(input: {
  connectorId: string;
  pkg: Pick<InstalledConnectorPackage, "source" | "id" | "version" | "authType">;
  credentialProfile?: string;
  enabled?: boolean;
  description?: string;
}): PackageInstanceBuildResult {
  const connectorId = input.connectorId.trim();
  const idError = validateConnectorId(connectorId);
  if (idError) return { connectorId, error: idError };
  // Unsupported auth must never fall through as an anonymous registration.
  if (!isSupportedPackageAuth(input.pkg.authType)) {
    return { connectorId, error: UNSUPPORTED_PACKAGE_AUTH_ERROR };
  }
  const profile = (input.credentialProfile ?? "").trim();
  if (packageRequiresBearerAuth(input.pkg.authType) && !profile) {
    return {
      connectorId,
      error: "A bearer token credential profile is required for bearer packages.",
    };
  }
  if (isAnonymousPackageAuth(input.pkg.authType) && profile) {
    return { connectorId, error: "An anonymous package cannot reference a credential profile." };
  }
  const description = input.description?.trim();
  return {
    connectorId,
    definition: {
      transport: "package",
      source: input.pkg.source,
      id: input.pkg.id,
      version: input.pkg.version,
      enabled: input.enabled ?? true,
      ...(description ? { description } : {}),
      ...(profile ? { credential_profile: profile } : {}),
    },
  };
}

function parseSemver(version: string): [number, number, number] | null {
  const parts = version.split(".");
  if (parts.length !== 3 || parts.some((part) => !/^\d+$/.test(part))) return null;
  return [Number(parts[0]), Number(parts[1]), Number(parts[2])];
}

function compareVersions(left: string, right: string): number {
  const l = parseSemver(left);
  const r = parseSemver(right);
  if (l && r) {
    for (let index = 0; index < 3; index += 1) {
      if (l[index] !== r[index]) return l[index] - r[index];
    }
    return 0;
  }
  return left.localeCompare(right);
}

/** Newer catalog versions only; refreshing the catalog never upgrades by itself. */
export function upgradeTargets(
  currentVersion: string,
  catalogEntry: ConnectorCatalogEntry | undefined,
): ConnectorCatalogVersion[] {
  if (!catalogEntry) return [];
  return catalogEntry.versions
    .filter((version) => compareVersions(version.version, currentVersion) > 0)
    .slice()
    .sort((a, b) => compareVersions(b.version, a.version));
}

/** Already installed versions of the same package that can be rolled back to. */
export function rollbackTargets(
  current: { source: string; id: string; version: string } | null,
  packages: readonly InstalledConnectorPackage[],
): InstalledConnectorPackage[] {
  if (!current) return [];
  return packages
    .filter(
      (pkg) =>
        pkg.source === current.source &&
        pkg.id === current.id &&
        pkg.version !== current.version &&
        !pkg.lockError,
    )
    .slice()
    .sort((a, b) => compareVersions(b.version, a.version));
}

export interface SwitchConfirmationDraft {
  confirmTarget: boolean;
  confirmAuth: boolean;
  credentialProfile: string;
  allowedOperations: string[];
}

export function emptySwitchConfirmationDraft(): SwitchConfirmationDraft {
  return { confirmTarget: false, confirmAuth: false, credentialProfile: "", allowedOperations: [] };
}

export interface RequiredSwitchConfirmations {
  target: boolean;
  auth: boolean;
  credential: boolean;
  allowOperations: string[];
}

export function requiredSwitchConfirmations(
  confirmations: ConnectorSwitchConfirmations | null | undefined,
): RequiredSwitchConfirmations {
  return {
    target: confirmations?.target ?? false,
    auth: confirmations?.auth ?? false,
    credential: confirmations?.credential ?? false,
    allowOperations: confirmations?.allowOperations ?? [],
  };
}

export function canCommitSwitch(
  confirmations: ConnectorSwitchConfirmations | null | undefined,
  draft: SwitchConfirmationDraft,
): boolean {
  const required = requiredSwitchConfirmations(confirmations);
  if (required.target && !draft.confirmTarget) return false;
  if (required.auth && !draft.confirmAuth) return false;
  if (required.credential && !draft.credentialProfile.trim()) return false;
  if (required.allowOperations.length > 0) {
    const selected = new Set(draft.allowedOperations);
    if (!required.allowOperations.every((operation) => selected.has(operation))) return false;
  }
  return true;
}

export function buildSwitchRequest(input: {
  targetVersion: string;
  latest?: boolean;
  confirm: boolean;
  diff?: ConnectorSwitchDiff | null;
  confirmations?: ConnectorSwitchConfirmations | null;
  draft: SwitchConfirmationDraft;
  currentAuthType?: string | null;
  targetAuthType?: string | null;
}): ConnectorSwitchRequest | null {
  // A confirming request is never built for auth the GUI cannot confirm;
  // previews stay read-only and unaffected.
  if (input.confirm && unsupportedSwitchAuthType(input.currentAuthType, input.targetAuthType)) {
    return null;
  }
  if (!input.confirm) {
    return { to: input.targetVersion, latest: input.latest ?? false, confirm: false };
  }
  const required = requiredSwitchConfirmations(input.confirmations);
  const request: ConnectorSwitchRequest = {
    to: input.targetVersion,
    latest: input.latest ?? false,
    confirm: true,
    allowOperations: required.allowOperations.filter((operation) =>
      input.draft.allowedOperations.includes(operation),
    ),
  };
  if (required.target) {
    request.confirmTarget = input.diff?.targetChange?.to ?? null;
  }
  if (required.auth) {
    request.confirmAuth = input.diff?.authChange?.to ?? null;
  }
  if (required.credential) {
    request.credential = input.draft.credentialProfile.trim();
  }
  return request;
}

export interface SwitchPlanSnapshot {
  connectorVersion: string;
  credentialProfile: string | null;
  bindingsSignature: string;
}

export function switchBindingsSignature(
  bindings: readonly {
    agentId: string;
    tools: readonly string[];
    events?: readonly { eventName: string }[];
  }[],
): string {
  return bindings
    .map(
      (binding) =>
        `${binding.agentId}|${[...binding.tools].sort().join(",")}|${(binding.events ?? [])
          .map((event) => event.eventName)
          .sort()
          .join(",")}`,
    )
    .sort()
    .join(";");
}

export function switchPlanSnapshot(input: {
  version: string;
  credentialProfile: string | null;
  bindings: readonly {
    agentId: string;
    tools: readonly string[];
    events?: readonly { eventName: string }[];
  }[];
}): SwitchPlanSnapshot {
  return {
    connectorVersion: input.version,
    credentialProfile: input.credentialProfile,
    bindingsSignature: switchBindingsSignature(input.bindings),
  };
}

/** A reviewed plan is stale when the instance moved since it was computed. */
export function isSwitchPlanStale(
  planned: SwitchPlanSnapshot | null,
  current: SwitchPlanSnapshot,
): boolean {
  if (!planned) return false;
  return (
    planned.connectorVersion !== current.connectorVersion ||
    planned.credentialProfile !== current.credentialProfile ||
    planned.bindingsSignature !== current.bindingsSignature
  );
}
