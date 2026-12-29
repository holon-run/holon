//! Accepted query acquisition and owned Scheduling wire material.
use super::resident_scheduling::{
    CanonicalSchedulingFact, CapturedScheduling, SchedulingCaptureRequest, SchedulingFamily,
    SchedulingKey, SchedulingReadError,
};
use super::*;
use crate::runtime_error::RuntimeError;
use crate::types::ExternalTriggerStateSnapshot;

pub(crate) struct SchedulingReadMaterial {
    source: Arc<SchedulingReadSource>,
}
impl PartialEq for ExternalTriggerRecordLoan {
    fn eq(&self, other: &Self) -> bool {
        **self == **other
    }
}
impl PartialEq for TimerRecordLoan {
    fn eq(&self, other: &Self) -> bool {
        **self == **other
    }
}
pub(crate) struct SchedulingReadSource {
    _selected: Option<CapturedScheduling>,
}
impl std::ops::Deref for SchedulingReadMaterial {
    type Target = SchedulingReadSource;

    fn deref(&self) -> &Self::Target {
        &self.source
    }
}

/// Read-only Timer body backed by its complete original capture and material.
#[derive(Clone)]
pub struct TimerRecordLoan {
    source: Arc<SchedulingReadSource>,
    index: usize,
}
impl std::ops::Deref for TimerRecordLoan {
    type Target = TimerRecord;

    fn deref(&self) -> &Self::Target {
        timer_at(
            self.source._selected.as_ref().expect("Timer loan capture"),
            self.index,
        )
    }
}
impl std::fmt::Debug for TimerRecordLoan {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(&**self, formatter)
    }
}
impl serde::Serialize for TimerRecordLoan {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serde::Serialize::serialize(&**self, serializer)
    }
}
impl PartialEq<TimerRecord> for TimerRecordLoan {
    fn eq(&self, other: &TimerRecord) -> bool {
        &**self == other
    }
}

/// Read-only Trigger body; cloning a loan retains the complete original source.
#[derive(Clone)]
pub struct ExternalTriggerRecordLoan {
    source: Arc<SchedulingReadSource>,
    index: usize,
}
impl std::ops::Deref for ExternalTriggerRecordLoan {
    type Target = ExternalTriggerRecord;

    fn deref(&self) -> &Self::Target {
        let selected = self
            .source
            ._selected
            .as_ref()
            .expect("Trigger loan capture");
        let CanonicalSchedulingFact::ExternalTrigger(record) = &selected.records[self.index].fact
        else {
            unreachable!("Trigger loan family");
        };
        record
    }
}
impl std::fmt::Debug for ExternalTriggerRecordLoan {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(&**self, formatter)
    }
}
impl serde::Serialize for ExternalTriggerRecordLoan {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serde::Serialize::serialize(&**self, serializer)
    }
}
impl PartialEq<ExternalTriggerRecord> for ExternalTriggerRecordLoan {
    fn eq(&self, other: &ExternalTriggerRecord) -> bool {
        &**self == other
    }
}
impl std::borrow::Borrow<ExternalTriggerRecord> for ExternalTriggerRecordLoan {
    fn borrow(&self) -> &ExternalTriggerRecord {
        self
    }
}
impl ExternalTriggerRecordLoan {
    pub fn state_snapshot(&self) -> Result<ExternalTriggerStateSnapshot> {
        external_trigger_state_snapshot(self)
    }
}
pub(super) fn external_trigger_state_snapshot(
    record: &ExternalTriggerRecord,
) -> Result<ExternalTriggerStateSnapshot> {
    Ok(ExternalTriggerStateSnapshot {
        external_trigger_id: record.external_trigger_id.clone(),
        target_agent_id: record.target_agent_id.clone(),
        scope: record.scope.clone(),
        delivery_mode: record.delivery_mode.clone(),
        status: record.status.clone(),
        delivery_count: record.delivery_count,
        created_at: record.created_at,
        revoked_at: record.revoked_at,
        last_delivered_at: record.last_delivered_at,
    })
}
/// A read-only Timer whose original read material lives through consumption.
/// Serialization preserves the plain record, without material or scope fields.
pub struct OwnedTimerRead {
    record: TimerRecord,
    _material: TimerRecordRead,
}
impl std::ops::Deref for OwnedTimerRead {
    type Target = TimerRecord;

    fn deref(&self) -> &Self::Target {
        &self.record
    }
}
impl std::fmt::Debug for OwnedTimerRead {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(&self.record, formatter)
    }
}
impl serde::Serialize for OwnedTimerRead {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serde::Serialize::serialize(&self.record, serializer)
    }
}
/// A read-only Timer list whose original material lives through consumption.
/// Serialization preserves the plain JSON array; no qualified scope is exposed.
pub struct OwnedTimersRead {
    records: Vec<TimerRecordLoan>,
    _material: SchedulingReadMaterial,
}
impl std::ops::Deref for OwnedTimersRead {
    type Target = [TimerRecordLoan];

    fn deref(&self) -> &Self::Target {
        &self.records
    }
}
impl std::fmt::Debug for OwnedTimersRead {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(&self.records, formatter)
    }
}
impl serde::Serialize for OwnedTimersRead {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serde::Serialize::serialize(&self.records, serializer)
    }
}
/// A read-only Trigger list whose original material lives through consumption.
/// Serialization preserves the plain JSON array; no qualified scope is exposed.
pub struct OwnedExternalTriggersRead {
    records: Vec<ExternalTriggerRecordLoan>,
    _material: SchedulingReadMaterial,
}
impl std::ops::Deref for OwnedExternalTriggersRead {
    type Target = [ExternalTriggerRecordLoan];

    fn deref(&self) -> &Self::Target {
        &self.records
    }
}
impl std::fmt::Debug for OwnedExternalTriggersRead {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(&self.records, formatter)
    }
}
impl serde::Serialize for OwnedExternalTriggersRead {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serde::Serialize::serialize(&self.records, serializer)
    }
}
pub(crate) struct SchedulingRecordsRead {
    pub token: super::mutation_owner::PublicationToken,
    pub state: Arc<AgentState>,
    pub timers: Vec<TimerRecordLoan>,
    pub external_triggers: Vec<ExternalTriggerRecordLoan>,
    material: SchedulingReadMaterial,
}
impl SchedulingRecordsRead {
    pub(crate) fn into_timers(self) -> OwnedTimersRead {
        OwnedTimersRead {
            records: self.timers,
            _material: self.material,
        }
    }

    pub(crate) fn into_external_triggers(self) -> OwnedExternalTriggersRead {
        OwnedExternalTriggersRead {
            records: self.external_triggers,
            _material: self.material,
        }
    }

    pub(crate) fn into_parts(
        self,
    ) -> (
        Vec<TimerRecordLoan>,
        Vec<ExternalTriggerRecordLoan>,
        SchedulingReadMaterial,
    ) {
        (self.timers, self.external_triggers, self.material)
    }
}
pub(crate) struct TimerRecordRead {
    selected: CapturedScheduling,
    key: SchedulingKey,
}
impl TimerRecordRead {
    pub(crate) fn record(&self) -> Result<Option<&TimerRecord>> {
        self.selected.timer(&self.key.id)
    }

    pub(crate) fn into_owned_record(self) -> Result<Option<OwnedTimerRead>> {
        let record = self.record()?.cloned();
        Ok(record.map(|record| OwnedTimerRead {
            record,
            _material: self,
        }))
    }
}

pub(crate) fn project_selected_scheduling_records(
    selected: CapturedScheduling,
    timer_limit: usize,
) -> Result<(
    Vec<TimerRecordLoan>,
    Vec<ExternalTriggerRecordLoan>,
    SchedulingReadMaterial,
)> {
    project_scheduling_records(selected, timer_limit, false, false)
}

pub(crate) fn project_cold_scheduling_records(
    selected: CapturedScheduling,
    timer_limit: usize,
) -> Result<(
    Vec<TimerRecordLoan>,
    Vec<ExternalTriggerRecordLoan>,
    SchedulingReadMaterial,
)> {
    project_scheduling_records(selected, timer_limit, true, false)
}

pub(crate) fn project_state_scheduling_records(
    selected: CapturedScheduling,
    timer_limit: usize,
    cold: bool,
) -> Result<(
    Vec<TimerRecordLoan>,
    Vec<ExternalTriggerRecordLoan>,
    SchedulingReadMaterial,
)> {
    project_scheduling_records(selected, timer_limit, cold, true)
}

// Match repository UTC millisecond text, including signed expanded years and
// leap seconds. A DateTime comparison would retain discarded submilliseconds.
struct ColdTimestamp {
    bytes: [u8; 27],
    len: usize,
}

impl ColdTimestamp {
    fn new(value: DateTime<Utc>) -> Self {
        let mut key = Self {
            bytes: [0; 27],
            len: 0,
        };
        // Naive UTC avoids DateTime's owned offset name; write_to avoids the
        // DelayedFormat Display implementation's intermediate String.
        value
            .naive_utc()
            .format("%Y-%m-%dT%H:%M:%S%.3fZ")
            .write_to(&mut key)
            .expect("Chrono UTC millisecond text fits 27 stack bytes");
        key
    }

    fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

impl std::fmt::Write for ColdTimestamp {
    fn write_str(&mut self, value: &str) -> std::fmt::Result {
        let end = self.len.checked_add(value.len()).ok_or(std::fmt::Error)?;
        self.bytes
            .get_mut(self.len..end)
            .ok_or(std::fmt::Error)?
            .copy_from_slice(value.as_bytes());
        self.len = end;
        Ok(())
    }
}

fn compare_cold_timestamps(a: DateTime<Utc>, b: DateTime<Utc>) -> std::cmp::Ordering {
    ColdTimestamp::new(a)
        .as_bytes()
        .cmp(ColdTimestamp::new(b).as_bytes())
}

fn output_history_contains(
    selected: &CapturedScheduling,
    family: SchedulingFamily,
    key: &SchedulingKey,
    cold: bool,
) -> bool {
    selected
        .coverage
        .history
        .get(&family)
        .is_some_and(|history| {
            let keys = if cold {
                &history.keys
            } else {
                &history.loaded_keys
            };
            keys.contains(key)
        })
}

fn timer_at(selected: &CapturedScheduling, index: usize) -> &TimerRecord {
    let CanonicalSchedulingFact::Timer(timer) = &selected.records[index].fact else {
        unreachable!("Timer selection family");
    };
    timer
}

// Select before owning any output body. The bounded scratch is stack-only;
// selected continues to own every qualified source until the final wire holder.
fn select_timer_output(
    selected: &CapturedScheduling,
    limit: usize,
    cold: bool,
    active_only: bool,
) -> [Option<usize>; super::resident_scheduling::SCHEDULING_HISTORY_WINDOW] {
    let mut timers = [None; super::resident_scheduling::SCHEDULING_HISTORY_WINDOW];
    let mut len = 0usize;
    if limit == 0 {
        return timers;
    }
    for (index, record) in selected.records.iter().enumerate() {
        let CanonicalSchedulingFact::Timer(timer) = &record.fact else {
            continue;
        };
        if active_only && !timer.status.is_live() {
            continue;
        }
        if !selected
            .coverage
            .active_timers
            .contains(&record.locator.key)
            && !output_history_contains(
                selected,
                SchedulingFamily::Timer,
                &record.locator.key,
                cold,
            )
        {
            continue;
        }
        let position = timers[..len].partition_point(|candidate: &Option<usize>| {
            let candidate = timer_at(selected, candidate.expect("selected Timer slot"));
            let order = if cold {
                compare_cold_timestamps(
                    crate::runtime_db::repositories::timer_updated_at(candidate),
                    crate::runtime_db::repositories::timer_updated_at(timer),
                )
                .then_with(|| compare_cold_timestamps(candidate.created_at, timer.created_at))
            } else {
                candidate.created_at.cmp(&timer.created_at)
            };
            order
                .reverse()
                .then_with(|| candidate.id.cmp(&timer.id))
                .is_lt()
        });
        if position < limit {
            let next_len = (len + 1).min(limit);
            timers.copy_within(position..next_len - 1, position + 1);
            timers[position] = Some(index);
            len = next_len;
        }
    }
    timers
}

fn project_scheduling_records(
    selected: CapturedScheduling,
    timer_limit: usize,
    cold: bool,
    active_only: bool,
) -> Result<(
    Vec<TimerRecordLoan>,
    Vec<ExternalTriggerRecordLoan>,
    SchedulingReadMaterial,
)> {
    anyhow::ensure!(
        timer_limit <= super::resident_scheduling::SCHEDULING_HISTORY_WINDOW,
        SchedulingReadError::NeedsHistory
    );
    let selected_timers = select_timer_output(&selected, timer_limit, cold, active_only);
    let selected_trigger =
        |selected: &CapturedScheduling,
         record: &super::resident_scheduling::QualifiedSchedulingFact| {
            selected
                .coverage
                .active_triggers
                .contains(&record.locator.key)
                || output_history_contains(
                    selected,
                    SchedulingFamily::ExternalTrigger,
                    &record.locator.key,
                    cold,
                )
        };
    let timer_capacity = selected_timers.iter().flatten().count();
    let trigger_capacity = selected
        .records
        .iter()
        .filter(|record| {
            matches!(&record.fact, CanonicalSchedulingFact::ExternalTrigger(_))
                && selected_trigger(&selected, record)
        })
        .count();
    let source = Arc::new(SchedulingReadSource {
        _selected: Some(selected),
    });
    let mut timers = Vec::new();
    let mut external_triggers = Vec::new();
    // Only final output handles enter these owning vectors.
    timers
        .try_reserve_exact(timer_capacity)
        .map_err(|_| SchedulingReadError::ResourceExhausted("Timer output allocation"))?;
    external_triggers
        .try_reserve_exact(trigger_capacity)
        .map_err(|_| SchedulingReadError::ResourceExhausted("Trigger output allocation"))?;
    for index in selected_timers.into_iter().flatten() {
        timers.push(TimerRecordLoan {
            source: source.clone(),
            index,
        });
    }
    let selected = source
        ._selected
        .as_ref()
        .expect("Scheduling output capture");
    for (index, record) in selected.records.iter().enumerate() {
        match &record.fact {
            CanonicalSchedulingFact::ExternalTrigger(_) if selected_trigger(selected, record) => {
                external_triggers.push(ExternalTriggerRecordLoan {
                    source: source.clone(),
                    index,
                })
            }
            _ => {}
        }
    }
    if cold {
        // Match the original repository's selected set, then its reverse step.
        // Capture selects unique family keys; the final ID makes ties total.
        timers.reverse();
        external_triggers.sort_unstable_by(|a, b| {
            compare_cold_timestamps(b.created_at, a.created_at)
                .then_with(|| a.external_trigger_id.cmp(&b.external_trigger_id))
        });
    } else {
        external_triggers.sort_unstable_by(|a, b| {
            b.created_at
                .cmp(&a.created_at)
                .then_with(|| a.external_trigger_id.cmp(&b.external_trigger_id))
        });
    }
    Ok((timers, external_triggers, SchedulingReadMaterial { source }))
}
impl SchedulingReadMaterial {
    pub(crate) fn active_timer_count(&self) -> Result<usize> {
        let Some(selected) = self._selected.as_ref() else {
            return Ok(0);
        };
        anyhow::ensure!(
            selected.coverage.active_timers_complete,
            SchedulingReadError::IncompleteLive
        );
        Ok(selected.records.iter().filter(|record|
            selected.coverage.active_timers.contains(&record.locator.key)
            && matches!(&record.fact, CanonicalSchedulingFact::Timer(timer) if timer.status==TimerStatus::Active)
        ).count())
    }

    pub(crate) fn proven_empty_cold() -> Self {
        Self {
            source: Arc::new(SchedulingReadSource { _selected: None }),
        }
    }
}
impl RuntimeHandle {
    pub(super) fn scheduling_observation_material(
        &self,
        selected: CapturedScheduling,
    ) -> SchedulingReadMaterial {
        SchedulingReadMaterial {
            source: Arc::new(SchedulingReadSource {
                _selected: Some(selected),
            }),
        }
    }

    pub(in crate::runtime) fn scheduling_records_from_capture(
        &self,
        read: super::scheduling_reads::SchedulingReadSnapshot,
        timer_limit: usize,
    ) -> Result<SchedulingRecordsRead> {
        self.scheduling_records_from_capture_with_filter(read, timer_limit, false)
    }

    pub(in crate::runtime) fn state_scheduling_records_from_capture(
        &self,
        read: super::scheduling_reads::SchedulingReadSnapshot,
        timer_limit: usize,
    ) -> Result<SchedulingRecordsRead> {
        self.scheduling_records_from_capture_with_filter(read, timer_limit, true)
    }

    fn scheduling_records_from_capture_with_filter(
        &self,
        read: super::scheduling_reads::SchedulingReadSnapshot,
        timer_limit: usize,
        active_only: bool,
    ) -> Result<SchedulingRecordsRead> {
        let (timers, external_triggers, material) = if active_only {
            project_state_scheduling_records(read.scheduling, timer_limit, false)?
        } else {
            project_selected_scheduling_records(read.scheduling, timer_limit)?
        };
        Ok(SchedulingRecordsRead {
            token: read.token,
            state: read.state,
            timers,
            external_triggers,
            material,
        })
    }

    /// Loaded read whose retained owner domain is repaired once when a
    /// full-window capture finds it unpublished or narrowed.
    pub(crate) async fn capture_scheduling_records_read(
        &self,
        timer_limit: usize,
    ) -> Result<SchedulingRecordsRead> {
        let request = SchedulingCaptureRequest::current();
        let read = match self.capture_scheduling_read(&request).await {
            Ok(read) => read,
            Err(error) if error.downcast_ref::<SchedulingReadError>().is_some() => {
                // Prepare the owner's full window once, then read the same
                // request again; a second miss is a publication conflict.
                let mut owner = self.begin_mutation().await?;
                owner
                    .prepare_owner_scheduling_only_request(&request)
                    .await?;
                match owner.capture_scheduling_read(&request) {
                    Ok(read) => read,
                    Err(error) if error.downcast_ref::<SchedulingReadError>().is_some() => {
                        return Err(super::operator_state::normalize_state_publication_error(
                            error,
                            &self.inner.runtime_db,
                        ));
                    }
                    Err(error) => return Err(error),
                }
            }
            Err(error) => return Err(error),
        };
        self.scheduling_records_from_capture(read, timer_limit)
    }
    /// Explicit accepted list/output query boundary, with no late canonical adoption.
    pub(crate) async fn acquire_scheduling_records_read(
        &self,
        timer_limit: usize,
    ) -> Result<SchedulingRecordsRead> {
        anyhow::ensure!(
            timer_limit <= super::resident_scheduling::SCHEDULING_HISTORY_WINDOW,
            SchedulingReadError::NeedsHistory
        );
        let mut owner = self.begin_mutation().await?;
        let request = SchedulingCaptureRequest::current();
        owner
            .prepare_owner_scheduling_only_request(&request)
            .await?;
        self.scheduling_records_from_capture(owner.capture_scheduling_read(&request)?, timer_limit)
    }

    /// Accepted exact query may prepare only original current/fixed qualification.
    pub(crate) async fn acquire_timer_record_read(&self, id: &str) -> Result<TimerRecordRead> {
        let mut owner = self.begin_mutation().await?;
        let key = SchedulingKey::new(SchedulingFamily::Timer, id);
        let mut request = SchedulingCaptureRequest::current();
        request.required_keys.insert(key.clone());
        match owner.capture_scheduling_read(&request) {
            Ok(_) => {}
            Err(error)
                if matches!(
                    error.downcast_ref::<SchedulingReadError>(),
                    Some(
                        SchedulingReadError::NeedsPreparation(_)
                            | SchedulingReadError::IncompleteLive
                            | SchedulingReadError::NeedsHistory
                    )
                ) =>
            {
                if let Err(error) = owner.prepare_owner_scheduling_only_request(&request).await {
                    if matches!(error.downcast_ref::<crate::runtime_db::scheduling_snapshot::SchedulingSnapshotError>(),
                        Some(crate::runtime_db::scheduling_snapshot::SchedulingSnapshotError::ForeignRecord(actual)) if actual==&key)
                    {
                        return Err(RuntimeError::not_found(
                            "timer_not_found",
                            format!("timer {id} not found"),
                        )
                        .with_safe_context("timer_id", id)
                        .into());
                    }
                    return Err(error);
                }
            }
            Err(error) => return Err(error),
        }
        let read = owner.capture_scheduling_read(&request)?;
        Ok(TimerRecordRead {
            selected: read.scheduling,
            key,
        })
    }
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
#[path = "scheduling_output_tests.rs"]
mod tests;

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
#[path = "timer_record_read_tests.rs"]
mod timer_record_read_tests;

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
#[path = "trigger_list_read_tests.rs"]
mod trigger_list_read_tests;

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
#[path = "timer_list_read_tests.rs"]
mod timer_list_read_tests;
