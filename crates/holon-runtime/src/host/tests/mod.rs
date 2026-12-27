#[cfg(holon_lib_test_shard = "d")]
#[path = "agent_summary_scheduling_tests.rs"]
mod agent_summary_scheduling_tests;
#[cfg(holon_lib_test_shard = "d")]
#[path = "../batched_invocation_tests.rs"]
mod batched_invocation_tests;
#[cfg(holon_lib_test_shard = "d")]
#[path = "child_summary_ownership_tests.rs"]
mod child_summary_ownership_tests;
#[cfg(holon_lib_test_shard = "d")]
#[path = "cold_scheduling_tests.rs"]
mod cold_scheduling_tests;
#[cfg(holon_lib_test_shard = "d")]
#[path = "cold_summary_projection_tests.rs"]
mod cold_summary_projection_tests;
#[cfg(all(holon_lib_test_shard = "d", unix))]
#[path = "command_source_tests.rs"]
mod command_source_tests;
#[cfg(holon_lib_test_shard = "d")]
#[path = "golden_db_fixture_tests.rs"]
mod golden_db_fixture_tests;
#[cfg(any(holon_lib_test_shard = "d", holon_lib_test_shard = "core-b"))]
#[path = "listen_first_tests.rs"]
mod listen_first_tests;
#[cfg(any(holon_lib_test_shard = "d", holon_lib_test_shard = "core-b"))]
mod post_commit_startup_recovery_tests;
#[cfg(any(holon_lib_test_shard = "d", holon_lib_test_shard = "core-b"))]
mod quarantine_tests;
#[cfg(any(holon_lib_test_shard = "d", holon_lib_test_shard = "core-b"))]
#[path = "startup_dispatch_tests.rs"]
mod startup_dispatch_tests;
#[cfg(holon_lib_test_shard = "d")]
#[path = "task_result_wake_tests.rs"]
mod task_result_wake_tests;
#[cfg(holon_lib_test_shard = "d")]
#[path = "task_stop_cold_tests.rs"]
mod task_stop_cold_tests;
use std::{
    fs,
    path::Path,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

use async_trait::async_trait;
use chrono::Utc;
use tempfile::tempdir;
use tokio::sync::Notify;

static DELIVERY_CHECKPOINT_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

use crate::{
    config::{provider_registry_for_tests, ControlAuthMode, ModelRouteRef},
    domain::execution_protocol::{
        AdmittedFences, ExecutionAttempt, ExecutionAttemptState, ExecutionBinding, ExecutionOrigin,
        ExecutionPriority, ExecutionProvenance, ExecutionSource, ExecutionSourceIdentity,
        ExecutionTrust,
    },
    provider::{AgentProvider, ProviderTurnRequest, ProviderTurnResponse, StubProvider},
    runtime::RuntimeHandle,
    runtime_db::RuntimeDb,
    storage::AppStorage,
    system::{WorkspaceAccessMode, WorkspaceProjectionKind},
    types::{
        AgentDeletionMode, AgentDeletionPhase, AgentDeletionStatus, AgentKind,
        AgentLifecycleDisposition, AgentMessageSendRequest, AgentOwnership, AgentProfilePreset,
        AgentRegistryStatus, AgentStatus, AgentVisibility, AuthorityClass, BriefKind, BriefRecord,
        ChildAgentWorkspaceMode, ControlAction, DeliverySummaryRecord, InvokeAgentRequest,
        InvokeAgentTarget, MessageBody, MessageEnvelope, MessageKind, MessageOrigin, Priority,
        QueueEntryRecord, QueueEntryStatus, RuntimeFailurePhase, RuntimeFailureSummary, TaskKind,
        TaskRecord, TaskRecoverySpec, TaskStatus, TimerRecord, TimerStatus, TurnTerminalKind,
        TurnTerminalRecord, WaitConditionKind, WaitConditionRecord, WaitConditionStatus,
        WakeSource, WorkItemRecord, WorkItemState, ACTOR_INVOCATION_TASK_KIND,
        AGENT_MESSAGE_WAIT_TASK_KIND,
    },
};

use super::*;

// Include these groups in this module so shared fixtures remain private and
// existing `host::tests::*` test names and filters keep working.
include!("fixtures.rs");
include!("startup_execution_recovery_tests.rs");
include!("config_reload_and_prompt_tests.rs");
include!("invocation_fixtures.rs");
include!("agent_registry_and_creation_tests.rs");
include!("agent_invocation_tests.rs");
include!("agent_message_wait_tests.rs");
include!("agent_bootstrap_and_lineage_tests.rs");
include!("supervised_child_recovery_tests.rs");
include!("runtime_construction_tests.rs");
include!("supervised_invocation_monitor_tests.rs");
include!("runtime_lifecycle_tests.rs");
#[cfg(holon_lib_test_shard = "d")]
mod restart_review_tests;
include!("bootstrap_inactive_queue_recovery_tests.rs");
#[cfg(holon_lib_test_shard = "d")]
#[path = "agent_deletion_repair_tests.rs"]
mod agent_deletion_repair_tests;
include!("deletion_coordinator_tests.rs");
include!("retirement_and_reminder_tests.rs");
#[cfg(holon_lib_test_shard = "d")]
mod deletion_decoupling_5602_tests;
#[cfg(holon_lib_test_shard = "d")]
mod force_delete_tests;
#[cfg(holon_lib_test_shard = "d")]
mod unversioned_workspace_recovery_tests;
#[cfg(holon_lib_test_shard = "d")]
mod workspace_handoff_conflict_tests;
#[cfg(holon_lib_test_shard = "d")]
mod workspace_occupancy_reverify_tests;
#[cfg(holon_lib_test_shard = "d")]
mod workspace_resume_tests;
include!("parent_cleanup_and_deletion_policy_tests.rs");
include!("legacy_residue_and_deletion_recovery_tests.rs");
include!("identity_reincarnation_and_cleanup_tests.rs");
include!("startup_owner_discovery_tests.rs");

#[cfg(holon_lib_test_shard = "d")]
#[path = "task_stop_phase_tests.rs"]
mod task_stop_phase_tests;

#[cfg(holon_lib_test_shard = "d")]
#[path = "message_wait_deletion_tests.rs"]
mod message_wait_deletion_tests;
#[cfg(holon_lib_test_shard = "d")]
#[path = "task_stop_supervisor_tests.rs"]
mod task_stop_supervisor_tests;

#[cfg(holon_lib_test_shard = "d")]
#[path = "cleanup_repair_tests.rs"]
mod cleanup_repair_tests;
