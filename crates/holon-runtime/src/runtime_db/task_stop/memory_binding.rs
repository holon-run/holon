//! Memory lookup observes only the original incarnation's existing State.
use super::*;
use crate::{runtime_db::dispatch_memory::DispatchMemoryBinding, types::AgentState};

/// This observes availability only. It neither prepares Task nor grants Ready.
pub(crate) fn load_task_stop_phase_memory_binding_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    published_state: Option<&AgentState>,
) -> Result<Option<DispatchMemoryBinding>> {
    if phase::observe_original_task_stop_state_tx(tx, scope)?.is_some() {
        return Ok(None);
    }
    // Cold metadata preparation is finite and does not install a runtime/root.
    let cold_state;
    let state = match published_state {
        Some(state) => state,
        None => {
            let payload: String = tx.query_row(
                "SELECT payload_json FROM agent_states WHERE agent_id=?1",
                [&scope.agent_id],
                |r| r.get(0),
            )?;
            cold_state = serde_json::from_str::<AgentState>(&payload)?;
            ensure!(
                cold_state.id == scope.agent_id,
                "Stop Memory cold State scope differs"
            );
            &cold_state
        }
    };
    super::super::dispatch_memory::load_dispatch_memory_binding_tx(tx, scope, state)
}

#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
mod tests;
