//! Scoped canonical input-evidence writer adapter.
//!
//! Enforces `(agent_id, identity_incarnation)` ownership and prune-tombstone
//! exclusion directly at the SQL write site in `holon-storage`, mapping
//! unowned historical `NULL`-incarnation rows to
//! `InputEvidenceSnapshotError::NeedsPreparation` without upfront per-record
//! precheck scans, mint tokens, or temporary credential tables.

use anyhow::{ensure, Result};
use holon_storage::evidence::{
    read_existing_row_for_write_tx, EvidenceWriteScope, ScopedEvidenceConflict,
};
use rusqlite::{OptionalExtension, Transaction};

use crate::{
    runtime::resident_input_evidence::{
        InputEvidenceFamily as Family, InputEvidenceKey as Key, InputEvidenceScope,
    },
    types::{BriefRecord, MessageEnvelope, ToolExecutionRecord, TranscriptEntry, TurnRecord},
};

use super::{
    evidence::{
        append_audit_event_tx, committed_brief_tx, insert_brief_evidence_tx,
        insert_message_evidence_tx, insert_runtime_index_changes_tx, insert_tool_evidence_tx,
        insert_transcript_evidence_tx, upsert_brief_with_created_event_seq_tx, upsert_message_tx,
        upsert_transcript_entry_tx, BriefCreatedCommit, EVIDENCE_WRITES,
    },
    index_outbox::RuntimeIndexChange,
    input_evidence_snapshot::{
        validate_existing_input_evidence_inner_tx, ExistingAdmissionInputProof,
        InputEvidenceSnapshotError,
    },
    repositories::upsert_turn_record_tx,
    transitions::AuditEventAck,
};

fn storage_scope(scope: &InputEvidenceScope) -> EvidenceWriteScope<'_> {
    EvidenceWriteScope {
        agent_id: &scope.agent_id,
        identity_incarnation: scope.identity_incarnation,
    }
}

fn map_scoped_write_err<T>(scope: &InputEvidenceScope, id: &str, result: Result<T>) -> Result<T> {
    result.map_err(|err| match err.downcast_ref::<ScopedEvidenceConflict>() {
        Some(ScopedEvidenceConflict::UnpreparedNullIncarnation) => {
            InputEvidenceSnapshotError::needs_preparation(scope, id).into()
        }
        _ => err,
    })
}

/// Unified canonical writer adapter supporting unscoped fixtures, `Active`
/// scoped writes, and `Deleting` recovery cleanup (`ExistingAdmissionInputProof`).
pub(crate) struct ScopedInputWriter<'a> {
    scope: Option<&'a InputEvidenceScope>,
    cleanup: Option<&'a ExistingAdmissionInputProof>,
}

impl<'a> ScopedInputWriter<'a> {
    pub(crate) fn new(
        _tx: &Transaction<'_>,
        scope: Option<&'a InputEvidenceScope>,
        cleanup: Option<&'a ExistingAdmissionInputProof>,
    ) -> Self {
        Self { scope, cleanup }
    }

    pub(crate) fn scope(&self) -> Option<&'a InputEvidenceScope> {
        self.scope
    }

    pub(crate) fn cleanup(&self) -> Option<&'a ExistingAdmissionInputProof> {
        self.cleanup
    }

    fn validate_cleanup_before_write(&self, tx: &Transaction<'_>, key: &Key) -> Result<()> {
        if let Some(proof) = self.cleanup {
            proof.validate_key_tx(tx, key)?;
        }
        Ok(())
    }

    /// Validate a candidate evidence key before deriving any non-table side
    /// effect (such as wait matching or recovery budget charging).
    pub(crate) fn validate_candidate_before_use(
        &mut self,
        tx: &Transaction<'_>,
        family: Family,
        id: &str,
    ) -> Result<()> {
        let key = Key::new(family, id);
        self.validate_cleanup_before_write(tx, &key)?;
        if let Some(scope) = self.scope {
            validate_existing_input_evidence_inner_tx(tx, scope, &key)?;
        }
        Ok(())
    }

    pub(crate) fn append_message(
        &mut self,
        tx: &Transaction<'_>,
        message: &MessageEnvelope,
    ) -> Result<(MessageEnvelope, bool)> {
        let Some(scope) = self.scope else {
            return super::evidence::append_message_tx(tx, message);
        };
        self.validate_cleanup_before_write(tx, &Key::new(Family::Message, &message.id))?;
        map_scoped_write_err(
            scope,
            &message.id,
            EVIDENCE_WRITES.append_message_in_scope_tx(tx, message, Some(storage_scope(scope))),
        )
    }

    pub(crate) fn upsert_message(
        &mut self,
        tx: &Transaction<'_>,
        message: &MessageEnvelope,
    ) -> Result<()> {
        let Some(scope) = self.scope else {
            return upsert_message_tx(tx, message);
        };
        self.validate_cleanup_before_write(tx, &Key::new(Family::Message, &message.id))?;
        map_scoped_write_err(
            scope,
            &message.id,
            EVIDENCE_WRITES.upsert_message_in_scope_tx(tx, message, Some(storage_scope(scope))),
        )
    }

    #[cfg(test)]
    pub(crate) fn insert_message_evidence(
        &mut self,
        tx: &Transaction<'_>,
        message: &MessageEnvelope,
    ) -> Result<()> {
        if self.scope.is_none() {
            return insert_message_evidence_tx(tx, message);
        }
        self.upsert_message(tx, message)
    }

    pub(crate) fn append_transcript_entry(
        &mut self,
        tx: &Transaction<'_>,
        entry: &TranscriptEntry,
    ) -> Result<(TranscriptEntry, bool)> {
        let Some(scope) = self.scope else {
            return super::evidence::append_transcript_entry_tx(tx, entry);
        };
        self.validate_cleanup_before_write(tx, &Key::new(Family::Transcript, &entry.id))?;
        map_scoped_write_err(
            scope,
            &entry.id,
            EVIDENCE_WRITES.append_transcript_entry_in_scope_tx(
                tx,
                entry,
                Some(storage_scope(scope)),
            ),
        )
    }

    pub(crate) fn upsert_transcript_entry(
        &mut self,
        tx: &Transaction<'_>,
        entry: &TranscriptEntry,
    ) -> Result<()> {
        let Some(scope) = self.scope else {
            return upsert_transcript_entry_tx(tx, entry);
        };
        self.validate_cleanup_before_write(tx, &Key::new(Family::Transcript, &entry.id))?;
        map_scoped_write_err(
            scope,
            &entry.id,
            EVIDENCE_WRITES.upsert_transcript_entry_in_scope_tx(
                tx,
                entry,
                Some(storage_scope(scope)),
            ),
        )
    }

    #[cfg(test)]
    pub(crate) fn insert_transcript_evidence(
        &mut self,
        tx: &Transaction<'_>,
        entry: &TranscriptEntry,
    ) -> Result<()> {
        if self.scope.is_none() {
            return insert_transcript_evidence_tx(tx, entry);
        }
        self.upsert_transcript_entry(tx, entry)
    }

    pub(crate) fn insert_tool_evidence(
        &mut self,
        tx: &Transaction<'_>,
        record: &ToolExecutionRecord,
    ) -> Result<()> {
        let Some(scope) = self.scope else {
            return insert_tool_evidence_tx(tx, record);
        };
        self.validate_cleanup_before_write(tx, &Key::new(Family::ToolExecution, &record.id))?;
        map_scoped_write_err(
            scope,
            &record.id,
            EVIDENCE_WRITES.insert_tool_evidence_in_scope_tx(
                tx,
                record,
                Some(storage_scope(scope)),
            ),
        )
    }

    pub(crate) fn upsert_completion_tool_execution(
        &mut self,
        tx: &Transaction<'_>,
        tool_execution: &ToolExecutionRecord,
    ) -> Result<bool> {
        let Some(scope) = self.scope else {
            let existing = tx
                .query_row(
                    "SELECT payload_json FROM tool_executions WHERE evidence_id = ?1",
                    [&tool_execution.id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
                .map(|payload| serde_json::from_str::<ToolExecutionRecord>(&payload))
                .transpose()?;
            if let Some(existing) = existing {
                if existing == *tool_execution {
                    return Ok(false);
                }
                validate_completion_tool_transition(&existing, tool_execution)?;
            }
            insert_tool_evidence_tx(tx, tool_execution)?;
            return Ok(true);
        };
        self.validate_cleanup_before_write(
            tx,
            &Key::new(Family::ToolExecution, &tool_execution.id),
        )?;
        let existing_payload = map_scoped_write_err(
            scope,
            &tool_execution.id,
            read_existing_row_for_write_tx(
                tx,
                "tool_executions",
                "evidence_id",
                &tool_execution.id,
                Some("tool_execution"),
                Some(storage_scope(scope)),
                false,
            ),
        )?;
        if let Some(existing_payload) = existing_payload.as_deref() {
            let decoded: ToolExecutionRecord = serde_json::from_str(existing_payload)?;
            if decoded == *tool_execution {
                return Ok(false);
            }
            validate_completion_tool_transition(&decoded, tool_execution)?;
        }
        map_scoped_write_err(
            scope,
            &tool_execution.id,
            EVIDENCE_WRITES.insert_tool_evidence_in_scope_tx(
                tx,
                tool_execution,
                Some(storage_scope(scope)),
            ),
        )?;
        Ok(true)
    }

    pub(crate) fn insert_brief_evidence(
        &mut self,
        tx: &Transaction<'_>,
        brief: &BriefRecord,
    ) -> Result<()> {
        let Some(scope) = self.scope else {
            return insert_brief_evidence_tx(tx, brief);
        };
        self.validate_cleanup_before_write(tx, &Key::new(Family::Brief, &brief.id))?;
        map_scoped_write_err(
            scope,
            &brief.id,
            EVIDENCE_WRITES.insert_brief_evidence_in_scope_tx(
                tx,
                brief,
                Some(storage_scope(scope)),
            ),
        )
    }

    pub(crate) fn upsert_brief_with_created_event_seq(
        &mut self,
        tx: &Transaction<'_>,
        brief: &BriefRecord,
        event_seq: u64,
    ) -> Result<BriefRecord> {
        let Some(scope) = self.scope else {
            return upsert_brief_with_created_event_seq_tx(tx, brief, event_seq);
        };
        self.validate_cleanup_before_write(tx, &Key::new(Family::Brief, &brief.id))?;
        map_scoped_write_err(
            scope,
            &brief.id,
            EVIDENCE_WRITES.upsert_brief_with_created_event_seq_in_scope_tx(
                tx,
                brief,
                event_seq,
                Some(storage_scope(scope)),
                false,
            ),
        )
    }

    pub(crate) fn append_brief_with_created_event(
        &mut self,
        tx: &Transaction<'_>,
        agent_id: Option<&str>,
        brief: &BriefRecord,
        event: &crate::types::AuditEvent,
        index_changes: &[RuntimeIndexChange],
    ) -> Result<BriefCreatedCommit> {
        if self.scope.is_none() {
            return super::evidence::append_brief_with_created_event_tx(
                tx,
                agent_id,
                brief,
                event,
                index_changes,
            );
        }
        let (event, event_inserted) = append_audit_event_tx(tx, agent_id, event)?;
        let brief = self.upsert_brief_with_created_event_seq(tx, brief, event.event_seq)?;
        if event_inserted {
            super::notifications::project_brief(tx, &brief, &[])?;
        }
        insert_runtime_index_changes_tx(tx, index_changes)?;
        let brief = committed_brief_tx(tx, &brief.agent_id, &brief.id)?;
        Ok(BriefCreatedCommit {
            brief,
            event,
            event_inserted,
        })
    }

    /// Link `created_event_seq` on `brief_evidence` rows that were already
    /// inserted and ownership-validated earlier in this exact transaction.
    pub(crate) fn link_transition_brief_created_events(
        &mut self,
        tx: &Transaction<'_>,
        brief_evidence: &[BriefRecord],
        committed_events: &[AuditEventAck],
    ) -> Result<()> {
        let Some(scope) = self.scope else {
            return super::evidence::link_transition_brief_created_events_tx(
                tx,
                brief_evidence,
                committed_events,
            );
        };
        const BRIEF_CREATED_WIRE_NAME: &str = "brief_created";
        let registered_wait_ids: Vec<_> = committed_events
            .iter()
            .filter(|event| event.kind == "wait_condition_registered")
            .filter_map(|event| event.data.get("wait_condition_id")?.as_str())
            .collect();
        for brief in brief_evidence {
            let matches = committed_events
                .iter()
                .filter(|event| {
                    event.kind == BRIEF_CREATED_WIRE_NAME
                        && event
                            .data
                            .get("brief_id")
                            .and_then(|value| value.as_str())
                            .is_some_and(|brief_id| brief_id == brief.id)
                })
                .collect::<Vec<_>>();
            ensure!(
                matches.len() <= 1,
                "transition carried {} brief_created events for brief {}",
                matches.len(),
                brief.id
            );
            if let Some(event) = matches.first() {
                if let Some(proof) = self.cleanup {
                    proof.validate_allowed_key_in_scope_tx(
                        tx,
                        scope,
                        &Key::new(Family::Brief, &brief.id),
                    )?;
                }
                let brief = map_scoped_write_err(
                    scope,
                    &brief.id,
                    EVIDENCE_WRITES.upsert_brief_with_created_event_seq_in_scope_tx(
                        tx,
                        brief,
                        event.event_seq,
                        Some(storage_scope(scope)),
                        true,
                    ),
                )?;
                super::notifications::project_brief(tx, &brief, &registered_wait_ids)?;
            }
        }
        Ok(())
    }

    pub(crate) fn upsert_turn_record(
        &mut self,
        tx: &Transaction<'_>,
        record: &TurnRecord,
    ) -> Result<()> {
        let Some(scope) = self.scope else {
            return upsert_turn_record_tx(tx, record);
        };
        self.validate_cleanup_before_write(tx, &Key::new(Family::Turn, &record.turn_id))?;
        map_scoped_write_err(
            scope,
            &record.turn_id,
            holon_storage::turn::upsert_turn_record_in_scope_tx(
                tx,
                record,
                &super::conversation::REVISION_WRITES,
                Some(storage_scope(scope)),
            ),
        )
    }
}

pub(crate) fn validate_completion_tool_transition(
    existing: &ToolExecutionRecord,
    incoming: &ToolExecutionRecord,
) -> Result<()> {
    ensure!(
        existing.status == crate::types::ToolExecutionStatus::Deferred
            && incoming.status == crate::types::ToolExecutionStatus::Success
            && existing.agent_id == incoming.agent_id
            && existing.work_item_id == incoming.work_item_id
            && existing.turn_index == incoming.turn_index
            && existing.turn_id == incoming.turn_id
            && existing.tool_name == incoming.tool_name
            && existing.created_at == incoming.created_at
            && existing.authority_class == incoming.authority_class
            && existing.input == incoming.input
            && existing.invocation_surface == incoming.invocation_surface,
        "conflicting CompleteWorkItem tool execution evidence for {}",
        incoming.id
    );
    Ok(())
}
