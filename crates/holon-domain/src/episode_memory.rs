//! Deterministic post-dispatch Episode Memory planning and durable receipt values.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::{
    ActiveEpisodeBuilder, AgentState, AuditEvent, ClosureDecision, ClosureOutcome,
    ContextEpisodeGeneratedBy, ContextEpisodeRecord, EpisodeBoundaryReason,
    EpisodeMemoryInvocation, EpisodeMemoryKey, MessageEnvelope, MessageKind, RuntimePosture,
    WorkingMemorySnapshot, AGENT_HOME_WORKSPACE_ID,
};

pub struct EpisodeMemoryPlanInput<'a> {
    /// Private state after the working-memory refresh has been prepared.
    pub agent: &'a AgentState,
    /// Durable dispatch binding survives reducer-only Stop clearing State fields.
    pub actual_dispatch_turn_id: &'a str,
    pub trigger: &'a MessageEnvelope,
    pub prior_closure: &'a ClosureDecision,
    pub current_closure: &'a ClosureDecision,
    pub previous_snapshot: &'a WorkingMemorySnapshot,
    pub current_snapshot: &'a WorkingMemorySnapshot,
}

/// Allocated once by the caller, before any retryable database callback.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FrozenEpisodeMemoryValues {
    pub timestamp: DateTime<Utc>,
    pub initial_builder_id: String,
    pub fallback_builder_id: String,
    pub next_builder_id: String,
    pub audit_event_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EpisodeMemoryOutcome {
    pub episode_memory_changed: bool,
    pub business_fields_changed: bool,
    pub boundary_reason: Option<EpisodeBoundaryReason>,
    pub finalized_episode_id: Option<String>,
    pub previous_builder_id: Option<String>,
    pub active_builder_id: Option<String>,
    pub compression_epoch_before: u64,
    pub compression_epoch_after: u64,
    pub archived_episode_count_before: usize,
    pub archived_episode_count_after: usize,
}

#[derive(Debug, Clone)]
pub struct EpisodeMemoryPlan {
    pub candidate: AgentState,
    pub finalized_episode: Option<ContextEpisodeRecord>,
    pub audit_events: Vec<AuditEvent>,
    pub outcome: EpisodeMemoryOutcome,
}

pub fn plan_episode_memory(
    input: EpisodeMemoryPlanInput<'_>,
    frozen: &FrozenEpisodeMemoryValues,
) -> EpisodeMemoryPlan {
    let mut candidate = input.agent.clone();
    let before = &input.agent.working_memory;
    let has_material_state =
        should_start_next_episode(input.current_snapshot, input.current_closure);
    let boundary = derive_boundary_reason(
        input.trigger,
        input.prior_closure,
        input.current_closure,
        input.previous_snapshot,
        input.current_snapshot,
        before
            .active_episode_builder
            .as_ref()
            .map(|builder| builder.start_turn_index)
            .unwrap_or(candidate.turn_index),
        candidate.turn_index,
    );
    let mut changed = false;
    let mut finalized = None;

    if boundary == Some(EpisodeBoundaryReason::ActiveWorkSwitched) {
        finalized = finalize_active_episode(
            &mut candidate,
            EpisodeBoundaryReason::ActiveWorkSwitched,
            input.previous_snapshot,
            frozen,
        );
        changed = true;
        if has_material_state {
            let mut builder = frozen_builder(
                input.current_snapshot,
                candidate.turn_index.max(1),
                &frozen.next_builder_id,
                frozen.timestamp,
            );
            merge_into_active_episode_with_turn(
                &mut builder,
                candidate.turn_index,
                Some(input.actual_dispatch_turn_id),
                input.current_snapshot,
            );
            candidate.working_memory.active_episode_id = Some(builder.id.clone());
            candidate.working_memory.active_episode_builder = Some(builder);
        } else {
            candidate.working_memory.active_episode_id = None;
        }
    } else {
        if candidate.working_memory.active_episode_builder.is_none() && has_material_state {
            let builder = frozen_builder(
                episode_phase_snapshot(input.previous_snapshot, input.current_snapshot),
                candidate.turn_index.max(1),
                &frozen.initial_builder_id,
                frozen.timestamp,
            );
            candidate.working_memory.active_episode_id = Some(builder.id.clone());
            candidate.working_memory.active_episode_builder = Some(builder);
            changed = true;
        }
        if let Some(builder) = candidate.working_memory.active_episode_builder.as_mut() {
            merge_into_active_episode_with_turn(
                builder,
                candidate.turn_index,
                Some(input.actual_dispatch_turn_id),
                input.current_snapshot,
            );
            candidate.working_memory.active_episode_id = Some(builder.id.clone());
            changed = true;
        }
        if let Some(reason) = boundary {
            finalized =
                finalize_active_episode(&mut candidate, reason, input.previous_snapshot, frozen);
            changed = true;
            if has_material_state {
                let builder = frozen_builder(
                    input.current_snapshot,
                    candidate.turn_index.saturating_add(1).max(1),
                    &frozen.next_builder_id,
                    frozen.timestamp,
                );
                candidate.working_memory.active_episode_id = Some(builder.id.clone());
                candidate.working_memory.active_episode_builder = Some(builder);
            } else {
                candidate.working_memory.active_episode_id = None;
            }
        }
    }

    let audit_events = finalized
        .as_ref()
        .map(|record| AuditEvent {
            id: frozen.audit_event_id.clone(),
            event_seq: 0,
            event_log_epoch: String::new(),
            created_at: frozen.timestamp,
            kind: "episode_memory_finalized".into(),
            contract_version: crate::runtime_event::LEGACY_RUNTIME_EVENT_CONTRACT_VERSION,
            payload_schema: crate::runtime_event::LEGACY_PAYLOAD_SCHEMA.into(),
            payload_schema_version: 1,
            data: serde_json::json!({
                "agent_id": candidate.id,
                "episode_id": record.id,
                "boundary_reason": record.boundary_reason,
                "turn_range": [record.start_turn_index, record.end_turn_index],
                "work_item_id": record.current_work_item_id,
            }),
        })
        .into_iter()
        .collect();
    let outcome = EpisodeMemoryOutcome {
        episode_memory_changed: changed,
        business_fields_changed: candidate != *input.agent,
        boundary_reason: boundary,
        finalized_episode_id: finalized.as_ref().map(|record| record.id.clone()),
        previous_builder_id: before
            .active_episode_builder
            .as_ref()
            .map(|builder| builder.id.clone()),
        active_builder_id: candidate.working_memory.active_episode_id.clone(),
        compression_epoch_before: before.compression_epoch,
        compression_epoch_after: candidate.working_memory.compression_epoch,
        archived_episode_count_before: before.archived_episode_count,
        archived_episode_count_after: candidate.working_memory.archived_episode_count,
    };
    EpisodeMemoryPlan {
        candidate,
        finalized_episode: finalized,
        audit_events,
        outcome,
    }
}

fn finalize_active_episode(
    candidate: &mut AgentState,
    reason: EpisodeBoundaryReason,
    previous_snapshot: &WorkingMemorySnapshot,
    frozen: &FrozenEpisodeMemoryValues,
) -> Option<ContextEpisodeRecord> {
    let builder = match candidate.working_memory.active_episode_builder.take() {
        Some(builder) => builder,
        None if working_snapshot_is_empty(previous_snapshot) => {
            candidate.working_memory.active_episode_id = None;
            return None;
        }
        None => frozen_builder(
            previous_snapshot,
            candidate.turn_index.saturating_sub(1).max(1),
            &frozen.fallback_builder_id,
            frozen.timestamp,
        ),
    };
    let record = finalize_episode_at(candidate, builder, reason, frozen.timestamp);
    candidate.working_memory.active_episode_id = None;
    candidate.working_memory.archived_episode_count += 1;
    candidate.working_memory.compression_epoch =
        candidate.working_memory.compression_epoch.saturating_add(1);
    Some(record)
}

fn frozen_builder(
    snapshot: &WorkingMemorySnapshot,
    start_turn_index: u64,
    id: &str,
    timestamp: DateTime<Utc>,
) -> ActiveEpisodeBuilder {
    ActiveEpisodeBuilder {
        id: id.to_owned(),
        started_at: timestamp,
        start_turn_index,
        latest_turn_index: start_turn_index,
        start_message_count: None,
        latest_message_count: None,
        current_work_item_id: snapshot.current_work_item_id.clone(),
        objective: snapshot.objective.clone(),
        work_summary: snapshot.work_summary.clone(),
        scope_hints: snapshot.scope_hints.clone(),
        working_set_files: snapshot.working_set_files.clone(),
        carry_forward: snapshot.pending_followups.clone(),
        waiting_on: snapshot.waiting_on.clone(),
        source_turn_ids: Vec::new(),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EpisodeMemoryAuditBinding {
    pub audit_event_id: String,
    pub event_seq: u64,
    pub event_log_epoch: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EpisodeMemoryIndexBinding {
    pub change_seq: i64,
    pub source_ref: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EpisodeMemoryReceipt {
    pub phase: String,
    pub key: EpisodeMemoryKey,
    pub invocation: EpisodeMemoryInvocation,
    pub command_digest: String,
    pub outcome: EpisodeMemoryOutcome,
    pub agent_control_revision: u64,
    pub audit_bindings: Vec<EpisodeMemoryAuditBinding>,
    pub index_bindings: Vec<EpisodeMemoryIndexBinding>,
    pub committed_at: DateTime<Utc>,
}

const EPISODE_FILE_LIMIT: usize = 10;
const EPISODE_CARRY_FORWARD_LIMIT: usize = 8;
const EPISODE_SCOPE_HINT_LIMIT: usize = 8;
const EPISODE_TURN_HARD_CAP: u64 = 12;

pub fn episode_phase_snapshot<'a>(
    previous_snapshot: &'a WorkingMemorySnapshot,
    current_snapshot: &'a WorkingMemorySnapshot,
) -> &'a WorkingMemorySnapshot {
    if working_snapshot_is_empty(previous_snapshot) {
        current_snapshot
    } else {
        previous_snapshot
    }
}

pub fn merge_into_active_episode_with_turn(
    builder: &mut ActiveEpisodeBuilder,
    turn_index: u64,
    turn_id: Option<&str>,
    current_snapshot: &WorkingMemorySnapshot,
) {
    builder.latest_turn_index = turn_index.max(1).max(builder.latest_turn_index);

    merge_unique(
        &mut builder.working_set_files,
        &current_snapshot.working_set_files,
        EPISODE_FILE_LIMIT,
    );
    merge_unique(
        &mut builder.carry_forward,
        &current_snapshot.pending_followups,
        EPISODE_CARRY_FORWARD_LIMIT,
    );
    merge_unique(
        &mut builder.waiting_on,
        &current_snapshot.waiting_on,
        EPISODE_CARRY_FORWARD_LIMIT,
    );
    merge_unique(
        &mut builder.scope_hints,
        &current_snapshot.scope_hints,
        EPISODE_SCOPE_HINT_LIMIT,
    );
    if let Some(turn_id) = turn_id {
        merge_unique(
            &mut builder.source_turn_ids,
            &[turn_id.to_string()],
            EPISODE_TURN_HARD_CAP as usize,
        );
    }
    if builder.current_work_item_id.is_none() {
        builder.current_work_item_id = current_snapshot.current_work_item_id.clone();
    }
    if builder.objective.is_none() {
        builder.objective = current_snapshot.objective.clone();
    }
    if builder.work_summary.is_none() {
        builder.work_summary = current_snapshot.work_summary.clone();
    }
}

pub fn derive_boundary_reason(
    trigger: &MessageEnvelope,
    prior_closure: &ClosureDecision,
    current_closure: &ClosureDecision,
    previous_snapshot: &WorkingMemorySnapshot,
    current_snapshot: &WorkingMemorySnapshot,
    builder_start_turn: u64,
    current_turn_index: u64,
) -> Option<EpisodeBoundaryReason> {
    if matches!(
        trigger.kind,
        MessageKind::TaskResult | MessageKind::TaskStatus
    ) && (snapshot_active_work_changed(previous_snapshot, current_snapshot)
        || prior_closure.waiting_reason.is_some()
        || !current_snapshot.pending_followups.is_empty()
        || !current_snapshot.waiting_on.is_empty())
    {
        return Some(EpisodeBoundaryReason::TaskRejoined);
    }

    if !working_snapshot_is_empty(previous_snapshot)
        && (previous_snapshot.current_work_item_id != current_snapshot.current_work_item_id
            || previous_snapshot.objective != current_snapshot.objective
            || previous_snapshot.work_summary != current_snapshot.work_summary)
    {
        return Some(EpisodeBoundaryReason::ActiveWorkSwitched);
    }

    if current_closure.outcome == ClosureOutcome::Waiting
        && (prior_closure.outcome != ClosureOutcome::Waiting
            || prior_closure.waiting_reason != current_closure.waiting_reason
            || current_closure.runtime_posture == RuntimePosture::Sleeping)
    {
        return Some(EpisodeBoundaryReason::WaitBoundary);
    }

    if current_turn_index.saturating_sub(builder_start_turn) >= EPISODE_TURN_HARD_CAP {
        return Some(EpisodeBoundaryReason::HardTurnCap);
    }

    None
}

pub fn should_start_next_episode(
    snapshot: &WorkingMemorySnapshot,
    current_closure: &ClosureDecision,
) -> bool {
    has_structured_episode_anchor(snapshot)
        || current_closure.outcome == ClosureOutcome::Waiting
        || !snapshot.working_set_files.is_empty()
        || !snapshot.pending_followups.is_empty()
        || !snapshot.waiting_on.is_empty()
}

fn snapshot_active_work_changed(
    previous_snapshot: &WorkingMemorySnapshot,
    current_snapshot: &WorkingMemorySnapshot,
) -> bool {
    previous_snapshot.current_work_item_id != current_snapshot.current_work_item_id
        || previous_snapshot.objective != current_snapshot.objective
        || previous_snapshot.work_summary != current_snapshot.work_summary
}

fn has_structured_episode_anchor(snapshot: &WorkingMemorySnapshot) -> bool {
    snapshot.current_work_item_id.is_some()
        || non_empty_text(snapshot.objective.as_deref())
        || non_empty_text(snapshot.work_summary.as_deref())
        || snapshot
            .scope_hints
            .iter()
            .any(|hint| non_empty_text(Some(hint)))
}

fn non_empty_text(value: Option<&str>) -> bool {
    value.is_some_and(|value| !value.trim().is_empty())
}

pub fn finalize_episode_at(
    agent: &AgentState,
    builder: ActiveEpisodeBuilder,
    boundary_reason: EpisodeBoundaryReason,
    finalized_at: chrono::DateTime<Utc>,
) -> ContextEpisodeRecord {
    let source_turn_ids = builder.source_turn_ids.clone();
    let source_refs = source_turn_ids
        .iter()
        .map(|turn_id| format!("turn:{turn_id}"))
        .collect::<Vec<_>>();

    ContextEpisodeRecord {
        id: builder.id,
        agent_id: agent.id.clone(),
        workspace_id: agent
            .active_workspace_entry
            .as_ref()
            .map(|entry| entry.workspace_id.clone())
            .unwrap_or_else(|| AGENT_HOME_WORKSPACE_ID.to_string()),
        created_at: builder.started_at,
        finalized_at,
        start_turn_index: builder.start_turn_index,
        end_turn_index: builder.latest_turn_index,
        start_message_count: None,
        end_message_count: None,
        boundary_reason,
        current_work_item_id: builder.current_work_item_id,
        objective: builder.objective,
        work_summary: builder.work_summary,
        scope_hints: builder.scope_hints,
        source_turn_ids,
        source_refs,
        generated_by: Some(ContextEpisodeGeneratedBy {
            component: "runtime_episode_memory".into(),
            reason: boundary_reason,
            model: None,
            prompt_ref: None,
        }),
        working_set_files: builder.working_set_files,
        decisions: Vec::new(),
        carry_forward: builder.carry_forward,
        waiting_on: builder.waiting_on,
    }
}

fn merge_unique(target: &mut Vec<String>, additions: &[String], limit: usize) {
    for item in additions {
        if item.is_empty() || target.iter().any(|existing| existing == item) {
            continue;
        }
        if target.len() >= limit {
            break;
        }
        target.push(item.clone());
    }
}

pub fn working_snapshot_is_empty(snapshot: &WorkingMemorySnapshot) -> bool {
    snapshot == &WorkingMemorySnapshot::default()
}

#[cfg(test)]
mod tests;
