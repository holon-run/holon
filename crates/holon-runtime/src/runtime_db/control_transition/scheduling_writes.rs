//! Scheduling facts share Control's existing SQL, receipt and cancellation ACK.
use super::*;
use crate::runtime::{
    input_evidence_budget::InputEvidenceBudgetLedger,
    resident_input_evidence::InputEvidenceScope,
    resident_scheduling::{SchedulingFamily, SchedulingKey},
};
use crate::runtime_db::scheduling_snapshot::{self as scheduling, SchedulingDomainLoadRequest};

pub(super) struct ControlSchedulingWrites<'tx, 'conn> {
    proof: scheduling::ExistingSchedulingMaintenanceProof<'tx, 'conn>,
    request: SchedulingDomainLoadRequest,
    actual: BTreeSet<SchedulingKey>,
    qualified: BTreeSet<SchedulingKey>,
}
pub(super) struct ControlSchedulingFacts {
    pub(super) facts: scheduling::CommittedSchedulingFacts,
    pub(super) actual: BTreeSet<SchedulingKey>,
}
pub(super) fn prepare_control_scheduling_writes_tx<'tx, 'conn>(
    tx: &'tx Transaction<'conn>,
    command: &PreparedControl,
    request: &SchedulingDomainLoadRequest,
    ledger: &InputEvidenceBudgetLedger,
) -> Result<ControlSchedulingWrites<'tx, 'conn>> {
    let scope = InputEvidenceScope {
        agent_id: command.key.agent_id.clone(),
        identity_incarnation: command.key.identity_incarnation,
    };
    let mut keys = BTreeSet::new();
    keys.extend(
        command
            .expected
            .timers
            .iter()
            .map(|t| SchedulingKey::new(SchedulingFamily::Timer, &t.id)),
    );
    for wake in &command.expected.pending_timer_wakes {
        keys.insert(SchedulingKey::new(SchedulingFamily::Timer, &wake.timer_id));
        keys.insert(SchedulingKey::wake(&wake.timer_id, &wake.message_id));
    }
    keys.extend(
        command
            .expected
            .external_triggers
            .iter()
            .map(|t| SchedulingKey::new(SchedulingFamily::ExternalTrigger, &t.external_trigger_id)),
    );
    let proof =
        scheduling::prepare_existing_scheduling_maintenance_tx(tx, &scope, &keys, request, ledger)?;
    let qualified = proof.qualified_keys().cloned().collect();
    Ok(ControlSchedulingWrites {
        proof,
        request: request.clone(),
        actual: BTreeSet::new(),
        qualified,
    })
}
impl ControlSchedulingWrites<'_, '_> {
    pub(super) fn timer_written(&mut self, id: &str) {
        self.actual
            .insert(SchedulingKey::new(SchedulingFamily::Timer, id));
    }
    pub(super) fn wake_written(&mut self, timer: &str, message: &str) {
        self.actual.insert(SchedulingKey::wake(timer, message));
    }
    pub(super) fn trigger_written(&mut self, id: &str) {
        self.actual
            .insert(SchedulingKey::new(SchedulingFamily::ExternalTrigger, id));
    }
    pub(super) fn finish(
        self,
        tx: &Transaction<'_>,
        state: &AgentState,
    ) -> Result<ControlSchedulingFacts> {
        let actual = self.actual.intersection(&self.qualified).cloned().collect();
        let facts = scheduling::register_existing_scheduling_cleanup_tx(
            tx,
            self.proof,
            &self.actual,
            state,
            &self.request,
        )?;
        Ok(ControlSchedulingFacts { facts, actual })
    }
}
