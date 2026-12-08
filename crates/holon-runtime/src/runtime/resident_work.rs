//! Qualified Work/wait/continuation records, separate from scheduling authority.
//! Loading/qualification belongs to same-transaction storage adapters.

mod context_queue;
mod scheduler_queue;
mod state_queue;
pub(crate) use scheduler_queue::derive_ranked_work_posture;
pub use state_queue::STATE_ACTIVE_WORK_ITEM_LIMIT;
pub(crate) use state_queue::{StateWorkQueue, StateWorkRecord};

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};

use super::input_evidence_budget::InputEvidenceBudgetLedger;
use super::resident_input_evidence::InputEvidenceScope;
#[cfg(test)]
use super::resident_input_evidence::{InputEvidenceFamily, InputEvidenceKey};
use crate::types::{
    AgentState, ExternalTriggerRecord, WaitConditionRecord, WaitConditionStatus,
    WorkItemContinuationFrame, WorkItemContinuationState, WorkItemRecord, WorkItemState,
};

pub(crate) const WORK_NONOPEN_WINDOW: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WorkFamily {
    Work,
    Wait,
    Frame,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(crate) struct WorkKey {
    pub family: WorkFamily,
    pub id: String,
}
impl WorkKey {
    pub(crate) fn new(family: WorkFamily, id: impl Into<String>) -> Self {
        Self {
            family,
            id: id.into(),
        }
    }
}

// BTreeMap's borrowed ordering must exactly match WorkKey's derived ordering.
trait WorkKeyLookup {
    fn parts(&self) -> (WorkFamily, &str);
}
impl WorkKeyLookup for WorkKey {
    fn parts(&self) -> (WorkFamily, &str) {
        (self.family, &self.id)
    }
}
impl WorkKeyLookup for (WorkFamily, &str) {
    fn parts(&self) -> (WorkFamily, &str) {
        *self
    }
}
impl PartialEq for dyn WorkKeyLookup + '_ {
    fn eq(&self, other: &Self) -> bool {
        self.parts() == other.parts()
    }
}
impl Eq for dyn WorkKeyLookup + '_ {}
impl PartialOrd for dyn WorkKeyLookup + '_ {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for dyn WorkKeyLookup + '_ {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.parts().cmp(&other.parts())
    }
}
impl<'a> std::borrow::Borrow<dyn WorkKeyLookup + 'a> for WorkKey {
    fn borrow(&self) -> &(dyn WorkKeyLookup + 'a) {
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "family", content = "record", rename_all = "snake_case")]
pub(crate) enum CanonicalWorkRecord {
    Work(WorkItemRecord),
    Wait(WaitConditionRecord),
    Frame(WorkItemContinuationFrame),
}
impl CanonicalWorkRecord {
    pub(crate) fn key(&self) -> WorkKey {
        match self {
            Self::Work(x) => WorkKey::new(WorkFamily::Work, &x.id),
            Self::Wait(x) => WorkKey::new(WorkFamily::Wait, &x.id),
            Self::Frame(x) => WorkKey::new(WorkFamily::Frame, &x.id),
        }
    }
    pub(crate) fn agent_id(&self) -> &str {
        match self {
            Self::Work(x) => &x.agent_id,
            Self::Wait(x) => &x.agent_id,
            Self::Frame(x) => &x.agent_id,
        }
    }
    /// Domain owning edges only. D3 evidence dependencies are prepared separately.
    pub(crate) fn references(&self) -> BTreeSet<WorkKey> {
        let mut keys = BTreeSet::new();
        match self {
            Self::Work(x) => {
                if let Some(id) = &x.blocked_by_wait_id {
                    keys.insert(WorkKey::new(WorkFamily::Wait, id));
                }
            }
            Self::Wait(x) => {
                if let Some(id) = &x.work_item_id {
                    keys.insert(WorkKey::new(WorkFamily::Work, id));
                }
            }
            Self::Frame(x) => {
                keys.insert(WorkKey::new(WorkFamily::Work, &x.suspended_work_item_id));
                keys.insert(WorkKey::new(WorkFamily::Work, &x.active_work_item_id));
            }
        }
        keys
    }
}

/// One Arc allocation owns a complete typed record. The digest is the exact
/// canonical bytes' digest established by the original storage transaction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct QualifiedWorkRecord {
    pub scope: InputEvidenceScope,
    pub key: WorkKey,
    pub revision: u64,
    pub content_digest: String,
    pub record: CanonicalWorkRecord,
    pub resident_bytes: usize,
}
impl QualifiedWorkRecord {
    pub(crate) fn validate(&self, scope: &InputEvidenceScope) -> Result<()> {
        ensure!(
            self.scope == *scope
                && self.record.agent_id() == scope.agent_id
                && self.record.key() == self.key,
            "qualified Work record scope/key mismatch"
        );
        ensure!(
            self.revision > 0
                && self.content_digest.len() == 64
                && self
                    .content_digest
                    .bytes()
                    .all(|x| x.is_ascii_digit() || (b'a'..=b'f').contains(&x)),
            "qualified Work record revision/digest invalid"
        );
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WorkAvailability {
    Present,
    Absent,
    Pruned,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct WorkCompletionRef {
    pub brief_id: String,
    pub transcript_entry_id: Option<String>,
    pub source_message_id: Option<String>,
}
impl WorkCompletionRef {
    #[cfg(test)]
    pub(crate) fn input_roots(&self) -> BTreeSet<InputEvidenceKey> {
        let mut keys = BTreeSet::from([InputEvidenceKey::new(
            InputEvidenceFamily::Brief,
            &self.brief_id,
        )]);
        if let Some(id) = &self.transcript_entry_id {
            keys.insert(InputEvidenceKey::new(InputEvidenceFamily::Transcript, id));
        }
        if let Some(id) = &self.source_message_id {
            keys.insert(InputEvidenceKey::new(InputEvidenceFamily::Message, id));
        }
        keys
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct WorkHistoryCoverage {
    pub limit: usize,
    /// Canonical updated_at DESC, created_at DESC, work_item_id ASC.
    pub keys: Vec<WorkKey>,
    pub is_exhaustive: bool,
}

/// Completeness is an explicit same-read-view observation, never inferred from
/// whichever bodies happen to be resident. Every focused absence is named.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct WorkCoverage {
    pub revision: u64,
    pub live_complete: bool,
    pub live_work_ids: BTreeSet<String>,
    pub unresolved_wait_ids: BTreeSet<String>,
    pub active_frame_ids: BTreeSet<String>,
    /// Complete same-view Wait IDs for each explicitly observed Turn; empty is proven.
    #[serde(default)]
    pub turn_wait_keys: BTreeMap<String, BTreeSet<String>>,
    /// Complete all-status Wait IDs with an exact TaskResult wake source.
    #[serde(default)]
    pub task_wait_keys: BTreeMap<String, BTreeSet<String>>,
    /// Complete all-status Wait IDs with this normalized trigger Message ID.
    #[serde(default)]
    pub trigger_wait_keys: BTreeMap<String, BTreeSet<String>>,
    pub mandatory_roots: BTreeSet<WorkKey>,
    #[serde(with = "work_observations")]
    pub observations: BTreeMap<WorkKey, WorkAvailability>,
    pub nonopen: WorkHistoryCoverage,
    /// Missing map entry is unprepared. Some(None) is observed no result.
    pub latest_results: BTreeMap<String, Option<WorkCompletionRef>>,
}
impl WorkCoverage {
    fn roots(&self) -> BTreeSet<WorkKey> {
        let mut keys = self.mandatory_roots.clone();
        keys.extend(
            self.live_work_ids
                .iter()
                .map(|id| WorkKey::new(WorkFamily::Work, id)),
        );
        keys.extend(
            self.unresolved_wait_ids
                .iter()
                .map(|id| WorkKey::new(WorkFamily::Wait, id)),
        );
        keys.extend(
            self.active_frame_ids
                .iter()
                .map(|id| WorkKey::new(WorkFamily::Frame, id)),
        );
        keys.extend(
            self.turn_wait_keys
                .values()
                .chain(self.task_wait_keys.values())
                .chain(self.trigger_wait_keys.values())
                .flatten()
                .map(|id| WorkKey::new(WorkFamily::Wait, id)),
        );
        keys.extend(self.nonopen.keys.iter().cloned());
        keys
    }
}

/// A whole original transaction's exact facts. Coverage is final, complete and
/// finite; only touched/newly required bodies need be returned as additions.
#[derive(Debug, Clone)]
pub(crate) struct CommittedWorkDelta {
    pub scope: InputEvidenceScope,
    pub base_revision: u64,
    pub revision: u64,
    pub records: Vec<Arc<QualifiedWorkRecord>>,
    pub removals: BTreeMap<WorkKey, WorkAvailability>,
    pub coverage: WorkCoverage,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct WorkCaptureRequest {
    pub include_live: bool,
    pub nonopen_limit: usize,
    pub mandatory_roots: BTreeSet<WorkKey>,
    pub latest_result_work_ids: BTreeSet<String>,
    /// Exact by-Turn relations, including Resolved/Cancelled Waits.
    pub required_turn_ids: BTreeSet<String>,
    /// Named by accepted/current TaskResult inputs, never arbitrary history recall.
    pub required_task_ids: BTreeSet<String>,
    pub required_trigger_message_ids: BTreeSet<String>,
}
impl WorkCaptureRequest {
    pub(crate) fn current() -> Self {
        Self {
            include_live: true,
            nonopen_limit: WORK_NONOPEN_WINDOW,
            mandatory_roots: BTreeSet::new(),
            latest_result_work_ids: BTreeSet::new(),
            required_turn_ids: BTreeSet::new(),
            required_task_ids: BTreeSet::new(),
            required_trigger_message_ids: BTreeSet::new(),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum WorkReadError {
    #[error("Work domain requires preparation: {0:?}")]
    NeedsPreparation(WorkKey),
    #[error("Work Wait relation requires preparation for Turn {0}")]
    TurnWaitsNotPrepared(String),
    #[error("Work Wait relation requires preparation for Task {0}")]
    TaskWaitsNotPrepared(String),
    #[error("Work Wait relation requires preparation for trigger Message {0}")]
    TriggerWaitsNotPrepared(String),
    #[error("Work live coverage requires preparation")]
    IncompleteLive,
    #[error(
        "Work history window requires preparation: requested={requested}, prepared={prepared}"
    )]
    WindowExpansion { requested: usize, prepared: usize },
    #[error("Work domain revision mismatch: expected={expected}, actual={actual}")]
    RevisionMismatch { expected: u64, actual: u64 },
}

#[derive(Debug)]
pub(crate) struct WorkCompletionDeliveries {
    pub generation: u64,
    // A present key with no text is an observed absence.
    pub summaries: BTreeMap<String, Option<String>>,
}

#[derive(Debug, Clone)]
pub(crate) struct ResidentWorkDomain {
    domain: super::versioned_domain::VersionedDomain<WorkKey, QualifiedWorkRecord, WorkCoverage>,
    record_limit: usize,
    byte_limit: usize,
    budget: Option<InputEvidenceBudgetLedger>,
    pub completion_deliveries: Option<Arc<WorkCompletionDeliveries>>,
}

/// Contains only selected record Arcs and copied selected coverage. No resident
/// map, root, runtime or storage handle is retained. Deliberately not Clone.
#[derive(Debug)]
pub(crate) struct CapturedWork {
    pub scope: InputEvidenceScope,
    pub revision: u64,
    pub live_complete: bool,
    pub live_work_ids: BTreeSet<String>,
    pub unresolved_wait_ids: BTreeSet<String>,
    pub active_frame_ids: BTreeSet<String>,
    pub turn_wait_keys: BTreeMap<String, BTreeSet<String>>,
    pub task_wait_keys: BTreeMap<String, BTreeSet<String>>,
    pub trigger_wait_keys: BTreeMap<String, BTreeSet<String>>,
    pub nonopen: WorkHistoryCoverage,
    pub latest_results: BTreeMap<String, Option<WorkCompletionRef>>,
    pub observations: BTreeMap<WorkKey, WorkAvailability>,
    pub records: Vec<Arc<QualifiedWorkRecord>>,
    pub budget: Option<InputEvidenceBudgetLedger>,
}

impl ResidentWorkDomain {
    pub(crate) fn bootstrap(
        scope: InputEvidenceScope,
        coverage: WorkCoverage,
        records: Vec<Arc<QualifiedWorkRecord>>,
        record_limit: usize,
        byte_limit: usize,
    ) -> Result<Self> {
        let mut domain = Self {
            domain: super::versioned_domain::VersionedDomain::new(
                "Work",
                scope,
                coverage,
                BTreeMap::new(),
            )?,
            record_limit,
            byte_limit,
            budget: None,
            completion_deliveries: None,
        };
        for record in records {
            domain.insert(record)?;
        }
        domain.trim_and_validate()?;
        Ok(domain)
    }
    pub(crate) fn with_budget(mut self, budget: InputEvidenceBudgetLedger) -> Result<Self> {
        self.budget = Some(budget);
        Ok(self)
    }
    pub(crate) fn scope(&self) -> &InputEvidenceScope {
        self.domain.scope()
    }
    pub(crate) fn coverage(&self) -> &WorkCoverage {
        self.domain.coverage()
    }
    pub(crate) fn with_completion_deliveries(
        &self,
        deliveries: Arc<WorkCompletionDeliveries>,
    ) -> Result<Self> {
        let mut next = self.clone();
        next.completion_deliveries = Some(deliveries);
        Ok(next)
    }

    pub(crate) fn with_committed(&self, delta: &CommittedWorkDelta) -> Result<Self> {
        self.domain.validate_delta_header(
            "Work",
            &delta.scope,
            self.coverage().revision,
            delta.base_revision,
            delta.revision,
            delta.coverage.revision,
            |expected, actual| WorkReadError::RevisionMismatch { expected, actual }.into(),
        )?;
        if delta.revision == delta.base_revision {
            ensure!(
                delta.records.is_empty()
                    && delta.removals.is_empty()
                    && delta.coverage == *self.coverage(),
                "Work no-op delta changed facts"
            );
        }
        let mut next = Self {
            domain: self.domain.clone(),
            record_limit: self.record_limit,
            byte_limit: self.byte_limit,
            budget: self.budget.clone(),
            completion_deliveries: self.completion_deliveries.clone(),
        };
        for (key, availability) in &delta.removals {
            ensure!(
                *availability != WorkAvailability::Present
                    && delta.coverage.observations.get(key) == Some(availability),
                "Work removal has no exact availability"
            );
            next.domain.records_mut().remove(key);
        }
        for record in &delta.records {
            ensure!(
                delta.coverage.observations.get(&record.key) == Some(&WorkAvailability::Present),
                "Work addition lacks an exact present observation"
            );
            next.insert(record.clone())?;
        }
        *next.domain.coverage_mut() = delta.coverage.clone();
        next.trim_and_validate()?;
        Ok(next)
    }
    pub(crate) fn capture(&self, request: &WorkCaptureRequest) -> Result<CapturedWork> {
        let coverage = self.coverage();
        if request.include_live && !coverage.live_complete {
            return Err(WorkReadError::IncompleteLive.into());
        }
        if request.nonopen_limit > coverage.nonopen.limit {
            return Err(WorkReadError::WindowExpansion {
                requested: request.nonopen_limit,
                prepared: coverage.nonopen.limit,
            }
            .into());
        }
        let mut roots = coverage.mandatory_roots.clone();
        roots.extend(request.mandatory_roots.iter().cloned());
        if request.include_live {
            roots.extend(
                coverage
                    .live_work_ids
                    .iter()
                    .map(|id| WorkKey::new(WorkFamily::Work, id)),
            );
            roots.extend(
                coverage
                    .unresolved_wait_ids
                    .iter()
                    .map(|id| WorkKey::new(WorkFamily::Wait, id)),
            );
            roots.extend(
                coverage
                    .active_frame_ids
                    .iter()
                    .map(|id| WorkKey::new(WorkFamily::Frame, id)),
            );
        }
        roots.extend(
            coverage
                .nonopen
                .keys
                .iter()
                .take(request.nonopen_limit)
                .cloned(),
        );
        roots.extend(
            request
                .latest_result_work_ids
                .iter()
                .map(|id| WorkKey::new(WorkFamily::Work, id)),
        );
        let turn_wait_keys = request
            .required_turn_ids
            .iter()
            .map(|turn_id| {
                coverage
                    .turn_wait_keys
                    .get(turn_id)
                    .cloned()
                    .map(|keys| (turn_id.clone(), keys))
                    .ok_or_else(|| WorkReadError::TurnWaitsNotPrepared(turn_id.clone()).into())
            })
            .collect::<Result<BTreeMap<_, _>>>()?;
        roots.extend(
            turn_wait_keys
                .values()
                .flatten()
                .map(|id| WorkKey::new(WorkFamily::Wait, id)),
        );
        let task_wait_keys = request
            .required_task_ids
            .iter()
            .map(|id| {
                coverage
                    .task_wait_keys
                    .get(id)
                    .cloned()
                    .map(|keys| (id.clone(), keys))
                    .ok_or_else(|| WorkReadError::TaskWaitsNotPrepared(id.clone()).into())
            })
            .collect::<Result<BTreeMap<_, _>>>()?;
        let trigger_wait_keys = request
            .required_trigger_message_ids
            .iter()
            .map(|id| {
                coverage
                    .trigger_wait_keys
                    .get(id)
                    .cloned()
                    .map(|keys| (id.clone(), keys))
                    .ok_or_else(|| WorkReadError::TriggerWaitsNotPrepared(id.clone()).into())
            })
            .collect::<Result<BTreeMap<_, _>>>()?;
        roots.extend(
            task_wait_keys
                .values()
                .chain(trigger_wait_keys.values())
                .flatten()
                .map(|id| WorkKey::new(WorkFamily::Wait, id)),
        );
        let selected = self.closure(roots)?;
        let work_ids = selected
            .iter()
            .filter(|key| key.family == WorkFamily::Work)
            .map(|key| key.id.clone())
            .collect::<BTreeSet<_>>();
        let latest_results = work_ids
            .iter()
            .map(|id| {
                coverage
                    .latest_results
                    .get(id)
                    .cloned()
                    .map(|value| (id.clone(), value))
                    .ok_or_else(|| {
                        WorkReadError::NeedsPreparation(WorkKey::new(WorkFamily::Work, id)).into()
                    })
            })
            .collect::<Result<BTreeMap<_, _>>>()?;
        Ok(CapturedWork {
            scope: self.scope().clone(),
            revision: coverage.revision,
            live_complete: request.include_live && coverage.live_complete,
            live_work_ids: if request.include_live {
                coverage.live_work_ids.clone()
            } else {
                BTreeSet::new()
            },
            unresolved_wait_ids: if request.include_live {
                coverage.unresolved_wait_ids.clone()
            } else {
                BTreeSet::new()
            },
            active_frame_ids: if request.include_live {
                coverage.active_frame_ids.clone()
            } else {
                BTreeSet::new()
            },
            nonopen: WorkHistoryCoverage {
                limit: request.nonopen_limit,
                keys: coverage
                    .nonopen
                    .keys
                    .iter()
                    .take(request.nonopen_limit)
                    .cloned()
                    .collect(),
                is_exhaustive: coverage.nonopen.is_exhaustive
                    && coverage.nonopen.keys.len() <= request.nonopen_limit,
            },
            latest_results,
            turn_wait_keys,
            task_wait_keys,
            trigger_wait_keys,
            observations: selected
                .iter()
                .map(|key| (key.clone(), coverage.observations[key]))
                .collect(),
            records: selected
                .iter()
                .filter_map(|key| self.domain.records().get(key).cloned())
                .collect(),
            budget: self.budget.clone(),
        })
    }
    fn insert(&mut self, record: Arc<QualifiedWorkRecord>) -> Result<()> {
        record.validate(self.scope())?;
        if let Some(old) = self.domain.records().get(&record.key) {
            ensure!(
                record.revision >= old.revision
                    && (record.revision != old.revision || record.as_ref() == old.as_ref()),
                "Work record revision/body conflict"
            );
        }
        self.domain.records_mut().insert(record.key.clone(), record);
        Ok(())
    }
    fn closure(&self, roots: BTreeSet<WorkKey>) -> Result<BTreeSet<WorkKey>> {
        let mut selected = BTreeSet::new();
        let mut pending = roots;
        while let Some(key) = pending.pop_first() {
            if !selected.insert(key.clone()) {
                continue;
            }

            match self.coverage().observations.get(&key) {
                Some(WorkAvailability::Present) => {
                    let record = self
                        .domain
                        .records()
                        .get(&key)
                        .ok_or_else(|| WorkReadError::NeedsPreparation(key.clone()))?;
                    pending.extend(record.record.references());
                }
                Some(WorkAvailability::Absent | WorkAvailability::Pruned) => {}
                None => return Err(WorkReadError::NeedsPreparation(key).into()),
            }
        }
        Ok(selected)
    }
    fn trim_and_validate(&mut self) -> Result<()> {
        let selected = {
            let scope = self.domain.scope();
            let coverage = self.domain.coverage();
            let records = self.domain.records();
            ensure!(
                coverage.live_complete && coverage.revision > 0,
                "Work domain needs complete live coverage"
            );
            let history = &coverage.nonopen;
            ensure!(
                history.limit <= WORK_NONOPEN_WINDOW
                    && history.keys.len() <= history.limit
                    && (history.is_exhaustive || history.keys.len() == history.limit),
                "Work history coverage incomplete"
            );
            ensure!(
                history.keys.iter().collect::<BTreeSet<_>>().len() == history.keys.len(),
                "Work history has duplicate keys"
            );
            let selected = self.closure(coverage.roots())?;
            for key in &selected {
                if let Some(record) = records.get(key) {
                    record.validate(scope)?;
                    ensure!(
                        record.revision <= coverage.revision,
                        "Work body is newer than its coverage"
                    );
                    if coverage.observations.get(key) == Some(&WorkAvailability::Present) {
                        let agrees = match &record.record {
                            CanonicalWorkRecord::Work(x) => {
                                coverage.live_work_ids.contains(&x.id)
                                    == matches!(
                                        x.state,
                                        WorkItemState::Open | WorkItemState::Completing
                                    )
                            }
                            CanonicalWorkRecord::Wait(x) => {
                                coverage.unresolved_wait_ids.contains(&x.id)
                                    == matches!(
                                        x.status,
                                        WaitConditionStatus::Active
                                            | WaitConditionStatus::Triggered
                                    )
                            }
                            CanonicalWorkRecord::Frame(x) => {
                                coverage.active_frame_ids.contains(&x.id)
                                    == (x.state == WorkItemContinuationState::Active)
                            }
                        };
                        ensure!(
                            agrees,
                            "Work complete membership omits an actual live record"
                        );
                        for dependency in record.record.references() {
                            ensure!(
                                coverage.observations.get(&dependency)
                                    == Some(&WorkAvailability::Present),
                                "Work owning dependency lacks a present qualified body"
                            );
                        }
                    }
                }
            }
            for id in &coverage.live_work_ids {
                let key = WorkKey::new(WorkFamily::Work, id);
                ensure!(
                    coverage.observations.get(&key) == Some(&WorkAvailability::Present),
                    "Work live membership has no present observation"
                );
                ensure!(
                    matches!(&records.get(&key).ok_or_else(|| WorkReadError::NeedsPreparation(key.clone()))?.record,
                    CanonicalWorkRecord::Work(x) if matches!(x.state,WorkItemState::Open|WorkItemState::Completing)),
                    "Work live membership differs from actual record"
                );
            }
            for id in &coverage.unresolved_wait_ids {
                let key = WorkKey::new(WorkFamily::Wait, id);
                ensure!(
                    coverage.observations.get(&key) == Some(&WorkAvailability::Present),
                    "Work live membership has no present observation"
                );
                ensure!(
                    matches!(&records.get(&key).ok_or_else(|| WorkReadError::NeedsPreparation(key.clone()))?.record,
                    CanonicalWorkRecord::Wait(x) if matches!(x.status,WaitConditionStatus::Active|WaitConditionStatus::Triggered)),
                    "Work wait membership differs from actual record"
                );
            }
            for id in &coverage.active_frame_ids {
                let key = WorkKey::new(WorkFamily::Frame, id);
                ensure!(
                    coverage.observations.get(&key) == Some(&WorkAvailability::Present),
                    "Work live membership has no present observation"
                );
                ensure!(
                    matches!(&records.get(&key).ok_or_else(|| WorkReadError::NeedsPreparation(key.clone()))?.record,
                    CanonicalWorkRecord::Frame(x) if x.state==WorkItemContinuationState::Active),
                    "Work frame membership differs from actual record"
                );
            }
            for (turn_id, wait_ids) in &coverage.turn_wait_keys {
                ensure!(
                    !turn_id.is_empty(),
                    "Work Turn Wait relation has an empty Turn ID"
                );
                for wait_id in wait_ids {
                    let key = WorkKey::new(WorkFamily::Wait, wait_id);
                    ensure!(
                        coverage.observations.get(&key) == Some(&WorkAvailability::Present),
                        "Work Turn Wait relation lacks a present qualified Wait"
                    );
                    ensure!(
                        matches!(&records.get(&key).ok_or_else(|| WorkReadError::NeedsPreparation(key.clone()))?.record,
                        CanonicalWorkRecord::Wait(wait) if wait.turn_id.as_deref() == Some(turn_id.as_str())),
                        "Work Turn Wait relation disagrees with its Wait"
                    );
                }
            }
            for record in records.values() {
                if let CanonicalWorkRecord::Wait(wait) = &record.record {
                    if let Some(observed) = wait
                        .turn_id
                        .as_ref()
                        .and_then(|id| coverage.turn_wait_keys.get(id))
                    {
                        ensure!(
                            observed.contains(&wait.id),
                            "Work Turn Wait relation omits an observed Wait"
                        );
                    }
                }
            }
            for (task_id, ids) in &coverage.task_wait_keys {
                ensure!(
                    !task_id.is_empty(),
                    "Work Task Wait relation has an empty Task ID"
                );
                for id in ids {
                    let key = WorkKey::new(WorkFamily::Wait, id);
                    ensure!(
                        coverage.observations.get(&key) == Some(&WorkAvailability::Present),
                        "Work Task Wait relation lacks a present qualified Wait"
                    );
                    ensure!(
                        matches!(&records.get(&key).ok_or_else(|| WorkReadError::NeedsPreparation(key.clone()))?.record,
                        CanonicalWorkRecord::Wait(wait) if task_wait_matches(wait, task_id)),
                        "Work Task Wait relation disagrees with its Wait"
                    );
                }
            }
            for (message_id, ids) in &coverage.trigger_wait_keys {
                ensure!(
                    !message_id.is_empty(),
                    "Work trigger Wait relation has an empty Message ID"
                );
                for id in ids {
                    let key = WorkKey::new(WorkFamily::Wait, id);
                    ensure!(
                        coverage.observations.get(&key) == Some(&WorkAvailability::Present),
                        "Work trigger Wait relation lacks a present qualified Wait"
                    );
                    ensure!(
                        matches!(&records.get(&key).ok_or_else(|| WorkReadError::NeedsPreparation(key.clone()))?.record,
                        CanonicalWorkRecord::Wait(wait) if wait.trigger_message_id() == Some(message_id.as_str())),
                        "Work trigger Wait relation disagrees with its Wait"
                    );
                }
            }
            for record in records.values() {
                if let CanonicalWorkRecord::Wait(wait) = &record.record {
                    for task_id in wait.wake_sources.iter().filter_map(|source| match source {
                        crate::types::WakeSource::TaskResult { task_id } => Some(task_id),
                        _ => None,
                    }) {
                        if let Some(ids) = coverage.task_wait_keys.get(task_id) {
                            ensure!(
                                ids.contains(&wait.id),
                                "Work Task Wait relation omits an observed Wait"
                            );
                        }
                    }
                    if let Some(ids) = wait
                        .trigger_message_id()
                        .and_then(|id| coverage.trigger_wait_keys.get(id))
                    {
                        ensure!(
                            ids.contains(&wait.id),
                            "Work trigger Wait relation omits an observed Wait"
                        );
                    }
                }
            }
            for key in &history.keys {
                ensure!(
                    coverage.observations.get(key) == Some(&WorkAvailability::Present),
                    "Work history membership has no present observation"
                );
                ensure!(
                    key.family == WorkFamily::Work
                        && matches!(&records.get(key).ok_or_else(|| WorkReadError::NeedsPreparation(key.clone()))?.record,
                    CanonicalWorkRecord::Work(x) if x.state != WorkItemState::Open),
                    "Work history membership differs from actual record"
                );
            }
            for key in &selected {
                if key.family == WorkFamily::Work && !coverage.latest_results.contains_key(&key.id)
                {
                    return Err(WorkReadError::NeedsPreparation(key.clone()).into());
                }
            }
            for (id, result) in &coverage.latest_results {
                if let Some(result) = result {
                    ensure!(
                        !result.brief_id.is_empty()
                            && result
                                .transcript_entry_id
                                .as_ref()
                                .is_none_or(|id| !id.is_empty())
                            && result
                                .source_message_id
                                .as_ref()
                                .is_none_or(|id| !id.is_empty()),
                        "Work completion reference has an empty identifier"
                    );
                    ensure!(
                        coverage
                            .observations
                            .get(&WorkKey::new(WorkFamily::Work, id))
                            == Some(&WorkAvailability::Present),
                        "absent/pruned Work has a completion reference"
                    );
                }
            }
            for pair in history.keys.windows(2) {
                let work = |key: &WorkKey| match &records[key].record {
                    CanonicalWorkRecord::Work(record) => record,
                    _ => unreachable!("validated history family"),
                };
                let first = work(&pair[0]);
                let second = work(&pair[1]);
                ensure!(
                    (
                        std::cmp::Reverse(first.updated_at),
                        std::cmp::Reverse(first.created_at),
                        &first.id
                    ) <= (
                        std::cmp::Reverse(second.updated_at),
                        std::cmp::Reverse(second.created_at),
                        &second.id
                    ),
                    "Work history order differs from the canonical frontier"
                );
            }
            selected
        };
        let present_keys: BTreeSet<WorkKey> = selected
            .iter()
            .filter(|key| {
                self.domain.coverage().observations.get(*key) == Some(&WorkAvailability::Present)
            })
            .cloned()
            .collect();
        self.domain
            .records_mut()
            .retain(|key, _| present_keys.contains(key));
        self.domain
            .coverage_mut()
            .observations
            .retain(|key, _| selected.contains(key));
        self.domain
            .coverage_mut()
            .latest_results
            .retain(|id, _| selected.contains(&WorkKey::new(WorkFamily::Work, id)));
        self.completion_deliveries = self.completion_deliveries.take().filter(|view| {
            view.summaries
                .keys()
                .all(|id| self.domain.coverage().latest_results.contains_key(id))
        });

        Ok(())
    }
}

impl CapturedWork {
    pub(crate) fn lookup(&self, key: &WorkKey) -> Result<Option<&Arc<QualifiedWorkRecord>>> {
        self.lookup_parts(key.family, &key.id)
    }
    pub(crate) fn lookup_parts(
        &self,
        family: WorkFamily,
        id: &str,
    ) -> Result<Option<&Arc<QualifiedWorkRecord>>> {
        match self
            .observations
            .get::<dyn WorkKeyLookup + '_>(&(family, id))
        {
            Some(WorkAvailability::Present) => self
                .records
                .iter()
                .find(|x| x.key.family == family && x.key.id == id)
                .map(Some)
                .ok_or_else(|| WorkReadError::NeedsPreparation(WorkKey::new(family, id)).into()),
            Some(WorkAvailability::Absent | WorkAvailability::Pruned) => Ok(None),
            None => Err(WorkReadError::NeedsPreparation(WorkKey::new(family, id)).into()),
        }
    }
    /// This relation does not qualify or load the Turn body. It only preserves
    /// the original WaitRepository::for_turn membership and canonical order.
    pub(crate) fn waits_for_turn(&self, turn_id: &str) -> Result<Vec<&WaitConditionRecord>> {
        let keys = self
            .turn_wait_keys
            .get(turn_id)
            .ok_or_else(|| WorkReadError::TurnWaitsNotPrepared(turn_id.to_owned()))?;
        let mut waits = keys
            .iter()
            .map(|id| {
                let key = WorkKey::new(WorkFamily::Wait, id);
                let record = self
                    .lookup(&key)?
                    .ok_or_else(|| WorkReadError::NeedsPreparation(key.clone()))?;
                match &record.record {
                    CanonicalWorkRecord::Wait(wait) if wait.turn_id.as_deref() == Some(turn_id) => {
                        Ok(wait)
                    }
                    _ => anyhow::bail!("captured Work Turn Wait relation differs from its Wait"),
                }
            })
            .collect::<Result<Vec<_>>>()?;
        waits.sort_by(|a, b| (a.created_at, &a.id).cmp(&(b.created_at, &b.id)));
        Ok(waits)
    }
    pub(crate) fn waits_for_task(&self, task_id: &str) -> Result<Vec<&WaitConditionRecord>> {
        let ids = self
            .task_wait_keys
            .get(task_id)
            .ok_or_else(|| WorkReadError::TaskWaitsNotPrepared(task_id.to_owned()))?;
        self.waits_in_relation(ids, |wait| task_wait_matches(wait, task_id))
    }
    pub(crate) fn waits_triggered_by(&self, message_id: &str) -> Result<Vec<&WaitConditionRecord>> {
        let ids = self
            .trigger_wait_keys
            .get(message_id)
            .ok_or_else(|| WorkReadError::TriggerWaitsNotPrepared(message_id.to_owned()))?;
        self.waits_in_relation(ids, |wait| wait.trigger_message_id() == Some(message_id))
    }
    fn waits_in_relation(
        &self,
        ids: &BTreeSet<String>,
        predicate: impl Fn(&WaitConditionRecord) -> bool,
    ) -> Result<Vec<&WaitConditionRecord>> {
        ids.iter()
            .map(|id| {
                let key = WorkKey::new(WorkFamily::Wait, id);
                let record = self
                    .lookup(&key)?
                    .ok_or_else(|| WorkReadError::NeedsPreparation(key.clone()))?;
                match &record.record {
                    CanonicalWorkRecord::Wait(wait) if predicate(wait) => Ok(wait),
                    _ => anyhow::bail!("captured Work Wait relation differs from its Wait"),
                }
            })
            .collect()
    }
    pub(crate) fn latest_result(&self, work_item_id: &str) -> Result<Option<&WorkCompletionRef>> {
        if let Some(head) = self.latest_results.get(work_item_id) {
            return Ok(head.as_ref());
        }
        Err(WorkReadError::NeedsPreparation(WorkKey::new(WorkFamily::Work, work_item_id)).into())
    }
    /// The trigger delivery observation remains an explicit D6 adapter; no SQL
    /// or Task/Timer/Trigger authority is hidden inside this pure projection.
    pub(crate) fn work_queue(
        &self,
        state: &AgentState,
        triggers: Vec<ExternalTriggerRecord>,
    ) -> Result<crate::work_item_scheduling::WorkQueueReadModel> {
        ensure!(
            state.id == self.scope.agent_id,
            "Work projection State scope mismatch"
        );
        if !self.live_complete {
            return Err(WorkReadError::IncompleteLive.into());
        }
        if self.nonopen.limit < WORK_NONOPEN_WINDOW && !self.nonopen.is_exhaustive {
            return Err(WorkReadError::WindowExpansion {
                requested: WORK_NONOPEN_WINDOW,
                prepared: self.nonopen.limit,
            }
            .into());
        }
        if let Some(id) = &state.current_work_item_id {
            self.lookup(&WorkKey::new(WorkFamily::Work, id))?;
        }
        ensure!(
            triggers
                .iter()
                .all(|record| record.target_agent_id == self.scope.agent_id),
            "Work trigger adapter scope mismatch"
        );
        let displayed_work_ids = queue_displayed_work_ids(self)?;
        let mut works = crate::storage::QueueWorkBuilder::default();
        let mut waits = Vec::new();
        let mut frames = Vec::new();
        for evidence in &self.records {
            match &evidence.record {
                CanonicalWorkRecord::Work(x)
                    if displayed_work_ids.binary_search(&x.id.as_str()).is_ok() =>
                {
                    let key = crate::storage::clone_queue_work_item_key(&x.id)?;
                    works.push(key, clone_queue_work_record(x)?)?;
                }
                CanonicalWorkRecord::Wait(x)
                    if self.unresolved_wait_ids.contains(&x.id)
                        && x.status == WaitConditionStatus::Active =>
                {
                    push_queue_record_clone(&mut waits, x)?;
                }
                CanonicalWorkRecord::Frame(x) if self.active_frame_ids.contains(&x.id) => {
                    push_queue_record_clone(&mut frames, x)?;
                }
                _ => {}
            }
        }
        // Triggered waits remain resident obligations, but the existing queue
        // reader projects only Active waits owned by an Open WorkItem.
        let works = works.finish();
        retain_queue_active_waits(&mut waits, &works);
        crate::storage::derive_context_work_queue(
            state.current_work_item_id.as_deref(),
            works,
            triggers,
            waits,
            frames,
        )
    }
}

fn queue_displayed_work_ids(captured: &CapturedWork) -> Result<Vec<&str>> {
    let candidates = captured
        .records
        .iter()
        .filter_map(|evidence| match &evidence.record {
            CanonicalWorkRecord::Work(work) if work.state == WorkItemState::Open => {
                Some(work.id.as_str())
            }
            _ => None,
        })
        .chain(captured.nonopen.keys.iter().map(|key| key.id.as_str()));
    let count = candidates.clone().count();
    let mut ids = Vec::new();
    if count > 0 {
        ids.try_reserve_exact(count).map_err(|_| {
            std::io::Error::other("ResourceExhausted: resident displayed-ID allocation")
        })?;
    }
    ids.extend(candidates);
    ids.sort_unstable();
    ids.dedup();
    Ok(ids)
}

fn clone_queue_work_record(work: &WorkItemRecord) -> Result<WorkItemRecord> {
    Ok(work.clone())
}

fn push_queue_record_clone<T: Serialize + Clone>(records: &mut Vec<T>, record: &T) -> Result<()> {
    if records.len() == records.capacity() {
        let additional = records.capacity().max(4);
        records.try_reserve_exact(additional).map_err(|_| {
            std::io::Error::other("ResourceExhausted: resident queue record allocation")
        })?;
    }
    records.push(record.clone());
    Ok(())
}

fn retain_queue_active_waits(
    waits: &mut Vec<WaitConditionRecord>,
    works: &crate::storage::QueueLatestWork,
) {
    waits.retain(|wait| {
        wait.work_item_id.as_ref().is_none_or(|id| {
            works
                .get(id)
                .is_some_and(|work| work.state == WorkItemState::Open)
        })
    });
}

// JSON object keys cannot represent the typed family/id pair. An ordered pair
// list preserves its exact shape and rejects duplicate keys on durable decode.
mod work_observations {
    use super::{BTreeMap, WorkAvailability, WorkKey};
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub(super) fn serialize<S: Serializer>(
        values: &BTreeMap<WorkKey, WorkAvailability>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        values.iter().collect::<Vec<_>>().serialize(serializer)
    }
    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<BTreeMap<WorkKey, WorkAvailability>, D::Error> {
        let entries = Vec::<(WorkKey, WorkAvailability)>::deserialize(deserializer)?;
        let mut values = BTreeMap::new();
        for (key, value) in entries {
            if values.insert(key, value).is_some() {
                return Err(serde::de::Error::custom("duplicate Work availability key"));
            }
        }
        Ok(values)
    }
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
mod tests {
    use super::*;

    mod context_queue_tests;

    fn scope() -> InputEvidenceScope {
        InputEvidenceScope {
            agent_id: "resident-work-agent".into(),
            identity_incarnation: 3,
        }
    }
    fn qualified(id: &str, state: WorkItemState, revision: u64) -> Arc<QualifiedWorkRecord> {
        let mut work = WorkItemRecord::new(&scope().agent_id, id, state);
        work.id = id.into();
        work.created_at = chrono::DateTime::from_timestamp_millis(1_000).unwrap();
        work.updated_at = work.created_at;
        let record = CanonicalWorkRecord::Work(work);
        Arc::new(QualifiedWorkRecord {
            scope: scope(),
            key: record.key(),
            revision,
            content_digest: "a".repeat(64),
            resident_bytes: serde_json::to_vec(&record).unwrap().len(),
            record,
        })
    }
    #[test]
    fn qualified_work_record_rejects_foreign_scope() -> Result<()> {
        let record = qualified("scope-check", WorkItemState::Open, 1);
        record.validate(&scope())?;
        let mut foreign = scope();
        foreign.identity_incarnation += 1;
        assert!(record
            .validate(&foreign)
            .unwrap_err()
            .to_string()
            .contains("scope/key mismatch"));
        Ok(())
    }

    fn coverage(records: &[Arc<QualifiedWorkRecord>], revision: u64) -> WorkCoverage {
        let mut value = WorkCoverage {
            revision,
            live_complete: true,
            live_work_ids: BTreeSet::new(),
            unresolved_wait_ids: BTreeSet::new(),
            active_frame_ids: BTreeSet::new(),
            turn_wait_keys: BTreeMap::new(),
            task_wait_keys: BTreeMap::new(),
            trigger_wait_keys: BTreeMap::new(),
            mandatory_roots: BTreeSet::new(),
            observations: BTreeMap::new(),
            nonopen: WorkHistoryCoverage {
                limit: WORK_NONOPEN_WINDOW,
                keys: Vec::new(),
                is_exhaustive: true,
            },
            latest_results: BTreeMap::new(),
        };
        let mut history = Vec::new();
        for evidence in records {
            value
                .observations
                .insert(evidence.key.clone(), WorkAvailability::Present);
            match &evidence.record {
                CanonicalWorkRecord::Work(work) => {
                    if matches!(work.state, WorkItemState::Open | WorkItemState::Completing) {
                        value.live_work_ids.insert(work.id.clone());
                    }
                    if work.state != WorkItemState::Open {
                        history.push((
                            std::cmp::Reverse(work.updated_at),
                            std::cmp::Reverse(work.created_at),
                            &work.id,
                            evidence.key.clone(),
                        ));
                    }
                    value.latest_results.insert(work.id.clone(), None);
                }
                CanonicalWorkRecord::Wait(wait) => {
                    if matches!(
                        wait.status,
                        WaitConditionStatus::Active | WaitConditionStatus::Triggered
                    ) {
                        value.unresolved_wait_ids.insert(wait.id.clone());
                    }
                }
                CanonicalWorkRecord::Frame(frame) => {
                    if frame.state == WorkItemContinuationState::Active {
                        value.active_frame_ids.insert(frame.id.clone());
                    }
                }
            }
        }
        history.sort();
        value.nonopen.keys = history.into_iter().map(|(_, _, _, key)| key).collect();
        value
    }
    fn domain(
        records: Vec<Arc<QualifiedWorkRecord>>,
        coverage: WorkCoverage,
    ) -> ResidentWorkDomain {
        ResidentWorkDomain::bootstrap(scope(), coverage, records, 1_000, 4 * 1024 * 1024).unwrap()
    }

    #[test]
    fn live_work_is_complete_beyond_the_nonopen_history_window() {
        let mut records = (0..129)
            .map(|index| qualified(&format!("open-{index:03}"), WorkItemState::Open, 1))
            .collect::<Vec<_>>();
        records.push(qualified("completing", WorkItemState::Completing, 1));
        records.push(qualified("completed", WorkItemState::Completed, 1));
        let captured = domain(records.clone(), coverage(&records, 1))
            .capture(&WorkCaptureRequest::current())
            .unwrap();
        assert_eq!(captured.live_work_ids.len(), 130);
        assert!(captured.live_work_ids.contains("completing"));
        assert_eq!(captured.nonopen.keys.len(), 2);
        assert_eq!(captured.records.len(), 131);
    }

    #[test]
    fn active_state_work_keeps_completing_outside_the_history_window() -> Result<()> {
        let mut records = (0..=WORK_NONOPEN_WINDOW)
            .map(|index| {
                qualified(
                    &format!("completed-{index:03}"),
                    WorkItemState::Completed,
                    1,
                )
            })
            .collect::<Vec<_>>();
        records.push(qualified("zz-completing", WorkItemState::Completing, 1));
        records.push(qualified("open", WorkItemState::Open, 1));
        let mut prepared = coverage(&records, 1);
        prepared.nonopen.keys.truncate(WORK_NONOPEN_WINDOW);
        prepared.nonopen.is_exhaustive = false;
        let captured = domain(records, prepared).capture(&WorkCaptureRequest::current())?;
        assert_eq!(captured.nonopen.keys.len(), WORK_NONOPEN_WINDOW);
        assert!(!captured
            .nonopen
            .keys
            .iter()
            .any(|key| key.id == "zz-completing"));
        let state = AgentState::new(&scope().agent_id);
        let ranks = captured.active_state_work_ranks(&state, &[])?;
        assert_eq!(ranks.len(), 2);
        assert!(ranks
            .iter()
            .any(|rank| rank.work_item.id == "zz-completing"));
        Ok(())
    }

    #[test]
    fn selected_capture_releases_unselected_allocations_with_the_domain() {
        let first = qualified("first", WorkItemState::Open, 1);
        let second = qualified("second", WorkItemState::Open, 1);
        let first_weak = Arc::downgrade(&first);
        let second_weak = Arc::downgrade(&second);
        let records = vec![first, second];
        let mut prepared = coverage(&records, 1);
        prepared
            .mandatory_roots
            .insert(WorkKey::new(WorkFamily::Work, "first"));
        let resident = domain(records, prepared);
        let captured = resident
            .capture(&WorkCaptureRequest {
                include_live: false,
                nonopen_limit: 0,
                mandatory_roots: BTreeSet::new(),
                latest_result_work_ids: BTreeSet::new(),
                required_turn_ids: BTreeSet::new(),
                required_task_ids: BTreeSet::new(),
                required_trigger_message_ids: BTreeSet::new(),
            })
            .unwrap();
        drop(resident);
        assert!(first_weak.upgrade().is_some());
        assert!(second_weak.upgrade().is_none());
        assert_eq!(captured.records.len(), 1);
        drop(captured);
        assert!(first_weak.upgrade().is_none());
    }

    #[test]
    fn exact_absence_survives_selection_and_is_not_uncaptured_absence() {
        let missing = WorkKey::new(WorkFamily::Work, "observed-missing");
        let mut prepared = coverage(&[], 1);
        prepared.mandatory_roots.insert(missing.clone());
        prepared
            .observations
            .insert(missing.clone(), WorkAvailability::Absent);
        prepared.latest_results.insert(missing.id.clone(), None);
        let captured = domain(vec![], prepared)
            .capture(&WorkCaptureRequest::current())
            .unwrap();
        assert!(captured.lookup(&missing).unwrap().is_none());
        assert!(captured.latest_result(&missing.id).unwrap().is_none());
        let error = captured
            .lookup(&WorkKey::new(WorkFamily::Work, "not-prepared"))
            .unwrap_err();
        assert!(matches!(
            error.downcast_ref::<WorkReadError>(),
            Some(WorkReadError::NeedsPreparation(_))
        ));
    }

    #[test]
    fn owning_dependency_cannot_be_replaced_with_an_absent_observation() {
        let original = qualified("blocked", WorkItemState::Open, 1);
        let mut record = original.as_ref().clone();
        let CanonicalWorkRecord::Work(work) = &mut record.record else {
            unreachable!()
        };
        work.blocked_by_wait_id = Some("missing-wait".into());
        record.resident_bytes = serde_json::to_vec(&record.record).unwrap().len();
        let records = vec![Arc::new(record)];
        let mut prepared = coverage(&records, 1);
        prepared.observations.insert(
            WorkKey::new(WorkFamily::Wait, "missing-wait"),
            WorkAvailability::Absent,
        );
        let error =
            ResidentWorkDomain::bootstrap(scope(), prepared, records, 1_000, 4 * 1024 * 1024)
                .unwrap_err();
        assert!(error.to_string().contains("owning dependency"));
    }

    #[test]
    fn committed_delta_keeps_old_capture_and_requires_exact_base_revision() {
        let old = qualified("work", WorkItemState::Open, 1);
        let resident = domain(vec![old.clone()], coverage(&[old], 1));
        let captured = resident.capture(&WorkCaptureRequest::current()).unwrap();
        let new = qualified("work", WorkItemState::Completed, 2);
        let delta = CommittedWorkDelta {
            scope: scope(),
            base_revision: 1,
            revision: 2,
            records: vec![new.clone()],
            removals: BTreeMap::new(),
            coverage: coverage(&[new], 2),
        };
        let next = resident.with_committed(&delta).unwrap();
        assert!(next.coverage().live_work_ids.is_empty());
        assert!(
            matches!(&captured.records[0].record, CanonicalWorkRecord::Work(work) if work.state == WorkItemState::Open)
        );
        assert!(matches!(
            next.with_committed(&delta)
                .unwrap_err()
                .downcast_ref::<WorkReadError>(),
            Some(WorkReadError::RevisionMismatch { .. })
        ));
    }

    #[test]
    fn wait_lifecycle_projection_preserves_active_open_owner_reader_semantics() {
        let open = qualified("work", WorkItemState::Open, 1);
        let at = chrono::DateTime::from_timestamp_millis(1_000).unwrap();
        let mut wait = WaitConditionRecord {
            id: "wait".into(),
            agent_id: scope().agent_id,
            work_item_id: Some("work".into()),
            status: WaitConditionStatus::Active,
            kind: crate::types::WaitConditionKind::Task,
            source: None,
            subject_ref: Some("task".into()),
            waiting_for: "task result".into(),
            wake_sources: vec![crate::types::WakeSource::TaskResult {
                task_id: "task".into(),
            }],
            continuation: None,
            created_at: at,
            updated_at: at,
            expires_at: None,
            resolved_at: None,
            cancelled_at: None,
            turn_id: None,
            trigger_message_id: None,
            triggered_at: None,
        };
        let wait_key = WorkKey::new(WorkFamily::Wait, &wait.id);
        let mut resident: Option<ResidentWorkDomain> = None;
        let mut state = AgentState::new(scope().agent_id);
        state.current_work_item_id = Some("work".into());
        for (index, status) in [
            WaitConditionStatus::Active,
            WaitConditionStatus::Triggered,
            WaitConditionStatus::Resolved,
        ]
        .into_iter()
        .enumerate()
        {
            let revision = index as u64 + 1;
            wait.status = status;
            wait.updated_at = at + chrono::Duration::milliseconds(index as i64);
            if index > 0 {
                wait.trigger_message_id = Some("wake".into());
                wait.triggered_at = Some(at + chrono::Duration::milliseconds(1));
            }
            if index == 2 {
                wait.resolved_at = Some(wait.updated_at);
            }
            let record = CanonicalWorkRecord::Wait(wait.clone());
            let qualified_wait = Arc::new(QualifiedWorkRecord {
                scope: scope(),
                key: wait_key.clone(),
                revision,
                content_digest: "a".repeat(64),
                resident_bytes: serde_json::to_vec(&record).unwrap().len(),
                record,
            });
            let records = vec![open.clone(), qualified_wait.clone()];
            let mut final_coverage = coverage(&records, revision);
            final_coverage.mandatory_roots.insert(wait_key.clone());
            resident = Some(match resident {
                None => domain(records, final_coverage),
                Some(previous) => previous
                    .with_committed(&CommittedWorkDelta {
                        scope: scope(),
                        base_revision: revision - 1,
                        revision,
                        records: vec![qualified_wait],
                        removals: BTreeMap::new(),
                        coverage: final_coverage,
                    })
                    .unwrap(),
            });
            let captured = resident
                .as_ref()
                .unwrap()
                .capture(&WorkCaptureRequest::current())
                .unwrap();
            assert!(captured.lookup(&wait_key).unwrap().is_some());
            assert_eq!(captured.unresolved_wait_ids.contains("wait"), index < 2);
            let projected = captured.work_queue(&state, vec![]).unwrap();
            assert_eq!(projected.items[0].has_active_waits, index == 0);
            let CanonicalWorkRecord::Work(work) = &open.record else {
                unreachable!()
            };
            let legacy_waits = crate::storage::filter_context_active_waits(
                (index == 0).then(|| wait.clone()).into_iter().collect(),
                vec![work.clone()],
            );
            let expected = crate::storage::derive_context_work_queue(
                state.current_work_item_id.as_deref(),
                [(work.id.clone(), work.clone())].into_iter().collect(),
                vec![],
                legacy_waits,
                vec![],
            )
            .unwrap();
            assert_eq!(projected.items, expected.items);
        }

        // A still-Active wait on a no-longer-Open owner is resident but does
        // not reappear in the queue projection's active wait list.
        let completing = qualified("work", WorkItemState::Completing, 4);
        wait.status = WaitConditionStatus::Active;
        wait.resolved_at = None;
        wait.trigger_message_id = None;
        wait.triggered_at = None;
        let record = CanonicalWorkRecord::Wait(wait);
        let qualified_wait = Arc::new(QualifiedWorkRecord {
            scope: scope(),
            key: wait_key,
            revision: 4,
            content_digest: "a".repeat(64),
            resident_bytes: serde_json::to_vec(&record).unwrap().len(),
            record,
        });
        let records = vec![completing, qualified_wait];
        let captured = domain(records.clone(), coverage(&records, 4))
            .capture(&WorkCaptureRequest::current())
            .unwrap();
        assert!(captured.unresolved_wait_ids.contains("wait"));
        assert!(!captured.work_queue(&state, vec![]).unwrap().items[0].has_active_waits);
    }

    #[test]
    fn availability_metadata_roundtrips_and_rejects_duplicate_typed_keys() {
        let record = qualified("work", WorkItemState::Open, 1);
        let prepared = coverage(&[record], 1);
        let encoded = serde_json::to_value(&prepared).unwrap();
        assert_eq!(
            serde_json::from_value::<WorkCoverage>(encoded.clone()).unwrap(),
            prepared
        );
        let mut duplicate = encoded;
        let observations = duplicate["observations"].as_array_mut().unwrap();
        observations.push(observations[0].clone());
        assert!(serde_json::from_value::<WorkCoverage>(duplicate).is_err());
    }

    #[test]
    fn current_work_survives_tiny_legacy_size_hints() {
        let record = qualified("work", WorkItemState::Open, 1);
        let domain = ResidentWorkDomain::bootstrap(
            scope(),
            coverage(&[record.clone()], 1),
            vec![record],
            0,
            1,
        )
        .unwrap();
        assert_eq!(domain.domain.records().len(), 1);
    }

    #[test]
    fn bounded_history_is_separate_from_current_and_selected_metadata() {
        let records = (0..129)
            .map(|index| qualified(&format!("closed-{index:03}"), WorkItemState::Completed, 1))
            .collect::<Vec<_>>();
        let outside = Arc::downgrade(&records[128]);
        let mut prepared = coverage(&records, 1);
        prepared.nonopen.keys.truncate(WORK_NONOPEN_WINDOW);
        prepared.nonopen.is_exhaustive = false;
        let resident = domain(records, prepared);
        assert!(outside.upgrade().is_none());
        let captured = resident
            .capture(&WorkCaptureRequest {
                include_live: false,
                nonopen_limit: 1,
                mandatory_roots: BTreeSet::new(),
                latest_result_work_ids: BTreeSet::new(),
                required_turn_ids: BTreeSet::new(),
                required_task_ids: BTreeSet::new(),
                required_trigger_message_ids: BTreeSet::new(),
            })
            .unwrap();
        assert_eq!(captured.records.len(), 1);
        assert_eq!(captured.observations.len(), 1);
        assert_eq!(captured.latest_results.len(), 1);
        assert!(!captured.nonopen.is_exhaustive);
    }
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
#[path = "resident_work_turn_wait_tests.rs"]
mod turn_wait_tests;

fn task_wait_matches(wait: &WaitConditionRecord, task_id: &str) -> bool {
    wait.wake_sources.iter().any(|source| {
        matches!(source,
        crate::types::WakeSource::TaskResult { task_id: id } if id == task_id)
    })
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
#[path = "resident_work_task_wait_tests.rs"]
mod task_wait_tests;
