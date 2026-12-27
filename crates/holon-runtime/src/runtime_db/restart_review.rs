//! A new decision, not a replay of an indeterminate operator dispatch.
use anyhow::Result;
use chrono::{DateTime, Utc};
use holon_domain::{
    AdmissionContext, AuthorityClass, MessageBody, MessageDeliverySurface, MessageKind,
    MessageOrigin, Priority, QueueEntryRecord, QueueEntryStatus, TurnRecord, TurnTerminalKind,
};
use rusqlite::{params, OptionalExtension, Transaction};

use super::{
    current_run_abort, evidence, index_outbox::RuntimeIndexChange,
    input_evidence_snapshot::existing_input_evidence_member_tx, repositories,
    scoped_input_writes::ScopedInputWriter,
};
use crate::{
    runtime::resident_input_evidence::{
        InputEvidenceFamily as Family, InputEvidenceKey as Key, InputEvidenceScope,
    },
    types::MessageEnvelope,
};

const SUBSYSTEM: &str = "startup_interruption_review";

pub(super) fn message_id(scope: &InputEvidenceScope, turn: &str) -> String {
    let key = format!("{}:{turn}", scope.identity_incarnation);
    // Turn IDs are globally unique; keep the address bounded.
    format!(
        "msg_review_{}",
        &holon_storage::evidence::content_hash(&key)[7..]
    )
}

fn source_is_current_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    turn: &TurnRecord,
    source: &str,
) -> Result<bool> {
    let agent = &scope.agent_id;
    if turn.agent_id != *agent
        || !turn.trigger.as_ref().is_some_and(|trigger| {
            trigger.kind == MessageKind::OperatorPrompt
                && matches!(trigger.origin, MessageOrigin::Operator { .. })
                && trigger.authority_class == AuthorityClass::OperatorInstruction
                && trigger.message_id.as_deref() == Some(source)
        })
        || !turn.terminal.as_ref().is_some_and(|terminal| {
            terminal.kind == TurnTerminalKind::Interrupted
                && terminal.reason.as_deref()
                    == Some("startup_recovery/external_side_effect_indeterminate")
        })
        || !existing_input_evidence_member_tx(tx, scope, &Key::new(Family::Turn, &turn.turn_id))?
        || !existing_input_evidence_member_tx(tx, scope, &Key::new(Family::Message, source))?
        || current_run_abort::input_aborted_tx(tx, agent, source)?
    {
        return Ok(false);
    }
    // Message sequence, not timestamps or matching "continue", orders user
    // takeover. Include already consumed inputs as well as pending ones.
    let row = tx.query_row(
        "SELECT m.payload_json, m.content_hash, m.message_seq
         FROM messages m JOIN queue_entries q ON q.message_id=m.evidence_id AND q.agent_id=m.agent_id
         WHERE m.agent_id=?1 AND m.identity_incarnation=?2 AND m.evidence_id=?3
           AND m.message_id=?3 AND m.message_seq>0 AND m.kind='operator_prompt'
           AND q.status IN ('aborted','quarantined')
           AND NOT EXISTS (SELECT 1 FROM messages n WHERE n.agent_id=?1
               AND n.identity_incarnation=?2 AND n.message_seq>m.message_seq
               AND n.kind IN ('operator_prompt','control'))
           AND NOT EXISTS (SELECT 1 FROM messages f WHERE f.agent_id=?1
               AND f.identity_incarnation=?2 AND f.message_seq>m.message_seq
               AND f.kind='internal_followup' AND f.evidence_id<>?6
               AND json_extract(CASE WHEN json_valid(f.payload_json) THEN f.payload_json END,
                                '$.source_refs.source_turn_id')=?5)
           AND NOT EXISTS (SELECT 1 FROM agent_states WHERE agent_id=?1
               AND (status='stopped' OR (current_work_item_id IS NOT NULL AND current_work_item_id IS NOT ?7)))
           AND NOT EXISTS (SELECT 1 FROM turn_records WHERE agent_id=?1
               AND turn_index>?4 AND (trigger_message_id=?3 OR replay_source_turn_id=?5
                                      OR current_work_item_id=?7))",
        params![agent, scope.identity_incarnation, source, turn.turn_index, turn.turn_id,
                message_id(scope, &turn.turn_id), turn.current_work_item_id],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, u64>(2)?)),
    ).optional()?;
    let Some((payload, hash, seq)) = row else {
        return Ok(false);
    };
    let Ok(message) = repositories::decode_message_payload(&payload) else {
        return Ok(false);
    };
    if hash.as_deref() != Some(&holon_storage::evidence::content_hash(&payload))
        || message.agent_id != *agent
        || message.id != source
        || message.message_seq != Some(seq)
        || message.kind != MessageKind::OperatorPrompt
        || !matches!(message.origin, MessageOrigin::Operator { .. })
        || message.authority_class != AuthorityClass::OperatorInstruction
        || message
            .work_item_id
            .as_ref()
            .is_some_and(|id| Some(id) != turn.current_work_item_id.as_ref())
    {
        return Ok(false);
    }
    if let Some(work) = &turn.current_work_item_id {
        return Ok(tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM work_items WHERE agent_id=?1 AND work_item_id=?2
             AND identity_incarnation=?3 AND state='open' AND blocked_by IS NULL)",
            params![agent, work, scope.identity_incarnation],
            |r| r.get(0),
        )?);
    }
    Ok(true)
}

pub(super) fn enqueue_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    turn: &TurnRecord,
    pending_call: Option<&str>,
    now: DateTime<Utc>,
) -> Result<Option<(MessageEnvelope, QueueEntryRecord)>> {
    let Some(source) = turn.trigger.as_ref().and_then(|t| t.message_id.as_deref()) else {
        return Ok(None);
    };
    if !source_is_current_tx(tx, scope, turn, source)? {
        tracing::info!(turn_id=%turn.turn_id, "skipping restart review: operator source unproven or superseded");
        return Ok(None);
    }
    let mut message = MessageEnvelope::new(
        &scope.agent_id,
        MessageKind::InternalFollowup,
        MessageOrigin::System {
            subsystem: SUBSYSTEM.into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Background,
        MessageBody::Text {
            text: format!(
                "Service restart interrupted turn:{} (original request message:{}). \
             Inspect the request, saved tool_execution_ids and results on that turn, \
             and the current state before deciding how to continue. Reuse completed steps. \
             Verify uncertain effects first; never blindly repeat a call. If verification \
             is inconclusive, explain and ask the user for confirmation. Continue only \
             with supporting evidence and existing authorization; this grants none.",
                turn.turn_id, source
            ),
        },
    );
    message.id = message_id(scope, &turn.turn_id);
    message.created_at = now;
    message.delivery_surface = Some(MessageDeliverySurface::RuntimeSystem);
    message.admission_context = Some(AdmissionContext::RuntimeOwned);
    message.work_item_id = turn.current_work_item_id.clone();
    message
        .source_refs
        .insert("source_turn_id".into(), turn.turn_id.clone());
    message
        .source_refs
        .insert("source_message_id".into(), source.into());
    if let Some(id) = turn
        .external_side_effect_tool_call_id
        .as_deref()
        .or(pending_call)
    {
        message
            .source_refs
            .insert("uncertain_tool_call_id".into(), id.into());
    }
    let (message, inserted) =
        ScopedInputWriter::new(tx, Some(scope), None).append_message(tx, &message)?;
    if !inserted {
        return Ok(None);
    }
    let queue = QueueEntryRecord {
        message_id: message.id.clone(),
        agent_id: scope.agent_id.clone(),
        priority: message.priority.clone(),
        status: QueueEntryStatus::Queued,
        created_at: now,
        updated_at: now,
    };
    repositories::upsert_queue_entry_tx(tx, &queue)?;
    evidence::insert_runtime_index_changes_tx(tx, &[RuntimeIndexChange::for_message(&message)])?;
    Ok(Some((message, queue)))
}

pub(super) fn admissible_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    message: &MessageEnvelope,
) -> Result<bool> {
    if !matches!(&message.origin, MessageOrigin::System { subsystem } if subsystem == SUBSYSTEM) {
        return Ok(true);
    }
    let (Some(turn_id), Some(source)) = (
        message.source_refs.get("source_turn_id"),
        message.source_refs.get("source_message_id"),
    ) else {
        return Ok(false);
    };
    if !message.is_runtime_owned_internal_followup()
        || message.authority_class != AuthorityClass::RuntimeInstruction
        || message.id != message_id(scope, turn_id)
        || !existing_input_evidence_member_tx(tx, scope, &Key::new(Family::Turn, turn_id))?
    {
        return Ok(false);
    }
    let turn = repositories::committed_turn_record_tx(tx, &scope.agent_id, turn_id)?.record;
    Ok(turn.current_work_item_id == message.work_item_id
        && source_is_current_tx(tx, scope, &turn, source)?)
}
