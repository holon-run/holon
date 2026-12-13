import { describe, expect, it } from "vitest";

import { buildConnectorDefinitionFromDraft } from "./connector-form-helpers";
import {
  CONNECTOR_PRESETS,
  filterConnectorPresets,
  identifyConnectorPreset,
  resolveUniqueConnectorId,
} from "./connector-presets";

describe("connector-presets", () => {
  it("resolves unique connector IDs cleanly for multi-instance installs", () => {
    expect(resolveUniqueConnectorId("github", [])).toBe("github");
    expect(resolveUniqueConnectorId("github", ["github"])).toBe("github-2");
    expect(resolveUniqueConnectorId("github", ["GITHUB", "github-2"])).toBe("github-3");
  });

  it("includes official AgentInbox MCP plugins with accurate env and credential templates", () => {
    const github = CONNECTOR_PRESETS.find((p) => p.id === "agentinbox-github-mcp");
    const telegram = CONNECTOR_PRESETS.find((p) => p.id === "agentinbox-telegram-mcp");
    const feishu = CONNECTOR_PRESETS.find((p) => p.id === "agentinbox-feishu-mcp");
    const email = CONNECTOR_PRESETS.find((p) => p.id === "agentinbox-email-mcp");

    expect(github?.packageName).toBe("@holon-run/agentinbox-plugin-github");
    expect(telegram?.packageName).toBe("@holon-run/agentinbox-plugin-telegram");
    expect(feishu?.packageName).toBe("@holon-run/agentinbox-plugin-feishu");
    expect(email?.packageName).toBe("@holon-run/agentinbox-plugin-email");

    // Multi-instance GitHub avoids collision and pairs credential profile
    const ghBundle = github!.buildDraft(["github"]);
    expect(ghBundle.draft.connectorId).toBe("github-2");
    expect(ghBundle.draft.credentialProfile).toBe("github-2");
    expect(ghBundle.credentialDraft?.profile).toBe("github-2");
    expect(ghBundle.credentialDraft?.mode).toBe("secret");
    expect(ghBundle.draft.env).toEqual([{ key: "GITHUB_TOKEN", value: "{{secret}}" }]);
    expect(buildConnectorDefinitionFromDraft(ghBundle.draft).error).toBeUndefined();

    // Feishu maps multi-field credential template + default API base
    const feishuBundle = feishu!.buildDraft([]);
    expect(feishuBundle.draft.connectorId).toBe("feishu");
    expect(feishuBundle.draft.env).toEqual([
      { key: "FEISHU_APP_ID", value: "{{app_id}}" },
      { key: "FEISHU_APP_SECRET", value: "{{app_secret}}" },
      { key: "FEISHU_API_BASE", value: "https://open.feishu.cn/open-apis" },
    ]);
    expect(feishuBundle.credentialDraft?.mode).toBe("fields");
    expect(feishuBundle.credentialDraft?.fields).toEqual([
      { key: "app_id", value: "" },
      { key: "app_secret", value: "" },
    ]);
    expect(buildConnectorDefinitionFromDraft(feishuBundle.draft).error).toBeUndefined();

    // Telegram maps TELEGRAM_BOT_TOKEN
    const tgBundle = telegram!.buildDraft([]);
    expect(tgBundle.draft.env).toEqual([{ key: "TELEGRAM_BOT_TOKEN", value: "{{secret}}" }]);
    expect(buildConnectorDefinitionFromDraft(tgBundle.draft).error).toBeUndefined();

    // Email maps IMAP basic auth placeholders
    const emailBundle = email!.buildDraft([]);
    expect(emailBundle.credentialDraft?.mode).toBe("basic");
    expect(emailBundle.draft.env).toContainEqual({ key: "EMAIL_USERNAME", value: "{{username}}" });
    expect(emailBundle.draft.env).toContainEqual({ key: "EMAIL_PASSWORD", value: "{{password}}" });
    expect(buildConnectorDefinitionFromDraft(emailBundle.draft).error).toBeUndefined();
  });

  it("produces valid definitions for all generic protocol presets", () => {
    const generic = CONNECTOR_PRESETS.filter((p) => p.category === "generic");
    expect(generic.map((p) => p.transport)).toEqual([
      "stdio",
      "streamable_http",
      "openapi",
      "graphql",
      "jsonrpc",
    ]);
    for (const preset of generic) {
      const { draft } = preset.buildDraft([]);
      const built = buildConnectorDefinitionFromDraft(draft);
      expect(built.error).toBeUndefined();
      expect(built.definition?.transport).toBe(preset.transport);
    }
  });

  it("filters presets by keyword, transport, or package name", () => {
    const identity = (k: string) => k;
    expect(filterConnectorPresets(CONNECTOR_PRESETS, "lark", identity).map((p) => p.id)).toEqual([
      "agentinbox-feishu-mcp",
    ]);
    expect(filterConnectorPresets(CONNECTOR_PRESETS, "openapi", identity).map((p) => p.id)).toEqual([
      "generic-openapi",
    ]);
    expect(filterConnectorPresets(CONNECTOR_PRESETS, "nonexistent-xyz", identity)).toEqual([]);
  });

  it("identifies official plugin presets from env keys or description", () => {
    expect(
      identifyConnectorPreset({
        connectorId: "github-org",
        description: null,
        envKeys: ["GITHUB_TOKEN"],
      })?.id,
    ).toBe("agentinbox-github-mcp");
    expect(
      identifyConnectorPreset({
        connectorId: "my-tg",
        description: null,
        envKeys: ["TELEGRAM_BOT_TOKEN"],
      })?.id,
    ).toBe("agentinbox-telegram-mcp");
    expect(
      identifyConnectorPreset({
        connectorId: "custom-api",
        description: "Internal REST service",
        envKeys: [],
      }),
    ).toBeUndefined();
  });
});
