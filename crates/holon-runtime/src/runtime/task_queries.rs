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
mod tests;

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
            .current
            .as_ref()
            .is_some_and(|current| current.query.is_some())
        {
            return self.register_birth_session(&root);
        }
        drop(reservation);
        // Only a missing Current frontier needs an explicit preparation actor.
        // Once prepared, session registration remains a pure held-owner
        // operation without overwriting `AgentSnapshot.input_evidence` (#6049).
        let mut mutation = self.begin_mutation().await?;
        if mutation
            .capture_published_root()?
            .current
            .as_ref()
            .and_then(|current| current.query.as_ref())
            .is_none()
        {
            mutation.prepare_current_query(None).await?;
        }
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
        let input_birth_cursor = self.runtime_db().read_for_preparation_labelled(
            "task_birth_session.input_cursor",
            |tx| {
                let read = crate::runtime_db::context_inputs::ContextDurableRead::new(
                    tx,
                    &tasks.scope().agent_id,
                )
                .scope_read()?;
                anyhow::ensure!(
                    read.facts().state.as_deref() == Some(root.state.as_ref())
                        && read.facts().control_revision.is_some(),
                    "Task birth session canonical State changed during cursor read"
                );
                let _fenced_reader =
                    crate::runtime_db::cached_scoped_evidence_reader::CachedScopedEvidenceReader::new(
                        tx,
                        tasks.scope().clone(),
                        &read,
                        super::versioned_domain::ScopeLiveness::ActiveOnly,
                        read.facts().control_revision,
                    )?
                    .with_task_revision(tasks.scope(), tasks.coverage().revision)?;
                crate::runtime_db::input_evidence_snapshot::read_scoped_birth_cursor_tx(
                    tx,
                    tasks.scope(),
                    &read,
                )
            },
        )?;
        let post_root = self
            .inner
            .mutation_owner
            .capture()?
            .context("Task birth session root is unpublished")?;
        anyhow::ensure!(
            post_root.token == root.token,
            "Task birth session publication token changed during cursor read"
        );
        let input_lease = self.inner.input_queries.register(
            tasks.scope(),
            root.token.owner_epoch,
            &super::resident_input_evidence::InputQuerySelection {
                birth_after: Some(input_birth_cursor),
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
mod birth_session_tests;

#[path = "task_query_recovery.rs"]
mod recovery;

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
#[path = "task_query_recovery_tests.rs"]
mod recovery_tests;
