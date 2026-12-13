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

export interface ConnectorPreset {
  id: string;
  category: ConnectorPresetCategory;
  titleKey: string;
  summaryKey: string;
  packageName?: string;
  transport: ConnectorTransportKind;
  defaultConnectorId: string;
  keywords: string[];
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
