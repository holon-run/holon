//! Focused durable handoff for original Control cancellation obligations.
//!
//! Missing process memory is not completion evidence. Startup proof covers
//! cooperative runtime producers, never an unobserved surviving OS process.

use super::{control_cancellation::ControlJoinLease, RuntimeHandle};
use crate::{
    runtime_db::{
        control_transition::{
            ControlCancellationKind, ControlCancellationTarget, ControlKey, ControlObligationState,
        },
        RuntimeDb, RuntimeDbLock,
    },
    types::{TaskKind, TaskRecord, TaskStatus, TimerStatus},
};
use anyhow::{ensure, Context, Result};
use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex as StdMutex, Weak},
};
use tokio::sync::{MutexGuard, Notify};

/// Only Host's pre-activation recovery path may mint this. Its caller has
/// checked the fleet has never activated and has no loaded/temporary/draining
/// runtimes, while holding this handoff guard and its real serve lease.
/// Borrowing both prevents the proof escaping the protected startup window.
pub(crate) struct ControlStartupProof<'a> {
    database: PathBuf,
    observation_id: String,
    _lease: &'a RuntimeDbLock,
    _handoff: &'a MutexGuard<'a, ()>,
}
impl<'a> ControlStartupProof<'a> {
    pub(crate) fn for_pre_activation_host(
        db: &RuntimeDb,
        lease: &'a RuntimeDbLock,
        expected_maintenance_path: &Path,
        handoff: &'a MutexGuard<'a, ()>,
    ) -> Result<Self> {
        ensure!(
            lease.path() == expected_maintenance_path,
            "Control startup serve lease path mismatch"
        );
        Ok(Self {
            database: db.path().to_owned(),
            observation_id: uuid::Uuid::new_v4().to_string(),
            _lease: lease,
            _handoff: handoff,
        })
    }
    fn evidence(&self, db: &RuntimeDb) -> Result<Value> {
        ensure!(
            db.path() == self.database,
            "Control startup proof database mismatch"
        );
        Ok(
            json!({"proof":"exclusive_pre_activation_process_recovery", "observation_id":self.observation_id,
            "original_runtime_producer_absent":true,"os_process_joined":false}),
        )
    }
}

#[derive(Clone)]
enum RegistrationState {
    Preparing(usize),
    NeverStarted,
    Attached(Weak<ControlJoinLease>),
    Joined { lease_id: String },
    UnprovenExternal,
}
struct RegistrationIdentity {
    id: String,
    agent_id: String,
    kind: TaskKind,
    created_at: DateTime<Utc>,
    rejoin: Option<crate::domain::execution_protocol::RejoinFence>,
    raw_rejoin: Option<super::task_generation::TaskRejoinGeneration>,
}
impl From<&TaskRecord> for RegistrationIdentity {
    fn from(task: &TaskRecord) -> Self {
        Self {
            id: task.id.clone(),
            agent_id: task.agent_id.clone(),
            kind: task.kind,
            created_at: task.created_at,
            rejoin: task.rejoin_fence().ok(),
            raw_rejoin: super::task_generation::TaskRejoinGeneration::of(task),
        }
    }
}
pub(super) struct ControlRegistrationRecord {
    identity: RegistrationIdentity,
    incarnation: u64,
    owner_epoch: u64,
    may_prove_never_started: bool,
    state: StdMutex<RegistrationState>,
    changed: Notify,
}
impl ControlRegistrationRecord {
    fn matches_task(&self, task: &TaskRecord, incarnation: u64, owner_epoch: u64) -> bool {
        self.identity.id == task.id
            && self.identity.agent_id == task.agent_id
            && self.identity.kind == task.kind
            && self.identity.created_at == task.created_at
            && self.identity.raw_rejoin.is_some_and(|original| {
                Some(original) == super::task_generation::TaskRejoinGeneration::of(task)
            })
            && self.incarnation == incarnation
            && self.owner_epoch == owner_epoch
    }
    fn matches_target(&self, key: &ControlKey, target: &ControlCancellationTarget) -> bool {
        target.target_kind == ControlCancellationKind::Task
            && self.identity.id == target.target_identity
            && self.identity.agent_id == key.agent_id
            && self.incarnation == key.identity_incarnation
            && target.target_generation.get("created_at") == Some(&json!(self.identity.created_at))
            && target.target_generation.get("rejoin") == Some(&json!(self.identity.rejoin))
            && self.identity.raw_rejoin.is_some_and(|original| {
                original.matches_control_original(&target.target_generation)
            })
            && target.target_generation.get("owner_epoch") == Some(&json!(self.owner_epoch))
    }
    pub(super) fn attach(&self, lease: &Arc<ControlJoinLease>) {
        *self.state.lock().expect("Control registration poisoned") =
            RegistrationState::Attached(Arc::downgrade(lease));
        self.changed.notify_waiters();
    }
    pub(super) fn joined(&self, lease_id: &str) {
        *self.state.lock().expect("Control registration poisoned") = RegistrationState::Joined {
            lease_id: lease_id.into(),
        };
        self.changed.notify_waiters();
    }
    async fn proof(
        &self,
        key: &ControlKey,
        target: &ControlCancellationTarget,
    ) -> Result<Option<Value>> {
        ensure!(
            self.matches_target(key, target),
            "Control registration belongs to a different original generation"
        );
        loop {
            let notified = self.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let state = self
                .state
                .lock()
                .expect("Control registration poisoned")
                .clone();
            match state {
                RegistrationState::Preparing(_) => notified.await,
                RegistrationState::NeverStarted => {
                    return Ok(Some(json!({"proof":"registered_original_never_spawned",
                    "created_at":self.identity.created_at,"rejoin":self.identity.rejoin,"owner_epoch":self.owner_epoch})))
                }
                RegistrationState::Joined { lease_id } => {
                    return Ok(Some(
                        json!({"proof":"original_registered_monitor_joined","runtime_lease_id":lease_id}),
                    ))
                }
                RegistrationState::Attached(lease) => {
                    let Some(lease) = lease.upgrade() else {
                        return Ok(None);
                    };
                    lease.join().await?;
                    self.joined(lease.lease_id());
                }
                RegistrationState::UnprovenExternal => return Ok(None),
            }
        }
    }
    fn reaped(&self) -> bool {
        matches!(
            *self.state.lock().expect("Control registration poisoned"),
            RegistrationState::Joined { .. }
        )
    }
}

/// This ticket is declared before the corresponding active Task SQL. Dropping
/// a pure runtime registration before spawn is proof only together with a
/// fresh canonical terminal Task check. Command/child producers never get that
/// inference because an independent external producer may already exist.
pub(super) struct ControlRegistrationTicket(Arc<ControlRegistrationRecord>);
impl Drop for ControlRegistrationTicket {
    fn drop(&mut self) {
        let mut state = self.0.state.lock().expect("Control registration poisoned");
        if let RegistrationState::Preparing(count) = &mut *state {
            *count -= 1;
            if *count == 0 {
                *state = if self.0.may_prove_never_started {
                    RegistrationState::NeverStarted
                } else {
                    RegistrationState::UnprovenExternal
                };
            }
        }
        self.0.changed.notify_waiters();
    }
}
#[derive(Default)]
pub(super) struct ControlRegistrationLedger(
    StdMutex<BTreeMap<String, Arc<ControlRegistrationRecord>>>,
);
impl ControlRegistrationLedger {
    pub(super) fn before_active_task_sql(
        &self,
        task: &TaskRecord,
        incarnation: u64,
        owner_epoch: u64,
    ) -> ControlRegistrationTicket {
        let mut records = self.0.lock().expect("Control registration ledger poisoned");
        records.retain(|_, record| !record.reaped() || Arc::strong_count(record) > 1);
        let record = records.entry(task.id.clone()).or_insert_with(|| {
            Arc::new(ControlRegistrationRecord {
                identity: RegistrationIdentity::from(task),
                incarnation,
                owner_epoch,
                may_prove_never_started: matches!(
                    task.kind,
                    TaskKind::AgentMessageWait | TaskKind::SleepJob
                ),
                state: StdMutex::new(RegistrationState::Preparing(0)),
                changed: Notify::new(),
            })
        });
        if !record.matches_task(task, incarnation, owner_epoch) {
            *record = Arc::new(ControlRegistrationRecord {
                identity: RegistrationIdentity::from(task),
                incarnation,
                owner_epoch,
                may_prove_never_started: matches!(
                    task.kind,
                    TaskKind::AgentMessageWait | TaskKind::SleepJob
                ),
                state: StdMutex::new(RegistrationState::Preparing(0)),
                changed: Notify::new(),
            });
        }
        {
            let mut state = record.state.lock().expect("Control registration poisoned");
            match &mut *state {
                RegistrationState::Preparing(count) => *count += 1,
                RegistrationState::NeverStarted => *state = RegistrationState::Preparing(1),
                _ => {}
            }
        }
        ControlRegistrationTicket(record.clone())
    }
    pub(super) fn for_task(&self, task: &TaskRecord) -> Option<Arc<ControlRegistrationRecord>> {
        self.0
            .lock()
            .expect("Control registration ledger poisoned")
            .get(&task.id)
            .filter(|record| {
                record.identity.agent_id == task.agent_id
                    && record.identity.created_at == task.created_at
                    && record.identity.raw_rejoin.is_some_and(|original| {
                        Some(original) == super::task_generation::TaskRejoinGeneration::of(task)
                    })
            })
            .cloned()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ControlCanonicalDisposition {
    Completed,
    DurablyHandedOff,
}

fn task_matches_target(
    task: &TaskRecord,
    key: &ControlKey,
    target: &ControlCancellationTarget,
) -> bool {
    task.id == target.target_identity
        && task.agent_id == key.agent_id
        && target.target_generation.get("created_at") == Some(&json!(task.created_at))
        && super::task_generation::control_terminal_rejoin_matches(task, &target.target_generation)
        && target.target.get("kind") == Some(&json!(task.kind))
        && target.target.get("recovery") == Some(&json!(task.recovery))
        && target.target.get("work_item_id") == Some(&json!(task.effective_work_item_id()))
        && matches!(
            task.status,
            TaskStatus::Interrupted
                | TaskStatus::Cancelled
                | TaskStatus::Completed
                | TaskStatus::Failed
        )
}
fn handoff(
    db: &RuntimeDb,
    key: &ControlKey,
    target: &ControlCancellationTarget,
    at: DateTime<Utc>,
    reason: &str,
) -> Result<ControlCanonicalDisposition> {
    db.mark_control_obligation_needs_attention(
        key,
        target,
        at,
        json!({"disposition":"durable_handoff",
        "reason":reason,"physical_completion_proven":false,"artifact_deleted":false}),
    )?;
    let saved = db
        .control_obligation(key, target)?
        .context("Control durable handoff disappeared")?;
    ensure!(
        matches!(
            saved.state,
            ControlObligationState::NeedsAttention | ControlObligationState::Completed
        ),
        "Control handoff not durable"
    );
    Ok(if saved.state == ControlObligationState::Completed {
        ControlCanonicalDisposition::Completed
    } else {
        ControlCanonicalDisposition::DurablyHandedOff
    })
}

/// Call only under the exact owner reservation (or the exclusive startup proof).
/// It never installs State, replays Control SQL, changes Task/Timer, or cleans FS.
fn settle_proven_target(
    db: &RuntimeDb,
    key: &ControlKey,
    target: &ControlCancellationTarget,
    proof: Option<Value>,
    at: DateTime<Utc>,
) -> Result<ControlCanonicalDisposition> {
    let saved = db
        .control_obligation(key, target)?
        .context("Control original obligation missing")?;
    if saved.state == ControlObligationState::Completed {
        return Ok(ControlCanonicalDisposition::Completed);
    }
    let canonical_terminal = match target.target_kind {
        ControlCancellationKind::Task => db
            .tasks()
            .latest(&target.target_identity)?
            .as_ref()
            .is_some_and(|task| task_matches_target(task, key, target)),
        ControlCancellationKind::TimerLoop => db
            .timers()
            .latest(&target.target_identity)?
            .is_some_and(|timer| {
                timer.agent_id == key.agent_id
                    && target.target_generation.get("created_at") == Some(&json!(timer.created_at))
                    && target.target_generation.get("fire_count") == Some(&json!(timer.fire_count))
                    && target.target_generation.get("next_fire_at")
                        == Some(&json!(timer.next_fire_at))
                    && matches!(
                        timer.status,
                        TimerStatus::Cancelled | TimerStatus::Completed
                    )
            }),
        ControlCancellationKind::Run => true, // original run is an in-process processing future
        ControlCancellationKind::Worktree => false, // separate dependency/artifact check
    };
    if canonical_terminal {
        if let Some(proof) = proof {
            db.complete_control_obligation(key, target, at, proof)?;
            return Ok(ControlCanonicalDisposition::Completed);
        }
    }
    handoff(
        db,
        key,
        target,
        at,
        if canonical_terminal {
            "original_producer_join_unproven"
        } else {
            "original_domain_replaced_missing_or_not_terminal"
        },
    )
}

/// Before any activation; caller holds all relevant owner permits as well as
/// the actual startup proof. Retired scopes are allowed, never successor State.
pub(crate) fn reconcile_control_scope_at_startup(
    db: &RuntimeDb,
    agent_id: &str,
    incarnation: u64,
    proof: &ControlStartupProof<'_>,
    at: DateTime<Utc>,
) -> Result<
    Vec<(
        ControlKey,
        ControlCancellationTarget,
        ControlCanonicalDisposition,
    )>,
> {
    let startup = proof.evidence(db)?;
    db.pending_control_obligations(agent_id, incarnation)?
        .into_iter()
        .map(|(key, target)| {
            let eligible = match target.target_kind {
                ControlCancellationKind::Run | ControlCancellationKind::TimerLoop => true,
                ControlCancellationKind::Task => matches!(
                    target.target.get("kind").and_then(Value::as_str),
                    Some("agent_message_wait" | "sleep_job")
                ),
                ControlCancellationKind::Worktree => false,
            };
            let disposition =
                settle_proven_target(db, &key, &target, eligible.then(|| startup.clone()), at)?;
            Ok((key, target, disposition))
        })
        .collect()
}

impl RuntimeHandle {
    /// Original obligation checkpoints do not need authority to mutate a current
    /// Active State. Retired metadata is allowed, but unknown/replaced owners are not.
    pub(super) async fn reserve_control_obligation_scope(
        &self,
        key: &ControlKey,
    ) -> Result<Vec<super::mutation_owner::MutationReservation>> {
        ensure!(
            key.agent_id == self.inner.mutation_owner.agent_id()
                && key.identity_incarnation == self.inner.identity_incarnation,
            "Control original obligation belongs to another identity incarnation"
        );
        let mut reservations = super::mutation_owner::MutationOwner::reserve_all(vec![self
            .inner
            .mutation_owner
            .clone()])
        .await?;
        self.reconcile_reserved_mutations(&mut reservations).await?;
        // Ready Metadata(None) is valid. Do not require or install an AgentState.
        self.inner.mutation_owner.capture()?;
        Ok(reservations)
    }

    /// One bootstrap/replay pass for this loaded identity only. Historical
    /// incarnations belong to Host's explicit pre-activation scope actor.
    pub(super) async fn reconcile_loaded_control_obligations(&self) -> Result<()> {
        let pending = self.inner.runtime_db.pending_control_obligations(
            self.inner.mutation_owner.agent_id(),
            self.inner.identity_incarnation,
        )?;
        let Some((first_key, _)) = pending.first() else {
            return Ok(());
        };
        let reservations = self.reserve_control_obligation_scope(first_key).await?;
        // A known ticket can have installed its saved plan while reserving.
        // Re-observe the unfinished set under that same owner before selecting.
        let pending = self.inner.runtime_db.pending_control_obligations(
            self.inner.mutation_owner.agent_id(),
            self.inner.identity_incarnation,
        )?;
        let mut commands = BTreeMap::<String, (ControlKey, Vec<ControlCancellationTarget>)>::new();
        for (key, target) in pending {
            commands
                .entry(key.command_id.clone())
                .or_insert_with(|| (key, Vec::new()))
                .1
                .push(target);
        }
        let mut original = Vec::new();
        let mut absent = Vec::new();
        for (_, (key, targets)) in commands {
            let receipt = self
                .inner
                .runtime_db
                .control_receipt_for_recovery(&key)?
                .context("unfinished Control obligation has no valid original receipt")?;
            ensure!(
                targets
                    .iter()
                    .all(|target| receipt.obligation_ids.contains(&target.obligation_id)),
                "unfinished Control target differs from its original receipt"
            );
            if let Some((owner_epoch, facts)) = self
                .inner
                .control_cancellations
                .prepared_for_receipt(&key, &receipt.command_digest)?
            {
                original.push(super::state_mutation::SavedControlCancellation {
                    key,
                    digest: receipt.command_digest,
                    owner_epoch,
                    facts,
                });
            } else {
                absent.extend(targets.into_iter().map(|target| (key.clone(), target)));
            }
        }
        // Original completion workers may acquire the owner. Missing-plan
        // targets also acquire it themselves; never recurse while holding it.
        drop(reservations);
        for saved in original {
            self.resume_saved_control_cancellation(&saved)?;
        }
        for (key, target) in absent {
            self.reconcile_absent_control_target(&key, &target, None)
                .await?;
        }
        Ok(())
    }

    pub(super) async fn reconcile_absent_control_target(
        &self,
        key: &ControlKey,
        target: &ControlCancellationTarget,
        registration: Option<&Arc<ControlRegistrationRecord>>,
    ) -> Result<ControlCanonicalDisposition> {
        // Never hold an owner/AgentState mutex while waiting for a registration
        // or joining its exact original monitor.
        let proof = match registration {
            Some(record) => record.proof(key, target).await?,
            None => None,
        };
        let _reservations = self.reserve_control_obligation_scope(key).await?;
        settle_proven_target(&self.inner.runtime_db, key, target, proof, self.now())
    }
    pub(super) fn handoff_control_worktree(
        &self,
        key: &ControlKey,
        target: &ControlCancellationTarget,
        reason: &str,
    ) -> Result<ControlCanonicalDisposition> {
        handoff(&self.inner.runtime_db, key, target, self.now(), reason)
    }
}

/// Read overlay only. Old completion evidence can never rewrite a same-ID
/// replacement Task or revive historical mutable state.
#[cfg(test)]
fn overlay_control_worktree_evidence(
    db: &RuntimeDb,
    task: &TaskRecord,
    incarnation: u64,
) -> Result<TaskRecord> {
    if !matches!(
        task.status,
        TaskStatus::Interrupted
            | TaskStatus::Cancelled
            | TaskStatus::Completed
            | TaskStatus::Failed
    ) {
        return Ok(task.clone());
    }
    let mut connection = db.connection()?;
    let tx = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Deferred)?;
    let candidates = {
        let mut statement=tx.prepare("SELECT target_json,completion_evidence_json FROM control_cancellation_obligations WHERE agent_id=?1 AND identity_incarnation=?2 AND target_kind='worktree' AND target_identity=?3 AND state='completed' ORDER BY updated_at,command_id")?;
        let rows = statement.query_map(
            rusqlite::params![task.agent_id, i64::try_from(incarnation)?, task.id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )?;
        rows.collect::<std::result::Result<Vec<_>, _>>()?
    };
    let mut observed = task.clone();
    for (target, evidence) in candidates {
        let target: ControlCancellationTarget = serde_json::from_str(&target)?;
        if target.target_kind != ControlCancellationKind::Worktree
            || target.target_identity != task.id
            || target.target_generation.get("created_at") != Some(&json!(task.created_at))
            || !super::task_generation::control_terminal_rejoin_matches(
                task,
                &target.target_generation,
            )
        {
            continue;
        }
        let original = target.target_generation.get("artifact");
        if original
            != task
                .detail
                .as_ref()
                .and_then(|detail| detail.get("worktree"))
        {
            continue;
        }
        let evidence: Value = serde_json::from_str(&evidence)?;
        let Some(worktree) = evidence
            .get("detail")
            .and_then(|detail| detail.get("worktree"))
        else {
            continue;
        };
        // Only expose cleanup's own status evidence, never arbitrary old Task
        // detail/lineage or another worktree path/branch.
        let Some(detail) = observed.detail.as_mut().and_then(Value::as_object_mut) else {
            continue;
        };
        let Some(current) = detail.get_mut("worktree").and_then(Value::as_object_mut) else {
            continue;
        };
        if let Some(saved) = worktree.as_object() {
            for name in [
                "cleanup_status",
                "cleanup_reason",
                "cleanup_error",
                "auto_cleaned_up",
                "changed_files",
                "retained_for_review",
                "actual_branch",
                "branch_cleanup_status",
                "branch_cleanup_error",
            ] {
                if let Some(value) = saved.get(name) {
                    current.insert(name.into(), value.clone());
                }
            }
        }
    }
    tx.commit()?;
    Ok(observed)
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
mod tests;
