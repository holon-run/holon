//! Own exactly the extra Input-preparation selector before entering Scheduling.
use crate::runtime::{
    input_evidence_budget::InputEvidenceBudgetLedger,
    resident_input_evidence::InputEvidenceScope,
    resident_scheduling::{SchedulingCaptureRequest, SCHEDULING_HISTORY_WINDOW},
};
use crate::runtime_db::scheduling_snapshot::SchedulingDomainLoadRequest;
use anyhow::Result;

pub(super) struct PreparedSchedulingRequest {
    pub(super) request: SchedulingDomainLoadRequest,
}
impl PreparedSchedulingRequest {
    pub(super) fn new(
        _scope: &InputEvidenceScope,
        capture: Option<&SchedulingCaptureRequest>,
        record_limit: usize,
        byte_limit: usize,
        _ledger: &InputEvidenceBudgetLedger,
    ) -> Result<Self> {
        let capture = if let Some(capture) = capture {
            SchedulingCaptureRequest {
                include_live: capture.include_live,
                // An owner publication always carries the full history
                // window. A caller's `history_limit` only narrows the keys
                // it selects; it must never shrink the shared coverage that
                // later `current()` readers validate against.
                history_limit: SCHEDULING_HISTORY_WINDOW,
                required_keys: capture.required_keys.clone(),
            }
        } else {
            SchedulingCaptureRequest::current()
        };
        Ok(Self {
            request: SchedulingDomainLoadRequest {
                capture,
                record_limit,
                byte_limit,
            },
        })
    }
}

#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
mod tests;
