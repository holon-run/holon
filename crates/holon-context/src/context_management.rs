//! Context management eligibility diagnostics for tool results.

use crate::projection_eval::{HistorySelector, ProjectionDiagnostics, ProjectionOutcome};
use holon_domain::model_values::ModelRouteRef;
use holon_provider::provider::{
    AgentProvider, ConversationMessage, ModelBlock, ProviderPromptCapability, ProviderTurnRequest,
    ToolResultBlock,
};
use serde_json::Value;

const DEFAULT_WORK_ITEM_SCOPED_WINDOW_MESSAGES: usize = 64;
const MAX_WORK_ITEM_SCOPED_WINDOW_MESSAGES: usize = 512;
const WORK_ITEM_SCOPED_WINDOW_MESSAGES_ENV: &str = "HOLON_CONTEXT_WORK_ITEM_SCOPED_WINDOW_MESSAGES";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryWindowPolicySource {
    Environment,
    Default,
}

impl HistoryWindowPolicySource {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Environment => "env",
            Self::Default => "default",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HistoryWindowMessages {
    pub limit: usize,
    pub source: HistoryWindowPolicySource,
}

pub fn projection_fallback_reason(
    provider: &dyn AgentProvider,
    selector: HistorySelector,
) -> Option<&'static str> {
    if selector == HistorySelector::RecentTurns {
        return None;
    }
    let capabilities = provider.prompt_capabilities();
    if capabilities.contains(&ProviderPromptCapability::FullRequestOnly)
        || capabilities.contains(&ProviderPromptCapability::PromptCacheKey)
        || capabilities.contains(&ProviderPromptCapability::PromptCacheBlocks)
    {
        None
    } else {
        Some("provider_projection_capability_unavailable")
    }
}

pub fn configured_history_selector_with_lookup(
    agent_id: &str,
    model: &ModelRouteRef,
    mut lookup: impl FnMut(&str) -> Option<String>,
) -> HistorySelector {
    let model_ref = format!(
        "{}@{}/{}",
        model.provider.as_str(),
        model.endpoint.as_str(),
        model.model
    );
    let keys = [
        format!(
            "HOLON_CONTEXT_HISTORY_SELECTOR_AGENT_{}",
            selector_env_component(agent_id)
        ),
        format!(
            "HOLON_CONTEXT_HISTORY_SELECTOR_MODEL_{}",
            selector_env_component(&model_ref)
        ),
        format!(
            "HOLON_CONTEXT_HISTORY_SELECTOR_PROVIDER_{}",
            selector_env_component(model.provider.as_str())
        ),
        "HOLON_CONTEXT_HISTORY_SELECTOR".to_string(),
    ];
    keys.iter()
        .find_map(|key| lookup(key).and_then(|value| parse_configured_history_selector(&value)))
        .unwrap_or(HistorySelector::WorkItemScoped)
}

pub fn configured_work_item_scoped_window_messages_with_lookup(
    mut lookup: impl FnMut(&str) -> Option<String>,
) -> HistoryWindowMessages {
    let parsed = lookup(WORK_ITEM_SCOPED_WINDOW_MESSAGES_ENV)
        .and_then(|value| value.trim().parse::<usize>().ok())
        .filter(|value| *value > 0);
    match parsed {
        Some(messages) => HistoryWindowMessages {
            limit: messages.min(MAX_WORK_ITEM_SCOPED_WINDOW_MESSAGES),
            source: HistoryWindowPolicySource::Environment,
        },
        None => HistoryWindowMessages {
            limit: DEFAULT_WORK_ITEM_SCOPED_WINDOW_MESSAGES,
            source: HistoryWindowPolicySource::Default,
        },
    }
}

fn selector_env_component(value: &str) -> String {
    value
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect()
}

fn parse_configured_history_selector(value: &str) -> Option<HistorySelector> {
    match value.trim() {
        "work_item_scoped" => Some(HistorySelector::WorkItemScoped),
        "recent_turns" => Some(HistorySelector::RecentTurns),
        _ => None,
    }
}

pub fn projection_diagnostic(
    prompt: &crate::effective_prompt::RenderedPrompt,
    selector: HistorySelector,
    fallback_reason: Option<&str>,
    history_window_scope: &str,
    history_window_limit: usize,
    history_window_turns_loaded: usize,
    history_window_source: &str,
    history_window_budget_tokens: usize,
    outcome: ProjectionOutcome,
) -> Value {
    let manifest = prompt.projection_manifest_for_selector(selector);
    let mut diagnostic = manifest
        .diagnostics
        .clone()
        .unwrap_or_else(|| {
            ProjectionDiagnostics::new(selector, "request_scoped_projection", None, 0, 0, 0)
        })
        .with_history_window(
            history_window_scope,
            history_window_limit,
            history_window_turns_loaded,
            history_window_source,
            history_window_budget_tokens,
        )
        .with_manifest_invariants(&manifest)
        .with_projection_outcome(outcome);
    if let Some(reason) = fallback_reason {
        diagnostic = diagnostic
            .with_fallback_reason(reason)
            .with_projection_outcome(outcome);
    }
    serde_json::to_value(diagnostic).unwrap_or_else(|_| {
        serde_json::json!({
            "history_selector": selector.as_str(),
            "fallback_reason": fallback_reason,
        })
    })
}

pub fn context_management_diagnostic(
    provider: &dyn AgentProvider,
    request: &ProviderTurnRequest,
) -> Value {
    let Some(policy) = provider.context_management_policy() else {
        return serde_json::json!({
            "enabled": false,
            "disabled_reason": "provider_context_management_not_enabled",
        });
    };

    let stats = estimate_context_management_eligible_tool_results(
        &request.conversation,
        policy.keep_recent_tool_uses,
    );
    serde_json::json!({
        "enabled": true,
        "policy": {
            "provider": policy.provider,
            "strategy": policy.strategy,
            "trigger_input_tokens": policy.trigger_input_tokens,
            "keep_recent_tool_uses": policy.keep_recent_tool_uses,
            "clear_at_least_input_tokens": policy.clear_at_least_input_tokens,
            "clears_tool_results_only": true,
            "excludes_errors": true,
            "excluded_tool_names": ["ApplyPatch"],
        },
        "eligible_tool_result_count": stats.eligible_tool_result_count,
        "eligible_tool_result_bytes": stats.eligible_tool_result_bytes,
        "retained_recent_tool_result_count": stats.retained_recent_tool_result_count,
        "excluded_tool_result_count": stats.excluded_tool_result_count,
    })
}

#[derive(Default)]
pub struct ContextManagementEligibilityStats {
    pub eligible_tool_result_count: usize,
    pub eligible_tool_result_bytes: usize,
    pub retained_recent_tool_result_count: usize,
    pub excluded_tool_result_count: usize,
}

pub fn estimate_context_management_eligible_tool_results(
    conversation: &[ConversationMessage],
    keep_recent_tool_uses: usize,
) -> ContextManagementEligibilityStats {
    let mut tool_names_by_id = std::collections::HashMap::<&str, &str>::new();
    let mut tool_results = Vec::<(&ToolResultBlock, Option<&str>)>::new();
    for message in conversation {
        match message {
            ConversationMessage::AssistantBlocks(blocks) => {
                for block in blocks {
                    if let ModelBlock::ToolUse { id, name, .. } = block {
                        tool_names_by_id.insert(id.as_str(), name.as_str());
                    }
                }
            }
            ConversationMessage::UserToolResults(results) => {
                for result in results {
                    tool_results.push((
                        result,
                        tool_names_by_id.get(result.tool_use_id.as_str()).copied(),
                    ));
                }
            }
            ConversationMessage::UserText(_)
            | ConversationMessage::UserBlocks(_)
            | ConversationMessage::UserImage { .. } => {}
        }
    }

    let recent_start = tool_results.len().saturating_sub(keep_recent_tool_uses);
    let mut stats = ContextManagementEligibilityStats::default();
    for (index, (result, tool_name)) in tool_results.into_iter().enumerate() {
        if index >= recent_start {
            stats.retained_recent_tool_result_count += 1;
            continue;
        }
        if result.is_error || is_context_management_excluded_tool(tool_name) {
            stats.excluded_tool_result_count += 1;
            continue;
        }
        stats.eligible_tool_result_count += 1;
        stats.eligible_tool_result_bytes = stats
            .eligible_tool_result_bytes
            .saturating_add(result.content.len());
    }
    stats
}

pub fn is_context_management_excluded_tool(tool_name: Option<&str>) -> bool {
    matches!(tool_name, Some(holon_tools::names::APPLY_PATCH))
}

#[cfg(test)]
mod tests;
