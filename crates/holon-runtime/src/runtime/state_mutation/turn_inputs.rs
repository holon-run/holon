//! A finite terminal or root-scoped read does not replace other consumers' prepared domains.
use super::*;
use crate::runtime::versioned_domain::ScopeLiveness;
use crate::runtime_db::{
    cached_scoped_evidence_reader::CachedScopedEvidenceReader,
    context_inputs::ContextDurableRead,
    input_evidence_snapshot::{
        prepare_input_evidence_with_scope_read_tx, prepare_scoped_input_roots_tx,
        InputEvidenceBootstrapSnapshot, InputEvidenceLoadRequest,
    },
    input_preparation::turn_inputs::{self, TurnInputMembers, TurnInputSelector},
};

impl RuntimeMutation {
    pub(in crate::runtime) fn primary_owner_epoch(&self) -> u64 {
        self.reservations[self.primary_index].owner_epoch()
    }

    pub(in crate::runtime) fn capture_non_candidate_published_root(
        &self,
        context: &'static str,
    ) -> Result<Arc<super::super::resident_state::AgentSnapshot>> {
        let root = self.capture_published_root()?;
        anyhow::ensure!(root.state.as_ref() == &self.candidate.state, "{context}");
        Ok(root)
    }

    /// Acquires one bounded root-scoped `CapturedInputEvidence` cut on
    /// `preparation_readers` (`VersionedEvidenceCache`) fenced against the held
    /// `Ready` `AgentSnapshot` (`PublicationToken`, `control_revision`, and
    /// optional `work` / `task` domain revisions) without mutating or reading
    /// `AgentSnapshot.input_evidence` (`#6049`, Stage 5).
    pub(in crate::runtime) fn capture_scoped_input_roots_read(
        &self,
        label: &'static str,
        mandatory_roots: std::collections::BTreeSet<
            super::super::resident_input_evidence::InputEvidenceKey,
        >,
        interrupted_sources: std::collections::BTreeSet<String>,
        include_live_execution_roots: bool,
        expected_work_revision: Option<u64>,
        expected_task_revision: Option<u64>,
    ) -> Result<super::super::resident_input_evidence::CapturedInputEvidence> {
        let root = self.capture_non_candidate_published_root(
            "scoped input root read cannot consume a private candidate",
        )?;
        let scope = self.input_evidence_scope();
        let (_, record_limit, byte_limit) = self.context_input_evidence_policy()?;
        let request = InputEvidenceLoadRequest {
            query: None,
            windows: Vec::new(),
            mandatory_roots,
            interrupted_sources,
            selected_completion_brief_ids: Default::default(),
            record_limit,
            byte_limit,
        };
        let budget = &self.runtime.inner.input_evidence_budget;
        let captured = self
            .runtime
            .inner
            .runtime_db
            .read_for_preparation_labelled(label, |tx| {
                let read = ContextDurableRead::new(tx, &scope.agent_id).scope_read()?;
                anyhow::ensure!(
                    read.facts().state.as_deref() == Some(root.state.as_ref())
                        && read.facts().control_revision.is_some(),
                    "scoped input root read differs from the held State"
                );
                let liveness = if read.facts().identity.as_ref().is_some_and(|identity| {
                    identity.status == crate::types::AgentRegistryStatus::Deleting
                }) {
                    ScopeLiveness::ActiveOrDeletingRecovery
                } else {
                    ScopeLiveness::ActiveOnly
                };
                let mut reader = CachedScopedEvidenceReader::new(
                    tx,
                    scope.clone(),
                    &read,
                    liveness,
                    read.facts().control_revision,
                )?;
                if let Some(work_revision) = expected_work_revision {
                    reader = reader.with_work_revision(&scope, work_revision)?;
                }
                if let Some(task_revision) = expected_task_revision {
                    reader = reader.with_task_revision(&scope, task_revision)?;
                }
                let _ = reader;
                prepare_scoped_input_roots_tx(
                    tx,
                    &scope,
                    &request,
                    liveness,
                    &read,
                    include_live_execution_roots,
                    budget,
                )
            })?;
        let post_root = self.capture_published_root()?;
        anyhow::ensure!(
            post_root.token == root.token
                && post_root.token.owner_epoch == self.primary_owner_epoch(),
            "scoped input root publication token changed during read"
        );
        Ok(captured)
    }

    pub(in crate::runtime) fn prepare_terminal_inputs(
        &self,
        request: &InputEvidenceLoadRequest,
        turn: &TurnInputSelector<'_>,
    ) -> Result<(
        TurnInputMembers,
        super::super::resident_input_evidence::CapturedInputEvidence,
    )> {
        let root = self.capture_non_candidate_published_root(
            "terminal read cannot consume a private candidate",
        )?;
        let scope = self.input_evidence_scope();
        let budget = &self.runtime.inner.input_evidence_budget;
        let result = self
            .runtime
            .inner
            .runtime_db
            .read_for_preparation_labelled("turn.prepare_terminal_inputs", |tx| {
                let read = ContextDurableRead::new(tx, &scope.agent_id).scope_read()?;
                anyhow::ensure!(
                    read.facts().state.as_deref() == Some(root.state.as_ref()),
                    "terminal input preparation differs from the held State"
                );
                let members = turn_inputs::select_tx(tx, &scope, turn, request.record_limit)?;
                let mut request = request.clone();
                members.extend_request(&mut request)?;
                let liveness = if read.facts().identity.as_ref().is_some_and(|identity| {
                    identity.status == crate::types::AgentRegistryStatus::Deleting
                }) {
                    ScopeLiveness::ActiveOrDeletingRecovery
                } else {
                    ScopeLiveness::ActiveOnly
                };
                let snapshot = prepare_input_evidence_with_scope_read_tx(
                    tx,
                    &scope,
                    request.borrowed(),
                    liveness,
                    read,
                )?;
                let InputEvidenceBootstrapSnapshot::Current(snapshot) = snapshot else {
                    anyhow::bail!("terminal input scope retired during preparation");
                };
                let inputs = snapshot
                    .resident
                    .with_budget(budget.clone())?
                    .capture_for_request(&request)?;
                // Pending queue Messages are not execution sources for this terminal.
                // Existing Input/Current roles and windows keep their published cut.
                Ok((members, inputs))
            })?;
        let post_root = self.capture_published_root()?;
        anyhow::ensure!(
            post_root.token == root.token
                && post_root.token.owner_epoch == self.primary_owner_epoch(),
            "terminal input publication token changed during read"
        );
        Ok(result)
    }
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
#[path = "stage5_recovery_output_settlement_tests.rs"]
mod stage5_tests;
