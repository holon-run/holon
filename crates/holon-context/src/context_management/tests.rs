use std::collections::BTreeMap;

use async_trait::async_trait;
use holon_domain::model_values::ModelRouteRef;
use holon_provider::provider::{
    AgentProvider, ProviderPromptCapability, ProviderTurnRequest, ProviderTurnResponse,
};

use super::{
    configured_history_selector_with_lookup,
    configured_work_item_scoped_window_messages_with_lookup,
    estimate_context_management_eligible_tool_results, parse_configured_history_selector,
    ConversationMessage, HistorySelector, HistoryWindowPolicySource, ModelBlock, ToolResultBlock,
};

#[test]
fn history_selector_defaults_to_work_item_scoped() {
    assert_eq!(parse_configured_history_selector("unknown"), None);
    assert_eq!(
        parse_configured_history_selector(" work_item_scoped "),
        Some(HistorySelector::WorkItemScoped)
    );
    let model = ModelRouteRef::parse("openai@default/gpt-5").unwrap();
    assert_eq!(
        configured_history_selector_with_lookup("agent-1", &model, |_| None),
        HistorySelector::WorkItemScoped
    );
}

#[test]
fn work_item_scoped_window_policy_parses_caps_and_falls_back() {
    let policy =
        configured_work_item_scoped_window_messages_with_lookup(|_| Some("128".to_string()));
    assert_eq!(policy.limit, 128);
    assert_eq!(policy.source, HistoryWindowPolicySource::Environment);

    let capped =
        configured_work_item_scoped_window_messages_with_lookup(|_| Some("999".to_string()));
    assert_eq!(capped.limit, 512);
    assert_eq!(capped.source, HistoryWindowPolicySource::Environment);

    for invalid in ["0", "invalid"] {
        let fallback =
            configured_work_item_scoped_window_messages_with_lookup(|_| Some(invalid.to_string()));
        assert_eq!(fallback.limit, 64);
        assert_eq!(fallback.source, HistoryWindowPolicySource::Default);
    }
}

#[test]
fn history_selector_precedence_and_invalid_fallback() {
    let model = ModelRouteRef::parse("openai@default/gpt-5").unwrap();
    let agent_key = "HOLON_CONTEXT_HISTORY_SELECTOR_AGENT_AGENT_1";
    let model_key = "HOLON_CONTEXT_HISTORY_SELECTOR_MODEL_OPENAI_DEFAULT_GPT_5";
    let provider_key = "HOLON_CONTEXT_HISTORY_SELECTOR_PROVIDER_OPENAI";
    let global_key = "HOLON_CONTEXT_HISTORY_SELECTOR";

    let cases: &[(&str, &[(&str, &str)], HistorySelector)] = &[
        (
            "agent_beats_model_provider_global",
            &[
                (agent_key, "recent_turns"),
                (model_key, "work_item_scoped"),
                (provider_key, "work_item_scoped"),
                (global_key, "work_item_scoped"),
            ],
            HistorySelector::RecentTurns,
        ),
        (
            "model_beats_provider_global",
            &[
                (model_key, "recent_turns"),
                (provider_key, "work_item_scoped"),
                (global_key, "work_item_scoped"),
            ],
            HistorySelector::RecentTurns,
        ),
        (
            "provider_beats_global",
            &[
                (provider_key, "recent_turns"),
                (global_key, "work_item_scoped"),
            ],
            HistorySelector::RecentTurns,
        ),
        (
            "global_overrides_default",
            &[(global_key, "recent_turns")],
            HistorySelector::RecentTurns,
        ),
        (
            "invalid_higher_priority_falls_back_to_lower_non_default",
            &[(agent_key, "typo"), (global_key, "recent_turns")],
            HistorySelector::RecentTurns,
        ),
    ];

    for &(case, entries, expected) in cases {
        let values: BTreeMap<String, String> = entries
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        let actual = configured_history_selector_with_lookup("agent-1", &model, |key| {
            values.get(key).cloned()
        });
        assert_eq!(actual, expected, "case={case}");
    }
}

struct NoPromptProjectionProvider;

#[async_trait]
impl AgentProvider for NoPromptProjectionProvider {
    async fn complete_turn(
        &self,
        _request: ProviderTurnRequest,
    ) -> anyhow::Result<ProviderTurnResponse> {
        Err(anyhow::anyhow!("test provider must not be called"))
    }

    fn prompt_capabilities(&self) -> Vec<ProviderPromptCapability> {
        Vec::new()
    }
}

#[test]
fn scoped_projection_requires_a_provider_request_capability() {
    let provider = NoPromptProjectionProvider;
    assert_eq!(
        super::projection_fallback_reason(&provider, HistorySelector::WorkItemScoped),
        Some("provider_projection_capability_unavailable")
    );
    assert_eq!(
        super::projection_fallback_reason(&provider, HistorySelector::RecentTurns),
        None
    );
}

#[test]
fn context_management_eligibility_keeps_recent_and_excludes_risky_results() {
    let tool_names = [
        "ExecCommand",
        "ApplyPatch",
        "ExecCommand",
        "SearchText",
        "ReadFile",
        "ExecCommand",
    ];
    let conversation = vec![
        ConversationMessage::AssistantBlocks(
            tool_names
                .iter()
                .enumerate()
                .map(|(index, name)| ModelBlock::ToolUse {
                    id: format!("call_{index}"),
                    name: (*name).to_string(),
                    input: serde_json::json!({}),
                    kind: holon_provider::provider::ModelToolCallKind::Function,
                    provider_data: None,
                })
                .collect(),
        ),
        ConversationMessage::UserToolResults(
            tool_names
                .iter()
                .enumerate()
                .map(|(index, _)| ToolResultBlock {
                    tool_use_id: format!("call_{index}"),
                    content: format!("result-{index}"),
                    is_error: index == 2,
                    error: None,
                })
                .collect(),
        ),
    ];

    let stats = estimate_context_management_eligible_tool_results(&conversation, 3);

    assert_eq!(stats.eligible_tool_result_count, 1);
    assert_eq!(stats.eligible_tool_result_bytes, "result-0".len());
    assert_eq!(stats.excluded_tool_result_count, 2);
    assert_eq!(stats.retained_recent_tool_result_count, 3);
}
