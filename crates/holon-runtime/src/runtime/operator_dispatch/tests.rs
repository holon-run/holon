use super::*;

fn capability(
    kind: ProviderNativeWebSearchKind,
    provider_id: &str,
    model_ref: &str,
    transport: &str,
    tool_type: &str,
    backend_kind: &str,
) -> crate::provider::ProviderBuiltinWebSearchCapability {
    crate::provider::ProviderBuiltinWebSearchCapability {
        kind,
        provider_id: provider_id.into(),
        provider_model_ref: model_ref.into(),
        provider_transport: transport.into(),
        provider_base_url: "https://api.example.test".into(),
        advertised_tool_type: tool_type.into(),
        backend_kind: backend_kind.into(),
    }
}

fn search_config() -> crate::web::WebSearchConfig {
    crate::web::WebSearchConfig::default()
}

fn tool_spec(name: &str) -> ToolSpec {
    ToolSpec {
        name: name.into(),
        description: "test tool".into(),
        input_schema: serde_json::json!({"type": "object"}),
        freeform_grammar: None,
    }
}

#[test]
fn managed_web_search_tool_stays_visible_when_builtin_search_not_selected() {
    let tools = filter_native_web_search_tools(
        vec![
            tool_spec(crate::tool::tools::web_search::NAME),
            tool_spec("read_file"),
        ],
        false,
    );

    assert!(tools
        .iter()
        .any(|tool| tool.name == crate::tool::tools::web_search::NAME));
}

#[test]
fn managed_web_search_tool_stays_visible_when_builtin_search_selected() {
    let tools = filter_native_web_search_tools(
        vec![
            tool_spec(crate::tool::tools::web_search::NAME),
            tool_spec("read_file"),
        ],
        true,
    );

    assert!(tools
        .iter()
        .any(|tool| tool.name == crate::tool::tools::web_search::NAME));
    assert!(tools.iter().any(|tool| tool.name == "read_file"));
}

#[test]
fn native_web_search_request_uses_static_capability_without_probe() {
    let native_provider = ("openai-native".to_string(), WebProviderKind::OpenAiNative);
    let selection = native_web_search_request_for_config(
        Some(capability(
            ProviderNativeWebSearchKind::OpenAi,
            "openai-native",
            "openai/gpt-test",
            "openai_responses",
            "web_search_preview",
            "openai_web_search",
        )),
        Some(&native_provider),
        &search_config(),
    );

    let request = selection.request.expect("static capability should select");
    assert_eq!(request.kind, ProviderNativeWebSearchKind::OpenAi);
    assert_eq!(request.advertised_tool_type, "web_search_preview");
}

#[test]
fn native_web_search_request_accepts_gemini_google_search_capability() {
    let native_provider = ("gemini-native".to_string(), WebProviderKind::GeminiNative);
    let selection = native_web_search_request_for_config(
        Some(capability(
            ProviderNativeWebSearchKind::Gemini,
            "gemini",
            "gemini/gemini-test",
            "gemini_generate_content",
            "google_search",
            "gemini_web_search",
        )),
        Some(&native_provider),
        &search_config(),
    );

    let request = selection
        .request
        .expect("gemini google_search capability should select");
    assert_eq!(request.kind, ProviderNativeWebSearchKind::Gemini);
    assert_eq!(request.advertised_tool_type, "google_search");
    assert_eq!(request.backend_kind, "gemini_web_search");
}

#[test]
fn native_web_search_request_rejects_gemini_capability_on_other_transports() {
    let native_provider = ("gemini-native".to_string(), WebProviderKind::GeminiNative);
    let selection = native_web_search_request_for_config(
        Some(capability(
            ProviderNativeWebSearchKind::Gemini,
            "gemini",
            "gemini/gemini-test",
            "openai_responses",
            "web_search_preview",
            "gemini_web_search",
        )),
        Some(&native_provider),
        &search_config(),
    );

    assert!(selection.request.is_none());
    assert_eq!(
        selection.diagnostics.status,
        BuiltinWebSearchSelectionStatus::Unsupported
    );
}

#[test]
fn native_web_search_request_rejects_invalid_configuration_without_fallback() {
    let native_provider = ("openai-native".to_string(), WebProviderKind::OpenAiNative);
    let selection = native_web_search_request_for_config(
        Some(capability(
            ProviderNativeWebSearchKind::OpenAi,
            "openai-native",
            "openai/gpt-test",
            "unsupported_transport",
            "web_search_preview",
            "openai_web_search",
        )),
        Some(&native_provider),
        &search_config(),
    );

    assert!(selection.request.is_none());
    assert_eq!(
        selection.diagnostics.status,
        BuiltinWebSearchSelectionStatus::Unsupported
    );
    let reason = selection.diagnostics.reason.expect("configuration error");
    assert!(reason.contains("update the provider, model, endpoint"));
}

#[test]
fn native_web_search_request_requires_matching_model_provider() {
    let native_provider = ("openai-native".to_string(), WebProviderKind::OpenAiNative);
    let selection = native_web_search_request_for_config(
        Some(capability(
            ProviderNativeWebSearchKind::Anthropic,
            "anthropic",
            "anthropic/claude-test",
            "anthropic_messages",
            "web_search_20250305",
            "anthropic_web_search",
        )),
        Some(&native_provider),
        &search_config(),
    );

    assert!(selection.request.is_none());
    assert_eq!(
        selection.diagnostics.status,
        BuiltinWebSearchSelectionStatus::NotRequested
    );
}

#[test]
fn native_web_search_request_clamps_max_results() {
    let native_provider = ("openai-native".to_string(), WebProviderKind::OpenAiNative);
    let mut config = search_config();
    config.max_results = 0;
    let selection = native_web_search_request_for_config(
        Some(capability(
            ProviderNativeWebSearchKind::OpenAi,
            "openai-native",
            "openai/gpt-test",
            "openai_responses",
            "web_search_preview",
            "openai_web_search",
        )),
        Some(&native_provider),
        &config,
    );

    assert_eq!(
        selection.request.expect("valid capability").max_results,
        Some(1)
    );
}

#[test]
fn builtin_web_search_selection_diagnostics_sanitizes_base_url() {
    let mut capability = capability(
        ProviderNativeWebSearchKind::OpenAi,
        "openai-codex",
        "openai-codex/gpt-codex-test",
        "openai_codex_responses",
        "web_search",
        "openai_codex_web_search",
    );
    capability.provider_base_url = "https://user:secret@example.test/path?token=abc#frag".into();

    let diagnostics = builtin_web_search_selection_diagnostics(
        Some(&capability),
        BuiltinWebSearchSelectionStatus::Selected,
        None,
    );

    assert_eq!(
        diagnostics.provider_base_url.as_deref(),
        Some("https://example.test/path")
    );
}
