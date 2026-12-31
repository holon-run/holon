import { describe, expect, it } from "vitest";
import {
  groupProvidersForCatalog,
  isBuiltinProviderId,
  modelMatches,
  modelSourceLabel,
  providerIsConnected,
  providerPresentation,
} from "./model-presentation";
import type { RuntimeModelOption, RuntimeProviderSummary } from "../runtime/types";

const model: RuntimeModelOption = {
  model: "qwen/coder",
  routeRef: "dashscope@plan/qwen/coder",
  provider: "dashscope",
  providerFamily: "dashscope",
  routeProvider: "dashscope-coding-plan",
  endpoint: "plan",
  displayName: "Qwen Coder",
  available: true,
  supportsImageInput: false,
  supportsImageGeneration: false,
  supportsReasoningEffort: false,
  reasoningEffortOptions: [],
};

function makeProvider(id: string, configured = false): RuntimeProviderSummary {
  return {
    id,
    oauthSupported: id === "openai-codex" || id.startsWith("github-copilot"),
    transport: "openai_responses",
    baseUrl: `https://${id}.example.test/v1`,
    apiKeySupported: true,
    credentialSource: "credential_profile",
    credentialKind: id === "ollama" ? "none" : "api_key",
    credentialProfile: `${id}:default`,
    credentialConfigured: configured,
    configuredInConfig: configured,
  };
}

describe("model presentation", () => {
  it("searches aliases and model names across brands while preserving route identity", () => {
    expect(modelMatches(model, "百炼 coder")).toBe(true);
    expect(modelMatches(model, "阿里 coding")).toBe(true);
    expect(modelMatches(model, "dashscope@plan/qwen/coder")).toBe(true);
    expect(modelMatches(model, "deepseek")).toBe(false);
    expect(model.routeRef).toBe("dashscope@plan/qwen/coder");
    expect(modelSourceLabel(model)).toContain("Coding Plan · plan");
  });

  it("keeps unknown provider names intact, even object property names", () => {
    for (const id of ["private-coding-plan", "constructor", "__proto__"]) {
      expect(providerPresentation(id).label).toBe(id);
    }
  });

  it("recognizes built-in gateway brands such as trustedrouter", () => {
    expect(isBuiltinProviderId("trustedrouter")).toBe(true);
    expect(providerPresentation("trustedrouter").label).toBe("TrustedRouter");
    expect(providerPresentation("trustedrouter").search).toContain("gateway");
    expect(isBuiltinProviderId("martllm")).toBe(true);
    expect(providerPresentation("martllm").label).toBe("MartLLM");
    expect(providerPresentation("martllm").search).toContain("gateway");
    expect(isBuiltinProviderId("aiapi-network")).toBe(true);
    expect(providerPresentation("aiapi-network").label).toBe("AI API (aiapi.network)");
    expect(providerPresentation("aiapi-network").search).toContain("gateway");
  });

  it("distinguishes configured or used services from all no-auth builtins", () => {
    // The daemon reports credentialConfigured: true whenever credentialKind === "none".
    const provider = {
      id: "vllm",
      credentialKind: "none",
      credentialConfigured: true,
      configuredInConfig: false,
    } as RuntimeProviderSummary;
    expect(providerIsConnected(provider, new Set())).toBe(false);
    expect(providerIsConnected(provider, new Set(["vllm"]))).toBe(true);
    expect(providerIsConnected({ ...provider, configuredInConfig: true }, new Set())).toBe(true);
    expect(
      providerIsConnected(
        { ...provider, credentialKind: "api_key", credentialConfigured: true, credentialSource: "env" },
        new Set(),
      ),
    ).toBe(true);
  });

  it("groups providers by category, folds brand variants, and orders curated vendors first", () => {
    const sections = groupProvidersForCatalog(
      [
        makeProvider("ollama"),
        makeProvider("openrouter"),
        makeProvider("dashscope-coding-plan", true),
        makeProvider("dashscope"),
        makeProvider("minimax-cn"),
        makeProvider("minimax"),
        makeProvider("openai-codex"),
        makeProvider("anthropic"),
        makeProvider("openai", true),
        makeProvider("custom-relay"),
      ],
      new Set(),
      { defaultVariantLabel: "Standard" },
    );

    expect(sections.map((section) => section.category)).toEqual([
      "subscription",
      "vendor",
      "gateway",
      "local",
      "other",
    ]);

    const vendorSection = sections.find((section) => section.category === "vendor")!;
    expect(vendorSection.entries.map((entry) => entry.brandId)).toEqual([
      "openai",
      "anthropic",
      "dashscope",
      "minimax",
    ]);

    const dashscope = vendorSection.entries.find((entry) => entry.brandId === "dashscope")!;
    expect(dashscope.anyConnected).toBe(true);
    expect(dashscope.providers.map((item) => [item.provider.id, item.variantLabel, item.connected])).toEqual([
      ["dashscope", "Standard", false],
      ["dashscope-coding-plan", "Coding Plan", true],
    ]);

    const minimax = vendorSection.entries.find((entry) => entry.brandId === "minimax")!;
    expect(minimax.providers.map((item) => [item.provider.id, item.variantLabel])).toEqual([
      ["minimax", "Standard"],
      ["minimax-cn", "国内"],
    ]);
  });

  it("supports alias search and hideConnected filtering", () => {
    const providers = [
      makeProvider("openai", true),
      makeProvider("dashscope", false),
      makeProvider("dashscope-coding-plan", true),
      makeProvider("deepseek", false),
    ];

    const byAlias = groupProvidersForCatalog(providers, new Set(), {
      query: "百炼",
      defaultVariantLabel: "Standard",
    });
    expect(byAlias).toHaveLength(1);
    expect(byAlias[0].entries[0].brandId).toBe("dashscope");
    expect(byAlias[0].entries[0].providers.map((p) => p.provider.id)).toEqual([
      "dashscope",
      "dashscope-coding-plan",
    ]);

    const hideConnected = groupProvidersForCatalog(providers, new Set(), {
      hideConnected: true,
      defaultVariantLabel: "Standard",
    });
    expect(hideConnected[0].entries.map((entry) => entry.brandId)).toEqual([
      "deepseek",
      "dashscope",
    ]);
    expect(hideConnected[0].entries[1].providers.map((p) => p.provider.id)).toEqual(["dashscope"]);
  });

  it("exposes brand logo icon keys for built-in brands and variants", () => {
    expect(providerPresentation("openai").iconKey).toBe("openai");
    expect(providerPresentation("dashscope-coding-plan").iconKey).toBe("bailian-color");
    expect(providerPresentation("minimax-cn-m-plan").iconKey).toBe("minimax-color");
    expect(providerPresentation("my-custom-gateway").iconKey).toBeUndefined();
  });
});
