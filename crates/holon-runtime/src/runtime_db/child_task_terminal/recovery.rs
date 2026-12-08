//! One fresh view of the exact finished child terminal receipt and all its owners.
use super::*;
use crate::runtime::{input_evidence_budget::InputEvidenceBudgetLedger, OriginalChildTaskProducer};
use crate::runtime_db::{
    input_mutation_receipts::{
        with_fresh_input_mutation_preparation, InputMutationReceipt, InputMutationResolution,
        InputMutationResult, OriginalInputMutationAttempt,
    },
    task_snapshot::TaskDomainLoadRequest,
};
use rusqlite::Transaction;

pub(crate) struct OriginalChildTerminalRecovery {
    attempt: OriginalInputMutationAttempt,
    receipt: InputMutationReceipt,
    owners: Vec<(
        InputEvidenceScope,
        super::super::command_task_terminal::CommandTaskOwnerObservation,
    )>,
}
impl OriginalChildTerminalRecovery {
    pub(crate) fn matches_original(&self, attempt: &OriginalInputMutationAttempt) -> bool {
        self.attempt.same_attempt(attempt) && self.receipt.prepared == *attempt.prepared()
    }
    pub(crate) fn receipt(&self) -> &InputMutationReceipt {
        &self.receipt
    }
    pub(crate) fn identity(
        &self,
        scope: &InputEvidenceScope,
    ) -> Option<&crate::types::AgentIdentityRecord> {
        self.owners
            .iter()
            .find(|(s, _)| s == scope)
            .and_then(|(_, owner)| owner.identity.as_ref())
    }
    pub(crate) fn mode(&self, scope: &InputEvidenceScope) -> Result<ChildTaskTerminalInstallMode> {
        self.owners
            .iter()
            .find(|(s, _)| s == scope)
            .map(|(_, owner)| owner.mode.into())
            .context("child recovery owner absent")
    }
}
pub(crate) struct OriginalChildTerminalReadView<'a, 'conn> {
    tx: &'a Transaction<'conn>,
    evidence: &'a OriginalChildTerminalRecovery,
}
impl OriginalChildTerminalReadView<'_, '_> {
    pub(crate) fn validate_tx(
        &self,
        tx: &Transaction<'_>,
        scope: &InputEvidenceScope,
    ) -> Result<()> {
        ensure!(
            std::ptr::eq(tx, self.tx) && self.evidence.receipt.prepared.scopes().contains(scope),
            "child terminal recovery crossed its original fresh view"
        );
        Ok(())
    }
    pub(crate) fn receipt(&self) -> &InputMutationReceipt {
        self.evidence.receipt()
    }
    pub(crate) fn mode(&self, scope: &InputEvidenceScope) -> Result<ChildTaskTerminalInstallMode> {
        self.evidence.mode(scope)
    }
    pub(crate) fn identity(
        &self,
        scope: &InputEvidenceScope,
    ) -> Option<&crate::types::AgentIdentityRecord> {
        self.evidence.identity(scope)
    }
}
impl super::super::RuntimeDb {
    pub(crate) fn with_original_child_terminal_recovery<T>(
        &self,
        attempt: &OriginalInputMutationAttempt,
        source: &OriginalChildTaskProducer,
        request: &TaskDomainLoadRequest,
        ledger: &InputEvidenceBudgetLedger,
        read: impl FnOnce(
            &Transaction<'_>,
            &OriginalChildTerminalReadView<'_, '_>,
            &mut OriginalChildTerminalRecoveryMaterial<'_, '_, '_>,
        ) -> Result<T>,
    ) -> Result<Option<(OriginalChildTerminalRecovery, T)>> {
        ensure!(
            attempt.prepared().family() == InputMutationFamily::Task
                && attempt
                    .prepared()
                    .scopes()
                    .contains(&source.address().scope),
            "child terminal recovery lacks original Task scope"
        );
        with_fresh_input_mutation_preparation(self, attempt, |tx, resolution| {
            let InputMutationResolution::Present(receipt) = resolution else {
                return Ok(None);
            };
            let InputMutationResult::ChildTaskTerminal { ack } = &receipt.outcome.result else {
                return Ok(None);
            };
            ack.validate(attempt.prepared())?;
            ensure!(
                &ack.original == source.address(),
                "fresh child receipt returned another original lease"
            );
            let mut owners = Vec::with_capacity(attempt.prepared().scopes().len());
            for scope in attempt.prepared().scopes() {
                let owner =
                    super::super::command_task_terminal::observe_original_owner_tx(tx, scope)?;
                owners.push((scope.clone(), owner));
            }
            let evidence = OriginalChildTerminalRecovery {
                attempt: attempt.clone(),
                receipt,
                owners,
            };
            let view = OriginalChildTerminalReadView {
                tx,
                evidence: &evidence,
            };
            let mut reader = OriginalChildTerminalRecoveryMaterial {
                view: &view,
                request,
                ledger,
            };
            let value = read(tx, &view, &mut reader)?;
            Ok(Some((evidence, value)))
        })
    }
}

/// Every State/head acquisition is limited by the exact original fresh receipt.
pub(crate) struct OriginalChildTerminalRecoveryMaterial<'a, 'tx, 'conn> {
    view: &'a OriginalChildTerminalReadView<'tx, 'conn>,
    request: &'a TaskDomainLoadRequest,
    ledger: &'a InputEvidenceBudgetLedger,
}
impl OriginalChildTerminalRecoveryMaterial<'_, '_, '_> {
    pub(crate) fn request(&self) -> &TaskDomainLoadRequest {
        self.request
    }
    pub(crate) fn read_primary_state(
        &mut self,
        tx: &Transaction<'_>,
    ) -> Result<crate::types::AgentState> {
        let InputMutationResult::ChildTaskTerminal { ack } = &self.view.receipt().outcome.result
        else {
            unreachable!()
        };
        let scope = &ack.original.scope;
        self.view.validate_tx(tx, scope)?;
        ensure!(
            self.view.mode(scope)? == ChildTaskTerminalInstallMode::Current,
            "child primary State is unavailable"
        );
        super::super::command_task_terminal::read_original_state_tx(tx, scope)
    }
    pub(crate) fn read_primary_input_domains(
        &mut self,
        tx: &Transaction<'_>,
        state: &crate::types::AgentState,
        input: &super::super::input_evidence_snapshot::InputEvidenceLoadRequest,
        episodes: usize,
        work: &crate::runtime::resident_work::WorkCaptureRequest,
        tasks: &crate::runtime::resident_task::TaskCaptureRequest,
        query: Option<&crate::runtime::task_queries::TaskQuerySelection>,
    ) -> Result<super::super::input_preparation::PreparedInputRead> {
        super::super::input_preparation::prepare_child_terminal_input_recovery_tx(
            tx,
            self.view,
            state,
            input,
            episodes,
            self.ledger,
            work,
            tasks,
            query,
        )
    }
    pub(crate) fn read_related_status(
        &mut self,
        tx: &Transaction<'_>,
        scope: &InputEvidenceScope,
        before: &crate::runtime::resident_task::TaskCoverage,
        storage_replayed: bool,
    ) -> Result<crate::runtime::resident_task::CommittedTaskDelta> {
        self.view.validate_tx(tx, scope)?;
        let InputMutationResult::ChildTaskTerminal { ack } = &self.view.receipt().outcome.result
        else {
            unreachable!()
        };
        ensure!(
            scope != &ack.original.scope
                && self.view.mode(scope)? == ChildTaskTerminalInstallMode::Current,
            "child related metadata read has no original Current source"
        );
        let related = ack
            .status_scopes
            .iter()
            .find(|row| &row.scope == scope)
            .context("child related ACK absent")?;
        super::super::task_snapshot::read_child_status_metadata_for_scope_tx(
            tx,
            scope,
            before,
            related.revision,
            storage_replayed,
        )
    }
}
impl std::fmt::Debug for OriginalChildTerminalRecovery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OriginalChildTerminalRecovery")
            .field("original", &self.receipt.prepared)
            .finish_non_exhaustive()
    }
}
