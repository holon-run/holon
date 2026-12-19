//! Runtime environment lookup for context policy.

use holon_context::context_management::{
    configured_work_item_scoped_window_messages_with_lookup, HistoryWindowMessages,
};
pub(super) use holon_context::context_management::{
    context_management_diagnostic, projection_diagnostic,
};

pub(super) fn configured_work_item_scoped_window_messages() -> HistoryWindowMessages {
    configured_work_item_scoped_window_messages_with_lookup(|key| std::env::var(key).ok())
}
