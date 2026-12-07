//! History selection over prepared, bounded views.

use anyhow::Result;
use holon_domain::{MessageEnvelope, WorkItemRecord};

use crate::{
    assembly::{reproject_recent_turns, reproject_work_item_history},
    history::CapturedHistory,
    projection_eval::{HistorySelector, ProjectionEvidenceRef},
    PromptSection,
};

/// Frozen acquisition policy, selected before opening the SQLite view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextHistoryPreparation {
    pub selector: crate::projection_eval::HistorySelector,
    pub work_item_scoped_window: Option<usize>,
    pub window_source: &'static str,
}
impl Default for ContextHistoryPreparation {
    fn default() -> Self {
        Self {
            selector: crate::projection_eval::HistorySelector::RecentTurns,
            work_item_scoped_window: None,
            window_source: "context_config",
        }
    }
}

#[derive(Debug, Clone)]
pub enum HistoryReprojection {
    NoCurrentWorkItem,
    NoOwnedTurnRecords,
    Rendered {
        section: PromptSection,
        evidence: Vec<ProjectionEvidenceRef>,
        turns_loaded: usize,
    },
}

/// The two views come from one acquisition. The caller retains the backing
/// allocations and can reuse them when adopting a projection.
pub struct CapturedReprojection<'a> {
    pub recent: CapturedHistory<'a>,
    pub scoped: Option<(usize, CapturedHistory<'a>)>,
    pub recent_evidence: &'a [ProjectionEvidenceRef],
    pub current_message: &'a MessageEnvelope,
    pub current_work_item: Option<&'a WorkItemRecord>,
}

impl CapturedReprojection<'_> {
    pub fn project(
        &self,
        selector: HistorySelector,
        budget: usize,
        window_limit: usize,
    ) -> Result<HistoryReprojection> {
        match selector {
            HistorySelector::RecentTurns => Ok(reproject_recent_turns(
                self.recent,
                self.current_message,
                self.current_work_item,
                budget,
            )
            .map_or(HistoryReprojection::NoOwnedTurnRecords, |section| {
                HistoryReprojection::Rendered {
                    section,
                    evidence: self.recent_evidence.to_vec(),
                    turns_loaded: self.recent.turn_records.iter().len(),
                }
            })),
            HistorySelector::WorkItemScoped => {
                let Some(work_item) = self.current_work_item else {
                    return Ok(HistoryReprojection::NoCurrentWorkItem);
                };
                let history = prepared_history_window(self.scoped, window_limit)?;
                Ok(
                    reproject_work_item_history(history, self.current_message, work_item, budget)
                        .map_or(HistoryReprojection::NoOwnedTurnRecords, |projection| {
                            HistoryReprojection::Rendered {
                                section: projection.section,
                                evidence: projection.evidence,
                                turns_loaded: projection.turns_loaded,
                            }
                        }),
                )
            }
        }
    }
}

pub fn prepared_history_window<T>(prepared: Option<(usize, T)>, window: usize) -> Result<T> {
    let (observed_window, history) = prepared.ok_or_else(|| {
        anyhow::anyhow!("work-item history requires explicit snapshot preparation")
    })?;
    anyhow::ensure!(
        observed_window == window,
        "work-item history policy change requires explicit snapshot preparation"
    );
    Ok(history)
}
