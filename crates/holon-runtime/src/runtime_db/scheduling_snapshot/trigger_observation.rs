//! Bounded original producer observations; never an ordinary projection fallback.
use super::*;
use crate::runtime_db::ExternalTriggerRepository;
use crate::types::ExternalTriggerRecord;

pub(crate) struct ExternalTriggerWriterObservation {
    scope: InputEvidenceScope,
    record: Option<ExternalTriggerRecord>,
    current_revision: Option<u64>,
}
impl std::fmt::Debug for ExternalTriggerWriterObservation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExternalTriggerWriterObservation")
            .field("scope", &self.scope)
            .field("record", &self.record)
            .finish_non_exhaustive()
    }
}
impl ExternalTriggerWriterObservation {
    pub(crate) fn record(&self) -> Option<&ExternalTriggerRecord> {
        self.record.as_ref()
    }
    pub(crate) fn current_revision(&self) -> Option<u64> {
        self.current_revision
    }
    pub(crate) fn scope(&self) -> &InputEvidenceScope {
        &self.scope
    }
}

fn observe_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    id: Option<&str>,
    liveness: ScopeLiveness,
    request: &SchedulingDomainLoadRequest,
    ledger: &InputEvidenceBudgetLedger,
    expected_state: Option<&crate::types::AgentState>,
) -> Result<ExternalTriggerWriterObservation> {
    let facts =
        loader::scope_facts(tx, scope, liveness)?.context(SchedulingSnapshotError::RetiredScope)?;
    ensure!(
        expected_state.is_none_or(|state| facts.state.as_deref() == Some(state)),
        "Trigger observation differs from the held State"
    );
    drop(facts);
    let id = if let Some(id) = id {
        Some(id.to_owned())
    } else {
        tx.query_row(
            "SELECT external_trigger_id FROM external_triggers
             WHERE target_agent_id=?1 AND status='active'
             ORDER BY created_at DESC,external_trigger_id ASC LIMIT 1",
            [&scope.agent_id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
    };
    let Some(id) = id else {
        return Ok(ExternalTriggerWriterObservation {
            scope: scope.clone(),
            record: None,
            current_revision: None,
        });
    };
    let key = SchedulingKey::new(SchedulingFamily::ExternalTrigger, id);
    let keys = BTreeSet::from([key.clone()]);
    let proof = prepare(tx, scope, &keys, request, ledger, liveness)?;
    let record = match proof.fact_before(&key) {
        Some(CanonicalSchedulingFact::ExternalTrigger(record)) => Some(record.clone()),
        None => None,
        _ => anyhow::bail!("Trigger observation has another family"),
    };
    Ok(ExternalTriggerWriterObservation {
        scope: scope.clone(),
        record,
        current_revision: proof.had_coverage.then_some(proof.base_revision),
    })
}
impl ExternalTriggerRepository<'_> {
    pub(crate) fn observe_default_for_writer(
        &self,
        scope: &InputEvidenceScope,
        request: &SchedulingDomainLoadRequest,
        ledger: &InputEvidenceBudgetLedger,
        expected_state: Option<&crate::types::AgentState>,
    ) -> Result<ExternalTriggerWriterObservation> {
        self.db.read_for_preparation(|tx| {
            observe_tx(
                tx,
                scope,
                None,
                ScopeLiveness::ActiveOnly,
                request,
                ledger,
                expected_state,
            )
        })
    }
    pub(crate) fn observe_active_for_admission(
        &self,
        scope: &InputEvidenceScope,
        id: &str,
        request: &SchedulingDomainLoadRequest,
        ledger: &InputEvidenceBudgetLedger,
    ) -> Result<ExternalTriggerWriterObservation> {
        self.db.transaction(|tx| {
            observe_tx(
                tx,
                scope,
                Some(id),
                ScopeLiveness::ActiveOnly,
                request,
                ledger,
                None,
            )
        })
    }
    /// Original accounting/revocation only; it grants no new Active ingress.
    pub(crate) fn observe_existing_for_cleanup(
        &self,
        scope: &InputEvidenceScope,
        id: &str,
        request: &SchedulingDomainLoadRequest,
        ledger: &InputEvidenceBudgetLedger,
    ) -> Result<ExternalTriggerWriterObservation> {
        self.db.transaction(|tx| {
            observe_tx(
                tx,
                scope,
                Some(id),
                ScopeLiveness::ActiveOrDeletingRecovery,
                request,
                ledger,
                None,
            )
        })
    }
}
impl SchedulingWriteProof<'_, '_> {
    /// Read only a closed reserved target. The actual stored body supplies ACK.
    pub(crate) fn read_external_trigger_ack_tx(
        &mut self,
        tx: &Transaction<'_>,
        id: &str,
        _request: &SchedulingDomainLoadRequest,
    ) -> Result<ExternalTriggerRecord> {
        ensure!(
            std::ptr::eq(tx, self.tx),
            "Trigger ACK crossed its original TX"
        );
        let key = SchedulingKey::new(SchedulingFamily::ExternalTrigger, id);
        ensure!(
            self.before.contains_key(&key),
            "Trigger ACK escaped its finite targets"
        );
        let actual = stored::read_stored(tx, &key, &self.scope.agent_id)?
            .context("Trigger business ACK has no stored target")?;
        let CanonicalSchedulingFact::ExternalTrigger(record) = actual.fact else {
            anyhow::bail!("Trigger ACK has another family");
        };
        Ok(record)
    }
}
