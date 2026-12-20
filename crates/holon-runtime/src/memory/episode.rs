use anyhow::Result;
use chrono::Utc;
use holon_domain::episode_memory::{
    derive_boundary_reason, episode_phase_snapshot, finalize_episode_at,
    merge_into_active_episode_with_turn, should_start_next_episode, working_snapshot_is_empty,
};

use crate::{
    storage::AppStorage,
    types::{
        ActiveEpisodeBuilder, AgentState, ClosureDecision, ContextEpisodeRecord,
        EpisodeBoundaryReason, MessageEnvelope, WorkingMemorySnapshot,
    },
};

/// Legacy storage-only adapter. Runtime dispatch uses `plan_episode_memory`;
/// observations from this API are raw, not resident body qualification.
pub fn refresh_episode_memory(
    storage: &AppStorage,
    agent: &mut AgentState,
    trigger: &MessageEnvelope,
    prior_closure: &ClosureDecision,
    current_closure: &ClosureDecision,
    previous_snapshot: &WorkingMemorySnapshot,
    current_snapshot: &WorkingMemorySnapshot,
) -> Result<bool> {
    let has_material_state = should_start_next_episode(current_snapshot, current_closure);
    let boundary = derive_boundary_reason(
        trigger,
        prior_closure,
        current_closure,
        previous_snapshot,
        current_snapshot,
        agent
            .working_memory
            .active_episode_builder
            .as_ref()
            .map(|builder| builder.start_turn_index)
            .unwrap_or(agent.turn_index),
        agent.turn_index,
    );

    let phase_snapshot = episode_phase_snapshot(previous_snapshot, current_snapshot);

    let mut changed = false;

    if boundary == Some(EpisodeBoundaryReason::ActiveWorkSwitched) {
        finalize_active_episode_before_merge(
            storage,
            agent,
            EpisodeBoundaryReason::ActiveWorkSwitched,
            previous_snapshot,
        )?;
        changed = true;

        if has_material_state {
            let mut next_builder = ActiveEpisodeBuilder::new_with_start(
                agent.id.clone(),
                current_snapshot,
                agent.turn_index.max(1),
            );
            merge_into_active_episode(&mut next_builder, agent, current_snapshot);
            agent.working_memory.active_episode_id = Some(next_builder.id.clone());
            agent.working_memory.active_episode_builder = Some(next_builder);
        } else {
            agent.working_memory.active_episode_id = None;
        }
        return Ok(changed);
    }

    if agent.working_memory.active_episode_builder.is_none() && has_material_state {
        let builder = ActiveEpisodeBuilder::new(agent, phase_snapshot);
        agent.working_memory.active_episode_id = Some(builder.id.clone());
        agent.working_memory.active_episode_builder = Some(builder);
        changed = true;
    }

    let current_turn_index = agent.turn_index;
    let current_turn_id = agent.current_turn_id.clone();
    if let Some(builder) = agent.working_memory.active_episode_builder.as_mut() {
        merge_into_active_episode_with_turn(
            builder,
            current_turn_index,
            current_turn_id.as_deref(),
            current_snapshot,
        );
        agent.working_memory.active_episode_id = Some(builder.id.clone());
        changed = true;
    }

    if let Some(reason) = boundary {
        finalize_active_episode_before_merge(storage, agent, reason, previous_snapshot)?;
        changed = true;

        if has_material_state {
            let next_builder = ActiveEpisodeBuilder::new_with_start(
                agent.id.clone(),
                current_snapshot,
                agent.turn_index.saturating_add(1).max(1),
            );
            agent.working_memory.active_episode_id = Some(next_builder.id.clone());
            agent.working_memory.active_episode_builder = Some(next_builder);
        } else {
            agent.working_memory.active_episode_id = None;
        }
    }

    Ok(changed)
}

fn merge_into_active_episode(
    builder: &mut ActiveEpisodeBuilder,
    agent: &AgentState,
    current_snapshot: &WorkingMemorySnapshot,
) {
    merge_into_active_episode_with_turn(
        builder,
        agent.turn_index,
        agent.current_turn_id.as_deref(),
        current_snapshot,
    );
}

fn finalize_active_episode_before_merge(
    storage: &AppStorage,
    agent: &mut AgentState,
    boundary_reason: EpisodeBoundaryReason,
    previous_snapshot: &WorkingMemorySnapshot,
) -> Result<()> {
    let builder = if let Some(builder) = agent.working_memory.active_episode_builder.take() {
        builder
    } else if working_snapshot_is_empty(previous_snapshot) {
        agent.working_memory.active_episode_id = None;
        return Ok(());
    } else {
        ActiveEpisodeBuilder::new_with_start(
            agent.id.clone(),
            previous_snapshot,
            agent.turn_index.saturating_sub(1).max(1),
        )
    };

    let record = finalize_episode(agent, builder, boundary_reason);
    storage.append_context_episode(&record)?;
    storage.append_event(&crate::types::AuditEvent::legacy(
        "episode_memory_finalized",
        serde_json::json!({
            "agent_id": agent.id,
            "episode_id": record.id,
            "boundary_reason": record.boundary_reason,
            "turn_range": [record.start_turn_index, record.end_turn_index],
            "work_item_id": record.current_work_item_id,
        }),
    ))?;
    agent.working_memory.active_episode_id = None;
    agent.working_memory.archived_episode_count += 1;
    agent.working_memory.compression_epoch =
        agent.working_memory.compression_epoch.saturating_add(1);
    Ok(())
}

fn finalize_episode(
    agent: &AgentState,
    builder: ActiveEpisodeBuilder,
    boundary_reason: EpisodeBoundaryReason,
) -> ContextEpisodeRecord {
    finalize_episode_at(agent, builder, boundary_reason, Utc::now())
}

#[cfg(holon_lib_test_shard = "c")]
#[cfg(test)]
mod tests;
