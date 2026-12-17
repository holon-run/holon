import { describe, expect, it } from "vitest";

import { buildConnectorDefinitionFromDraft } from "./connector-form-helpers";
import {
  CONNECTOR_PRESETS,
  LEGACY_OFFICIAL_PLUGIN_IDENTITIES,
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

  it("removes the four hardcoded official MCP creation templates from CONNECTOR_PRESETS", () => {
    const ids = CONNECTOR_PRESETS.map((p) => p.id);
    expect(ids).not.toContain("agentinbox-github-mcp");
    expect(ids).not.toContain("agentinbox-telegram-mcp");
    expect(ids).not.toContain("agentinbox-feishu-mcp");
    expect(ids).not.toContain("agentinbox-email-mcp");
    expect(CONNECTOR_PRESETS.every((p) => p.category === "generic")).toBe(true);
    expect(LEGACY_OFFICIAL_PLUGIN_IDENTITIES.map((p) => p.id)).toEqual([
      "agentinbox-github-mcp",
      "agentinbox-telegram-mcp",
      "agentinbox-feishu-mcp",
      "agentinbox-email-mcp",
    ]);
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

  it("filters generic presets by keyword or transport", () => {
    const identity = (k: string) => k;
    expect(filterConnectorPresets(CONNECTOR_PRESETS, "openapi", identity).map((p) => p.id)).toEqual([
      "generic-openapi",
    ]);
    expect(filterConnectorPresets(CONNECTOR_PRESETS, "stdio", identity).map((p) => p.id)).toEqual([
      "generic-mcp-stdio",
    ]);
    expect(filterConnectorPresets(CONNECTOR_PRESETS, "nonexistent-xyz", identity)).toEqual([]);
  });

  it("identifies legacy manual official plugin instances without classifying Registry package instances as legacy", () => {
    expect(
      identifyConnectorPreset({
        connectorId: "github-org",
        transport: "stdio",
        description: null,
        envKeys: ["GITHUB_TOKEN"],
      })?.id,
    ).toBe("agentinbox-github-mcp");
    expect(
      identifyConnectorPreset({
        connectorId: "my-tg",
        transport: "stdio",
        description: null,
        envKeys: ["TELEGRAM_BOT_TOKEN"],
      })?.id,
    ).toBe("agentinbox-telegram-mcp");
    expect(
      identifyConnectorPreset({
        connectorId: "my-feishu",
        transport: "stdio",
        description: null,
        envKeys: ["FEISHU_APP_ID"],
      })?.id,
    ).toBe("agentinbox-feishu-mcp");
    expect(
      identifyConnectorPreset({
        connectorId: "legacy-email",
        transport: "stdio",
        description: "Legacy email (@holon-run/agentinbox-plugin-email)",
        envKeys: ["EMAIL_IMAP_HOST"],
      })?.id,
    ).toBe("agentinbox-email-mcp");
    expect(
      identifyConnectorPreset({
        connectorId: "github-registry",
        transport: "package",
        description: "Official GitHub MCP",
        envKeys: ["GITHUB_TOKEN"],
      }),
    ).toBeUndefined();
    expect(
      identifyConnectorPreset({
        connectorId: "custom-api",
        transport: "openapi",
        description: "Internal REST service",
        envKeys: [],
      }),
    ).toBeUndefined();
  });
});
