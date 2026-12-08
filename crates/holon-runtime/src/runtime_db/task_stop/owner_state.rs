//! Same-view original identity/State-presence observation, never Task readiness.
use super::*;

pub(crate) struct OriginalTaskStopOwnerState {
    unavailable: Option<TaskStopPhaseInstallMode>,
}
impl OriginalTaskStopOwnerState {
    pub(crate) fn owner_state_unavailable(&self) -> bool {
        matches!(
            self.unavailable,
            Some(TaskStopPhaseInstallMode::NoState | TaskStopPhaseInstallMode::Retired)
        )
    }
}
pub(crate) fn observe_original_task_stop_owner_state_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
) -> Result<OriginalTaskStopOwnerState> {
    let unavailable = phase::observe_original_task_stop_state_tx(tx, scope)?;
    Ok(OriginalTaskStopOwnerState { unavailable })
}
