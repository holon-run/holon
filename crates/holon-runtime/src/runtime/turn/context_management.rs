//! Runtime environment lookup for context policy.

use crate::config::ModelRouteRef;
use crate::projection_eval::HistorySelector;

use holon_context::context_management::{
    configured_history_selector_with_lookup,
    configured_work_item_scoped_window_messages_with_lookup, HistoryWindowMessages,
};
pub(super) use holon_context::context_management::{
    context_management_diagnostic, projection_diagnostic, projection_fallback_reason,
};

pub(super) fn configured_work_item_scoped_window_messages() -> HistoryWindowMessages {
    configured_work_item_scoped_window_messages_with_lookup(|key| std::env::var(key).ok())
}

pub(super) fn configured_history_selector(
    agent_id: &str,
    model: &ModelRouteRef,
) -> HistorySelector {
    configured_history_selector_with_lookup(agent_id, model, |key| std::env::var(key).ok())
}
