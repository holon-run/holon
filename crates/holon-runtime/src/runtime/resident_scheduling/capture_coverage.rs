//! Clone the selected coverage without a discarded full-domain copy.
use super::*;

pub(super) fn clone_selected_coverage(
    coverage: &SchedulingCoverage,
    request: &SchedulingCaptureRequest,
    selected: &BTreeSet<SchedulingKey>,
) -> Result<SchedulingCoverage> {
    Ok(SchedulingCoverage {
        revision: coverage.revision,
        active_timers_complete: request.include_live && coverage.active_timers_complete,
        pending_wakes_complete: request.include_live && coverage.pending_wakes_complete,
        active_triggers_complete: request.include_live && coverage.active_triggers_complete,
        active_timers: if request.include_live {
            coverage.active_timers.clone()
        } else {
            BTreeSet::new()
        },
        pending_wakes: if request.include_live {
            coverage.pending_wakes.clone()
        } else {
            BTreeSet::new()
        },
        active_triggers: if request.include_live {
            coverage.active_triggers.clone()
        } else {
            BTreeSet::new()
        },
        history: coverage
            .history
            .iter()
            .map(|(family, history)| {
                (
                    *family,
                    SchedulingHistory {
                        keys: history.keys[..history.keys.len().min(request.history_limit)]
                            .to_vec(),
                        loaded_keys: history.loaded_keys
                            [..history.loaded_keys.len().min(request.history_limit)]
                            .to_vec(),
                        is_exhaustive: history.is_exhaustive
                            && history.keys.len() <= request.history_limit,
                    },
                )
            })
            .collect(),
        required_keys: request.required_keys.clone(),
        observations: coverage
            .observations
            .iter()
            .filter(|observation| selected.contains(&observation.key))
            .cloned()
            .collect(),
    })
}
