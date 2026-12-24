//! Before-SQL absence observations. Birth metadata never grants body authority.
use super::*;
use crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger;
use crate::runtime::resident_input_evidence::{InputQueryCoverage, OriginalInputQuerySource};

const BIRTH_SEQUENCE: &str = "input_evidence_birth";

pub(super) fn installed(tx: &Transaction<'_>) -> Result<bool> {
    let (ownership, migrations): (bool, bool) = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='input_evidence_prune_tombstones'),
                EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='schema_migrations')",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if ownership {
        return Ok(true);
    }
    let required = migrations
        && tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE version=130)",
            [],
            |row| row.get::<_, bool>(0),
        )?;
    ensure!(
        !required,
        "installed InputEvidence ownership schema is incomplete"
    );
    Ok(false)
}

fn original_absent(tx: &Transaction<'_>, family: Family, id: &str) -> Result<bool> {
    if family == Family::Message
        && tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM messages WHERE message_id=?1)",
            [id],
            |row| row.get::<_, bool>(0),
        )?
    {
        return Ok(false);
    }
    Ok(!canonical_input::known_on(tx, &Key::new(family, id))?)
}

/// Non-Clone and concrete-TX bound; only an actual final D3 ACK consumes it.
pub(in crate::runtime_db) struct NativeInputWriteProof<'tx, 'conn> {
    tx: &'tx Transaction<'conn>,
    scope: InputEvidenceScope,
    first: BTreeMap<Key, Option<NativeInputBirth>>,
    base_cursor: u64,
    base_mutation_cursor: Option<u64>,
    query_source: Option<&'tx OriginalInputQuerySource>,
}

/// Exact locator scalars; scope/key already belong to the original address slot.
#[derive(Debug)]
struct NativeInputBirth {
    seq: u64,
    revision: u64,
    content_digest: [u8; 64],
}

impl<'tx, 'conn> NativeInputWriteProof<'tx, 'conn> {
    pub(in crate::runtime_db) fn prepare_tx(
        tx: &'tx Transaction<'conn>,
        scope: &InputEvidenceScope,
        visit: impl FnMut(&mut dyn FnMut(Family, &str) -> Result<()>) -> Result<()>,
    ) -> Result<Option<Self>> {
        Self::prepare_with_scope_read_tx(tx, scope, None, visit)
    }

    pub(in crate::runtime_db) fn prepare_with_scope_read_tx(
        tx: &'tx Transaction<'conn>,
        scope: &InputEvidenceScope,
        scope_read: Option<&crate::runtime_db::context_inputs::ContextScopeRead<'_>>,
        mut visit: impl FnMut(&mut dyn FnMut(Family, &str) -> Result<()>) -> Result<()>,
    ) -> Result<Option<Self>> {
        if !installed(tx)? {
            return Ok(None);
        }
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM agent_identities WHERE agent_id=?1)",
            [&scope.agent_id],
            |row| row.get(0),
        )?;
        ensure!(exists, InputEvidenceSnapshotError::RetiredScope);
        let current = if let Some(read) = scope_read {
            // Borrow the canonical decode from this unchanged transaction;
            // do not materialize a second SQLite identity tree.
            read.validate_identity_scope(tx, scope)?;
            read.facts().identity.as_ref().is_some_and(|identity| {
                matches!(
                    identity.status,
                    crate::types::AgentRegistryStatus::Active
                        | crate::types::AgentRegistryStatus::Deleting
                )
            })
        } else {
            tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM agent_identities WHERE agent_id=?1 AND status IN ('active','deleting') AND json_extract(payload_json,'$.agent_id')=?1 AND CASE WHEN json_type(payload_json,'$.incarnation') IS NULL THEN 1 WHEN json_type(payload_json,'$.incarnation')='integer' THEN json_extract(payload_json,'$.incarnation') END=?2 AND json_extract(payload_json,'$.status')=status)",
                params![scope.agent_id, scope.identity_incarnation], |row| row.get(0),
            )?
        };
        ensure!(current, InputEvidenceSnapshotError::RetiredScope);
        let base_cursor = cursor_tx(tx, scope)?.unwrap_or(0);
        let base_mutation_cursor = super::mutation_cursor_tx(tx, &scope.agent_id)?;
        let mut first = BTreeMap::new();
        visit(&mut |family, id| {
            ensure!(!id.is_empty(), "Input birth original address is empty");
            if original_absent(tx, family, id)? {
                first.insert(Key::new(family, id), None);
            }
            Ok(())
        })?;
        Ok(Some(Self {
            tx,
            scope: scope.clone(),
            first,
            base_cursor,
            base_mutation_cursor,
            query_source: None,
        }))
    }

    /// Bind only an owner-frozen baseline, before the original business SQL.
    pub(in crate::runtime_db) fn bind_query_source(
        &mut self,
        source: Option<&'tx OriginalInputQuerySource>,
        ledger: &InputEvidenceBudgetLedger,
    ) -> Result<()> {
        ensure!(
            self.query_source.is_none(),
            "Input query source already bound"
        );
        if let Some(source) = source {
            source.validate_binding(&self.scope, ledger)?;
            ensure!(
                source.coverage().birth_cursor == self.base_cursor,
                "Input query source differs from original birth frontier"
            );
        }
        self.query_source = source;
        Ok(())
    }

    pub(in crate::runtime_db) fn finish_delta_tx(
        mut self,
        tx: &Transaction<'_>,
        delta: &mut CommittedInputEvidenceDelta,
    ) -> Result<()> {
        ensure!(
            std::ptr::eq(self.tx, tx),
            "Native Input phase changed original transaction"
        );
        ensure!(
            delta.query_advance.is_none(),
            "Input delta already has an original birth advance"
        );
        ensure!(
            cursor_tx(tx, &self.scope)?.unwrap_or(0) == self.base_cursor,
            "Input birth cursor changed within original transaction"
        );
        for record in &delta.records {
            let locator = &record.locator;
            ensure!(
                locator.scope == self.scope,
                "Input birth actual ACK crossed scope"
            );
            ensure!(
                canonical_input::revision_on(tx, &self.scope, &locator.key)?
                    == Some(locator.revision),
                "Input birth lacks exact actual D3 writer ACK: {:?} revision {}",
                locator.key,
                locator.revision
            );
            let Some(slot) = self.first.get_mut(&locator.key) else {
                continue;
            };
            let seq = holon_storage::sequences::allocate_runtime_sequence_tx(
                tx,
                BIRTH_SEQUENCE,
                &self.scope.agent_id,
            )?;
            let (table, id) = super::table(locator.key.family);
            let updated = tx.execute(
                &format!(
                    "UPDATE {table} SET input_evidence_birth_seq=?4
                     WHERE agent_id=?1 AND identity_incarnation=?2 AND {id}=?3
                       AND input_evidence_birth_seq IS NULL"
                ),
                params![
                    self.scope.agent_id,
                    self.scope.identity_incarnation,
                    locator.key.id,
                    seq
                ],
            )?;
            ensure!(updated == 1, "Input birth was already assigned or lost");
            *slot = Some(NativeInputBirth {
                seq,
                revision: locator.revision,
                content_digest: locator
                    .content_digest
                    .as_bytes()
                    .try_into()
                    .context("Input birth ACK digest is not SHA-256")?,
            });
        }
        self.first.retain(|_, birth| birth.is_some());
        let born = std::mem::take(&mut self.first);
        let cursor = cursor_tx(tx, &self.scope)?.unwrap_or(0);
        ensure!(
            self.base_cursor.checked_add(u64::try_from(born.len())?) == Some(cursor),
            "Input birth advance is not the complete original transaction frontier"
        );
        let publication = if let Some(source) = self.query_source {
            let mut coverage = source.coverage().as_ref().clone();
            coverage.birth_cursor = cursor;
            if coverage.birth_after.is_some() {
                for (key, birth) in &born {
                    let seq = birth.as_ref().expect("actual birth").seq;
                    ensure!(
                        coverage.born.insert(seq, key.clone()).is_none(),
                        "Input query publication duplicated birth"
                    );
                }
            }
            coverage.validate()?;
            Some(CommittedInputQueryPublication {
                base: source.baseline().clone(),
                coverage: Arc::new(coverage),
            })
        } else {
            None
        };
        let mutation_advance = self
            .base_mutation_cursor
            .zip(super::mutation_cursor_tx(tx, &self.scope.agent_id)?);
        delta.query_advance = Some(Arc::new(CommittedInputQueryAdvance {
            mutation_advance,
            scope: self.scope,
            base_cursor: self.base_cursor,
            cursor,
            born,
            publication,
        }));
        Ok(())
    }
}

/// Non-Serde actual facts, constructed only by consuming the original TX proof.
#[derive(Debug)]
pub(crate) struct CommittedInputQueryAdvance {
    scope: InputEvidenceScope,
    base_cursor: u64,
    cursor: u64,
    born: BTreeMap<Key, Option<NativeInputBirth>>,
    publication: Option<CommittedInputQueryPublication>,
    mutation_advance: Option<(u64, u64)>,
}

#[derive(Debug)]
struct CommittedInputQueryPublication {
    base: Arc<InputQueryCoverage>,
    coverage: Arc<InputQueryCoverage>,
}

impl CommittedInputQueryAdvance {
    pub(crate) fn scope(&self) -> &InputEvidenceScope {
        &self.scope
    }

    pub(crate) fn base_cursor(&self) -> u64 {
        self.base_cursor
    }

    pub(crate) fn cursor(&self) -> u64 {
        self.cursor
    }

    pub(crate) fn mutation_advance(&self) -> Option<(u64, u64)> {
        self.mutation_advance
    }

    #[cfg(test)]
    pub(crate) fn oracle_facts(&self) -> Result<serde_json::Value> {
        let born = self
            .born
            .iter()
            .map(|(key, birth)| {
                (
                    key,
                    birth
                        .as_ref()
                        .map(|birth| (birth.seq, birth.revision, birth.content_digest.as_slice())),
                )
            })
            .collect::<Vec<_>>();
        Ok(serde_json::json!({
            "scope": serde_json::to_value(&self.scope)?,
            "base_cursor": self.base_cursor,
            "cursor": self.cursor,
            "born": serde_json::to_value(born)?,
            "publication": serde_json::to_value(
                self.publication.as_ref().map(|p| (&p.base, &p.coverage))
            )?,
        }))
    }

    pub(crate) fn install_query(
        &self,
        base: Option<&Arc<InputQueryCoverage>>,
        _ledger: Option<&InputEvidenceBudgetLedger>,
    ) -> Result<Option<Arc<InputQueryCoverage>>> {
        let Some(publication) = &self.publication else {
            return Ok(None);
        };
        ensure!(
            base.is_some_and(|base| Arc::ptr_eq(base, &publication.base)),
            "Input query installer changed original accepted baseline"
        );
        Ok(Some(publication.coverage.clone()))
    }

    pub(crate) fn validate_delta(
        &self,
        scope: &InputEvidenceScope,
        records: &[Arc<QualifiedInputEvidence>],
    ) -> Result<()> {
        ensure!(
            self.scope == *scope,
            "Input birth advance belongs to another scope"
        );
        ensure!(
            self.base_cursor
                .checked_add(u64::try_from(self.born.len())?)
                == Some(self.cursor),
            "Input birth advance frontier differs"
        );
        for (key, birth) in &self.born {
            let birth = birth
                .as_ref()
                .context("Input birth advance has an empty slot")?;
            ensure!(
                birth.seq > self.base_cursor
                    && birth.seq <= self.cursor
                    && records
                        .iter()
                        .any(|record| record.locator.scope == self.scope
                            && record.locator.key == *key
                            && record.locator.revision == birth.revision
                            && record.locator.content_digest.as_bytes() == birth.content_digest),
                "Input birth advance lacks its exact actual D3 record"
            );
        }
        Ok(())
    }
}

pub(in crate::runtime_db) fn installed_cursor_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
) -> Result<Option<u64>> {
    if !installed(tx)? {
        return Ok(None);
    }
    Ok(Some(cursor_tx(tx, scope)?.unwrap_or(0)))
}

pub(super) fn cursor_tx(tx: &Transaction<'_>, scope: &InputEvidenceScope) -> Result<Option<u64>> {
    Ok(tx
        .query_row(
            "SELECT last_value FROM runtime_sequences WHERE domain=?1 AND scope_key=?2",
            params![BIRTH_SEQUENCE, scope.agent_id],
            |row| row.get(0),
        )
        .optional()?)
}

pub(in crate::runtime_db) fn visit_execution_commands(
    commands: &[crate::domain::execution_protocol::ExecutionProtocolCommand],
    visit: &mut dyn FnMut(Family, &str) -> Result<()>,
) -> Result<()> {
    use crate::domain::execution_protocol::ExecutionProtocolCommand as C;
    for command in commands {
        match command {
            C::RegisterWorkItem(c) => visit(Family::WorkExecution, &c.work_item_id)?,
            C::AdvanceWorkItemSourceRevision(c) => visit(Family::WorkExecution, &c.work_item_id)?,
            C::ReconcileWorkItemSourceRevision(c) => visit(Family::WorkExecution, &c.work_item_id)?,
            C::SetWorkItemReadiness(c) => visit(Family::WorkExecution, &c.work_item_id)?,
            C::RecheckContextBudgetStop(c) => visit(Family::WorkExecution, &c.work_item_id)?,
            C::SuspendWorkItemContinuation(c) => visit(Family::WorkExecution, &c.work_item_id)?,
            C::ResumeWorkItemContinuation(c) => visit(Family::WorkExecution, &c.work_item_id)?,
            C::ReconcileWorkItemContinuationYield(c) => {
                visit(Family::WorkExecution, &c.work_item_id)?
            }
            C::SetWorkItemWaiting(c) => visit(Family::WorkExecution, &c.work_item_id)?,
            C::CompleteWorkItem(c) => visit(Family::WorkExecution, &c.work_item_id)?,
            C::Admit(c) => visit(Family::Attempt, &c.attempt.attempt_id)?,
            C::Settle(c) => visit(Family::Outcome, &c.outcome.outcome_id)?,
            C::Interrupt(c) => visit(Family::Outcome, &c.outcome_id)?,
            C::FinalizeInterrupted(c) => visit(Family::Attempt, &c.attempt_id)?,
            C::RecoverInterruptedTaskResultClaim(c) => visit(Family::Outcome, &c.outcome_id)?,
            C::RecoverUnadvancedTaskResultClaim(c) => visit(Family::Outcome, &c.outcome_id)?,
        }
    }
    Ok(())
}
