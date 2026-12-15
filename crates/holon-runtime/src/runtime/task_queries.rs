//! Live query selectors belong to their caller, never to durable coverage.
use super::{
    resident_input_evidence::InputEvidenceScope,
    resident_task::{TaskFamily, TaskKey, TaskReadError},
};
use anyhow::{Context, Result};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, Weak,
    },
};

/// Preparation roles, independent from active/unsettled mandatory frontiers.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct TaskQuerySelection {
    pub required_keys: BTreeSet<TaskKey>,
    pub output_task_ids: BTreeSet<String>,
    pub reply_message_ids: BTreeSet<String>,
    #[serde(default)]
    pub parent_turn_ids: BTreeSet<String>,
    pub birth_after: Option<u64>,
}

impl TaskQuerySelection {
    pub(crate) fn selector_record_count(&self) -> Result<usize> {
        self.required_keys
            .len()
            .checked_add(self.output_task_ids.len())
            .and_then(|n| n.checked_add(self.reply_message_ids.len()))
            .and_then(|n| n.checked_add(self.parent_turn_ids.len()))
            .and_then(|n| n.checked_add(usize::from(self.birth_after.is_some())))
            .context("Task query selector count overflow")
    }
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
mod tests {
    use super::*;

    fn scope() -> InputEvidenceScope {
        InputEvidenceScope {
            agent_id: "query-owner".into(),
            identity_incarnation: 1,
        }
    }
    fn output<'a>(id: &'a [&'a str]) -> TaskQuerySpec<'a> {
        TaskQuerySpec {
            output_task_ids: id,
            ..Default::default()
        }
    }

    #[test]
    fn lease_id_exhaustion_never_wraps_or_leaks_budget() -> Result<()> {
        let registry = TaskQueryRegistry::default();
        registry.0.next.store(u64::MAX - 1, Ordering::Relaxed);
        let last = registry.register(&scope(), 7, output(&["last"]))?;
        assert_eq!(last.0.id, u64::MAX - 1);
        for _ in 0..2 {
            let error = registry
                .register(&scope(), 7, output(&["overflow"]))
                .err()
                .context("exhausted lease ID must be rejected")?;
            assert!(error.to_string().contains("Task query lease ID exhausted"));
            assert_eq!(registry.0.next.load(Ordering::Relaxed), u64::MAX);
            assert_eq!(registry.0.slots.lock().unwrap().len(), 1);
        }
        drop(last);
        assert!(registry.0.slots.lock().unwrap().is_empty());
        Ok(())
    }

    #[test]
    fn snapshot_keeps_only_exact_live_owner_roles_until_original_use_finishes() -> Result<()> {
        let registry = TaskQueryRegistry::default();
        let first = registry.register(&scope(), 7, output(&["first"]))?;
        let old = registry.register(&scope(), 6, output(&["old-epoch"]))?;
        let foreign = InputEvidenceScope {
            identity_incarnation: 2,
            ..scope()
        };
        let successor = registry.register(&foreign, 7, output(&["new-inc"]))?;
        let frozen = registry.snapshot(&scope(), 7)?;
        assert_eq!(frozen.selection, first.selection().clone());
        assert_eq!(
            frozen.selection.required_keys,
            BTreeSet::from([TaskKey::new(TaskFamily::Task, "first")])
        );
        drop(first);
        drop(frozen);
        let next = registry.snapshot(&scope(), 7)?;
        assert_eq!(
            next.selection,
            TaskQuerySelection::default(),
            "durable coverage cannot inherit a dropped query role"
        );
        drop((next, old, successor));
        Ok(())
    }

    #[test]
    fn weak_registry_never_keeps_runtime_or_query_owner_alive() -> Result<()> {
        let registry = TaskQueryRegistry::default();
        let weak = Arc::downgrade(&registry.0);
        let lease = registry.register(&scope(), 1, output(&["held"]))?;
        drop(registry);
        assert!(
            weak.upgrade().is_none(),
            "query must not retain its registry or owner"
        );
        assert_eq!(
            lease.selection().output_task_ids,
            BTreeSet::from(["held".into()])
        );
        drop(lease);
        Ok(())
    }

    #[test]
    fn simultaneous_run_once_sessions_keep_earliest_live_birth_cursor_and_all_roles() -> Result<()>
    {
        let registry = TaskQueryRegistry::default();
        let required = [TaskKey::new(
            TaskFamily::ResultSettlement,
            "required-result",
        )];
        let first = registry.register(
            &scope(),
            1,
            TaskQuerySpec {
                required_keys: &required,
                output_task_ids: &["output"],
                reply_message_ids: &["reply"],
                parent_turn_ids: &["parent-turn"],
                birth_after: Some(17),
            },
        )?;
        let second = registry.register(
            &scope(),
            1,
            TaskQuerySpec {
                birth_after: Some(31),
                ..Default::default()
            },
        )?;
        let both = registry.snapshot(&scope(), 1)?;
        assert_eq!(both.selection.birth_after, Some(17));
        assert_eq!(
            both.selection.reply_message_ids,
            BTreeSet::from(["reply".into()])
        );
        assert!(both.selection.required_keys.contains(&required[0]));
        assert!(both.selection.parent_turn_ids.contains("parent-turn"));
        drop((both, first));
        let remaining = registry.snapshot(&scope(), 1)?;
        assert_eq!(remaining.selection.birth_after, Some(31));
        assert!(remaining.selection.required_keys.is_empty());
        assert!(remaining.selection.parent_turn_ids.is_empty());
        drop((remaining, second));
        Ok(())
    }

    #[test]
    fn contended_last_drop_reclaims_dead_slots_before_retry() -> Result<()> {
        let registry = TaskQueryRegistry::default();
        let lease = registry.register(&scope(), 1, output(&["released"]))?;
        let slots = registry.0.slots.lock().unwrap();
        drop(lease);
        assert_eq!(slots.len(), 1, "contended last drop leaves a Weak slot");
        drop(slots);
        let empty = registry.snapshot(&scope(), 1)?;
        assert_eq!(empty.selection, TaskQuerySelection::default());
        assert!(registry.0.slots.lock().unwrap().is_empty());
        let retry = registry.register(&scope(), 1, output(&["retry"]))?;
        let read = registry.snapshot(&scope(), 1)?;
        assert_eq!(
            read.selection.output_task_ids,
            BTreeSet::from(["retry".into()])
        );
        drop((read, retry));
        Ok(())
    }
}

/// Caller-owned IDs are borrowed until all copies and slots are accounted.
#[derive(Default)]
pub(crate) struct TaskQuerySpec<'a> {
    pub required_keys: &'a [TaskKey],
    pub output_task_ids: &'a [&'a str],
    pub reply_message_ids: &'a [&'a str],
    pub parent_turn_ids: &'a [&'a str],
    pub birth_after: Option<u64>,
}

#[derive(Default)]
struct QueryRegistryInner {
    next: AtomicU64,
    slots: Mutex<BTreeMap<u64, QuerySlot>>,
}

struct QuerySlot {
    lease: Weak<QueryLeaseInner>,
}

#[derive(Clone, Default)]
pub(in crate::runtime) struct TaskQueryRegistry(Arc<QueryRegistryInner>);

struct QueryLeaseInner {
    id: u64,
    scope: InputEvidenceScope,
    owner_epoch: u64,
    selection: TaskQuerySelection,
    registry: Weak<QueryRegistryInner>,
}
impl Drop for QueryLeaseInner {
    fn drop(&mut self) {
        if let Some(registry) = self.registry.upgrade() {
            // A snapshot can drop the last upgraded Arc while holding this
            // mutex; it removes dead slots before releasing that same lock.
            if let Ok(mut slots) = registry.slots.try_lock() {
                slots.remove(&self.id);
            };
        }
    }
}

pub(crate) struct TaskQueryLease(Arc<QueryLeaseInner>);
impl TaskQueryLease {
    pub fn selection(&self) -> &TaskQuerySelection {
        &self.0.selection
    }
}

/// Frozen selectors and their original live allocations survive one actor TX.
pub(in crate::runtime) struct TaskQuerySnapshot {
    pub selection: TaskQuerySelection,
    _leases: Vec<Arc<QueryLeaseInner>>,
}

/// Live roles from one actual Runtime instance under its held owner. No root,
/// Runtime, DB or registry backreference escapes with this recovery selection.
pub(crate) struct TaskRecoveryQueries {
    owner_epoch: u64,
    snapshot: TaskQuerySnapshot,
    input: Option<super::input_query_roles::InputQueryRoles>,
    current: Option<super::current_queries::CurrentRoles>,
}
impl TaskRecoveryQueries {
    pub(in crate::runtime) fn input_for(
        &self,
        scope: &InputEvidenceScope,
        epoch: u64,
    ) -> Option<&super::input_query_roles::InputQueryRoles> {
        self.selection_for(scope, epoch).and(self.input.as_ref())
    }
    pub(in crate::runtime) fn current_for(
        &self,
        scope: &InputEvidenceScope,
        epoch: u64,
    ) -> Option<&super::current_queries::CurrentRoles> {
        self.selection_for(scope, epoch).and(self.current.as_ref())
    }
    pub(crate) fn selection_for(
        &self,
        scope: &InputEvidenceScope,
        epoch: u64,
    ) -> Option<&TaskQuerySelection> {
        self.selection_for_owner(&scope.agent_id, scope.identity_incarnation, epoch)
    }
    pub(crate) fn selection_for_owner(
        &self,
        agent: &str,
        incarnation: u64,
        epoch: u64,
    ) -> Option<&TaskQuerySelection> {
        (self.owner_epoch == epoch
            && self.snapshot._leases.first().is_some_and(|lease| {
                lease.scope.agent_id == agent && lease.scope.identity_incarnation == incarnation
            }))
        .then_some(&self.snapshot.selection)
    }
}

fn validate_id(id: &str) -> Result<()> {
    anyhow::ensure!(!id.is_empty(), "Task query selector ID is empty");
    Ok(())
}

impl TaskQueryRegistry {
    pub(in crate::runtime) fn validate_lease(
        &self,
        lease: &TaskQueryLease,
        scope: &InputEvidenceScope,
        owner_epoch: u64,
    ) -> Result<()> {
        anyhow::ensure!(
            lease.0.scope == *scope
                && lease.0.owner_epoch == owner_epoch
                && Weak::ptr_eq(&lease.0.registry, &Arc::downgrade(&self.0)),
            "Task query lease belongs to another runtime scope or owner"
        );
        Ok(())
    }

    pub fn register(
        &self,
        scope: &InputEvidenceScope,
        owner_epoch: u64,
        spec: TaskQuerySpec<'_>,
    ) -> Result<TaskQueryLease> {
        anyhow::ensure!(
            scope.identity_incarnation > 0 && owner_epoch > 0,
            "Task query requires an exact published owner"
        );
        validate_id(&scope.agent_id)?;
        for key in spec.required_keys {
            validate_id(&key.id)?;
        }
        for id in spec.output_task_ids {
            validate_id(id)?;
        }
        for id in spec.reply_message_ids {
            validate_id(id)?;
        }
        for id in spec.parent_turn_ids {
            validate_id(id)?;
        }
        let mut slots = self
            .0
            .slots
            .lock()
            .map_err(|_| anyhow::anyhow!("Task query registry poisoned"))?;
        slots.retain(|_, value| value.lease.strong_count() > 0);
        let mut id = self.0.next.load(Ordering::Relaxed);
        loop {
            let next = id.checked_add(1).context("Task query lease ID exhausted")?;
            match self
                .0
                .next
                .compare_exchange_weak(id, next, Ordering::Relaxed, Ordering::Relaxed)
            {
                Ok(_) => break,
                Err(current) => id = current,
            }
        }
        let mut selection = TaskQuerySelection {
            required_keys: spec.required_keys.iter().cloned().collect(),
            output_task_ids: spec
                .output_task_ids
                .iter()
                .map(|id| (*id).to_owned())
                .collect(),
            reply_message_ids: spec
                .reply_message_ids
                .iter()
                .map(|id| (*id).to_owned())
                .collect(),
            parent_turn_ids: spec
                .parent_turn_ids
                .iter()
                .map(|id| (*id).to_owned())
                .collect(),
            birth_after: spec.birth_after,
        };
        selection.required_keys.extend(
            selection
                .output_task_ids
                .iter()
                .map(|id| TaskKey::new(TaskFamily::Task, id)),
        );
        let lease = Arc::new(QueryLeaseInner {
            id,
            scope: scope.clone(),
            owner_epoch,
            selection,
            registry: Arc::downgrade(&self.0),
        });
        slots.insert(
            id,
            QuerySlot {
                lease: Arc::downgrade(&lease),
            },
        );
        Ok(TaskQueryLease(lease))
    }

    fn recovery_snapshot(
        &self,
        agent: &str,
        incarnation: u64,
        epoch: u64,
    ) -> Result<Option<TaskRecoveryQueries>> {
        let first = {
            let mut slots = self
                .0
                .slots
                .lock()
                .map_err(|_| anyhow::anyhow!("Task query registry poisoned"))?;
            slots.retain(|_, value| value.lease.strong_count() > 0);
            let first = slots
                .values()
                .filter_map(|slot| slot.lease.upgrade())
                .find(|lease| {
                    lease.scope.agent_id == agent
                        && lease.scope.identity_incarnation == incarnation
                        && lease.owner_epoch == epoch
                });
            slots.retain(|_, value| value.lease.strong_count() > 0);
            first
        };
        let Some(first) = first else { return Ok(None) };
        let snapshot = self.snapshot(&first.scope, epoch)?;
        Ok(Some(TaskRecoveryQueries {
            owner_epoch: epoch,
            snapshot,
            input: None,
            current: None,
        }))
    }

    pub fn snapshot(
        &self,
        scope: &InputEvidenceScope,
        owner_epoch: u64,
    ) -> Result<TaskQuerySnapshot> {
        let mut slots = self
            .0
            .slots
            .lock()
            .map_err(|_| anyhow::anyhow!("Task query registry poisoned"))?;
        slots.retain(|_, value| value.lease.strong_count() > 0);
        let mut selection = TaskQuerySelection::default();
        let mut leases = Vec::new();
        for weak in slots.values() {
            let Some(lease) = weak.lease.upgrade() else {
                continue;
            };
            if lease.scope != *scope || lease.owner_epoch != owner_epoch {
                continue;
            }
            selection
                .required_keys
                .extend(lease.selection.required_keys.iter().cloned());
            selection
                .output_task_ids
                .extend(lease.selection.output_task_ids.iter().cloned());
            selection
                .reply_message_ids
                .extend(lease.selection.reply_message_ids.iter().cloned());
            selection
                .parent_turn_ids
                .extend(lease.selection.parent_turn_ids.iter().cloned());
            if let Some(cursor) = lease.selection.birth_after {
                selection.birth_after =
                    Some(selection.birth_after.map_or(cursor, |old| old.min(cursor)));
            }
            leases.push(lease);
        }
        slots.retain(|_, value| value.lease.strong_count() > 0);
        Ok(TaskQuerySnapshot {
            selection,
            _leases: leases,
        })
    }
}

impl super::RuntimeHandle {
    pub(crate) fn task_recovery_queries(
        &self,
        reservation: &super::mutation_owner::MutationReservation,
        _record_limit: usize,
        _byte_limit: usize,
    ) -> Result<Option<TaskRecoveryQueries>> {
        reservation.validate_owner(&self.inner.mutation_owner, "task_recovery_queries")?;
        let mut roles = self.inner.task_queries.recovery_snapshot(
            reservation.agent_id(),
            reservation.identity_incarnation(),
            reservation.owner_epoch(),
        )?;
        if let Some(roles) = &mut roles {
            let scope = InputEvidenceScope {
                agent_id: reservation.agent_id().to_owned(),
                identity_incarnation: reservation.identity_incarnation(),
            };
            roles.input = Some(self.inner.input_queries.snapshot(
                &scope,
                reservation.owner_epoch(),
                &self.inner.input_evidence_budget,
            )?);
            roles.current = Some(self.inner.current_queries.snapshot(
                &scope,
                reservation.owner_epoch(),
                None,
                &self.inner.input_evidence_budget,
            )?);
        }
        Ok(roles)
    }

    /// Pure registration of an explicit query; acquisition is a separate actor.
    pub(crate) fn register_task_query(&self, spec: TaskQuerySpec<'_>) -> Result<TaskQueryLease> {
        let root = self
            .inner
            .mutation_owner
            .capture()?
            .context("Task query root is unpublished")?;
        anyhow::ensure!(
            root.state.id == self.inner.mutation_owner.agent_id()
                && root.token.identity_incarnation == self.inner.identity_incarnation,
            "Task query root scope differs"
        );
        let scope = InputEvidenceScope {
            agent_id: self.inner.mutation_owner.agent_id().to_owned(),
            identity_incarnation: self.inner.identity_incarnation,
        };
        self.inner
            .task_queries
            .register(&scope, root.token.owner_epoch, spec)
    }
}

/// A RunOnce role is bounded metadata; it retains no Runtime/root/DB.
pub(crate) struct TaskBirthSession {
    cursor: u64,
    lease: TaskQueryLease,
    input_lease: super::input_query_roles::InputQueryLease,
    current_lease: super::current_queries::CurrentQueryLease,
}
impl std::fmt::Debug for TaskBirthSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TaskBirthSession")
            .field("cursor", &self.cursor)
            .finish()
    }
}
impl super::RuntimeHandle {
    /// Cursor and lease registration share one held published owner, so a
    /// native ACK cannot fall between baseline selection and role admission.
    pub(crate) async fn begin_task_birth_session(
        &self,
    ) -> Result<(Arc<crate::types::AgentState>, TaskBirthSession)> {
        let reservation = self.inner.mutation_owner.reserve().await?;
        let root = reservation
            .capture_ready_snapshot()?
            .context("Task birth session root is unpublished")?;
        if root
            .input_evidence
            .as_ref()
            .is_some_and(|inputs| inputs.query_coverage().is_ok())
            && root
                .current
                .as_ref()
                .is_some_and(|current| current.query.is_some())
        {
            return self.register_birth_session(&root);
        }
        drop(reservation);
        // Only a missing frontier needs an explicit preparation actor. Once
        // prepared, session registration remains a pure held-owner operation.
        let mut mutation = self.begin_mutation().await?;
        let (_, record_limit, byte_limit) = mutation.context_input_evidence_policy()?;
        // Establish only a birth frontier under this same held owner. A
        // cursor is metadata, not permission to read historical Input bodies.
        let request = crate::runtime_db::input_evidence_snapshot::InputEvidenceLoadRequest {
            query: Some(super::resident_input_evidence::InputQueryRead {
                selection: Default::default(),
                ledger: self.inner.input_evidence_budget.clone(),
            }),
            windows: Vec::new(),
            mandatory_roots: Default::default(),
            interrupted_sources: Default::default(),
            selected_completion_brief_ids: Default::default(),
            record_limit,
            byte_limit,
        };
        mutation.prepare_owner_input_request(&request, 0).await?;
        mutation.prepare_current_query(None).await?;
        let root = self
            .inner
            .mutation_owner
            .capture()?
            .context("Task birth session root is unpublished")?;
        self.register_birth_session(&root)
    }

    fn register_birth_session(
        &self,
        root: &super::resident_state::AgentSnapshot,
    ) -> Result<(Arc<crate::types::AgentState>, TaskBirthSession)> {
        let tasks = root.tasks.as_ref().ok_or(TaskReadError::IncompleteActive)?;
        anyhow::ensure!(
            root.state.id == self.inner.mutation_owner.agent_id()
                && tasks.scope().agent_id == root.state.id
                && tasks.scope().identity_incarnation == root.token.identity_incarnation
                && root.token.identity_incarnation == self.inner.identity_incarnation,
            "Task birth session publication scope differs"
        );
        let cursor = tasks
            .coverage()
            .query
            .birth_cursor
            .ok_or(TaskReadError::IncompleteQuery)?;
        let input_source = root
            .input_evidence
            .as_ref()
            .context("Input birth session root is unpublished")?
            .query_coverage()?;
        let input_lease = self.inner.input_queries.register(
            tasks.scope(),
            root.token.owner_epoch,
            &super::resident_input_evidence::InputQuerySelection {
                birth_after: Some(input_source.birth_cursor),
                ..Default::default()
            },
            &self.inner.input_evidence_budget,
        )?;
        let current = root
            .current
            .as_ref()
            .and_then(|current| current.query.as_ref())
            .context("Current birth frontier is unpublished")?;
        let current_lease = self.inner.current_queries.register(
            tasks.scope(),
            root.token.owner_epoch,
            crate::runtime_db::current_query::CurrentSelection {
                events_after: Some(current.event_cursor),
                ..Default::default()
            },
            &self.inner.input_evidence_budget,
        )?;
        let lease = self.inner.task_queries.register(
            tasks.scope(),
            root.token.owner_epoch,
            TaskQuerySpec {
                birth_after: Some(cursor),
                ..Default::default()
            },
        )?;
        Ok((
            root.state.clone(),
            TaskBirthSession {
                cursor,
                lease,
                input_lease,
                current_lease,
            },
        ))
    }
    fn validate_task_birth_session_from_root(
        &self,
        session: &TaskBirthSession,
        root: &super::resident_state::AgentSnapshot,
    ) -> Result<()> {
        let tasks = root.tasks.as_ref().ok_or(TaskReadError::IncompleteActive)?;
        anyhow::ensure!(
            root.state.id == self.inner.mutation_owner.agent_id()
                && tasks.scope().agent_id == root.state.id
                && tasks.scope().identity_incarnation == root.token.identity_incarnation
                && root.token.identity_incarnation == self.inner.identity_incarnation,
            "Task birth session scope differs"
        );
        self.inner.task_queries.validate_lease(
            &session.lease,
            tasks.scope(),
            root.token.owner_epoch,
        )?;
        self.inner.input_queries.validate_lease(
            &session.input_lease,
            tasks.scope(),
            root.token.owner_epoch,
        )?;
        // The Input frontier is checked independently of Task body authority.
        self.inner.current_queries.validate(
            &session.current_lease,
            tasks.scope(),
            root.token.owner_epoch,
            &self.inner.input_evidence_budget,
        )?;
        let source = root
            .input_evidence
            .as_ref()
            .context("Input birth session root is unpublished")?
            .query_coverage()?;
        source.validate_selection(session.input_lease.selection())?;
        Ok(())
    }
}

#[path = "run_once_reads.rs"]
mod run_once_reads;
#[cfg(test)]
pub(crate) use run_once_reads::{exec_command_event_task_id, run_tool_task_id};
pub(crate) use run_once_reads::{RunOnceOwnedRecords, RunOnceRead};

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
mod birth_session_tests {
    use super::*;
    use crate::{runtime::tests::support::LifecycleHarness, types::*};
    fn task(id: &str) -> TaskRecord {
        TaskRecord {
            id: id.into(),
            agent_id: "default".into(),
            kind: TaskKind::CommandTask,
            status: TaskStatus::Queued,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
            parent_message_id: None,
            work_item_id: None,
            summary: None,
            detail: None,
            recovery: None,
        }
    }
    #[tokio::test]
    async fn run_once_birth_sessions_and_status_are_pure_after_task_identity_state_tables_are_forbidden(
    ) -> Result<()> {
        let harness = LifecycleHarness::new();
        let runtime = harness.runtime();
        let (_, first) = runtime.begin_task_birth_session().await?;
        assert!(runtime
            .capture_run_once(&first)?
            .task_ids()?
            .next()
            .is_none());
        let mut existing = task("first-session-task");
        runtime
            .persist_task_transition(&existing, "task_queued")
            .await?;
        let (_, later) = runtime.begin_task_birth_session().await?;
        existing.status = TaskStatus::Running;
        existing.updated_at = chrono::Utc::now();
        runtime
            .persist_task_transition(&existing, "task_running")
            .await?;
        runtime
            .persist_task_transition(&task("later-session-task"), "task_queued")
            .await?;
        runtime.runtime_db().transaction(|tx| {
            tx.execute_batch(
                "ALTER TABLE tasks RENAME TO tasks_run_once_forbidden;
                ALTER TABLE task_result_settlements RENAME TO results_run_once_forbidden;
                ALTER TABLE agent_states RENAME TO states_run_once_forbidden;
                ALTER TABLE agent_identities RENAME TO identities_run_once_forbidden;",
            )?;
            Ok(())
        })?;
        let first_hold = runtime.capture_run_once(&first)?;
        let first_ids = first_hold
            .task_ids()?
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let later_hold = runtime.capture_run_once(&later)?;
        let later_ids = later_hold
            .task_ids()?
            .map(str::to_owned)
            .collect::<Vec<_>>();
        assert_eq!(first_ids, vec!["first-session-task", "later-session-task"]);
        assert_eq!(later_ids, vec!["later-session-task"]);
        assert_eq!(
            first_hold.task_output_status("later-session-task")?,
            TaskStatus::Queued
        );
        let (_, empty) = runtime.begin_task_birth_session().await?;
        assert!(runtime
            .capture_run_once(&empty)?
            .task_ids()?
            .next()
            .is_none());
        let (records, _, records_hold) =
            runtime.run_once_records(runtime.capture_run_once(&first)?)?;
        assert_eq!(records.len(), 2);
        drop((
            records,
            records_hold,
            first_ids,
            first_hold,
            later_ids,
            later_hold,
            empty,
        ));
        Ok(())
    }
    #[tokio::test]
    async fn birth_session_cannot_capture_a_different_runtime_with_the_same_scoped_identity(
    ) -> Result<()> {
        let first = LifecycleHarness::new();
        let other = LifecycleHarness::new();
        let (_, session) = first.runtime().begin_task_birth_session().await?;
        let error = other.runtime().capture_run_once(&session).unwrap_err();
        assert!(error.to_string().contains("another runtime scope or owner"));
        Ok(())
    }
    #[tokio::test]
    async fn output_readiness_uses_received_status_metadata_without_message_body_sql() -> Result<()>
    {
        let harness = LifecycleHarness::new();
        let runtime = harness.runtime();
        let (_, session) = runtime.begin_task_birth_session().await?;
        let task = task("received-readiness-task");
        let mut source = MessageEnvelope::new(
            "default",
            MessageKind::TaskStatus,
            MessageOrigin::Task {
                task_id: task.id.clone(),
            },
            AuthorityClass::RuntimeInstruction,
            Priority::Next,
            MessageBody::Text {
                text: "large output is not a status read".repeat(4096),
            },
        )
        .with_admission(
            MessageDeliverySurface::TaskRejoin,
            AdmissionContext::RuntimeOwned,
        );
        source.task_id = Some(task.id.clone());
        source.metadata = Some(
            serde_json::json!({"task_id":task.id,"task_kind":"command_task","task_status":"completed"}),
        );
        runtime
            .persist_task_transition_with_message(&task, "task_queued", &source)
            .await?;
        runtime.runtime_db().transaction(|tx| {tx.execute_batch("ALTER TABLE messages RENAME TO messages_status_body_forbidden;ALTER TABLE tasks RENAME TO tasks_status_body_forbidden;")?;Ok(())})?;
        assert_eq!(
            runtime
                .capture_run_once_statuses(&session)?
                .task_output_status(&task.id)?,
            TaskStatus::Completed
        );
        Ok(())
    }
    #[tokio::test]
    async fn completed_reply_owner_uses_complete_relation_original_order_and_one_pure_root(
    ) -> Result<()> {
        let harness = LifecycleHarness::new();
        let runtime = harness.runtime();
        let first = runtime
            .create_work_item("first reply owner".into(), None, None, vec![])
            .await?;
        let second = runtime
            .create_work_item("second reply owner".into(), None, None, vec![])
            .await?;
        let ended = runtime
            .create_work_item("ended reply owner".into(), None, None, vec![])
            .await?;
        runtime
            .complete_work_item(ended.id.clone(), Vec::new())
            .await?;
        let role = runtime.register_task_query(TaskQuerySpec {
            reply_message_ids: &["reply-evidence", "empty-reply"],
            ..Default::default()
        })?;
        let base: chrono::DateTime<chrono::Utc> = "2026-10-01T00:00:00.123Z".parse()?;
        for index in 0..132 {
            let mut row = task(&format!("z-reply-{index:03}"));
            row.kind = TaskKind::AgentMessageWait;
            row.status = TaskStatus::Completed;
            row.created_at = base + chrono::Duration::nanoseconds(100);
            row.updated_at = row.created_at;
            row.work_item_id = Some(first.id.clone());
            row.detail = Some(serde_json::json!({"message_id":"reply-evidence"}));
            if index == 0 {
                row.id = "a-first".into();
                row.created_at = base + chrono::Duration::nanoseconds(900);
                row.work_item_id = Some(second.id.clone());
            } else if index == 1 {
                row.created_at = base - chrono::Duration::seconds(2);
                row.work_item_id = None;
                row.detail = Some(
                    serde_json::json!({"message_id":"reply-evidence","work_item_id":first.id}),
                );
            } else if index == 2 {
                row.created_at = base - chrono::Duration::seconds(1);
                row.work_item_id = Some("absent-open-owner".into());
            } else if index == 3 {
                row.created_at = base - chrono::Duration::seconds(3);
                row.work_item_id = Some(ended.id.clone());
            }
            runtime
                .persist_task_transition(&row, "task_completed")
                .await?;
        }
        let expected = runtime
            .runtime_db()
            .tasks()
            .message_waits_for_reply("default", "reply-evidence")?
            .into_iter()
            .filter_map(|task| task.work_item_id)
            .find(|id| id == &first.id || id == &second.id);
        assert_eq!(expected.as_deref(), Some(second.id.as_str()));
        let mut owner = runtime.begin_mutation().await?;
        owner.prepare_owner_task_query(&role).await?;
        let request = owner.reply_work_owner_request(&role, "reply-evidence")?;
        owner.prepare_owner_work_request(&request).await?;
        let actual = owner.capture_reply_work_owner(&role, "reply-evidence")?;
        assert_eq!(actual, expected);
        assert!(owner
            .capture_reply_work_owner(&role, "empty-reply")?
            .is_none());
        assert!(owner
            .capture_reply_work_owner(&role, "unobserved-reply")
            .is_err());
        runtime.runtime_db().transaction(|tx| {
            tx.execute_batch(
                "ALTER TABLE tasks RENAME TO reply_tasks_forbidden;
                ALTER TABLE work_items RENAME TO reply_work_forbidden;
                ALTER TABLE agent_states RENAME TO reply_state_forbidden;
                ALTER TABLE agent_identities RENAME TO reply_identity_forbidden;",
            )?;
            Ok(())
        })?;
        assert_eq!(
            owner.capture_reply_work_owner(&role, "reply-evidence")?,
            expected
        );
        Ok(())
    }
}

#[path = "task_query_recovery.rs"]
mod recovery;

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
#[path = "task_query_recovery_tests.rs"]
mod recovery_tests;
