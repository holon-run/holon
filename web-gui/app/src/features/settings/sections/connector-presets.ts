import type { ConnectorDetail, ConnectorSummary } from "../../../runtime/types";
import {
  emptyConnectorDraft,
  emptyCredentialDraft,
  type ConnectorFormDraft,
  type ConnectorTransportKind,
  type CredentialFormDraft,
} from "./connector-form-helpers";

export type ConnectorPresetCategory = "generic";

export interface ConnectorPresetDraftBundle {
  draft: ConnectorFormDraft;
  credentialDraft?: CredentialFormDraft;
}

export interface GuidedEnvField {
  envKey: string;
  labelKey: string;
  placeholder?: string;
  options?: Array<{ value: string; label: string }>;
}

export interface GuidedCredentialField {
  key: string;
  labelKey: string;
  placeholderKey: string;
  secret?: boolean;
}

export interface ConnectorGuidedSetup {
  granularityHintKey: string;
  authMode: "secret" | "fields" | "basic";
  credentialKind: "api_key" | "bearer_token";
  credentialOptional?: boolean;
  secretLabelKey?: string;
  secretPlaceholderKey?: string;
  secretHintKey?: string;
  credentialFields?: GuidedCredentialField[];
  configEnvFields?: GuidedEnvField[];
}

export interface ConnectorPreset {
  id: string;
  category: ConnectorPresetCategory;
  titleKey: string;
  summaryKey: string;
  packageName?: string;
  transport: ConnectorTransportKind;
  defaultConnectorId: string;
  keywords: string[];
  guidedSetup?: ConnectorGuidedSetup;
  buildDraft: (existingConnectorIds: readonly string[]) => ConnectorPresetDraftBundle;
}

/**
 * Read-only metadata used strictly to recognize pre-existing legacy manual
 * `stdio` installations of the four official AgentInbox plugins so they remain
 * identifiable and editable without being auto-migrated, rewritten, or taken over.
 * New official instances are created exclusively from the shared Registry catalog.
 */
export interface LegacyOfficialPluginIdentity {
  id: string;
  titleKey: string;
  packageName: string;
  defaultConnectorId: string;
}

export const LEGACY_OFFICIAL_PLUGIN_IDENTITIES: readonly LegacyOfficialPluginIdentity[] = [
  {
    id: "agentinbox-github-mcp",
    titleKey: "settings.connectors.presets.githubTitle",
    packageName: "@holon-run/agentinbox-plugin-github",
    defaultConnectorId: "github",
  },
  {
    id: "agentinbox-telegram-mcp",
    titleKey: "settings.connectors.presets.telegramTitle",
    packageName: "@holon-run/agentinbox-plugin-telegram",
    defaultConnectorId: "telegram",
  },
  {
    id: "agentinbox-feishu-mcp",
    titleKey: "settings.connectors.presets.feishuTitle",
    packageName: "@holon-run/agentinbox-plugin-feishu",
    defaultConnectorId: "feishu",
  },
  {
    id: "agentinbox-email-mcp",
    titleKey: "settings.connectors.presets.emailTitle",
    packageName: "@holon-run/agentinbox-plugin-email",
    defaultConnectorId: "email",
  },
];

export function resolveUniqueConnectorId(
  baseId: string,
  existingConnectorIds: readonly string[],
): string {
  const normalizedBase = baseId.trim() || "connector";
  const taken = new Set(existingConnectorIds.map((id) => id.trim().toLowerCase()));
  if (!taken.has(normalizedBase.toLowerCase())) {
    return normalizedBase;
  }
  let suffix = 2;
  while (taken.has(`${normalizedBase}-${suffix}`.toLowerCase())) {
    suffix += 1;
  }
  return `${normalizedBase}-${suffix}`;
}

/**
 * Generic manual connector creation templates. Official GitHub, Telegram,
 * Feishu / Lark, and Email MCP integrations are served from the shared
 * Registry catalog (`ConnectorCatalogPanel`) rather than hardcoded here.
 */
export const CONNECTOR_PRESETS: readonly ConnectorPreset[] = [
  {
    id: "generic-mcp-stdio",
    category: "generic",
    titleKey: "settings.connectors.presets.genericStdioTitle",
    summaryKey: "settings.connectors.presets.genericStdioSummary",
    transport: "stdio",
    defaultConnectorId: "mcp-server",
    keywords: ["stdio", "mcp", "command", "subprocess", "npx", "node", "python"],
    buildDraft(existingConnectorIds) {
      const connectorId = resolveUniqueConnectorId("mcp-server", existingConnectorIds);
      return {
        draft: {
          ...emptyConnectorDraft("stdio"),
          connectorId,
          program: "npx",
          argsText: "-y\n",
        },
      };
    },
  },
  {
    id: "generic-mcp-http",
    category: "generic",
    titleKey: "settings.connectors.presets.genericHttpTitle",
    summaryKey: "settings.connectors.presets.genericHttpSummary",
    transport: "streamable_http",
    defaultConnectorId: "mcp-http",
    keywords: ["http", "streamable_http", "mcp", "remote", "sse"],
    buildDraft(existingConnectorIds) {
      const connectorId = resolveUniqueConnectorId("mcp-http", existingConnectorIds);
      return {
        draft: {
          ...emptyConnectorDraft("streamable_http"),
          connectorId,
          url: "https://example.com/mcp",
        },
      };
    },
  },
  {
    id: "generic-openapi",
    category: "generic",
    titleKey: "settings.connectors.presets.genericOpenApiTitle",
    summaryKey: "settings.connectors.presets.genericOpenApiSummary",
    transport: "openapi",
    defaultConnectorId: "openapi-api",
    keywords: ["openapi", "swagger", "rest", "http", "api"],
    buildDraft(existingConnectorIds) {
      const connectorId = resolveUniqueConnectorId("openapi-api", existingConnectorIds);
      return {
        draft: {
          ...emptyConnectorDraft("openapi"),
          connectorId,
          url: "https://api.example.com",
          schemaUrl: "https://api.example.com/openapi.json",
        },
      };
    },
  },
  {
    id: "generic-graphql",
    category: "generic",
    titleKey: "settings.connectors.presets.genericGraphqlTitle",
    summaryKey: "settings.connectors.presets.genericGraphqlSummary",
    transport: "graphql",
    defaultConnectorId: "graphql-api",
    keywords: ["graphql", "gql", "api"],
    buildDraft(existingConnectorIds) {
      const connectorId = resolveUniqueConnectorId("graphql-api", existingConnectorIds);
      return {
        draft: {
          ...emptyConnectorDraft("graphql"),
          connectorId,
          url: "https://api.example.com/graphql",
        },
      };
    },
  },
  {
    id: "generic-jsonrpc",
    category: "generic",
    titleKey: "settings.connectors.presets.genericJsonRpcTitle",
    summaryKey: "settings.connectors.presets.genericJsonRpcSummary",
    transport: "jsonrpc",
    defaultConnectorId: "jsonrpc-api",
    keywords: ["jsonrpc", "json-rpc", "rpc"],
    buildDraft(existingConnectorIds) {
      const connectorId = resolveUniqueConnectorId("jsonrpc-api", existingConnectorIds);
      return {
        draft: {
          ...emptyConnectorDraft("jsonrpc"),
          connectorId,
          url: "https://api.example.com/rpc",
        },
      };
    },
  },
];

export function filterConnectorPresets(
  presets: readonly ConnectorPreset[],
  query: string,
  translate: (key: string) => string,
): ConnectorPreset[] {
  const needle = query.trim().toLowerCase();
  if (!needle) return [...presets];
  return presets.filter((preset) => {
    const haystack = [
      preset.id,
      preset.defaultConnectorId,
      preset.transport,
      preset.packageName ?? "",
      translate(preset.titleKey),
      translate(preset.summaryKey),
      ...preset.keywords,
    ]
      .join(" ")
      .toLowerCase();
    return haystack.includes(needle);
  });
}

export function identifyConnectorPreset(
  connector: Pick<ConnectorSummary, "connectorId" | "description" | "envKeys"> & {
    transport?: string;
  },
  detail?: ConnectorDetail,
): LegacyOfficialPluginIdentity | undefined {
  // Registry package instances already carry their authoritative package badge;
  // never treat them as legacy manual stdio instances.
  if (connector.transport === "package" || detail?.definition.transport === "package") {
    return undefined;
  }
  const argsJoined =
    detail?.definition.transport === "stdio"
      ? [detail.definition.program, ...(detail.definition.args ?? [])].join(" ").toLowerCase()
      : "";
  const desc = (connector.description ?? "").toLowerCase();
  const envKeys = new Set(connector.envKeys.map((k) => k.toUpperCase()));

  for (const identity of LEGACY_OFFICIAL_PLUGIN_IDENTITIES) {
    const pkg = identity.packageName.toLowerCase();
    if (argsJoined.includes(pkg) || desc.includes(pkg)) {
      return identity;
    }
    const shortBin = `agentinbox-${identity.defaultConnectorId}-mcp`;
    if (argsJoined.includes(shortBin) || argsJoined.includes(`${identity.defaultConnectorId}-mcp`)) {
      return identity;
    }
  }
  if (envKeys.has("GITHUB_TOKEN") || envKeys.has("GH_TOKEN")) {
    return LEGACY_OFFICIAL_PLUGIN_IDENTITIES.find((p) => p.id === "agentinbox-github-mcp");
  }
  if (envKeys.has("TELEGRAM_BOT_TOKEN")) {
    return LEGACY_OFFICIAL_PLUGIN_IDENTITIES.find((p) => p.id === "agentinbox-telegram-mcp");
  }
  if (envKeys.has("FEISHU_APP_ID") || envKeys.has("FEISHU_TENANT_ACCESS_TOKEN")) {
    return LEGACY_OFFICIAL_PLUGIN_IDENTITIES.find((p) => p.id === "agentinbox-feishu-mcp");
  }
  if (envKeys.has("EMAIL_PROVIDER") || envKeys.has("EMAIL_IMAP_HOST")) {
    return LEGACY_OFFICIAL_PLUGIN_IDENTITIES.find((p) => p.id === "agentinbox-email-mcp");
  }
  return undefined;
}
