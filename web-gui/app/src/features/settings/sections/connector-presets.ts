import type { ConnectorDetail, ConnectorSummary } from "../../../runtime/types";
import {
  emptyConnectorDraft,
  emptyCredentialDraft,
  type ConnectorFormDraft,
  type ConnectorTransportKind,
  type CredentialFormDraft,
} from "./connector-form-helpers";

export type ConnectorPresetCategory = "official_plugins" | "generic";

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

export const CONNECTOR_PRESETS: readonly ConnectorPreset[] = [
  {
    id: "agentinbox-github-mcp",
    category: "official_plugins",
    titleKey: "settings.connectors.presets.githubTitle",
    summaryKey: "settings.connectors.presets.githubSummary",
    packageName: "@holon-run/agentinbox-plugin-github",
    transport: "stdio",
    defaultConnectorId: "github",
    keywords: ["github", "mcp", "agentinbox", "pr", "issues", "ci", "events"],
    guidedSetup: {
      granularityHintKey: "settings.connectors.presets.githubGranularity",
      authMode: "secret",
      credentialKind: "bearer_token",
      credentialOptional: true,
      secretLabelKey: "settings.connectors.presets.githubTokenLabel",
      secretPlaceholderKey: "settings.connectors.presets.githubTokenPlaceholder",
      secretHintKey: "settings.connectors.presets.githubTokenHint",
    },
    buildDraft(existingConnectorIds) {
      const connectorId = resolveUniqueConnectorId("github", existingConnectorIds);
      return {
        draft: {
          ...emptyConnectorDraft("stdio"),
          connectorId,
          description: "GitHub MCP event and reply plugin (@holon-run/agentinbox-plugin-github)",
          program: "npx",
          argsText: "-y\n@holon-run/agentinbox-plugin-github",
          credentialProfile: connectorId,
          env: [{ key: "GITHUB_TOKEN", value: "{{secret}}" }],
        },
        credentialDraft: emptyCredentialDraft({
          profile: connectorId,
          kind: "bearer_token",
          mode: "secret",
        }),
      };
    },
  },
  {
    id: "agentinbox-telegram-mcp",
    category: "official_plugins",
    titleKey: "settings.connectors.presets.telegramTitle",
    summaryKey: "settings.connectors.presets.telegramSummary",
    packageName: "@holon-run/agentinbox-plugin-telegram",
    transport: "stdio",
    defaultConnectorId: "telegram",
    keywords: ["telegram", "bot", "mcp", "agentinbox", "chat", "events"],
    guidedSetup: {
      granularityHintKey: "settings.connectors.presets.telegramGranularity",
      authMode: "secret",
      credentialKind: "bearer_token",
      secretLabelKey: "settings.connectors.presets.telegramTokenLabel",
      secretPlaceholderKey: "settings.connectors.presets.telegramTokenPlaceholder",
      secretHintKey: "settings.connectors.presets.telegramTokenHint",
    },
    buildDraft(existingConnectorIds) {
      const connectorId = resolveUniqueConnectorId("telegram", existingConnectorIds);
      return {
        draft: {
          ...emptyConnectorDraft("stdio"),
          connectorId,
          description: "Telegram Bot MCP event and reply plugin (@holon-run/agentinbox-plugin-telegram)",
          program: "npx",
          argsText: "-y\n@holon-run/agentinbox-plugin-telegram",
          credentialProfile: connectorId,
          env: [{ key: "TELEGRAM_BOT_TOKEN", value: "{{secret}}" }],
        },
        credentialDraft: emptyCredentialDraft({
          profile: connectorId,
          kind: "bearer_token",
          mode: "secret",
        }),
      };
    },
  },
  {
    id: "agentinbox-feishu-mcp",
    category: "official_plugins",
    titleKey: "settings.connectors.presets.feishuTitle",
    summaryKey: "settings.connectors.presets.feishuSummary",
    packageName: "@holon-run/agentinbox-plugin-feishu",
    transport: "stdio",
    defaultConnectorId: "feishu",
    keywords: ["feishu", "lark", "mcp", "agentinbox", "chat", "events"],
    guidedSetup: {
      granularityHintKey: "settings.connectors.presets.feishuGranularity",
      authMode: "fields",
      credentialKind: "api_key",
      credentialFields: [
        {
          key: "app_id",
          labelKey: "settings.connectors.presets.feishuAppIdLabel",
          placeholderKey: "settings.connectors.presets.feishuAppIdPlaceholder",
        },
        {
          key: "app_secret",
          labelKey: "settings.connectors.presets.feishuAppSecretLabel",
          placeholderKey: "settings.connectors.presets.feishuAppSecretPlaceholder",
          secret: true,
        },
      ],
      configEnvFields: [
        {
          envKey: "FEISHU_API_BASE",
          labelKey: "settings.connectors.presets.feishuApiBaseLabel",
          options: [
            { value: "https://open.feishu.cn/open-apis", label: "Feishu (open.feishu.cn)" },
            { value: "https://open.larksuite.com/open-apis", label: "Lark (open.larksuite.com)" },
          ],
        },
      ],
    },
    buildDraft(existingConnectorIds) {
      const connectorId = resolveUniqueConnectorId("feishu", existingConnectorIds);
      return {
        draft: {
          ...emptyConnectorDraft("stdio"),
          connectorId,
          description: "Feishu / Lark MCP event and reply plugin (@holon-run/agentinbox-plugin-feishu)",
          program: "npx",
          argsText: "-y\n@holon-run/agentinbox-plugin-feishu",
          credentialProfile: connectorId,
          env: [
            { key: "FEISHU_APP_ID", value: "{{app_id}}" },
            { key: "FEISHU_APP_SECRET", value: "{{app_secret}}" },
            { key: "FEISHU_API_BASE", value: "https://open.feishu.cn/open-apis" },
          ],
        },
        credentialDraft: emptyCredentialDraft({
          profile: connectorId,
          kind: "api_key",
          mode: "fields",
          fields: [
            { key: "app_id", value: "" },
            { key: "app_secret", value: "" },
          ],
        }),
      };
    },
  },
  {
    id: "agentinbox-email-mcp",
    category: "official_plugins",
    titleKey: "settings.connectors.presets.emailTitle",
    summaryKey: "settings.connectors.presets.emailSummary",
    packageName: "@holon-run/agentinbox-plugin-email",
    transport: "stdio",
    defaultConnectorId: "email",
    keywords: ["email", "imap", "jmap", "gmail", "graph", "mcp", "agentinbox", "events"],
    guidedSetup: {
      granularityHintKey: "settings.connectors.presets.emailGranularity",
      authMode: "basic",
      credentialKind: "api_key",
      configEnvFields: [
        {
          envKey: "EMAIL_PROVIDER",
          labelKey: "settings.connectors.presets.emailProviderLabel",
          options: [
            { value: "imap", label: "IMAP" },
            { value: "jmap", label: "JMAP" },
            { value: "gmail", label: "Gmail" },
            { value: "graph", label: "Microsoft Graph" },
          ],
        },
        {
          envKey: "EMAIL_IMAP_HOST",
          labelKey: "settings.connectors.presets.emailImapHostLabel",
          placeholder: "imap.example.com",
        },
        {
          envKey: "EMAIL_IMAP_PORT",
          labelKey: "settings.connectors.presets.emailImapPortLabel",
          placeholder: "993",
        },
        {
          envKey: "EMAIL_MAILBOX",
          labelKey: "settings.connectors.presets.emailMailboxLabel",
          placeholder: "INBOX",
        },
      ],
    },
    buildDraft(existingConnectorIds) {
      const connectorId = resolveUniqueConnectorId("email", existingConnectorIds);
      return {
        draft: {
          ...emptyConnectorDraft("stdio"),
          connectorId,
          description: "Read-only Email MCP event and tool plugin (@holon-run/agentinbox-plugin-email)",
          program: "npx",
          argsText: "-y\n@holon-run/agentinbox-plugin-email",
          credentialProfile: connectorId,
          env: [
            { key: "EMAIL_PROVIDER", value: "imap" },
            { key: "EMAIL_IMAP_HOST", value: "imap.example.com" },
            { key: "EMAIL_IMAP_PORT", value: "993" },
            { key: "EMAIL_MAILBOX", value: "INBOX" },
            { key: "EMAIL_USERNAME", value: "{{username}}" },
            { key: "EMAIL_PASSWORD", value: "{{password}}" },
          ],
        },
        credentialDraft: emptyCredentialDraft({
          profile: connectorId,
          kind: "api_key",
          mode: "basic",
        }),
      };
    },
  },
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
  connector: Pick<ConnectorSummary, "connectorId" | "description" | "envKeys">,
  detail?: ConnectorDetail,
): ConnectorPreset | undefined {
  const official = CONNECTOR_PRESETS.filter((p) => p.category === "official_plugins");
  const argsJoined =
    detail?.definition.transport === "stdio"
      ? [detail.definition.program, ...(detail.definition.args ?? [])].join(" ").toLowerCase()
      : "";
  const desc = (connector.description ?? "").toLowerCase();
  const envKeys = new Set(connector.envKeys.map((k) => k.toUpperCase()));

  for (const preset of official) {
    const pkg = preset.packageName?.toLowerCase();
    if (pkg && (argsJoined.includes(pkg) || desc.includes(pkg))) {
      return preset;
    }
    const shortBin = `agentinbox-${preset.defaultConnectorId}-mcp`;
    if (argsJoined.includes(shortBin) || argsJoined.includes(`${preset.defaultConnectorId}-mcp`)) {
      return preset;
    }
  }
  if (envKeys.has("GITHUB_TOKEN") || envKeys.has("GH_TOKEN")) {
    return official.find((p) => p.id === "agentinbox-github-mcp");
  }
  if (envKeys.has("TELEGRAM_BOT_TOKEN")) {
    return official.find((p) => p.id === "agentinbox-telegram-mcp");
  }
  if (envKeys.has("FEISHU_APP_ID") || envKeys.has("FEISHU_TENANT_ACCESS_TOKEN")) {
    return official.find((p) => p.id === "agentinbox-feishu-mcp");
  }
  if (envKeys.has("EMAIL_PROVIDER") || envKeys.has("EMAIL_IMAP_HOST")) {
    return official.find((p) => p.id === "agentinbox-email-mcp");
  }
  return undefined;
}
