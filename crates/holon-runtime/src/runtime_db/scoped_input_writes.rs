//! Physical-transaction-bound insert tokens and scoped canonical writers.
//!
//! Fresh rows enter SQLite in the double-`NULL` transitional state
//! (`identity_incarnation IS NULL AND input_evidence_revision IS NULL`) to
//! satisfy `schema.rs` CHECK constraints without prematurely claiming
//! `was_present = true` or distorting `NativeInputWriteProof` birth absence.
//! Only a row that this exact physical `Transaction` inserted from absent
//! receives a non-`Clone` `MintedRowToken` (bound to `(rowid, payload_hash)`);
//! same-transaction follow-up updates (such as linking `Brief.created_event_seq`
//! or settling an ACP round) and final D3 `canonical_input::write_with_mint_tx`
//! registration must match that exact physical token. Pre-existing `NULL` rows
//! never hold a token and fail closed with `NeedsPreparation`.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicI64, Ordering};

use anyhow::{bail, ensure, Result};
use holon_storage::evidence::{content_hash, ScopedRowWrite, ScopedRowWriteOutcome};
use rusqlite::{params, OptionalExtension, Transaction};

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
        canonical_input, ExistingAdmissionInputProof, InputEvidenceSnapshotError,
    },
    repositories::upsert_turn_record_tx,
    transitions::AuditEventAck,
};

static NEXT_MINT_NONCE: AtomicI64 = AtomicI64::new(1);

#[derive(Debug)]
struct MintedRowToken {
    rowid: i64,
    payload_hash: String,
    nonce: i64,
}

fn is_missing_temp_mint_table(err: &rusqlite::Error) -> bool {
    matches!(
        err,
        rusqlite::Error::SqliteFailure(_, Some(msg))
            if msg.contains("no such table") && msg.contains("_holon_scoped_input_mints")
    )
}

fn record_temp_mint_nonce(tx: &Transaction<'_>, nonce: i64) -> Result<()> {
    const INSERT_SQL: &str = "INSERT INTO temp._holon_scoped_input_mints (nonce) VALUES (?1)";
    let first_try = match tx.prepare_cached(INSERT_SQL) {
        Ok(mut stmt) => stmt.execute([nonce]),
        Err(err) => Err(err),
    };
    match first_try {
        Ok(_) => Ok(()),
        Err(err) if is_missing_temp_mint_table(&err) => {
            tx.execute_batch(
                "CREATE TEMP TABLE IF NOT EXISTS _holon_scoped_input_mints (
                     nonce INTEGER PRIMARY KEY
                 );",
            )?;
            tx.prepare_cached(INSERT_SQL)?.execute([nonce])?;
            Ok(())
        }
        Err(err) => Err(err.into()),
    }
}

fn temp_mint_nonce_is_live(tx: &Transaction<'_>, nonce: i64) -> Result<bool> {
    const SELECT_SQL: &str = "SELECT 1 FROM temp._holon_scoped_input_mints WHERE nonce = ?1";
    let query = match tx.prepare_cached(SELECT_SQL) {
        Ok(mut stmt) => stmt.query_row([nonce], |_| Ok(())).optional(),
        Err(err) => Err(err),
    };
    match query {
        Ok(Some(())) => Ok(true),
        Ok(None) => Ok(false),
        Err(err) if is_missing_temp_mint_table(&err) => Ok(false),
        Err(err) => Err(err.into()),
    }
}

fn delete_temp_mint_nonce(tx: &Transaction<'_>, nonce: i64) -> Result<()> {
    const DELETE_SQL: &str = "DELETE FROM temp._holon_scoped_input_mints WHERE nonce = ?1";
    let deleted = match tx.prepare_cached(DELETE_SQL) {
        Ok(mut stmt) => stmt.execute([nonce]),
        Err(err) => Err(err),
    };
    match deleted {
        Ok(_) => Ok(()),
        Err(err) if is_missing_temp_mint_table(&err) => Ok(()),
        Err(err) => Err(err.into()),
    }
}

/// Non-`Clone`, physical-transaction-bound ledger of fresh double-`NULL` rows
/// physically `INSERT`ed from absent during this transaction.
pub(crate) struct ScopedInputWriteMint<'tx, 'conn> {
    tx: &'tx Transaction<'conn>,
    scope: InputEvidenceScope,
    minted: BTreeMap<Key, MintedRowToken>,
}

struct ExistingCanonicalRow {
    rowid: i64,
    agent_id: String,
    identity_incarnation: Option<u64>,
    input_evidence_revision: Option<u64>,
    payload_json: String,
}

fn table_and_pk(family: Family) -> (&'static str, &'static str) {
    match family {
        Family::Message => ("messages", "evidence_id"),
        Family::Turn => ("turn_records", "turn_id"),
        Family::ToolExecution => ("tool_executions", "evidence_id"),
        Family::Brief => ("briefs", "evidence_id"),
        Family::Transcript => ("transcript_entries", "evidence_id"),
        Family::Attempt => ("execution_protocol_attempts", "attempt_id"),
        Family::Outcome => ("execution_protocol_outcomes", "outcome_id"),
        Family::WorkExecution => ("execution_protocol_work_items", "work_item_id"),
    }
}

fn query_existing_row(tx: &Transaction<'_>, key: &Key) -> Result<Option<ExistingCanonicalRow>> {
    let (table, pk) = table_and_pk(key.family);
    Ok(tx
        .query_row(
            &format!(
                "SELECT rowid, agent_id, identity_incarnation, input_evidence_revision, payload_json
                 FROM {table} WHERE {pk} = ?1"
            ),
            [&key.id],
            |row| {
                Ok(ExistingCanonicalRow {
                    rowid: row.get(0)?,
                    agent_id: row.get(1)?,
                    identity_incarnation: row.get(2)?,
                    input_evidence_revision: row.get(3)?,
                    payload_json: row.get(4)?,
                })
            },
        )
        .optional()?)
}

fn ensure_preexisting_row_owned(
    scope: &InputEvidenceScope,
    key: &Key,
    existing: &ExistingCanonicalRow,
) -> Result<()> {
    ensure!(
        existing.agent_id == scope.agent_id,
        "existing evidence ID belongs to another agent"
    );
    let Some(incarnation) = existing.identity_incarnation else {
        return Err(InputEvidenceSnapshotError::needs_preparation(scope, &key.id).into());
    };
    ensure!(
        incarnation == scope.identity_incarnation
            && existing.input_evidence_revision.is_some_and(|rev| rev > 0),
        "existing evidence ID is not owned by this incarnation"
    );
    Ok(())
}

impl<'tx, 'conn> ScopedInputWriteMint<'tx, 'conn> {
    pub(crate) fn new(tx: &'tx Transaction<'conn>, scope: InputEvidenceScope) -> Self {
        Self {
            tx,
            scope,
            minted: BTreeMap::new(),
        }
    }

    fn ensure_bound(&self, tx: &Transaction<'_>, scope: &InputEvidenceScope) -> Result<()> {
        ensure!(
            std::ptr::eq(self.tx, tx),
            "ScopedInputWriteMint crossed physical transaction"
        );
        ensure!(
            &self.scope == scope,
            "ScopedInputWriteMint crossed reserved scope"
        );
        Ok(())
    }

    fn matches_live_transitional_row(
        &self,
        tx: &Transaction<'_>,
        key: &Key,
        existing: &ExistingCanonicalRow,
    ) -> Result<bool> {
        let Some(token) = self.minted.get(key) else {
            return Ok(false);
        };
        if token.rowid != existing.rowid
            || existing.agent_id != self.scope.agent_id
            || existing.identity_incarnation.is_some()
            || existing.input_evidence_revision.is_some()
            || token.payload_hash != content_hash(&existing.payload_json)
        {
            return Ok(false);
        }
        temp_mint_nonce_is_live(tx, token.nonce)
    }

    /// Validate a candidate evidence key before deriving any non-table side
    /// effect (such as wait matching or recovery budget charging) without
    /// minting a write token.
    pub(crate) fn validate_candidate_before_use(
        &mut self,
        tx: &Transaction<'_>,
        scope: &InputEvidenceScope,
        key: &Key,
    ) -> Result<()> {
        self.ensure_bound(tx, scope)?;
        ensure!(
            canonical_input::prune_revision_on(tx, scope, key)?.is_none(),
            "scoped writer cannot reuse a pruned evidence ID"
        );
        let Some(existing) = query_existing_row(tx, key)? else {
            // A savepoint rollback may have removed a previously inserted row.
            self.minted.remove(key);
            return Ok(());
        };
        if self.matches_live_transitional_row(tx, key, &existing)? {
            return Ok(());
        }
        self.minted.remove(key);
        ensure_preexisting_row_owned(scope, key, &existing)
    }

    fn classify_write<'a>(
        &mut self,
        tx: &Transaction<'_>,
        scope: &'a InputEvidenceScope,
        key: &Key,
    ) -> Result<(ScopedRowWrite<'a>, Option<String>)> {
        self.ensure_bound(tx, scope)?;
        ensure!(
            canonical_input::prune_revision_on(tx, scope, key)?.is_none(),
            "scoped writer cannot reuse a pruned evidence ID"
        );
        let Some(existing) = query_existing_row(tx, key)? else {
            self.minted.remove(key);
            return Ok((
                ScopedRowWrite::InsertFresh {
                    agent_id: &scope.agent_id,
                },
                None,
            ));
        };
        if self.matches_live_transitional_row(tx, key, &existing)? {
            return Ok((
                ScopedRowWrite::UpdateSameTxMinted {
                    agent_id: &scope.agent_id,
                    expected_rowid: existing.rowid,
                },
                Some(existing.payload_json),
            ));
        }
        self.minted.remove(key);
        ensure_preexisting_row_owned(scope, key, &existing)?;
        Ok((
            ScopedRowWrite::UpdateOwned {
                agent_id: &scope.agent_id,
                identity_incarnation: scope.identity_incarnation,
                rowid: existing.rowid,
            },
            Some(existing.payload_json),
        ))
    }

    fn record_outcome(
        &mut self,
        tx: &Transaction<'_>,
        key: Key,
        outcome: ScopedRowWriteOutcome,
    ) -> Result<()> {
        match outcome {
            ScopedRowWriteOutcome::InsertedFresh {
                rowid,
                payload_hash,
            } => {
                let nonce = NEXT_MINT_NONCE.fetch_add(1, Ordering::Relaxed);
                record_temp_mint_nonce(tx, nonce)?;
                if let Some(previous) = self.minted.insert(
                    key,
                    MintedRowToken {
                        rowid,
                        payload_hash,
                        nonce,
                    },
                ) {
                    let _ = delete_temp_mint_nonce(tx, previous.nonce);
                }
            }
            ScopedRowWriteOutcome::Updated {
                rowid,
                payload_hash,
            } => {
                if let Some(token) = self.minted.get_mut(&key) {
                    ensure!(
                        token.rowid == rowid && temp_mint_nonce_is_live(tx, token.nonce)?,
                        "same-transaction minted update lost live physical row for {:?}",
                        key
                    );
                    token.payload_hash = payload_hash;
                }
            }
        }
        Ok(())
    }

    /// Consume the single-use physical-transaction insert token when D3
    /// registers a fresh double-`NULL` row (`revision_on == None`).
    pub(in crate::runtime_db) fn consume_for_registration(
        &mut self,
        tx: &Transaction<'_>,
        scope: &InputEvidenceScope,
        key: &Key,
    ) -> Result<i64> {
        self.ensure_bound(tx, scope)?;
        let Some(existing) = query_existing_row(tx, key)? else {
            self.minted.remove(key);
            bail!("committed input evidence is missing");
        };
        if self.matches_live_transitional_row(tx, key, &existing)? {
            let token = self.minted.remove(key).expect("verified live token");
            delete_temp_mint_nonce(tx, token.nonce)?;
            return Ok(token.rowid);
        }
        self.minted.remove(key);
        ensure_preexisting_row_owned(scope, key, &existing)?;
        bail!(
            "canonical InputEvidence registration lacked a live physical-transaction insert token for {:?}",
            key
        )
    }
}

fn validate_cleanup_with_mint_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    cleanup: Option<&ExistingAdmissionInputProof>,
    mint: &ScopedInputWriteMint<'_, '_>,
    key: &Key,
) -> Result<()> {
    if let Some(proof) = cleanup {
        if let Some(existing) = query_existing_row(tx, key)? {
            if mint.matches_live_transitional_row(tx, key, &existing)? {
                return proof.validate_same_tx_minted_key_tx(tx, scope, key);
            }
        }
        proof.validate_key_tx(tx, key)?;
    }
    Ok(())
}

/// Unified canonical writer adapter supporting unscoped fixtures, `Active`
/// scoped writes (backed by `ScopedInputWriteMint`), and `Deleting` recovery
/// cleanup (`ExistingAdmissionInputProof` + `ScopedInputWriteMint`).
pub(crate) struct ScopedInputWriter<'tx, 'conn, 'a> {
    scope: Option<&'a InputEvidenceScope>,
    cleanup: Option<&'a ExistingAdmissionInputProof>,
    mint: Option<ScopedInputWriteMint<'tx, 'conn>>,
}

impl<'tx, 'conn, 'a> ScopedInputWriter<'tx, 'conn, 'a> {
    pub(crate) fn new(
        tx: &'tx Transaction<'conn>,
        scope: Option<&'a InputEvidenceScope>,
        cleanup: Option<&'a ExistingAdmissionInputProof>,
    ) -> Self {
        let mint = scope.map(|scope| ScopedInputWriteMint::new(tx, scope.clone()));
        Self {
            scope,
            cleanup,
            mint,
        }
    }

    pub(crate) fn scope(&self) -> Option<&'a InputEvidenceScope> {
        self.scope
    }

    pub(crate) fn cleanup(&self) -> Option<&'a ExistingAdmissionInputProof> {
        self.cleanup
    }

    pub(crate) fn mint_mut(&mut self) -> Option<&mut ScopedInputWriteMint<'tx, 'conn>> {
        self.mint.as_mut()
    }

    pub(crate) fn validate_candidate_before_use(
        &mut self,
        tx: &Transaction<'_>,
        family: Family,
        id: &str,
    ) -> Result<()> {
        let key = Key::new(family, id);
        if let (Some(scope), Some(mint)) = (self.scope, self.mint.as_mut()) {
            validate_cleanup_with_mint_tx(tx, scope, self.cleanup, mint, &key)?;
            mint.validate_candidate_before_use(tx, scope, &key)?;
        } else if let Some(proof) = self.cleanup {
            proof.validate_key_tx(tx, &key)?;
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
        let key = Key::new(Family::Message, &message.id);
        let mint = self.mint.as_mut().expect("scoped writer owns mint");
        validate_cleanup_with_mint_tx(tx, scope, self.cleanup, mint, &key)?;
        let (mode, existing) = mint.classify_write(tx, scope, &key)?;
        let (stored, inserted, outcome) =
            EVIDENCE_WRITES.append_message_scoped_tx(tx, message, mode, existing.as_deref())?;
        mint.record_outcome(tx, key, outcome)?;
        Ok((stored, inserted))
    }

    pub(crate) fn upsert_message(
        &mut self,
        tx: &Transaction<'_>,
        message: &MessageEnvelope,
    ) -> Result<()> {
        let Some(scope) = self.scope else {
            return upsert_message_tx(tx, message);
        };
        let key = Key::new(Family::Message, &message.id);
        let mint = self.mint.as_mut().expect("scoped writer owns mint");
        validate_cleanup_with_mint_tx(tx, scope, self.cleanup, mint, &key)?;
        let (mode, existing) = mint.classify_write(tx, scope, &key)?;
        let outcome =
            EVIDENCE_WRITES.upsert_message_scoped_tx(tx, message, mode, existing.as_deref())?;
        mint.record_outcome(tx, key, outcome)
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
        let key = Key::new(Family::Transcript, &entry.id);
        let mint = self.mint.as_mut().expect("scoped writer owns mint");
        validate_cleanup_with_mint_tx(tx, scope, self.cleanup, mint, &key)?;
        let (mode, existing) = mint.classify_write(tx, scope, &key)?;
        let (stored, inserted, outcome) = EVIDENCE_WRITES.append_transcript_entry_scoped_tx(
            tx,
            entry,
            mode,
            existing.as_deref(),
        )?;
        mint.record_outcome(tx, key, outcome)?;
        Ok((stored, inserted))
    }

    pub(crate) fn upsert_transcript_entry(
        &mut self,
        tx: &Transaction<'_>,
        entry: &TranscriptEntry,
    ) -> Result<()> {
        let Some(scope) = self.scope else {
            return upsert_transcript_entry_tx(tx, entry);
        };
        let key = Key::new(Family::Transcript, &entry.id);
        let mint = self.mint.as_mut().expect("scoped writer owns mint");
        validate_cleanup_with_mint_tx(tx, scope, self.cleanup, mint, &key)?;
        let (mode, existing) = mint.classify_write(tx, scope, &key)?;
        let outcome = EVIDENCE_WRITES.upsert_transcript_entry_scoped_tx(
            tx,
            entry,
            mode,
            existing.as_deref(),
        )?;
        mint.record_outcome(tx, key, outcome)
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
        let key = Key::new(Family::ToolExecution, &record.id);
        let mint = self.mint.as_mut().expect("scoped writer owns mint");
        validate_cleanup_with_mint_tx(tx, scope, self.cleanup, mint, &key)?;
        let (mode, existing) = mint.classify_write(tx, scope, &key)?;
        let outcome = EVIDENCE_WRITES.insert_tool_evidence_scoped_tx(
            tx,
            record,
            mode,
            existing.as_deref(),
        )?;
        mint.record_outcome(tx, key, outcome)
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
        let key = Key::new(Family::ToolExecution, &tool_execution.id);
        let mint = self.mint.as_mut().expect("scoped writer owns mint");
        validate_cleanup_with_mint_tx(tx, scope, self.cleanup, mint, &key)?;
        let (mode, existing) = mint.classify_write(tx, scope, &key)?;
        if let Some(existing_payload) = existing.as_deref() {
            let decoded: ToolExecutionRecord = serde_json::from_str(existing_payload)?;
            if decoded == *tool_execution {
                return Ok(false);
            }
            validate_completion_tool_transition(&decoded, tool_execution)?;
        }
        let outcome = EVIDENCE_WRITES.insert_tool_evidence_scoped_tx(
            tx,
            tool_execution,
            mode,
            existing.as_deref(),
        )?;
        mint.record_outcome(tx, key, outcome)?;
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
        let key = Key::new(Family::Brief, &brief.id);
        let mint = self.mint.as_mut().expect("scoped writer owns mint");
        validate_cleanup_with_mint_tx(tx, scope, self.cleanup, mint, &key)?;
        let (mode, existing) = mint.classify_write(tx, scope, &key)?;
        let outcome = EVIDENCE_WRITES.insert_brief_evidence_scoped_tx(
            tx,
            brief,
            mode,
            existing.as_deref(),
        )?;
        mint.record_outcome(tx, key, outcome)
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
        let key = Key::new(Family::Brief, &brief.id);
        let mint = self.mint.as_mut().expect("scoped writer owns mint");
        validate_cleanup_with_mint_tx(tx, scope, self.cleanup, mint, &key)?;
        let (mode, existing) = mint.classify_write(tx, scope, &key)?;
        let (linked, outcome) = EVIDENCE_WRITES.upsert_brief_with_created_event_seq_scoped_tx(
            tx,
            brief,
            event_seq,
            mode,
            existing.as_deref(),
        )?;
        mint.record_outcome(tx, key, outcome)?;
        Ok(linked)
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

    pub(crate) fn link_transition_brief_created_events(
        &mut self,
        tx: &Transaction<'_>,
        brief_evidence: &[BriefRecord],
        committed_events: &[AuditEventAck],
    ) -> Result<()> {
        if self.scope.is_none() {
            return super::evidence::link_transition_brief_created_events_tx(
                tx,
                brief_evidence,
                committed_events,
            );
        }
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
                let brief = self.upsert_brief_with_created_event_seq(tx, brief, event.event_seq)?;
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
        let key = Key::new(Family::Turn, &record.turn_id);
        let mint = self.mint.as_mut().expect("scoped writer owns mint");
        validate_cleanup_with_mint_tx(tx, scope, self.cleanup, mint, &key)?;
        let (mode, existing) = mint.classify_write(tx, scope, &key)?;
        let outcome = holon_storage::turn::upsert_turn_record_scoped_tx(
            tx,
            record,
            &super::conversation::REVISION_WRITES,
            mode,
            existing.as_deref(),
        )?;
        mint.record_outcome(tx, key, outcome)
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
