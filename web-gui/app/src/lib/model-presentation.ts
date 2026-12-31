import type { RuntimeModelOption, RuntimeProviderSummary } from "../runtime/types";

export type ProviderCatalogCategory =
  | "subscription"
  | "vendor"
  | "gateway"
  | "local"
  | "other";

export interface ProviderCatalogEntry {
  brandId: string;
  name: string;
  category: ProviderCatalogCategory;
  providers: Array<{
    provider: RuntimeProviderSummary;
    variantLabel: string;
    connected: boolean;
  }>;
  anyConnected: boolean;
}

export interface ProviderCatalogSection {
  category: ProviderCatalogCategory;
  entries: ProviderCatalogEntry[];
}

// Explicit presentation metadata only: never use these labels as route identities.
const brands: Record<string, [string, string]> = {
  openai: ["OpenAI", "GPT"],
  "openai-codex": ["OpenAI Codex", "ChatGPT OAuth 订阅 登录"],
  anthropic: ["Anthropic", "Claude"],
  gemini: ["Google Gemini", "谷歌"],
  deepseek: ["DeepSeek", "深度求索"],
  dashscope: ["阿里云百炼 · DashScope", "阿里 通义 千问 Qwen Alibaba"],
  bigmodel: ["智谱 · BigModel", "GLM Zhipu"],
  zai: ["Z.AI", "智谱 GLM"],
  moonshot: ["Moonshot · Kimi", "月之暗面"],
  minimax: ["MiniMax", "海螺"],
  volcengine: ["火山引擎 · Volcengine", "豆包 字节 Doubao ByteDance"],
  byteplus: ["BytePlus", "字节 火山"],
  xiaomi: ["小米 · Xiaomi", "MiMo"],
  "tencent-tokenhub": ["腾讯 · TokenHub", "Tencent 混元 Hunyuan"],
  stepfun: ["阶跃星辰 · StepFun", "Step"],
  qianfan: ["百度千帆 · Qianfan", "Baidu 文心"],
  openrouter: ["OpenRouter", "gateway 聚合"],
  ollama: ["Ollama", "local 本地"],
  vllm: ["vLLM", "local 本地 self hosted"],
  litellm: ["LiteLLM", "gateway 代理"],
  magpie: ["Magpie", "local 本地"],
  "github-copilot": ["GitHub Copilot", "OAuth"],
  arcee: ["Arcee AI", ""],
  chutes: ["Chutes", ""],
  kilocode: ["Kilo Code", ""],
  nearai: ["NEAR AI", ""],
  "opencode-go": ["OpenCode Go", ""],
  synthetic: ["Synthetic", ""],
  venice: ["Venice AI", ""],
  "minimax-cn": ["MiniMax · 国内", "海螺"],
  typesafe: ["Typesafe", "Decision JEV"],
  xai: ["xAI", "Grok"],
  mistral: ["Mistral", ""],
  nvidia: ["NVIDIA", "英伟达"],
  huggingface: ["Hugging Face", "HF"],
  fireworks: ["Fireworks", ""],
  together: ["Together AI", ""],
  trustedrouter: ["TrustedRouter", "gateway 聚合"],
  martllm: ["MartLLM", "gateway 聚合"],
  "aiapi-network": ["AI API (aiapi.network)", "gateway 聚合"],
  "vercel-ai-gateway": ["Vercel AI Gateway", ""],
};

const variants: Record<string, [string, string]> = {
  "dashscope-coding-plan": ["dashscope", "Coding Plan"],
  "dashscope-coding-plan-intl": ["dashscope", "Coding Plan Intl"],
  "dashscope-token-plan": ["dashscope", "Token Plan"],
  "volcengine-coding": ["volcengine", "Coding Plan"],
  "volcengine-agent": ["volcengine", "Agent"],
  "volcengine-image-openai": ["volcengine", "Image OpenAI"],
  "byteplus-coding": ["byteplus", "Coding Plan"],
  "xiaomi-token-plan": ["xiaomi", "Token Plan"],
  "stepfun-plan": ["stepfun", "Plan"],
  "tencent-tokenhub-messages": ["tencent-tokenhub", "Messages API"],
  "tencent-tokenhub-responses": ["tencent-tokenhub", "Responses API"],
  "opencode-go-messages": ["opencode-go", "Messages API"],
  "github-copilot-chat-completions": ["github-copilot", "Chat Completions"],
  "minimax-m-plan": ["minimax", "M Plan"],
  "minimax-cn-m-plan": ["minimax-cn", "M Plan"],
};

// Maps canonical brand IDs to SVG basenames under assets/provider-icons/.
const brandIcons: Record<string, string> = {
  openai: "openai",
  "openai-codex": "codex-color",
  anthropic: "claude-color",
  gemini: "gemini-color",
  deepseek: "deepseek-color",
  dashscope: "bailian-color",
  bigmodel: "zhipu-color",
  zai: "zai",
  moonshot: "kimi-color",
  minimax: "minimax-color",
  "minimax-cn": "minimax-color",
  volcengine: "volcengine-color",
  byteplus: "bytedance-color",
  xiaomi: "xiaomimimo",
  "tencent-tokenhub": "tencentcloud-color",
  stepfun: "stepfun-color",
  qianfan: "baiducloud-color",
  openrouter: "openrouter",
  ollama: "ollama",
  vllm: "vllm-color",
  "github-copilot": "githubcopilot",
  arcee: "arcee",
  chutes: "chutes",
  kilocode: "kilocode",
  "opencode-go": "opencode",
  venice: "venice",
  xai: "xai",
  mistral: "mistral-color",
  nvidia: "nvidia-color",
  huggingface: "huggingface-color",
  fireworks: "fireworks-color",
  together: "together-color",
  "vercel-ai-gateway": "vercel",
};

const brandCategories: Record<string, ProviderCatalogCategory> = {
  "openai-codex": "subscription",
  "github-copilot": "subscription",

  openai: "vendor",
  anthropic: "vendor",
  gemini: "vendor",
  deepseek: "vendor",
  dashscope: "vendor",
  bigmodel: "vendor",
  zai: "vendor",
  moonshot: "vendor",
  minimax: "vendor",
  "minimax-cn": "vendor",
  volcengine: "vendor",
  byteplus: "vendor",
  "tencent-tokenhub": "vendor",
  xiaomi: "vendor",
  stepfun: "vendor",
  qianfan: "vendor",
  xai: "vendor",
  mistral: "vendor",
  arcee: "vendor",
  venice: "vendor",
  nearai: "vendor",
  "opencode-go": "vendor",
  synthetic: "vendor",
  typesafe: "vendor",

  openrouter: "gateway",
  litellm: "gateway",
  trustedrouter: "gateway",
  martllm: "gateway",
  "aiapi-network": "gateway",
  "vercel-ai-gateway": "gateway",
  fireworks: "gateway",
  together: "gateway",
  nvidia: "gateway",
  huggingface: "gateway",
  chutes: "gateway",
  kilocode: "gateway",

  ollama: "local",
  vllm: "local",
  magpie: "local",
};

// Curated display order within catalog categories; unlisted brands follow alphabetically.
const catalogPriorityOrder: string[] = [
  "openai-codex",
  "github-copilot",

  "openai",
  "anthropic",
  "gemini",
  "deepseek",
  "dashscope",
  "bigmodel",
  "zai",
  "moonshot",
  "minimax",
  "volcengine",
  "byteplus",
  "tencent-tokenhub",
  "xiaomi",
  "stepfun",
  "qianfan",
  "xai",
  "mistral",

  "openrouter",
  "litellm",
  "vercel-ai-gateway",
  "trustedrouter",
  "martllm",
  "aiapi-network",
  "fireworks",
  "together",
  "nvidia",
  "huggingface",

  "ollama",
  "vllm",
  "magpie",
];

const catalogPriorityIndex = new Map(
  catalogPriorityOrder.map((brandId, index) => [brandId, index]),
);

const CATALOG_CATEGORY_ORDER: ProviderCatalogCategory[] = [
  "subscription",
  "vendor",
  "gateway",
  "local",
  "other",
];

// Catalog-only brand folding so closely related regional editions sit in one card
// without changing modelSourceLabel() or standalone route labels.
const catalogBrandFold: Record<string, { brandId: string; variantPrefix: string }> = {
  "minimax-cn": { brandId: "minimax", variantPrefix: "国内" },
};

const BUILTIN_PROVIDER_IDS = new Set<string>([
  ...Object.keys(brands),
  ...Object.keys(variants),
]);

export function isBuiltinProviderId(id: string): boolean {
  return BUILTIN_PROVIDER_IDS.has(id);
}

export function providerPresentation(id: string) {
  const [brand, plan] = (Object.hasOwn(variants, id) ? variants[id] : undefined) ?? [id, ""];
  const [name, aliases] = (Object.hasOwn(brands, brand) ? brands[brand] : undefined) ?? [brand, ""];
  const iconKey = Object.hasOwn(brandIcons, brand) ? brandIcons[brand] : undefined;
  const category: ProviderCatalogCategory = Object.hasOwn(brandCategories, brand)
    ? brandCategories[brand]
    : "other";
  return {
    brand,
    name,
    plan,
    iconKey,
    category,
    label: plan ? `${name} · ${plan}` : name,
    search: `${id} ${name} ${aliases} ${plan}`.toLowerCase(),
  };
}

export function modelSourceLabel(model: RuntimeModelOption): string {
  const label = providerPresentation(model.routeProvider).label;
  return model.endpoint !== "default"
    ? `${label} · ${model.endpoint}`
    : label;
}

export function modelMatches(model: RuntimeModelOption, query: string): boolean {
  const text = `${model.displayName} ${model.model} ${model.routeRef} ${modelSourceLabel(model)} ${providerPresentation(model.routeProvider).search} ${providerPresentation(model.providerFamily).search}`.toLowerCase();
  return query.toLowerCase().trim().split(/\s+/).every((word) => text.includes(word));
}

export function providerHasConfiguredCredential(provider: RuntimeProviderSummary): boolean {
  return provider.credentialKind !== "none" && provider.credentialConfigured;
}

export function providerIsConnected(
  provider: RuntimeProviderSummary,
  usedProviders: ReadonlySet<string>,
): boolean {
  return (
    providerHasConfiguredCredential(provider)
    || provider.configuredInConfig
    || usedProviders.has(provider.id)
  );
}

export function providerMatchesSearch(provider: RuntimeProviderSummary, query: string): boolean {
  const trimmed = query.trim().toLowerCase();
  if (!trimmed) return true;
  const presentation = providerPresentation(provider.id);
  const fold = catalogBrandFold[presentation.brand];
  const parentBrandSearch = fold ? providerPresentation(fold.brandId).search : "";
  const searchTarget = `${presentation.search} ${parentBrandSearch} ${provider.baseUrl ?? ""}`.toLowerCase();
  return trimmed.split(/\s+/).every((word) => searchTarget.includes(word));
}

export function groupProvidersForCatalog(
  providers: RuntimeProviderSummary[],
  usedProviders: ReadonlySet<string>,
  options: {
    query?: string;
    hideConnected?: boolean;
    defaultVariantLabel: string;
  },
): ProviderCatalogSection[] {
  const query = options.query ?? "";
  const hideConnected = options.hideConnected ?? false;
  const entryMap = new Map<string, ProviderCatalogEntry>();

  for (const provider of providers) {
    const connected = providerIsConnected(provider, usedProviders);
    if (hideConnected && connected) continue;
    if (!providerMatchesSearch(provider, query)) continue;

    const presentation = providerPresentation(provider.id);
    const fold = catalogBrandFold[presentation.brand];
    const catalogBrandId = fold ? fold.brandId : presentation.brand;
    const brandPresentation = fold ? providerPresentation(fold.brandId) : presentation;

    let variantLabel: string;
    if (fold) {
      variantLabel = presentation.plan
        ? `${fold.variantPrefix} · ${presentation.plan}`
        : fold.variantPrefix;
    } else {
      variantLabel = presentation.plan || options.defaultVariantLabel;
    }

    let entry = entryMap.get(catalogBrandId);
    if (!entry) {
      entry = {
        brandId: catalogBrandId,
        name: brandPresentation.name,
        category: brandPresentation.category,
        providers: [],
        anyConnected: false,
      };
      entryMap.set(catalogBrandId, entry);
    }

    entry.providers.push({ provider, variantLabel, connected });
    if (connected) entry.anyConnected = true;
  }

  for (const entry of entryMap.values()) {
    entry.providers.sort((a, b) => {
      const aBase = a.provider.id === entry.brandId ? 0 : 1;
      const bBase = b.provider.id === entry.brandId ? 0 : 1;
      if (aBase !== bBase) return aBase - bBase;
      return a.variantLabel.localeCompare(b.variantLabel);
    });
  }

  const byCategory = new Map<ProviderCatalogCategory, ProviderCatalogEntry[]>();
  for (const entry of entryMap.values()) {
    const list = byCategory.get(entry.category) ?? [];
    list.push(entry);
    byCategory.set(entry.category, list);
  }

  const sections: ProviderCatalogSection[] = [];
  for (const category of CATALOG_CATEGORY_ORDER) {
    const entries = byCategory.get(category);
    if (!entries?.length) continue;
    entries.sort((a, b) => {
      const aPriority = catalogPriorityIndex.get(a.brandId);
      const bPriority = catalogPriorityIndex.get(b.brandId);
      if (aPriority !== undefined && bPriority !== undefined) return aPriority - bPriority;
      if (aPriority !== undefined) return -1;
      if (bPriority !== undefined) return 1;
      return a.name.localeCompare(b.name);
    });
    sections.push({ category, entries });
  }

  return sections;
}
