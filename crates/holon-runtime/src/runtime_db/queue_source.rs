//! Point proof of the selected pending source. Queue order is not authority.
use anyhow::{ensure, Context, Result};
use chrono::{DateTime, Utc};
use holon_domain::{
    AdmissionContext, AuthorityClass, MessageBody, MessageDeliverySurface, MessageKind,
    MessageOrigin, Priority, QueueDisposition, QueueDispositionAuditEvent, QueueDispositionReason,
    QueueDispositionSeverity, QueueEntryRecord, QueueEntryStatus,
};
use rusqlite::{params, OptionalExtension, Transaction};

use super::{
    agent_message_delivery::delivery_by_message_id_tx, bootstrap_inputs::current_scope_facts_tx,
    input_evidence_snapshot::canonical_input::prune_revision_on, repositories, RuntimeDb,
    RuntimeDbWriteContext,
};
use crate::{
    runtime::resident_input_evidence::{InputEvidenceFamily, InputEvidenceKey, InputEvidenceScope},
    types::MessageEnvelope,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PendingSourceFailure {
    Missing,
    InvalidPayload,
    Pruned,
    OwnershipUnproven,
    AgentMismatch,
    IncarnationMismatch,
    RequiredTaskResultProtocol,
    RequiredTaskStatusProtocol,
    RequiredControlProtocol,
    RequiredTimerProtocol,
    RequiredCallbackProtocol,
    RequiredSystemProtocol,
    RequiredFollowupProtocol,
}

impl PendingSourceFailure {
    fn reason(self) -> QueueDispositionReason {
        use QueueDispositionReason::*;
        match self {
            Self::Missing => SourceMissing,
            Self::InvalidPayload => SourceInvalidPayload,
            Self::Pruned => SourcePruned,
            Self::OwnershipUnproven => SourceOwnershipUnproven,
            Self::AgentMismatch => SourceAgentMismatch,
            Self::IncarnationMismatch => SourceIncarnationMismatch,
            Self::RequiredTaskResultProtocol
            | Self::RequiredTaskStatusProtocol
            | Self::RequiredControlProtocol
            | Self::RequiredTimerProtocol
            | Self::RequiredCallbackProtocol
            | Self::RequiredSystemProtocol
            | Self::RequiredFollowupProtocol => RequiredProtocolUnproven,
        }
    }

    fn severity(self) -> QueueDispositionSeverity {
        match self {
            Self::AgentMismatch | Self::IncarnationMismatch => QueueDispositionSeverity::Security,
            _ => QueueDispositionSeverity::Warning,
        }
    }
}

pub(crate) enum PendingSourceRead {
    NotPending,
    Rejected(PendingSourceFailure, PendingQueueVersion),
    Verified(PreparedQueueClaimSource),
}

/// Exact metadata row observed by Prepare; contains no Message evidence.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct PendingQueueVersion {
    priority: String,
    status: String,
    updated_at: String,
    incarnation: Option<u64>,
    revision: Option<i64>,
}

/// Original source used for planning, not the derived dispatch envelope.
#[derive(Debug, PartialEq, serde::Serialize)]
pub(crate) struct PreparedQueueClaimSource {
    pub(crate) message: Box<MessageEnvelope>,
    pub(crate) selection: PendingClaimSelection,
}

/// Compact proof carried from the first selection through planning. The
/// original envelope is compared separately without copying its body here.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct PendingClaimSelection {
    version: PendingQueueVersion,
    source_revision: u64,
    links: SelectedSourceLinks,
    timer_fire_count: Option<u64>,
    exact_wait_revision: Option<u64>,
    legacy_caller_bindings: bool,
    pub(crate) plain_delivery_reason: Option<QueueDispositionReason>,
    pub(crate) prior_plain_delivery: Option<PriorPlainDelivery>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct PriorPlainDelivery {
    pub(crate) activation_id: String,
    pub(crate) reason: QueueDispositionReason,
}

pub(super) fn prior_plain_delivery_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    message: &MessageEnvelope,
) -> Result<Option<PriorPlainDelivery>> {
    let decision: Option<(String, String)> = tx
        .query_row(
            "SELECT activation_id,payload_json FROM queue_message_dispositions
             WHERE agent_id=?1 AND identity_incarnation=?2 AND message_id=?3
               AND disposition='degraded'",
            params![scope.agent_id, scope.identity_incarnation, message.id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    decision
        .map(|(activation_id, json)| -> Result<_> {
            let decision: QueueDispositionAuditEvent = serde_json::from_str(&json)?;
            ensure!(
                message.agent_id == scope.agent_id
                    && decision.agent_id == scope.agent_id
                    && decision.identity_incarnation == scope.identity_incarnation
                    && decision.message_id == message.id
                    && decision.original_kind.as_ref() == Some(&message.kind)
                    && decision.disposition == QueueDisposition::Degraded
                    && matches!(
                        decision.reason_code,
                        QueueDispositionReason::LinkedTargetMissing
                            | QueueDispositionReason::LinkedHistoryPruned
                    )
                    && independent_plain_admission(message),
                "invalid durable plain queue delivery decision"
            );
            Ok(PriorPlainDelivery {
                activation_id,
                reason: decision.reason_code,
            })
        })
        .transpose()
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
struct SelectedSourceLinks {
    task: Option<LinkedTarget>,
    work: Option<LinkedTarget>,
    turn: Option<LinkedTarget>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
enum LinkedTarget {
    Present(u64),
    Missing,
    Pruned(u64),
    OwnershipUnproven,
}

impl SelectedSourceLinks {
    fn ownership_unproven(&self) -> bool {
        [&self.task, &self.work, &self.turn]
            .into_iter()
            .any(|link| matches!(link, Some(LinkedTarget::OwnershipUnproven)))
    }

    fn optional_link_loss(&self) -> Option<QueueDispositionReason> {
        // A fresh envelope can already carry its future Turn ID. A bare
        // absence does not prove there was ever a Turn to continue.
        if [&self.task, &self.work, &self.turn]
            .iter()
            .any(|link| matches!(link, Some(LinkedTarget::Pruned(_))))
        {
            return Some(QueueDispositionReason::LinkedHistoryPruned);
        }
        [&self.task, &self.work]
            .iter()
            .any(|link| matches!(link, Some(LinkedTarget::Missing)))
            .then_some(QueueDispositionReason::LinkedTargetMissing)
    }

    fn read_tx(
        tx: &Transaction<'_>,
        scope: &InputEvidenceScope,
        message: &MessageEnvelope,
    ) -> Result<Self> {
        let task_id = message.task_id.as_deref().or(match &message.origin {
            holon_domain::MessageOrigin::Task { task_id } => Some(task_id.as_str()),
            _ => None,
        });
        Ok(Self {
            task: task_id
                .map(|id| {
                    linked_target_tx(
                        tx, scope, id,
                        "SELECT task_publication_revision FROM tasks
                         WHERE task_id=?1 AND owner_agent_id=?2 AND identity_incarnation=?3",
                        "SELECT prune_revision FROM task_prune_tombstones
                         WHERE record_id=?1 AND agent_id=?2 AND identity_incarnation=?3 AND family='task'",
                        "SELECT EXISTS(SELECT 1 FROM tasks WHERE task_id=?1)",
                    )
                })
                .transpose()?,
            work: message.work_item_id.as_deref()
                .map(|id| {
                    linked_target_tx(
                        tx, scope, id,
                        "SELECT work_publication_revision FROM work_items
                         WHERE work_item_id=?1 AND agent_id=?2 AND identity_incarnation=?3",
                        "SELECT prune_revision FROM work_prune_tombstones
                         WHERE record_id=?1 AND agent_id=?2 AND identity_incarnation=?3 AND family='work'",
                        "SELECT EXISTS(SELECT 1 FROM work_items WHERE work_item_id=?1)",
                    )
                })
                .transpose()?,
            turn: message.turn_id.as_deref()
                .map(|id| {
                    linked_target_tx(
                        tx, scope, id,
                        "SELECT input_evidence_revision FROM turn_records
                         WHERE turn_id=?1 AND agent_id=?2 AND identity_incarnation=?3",
                        "SELECT prune_revision FROM input_evidence_prune_tombstones
                         WHERE record_id=?1 AND agent_id=?2 AND identity_incarnation=?3 AND family='turn'",
                        "SELECT EXISTS(SELECT 1 FROM turn_records WHERE turn_id=?1)",
                    )
                })
                .transpose()?,
        })
    }
}

fn independent_plain_admission(message: &MessageEnvelope) -> bool {
    // Transport admission and model content authority are separate. Never
    // derive either from metadata carried by the message or from its text.
    if matches!(
        (&message.kind, &message.origin),
        (MessageKind::OperatorPrompt, MessageOrigin::Operator { .. })
    ) {
        // An explicit operator WorkItem target is part of the activation
        // contract, not an optional link that plain delivery can discard.
        use holon_scheduler::activation::{
            canonical_activation_candidate, CanonicalActivationCandidate,
        };
        return matches!(
            canonical_activation_candidate(message, None),
            Ok(Some(CanonicalActivationCandidate::ExactWaitResume {
                expected_work_item_id: None,
                correlated_wait: None,
            }))
        );
    }
    if message.priority == Priority::Interject || !message.message_seq.is_some_and(|seq| seq > 0) {
        return false;
    }
    let has_body = match &message.body {
        MessageBody::Text { text } | MessageBody::Brief { text, .. } => !text.trim().is_empty(),
        MessageBody::Json { value } => !value.is_null(),
    };
    match (
        &message.kind,
        &message.origin,
        message.delivery_surface,
        message.admission_context,
        message.authority_class,
    ) {
        (
            MessageKind::ChannelEvent,
            MessageOrigin::Channel { .. },
            Some(MessageDeliverySurface::HttpPublicEnqueue),
            Some(AdmissionContext::PublicUnauthenticated),
            AuthorityClass::ExternalEvidence,
        ) => true,
        (
            MessageKind::WebhookEvent,
            MessageOrigin::Webhook { .. },
            Some(MessageDeliverySurface::HttpPublicEnqueue | MessageDeliverySurface::HttpWebhook),
            Some(AdmissionContext::PublicUnauthenticated),
            AuthorityClass::IntegrationSignal,
        ) => has_body,
        // A callback capability proves the targeted protocol, not a second,
        // independent ordinary delivery.
        _ => false,
    }
}

fn pending_timer_fire_count_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    message: &MessageEnvelope,
) -> Result<Option<u64>> {
    let MessageOrigin::Timer { timer_id } = &message.origin else {
        return Ok(None);
    };
    let count: Option<u64> = tx
        .query_row(
            "SELECT w.fire_count FROM timer_wakes w
             JOIN timers t ON t.timer_id=w.timer_id
             WHERE w.timer_id=?1 AND w.message_id=?2 AND t.agent_id=?3
               AND t.identity_incarnation=?4 AND w.status='pending'",
            params![
                timer_id,
                message.id,
                scope.agent_id,
                scope.identity_incarnation
            ],
            |row| row.get(0),
        )
        .optional()?;
    // A legacy envelope can omit the count, but never the exact durable Wake.
    Ok(count.filter(|count| {
        message
            .metadata
            .as_ref()
            .and_then(|metadata| metadata.get("timer_fire_count"))
            .is_none_or(|expected| expected.as_u64() == Some(*count))
    }))
}

fn exact_wait_revision_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    message: &MessageEnvelope,
    wait_id: &str,
) -> Result<Option<u64>> {
    // A settled wait can still establish the address of an old signal.
    // Activation separately checks whether the signal may trigger it now.
    Ok(tx
        .query_row(
            "SELECT c.work_publication_revision FROM wait_conditions c
             WHERE c.wait_condition_id=?1 AND c.agent_id=?2 AND c.identity_incarnation=?3
               AND c.work_item_id IS ?4 AND c.work_publication_revision>0
               AND NOT EXISTS (SELECT 1 FROM work_prune_tombstones p
                   WHERE p.family='wait' AND p.record_id=c.wait_condition_id)",
            params![
                wait_id,
                scope.agent_id,
                scope.identity_incarnation,
                message.work_item_id
            ],
            |row| row.get(0),
        )
        .optional()?)
}

fn linked_target_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    id: &str,
    current: &str,
    tombstone: &str,
    unqualified_row_exists: &str,
) -> Result<LinkedTarget> {
    let args = params![id, scope.agent_id, scope.identity_incarnation];
    if let Some(revision) = tx.query_row(tombstone, args, |row| row.get(0)).optional()? {
        return Ok(LinkedTarget::Pruned(revision));
    }
    if let Some(revision) = tx.query_row(current, args, |row| row.get(0)).optional()? {
        return Ok(LinkedTarget::Present(revision));
    }
    // A row outside the qualified scope cannot prove a link. Do not fetch
    // its body or disclose the owner, and do not call it physically missing.
    let exists: bool = tx.query_row(unqualified_row_exists, [id], |row| row.get(0))?;
    Ok(if exists {
        LinkedTarget::OwnershipUnproven
    } else {
        LinkedTarget::Missing
    })
}

impl PreparedQueueClaimSource {
    pub(crate) fn record_plain_delivery_tx(
        &self,
        tx: &Transaction<'_>,
        scope: &InputEvidenceScope,
        queue: &QueueEntryRecord,
        commands: &[crate::domain::execution_protocol::ExecutionProtocolCommand],
    ) -> Result<()> {
        use crate::domain::execution_protocol::{
            ExecutionProtocolCommand, ExecutionSourceIdentity,
        };

        let reason = self
            .selection
            .plain_delivery_reason
            .context("plain queue Claim requires a new disposition")?;
        let mut admits = commands.iter().filter_map(|command| match command {
            ExecutionProtocolCommand::Admit(admission) => Some(&admission.attempt),
            _ => None,
        });
        let attempt = admits
            .next()
            .context("plain queue Claim requires an admission")?;
        ensure!(
            admits.next().is_none()
                && attempt.agent_id == scope.agent_id
                && attempt.has_agent_lifecycle_binding()
                && attempt.source_message_id.as_deref() == Some(self.message.id.as_str())
                && matches!(&attempt.source.identity, ExecutionSourceIdentity::QueueMessage { message_id }
                    if message_id == &self.message.id)
                && attempt.turn_id.is_none()
                && attempt.recovery_of_attempt_id.is_none(),
            "plain queue delivery cannot inherit an execution obligation",
        );
        super::queue_dispositions::append_queue_disposition_tx(
            tx,
            &QueueDispositionAuditEvent {
                agent_id: scope.agent_id.clone(),
                identity_incarnation: scope.identity_incarnation,
                message_id: self.message.id.clone(),
                original_kind: Some(self.message.kind.clone()),
                disposition: QueueDisposition::Degraded,
                reason_code: reason,
                severity: QueueDispositionSeverity::Warning,
            },
            queue.updated_at,
            Some(&attempt.attempt_id),
        )?;
        Ok(())
    }

    pub(crate) fn validate_tx(
        &self,
        tx: &Transaction<'_>,
        scope: &InputEvidenceScope,
        queue: &QueueEntryRecord,
    ) -> Result<()> {
        ensure!(
            self.message.id == queue.message_id
                && self.message.agent_id == scope.agent_id
                && queue.agent_id == scope.agent_id,
            "prepared claim source differs from its queue scope"
        );
        if let PendingSourceRead::Verified(actual) =
            selected_pending_source_tx(tx, scope, &queue.message_id)?
        {
            if &actual == self {
                return Ok(());
            }
        }
        Err(
            holon_storage::RuntimeStateTransitionConflict::concurrent_mutation(
                "scheduler_claim_source",
                &queue.message_id,
            )
            .into(),
        )
    }
}

impl RuntimeDb {
    pub(crate) fn selected_pending_source(
        &self,
        scope: &InputEvidenceScope,
        message_id: &str,
    ) -> Result<PendingSourceRead> {
        self.read_for_preparation(|tx| selected_pending_source_tx(tx, scope, message_id))
    }

    pub(crate) fn qualify_selected_pending_source(
        &self,
        scope: &InputEvidenceScope,
        budget: &crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
        message_id: &str,
        now: DateTime<Utc>,
    ) -> Result<PendingSourceRead> {
        let initial = self.selected_pending_source(scope, message_id)?;
        let PendingSourceRead::Rejected(PendingSourceFailure::RequiredTimerProtocol, version) =
            &initial
        else {
            return Ok(initial);
        };
        // The writer repeats canonical source qualification before repairing a
        // legacy tick. Modern fires always require their atomically written Wake.
        let write = |tx: &Transaction<'_>| {
            let PendingSourceRead::Verified(source) =
                read_selected_source_tx(tx, scope, message_id, true)?
            else {
                return Ok(());
            };
            if source.selection.version != *version
                || version.incarnation != Some(scope.identity_incarnation)
                || source.selection.timer_fire_count.is_some()
            {
                return Ok(());
            }
            let message = *source.message;
            let MessageOrigin::Timer { timer_id } = &message.origin else {
                return Ok(());
            };
            let eligible: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM timers t
                 WHERE t.timer_id=?1 AND t.agent_id=?2 AND t.identity_incarnation=?3
                   AND t.status IN ('active','paused','completed')
                   AND NOT EXISTS (SELECT 1 FROM timer_wakes w WHERE w.timer_id=t.timer_id
                       AND (w.message_id=?4 OR w.status='pending' OR
                            (w.status='incorporated' AND w.fire_count=MAX(t.fire_count,1)))))",
                params![
                    timer_id,
                    scope.agent_id,
                    scope.identity_incarnation,
                    message_id
                ],
                |row| row.get(0),
            )?;
            if !eligible {
                return Ok(());
            }
            let payload: String = tx.query_row(
                "SELECT payload_json FROM queue_entries WHERE agent_id=?1 AND message_id=?2",
                params![scope.agent_id, message_id],
                |row| row.get(0),
            )?;
            let input = repositories::TimerWakeNormalizationInput {
                live_messages: vec![(repositories::decode_queue_entry_payload(&payload)?, message)],
                pending_wakes: Vec::new(),
            };
            let proof = super::scheduling_snapshot::prepare_selected_wake_normalization_tx(
                tx, scope, budget,
            )?
            .observe_inputs_tx(tx, &input)?;
            let writes = repositories::normalize_timer_wakes_at_with_writes_tx(tx, input, now)?;
            ensure!(
                writes.result.created_wakes == 1,
                "selected legacy Tick did not create its Wake"
            );
            proof.finish_tx(tx, &writes.wake_pairs)?;
            Ok(())
        };
        // A competing SQLite writer must not stall selection indefinitely.
        self.transaction_deferred_once_with_context(
            RuntimeDbWriteContext::sync("qualify_selected_pending_source", "queue_source"),
            write,
        )?;
        self.selected_pending_source(scope, message_id)
    }

    /// An indeterminate writer result is not permission to replay. Accept
    /// only the exact current-scope terminal disposition as a positive receipt.
    pub(crate) fn rejected_pending_source_quarantine_committed(
        &self,
        scope: &InputEvidenceScope,
        message_id: &str,
        reason: PendingSourceFailure,
    ) -> Result<bool> {
        self.read_for_preparation(|tx| {
            current_scope_facts_tx(tx, scope)?;
            Ok(tx.query_row(
                "SELECT EXISTS(
                     SELECT 1 FROM queue_message_dispositions d
                     JOIN queue_entries q ON q.agent_id=d.agent_id AND q.message_id=d.message_id
                         AND q.identity_incarnation=d.identity_incarnation
                     WHERE d.agent_id=?1 AND d.identity_incarnation=?2 AND d.message_id=?3
                         AND d.disposition='dead_lettered' AND q.status='quarantined'
                         AND json_extract(d.payload_json,'$.reason_code')=?4
                 )",
                params![
                    scope.agent_id,
                    scope.identity_incarnation,
                    message_id,
                    serde_json::to_value(reason.reason())?
                        .as_str()
                        .context("queue disposition reason is not a string")?,
                ],
                |row| row.get(0),
            )?)
        })
    }

    /// Recheck the local rejection before atomically storing both the terminal
    /// queue marker and its audit. A stale proposal makes no changes. Retrying
    /// after a confirmed commit observes the terminal row, not a second event.
    pub(crate) fn quarantine_rejected_pending_source(
        &self,
        scope: &InputEvidenceScope,
        message_id: &str,
        expected: &PendingQueueVersion,
        reason: PendingSourceFailure,
        now: DateTime<Utc>,
    ) -> Result<bool> {
        let write = |tx: &Transaction<'_>| {
            let PendingSourceRead::Rejected(actual, version) =
                selected_pending_source_tx(tx, scope, message_id)?
            else {
                return Ok(false);
            };
            if actual != reason || &version != expected {
                return Ok(false);
            }
            ensure!(
                version.incarnation == Some(scope.identity_incarnation),
                "selected queue entry does not prove current queue ownership"
            );
            let payload: String = tx.query_row(
                "SELECT payload_json FROM queue_entries WHERE agent_id=?1 AND message_id=?2",
                params![scope.agent_id, message_id],
                |row| row.get(0),
            )?;
            let mut queue: QueueEntryRecord = serde_json::from_str(&payload)?;
            ensure!(
                queue.agent_id == scope.agent_id
                    && queue.message_id == message_id
                    && serde_json::to_value(&queue.status)?.as_str()
                        == Some(version.status.as_str()),
                "selected queue entry metadata disagrees with its record"
            );
            let disposed_at = now.max(queue.updated_at);
            queue.status = QueueEntryStatus::Quarantined;
            queue.updated_at = disposed_at;
            let changed = tx.execute(
                "UPDATE queue_entries
                 SET status='quarantined', updated_at=?8, payload_json=?9
                 WHERE agent_id=?1 AND message_id=?2 AND identity_incarnation=?3
                   AND current_read_revision IS ?4 AND status=?5 AND updated_at=?6 AND priority=?7",
                params![
                    scope.agent_id,
                    message_id,
                    scope.identity_incarnation,
                    version.revision,
                    version.status,
                    version.updated_at,
                    version.priority,
                    holon_storage::codec::timestamp(disposed_at),
                    serde_json::to_string(&queue)?,
                ],
            )?;
            if changed == 0 {
                return Ok(false);
            }
            let disposition = QueueDispositionAuditEvent {
                agent_id: scope.agent_id.clone(),
                identity_incarnation: scope.identity_incarnation,
                message_id: message_id.to_owned(),
                original_kind: match actual {
                    PendingSourceFailure::RequiredTaskResultProtocol => {
                        Some(MessageKind::TaskResult)
                    }
                    PendingSourceFailure::RequiredTaskStatusProtocol => {
                        Some(MessageKind::TaskStatus)
                    }
                    PendingSourceFailure::RequiredControlProtocol => Some(MessageKind::Control),
                    PendingSourceFailure::RequiredTimerProtocol => Some(MessageKind::TimerTick),
                    PendingSourceFailure::RequiredCallbackProtocol => {
                        Some(MessageKind::CallbackEvent)
                    }
                    PendingSourceFailure::RequiredSystemProtocol => Some(MessageKind::SystemTick),
                    PendingSourceFailure::RequiredFollowupProtocol => {
                        Some(MessageKind::InternalFollowup)
                    }
                    _ => None,
                },
                disposition: QueueDisposition::DeadLettered,
                reason_code: actual.reason(),
                severity: actual.severity(),
            };
            super::queue_dispositions::append_queue_disposition_tx(
                tx,
                &disposition,
                disposed_at,
                None,
            )?;
            Ok(true)
        };
        let context =
            RuntimeDbWriteContext::sync("quarantine_rejected_pending_source", "queue_source");
        #[cfg(all(test, any(holon_lib_test_shard = "a", holon_lib_test_shard = "core-a")))]
        if let Some(fault) = super::rejected_source_fault_fixture::take(self.path(), message_id) {
            return super::rejected_source_fault_fixture::run(
                self, context, write, fault, message_id,
            );
        }
        // Surface a failed read-to-write upgrade rather than retrying under
        // the writer lock. The caller owns retry and commit reconciliation.
        self.transaction_deferred_once_with_context(context, write)
    }
}

/// Prove membership, ownership, and source integrity in one cut. Observe
/// linked evidence only after the envelope is qualified. Storage failures
/// remain errors.
pub(crate) fn selected_pending_source_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    message_id: &str,
) -> Result<PendingSourceRead> {
    read_selected_source_tx(tx, scope, message_id, false)
}

fn read_selected_source_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    message_id: &str,
    allow_legacy_timer_repair: bool,
) -> Result<PendingSourceRead> {
    use PendingSourceFailure as Failure;
    use PendingSourceRead::{NotPending, Rejected, Verified};

    current_scope_facts_tx(tx, scope)?;
    let version = tx
        .query_row(
            "SELECT priority,status,updated_at,identity_incarnation,current_read_revision
             FROM queue_entries
             WHERE agent_id=?1 AND message_id=?2 AND status IN ('queued','interrupted')",
            params![scope.agent_id, message_id],
            |row| {
                Ok(PendingQueueVersion {
                    priority: row.get(0)?,
                    status: row.get(1)?,
                    updated_at: row.get(2)?,
                    incarnation: row.get(3)?,
                    revision: row.get(4)?,
                })
            },
        )
        .optional()?;
    let Some(version) = version else {
        return Ok(NotPending);
    };
    // Do not read the payload when ownership does not match.
    let owner: Option<(String, Option<u64>, Option<u64>)> = tx
        .query_row(
            "SELECT agent_id, identity_incarnation, input_evidence_revision
             FROM messages WHERE evidence_id=?1",
            [message_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    if let Some((agent_id, incarnation, _)) = &owner {
        if *agent_id != scope.agent_id {
            return Ok(Rejected(Failure::AgentMismatch, version));
        }
        if incarnation.is_some_and(|value| value != scope.identity_incarnation) {
            return Ok(Rejected(Failure::IncarnationMismatch, version));
        }
    }
    let key = InputEvidenceKey::new(InputEvidenceFamily::Message, message_id);
    if prune_revision_on(tx, scope, &key)?.is_some() {
        return Ok(Rejected(Failure::Pruned, version));
    }
    let Some((_, incarnation, revision)) = owner else {
        return Ok(Rejected(Failure::Missing, version));
    };
    let Some(source_revision) = revision.filter(|rev| *rev > 0) else {
        return Ok(Rejected(Failure::OwnershipUnproven, version));
    };
    if incarnation.is_none() {
        return Ok(Rejected(Failure::OwnershipUnproven, version));
    }
    let (id, seq, kind, hash, payload): (
        Option<String>,
        Option<i64>,
        String,
        Option<String>,
        String,
    ) = tx.query_row(
        "SELECT message_id, message_seq, kind, content_hash, payload_json
             FROM messages WHERE evidence_id=?1 AND agent_id=?2 AND identity_incarnation=?3",
        params![message_id, scope.agent_id, scope.identity_incarnation],
        |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        },
    )?;
    let Ok(message) = repositories::decode_message_payload(&payload) else {
        return Ok(Rejected(Failure::InvalidPayload, version));
    };
    if message.agent_id != scope.agent_id {
        return Ok(Rejected(Failure::AgentMismatch, version));
    }
    let priority = match version.priority.as_str() {
        "interrupt" => "interject",
        priority => priority,
    };
    if id.as_deref() != Some(message_id)
        || message.id != message_id
        || message.message_seq.map(i64::try_from).transpose().ok() != Some(seq)
        || serde_json::to_value(&message.kind)?.as_str() != Some(kind.as_str())
        || serde_json::to_value(&message.priority)?.as_str() != Some(priority)
        || hash.as_deref() != Some(&holon_storage::evidence::content_hash(&payload))
    {
        return Ok(Rejected(Failure::InvalidPayload, version));
    }
    let links = SelectedSourceLinks::read_tx(tx, scope, &message)?;
    let mut timer_fire_count = None;
    let mut exact_wait_revision = None;
    let mut legacy_caller_bindings = false;
    // Interrupted input can already own an independent execution recovery
    // obligation. These checks are only for unclaimed queue delivery.
    if version.status == "queued" {
        let failure = match message.kind {
            MessageKind::OperatorPrompt if links.ownership_unproven() => {
                Some(Failure::OwnershipUnproven)
            }
            MessageKind::TaskResult
                if !matches!(
                    &message.origin,
                    MessageOrigin::Task { task_id }
                        if message.task_id.as_deref() == Some(task_id.as_str())
                ) || !matches!(links.task, Some(LinkedTarget::Present(1..))) =>
            {
                Some(Failure::RequiredTaskResultProtocol)
            }
            MessageKind::TaskStatus
                if !crate::runtime::queued_task_status_protocol_is_valid(&message) =>
            {
                Some(Failure::RequiredTaskStatusProtocol)
            }
            MessageKind::Control
                if crate::runtime::queued_control_action(&message.body).is_none() =>
            {
                Some(Failure::RequiredControlProtocol)
            }
            MessageKind::TimerTick
                if message.delivery_surface == Some(MessageDeliverySurface::TimerScheduler)
                    && message.admission_context == Some(AdmissionContext::RuntimeOwned) =>
            {
                timer_fire_count = pending_timer_fire_count_tx(tx, scope, &message)?;
                let is_selected_legacy_repair = allow_legacy_timer_repair
                    && message.authority_class == AuthorityClass::RuntimeInstruction
                    && matches!(message.origin, MessageOrigin::Timer { .. })
                    && message
                        .metadata
                        .as_ref()
                        .is_none_or(|metadata| metadata.get("timer_fire_count").is_none());
                (timer_fire_count.is_none() && !is_selected_legacy_repair)
                    .then_some(Failure::RequiredTimerProtocol)
            }
            MessageKind::SystemTick
                if matches!(&message.origin, MessageOrigin::System { subsystem }
                    if subsystem == "work_queue") =>
            {
                use holon_scheduler::activation::{
                    canonical_activation_candidate, CanonicalActivationCandidate,
                };
                // A present Work with a newer revision is a stale signal, not
                // damaged evidence. The activation policy checks freshness.
                (!matches!(links.work, Some(LinkedTarget::Present(1..)))
                    || !matches!(
                        canonical_activation_candidate(&message, None)?,
                        Some(CanonicalActivationCandidate::WorkItemAutonomousContinuation { .. })
                    ))
                .then_some(Failure::RequiredSystemProtocol)
            }
            MessageKind::CallbackEvent | MessageKind::SystemTick
                if !holon_scheduler::activation::is_retired_work_item_recheck(&message) =>
            {
                if let Some(wait_id) =
                    holon_domain::wake_matching::scheduler_wait_correlation(&message)
                {
                    exact_wait_revision = exact_wait_revision_tx(tx, scope, &message, wait_id)?;
                    exact_wait_revision.is_none().then_some(
                        if message.kind == MessageKind::CallbackEvent {
                            Failure::RequiredCallbackProtocol
                        } else {
                            Failure::RequiredSystemProtocol
                        },
                    )
                } else {
                    None
                }
            }
            MessageKind::InternalFollowup
                if message.work_item_id.is_some()
                    && !holon_domain::message_has_provider_recovery_provenance(&message)
                    && !matches!(links.work, Some(LinkedTarget::Present(1..))) =>
            {
                // A proven legacy sender hint is not a target Work binding.
                // The existing delivery path strips it before selecting a Turn.
                legacy_caller_bindings =
                    delivery_by_message_id_tx(tx, &message.id)?.is_some_and(|delivery| {
                        delivery.state == holon_domain::AgentMessageDeliveryState::Queued
                            && crate::runtime::legacy_cross_agent_caller_bindings_match(
                                &message, &delivery,
                            )
                    });
                (!legacy_caller_bindings).then_some(Failure::RequiredFollowupProtocol)
            }
            _ => None,
        };
        if let Some(failure) = failure {
            return Ok(Rejected(failure, version));
        }
    }
    let plain_delivery_reason =
        if version.status == "queued" && independent_plain_admission(&message) {
            links.optional_link_loss()
        } else {
            None
        };
    let prior_plain_delivery = if version.status == "interrupted" {
        prior_plain_delivery_tx(tx, scope, &message)?
    } else {
        None
    };
    Ok(Verified(PreparedQueueClaimSource {
        message: Box::new(message),
        selection: PendingClaimSelection {
            version,
            source_revision,
            links,
            timer_fire_count,
            exact_wait_revision,
            legacy_caller_bindings,
            plain_delivery_reason,
            prior_plain_delivery,
        },
    }))
}

#[cfg(all(test, any(holon_lib_test_shard = "b", holon_lib_test_shard = "core-b")))]
mod tests {
    use super::*;

    #[test]
    fn optional_link_loss_distinguishes_allocated_turn_from_pruned_history() {
        let mut links = SelectedSourceLinks {
            task: None,
            work: None,
            turn: Some(LinkedTarget::Missing),
        };
        assert_eq!(links.optional_link_loss(), None);
        links.work = Some(LinkedTarget::Missing);
        assert_eq!(
            links.optional_link_loss(),
            Some(QueueDispositionReason::LinkedTargetMissing)
        );
        links.turn = Some(LinkedTarget::Pruned(7));
        assert_eq!(
            links.optional_link_loss(),
            Some(QueueDispositionReason::LinkedHistoryPruned)
        );
    }

    #[test]
    fn ordinary_admission_requires_a_transport_contract_not_a_claim_in_the_body() {
        let mut message = MessageEnvelope::new(
            "agent",
            MessageKind::WebhookEvent,
            MessageOrigin::Webhook {
                source: "fixture".into(),
                event_type: None,
            },
            AuthorityClass::IntegrationSignal,
            Priority::Normal,
            MessageBody::Text {
                text: "fixture".into(),
            },
        )
        .with_admission(
            MessageDeliverySurface::HttpWebhook,
            AdmissionContext::PublicUnauthenticated,
        );
        message.message_seq = Some(1);
        assert!(independent_plain_admission(&message));
        let mut mismatch = message.clone();
        mismatch.authority_class = AuthorityClass::OperatorInstruction;
        assert!(!independent_plain_admission(&mismatch));
        let mut empty = message.clone();
        empty.body = MessageBody::Json {
            value: serde_json::Value::Null,
        };
        assert!(!independent_plain_admission(&empty));
        let mut interjection = message.clone();
        interjection.priority = Priority::Interject;
        assert!(!independent_plain_admission(&interjection));

        message.kind = MessageKind::CallbackEvent;
        message.origin = MessageOrigin::Callback {
            descriptor_id: "fixture".into(),
            source: None,
        };
        message.delivery_surface = Some(MessageDeliverySurface::HttpCallbackWake);
        message.admission_context = Some(AdmissionContext::ExternalTriggerCapability);
        assert!(!independent_plain_admission(&message));

        message.kind = MessageKind::OperatorPrompt;
        message.origin = MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        };
        message.delivery_surface = Some(MessageDeliverySurface::HttpControlPrompt);
        message.admission_context = Some(AdmissionContext::ControlAuthenticated);
        message.authority_class = AuthorityClass::ExternalEvidence;
        assert!(independent_plain_admission(&message));
        message.admission_context = Some(AdmissionContext::PublicUnauthenticated);
        assert!(!independent_plain_admission(&message));
    }
}
