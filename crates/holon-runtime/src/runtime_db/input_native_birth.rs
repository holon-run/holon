//! Before-SQL absence observations. Birth metadata never grants body authority.
use super::*;
use crate::runtime::resident_input_evidence::CommittedInputRegistration;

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
    first: BTreeMap<Key, Option<u64>>,
    base_cursor: u64,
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
        }))
    }

    pub(in crate::runtime_db) fn finish_tx(
        mut self,
        tx: &Transaction<'_>,
        registration: &CommittedInputRegistration,
    ) -> Result<()> {
        ensure!(
            std::ptr::eq(self.tx, tx),
            "Native Input phase changed original transaction"
        );
        ensure!(
            cursor_tx(tx, &self.scope)?.unwrap_or(0) == self.base_cursor,
            "Input birth cursor changed within original transaction"
        );
        ensure!(
            registration.scopes.iter().all(|scope| scope == &self.scope),
            "Input birth actual ACK crossed scope"
        );
        for (key, revision) in &registration.revisions {
            ensure!(
                canonical_input::revision_on(tx, &self.scope, key)? == Some(*revision),
                "Input birth lacks exact actual D3 writer ACK: {:?} revision {}",
                key,
                revision
            );
            let Some(slot) = self.first.get_mut(key) else {
                continue;
            };
            let seq = holon_storage::sequences::allocate_runtime_sequence_tx(
                tx,
                BIRTH_SEQUENCE,
                &self.scope.agent_id,
            )?;
            let (table, id) = super::table(key.family);
            let updated = tx.execute(
                &format!(
                    "UPDATE {table} SET input_evidence_birth_seq=?4
                     WHERE agent_id=?1 AND identity_incarnation=?2 AND {id}=?3
                       AND input_evidence_birth_seq IS NULL"
                ),
                params![
                    self.scope.agent_id,
                    self.scope.identity_incarnation,
                    key.id,
                    seq
                ],
            )?;
            ensure!(updated == 1, "Input birth was already assigned or lost");
            *slot = Some(seq);
        }
        self.first.retain(|_, birth| birth.is_some());
        let born = std::mem::take(&mut self.first);
        let cursor = cursor_tx(tx, &self.scope)?.unwrap_or(0);
        ensure!(
            self.base_cursor.checked_add(u64::try_from(born.len())?) == Some(cursor),
            "Input birth advance is not the complete original transaction frontier"
        );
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

pub(in crate::runtime_db) fn cursor_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
) -> Result<Option<u64>> {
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
