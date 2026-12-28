import type {
  ConnectorCatalogEntry,
  ConnectorCatalogVersion,
  ConnectorDefinitionConfig,
  ConnectorHttpAuth,
  ConnectorPackageSource,
  ConnectorSwitchConfirmations,
  ConnectorSwitchDiff,
  ConnectorSwitchRequest,
  CredentialProfileStatus,
  InstalledConnectorPackage,
  McpPackageSpec,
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
export const SUPPORTED_PACKAGE_AUTH_TYPES: readonly string[] = [
  "none",
  "bearer",
  "oauth",
  "basic",
  "headers",
];

export function isSupportedPackageAuth(authType: string): boolean {
  return SUPPORTED_PACKAGE_AUTH_TYPES.includes(authType);
}

/** Returns true when a package declares the MCP protocol (stdio or streamable_http). */
export function isMcpPackageProtocol(protocol: string | null | undefined): boolean {
  return protocol === "mcp";
}

/** Returns true when a package is an MCP stdio package (local command + allow_launch). */
export function isMcpStdioPackage(pkg: {
  protocol?: string | null;
  transport?: string | null;
  mcp?: unknown;
  remoteMcp?: unknown;
}): boolean {
  if (pkg.protocol !== "mcp") return false;
  if (pkg.transport === "streamable_http" || pkg.remoteMcp) return false;
  return pkg.transport === "stdio" || Boolean(pkg.mcp) || !pkg.transport;
}

/** Returns true when a package is a Remote MCP (Streamable HTTP) package. */
export function isRemoteMcpPackage(pkg: {
  protocol?: string | null;
  transport?: string | null;
  remoteMcp?: unknown;
}): boolean {
  return pkg.protocol === "mcp" && (pkg.transport === "streamable_http" || Boolean(pkg.remoteMcp));
}

export function isGraphqlPackage(protocol: string | null | undefined): boolean {
  return protocol === "graphql";
}

export function isJsonrpcPackage(protocol: string | null | undefined): boolean {
  return protocol === "jsonrpc";
}

export type PackageBranchKind =
  | "openapi3"
  | "mcp_stdio"
  | "mcp_streamable_http"
  | "graphql"
  | "jsonrpc";

export function packageBranchKind(pkg: {
  protocol?: string | null;
  transport?: string | null;
  mcp?: unknown;
  remoteMcp?: unknown;
}): PackageBranchKind {
  if (isRemoteMcpPackage(pkg)) return "mcp_streamable_http";
  if (isMcpStdioPackage(pkg)) return "mcp_stdio";
  if (isGraphqlPackage(pkg.protocol)) return "graphql";
  if (isJsonrpcPackage(pkg.protocol)) return "jsonrpc";
  return "openapi3";
}

/**
 * Host credential profiles compatible with an MCP stdio package's declared
 * credential slots. Mirrors `validate_and_map_mcp_credentials` in the host:
 * OAuth and HTTP-header-bound profiles are excluded; single-slot packages
 * accept a matching field key or a plain secret (`bearer_token` / `api_key`);
 * multi-slot packages require explicit `fields` entries (never legacy `basic`).
 */
export function compatibleMcpProfiles(
  profiles: readonly CredentialProfileStatus[],
  spec: Pick<McpPackageSpec, "credentials"> | null | undefined,
): CredentialProfileStatus[] {
  const slots = spec?.credentials ?? [];
  if (slots.length === 0) return [];
  const requiredNames = slots.filter((slot) => slot.required).map((slot) => slot.name);
  const checkNames = requiredNames.length > 0 ? requiredNames : slots.map((slot) => slot.name);
  return profiles.filter((profile) => {
    if (!profile.configured || profile.hasOauth || profile.headerKeys?.length) {
      return false;
    }
    const keys = profile.fieldKeys ?? [];
    if (slots.length === 1) {
      const slotName = slots[0].name;
      if (keys.includes(slotName)) return true;
      return Boolean(
        profile.hasMaterial &&
          !profile.hasUsername &&
          !profile.hasPassword &&
          keys.length === 0,
      );
    }
    if (profile.hasUsername || profile.hasPassword) return false;
    return checkNames.every((name) => keys.includes(name));
  });
}

/** Initial non-secret config field values for an MCP stdio package form. */
export function initialMcpConfigValues(
  spec: Pick<McpPackageSpec, "config"> | null | undefined,
  existingConfig?: Record<string, string> | null,
): Record<string, string> {
  const result: Record<string, string> = {};
  for (const field of spec?.config ?? []) {
    if (existingConfig && Object.hasOwn(existingConfig, field.name)) {
      result[field.name] = existingConfig[field.name];
    } else if (field.default !== undefined && field.default !== null) {
      result[field.name] = field.default;
    } else {
      result[field.name] = "";
    }
  }
  return result;
}

/**
 * Build the instance registration definition for an installed MCP stdio
 * package. Always saves with `allow_launch: false` so launch approval remains
 * a separate explicit step; credentials stay referenced by profile ID only.
 */
export function buildMcpPackageInstanceDefinition(input: {
  connectorId: string;
  pkg: Pick<InstalledConnectorPackage, "source" | "id" | "version" | "mcp">;
  configValues: Record<string, string>;
  credentialProfile?: string;
  enabled?: boolean;
  description?: string;
}): PackageInstanceBuildResult {
  const connectorId = input.connectorId.trim();
  const idError = validateConnectorId(connectorId);
  if (idError) return { connectorId, error: idError };
  const spec = input.pkg.mcp;
  if (!spec) {
    return { connectorId, error: "Installed MCP package metadata is missing." };
  }
  const profile = (input.credentialProfile ?? "").trim();
  if (spec.credentials.length === 0 && profile) {
    return {
      connectorId,
      error: "This MCP package declares no credential slots and cannot attach a credential profile.",
    };
  }
  const config: Record<string, string> = {};
  for (const field of spec.config) {
    const raw = (input.configValues[field.name] ?? "").trim();
    if (!raw) continue;
    if (field.type === "integer" && !/^-?\d+$/.test(raw)) {
      return { connectorId, error: `Config field '${field.name}' must be an integer.` };
    }
    if (field.type === "boolean" && raw !== "true" && raw !== "false") {
      return { connectorId, error: `Config field '${field.name}' must be 'true' or 'false'.` };
    }
    if (field.type === "enum" && field.values?.length && !field.values.includes(raw)) {
      return {
        connectorId,
        error: `Config field '${field.name}' must be one of: ${field.values.join(", ")}.`,
      };
    }
    config[field.name] = raw;
  }
  const description = input.description?.trim();
  return {
    connectorId,
    definition: {
      transport: "package",
      source: input.pkg.source,
      id: input.pkg.id,
      version: input.pkg.version,
      protocol: "mcp",
      config,
      allow_launch: false,
      enabled: input.enabled ?? true,
      ...(description ? { description } : {}),
      ...(profile ? { credential_profile: profile } : {}),
    },
  };
}

/** Sentinel error for packages whose auth type the GUI cannot configure yet. */
export const UNSUPPORTED_PACKAGE_AUTH_ERROR = "unsupported_package_auth_type";

/** Mirror of the host's package id segment rules; the host stays authoritative. */
export function validateImportPackageId(id: string): string | null {
  const valid =
    id.length > 0 &&
    id.length <= 128 &&
    /^[a-z0-9-]+$/.test(id) &&
    !id.startsWith("-") &&
    !id.endsWith("-") &&
    !id.includes("--");
  return valid ? null : "invalid_import_package_id";
}

/** Mirror of the host's locked MAJOR.MINOR.PATCH rule; the host stays authoritative. */
export function validateImportPackageVersion(version: string): string | null {
  const parts = version.split(".");
  const valid =
    parts.length === 3 &&
    parts.every((part) => part.length > 0 && part.length <= 9 && /^\d+$/.test(part));
  return valid ? null : "invalid_import_package_version";
}

function parseAnonymousHttpUrl(value: string): URL | null {
  if (!value || !/^[\x21-\x7E]+$/.test(value)) return null;
  let parsed: URL;
  try {
    parsed = new URL(value);
  } catch {
    return null;
  }
  const host = parsed.hostname;
  const loopback =
    host === "localhost" ||
    host === "127.0.0.1" ||
    host === "[::1]" ||
    /^127\.\d+\.\d+\.\d+$/.test(host);
  const anonymousHttp =
    (parsed.protocol === "https:" || (parsed.protocol === "http:" && loopback)) &&
    parsed.username === "" &&
    parsed.password === "";
  return anonymousHttp ? parsed : null;
}

/**
 * Package base URL: anonymous HTTPS (or loopback HTTP) with no query or
 * fragment, mirroring the host's `validate_package_target` rule for
 * imported package targets. Client-side pre-check only; the host decides
 * finally.
 */
export function validateImportHttpUrl(value: string): string | null {
  const parsed = parseAnonymousHttpUrl(value);
  return parsed && !parsed.search && !parsed.hash ? null : "invalid_import_url";
}

/**
 * Import (document fetch) URL: anonymous HTTPS (or loopback HTTP) without
 * embedded credentials, mirroring the host's `fetch_anonymous_document`.
 * Query and fragment are allowed — the host uses them only for the one-shot
 * fetch and strips them before anything is persisted. Client-side pre-check
 * only; the host decides finally.
 */
export function validateImportDocumentUrl(value: string): string | null {
  return parseAnonymousHttpUrl(value) ? null : "invalid_import_document_url";
}

/**
 * Build the custom import request from a validated draft, or an error key.
 * Exactly one entrance is sent; the browser file entrance is submitted as
 * the document text because the daemon never receives a browser file path.
 */
export function buildCustomImportRequest(input: {
  id: string;
  version: string;
  baseUrl: string;
  authType: "none" | "bearer";
  entrance: "paste" | "file" | "url";
  document?: string;
  url?: string;
  name?: string;
  summary?: string;
}):
  | {
      id: string;
      version: string;
      baseUrl: string;
      authType: "none" | "bearer";
      entrance: "paste" | "file" | "url";
      document?: string;
      url?: string;
      name?: string;
      summary?: string;
    }
  | { error: string } {
  const id = input.id.trim();
  const version = input.version.trim();
  const baseUrl = input.baseUrl.trim();
  const idError = validateImportPackageId(id);
  if (idError) return { error: idError };
  const versionError = validateImportPackageVersion(version);
  if (versionError) return { error: versionError };
  const baseUrlError = validateImportHttpUrl(baseUrl);
  if (baseUrlError) return { error: baseUrlError };
  if (input.entrance === "url") {
    const url = (input.url ?? "").trim();
    const urlError = validateImportDocumentUrl(url);
    if (urlError) return { error: urlError };
    return {
      id,
      version,
      baseUrl,
      authType: input.authType,
      entrance: "url",
      url,
      ...(input.name?.trim() ? { name: input.name.trim() } : {}),
      ...(input.summary?.trim() ? { summary: input.summary.trim() } : {}),
    };
  }
  const document = input.document ?? "";
  if (!document.trim()) return { error: "import_document_required" };
  return {
    id,
    version,
    baseUrl,
    authType: input.authType,
    entrance: input.entrance,
    // Preserve the document bytes so file/paste match URL and CLI imports.
    document,
    ...(input.name?.trim() ? { name: input.name.trim() } : {}),
    ...(input.summary?.trim() ? { summary: input.summary.trim() } : {}),
  };
}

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

export function packageCredentialFields(authType: string, auth?: ConnectorHttpAuth): string[] {
  if (authType === "basic") return ["username", "password"];
  if (authType === "bearer") return ["token"];
  if (authType !== "headers" || auth?.authType !== "headers") return [];
  const fields = auth.headers.map(({ template }) => /^(?:Bearer )?\{\{([^{}]+)\}\}$/.exec(template)?.[1]);
  return fields.every((field): field is string => !!field) ? fields : [];
}

/**
 * Configured OAuth profiles (host-managed access/refresh token) an OAuth
 * package instance may reference.
 */
export function compatibleOAuthProfiles(
  profiles: readonly CredentialProfileStatus[],
): CredentialProfileStatus[] {
  return profiles.filter(
    (profile) =>
      profile.configured &&
      profile.kind === "oauth" &&
      profile.hasOauth === true &&
      !profile.hasUsername &&
      !profile.hasPassword &&
      !profile.fieldKeys?.length &&
      !profile.headerKeys?.length,
  );
}

export function compatibleHttpProfiles(
  profiles: readonly CredentialProfileStatus[],
  authType: string,
  auth?: ConnectorHttpAuth,
): CredentialProfileStatus[] {
  if (authType === "bearer") return compatibleBearerProfiles(profiles);
  if (authType === "oauth") return compatibleOAuthProfiles(profiles);
  const fields = packageCredentialFields(authType, auth);
  return profiles.filter((profile) => {
    if (!profile.configured || profile.kind !== "api_key" || profile.hasOauth || profile.hasMaterial) return false;
    if (authType === "basic") return profile.hasUsername && profile.hasPassword && !profile.fieldKeys?.length;
    return !profile.hasUsername && !profile.hasPassword && fields.length > 0 &&
      profile.fieldKeys?.length === fields.length && fields.every((key) => profile.fieldKeys?.includes(key));
  });
}

/** Configured token-only bearer_token profiles a package instance may reference. */
export function compatibleBearerProfiles(
  profiles: readonly CredentialProfileStatus[],
): CredentialProfileStatus[] {
  return profiles.filter(
    (profile) =>
      profile.configured &&
      profile.kind === "bearer_token" &&
      !profile.hasOauth &&
      !profile.hasUsername &&
      !profile.hasPassword &&
      !profile.fieldKeys?.length &&
      !profile.headerKeys?.length,
  );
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
 * Build the instance registration definition for an installed remote/HTTP package
 * (OpenAPI 3, Remote MCP Streamable HTTP, GraphQL, or JSON-RPC).
 * Installing or registering never grants tools; credentials stay referenced
 * by profile name only, and anonymous packages must not reference a profile.
 */
export function buildPackageInstanceDefinition(input: {
  connectorId: string;
  pkg: Pick<
    InstalledConnectorPackage,
    "source" | "id" | "version" | "authType" | "httpAuth"
  > &
    Partial<Pick<InstalledConnectorPackage, "protocol" | "transport" | "remoteMcp">>;
  credentialProfile?: string;
  enabled?: boolean;
  description?: string;
}): PackageInstanceBuildResult {
  const connectorId = input.connectorId.trim();
  const idError = validateConnectorId(connectorId);
  if (idError) return { connectorId, error: idError };
  const branch = packageBranchKind(input.pkg);
  const simpleAuthOnly =
    branch === "mcp_streamable_http" || branch === "graphql" || branch === "jsonrpc";
  // Unsupported auth must never fall through as an anonymous registration.
  if (
    !isSupportedPackageAuth(input.pkg.authType) ||
    (simpleAuthOnly &&
      input.pkg.authType !== "none" &&
      input.pkg.authType !== "bearer" &&
      input.pkg.authType !== "oauth") ||
    (input.pkg.authType === "headers" && !packageCredentialFields("headers", input.pkg.httpAuth).length)
  ) {
    return { connectorId, error: UNSUPPORTED_PACKAGE_AUTH_ERROR };
  }
  const profile = (input.credentialProfile ?? "").trim();
  if (!isAnonymousPackageAuth(input.pkg.authType) && !profile) {
    return {
      connectorId,
      error: input.pkg.authType === "bearer"
        ? "A bearer token credential profile is required for bearer packages."
        : `A credential profile is required for ${input.pkg.authType} packages.`,
    };
  }
  if (isAnonymousPackageAuth(input.pkg.authType) && profile) {
    return { connectorId, error: "An anonymous package cannot reference a credential profile." };
  }
  const description = input.description?.trim();
  const protocolField =
    branch === "mcp_streamable_http"
      ? { protocol: "mcp" as const, mcp_transport: "streamable_http" as const }
      : branch === "graphql"
        ? { protocol: "graphql" as const }
        : branch === "jsonrpc"
          ? { protocol: "jsonrpc" as const }
          : {};
  return {
    connectorId,
    definition: {
      transport: "package",
      source: input.pkg.source,
      id: input.pkg.id,
      version: input.pkg.version,
      ...protocolField,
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

/**
 * Locally imported versions of the same package newer than the current one.
 * A custom-source switch never consults the official catalog (host
 * semantics: the target must already be imported), so its upgrade targets
 * come from the local store.
 */
export function localUpgradeTargets(
  current: { source: string; id: string; version: string } | null,
  packages: readonly InstalledConnectorPackage[],
): InstalledConnectorPackage[] {
  if (!current) return [];
  return packages
    .filter(
      (pkg) =>
        pkg.source === current.source &&
        pkg.id === current.id &&
        compareVersions(pkg.version, current.version) > 0 &&
        !pkg.lockError,
    )
    .slice()
    .sort((a, b) => compareVersions(b.version, a.version));
}

/** Already installed versions of the same package that can be rolled back to. */
export function rollbackTargets(
  current: { source: string; id: string; version: string } | null,
  packages: readonly InstalledConnectorPackage[],
): InstalledConnectorPackage[] {
  if (!current) return [];
  // Custom packages roll back to older imported versions only (newer
  // imported versions are offered as upgrades); official packages roll back
  // to any other installed version, mirroring the host.
  const custom = current.source === "custom";
  return packages
    .filter(
      (pkg) =>
        pkg.source === current.source &&
        pkg.id === current.id &&
        (custom
          ? compareVersions(pkg.version, current.version) < 0
          : pkg.version !== current.version) &&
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
  confirmCommand?: boolean;
  confirmPermissions?: boolean;
  confirmCredentials?: boolean;
  confirmBindings?: boolean;
}

export function emptySwitchConfirmationDraft(): SwitchConfirmationDraft {
  return {
    confirmTarget: false,
    confirmAuth: false,
    credentialProfile: "",
    allowedOperations: [],
    confirmCommand: false,
    confirmPermissions: false,
    confirmCredentials: false,
    confirmBindings: false,
  };
}

export interface RequiredSwitchConfirmations {
  target: boolean;
  auth: boolean;
  credential: boolean;
  allowOperations: string[];
  command: boolean;
  permissions: string[];
  credentials: boolean;
  bindings: string[];
}

export function requiredSwitchConfirmations(
  confirmations: ConnectorSwitchConfirmations | null | undefined,
): RequiredSwitchConfirmations {
  return {
    target: confirmations?.target ?? false,
    auth: confirmations?.auth ?? false,
    credential: confirmations?.credential ?? false,
    allowOperations: confirmations?.allowOperations ?? [],
    command: confirmations?.command ?? false,
    permissions: confirmations?.permissions ?? [],
    credentials: confirmations?.credentials ?? false,
    bindings: confirmations?.bindings ?? [],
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
  if (required.command && !draft.confirmCommand) return false;
  if (required.permissions.length > 0 && !draft.confirmPermissions) return false;
  if (required.credentials && !draft.confirmCredentials) return false;
  if (required.bindings.length > 0 && !draft.confirmBindings) return false;
  return true;
}

export function buildSwitchRequest(input: {
  targetVersion: string;
  latest?: boolean;
  confirm: boolean;
  isMcp?: boolean;
  diff?: ConnectorSwitchDiff | null;
  confirmations?: ConnectorSwitchConfirmations | null;
  draft: SwitchConfirmationDraft;
  currentAuthType?: string | null;
  targetAuthType?: string | null;
}): ConnectorSwitchRequest | null {
  // For OpenAPI packages, a confirming request is never built for auth the GUI
  // cannot confirm; previews stay read-only and unaffected.
  if (
    input.confirm &&
    !input.isMcp &&
    unsupportedSwitchAuthType(input.currentAuthType, input.targetAuthType)
  ) {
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
  if (required.command && input.diff?.commandChange) {
    request.confirmCommand = input.diff.commandChange.toCommand;
    request.confirmArgs = input.diff.commandChange.toArgs;
  }
  if (required.permissions.length > 0) {
    request.confirmPermissions = required.permissions;
  }
  if (required.credentials) {
    request.confirmCredentials = true;
  }
  if (required.bindings.length > 0) {
    request.confirmBindings = required.bindings;
  }
  if (
    required.credential ||
    (input.isMcp && input.draft.credentialProfile.trim()) ||
    (!input.isMcp && input.targetAuthType && input.targetAuthType !== "none" && input.draft.credentialProfile.trim())
  ) {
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
