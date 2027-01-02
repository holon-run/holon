use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::Value;
use tokio::sync::Notify;

use crate::{
    runtime_db::{
        transitions::{PostCommitEffects, PostCommitWarning},
        RuntimeDb, RuntimeIndexChange,
    },
    types::{
        AgentIdentityRecord, AgentPostureProjection, AgentState, AuditEvent, BriefRecord,
        ContextEpisodeRecord, DeliverySummaryRecord, ExternalTriggerRecord, MessageEnvelope,
        OperatorDeliveryRecord, OperatorNotificationRecord, OperatorTransportBinding,
        QueueEntryRecord, TaskRecord, TimerRecord, ToolExecutionRecord, TranscriptEntry, TurnOwner,
        TurnRecord, WaitConditionRecord, WorkItemContinuationFrame, WorkItemDelegationRecord,
        WorkItemDelegationState, WorkItemRecord, WorkspaceEntry, WorkspaceOccupancyRecord,
    },
};

const RUNTIME_DIR: &str = ".holon";
const RUNTIME_STATE_DIR: &str = "state";
const RUNTIME_LEDGER_DIR: &str = "ledger";
const RUNTIME_CACHE_DIR: &str = "cache";
const SHARED_INDEXES_DIR: &str = "indexes";
/// One HTTP read block may not hold a reader connection longer than a
/// projection build budget; slower SQL is cancelled as a retryable error.
const HTTP_READ_BLOCK_BUDGET: Duration = Duration::from_secs(10);

mod activity;
mod events;
mod index_outbox;
pub(crate) mod read_models;
mod recovery;
mod store;
mod work_queue;

pub use activity::{FileActivityMarker, PollActivityMarker};
#[cfg(test)]
pub(crate) use events::EventLogPage;
pub use events::EventLogPageOrder;
pub use events::RuntimeEventLog;
pub(crate) use events::{EventBus, PublishedAuditEvent};
pub use index_outbox::RuntimeIndexOutbox;
pub use read_models::RuntimeReadModels;
pub(crate) use read_models::{
    clone_queue_work_item_key, derive_agent_posture, derive_agent_posture_from_selected_work,
    derive_agent_posture_from_state, derive_context_work_queue, derive_roster_work_posture,
    filter_context_active_waits, QueueLatestWork, QueueWorkBuilder, WORK_QUEUE_NON_OPEN_WINDOW,
};
pub use recovery::RecoverySnapshot;
pub use store::RuntimeStore;
pub use work_queue::{WorkItemCandidateClass, WorkItemSchedulingProjection, WorkQueueReadModel};

/// Truncate a descending-ordered Vec to `limit` items and reverse to ascending order.
fn take_recent<T>(mut records_desc: Vec<T>, limit: usize) -> Vec<T> {
    if limit == 0 {
        return Vec::new();
    }
    if records_desc.len() > limit {
        records_desc.truncate(limit);
    }
    records_desc.reverse();
    records_desc
}

#[derive(Debug, Clone)]
pub struct AppStorage {
    data_dir: PathBuf,
    agent_id: Option<String>,
    runtime_db: RuntimeDb,
    store: RuntimeStore,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StorageOpenMode {
    ReadWrite,
    ReadOnly,
}

impl AppStorage {
    pub fn new(data_dir: impl Into<PathBuf>, runtime_db: RuntimeDb) -> Result<Self> {
        let data_dir = data_dir.into();
        let agent_id = infer_agent_id_from_data_dir(&data_dir);
        Self::new_with_scope(data_dir, agent_id, runtime_db)
    }

    /// Test-only constructor that opens its own RuntimeDb from the data dir.
    pub fn new_for_test(data_dir: impl Into<PathBuf>) -> Result<Self> {
        let data_dir = data_dir.into();
        let runtime_dir = data_dir.join(RUNTIME_DIR);
        let runtime_db = RuntimeDb::open_and_migrate(
            runtime_dir.join("state/runtime.sqlite"),
            runtime_dir.join("state/runtime.lock"),
        )?;
        Self::new_for_agent(data_dir, "default".to_string(), runtime_db)
    }

    /// Test-only constructor that opens its own RuntimeDb and scopes storage
    /// to the given agent id. Use this when the test writes agent state for a
    /// non-`default` session id.
    pub fn new_for_test_with_agent(
        data_dir: impl Into<PathBuf>,
        agent_id: impl Into<String>,
    ) -> Result<Self> {
        let data_dir = data_dir.into();
        let runtime_dir = data_dir.join(RUNTIME_DIR);
        let runtime_db = RuntimeDb::open_and_migrate(
            runtime_dir.join("state/runtime.sqlite"),
            runtime_dir.join("state/runtime.lock"),
        )?;
        Self::new_for_agent(data_dir, agent_id, runtime_db)
    }
    pub fn new_for_agent_for_test(
        data_dir: impl Into<PathBuf>,
        agent_id: impl Into<String>,
    ) -> Result<Self> {
        let data_dir = data_dir.into();
        let runtime_dir = data_dir.join(RUNTIME_DIR);
        let runtime_db = RuntimeDb::open_and_migrate(
            runtime_dir.join("state/runtime.sqlite"),
            runtime_dir.join("state/runtime.lock"),
        )?;
        Self::new_for_agent(data_dir, agent_id, runtime_db)
    }

    /// Test-only global constructor that opens its own RuntimeDb.
    pub fn new_global_for_test(data_dir: impl Into<PathBuf>) -> Result<Self> {
        let data_dir = data_dir.into();
        let runtime_dir = data_dir.join(RUNTIME_DIR);
        let runtime_db = RuntimeDb::open_and_migrate(
            runtime_dir.join("state/runtime.sqlite"),
            runtime_dir.join("state/runtime.lock"),
        )?;
        Self::new_global(data_dir, runtime_db)
    }

    pub fn new_for_agent(
        data_dir: impl Into<PathBuf>,
        agent_id: impl Into<String>,
        runtime_db: RuntimeDb,
    ) -> Result<Self> {
        let agent_id = agent_id.into();
        anyhow::ensure!(
            !agent_id.trim().is_empty(),
            "agent-scoped storage requires a non-empty agent id"
        );
        Self::new_with_scope(data_dir, Some(agent_id), runtime_db)
    }

    pub fn open_read_only_for_agent(
        data_dir: impl Into<PathBuf>,
        agent_id: impl Into<String>,
        runtime_db: RuntimeDb,
    ) -> Result<Self> {
        let agent_id = agent_id.into();
        anyhow::ensure!(
            !agent_id.trim().is_empty(),
            "agent-scoped storage requires a non-empty agent id"
        );
        Self::new_with_scope_options(
            data_dir,
            Some(agent_id),
            StorageOpenMode::ReadOnly,
            runtime_db,
        )
    }

    pub fn new_global(data_dir: impl Into<PathBuf>, runtime_db: RuntimeDb) -> Result<Self> {
        Self::new_with_scope(data_dir, None, runtime_db)
    }

    fn new_with_scope(
        data_dir: impl Into<PathBuf>,
        agent_id: Option<String>,
        runtime_db: RuntimeDb,
    ) -> Result<Self> {
        Self::new_with_scope_options(data_dir, agent_id, StorageOpenMode::ReadWrite, runtime_db)
    }

    fn new_with_scope_options(
        data_dir: impl Into<PathBuf>,
        agent_id: Option<String>,
        mode: StorageOpenMode,
        runtime_db: RuntimeDb,
    ) -> Result<Self> {
        let data_dir = data_dir.into();
        let shared_indexes_dir = shared_indexes_dir_for(&data_dir, agent_id.is_some());
        if mode == StorageOpenMode::ReadWrite {
            std::fs::create_dir_all(&data_dir)
                .with_context(|| format!("failed to create {}", data_dir.display()))?;
        }

        let read_only = mode == StorageOpenMode::ReadOnly;
        let append_mutex = Arc::new(Mutex::new(()));
        let event_log = RuntimeEventLog::new(
            runtime_db.clone(),
            agent_id.clone(),
            read_only,
            append_mutex.clone(),
        );
        let index_outbox = RuntimeIndexOutbox::new(
            agent_id.clone(),
            read_only,
            shared_indexes_dir,
            append_mutex.clone(),
        );
        let store = RuntimeStore::new(
            runtime_db.clone(),
            agent_id.clone(),
            read_only,
            append_mutex,
            event_log,
            index_outbox,
        );
        Ok(Self {
            agent_id,
            runtime_db,
            store,
            data_dir,
        })
    }

    pub(crate) fn enable_audit_event_index(
        &self,
        runtime_db: RuntimeDb,
        agent_id: Option<String>,
    ) -> Result<()> {
        self.store
            .event_log()
            .enable_audit_event_index(runtime_db, agent_id)
    }

    pub(crate) fn enable_event_bus(&self, event_bus: EventBus) -> Result<()> {
        self.store.event_log().enable_event_bus(event_bus)
    }

    #[cfg(test)]
    pub(crate) fn subscribe_events(
        &self,
    ) -> Result<Option<tokio::sync::broadcast::Receiver<PublishedAuditEvent>>> {
        self.store.event_log().subscribe()
    }

    /// Attach a shared memory-index notify so the daemon-level indexer is
    /// woken immediately after new evidence is enqueued for indexing.
    pub(crate) fn enable_memory_index_notify(&self, notify: Arc<Notify>) -> Result<()> {
        self.store.index_outbox().enable_notify(notify)
    }

    pub(crate) fn publish_transition_events(
        &self,
        effects: &PostCommitEffects,
    ) -> Vec<PostCommitWarning> {
        self.store.publish_transition_events(effects)
    }

    pub(crate) fn notify_transition_memory_index(
        &self,
        effects: &PostCommitEffects,
    ) -> Vec<PostCommitWarning> {
        self.store.notify_transition_memory_index(effects)
    }

    pub(crate) fn current_agent_id(&self) -> Result<Option<String>> {
        Ok(self.agent_id.clone())
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn runtime_dir(&self) -> PathBuf {
        self.data_dir.join(RUNTIME_DIR)
    }

    pub fn state_dir(&self) -> PathBuf {
        self.runtime_dir().join(RUNTIME_STATE_DIR)
    }

    pub fn ledger_dir(&self) -> PathBuf {
        self.runtime_dir().join(RUNTIME_LEDGER_DIR)
    }

    // Shared search projections live at host data scope. They are rebuildable
    // indexes, not canonical runtime state.
    pub fn shared_indexes_dir(&self) -> PathBuf {
        shared_indexes_dir_for(&self.data_dir, self.agent_id.is_some())
    }

    pub fn cache_dir(&self) -> PathBuf {
        self.runtime_dir().join(RUNTIME_CACHE_DIR)
    }

    pub fn runtime_db(&self) -> Result<Option<RuntimeDb>> {
        Ok(Some(self.runtime_db.clone()))
    }

    /// Runs polled HTTP storage reads on the runtime DB blocking pool instead
    /// of an async worker thread, under one read deadline.
    ///
    /// A slow SQLite read then costs one request instead of a tokio worker;
    /// SQL execution is cancelled at the deadline and surfaces as the existing
    /// retryable runtime-db error.
    #[track_caller]
    pub fn read_block<T, F>(
        &self,
        label: &'static str,
        read: F,
    ) -> impl std::future::Future<Output = Result<T>> + Send
    where
        T: Send + 'static,
        F: FnOnce(AppStorage) -> Result<T> + Send + 'static,
    {
        let storage = self.clone();
        self.runtime_db
            .read_block(label, HTTP_READ_BLOCK_BUDGET, move || read(storage))
    }

    pub fn read_models(&self) -> RuntimeReadModels {
        RuntimeReadModels::new(self.runtime_db.clone(), self.agent_id.clone())
    }

    pub fn event_log(&self) -> RuntimeEventLog {
        self.store.event_log()
    }

    pub fn index_outbox(&self) -> RuntimeIndexOutbox {
        self.store.index_outbox()
    }

    pub fn store(&self) -> RuntimeStore {
        self.store.clone()
    }

    pub fn poll_activity_marker(&self) -> Result<PollActivityMarker> {
        let empty = FileActivityMarker::default();
        Ok(PollActivityMarker {
            briefs: empty.clone(),
            tasks: self.tasks_activity_marker()?,
            tools: empty.clone(),
            events: self.store.event_log().activity_marker()?,
            transcript: empty,
        })
    }

    fn tasks_activity_marker(&self) -> Result<FileActivityMarker> {
        let runtime_db = self.runtime_db.clone();
        let (task_count, latest_updated_ms) = runtime_db
            .tasks()
            .activity_watermark_for_agent(self.current_agent_id()?.as_deref())?;
        return Ok(FileActivityMarker {
            exists: task_count > 0,
            len: task_count,
            modified_unix_ms: latest_updated_ms,
        });
    }

    pub fn append_event(&self, event: &AuditEvent) -> Result<()> {
        self.store.event_log().append(event)
    }

    pub fn append_events(&self, events: &[AuditEvent]) -> Result<()> {
        self.store.event_log().append_many(events)
    }

    /// SQL-only commits return canonical facts before any runtime publication.
    pub fn commit_message_evidence(&self, record: &MessageEnvelope) -> Result<MessageEnvelope> {
        self.store.commit_message_evidence(record)
    }

    pub fn commit_transcript_evidence(&self, record: &TranscriptEntry) -> Result<TranscriptEntry> {
        self.store.commit_transcript_evidence(record)
    }

    pub fn commit_tool_execution_evidence(
        &self,
        record: &ToolExecutionRecord,
    ) -> Result<ToolExecutionRecord> {
        self.store.commit_tool_execution_evidence(record)
    }

    pub fn commit_brief_evidence(&self, record: &BriefRecord) -> Result<BriefRecord> {
        self.store.commit_brief_evidence(record)
    }

    pub fn commit_brief_with_created_event(
        &self,
        record: &BriefRecord,
        event: &crate::types::AuditEvent,
    ) -> Result<crate::runtime_db::evidence::BriefCreatedCommit> {
        self.store.commit_brief_with_created_event(record, event)
    }

    pub fn commit_turn_record(
        &self,
        record: &TurnRecord,
    ) -> Result<crate::runtime_db::evidence::CommittedTurnRecord> {
        self.store.commit_turn_record(record)
    }

    pub fn append_brief(&self, brief: &BriefRecord) -> Result<()> {
        self.store.append_brief(brief)
    }

    /// Single-transition Brief publication: record, event sequence
    /// allocation, and `brief_created` event commit atomically.
    pub fn append_brief_with_created_event(
        &self,
        brief: &BriefRecord,
        event: &crate::types::AuditEvent,
    ) -> Result<crate::runtime_db::evidence::BriefCreatedCommit> {
        self.store.append_brief_with_created_event(brief, event)
    }

    pub fn append_message(&self, message: &MessageEnvelope) -> Result<()> {
        self.store.append_message(message)
    }

    pub fn append_task(&self, task: &TaskRecord) -> Result<()> {
        self.store.append_task(task)
    }

    pub fn append_work_item(&self, record: &WorkItemRecord) -> Result<()> {
        self.store.append_work_item(record)
    }

    pub fn insert_work_item(&self, record: &WorkItemRecord) -> Result<()> {
        self.store.insert_work_item(record)
    }

    pub fn update_work_item_expected(
        &self,
        record: &WorkItemRecord,
        expected_revision: u64,
    ) -> Result<()> {
        self.store
            .update_work_item_expected(record, expected_revision)
    }

    pub fn append_delivery_summary(&self, record: &DeliverySummaryRecord) -> Result<()> {
        self.store.append_delivery_summary(record)
    }

    pub fn append_work_item_delegation(&self, record: &WorkItemDelegationRecord) -> Result<()> {
        self.store.append_work_item_delegation(record)
    }

    pub fn append_work_item_continuation(&self, record: &WorkItemContinuationFrame) -> Result<()> {
        self.store.append_work_item_continuation(record)
    }

    pub fn append_timer(&self, timer: &TimerRecord) -> Result<()> {
        self.store.append_timer(timer)
    }

    pub fn append_tool_execution(&self, record: &ToolExecutionRecord) -> Result<()> {
        self.store.append_tool_execution(record)
    }

    pub fn append_turn(&self, record: &TurnRecord) -> Result<()> {
        self.store.append_turn(record)
    }

    pub fn append_transcript_entry(&self, entry: &TranscriptEntry) -> Result<()> {
        self.store.append_transcript_entry(entry)
    }

    pub fn append_queue_entry(&self, record: &QueueEntryRecord) -> Result<()> {
        self.store.append_queue_entry(record)
    }

    pub fn try_claim_queued_message(&self, record: &QueueEntryRecord) -> Result<bool> {
        self.store.try_claim_queued_message(record)
    }

    pub fn append_wait_condition(&self, record: &WaitConditionRecord) -> Result<()> {
        self.store.append_wait_condition(record)
    }

    pub fn append_external_trigger(&self, record: &ExternalTriggerRecord) -> Result<()> {
        self.store.append_external_trigger(record)
    }

    pub fn append_operator_notification(&self, record: &OperatorNotificationRecord) -> Result<()> {
        self.store.append_operator_notification(record)
    }

    pub fn append_operator_transport_binding(
        &self,
        record: &OperatorTransportBinding,
    ) -> Result<()> {
        self.store.append_operator_transport_binding(record)
    }

    pub fn append_operator_delivery_record(&self, record: &OperatorDeliveryRecord) -> Result<()> {
        self.store.append_operator_delivery_record(record)
    }

    pub fn append_context_episode(&self, record: &ContextEpisodeRecord) -> Result<()> {
        self.store.append_context_episode(record)
    }

    pub fn append_workspace_entry(&self, entry: &WorkspaceEntry) -> Result<()> {
        self.store.append_workspace_entry(entry)
    }

    pub fn append_workspace_occupancy(&self, entry: &WorkspaceOccupancyRecord) -> Result<()> {
        self.store.append_workspace_occupancy(entry)
    }

    pub fn append_agent_identity(&self, entry: &AgentIdentityRecord) -> Result<()> {
        self.store.append_agent_identity(entry)
    }

    pub fn mark_memory_index_dirty(&self) -> Result<()> {
        self.store.index_outbox().mark_dirty()
    }

    pub(crate) fn index_changes_for_task(
        &self,
        task: &TaskRecord,
    ) -> Result<Vec<RuntimeIndexChange>> {
        Ok(self.store.index_changes_for_task(task))
    }

    pub(crate) fn index_changes_for_work_item(
        &self,
        record: &WorkItemRecord,
    ) -> Result<Vec<RuntimeIndexChange>> {
        Ok(self.store.index_changes_for_work_item(record))
    }

    pub(crate) fn wait_condition_auxiliary_events(
        &self,
        record: &WaitConditionRecord,
    ) -> Vec<AuditEvent> {
        self.store.wait_condition_auxiliary_events(record)
    }

    fn storage_agent_id(&self) -> Result<String> {
        self.agent_id
            .clone()
            .ok_or_else(|| anyhow::anyhow!("agent-scoped storage operation requires an agent id"))
    }

    /// Fixture setup only. Live agents must use their mutation coordinator.
    #[doc(hidden)]
    pub fn write_agent_for_fixture(&self, agent: &AgentState) -> Result<()> {
        self.store.write_agent_for_fixture(agent)
    }

    pub fn read_agent(&self) -> Result<Option<AgentState>> {
        let runtime_db = self.runtime_db.clone();
        if let Some(agent_id) = self.current_agent_id()? {
            return runtime_db.agent_states().latest(&agent_id);
        }
        return Ok(None);
    }

    pub fn read_recent_events(&self, limit: usize) -> Result<Vec<AuditEvent>> {
        self.store.event_log().recent(limit)
    }

    pub fn latest_event_seq(&self) -> Result<Option<u64>> {
        self.store.event_log().latest_seq()
    }

    pub fn event_log_epoch(&self) -> Result<String> {
        self.store.event_log().epoch()
    }

    /// Committed per-Agent event recovery window (epoch, oldest retained
    /// seq, head seq) from one committed database read view. Used by rich
    /// `cursor_not_found` errors.
    pub fn agent_event_recovery_window(
        &self,
    ) -> Result<crate::runtime_db::AgentEventRecoveryWindow> {
        self.runtime_db
            .agent_event_recovery_window(self.agent_id.as_deref())
    }

    #[cfg(test)]
    pub(crate) fn read_event_page_matching<F>(
        &self,
        before_seq: Option<u64>,
        after_seq: Option<u64>,
        limit: usize,
        order: EventLogPageOrder,
        matches: F,
    ) -> Result<EventLogPage>
    where
        F: FnMut(&AuditEvent) -> bool,
    {
        self.store
            .event_log()
            .page_matching(before_seq, after_seq, limit, order, matches)
    }

    pub fn read_recent_briefs(&self, limit: usize) -> Result<Vec<BriefRecord>> {
        let runtime_db = self.runtime_db.clone();
        return runtime_db
            .evidence()
            .recent_briefs(&self.storage_agent_id()?, limit);
    }

    pub fn read_briefs_for_turn(&self, turn_id: &str) -> Result<Vec<BriefRecord>> {
        self.runtime_db
            .evidence()
            .briefs_for_turn(&self.storage_agent_id()?, turn_id)
    }

    #[cfg(test)]
    pub(crate) fn summary_record_counts(&self) -> Result<(usize, usize)> {
        let agent_id = self.storage_agent_id()?;
        let mut connection = self.runtime_db.connection()?;
        let tx = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Deferred)?;
        let counts = crate::runtime_db::current_query::summary_counts(&tx, &agent_id)?;
        tx.commit()?;
        Ok(counts)
    }

    pub fn read_brief_by_id(&self, brief_id: &str) -> Result<Option<BriefRecord>> {
        let runtime_db = self.runtime_db.clone();
        return runtime_db
            .evidence()
            .brief_by_id(&self.storage_agent_id()?, brief_id);
    }

    pub fn read_briefs_by_ids(&self, brief_ids: &[String]) -> Result<Vec<BriefRecord>> {
        let runtime_db = self.runtime_db.clone();
        runtime_db
            .evidence()
            .briefs_by_ids(&self.storage_agent_id()?, brief_ids)
    }

    pub fn read_recent_messages(&self, limit: usize) -> Result<Vec<MessageEnvelope>> {
        let runtime_db = self.runtime_db.clone();
        return runtime_db
            .messages()
            .recent(self.current_agent_id()?.as_deref(), limit);
    }

    pub fn read_message_by_id(&self, message_id: &str) -> Result<Option<MessageEnvelope>> {
        let runtime_db = self.runtime_db.clone();
        return runtime_db
            .messages()
            .by_id(self.current_agent_id()?.as_deref(), message_id);
    }

    /// Reads a message by id regardless of the owning agent.
    ///
    /// Message ids are a global namespace, not a secrecy boundary. This
    /// backs cross-agent evidence reads where the returned authority never
    /// transfers to the caller; callers must mark the result as evidence.
    pub fn read_message_by_id_any_agent(
        &self,
        message_id: &str,
    ) -> Result<Option<MessageEnvelope>> {
        let runtime_db = self.runtime_db.clone();
        return runtime_db.messages().by_id(None, message_id);
    }

    pub fn read_messages_for_turn(
        &self,
        turn_id: &str,
        source_message_id: Option<&str>,
    ) -> Result<Vec<MessageEnvelope>> {
        let agent_id = self.storage_agent_id()?;
        self.runtime_db
            .messages()
            .for_turn(&agent_id, turn_id, source_message_id)
    }

    /// Reads messages at or after `offset`, then returns only the most recent
    /// `limit` entries from that range.
    ///
    /// This is not equivalent to returning the first `limit` messages starting
    /// at `offset`; it preserves recent-message window semantics.
    pub fn read_messages_from(&self, offset: usize, limit: usize) -> Result<Vec<MessageEnvelope>> {
        let runtime_db = self.runtime_db.clone();
        return runtime_db
            .messages()
            .from(self.current_agent_id()?.as_deref(), offset, limit);
    }

    pub fn read_all_messages(&self) -> Result<Vec<MessageEnvelope>> {
        let runtime_db = self.runtime_db.clone();
        return runtime_db
            .messages()
            .all(self.current_agent_id()?.as_deref());
    }

    /// Loads only the latest trusted operator input for the current agent.
    ///
    /// Backs the continuation anchor lookup so normal turns do not read and
    /// decode the whole message history just to find one anchor candidate.
    pub fn read_latest_trusted_operator_message(&self) -> Result<Option<MessageEnvelope>> {
        let runtime_db = self.runtime_db.clone();
        return runtime_db
            .messages()
            .latest_trusted_operator(self.current_agent_id()?.as_deref());
    }

    pub fn read_all_message_values(&self) -> Result<Vec<Value>> {
        let runtime_db = self.runtime_db.clone();
        return runtime_db
            .messages()
            .all_values(self.current_agent_id()?.as_deref());
    }

    pub fn read_recent_tasks(&self, limit: usize) -> Result<Vec<TaskRecord>> {
        let runtime_db = self.runtime_db.clone();
        if let Some(agent_id) = self.current_agent_id()? {
            return Ok(take_recent(
                runtime_db.tasks().latest_for_agent(&agent_id, limit)?,
                limit,
            ));
        }
        return Ok(take_recent(runtime_db.tasks().latest_all()?, limit));
    }

    pub fn read_recent_work_items(&self, limit: usize) -> Result<Vec<WorkItemRecord>> {
        let runtime_db = self.runtime_db.clone();
        if let Some(agent_id) = self.current_agent_id()? {
            return Ok(take_recent(
                runtime_db.work_items().latest_for_agent(&agent_id, limit)?,
                limit,
            ));
        }
        return Ok(take_recent(runtime_db.work_items().latest_all()?, limit));
    }

    pub fn read_recent_delivery_summaries(
        &self,
        limit: usize,
    ) -> Result<Vec<DeliverySummaryRecord>> {
        let runtime_db = self.runtime_db.clone();
        return runtime_db
            .evidence()
            .recent_delivery_summaries(&self.storage_agent_id()?, limit);
    }

    pub fn read_work_items_completion_evidence(
        &self,
        completed_items: &[(String, Option<String>)],
    ) -> Result<holon_storage::evidence::SelectedWorkCompletionEvidence> {
        use crate::diagnostics::io_probe;

        let agent_id = self.storage_agent_id()?;
        let checkout_started = io_probe::work_items_trace_timer();
        self.runtime_db.with_read(|connection| {
            io_probe::record_work_items_trace(checkout_started, |trace, elapsed_ns| {
                trace.reader_checkout_wait_ns =
                    trace.reader_checkout_wait_ns.saturating_add(elapsed_ns);
            });
            let read_started = io_probe::work_items_trace_timer();
            let evidence = holon_storage::evidence::completion_evidence_for_work_items_on(
                connection,
                &agent_id,
                completed_items,
            )?;
            io_probe::record_work_items_trace(read_started, |trace, elapsed_ns| {
                trace.db_read_ns = trace.db_read_ns.saturating_add(elapsed_ns);
                trace.db_brief_rows_read = trace
                    .db_brief_rows_read
                    .saturating_add(evidence.brief_rows_read as u64);
                trace.db_transcript_rows_read = trace
                    .db_transcript_rows_read
                    .saturating_add(evidence.transcript_rows_read as u64);
                trace.db_message_rows_read = trace
                    .db_message_rows_read
                    .saturating_add(evidence.message_rows_read as u64);
                trace.db_delivery_summary_headers_scanned = trace
                    .db_delivery_summary_headers_scanned
                    .saturating_add(evidence.delivery_summary_header_rows_scanned as u64);
                trace.db_delivery_summary_rows_read = trace
                    .db_delivery_summary_rows_read
                    .saturating_add(evidence.delivery_summary_rows_read as u64);
            });
            Ok(evidence)
        })
    }

    pub fn read_recent_work_item_delegations(
        &self,
        limit: usize,
    ) -> Result<Vec<WorkItemDelegationRecord>> {
        let runtime_db = self.runtime_db.clone();
        if let Some(agent_id) = self.current_agent_id()? {
            return runtime_db
                .work_item_delegations()
                .recent_for_agent(&agent_id, limit);
        }
        return runtime_db.work_item_delegations().recent(limit);
    }

    pub fn read_recent_work_item_continuations(
        &self,
        limit: usize,
    ) -> Result<Vec<WorkItemContinuationFrame>> {
        let runtime_db = self.runtime_db.clone();
        if let Some(agent_id) = self.current_agent_id()? {
            return runtime_db
                .work_item_continuations()
                .recent_for_agent(&agent_id, limit);
        }
        return runtime_db.work_item_continuations().recent(limit);
    }

    pub fn read_recent_timers(&self, limit: usize) -> Result<Vec<TimerRecord>> {
        let runtime_db = self.runtime_db.clone();
        if let Some(agent_id) = self.current_agent_id()? {
            return runtime_db.timers().recent_for_agent(&agent_id, limit);
        }
        return runtime_db.timers().recent(limit);
    }

    pub fn read_recent_tool_executions(&self, limit: usize) -> Result<Vec<ToolExecutionRecord>> {
        let runtime_db = self.runtime_db.clone();
        return runtime_db
            .evidence()
            .recent_tool_executions(&self.storage_agent_id()?, limit);
    }

    pub fn read_tool_executions_for_turn(&self, turn_id: &str) -> Result<Vec<ToolExecutionRecord>> {
        self.runtime_db
            .evidence()
            .tool_executions_for_turn(&self.storage_agent_id()?, turn_id)
    }

    pub fn read_tool_executions_by_ids(
        &self,
        tool_ids: &[String],
    ) -> Result<Vec<ToolExecutionRecord>> {
        self.runtime_db
            .evidence()
            .tool_executions_by_ids(&self.storage_agent_id()?, tool_ids)
    }

    pub fn read_tool_execution_by_id(&self, tool_id: &str) -> Result<Option<ToolExecutionRecord>> {
        let runtime_db = self.runtime_db.clone();
        return runtime_db
            .evidence()
            .tool_execution_by_id(&self.storage_agent_id()?, tool_id);
    }

    pub fn read_recent_turns(&self, limit: usize) -> Result<Vec<TurnRecord>> {
        let runtime_db = self.runtime_db.clone();
        if let Some(agent_id) = self.current_agent_id()? {
            return runtime_db.turn_records().recent_for_agent(&agent_id, limit);
        }
        return runtime_db.turn_records().recent(limit);
    }

    pub fn read_recent_turns_for_owner(
        &self,
        owner: &TurnOwner,
        limit: usize,
    ) -> Result<Vec<TurnRecord>> {
        self.runtime_db
            .turn_records()
            .recent_for_owner(&self.storage_agent_id()?, owner, limit)
    }

    pub fn read_turn_by_id(&self, turn_id: &str) -> Result<Option<TurnRecord>> {
        self.runtime_db
            .turn_records()
            .by_id(self.current_agent_id()?.as_deref(), turn_id)
    }

    pub fn read_recent_transcript(&self, limit: usize) -> Result<Vec<TranscriptEntry>> {
        let runtime_db = self.runtime_db.clone();
        return runtime_db
            .transcript_entries()
            .recent(self.current_agent_id()?.as_deref(), limit);
    }

    pub fn read_all_transcript(&self) -> Result<Vec<TranscriptEntry>> {
        let runtime_db = self.runtime_db.clone();
        return runtime_db
            .transcript_entries()
            .all(self.current_agent_id()?.as_deref());
    }

    pub fn read_transcript_for_turns(&self, turn_ids: &[String]) -> Result<Vec<TranscriptEntry>> {
        self.runtime_db
            .transcript_entries()
            .for_turn_ids(&self.storage_agent_id()?, turn_ids)
    }

    pub fn read_transcript_entry_by_id(&self, entry_id: &str) -> Result<Option<TranscriptEntry>> {
        let runtime_db = self.runtime_db.clone();
        return runtime_db
            .transcript_entries()
            .by_id(self.current_agent_id()?.as_deref(), entry_id);
    }

    pub fn read_recent_wait_conditions(&self, limit: usize) -> Result<Vec<WaitConditionRecord>> {
        let runtime_db = self.runtime_db.clone();
        if let Some(agent_id) = self.current_agent_id()? {
            return runtime_db
                .wait_conditions()
                .recent_for_agent(&agent_id, limit);
        }
        return runtime_db.wait_conditions().recent(limit);
    }

    pub fn read_wait_conditions_for_turn(&self, turn_id: &str) -> Result<Vec<WaitConditionRecord>> {
        self.runtime_db
            .wait_conditions()
            .for_turn(&self.storage_agent_id()?, turn_id)
    }

    pub fn read_recent_queue_entries(&self, limit: usize) -> Result<Vec<QueueEntryRecord>> {
        let runtime_db = self.runtime_db.clone();
        return runtime_db
            .queue_entries()
            .recent(self.current_agent_id()?.as_deref(), limit);
    }

    pub fn read_recent_external_triggers(
        &self,
        limit: usize,
    ) -> Result<Vec<ExternalTriggerRecord>> {
        let runtime_db = self.runtime_db.clone();
        if let Some(agent_id) = self.current_agent_id()? {
            return runtime_db
                .external_triggers()
                .latest_for_agent_limit(&agent_id, limit);
        }
        Ok(Vec::new())
    }

    pub fn read_recent_operator_notifications(
        &self,
        limit: usize,
    ) -> Result<Vec<OperatorNotificationRecord>> {
        let runtime_db = self.runtime_db.clone();
        if let Some(agent_id) = self.current_agent_id()? {
            return runtime_db
                .operator_notifications()
                .read_recent_for_agent(&agent_id, limit);
        }
        Ok(Vec::new())
    }

    pub fn read_recent_operator_transport_bindings(
        &self,
        limit: usize,
    ) -> Result<Vec<OperatorTransportBinding>> {
        let runtime_db = self.runtime_db.clone();
        if let Some(agent_id) = self.current_agent_id()? {
            return runtime_db
                .operator_transport_bindings()
                .read_recent_for_agent(&agent_id, limit);
        }
        Ok(Vec::new())
    }

    pub fn read_recent_operator_delivery_records(
        &self,
        limit: usize,
    ) -> Result<Vec<OperatorDeliveryRecord>> {
        let runtime_db = self.runtime_db.clone();
        if let Some(agent_id) = self.current_agent_id()? {
            return runtime_db
                .operator_delivery_records()
                .read_recent_for_agent(&agent_id, limit);
        }
        Ok(Vec::new())
    }

    pub fn read_recent_context_episodes(&self, limit: usize) -> Result<Vec<ContextEpisodeRecord>> {
        let runtime_db = self.runtime_db.clone();
        if let Some(agent_id) = self.current_agent_id()? {
            return runtime_db
                .context_episodes()
                .recent_for_agent(&agent_id, limit);
        }
        return runtime_db.context_episodes().recent(limit);
    }

    pub fn read_context_episode_by_id(
        &self,
        episode_id: &str,
    ) -> Result<Option<ContextEpisodeRecord>> {
        self.runtime_db
            .context_episodes()
            .by_id(self.current_agent_id()?.as_deref(), episode_id)
    }

    pub fn read_recent_workspace_entries(&self, limit: usize) -> Result<Vec<WorkspaceEntry>> {
        let runtime_db = self.runtime_db.clone();
        return Ok(take_recent(
            runtime_db.workspace_entries().latest_all()?,
            limit,
        ));
    }

    pub fn read_recent_agent_identities(&self, limit: usize) -> Result<Vec<AgentIdentityRecord>> {
        let runtime_db = self.runtime_db.clone();
        return Ok(take_recent(
            runtime_db.agent_identities().latest_all()?,
            limit,
        ));
    }

    pub fn latest_task_records(&self) -> Result<Vec<TaskRecord>> {
        self.latest_task_records_from_recent(usize::MAX)
    }

    pub fn latest_task_records_from_recent(&self, history_limit: usize) -> Result<Vec<TaskRecord>> {
        let runtime_db = self.runtime_db.clone();
        if let Some(agent_id) = self.current_agent_id()? {
            return Ok(take_recent(
                runtime_db
                    .tasks()
                    .latest_for_agent(&agent_id, history_limit)?,
                history_limit,
            ));
        }
        return Ok(take_recent(runtime_db.tasks().latest_all()?, history_limit));
    }

    /// Returns all recent task records (including terminal) for the current
    /// agent scope, deduplicated by task ID. Unlike `latest_active_task_records`,
    /// this includes completed, failed, and cancelled tasks.
    pub fn latest_all_task_records(&self, limit: usize) -> Result<Vec<TaskRecord>> {
        let runtime_db = self.runtime_db.clone();
        if let Some(agent_id) = self.current_agent_id()? {
            return Ok(take_recent(
                runtime_db.tasks().latest_for_agent(&agent_id, limit)?,
                limit,
            ));
        }
        let mut tasks = runtime_db.tasks().latest_all()?;
        tasks.sort_by(|left, right| right.updated_at.cmp(&left.updated_at));
        Ok(take_recent(tasks, limit))
    }

    pub fn latest_active_task_records(&self, limit: usize) -> Result<Vec<TaskRecord>> {
        let runtime_db = self.runtime_db.clone();
        if let Some(agent_id) = self.current_agent_id()? {
            return runtime_db.tasks().active_for_agent(&agent_id, limit);
        }
        return Ok(take_recent(
            runtime_db
                .tasks()
                .latest_all()?
                .into_iter()
                .filter(|record| is_active_task_status(&record.status))
                .collect(),
            limit,
        ));
    }

    pub fn latest_active_task_records_for_agent(
        &self,
        agent_id: &str,
        limit: usize,
    ) -> Result<Vec<TaskRecord>> {
        let runtime_db = self.runtime_db.clone();
        return runtime_db.tasks().active_for_agent(agent_id, limit);
    }

    pub fn active_task_count_for_agent(&self, agent_id: &str) -> Result<usize> {
        let runtime_db = self.runtime_db.clone();
        return Ok(runtime_db
            .tasks()
            .active_for_agent(agent_id, usize::MAX)?
            .len());
    }

    pub fn latest_terminal_task_records_for_agent(
        &self,
        agent_id: &str,
        limit: usize,
    ) -> Result<Vec<TaskRecord>> {
        self.runtime_db.tasks().terminal_for_agent(agent_id, limit)
    }

    pub fn latest_task_record(&self, task_id: &str) -> Result<Option<TaskRecord>> {
        let runtime_db = self.runtime_db.clone();
        return runtime_db.tasks().latest(task_id);
    }

    pub fn latest_work_items(&self) -> Result<Vec<WorkItemRecord>> {
        let runtime_db = self.runtime_db.clone();
        if let Some(agent_id) = self.current_agent_id()? {
            return runtime_db
                .work_items()
                .latest_for_agent(&agent_id, usize::MAX);
        }
        return runtime_db.work_items().latest_all();
    }

    pub fn latest_work_items_for_agent(
        &self,
        agent_id: &str,
        limit: usize,
    ) -> Result<Vec<WorkItemRecord>> {
        let runtime_db = self.runtime_db.clone();
        return runtime_db.work_items().latest_for_agent(agent_id, limit);
    }

    pub fn work_queue_read_model(&self) -> Result<WorkQueueReadModel> {
        self.read_models().work_queue()
    }

    #[cfg(test)]
    pub(crate) fn work_queue_with_observed_scheduling<'a, I>(
        &self,
        state: &AgentState,
        triggers: I,
    ) -> Result<WorkQueueReadModel>
    where
        I: IntoIterator<Item = &'a ExternalTriggerRecord>,
        I::IntoIter: Clone,
    {
        self.read_models()
            .work_queue_with_observed_scheduling(state, triggers)
    }

    pub fn work_queue_prompt_projection(&self) -> Result<WorkQueueReadModel> {
        self.read_models().work_queue()
    }

    pub(crate) fn state_work_queue_with_observed_scheduling<'a, I>(
        &self,
        state: &AgentState,
        triggers: I,
    ) -> Result<crate::runtime::resident_work::StateWorkQueue>
    where
        I: IntoIterator<Item = &'a ExternalTriggerRecord>,
        I::IntoIter: Clone,
    {
        self.read_models()
            .active_state_work_queue_with_observed_scheduling(state, triggers)
    }

    pub fn agent_posture_projection(&self, agent: &AgentState) -> Result<AgentPostureProjection> {
        self.read_models().agent_posture(agent)
    }

    pub fn agent_posture_projection_with_work_queue<W: std::borrow::Borrow<WorkItemRecord>>(
        &self,
        agent: &AgentState,
        work_queue: &WorkQueueReadModel<W>,
    ) -> Result<AgentPostureProjection> {
        self.read_models()
            .agent_posture_with_work_queue(agent, work_queue)
    }

    pub fn waiting_contract_anchor(&self) -> Result<Option<WorkItemRecord>> {
        self.read_models().waiting_contract_anchor()
    }

    pub fn latest_work_item(&self, work_item_id: &str) -> Result<Option<WorkItemRecord>> {
        let runtime_db = self.runtime_db.clone();
        return runtime_db.work_items().latest(work_item_id);
    }

    pub fn latest_delivery_summary(
        &self,
        work_item_id: &str,
    ) -> Result<Option<DeliverySummaryRecord>> {
        let runtime_db = self.runtime_db.clone();
        return runtime_db
            .evidence()
            .latest_delivery_summary(&self.storage_agent_id()?, work_item_id);
    }

    pub fn latest_work_item_delegations(&self) -> Result<Vec<WorkItemDelegationRecord>> {
        let runtime_db = self.runtime_db.clone();
        if let Some(agent_id) = self.current_agent_id()? {
            return runtime_db
                .work_item_delegations()
                .recent_for_agent(&agent_id, usize::MAX);
        }
        return runtime_db.work_item_delegations().latest_all();
    }

    pub fn latest_work_item_continuations(&self) -> Result<Vec<WorkItemContinuationFrame>> {
        let runtime_db = self.runtime_db.clone();
        if let Some(agent_id) = self.current_agent_id()? {
            return runtime_db
                .work_item_continuations()
                .recent_for_agent(&agent_id, usize::MAX);
        }
        return runtime_db.work_item_continuations().latest_all();
    }

    pub fn latest_active_work_item_continuations_for_agent(
        &self,
        agent_id: &str,
    ) -> Result<Vec<WorkItemContinuationFrame>> {
        let runtime_db = self.runtime_db.clone();
        return runtime_db
            .work_item_continuations()
            .active_for_agent(agent_id);
    }

    pub fn latest_active_work_item_continuation_for_suspended(
        &self,
        agent_id: &str,
        work_item_id: &str,
    ) -> Result<Option<WorkItemContinuationFrame>> {
        Ok(self
            .latest_active_work_item_continuations_for_agent(agent_id)?
            .into_iter()
            .find(|record| record.suspended_work_item_id == work_item_id))
    }

    pub fn latest_active_work_item_continuation_for_active(
        &self,
        agent_id: &str,
        work_item_id: &str,
    ) -> Result<Option<WorkItemContinuationFrame>> {
        Ok(self
            .latest_active_work_item_continuations_for_agent(agent_id)?
            .into_iter()
            .find(|record| record.active_work_item_id == work_item_id))
    }

    pub fn open_work_item_delegation_for_child(
        &self,
        child_agent_id: &str,
    ) -> Result<Option<WorkItemDelegationRecord>> {
        Ok(self
            .latest_work_item_delegations()?
            .into_iter()
            .filter(|record| {
                record.child_agent_id == child_agent_id
                    && record.state == WorkItemDelegationState::Open
            })
            .max_by(|left, right| left.updated_at.cmp(&right.updated_at)))
    }

    pub fn latest_work_item_delegation_for_child(
        &self,
        child_agent_id: &str,
    ) -> Result<Option<WorkItemDelegationRecord>> {
        let runtime_db = self.runtime_db.clone();
        return runtime_db
            .work_item_delegations()
            .latest_for_child(child_agent_id);
    }

    pub fn latest_timer_records(&self) -> Result<Vec<TimerRecord>> {
        let runtime_db = self.runtime_db.clone();
        if let Some(agent_id) = self.current_agent_id()? {
            return runtime_db.timers().recent_for_agent(&agent_id, usize::MAX);
        }
        return runtime_db.timers().latest_all();
    }

    pub fn latest_timer_record(&self, timer_id: &str) -> Result<Option<TimerRecord>> {
        let runtime_db = self.runtime_db.clone();
        return runtime_db.timers().latest(timer_id);
    }

    pub fn active_wait_conditions(&self) -> Result<Vec<WaitConditionRecord>> {
        self.read_models().active_wait_conditions()
    }

    /// Active wait conditions for this storage's agent scope (all agents when
    /// the storage is global-scoped).
    pub fn active_wait_conditions_for_scope(&self) -> Result<Vec<WaitConditionRecord>> {
        self.read_models().active_wait_conditions_for_scope()
    }

    pub fn active_wait_conditions_for_agent(
        &self,
        agent_id: &str,
    ) -> Result<Vec<WaitConditionRecord>> {
        self.read_models()
            .active_wait_conditions_for_agent(agent_id)
    }

    pub fn active_wait_conditions_for_work_item(
        &self,
        agent_id: &str,
        work_item_id: &str,
    ) -> Result<Vec<WaitConditionRecord>> {
        Ok(self
            .active_wait_conditions_for_agent(agent_id)?
            .into_iter()
            .filter(|record| record.work_item_id.as_deref() == Some(work_item_id))
            .collect())
    }

    /// Returns active wait conditions for an agent without the live-scope filter.
    /// Cancel logic needs the true set of active waits regardless of whether the
    /// associated WorkItem is still Open, because WorkItem completion writes the
    /// Completed state before calling cancel.
    pub fn raw_active_wait_conditions_for_agent(
        &self,
        agent_id: &str,
    ) -> Result<Vec<WaitConditionRecord>> {
        let runtime_db = self.runtime_db.clone();
        let records = runtime_db.wait_conditions().active_for_agent(agent_id)?;
        Ok(records)
    }

    /// Returns unresolved wait conditions without the live-scope filter.
    pub fn raw_unresolved_wait_conditions_for_agent(
        &self,
        agent_id: &str,
    ) -> Result<Vec<WaitConditionRecord>> {
        self.runtime_db
            .wait_conditions()
            .unresolved_for_agent(agent_id)
    }

    pub fn latest_wait_conditions(&self) -> Result<Vec<WaitConditionRecord>> {
        let runtime_db = self.runtime_db.clone();
        return runtime_db.wait_conditions().latest_all();
    }

    /// Agent-scoped counterpart of [`AppStorage::latest_wait_conditions`].
    /// Use this whenever the caller filters by agent id, so the repository can
    /// skip decoding every other agent's wait conditions.
    pub fn latest_wait_conditions_for_agent(
        &self,
        agent_id: &str,
    ) -> Result<Vec<WaitConditionRecord>> {
        let runtime_db = self.runtime_db.clone();
        return runtime_db.wait_conditions().latest_for_agent(agent_id);
    }

    pub fn latest_external_triggers(&self) -> Result<Vec<ExternalTriggerRecord>> {
        let runtime_db = self.runtime_db.clone();
        if let Some(agent_id) = self.current_agent_id()? {
            return runtime_db.external_triggers().latest_for_agent(&agent_id);
        }
        return runtime_db.external_triggers().latest_all();
    }

    pub fn latest_operator_transport_bindings(&self) -> Result<Vec<OperatorTransportBinding>> {
        let runtime_db = self.runtime_db.clone();
        if let Some(agent_id) = self.current_agent_id()? {
            return runtime_db
                .operator_transport_bindings()
                .latest_for_agent(&agent_id);
        }
        Ok(Vec::new())
    }

    pub fn latest_operator_delivery_records(&self) -> Result<Vec<OperatorDeliveryRecord>> {
        let runtime_db = self.runtime_db.clone();
        if let Some(agent_id) = self.current_agent_id()? {
            return runtime_db
                .operator_delivery_records()
                .latest_for_agent(&agent_id);
        }
        Ok(Vec::new())
    }

    pub fn latest_workspace_entries(&self) -> Result<Vec<WorkspaceEntry>> {
        let runtime_db = self.runtime_db.clone();
        return runtime_db.workspace_entries().latest_all();
    }

    pub fn latest_workspace_occupancies(&self) -> Result<Vec<WorkspaceOccupancyRecord>> {
        let runtime_db = self.runtime_db.clone();
        return runtime_db.workspace_occupancies().latest_all();
    }

    pub fn latest_agent_identities(&self) -> Result<Vec<AgentIdentityRecord>> {
        let runtime_db = self.runtime_db.clone();
        return runtime_db.agent_identities().latest_all();
    }

    pub fn latest_queue_entries(&self) -> Result<Vec<QueueEntryRecord>> {
        let runtime_db = self.runtime_db.clone();
        let records = if let Some(agent_id) = self.current_agent_id()? {
            runtime_db
                .queue_entries()
                .recent(Some(&agent_id), usize::MAX)?
        } else {
            runtime_db.queue_entries().latest_all()?
        };
        // Deduplicate by message_id, keeping the latest entry (last in chronological order)
        let mut latest = std::collections::BTreeMap::new();
        for record in records {
            latest.insert(record.message_id.clone(), record);
        }
        Ok(latest.into_values().collect())
    }

    pub fn recovery_snapshot(&self, agent_id: &str) -> Result<RecoverySnapshot> {
        self.read_models().recovery_snapshot(agent_id)
    }

    pub fn count_briefs(&self) -> Result<usize> {
        let runtime_db = self.runtime_db.clone();
        return runtime_db
            .evidence()
            .count_briefs(&self.storage_agent_id()?);
    }

    pub fn count_messages(&self) -> Result<usize> {
        let runtime_db = self.runtime_db.clone();
        return runtime_db
            .messages()
            .count(self.current_agent_id()?.as_deref());
    }
}

fn infer_agent_id_from_data_dir(data_dir: &Path) -> Option<String> {
    let parent_is_agents_dir = data_dir
        .parent()
        .and_then(Path::file_name)
        .and_then(|name| name.to_str())
        == Some("agents");
    if !parent_is_agents_dir {
        return None;
    }
    data_dir
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .map(ToString::to_string)
}

fn shared_indexes_dir_for(data_dir: &Path, agent_scoped: bool) -> PathBuf {
    shared_indexes_host_dir_for(data_dir, agent_scoped).join(SHARED_INDEXES_DIR)
}

fn shared_indexes_host_dir_for(data_dir: &Path, agent_scoped: bool) -> PathBuf {
    if agent_scoped {
        data_dir
            .parent()
            .filter(|agents_dir| agents_dir.file_name().is_some_and(|name| name == "agents"))
            .and_then(|agents_dir| agents_dir.parent())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| data_dir.to_path_buf())
    } else {
        data_dir
            .file_name()
            .filter(|name| *name == "host")
            .and_then(|_| data_dir.parent())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| data_dir.to_path_buf())
    }
}

pub(crate) use holon_domain::is_active_task_status;

pub fn to_json_value<T: Serialize>(value: &T) -> Value {
    serde_json::to_value(value).unwrap_or(Value::Null)
}

#[cfg(holon_lib_test_shard = "d")]
#[cfg(test)]
pub(crate) fn test_system_work_wait(
    work: &crate::types::WorkItemRecord,
) -> crate::types::WaitConditionRecord {
    use crate::types::{WaitConditionKind, WaitConditionRecord, WaitConditionStatus, WakeSource};

    WaitConditionRecord {
        id: format!("wait-system-{}", work.id),
        agent_id: work.agent_id.clone(),
        work_item_id: Some(work.id.clone()),
        status: WaitConditionStatus::Active,
        kind: WaitConditionKind::System,
        source: Some("test".into()),
        subject_ref: None,
        waiting_for: "test dependency".into(),
        wake_sources: vec![WakeSource::SystemTick],
        continuation: None,
        created_at: work.created_at,
        updated_at: work.updated_at,
        expires_at: None,
        resolved_at: None,
        cancelled_at: None,
        turn_id: None,
        trigger_message_id: None,
        triggered_at: None,
    }
}

#[cfg(holon_lib_test_shard = "d")]
#[cfg(test)]
mod tool_execution_index_tests;

#[cfg(holon_lib_test_shard = "d")]
#[cfg(test)]
mod tests;

impl AppStorage {
    pub(crate) fn prepare_input_evidence(
        &self,
        scope: crate::runtime::resident_input_evidence::InputEvidenceScope,
        nonce: String,
        at: chrono::DateTime<chrono::Utc>,
        write: crate::runtime_db::prepared_input_evidence::InputEvidenceWrite,
    ) -> Result<crate::runtime_db::prepared_input_evidence::PreparedInputEvidence> {
        self.store.prepare_input_evidence(scope, nonce, at, write)
    }
    #[cfg(test)]
    pub(crate) fn commit_prepared_input_evidence(
        &self,
        prepared: &crate::runtime_db::prepared_input_evidence::PreparedInputEvidence,
    ) -> Result<
        crate::runtime_db::transitions::InputMutationExecution<
            crate::runtime_db::input_evidence_writes::InputEvidenceCommit<
                crate::runtime_db::prepared_input_evidence::PreparedEvidenceValue,
            >,
        >,
    > {
        self.commit_prepared_input_evidence_with_work_request(
            prepared,
            &crate::runtime_db::work_snapshot::WorkDomainLoadRequest {
                capture: crate::runtime::resident_work::WorkCaptureRequest::current(),
                record_limit: 65_536,
                byte_limit: 64 * 1024 * 1024,
            },
        )
    }
    #[cfg(test)]
    pub(crate) fn commit_prepared_input_evidence_with_work_request(
        &self,
        prepared: &crate::runtime_db::prepared_input_evidence::PreparedInputEvidence,
        work_request: &crate::runtime_db::work_snapshot::WorkDomainLoadRequest,
    ) -> Result<
        crate::runtime_db::transitions::InputMutationExecution<
            crate::runtime_db::input_evidence_writes::InputEvidenceCommit<
                crate::runtime_db::prepared_input_evidence::PreparedEvidenceValue,
            >,
        >,
    > {
        self.store
            .commit_prepared_input_evidence_with_work_request(prepared, work_request)
    }
    pub(crate) fn commit_prepared_input_evidence_with_task_budget(
        &self,
        prepared: &crate::runtime_db::prepared_input_evidence::PreparedInputEvidence,
        work_request: &crate::runtime_db::work_snapshot::WorkDomainLoadRequest,
        task_request: &crate::runtime_db::task_snapshot::TaskDomainLoadRequest,
        ledger: &crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
        current_query_source: Option<
            &std::sync::Arc<crate::runtime_db::current_query::CurrentQuerySource>,
        >,
    ) -> Result<
        crate::runtime_db::transitions::InputMutationExecution<
            crate::runtime_db::input_evidence_writes::InputEvidenceCommit<
                crate::runtime_db::prepared_input_evidence::PreparedEvidenceValue,
            >,
        >,
    > {
        self.store.commit_prepared_input_evidence_with_task_budget(
            prepared,
            work_request,
            task_request,
            ledger,
            current_query_source,
        )
    }
}
