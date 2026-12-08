//! Same finished binding attempt, exact whole Task receipt, one fresh owner view.
use super::*;
use crate::runtime::{
    input_evidence_budget::InputEvidenceBudgetLedger, resident_task::ResidentTaskDomain,
    OriginalChildTaskProducer,
};
use crate::runtime_db::{
    command_task_terminal as owner,
    input_mutation_receipts::{
        with_fresh_input_mutation_preparation, InputMutationReceipt, InputMutationResolution,
        InputMutationResult, OriginalInputMutationAttempt,
    },
    task_snapshot::{self as tasks, TaskDomainLoadRequest},
    transitions::PreparedInputTransition,
};
use rusqlite::Transaction;
use std::sync::Arc;

#[derive(Debug)]
pub(crate) struct OriginalChildMonitorBindingSparseRecovery {
    attempt: OriginalInputMutationAttempt,
    receipt: InputMutationReceipt,
    _identity: Option<crate::types::AgentIdentityRecord>,
    _mode: owner::CommandTaskTerminalInstallMode,
}
impl OriginalChildMonitorBindingSparseRecovery {
    pub(crate) fn matches_original(&self, attempt: &OriginalInputMutationAttempt) -> bool {
        self.attempt.same_attempt(attempt) && self.receipt.prepared == *attempt.prepared()
    }
    pub(crate) fn receipt(&self) -> &InputMutationReceipt {
        &self.receipt
    }
}
pub(crate) struct OriginalChildMonitorBindingReadView<'a, 'conn> {
    tx: &'a Transaction<'conn>,
    scope: &'a InputEvidenceScope,
    mode: owner::CommandTaskTerminalInstallMode,
    identity: Option<&'a crate::types::AgentIdentityRecord>,
    request: &'a TaskDomainLoadRequest,
    ledger: &'a InputEvidenceBudgetLedger,
}
impl OriginalChildMonitorBindingReadView<'_, '_> {
    pub(crate) fn scope(&self) -> &InputEvidenceScope {
        self.scope
    }
    pub(crate) fn mode(&self) -> owner::CommandTaskTerminalInstallMode {
        self.mode
    }
    pub(crate) fn identity(&self) -> Option<&crate::types::AgentIdentityRecord> {
        self.identity
    }
    pub(crate) fn validate_current_state(
        &mut self,
        tx: &Transaction<'_>,
        expected: &crate::types::AgentState,
    ) -> Result<()> {
        ensure!(
            std::ptr::eq(tx, self.tx)
                && self.mode == owner::CommandTaskTerminalInstallMode::Current,
            "binding Task read has no actual Current owner view"
        );
        let facts =
            crate::runtime_db::context_inputs::ContextDurableRead::new(tx, &self.scope.agent_id)
                .scope_facts()?;
        ensure!(
            facts.identity.as_ref() == self.identity && facts.state.as_deref() == Some(expected),
            "binding-only receipt changed original State/identity facts"
        );
        Ok(())
    }
    pub(crate) fn read_current_tasks(
        &mut self,
        tx: &Transaction<'_>,
        expected: &crate::types::AgentState,
    ) -> Result<Arc<ResidentTaskDomain>> {
        ensure!(
            std::ptr::eq(tx, self.tx)
                && self.mode == owner::CommandTaskTerminalInstallMode::Current,
            "binding Task read has no actual Current owner view"
        );
        let current = tasks::prepare_original_task_recovery_snapshot_with_budget_tx(
            tx,
            self.scope,
            self.request,
            self.ledger,
        )?
        .require_current()?;
        ensure!(
            current.facts.identity.as_ref() == self.identity
                && current.facts.state.as_deref() == Some(expected),
            "binding-only receipt changed original State/identity facts"
        );
        Ok(Arc::new(current.resident))
    }
}
impl crate::runtime_db::RuntimeDb {
    pub(crate) fn with_original_child_monitor_binding_recovery<T>(
        &self,
        attempt: &OriginalInputMutationAttempt,
        source: &OriginalChildTaskProducer,
        prepared: &PreparedInputTransition,
        request: &TaskDomainLoadRequest,
        ledger: &InputEvidenceBudgetLedger,
        read: impl FnOnce(
            &Transaction<'_>,
            &mut OriginalChildMonitorBindingReadView<'_, '_>,
        ) -> Result<T>,
    ) -> Result<Option<(OriginalChildMonitorBindingSparseRecovery, T)>> {
        let intent = prepared
            .original_child_monitor_binding()
            .context("binding recovery lacks original facet")?;
        ensure!(
            &intent.original == source.address()
                && attempt.prepared() == prepared.descriptor()
                && attempt.prepared().scopes() == std::slice::from_ref(&source.address().scope),
            "binding recovery changed its exact original attempt"
        );
        let scope = &source.address().scope;
        with_fresh_input_mutation_preparation(self, attempt, |tx, resolution| {
            let InputMutationResolution::Present(receipt) = resolution else {
                return Ok(None);
            };
            ensure!(
                matches!(&receipt.outcome.result,InputMutationResult::Task{task_id,deletion:None,stop:None}
                if task_id==&source.address().admitted.key.id),
                "binding exact receipt has another Task result"
            );
            let observation = owner::observe_original_owner_tx(tx, scope)?;
            let mode = observation.mode;
            let value = read(
                tx,
                &mut OriginalChildMonitorBindingReadView {
                    tx,
                    scope,
                    mode,
                    identity: observation.identity.as_ref(),
                    request,
                    ledger,
                },
            )?;
            Ok(Some((
                OriginalChildMonitorBindingSparseRecovery {
                    attempt: attempt.clone(),
                    receipt,
                    _identity: observation.identity,
                    _mode: mode,
                },
                value,
            )))
        })
    }
}
