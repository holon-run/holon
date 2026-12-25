#[cfg(holon_lib_test_shard = "a")]
mod memory_index_outbox;

#[cfg(any(holon_lib_test_shard = "a", holon_lib_test_shard = "core-a"))]
mod agent_and_tools;
#[cfg(any(holon_lib_test_shard = "a", holon_lib_test_shard = "core-a"))]
mod contracts;
#[cfg(holon_lib_test_shard = "a")]
mod current_run_abort_replay;
#[cfg(holon_lib_test_shard = "a")]
mod input_consumption_baseline;
#[cfg(any(holon_lib_test_shard = "a", holon_lib_test_shard = "core-a"))]
mod input_consumption_p1;
#[cfg(holon_lib_test_shard = "a")]
pub(super) use input_consumption_p1::message_busy::fail_wake_before_admission;
#[cfg(any(holon_lib_test_shard = "a", holon_lib_test_shard = "core-a"))]
pub(super) use input_consumption_p1::publish_waiting_work_execution;
#[cfg(holon_lib_test_shard = "a")]
mod input_consumption_p2;
#[cfg(holon_lib_test_shard = "a")]
mod input_consumption_shared_reply;
#[cfg(holon_lib_test_shard = "a")]
mod issue4800_write_lock_history;
#[cfg(any(holon_lib_test_shard = "a", holon_lib_test_shard = "core-a"))]
mod message_dispatch;
// Shared startup fixtures stay visible even when their own tests are not built.
#[cfg(holon_lib_test_shard = "a")]
mod inbox_wake_batches;
mod runtime_state;
#[cfg(holon_lib_test_shard = "a")]
mod runtime_time;
#[cfg(any(holon_lib_test_shard = "a", holon_lib_test_shard = "core-a"))]
mod scheduler;
pub(crate) mod support;
#[cfg(any(holon_lib_test_shard = "a", holon_lib_test_shard = "core-a"))]
mod task_recovery;
#[cfg(holon_lib_test_shard = "a")]
mod tasks;
#[cfg(holon_lib_test_shard = "a")]
mod timers;
#[cfg(holon_lib_test_shard = "a")]
mod tui_pipeline_e2e;
#[cfg(holon_lib_test_shard = "a")]
pub(in crate::runtime) mod turns;
#[cfg(any(holon_lib_test_shard = "a", holon_lib_test_shard = "core-a"))]
mod wake_hints;
#[cfg(holon_lib_test_shard = "a")]
mod work_items;
#[cfg(holon_lib_test_shard = "a")]
mod workspace;
#[cfg(holon_lib_test_shard = "a")]
mod workspace_control;

#[cfg(any(holon_lib_test_shard = "a", holon_lib_test_shard = "core-a"))]
mod round_admission;

#[cfg(holon_lib_test_shard = "a")]
mod deletion_worktree;
#[cfg(holon_lib_test_shard = "a")]
mod exec_command_spill_and_telemetry;
#[cfg(holon_lib_test_shard = "a")]
mod prestart_terminal;
#[cfg(holon_lib_test_shard = "a")]
mod streaming_context_recovery;
#[cfg(holon_lib_test_shard = "a")]
mod turn_local_hysteresis;

#[cfg(any(holon_lib_test_shard = "a", holon_lib_test_shard = "core-a"))]
fn register_recovered_agent_fixture(storage: &crate::storage::AppStorage, agent_id: &str) {
    use crate::types::{
        AgentCanonicalRecordSet, AgentIdentityRecord, AgentKind, AgentOwnership,
        AgentProfilePreset, AgentVisibility,
    };

    // These fixtures exercise recovery of a previously registered agent.
    storage
        .runtime_db()
        .unwrap()
        .unwrap()
        .agent_identities()
        .create_with_relations(
            &AgentIdentityRecord::new(
                agent_id,
                AgentKind::Default,
                AgentVisibility::Public,
                AgentOwnership::SelfOwned,
                AgentProfilePreset::PublicNamed,
                None,
                None,
            ),
            &AgentCanonicalRecordSet::default(),
        )
        .unwrap();
}
