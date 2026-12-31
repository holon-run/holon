//! Process-local serialization for the state migration. Published posture
//! observations are deliberately not an authority for legacy state readers.

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, Weak},
};

mod agent_list_repairs;
mod rejections;

#[cfg(test)]
thread_local! {
    pub(crate) static TEST_REJECTIONS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

use agent_list_repairs::AgentListPublisher;
use arc_swap::ArcSwapOption;
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};

use super::{
    agent_list_projection::{
        is_list_publication_candidate, AgentListProjection, AgentListProjectionSource,
        PUBLICATION_OPERATION,
    },
    mutation_witness::{MutationWitness, MutationWitnessKind},
    resident_input_evidence::InputEvidenceScope,
    resident_state::{ResidentEpisodes, SchedulerObserverFacts},
};

use crate::types::{
    AgentIdentityRecord, AgentListObservation, AgentListObservationStatus, AgentRegistryStatus,
    AgentState,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryKey {
    pub agent_id: String,
    pub identity_incarnation: u64,
    pub operation_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PublicationToken {
    pub identity_incarnation: u64,
    pub owner_epoch: u64,
    pub generation: u64,
}

pub(crate) type PostureObservation = super::resident_state::AgentSnapshot;

/// Scalar observer facts acknowledged in the same cut as the known commit.
/// Missing facts remain unprepared, independently of CurrentQuery coverage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StateReadFacts {
    pub queue_posture: Option<crate::queue::QueuePostureFacts>,
    pub scheduler_events: Option<crate::runtime_db::current_query::SchedulerEventFacts>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryPhase {
    Committing,
    NeedsReconcile,
}

/// Exact acknowledged identity facts, including an explicitly absent state row.
/// A different identity incarnation describes retirement of this slot; it must
/// never carry an AgentState belonging to that successor incarnation.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct IdentityMutationFacts {
    pub identity: Option<Arc<AgentIdentityRecord>>,
    pub state: Option<Arc<AgentState>>,
}

#[derive(Debug, Clone)]
pub(crate) enum KnownCommit {
    State {
        state: Arc<AgentState>,
        // Explicit prepared domain; None means unprepared, not ready empty.
        episodes: Option<Arc<ResidentEpisodes>>,
        scheduler_observer: Option<Arc<SchedulerObserverFacts>>,
        work: Option<Arc<super::resident_work::ResidentWorkDomain>>,
        tasks: Option<Arc<super::resident_task::ResidentTaskDomain>>,
        scheduling: Option<Arc<super::resident_scheduling::ResidentSchedulingDomain>>,
        runtime: Option<Arc<super::state_mutation::RuntimeMutationFacts>>,
    },
    Metadata(Arc<IdentityMutationFacts>),
}

impl KnownCommit {
    pub(crate) fn state(&self) -> Option<&Arc<AgentState>> {
        match self {
            Self::State { state, .. } => Some(state),
            Self::Metadata(facts) => facts.state.as_ref(),
        }
    }

    fn same_facts(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Self::State {
                    state: a,
                    episodes: ae,
                    scheduler_observer: ai,
                    work: aw,
                    tasks: at,
                    scheduling: asg,
                    runtime: ar,
                },
                Self::State {
                    state: b,
                    episodes: be,
                    scheduler_observer: bi,
                    work: bw,
                    tasks: bt,
                    scheduling: bsg,
                    runtime: br,
                },
            ) => {
                a == b
                    && match (ae, be) {
                        (None, None) => true,
                        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                        _ => false,
                    }
                    && match (ar, br) {
                        (None, None) => true,
                        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                        _ => false,
                    }
                    && match (aw, bw) {
                        (None, None) => true,
                        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                        _ => false,
                    }
                    && match (at, bt) {
                        (None, None) => true,
                        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                        _ => false,
                    }
                    && match (asg, bsg) {
                        (None, None) => true,
                        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                        _ => false,
                    }
                    && match (ai, bi) {
                        (None, None) => true,
                        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                        _ => false,
                    }
            }
            (Self::Metadata(a), Self::Metadata(b)) => a == b,
            _ => false,
        }
    }
}

#[derive(Debug)]
struct RecoveryMember {
    key: RecoveryKey,
    slot: Weak<MutationOwnerSlot>,
}

#[derive(Debug)]
struct RecoveryGroup {
    // Host registries retain the slots. Weak links avoid retaining bodies through
    // a slot -> group -> slot cycle. Independent standalone namespaces do not
    // acquire a cross-runtime recovery authority by constructing this group.
    members: Vec<RecoveryMember>,
}

/// Only sealed DB evidence may select a narrower positive Input recovery route.
#[derive(Debug)]
pub(in crate::runtime) enum OriginalInputRecoveryEvidence {
    Sparse(Arc<crate::runtime_db::task_stop::TaskStopSparseRecoveryEvidence>),
    Command(Arc<crate::runtime_db::command_task_terminal::OriginalCommandTaskSparseRecovery>),
    TaskStatus(Arc<super::input_recovery::TaskStatusMetadataKnown>),
    ChildTerminal(Arc<super::input_recovery::ChildTerminalKnown>),
    ChildBinding(Arc<super::input_recovery::ChildMonitorBindingKnown>),
    Readonly(Vec<Arc<crate::runtime_db::task_stop::InitialTaskStopReadonlyRecovery>>),
    Partial(Arc<super::input_recovery::TaskStopPartialKnown>),
}

#[derive(Debug, Clone)]
pub struct RecoveryRecord {
    pub key: RecoveryKey,
    pub phase: RecoveryPhase,
    started_at: std::time::Instant,
    identity_change: bool,
    // Compatibility views only; `known` distinguishes absent rows from unknown.
    pub committed_state: Option<Arc<AgentState>>,
    pub(super) committed_runtime: Option<Arc<super::state_mutation::RuntimeMutationFacts>>,
    pub(crate) known: Option<KnownCommit>,
    pub witness: Option<MutationWitness>,
    // A successor claim clears its root. Preserve the original cold boundary
    // so recovery cannot reinterpret a formerly published State as absent.
    // The baseline stays weak: recovery verifies a still-live publication,
    // but pending records must not extend the published State body lifetime.
    pub(super) original_state: Option<Weak<AgentState>>,
    pub(super) installed_state_readback: Option<Arc<AgentState>>,
    original_identity: Option<Arc<AgentIdentityRecord>>,
    identity_rename: Option<Arc<AgentIdentityRecord>>,
    prepared_queue_posture: Option<crate::queue::QueuePostureFacts>,
    prepared_scheduler_events: Option<crate::runtime_db::current_query::SchedulerEventFacts>,
    _original_input_evidence: Option<Arc<OriginalInputRecoveryEvidence>>,
    group: Arc<RecoveryGroup>,
}

impl RecoveryRecord {
    fn set_known(&mut self, known: KnownCommit) {
        self.committed_state = known.state().cloned();
        self.committed_runtime = match &known {
            KnownCommit::State { runtime, .. } => runtime.clone(),
            KnownCommit::Metadata(_) => None,
        };
        self.known = Some(known);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WitnessUnknownResolution {
    Known,
    NotCommitted,
}

#[derive(Debug, thiserror::Error)]
pub enum MutationOwnerError {
    #[error("agent mutation owner is busy")]
    Busy,
    #[error("agent mutation owner has been replaced")]
    Replaced,
    #[error("agent mutation requires reconciliation: {0:?}")]
    NeedsReconcile(RecoveryKey),
    #[error("agent mutation publication ticket does not match")]
    TicketMismatch,
}

impl MutationOwnerError {
    pub(crate) fn into_observer_busy(
        self,
        operation: &'static str,
        db: &crate::runtime_db::RuntimeDb,
    ) -> anyhow::Error {
        let busy = crate::runtime_db::RuntimeDbRetryableError::new(operation, db.path(), &self);
        anyhow::Error::new(self).context(busy)
    }
}

/// Attribution only. Scope follows the future across polls and does not
/// propagate to unrelated Tokio tasks.
#[derive(Clone, Copy)]
pub(super) enum OwnerDiagnosticPhase {
    BeforeTaskCreated,
    PostCommitMonitorRegistration,
    TaskRead,
}

tokio::task_local! {
    static OWNER_DIAGNOSTIC_PHASE: OwnerDiagnosticPhase;
}

impl OwnerDiagnosticPhase {
    pub(super) fn scope<F: std::future::Future>(
        self,
        future: F,
    ) -> tokio::task::futures::TaskLocalFuture<Self, F> {
        OWNER_DIAGNOSTIC_PHASE.scope(self, future)
    }

    pub(super) fn scope_if_unset<F: std::future::Future>(
        self,
        future: F,
    ) -> tokio::task::futures::TaskLocalFuture<Self, F> {
        self.current_or().scope(future)
    }

    pub(super) fn sync_scope_if_unset<T>(self, f: impl FnOnce() -> T) -> T {
        OWNER_DIAGNOSTIC_PHASE.sync_scope(self.current_or(), f)
    }

    fn current_or(self) -> Self {
        OWNER_DIAGNOSTIC_PHASE
            .try_with(|phase| *phase)
            .unwrap_or(self)
    }

    fn labels(self) -> (&'static str, &'static str) {
        match self {
            Self::BeforeTaskCreated => ("worktree_schedule", "before_task_created"),
            Self::PostCommitMonitorRegistration => {
                ("worktree_schedule", "post_commit_monitor_registration")
            }
            Self::TaskRead => ("task_read", "task_read"),
        }
    }
}

#[derive(Clone, Copy)]
enum OwnerCheckpoint {
    Reserve,
    Capture,
    ValidateOwner,
}

impl OwnerCheckpoint {
    fn as_str(self) -> &'static str {
        match self {
            Self::Reserve => "reserve",
            Self::Capture => "capture",
            Self::ValidateOwner => "validate_owner",
        }
    }
}

#[derive(Debug, Default)]
enum PreparedAgentList {
    #[default]
    Unlisted,
    Ready(Arc<AgentListProjection>),
    Repair(u64),
}

#[derive(Debug, Clone)]
struct PublishedAgentList {
    projection: Arc<AgentListProjection>,
    owner_epoch: u64,
    generation: u64,
}

#[derive(Debug, Default)]
struct Publication {
    epoch: u64,
    generation: u64,
    roster: PreparedAgentList,
    observer_roster: Option<PublishedAgentList>,
    recovery: Option<RecoveryRecord>,
    lifetime: Weak<OwnerLifetime>,
}

impl Publication {
    fn install_roster(&mut self, roster: PreparedAgentList) {
        match &roster {
            PreparedAgentList::Ready(projection) => {
                self.observer_roster = Some(PublishedAgentList {
                    projection: projection.clone(),
                    owner_epoch: self.epoch,
                    generation: self.generation,
                });
            }
            PreparedAgentList::Unlisted => self.observer_roster = None,
            // A failed refresh keeps its last complete observation, not a candidate.
            PreparedAgentList::Repair(_) => {}
        }
        self.roster = roster;
    }
}

#[derive(Debug, Default)]
struct MutationOwnerSlot {
    reservation: Arc<AsyncMutex<()>>,
    #[cfg(any(test, feature = "http-test-support"))]
    reservation_waiting: tokio::sync::Notify,
    publication: Mutex<Publication>,
    // Load/store only after validating epoch and fence under publication.
    root: ArcSwapOption<PostureObservation>,
}

#[derive(Debug)]
struct OwnerLifetime {
    epoch: u64,
    slot: Weak<MutationOwnerSlot>,
}

impl Drop for OwnerLifetime {
    fn drop(&mut self) {
        let Some(slot) = self.slot.upgrade() else {
            return;
        };
        let observation = {
            let publication = slot.publication.lock().expect("publication poisoned");
            if publication.epoch == self.epoch {
                // Keep unresolved committed facts for the next owner to recover.
                slot.root.swap(None)
            } else {
                None
            }
        };
        drop(observation);
    }
}

#[derive(Debug, Default)]
pub(crate) struct MutationOwnerRegistry {
    list_publisher: Option<Arc<AgentListPublisher>>,
    slots: Mutex<BTreeMap<(String, u64), Arc<MutationOwnerSlot>>>,
}

impl MutationOwnerRegistry {
    pub(crate) fn with_agent_list(source: AgentListProjectionSource) -> Self {
        Self {
            list_publisher: Some(Arc::new(AgentListPublisher::new(source))),
            ..Self::default()
        }
    }

    fn slot(&self, agent_id: &str, incarnation: u64) -> Arc<MutationOwnerSlot> {
        self.slots
            .lock()
            .expect("mutation registry poisoned")
            .entry((agent_id.to_owned(), incarnation))
            .or_default()
            .clone()
    }

    pub(crate) fn seed_agent_list(
        &self,
        identities: &[AgentIdentityRecord],
        refresh: bool,
    ) -> anyhow::Result<()> {
        let Some(publisher) = self.list_publisher.as_ref() else {
            return Ok(());
        };
        publisher.start_pending();
        let source = &publisher.source;
        let mut pending = Vec::new();
        for identity in identities
            .iter()
            .filter(|identity| is_list_publication_candidate(identity))
        {
            let slot = self.slot(&identity.agent_id, identity.incarnation);
            let publication = slot.publication.lock().expect("publication poisoned");
            if publication.recovery.is_none()
                && (refresh
                    || !matches!(&publication.roster, PreparedAgentList::Ready(entry)
                        if entry.identity_revision == identity.revision))
            {
                pending.push((
                    identity,
                    slot.clone(),
                    publication.epoch,
                    publication.generation,
                ));
            }
        }
        if pending.is_empty() {
            return Ok(());
        }
        let result = source.db.with_read(|connection| {
            let tx = connection.transaction()?;
            let entries = pending
                .iter()
                .map(|(identity, ..)| source.read(&tx, identity, None))
                .collect::<Vec<_>>();
            tx.commit()?;
            Ok(entries)
        });
        let (entries, read_error) = match result {
            Ok(entries) => (entries, None),
            Err(error) => (Vec::new(), Some(error)),
        };
        let mut entries = entries.into_iter();
        for (identity, slot, epoch, generation) in pending {
            let entry = match entries.next() {
                Some(Ok(entry)) => Some(Arc::new(entry)),
                Some(Err(error)) => {
                    super::agent_list_projection::trace_preparation_failure(identity, &error);
                    None
                }
                None => {
                    if let Some(error) = &read_error {
                        super::agent_list_projection::trace_preparation_failure(identity, error);
                    }
                    None
                }
            };
            let mut publication = slot.publication.lock().expect("publication poisoned");
            if publication.epoch == epoch
                && publication.generation == generation
                && publication.recovery.is_none()
                && source.matches_identity(identity)
            {
                let roster = match entry {
                    Some(entry) => PreparedAgentList::Ready(entry),
                    None => {
                        publisher.schedule(&identity.agent_id, identity.incarnation, &slot);
                        PreparedAgentList::Repair(identity.revision)
                    }
                };
                publication.install_roster(roster);
            }
        }
        read_error.map_or(Ok(()), Err)
    }

    pub(crate) async fn shutdown_agent_list_repairs(&self) {
        if let Some(publisher) = &self.list_publisher {
            publisher.shutdown().await;
        }
    }

    pub(crate) fn prepare_deleting_agent_list(&self, identity: &AgentIdentityRecord) {
        if self.list_publisher.is_none() || identity.status != AgentRegistryStatus::Deleting {
            return;
        }
        let slot = self.slot(&identity.agent_id, identity.incarnation);
        let mut publication = slot.publication.lock().expect("publication poisoned");
        if publication.recovery.is_none()
            && !matches!(&publication.roster, PreparedAgentList::Ready(entry)
                if entry.identity_revision == identity.revision)
        {
            publication.install_roster(PreparedAgentList::Ready(Arc::new(
                AgentListProjection::unlisted_deleting(identity),
            )));
        }
    }

    pub(crate) fn forget_agent_list(&self, agent_id: &str, incarnation: u64) {
        let slot = self
            .slots
            .lock()
            .expect("mutation registry poisoned")
            .get(&(agent_id.to_owned(), incarnation))
            .cloned();
        if let Some(slot) = slot {
            slot.publication
                .lock()
                .expect("publication poisoned")
                .install_roster(PreparedAgentList::Unlisted);
        }
    }

    pub(crate) fn agent_list_projection(
        &self,
        identity: &AgentIdentityRecord,
        loaded_epoch: Option<u64>,
        db: &crate::runtime_db::RuntimeDb,
    ) -> anyhow::Result<(Arc<AgentListProjection>, AgentListObservation)> {
        use super::agent_list_projection::AgentListUnavailable;

        let unavailable = |reason: AgentListUnavailable| {
            anyhow::Error::new(reason).context(crate::runtime_db::RuntimeDbRetryableError::new(
                PUBLICATION_OPERATION,
                db.path(),
                "Agent list publication is temporarily unavailable",
            ))
        };
        let slot = self
            .slots
            .lock()
            .expect("mutation registry poisoned")
            .get(&(identity.agent_id.clone(), identity.incarnation))
            .cloned()
            .ok_or_else(|| unavailable(AgentListUnavailable::Missing))?;
        let publication = slot.publication.lock().expect("publication poisoned");
        // Identity writers can revoke membership or replace the incarnation.
        // Ordinary State writers do not invalidate the last published roster.
        if publication.recovery.as_ref().is_some_and(|recovery| {
            recovery.identity_change
                || recovery.identity_rename.is_some()
                || matches!(&recovery.known, Some(KnownCommit::Metadata(facts))
                    if facts.identity.as_deref() != Some(identity))
        }) {
            return Err(unavailable(AgentListUnavailable::ReconciliationPending));
        }
        if matches!(publication.roster, PreparedAgentList::Unlisted) {
            return Err(unavailable(AgentListUnavailable::Unlisted));
        }
        let published = publication.observer_roster.as_ref().ok_or_else(|| {
            unavailable(match publication.roster {
                PreparedAgentList::Repair(_) => AgentListUnavailable::RepairPending,
                _ => AgentListUnavailable::Missing,
            })
        })?;
        if published.projection.identity_revision != identity.revision {
            return Err(unavailable(match publication.roster {
                PreparedAgentList::Repair(_) => AgentListUnavailable::RepairPending,
                _ => AgentListUnavailable::RevisionChanged,
            }));
        }
        if loaded_epoch.is_some_and(|epoch| epoch != publication.epoch) {
            return Err(unavailable(AgentListUnavailable::OwnerChanged));
        }
        let status = if let Some(recovery) = &publication.recovery {
            match recovery.phase {
                RecoveryPhase::Committing => AgentListObservationStatus::Committing,
                RecoveryPhase::NeedsReconcile => AgentListObservationStatus::ReconciliationPending,
            }
        } else if matches!(publication.roster, PreparedAgentList::Repair(_)) {
            AgentListObservationStatus::RepairPending
        } else if published.owner_epoch != publication.epoch {
            AgentListObservationStatus::OwnerPending
        } else {
            AgentListObservationStatus::Current
        };
        Ok((
            published.projection.clone(),
            AgentListObservation {
                identity_revision: identity.revision,
                owner_epoch: published.owner_epoch,
                publication_generation: published.generation,
                status,
            },
        ))
    }

    pub(crate) fn claim(&self, agent_id: &str, incarnation: u64) -> anyhow::Result<MutationOwner> {
        self.claim_reserved(agent_id, incarnation, None)
            .map(|(owner, _reservation)| owner)
    }

    pub(crate) fn claim_reserved(
        &self,
        agent_id: &str,
        incarnation: u64,
        activation: Option<(crate::host::RuntimeActivationReason, u64)>,
    ) -> anyhow::Result<(MutationOwner, MutationReservation)> {
        let slot = self.slot(agent_id, incarnation);
        // Runtime construction currently happens under the host registry lock.
        // Never wait there for a producer that may need the host to finish.
        let guard = slot
            .reservation
            .clone()
            .try_lock_owned()
            .map_err(|_| MutationOwnerError::Busy)?;
        let (epoch, lifetime, old_root, old_epoch) = {
            let mut publication = slot.publication.lock().expect("publication poisoned");
            let old_epoch = publication.epoch;
            publication.epoch = old_epoch.checked_add(1).expect("owner epoch exhausted");
            publication.generation = 0;
            let old_root = slot.root.swap(None);
            if let Some(recovery) = publication.recovery.as_mut() {
                recovery.phase = RecoveryPhase::NeedsReconcile;
            }
            // Recovery responsibility survives ownership transfer. Claiming a
            // successor must not silently acknowledge an interrupted operation.
            let lifetime = Arc::new(OwnerLifetime {
                epoch: publication.epoch,
                slot: Arc::downgrade(&slot),
            });
            publication.lifetime = Arc::downgrade(&lifetime);
            (publication.epoch, lifetime, old_root, old_epoch)
        };
        drop(old_root);
        if old_epoch != 0 {
            tracing::info!(
                target: "holon::mutation_owner",
                event = "owner_replaced",
                agent_id,
                incarnation,
                old_epoch,
                new_epoch = epoch,
                host_generation = activation.map(|(_, generation)| generation),
                reason = activation.map_or("unknown", |(reason, _)| reason.as_str()),
            );
        }
        let owner = MutationOwner {
            agent_id: agent_id.to_owned(),
            incarnation,
            epoch,
            _lifetime: lifetime,
            list_publisher: self.list_publisher.clone(),
            slot,
        };
        let reservation = MutationReservation {
            owner: owner.clone(),
            _guard: guard,
            ticket: None,
        };
        Ok((owner, reservation))
    }

    pub(crate) fn current_owner(
        &self,
        agent_id: &str,
        incarnation: u64,
    ) -> anyhow::Result<MutationOwner> {
        let slot = self.slot(agent_id, incarnation);
        let (epoch, lifetime) = {
            let mut publication = slot.publication.lock().expect("publication poisoned");
            if publication.epoch == 0 {
                publication.epoch = 1;
            }
            let lifetime = publication.lifetime.upgrade().unwrap_or_else(|| {
                Arc::new(OwnerLifetime {
                    epoch: publication.epoch,
                    slot: Arc::downgrade(&slot),
                })
            });
            publication.lifetime = Arc::downgrade(&lifetime);
            (publication.epoch, lifetime)
        };
        Ok(MutationOwner {
            agent_id: agent_id.to_owned(),
            incarnation,
            epoch,
            slot,
            list_publisher: self.list_publisher.clone(),
            _lifetime: lifetime,
        })
    }

    /// Permanently fence an owner epoch for `(agent_id, incarnation)` after its
    /// runtime has drained and reconciled its committed scope. Any surviving
    /// clone holding `expected_epoch` observes `MutationOwnerError::Replaced`
    /// on all subsequent operations, and no partial root remains published.
    pub(crate) async fn fence_owner(
        &self,
        agent_id: &str,
        incarnation: u64,
        expected_epoch: u64,
    ) -> Result<(), MutationOwnerError> {
        let slot = self.slot(agent_id, incarnation);
        let _guard = slot.reservation.clone().lock_owned().await;
        let old_root = {
            let mut publication = slot.publication.lock().expect("publication poisoned");
            if publication.epoch != expected_epoch {
                return Ok(());
            }
            if let Some(recovery) = publication.recovery.as_ref() {
                return Err(MutationOwnerError::NeedsReconcile(recovery.key.clone()));
            }
            publication.epoch = publication
                .epoch
                .checked_add(1)
                .expect("owner epoch exhausted");
            publication.generation = 0;
            publication.lifetime = Weak::new();
            slot.root.swap(None)
        };
        drop(old_root);
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct MutationOwner {
    agent_id: String,
    incarnation: u64,
    epoch: u64,
    slot: Arc<MutationOwnerSlot>,
    list_publisher: Option<Arc<AgentListPublisher>>,
    // Runtime clones and reservations keep this epoch's observation resident.
    _lifetime: Arc<OwnerLifetime>,
}

impl MutationOwner {
    pub(crate) fn owner_epoch(&self) -> u64 {
        self.epoch
    }

    // A standalone runtime owns its own slot; it does not coordinate independent
    // handles opened against the same database without a Host.
    pub(crate) fn standalone(agent_id: &str, incarnation: u64) -> Self {
        MutationOwnerRegistry::default()
            .claim(agent_id, incarnation)
            .expect("fresh mutation owner slot")
    }

    pub(crate) fn validate_bootstrap(&self) -> Result<(), MutationOwnerError> {
        let publication = self.slot.publication.lock().expect("publication poisoned");
        self.validate_publication(&publication, "validate_bootstrap")?;
        if let Some(recovery) = &publication.recovery {
            if recovery.known.is_none() || recovery.group.members.len() != 1 {
                return Err(MutationOwnerError::NeedsReconcile(recovery.key.clone()));
            }
        }
        Ok(())
    }

    pub(crate) fn agent_id(&self) -> &str {
        &self.agent_id
    }

    pub(crate) fn try_reserve(&self) -> Result<MutationReservation, MutationOwnerError> {
        let guard = self
            .slot
            .reservation
            .clone()
            .try_lock_owned()
            .map_err(|_| MutationOwnerError::Busy)?;
        self.validate_epoch(OwnerCheckpoint::Reserve, "try_reserve")?;
        Ok(MutationReservation {
            owner: self.clone(),
            _guard: guard,
            ticket: None,
        })
    }

    pub(crate) fn recovery_owners(&self) -> Result<Vec<Self>, MutationOwnerError> {
        let recovery = {
            let publication = self.slot.publication.lock().expect("publication poisoned");
            self.validate_publication(&publication, "recovery_owners")?;
            publication.recovery.clone()
        };
        let Some(recovery) = recovery else {
            return Ok(vec![self.clone()]);
        };
        recovery
            .group
            .members
            .iter()
            .map(|member| {
                let slot = member
                    .slot
                    .upgrade()
                    .ok_or_else(|| MutationOwnerError::NeedsReconcile(recovery.key.clone()))?;
                let (epoch, lifetime) = {
                    let mut publication = slot.publication.lock().expect("publication poisoned");
                    let lifetime = publication.lifetime.upgrade().unwrap_or_else(|| {
                        Arc::new(OwnerLifetime {
                            epoch: publication.epoch,
                            slot: Arc::downgrade(&slot),
                        })
                    });
                    publication.lifetime = Arc::downgrade(&lifetime);
                    (publication.epoch, lifetime)
                };
                Ok(Self {
                    agent_id: member.key.agent_id.clone(),
                    incarnation: member.key.identity_incarnation,
                    epoch,
                    slot,
                    list_publisher: self.list_publisher.clone(),
                    _lifetime: lifetime,
                })
            })
            .collect()
    }

    pub async fn reserve_all(
        mut owners: Vec<Self>,
    ) -> Result<Vec<MutationReservation>, MutationOwnerError> {
        loop {
            let mut expanded = owners.clone();
            for owner in &owners {
                expanded.extend(owner.recovery_owners()?);
            }
            expanded
                .sort_by(|a, b| (&a.agent_id, a.incarnation).cmp(&(&b.agent_id, b.incarnation)));
            expanded.dedup_by(|a, b| a.agent_id == b.agent_id && a.incarnation == b.incarnation);
            let mut reservations = Vec::with_capacity(expanded.len());
            for owner in &expanded {
                reservations.push(owner.reserve().await?);
            }
            // A group can be created while this waiter is queued. Drop every
            // permit before acquiring an additional member in sorted order.
            let mut complete = true;
            for reservation in &reservations {
                for member in reservation.owner.recovery_owners()? {
                    if !expanded
                        .iter()
                        .any(|owner| Arc::ptr_eq(&owner.slot, &member.slot))
                    {
                        expanded.push(member);
                        complete = false;
                    }
                }
            }
            if complete {
                return Ok(reservations);
            }
            drop(reservations);
            owners = expanded;
        }
    }

    pub async fn reserve(&self) -> Result<MutationReservation, MutationOwnerError> {
        let acquire = self.slot.reservation.clone().lock_owned();
        #[cfg(any(test, feature = "http-test-support"))]
        let acquire = async {
            tokio::pin!(acquire);
            std::future::poll_fn(|cx| {
                let result = std::future::Future::poll(acquire.as_mut(), cx);
                if result.is_pending() {
                    self.slot.reservation_waiting.notify_one();
                }
                result
            })
            .await
        };
        let guard = acquire.await;
        self.validate_epoch(OwnerCheckpoint::Reserve, "reserve")?;
        Ok(MutationReservation {
            owner: self.clone(),
            _guard: guard,
            ticket: None,
        })
    }

    #[cfg(any(test, feature = "http-test-support"))]
    pub async fn wait_for_reservation_waiter_for_test(&self) {
        self.slot.reservation_waiting.notified().await;
    }

    fn validate_epoch(
        &self,
        checkpoint: OwnerCheckpoint,
        site: &'static str,
    ) -> Result<(), MutationOwnerError> {
        let actual_epoch = self
            .slot
            .publication
            .lock()
            .expect("publication poisoned")
            .epoch;
        if actual_epoch != self.epoch {
            return Err(self.replaced(checkpoint, site, actual_epoch, true, true));
        }
        Ok(())
    }

    fn replaced(
        &self,
        checkpoint: OwnerCheckpoint,
        site: &'static str,
        actual_epoch: u64,
        same_slot: bool,
        same_identity: bool,
    ) -> MutationOwnerError {
        #[cfg(test)]
        TEST_REJECTIONS.set(TEST_REJECTIONS.get() + 1);
        rejections::record(
            self,
            checkpoint,
            site,
            actual_epoch,
            same_slot,
            same_identity,
        );
        MutationOwnerError::Replaced
    }

    pub fn capture(&self) -> Result<Option<Arc<PostureObservation>>, MutationOwnerError> {
        self.capture_with_token().map(|(_, root)| root)
    }

    /// State display only: capture the last complete cut and its phase together.
    /// Strict execution/cursor readers continue to use `capture_with_token`.
    pub fn capture_state_observation(
        &self,
    ) -> Result<Option<(Arc<PostureObservation>, AgentListObservation)>, MutationOwnerError> {
        let publication = self.slot.publication.lock().expect("publication poisoned");
        self.validate_publication_at(
            &publication,
            OwnerCheckpoint::Capture,
            "capture_state_observation",
        )?;
        let status = if let Some(recovery) = &publication.recovery {
            tracing::debug!(
                agent_id = %self.agent_id,
                incarnation = self.incarnation,
                phase = ?recovery.phase,
                commit_outcome = if recovery.known.is_some() {
                    "known"
                } else if recovery.phase == RecoveryPhase::Committing {
                    "pending"
                } else {
                    "unknown"
                },
                mutation_age_ms = recovery.started_at.elapsed().as_millis() as u64,
                "capturing State observation"
            );
            if recovery.identity_change || recovery.identity_rename.is_some() {
                return Err(MutationOwnerError::NeedsReconcile(recovery.key.clone()));
            }
            match recovery.phase {
                RecoveryPhase::Committing => AgentListObservationStatus::Committing,
                RecoveryPhase::NeedsReconcile => AgentListObservationStatus::ReconciliationPending,
            }
        } else {
            AgentListObservationStatus::Current
        };
        let Some(root) = self.slot.root.load_full() else {
            if let Some(recovery) = &publication.recovery {
                return Err(MutationOwnerError::NeedsReconcile(recovery.key.clone()));
            }
            return Ok(None);
        };
        let Some(identity) = root.identity.as_deref() else {
            return Ok(None);
        };
        if let Some(recovery) = &publication.recovery {
            if matches!(&recovery.known, Some(KnownCommit::Metadata(facts))
                if facts.identity.as_deref() != Some(identity))
            {
                return Err(MutationOwnerError::NeedsReconcile(recovery.key.clone()));
            }
        }
        if root.token.identity_incarnation != self.incarnation
            || root.token.owner_epoch != self.epoch
            || root.token.generation != publication.generation
            || identity.agent_id != self.agent_id
            || identity.incarnation != self.incarnation
            || identity.status != AgentRegistryStatus::Active
            || self
                .list_publisher
                .as_ref()
                .is_some_and(|publisher| !publisher.source.matches_identity(identity))
        {
            return Ok(None);
        }
        let observation = AgentListObservation {
            identity_revision: identity.revision,
            owner_epoch: root.token.owner_epoch,
            publication_generation: root.token.generation,
            status,
        };
        Ok(Some((root, observation)))
    }

    /// True when the published root carries an identity record that no longer
    /// matches the host identity source (revision, incarnation, or status), so
    /// observer reads must reject immediately instead of waiting for convergence.
    pub(crate) fn has_published_identity_mismatch(&self) -> bool {
        let Some(root) = self.slot.root.load_full() else {
            return false;
        };
        let Some(identity) = root.identity.as_deref() else {
            return false;
        };
        identity.agent_id != self.agent_id
            || identity.incarnation != self.incarnation
            || identity.status != AgentRegistryStatus::Active
            || self
                .list_publisher
                .as_ref()
                .is_some_and(|publisher| !publisher.source.matches_identity(identity))
    }

    #[cfg(test)]
    pub(super) fn state_for_fixture_rollback(&self) -> Option<Arc<AgentState>> {
        let publication = self.slot.publication.lock().expect("publication poisoned");
        self.validate_publication(&publication, "state_for_fixture_rollback")
            .ok()?;
        self.slot.root.load_full().map(|root| root.state.clone())
    }

    #[cfg(test)]
    pub(super) fn publish_fixture_state(
        &self,
        original: &Arc<PostureObservation>,
        state: Arc<AgentState>,
    ) -> Result<(), MutationOwnerError> {
        let mut publication = self.slot.publication.lock().expect("publication poisoned");
        self.validate_publication(&publication, "publish_fixture_state")?;
        if let Some(recovery) = &publication.recovery {
            return Err(MutationOwnerError::NeedsReconcile(recovery.key.clone()));
        }
        if !self
            .slot
            .root
            .load_full()
            .is_some_and(|root| Arc::ptr_eq(&root, original))
        {
            return Err(MutationOwnerError::TicketMismatch);
        }
        publication.generation = publication
            .generation
            .checked_add(1)
            .expect("publication generation exhausted");
        let mut root = original.as_ref().clone();
        root.token.generation = publication.generation;
        root.state = state;
        self.slot.root.store(Some(Arc::new(root)));
        Ok(())
    }

    /// Cold observations also need the generation when no Root is published.
    pub fn capture_with_token(
        &self,
    ) -> Result<(PublicationToken, Option<Arc<PostureObservation>>), MutationOwnerError> {
        let publication = self.slot.publication.lock().expect("publication poisoned");
        self.validate_publication_at(&publication, OwnerCheckpoint::Capture, "capture_with_token")?;
        if let Some(recovery) = &publication.recovery {
            return Err(MutationOwnerError::NeedsReconcile(recovery.key.clone()));
        }
        Ok((
            PublicationToken {
                identity_incarnation: self.incarnation,
                owner_epoch: self.epoch,
                generation: publication.generation,
            },
            self.slot.root.load_full(),
        ))
    }

    fn validate_publication(
        &self,
        publication: &Publication,
        site: &'static str,
    ) -> Result<(), MutationOwnerError> {
        self.validate_publication_at(publication, OwnerCheckpoint::ValidateOwner, site)
    }

    fn validate_publication_at(
        &self,
        publication: &Publication,
        checkpoint: OwnerCheckpoint,
        site: &'static str,
    ) -> Result<(), MutationOwnerError> {
        if publication.epoch != self.epoch {
            return Err(self.replaced(checkpoint, site, publication.epoch, true, true));
        }
        Ok(())
    }
}

pub struct MutationReservation {
    owner: MutationOwner,
    _guard: OwnedMutexGuard<()>,
    ticket: Option<RecoveryKey>,
}

impl MutationReservation {
    pub(crate) fn owner_epoch(&self) -> u64 {
        self.owner.epoch
    }
    pub(crate) fn agent_id(&self) -> &str {
        &self.owner.agent_id
    }
    pub(crate) fn identity_incarnation(&self) -> u64 {
        self.owner.incarnation
    }

    /// A preparation actor may only derive a new domain from a Ready root under
    /// this original reservation. Pending or replaced scopes remain fenced.
    pub(crate) fn capture_ready_snapshot(
        &self,
    ) -> Result<Option<Arc<PostureObservation>>, MutationOwnerError> {
        self.owner.capture()
    }

    /// A State-only command preserves this domain; call before begin_all fences
    /// capture. Unprepared remains explicit and is never promoted here.
    pub(crate) fn prepared_episodes_for_state_only_commit(
        &self,
    ) -> Result<Option<Arc<super::resident_state::ResidentEpisodes>>, MutationOwnerError> {
        Ok(self.owner.capture()?.and_then(|root| root.episodes.clone()))
    }

    pub(crate) fn prepared_scheduler_observer_for_state_only_commit(
        &self,
    ) -> Result<Option<Arc<SchedulerObserverFacts>>, MutationOwnerError> {
        Ok(self
            .owner
            .capture()?
            .and_then(|root| root.scheduler_observer.clone()))
    }

    pub(crate) fn prepared_work_for_state_only_commit(
        &self,
    ) -> Result<Option<Arc<super::resident_work::ResidentWorkDomain>>, MutationOwnerError> {
        Ok(self.owner.capture()?.and_then(|root| root.work.clone()))
    }

    pub(crate) fn prepared_tasks_for_state_only_commit(
        &self,
    ) -> Result<Option<Arc<super::resident_task::ResidentTaskDomain>>, MutationOwnerError> {
        Ok(self.owner.capture()?.and_then(|root| root.tasks.clone()))
    }

    pub(crate) fn prepared_scheduling_for_state_only_commit(
        &self,
    ) -> Result<Option<Arc<super::resident_scheduling::ResidentSchedulingDomain>>, MutationOwnerError>
    {
        Ok(self
            .owner
            .capture()?
            .and_then(|root| root.scheduling.clone()))
    }

    // Candidate scans and required targets share the same fencing rules.
    // On mismatch, epochs are comparable only when the slots match.
    fn mismatch(&self, owner: &MutationOwner) -> Option<(u64, bool)> {
        let same_slot = Arc::ptr_eq(&self.owner.slot, &owner.slot);
        if self.owner.epoch != owner.epoch || !same_slot {
            return Some((self.owner.epoch, same_slot));
        }
        let current = owner
            .slot
            .publication
            .lock()
            .expect("publication poisoned")
            .epoch;
        (current != owner.epoch).then_some((current, true))
    }

    pub(crate) fn matches_owner(&self, owner: &MutationOwner) -> bool {
        self.mismatch(owner).is_none()
    }

    pub(crate) fn validate_owner(
        &self,
        owner: &MutationOwner,
        site: &'static str,
    ) -> Result<(), MutationOwnerError> {
        if let Some((actual, same_slot)) = self.mismatch(owner) {
            let same_identity = self.owner.agent_id == owner.agent_id
                && self.owner.incarnation == owner.incarnation;
            return Err(owner.replaced(
                OwnerCheckpoint::ValidateOwner,
                site,
                actual,
                same_slot,
                same_identity,
            ));
        }
        Ok(())
    }

    /// Confirms this live single-owner reservation exclusively owns `scope`
    /// with no open or unreconciled recovery ticket, guarding read-first
    /// bootstrap no-op probes without creating an empty ticket.
    pub(crate) fn validate_idle_for_scope(
        &self,
        scope: &InputEvidenceScope,
    ) -> Result<(), MutationOwnerError> {
        if self.owner.agent_id != scope.agent_id
            || self.owner.incarnation != scope.identity_incarnation
            || self.ticket.is_some()
        {
            return Err(MutationOwnerError::TicketMismatch);
        }
        let publication = self
            .owner
            .slot
            .publication
            .lock()
            .expect("publication poisoned");
        self.owner
            .validate_publication(&publication, "validate_idle_for_scope")?;
        if let Some(recovery) = &publication.recovery {
            return Err(MutationOwnerError::NeedsReconcile(recovery.key.clone()));
        }
        Ok(())
    }

    fn validate_order(reservations: &[Self]) -> Result<(), MutationOwnerError> {
        for pair in reservations.windows(2) {
            if (&pair[0].owner.agent_id, pair[0].owner.incarnation)
                >= (&pair[1].owner.agent_id, pair[1].owner.incarnation)
            {
                return Err(MutationOwnerError::TicketMismatch);
            }
        }
        Ok(())
    }

    fn validate_complete_groups(
        reservations: &[Self],
        publications: &[std::sync::MutexGuard<'_, Publication>],
    ) -> Result<(), MutationOwnerError> {
        for (reservation, publication) in reservations.iter().zip(publications) {
            reservation
                .owner
                .validate_publication(publication, "validate_complete_groups")?;
            if let Some(recovery) = &publication.recovery {
                for member in &recovery.group.members {
                    let Some(slot) = member.slot.upgrade() else {
                        return Err(MutationOwnerError::NeedsReconcile(recovery.key.clone()));
                    };
                    let Some(index) = reservations
                        .iter()
                        .position(|candidate| Arc::ptr_eq(&candidate.owner.slot, &slot))
                    else {
                        return Err(MutationOwnerError::NeedsReconcile(recovery.key.clone()));
                    };
                    if publications[index].recovery.as_ref().is_none_or(|other| {
                        other.key != member.key || !Arc::ptr_eq(&other.group, &recovery.group)
                    }) {
                        return Err(MutationOwnerError::TicketMismatch);
                    }
                }
            }
        }
        Ok(())
    }

    fn validate_known(&self, known: &KnownCommit) -> Result<(), MutationOwnerError> {
        if known
            .state()
            .is_some_and(|state| state.id != self.owner.agent_id)
        {
            return Err(MutationOwnerError::TicketMismatch);
        }
        if let KnownCommit::State {
            episodes: Some(episodes),
            ..
        } = known
        {
            if !episodes.belongs_to(&self.owner.agent_id, self.owner.incarnation) {
                return Err(MutationOwnerError::TicketMismatch);
            }
        }
        if let KnownCommit::State {
            scheduler_observer: Some(observer),
            ..
        } = known
        {
            if !observer.belongs_to(&InputEvidenceScope {
                agent_id: self.owner.agent_id.clone(),
                identity_incarnation: self.owner.incarnation,
            }) {
                return Err(MutationOwnerError::TicketMismatch);
            }
        }
        if let KnownCommit::State {
            work: Some(work), ..
        } = known
        {
            if work.scope()
                != &(InputEvidenceScope {
                    agent_id: self.owner.agent_id.clone(),
                    identity_incarnation: self.owner.incarnation,
                })
            {
                return Err(MutationOwnerError::TicketMismatch);
            }
        }
        if let KnownCommit::State {
            tasks: Some(tasks), ..
        } = known
        {
            if tasks.scope()
                != &(InputEvidenceScope {
                    agent_id: self.owner.agent_id.clone(),
                    identity_incarnation: self.owner.incarnation,
                })
            {
                return Err(MutationOwnerError::TicketMismatch);
            }
        }
        if let KnownCommit::State {
            scheduling: Some(domain),
            ..
        } = known
        {
            if domain.scope()
                != &(InputEvidenceScope {
                    agent_id: self.owner.agent_id.clone(),
                    identity_incarnation: self.owner.incarnation,
                })
            {
                return Err(MutationOwnerError::TicketMismatch);
            }
        }
        if let KnownCommit::Metadata(facts) = known {
            if let Some(identity) = &facts.identity {
                if identity.agent_id != self.owner.agent_id
                    || (identity.incarnation != self.owner.incarnation && facts.state.is_some())
                {
                    return Err(MutationOwnerError::TicketMismatch);
                }
            }
        }
        Ok(())
    }

    pub(crate) fn begin_all(
        reservations: &mut [Self],
        operation_id: String,
    ) -> Result<Vec<RecoveryKey>, MutationOwnerError> {
        Self::begin_all_inner(reservations, operation_id, None, false)
    }

    pub fn begin_all_identity_change(
        reservations: &mut [Self],
        operation_id: String,
    ) -> Result<Vec<RecoveryKey>, MutationOwnerError> {
        Self::begin_all_inner(reservations, operation_id, None, true)
    }

    /// Registers a frozen durable result address in the same critical section
    /// that closes the original operation's publication gate.
    pub fn begin_all_with_witness(
        reservations: &mut [Self],
        operation_id: String,
        witness: MutationWitness,
    ) -> Result<Vec<RecoveryKey>, MutationOwnerError> {
        Self::begin_all_inner(reservations, operation_id, Some(witness), false)
    }

    fn begin_all_inner(
        reservations: &mut [Self],
        operation_id: String,
        witness: Option<MutationWitness>,
        identity_change: bool,
    ) -> Result<Vec<RecoveryKey>, MutationOwnerError> {
        Self::validate_order(reservations)?;
        let mut publications = reservations
            .iter()
            .map(|r| {
                r.owner
                    .slot
                    .publication
                    .lock()
                    .expect("publication poisoned")
            })
            .collect::<Vec<_>>();
        for (reservation, publication) in reservations.iter().zip(&publications) {
            reservation
                .owner
                .validate_publication(publication, "begin_all_inner")?;
            if let Some(recovery) = &publication.recovery {
                return Err(MutationOwnerError::NeedsReconcile(recovery.key.clone()));
            }
        }
        if let Some(witness) = &witness {
            let scopes = reservations
                .iter()
                .map(|reservation| InputEvidenceScope {
                    agent_id: reservation.agent_id().to_owned(),
                    identity_incarnation: reservation.identity_incarnation(),
                })
                .collect::<Vec<_>>();
            if !witness.matches_scope_group(&scopes)
                || witness.operation_id() != operation_id
                || witness.original_attempt_finished()
            {
                return Err(MutationOwnerError::TicketMismatch);
            }
        }
        let keys = reservations
            .iter()
            .map(|reservation| RecoveryKey {
                agent_id: reservation.owner.agent_id.clone(),
                identity_incarnation: reservation.owner.incarnation,
                operation_id: operation_id.clone(),
            })
            .collect::<Vec<_>>();
        let group = Arc::new(RecoveryGroup {
            members: reservations
                .iter()
                .zip(&keys)
                .map(|(reservation, key)| RecoveryMember {
                    key: key.clone(),
                    slot: Arc::downgrade(&reservation.owner.slot),
                })
                .collect(),
        });
        for ((reservation, publication), key) in
            reservations.iter().zip(&mut publications).zip(&keys)
        {
            let original_root = reservation.owner.slot.root.load_full();
            publication.recovery = Some(RecoveryRecord {
                key: key.clone(),
                phase: RecoveryPhase::Committing,
                started_at: std::time::Instant::now(),
                identity_change,
                committed_state: None,
                committed_runtime: None,
                known: None,
                witness: witness.clone(),
                original_state: original_root
                    .as_ref()
                    .map(|root| Arc::downgrade(&root.state)),
                installed_state_readback: None,
                original_identity: original_root.and_then(|root| root.identity.clone()),
                identity_rename: None,
                prepared_queue_posture: None,
                prepared_scheduler_events: None,
                _original_input_evidence: None,
                group: group.clone(),
            });
        }
        drop(publications);
        for (reservation, key) in reservations.iter_mut().zip(&keys) {
            reservation.ticket = Some(key.clone());
        }
        Ok(keys)
    }

    pub(crate) fn committed_all(
        reservations: &mut [Self],
        known: Vec<KnownCommit>,
    ) -> Result<(), MutationOwnerError> {
        Self::committed_all_with_read_facts(
            reservations,
            known.into_iter().map(|known| (known, None)).collect(),
        )
    }

    pub(crate) fn committed_all_with_read_facts(
        reservations: &mut [Self],
        known: Vec<(KnownCommit, Option<StateReadFacts>)>,
    ) -> Result<(), MutationOwnerError> {
        if reservations.len() != known.len() {
            return Err(MutationOwnerError::TicketMismatch);
        }
        Self::validate_order(reservations)?;
        let mut publications = reservations
            .iter()
            .map(|r| {
                r.owner
                    .slot
                    .publication
                    .lock()
                    .expect("publication poisoned")
            })
            .collect::<Vec<_>>();
        Self::validate_complete_groups(reservations, &publications)?;
        for ((reservation, publication), (facts, read_facts)) in
            reservations.iter().zip(&publications).zip(&known)
        {
            reservation.check_ticket(publication)?;
            reservation.validate_known(facts)?;
            if publication.recovery.as_ref().is_some_and(|recovery| {
                recovery.known.as_ref().is_some_and(|saved| {
                    !saved.same_facts(facts)
                        || read_facts.is_some_and(|facts| {
                            recovery.prepared_queue_posture != facts.queue_posture
                                || recovery.prepared_scheduler_events != facts.scheduler_events
                        })
                })
            }) {
                return Err(MutationOwnerError::TicketMismatch);
            }
        }
        for (publication, (facts, read_facts)) in publications.iter_mut().zip(known) {
            let recovery = publication.recovery.as_mut().expect("checked ticket");
            if let Some(facts) = read_facts {
                recovery.prepared_queue_posture = facts.queue_posture;
                recovery.prepared_scheduler_events = facts.scheduler_events;
            }
            recovery.set_known(facts);
        }
        Ok(())
    }

    /// Replace the derived-domain projections of an already-known single-owner
    /// committing ticket after an in-place authoritative rebuild from SQLite.
    /// Canonical `AgentState` must remain identical (modulo queue `pending`
    /// projection sync when `allow_queue_pending_sync` is set).
    pub(crate) fn update_rebuilt_known_state(
        &mut self,
        rebuilt: KnownCommit,
        allow_queue_pending_sync: bool,
    ) -> Result<(), MutationOwnerError> {
        let mut publication = self
            .owner
            .slot
            .publication
            .lock()
            .expect("publication poisoned");
        self.check_ticket(&publication)?;
        self.validate_known(&rebuilt)?;
        let recovery = publication
            .recovery
            .as_mut()
            .ok_or(MutationOwnerError::TicketMismatch)?;
        if recovery.phase != RecoveryPhase::Committing || recovery.group.members.len() != 1 {
            return Err(MutationOwnerError::TicketMismatch);
        }
        match (recovery.known.as_ref(), &rebuilt) {
            (
                Some(KnownCommit::State {
                    state: old_state, ..
                }),
                KnownCommit::State {
                    state: new_state, ..
                },
            ) => {
                let state_matches = if allow_queue_pending_sync {
                    let mut synced = (**old_state).clone();
                    synced.pending = new_state.pending;
                    synced == **new_state
                } else {
                    old_state == new_state
                };
                if !state_matches {
                    return Err(MutationOwnerError::TicketMismatch);
                }
            }
            _ => return Err(MutationOwnerError::TicketMismatch),
        }
        recovery.set_known(rebuilt);
        Ok(())
    }

    /// Accept only a coherent Episode receipt lookup made while this complete
    /// single-owner reservation is held. Some is the loader's current exact root,
    /// not the historical command candidate; Metadata is a retired current
    /// identity with explicitly absent state for this slot. None proves the original attempt
    /// did not commit; it preserves the old root and is not an Applied result.
    pub(crate) fn resolve_episode_unknown(
        reservations: &mut [Self],
        key: &RecoveryKey,
        witness: &MutationWitness,
        committed: Option<KnownCommit>,
        read_facts: Option<StateReadFacts>,
    ) -> Result<WitnessUnknownResolution, MutationOwnerError> {
        Self::resolve_witness_unknown(
            reservations,
            key,
            witness,
            MutationWitnessKind::EpisodeMemory,
            committed,
            read_facts,
        )
    }

    pub(crate) fn resolve_control_unknown(
        reservations: &mut [Self],
        key: &RecoveryKey,
        witness: &MutationWitness,
        committed: Option<KnownCommit>,
    ) -> Result<WitnessUnknownResolution, MutationOwnerError> {
        Self::resolve_witness_unknown(
            reservations,
            key,
            witness,
            MutationWitnessKind::Control,
            committed,
            None,
        )
    }

    /// Validate the complete original group without clearing any publication
    /// gate. Negative resolution uses this before fallible pending-ticket
    /// release, while retaining the same reservations through the final clear.
    pub(crate) fn validate_input_unknown(
        reservations: &[Self],
        key: &RecoveryKey,
        witness: &MutationWitness,
    ) -> Result<(), MutationOwnerError> {
        Self::validate_order(reservations)?;
        let publications = reservations
            .iter()
            .map(|reservation| {
                reservation
                    .owner
                    .slot
                    .publication
                    .lock()
                    .expect("publication poisoned")
            })
            .collect::<Vec<_>>();
        Self::validate_input_unknown_locked(reservations, &publications, key, witness).map(|_| ())
    }

    fn validate_input_unknown_locked(
        reservations: &[Self],
        publications: &[std::sync::MutexGuard<'_, Publication>],
        key: &RecoveryKey,
        witness: &MutationWitness,
    ) -> Result<Vec<usize>, MutationOwnerError> {
        Self::validate_complete_groups(reservations, publications)?;
        if witness.kind() != MutationWitnessKind::InputMutation
            || witness.operation_id() != key.operation_id
        {
            return Err(MutationOwnerError::TicketMismatch);
        }
        // reserve_all may contain other ready scopes or complete recovery
        // groups. Only this original attempt's members may be resolved here.
        let selected = publications
            .iter()
            .enumerate()
            .filter_map(|(index, publication)| {
                publication
                    .recovery
                    .as_ref()
                    .filter(|recovery| {
                        recovery.key.operation_id == key.operation_id
                            && recovery
                                .witness
                                .as_ref()
                                .is_some_and(|saved| saved.same_attempt(witness))
                    })
                    .map(|_| index)
            })
            .collect::<Vec<_>>();
        let scopes = selected
            .iter()
            .map(|&index| InputEvidenceScope {
                agent_id: reservations[index].agent_id().to_owned(),
                identity_incarnation: reservations[index].identity_incarnation(),
            })
            .collect::<Vec<_>>();
        if !witness.matches_scope_group(&scopes)
            || !selected.iter().any(|&index| {
                reservations[index].agent_id() == key.agent_id
                    && reservations[index].identity_incarnation() == key.identity_incarnation
            })
        {
            return Err(MutationOwnerError::TicketMismatch);
        }
        for &index in &selected {
            let reservation = &reservations[index];
            let recovery = publications[index]
                .recovery
                .as_ref()
                .expect("selected recovery");
            if recovery.known.is_some()
                || recovery.key.agent_id != reservation.agent_id()
                || recovery.key.identity_incarnation != reservation.identity_incarnation()
                || recovery.group.members.len() != selected.len()
            {
                return Err(MutationOwnerError::TicketMismatch);
            }
        }
        if !witness.original_attempt_finished() {
            return Err(MutationOwnerError::NeedsReconcile(key.clone()));
        }
        Ok(selected)
    }

    /// Promote only the complete original group, after fresh whole-transaction
    /// receipt resolution. Current roots are independent of the original result.
    pub(crate) fn resolve_input_unknown(
        reservations: &mut [Self],
        key: &RecoveryKey,
        witness: &MutationWitness,
        committed: Option<Vec<KnownCommit>>,
    ) -> Result<WitnessUnknownResolution, MutationOwnerError> {
        Self::resolve_input_unknown_inner(reservations, key, witness, committed, false, None)
    }

    /// Only the never-activated exclusive actor may keep an original startup
    /// phase cold. Ordinary same-inc Deleting resolution still needs domains.
    pub(crate) fn resolve_startup_input_unknown(
        reservations: &mut [Self],
        key: &RecoveryKey,
        witness: &MutationWitness,
        committed: Option<Vec<KnownCommit>>,
        capability: &crate::runtime_db::input_evidence_snapshot::legacy_recovery::ExclusiveStartupInputRecovery<'_>,
        db: &crate::runtime_db::RuntimeDb,
    ) -> anyhow::Result<WitnessUnknownResolution> {
        capability.validate_database(db)?;
        if let Some(facts) = &committed {
            anyhow::ensure!(facts.iter().all(|facts|matches!(facts,KnownCommit::Metadata(metadata) if metadata.state.is_none())),"startup input recovery cannot install State or domains");
        }
        Ok(Self::resolve_input_unknown_inner(
            reservations,
            key,
            witness,
            committed,
            true,
            None,
        )?)
    }

    pub(in crate::runtime) fn resolve_task_stop_input_unknown(
        reservations: &mut [Self],
        key: &RecoveryKey,
        witness: &MutationWitness,
        committed: Vec<KnownCommit>,
        evidence: OriginalInputRecoveryEvidence,
    ) -> Result<WitnessUnknownResolution, MutationOwnerError> {
        if matches!(
            evidence,
            OriginalInputRecoveryEvidence::Command(_)
                | OriginalInputRecoveryEvidence::TaskStatus(_)
                | OriginalInputRecoveryEvidence::ChildTerminal(_)
                | OriginalInputRecoveryEvidence::ChildBinding(_)
        ) {
            return Err(MutationOwnerError::TicketMismatch);
        }
        Self::resolve_input_unknown_inner(
            reservations,
            key,
            witness,
            Some(committed),
            false,
            Some(Arc::new(evidence)),
        )
    }

    pub(in crate::runtime) fn resolve_original_command_input_unknown(
        reservations: &mut [Self],
        key: &RecoveryKey,
        witness: &MutationWitness,
        committed: Vec<KnownCommit>,
        proof: Arc<crate::runtime_db::command_task_terminal::OriginalCommandTaskSparseRecovery>,
    ) -> Result<WitnessUnknownResolution, MutationOwnerError> {
        Self::resolve_input_unknown_inner(
            reservations,
            key,
            witness,
            Some(committed),
            false,
            Some(Arc::new(OriginalInputRecoveryEvidence::Command(proof))),
        )
    }

    pub(in crate::runtime) fn resolve_task_status_metadata_input_unknown(
        reservations: &mut [Self],
        key: &RecoveryKey,
        witness: &MutationWitness,
        committed: Vec<KnownCommit>,
        proof: Arc<super::input_recovery::TaskStatusMetadataKnown>,
    ) -> Result<WitnessUnknownResolution, MutationOwnerError> {
        Self::resolve_input_unknown_inner(
            reservations,
            key,
            witness,
            Some(committed),
            false,
            Some(Arc::new(OriginalInputRecoveryEvidence::TaskStatus(proof))),
        )
    }

    pub(in crate::runtime) fn resolve_child_terminal_input_unknown(
        reservations: &mut [Self],
        key: &RecoveryKey,
        witness: &MutationWitness,
        proof: Arc<super::input_recovery::ChildTerminalKnown>,
    ) -> Result<WitnessUnknownResolution, MutationOwnerError> {
        Self::resolve_input_unknown_inner(
            reservations,
            key,
            witness,
            Some(proof.known()),
            false,
            Some(Arc::new(OriginalInputRecoveryEvidence::ChildTerminal(
                proof,
            ))),
        )
    }

    pub(in crate::runtime) fn resolve_child_monitor_binding_input_unknown(
        reservations: &mut [Self],
        key: &RecoveryKey,
        witness: &MutationWitness,
        proof: Arc<super::input_recovery::ChildMonitorBindingKnown>,
    ) -> Result<WitnessUnknownResolution, MutationOwnerError> {
        Self::resolve_input_unknown_inner(
            reservations,
            key,
            witness,
            Some(vec![proof.known()]),
            false,
            Some(Arc::new(OriginalInputRecoveryEvidence::ChildBinding(proof))),
        )
    }
    fn resolve_input_unknown_inner(
        reservations: &mut [Self],
        key: &RecoveryKey,
        witness: &MutationWitness,
        committed: Option<Vec<KnownCommit>>,
        startup_cold: bool,
        task_stop_evidence: Option<Arc<OriginalInputRecoveryEvidence>>,
    ) -> Result<WitnessUnknownResolution, MutationOwnerError> {
        Self::validate_order(reservations)?;
        let mut publications = reservations
            .iter()
            .map(|reservation| {
                reservation
                    .owner
                    .slot
                    .publication
                    .lock()
                    .expect("publication poisoned")
            })
            .collect::<Vec<_>>();
        let selected =
            Self::validate_input_unknown_locked(reservations, &publications, key, witness)?;
        if let Some(known) = committed {
            if known.len() != selected.len() {
                return Err(MutationOwnerError::TicketMismatch);
            }
            for (&index, facts) in selected.iter().zip(&known) {
                let reservation = &reservations[index];
                let publication = &publications[index];
                let stop_specific = task_stop_evidence.as_ref().is_some_and(|evidence| {
                    let Some(attempt)=witness.input_attempt() else { return false; };
                    match evidence.as_ref() {
                        OriginalInputRecoveryEvidence::ChildBinding(proof)=> {
                            selected.len()==1 && proof.evidence().matches_original(attempt)
                                && proof.evidence().receipt().prepared.scopes()==attempt.prepared().scopes()
                                && facts.same_facts(&proof.known())
                        }
                        OriginalInputRecoveryEvidence::ChildTerminal(proof)=>{
                            proof.evidence().matches_original(attempt)
                                && proof.evidence().receipt().prepared.scopes()==attempt.prepared().scopes()
                                && proof.known_for_scope(&super::resident_input_evidence::InputEvidenceScope{agent_id:reservation.agent_id().to_owned(),identity_incarnation:reservation.identity_incarnation()})
                                    .is_some_and(|expected|facts.same_facts(expected))
                        }
                        OriginalInputRecoveryEvidence::TaskStatus(proof) => {
                            selected.len()==1 && proof.proof().matches_original(attempt)
                                && proof.proof().receipt().prepared.scopes()==attempt.prepared().scopes()
                                && facts.same_facts(&proof.known())
                        }
                        OriginalInputRecoveryEvidence::Command(proof) => {
                            selected.len()==1 && proof.matches_original(attempt)
                                && proof.mode()!=crate::runtime_db::command_task_terminal::CommandTaskTerminalInstallMode::Current
                                && matches!(facts,KnownCommit::Metadata(metadata) if metadata.state.is_none() && metadata.identity.as_deref()==proof.identity())
                        }
                        OriginalInputRecoveryEvidence::Sparse(proof) => {
                            if selected.len()!=1 || !proof.matches_original(attempt)
                                || proof.receipt().prepared.scopes()!=attempt.prepared().scopes()
                                || proof.mode()==crate::runtime_db::task_stop::TaskStopPhaseInstallMode::Current {
                                return false;
                            }
                            let presence_matches=matches!((proof.mode(),proof.state_presence()),
                                (crate::runtime_db::task_stop::TaskStopPhaseInstallMode::NoState,crate::runtime_db::task_stop::TaskStopSparseStatePresence::Absent)
                                |(crate::runtime_db::task_stop::TaskStopPhaseInstallMode::Incomplete,crate::runtime_db::task_stop::TaskStopSparseStatePresence::PresentUnprepared)
                                |(crate::runtime_db::task_stop::TaskStopPhaseInstallMode::Retired,crate::runtime_db::task_stop::TaskStopSparseStatePresence::NotReadRetired));
                            if !presence_matches { return false; }
                            let cold=reservation.owner.slot.root.load_full().as_ref().is_none_or(|root|
                                root.episodes.is_none() && root.scheduler_observer.is_none() && root.work.is_none() && root.tasks.is_none());
                            cold && matches!(facts,KnownCommit::Metadata(metadata) if metadata.state.is_none()
                                && metadata.identity.as_deref()==proof.identity())
                        }
                        OriginalInputRecoveryEvidence::Partial(partial) => {
                            let proof=partial.evidence();
                            selected.len()==1 && proof.matches_original(attempt)
                                && proof.mode()==crate::runtime_db::task_stop::TaskStopPhaseInstallMode::Incomplete
                                && reservation.owner.slot.root.load_full().as_ref().is_none_or(|root|root.tasks.is_none())
                                && matches!(facts,KnownCommit::State{tasks:None,..})
                                && facts.same_facts(&partial.known())
                        }
                        OriginalInputRecoveryEvidence::Readonly(proofs) => proofs.iter().any(|proof| {
                            let child=proof.child();
                            if child.target().scope.agent_id!=reservation.agent_id()
                                || child.target().scope.identity_incarnation!=reservation.identity_incarnation()
                                || !proof.matches_original(attempt) { return false; }
                            let Some(original)=witness.initial_task_stop_readonly(reservation.agent_id()) else { return false; };
                            if original.target()!=child.target() { return false; }
                            if child.state_present()==Some(true) && matches!(original.known(),KnownCommit::State{..}) {
                                facts.same_facts(&original.known())
                            } else {
                                matches!(facts,KnownCommit::Metadata(metadata) if metadata.state.is_none()
                                    && metadata.identity.as_ref().is_some_and(|identity|identity.as_ref()==child.identity().as_ref()))
                            }
                        }),
                    }
                });
                if stop_specific {
                    reservation.validate_known(facts)?;
                    continue;
                }
                // A sealed sparse proof cannot fall through to a broader route.
                if matches!(
                    task_stop_evidence.as_deref(),
                    Some(
                        OriginalInputRecoveryEvidence::Sparse(_)
                            | OriginalInputRecoveryEvidence::Partial(_)
                            | OriginalInputRecoveryEvidence::Command(_)
                            | OriginalInputRecoveryEvidence::TaskStatus(_)
                            | OriginalInputRecoveryEvidence::ChildBinding(_)
                    )
                ) {
                    return Err(MutationOwnerError::TicketMismatch);
                }
                match facts {
                    KnownCommit::State {
                        episodes: Some(_),
                        scheduler_observer: Some(_),
                        ..
                    } => {}
                    KnownCommit::Metadata(metadata) => {
                        let cold_current = metadata.state.is_none()
                            && metadata.identity.as_ref().is_some_and(|identity| {
                                identity.agent_id == reservation.agent_id()
                                    && identity.incarnation == reservation.identity_incarnation()
                                    && (identity.status == AgentRegistryStatus::Active
                                        || (startup_cold
                                            && identity.status == AgentRegistryStatus::Deleting))
                            })
                            && if startup_cold {
                                reservation.owner.slot.root.load_full().as_ref().is_none_or(
                                    |root| {
                                        root.episodes.is_none()
                                            && root.scheduler_observer.is_none()
                                            && root.work.is_none()
                                            && root.tasks.is_none()
                                    },
                                )
                            } else {
                                publication
                                    .recovery
                                    .as_ref()
                                    .is_some_and(|recovery| recovery.original_state.is_none())
                                    && reservation.owner.slot.root.load_full().is_none()
                            };
                        if startup_cold && !cold_current {
                            return Err(MutationOwnerError::TicketMismatch);
                        }
                        if !cold_current {
                            validate_retired_episode_facts(facts, reservation.owner.incarnation)?;
                        }
                    }
                    _ => return Err(MutationOwnerError::TicketMismatch),
                }
                reservation.validate_known(facts)?;
            }
            for (&index, facts) in selected.iter().zip(known) {
                let recovery = publications[index]
                    .recovery
                    .as_mut()
                    .expect("validated group");
                recovery.set_known(facts);
                recovery._original_input_evidence = task_stop_evidence.clone();
                recovery.phase = RecoveryPhase::NeedsReconcile;
            }
            Ok(WitnessUnknownResolution::Known)
        } else {
            for &index in &selected {
                publications[index].recovery = None;
            }
            drop(publications);
            for index in selected {
                reservations[index].ticket = None;
            }
            Ok(WitnessUnknownResolution::NotCommitted)
        }
    }

    fn resolve_witness_unknown(
        reservations: &mut [Self],
        key: &RecoveryKey,
        witness: &MutationWitness,
        expected_family: MutationWitnessKind,
        committed: Option<KnownCommit>,
        read_facts: Option<StateReadFacts>,
    ) -> Result<WitnessUnknownResolution, MutationOwnerError> {
        Self::validate_order(reservations)?;
        let mut publications = reservations
            .iter()
            .map(|r| {
                r.owner
                    .slot
                    .publication
                    .lock()
                    .expect("publication poisoned")
            })
            .collect::<Vec<_>>();
        Self::validate_complete_groups(reservations, &publications)?;
        if reservations.len() != 1 {
            return Err(MutationOwnerError::TicketMismatch);
        }
        let recovery = publications[0]
            .recovery
            .as_ref()
            .ok_or(MutationOwnerError::TicketMismatch)?;
        if &recovery.key != key
            || witness.kind() != expected_family
            || recovery.group.members.len() != 1
            || recovery.known.is_some()
            || recovery
                .witness
                .as_ref()
                .is_none_or(|saved| !saved.same_attempt(witness))
            || witness.operation_id() != key.operation_id
            || witness.owner() != (key.agent_id.as_str(), key.identity_incarnation)
        {
            return Err(MutationOwnerError::TicketMismatch);
        }
        if !witness.original_attempt_finished() {
            return Err(MutationOwnerError::NeedsReconcile(key.clone()));
        }
        match committed {
            Some(
                known @ KnownCommit::State {
                    episodes: Some(_), ..
                },
            ) => {
                reservations[0].validate_known(&known)?;
                let recovery = publications[0].recovery.as_mut().expect("checked recovery");
                if let Some(facts) = read_facts {
                    recovery.prepared_queue_posture = facts.queue_posture;
                    recovery.prepared_scheduler_events = facts.scheduler_events;
                }
                recovery.set_known(known);
                recovery.phase = RecoveryPhase::NeedsReconcile;
                Ok(WitnessUnknownResolution::Known)
            }
            // Receipt presence can outlive the addressed incarnation. The
            // loader must return only current identity facts, never successor
            // state through this retired owner slot.
            Some(known @ KnownCommit::Metadata(_)) => {
                self::validate_retired_episode_facts(&known, reservations[0].owner.incarnation)?;
                reservations[0].validate_known(&known)?;
                let recovery = publications[0].recovery.as_mut().expect("checked recovery");
                recovery.set_known(known);
                recovery.phase = RecoveryPhase::NeedsReconcile;
                Ok(WitnessUnknownResolution::Known)
            }
            Some(_) => Err(MutationOwnerError::TicketMismatch),
            None => {
                publications[0].recovery = None;
                drop(publications);
                reservations[0].ticket = None;
                Ok(WitnessUnknownResolution::NotCommitted)
            }
        }
    }

    pub fn definitely_not_committed_all(
        reservations: &mut [Self],
    ) -> Result<(), MutationOwnerError> {
        Self::validate_order(reservations)?;
        let mut publications = reservations
            .iter()
            .map(|r| {
                r.owner
                    .slot
                    .publication
                    .lock()
                    .expect("publication poisoned")
            })
            .collect::<Vec<_>>();
        Self::validate_complete_groups(reservations, &publications)?;
        for (reservation, publication) in reservations.iter().zip(&publications) {
            reservation.check_ticket(publication)?;
            if publication
                .recovery
                .as_ref()
                .is_some_and(|r| r.known.is_some())
            {
                return Err(MutationOwnerError::TicketMismatch);
            }
        }
        for publication in &mut publications {
            publication.recovery = None;
        }
        drop(publications);
        for reservation in reservations {
            reservation.ticket = None;
        }
        Ok(())
    }

    pub(crate) fn has_recoverable_pending_recovery(reservations: &[Self]) -> bool {
        reservations.iter().any(|reservation| {
            let publication = reservation
                .owner
                .slot
                .publication
                .lock()
                .expect("publication poisoned");
            publication.recovery.as_ref().is_some_and(|recovery| {
                recovery.known.is_some()
                    || recovery
                        .witness
                        .as_ref()
                        .is_some_and(|witness| !witness.original_attempt_finished())
            })
        })
    }

    pub(crate) fn validate_group_known(
        reservations: &[Self],
    ) -> Result<Vec<Option<KnownCommit>>, MutationOwnerError> {
        Self::validate_order(reservations)?;
        let publications = reservations
            .iter()
            .map(|r| {
                r.owner
                    .slot
                    .publication
                    .lock()
                    .expect("publication poisoned")
            })
            .collect::<Vec<_>>();
        Self::validate_complete_groups(reservations, &publications)?;
        publications
            .iter()
            .map(|publication| match &publication.recovery {
                None => Ok(None),
                Some(recovery) => recovery
                    .known
                    .clone()
                    .map(Some)
                    .ok_or_else(|| MutationOwnerError::NeedsReconcile(recovery.key.clone())),
            })
            .collect()
    }

    pub(crate) fn reconcile_all(
        reservations: &mut [Self],
        known: Vec<Option<KnownCommit>>,
    ) -> Result<Vec<Option<Arc<PostureObservation>>>, MutationOwnerError> {
        if reservations.len() != known.len() {
            return Err(MutationOwnerError::TicketMismatch);
        }
        Self::validate_order(reservations)?;
        let roster = reservations
            .iter()
            .zip(&known)
            .map(|(reservation, known)| {
                known
                    .as_ref()
                    .map(|known| reservation.prepare_agent_list(known))
            })
            .collect::<Vec<_>>();
        let mut publications = reservations
            .iter()
            .map(|r| {
                r.owner
                    .slot
                    .publication
                    .lock()
                    .expect("publication poisoned")
            })
            .collect::<Vec<_>>();
        Self::validate_complete_groups(reservations, &publications)?;
        for ((reservation, publication), facts) in
            reservations.iter().zip(&publications).zip(&known)
        {
            match (&publication.recovery, facts) {
                (None, None) => (),
                (Some(recovery), Some(facts)) => {
                    let saved = recovery
                        .known
                        .as_ref()
                        .ok_or_else(|| MutationOwnerError::NeedsReconcile(recovery.key.clone()))?;
                    if !saved.same_facts(facts) {
                        return Err(MutationOwnerError::TicketMismatch);
                    }
                    reservation.validate_known(facts)?;
                }
                _ => return Err(MutationOwnerError::TicketMismatch),
            }
        }
        let observations = reservations
            .iter()
            .zip(&mut publications)
            .zip(known)
            .zip(roster)
            .map(|(((reservation, publication), known), roster)| {
                known.and_then(|known| {
                    reservation.install_known(
                        publication,
                        known,
                        roster.expect("known roster preparation"),
                    )
                })
            })
            .collect();
        drop(publications);
        for reservation in reservations {
            reservation.ticket = None;
        }
        Ok(observations)
    }

    pub(crate) fn publish_all_known(
        reservations: &mut [Self],
    ) -> Result<Vec<Option<Arc<PostureObservation>>>, MutationOwnerError> {
        let known = Self::validate_group_known(reservations)?;
        for (reservation, facts) in reservations.iter().zip(&known) {
            if facts.is_none()
                || reservation.ticket.as_ref()
                    != reservation.recovery()?.as_ref().map(|record| &record.key)
            {
                return Err(MutationOwnerError::TicketMismatch);
            }
        }
        Self::reconcile_all(reservations, known)
    }

    #[cfg(test)]
    pub(crate) fn publish_all(
        reservations: &mut [Self],
        states: Vec<Arc<AgentState>>,
    ) -> Result<Vec<Arc<PostureObservation>>, MutationOwnerError> {
        if reservations.len() != states.len() {
            return Err(MutationOwnerError::TicketMismatch);
        }
        let known = Self::validate_group_known(reservations)?;
        for (facts, state) in known.iter().zip(&states) {
            if facts
                .as_ref()
                .and_then(KnownCommit::state)
                .map(AsRef::as_ref)
                != Some(state.as_ref())
            {
                return Err(MutationOwnerError::TicketMismatch);
            }
        }
        Self::publish_all_known(reservations)?
            .into_iter()
            .map(|observation| observation.ok_or(MutationOwnerError::TicketMismatch))
            .collect()
    }

    pub fn recovery(&self) -> Result<Option<RecoveryRecord>, MutationOwnerError> {
        let publication = self
            .owner
            .slot
            .publication
            .lock()
            .expect("publication poisoned");
        self.owner.validate_publication(&publication, "recovery")?;
        Ok(publication.recovery.clone())
    }

    pub(super) fn mark_state_readback_installed(
        &self,
        key: &RecoveryKey,
        state: &Arc<AgentState>,
    ) -> Result<(), MutationOwnerError> {
        let mut publication = self
            .owner
            .slot
            .publication
            .lock()
            .expect("publication poisoned");
        self.owner
            .validate_publication(&publication, "mark_state_readback_installed")?;
        let record = publication
            .recovery
            .as_mut()
            .ok_or(MutationOwnerError::TicketMismatch)?;
        if &record.key != key
            || !record
                .known
                .as_ref()
                .and_then(KnownCommit::state)
                .is_some_and(|known| known == state)
        {
            return Err(MutationOwnerError::TicketMismatch);
        }
        record.installed_state_readback = Some(state.clone());
        Ok(())
    }

    pub fn begin(&mut self, operation_id: String) -> Result<RecoveryKey, MutationOwnerError> {
        Ok(Self::begin_all(std::slice::from_mut(self), operation_id)?.remove(0))
    }

    pub fn begin_identity_rename(
        &mut self,
        operation_id: String,
        before: Arc<AgentIdentityRecord>,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            before.agent_id == self.agent_id()
                && before.incarnation == self.identity_incarnation()
                && before.status == AgentRegistryStatus::Active,
            "rename identity differs from its owner"
        );
        Self::begin_all_identity_change(std::slice::from_mut(self), operation_id)?;
        let mut publication = self
            .owner
            .slot
            .publication
            .lock()
            .expect("publication poisoned");
        self.check_ticket(&publication)?;
        publication
            .recovery
            .as_mut()
            .expect("checked ticket")
            .identity_rename = Some(before);
        Ok(())
    }

    pub(crate) fn resolve_identity_rename(
        &mut self,
        db: &crate::runtime_db::RuntimeDb,
    ) -> anyhow::Result<()> {
        let Some(recovery) = self.recovery()? else {
            return Ok(());
        };
        let Some(before) = recovery
            .identity_rename
            .filter(|_| recovery.known.is_none())
        else {
            return Ok(());
        };
        // The reservation outlives the synchronous SQL attempt. Its original
        // audit event is written atomically with the identity revision.
        let facts = db
            .agent_identities()
            .recover_rename(&before, &recovery.key.operation_id)?;
        let mut publication = self
            .owner
            .slot
            .publication
            .lock()
            .expect("publication poisoned");
        self.owner
            .validate_publication(&publication, "resolve_identity_rename")?;
        let saved = publication
            .recovery
            .as_mut()
            .ok_or(MutationOwnerError::TicketMismatch)?;
        if saved.key != recovery.key || saved.known.is_some() {
            return Err(MutationOwnerError::TicketMismatch.into());
        }
        if let Some(facts) = facts {
            let known = KnownCommit::Metadata(Arc::new(IdentityMutationFacts {
                identity: facts.scope.identity.map(Arc::new),
                state: facts.scope.state,
            }));
            self.validate_known(&known)?;
            saved.prepared_scheduler_events = Some(facts.scheduler_events);
            saved.set_known(known);
        } else {
            publication.recovery = None;
            self.ticket = None;
        }
        Ok(())
    }

    #[cfg(any(test, feature = "http-test-support"))]
    pub fn definitely_not_committed(&mut self) -> Result<(), MutationOwnerError> {
        Self::definitely_not_committed_all(std::slice::from_mut(self))
    }

    #[cfg(test)]
    pub(crate) fn committed(
        &self,
        state: Arc<AgentState>,
        tasks: Option<Arc<super::resident_task::ResidentTaskDomain>>,
    ) -> Result<(), MutationOwnerError> {
        self.committed_prepared(state, None, tasks)
    }

    #[cfg(test)]
    pub(crate) fn committed_prepared(
        &self,
        state: Arc<AgentState>,
        episodes: Option<Arc<ResidentEpisodes>>,
        tasks: Option<Arc<super::resident_task::ResidentTaskDomain>>,
    ) -> Result<(), MutationOwnerError> {
        self.committed_prepared_with_inputs(state, episodes, None, tasks)
    }

    #[cfg(test)]
    pub(crate) fn committed_prepared_with_inputs(
        &self,
        state: Arc<AgentState>,
        episodes: Option<Arc<ResidentEpisodes>>,
        scheduler_observer: Option<Arc<SchedulerObserverFacts>>,
        tasks: Option<Arc<super::resident_task::ResidentTaskDomain>>,
    ) -> Result<(), MutationOwnerError> {
        self.committed_prepared_with_domains(state, episodes, scheduler_observer, None, tasks)
    }

    #[cfg(test)]
    pub(crate) fn committed_prepared_with_domains(
        &self,
        state: Arc<AgentState>,
        episodes: Option<Arc<ResidentEpisodes>>,
        scheduler_observer: Option<Arc<SchedulerObserverFacts>>,
        work: Option<Arc<super::resident_work::ResidentWorkDomain>>,
        tasks: Option<Arc<super::resident_task::ResidentTaskDomain>>,
    ) -> Result<(), MutationOwnerError> {
        let scheduling = self
            .owner
            .slot
            .root
            .load_full()
            .and_then(|root| root.scheduling.clone());
        self.committed_prepared_with_scheduling_domains(
            state,
            episodes,
            scheduler_observer,
            work,
            tasks,
            scheduling,
        )
    }
    #[cfg(any(test, feature = "http-test-support"))]
    pub(crate) fn committed_prepared_with_scheduling_domains(
        &self,
        state: Arc<AgentState>,
        episodes: Option<Arc<ResidentEpisodes>>,
        scheduler_observer: Option<Arc<SchedulerObserverFacts>>,
        work: Option<Arc<super::resident_work::ResidentWorkDomain>>,
        tasks: Option<Arc<super::resident_task::ResidentTaskDomain>>,
        scheduling: Option<Arc<super::resident_scheduling::ResidentSchedulingDomain>>,
    ) -> Result<(), MutationOwnerError> {
        self.committed_prepared_domains(
            state,
            episodes,
            scheduler_observer,
            work,
            tasks,
            scheduling,
            None,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn committed_prepared_domains(
        &self,
        state: Arc<AgentState>,
        episodes: Option<Arc<ResidentEpisodes>>,
        scheduler_observer: Option<Arc<SchedulerObserverFacts>>,
        work: Option<Arc<super::resident_work::ResidentWorkDomain>>,
        tasks: Option<Arc<super::resident_task::ResidentTaskDomain>>,
        scheduling: Option<Arc<super::resident_scheduling::ResidentSchedulingDomain>>,
        queue_posture: Option<crate::queue::QueuePostureFacts>,
        scheduler_events: Option<crate::runtime_db::current_query::SchedulerEventFacts>,
    ) -> Result<(), MutationOwnerError> {
        let mut publication = self
            .owner
            .slot
            .publication
            .lock()
            .expect("publication poisoned");
        self.check_ticket(&publication)?;
        let recovery = publication.recovery.as_ref().expect("checked ticket");
        if recovery.group.members.len() != 1 {
            return Err(MutationOwnerError::NeedsReconcile(recovery.key.clone()));
        }
        let known = KnownCommit::State {
            state,
            episodes,
            scheduler_observer,
            work,
            tasks,
            scheduling,
            runtime: recovery.committed_runtime.clone(),
        };
        self.validate_known(&known)?;
        if recovery.known.as_ref().is_some_and(|saved| {
            !saved.same_facts(&known)
                || recovery.prepared_queue_posture != queue_posture
                || recovery.prepared_scheduler_events != scheduler_events
        }) {
            return Err(MutationOwnerError::TicketMismatch);
        }
        let saved = publication.recovery.as_mut().expect("checked ticket");
        saved.prepared_queue_posture = queue_posture;
        saved.prepared_scheduler_events = scheduler_events;
        saved.set_known(known);
        Ok(())
    }

    pub(super) fn publish_prepared_scheduler_facts(
        &self,
        original: &Arc<PostureObservation>,
        identity: Arc<AgentIdentityRecord>,
        queue_posture: crate::queue::QueuePostureFacts,
        scheduler_events: crate::runtime_db::current_query::SchedulerEventFacts,
    ) -> Result<Arc<PostureObservation>, MutationOwnerError> {
        let mut publication = self
            .owner
            .slot
            .publication
            .lock()
            .expect("publication poisoned");
        self.owner
            .validate_publication(&publication, "publish_prepared_scheduler_facts")?;
        if let Some(recovery) = &publication.recovery {
            return Err(MutationOwnerError::NeedsReconcile(recovery.key.clone()));
        }
        if !self
            .owner
            .slot
            .root
            .load_full()
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(original, current))
        {
            return Err(MutationOwnerError::TicketMismatch);
        }
        publication.generation = publication
            .generation
            .checked_add(1)
            .expect("publication generation exhausted");
        let mut next = original.as_ref().clone();
        next.token.generation = publication.generation;
        next.identity = Some(identity);
        next.queue_posture = Some(queue_posture);
        next.scheduler_events = Some(scheduler_events);
        let next = Arc::new(next);
        self.owner.slot.root.store(Some(next.clone()));
        Ok(next)
    }

    pub(crate) fn publish(
        &mut self,
        state: Arc<AgentState>,
    ) -> Result<Arc<PostureObservation>, MutationOwnerError> {
        {
            let publication = self
                .owner
                .slot
                .publication
                .lock()
                .expect("publication poisoned");
            self.check_ticket(&publication)?;
            if publication
                .recovery
                .as_ref()
                .and_then(|record| record.known.as_ref())
                .is_none()
            {
                return Err(MutationOwnerError::TicketMismatch);
            }
        }
        let known = Self::validate_group_known(std::slice::from_ref(self))?;
        if known[0]
            .as_ref()
            .and_then(KnownCommit::state)
            .map(AsRef::as_ref)
            != Some(state.as_ref())
        {
            return Err(MutationOwnerError::TicketMismatch);
        }
        Self::publish_all_known(std::slice::from_mut(self))?
            .remove(0)
            .ok_or(MutationOwnerError::TicketMismatch)
    }

    #[cfg(test)]
    pub(crate) fn reconcile(
        &mut self,
        key: &RecoveryKey,
        state: Arc<AgentState>,
    ) -> Result<Arc<PostureObservation>, MutationOwnerError> {
        let recovery = self.recovery()?.ok_or(MutationOwnerError::TicketMismatch)?;
        if &recovery.key != key || state.id != self.owner.agent_id {
            return Err(MutationOwnerError::TicketMismatch);
        }
        let known = Self::validate_group_known(std::slice::from_ref(self))?;
        if known[0]
            .as_ref()
            .and_then(KnownCommit::state)
            .map(AsRef::as_ref)
            != Some(state.as_ref())
        {
            return Err(MutationOwnerError::TicketMismatch);
        }
        Self::reconcile_all(std::slice::from_mut(self), known)?
            .remove(0)
            .ok_or(MutationOwnerError::TicketMismatch)
    }

    fn check_ticket(&self, publication: &Publication) -> Result<(), MutationOwnerError> {
        self.owner
            .validate_publication(publication, "check_ticket")?;
        if self.ticket.as_ref().is_none()
            || self.ticket.as_ref() != publication.recovery.as_ref().map(|r| &r.key)
        {
            return Err(MutationOwnerError::TicketMismatch);
        }
        Ok(())
    }

    fn prepare_agent_list(&self, known: &KnownCommit) -> PreparedAgentList {
        let Some(publisher) = self.owner.list_publisher.as_ref() else {
            return PreparedAgentList::Unlisted;
        };
        let source = &publisher.source;
        let identity = match known {
            KnownCommit::Metadata(facts) => facts.identity.as_deref().cloned(),
            KnownCommit::State { .. } => match source.identity(self.agent_id()) {
                Ok(identity) => identity,
                Err(error) => {
                    tracing::warn!(agent_id = %self.agent_id(), %error, "could not select Agent list identity");
                    return PreparedAgentList::Unlisted;
                }
            },
        };
        let Some(identity) = identity.filter(|identity| {
            identity.incarnation == self.identity_incarnation()
                && is_list_publication_candidate(identity)
        }) else {
            return PreparedAgentList::Unlisted;
        };
        let previous_meta = {
            let publication = self
                .owner
                .slot
                .publication
                .lock()
                .expect("publication poisoned");
            match &publication.roster {
                PreparedAgentList::Ready(projection) => Some(projection.roster_meta().clone()),
                _ => publication
                    .observer_roster
                    .as_ref()
                    .map(|published| published.projection.roster_meta().clone()),
            }
        };
        let prepared = (|| -> anyhow::Result<_> {
            if let KnownCommit::State {
                state,
                runtime,
                work,
                scheduling,
                ..
            } = known
            {
                let queue = match runtime {
                    Some(facts) => facts.queue_posture,
                    None => self
                        .recovery()?
                        .and_then(|record| record.prepared_queue_posture),
                };
                if let Some(entry) = source.from_state(
                    &identity,
                    state,
                    queue,
                    work.as_deref(),
                    scheduling.as_deref(),
                    previous_meta.as_ref(),
                )? {
                    return Ok(entry);
                }
            }
            source.db.read_for_preparation(|tx| {
                source.read(tx, &identity, known.state().map(AsRef::as_ref))
            })
        })();
        match prepared {
            Ok(entry) => PreparedAgentList::Ready(Arc::new(entry)),
            Err(error) => {
                super::agent_list_projection::trace_preparation_failure(&identity, &error);
                PreparedAgentList::Repair(identity.revision)
            }
        }
    }

    fn install_known(
        &self,
        publication: &mut Publication,
        known: KnownCommit,
        roster: PreparedAgentList,
    ) -> Option<Arc<PostureObservation>> {
        publication.generation = publication
            .generation
            .checked_add(1)
            .expect("publication generation exhausted");
        let recovery = publication.recovery.as_ref().expect("validated recovery");
        let identity = match &known {
            KnownCommit::State { .. } => recovery.original_identity.clone(),
            KnownCommit::Metadata(facts) => facts.identity.clone(),
        };
        let active_metadata_root = match &known {
            KnownCommit::Metadata(facts)
                if facts.identity.as_ref().is_some_and(|identity| {
                    identity.incarnation == self.owner.incarnation
                        && identity.status == AgentRegistryStatus::Active
                }) =>
            {
                self.owner.slot.root.load_full()
            }
            _ => None,
        };
        let rename_root = active_metadata_root.as_ref().filter(|root| {
            recovery.identity_rename.as_ref() == root.identity.as_ref()
                && recovery.identity_rename.is_some()
                && known.state() == Some(&root.state)
        });
        let queue_posture = match &known {
            KnownCommit::State { runtime, .. } => runtime
                .as_ref()
                .map_or(recovery.prepared_queue_posture, |facts| facts.queue_posture),
            KnownCommit::Metadata(_) => recovery
                .prepared_queue_posture
                .or_else(|| rename_root.and_then(|root| root.queue_posture)),
        };
        let scheduler_events = match &known {
            KnownCommit::State { runtime, .. } => runtime
                .as_ref()
                .map_or(recovery.prepared_scheduler_events, |facts| {
                    facts.scheduler_events
                }),
            KnownCommit::Metadata(_) => recovery.prepared_scheduler_events,
        };
        let (episodes, scheduler_observer, work, tasks, scheduling, current) = match &known {
            KnownCommit::State {
                episodes,
                scheduler_observer,
                work,
                tasks,
                scheduling,
                runtime,
                ..
            } => (
                episodes.clone(),
                scheduler_observer.clone(),
                work.clone(),
                tasks.clone(),
                scheduling.clone(),
                runtime.as_ref().and_then(|facts| facts.current.clone()),
            ),
            KnownCommit::Metadata(_) => (
                active_metadata_root
                    .as_ref()
                    .and_then(|root| root.episodes.clone()),
                active_metadata_root
                    .as_ref()
                    .and_then(|root| root.scheduler_observer.clone()),
                active_metadata_root
                    .as_ref()
                    .and_then(|root| root.work.clone()),
                active_metadata_root
                    .as_ref()
                    .and_then(|root| root.tasks.clone()),
                // A rename leaves Scheduling intact, but its Audit event
                // advances Current Event coverage without a domain ACK.
                rename_root.and_then(|root| root.scheduling.clone()),
                None,
            ),
        };
        let observation = known.state().map(|state| {
            Arc::new(PostureObservation {
                token: PublicationToken {
                    identity_incarnation: self.owner.incarnation,
                    owner_epoch: self.owner.epoch,
                    generation: publication.generation,
                },
                state: state.clone(),
                identity,
                queue_posture,
                scheduler_events,
                episodes,
                scheduler_observer,
                work,
                tasks,
                scheduling,
                current,
            })
        });
        self.owner.slot.root.store(observation.clone());
        publication.install_roster(roster);
        publication.recovery = None;
        if matches!(publication.roster, PreparedAgentList::Repair(_)) {
            if let Some(publisher) = &self.owner.list_publisher {
                publisher.schedule(
                    self.agent_id(),
                    self.identity_incarnation(),
                    &self.owner.slot,
                );
            }
        }
        observation
    }
}

fn validate_retired_episode_facts(
    known: &KnownCommit,
    incarnation: u64,
) -> Result<(), MutationOwnerError> {
    let KnownCommit::Metadata(facts) = known else {
        return Err(MutationOwnerError::TicketMismatch);
    };
    if facts.state.is_some()
        || facts.identity.as_ref().is_some_and(|identity| {
            identity.incarnation < incarnation
                || (identity.incarnation == incarnation
                    && identity.status == AgentRegistryStatus::Active)
        })
    {
        return Err(MutationOwnerError::TicketMismatch);
    }
    Ok(())
}

impl Drop for MutationReservation {
    fn drop(&mut self) {
        let mut publication = self
            .owner
            .slot
            .publication
            .lock()
            .expect("publication poisoned");
        if publication.epoch == self.owner.epoch {
            if let Some(recovery) = publication.recovery.as_mut() {
                if self.ticket.as_ref() == Some(&recovery.key) {
                    recovery.phase = RecoveryPhase::NeedsReconcile;
                }
            }
        }
    }
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
#[path = "mutation_owner_tests.rs"]
mod tests;
