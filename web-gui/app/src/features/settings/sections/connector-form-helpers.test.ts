import { describe, expect, it } from "vitest";

import {
  buildConnectorDefinitionFromDraft,
  buildCredentialSubmitPayload,
  draftFromConnectorDefinition,
  emptyConnectorDraft,
  emptyCredentialDraft,
} from "./connector-form-helpers";

describe("connector-form-helpers", () => {
  it("validates and builds a stdio connector payload preserving verbatim env", () => {
    const draft = {
      ...emptyConnectorDraft("stdio"),
      connectorId: "github-mcp",
      description: "GitHub MCP server",
      program: "npx",
      argsText: "-y\n@holon-run/agentinbox-plugin-github",
      env: [
        { key: "GITHUB_TOKEN", value: "ghp_verbatim_value" },
        { key: "  ", value: "  " },
      ],
      connectTimeoutMs: "5000",
      requestTimeoutMs: "30000",
      closeTimeoutMs: "2000",
      idleTtlSecs: "600",
      minPollIntervalMs: "15000",
      sessionScope: "shared" as const,
      exclusiveKeysText: "repo:a, repo:b",
      credentialProfile: "github-pat",
    };

    const result = buildConnectorDefinitionFromDraft(draft);
    expect(result.error).toBeUndefined();
    expect(result.connectorId).toBe("github-mcp");
    expect(result.definition).toEqual({
      enabled: true,
      description: "GitHub MCP server",
      transport: "stdio",
      program: "npx",
      args: ["-y", "@holon-run/agentinbox-plugin-github"],
      env: { GITHUB_TOKEN: "ghp_verbatim_value" },
      credential_profile: "github-pat",
      connect_timeout_ms: 5000,
      request_timeout_ms: 30000,
      close_timeout_ms: 2000,
      idle_ttl_secs: 600,
      min_poll_interval_ms: 15000,
      session_scope: "shared",
      exclusive_keys: ["repo:a", "repo:b"],
    });

    // Lossless round-trip back into editor draft
    const hydrated = draftFromConnectorDefinition("github-mcp", result.definition!);
    expect(hydrated.env).toEqual([{ key: "GITHUB_TOKEN", value: "ghp_verbatim_value" }]);
    expect(hydrated.argsText).toBe("-y\n@holon-run/agentinbox-plugin-github");
    expect(hydrated.exclusiveKeysText).toBe("repo:a, repo:b");
  });

  it("omits poll_scope and preserves tool session_scope on connector edits", () => {
    const draft = draftFromConnectorDefinition("github", {
      enabled: true,
      transport: "stdio",
      program: "agentinbox-github-mcp",
      session_scope: "per_agent",
    });
    draft.description = "Edited";
    const built = buildConnectorDefinitionFromDraft(draft).definition;
    expect(built).toMatchObject({
      description: "Edited",
      session_scope: "per_agent",
    });
    expect("poll_scope" in (built as Record<string, unknown>)).toBe(false);
  });

  it("strips MCP-only fields for non-MCP transports and requires endpoint URL", () => {
    const missingUrl = buildConnectorDefinitionFromDraft({
      ...emptyConnectorDraft("openapi"),
      connectorId: "petstore",
      url: "",
    });
    expect(missingUrl.error).toBeTruthy();

    const ok = buildConnectorDefinitionFromDraft({
      ...emptyConnectorDraft("openapi"),
      connectorId: "petstore",
      url: "https://api.example.com",
      schemaUrl: "https://api.example.com/openapi.json",
      headers: [{ key: "X-Org", value: "acme" }],
      minPollIntervalMs: "30000",
      sessionScope: "per_agent",
      exclusiveKeysText: "k1",
    });
    expect(ok.error).toBeUndefined();
    expect(ok.definition).toEqual({
      enabled: true,
      transport: "openapi",
      url: "https://api.example.com",
      schema_url: "https://api.example.com/openapi.json",
      headers: { "X-Org": "acme" },
      min_poll_interval_ms: 30000,
    });
  });

  it("rejects env rows with non-empty value and empty key", () => {
    const res = buildConnectorDefinitionFromDraft({
      ...emptyConnectorDraft("stdio"),
      connectorId: "bad-env",
      program: "npx",
      env: [{ key: "  ", value: "orphan" }],
    });
    expect(res.error).toMatch(/must not be empty/i);
  });

  it("validates connector ID format", () => {
    const res = buildConnectorDefinitionFromDraft({
      ...emptyConnectorDraft("streamable_http"),
      connectorId: "bad id with spaces",
      url: "https://example.com/mcp",
    });
    expect(res.error).toMatch(/Connector ID/i);
  });

  it("builds structured credential payloads for secret, basic, headers, and fields shapes", () => {
    const secret = buildCredentialSubmitPayload(
      emptyCredentialDraft({
        profile: "gh-token",
        kind: "api_key",
        mode: "secret",
        material: "tok_123",
      }),
    );
    expect(secret).toEqual({
      profile: "gh-token",
      kind: "api_key",
      material: "tok_123",
    });

    const basic = buildCredentialSubmitPayload(
      emptyCredentialDraft({
        profile: "jira-basic",
        kind: "api_key",
        mode: "basic",
        username: "bot@example.com",
        password: "secret-password",
      }),
    );
    expect(basic).toEqual({
      profile: "jira-basic",
      kind: "api_key",
      material: "",
      options: { username: "bot@example.com", password: "secret-password" },
    });

    const headers = buildCredentialSubmitPayload(
      emptyCredentialDraft({
        profile: "custom-hdr",
        kind: "bearer_token",
        mode: "headers",
        headers: [{ key: "X-API-Key", value: "k_999" }],
      }),
    );
    expect(headers).toEqual({
      profile: "custom-hdr",
      kind: "bearer_token",
      material: "",
      options: { headers: { "X-API-Key": "k_999" } },
    });

    const fields = buildCredentialSubmitPayload(
      emptyCredentialDraft({
        profile: "feishu-app",
        kind: "api_key",
        mode: "fields",
        fields: [
          { key: "app_id", value: "cli_abc" },
          { key: "app_secret", value: "sec_xyz" },
        ],
      }),
    );
    expect(fields).toEqual({
      profile: "feishu-app",
      kind: "api_key",
      material: "",
      options: { fields: { app_id: "cli_abc", app_secret: "sec_xyz" } },
    });

    const invalid = buildCredentialSubmitPayload(
      emptyCredentialDraft({
        profile: "empty",
        kind: "api_key",
        mode: "secret",
        material: "   ",
      }),
    );
    expect(invalid.error).toBeTruthy();
  });
});
