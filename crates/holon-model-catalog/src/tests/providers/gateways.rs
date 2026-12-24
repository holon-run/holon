use super::super::*;

// Reviewed translation opt-in pairs for OpenCode Go. This is not a membership
// table: membership and native metadata come from the official listing at
// runtime. Each pair records that a reviewed (model, preferred endpoint)
// translation permission exists; new or renamed IDs never inherit it. IDs no
// longer present in the listing (crouton-alpha-free, longcat-2.0,
// longcat-2.5-free, mimo-v2.5, mimo-v2.5-pro, hy4-preview) are dropped.
// The responses-only models keep their reviewed translation permission but
// record `messages` as the translated endpoint: no `opencode-go@responses`
// endpoint is registered, so a responses route could never resolve and would
// only pollute listings (#4789). The runtime already resolves these models
// through the messages endpoint.
pub(crate) const OPENCODE_GO_TRANSLATION_OPT_IN: &[(&str, &str)] = &[
    ("grok-4.7", "messages"),
    ("gpt-6-luna", "messages"),
    ("gpt-5.6-luna", "messages"),
    ("claude-haiku-5-5", "messages"),
    ("gemini-4-argon", "default"),
    ("glm-5.3-flash", "default"),
    ("glm-5.3-fast", "default"),
    ("glm-5.3", "default"),
    ("kimi-k3.1-pro", "default"),
    ("kimi-k3.1-pro-fast", "default"),
    ("kimi-k3.2-flash", "default"),
    ("kimi-k3", "default"),
    ("deepseek-v4.1-flash", "default"),
    ("deepseek-v4.1-flash-fast", "default"),
    ("deepseek-v4-pro", "default"),
    ("mimo-v2.6-flash", "default"),
    ("mimo-v2.6-pro", "default"),
    ("minimax-m3.1-flash", "default"),
    ("minimax-m3", "messages"),
    ("muse-ember-1.1", "messages"),
    ("muse-spark-1.3-contributor", "messages"),
    ("muse-spark-1.2-contributor", "messages"),
    ("qwen3.8-max", "messages"),
    ("qwen3.8-flash", "messages"),
    ("qwen3.7-plus", "messages"),
    ("hy4", "default"),
    ("hy3", "default"),
    ("step-5", "default"),
    ("beam-free", "default"),
    ("iceman-contributor-free", "default"),
    ("hy4-flash", "default"),
];

fn opencode_go_translation_shell(model: &str, preferred: &str) -> BuiltInModelMetadata {
    BuiltInModelMetadata {
        advertised_metadata: None,
        model_ref: ModelRef::new(provider_id("opencode-go"), model),
        display_name: model.into(),
        description: format!(
            "OpenCode Go model with a reviewed translated text route; membership, native limits, and capabilities follow the official listing at runtime. This entry only registers the reviewed translation opt-in."
        ),
        context_window_tokens: None,
        effective_context_window_percent: DEFAULT_EFFECTIVE_CONTEXT_WINDOW_PERCENT,
        auto_compact_token_limit: None,
        default_max_output_tokens: None,
        max_output_tokens_upper_limit: None,
        default_verbosity: None,
        tool_output_truncation_estimated_tokens: Some(
            DEFAULT_TOOL_OUTPUT_TRUNCATION_ESTIMATED_TOKENS,
        ),
        capabilities: ModelCapabilityFlags::default(),
        reasoning_effort_options: Vec::new(),
        source: ModelMetadataSource::ConservativeBuiltin,
        endpoint: (preferred != "default").then(|| {
            ProviderEndpointId::parse(preferred).expect("valid OpenCode Go endpoint id")
        }),
    }
}

pub(super) fn kilocode_auto_model(
    model: &str,
    display_name: &str,
    context_window_tokens: usize,
    max_output_tokens: u32,
    image_input: bool,
) -> BuiltInModelMetadata {
    let model_ref = ModelRef::new(provider_id("kilocode"), model);
    BuiltInModelMetadata {
        advertised_metadata: None,
        default_verbosity: default_verbosity_for_model(&model_ref),
        model_ref,
        display_name: display_name.into(),
        description: format!(
            "Holon conservative built-in metadata for the Kilo Gateway {display_name} virtual model."
        ),
        context_window_tokens: Some(context_window_tokens),
        effective_context_window_percent: DEFAULT_EFFECTIVE_CONTEXT_WINDOW_PERCENT,
        auto_compact_token_limit: None,
        default_max_output_tokens: None,
        max_output_tokens_upper_limit: Some(max_output_tokens),
        tool_output_truncation_estimated_tokens: Some(
            DEFAULT_TOOL_OUTPUT_TRUNCATION_ESTIMATED_TOKENS,
        ),
        capabilities: ModelCapabilityFlags {
            image_input,
            supports_reasoning: true,
            ..ModelCapabilityFlags::default()
        },
        reasoning_effort_options: Vec::new(),
        source: ModelMetadataSource::ConservativeBuiltin,
        endpoint: None,
    }
}

pub(super) fn kilocode_entries() -> Vec<BuiltInModelMetadata> {
    vec![
        kilocode_auto_model(
            "kilo-auto/frontier",
            "Kilo Auto Frontier",
            1_000_000,
            128_000,
            true,
        ),
        kilocode_auto_model(
            "kilo-auto/balanced",
            "Kilo Auto Balanced",
            1_000_000,
            65_536,
            true,
        ),
        kilocode_auto_model(
            "kilo-auto/efficient",
            "Kilo Auto Efficient",
            1_000_000,
            65_536,
            true,
        ),
        kilocode_auto_model("kilo-auto/free", "Kilo Auto Free", 256_000, 32_768, false),
        kilocode_auto_model("kilo-auto/small", "Kilo Auto Small", 262_144, 32_768, true),
    ]
}

pub(super) fn opencode_entries() -> Vec<BuiltInModelMetadata> {
    let mut entries = vec![
        BuiltInModelMetadata {
            advertised_metadata: None,
            model_ref: ModelRef::new(provider_id("openrouter"), "auto"),
            display_name: "OpenRouter Auto".into(),
            description: "OpenRouter Auto Router metadata aligned with the official Models API; the selected upstream model and provider are dynamic.".into(),
            context_window_tokens: Some(2_000_000),
            effective_context_window_percent: DEFAULT_EFFECTIVE_CONTEXT_WINDOW_PERCENT,
            auto_compact_token_limit: None,
            default_max_output_tokens: None,
            max_output_tokens_upper_limit: None,
            default_verbosity: None,
            tool_output_truncation_estimated_tokens: Some(
                DEFAULT_TOOL_OUTPUT_TRUNCATION_ESTIMATED_TOKENS,
            ),
            capabilities: ModelCapabilityFlags {
                image_input: true,
                supports_reasoning: true,
                ..ModelCapabilityFlags::default()
            },
            reasoning_effort_options: Vec::new(),
            source: ModelMetadataSource::ConservativeBuiltin,
            endpoint: None,
        },
    ];
    entries.extend(
        OPENCODE_GO_TRANSLATION_OPT_IN
            .iter()
            .map(|(model, preferred)| opencode_go_translation_shell(model, preferred)),
    );
    entries
}
