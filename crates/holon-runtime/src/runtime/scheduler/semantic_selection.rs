use super::*;
use async_trait::async_trait;
#[cfg(test)]
pub(crate) use holon_scheduler::selection::AutonomousContinuationSnapshotIdentity;
use holon_scheduler::selection::{
    autonomous_continuation_context, finish_autonomous_selection, AutonomousContinuationSelection,
};
pub(crate) use holon_scheduler::selection::{
    AutonomousContinuationCandidate, AutonomousContinuationProposal,
    AutonomousContinuationSelectionContext, SemanticCandidateSelectionHookError,
    SemanticCandidateSelectionHookErrorKind, SemanticCandidateSelectionHookResult,
};

#[async_trait]
pub(crate) trait AsyncSemanticCandidateSelectionHook: Send + Sync {
    async fn select_autonomous_continuation(
        &self,
        context: &AutonomousContinuationSelectionContext,
    ) -> Result<SemanticCandidateSelectionHookResult, SemanticCandidateSelectionHookError>;
}

pub(crate) trait SemanticCandidateSelectionHook: Send + Sync {
    fn select_autonomous_continuation(
        &self,
        context: &AutonomousContinuationSelectionContext,
    ) -> Result<SemanticCandidateSelectionHookResult, SemanticCandidateSelectionHookError>;
}

pub(crate) struct StaticSemanticCandidateSelectionHook;

impl SemanticCandidateSelectionHook for StaticSemanticCandidateSelectionHook {
    fn select_autonomous_continuation(
        &self,
        context: &AutonomousContinuationSelectionContext,
    ) -> Result<SemanticCandidateSelectionHookResult, SemanticCandidateSelectionHookError> {
        Ok(SemanticCandidateSelectionHookResult::Propose(
            AutonomousContinuationProposal {
                snapshot_identity: context.snapshot_identity.clone(),
                candidate: context.baseline.clone(),
            },
        ))
    }
}

pub(crate) fn select_autonomous_continuation_with_hook(
    projection: &SchedulerProjection,
    hook: Option<&dyn SemanticCandidateSelectionHook>,
) -> Option<AutonomousContinuationSelection> {
    let context = autonomous_continuation_context(&projection.decision_facts())?;
    let result = if context.candidates.len() > 1 {
        hook.map(|hook| hook.select_autonomous_continuation(&context))
    } else {
        None
    };
    Some(finish_autonomous_selection(context, result))
}

pub(crate) async fn select_autonomous_continuation_with_async_hook(
    projection: &SchedulerProjection,
    hook: Option<&dyn AsyncSemanticCandidateSelectionHook>,
) -> Option<AutonomousContinuationSelection> {
    let context = autonomous_continuation_context(&projection.decision_facts())?;
    let result = match hook {
        Some(hook) if context.candidates.len() > 1 => {
            Some(hook.select_autonomous_continuation(&context).await)
        }
        _ => None,
    };
    Some(finish_autonomous_selection(context, result))
}

pub(crate) fn resolve_autonomous_continuation_work_item<'a>(
    projection: &'a SchedulerProjection,
    selection: &AutonomousContinuationSelection,
) -> Option<(&'a WorkItemRecord, WorkReactivationMode, Option<u64>)> {
    holon_scheduler::selection::resolve_autonomous_continuation_work_item(
        &projection.decision_facts(),
        selection,
    )
}
