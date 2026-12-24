//! Timer, pending wake and ingress facts selected from one owner publication.
mod capture_coverage;

use super::{
    input_evidence_budget::InputEvidenceBudgetLedger, resident_input_evidence::InputEvidenceScope,
};
use crate::types::{ExternalTriggerRecord, TimerRecord};
use anyhow::{ensure, Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

pub(crate) const SCHEDULING_HISTORY_WINDOW: usize = 128;
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SchedulingFamily {
    Timer,
    TimerWake,
    ExternalTrigger,
}
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(crate) struct SchedulingKey {
    pub family: SchedulingFamily,
    pub id: String,
}
impl SchedulingKey {
    pub(crate) fn new(family: SchedulingFamily, id: impl Into<String>) -> Self {
        Self {
            family,
            id: id.into(),
        }
    }
    pub(crate) fn wake(timer_id: &str, message_id: &str) -> Self {
        Self::new(
            SchedulingFamily::TimerWake,
            serde_json::to_string(&(timer_id, message_id)).expect("string tuple serializes"),
        )
    }
    pub(crate) fn wake_pair(&self) -> Result<(String, String)> {
        ensure!(self.family == SchedulingFamily::TimerWake, "not a wake key");
        let pair: (String, String) = serde_json::from_str(&self.id)?;
        ensure!(
            !pair.0.is_empty() && !pair.1.is_empty() && Self::wake(&pair.0, &pair.1) == *self,
            "noncanonical wake key"
        );
        Ok(pair)
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SchedulingWakeStatus {
    Pending,
    Incorporated,
    Cancelled,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SchedulingWakeFact {
    pub agent_id: String,
    pub timer_id: String,
    pub message_id: String,
    pub fire_count: u64,
    pub status: SchedulingWakeStatus,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub incorporated_at: Option<DateTime<Utc>>,
    pub cancelled_at: Option<DateTime<Utc>>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "family", content = "record", rename_all = "snake_case")]
pub(crate) enum CanonicalSchedulingFact {
    Timer(TimerRecord),
    TimerWake(SchedulingWakeFact),
    ExternalTrigger(ExternalTriggerRecord),
}
impl CanonicalSchedulingFact {
    pub(crate) fn key(&self) -> SchedulingKey {
        match self {
            Self::Timer(x) => SchedulingKey::new(SchedulingFamily::Timer, &x.id),
            Self::TimerWake(x) => SchedulingKey::wake(&x.timer_id, &x.message_id),
            Self::ExternalTrigger(x) => {
                SchedulingKey::new(SchedulingFamily::ExternalTrigger, &x.external_trigger_id)
            }
        }
    }
    pub(crate) fn agent_id(&self) -> &str {
        match self {
            Self::Timer(x) => &x.agent_id,
            Self::TimerWake(x) => &x.agent_id,
            Self::ExternalTrigger(x) => &x.target_agent_id,
        }
    }
    fn matches_key(&self, key: &SchedulingKey) -> Result<bool> {
        Ok(match self {
            Self::Timer(x) => key.family == SchedulingFamily::Timer && key.id == x.id,
            Self::ExternalTrigger(x) => {
                key.family == SchedulingFamily::ExternalTrigger && key.id == x.external_trigger_id
            }
            Self::TimerWake(x) => {
                if key.family != SchedulingFamily::TimerWake {
                    return Ok(false);
                }
                // Compare the canonical encoding without allocating a temporary key.
                struct KeyMatch<'a> {
                    remaining: &'a [u8],
                    equal: bool,
                }
                impl std::io::Write for KeyMatch<'_> {
                    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                        self.equal &= self.remaining.starts_with(bytes);
                        self.remaining = self.remaining.get(bytes.len()..).unwrap_or_default();
                        Ok(bytes.len())
                    }
                    fn flush(&mut self) -> std::io::Result<()> {
                        Ok(())
                    }
                }
                let mut comparison = KeyMatch {
                    remaining: key.id.as_bytes(),
                    equal: true,
                };
                serde_json::to_writer(&mut comparison, &(&x.timer_id, &x.message_id))?;
                comparison.equal && comparison.remaining.is_empty()
            }
        })
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SchedulingLocator {
    pub scope: InputEvidenceScope,
    pub key: SchedulingKey,
    pub revision: u64,
    pub content_digest: String,
    pub projection_digest: String,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct QualifiedSchedulingFact {
    pub locator: SchedulingLocator,
    pub fact: CanonicalSchedulingFact,
    pub resident_bytes: usize,
}
impl QualifiedSchedulingFact {
    pub(crate) fn validate(&self, scope: &InputEvidenceScope) -> Result<()> {
        ensure!(
            self.locator.scope == *scope
                && self.fact.agent_id() == scope.agent_id
                && self.fact.matches_key(&self.locator.key)?
                && self.locator.revision > 0,
            "Scheduling scope/key/revision differs"
        );
        ensure!(
            [
                &self.locator.content_digest,
                &self.locator.projection_digest
            ]
            .into_iter()
            .all(|s| s.len() == 64
                && s.bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))),
            "invalid Scheduling digest"
        );
        Ok(())
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SchedulingAvailability {
    Present,
    Absent,
    Pruned,
    HistoricalUnavailable,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SchedulingObservation {
    pub key: SchedulingKey,
    pub availability: SchedulingAvailability,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SchedulingHistory {
    pub keys: Vec<SchedulingKey>,
    pub loaded_keys: Vec<SchedulingKey>,
    pub is_exhaustive: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SchedulingCoverage {
    pub revision: u64,
    pub active_timers_complete: bool,
    pub pending_wakes_complete: bool,
    pub active_triggers_complete: bool,
    pub active_timers: BTreeSet<SchedulingKey>,
    pub pending_wakes: BTreeSet<SchedulingKey>,
    pub active_triggers: BTreeSet<SchedulingKey>,
    pub history: BTreeMap<SchedulingFamily, SchedulingHistory>,
    pub required_keys: BTreeSet<SchedulingKey>,
    pub observations: Vec<SchedulingObservation>,
}
impl SchedulingCoverage {
    pub(crate) fn empty(revision: u64) -> Self {
        Self {
            revision,
            active_timers_complete: true,
            pending_wakes_complete: true,
            active_triggers_complete: true,
            active_timers: BTreeSet::new(),
            pending_wakes: BTreeSet::new(),
            active_triggers: BTreeSet::new(),
            history: BTreeMap::new(),
            required_keys: BTreeSet::new(),
            observations: Vec::new(),
        }
    }
    fn availability(&self, key: &SchedulingKey) -> Option<SchedulingAvailability> {
        self.observations
            .iter()
            .find(|o| &o.key == key)
            .map(|o| o.availability)
    }
    fn roots(
        &self,
        include_live: bool,
        history_limit: usize,
        required_keys: &BTreeSet<SchedulingKey>,
    ) -> Result<BTreeSet<SchedulingKey>> {
        let mut keys = BTreeSet::new();
        self.visit_roots(include_live, history_limit, required_keys, |key| {
            extend_selection_keys(&mut keys, std::iter::once(key))
        })?;
        Ok(keys)
    }
    fn visit_roots(
        &self,
        include_live: bool,
        history_limit: usize,
        required_keys: &BTreeSet<SchedulingKey>,
        mut visit: impl FnMut(&SchedulingKey) -> Result<()>,
    ) -> Result<()> {
        ensure!(
            history_limit <= SCHEDULING_HISTORY_WINDOW,
            "Scheduling history request exceeds policy"
        );
        for key in required_keys {
            visit(key)?;
        }
        if include_live {
            ensure!(
                self.active_timers_complete
                    && self.pending_wakes_complete
                    && self.active_triggers_complete,
                SchedulingReadError::IncompleteLive
            );
            for key in self
                .active_timers
                .iter()
                .chain(&self.pending_wakes)
                .chain(&self.active_triggers)
            {
                visit(key)?;
            }
        }
        for family in [
            SchedulingFamily::Timer,
            SchedulingFamily::TimerWake,
            SchedulingFamily::ExternalTrigger,
        ] {
            let history = self
                .history
                .get(&family)
                .context(SchedulingReadError::NeedsHistory)?;
            ensure!(
                (history.keys.len() >= history_limit && history.loaded_keys.len() >= history_limit)
                    || history.is_exhaustive,
                SchedulingReadError::NeedsHistory
            );
            ensure!(
                history.loaded_keys.len() >= history.keys.len().min(history_limit),
                SchedulingReadError::NeedsHistory
            );
            for key in history
                .keys
                .iter()
                .take(history_limit)
                .chain(history.loaded_keys.iter().take(history_limit))
            {
                visit(key)?;
            }
        }
        Ok(())
    }
}

fn extend_selection_keys<'a>(
    selected: &mut BTreeSet<SchedulingKey>,
    keys: impl IntoIterator<Item = &'a SchedulingKey>,
) -> Result<()> {
    for key in keys {
        if selected.contains(key) {
            continue;
        }
        selected.insert(key.clone());
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SchedulingCaptureRequest {
    pub include_live: bool,
    pub history_limit: usize,
    pub required_keys: BTreeSet<SchedulingKey>,
}
impl SchedulingCaptureRequest {
    pub fn current() -> Self {
        Self {
            include_live: true,
            history_limit: SCHEDULING_HISTORY_WINDOW,
            required_keys: BTreeSet::new(),
        }
    }
}
#[derive(Debug, thiserror::Error)]
pub(crate) enum SchedulingReadError {
    #[error("Scheduling live coverage requires preparation")]
    IncompleteLive,
    #[error("Scheduling history window requires preparation")]
    NeedsHistory,
    #[error("Scheduling key requires preparation: {0:?}")]
    NeedsPreparation(SchedulingKey),
    #[error("Scheduling key was pruned: {0:?}")]
    Pruned(SchedulingKey),
    #[error("Scheduling historical table was unavailable: {0:?}")]
    HistoricalUnavailable(SchedulingKey),
    #[error("Scheduling revision changed")]
    RevisionMismatch,
    #[error("Scheduling ResourceExhausted: {0}")]
    ResourceExhausted(&'static str),
}
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CommittedSchedulingDelta {
    pub scope: InputEvidenceScope,
    pub base_revision: u64,
    pub revision: u64,
    pub coverage: SchedulingCoverage,
    pub records: Arc<BTreeMap<SchedulingKey, Arc<QualifiedSchedulingFact>>>,
}
#[derive(Debug)]
pub(crate) struct ResidentSchedulingDomain {
    domain: super::versioned_domain::VersionedDomain<
        SchedulingKey,
        QualifiedSchedulingFact,
        SchedulingCoverage,
    >,
    record_limit: usize,
    byte_limit: usize,
    budget: Option<InputEvidenceBudgetLedger>,
}
#[derive(Debug)]
pub(crate) struct CapturedScheduling {
    pub scope: InputEvidenceScope,
    pub revision: u64,
    pub coverage: SchedulingCoverage,
    pub records: Vec<Arc<QualifiedSchedulingFact>>,
}

impl ResidentSchedulingDomain {
    pub(in crate::runtime) fn same_capture_source(&self, other: &Self) -> bool {
        let ledger_matches = match (&self.budget, &other.budget) {
            (Some(a), Some(b)) => a.same_ledger(b),
            (None, None) => true,
            _ => false,
        };
        ledger_matches
            && self.record_limit == other.record_limit
            && self.byte_limit == other.byte_limit
            && self.domain.same_core(&other.domain)
    }

    fn validate_bootstrap_header(
        scope: &InputEvidenceScope,
        coverage: &SchedulingCoverage,
        _record_limit: usize,
        _byte_limit: usize,
    ) -> Result<()> {
        ensure!(
            !scope.agent_id.is_empty() && scope.identity_incarnation > 0 && coverage.revision > 0,
            "invalid Scheduling bootstrap"
        );
        Ok(())
    }

    pub(crate) fn bootstrap(
        scope: InputEvidenceScope,
        coverage: SchedulingCoverage,
        records: Vec<Arc<QualifiedSchedulingFact>>,
        record_limit: usize,
        byte_limit: usize,
    ) -> Result<Self> {
        Self::validate_bootstrap_header(&scope, &coverage, record_limit, byte_limit)?;
        let mut map = BTreeMap::new();
        for record in records {
            record.validate(&scope)?;
            ensure!(
                record.locator.revision <= coverage.revision,
                "Scheduling fact revision exceeds its domain"
            );
            ensure!(
                map.insert(record.locator.key.clone(), record).is_none(),
                "duplicate Scheduling body"
            );
        }
        Self::bootstrap_from_map(scope, coverage, map, record_limit, byte_limit)
    }

    /// The original loader already owns these keys and map nodes. Transfer
    /// them intact instead of collecting a Vec and cloning every key again.
    pub(crate) fn bootstrap_from_map(
        scope: InputEvidenceScope,
        coverage: SchedulingCoverage,
        map: BTreeMap<SchedulingKey, Arc<QualifiedSchedulingFact>>,
        record_limit: usize,
        byte_limit: usize,
    ) -> Result<Self> {
        Self::validate_bootstrap_header(&scope, &coverage, record_limit, byte_limit)?;
        for (key, record) in &map {
            record.validate(&scope)?;
            ensure!(
                key == &record.locator.key,
                "Scheduling map key differs from fact"
            );
            ensure!(
                record.locator.revision <= coverage.revision,
                "Scheduling fact revision exceeds its domain"
            );
        }
        let domain = Self {
            domain: super::versioned_domain::VersionedDomain::new(
                "Scheduling",
                scope,
                coverage,
                map,
            )?,
            record_limit,
            byte_limit,
            budget: None,
        };
        domain.validate()?;
        Ok(domain)
    }
    pub(crate) fn scope(&self) -> &InputEvidenceScope {
        self.domain.scope()
    }
    pub(crate) fn coverage(&self) -> &SchedulingCoverage {
        self.domain.coverage()
    }
    pub(super) fn active_default_trigger(&self) -> Result<Option<&ExternalTriggerRecord>> {
        self.coverage()
            .active_default_trigger(|key| self.lookup(key).map(|record| record.map(AsRef::as_ref)))
    }
    #[cfg(test)]
    pub(crate) fn records_for_test(
        &self,
    ) -> impl ExactSizeIterator<Item = &Arc<QualifiedSchedulingFact>> {
        self.domain.records().values()
    }
    pub(crate) fn into_selected_install(
        self,
    ) -> Result<(
        SchedulingCoverage,
        Arc<BTreeMap<SchedulingKey, Arc<QualifiedSchedulingFact>>>,
    )> {
        let (_, coverage, records) = self.domain.into_parts();
        Ok((coverage, Arc::new(records)))
    }
    pub(crate) fn with_budget(mut self, budget: InputEvidenceBudgetLedger) -> Result<Self> {
        self.budget = Some(budget);
        Ok(self)
    }
    fn optional_pruned(&self, key: &SchedulingKey) -> bool {
        self.coverage().availability(key) == Some(SchedulingAvailability::Pruned)
            && !self.coverage().required_keys.contains(key)
            && !self.coverage().active_timers.contains(key)
            && !self.coverage().pending_wakes.contains(key)
            && !self.coverage().active_triggers.contains(key)
    }
    fn required_closure(
        &self,
        mut keys: BTreeSet<SchedulingKey>,
    ) -> Result<BTreeSet<SchedulingKey>> {
        let optional_pruned = |key: &SchedulingKey| self.optional_pruned(key);
        // Only Timer parents can be added. Walk the immutable fact map rather
        // than cloning every selected key to permit insertion into the set.
        for key in self.domain.records().keys() {
            if !keys.contains(key) || optional_pruned(key) {
                continue;
            }
            if let Some(record) = self.lookup(key)? {
                if let CanonicalSchedulingFact::TimerWake(w) = &record.fact {
                    if !keys
                        .iter()
                        .any(|key| key.family == SchedulingFamily::Timer && key.id == w.timer_id)
                    {
                        keys.insert(SchedulingKey::new(SchedulingFamily::Timer, &w.timer_id));
                    }
                }
            }
        }
        for key in &keys {
            if optional_pruned(key) {
                continue;
            }
            self.lookup(key)?;
        }
        for record in self
            .domain
            .records()
            .values()
            .filter(|r| keys.contains(&r.locator.key))
        {
            if let CanonicalSchedulingFact::TimerWake(w) = &record.fact {
                let parent = self
                    .lookup(&SchedulingKey::new(SchedulingFamily::Timer, &w.timer_id))?
                    .context("Scheduling Wake has no qualified Timer body")?;
                ensure!(
                    matches!(&parent.fact,CanonicalSchedulingFact::Timer(t) if t.id==w.timer_id),
                    "Scheduling Wake parent family differs"
                );
            }
        }
        Ok(keys)
    }
    fn lookup(&self, key: &SchedulingKey) -> Result<Option<&Arc<QualifiedSchedulingFact>>> {
        match self.coverage().availability(key) {
            Some(SchedulingAvailability::Absent) => Ok(None),
            Some(SchedulingAvailability::Pruned) => {
                Err(SchedulingReadError::Pruned(key.clone()).into())
            }
            Some(SchedulingAvailability::HistoricalUnavailable) => {
                Err(SchedulingReadError::HistoricalUnavailable(key.clone()).into())
            }
            Some(SchedulingAvailability::Present) if self.domain.records().contains_key(key) => {
                Ok(self.domain.records().get(key))
            }
            _ => Err(SchedulingReadError::NeedsPreparation(key.clone()).into()),
        }
    }
    fn validate(&self) -> Result<()> {
        let coverage = self.coverage();
        let records = self.domain.records();
        let ordered = coverage
            .observations
            .windows(2)
            .all(|pair| pair[0].key <= pair[1].key);
        let mut previous = None;
        let mut unique = BTreeSet::new();
        for o in &coverage.observations {
            let distinct = if ordered {
                let distinct = previous != Some(&o.key);
                previous = Some(&o.key);
                distinct
            } else {
                unique.insert(&o.key)
            };
            ensure!(distinct, "duplicate Scheduling observation");
            ensure!(
                records.contains_key(&o.key) == (o.availability == SchedulingAvailability::Present),
                "Scheduling availability/body mismatch"
            );
        }
        ensure!(
            records
                .keys()
                .all(|k| coverage.availability(k) == Some(SchedulingAvailability::Present)),
            "Scheduling body lacks selected observation"
        );
        let mut wake_timers = BTreeSet::new();
        for key in coverage
            .active_timers
            .iter()
            .chain(&coverage.pending_wakes)
            .chain(&coverage.active_triggers)
        {
            let record = self
                .lookup(key)?
                .context("complete live Scheduling body missing")?;
            let valid = match &record.fact {
                CanonicalSchedulingFact::Timer(x) => {
                    coverage.active_timers.contains(key) && x.status.is_live()
                }
                CanonicalSchedulingFact::TimerWake(x) => {
                    coverage.pending_wakes.contains(key)
                        && x.status == SchedulingWakeStatus::Pending
                        && wake_timers.insert(&x.timer_id)
                }
                CanonicalSchedulingFact::ExternalTrigger(x) => {
                    coverage.active_triggers.contains(key)
                        && x.status == crate::types::ExternalTriggerStatus::Active
                }
            };
            ensure!(valid, "complete live Scheduling index/body mismatch");
        }
        ensure!(
            coverage.active_triggers.len() <= 1,
            "duplicate active Trigger default"
        );
        coverage.visit_roots(true, 0, &coverage.required_keys, |key| {
            if let Some(record) = self.lookup(key)? {
                if let CanonicalSchedulingFact::TimerWake(wake) = &record.fact {
                    let parent = self
                        .lookup(&SchedulingKey::new(SchedulingFamily::Timer, &wake.timer_id))?
                        .context("Scheduling Wake has no qualified Timer body")?;
                    ensure!(
                        matches!(&parent.fact, CanonicalSchedulingFact::Timer(timer) if timer.id == wake.timer_id),
                        "Scheduling Wake parent family differs"
                    );
                }
            }
            Ok(())
        })?;
        for (family, history) in &coverage.history {
            for key in history.keys.iter().chain(&history.loaded_keys) {
                ensure!(*family == key.family, "Scheduling history family differs");
                if coverage.availability(key) != Some(SchedulingAvailability::Pruned) {
                    self.lookup(key)?;
                }
            }
        }
        Ok(())
    }
    pub(crate) fn with_committed(&self, delta: &CommittedSchedulingDelta) -> Result<Self> {
        self.domain.validate_delta_header(
            "Scheduling",
            &delta.scope,
            self.coverage().revision,
            delta.base_revision,
            delta.revision,
            delta.coverage.revision,
            |_, _| SchedulingReadError::RevisionMismatch.into(),
        )?;
        let records = delta
            .records
            .values()
            .map(|r| {
                self.domain
                    .records()
                    .get(&r.locator.key)
                    .filter(|old| {
                        old.locator.scope == r.locator.scope
                            && old.locator.content_digest == r.locator.content_digest
                            && old.locator.projection_digest == r.locator.projection_digest
                            && old.fact == r.fact
                    })
                    .cloned()
                    .unwrap_or_else(|| r.clone())
            })
            .collect();
        let mut next = Self::bootstrap(
            self.scope().clone(),
            delta.coverage.clone(),
            records,
            self.record_limit,
            self.byte_limit,
        )?;
        next.budget = self.budget.clone();
        Ok(next)
    }
    pub(crate) fn validate_capture_request(
        &self,
        request: &SchedulingCaptureRequest,
    ) -> Result<()> {
        for key in &request.required_keys {
            self.lookup(key)?;
        }
        self.coverage().visit_roots(request.include_live, request.history_limit, &request.required_keys, |key| {
            if self.optional_pruned(key) { return Ok(()); }
            if let Some(record) = self.lookup(key)? {
                if let CanonicalSchedulingFact::TimerWake(wake) = &record.fact {
                    let parent = self.lookup(&SchedulingKey::new(SchedulingFamily::Timer, &wake.timer_id))?
                        .context("Scheduling Wake has no qualified Timer body")?;
                    ensure!(matches!(&parent.fact, CanonicalSchedulingFact::Timer(timer) if timer.id == wake.timer_id), "Scheduling Wake parent family differs");
                }
            }
            Ok(())
        })
    }
    /// Derives the `Message` input roots owned by `Pending` `TimerWake`s within
    /// `request`'s selected closure, matching `scheduling_snapshot::loader`.
    pub(crate) fn pending_wake_input_roots(
        &self,
        request: &SchedulingCaptureRequest,
    ) -> Result<BTreeSet<super::resident_input_evidence::InputEvidenceKey>> {
        use super::resident_input_evidence::{InputEvidenceFamily, InputEvidenceKey};
        self.validate_capture_request(request)?;
        let selected = self.required_closure(self.coverage().roots(
            request.include_live,
            request.history_limit,
            &request.required_keys,
        )?)?;
        let mut inputs = BTreeSet::new();
        for key in &selected {
            if let Some(record) = self.domain.records().get(key) {
                if let CanonicalSchedulingFact::TimerWake(wake) = &record.fact {
                    if wake.status == SchedulingWakeStatus::Pending {
                        inputs.insert(InputEvidenceKey::new(
                            InputEvidenceFamily::Message,
                            &wake.message_id,
                        ));
                    }
                }
            }
        }
        Ok(inputs)
    }
    pub(crate) fn capture(&self, request: &SchedulingCaptureRequest) -> Result<CapturedScheduling> {
        for key in &request.required_keys {
            self.lookup(key)?;
        }
        let selected = self.required_closure(self.coverage().roots(
            request.include_live,
            request.history_limit,
            &request.required_keys,
        )?)?;
        let mut records = Vec::with_capacity(selected.len());
        records.extend(
            selected
                .iter()
                .filter_map(|k| self.domain.records().get(k).cloned()),
        );
        let coverage =
            capture_coverage::clone_selected_coverage(self.coverage(), request, &selected)?;
        Ok(CapturedScheduling {
            scope: self.scope().clone(),
            revision: coverage.revision,
            coverage,
            records,
        })
    }
}
impl CapturedScheduling {
    pub(crate) fn lookup(
        &self,
        key: &SchedulingKey,
    ) -> Result<Option<&Arc<QualifiedSchedulingFact>>> {
        match self.coverage.availability(key) {
            Some(SchedulingAvailability::Absent) => Ok(None),
            Some(SchedulingAvailability::Pruned) => {
                Err(SchedulingReadError::Pruned(key.clone()).into())
            }
            Some(SchedulingAvailability::HistoricalUnavailable) => {
                Err(SchedulingReadError::HistoricalUnavailable(key.clone()).into())
            }
            Some(SchedulingAvailability::Present) => self
                .records
                .iter()
                .find(|r| &r.locator.key == key)
                .map(Some)
                .ok_or_else(|| SchedulingReadError::NeedsPreparation(key.clone()).into()),
            None => Err(SchedulingReadError::NeedsPreparation(key.clone()).into()),
        }
    }
    pub(crate) fn active_timer_count(&self) -> Result<usize> {
        ensure!(
            self.coverage.active_timers_complete,
            SchedulingReadError::IncompleteLive
        );
        // Live coverage also retains paused timers for waits and management.
        // Only running timers count as future wake sources for dispatch.
        Ok(self
            .records
            .iter()
            .filter(|record| {
                self.coverage.active_timers.contains(&record.locator.key)
                    && matches!(&record.fact, CanonicalSchedulingFact::Timer(timer)
                        if timer.status == crate::types::TimerStatus::Active)
            })
            .count())
    }
    pub(crate) fn pending_wake(&self, timer_id: &str) -> Result<Option<&SchedulingWakeFact>> {
        ensure!(
            self.coverage.pending_wakes_complete,
            SchedulingReadError::IncompleteLive
        );
        let mut found = None;
        for key in &self.coverage.pending_wakes {
            let record = self.lookup(key)?.context("pending Wake body missing")?;
            let CanonicalSchedulingFact::TimerWake(w) = &record.fact else {
                anyhow::bail!("pending Wake family differs")
            };
            if w.timer_id == timer_id {
                ensure!(found.is_none(), "multiple pending Wakes for Timer");
                found = Some(w);
            }
        }
        Ok(found)
    }
    pub(crate) fn active_default_trigger(&self) -> Result<Option<&ExternalTriggerRecord>> {
        self.coverage
            .active_default_trigger(|key| self.lookup(key).map(|record| record.map(AsRef::as_ref)))
    }
}

impl SchedulingCoverage {
    fn active_default_trigger<'a>(
        &self,
        lookup: impl FnOnce(&SchedulingKey) -> Result<Option<&'a QualifiedSchedulingFact>>,
    ) -> Result<Option<&'a ExternalTriggerRecord>> {
        ensure!(
            self.active_triggers_complete,
            SchedulingReadError::IncompleteLive
        );
        ensure!(
            self.active_triggers.len() <= 1,
            "multiple active default Triggers"
        );
        let Some(key) = self.active_triggers.iter().next() else {
            return Ok(None);
        };
        let record = lookup(key)?.context("active Trigger body missing")?;
        let CanonicalSchedulingFact::ExternalTrigger(trigger) = &record.fact else {
            anyhow::bail!("active Trigger family differs");
        };
        Ok(Some(trigger))
    }
}
