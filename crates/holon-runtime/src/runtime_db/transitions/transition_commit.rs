use super::*;
use crate::runtime_db as db;

impl RuntimeDb {
    pub(crate) fn transitions(&self) -> RuntimeTransitionRepository<'_> {
        RuntimeTransitionRepository {
            db: self,
            input_scope: None,
            cleanup_input: None,
        }
    }

    pub(crate) fn transitions_in_scope(
        &self,
        scope: &InputEvidenceScope,
    ) -> RuntimeTransitionRepository<'_> {
        RuntimeTransitionRepository {
            db: self,
            input_scope: Some(scope.clone()),
            cleanup_input: None,
        }
    }
}

impl RuntimeTransitionRepository<'_> {
    pub(super) fn validate_input_scope_tx(
        &self,
        tx: &Transaction<'_>,
        agent_id: &str,
    ) -> Result<()> {
        if let Some(scope) = self.input_scope.as_ref() {
            if let Some(proof) = self.cleanup_input {
                anyhow::ensure!(
                    scope.agent_id == agent_id,
                    "cleanup transition scope mismatch"
                );
                proof.validate_scope_tx(tx, scope)?;
            } else {
                db::input_evidence_writes::validate_input_evidence_scope_tx(tx, scope, agent_id)?;
            }
        }
        Ok(())
    }

    pub(super) fn scoped_input_writer<'tx, 'conn>(
        &self,
        tx: &'tx Transaction<'conn>,
    ) -> db::scoped_input_writes::ScopedInputWriter<'tx, 'conn, '_> {
        db::scoped_input_writes::ScopedInputWriter::new(
            tx,
            self.input_scope.as_ref(),
            self.cleanup_input,
        )
    }

    pub(super) fn validate_cleanup_input_key_tx(
        &self,
        tx: &Transaction<'_>,
        family: crate::runtime::resident_input_evidence::InputEvidenceFamily,
        id: &str,
    ) -> Result<()> {
        if let Some(proof) = self.cleanup_input {
            let key = crate::runtime::resident_input_evidence::InputEvidenceKey::new(family, id);
            proof.validate_key_tx(tx, &key)?;
        }
        Ok(())
    }

    pub(super) fn validate_cleanup_terminal_input_keys_tx(
        &self,
        tx: &Transaction<'_>,
        turn: &TurnRecord,
    ) -> Result<()> {
        if self.cleanup_input.is_none() {
            return Ok(());
        }
        self.validate_cleanup_input_key_tx(
            tx,
            crate::runtime::resident_input_evidence::InputEvidenceFamily::Turn,
            &turn.turn_id,
        )?;
        if turn.terminal.is_some() {
            let mut statement = tx.prepare(
                "SELECT evidence_id FROM tool_executions WHERE agent_id=?1 AND turn_id=?2 AND json_extract(payload_json,'$.status') IN ('deferred','pending') ORDER BY evidence_id",
            )?;
            let ids = statement
                .query_map(rusqlite::params![turn.agent_id, turn.turn_id], |row| {
                    row.get::<_, String>(0)
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;

            for id in ids {
                self.validate_cleanup_input_key_tx(
                    tx,
                    crate::runtime::resident_input_evidence::InputEvidenceFamily::ToolExecution,
                    &id,
                )?;
            }
        }
        Ok(())
    }
}

/// Resolve the live input scope of an agent inside a writer transaction.
pub(in crate::runtime_db) fn active_input_scope_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
) -> Result<Option<InputEvidenceScope>> {
    let row: Option<(bool, bool, Option<i64>)> = tx
        .query_row(
            "SELECT
                json_type(payload_json) = 'object',
                status = 'active'
                  AND json_extract(payload_json, '$.agent_id') = ?1
                  AND json_extract(payload_json, '$.status') = 'active',
                CASE
                  WHEN json_type(payload_json, '$.incarnation') IS NULL THEN 1
                  WHEN json_type(payload_json, '$.incarnation') = 'integer'
                    AND json_extract(payload_json, '$.incarnation') > 0
                  THEN json_extract(payload_json, '$.incarnation')
                END
             FROM agent_identities
             WHERE agent_id = ?1",
            [agent_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let Some((is_object, is_active, incarnation)) = row else {
        return Ok(None);
    };
    anyhow::ensure!(is_object, "invalid agent identity payload");
    match (is_active, incarnation) {
        (true, Some(incarnation)) => Ok(Some(InputEvidenceScope {
            agent_id: agent_id.to_string(),
            identity_incarnation: u64::try_from(incarnation)?,
        })),
        _ => Ok(None),
    }
}

pub(super) fn finish_transition_tx(
    tx: &Transaction<'_>,
    input_scope: Option<&InputEvidenceScope>,
    applied: bool,
    agent_id: &str,
    audit_events: &[AuditEvent],
    index_changes: &[RuntimeIndexChange],
    fault: Option<TransitionFaultPoint>,
    effects: PostCommitEffects,
) -> Result<TransitionCommit> {
    let mut writer = db::scoped_input_writes::ScopedInputWriter::new(tx, input_scope, None);
    finish_transition_with_writer_tx(
        tx,
        &mut writer,
        applied,
        agent_id,
        audit_events,
        index_changes,
        fault,
        effects,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn finish_transition_with_writer_tx(
    tx: &Transaction<'_>,
    writer: &mut db::scoped_input_writes::ScopedInputWriter<'_, '_, '_>,
    applied: bool,
    agent_id: &str,
    audit_events: &[AuditEvent],
    index_changes: &[RuntimeIndexChange],
    fault: Option<TransitionFaultPoint>,
    mut effects: PostCommitEffects,
) -> Result<TransitionCommit> {
    if !applied {
        return Ok(TransitionCommit::default());
    }

    let mut committed_events = Vec::with_capacity(audit_events.len());
    for event in audit_events {
        let (event, inserted) = db::evidence::append_audit_event_ack_tx(tx, Some(agent_id), event)?;
        if inserted {
            committed_events.push(event);
        }
    }
    inject_fault(fault, TransitionFaultPoint::AfterAuditWrites)?;
    insert_runtime_index_changes_tx(tx, index_changes)?;
    writer.link_transition_brief_created_events(tx, &effects.briefs, &committed_events)?;
    materialize_committed_input_facts_tx(tx, agent_id, &mut effects)?;
    if let Some(scope) = writer.scope() {
        let cleanup = writer.cleanup();
        if let Some(proof) = cleanup {
            proof.validate_scope_tx(tx, scope)?;
        } else {
            db::input_evidence_writes::validate_input_evidence_scope_tx(tx, scope, agent_id)?;
        }
        use db::input_evidence_snapshot::CanonicalInputEvidence as Fact;
        let mut facts = Vec::new();
        facts.extend(effects.messages.iter().cloned().map(Fact::Message));
        facts.extend(effects.queued_messages.iter().cloned().map(Fact::Message));
        facts.extend(effects.turns.iter().cloned().map(Fact::Turn));
        facts.extend(effects.briefs.iter().cloned().map(Fact::Brief));
        facts.extend(
            effects
                .transcript_entries
                .iter()
                .cloned()
                .map(Fact::Transcript),
        );
        // The canonical writer still temporarily owns full tool evidence. Only
        // its bounded projection survives in the owner/root acknowledgement.
        facts.extend(
            std::mem::take(&mut effects.tool_executions)
                .into_iter()
                .map(Fact::ToolExecution),
        );
        let delta = if let Some(proof) = cleanup {
            db::input_evidence_snapshot::register_committed_cleanup_input_evidence_with_mint_tx(
                tx,
                scope,
                &facts,
                proof,
                writer.mint_mut(),
            )?
        } else {
            db::input_evidence_snapshot::register_committed_input_evidence_with_mint_tx(
                tx,
                scope,
                &facts,
                writer.mint_mut(),
            )?
        };
        db::input_evidence_writes::merge_input_evidence_delta(
            &mut effects.input_evidence_delta,
            delta,
        )?;
    }
    inject_fault(fault, TransitionFaultPoint::BeforeCommit)?;

    effects.audit_events = committed_events;
    effects.notify_memory_index = !index_changes.is_empty();
    effects.fault = fault.filter(|point| point.is_post_commit());
    Ok(TransitionCommit {
        applied: true,
        effects: Box::new(effects),
        delivery_receipt: None,
    })
}

pub(super) fn committed_input_payload_tx<T: serde::de::DeserializeOwned>(
    tx: &Transaction<'_>,
    table: &'static str,
    id_column: &'static str,
    id: &str,
    agent_id: &str,
) -> Result<T> {
    let payload: String = tx
        .query_row(
            &format!("SELECT payload_json FROM {table} WHERE {id_column} = ?1 AND agent_id = ?2"),
            params![id, agent_id],
            |row| row.get(0),
        )
        .with_context(|| format!("reading committed {table} fact {id} for agent {agent_id}"))?;
    serde_json::from_str(&payload).with_context(|| format!("decoding committed {table} fact {id}"))
}

fn materialize_committed_input_facts_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    effects: &mut PostCommitEffects,
) -> Result<()> {
    if let Some(protocol) = effects.execution_protocol.as_ref() {
        anyhow::ensure!(
            protocol.agent_id == agent_id,
            "committed execution protocol does not match transition agent {agent_id}"
        );
    }
    let mut seen = BTreeSet::new();
    effects.messages = effects
        .messages
        .iter()
        .filter(|record| seen.insert((record.agent_id.clone(), record.id.clone())))
        .map(|record| {
            committed_input_payload_tx(tx, "messages", "evidence_id", &record.id, &record.agent_id)
        })
        .collect::<Result<_>>()?;
    seen.clear();
    effects.turns = effects
        .turns
        .iter()
        .filter(|record| seen.insert((record.agent_id.clone(), record.turn_id.clone())))
        .map(|record| {
            committed_input_payload_tx(
                tx,
                "turn_records",
                "turn_id",
                &record.turn_id,
                &record.agent_id,
            )
        })
        .collect::<Result<_>>()?;
    seen.clear();
    effects.tool_executions = effects
        .tool_executions
        .iter()
        .filter(|record| seen.insert((record.agent_id.clone(), record.id.clone())))
        .map(|record| {
            committed_input_payload_tx(
                tx,
                "tool_executions",
                "evidence_id",
                &record.id,
                &record.agent_id,
            )
        })
        .collect::<Result<_>>()?;
    seen.clear();
    effects.briefs = effects
        .briefs
        .iter()
        .filter(|record| seen.insert((record.agent_id.clone(), record.id.clone())))
        .map(|record| {
            committed_input_payload_tx(tx, "briefs", "evidence_id", &record.id, &record.agent_id)
        })
        .collect::<Result<_>>()?;
    seen.clear();
    effects.transcript_entries = effects
        .transcript_entries
        .iter()
        .filter(|record| seen.insert((record.agent_id.clone(), record.id.clone())))
        .map(|record| {
            committed_input_payload_tx(
                tx,
                "transcript_entries",
                "evidence_id",
                &record.id,
                &record.agent_id,
            )
        })
        .collect::<Result<_>>()?;
    seen.clear();
    effects.queued_messages = effects
        .queued_messages
        .iter()
        .filter(|record| seen.insert((record.agent_id.clone(), record.id.clone())))
        .map(|record| {
            committed_input_payload_tx(tx, "messages", "evidence_id", &record.id, &record.agent_id)
        })
        .collect::<Result<_>>()?;
    Ok(())
}

pub(in crate::runtime_db) fn agent_state_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
) -> Result<Option<AgentState>> {
    db::context_inputs::ContextDurableRead::new(tx, agent_id).owned_state()
}

pub(in crate::runtime_db) fn inject_fault(
    configured: Option<TransitionFaultPoint>,
    current: TransitionFaultPoint,
) -> Result<()> {
    #[cfg(any(test, feature = "http-test-support"))]
    if current == TransitionFaultPoint::BeforeCommit {
        use db::persistence::{
            mark_persistence_failure, PersistenceCertainty, PersistenceFailurePhase,
        };
        let busy = || {
            rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
                None,
            )
            .into()
        };
        match configured {
            Some(TransitionFaultPoint::BeforeCommitBusy) => return Err(busy()),
            Some(TransitionFaultPoint::BeforeCommitIndeterminate) => {
                return Err(mark_persistence_failure(
                    busy(),
                    PersistenceCertainty::Indeterminate,
                    PersistenceFailurePhase::Rollback,
                    Some("injected rollback outcome unknown".into()),
                ));
            }
            #[cfg(test)]
            Some(TransitionFaultPoint::BeforeCommitStateConflict) => {
                return Err(db::RuntimeStateTransitionConflict::concurrent_mutation(
                    "turn_terminal",
                    "injected-conflict",
                )
                .into());
            }
            _ => {}
        }
    }
    if configured == Some(current) {
        return Err(anyhow!("injected runtime transition fault at {current:?}"));
    }
    Ok(())
}
