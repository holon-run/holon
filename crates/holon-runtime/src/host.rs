mod agent_activation;
mod agent_bootstrap;
mod agent_creation;
mod agent_deletion;
mod force_delete;
#[cfg(any(test, feature = "http-test-support"))]
pub use agent_deletion::{
    DeletionCoordinatorPhaseHook, ParentDeletionAdmissionHook, PublicDeletionTestHook,
};
mod agent_promotion;
pub use agent_promotion::PromoteAgentResult;
pub use force_delete::ForceDeleteSubmitOptions;
mod agent_ingress;
mod agent_invocation;
pub(crate) mod agent_list_queries;
pub(crate) mod roster_attention;
pub use agent_list_queries::{SubagentFilter, SubagentListItemData, SubagentListPageData};
mod agent_messages;
mod agent_queries;
pub use agent_queries::AgentSkillDiscoveryContext;
pub(crate) use agent_queries::{
    is_persistent_independent_from_axes, is_persistent_independent_identity,
};
mod bridge;
pub(crate) use bridge::RuntimeHostUnavailable;
mod configuration;
mod disk_monitor;
mod external_mutations;
pub(crate) use external_mutations::ExternalMutationWorkerStopped;
mod host_init;
pub use host_init::PreparedRuntimeStorage;
mod host_registry_ops;
mod inbox_ledger;
mod inbox_prune;
mod invocation_evidence;
mod memory_indexer;
mod private_agents;
mod prompt_preview;
mod runtime_db_retention;
mod runtime_failure_recovery;
mod runtime_lifecycle;
mod runtime_loop_exit;
mod session_activity;
mod startup_recovery;
pub(crate) use runtime_loop_exit::JoinedRuntimeLoopExit;
mod scoped_projection;
pub use scoped_projection::StateReadStage;
#[path = "host/task_stop_original.rs"]
mod task_stop_original;
pub(crate) use task_stop_original::OriginalTaskStopMetadataRead;
mod agent_list_read;
mod cold_summary;
mod observer_read;
pub use observer_read::{
    observer_hint_bytes, observer_json_bytes, observer_json_bytes_with_sources,
};
mod child_monitor_binding;
mod child_task_producer;
#[cfg(holon_lib_test_shard = "d")]
#[cfg(test)]
#[path = "host/child_task_summaries_read_tests.rs"]
mod child_task_summaries_read_tests;
mod cold_scheduling;
mod event_read;
mod inbox_wake;
pub use agent_list_read::{
    AgentListFilter, OwnedAgentListEntry, OwnedAgentListRead, OwnedAgentTreeRead,
};
pub use event_read::{EventPageTarget, OwnedEventPageRead};
mod command_task_producer;
pub(crate) mod context_resources;
mod input_evidence;
#[path = "host/child_task_spawn.rs"]
mod original_child_spawn;
mod quarantine;
pub use quarantine::AgentQuarantined;
pub(crate) mod resource_writes;
mod startup_dispatch;
pub use startup_dispatch::StartupDispatchCompletion;
mod startup_dispatch_memory;
mod task_monitor_read;
#[cfg(holon_lib_test_shard = "d")]
#[cfg(test)]
mod task_monitor_read_tests;
#[cfg(holon_lib_test_shard = "d")]
#[cfg(test)]
mod task_observability_tests;
pub(crate) mod task_result_wake;
mod task_status_metadata;
mod task_stop_phases;
pub(crate) use task_result_wake::TaskResultWakeTarget;
mod task_stop_worktree;
pub(crate) use task_stop_worktree::TaskStopWorktreeCleanupObserved;
mod task_stop_supervisor;

#[cfg(test)]
use crate::types::TaskKind;

use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    fs,
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering},
        Arc, Mutex, Weak,
    },
    time::Duration,
};

#[cfg(test)]
use crate::runtime_db::agent_list::AgentListPostureRow;
#[cfg(test)]
use crate::types::ExternalTriggerStatus;
use anyhow::{anyhow, bail, Context, Result};
use chrono::Utc;
use serde_json::{json, Value};
use tokio::{
    sync::{mpsc, oneshot, watch, Mutex as AsyncMutex, Notify, RwLock},
    task::{spawn_blocking, JoinHandle, JoinSet},
};
use tokio_util::sync::CancellationToken;
use tracing::{instrument::WithSubscriber, warn};

use crate::{
    agent_memory::load_agent_memory,
    agent_template::{
        discover_agent_templates_catalog, ensure_agent_home_agents_md_from_builtin_template,
        ensure_agent_home_agents_md_from_template_with_catalog,
        ensure_agent_home_agents_md_from_template_with_home,
        ensure_agent_home_agents_md_without_template_with_home, ensure_agent_home_layout,
        initialize_agent_home_from_template_with_catalog,
        initialize_agent_home_without_template_with_home, template_provenance_path,
        TemplateProvenanceRecord, DEFAULT_AGENT_TEMPLATE_ID,
    },
    agents_md::load_agents_md_for_agent,
    callbacks::hash_callback_token,
    config::{AppConfig, RuntimeModelCatalog},
    context::ContextConfig,
    host_registry::{RuntimeRegistry, WorkspaceCleanupLeaseGuard},
    ids,
    prompt::EffectivePrompt,
    provider::{build_provider_from_config, AgentProvider, BootstrapProvider},
    runtime::{
        mutation_owner::{
            IdentityMutationFacts, KnownCommit, MutationOwner, MutationOwnerError,
            MutationOwnerRegistry, MutationReservation,
        },
        InitialWorkspaceBinding, LightweightAgentStateProjection, RuntimeHandle,
        SchedulerRepairInspection,
    },
    runtime_db::{
        agent_relations::{independent_creation_records, supervised_creation_records},
        RuntimeDb,
    },
    runtime_error::{describe_runtime_error, RuntimeError},
    skills::{
        effective_skill_root_registrations, skills_runtime_view_from_catalog, SkillVisibility,
        SkillsRegistry,
    },
    storage::{AppStorage, EventBus, PublishedAuditEvent},
    system::{
        ExecutionProfile, ExecutionScopeKind, ExecutionSnapshot, HostLocalBoundary,
        WorkspaceAccessMode,
    },
    tool::{apply_patch::ApplyPatchSurface, ToolError, ToolRegistry},
    types::{
        normalize_agent_name, AdmissionContext, AgentBootstrapDesiredState,
        AgentBootstrapInitialMessage, AgentBootstrapRecord, AgentBootstrapStatus,
        AgentBootstrapStep, AgentBootstrapStepStatus, AgentBootstrapSummary,
        AgentBootstrapWorkspaceState, AgentCanonicalDurability, AgentCreateReceipt,
        AgentCreateResult, AgentCreateStage, AgentDeletionAbandonCleanup, AgentDeletionJob,
        AgentDeletionResolution, AgentDeletionStatus, AgentDetail, AgentDurability,
        AgentIdentityRecord, AgentIdentityView, AgentKind, AgentLifecycleHint, AgentListEntry,
        AgentMessageCallerContext, AgentMessageDeliveryOutcome, AgentMessageDeliveryReceipt,
        AgentMessageDeliveryRejectionCode, AgentMessageDeliveryState, AgentMessagePrincipalKind,
        AgentMessageSendRequest, AgentModelResolution, AgentModelResolutionStatus, AgentOwnership,
        AgentProfilePreset, AgentRegistryStatus, AgentState, AgentStatus, AgentSummary,
        AgentSupervisionState, AgentTokenUsageSummary, AgentTreeNode, AgentTreeProjection,
        AgentVisibility, AuthorityClass, ChildAgentSummary, CreateAgentRequest,
        ExternalTriggerRecord, LoadedAgentsMdView, MessageBody, MessageDeliverySurface,
        MessageEnvelope, MessageKind, MessageOrigin, OperatorNotificationRecord, Priority,
        QueueEntryStatus, RuntimeFailureSummary, TaskRecord, TaskStatus, TokenUsage,
        TranscriptEntry, TranscriptEntryKind, WaitConditionStatus, WaitConditionSummary,
        WakeSource, WorkspaceEntry, WorkspaceOccupancyRecord,
    },
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicAgentActivitySnapshot {
    pub agent_id: String,
    pub status: AgentStatus,
    pub active_task_count: usize,
    pub last_runtime_failure: Option<RuntimeFailureSummary>,
}

/// Host-level roster snapshot data assembled from one committed read view.
/// The HTTP layer maps this onto the wire `AgentRosterSnapshot` contract.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentRosterSnapshotData {
    pub runtime_id: String,
    pub event_log_epoch: String,
    pub visibility_policy_generation: u64,
    pub agents: Vec<AgentRosterEntryData>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AgentRosterEntryData {
    pub agent: AgentListEntry,
    pub event_head_seq: u64,
    pub oldest_retained_seq: u64,
    pub latest_brief: Option<AgentRosterLatestBriefData>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AgentRosterLatestBriefData {
    pub brief_id: String,
    pub created_event_seq: Option<u64>,
    pub created_at: chrono::DateTime<Utc>,
    pub preview: String,
}

/// Host-level per-Agent projection snapshot data assembled from one
/// committed read view. The HTTP layer maps this onto the wire
/// `AgentProjectionSnapshot` contract.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentProjectionSnapshotData {
    pub runtime_id: String,
    pub event_log_epoch: String,
    pub visibility_policy_generation: u64,
    pub agent_id: String,
    /// Consistency boundary: equals the per-Agent committed event head of
    /// the same read view, because every display-affecting event family
    /// commits its canonical record no later than its event.
    pub snapshot_through_seq: u64,
    pub event_head_seq: u64,
    pub oldest_retained_seq: u64,
    pub agent: AgentListEntry,
    pub canonical_relations: crate::types::AgentCanonicalRelationsProjection,
    pub current_work_item: Option<AgentWorkItemAnchorData>,
    pub conversation: ConversationRevisionAnchorsData,
    pub latest_brief: Option<AgentRosterLatestBriefData>,
    /// Records referenced by the projection and resolvable through the
    /// per-family batch record APIs. Tombstones stay empty in v1: no
    /// durable per-record deletion ledger exists for these families yet,
    /// and absence is represented by the null anchors above.
    pub hydration_references: Vec<AgentHydrationReferenceData>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AgentWorkItemAnchorData {
    pub work_item_id: String,
    pub state: crate::types::WorkItemState,
    pub plan_status: crate::types::WorkItemPlanStatus,
    pub revision: u64,
    pub updated_at: chrono::DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ConversationRevisionAnchorsData {
    pub latest_message_id: Option<String>,
    pub latest_transcript_entry_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AgentHydrationReferenceData {
    pub record_kind: ObserverSyncRecordKindData,
    pub record_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObserverSyncRecordKindData {
    Message,
    Brief,
    TranscriptEntry,
}

pub fn projection_hydration_references(
    message_id: Option<&str>,
    transcript_entry_id: Option<&str>,
    brief_id: Option<&str>,
) -> Result<Vec<AgentHydrationReferenceData>> {
    let anchors = [
        (ObserverSyncRecordKindData::Message, message_id),
        (
            ObserverSyncRecordKindData::TranscriptEntry,
            transcript_entry_id,
        ),
        (ObserverSyncRecordKindData::Brief, brief_id),
    ];
    let count = anchors.iter().filter(|(_, id)| id.is_some()).count();
    let mut references = Vec::new();
    if count == 0 {
        return Ok(references);
    }
    references.try_reserve_exact(count)?;
    for (record_kind, record_id) in anchors {
        if let Some(record_id) = record_id {
            references.push(AgentHydrationReferenceData {
                record_kind,
                record_id: record_id.to_owned(),
            });
        }
    }
    Ok(references)
}

pub const LATEST_BRIEF_PREVIEW_MAX_UTF8_BYTES: usize = 512;

/// Bounds a stored Brief preview to the roster contract's UTF-8 byte limit,
/// cutting on a char boundary so the value stays valid UTF-8.
fn brief_preview(preview: Option<String>) -> String {
    const MAX_UTF8_BYTES: usize = LATEST_BRIEF_PREVIEW_MAX_UTF8_BYTES;
    let mut text = preview.unwrap_or_default();
    let mut end = text.len().min(MAX_UTF8_BYTES);
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    // Keep the admitted SQL allocation, including its capacity, on the
    // snapshot's existing holder instead of allocating a second preview.
    text.truncate(end);
    text
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentStateProjectionSource {
    Loaded,
    Storage,
}

impl AgentStateProjectionSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Loaded => "loaded",
            Self::Storage => "storage",
        }
    }
}

pub struct AgentStateReadProjection {
    pub observation: Option<crate::types::AgentListObservation>,
    pub waits: Vec<crate::types::WaitConditionRecord>,
    pub source: AgentStateProjectionSource,
    pub agent: LightweightAgentStateProjection,
    pub tasks: Vec<TaskRecord>,
    pub timers: Vec<crate::runtime::TimerRecordLoan>,
    pub active_work_item_count: usize,
    pub active_timer_count: usize,
    pub external_triggers: Vec<crate::runtime::ExternalTriggerRecordLoan>,
    pub material: crate::runtime::StateProjectionMaterial,
}

#[derive(Clone)]
pub struct RuntimeHost {
    pub(crate) inner: Arc<HostInner>,
}

pub(crate) const TEMP_AGENT_PREFIX: &str = "tmp_";
const TEMP_RUN_AGENT_PREFIX: &str = "tmp_run_";
// Historical children were generated with the `tmp_child_` prefix; those ids
// stay valid, only newly created subagents use `subagent_`.
const SUBAGENT_AGENT_PREFIX: &str = "subagent_";
// Give runtime loops a short cleanup window while keeping daemon stop bounded.
#[cfg(not(test))]
const HOST_SHUTDOWN_GRACE: Duration = Duration::from_secs(3);
#[cfg(test)]
const HOST_SHUTDOWN_GRACE: Duration = Duration::from_millis(50);
#[cfg_attr(test, allow(dead_code))]
const PRODUCTION_RUNTIME_RECOVERY_BACKOFF: &[Duration] = &[
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(10),
    Duration::from_secs(30),
    Duration::from_secs(60),
];
#[cfg(not(test))]
const RUNTIME_RECOVERY_BACKOFF: &[Duration] = PRODUCTION_RUNTIME_RECOVERY_BACKOFF;
#[cfg(test)]
const RUNTIME_RECOVERY_BACKOFF: &[Duration] = &[
    Duration::from_millis(10),
    Duration::from_millis(20),
    Duration::from_millis(50),
];

#[derive(Debug)]
pub enum PublicAgentError {
    NotFound {
        agent_id: String,
    },
    Deleting {
        agent_id: String,
    },
    Deleted {
        agent_id: String,
    },
    DeleteForbidden {
        agent_id: String,
        reason: String,
    },
    IrreversibleCleanupStarted {
        agent_id: String,
        deletion_id: String,
        phase: crate::types::AgentDeletionPhase,
    },
    StaleRepairEvidence {
        agent_id: String,
        reason: String,
    },
    DeletionRepairBlocked {
        agent_id: String,
        blockers: Vec<String>,
        reason: String,
    },
    RenameForbidden {
        agent_id: String,
        reason: String,
    },
    PromoteForbidden {
        agent_id: String,
        reason: String,
    },
    PromoteBlocked {
        agent_id: String,
        blocker: String,
        reason: String,
    },
    InvalidName {
        agent_id: String,
        reason: String,
    },
    Private {
        agent_id: String,
    },
    Stopped {
        agent_id: String,
    },
    ShuttingDown,
    Runtime(anyhow::Error),
}

impl std::fmt::Display for PublicAgentError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound { agent_id } => write!(
                f,
                "agent {agent_id} not found; create it first with 'holon agent create {agent_id}'"
            ),
            Self::Deleting { agent_id } => write!(f, "agent {} is being deleted", agent_id),
            Self::Deleted { agent_id } => write!(f, "agent {} was deleted", agent_id),
            Self::DeleteForbidden { agent_id, reason } => {
                write!(f, "agent {} cannot be deleted: {}", agent_id, reason)
            }
            Self::IrreversibleCleanupStarted {
                agent_id,
                deletion_id,
                phase,
            } => write!(f, "agent {agent_id} deletion {deletion_id} crossed the irreversible cleanup boundary at phase {phase:?}; abandon is rejected"),
            Self::StaleRepairEvidence { agent_id, reason } => {
                write!(f, "deletion repair evidence for agent {agent_id} is stale: {reason}")
            }
            Self::DeletionRepairBlocked {
                agent_id,
                blockers,
                reason,
            } => write!(f, "deletion repair for agent {agent_id} is blocked ({blockers:?}): {reason}"),
            Self::RenameForbidden { agent_id, reason } => {
                write!(f, "agent {} cannot be renamed: {}", agent_id, reason)
            }
            Self::PromoteForbidden { agent_id, reason } => {
                write!(f, "agent {} cannot be promoted: {}", agent_id, reason)
            }
            Self::PromoteBlocked {
                agent_id,
                blocker,
                reason,
            } => write!(
                f,
                "agent {} cannot be promoted right now ({}): {}",
                agent_id, blocker, reason
            ),
            Self::InvalidName { agent_id, reason } => {
                write!(f, "agent {} has an invalid name: {}", agent_id, reason)
            }
            Self::Private { agent_id } => write!(f, "agent {} is private", agent_id),
            Self::Stopped { agent_id } => {
                write!(f, "agent {} is stopped; start first", agent_id)
            }
            Self::ShuttingDown => write!(f, "runtime is shutting down"),
            Self::Runtime(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for PublicAgentError {}

pub(crate) struct HostInner {
    registry: RuntimeRegistry,
    runtime_db: RuntimeDb,
    roster_attention: roster_attention::RosterAttention,
    inbox: Arc<AsyncMutex<Option<holon_inbox::InboxStore>>>,
    inbox_pruner: inbox_prune::InboxPruner,
    pub(crate) inbox_wake_notify: Arc<Notify>,
    pub(crate) inbox_wake_token: CancellationToken,
    pub(crate) inbox_wake_handle: Mutex<Option<JoinHandle<()>>>,
    pub(crate) mcp_host: crate::mcp::McpHostState,
    session_activity: Arc<crate::authentication::activity::SessionActivity>,
    session_activity_token: CancellationToken,
    session_activity_handle: Mutex<Option<JoinHandle<()>>>,
    event_bus: EventBus,
    memory_index_notify: Arc<Notify>,
    daemon_indexer_token: CancellationToken,
    daemon_indexer_handle: Mutex<Option<JoinHandle<()>>>,
    daemon_retention_token: CancellationToken,
    daemon_retention_handle: Mutex<Option<JoinHandle<()>>>,
    pub(crate) daemon_deletion_token: CancellationToken,
    pub(crate) deletion_worker_epoch: String,
    pub(crate) daemon_deletion_notify: Arc<Notify>,
    pub(crate) daemon_deletion_handle: Mutex<Option<JoinHandle<()>>>,
    pub(crate) agent_home_cleanup_lock: AsyncMutex<()>,
    pub(crate) deletion_commands: std::sync::Mutex<
        std::collections::BTreeMap<String, crate::runtime::force_delete_gate::DeletionCommand>,
    >,
    runtime_db_maintenance_lock: Mutex<Option<crate::runtime_db::RuntimeDbLock>>,
    startup_recovery_report: Mutex<startup_dispatch_memory::RetainedStartupRecoveryReport>,
    startup_dispatch: startup_dispatch::StartupDispatch,
    /// Shared startup progress tracker installed by the listen-first serve
    /// path (#4713); recovery publishes candidate counters through it.
    startup_progress: std::sync::RwLock<Option<crate::daemon::RuntimeStartupProgressTracker>>,
    task_stop_supervisor: task_stop_supervisor::TaskStopSupervisor,
    skills_registry: Arc<RwLock<SkillsRegistry>>,
    context_resources: Arc<context_resources::ContextResources>,
    static_provider: Mutex<Option<Arc<dyn AgentProvider>>>,
    acp_model_refresh: crate::runtime::acp_model::AcpModelRefreshCoordinator,
    acp_model_cache: Arc<crate::runtime::acp_model_cache::AcpModelDiscoveryCache>,
    workspace_state_git_cache: Arc<crate::runtime::workspace_git_cache::WorkspaceStateGitCache>,
    // The smoke probe spans multiple turns even when the host reclaims and
    // replaces the agent's runtime between them.
    #[cfg(all(test, holon_lib_test_shard = "a"))]
    pub(crate) acp_smoke: Mutex<Option<crate::runtime::AcpSmokeObservation>>,
    #[cfg(test)]
    spawn_child_error: Mutex<Option<anyhow::Error>>,
    #[cfg(test)]
    pub(crate) spawn_child_fault: Mutex<Option<SpawnChildFaultForTest>>,
    #[cfg(test)]
    runtime_constructor_gate: Mutex<
        Option<(
            tokio::sync::oneshot::Sender<String>,
            std::sync::mpsc::Receiver<()>,
        )>,
    >,
    #[cfg(test)]
    clock_recovery_dispatch_gates: Mutex<BTreeMap<String, Arc<tokio::sync::Semaphore>>>,
    #[cfg(test)]
    bootstrap_inactive_queue_before_commit_hooks:
        Mutex<BTreeMap<String, crate::runtime::BootstrapInactiveQueueBeforeCommitHook>>,
    #[cfg(test)]
    startup_recovery_agent_timeout_override: Mutex<Option<std::time::Duration>>,
    #[cfg(any(
        all(test, any(holon_lib_test_shard = "d", holon_lib_test_shard = "core-b")),
        feature = "http-test-support"
    ))]
    test_constructor_outcomes: Mutex<BTreeMap<String, anyhow::Error>>,
    #[cfg(any(test, feature = "http-test-support"))]
    post_commit_fault_hooks: Mutex<
        BTreeMap<
            String,
            crate::runtime::state_mutation::committed_publication::PostCommitFaultHooks,
        >,
    >,
    #[cfg(any(test, feature = "http-test-support"))]
    post_commit_quarantine_fencing_faults: Mutex<BTreeMap<String, String>>,
    #[cfg(any(test, feature = "http-test-support"))]
    runtime_bootstrap_hold_gates: Mutex<BTreeMap<String, Arc<BootstrapHoldGate>>>,
    bootstrap_provider_active: AtomicBool,
    bootstrap_ready_notify: Notify,
    runtimes: RwLock<HostRuntimeRegistry>,
    shutdown_operation: Mutex<Option<HostShutdownOperation>>,
    mutation_owners: MutationOwnerRegistry,
    input_evidence_budget: crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
    external_mutation_tasks: Mutex<Vec<JoinHandle<()>>>,
    #[cfg(test)]
    external_publication_fault: AtomicBool,
    #[cfg(test)]
    startup_cold_publication_error: AtomicBool,
    #[cfg(any(test, feature = "http-test-support"))]
    parent_deletion_admission_hook: Mutex<Option<Arc<agent_deletion::ParentDeletionAdmissionHook>>>,
    #[cfg(any(test, feature = "http-test-support"))]
    public_deletion_test_hook: Mutex<Option<Arc<agent_deletion::PublicDeletionTestHook>>>,
    #[cfg(any(test, feature = "http-test-support"))]
    deletion_coordinator_phase_hook:
        Mutex<Option<Arc<agent_deletion::DeletionCoordinatorPhaseHook>>>,
    #[cfg(any(test, feature = "http-test-support"))]
    promote_before_commit_fault: AtomicBool,
    #[cfg(any(test, feature = "http-test-support"))]
    force_delete_fail_audit_once: std::sync::atomic::AtomicBool,
    #[cfg(any(test, feature = "http-test-support"))]
    detail_native_model_summary_fault: Mutex<Option<String>>,
    runtime_recovery_tx: mpsc::UnboundedSender<RuntimeRecoveryNotice>,
    runtime_recovery_rx: Mutex<Option<mpsc::UnboundedReceiver<RuntimeRecoveryNotice>>>,
    runtime_recovery_token: CancellationToken,
    runtime_recovery_handle: Mutex<Option<JoinHandle<()>>>,
    task_result_wakes: std::sync::Mutex<std::collections::VecDeque<TaskResultWakeTarget>>,
    task_result_wake_notify: Notify,
    task_result_wake_token: CancellationToken,
    task_result_wake_coordinator: Mutex<Option<JoinHandle<()>>>,
    config_reload_requested_generation: AtomicU64,
    config_reload_completed_generation: AtomicU64,
    config_reload_state: AtomicU8,
    config_reload_last_error: Mutex<Option<String>>,
    config_reload_closed: AtomicBool,
    config_reload_token: CancellationToken,
    config_reload_handle: Mutex<Option<JoinHandle<()>>>,
    config_reload_notify: Notify,
    bootstrap_locks: Mutex<HashMap<String, Arc<AsyncMutex<()>>>>,
    bootstrap_handoff_lock: AsyncMutex<()>,
    cold_activation_gates: Mutex<HashMap<String, Weak<AsyncMutex<()>>>>,
    // Background bootstrap reconciles in flight, keyed by agent id. Presence
    // of the key means a reconcile task is running; it drains and removes the
    // waiters when the reconcile finishes.
    bootstrap_reconcile_waiters: Mutex<
        HashMap<String, Vec<tokio::sync::oneshot::Sender<Result<AgentBootstrapRecord, String>>>>,
    >,
    runtime_operations: Mutex<HostRuntimeOperations>,
    runtime_operations_token: CancellationToken,
    runtime_shutdown_lock: AsyncMutex<()>,
}

struct HostRuntimeOperations {
    closing: bool,
    tasks: JoinSet<()>,
}

struct PendingTemporaryRuntime {
    spawned: Arc<Mutex<Option<(String, RuntimeHandle, JoinHandle<()>)>>>,
    // Dropping the result wakes its already tracked cleanup, without spawning.
    _handoff: tokio::sync::oneshot::Sender<()>,
}

// Minted only inside the Host-owned startup worker after admission. Shutdown
// drains that worker before releasing its lease; Closing cannot revoke it.
struct AcceptedStartupRecovery {
    host: std::sync::Weak<HostInner>,
}

impl AcceptedStartupRecovery {
    fn permits_closing(&self, host: &RuntimeHost) -> bool {
        self.host
            .upgrade()
            .is_some_and(|inner| Arc::ptr_eq(&inner, &host.inner))
    }
}

const CONFIG_RELOAD_IDLE: u8 = 0;
const CONFIG_RELOAD_APPLYING: u8 = 1;
const CONFIG_RELOAD_COMPLETED: u8 = 2;
const CONFIG_RELOAD_FAILED: u8 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigReloadState {
    Idle,
    Applying,
    Completed,
    Failed,
}

impl ConfigReloadState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Applying => "applying",
            Self::Completed => "completed",
            Self::Failed => "failed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigReloadStatus {
    pub requested_generation: u64,
    pub completed_generation: u64,
    pub state: ConfigReloadState,
    pub last_error: Option<String>,
}

struct AgentEntry {
    runtime: RuntimeHandle,
    task: JoinHandle<()>,
    phase: watch::Receiver<AgentRuntimePhase>,
    generation: u64,
    quarantine_retry_pending: bool,
    idle_observation: Option<IdleRuntimeObservation>,
}

struct TemporaryRuntimeEntry {
    runtime: RuntimeHandle,
    abort: tokio::task::AbortHandle,
    phase: watch::Receiver<AgentRuntimePhase>,
}

struct IdleRuntimeObservation {
    evidence: String,
    since: std::time::Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AgentRuntimePhase {
    Bootstrapping,
    Running,
    FailedCleaning,
    Terminated,
}

impl AgentEntry {
    fn accepts_host_access(&self) -> bool {
        self.accepts_activation(RuntimeActivationReason::OperatorControl)
    }

    fn accepts_activation(&self, reason: RuntimeActivationReason) -> bool {
        (!self.quarantine_retry_pending
            || reason == RuntimeActivationReason::OperatorQuarantineRetry)
            && !self.task.is_finished()
            && self.runtime.accepts_execution_admission()
            && !self.runtime.bootstrap_failed()
            && matches!(
                *self.phase.borrow(),
                AgentRuntimePhase::Bootstrapping | AgentRuntimePhase::Running
            )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HostRuntimePhase {
    Open,
    Closing,
    Closed,
}

struct ConstructingRuntimeSlot {
    incarnation: u64,
    generation: u64,
    admission_closed: Arc<AtomicBool>,
    completed: watch::Receiver<bool>,
}

struct ConstructingSlotSignal(watch::Sender<bool>);

impl ConstructingSlotSignal {
    fn new() -> (Self, watch::Receiver<bool>) {
        let (tx, rx) = watch::channel(false);
        (Self(tx), rx)
    }
}

impl Drop for ConstructingSlotSignal {
    fn drop(&mut self) {
        self.0.send_replace(true);
    }
}

struct HostRuntimeRegistry {
    phase: HostRuntimePhase,
    ever_activated: bool,
    agents: BTreeMap<String, AgentEntry>,
    constructing: BTreeMap<String, ConstructingRuntimeSlot>,
    // Keep exact installation targets visible until their retirement drain ends.
    unloading_mutations: BTreeMap<u64, RuntimeHandle>,
    unloading_exits: BTreeMap<u64, (tokio::task::AbortHandle, watch::Receiver<AgentRuntimePhase>)>,
    temporary_runtimes: BTreeMap<String, TemporaryRuntimeEntry>,
    next_generation: u64,
    recovering: HashMap<String, RuntimeRecoveryClaim>,
    quarantines: quarantine::AgentQuarantines,
}

impl HostRuntimeRegistry {
    fn has_live_or_constructing(&self, agent_id: &str) -> bool {
        self.agents.contains_key(agent_id) || self.constructing.contains_key(agent_id)
    }
}

type HostShutdownResult = std::result::Result<(), HostShutdownFailure>;

struct HostShutdownOperation {
    completion: watch::Receiver<Option<HostShutdownResult>>,
    // The Host owns shutdown; callers only wait for its shared completion.
    _worker: JoinHandle<()>,
}

#[derive(Debug, Clone)]
struct HostShutdownFailure(Arc<anyhow::Error>);

impl HostShutdownFailure {
    fn new(error: anyhow::Error) -> Self {
        Self(Arc::new(
            holon_storage::persistence::preserve_for_foreign_source(error),
        ))
    }
}

impl std::fmt::Display for HostShutdownFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}", self.0)
    }
}

impl std::error::Error for HostShutdownFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.0.as_ref().as_ref())
    }
}

#[derive(Debug, Clone)]
struct RuntimeRecoveryClaim {
    generation: u64,
    retryable: bool,
    notify: Arc<Notify>,
}

#[derive(Debug)]
struct RuntimeRecoveryNotice {
    agent_id: String,
    generation: u64,
    retryable: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum RuntimeActivationReason {
    SchedulerDispatch,
    OperatorControl,
    OperatorQuarantineRetry,
    ExternalIngress,
    Wake,
    StartupRecovery,
    AgentLifecycle,
    ChildSupervision,
}

impl RuntimeActivationReason {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::SchedulerDispatch => "scheduler_dispatch",
            Self::OperatorControl => "operator_control",
            Self::OperatorQuarantineRetry => "operator_quarantine_retry",
            Self::ExternalIngress => "external_ingress",
            Self::Wake => "wake",
            Self::StartupRecovery => "startup_recovery",
            Self::AgentLifecycle => "agent_lifecycle",
            Self::ChildSupervision => "child_supervision",
        }
    }
}

#[derive(Debug)]
struct RuntimeAdmissionClosed;

impl std::fmt::Display for RuntimeAdmissionClosed {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("runtime is shutting down")
    }
}

impl std::error::Error for RuntimeAdmissionClosed {}

fn execution_driver_from_task_detail(
    task: &TaskRecord,
) -> Option<crate::types::AgentExecutionDriver> {
    let value = task.detail.as_ref()?.get("execution_driver")?;
    serde_json::from_value(value.clone()).ok()
}

fn stopped_unloaded_agent(agent_id: &str) -> AgentState {
    let mut agent = AgentState::new(agent_id.to_string());
    agent.status = AgentStatus::Stopped;
    agent
}

fn try_stopped_unloaded_agent(agent_id: &str) -> Result<AgentState> {
    Ok(stopped_unloaded_agent(agent_id))
}

fn skill_visibility(identity: &AgentIdentityView) -> SkillVisibility {
    if identity.kind == AgentKind::Default {
        SkillVisibility::DefaultAgent
    } else {
        SkillVisibility::NonDefaultAgent
    }
}

#[derive(Clone)]
pub(crate) struct RuntimeHostBridge {
    inner: Weak<HostInner>,
    // Only the Host constructor supplies authoritative claim attribution.
    owner_activation: Option<(RuntimeActivationReason, u64)>,
}

impl RuntimeHostBridge {
    pub(crate) fn acp_model_cache(
        &self,
    ) -> Option<Arc<crate::runtime::acp_model_cache::AcpModelDiscoveryCache>> {
        self.inner
            .upgrade()
            .map(|inner| inner.acp_model_cache.clone())
    }

    pub(crate) fn workspace_state_git_cache(
        &self,
    ) -> Option<Arc<crate::runtime::workspace_git_cache::WorkspaceStateGitCache>> {
        self.inner
            .upgrade()
            .map(|inner| inner.workspace_state_git_cache.clone())
    }
}

impl RuntimeHost {
    pub fn acp_model_cache(&self) -> &Arc<crate::runtime::acp_model_cache::AcpModelDiscoveryCache> {
        &self.inner.acp_model_cache
    }

    pub(crate) fn workspace_state_git_cache(
        &self,
    ) -> &Arc<crate::runtime::workspace_git_cache::WorkspaceStateGitCache> {
        &self.inner.workspace_state_git_cache
    }
}

#[derive(Debug, Clone)]
pub(crate) struct ChildTaskSpawn {
    pub child_agent_id: String,
    pub child_turn_baseline: u64,
    pub delivery_id: Option<String>,
    pub task_detail: Value,
}

#[cfg(test)]
#[derive(Debug)]
pub(crate) enum SpawnChildFaultForTest {
    AfterIdentityCreated(anyhow::Error),
    BeforeInitialInputCommit(anyhow::Error),
    AfterInitialInputCommitBeforeReceipt,
}

#[derive(Debug, Clone, thiserror::Error)]
#[error("child task spawn failed after creating agent {child_agent_id}")]
pub(crate) struct ChildTaskSpawnFailure {
    child_agent_id: String,
    child_incarnation: u64,
}

impl ChildTaskSpawnFailure {
    pub(crate) fn child_agent_id(&self) -> &str {
        &self.child_agent_id
    }

    pub(crate) fn child_incarnation(&self) -> u64 {
        self.child_incarnation
    }
}

#[derive(Debug, Clone)]
pub(crate) struct AgentMessageAdmission {
    pub identity: AgentIdentityRecord,
    pub receipt: AgentMessageDeliveryReceipt,
    pub target_turn_baseline: u64,
    pub target_incarnation: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NamedAgentExistingBehavior {
    Reuse,
    Reject,
}

enum NamedAgentPreparation {
    Ready(AgentIdentityRecord, bool),
    Reincarnate(AgentIdentityRecord),
}

#[derive(Debug, Clone, Copy)]
enum AgentBootstrapStepKind {
    Template,
    Runtime,
    Workspace,
    Model,
    InitialMessage,
}

fn agent_bootstrap_step_mut(
    bootstrap: &mut AgentBootstrapRecord,
    kind: AgentBootstrapStepKind,
) -> &mut AgentBootstrapStep {
    match kind {
        AgentBootstrapStepKind::Template => &mut bootstrap.template,
        AgentBootstrapStepKind::Runtime => &mut bootstrap.runtime,
        AgentBootstrapStepKind::Workspace => &mut bootstrap.workspace,
        AgentBootstrapStepKind::Model => &mut bootstrap.model,
        AgentBootstrapStepKind::InitialMessage => &mut bootstrap.initial_message,
    }
}

fn bounded_bootstrap_error(error: &anyhow::Error) -> String {
    const MAX_CHARS: usize = 512;
    let summary = error.to_string();
    if summary.chars().count() <= MAX_CHARS {
        return summary;
    }
    summary.chars().take(MAX_CHARS).collect()
}

/// Default bootstrap initialization message for agents created without an
/// explicit `initial_message` (#2795): a runtime-owned, deterministic-id
/// instruction that makes the new agent run one initialization turn so its
/// conversation has an initial message.
fn default_agent_bootstrap_initial_message(
    bootstrap: &AgentBootstrapRecord,
) -> AgentBootstrapInitialMessage {
    AgentBootstrapInitialMessage {
        message_id: bootstrap.initial_message_id(),
        text: default_agent_bootstrap_initial_message_text(
            bootstrap.desired.initial_response_language.as_deref(),
        ),
        authority_class: AuthorityClass::RuntimeInstruction,
        creator_agent_id: String::new(),
    }
}

/// Shared body of the default bootstrap initialization turn.
const DEFAULT_AGENT_BOOTSTRAP_INITIAL_MESSAGE_BODY: &str =
    "This agent was just created without an initial message. Perform a one-time \
     initialization turn: read your AGENTS.md and template contract, note your \
     installed skills and workspaces, then briefly introduce yourself to the user — \
     your role, what you can do, and a few starter actions. Keep it friendly and \
     concise; do not invent tasks or modify files.";

/// Language guidance used when the creator supplied no response-language hint.
const DEFAULT_AGENT_BOOTSTRAP_LANGUAGE_GUIDANCE: &str = " Choose the user's most likely \
     language from trusted preferences and environment hints such as locale or \
     timezone; adapt if the user replies in another language.";

/// Default bootstrap initialization instruction, optionally shaped by the
/// one-time response-language hint supplied at creation time. The hint only
/// applies to this first reply; it never becomes an agent preference.
fn default_agent_bootstrap_initial_message_text(language: Option<&str>) -> String {
    match language {
        Some(language) => format!(
            "{DEFAULT_AGENT_BOOTSTRAP_INITIAL_MESSAGE_BODY} Respond in {language} for this \
             first reply; adapt if the user replies in another language."
        ),
        None => format!(
            "{DEFAULT_AGENT_BOOTSTRAP_INITIAL_MESSAGE_BODY}{DEFAULT_AGENT_BOOTSTRAP_LANGUAGE_GUIDANCE}"
        ),
    }
}

fn named_agent_already_exists_error(agent_id: &str) -> anyhow::Error {
    anyhow::Error::from(
        ToolError::new(
            "already_exists",
            format!("public named agent {agent_id} already exists"),
        )
        .with_domain(crate::runtime_error::RuntimeErrorDomain::Conflict)
        .with_details(json!({
            "agent_id": agent_id,
            "preset": AgentProfilePreset::PublicNamed,
        }))
        .with_recovery_hint(
            "use an explicit agent invocation or enqueue operation to deliver work to an existing agent",
        ),
    )
}

fn named_agent_deletion_incomplete_error(
    agent_id: &str,
    job: Option<&AgentDeletionJob>,
) -> anyhow::Error {
    let mut details = json!({
        "agent_id": agent_id,
        "preset": AgentProfilePreset::PublicNamed,
    });
    let message = match job {
        Some(job) => {
            details["deletion_id"] = json!(job.deletion_id);
            details["deletion_status"] =
                serde_json::to_value(job.status).unwrap_or(serde_json::Value::Null);
            details["deletion_phase"] =
                serde_json::to_value(job.phase).unwrap_or(serde_json::Value::Null);
            if let Some(last_error) = &job.last_error {
                details["last_error"] = json!(last_error);
            }
            format!(
                "agent {agent_id} has an incomplete deletion (status {:?}); the id cannot be reused until the deletion completes",
                job.status
            )
        }
        None => format!(
            "agent {agent_id} was deleted without a completed deletion job; the id cannot be reused"
        ),
    };
    anyhow::Error::from(
        ToolError::new("deletion_incomplete", message)
            .with_domain(crate::runtime_error::RuntimeErrorDomain::Conflict)
            .with_details(details)
            .with_recovery_hint(
                "inspect the agent delete-status, let the deletion complete or resolve its failure, then retry create",
            ),
    )
}

fn named_agent_cleanup_repair_started_error(
    agent_id: &str,
    job: &AgentDeletionJob,
) -> anyhow::Error {
    anyhow::Error::from(
        ToolError::new(
            "deletion_cleanup_repair_started",
            format!("agent {agent_id} cannot be recreated until cleanup repair completes"),
        )
        .with_domain(crate::runtime_error::RuntimeErrorDomain::Conflict)
        .with_details(json!({
            "agent_id": agent_id,
            "deletion_id": job.deletion_id,
            "deletion_status": job.status,
            "deletion_phase": job.phase,
            "deletion_mode": job.mode,
            "repair_admitted": true,
        }))
        .with_recovery_hint(
            "wait for the cleanup repair to complete, then retry creating the agent",
        )
        .with_retryable(true),
    )
}

fn named_agent_invalid_name_error(agent_id: &str, error: anyhow::Error) -> anyhow::Error {
    anyhow::Error::from(
        ToolError::new("agent_name_invalid", error.to_string())
            .with_domain(crate::runtime_error::RuntimeErrorDomain::Validation)
            .with_details(json!({
                "agent_id": agent_id,
                "preset": AgentProfilePreset::PublicNamed,
            }))
            .with_recovery_hint("choose a valid name for the new public named agent"),
    )
}

fn named_agent_create_failed_error(
    agent_id: &str,
    stage: AgentCreateStage,
    source: anyhow::Error,
) -> anyhow::Error {
    source.context(
        ToolError::new(
            "agent_create_failed",
            format!("failed to create public named agent {agent_id}"),
        )
        .with_details(json!({
            "agent_id": agent_id,
            "preset": AgentProfilePreset::PublicNamed,
            "stage": stage,
        }))
        .with_recovery_hint(
            "inspect the creation stage and retry after correcting the reported failure",
        ),
    )
}

#[derive(Debug, Clone)]
pub(crate) struct ChildTaskTerminalResult {
    pub status: TaskStatus,
    pub text: String,
    pub task_detail: Option<Value>,
}

impl crate::runtime_db::agent_message_delivery::MessageWaitOutcome {
    pub(crate) fn terminal_result(
        &self,
        storage: &AppStorage,
        boundary: i64,
    ) -> Result<ChildTaskTerminalResult> {
        use crate::runtime_db::agent_message_delivery::MessageWaitReply;
        let mut detail = json!({
            "sender_agent_id": self.target_agent_id,
            "recipient_agent_id": self.owner_agent_id,
            "message_wait_after_delivery_rowid": boundary,
            "business_completion": false,
        });
        let text = match &self.reply {
            MessageWaitReply::Explicit {
                delivery_id,
                message_id,
            } => {
                detail["message_wait_satisfied"] = json!(true);
                detail["message_id"] = json!(message_id);
                detail["response_delivery_id"] = json!(delivery_id);
                detail["reply_content_source"] = json!("original_message");
                format!("Agent reply received; see message {message_id} / delivery {delivery_id}.")
            }
            MessageWaitReply::FinalBrief {
                message_id,
                activation_id,
                turn_id,
                brief_id,
            } => {
                let message = storage
                    .read_message_by_id(message_id)?
                    .ok_or_else(|| anyhow!("final-brief reply outbox content is missing"))?;
                let MessageBody::Text { text } = message.body else {
                    return Err(anyhow!("final-brief reply outbox content is invalid"));
                };
                anyhow::ensure!(!text.trim().is_empty(), "final-brief reply outbox is empty");
                detail["message_wait_satisfied"] = json!(true);
                detail["message_id"] = json!(message_id);
                detail["reply_content_source"] = json!("runtime_derived_final_brief");
                detail["reply_source"] = json!({
                    "request_delivery_id": self.request_delivery_id,
                    "activation_id": activation_id, "turn_id": turn_id, "brief_id": brief_id,
                    "outbox_committed_at": self.committed_at,
                });
                text
            }
            MessageWaitReply::ReplyTimeout { deadline_at } => {
                detail["failure_reason"] = json!("reply_timeout");
                detail["reply_timeout"] = json!({
                    "deadline_at": deadline_at, "request_delivery_id": self.request_delivery_id,
                });
                return Ok(ChildTaskTerminalResult {
                    status: TaskStatus::Failed,
                    text: "Agent reply wait expired (reply_timeout); the target is not stopped and the request is not resent.".into(),
                    task_detail: Some(detail),
                });
            }
        };
        Ok(ChildTaskTerminalResult {
            status: TaskStatus::Completed,
            text,
            task_detail: Some(detail),
        })
    }
}

#[derive(Debug, Clone)]
struct InvocationTerminalEvidence {
    status: TaskStatus,
    text: String,
    activation_id: Option<String>,
    turn_id: Option<String>,
    completion_ref: Option<String>,
}

#[derive(Debug, Clone, Copy, serde::Serialize, PartialEq, Eq, thiserror::Error)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ChildInvocationReason {
    #[error("awaiting invocation admission")]
    AwaitingAdmission,
    #[error("awaiting invocation continuation")]
    AwaitingContinuation,
    #[error("missing invocation binding")]
    MissingInvocationBinding,
    #[error("ambiguous invocation binding")]
    AmbiguousInvocationBinding,
    #[error("child identity does not match invocation")]
    IdentityMismatch,
    #[error("source does not match invocation")]
    SourceMismatch,
    #[error("canonical terminal evidence is missing")]
    MissingCanonicalTerminal,
    #[error("execution continuation is ambiguous")]
    AmbiguousContinuation,
    #[error("settled task result has missing or inconsistent continuation evidence")]
    MissingTaskResultContinuation,
    #[error("execution continuation is cyclic or exceeds its bound")]
    CyclicContinuation,
    #[error("terminal result commit failed")]
    MonitorCommitFailed,
    #[error("invocation resolution failed")]
    ResolutionFailed,
}

#[derive(Debug)]
pub(crate) enum ChildInvocationResolution {
    Ready(ChildTaskTerminalResult),
    Pending(ChildInvocationReason),
    RecoveryBlocked(ChildInvocationReason),
}

#[cfg(all(test, any(holon_lib_test_shard = "a", holon_lib_test_shard = "d")))]
#[derive(Default)]
pub(crate) struct InvocationDiagnosticLog(Mutex<Vec<u8>>);

#[cfg(all(test, any(holon_lib_test_shard = "a", holon_lib_test_shard = "d")))]
impl InvocationDiagnosticLog {
    pub(crate) fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

#[cfg(all(test, any(holon_lib_test_shard = "a", holon_lib_test_shard = "d")))]
impl std::io::Write for &InvocationDiagnosticLog {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[derive(Debug, Clone)]
enum InvocationSettlementCursor {
    Attempt(String),
    WorkItem(String),
}

struct InvocationSettlementTraversal {
    pending: Vec<(InvocationSettlementCursor, HashSet<String>)>,
    remaining_steps: usize,
}

// This diagnostic predates the unified model Turn outcome.
fn invocation_model_outcome_diagnostic(
    turn: &crate::domain::execution_protocol::TurnSettlement,
) -> (
    &'static str,
    Option<&crate::domain::execution_protocol::WaitReference>,
) {
    use crate::domain::execution_protocol::{
        TurnFailure, TurnInterruption, TurnOutcome, TurnWorkItemEffect as Effect,
    };
    match (&turn.outcome, &turn.work_item_effect) {
        (TurnOutcome::Completed, Some(Effect::Handoff { .. })) => {
            ("handoff_to_work_item_continue", None)
        }
        (TurnOutcome::Completed, Some(Effect::Continue)) => ("continue", None),
        (TurnOutcome::Completed, Some(Effect::Complete { .. })) => ("complete", None),
        (TurnOutcome::Completed, Some(Effect::Pause { .. })) => ("pause", None),
        (TurnOutcome::Completed, Some(Effect::Yield { .. })) => ("yield", None),
        (TurnOutcome::Completed, _) => ("replied", None),
        (TurnOutcome::Wait { wait }, Some(Effect::Handoff { .. })) => {
            ("handoff_to_work_item_wait", Some(wait))
        }
        (TurnOutcome::Wait { wait }, _) => ("wait", Some(wait)),
        (
            TurnOutcome::Failed {
                failure: TurnFailure::Paused { .. },
            },
            _,
        ) => ("paused", None),
        (TurnOutcome::Failed { .. }, _) => ("failed", None),
        (TurnOutcome::Interrupted { interruption }, _) => (
            match interruption {
                TurnInterruption::Interrupted { .. } => "interrupted",
                TurnInterruption::Aborted { .. } => "aborted",
                TurnInterruption::Reentry { .. } => "reentry",
            },
            None,
        ),
    }
}

fn unique_invocation_continuation<'a>(
    candidates: impl Iterator<Item = &'a crate::domain::execution_protocol::ExecutionAttempt>,
) -> Result<Option<&'a crate::domain::execution_protocol::ExecutionAttempt>> {
    let mut candidates = candidates.filter(|candidate| candidate.recovery_of_attempt_id.is_none());
    let next = candidates.next();
    anyhow::ensure!(
        candidates.next().is_none(),
        ChildInvocationReason::AmbiguousContinuation
    );
    Ok(next)
}

async fn apply_spawn_model_resolution(
    runtime: &RuntimeHandle,
    resolution: &AgentModelResolution,
) -> Result<()> {
    if resolution.resolution_status == AgentModelResolutionStatus::Inherited {
        return Ok(());
    }
    let provider = crate::config::ProviderId::parse(&resolution.resolved_provider)?;
    let model_ref = crate::config::ModelRouteRef::from_legacy_model_ref(
        &crate::config::ModelRef::new(provider, resolution.resolved_model.clone()),
    );
    let reasoning_effort = resolution
        .resolved_parameters
        .as_ref()
        .and_then(|parameters| parameters.get("reasoning_effort"))
        .and_then(Value::as_str)
        .map(ToString::to_string);
    runtime
        .set_model_override(model_ref, reasoning_effort)
        .await?;
    Ok(())
}

/// How a create request executes the agent bootstrap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentBootstrapExecution {
    /// Run the full bootstrap inline and return a terminal receipt.
    Inline,
    /// Submit identity creation, kick a background reconcile, and return a
    /// `Provisioning` receipt while bootstrap is still in flight. Request
    /// cancellation no longer interrupts the install.
    Background,
}

/// Outcome of kicking the background bootstrap reconcile for an agent.
pub enum AgentBootstrapKick {
    /// The bootstrap record is already terminal-ready; nothing was started.
    AlreadyComplete(AgentBootstrapRecord),
    /// A background reconcile is running; the receiver resolves with its
    /// final record (or the reconcile error message).
    Started(tokio::sync::oneshot::Receiver<Result<AgentBootstrapRecord, String>>),
}

/// Bounded parallelism for obligated-agent startup recovery (#4713).
const STARTUP_RECOVERY_CONCURRENCY: usize = 4;

/// Per-agent bootstrap wait budget during startup recovery. A candidate whose
/// bootstrap has not settled within this budget is locally quarantined for
/// this boot window and left booting in the background (#4713).
const STARTUP_RECOVERY_AGENT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// Per-candidate outcome of obligated startup recovery (#4713).
enum StartupCandidateOutcome {
    /// Bootstrap completed.
    Completed,
    /// Candidate skipped, deferred, or isolated without bootstrap completion.
    Skipped,
    /// Candidate locally quarantined (certified local failure or bootstrap
    /// wait timeout); startup continues.
    Quarantined,
}

/// Task-level outcome for the bounded recovery driver.
enum StartupCandidateTaskOutcome {
    Recovered(StartupCandidateOutcome),
    /// Bootstrap-mode deferral collected for post-onboarding recovery.
    Deferred(String),
    /// Never started: a hard failure stopped admission.
    Cancelled,
}

/// Recovery tallies for the startup agent recovery summary.
#[derive(Default)]
struct StartupRecoveryTally {
    completed: usize,
    skipped: usize,
    quarantined: usize,
    failed: usize,
}

#[path = "host/task_stop_worktree_exit.rs"]
mod task_stop_worktree_exit;
pub(crate) use task_stop_worktree_exit::TaskStopWorktreeProducerExit;

/// Construction requires original-target retirement, drain and home cleanup.
pub(crate) struct TaskStopChildRetirement {
    original: Arc<crate::runtime_db::task_stop::TaskStopRecord>,
    _identity: crate::runtime_db::task_stop::PreparedTaskStopChildIdentity,
    producer_exit: Option<Arc<TaskStopWorktreeProducerExit>>,
}
impl TaskStopChildRetirement {
    pub(crate) fn producer_exit(&self) -> Option<Arc<TaskStopWorktreeProducerExit>> {
        self.producer_exit.clone()
    }
    pub(crate) fn matches(&self, record: &crate::runtime_db::task_stop::TaskStopRecord) -> bool {
        self.original.effect_seq == record.effect_seq
            && self.original.prepared == record.prepared
            && self.original.intent_digest == record.intent_digest
            && self.original.generation_digest == record.generation_digest
            && self.original.intent.child == record.intent.child
    }
}

#[cfg(holon_lib_test_shard = "d")]
#[cfg(test)]
#[path = "host/tests/memory_indexer_retry.rs"]
mod memory_indexer_retry_tests;

#[cfg(test)]
mod tests;

#[cfg(test)]
impl RuntimeHost {
    pub(crate) fn set_clock_recovery_dispatch_gate_for_test(
        &self,
        agent_id: &str,
        gate: Arc<tokio::sync::Semaphore>,
    ) {
        self.inner
            .clock_recovery_dispatch_gates
            .lock()
            .unwrap()
            .insert(agent_id.to_owned(), gate);
    }

    pub(crate) fn set_bootstrap_inactive_queue_before_commit_hook_for_test(
        &self,
        agent_id: &str,
        hook: Option<crate::runtime::BootstrapInactiveQueueBeforeCommitHook>,
    ) {
        let mut hooks = self
            .inner
            .bootstrap_inactive_queue_before_commit_hooks
            .lock()
            .unwrap();
        match hook {
            Some(hook) => {
                hooks.insert(agent_id.to_owned(), hook);
            }
            None => {
                hooks.remove(agent_id);
            }
        }
    }
}

/// Holds a target agent's runtime bootstrap open before any bootstrap
/// mutation starts, for the POST /prompt durable-admission contract tests
/// (#4988).
#[cfg(any(test, feature = "http-test-support"))]
#[derive(Default)]
pub struct BootstrapHoldGate {
    released: AtomicBool,
    notify: Notify,
}

#[cfg(any(test, feature = "http-test-support"))]
impl BootstrapHoldGate {
    async fn wait(&self) {
        let notified = self.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if self.released.load(Ordering::Acquire) {
            return;
        }
        notified.await;
    }

    fn release(&self) {
        self.released.store(true, Ordering::Release);
        self.notify.notify_waiters();
    }
}

/// Test-issued handle for a parked runtime bootstrap (#4988 contract
/// tests). Releasing it lets the runtime proceed with startup recovery and
/// message processing.
#[cfg(any(test, feature = "http-test-support"))]
pub struct RuntimeBootstrapHold {
    host: RuntimeHost,
    agent_id: String,
    gate: Arc<BootstrapHoldGate>,
}

#[cfg(any(test, feature = "http-test-support"))]
impl RuntimeBootstrapHold {
    pub fn release(self) {
        self.gate.release();
        self.host
            .inner
            .runtime_bootstrap_hold_gates
            .lock()
            .unwrap()
            .remove(&self.agent_id);
    }
}

#[cfg(any(test, feature = "http-test-support"))]
impl RuntimeHost {
    /// Park the target agent's runtime bootstrap so a prompt receipt test
    /// can prove durable admission does not wait for bootstrap completion
    /// (#4988). The hold applies from the next cold activation until
    /// [`RuntimeBootstrapHold::release`].
    pub fn hold_runtime_bootstrap_for_test(&self, agent_id: &str) -> RuntimeBootstrapHold {
        let gate = Arc::new(BootstrapHoldGate::default());
        self.inner
            .runtime_bootstrap_hold_gates
            .lock()
            .unwrap()
            .insert(agent_id.to_owned(), gate.clone());
        RuntimeBootstrapHold {
            host: self.clone(),
            agent_id: agent_id.to_owned(),
            gate,
        }
    }

    pub(crate) async fn wait_for_runtime_bootstrap_hold_for_test(&self, agent_id: &str) {
        let gate = self
            .inner
            .runtime_bootstrap_hold_gates
            .lock()
            .unwrap()
            .get(agent_id)
            .cloned();
        if let Some(gate) = gate {
            gate.wait().await;
        }
    }

    pub fn set_post_commit_fault_hooks_for_test(
        &self,
        agent_id: &str,
        hooks: Option<crate::runtime::state_mutation::committed_publication::PostCommitFaultHooks>,
    ) {
        let mut map = self.inner.post_commit_fault_hooks.lock().unwrap();
        match hooks {
            Some(hooks) => {
                map.insert(agent_id.to_owned(), hooks);
            }
            None => {
                map.remove(agent_id);
            }
        }
    }

    pub fn set_post_commit_quarantine_fencing_fault_for_test(
        &self,
        agent_id: &str,
        reason: Option<String>,
    ) {
        let mut map = self
            .inner
            .post_commit_quarantine_fencing_faults
            .lock()
            .unwrap();
        match reason {
            Some(reason) => {
                map.insert(agent_id.to_owned(), reason);
            }
            None => {
                map.remove(agent_id);
            }
        }
    }
}

#[cfg(any(test, feature = "http-test-support"))]
pub(crate) mod http_fixture {
    use super::*;

    pub fn input_evidence_budget(
        host: &RuntimeHost,
    ) -> &crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger {
        &host.inner.input_evidence_budget
    }

    #[cfg(any(
        all(test, any(holon_lib_test_shard = "d", holon_lib_test_shard = "core-b")),
        feature = "http-test-support"
    ))]
    pub fn inject_constructor_error(host: &RuntimeHost, agent_id: &str, error: anyhow::Error) {
        host.inner
            .test_constructor_outcomes
            .lock()
            .unwrap()
            .insert(agent_id.to_owned(), error);
    }

    pub fn active_identity(
        host: &RuntimeHost,
        agent_id: &str,
    ) -> std::result::Result<AgentIdentityRecord, PublicAgentError> {
        host.active_agent_identity(agent_id)
    }

    pub async fn has_no_loaded_agents(host: &RuntimeHost) -> bool {
        host.inner.runtimes.read().await.agents.is_empty()
    }

    pub fn claim_mutation_owner_reserved(
        host: &RuntimeHost,
        agent_id: &str,
        incarnation: u64,
    ) -> Result<(
        crate::runtime::mutation_owner::MutationOwner,
        crate::runtime::mutation_owner::MutationReservation,
    )> {
        host.inner
            .mutation_owners
            .claim_reserved(agent_id, incarnation, None)
    }
}
