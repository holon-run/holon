//! Unified structured judgment for whether a new-subagent invocation's initial
//! input was durably committed. Shared by failure receipts and `TaskStatus`.

use std::collections::BTreeSet;

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};

use super::{
    repositories::{decode_agent_identity_payload, decode_message_payload},
    RuntimeDb,
};
use crate::types::{
    AgentIdentityRecord, AgentRegistryStatus, InitialInputCommitState,
    InitialInputDeliveryJudgment, InitialInputIdentityState, InitialInputRecoveryAction,
    MessageEnvelope, MessageKind, MessageOrigin, TaskKind, TaskRecord, TaskRecoverySpec,
    TaskStatus, TaskTargetKind,
};

const NEXT_STEP_REDISPATCH: &str =
    "initial input was confirmed not committed and the original spawn path has terminated; it is safe to redispatch a new task (cleanup of any retained child identity requires separate DeleteAgent authorization)";
const NEXT_STEP_INSPECT_ORIGINAL: &str =
    "initial input was durably committed to the original child identity; inspect the original child execution and result instead of redispatching (commit does not imply execution success)";
const NEXT_STEP_HOLD_AND_RECHECK: &str =
    "pause redispatch and do not clean up based on this judgment; recheck TaskStatus for this original task once storage is readable, or escalate to an authorized operator if it remains unknown";

#[derive(Debug, Clone, Default)]
pub(crate) struct InitialInputJudgmentContext {
    pub known_child: Option<(String, u64)>,
    pub spawn_terminated_before_identity: bool,
    pub spawn_path_terminated: bool,
    pub evaluating_spawn_failure: bool,
}

impl InitialInputJudgmentContext {
    pub(crate) fn for_task_status(task: &TaskRecord) -> Self {
        Self {
            known_child: None,
            spawn_terminated_before_identity: false,
            spawn_path_terminated: matches!(
                task.status,
                TaskStatus::Failed | TaskStatus::Cancelled | TaskStatus::Interrupted
            ),
            evaluating_spawn_failure: false,
        }
    }
}

pub(crate) fn is_new_subagent_invocation_task(task: &TaskRecord) -> bool {
    if task.kind.is_child_agent() {
        return true;
    }
    if task.kind != TaskKind::ActorInvocation {
        return false;
    }
    if task
        .detail
        .as_ref()
        .and_then(|detail| detail.get("created_new_subagent"))
        .and_then(serde_json::Value::as_bool)
        == Some(true)
    {
        return true;
    }
    matches!(
        task.recovery.as_ref(),
        Some(TaskRecoverySpec::AgentInvocation {
            created_new_subagent: true,
            ..
        })
    )
}

pub(crate) fn evaluate_initial_input_delivery(
    db: &RuntimeDb,
    task: &TaskRecord,
    ctx: &InitialInputJudgmentContext,
) -> InitialInputDeliveryJudgment {
    match db.with_read(|conn| {
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Deferred)?;
        evaluate_initial_input_delivery_conn(&tx, task, ctx)
    }) {
        Ok(judgment) => judgment,
        Err(_) => transient_unreadable_judgment(task, ctx),
    }
}

pub(crate) fn evaluate_initial_input_delivery_conn(
    conn: &Connection,
    task: &TaskRecord,
    ctx: &InitialInputJudgmentContext,
) -> Result<InitialInputDeliveryJudgment> {
    let prior = prior_judgment_from_task(task);
    let detail_source_message_id = non_empty_detail_string(task, "source_message_id");
    let detail_source_turn_id = non_empty_detail_string(task, "source_turn_id");
    let detail_child_agent_id = non_empty_detail_string(task, "child_agent_id");
    let detail_identity_not_created = task
        .detail
        .as_ref()
        .and_then(|detail| detail.get("spawn_identity_not_created"))
        .and_then(serde_json::Value::as_bool)
        == Some(true);
    let detail_spawn_terminated_before_commit = task
        .detail
        .as_ref()
        .and_then(|detail| detail.get("spawn_terminated_before_commit"))
        .and_then(serde_json::Value::as_bool)
        == Some(true);

    let target_child = task
        .target()
        .filter(|target| target.kind == TaskTargetKind::ChildAgent);
    let detail_incarnation = target_child
        .as_ref()
        .and_then(|target| target.incarnation)
        .or_else(|| {
            task.detail
                .as_ref()
                .and_then(|detail| detail.get("target_identity_incarnation"))
                .and_then(serde_json::Value::as_u64)
        });

    let mut child_candidates = BTreeSet::<String>::new();
    if let Some((ref id, _)) = ctx.known_child {
        child_candidates.insert(id.clone());
    }
    if let Some(ref id) = detail_child_agent_id {
        child_candidates.insert(id.clone());
    }
    if let Some(ref target) = target_child {
        child_candidates.insert(target.agent_id.clone());
    }
    if let Some(ref id) = prior
        .as_ref()
        .and_then(|judgment| judgment.child_agent_id.clone())
    {
        child_candidates.insert(id.clone());
    }

    // Avoid scanning agent_identities/agent_supervisions on ordinary TaskStatus
    // polls when durable task evidence already identifies the original child.
    if child_candidates.is_empty() || ctx.evaluating_spawn_failure {
        let mut stmt = conn.prepare(
            "SELECT agent_id FROM agent_identities
             WHERE parent_agent_id = ?1
               AND delegated_from_task_id = ?2",
        )?;
        let rows = stmt.query_map(params![&task.agent_id, &task.id], |row| {
            row.get::<_, String>(0)
        })?;
        for id in rows {
            child_candidates.insert(id?);
        }
        let mut stmt = conn.prepare(
            "SELECT DISTINCT child_agent_id FROM agent_supervisions
             WHERE supervisor_agent_id = ?1 AND delegated_from_task_id = ?2",
        )?;
        let rows = stmt.query_map(params![&task.agent_id, &task.id], |row| {
            row.get::<_, String>(0)
        })?;
        for child_id in rows {
            child_candidates.insert(child_id?);
        }
    }

    if child_candidates.len() > 1 {
        return Ok(unknown_judgment(
            InitialInputIdentityState::Unconfirmed,
            None,
            None,
            detail_source_message_id,
            detail_source_turn_id,
            "conflicting_child_identity",
        ));
    }

    let Some(child_agent_id) = child_candidates.into_iter().next() else {
        if detail_source_message_id.is_some()
            || prior
                .as_ref()
                .is_some_and(|p| p.state == InitialInputCommitState::Committed)
        {
            return Ok(unknown_judgment(
                InitialInputIdentityState::Unconfirmed,
                None,
                None,
                detail_source_message_id,
                detail_source_turn_id,
                "committed_source_missing_child_identity",
            ));
        }
        let proven_not_created = ctx.spawn_terminated_before_identity
            || detail_identity_not_created
            || prior
                .as_ref()
                .is_some_and(|p| p.identity_state == InitialInputIdentityState::NotCreated);
        if proven_not_created {
            let terminated = ctx.spawn_path_terminated
                || matches!(task.status, TaskStatus::Failed | TaskStatus::Cancelled);
            if terminated {
                return Ok(InitialInputDeliveryJudgment {
                    state: InitialInputCommitState::NotCommitted,
                    identity_state: InitialInputIdentityState::NotCreated,
                    child_agent_id: None,
                    child_incarnation: None,
                    source_message_id: None,
                    source_turn_id: None,
                    recovery_action: InitialInputRecoveryAction::SafeToRedispatch,
                    reason: "spawn_failed_before_identity_creation".into(),
                    next_step: NEXT_STEP_REDISPATCH.into(),
                });
            }
            return Ok(unknown_judgment(
                InitialInputIdentityState::NotCreated,
                None,
                None,
                None,
                None,
                "original_spawn_not_terminated",
            ));
        }
        let reason = if matches!(
            task.status,
            TaskStatus::Queued | TaskStatus::Running | TaskStatus::Cancelling
        ) {
            "original_spawn_in_progress"
        } else {
            "identity_unconfirmed_missing_evidence"
        };
        return Ok(unknown_judgment(
            InitialInputIdentityState::Unconfirmed,
            None,
            None,
            None,
            None,
            reason,
        ));
    };

    if ctx.spawn_terminated_before_identity || detail_identity_not_created {
        return Ok(unknown_judgment(
            InitialInputIdentityState::Unconfirmed,
            Some(child_agent_id),
            None,
            detail_source_message_id,
            detail_source_turn_id,
            "conflicting_spawn_identity_evidence",
        ));
    }

    let current_identity: Option<AgentIdentityRecord> = conn
        .query_row(
            "SELECT payload_json FROM agent_identities WHERE agent_id = ?1",
            [&child_agent_id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .map(|payload| decode_agent_identity_payload(&payload))
        .transpose()?;

    let mut incarnation_hints = BTreeSet::<u64>::new();
    if let Some((_, inc)) = ctx.known_child {
        incarnation_hints.insert(inc);
    }
    if let Some(inc) = detail_incarnation {
        incarnation_hints.insert(inc);
    }
    if let Some(inc) = prior
        .as_ref()
        .and_then(|judgment| judgment.child_incarnation)
    {
        incarnation_hints.insert(inc);
    }
    if incarnation_hints.len() > 1 {
        return Ok(unknown_judgment(
            InitialInputIdentityState::Unconfirmed,
            Some(child_agent_id),
            None,
            detail_source_message_id,
            detail_source_turn_id,
            "conflicting_child_incarnation",
        ));
    }
    let expected_incarnation = if let Some(inc) = incarnation_hints.into_iter().next() {
        inc
    } else if let Some(identity) = current_identity.as_ref().filter(|identity| {
        identity.parent_agent_id.as_deref() == Some(task.agent_id.as_str())
            && identity.delegated_from_task_id.as_deref() == Some(task.id.as_str())
            && identity.incarnation == 1
    }) {
        identity.incarnation
    } else {
        return Ok(unknown_judgment(
            InitialInputIdentityState::Unconfirmed,
            Some(child_agent_id),
            None,
            detail_source_message_id,
            detail_source_turn_id,
            "unconfirmed_child_incarnation",
        ));
    };

    let child_history_intact = current_identity.as_ref().is_some_and(|identity| {
        identity.status == AgentRegistryStatus::Active
            && identity.incarnation == expected_incarnation
            && identity.parent_agent_id.as_deref() == Some(task.agent_id.as_str())
            && identity.delegated_from_task_id.as_deref() == Some(task.id.as_str())
    });

    let matching_prior_committed = prior.as_ref().filter(|p| {
        p.state == InitialInputCommitState::Committed
            && p.child_agent_id.as_deref() == Some(child_agent_id.as_str())
            && p.child_incarnation == Some(expected_incarnation)
    });

    // 1. Monotone committed evidence from bound source_message_id on the task record.
    if let Some(source_message_id) = detail_source_message_id.clone() {
        if child_history_intact {
            let bound_message: Option<MessageEnvelope> = conn
                .query_row(
                    "SELECT payload_json FROM messages WHERE message_id = ?1 AND agent_id = ?2",
                    params![&source_message_id, &child_agent_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
                .map(|payload| decode_message_payload(&payload))
                .transpose()?;
            if let Some(bound_message) = bound_message {
                if !message_matches_original_invocation(
                    &bound_message,
                    task,
                    &child_agent_id,
                    expected_incarnation,
                ) {
                    return Ok(unknown_judgment(
                        InitialInputIdentityState::Created,
                        Some(child_agent_id),
                        Some(expected_incarnation),
                        Some(source_message_id),
                        detail_source_turn_id,
                        "conflicting_source_message_evidence",
                    ));
                }
                if let Some(ref turn_id) = detail_source_turn_id {
                    if bound_message.turn_id.as_deref() != Some(turn_id.as_str()) {
                        return Ok(unknown_judgment(
                            InitialInputIdentityState::Created,
                            Some(child_agent_id),
                            Some(expected_incarnation),
                            Some(source_message_id),
                            detail_source_turn_id,
                            "conflicting_source_turn_evidence",
                        ));
                    }
                }
                return Ok(committed_judgment(
                    child_agent_id,
                    expected_incarnation,
                    Some(source_message_id),
                    bound_message.turn_id.or(detail_source_turn_id),
                    "committed_source_message_verified",
                ));
            }
            // Bound message is absent while identity is still Active (for example,
            // turn content deletion pruned the settled turn). Never downgrade
            // matching sealed Committed evidence or a confirmed pruned source turn.
            if let Some(prior_committed) = matching_prior_committed.filter(|p| {
                p.source_message_id
                    .as_deref()
                    .is_none_or(|id| id == source_message_id.as_str())
                    && match (&p.source_turn_id, &detail_source_turn_id) {
                        (Some(a), Some(b)) => a == b,
                        _ => true,
                    }
            }) {
                return Ok(committed_judgment(
                    child_agent_id,
                    expected_incarnation,
                    Some(source_message_id),
                    detail_source_turn_id.or_else(|| prior_committed.source_turn_id.clone()),
                    "committed_evidence_retained_on_task",
                ));
            }
            if let Some(ref turn_id) = detail_source_turn_id {
                let source_turn_pruned: bool = conn.query_row(
                    "SELECT EXISTS(
                        SELECT 1 FROM turn_records
                        WHERE agent_id = ?1 AND turn_id = ?2 AND content_deleted_at IS NOT NULL
                    )",
                    params![&child_agent_id, turn_id],
                    |row| row.get(0),
                )?;
                if source_turn_pruned {
                    return Ok(committed_judgment(
                        child_agent_id,
                        expected_incarnation,
                        Some(source_message_id),
                        detail_source_turn_id,
                        "committed_source_turn_pruned",
                    ));
                }
            }
            return Ok(unknown_judgment(
                InitialInputIdentityState::Created,
                Some(child_agent_id),
                Some(expected_incarnation),
                Some(source_message_id),
                detail_source_turn_id,
                "missing_bound_source_message",
            ));
        }
        // Child is deleting, deleted, or reincarnated after commit: never downgrade Committed.
        return Ok(committed_judgment(
            child_agent_id,
            expected_incarnation,
            Some(source_message_id),
            detail_source_turn_id,
            "committed_source_bound_on_task",
        ));
    }

    // 2. Prior durable Committed judgment is monotone and never downgraded.
    if let Some(prior_committed) = matching_prior_committed {
        return Ok(committed_judgment(
            child_agent_id,
            expected_incarnation,
            prior_committed.source_message_id.clone(),
            prior_committed.source_turn_id.clone(),
            "committed_evidence_retained_on_task",
        ));
    }

    // 3. Durable message evidence in the original child's intact message log.
    if child_history_intact {
        let mut task_origin_messages = Vec::<MessageEnvelope>::new();
        let mut stmt = conn.prepare(
            "SELECT payload_json FROM messages
             WHERE agent_id = ?1
               AND json_extract(payload_json, '$.origin.kind') = 'task'
               AND json_extract(payload_json, '$.origin.task_id') = ?2
             ORDER BY message_seq IS NULL DESC, message_seq ASC, created_at ASC, message_id ASC
             LIMIT 4",
        )?;
        let rows = stmt.query_map(params![&child_agent_id, &task.id], |row| {
            row.get::<_, String>(0)
        })?;
        for payload in rows {
            task_origin_messages.push(decode_message_payload(&payload?)?);
        }
        if !task_origin_messages.is_empty() {
            let mut matching = Vec::new();
            let mut conflicting = false;
            for msg in &task_origin_messages {
                if message_matches_original_invocation(
                    msg,
                    task,
                    &child_agent_id,
                    expected_incarnation,
                ) {
                    matching.push(msg);
                } else {
                    conflicting = true;
                }
            }
            if let Some(first) = matching.first() {
                return Ok(committed_judgment(
                    child_agent_id,
                    expected_incarnation,
                    Some(first.id.clone()),
                    first.turn_id.clone(),
                    "committed_initial_input_message_present",
                ));
            }
            if conflicting {
                return Ok(unknown_judgment(
                    InitialInputIdentityState::Created,
                    Some(child_agent_id),
                    Some(expected_incarnation),
                    None,
                    None,
                    "conflicting_message_evidence",
                ));
            }
        }
    }

    // 4. NotCommitted requires terminated spawn path PLUS positive durable
    //    negative-commit evidence; never infer NotCommitted from an empty
    //    messages table on legacy/unsealed tasks, because turn content deletion
    //    removes messages without changing identity or incarnation.
    let terminated = ctx.spawn_path_terminated
        || matches!(
            task.status,
            TaskStatus::Failed | TaskStatus::Cancelled | TaskStatus::Interrupted
        );
    if !terminated {
        return Ok(unknown_judgment(
            InitialInputIdentityState::Created,
            Some(child_agent_id),
            Some(expected_incarnation),
            None,
            None,
            "original_spawn_in_progress",
        ));
    }

    let matching_prior_not_committed = prior.as_ref().filter(|p| {
        p.state == InitialInputCommitState::NotCommitted
            && p.identity_state == InitialInputIdentityState::Created
            && p.child_agent_id.as_deref() == Some(child_agent_id.as_str())
            && p.child_incarnation == Some(expected_incarnation)
            && matches!(task.status, TaskStatus::Failed | TaskStatus::Cancelled)
    });

    if ctx.evaluating_spawn_failure && child_history_intact {
        let child_has_turn_history: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM turn_records WHERE agent_id = ?1)",
            [&child_agent_id],
            |row| row.get(0),
        )?;
        if !child_has_turn_history {
            return Ok(InitialInputDeliveryJudgment {
                state: InitialInputCommitState::NotCommitted,
                identity_state: InitialInputIdentityState::Created,
                child_agent_id: Some(child_agent_id),
                child_incarnation: Some(expected_incarnation),
                source_message_id: None,
                source_turn_id: None,
                recovery_action: InitialInputRecoveryAction::SafeToRedispatch,
                reason: "spawn_terminated_before_commit".into(),
                next_step: NEXT_STEP_REDISPATCH.into(),
            });
        }
        return Ok(unknown_judgment(
            InitialInputIdentityState::Created,
            Some(child_agent_id),
            Some(expected_incarnation),
            None,
            None,
            "child_turn_history_present_without_commit_evidence",
        ));
    }

    if let Some(prior_not_committed) = matching_prior_not_committed {
        return Ok(prior_not_committed.clone());
    }

    if detail_spawn_terminated_before_commit
        && matches!(task.status, TaskStatus::Failed | TaskStatus::Cancelled)
    {
        if child_history_intact {
            let child_has_pruned_turns: bool = conn.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM turn_records
                    WHERE agent_id = ?1 AND content_deleted_at IS NOT NULL
                )",
                [&child_agent_id],
                |row| row.get(0),
            )?;
            if child_has_pruned_turns {
                return Ok(unknown_judgment(
                    InitialInputIdentityState::Created,
                    Some(child_agent_id),
                    Some(expected_incarnation),
                    None,
                    None,
                    "child_turn_history_pruned",
                ));
            }
        }
        return Ok(InitialInputDeliveryJudgment {
            state: InitialInputCommitState::NotCommitted,
            identity_state: InitialInputIdentityState::Created,
            child_agent_id: Some(child_agent_id),
            child_incarnation: Some(expected_incarnation),
            source_message_id: None,
            source_turn_id: None,
            recovery_action: InitialInputRecoveryAction::SafeToRedispatch,
            reason: "spawn_terminated_before_commit".into(),
            next_step: NEXT_STEP_REDISPATCH.into(),
        });
    }

    let reason = if child_history_intact {
        "unconfirmed_not_committed_without_durable_evidence"
    } else {
        "original_child_history_unavailable"
    };
    Ok(unknown_judgment(
        InitialInputIdentityState::Created,
        Some(child_agent_id),
        Some(expected_incarnation),
        None,
        None,
        reason,
    ))
}

fn transient_unreadable_judgment(
    task: &TaskRecord,
    ctx: &InitialInputJudgmentContext,
) -> InitialInputDeliveryJudgment {
    let prior = prior_judgment_from_task(task);
    let source_message_id = non_empty_detail_string(task, "source_message_id");
    let source_turn_id = non_empty_detail_string(task, "source_turn_id");
    let target_child = task
        .target()
        .filter(|target| target.kind == TaskTargetKind::ChildAgent);
    let child_agent_id = ctx
        .known_child
        .as_ref()
        .map(|(id, _)| id.clone())
        .or_else(|| non_empty_detail_string(task, "child_agent_id"))
        .or_else(|| target_child.as_ref().map(|t| t.agent_id.clone()))
        .or_else(|| prior.as_ref().and_then(|p| p.child_agent_id.clone()));
    let child_incarnation = ctx
        .known_child
        .as_ref()
        .map(|(_, inc)| *inc)
        .or_else(|| target_child.as_ref().and_then(|t| t.incarnation))
        .or_else(|| {
            task.detail
                .as_ref()
                .and_then(|detail| detail.get("target_identity_incarnation"))
                .and_then(serde_json::Value::as_u64)
        })
        .or_else(|| prior.as_ref().and_then(|p| p.child_incarnation));

    // Monotone: if the committed task record already carries durable commit evidence,
    // transient DB unavailability must not hide or downgrade Committed.
    if let (Some(cid), Some(inc), Some(src_id)) = (
        child_agent_id.clone(),
        child_incarnation,
        source_message_id.clone(),
    ) {
        return committed_judgment(
            cid,
            inc,
            Some(src_id),
            source_turn_id,
            "committed_source_bound_on_task",
        );
    }
    if let Some(prior_committed) = prior.filter(|p| p.state == InitialInputCommitState::Committed) {
        return prior_committed;
    }

    let identity_state = if child_agent_id.is_some() && child_incarnation.is_some() {
        InitialInputIdentityState::Created
    } else {
        InitialInputIdentityState::Unconfirmed
    };
    unknown_judgment(
        identity_state,
        child_agent_id,
        child_incarnation,
        source_message_id,
        source_turn_id,
        "transient_storage_unavailable",
    )
}

fn committed_judgment(
    child_agent_id: String,
    child_incarnation: u64,
    source_message_id: Option<String>,
    source_turn_id: Option<String>,
    reason: &str,
) -> InitialInputDeliveryJudgment {
    InitialInputDeliveryJudgment {
        state: InitialInputCommitState::Committed,
        identity_state: InitialInputIdentityState::Created,
        child_agent_id: Some(child_agent_id),
        child_incarnation: Some(child_incarnation),
        source_message_id,
        source_turn_id,
        recovery_action: InitialInputRecoveryAction::InspectOriginalExecution,
        reason: reason.into(),
        next_step: NEXT_STEP_INSPECT_ORIGINAL.into(),
    }
}

fn unknown_judgment(
    identity_state: InitialInputIdentityState,
    child_agent_id: Option<String>,
    child_incarnation: Option<u64>,
    source_message_id: Option<String>,
    source_turn_id: Option<String>,
    reason: &str,
) -> InitialInputDeliveryJudgment {
    InitialInputDeliveryJudgment {
        state: InitialInputCommitState::Unknown,
        identity_state,
        child_agent_id,
        child_incarnation,
        source_message_id,
        source_turn_id,
        recovery_action: InitialInputRecoveryAction::HoldAndRecheck,
        reason: reason.into(),
        next_step: NEXT_STEP_HOLD_AND_RECHECK.into(),
    }
}

fn message_matches_original_invocation(
    message: &MessageEnvelope,
    task: &TaskRecord,
    child_agent_id: &str,
    expected_incarnation: u64,
) -> bool {
    matches!(&message.origin, MessageOrigin::Task { task_id } if task_id == &task.id)
        && message.agent_id == child_agent_id
        && message.kind == MessageKind::InternalFollowup
        && message.metadata.as_ref().is_some_and(|metadata| {
            metadata.get("parent_agent_id").and_then(|v| v.as_str()) == Some(task.agent_id.as_str())
                && metadata.get("supervision_task_id").and_then(|v| v.as_str())
                    == Some(task.id.as_str())
                && metadata.get("child_agent_id").and_then(|v| v.as_str()) == Some(child_agent_id)
                && metadata.get("parent_supervised").and_then(|v| v.as_bool()) == Some(true)
                && metadata
                    .get("child_incarnation")
                    .map_or(expected_incarnation == 1, |inc| {
                        inc.as_u64() == Some(expected_incarnation)
                    })
        })
}

fn prior_judgment_from_task(task: &TaskRecord) -> Option<InitialInputDeliveryJudgment> {
    task.detail
        .as_ref()
        .and_then(|detail| detail.get("initial_input_delivery"))
        .and_then(|value| serde_json::from_value(value.clone()).ok())
}

fn non_empty_detail_string(task: &TaskRecord, key: &str) -> Option<String> {
    task.detail
        .as_ref()
        .and_then(|detail| detail.get(key))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}
