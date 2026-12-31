use super::{ProviderEndpointId, ProviderId, ProviderTimeoutsConfig, ProviderTransportKind};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderMaterializer {
    OpenAiCodex,
    OpenAi,
    Anthropic,
    Gemini,
    Generic,
    VercelAiGateway,
    GitHubCopilot,
    AliasOnly,
}

/// Declarative placement of a provider definition in the configuration and
/// display surface.
///
/// `materializer` says whether a definition is materialized at all; `surface`
/// says whether a materialized entry is a first-class provider or an internal
/// protocol endpoint of another provider. The two are deliberately independent:
/// `AliasOnly` keeps meaning "never materialize", so it cannot express
/// "routable but hidden from the primary list".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderSurface {
    /// First-class provider: visible in configuration and display surfaces.
    Primary,
    /// Internal protocol endpoint: routable, but only exposed when the user
    /// configures it explicitly. `of` names the parent route provider.
    SubEndpoint { of: &'static str },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderContextManagement {
    Default,
    Anthropic,
    AnthropicCompatible,
    /// Anthropic-compatible endpoint whose caching is implicit-only:
    /// explicit `cache_control` breakpoints are ignored, so the transport
    /// skips them and Claude-Code cache mimicry entirely.
    AnthropicCompatibleImplicitCache,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderWebSearch {
    None,
    OpenAi,
    OpenAiCodex,
    Anthropic,
    Zai,
    BigModel,
    DeepSeek,
    Gemini,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelDiscoveryAuth {
    /// Public catalog requests must not receive inference credentials.
    Public,
    Required,
    Optional,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelDiscoveryRoute {
    Fixed(&'static str),
    Ollama,
    OpenAiCompatible,
    OpenAiV1,
    Venice,
    VercelAiGateway,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelDiscoveryDecoder {
    AiApiNetwork,
    Arcee,
    HuggingFace,
    Kilo,
    LlamaCpp,
    Magpie,
    Martllm,
    Ollama,
    OpenAiCompatible,
    NearAi,
    OpenCodeGo,
    OpenRouter,
    Synthetic,
    TencentTokenHub,
    TrustedRouter,
    Venice,
    VercelAiGateway,
}

impl ModelDiscoveryDecoder {
    /// Every decoder the runtime knows how to decode, including `Ollama` whose
    /// response shape is handled by the dedicated Ollama refresh path rather
    /// than the generic payload decoder.
    pub const ALL: [Self; 17] = [
        Self::AiApiNetwork,
        Self::Arcee,
        Self::HuggingFace,
        Self::Kilo,
        Self::LlamaCpp,
        Self::Magpie,
        Self::Martllm,
        Self::Ollama,
        Self::OpenAiCompatible,
        Self::NearAi,
        Self::OpenCodeGo,
        Self::OpenRouter,
        Self::Synthetic,
        Self::TencentTokenHub,
        Self::TrustedRouter,
        Self::Venice,
        Self::VercelAiGateway,
    ];

    /// Decoders accepted in operator configuration. `Ollama` is deliberately
    /// excluded: its payload decoder branch is `unreachable!()` because the
    /// dedicated Ollama refresh path owns that shape, so allowing it in config
    /// would let an operator select a decoder that panics the runtime.
    /// `LlamaCpp` is also reserved for its built-in, explicitly selected endpoint.
    pub const CONFIG_ALLOWED: [Self; 15] = [
        Self::AiApiNetwork,
        Self::Arcee,
        Self::HuggingFace,
        Self::Kilo,
        Self::Magpie,
        Self::Martllm,
        Self::OpenAiCompatible,
        Self::NearAi,
        Self::OpenCodeGo,
        Self::OpenRouter,
        Self::Synthetic,
        Self::TencentTokenHub,
        Self::TrustedRouter,
        Self::Venice,
        Self::VercelAiGateway,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AiApiNetwork => "aiapi_network",
            Self::Arcee => "arcee",
            Self::HuggingFace => "hugging_face",
            Self::Kilo => "kilo",
            Self::LlamaCpp => "llamacpp",
            Self::Magpie => "magpie",
            Self::Martllm => "martllm",
            Self::Ollama => "ollama",
            Self::OpenAiCompatible => "openai_compatible",
            Self::NearAi => "near_ai",
            Self::OpenCodeGo => "open_code_go",
            Self::OpenRouter => "open_router",
            Self::Synthetic => "synthetic",
            Self::TencentTokenHub => "tencent_token_hub",
            Self::TrustedRouter => "trusted_router",
            Self::Venice => "venice",
            Self::VercelAiGateway => "vercel_ai_gateway",
        }
    }

    /// Parse an operator-configured decoder value. Only [`Self::CONFIG_ALLOWED`]
    /// values are accepted; built-in-only and unknown strings are rejected.
    pub fn parse(value: &str) -> anyhow::Result<Self> {
        let normalized = value.trim().to_ascii_lowercase();
        Self::CONFIG_ALLOWED
            .into_iter()
            .find(|decoder| decoder.as_str() == normalized)
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "invalid provider discovery decoder {normalized}; expected {}",
                    Self::CONFIG_ALLOWED
                        .into_iter()
                        .map(Self::as_str)
                        .collect::<Vec<_>>()
                        .join("|")
                )
            })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderCatalogPolicy {
    StaticOnly,
    StaticAndDiscovery,
    DiscoveryOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ProviderCatalogRegistration {
    Core,
    HostedEarly,
    KiloCode,
    HostedMiddle,
    OpenCodeGo,
    ChinaEarly,
    HostedLate,
    ChinaLate,
    TencentTokenHub,
    Typesafe,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelDiscoveryDefinition {
    pub auth: ModelDiscoveryAuth,
    pub route: ModelDiscoveryRoute,
    pub decoder: ModelDiscoveryDecoder,
}

#[derive(Debug, Clone, Copy)]
pub struct ProviderDefinition {
    pub legacy_provider: &'static str,
    pub route_provider: &'static str,
    pub route_endpoint: &'static str,
    pub transport: ProviderTransportKind,
    pub default_base_url: &'static str,
    pub credential_envs: &'static [&'static str],
    pub materializer: ProviderMaterializer,
    /// Whether the materialized entry is a first-class provider or an
    /// internal protocol endpoint of another provider.
    pub surface: ProviderSurface,
    pub context_management: ProviderContextManagement,
    pub web_search: ProviderWebSearch,
    pub default_reasoning_effort: Option<&'static str>,
    pub discovery: Option<ModelDiscoveryDefinition>,
    pub catalog_policy: ProviderCatalogPolicy,
    pub catalog_registration: Option<ProviderCatalogRegistration>,
    pub timeouts: Option<ProviderTimeoutsConfig>,
}

const LLAMACPP_TIMEOUT_DEFAULTS: ProviderTimeoutsConfig = ProviderTimeoutsConfig {
    text_headers_secs: Some(600),
    ..ProviderTimeoutsConfig::EMPTY
};

macro_rules! discovery {
    ($auth:ident, $route:expr, $decoder:ident) => {
        Some(ModelDiscoveryDefinition {
            auth: ModelDiscoveryAuth::$auth,
            route: $route,
            decoder: ModelDiscoveryDecoder::$decoder,
        })
    };
}

macro_rules! catalog_registration {
    () => {
        None
    };
    ($registration:ident) => {
        Some(ProviderCatalogRegistration::$registration)
    };
}

macro_rules! provider_definition {
    (
        $surface:expr,
        $legacy:literal => $route_provider:literal @ $route_endpoint:literal,
        $transport:ident, $base_url:literal, [$($env:literal),* $(,)?],
        $materializer:ident, $context:ident, $web_search:ident,
        $reasoning:expr, $discovery:expr, $catalog:ident $(, $registration:ident)?
        $(; timeouts = $timeouts:expr)?
    ) => {
        ProviderDefinition {
            legacy_provider: $legacy,
            route_provider: $route_provider,
            route_endpoint: $route_endpoint,
            transport: ProviderTransportKind::$transport,
            default_base_url: $base_url,
            credential_envs: &[$($env),*],
            materializer: ProviderMaterializer::$materializer,
            surface: $surface,
            context_management: ProviderContextManagement::$context,
            web_search: ProviderWebSearch::$web_search,
            default_reasoning_effort: $reasoning,
            discovery: $discovery,
            catalog_policy: ProviderCatalogPolicy::$catalog,
            catalog_registration: catalog_registration!($($registration)?),
            timeouts: optional_timeouts!($($timeouts)?),
        }
    };
}

macro_rules! optional_timeouts {
    () => {
        None
    };
    ($timeouts:expr) => {
        Some($timeouts)
    };
}

macro_rules! provider {
    ($($definition:tt)*) => {
        provider_definition!(ProviderSurface::Primary, $($definition)*)
    };
}

macro_rules! sub_endpoint {
    (
        $parent:literal,
        $legacy:literal => $route_provider:literal @ $route_endpoint:literal,
        $($definition:tt)*
    ) => {
        provider_definition!(
            ProviderSurface::SubEndpoint { of: $parent },
            $legacy => $route_provider @ $route_endpoint,
            $($definition)*
        )
    };
}

const PROVIDER_DEFINITIONS: &[ProviderDefinition] = &[
    provider!(
        "openai-codex" => "openai-codex" @ "default",
        OpenAiCodexResponses, "https://chatgpt.com/backend-api/codex", [],
        OpenAiCodex, Default, OpenAiCodex, None, None, StaticOnly
    ),
    provider!(
        "openai" => "openai" @ "default",
        OpenAiResponses, "https://api.openai.com/v1", ["OPENAI_API_KEY"],
        OpenAi, Default, OpenAi, None, None, StaticOnly, HostedEarly
    ),
    provider!(
        "ollama" => "ollama" @ "default",
        AnthropicMessages, "http://127.0.0.1:11434", [],
        Generic, AnthropicCompatible, None, None,
        discovery!(Optional, ModelDiscoveryRoute::Ollama, Ollama),
        DiscoveryOnly
    ),
    provider!(
        "anthropic" => "anthropic" @ "default",
        AnthropicMessages, "https://api.anthropic.com", ["ANTHROPIC_AUTH_TOKEN"],
        Anthropic, Anthropic, Anthropic, None, None, StaticOnly, Core
    ),
    provider!(
        "gemini" => "gemini" @ "default",
        GeminiGenerateContent, "https://generativelanguage.googleapis.com/v1beta",
        ["GEMINI_API_KEY"], Gemini, Default, Gemini, None, None, StaticOnly
    ),
    provider!(
        "github-copilot" => "github-copilot" @ "default",
        OpenAiResponses, "https://api.githubcopilot.com", [],
        GitHubCopilot, Default, None, None,
        discovery!(Optional, ModelDiscoveryRoute::OpenAiCompatible, OpenAiCompatible),
        DiscoveryOnly
    ),
    sub_endpoint!(
        "github-copilot",
        "github-copilot-chat-completions" => "github-copilot" @ "chat-completions",
        OpenAiChatCompletions, "https://api.githubcopilot.com", [],
        GitHubCopilot, Default, None, None, None, StaticOnly
    ),
    provider!(
        "arcee" => "arcee" @ "default",
        OpenAiChatCompletions, "https://api.arcee.ai/v1", ["ARCEE_API_KEY"],
        Generic, Default, None, None,
        discovery!(
            Required,
            ModelDiscoveryRoute::Fixed("https://api.arcee.ai/api/v1/models"),
            Arcee
        ),
        StaticAndDiscovery
    ),
    provider!(
        "byteplus" => "byteplus" @ "default",
        OpenAiChatCompletions, "https://ark.ap-southeast.bytepluses.com/api/v3",
        ["BYTEPLUS_API_KEY"], Generic, Default, None, None, None, StaticOnly
    ),
    provider!(
        "byteplus-coding" => "byteplus" @ "coding",
        OpenAiChatCompletions, "https://ark.ap-southeast.bytepluses.com/api/coding/v3",
        ["BYTEPLUS_CODING_API_KEY", "BYTEPLUS_API_KEY"],
        Generic, Default, None, None, None, StaticOnly
    ),
    provider!(
        "chutes" => "chutes" @ "default",
        OpenAiChatCompletions, "https://llm.chutes.ai/v1", ["CHUTES_API_KEY"],
        Generic, Default, None, None, None, StaticOnly
    ),
    provider!(
        "dashscope" => "dashscope" @ "default",
        AnthropicMessages, "https://dashscope.aliyuncs.com/apps/anthropic",
        ["DASHSCOPE_API_KEY", "QWEN_API_KEY"],
        Generic, AnthropicCompatible, None, None, None, StaticOnly
    ),
    provider!(
        "dashscope-token-plan" => "dashscope" @ "token-plan",
        AnthropicMessages, "https://token-plan.cn-beijing.maas.aliyuncs.com/apps/anthropic",
        ["DASHSCOPE_TOKEN_PLAN_API_KEY"],
        Generic, AnthropicCompatible, None, None, None, StaticOnly
    ),
    provider!(
        "dashscope-coding-plan" => "dashscope" @ "coding-plan",
        AnthropicMessages, "https://coding.dashscope.aliyuncs.com/apps/anthropic",
        ["DASHSCOPE_CODING_PLAN_API_KEY"],
        Generic, AnthropicCompatible, None, None, None, StaticOnly
    ),
    provider!(
        "dashscope-coding-plan-intl" => "dashscope" @ "coding-plan-intl",
        AnthropicMessages, "https://coding-intl.dashscope.aliyuncs.com/apps/anthropic",
        ["DASHSCOPE_CODING_PLAN_INTL_API_KEY"],
        Generic, AnthropicCompatible, None, None, None, StaticOnly
    ),
    provider!(
        "deepseek" => "deepseek" @ "default",
        AnthropicMessages, "https://api.deepseek.com/anthropic", ["DEEPSEEK_API_KEY"],
        Generic, AnthropicCompatibleImplicitCache, DeepSeek, None, None, StaticOnly
    ),
    provider!(
        "fireworks" => "fireworks" @ "default",
        OpenAiChatCompletions, "https://api.fireworks.ai/inference/v1",
        ["FIREWORKS_API_KEY"], Generic, Default, None, None, None, StaticOnly
    ),
    provider!(
        "huggingface" => "huggingface" @ "default",
        OpenAiChatCompletions, "https://router.huggingface.co/v1",
        ["HUGGINGFACE_API_KEY", "HF_TOKEN"], Generic, Default, None, None,
        discovery!(Optional, ModelDiscoveryRoute::OpenAiCompatible, HuggingFace),
        StaticAndDiscovery
    ),
    provider!(
        "kilocode" => "kilocode" @ "default",
        OpenAiChatCompletions, "https://api.kilo.ai/api/gateway", ["KILOCODE_API_KEY"],
        Generic, Default, None, None,
        discovery!(Optional, ModelDiscoveryRoute::OpenAiCompatible, Kilo),
        StaticAndDiscovery, KiloCode
    ),
    provider!(
        "aiapi-network" => "aiapi-network" @ "default",
        OpenAiChatCompletions, "https://api.aiapi.network/v1", ["AIAPI_NETWORK_API_KEY"],
        Generic, Default, None, None,
        discovery!(Required, ModelDiscoveryRoute::OpenAiV1, AiApiNetwork),
        DiscoveryOnly
    ),
    provider!(
        "litellm" => "litellm" @ "default",
        OpenAiChatCompletions, "http://localhost:4000", ["LITELLM_API_KEY"],
        Generic, Default, None, None,
        discovery!(Required, ModelDiscoveryRoute::OpenAiV1, OpenAiCompatible),
        DiscoveryOnly
    ),
    provider!(
        "llamacpp" => "llamacpp" @ "default",
        AnthropicMessages, "http://127.0.0.1:9931", [],
        Generic, AnthropicCompatibleImplicitCache, None, None,
        discovery!(Optional, ModelDiscoveryRoute::OpenAiV1, LlamaCpp),
        DiscoveryOnly;
        timeouts = LLAMACPP_TIMEOUT_DEFAULTS
    ),
    provider!(
        "magpie" => "magpie" @ "default",
        AnthropicMessages, "http://127.0.0.1:3425", ["MAGPIE_API_KEY"],
        Generic, AnthropicCompatibleImplicitCache, None, None,
        discovery!(Optional, ModelDiscoveryRoute::OpenAiV1, Magpie),
        DiscoveryOnly
    ),
    provider!(
        "martllm" => "martllm" @ "default",
        OpenAiChatCompletions, "https://api.martllm.com/v1", ["MARTLLM_API_KEY"],
        Generic, Default, None, None,
        discovery!(Public, ModelDiscoveryRoute::OpenAiV1, Martllm),
        DiscoveryOnly
    ),
    provider!(
        "mistral" => "mistral" @ "default",
        OpenAiChatCompletions, "https://api.mistral.ai/v1", ["MISTRAL_API_KEY"],
        Generic, Default, None, None, None, StaticOnly
    ),
    provider!(
        "moonshot" => "moonshot" @ "default",
        OpenAiChatCompletions, "https://api.moonshot.ai/v1", ["MOONSHOT_API_KEY"],
        Generic, Default, None, None, None, StaticOnly
    ),
    provider!(
        "nearai" => "nearai" @ "default",
        OpenAiChatCompletions, "https://cloud-api.near.ai/v1", ["NEARAI_API_KEY"],
        Generic, Default, None, None,
        discovery!(Optional, ModelDiscoveryRoute::OpenAiCompatible, NearAi),
        StaticAndDiscovery
    ),
    provider!(
        "nvidia" => "nvidia" @ "default",
        OpenAiChatCompletions, "https://integrate.api.nvidia.com/v1", ["NVIDIA_API_KEY"],
        Generic, Default, None, None, None, StaticOnly
    ),
    provider!(
        "opencode-go" => "opencode-go" @ "default",
        OpenAiChatCompletions, "https://opencode.ai/inference/go/openai/v1", ["OPENCODE_GO_API_KEY"],
        Generic, Default, None, None,
        discovery!(
            Public,
            ModelDiscoveryRoute::Fixed("https://opencode.ai/inference/go/v1/models"),
            OpenCodeGo
        ),
        StaticAndDiscovery, OpenCodeGo
    ),
    sub_endpoint!(
        "opencode-go",
        "opencode-go-messages" => "opencode-go" @ "messages",
        AnthropicMessages, "https://opencode.ai/inference/go/anthropic/v1", ["OPENCODE_GO_API_KEY"],
        Generic, AnthropicCompatible, None, None, None, StaticOnly
    ),
    provider!(
        "openrouter" => "openrouter" @ "default",
        OpenAiChatCompletions, "https://openrouter.ai/api/v1", ["OPENROUTER_API_KEY"],
        Generic, Default, None, None,
        discovery!(Required, ModelDiscoveryRoute::OpenAiCompatible, OpenRouter),
        StaticAndDiscovery
    ),
    provider!(
        "qianfan" => "qianfan" @ "default",
        OpenAiChatCompletions, "https://qianfan.baidubce.com/v2", ["QIANFAN_API_KEY"],
        Generic, Default, None, None, None, StaticOnly, ChinaEarly
    ),
    provider!(
        "stepfun" => "stepfun" @ "default",
        OpenAiChatCompletions, "https://api.stepfun.com/v1", ["STEPFUN_API_KEY"],
        Generic, Default, None, None, None, StaticOnly
    ),
    provider!(
        "stepfun-plan" => "stepfun" @ "plan",
        OpenAiChatCompletions, "https://api.stepfun.com/step_plan/v1",
        ["STEPFUN_PLAN_API_KEY", "STEPFUN_API_KEY"],
        Generic, Default, None, None, None, StaticOnly
    ),
    provider!(
        "synthetic" => "synthetic" @ "default",
        AnthropicMessages, "https://api.synthetic.new/anthropic", ["SYNTHETIC_API_KEY"],
        Generic, AnthropicCompatible, None, None,
        discovery!(
            Optional,
            ModelDiscoveryRoute::Fixed("https://api.synthetic.new/openai/v1/models"),
            Synthetic
        ),
        StaticAndDiscovery, HostedLate
    ),
    provider!(
        "tencent-tokenhub" => "tencent-tokenhub" @ "default",
        OpenAiChatCompletions, "https://tokenhub.tencentmaas.com/v1", ["TOKENHUB_API_KEY"],
        Generic, Default, None, None,
        discovery!(
            Required,
            ModelDiscoveryRoute::OpenAiCompatible,
            TencentTokenHub
        ),
        StaticAndDiscovery, TencentTokenHub
    ),
    sub_endpoint!(
        "tencent-tokenhub",
        "tencent-tokenhub-messages" => "tencent-tokenhub" @ "messages",
        AnthropicMessages, "https://tokenhub.tencentmaas.com", ["TOKENHUB_API_KEY"],
        Generic, AnthropicCompatible, None, None, None, StaticOnly
    ),
    sub_endpoint!(
        "tencent-tokenhub",
        "tencent-tokenhub-responses" => "tencent-tokenhub" @ "responses",
        OpenAiResponses, "https://tokenhub.tencentmaas.com/v1", ["TOKENHUB_API_KEY"],
        Generic, Default, None, None, None, StaticOnly
    ),
    provider!(
        "together" => "together" @ "default",
        OpenAiChatCompletions, "https://api.together.xyz/v1", ["TOGETHER_API_KEY"],
        Generic, Default, None, None, None, StaticOnly
    ),
    provider!(
        "trustedrouter" => "trustedrouter" @ "default",
        OpenAiChatCompletions, "https://api.trustedrouter.com/v1", ["TRUSTEDROUTER_API_KEY"],
        Generic, Default, None, None,
        discovery!(Public, ModelDiscoveryRoute::OpenAiV1, TrustedRouter),
        DiscoveryOnly
    ),
    provider!(
        "venice" => "venice" @ "default",
        OpenAiChatCompletions, "https://api.venice.ai/api/v1", ["VENICE_API_KEY"],
        Generic, Default, None, None,
        discovery!(Optional, ModelDiscoveryRoute::Venice, Venice),
        StaticAndDiscovery
    ),
    provider!(
        "vllm" => "vllm" @ "default",
        OpenAiChatCompletions, "http://127.0.0.1:8000/v1", [],
        Generic, Default, None, None,
        discovery!(
            Optional,
            ModelDiscoveryRoute::OpenAiCompatible,
            OpenAiCompatible
        ),
        DiscoveryOnly
    ),
    provider!(
        "volcengine" => "volcengine" @ "default",
        OpenAiResponses, "https://ark.cn-beijing.volces.com/api/v3",
        ["VOLCENGINE_API_KEY", "VOLCENGINE_IMAGE_OPENAI_API_KEY"],
        Generic, Default, None, None, None, StaticOnly, ChinaLate
    ),
    provider!(
        "volcengine-coding" => "volcengine" @ "coding",
        OpenAiResponses, "https://ark.cn-beijing.volces.com/api/coding/v3",
        ["VOLCENGINE_CODING_API_KEY"], Generic, Default, None, None, None, StaticOnly
    ),
    provider!(
        "volcengine-agent" => "volcengine" @ "plan",
        OpenAiResponses, "https://ark.cn-beijing.volces.com/api/plan/v3",
        ["VOLCENGINE_AGENT_API_KEY"], Generic, Default, None, None, None, StaticOnly
    ),
    provider!(
        "volcengine-image-openai" => "volcengine" @ "default",
        OpenAiResponses, "https://ark.cn-beijing.volces.com/api/v3", [],
        AliasOnly, Default, None, None, None, StaticOnly
    ),
    provider!(
        "xiaomi" => "xiaomi" @ "default",
        OpenAiResponses, "https://api.xiaomimimo.com/v1", ["XIAOMI_API_KEY"],
        Generic, Default, None, None, None, StaticOnly
    ),
    provider!(
        "xiaomi-token-plan" => "xiaomi" @ "token-plan",
        OpenAiResponses, "https://token-plan-cn.xiaomimimo.com/v1",
        ["XIAOMI_TOKEN_PLAN_API_KEY"], Generic, Default, None, None, None, StaticOnly
    ),
    provider!(
        "xai" => "xai" @ "default",
        OpenAiResponses, "https://api.x.ai/v1", ["XAI_API_KEY"],
        Generic, Default, None, Some("medium"), None, StaticOnly
    ),
    provider!(
        "zai" => "zai" @ "default",
        AnthropicMessages, "https://api.z.ai/api/anthropic", ["ZAI_API_KEY"],
        Generic, AnthropicCompatible, Zai, None, None, StaticOnly
    ),
    provider!(
        "bigmodel" => "bigmodel" @ "default",
        AnthropicMessages, "https://open.bigmodel.cn/api/anthropic", ["BIGMODEL_API_KEY"],
        Generic, AnthropicCompatibleImplicitCache, BigModel, None, None, StaticOnly
    ),
    provider!(
        "minimax" => "minimax" @ "default",
        AnthropicMessages, "https://api.minimax.io/anthropic", ["MINIMAX_API_KEY"],
        Generic, AnthropicCompatible, None, None, None, StaticOnly, HostedMiddle
    ),
    provider!(
        "minimax-cn" => "minimax-cn" @ "default",
        AnthropicMessages, "https://api.minimax.cn/anthropic", ["MINIMAX_CN_API_KEY"],
        Generic, AnthropicCompatible, None, None, None, StaticOnly
    ),
    provider!(
        "minimax-m-plan" => "minimax" @ "m-plan",
        AnthropicMessages, "https://api.minimax.io/anthropic", ["MINIMAX_M_PLAN_API_KEY"],
        Generic, AnthropicCompatible, None, None, None, StaticOnly
    ),
    provider!(
        "minimax-cn-m-plan" => "minimax-cn" @ "m-plan",
        AnthropicMessages, "https://api.minimax.cn/anthropic", ["MINIMAX_CN_M_PLAN_API_KEY"],
        Generic, AnthropicCompatible, None, None, None, StaticOnly
    ),
    provider!(
        "vercel-ai-gateway" => "vercel-ai-gateway" @ "default",
        AnthropicMessages, "https://ai-gateway.vercel.sh",
        ["VERCEL_OIDC_TOKEN", "AI_GATEWAY_API_KEY", "VERCEL_AI_GATEWAY_API_KEY"],
        VercelAiGateway, AnthropicCompatible, None, None,
        discovery!(
            Optional,
            ModelDiscoveryRoute::VercelAiGateway,
            VercelAiGateway
        ),
        StaticAndDiscovery
    ),
    provider!(
        "typesafe" => "typesafe" @ "default",
        AiEvaluationModel, "https://api.typesafe.ai/v1/systemone",
        ["TYPESAFE_API_KEY"],
        Generic, Default, None, None, None, StaticOnly, Typesafe
    ),
];

pub fn provider_definitions() -> &'static [ProviderDefinition] {
    PROVIDER_DEFINITIONS
}

pub fn provider_definition(legacy_provider: &str) -> Option<&'static ProviderDefinition> {
    PROVIDER_DEFINITIONS
        .iter()
        .find(|definition| definition.legacy_provider == legacy_provider)
}

/// Built-in optional HTTP timeout defaults for an inference route.
///
/// Looks up the exact `(route_provider, route_endpoint)` definition first. If
/// no built-in definition exists for a custom user endpoint on a built-in
/// provider, inherits that provider's built-in `default` endpoint defaults.
pub fn built_in_provider_timeouts(
    route_provider: &str,
    route_endpoint: &str,
) -> Option<ProviderTimeoutsConfig> {
    if let Some(definition) = PROVIDER_DEFINITIONS.iter().find(|definition| {
        definition.route_provider == route_provider && definition.route_endpoint == route_endpoint
    }) {
        return definition.timeouts;
    }
    if route_endpoint != ProviderEndpointId::DEFAULT {
        return PROVIDER_DEFINITIONS
            .iter()
            .find(|definition| {
                definition.route_provider == route_provider
                    && definition.route_endpoint == ProviderEndpointId::DEFAULT
            })
            .and_then(|definition| definition.timeouts);
    }
    None
}

/// Built-in providers that serve anonymous (credential-free) requests even
/// though they also declare an optional API key.
///
/// The loopback Magpie gateway meters by the first User-Agent word and accepts
/// any key for local use; only cross-machine "Share on local network" access
/// requires the user gateway key. Callers use this to keep the zero-config path
/// working when the optional credential is unset, while config surfaces still
/// report the credential as supported and optional.
///
/// `MAGPIE_API_KEY` is a Holon-side convention for this optional credential; it
/// is not an official Magpie environment variable.
pub fn built_in_provider_allows_anonymous_access(legacy_provider: &str) -> bool {
    matches!(legacy_provider, "magpie")
}

pub fn built_in_provider_endpoint_identity(
    legacy_provider: &ProviderId,
) -> anyhow::Result<(ProviderId, ProviderEndpointId)> {
    let Some(definition) = provider_definition(legacy_provider.as_str()) else {
        return Ok((
            legacy_provider.clone(),
            ProviderEndpointId::default_endpoint(),
        ));
    };
    Ok((
        ProviderId::parse(definition.route_provider)?,
        ProviderEndpointId::parse(definition.route_endpoint)?,
    ))
}
