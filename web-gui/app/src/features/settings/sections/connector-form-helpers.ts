import type {
  ConnectorDefinitionConfig,
  ConnectorSessionScope,
  ConnectorTransportKind,
  SetCredentialOptions,
} from "../../../runtime/types";

export type { ConnectorTransportKind };

export interface KeyValueRow {
  key: string;
  value: string;
}

export interface ConnectorFormDraft {
  connectorId: string;
  enabled: boolean;
  description: string;
  transport: ConnectorTransportKind;
  program: string;
  argsText: string;
  url: string;
  schemaUrl: string;
  headers: KeyValueRow[];
  credentialProfile: string;
  env: KeyValueRow[];
  minPollIntervalMs: string;
  connectTimeoutMs: string;
  requestTimeoutMs: string;
  closeTimeoutMs: string;
  idleTtlSecs: string;
  sessionScope: "" | ConnectorSessionScope;
  pollScope: "" | ConnectorSessionScope;
  exclusiveKeysText: string;
}

export const CONNECTOR_TRANSPORT_KINDS: ConnectorTransportKind[] = [
  "stdio",
  "streamable_http",
  "openapi",
  "graphql",
  "jsonrpc",
];

export function isMcpTransport(transport: ConnectorTransportKind): boolean {
  return transport === "stdio" || transport === "streamable_http";
}

export function emptyConnectorDraft(transport: ConnectorTransportKind = "stdio"): ConnectorFormDraft {
  return {
    connectorId: "",
    enabled: true,
    description: "",
    transport,
    program: "",
    argsText: "",
    url: "",
    schemaUrl: "",
    headers: [],
    credentialProfile: "",
    env: [],
    minPollIntervalMs: "",
    connectTimeoutMs: "",
    requestTimeoutMs: "",
    closeTimeoutMs: "",
    idleTtlSecs: "",
    sessionScope: "",
    pollScope: "",
    exclusiveKeysText: "",
  };
}

export function draftFromConnectorDefinition(
  connectorId: string,
  definition: ConnectorDefinitionConfig,
): ConnectorFormDraft {
  const base = emptyConnectorDraft(
    definition.transport === "package" ? "openapi" : definition.transport,
  );
  base.connectorId = connectorId;
  base.enabled = definition.enabled;
  base.description = definition.description ?? "";
  base.credentialProfile = definition.credential_profile ?? "";
  base.env = mapToKeyValueRows(definition.env);
  base.minPollIntervalMs = definition.min_poll_interval_ms != null ? String(definition.min_poll_interval_ms) : "";
  base.connectTimeoutMs = definition.connect_timeout_ms != null ? String(definition.connect_timeout_ms) : "";
  base.requestTimeoutMs = definition.request_timeout_ms != null ? String(definition.request_timeout_ms) : "";
  base.closeTimeoutMs = definition.close_timeout_ms != null ? String(definition.close_timeout_ms) : "";
  base.idleTtlSecs = definition.idle_ttl_secs != null ? String(definition.idle_ttl_secs) : "";
  base.sessionScope = definition.session_scope ?? "";
  base.pollScope = definition.poll_scope ?? "";
  base.exclusiveKeysText = (definition.exclusive_keys ?? []).join(", ");

  switch (definition.transport) {
    case "stdio":
      base.program = definition.program;
      base.argsText = (definition.args ?? []).join("\n");
      break;
    case "streamable_http":
    case "graphql":
      base.url = definition.url;
      break;
    case "openapi":
      base.url = definition.url;
      base.schemaUrl = definition.schema_url ?? "";
      base.headers = mapToKeyValueRows(definition.headers);
      break;
    case "jsonrpc":
      base.url = definition.url;
      base.schemaUrl = definition.schema_url ?? "";
      break;
    case "package":
      // Package-backed instances switch versions through the catalog and
      // version manager, never through the manual definition editor.
      break;
  }
  return base;
}

export function mapToKeyValueRows(record?: Record<string, string> | null): KeyValueRow[] {
  if (!record) return [];
  return Object.entries(record).map(([key, value]) => ({ key, value }));
}

export function keyValueRowsToRecord(
  rows: KeyValueRow[],
  label: string,
): { record: Record<string, string>; error?: string } {
  const record: Record<string, string> = {};
  for (const row of rows) {
    const key = row.key.trim();
    const value = row.value;
    if (!key && !value.trim()) continue;
    if (!key) {
      return { record, error: `${label} key must not be empty.` };
    }
    if (key in record) {
      return { record, error: `Duplicate ${label} key "${key}".` };
    }
    record[key] = value;
  }
  return { record };
}

export function parseOptionalPositiveInt(
  raw: string,
  label: string,
): { value?: number; error?: string } {
  const trimmed = raw.trim();
  if (!trimmed) return {};
  const parsed = Number(trimmed);
  if (!Number.isInteger(parsed) || parsed < 0) {
    return { error: `${label} must be a non-negative integer.` };
  }
  return { value: parsed };
}

export function validateConnectorId(raw: string): string | undefined {
  const trimmed = raw.trim();
  if (!trimmed) return "Connector ID is required.";
  if (trimmed.length > 128 || trimmed === "." || trimmed === "..") {
    return "Connector ID is invalid.";
  }
  if (/[\s\u0000-\u001f\u007f]/.test(trimmed)) {
    return "Connector ID cannot contain whitespace or control characters.";
  }
  return undefined;
}

export function buildConnectorDefinitionFromDraft(
  draft: ConnectorFormDraft,
): { connectorId: string; definition?: ConnectorDefinitionConfig; error?: string } {
  const connectorId = draft.connectorId.trim();
  const idError = validateConnectorId(connectorId);
  if (idError) return { connectorId, error: idError };

  const minPoll = parseOptionalPositiveInt(draft.minPollIntervalMs, "Min poll interval");
  if (minPoll.error) return { connectorId, error: minPoll.error };
  const connectTimeout = parseOptionalPositiveInt(draft.connectTimeoutMs, "Connect timeout");
  if (connectTimeout.error) return { connectorId, error: connectTimeout.error };
  const requestTimeout = parseOptionalPositiveInt(draft.requestTimeoutMs, "Request timeout");
  if (requestTimeout.error) return { connectorId, error: requestTimeout.error };
  const closeTimeout = parseOptionalPositiveInt(draft.closeTimeoutMs, "Close timeout");
  if (closeTimeout.error) return { connectorId, error: closeTimeout.error };

  const mcp = isMcpTransport(draft.transport);
  const idleTtl = mcp ? parseOptionalPositiveInt(draft.idleTtlSecs, "Idle TTL") : {};
  if (idleTtl.error) return { connectorId, error: idleTtl.error };

  const envParsed = mcp ? keyValueRowsToRecord(draft.env, "Environment variable") : { record: {} };
  if (envParsed.error) return { connectorId, error: envParsed.error };

  const headersParsed =
    draft.transport === "openapi"
      ? keyValueRowsToRecord(draft.headers, "Header")
      : { record: {} };
  if (headersParsed.error) return { connectorId, error: headersParsed.error };

  const description = draft.description.trim() || undefined;
  const credentialProfile = draft.credentialProfile.trim() || undefined;
  const exclusiveKeys = mcp
    ? draft.exclusiveKeysText
        .split(",")
        .map((item) => item.trim())
        .filter(Boolean)
    : [];

  const common = {
    enabled: draft.enabled,
    ...(description ? { description } : {}),
    ...(credentialProfile ? { credential_profile: credentialProfile } : {}),
    ...(mcp && Object.keys(envParsed.record).length > 0 ? { env: envParsed.record } : {}),
    ...(minPoll.value !== undefined ? { min_poll_interval_ms: minPoll.value } : {}),
    ...(connectTimeout.value !== undefined ? { connect_timeout_ms: connectTimeout.value } : {}),
    ...(requestTimeout.value !== undefined ? { request_timeout_ms: requestTimeout.value } : {}),
    ...(closeTimeout.value !== undefined ? { close_timeout_ms: closeTimeout.value } : {}),
    ...(mcp && idleTtl.value !== undefined ? { idle_ttl_secs: idleTtl.value } : {}),
    ...(mcp && draft.sessionScope ? { session_scope: draft.sessionScope } : {}),
    ...(mcp && draft.pollScope ? { poll_scope: draft.pollScope } : {}),
    ...(mcp && exclusiveKeys.length > 0 ? { exclusive_keys: exclusiveKeys } : {}),
  };

  if (draft.transport === "stdio") {
    const program = draft.program.trim();
    if (!program) return { connectorId, error: "Program command is required for MCP stdio." };
    const args = draft.argsText
      .split(/\r?\n/)
      .map((line) => line.trim())
      .filter(Boolean);
    return {
      connectorId,
      definition: {
        transport: "stdio",
        program,
        ...(args.length > 0 ? { args } : {}),
        ...common,
      },
    };
  }

  const url = draft.url.trim();
  if (!/^https?:\/\/\S+$/i.test(url)) {
    return { connectorId, error: "A valid http:// or https:// URL is required." };
  }
  const schemaUrl = draft.schemaUrl.trim() || undefined;
  if (schemaUrl && !/^https?:\/\/\S+$/i.test(schemaUrl)) {
    return { connectorId, error: "Schema URL must be a valid http:// or https:// URL." };
  }

  switch (draft.transport) {
    case "streamable_http":
      return { connectorId, definition: { transport: "streamable_http", url, ...common } };
    case "graphql":
      return { connectorId, definition: { transport: "graphql", url, ...common } };
    case "jsonrpc":
      return {
        connectorId,
        definition: {
          transport: "jsonrpc",
          url,
          ...(schemaUrl ? { schema_url: schemaUrl } : {}),
          ...common,
        },
      };
    case "openapi":
      return {
        connectorId,
        definition: {
          transport: "openapi",
          url,
          ...(schemaUrl ? { schema_url: schemaUrl } : {}),
          ...(Object.keys(headersParsed.record).length > 0 ? { headers: headersParsed.record } : {}),
          ...common,
        },
      };
  }
}

export type CredentialDraftMode = "secret" | "basic" | "fields" | "headers";

export interface CredentialFormDraft {
  profile: string;
  kind: "api_key" | "bearer_token" | "session_token";
  mode: CredentialDraftMode;
  material: string;
  username: string;
  password: string;
  fields: KeyValueRow[];
  headers: KeyValueRow[];
}

export function emptyCredentialDraft(
  overrides: Partial<CredentialFormDraft> = {},
): CredentialFormDraft {
  return {
    profile: "",
    kind: "bearer_token",
    mode: "secret",
    material: "",
    username: "",
    password: "",
    fields: [{ key: "", value: "" }],
    headers: [{ key: "", value: "" }],
    ...overrides,
  };
}

export function buildCredentialSubmitPayload(draft: CredentialFormDraft): {
  profile: string;
  kind: string;
  material: string;
  options?: SetCredentialOptions;
  error?: string;
} {
  const profile = draft.profile.trim();
  if (!profile) {
    return { profile, kind: draft.kind, material: "", error: "Credential profile ID is required." };
  }
  if (/[\u0000-\u001f\u007f]/.test(profile)) {
    return { profile, kind: draft.kind, material: "", error: "Credential profile ID contains control characters." };
  }
  if (draft.mode === "secret") {
    const material = draft.material.trim();
    if (!material) {
      return { profile, kind: draft.kind, material: "", error: "Secret value is required." };
    }
    return { profile, kind: draft.kind, material };
  }
  if (draft.mode === "basic") {
    const username = draft.username.trim();
    const password = draft.password;
    if (!username && !password.trim()) {
      return { profile, kind: draft.kind, material: "", error: "Username or password is required." };
    }
    return {
      profile,
      kind: draft.kind,
      material: "",
      options: {
        ...(username ? { username } : {}),
        ...(password ? { password } : {}),
      },
    };
  }
  if (draft.mode === "fields") {
    const parsed = keyValueRowsToRecord(draft.fields, "Field");
    if (parsed.error) return { profile, kind: draft.kind, material: "", error: parsed.error };
    if (Object.keys(parsed.record).length === 0) {
      return { profile, kind: draft.kind, material: "", error: "Add at least one credential field." };
    }
    return { profile, kind: draft.kind, material: "", options: { fields: parsed.record } };
  }
  const parsed = keyValueRowsToRecord(draft.headers, "Header");
  if (parsed.error) return { profile, kind: draft.kind, material: "", error: parsed.error };
  if (Object.keys(parsed.record).length === 0) {
    return { profile, kind: draft.kind, material: "", error: "Add at least one HTTP header." };
  }
  return {
    profile,
    kind: draft.kind,
    material: draft.material.trim(),
    options: { headers: parsed.record },
  };
}
