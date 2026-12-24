//! Explicit, owned evidence and Host-maintenance whole-transaction commands.
//! No command body, mutable current record, or large tool output is a receipt.
use anyhow::{ensure, Result};
use chrono::{DateTime, Utc};
use holon_storage::write_callback_phases::WriteCallbackPhases;
use rusqlite::{params, OptionalExtension, Transaction};
use sha2::{Digest, Sha256};

#[cfg(test)]
use super::evidence::{append_message_tx, committed_message_tx, CommittedTurnRecord};
use super::{
    evidence::{
        append_brief_with_created_event_tx, append_transcript_entry_tx, committed_tool_tx,
        committed_transcript_tx, insert_runtime_index_changes_tx, insert_tool_evidence_tx,
        upsert_transcript_entry_tx, BriefCreatedCommit,
    },
    input_evidence_snapshot::{
        validate_existing_input_evidence_tx, CanonicalInputEvidence as Fact,
    },
    input_evidence_writes::{
        acknowledge_input_evidence_tx, validate_input_evidence_scope_tx, InputEvidenceCommit,
    },
    input_mutation_receipts::{
        canonical_command_digest, insert_input_mutation_receipt_tx,
        lookup_input_mutation_receipt_tx, InputMutationEvidenceFamily as ResultFamily,
        InputMutationFamily, InputMutationOutcome, InputMutationResult, InputMutationScopeOutcome,
        PreparedInputMutation,
    },
    repositories::{committed_turn_record_tx, upsert_turn_record_tx},
    retention::{RuntimeDbRetentionPolicy, ScopedRuntimeDbRetentionCommit},
    transitions::InputMutationExecution,
    write_queue::RuntimeDbWriteContext,
    EvidenceRepository, RuntimeDb, RuntimeIndexChange,
};
#[cfg(test)]
use crate::types::MessageEnvelope;
use crate::{
    runtime::resident_input_evidence::{
        InputEvidenceFamily as Family, InputEvidenceKey, InputEvidenceScope,
    },
    types::{AuditEvent, BriefRecord, ToolExecutionRecord, TranscriptEntry, TurnRecord},
};

#[derive(Debug, serde::Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum EvidenceCommand {
    #[cfg(test)]
    Message {
        record: MessageEnvelope,
        index_changes: Vec<RuntimeIndexChange>,
    },
    #[cfg(test)]
    Turn {
        record: TurnRecord,
    },
    TurnBarrier {
        record: TurnRecord,
        prior_digest: String,
    },
    TurnIdleBatch {
        record: TurnRecord,
        prior_digest: String,
    },
    Transcript {
        record: TranscriptEntry,
    },
    Tool {
        record: ToolExecutionRecord,
        index_changes: Vec<RuntimeIndexChange>,
    },
    ToolResult {
        record: ToolExecutionRecord,
        index_changes: Vec<RuntimeIndexChange>,
        event: AuditEvent,
        barrier: Option<ToolResultBarrier>,
    },
    BriefCreated {
        record: BriefRecord,
        event: AuditEvent,
        index_changes: Vec<RuntimeIndexChange>,
    },
}
#[derive(Debug, serde::Serialize)]
struct ToolResultBarrier {
    record: TurnRecord,
    prior_digest: String,
    event: AuditEvent,
}

const RECEIPTLESS_COMMAND_DIGEST: &str =
    "0000000000000000000000000000000000000000000000000000000000000000";

impl EvidenceCommand {
    fn persists_receipt(&self) -> bool {
        matches!(
            self,
            Self::ToolResult { .. }
                | Self::BriefCreated { .. }
                | Self::TurnBarrier { .. }
                | Self::TurnIdleBatch { .. }
        ) || matches!(
            self,
            Self::Tool { record, .. }
                if record.status == crate::types::ToolExecutionStatus::Pending
                    || record.call_binding.is_some()
        )
    }

    fn identity(&self) -> (&str, &str, Family, ResultFamily) {
        match self {
            #[cfg(test)]
            Self::Message { record, .. } => (
                &record.agent_id,
                &record.id,
                Family::Message,
                ResultFamily::Message,
            ),
            #[cfg(test)]
            Self::Turn { record } => (
                &record.agent_id,
                &record.turn_id,
                Family::Turn,
                ResultFamily::Turn,
            ),
            Self::TurnBarrier { record, .. } | Self::TurnIdleBatch { record, .. } => (
                &record.agent_id,
                &record.turn_id,
                Family::Turn,
                ResultFamily::Turn,
            ),
            Self::Transcript { record } => (
                &record.agent_id,
                &record.id,
                Family::Transcript,
                ResultFamily::Transcript,
            ),
            Self::Tool { record, .. } | Self::ToolResult { record, .. } => (
                &record.agent_id,
                &record.id,
                Family::ToolExecution,
                ResultFamily::ToolExecution,
            ),
            Self::BriefCreated { record, .. } => (
                &record.agent_id,
                &record.id,
                Family::Brief,
                ResultFamily::Brief,
            ),
        }
    }
}

/// Unprepared input moved into storage once to derive its original index intent.
#[derive(Debug)]
pub(crate) enum InputEvidenceWrite {
    Transcript(TranscriptEntry),
    Tool(ToolExecutionRecord),
    ToolResult {
        record: ToolExecutionRecord,
        event: AuditEvent,
        barrier: Option<TurnRecord>,
    },
    BriefCreated {
        brief: BriefRecord,
        event: AuditEvent,
    },
}

/// No Clone: callers freeze and retain the single original body before begin.
#[derive(Debug)]
pub(crate) struct PreparedInputEvidence {
    descriptor: PreparedInputMutation,
    primary_scope: InputEvidenceScope,
    command: std::sync::Arc<EvidenceCommand>,
    persists_receipt: bool,
    #[cfg(test)]
    fault: Option<super::transitions::TransitionFaultPoint>,
}

#[derive(Debug, Clone)]
pub(crate) struct ReceiptlessEvidenceProbe(std::sync::Arc<EvidenceCommand>);

impl ReceiptlessEvidenceProbe {
    pub(super) fn resolve_in_tx(
        &self,
        primary_scope: &InputEvidenceScope,
        prepared: &PreparedInputMutation,
        tx: &Transaction<'_>,
    ) -> Result<super::input_mutation_receipts::InputMutationResolution> {
        use super::input_mutation_receipts::{InputMutationReceipt, InputMutationResolution};

        let committed_at = prepared.prepared_at();
        let build_scopes = || {
            prepared
                .scopes()
                .iter()
                .map(|reserved| {
                    let primary = reserved == primary_scope;
                    InputMutationScopeOutcome {
                        install_keys: Default::default(),
                        scope: reserved.clone(),
                        audit_events: Vec::new(),
                        notify_memory_index: primary,
                        notify_scheduler: primary,
                    }
                })
                .collect()
        };
        match self.0.as_ref() {
            EvidenceCommand::Transcript { record } => {
                let row: Option<(Option<i64>, String)> = tx
                    .query_row(
                        "SELECT transcript_seq, content_hash FROM transcript_entries
                         WHERE agent_id=?1 AND identity_incarnation=?2
                           AND evidence_id=?3 AND input_evidence_revision > 0",
                        params![
                            primary_scope.agent_id,
                            primary_scope.identity_incarnation,
                            record.id
                        ],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                let Some((raw_seq, stored_hash)) = row else {
                    return Ok(InputMutationResolution::Absent);
                };
                let actual_seq = raw_seq.map(u64::try_from).transpose()?;
                if record.transcript_seq.is_some() && record.transcript_seq != actual_seq {
                    return Ok(InputMutationResolution::Absent);
                }
                let mut expected_committed = record.clone();
                expected_committed.transcript_seq = actual_seq;
                let expected_hash = holon_storage::evidence::content_hash(&serde_json::to_string(
                    &expected_committed,
                )?);
                if stored_hash != expected_hash {
                    return Ok(InputMutationResolution::Absent);
                }
                Ok(InputMutationResolution::Present(InputMutationReceipt {
                    prepared: prepared.clone(),
                    outcome: InputMutationOutcome {
                        result: InputMutationResult::Evidence {
                            family: ResultFamily::Transcript,
                            id: record.id.clone(),
                            actual_seq,
                            created_event_seq: None,
                            created_at: None,
                        },
                        applied: true,
                        delivery_receipt: None,
                        scopes: build_scopes(),
                    },
                    committed_at,
                }))
            }
            EvidenceCommand::Tool { record, .. } => {
                let stored_hash: Option<String> = tx
                    .query_row(
                        "SELECT content_hash FROM tool_executions
                         WHERE agent_id=?1 AND identity_incarnation=?2
                           AND evidence_id=?3 AND input_evidence_revision > 0",
                        params![
                            primary_scope.agent_id,
                            primary_scope.identity_incarnation,
                            record.id
                        ],
                        |r| r.get(0),
                    )
                    .optional()?;
                let Some(stored_hash) = stored_hash else {
                    return Ok(InputMutationResolution::Absent);
                };
                let expected_hash = holon_storage::evidence::content_hash(
                    &holon_storage::evidence::full_payload_json(record)?,
                );
                if stored_hash != expected_hash {
                    return Ok(InputMutationResolution::Absent);
                }
                Ok(InputMutationResolution::Present(InputMutationReceipt {
                    prepared: prepared.clone(),
                    outcome: InputMutationOutcome {
                        result: InputMutationResult::Evidence {
                            family: ResultFamily::ToolExecution,
                            id: record.id.clone(),
                            actual_seq: None,
                            created_event_seq: None,
                            created_at: None,
                        },
                        applied: true,
                        delivery_receipt: None,
                        scopes: build_scopes(),
                    },
                    committed_at,
                }))
            }
            #[cfg(test)]
            EvidenceCommand::Message { record, .. } => {
                let row: Option<(Option<i64>, String)> = tx
                    .query_row(
                        "SELECT message_seq, content_hash FROM messages
                         WHERE agent_id=?1 AND identity_incarnation=?2
                           AND evidence_id=?3 AND input_evidence_revision > 0",
                        params![
                            primary_scope.agent_id,
                            primary_scope.identity_incarnation,
                            record.id
                        ],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                let Some((raw_seq, stored_hash)) = row else {
                    return Ok(InputMutationResolution::Absent);
                };
                let actual_seq = raw_seq.map(u64::try_from).transpose()?;
                let mut expected_committed = record.clone();
                if expected_committed.message_seq.is_none() {
                    expected_committed.message_seq = actual_seq;
                }
                let expected_hash = holon_storage::evidence::content_hash(&serde_json::to_string(
                    &expected_committed,
                )?);
                if stored_hash != expected_hash {
                    return Ok(InputMutationResolution::Absent);
                }
                Ok(InputMutationResolution::Present(InputMutationReceipt {
                    prepared: prepared.clone(),
                    outcome: InputMutationOutcome {
                        result: InputMutationResult::Evidence {
                            family: ResultFamily::Message,
                            id: record.id.clone(),
                            actual_seq,
                            created_event_seq: None,
                            created_at: None,
                        },
                        applied: true,
                        delivery_receipt: None,
                        scopes: build_scopes(),
                    },
                    committed_at,
                }))
            }
            #[cfg(test)]
            EvidenceCommand::Turn { record } => {
                let stored_payload: Option<String> = tx
                    .query_row(
                        "SELECT payload_json FROM turn_records
                         WHERE agent_id=?1 AND identity_incarnation=?2
                           AND turn_id=?3 AND input_evidence_revision > 0",
                        params![
                            primary_scope.agent_id,
                            primary_scope.identity_incarnation,
                            record.turn_id
                        ],
                        |r| r.get(0),
                    )
                    .optional()?;
                let Some(stored_payload) = stored_payload else {
                    return Ok(InputMutationResolution::Absent);
                };
                let actual: TurnRecord = serde_json::from_str(&stored_payload)?;
                if &actual != record {
                    return Ok(InputMutationResolution::Absent);
                }
                Ok(InputMutationResolution::Present(InputMutationReceipt {
                    prepared: prepared.clone(),
                    outcome: InputMutationOutcome {
                        result: InputMutationResult::Evidence {
                            family: ResultFamily::Turn,
                            id: record.turn_id.clone(),
                            actual_seq: None,
                            created_event_seq: None,
                            created_at: None,
                        },
                        applied: true,
                        delivery_receipt: None,
                        scopes: build_scopes(),
                    },
                    committed_at,
                }))
            }
            _ => Ok(InputMutationResolution::Absent),
        }
    }
}
// Exhaustive destructuring makes every non-batch Turn field part of the fence.
fn idle_batch_invariants(record: &TurnRecord) -> impl PartialEq + '_ {
    let TurnRecord {
        turn_id,
        turn_index,
        agent_id,
        run_id,
        current_work_item_id,
        owner,
        attribution,
        trigger,
        input_message_ids: _,
        idle_input_batch: _,
        live_input_batches,
        tool_execution_ids,
        produced_brief_ids,
        delivery_summary_ids,
        completed_work_item_ids,
        waiting_condition_ids,
        runtime_failure,
        terminal,
        replay,
        external_side_effect_possible,
        external_side_effect_tool_call_id,
        operator_dispatch_fenced,
        created_at,
    } = record;
    (
        (
            turn_id,
            turn_index,
            agent_id,
            run_id,
            current_work_item_id,
            owner,
            attribution,
            trigger,
            live_input_batches,
            tool_execution_ids,
        ),
        (
            produced_brief_ids,
            delivery_summary_ids,
            completed_work_item_ids,
            waiting_condition_ids,
            runtime_failure,
            terminal,
            replay,
            external_side_effect_possible,
            external_side_effect_tool_call_id,
            operator_dispatch_fenced,
            created_at,
        ),
    )
}

fn admitted_canonical_digest(value: &impl serde::Serialize) -> Result<String> {
    let mut canonical = serde_json::to_value(value)?;
    canonical.sort_all_objects();
    struct DigestWriter(Sha256);
    impl std::io::Write for DigestWriter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.update(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut writer = DigestWriter(Sha256::new());
    serde_json::to_writer(&mut writer, &canonical)?;
    Ok(format!("{:x}", writer.0.finalize()))
}

impl PreparedInputEvidence {
    fn new(
        scope: InputEvidenceScope,
        nonce: String,
        at: DateTime<Utc>,
        command: EvidenceCommand,
    ) -> Result<Self> {
        Self::new_with_digest(scope, nonce, at, command, canonical_command_digest)
    }
    fn new_with_digest(
        scope: InputEvidenceScope,
        nonce: String,
        at: DateTime<Utc>,
        command: EvidenceCommand,
        digest: impl FnOnce(&EvidenceCommand) -> Result<String>,
    ) -> Result<Self> {
        ensure!(
            command.identity().0 == scope.agent_id,
            "prepared evidence belongs to another scope"
        );
        let persists_receipt = command.persists_receipt();
        let command_digest = if persists_receipt {
            digest(&command)?
        } else {
            RECEIPTLESS_COMMAND_DIGEST.to_owned()
        };
        let descriptor = PreparedInputMutation::new(
            InputMutationFamily::Evidence,
            nonce,
            vec![scope.clone()],
            command_digest,
            at,
        )?;
        Ok(Self {
            descriptor,
            primary_scope: scope,
            command: std::sync::Arc::new(command),
            persists_receipt,
            #[cfg(test)]
            fault: None,
        })
    }
    #[cfg(test)]
    pub(crate) fn message(
        scope: InputEvidenceScope,
        nonce: String,
        at: DateTime<Utc>,
        record: MessageEnvelope,
        index_changes: Vec<RuntimeIndexChange>,
    ) -> Result<Self> {
        Self::new(
            scope,
            nonce,
            at,
            EvidenceCommand::Message {
                record,
                index_changes,
            },
        )
    }
    #[cfg(test)]
    pub(crate) fn turn(
        scope: InputEvidenceScope,
        nonce: String,
        at: DateTime<Utc>,
        record: TurnRecord,
    ) -> Result<Self> {
        Self::new(scope, nonce, at, EvidenceCommand::Turn { record })
    }
    pub(crate) fn turn_barrier(
        scope: InputEvidenceScope,
        nonce: String,
        at: DateTime<Utc>,
        prior: &TurnRecord,
        possible: bool,
        tool_call_id: Option<&str>,
    ) -> Result<Self> {
        ensure!(
            prior.terminal.is_none() && prior.external_side_effect_possible != possible,
            "Turn barrier requires an unfinished changed flag"
        );
        let prior_digest = canonical_command_digest(prior)?;
        let mut record = prior.clone();
        record.external_side_effect_possible = possible;
        record.external_side_effect_tool_call_id = tool_call_id.map(str::to_owned);
        let command = EvidenceCommand::TurnBarrier {
            record,
            prior_digest,
        };
        Self::new(scope, nonce, at, command)
    }
    pub(crate) fn transcript(
        scope: InputEvidenceScope,
        nonce: String,
        at: DateTime<Utc>,
        record: TranscriptEntry,
    ) -> Result<Self> {
        Self::new(scope, nonce, at, EvidenceCommand::Transcript { record })
    }
    pub(crate) fn turn_idle_batch(
        scope: InputEvidenceScope,
        nonce: String,
        at: DateTime<Utc>,
        prior: &TurnRecord,
        record: TurnRecord,
    ) -> Result<Self> {
        ensure!(
            prior.terminal.is_none() && prior.idle_input_batch.is_none(),
            "idle batch requires an unfinished unattached Turn"
        );
        ensure!(
            idle_batch_invariants(prior) == idle_batch_invariants(&record),
            "idle batch changed unrelated Turn fields"
        );
        let prior_digest = admitted_canonical_digest(prior)?;
        let command = EvidenceCommand::TurnIdleBatch {
            record,
            prior_digest,
        };
        Self::new_with_digest(scope, nonce, at, command, admitted_canonical_digest)
    }
    pub(crate) fn tool(
        scope: InputEvidenceScope,
        nonce: String,
        at: DateTime<Utc>,
        record: ToolExecutionRecord,
        index_changes: Vec<RuntimeIndexChange>,
    ) -> Result<Self> {
        Self::new(
            scope,
            nonce,
            at,
            EvidenceCommand::Tool {
                record,
                index_changes,
            },
        )
    }
    pub(crate) fn tool_result(
        scope: InputEvidenceScope,
        nonce: String,
        at: DateTime<Utc>,
        record: ToolExecutionRecord,
        index_changes: Vec<RuntimeIndexChange>,
        event: AuditEvent,
        prior: Option<TurnRecord>,
    ) -> Result<Self> {
        let original_execution_audit = event.kind == "tool_executed"
            || (event.kind == "tool_execution_failed"
                && record.status == crate::types::ToolExecutionStatus::Error
                && ((record.call_binding.is_some()
                    && crate::tool::names::EXTERNAL_COMMAND_TOOLS
                        .contains(&record.tool_name.as_str()))
                    || (record.tool_name == crate::tool::names::EXEC_COMMAND
                        && prior.as_ref().is_some_and(|turn| {
                            turn.external_side_effect_tool_call_id.is_some()
                        }))));
        ensure!(
            original_execution_audit
                && event
                    .data
                    .get("tool_execution_id")
                    .and_then(serde_json::Value::as_str)
                    == Some(record.id.as_str())
                && event
                    .data
                    .get("agent_id")
                    .and_then(serde_json::Value::as_str)
                    == Some(scope.agent_id.as_str()),
            "Tool result requires its original execution audit"
        );
        if let Some(binding) = &record.call_binding {
            ensure!(
                prior.is_none()
                    && event
                        .data
                        .get("tool_call_id")
                        .and_then(serde_json::Value::as_str)
                        == Some(binding.tool_call_id.as_str()),
                "external command result audit differs from its attempt binding"
            );
        }
        let barrier = prior
            .map(|mut prior| -> Result<_> {
                ensure!(
                    prior.agent_id == scope.agent_id
                        && record.agent_id == scope.agent_id
                        && record.turn_id.as_deref() == Some(prior.turn_id.as_str())
                        && record.turn_index == prior.turn_index
                        && prior.terminal.is_none()
                        && prior.external_side_effect_possible
                        && prior
                            .external_side_effect_tool_call_id
                            .as_deref()
                            .is_none_or(|call_id| {
                                event
                                    .data
                                    .get("tool_call_id")
                                    .and_then(serde_json::Value::as_str)
                                    == Some(call_id)
                            })
                        && matches!(
                            record.status,
                            crate::types::ToolExecutionStatus::Success
                                | crate::types::ToolExecutionStatus::Error
                        )
                        && matches!(
                            record.tool_name.as_str(),
                            crate::tool::names::EXEC_COMMAND
                                | crate::tool::names::EXEC_COMMAND_BATCH
                        ),
                    "Tool result barrier differs from its original command Turn"
                );
                let prior_digest = admitted_canonical_digest(&prior)?;
                prior.external_side_effect_possible = false;
                prior.external_side_effect_tool_call_id = None;
                let event = AuditEvent::legacy(
                    "external_command_checkpoint_durable",
                    serde_json::json!({
                        "agent_id": scope.agent_id,
                        "turn_id": prior.turn_id,
                        "tool_name": record.tool_name,
                        "recovery_policy": "resume_from_durable_tool_result",
                    }),
                );
                Ok(ToolResultBarrier {
                    record: prior,
                    prior_digest,
                    event,
                })
            })
            .transpose()?;
        Self::new_with_digest(
            scope,
            nonce,
            at,
            EvidenceCommand::ToolResult {
                record,
                index_changes,
                event,
                barrier,
            },
            admitted_canonical_digest,
        )
    }

    pub(crate) fn brief_created(
        scope: InputEvidenceScope,
        nonce: String,
        at: DateTime<Utc>,
        record: BriefRecord,
        event: AuditEvent,
        index_changes: Vec<RuntimeIndexChange>,
    ) -> Result<Self> {
        Self::new(
            scope,
            nonce,
            at,
            EvidenceCommand::BriefCreated {
                record,
                event,
                index_changes,
            },
        )
    }
    pub(crate) fn is_external_command_registration(&self) -> bool {
        matches!(
            self.command.as_ref(),
            EvidenceCommand::Tool { record, .. }
                if record.status == crate::types::ToolExecutionStatus::Pending
        )
    }

    pub(crate) fn is_fenced_tool_result(&self) -> bool {
        match self.command.as_ref() {
            EvidenceCommand::ToolResult {
                record, barrier, ..
            } => barrier.is_some() || record.call_binding.is_some(),
            _ => false,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_fault_for_test(
        mut self,
        fault: super::transitions::TransitionFaultPoint,
    ) -> Self {
        self.fault = Some(fault);
        self
    }

    pub(crate) fn descriptor(&self) -> &PreparedInputMutation {
        &self.descriptor
    }
    pub(crate) fn persists_receipt(&self) -> bool {
        self.persists_receipt
    }
    pub(crate) fn recovery_attempt(
        &self,
    ) -> super::input_mutation_receipts::OriginalInputMutationAttempt {
        use super::input_mutation_receipts::{
            OriginalInputMutationAttempt, ReceiptlessRecoveryProbe,
        };
        if self.persists_receipt {
            return OriginalInputMutationAttempt::new(self.descriptor.clone());
        }
        OriginalInputMutationAttempt::new_receiptless(
            self.descriptor.clone(),
            ReceiptlessRecoveryProbe::Evidence {
                primary_scope: self.primary_scope.clone(),
                probe: ReceiptlessEvidenceProbe(std::sync::Arc::clone(&self.command)),
            },
        )
    }
    pub(crate) fn primary_scope(&self) -> &InputEvidenceScope {
        &self.primary_scope
    }
    pub(crate) fn with_scope_group(mut self, scopes: Vec<InputEvidenceScope>) -> Result<Self> {
        ensure!(
            scopes.contains(&self.primary_scope),
            "prepared evidence group omits its original primary scope"
        );
        self.descriptor = PreparedInputMutation::new(
            self.descriptor.family(),
            self.descriptor.command_nonce().to_owned(),
            scopes,
            self.descriptor.command_digest().to_owned(),
            self.descriptor.prepared_at(),
        )?;
        Ok(self)
    }
}

/// Full records survive only the first ACK. Tool evidence needs no second full
/// body: its bounded, qualified delta is already present in InputEvidenceCommit.
#[derive(Debug)]
pub(crate) enum PreparedEvidenceValue {
    #[cfg(test)]
    Message(MessageEnvelope),
    #[cfg(test)]
    Turn(CommittedTurnRecord),
    TurnBarrierDone,
    Transcript(TranscriptEntry),
    ToolDone,
    ToolResult(Vec<super::transitions::AuditEventAck>),
    BriefCreated(BriefCreatedCommit),
}

impl EvidenceRepository<'_> {
    #[cfg(test)]
    pub(crate) fn commit_prepared_input_evidence(
        &self,
        prepared: &PreparedInputEvidence,
    ) -> Result<InputMutationExecution<InputEvidenceCommit<PreparedEvidenceValue>>> {
        self.commit_prepared_input_evidence_with_work_request(
            prepared,
            &super::work_snapshot::WorkDomainLoadRequest {
                capture: crate::runtime::resident_work::WorkCaptureRequest::current(),
                record_limit: 65_536,
                byte_limit: 64 * 1024 * 1024,
            },
        )
    }

    #[cfg(test)]
    pub(crate) fn commit_prepared_input_evidence_with_work_request(
        &self,
        prepared: &PreparedInputEvidence,
        work_request: &super::work_snapshot::WorkDomainLoadRequest,
    ) -> Result<InputMutationExecution<InputEvidenceCommit<PreparedEvidenceValue>>> {
        self.commit_prepared_input_evidence_with_budgets(prepared, work_request, None, None, None)
    }

    pub(crate) fn commit_prepared_input_evidence_with_task_budget(
        &self,
        prepared: &PreparedInputEvidence,
        work_request: &super::work_snapshot::WorkDomainLoadRequest,
        task_request: &super::task_snapshot::TaskDomainLoadRequest,
        ledger: &crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
        input_query_source: Option<
            &crate::runtime::resident_input_evidence::OriginalInputQuerySource,
        >,
        current_query_source: Option<
            &std::sync::Arc<crate::runtime_db::current_query::CurrentQuerySource>,
        >,
    ) -> Result<InputMutationExecution<InputEvidenceCommit<PreparedEvidenceValue>>> {
        self.commit_prepared_input_evidence_with_budgets(
            prepared,
            work_request,
            Some((task_request, ledger)),
            input_query_source,
            current_query_source,
        )
    }

    fn commit_prepared_input_evidence_with_budgets(
        &self,
        prepared: &PreparedInputEvidence,
        work_request: &super::work_snapshot::WorkDomainLoadRequest,
        task_budget: Option<(
            &super::task_snapshot::TaskDomainLoadRequest,
            &crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
        )>,
        input_query_source: Option<
            &crate::runtime::resident_input_evidence::OriginalInputQuerySource,
        >,
        current_query_source: Option<
            &std::sync::Arc<crate::runtime_db::current_query::CurrentQuerySource>,
        >,
    ) -> Result<InputMutationExecution<InputEvidenceCommit<PreparedEvidenceValue>>> {
        let scope = &prepared.primary_scope;
        let (agent, id, family, result_family) = prepared.command.identity();
        let tool_result = matches!(
            prepared.command.as_ref(),
            EvidenceCommand::ToolResult { .. }
        );
        let (operation, table) = match prepared.command.as_ref() {
            #[cfg(test)]
            EvidenceCommand::Message { .. } => ("runtime_db.input_message", "messages"),
            #[cfg(test)]
            EvidenceCommand::Turn { .. } => ("runtime_db.input_turn", "turn_records"),
            EvidenceCommand::TurnBarrier { .. } => ("runtime_db.turn_barrier", "turn_records"),
            EvidenceCommand::TurnIdleBatch { .. } => ("runtime_db.turn_idle_batch", "turn_records"),
            EvidenceCommand::Transcript { .. } => {
                ("runtime_db.input_transcript", "transcript_entries")
            }
            EvidenceCommand::Tool { .. } => ("runtime_db.tool_execution", "tool_executions"),
            EvidenceCommand::ToolResult { .. } => ("runtime_db.tool_result", "tool_executions"),
            EvidenceCommand::BriefCreated { .. } => ("runtime_db.input_brief", "briefs"),
        };
        let context = RuntimeDbWriteContext::sync(operation, table);
        // Tool execution/result callbacks start with a history-sensitive
        // read-only prefix (scope validation, receipt replay lookup, native
        // input and current preparation). Run those attempts DEFERRED so the
        // prefix holds no SQLite write lock and the first write statement
        // upgrades it. A concurrent writer that invalidated the read snapshot
        // rolls the attempt back definitely-not-committed; retry once on the
        // immediate path, which owns the bounded busy retry policy.
        let tool_write = matches!(
            prepared.command.as_ref(),
            EvidenceCommand::Tool { .. } | EvidenceCommand::ToolResult { .. }
        );
        let phases = tool_write.then(WriteCallbackPhases::default);
        let phase_recorder = phases.as_ref();
        let commit = |tx: &Transaction<'_>| {
            let tool_preflight_phase =
                holon_storage::write_callback_phases::WriteCallbackPhase::ToolPreflight
                    .start(phase_recorder);
            ensure!(
                scope.agent_id == agent && prepared.descriptor.scopes().contains(scope),
                "prepared evidence primary scope differs from its command group"
            );
            for reserved_scope in prepared.descriptor.scopes() {
                if reserved_scope == scope {
                    validate_input_evidence_scope_tx(tx, reserved_scope, &reserved_scope.agent_id)?;
                } else {
                    super::input_evidence_writes::validate_readonly_input_reservation_tx(
                        tx,
                        reserved_scope,
                    )?;
                }
            }
            if prepared.persists_receipt {
                if let Some(receipt) = lookup_input_mutation_receipt_tx(tx, &prepared.descriptor)? {
                    return Ok(InputMutationExecution::Replayed { receipt });
                }
            }
            let fallback_ledger;
            let ledger = if let Some((_, ledger)) = task_budget {
                ledger
            } else {
                fallback_ledger =
                    crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger::new(
                        Default::default(),
                    )?;
                &fallback_ledger
            };
            let begins_external_command = prepared.is_external_command_registration();
            let mut native_input =
                super::input_evidence_snapshot::native_birth::NativeInputWriteProof::prepare_tx(
                    tx,
                    scope,
                    |visit| {
                        visit(family, id)?;
                        if let EvidenceCommand::ToolResult {
                            barrier: Some(barrier),
                            ..
                        } = prepared.command.as_ref()
                        {
                            visit(Family::Turn, &barrier.record.turn_id)?;
                        }
                        Ok(())
                    },
                )?;
            if let Some(native) = &mut native_input {
                native.bind_query_source(input_query_source, ledger)?;
            }
            let original_current = if !begins_external_command && native_input.is_some() {
                let mut current = super::current_read_writes::OriginalCurrentWrites::prepare(
                    tx,
                    scope,
                    ledger,
                    |visit| {
                        if let EvidenceCommand::BriefCreated { event, .. } =
                            prepared.command.as_ref()
                        {
                            visit(super::current_read_writes::CurrentFamily::Event, &event.id)?;
                        }
                        if let EvidenceCommand::ToolResult { event, barrier, .. } =
                            prepared.command.as_ref()
                        {
                            visit(super::current_read_writes::CurrentFamily::Event, &event.id)?;
                            if let Some(barrier) = barrier {
                                visit(
                                    super::current_read_writes::CurrentFamily::Event,
                                    &barrier.event.id,
                                )?;
                            }
                        }
                        Ok(())
                    },
                )?;
                if let Some(current) = &mut current {
                    current.bind_query_source(current_query_source)?;
                }
                current
            } else {
                None
            };
            let completion =
                if matches!(family, Family::Brief | Family::Transcript | Family::Message) {
                    let result = match prepared.command.as_ref() {
                        EvidenceCommand::BriefCreated { record, .. } => Some(record),
                        _ => None,
                    };
                    Some(super::work_snapshot::prepare_work_completion_write_tx(
                        tx,
                        scope,
                        result,
                        work_request,
                    )?)
                } else {
                    None
                };
            validate_existing_input_evidence_tx(tx, scope, &InputEvidenceKey::new(family, id))?;
            let before = if tool_result || begins_external_command {
                None
            } else {
                Some((
                    canonical_marker_tx(tx, agent, id, family)?,
                    index_frontier_tx(tx, agent)?,
                ))
            };
            // The read-only validation prefix ends here; from the first write
            // statement on, a DEFERRED attempt holds the SQLite write lock.
            drop(tool_preflight_phase);
            if let Some(phases) = phase_recorder {
                phases.mark_write_upgrade();
            }
            let tool_business_phase =
                holon_storage::write_callback_phases::WriteCallbackPhase::ToolBusiness
                    .start(phase_recorder);
            let (record, fact, actual_seq, created_event_seq, mut audit_events) = match prepared
                .command
                .as_ref()
            {
                #[cfg(test)]
                EvidenceCommand::Message {
                    record,
                    index_changes,
                } => {
                    let (_, inserted) = append_message_tx(tx, record)?;
                    if inserted {
                        insert_runtime_index_changes_tx(tx, index_changes)?;
                    }
                    let actual = committed_message_tx(tx, agent, id)?;
                    let seq = actual.message_seq;
                    (
                        PreparedEvidenceValue::Message(actual.clone()),
                        Fact::Message(actual),
                        seq,
                        None,
                        Vec::new(),
                    )
                }
                #[cfg(test)]
                EvidenceCommand::Turn { record } => {
                    upsert_turn_record_tx(tx, record)?;
                    let actual = committed_turn_record_tx(tx, agent, id)?;
                    let fact = Fact::Turn(actual.record.clone());
                    (
                        PreparedEvidenceValue::Turn(actual),
                        fact,
                        None,
                        None,
                        Vec::new(),
                    )
                }
                EvidenceCommand::TurnBarrier {
                    record,
                    prior_digest,
                }
                | EvidenceCommand::TurnIdleBatch {
                    record,
                    prior_digest,
                } => {
                    let prior = committed_turn_record_tx(tx, agent, id)?;
                    ensure!(
                        prior.record.terminal.is_none()
                            && canonical_command_digest(&prior.record)? == *prior_digest,
                        "Turn barrier prior changed"
                    );
                    let current: bool = tx.query_row(
                            "SELECT EXISTS(SELECT 1 FROM agent_states WHERE agent_id=?1 AND turn_index=?2 AND json_extract(payload_json,'$.current_turn_id')=?3 AND json_extract(payload_json,'$.turn_index')=?2 AND json_extract(payload_json,'$.current_run_id') IS ?4)",
                            params![agent, record.turn_index, id, record.run_id],
                            |row| row.get(0),
                        )?;
                    ensure!(current, "Turn barrier is no longer current");
                    upsert_turn_record_tx(tx, record)?;
                    let actual = committed_turn_record_tx(tx, agent, id)?;
                    (
                        PreparedEvidenceValue::TurnBarrierDone,
                        Fact::Turn(actual.record),
                        None,
                        None,
                        Vec::new(),
                    )
                }
                EvidenceCommand::Transcript { record } => {
                    let (prior, inserted) = append_transcript_entry_tx(tx, record)?;
                    // ACP streams one round, then settles that same round.
                    // Other transcript appends keep their insert-once contract.
                    if !inserted
                        && record.data["driver"] == "acp"
                        && prior.data["driver"] == "acp"
                        && prior.stop_reason.is_none()
                        && prior.agent_id == record.agent_id
                        && prior.kind == record.kind
                        && prior.data["turn_id"] == record.data["turn_id"]
                    {
                        let updated = TranscriptEntry {
                            transcript_seq: prior.transcript_seq,
                            ..record.clone()
                        };
                        upsert_transcript_entry_tx(tx, &updated)?;
                    }
                    let actual = committed_transcript_tx(tx, agent, id)?;
                    let seq = actual.transcript_seq;
                    (
                        PreparedEvidenceValue::Transcript(actual.clone()),
                        Fact::Transcript(actual),
                        seq,
                        None,
                        Vec::new(),
                    )
                }
                EvidenceCommand::Tool {
                    record,
                    index_changes,
                }
                | EvidenceCommand::ToolResult {
                    record,
                    index_changes,
                    ..
                } => {
                    if record.call_binding.is_some()
                        || record.status == crate::types::ToolExecutionStatus::Pending
                    {
                        super::external_command_attempts::validate_write_tx(
                            tx,
                            scope,
                            record,
                            tool_result,
                        )?;
                    }
                    insert_tool_evidence_tx(tx, record)?;
                    insert_runtime_index_changes_tx(tx, index_changes)?;
                    let actual = committed_tool_tx(tx, agent, id)?;
                    (
                        PreparedEvidenceValue::ToolDone,
                        Fact::ToolExecution(actual),
                        None,
                        None,
                        Vec::new(),
                    )
                }
                EvidenceCommand::BriefCreated {
                    record,
                    event,
                    index_changes,
                } => {
                    let actual = append_brief_with_created_event_tx(
                        tx,
                        Some(agent),
                        record,
                        event,
                        index_changes,
                    )?;
                    let events = if actual.event_inserted {
                        vec![actual.event.clone()]
                    } else {
                        Vec::new()
                    };
                    let seq = actual.brief.created_event_seq;
                    let fact = Fact::Brief(actual.brief.clone());
                    (
                        PreparedEvidenceValue::BriefCreated(actual),
                        fact,
                        None,
                        seq,
                        events,
                    )
                }
            };
            let mut facts = vec![fact];
            if let EvidenceCommand::ToolResult { event, barrier, .. } = prepared.command.as_ref() {
                let (actual, _) = super::evidence::append_audit_event_tx(tx, Some(agent), event)?;
                audit_events.push(actual);
                if let Some(barrier) = barrier {
                    let turn_id = &barrier.record.turn_id;
                    validate_existing_input_evidence_tx(
                        tx,
                        scope,
                        &InputEvidenceKey::new(Family::Turn, turn_id),
                    )?;
                    let prior = committed_turn_record_tx(tx, agent, turn_id)?;
                    ensure!(
                        prior.record.terminal.is_none()
                            && canonical_command_digest(&prior.record)? == barrier.prior_digest,
                        "Tool result Turn barrier changed outside its original transaction"
                    );
                    let current: bool = tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM agent_states WHERE agent_id=?1 AND turn_index=?2 AND json_extract(payload_json,'$.current_turn_id')=?3 AND json_extract(payload_json,'$.current_run_id') IS ?4)",
                        params![agent, barrier.record.turn_index, turn_id, barrier.record.run_id],
                        |row| row.get(0),
                    )?;
                    ensure!(current, "Tool result Turn barrier is no longer current");
                    upsert_turn_record_tx(tx, &barrier.record)?;
                    facts.push(Fact::Turn(
                        committed_turn_record_tx(tx, agent, turn_id)?.record,
                    ));
                    let (actual, _) =
                        super::evidence::append_audit_event_tx(tx, Some(agent), &barrier.event)?;
                    audit_events.push(actual);
                }
            }
            let audit_events = super::transitions::AuditEventAck::from_events(audit_events)?;
            drop(tool_business_phase);
            let _tool_finalize_phase =
                holon_storage::write_callback_phases::WriteCallbackPhase::ToolFinalize
                    .start(phase_recorder);
            // Original acknowledgement closes qualification and actual Message
            // count before the receipt. These are never reconstructed late.
            let mut value = acknowledge_input_evidence_tx(tx, scope, record, &facts)?;
            if tool_result {
                value.record = PreparedEvidenceValue::ToolResult(
                    super::transitions::AuditEventAck::clone_batch(&audit_events)?,
                );
            }
            let mut result_work_ids = std::collections::BTreeSet::new();
            if let Some(completion) = completion {
                let mut brief_ids = std::collections::BTreeSet::new();
                if let PreparedEvidenceValue::BriefCreated(actual) = &value.record {
                    if actual.brief.kind == crate::types::BriefKind::Result
                        && !actual.brief.text.is_empty()
                    {
                        if let Some(work) = &actual.brief.work_item_id {
                            result_work_ids.insert(work.clone());
                            brief_ids.insert(actual.brief.id.clone());
                        }
                    }
                }
                value.work_delta = super::work_snapshot::finish_work_completion_write_tx(
                    tx,
                    completion,
                    &brief_ids,
                    work_request,
                )?;
            }
            let _ = task_budget;
            if let Some(current) = original_current {
                value.current_read_writes =
                    Some(current.finish_with_audit_acks(&audit_events, |visit| {
                        for event in &audit_events {
                            visit(super::current_read_writes::CurrentFamily::Event, &event.id)?;
                        }
                        Ok(())
                    })?);
            }
            if let Some(native) = native_input {
                native.finish_delta_tx(tx, &mut value.input_delta)?;
            }
            let applied = if let Some((before_marker, before_index)) = before {
                value.agent_state.is_some()
                    || before_marker != canonical_marker_tx(tx, agent, id, family)?
                    || before_index != index_frontier_tx(tx, agent)?
                    || !audit_events.is_empty()
            } else {
                // Registration inserts a fresh attempt. Settlement acknowledges its execution Event.
                begins_external_command || !audit_events.is_empty()
            };
            let result = InputMutationResult::Evidence {
                family: result_family,
                id: id.to_owned(),
                actual_seq,
                created_event_seq,
                created_at: match &value.record {
                    PreparedEvidenceValue::BriefCreated(actual) => Some(actual.brief.created_at),
                    _ => None,
                },
            };
            let receipt = if prepared.persists_receipt {
                let mut receipt_events =
                    super::transitions::AuditEventAck::clone_batch(&audit_events)?;
                let outcome = InputMutationOutcome {
                    result,
                    applied,
                    delivery_receipt: None,
                    scopes: prepared
                        .descriptor
                        .scopes()
                        .iter()
                        .map(|reserved_scope| {
                            let primary = reserved_scope == scope;
                            InputMutationScopeOutcome {
                                install_keys:
                                    super::input_recovery_install::InputMutationInstallKeys {
                                        input_roots: if primary
                                            && (tool_result || begins_external_command)
                                        {
                                            facts.iter().map(Fact::key).collect()
                                        } else {
                                            Default::default()
                                        },
                                        work_items: if primary {
                                            result_work_ids.clone()
                                        } else {
                                            Default::default()
                                        },
                                        ..Default::default()
                                    },
                                scope: reserved_scope.clone(),
                                audit_events: if primary {
                                    std::mem::take(&mut receipt_events)
                                } else {
                                    Vec::new()
                                },
                                // Matches the original standalone runtime installation.
                                notify_memory_index: primary && !begins_external_command,
                                notify_scheduler: primary && !begins_external_command,
                            }
                        })
                        .collect(),
                };
                insert_input_mutation_receipt_tx(tx, &prepared.descriptor, &outcome, Utc::now())?
            } else {
                super::input_mutation_receipts::InputMutationReceipt {
                    prepared: prepared.descriptor.clone(),
                    outcome: InputMutationOutcome {
                        result,
                        applied,
                        delivery_receipt: None,
                        scopes: Vec::new(),
                    },
                    committed_at: Utc::now(),
                }
            };
            #[cfg(test)]
            if let Some(fault) = prepared.fault {
                super::transitions::inject_fault(
                    Some(fault),
                    super::transitions::TransitionFaultPoint::BeforeCommit,
                )?;
            }
            Ok(InputMutationExecution::Committed { value, receipt })
        };
        let recorded_attempt_error = std::cell::Cell::new(false);
        let result = self.db.transaction_deferred_first_with_callback_phases(
            context,
            phase_recorder,
            |tx| {
                recorded_attempt_error.set(false);
                let result = commit(tx);
                if let Err(ref error) = result {
                    if let Some(failure) =
                        super::input_evidence_snapshot::InputPreparationFailure::from_storage_write_error(
                            error,
                            Some(operation),
                            Utc::now(),
                        )
                    {
                        recorded_attempt_error.set(true);
                        self.db.record_input_preparation_failure(scope, failure);
                    }
                }
                result
            },
        );
        match result {
            Ok(execution) => {
                self.db.clear_input_preparation_write_failure(scope);
                Ok(execution)
            }
            Err(error) => {
                if !recorded_attempt_error.get() {
                    if let Some(failure) =
                        super::input_evidence_snapshot::InputPreparationFailure::from_storage_write_error(
                            &error,
                            Some(operation),
                            Utc::now(),
                        )
                    {
                        self.db.record_input_preparation_failure(scope, failure);
                    }
                }
                Err(error)
            }
        }
    }
}

fn index_frontier_tx(tx: &Transaction<'_>, agent: &str) -> Result<i64> {
    Ok(tx.query_row(
        "SELECT COALESCE(MAX(change_seq),0) FROM runtime_index_outbox WHERE agent_id=?1",
        [agent],
        |r| r.get(0),
    )?)
}
/// Small persisted metadata only; never read a huge Tool stdout a second time.
fn canonical_marker_tx(
    tx: &Transaction<'_>,
    agent: &str,
    id: &str,
    family: Family,
) -> Result<Option<String>> {
    let sql=match family {
        Family::Message=>"SELECT content_hash FROM messages WHERE agent_id=?1 AND evidence_id=?2",
        Family::Transcript=>"SELECT content_hash FROM transcript_entries WHERE agent_id=?1 AND evidence_id=?2",
        Family::ToolExecution=>"SELECT content_hash FROM tool_executions WHERE agent_id=?1 AND evidence_id=?2",
        Family::Brief=>"SELECT content_hash FROM briefs WHERE agent_id=?1 AND evidence_id=?2",
        Family::Turn=>"SELECT CAST(summary_revision AS TEXT) || ':' || CAST(detail_revision AS TEXT) || ':' || CAST(result_settled AS TEXT) FROM conversation_turn_revisions WHERE agent_id=?1 AND turn_id=?2",
        _=>anyhow::bail!("unsupported prepared evidence marker"),
    };
    Ok(tx
        .query_row(sql, params![agent, id], |r| r.get::<_, Option<String>>(0))
        .optional()?
        .flatten())
}

/// Host callbacks accept only these frozen original transaction families. They
/// cannot hide arbitrary State/queue writes or an opaque result in a closure.
#[derive(Debug)]
pub(crate) enum PreparedExternalInputEvidence {
    BriefCreated(PreparedInputEvidence),
    Retention(PreparedInputRetention),
}
impl PreparedExternalInputEvidence {
    pub(crate) fn brief_created(prepared: PreparedInputEvidence) -> Result<Self> {
        ensure!(
            matches!(
                prepared.command.as_ref(),
                EvidenceCommand::BriefCreated { .. }
            ),
            "Host notice requires its original Brief+created-event transaction"
        );
        Ok(Self::BriefCreated(prepared))
    }
    pub(crate) fn descriptor(&self) -> &PreparedInputMutation {
        match self {
            Self::BriefCreated(p) => p.descriptor(),
            Self::Retention(p) => p.descriptor(),
        }
    }
    pub(crate) fn recovery_attempt(
        &self,
    ) -> super::input_mutation_receipts::OriginalInputMutationAttempt {
        match self {
            Self::BriefCreated(p) => p.recovery_attempt(),
            Self::Retention(p) => {
                super::input_mutation_receipts::OriginalInputMutationAttempt::new(
                    p.descriptor().clone(),
                )
            }
        }
    }
}

#[derive(Debug)]
pub(crate) struct PreparedInputRetention {
    descriptor: PreparedInputMutation,
    policy: RuntimeDbRetentionPolicy,
    now: DateTime<Utc>,
}
impl PreparedInputRetention {
    pub(crate) fn new(
        scopes: Vec<InputEvidenceScope>,
        nonce: String,
        at: DateTime<Utc>,
        policy: RuntimeDbRetentionPolicy,
        now: DateTime<Utc>,
    ) -> Result<Self> {
        let policy = policy.validate()?;
        ensure!(
            policy.enabled,
            "disabled retention has no resident mutation group"
        );
        let descriptor = PreparedInputMutation::new(
            InputMutationFamily::Retention,
            nonce,
            scopes,
            canonical_command_digest(&serde_json::json!({"policy":policy,"now":now}))?,
            at,
        )?;
        Ok(Self {
            descriptor,
            policy,
            now,
        })
    }
    pub(crate) fn descriptor(&self) -> &PreparedInputMutation {
        &self.descriptor
    }
}

#[derive(Debug)]
pub(crate) enum PreparedExternalInputValue {
    BriefCreated(InputEvidenceCommit<PreparedEvidenceValue>),
    Retention(ScopedRuntimeDbRetentionCommit),
}
impl RuntimeDb {
    #[cfg(test)]
    pub(crate) fn commit_prepared_external_input_evidence(
        &self,
        prepared: &PreparedExternalInputEvidence,
    ) -> Result<InputMutationExecution<PreparedExternalInputValue>> {
        self.commit_prepared_external_input_evidence_with_work_request(
            prepared,
            &super::work_snapshot::WorkDomainLoadRequest {
                capture: crate::runtime::resident_work::WorkCaptureRequest::current(),
                record_limit: 65_536,
                byte_limit: 64 * 1024 * 1024,
            },
        )
    }

    #[cfg(test)]
    pub(crate) fn commit_prepared_external_input_evidence_with_work_request(
        &self,
        prepared: &PreparedExternalInputEvidence,
        work_request: &super::work_snapshot::WorkDomainLoadRequest,
    ) -> Result<InputMutationExecution<PreparedExternalInputValue>> {
        self.commit_prepared_external_input_evidence_with_budgets(prepared, work_request, None)
    }

    pub(crate) fn commit_prepared_external_input_evidence_with_task_budget(
        &self,
        prepared: &PreparedExternalInputEvidence,
        work_request: &super::work_snapshot::WorkDomainLoadRequest,
        task_request: &super::task_snapshot::TaskDomainLoadRequest,
        ledger: &crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
    ) -> Result<InputMutationExecution<PreparedExternalInputValue>> {
        self.commit_prepared_external_input_evidence_with_budgets(
            prepared,
            work_request,
            Some((task_request, ledger)),
        )
    }

    fn commit_prepared_external_input_evidence_with_budgets(
        &self,
        prepared: &PreparedExternalInputEvidence,
        work_request: &super::work_snapshot::WorkDomainLoadRequest,
        task_budget: Option<(
            &super::task_snapshot::TaskDomainLoadRequest,
            &crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
        )>,
    ) -> Result<InputMutationExecution<PreparedExternalInputValue>> {
        match prepared {
            PreparedExternalInputEvidence::BriefCreated(prepared) => Ok(
                match self
                    .evidence()
                    .commit_prepared_input_evidence_with_budgets(
                        prepared,
                        work_request,
                        task_budget,
                        None,
                        None,
                    )? {
                    InputMutationExecution::Committed { value, receipt } => {
                        InputMutationExecution::Committed {
                            value: PreparedExternalInputValue::BriefCreated(value),
                            receipt,
                        }
                    }
                    InputMutationExecution::Replayed { receipt } => {
                        InputMutationExecution::Replayed { receipt }
                    }
                },
            ),
            PreparedExternalInputEvidence::Retention(prepared) => {
                let execution = self.transaction_with_context(
                    RuntimeDbWriteContext::sync("runtime_db.retention.scoped", "retained_evidence"),
                    |tx| {
                        for scope in prepared.descriptor.scopes() {
                            validate_input_evidence_scope_tx(tx, scope, &scope.agent_id)?;
                        }
                        if let Some(receipt) =
                            lookup_input_mutation_receipt_tx(tx, &prepared.descriptor)?
                        {
                            return Ok(InputMutationExecution::Replayed { receipt });
                        }
                        // Recheck actual reservation inventory only for a new command;
                        // previously pruned rows cannot invalidate exact original replay.
                        let completion = prepared
                            .descriptor
                            .scopes()
                            .iter()
                            .map(|scope| {
                                super::work_snapshot::prepare_work_completion_write_tx(
                                    tx,
                                    scope,
                                    None,
                                    work_request,
                                )
                            })
                            .collect::<Result<Vec<_>>>()?;
                        let mut value = self.commit_retention_pass_in_scopes_tx(
                            tx,
                            &prepared.policy,
                            prepared.now,
                            prepared.descriptor.scopes(),
                        )?;
                        for (scope, completion) in
                            prepared.descriptor.scopes().iter().zip(completion)
                        {
                            if let Some(delta) =
                                super::work_snapshot::finish_work_completion_write_tx(
                                    tx,
                                    completion,
                                    &Default::default(),
                                    work_request,
                                )?
                            {
                                value.work_deltas.push((scope.clone(), delta));
                            }
                        }
                        let _ = task_budget;
                        let scopes = prepared
                            .descriptor
                            .scopes()
                            .iter()
                            .map(|scope| {
                                let affected = value.input_deltas.iter().any(|(s, _)| s == scope);
                                InputMutationScopeOutcome {
                                    install_keys: Default::default(),
                                    scope: scope.clone(),
                                    audit_events: Vec::new(),
                                    notify_memory_index: affected,
                                    notify_scheduler: affected,
                                }
                            })
                            .collect();
                        let report = &value.committed.report;
                        let applied = report.audit_events.deleted_rows > 0
                            || report.transcript_entries.deleted_rows > 0
                            || report.tool_executions.deleted_rows > 0
                            || report.tool_ref_backfill_advanced;
                        let outcome = InputMutationOutcome {
                            result: InputMutationResult::Retention {
                                report: Box::new(report.clone()),
                            },
                            applied,
                            delivery_receipt: None,
                            scopes,
                        };
                        let receipt = insert_input_mutation_receipt_tx(
                            tx,
                            &prepared.descriptor,
                            &outcome,
                            Utc::now(),
                        )?;
                        Ok(InputMutationExecution::Committed {
                            value: PreparedExternalInputValue::Retention(value),
                            receipt,
                        })
                    },
                )?;
                if let InputMutationExecution::Committed {
                    value: PreparedExternalInputValue::Retention(ref scoped),
                    ..
                } = execution
                {
                    self.finish_committed_scoped_retention(scoped);
                }
                Ok(execution)
            }
        }
    }
}

#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
#[path = "prepared_input_evidence_tests.rs"]
mod tests;
