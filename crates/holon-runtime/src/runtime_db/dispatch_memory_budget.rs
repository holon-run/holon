//! Transaction-local scope and pointer invariants for final dispatch memory settlement.
use super::*;
use crate::runtime::{
    input_evidence_budget::InputEvidenceBudgetLedger, resident_work::CapturedWork,
};

pub(crate) struct DispatchMemoryTransactionBudget {
    scope: InputEvidenceScope,
    ledger: InputEvidenceBudgetLedger,
    final_admitted: bool,
}

/// The finalizer can only borrow Work validated against the original TX and AgentState.
#[must_use]
pub(crate) struct AdmittedFinalWork<'a, 'conn> {
    work: &'a CapturedWork,
    _budget: &'a DispatchMemoryTransactionBudget,
    tx: &'a Transaction<'conn>,
    state: &'a AgentState,
}

impl AdmittedFinalWork<'_, '_> {
    pub(super) fn work(&self) -> &CapturedWork {
        self.work
    }

    pub(in crate::runtime_db) fn validate_protocol_read(
        &self,
        tx: &Transaction<'_>,
        agent_id: &str,
    ) -> Result<()> {
        ensure!(
            std::ptr::eq(self.tx, tx),
            "closure protocol changed original transaction"
        );
        self.validate_closure_scope(agent_id)
    }

    pub(super) fn validate_final_state(&self, state: &AgentState) -> Result<()> {
        ensure!(
            std::ptr::eq(self.state, state),
            "final memory State changed after admission"
        );
        Ok(())
    }

    pub(crate) fn validate_closure_scope(&self, agent_id: &str) -> Result<()> {
        ensure!(
            self.work.scope == self._budget.scope && self.work.scope.agent_id == agent_id,
            "closure differs from original admitted final Work scope"
        );
        Ok(())
    }

    pub(in crate::runtime_db) fn validate_audit_scope(
        &self,
        tx: &Transaction<'_>,
        agent_id: &str,
        incarnation: u64,
    ) -> Result<()> {
        ensure!(
            std::ptr::eq(self.tx, tx),
            "Audit scope changed original finalizer transaction"
        );
        self.validate_closure_scope(agent_id)?;
        ensure!(
            self._budget.scope.identity_incarnation == incarnation,
            "Audit scope differs from original finalizer incarnation"
        );
        Ok(())
    }
}

impl DispatchMemoryTransactionBudget {
    pub(crate) fn prepare_tx(
        _tx: &Transaction<'_>,
        memory: &DispatchMemoryIntent,
        _request: &super::super::work_snapshot::WorkDomainLoadRequest,
        ledger: &InputEvidenceBudgetLedger,
    ) -> Result<Self> {
        Ok(Self {
            scope: memory.binding_scope(),
            ledger: ledger.clone(),
            final_admitted: false,
        })
    }

    pub(in crate::runtime_db) fn validate_input_accounting(
        &self,
        scope: &InputEvidenceScope,
        ledger: &InputEvidenceBudgetLedger,
    ) -> Result<()> {
        ensure!(
            self.scope == *scope && self.ledger.same_ledger(ledger),
            "Input scope differs from original Memory scope/ledger"
        );
        Ok(())
    }

    pub(crate) fn work_request(
        &self,
        original: &super::super::work_snapshot::WorkDomainLoadRequest,
    ) -> Result<super::super::work_snapshot::WorkDomainLoadRequest> {
        Ok(original.clone())
    }

    pub(crate) fn before_finalizer_tx(&mut self, _tx: &Transaction<'_>) -> Result<()> {
        Ok(())
    }

    pub(crate) fn capture_final_work<'a, 'conn>(
        &'a mut self,
        tx: &'a Transaction<'conn>,
        work: &'a CapturedWork,
        state: &'a AgentState,
    ) -> Result<AdmittedFinalWork<'a, 'conn>> {
        ensure!(!self.final_admitted, "final Work was already admitted");
        ensure!(
            state.id == self.scope.agent_id,
            "final memory State differs from original scope"
        );
        self.final_admitted = true;
        Ok(AdmittedFinalWork {
            work,
            _budget: self,
            tx,
            state,
        })
    }

    pub(crate) fn detached_member(
        &mut self,
        _keys: &BTreeSet<WorkKey>,
        _refs: &BTreeSet<InputEvidenceKey>,
        _original: &PreparedInputMutation,
    ) -> Result<()> {
        Ok(())
    }
}
