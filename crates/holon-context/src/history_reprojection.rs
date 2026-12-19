//! Single-path history acquisition policy and selected-window metadata.

use crate::projection_eval::{HistorySelector, ProjectionOutcome};

/// Frozen acquisition policy, selected before opening the SQLite view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextHistoryPreparation {
    pub work_item_scoped_window: usize,
    pub window_source: &'static str,
}

impl Default for ContextHistoryPreparation {
    fn default() -> Self {
        Self {
            work_item_scoped_window:
                crate::context_management::DEFAULT_WORK_ITEM_SCOPED_WINDOW_MESSAGES,
            window_source: "default",
        }
    }
}

/// Diagnostic summary of the single history source selected during snapshot
/// acquisition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HistorySelectionMetadata {
    pub selector: HistorySelector,
    pub fallback_reason: Option<&'static str>,
    pub outcome: ProjectionOutcome,
    pub window_scope: &'static str,
    pub window_limit: usize,
    pub window_source: &'static str,
    pub turns_loaded: usize,
}

impl Default for HistorySelectionMetadata {
    fn default() -> Self {
        Self {
            selector: HistorySelector::RecentTurns,
            fallback_reason: Some("no_current_work_item"),
            outcome: ProjectionOutcome::Fallback,
            window_scope: "agent_recent",
            window_limit: 0,
            window_source: "context_config",
            turns_loaded: 0,
        }
    }
}
