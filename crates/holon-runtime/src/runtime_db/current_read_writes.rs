//! Original Queue/Event observations. A later canonical read is not authority.
use std::{collections::BTreeMap, sync::Arc};

use anyhow::{ensure, Context, Result};
use rusqlite::{params, OptionalExtension, Transaction};

use super::input_evidence_snapshot::read_material::InputReadMaterial;
use crate::runtime::{
    input_evidence_budget::BudgetViewGuard, resident_input_evidence::InputEvidenceScope,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum CurrentFamily {
    Queue,
    Event,
}

fn canonical_current_schema_installed(tx: &Transaction<'_>) -> Result<bool> {
    let installed = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='current_read_prune_tombstones')",
        [], |row| row.get::<_, bool>(0),
    )?;
    if installed {
        return Ok(true);
    }
    let ledger = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='schema_migrations')",
        [], |row| row.get::<_, bool>(0),
    )?;
    let migrated = ledger && tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE name='canonical_current_read_ownership')",
        [], |row| row.get::<_, bool>(0),
    )?;
    ensure!(!migrated, "installed Current source is incomplete");
    Ok(false)
}

/// The real Event append is also used by repair/diagnostic paths that don't
/// publish a Current ACK. Attribute its new row without attributing raw SQL
/// imports, and without inferring an owner when no exact identity exists.
pub(super) fn stamp_appended_event(tx: &Transaction<'_>, agent_id: &str, id: &str) -> Result<()> {
    if !canonical_current_schema_installed(tx)? {
        return Ok(());
    }
    let incarnation: Option<u64> = tx
        .query_row(
            "SELECT CASE WHEN json_type(payload_json,'$.incarnation') IS NULL THEN 1
                     WHEN json_type(payload_json,'$.incarnation')='integer'
                     THEN json_extract(payload_json,'$.incarnation') END
         FROM agent_identities
         WHERE agent_id=?1 AND status='active'
           AND json_extract(payload_json,'$.agent_id')=?1
           AND json_extract(payload_json,'$.status')=status",
            [agent_id],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    let Some(identity_incarnation) = incarnation.filter(|&generation| generation > 0) else {
        return Ok(());
    };
    let scope = InputEvidenceScope {
        agent_id: agent_id.to_owned(),
        identity_incarnation,
    };
    let revision = current_revision(tx, &scope)?
        .checked_add(1)
        .context("Current revision overflow")?;
    ensure!(
        tx.execute(
            CurrentFamily::Event.stamp_sql(),
            params![id, identity_incarnation, revision, agent_id, None::<u64>]
        )? == 1,
        "Current Event append did not own its new row"
    );
    Ok(())
}

pub(super) fn reject_pruned_event_append(tx: &Transaction<'_>, id: &str) -> Result<()> {
    if canonical_current_schema_installed(tx)? {
        ensure!(
            !address_was_pruned(tx, CurrentFamily::Event, id)?,
            "Current Event address was pruned"
        );
    }
    Ok(())
}

/// Retention runs without a Current publication proof. Preserve each affected
/// generation's high water and address fences before deleting its prefix.
pub(super) fn record_event_prefix_pruning(
    tx: &Transaction<'_>,
    agent_id: &str,
    through: i64,
) -> Result<()> {
    let mut statement = tx.prepare(
        "SELECT DISTINCT identity_incarnation FROM audit_events
         WHERE agent_id=?1 AND event_seq<=?2 AND identity_incarnation IS NOT NULL",
    )?;
    let mut rows = statement.query(params![agent_id, through])?;
    while let Some(row) = rows.next()? {
        let scope = InputEvidenceScope {
            agent_id: agent_id.to_owned(),
            identity_incarnation: row.get(0)?,
        };
        let revision = current_revision(tx, &scope)?
            .checked_add(1)
            .context("Current prune revision overflow")?;
        tx.execute(
            "INSERT INTO current_read_prune_tombstones
             SELECT agent_id,identity_incarnation,'event',audit_event_id,?4 FROM audit_events
             WHERE agent_id=?1 AND identity_incarnation=?2 AND event_seq<=?3
             ON CONFLICT(agent_id,identity_incarnation,family,record_id)
             DO UPDATE SET prune_revision=MAX(prune_revision,excluded.prune_revision)",
            params![agent_id, scope.identity_incarnation, through, revision],
        )?;
    }
    Ok(())
}

/// An original transaction's outcome at a Queue/Event address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CurrentAddressFact {
    Qualified(i64),
    Unborn,
    Absent,
    Unprepared,
}

/// Canonical body decoded in the acknowledging transaction, never a later loan.
#[derive(Debug)]
pub(crate) enum CurrentRecord {
    Queue(crate::types::QueueEntryRecord),
    Event(super::transitions::AuditEventAck),
}

#[derive(Debug)]
pub(crate) struct OwnedCurrentRecord {
    pub(super) record: CurrentRecord,
    pub(super) revision: i64,
    pub(super) _material: Arc<BudgetViewGuard>,
    pub(super) _address_material: Arc<BudgetViewGuard>,
}

enum CanonicalEvents<'a> {
    #[cfg(any(test, feature = "http-test-support"))]
    Owned(&'a [crate::types::AuditEvent]),
    Shared(&'a [super::transitions::AuditEventAck]),
}

impl CanonicalEvents<'_> {
    fn find(
        &self,
        id: &str,
    ) -> Option<(
        &crate::types::AuditEvent,
        Option<&super::transitions::AuditEventAck>,
    )> {
        match self {
            #[cfg(any(test, feature = "http-test-support"))]
            Self::Owned(events) => events
                .iter()
                .find(|event| event.id == id)
                .map(|event| (event, None)),
            Self::Shared(events) => events
                .iter()
                .find(|event| event.id == id)
                .map(|event| (&**event, Some(event))),
        }
    }
}

impl OwnedCurrentRecord {
    pub(crate) fn record(&self) -> &CurrentRecord {
        &self.record
    }

    #[cfg(test)]
    pub(crate) fn weak_material(&self) -> std::sync::Weak<BudgetViewGuard> {
        Arc::downgrade(&self._material)
    }
}

/// Only an original qualified Current ACK can supply a live notification body.
#[derive(Debug, Clone)]
pub(crate) struct CommittedEventRead(pub(super) Arc<OwnedCurrentRecord>);

impl CommittedEventRead {
    pub(crate) fn event(&self) -> &crate::types::AuditEvent {
        match self.0.record() {
            CurrentRecord::Event(event) => event,
            _ => unreachable!("committed Event read has another family"),
        }
    }

    pub(crate) fn validate(
        &self,
        scope: &InputEvidenceScope,
        ledger: &crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
    ) -> Result<()> {
        self.0
            ._material
            .validate_owned_material_binding(scope, ledger, 0)?;
        self.0
            ._address_material
            .validate_owned_material_binding(scope, ledger, 0)?;
        Ok(())
    }
}

#[derive(Debug, Clone, Copy)]
enum OriginalAddress {
    MayWrite,
    MayBirth,
    AbsentOnly,
    Unprepared,
}

/// One pre-admitted address slot, completed in place by the original TX.
#[derive(Debug, Clone)]
struct CurrentAddressSlot {
    original: OriginalAddress,
    fact: Option<CurrentAddressFact>,
    record: Option<Arc<OwnedCurrentRecord>>,
}

impl CurrentFamily {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Queue => "queue",
            Self::Event => "event",
        }
    }
    pub(super) fn sql(self) -> &'static str {
        match self {
            Self::Queue => "SELECT agent_id,payload_json,identity_incarnation,current_read_revision FROM queue_entries WHERE message_id=?1",
            Self::Event => "SELECT agent_id,data_json,identity_incarnation,current_read_revision FROM audit_events WHERE audit_event_id=?1",
        }
    }

    fn stamp_sql(self) -> &'static str {
        match self {
            Self::Queue => "UPDATE queue_entries SET identity_incarnation=?2,current_read_revision=?3 WHERE message_id=?1 AND agent_id=?4 AND identity_incarnation IS ?5",
            Self::Event => "UPDATE audit_events SET identity_incarnation=?2,current_read_revision=?3 WHERE audit_event_id=?1 AND agent_id=?4 AND identity_incarnation IS ?5",
        }
    }
}

pub(super) fn current_revision(tx: &Transaction<'_>, scope: &InputEvidenceScope) -> Result<i64> {
    Ok(tx.query_row(
        "SELECT MAX(
           COALESCE((SELECT MAX(current_read_revision) FROM queue_entries
                     WHERE agent_id=?1 AND identity_incarnation=?2),0),
           COALESCE((SELECT MAX(current_read_revision) FROM audit_events
                     WHERE agent_id=?1 AND identity_incarnation=?2),0),
           COALESCE((SELECT MAX(prune_revision) FROM current_read_prune_tombstones
                     WHERE agent_id=?1 AND identity_incarnation=?2),0)
         )",
        params![scope.agent_id, scope.identity_incarnation],
        |row| row.get(0),
    )?)
}

pub(super) fn address_was_pruned(
    tx: &Transaction<'_>,
    family: CurrentFamily,
    id: &str,
) -> Result<bool> {
    Ok(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM current_read_prune_tombstones WHERE family=?1 AND record_id=?2)",
        params![family.name(), id],
        |row| row.get(0),
    )?)
}

/// Accounting and original-address authority are separate. This proof is not
/// Clone/Serde and cannot be rebound to another transaction.
pub(in crate::runtime_db) struct OriginalCurrentWrites<'tx, 'conn> {
    tx: &'tx Transaction<'conn>,
    scope: InputEvidenceScope,
    base_revision: i64,
    active: bool,
    observed: BTreeMap<(CurrentFamily, String), CurrentAddressSlot>,
    guards: Vec<Arc<BudgetViewGuard>>,
    query_source: Option<Arc<super::current_query::CurrentQuerySource>>,
}

#[derive(Debug, Clone)]
pub(crate) struct CommittedCurrentWrites {
    pub scope: InputEvidenceScope,
    pub base_revision: u64,
    pub revision: u64,
    pub(crate) queue_posture: Option<crate::queue::QueuePostureFacts>,
    pub(crate) scheduler_events: Option<super::current_query::SchedulerEventFacts>,
    /// Actual outcomes in original address slots, not complete-domain proof.
    addresses: BTreeMap<(CurrentFamily, String), CurrentAddressSlot>,
    _material: Vec<Arc<BudgetViewGuard>>,
    pub(crate) query: Option<Arc<super::current_query::CurrentQuery>>,
    pub(crate) query_publication: Option<Arc<super::current_query::CurrentQueryPublication>>,
}

impl<'tx, 'conn> OriginalCurrentWrites<'tx, 'conn> {
    pub(in crate::runtime_db) fn bind_query_source(
        &mut self,
        source: Option<&Arc<super::current_query::CurrentQuerySource>>,
        material: &InputReadMaterial<'_>,
    ) -> Result<()> {
        if let Some(source) = source {
            source.validate_tx(
                self.tx,
                &self.scope,
                u64::try_from(self.base_revision)?,
                material,
            )?;
            self.query_source = Some(source.clone());
        }
        Ok(())
    }
    #[cfg(test)]
    pub(in crate::runtime_db) fn slot_identity_for_fixture(
        &self,
        key: &(CurrentFamily, String),
    ) -> (usize, usize) {
        let (key, slot) = self.observed.get_key_value(key).expect("original address");
        (
            key.1.as_ptr() as usize,
            slot as *const CurrentAddressSlot as usize,
        )
    }

    pub(in crate::runtime_db) fn prepare(
        tx: &'tx Transaction<'conn>,
        scope: &InputEvidenceScope,
        material: &mut InputReadMaterial<'_>,
        mut visit: impl FnMut(&mut dyn FnMut(CurrentFamily, &str) -> Result<()>) -> Result<()>,
    ) -> Result<Option<Self>> {
        material.validate_binding(scope)?;
        if !canonical_current_schema_installed(tx)? {
            return Ok(None);
        }
        // Scope and address map share one owner and one material reservation.
        let mut bytes = scope
            .agent_id
            .len()
            .checked_add(1024)
            .context("Current scope overflow")?;
        let mut nodes = 8usize;
        visit(&mut |_, id| {
            bytes = bytes
                .checked_add(id.len())
                .and_then(|n| n.checked_add(1024))
                .context("Current address overflow")?;
            nodes = nodes
                .checked_add(8)
                .context("Current address nodes overflow")?;
            Ok(())
        })?;
        let guard = material.observe_native_footprint(bytes, nodes)?;
        let active: bool = tx.query_row(
            "SELECT status='active' FROM agent_identities WHERE agent_id=?1 AND status IN ('active','deleting') AND json_extract(payload_json,'$.agent_id')=?1 AND CASE WHEN json_type(payload_json,'$.incarnation') IS NULL THEN 1 WHEN json_type(payload_json,'$.incarnation')='integer' THEN json_extract(payload_json,'$.incarnation') END=?2 AND json_extract(payload_json,'$.status')=status",
            params![scope.agent_id, scope.identity_incarnation], |row| row.get(0),
        ).optional()?.ok_or(super::input_evidence_snapshot::InputEvidenceSnapshotError::RetiredScope)?;
        let base_revision = current_revision(tx, scope)?;
        let mut proof = Self {
            tx,
            scope: scope.clone(),
            base_revision,
            active,
            observed: BTreeMap::new(),
            guards: vec![guard],
            query_source: None,
        };
        let mut copied_bytes = scope
            .agent_id
            .len()
            .checked_add(1024)
            .context("Current scope overflow")?;
        let mut copied_nodes = 8usize;
        visit(&mut |family, id| {
            copied_bytes = copied_bytes
                .checked_add(id.len())
                .and_then(|n| n.checked_add(1024))
                .context("Current address overflow")?;
            copied_nodes = copied_nodes
                .checked_add(8)
                .context("Current address nodes overflow")?;
            ensure!(
                copied_bytes <= bytes && copied_nodes <= nodes,
                "Current original footprint changed"
            );
            proof.observe(family, id.to_owned())
        })?;
        ensure!(
            copied_bytes == bytes && copied_nodes == nodes,
            "Current original footprint changed"
        );
        Ok(Some(proof))
    }

    fn observe(&mut self, family: CurrentFamily, id: String) -> Result<()> {
        ensure!(!id.is_empty(), "Current original address is empty");
        let tx = self.tx;
        let scope = &self.scope;
        let mut statement = tx.prepare_cached(family.sql())?;
        let mut rows = statement.query([&id])?;
        let pruned = address_was_pruned(tx, family, &id)?;
        let original = if let Some(row) = rows.next()? {
            let qualified = !pruned
                && row.get_ref(0)?.as_str().ok() == Some(scope.agent_id.as_str())
                && row.get::<_, Option<u64>>(2)? == Some(scope.identity_incarnation)
                && row
                    .get::<_, Option<i64>>(3)?
                    .is_some_and(|revision| revision > 0);
            if qualified {
                OriginalAddress::MayWrite
            } else {
                OriginalAddress::Unprepared
            }
        } else if self.active && !pruned {
            OriginalAddress::MayBirth
        } else {
            OriginalAddress::AbsentOnly
        };
        self.observed
            .entry((family, id))
            .or_insert(CurrentAddressSlot {
                original,
                fact: None,
                record: None,
            });
        Ok(())
    }

    /// Freeze possible helper addresses before business SQL. Wait identifiers
    /// are only address inputs: this does not qualify Wait or Event bodies.
    pub(in crate::runtime_db) fn prepare_trigger_events<'a>(
        &mut self,
        message_id: &str,
        new_wait_ids: impl IntoIterator<Item = &'a str> + Clone,
        material: &mut InputReadMaterial<'_>,
    ) -> Result<()> {
        material.validate_binding(&self.scope)?;
        for guard in &self.guards {
            material.validate_guard_binding(guard)?;
        }
        let tx = self.tx;
        let mut bytes = 0usize;
        let mut nodes = 0usize;
        {
            let mut count = |wait: Option<&str>, stale: bool| -> Result<()> {
                bytes = bytes
                    .checked_add(Self::trigger_address_bytes(message_id, wait, stale)?)
                    .and_then(|n| n.checked_add(1024))
                    .context("Current generated address overflow")?;
                nodes = nodes
                    .checked_add(8)
                    .context("Current generated address nodes overflow")?;
                Ok(())
            };
            count(None, false)?;
            count(None, true)?;
            let mut statement = tx.prepare(
                "SELECT wait_condition_id FROM wait_conditions
                 WHERE agent_id=?1 AND status IN ('active','triggered')
                 ORDER BY updated_at DESC,created_at DESC,wait_condition_id DESC",
            )?;
            let mut rows = statement.query([&self.scope.agent_id])?;
            while let Some(row) = rows.next()? {
                count(Some(row.get_ref(0)?.as_str()?), false)?;
            }
            for id in new_wait_ids.clone() {
                count(Some(id), false)?;
            }
        }
        self.guards
            .push(material.observe_native_footprint(bytes, nodes)?);
        let mut remaining = (bytes, nodes);
        for stale in [false, true] {
            self.observe_trigger_event(message_id, None, stale, &mut remaining)?;
        }
        let mut statement = tx.prepare(
            "SELECT wait_condition_id FROM wait_conditions
             WHERE agent_id=?1 AND status IN ('active','triggered')
             ORDER BY updated_at DESC,created_at DESC,wait_condition_id DESC",
        )?;
        let mut rows = statement.query([&self.scope.agent_id])?;
        while let Some(row) = rows.next()? {
            let id = row.get_ref(0)?.as_str()?;
            self.observe_trigger_event(message_id, Some(id), false, &mut remaining)?;
        }
        for id in new_wait_ids {
            self.observe_trigger_event(message_id, Some(id), false, &mut remaining)?;
        }
        ensure!(remaining == (0, 0), "Current generated footprint changed");
        Ok(())
    }

    pub(in crate::runtime_db) fn prepare_timer_cancellation_events(
        &mut self,
        command: &super::TimerCancel,
        material: &mut InputReadMaterial<'_>,
    ) -> Result<()> {
        material.validate_binding(&self.scope)?;
        for guard in &self.guards {
            material.validate_guard_binding(guard)?;
        }
        let tx = self.tx;
        let visit_addresses = |visit: &mut dyn FnMut(&str, &str) -> Result<()>| -> Result<()> {
            if command.expected.status == crate::types::TimerStatus::Active {
                visit("audit:timer-cancelled:", &command.record.id)?;
            }
            super::repositories::visit_timer_cancellation_wait_ids_tx(tx, &command.record, |id| {
                visit("audit:timer-wait-cancelled:", id)
            })?;
            super::repositories::visit_timer_cancellation_work_event_ids_tx(
                tx,
                &command.record,
                |id| visit("", id),
            )
        };
        let address_bytes = |prefix: &str, id: &str| {
            prefix
                .len()
                .checked_add(id.len())
                .and_then(|n| n.checked_add(1024))
                .context("Current generated address overflow")
        };
        let mut bytes = 0usize;
        let mut nodes = 0usize;
        visit_addresses(&mut |prefix, id| {
            bytes = bytes
                .checked_add(address_bytes(prefix, id)?)
                .context("Current generated address overflow")?;
            nodes = nodes
                .checked_add(8)
                .context("Current generated address nodes overflow")?;
            Ok(())
        })?;
        self.guards
            .push(material.observe_native_footprint(bytes, nodes)?);
        let mut remaining = (bytes, nodes);
        visit_addresses(&mut |prefix, id| {
            remaining.0 = remaining
                .0
                .checked_sub(address_bytes(prefix, id)?)
                .context("Current generated footprint changed")?;
            remaining.1 = remaining
                .1
                .checked_sub(8)
                .context("Current generated footprint changed")?;
            self.observe(CurrentFamily::Event, format!("{prefix}{id}"))
        })?;
        ensure!(remaining == (0, 0), "Current generated footprint changed");
        Ok(())
    }

    fn observe_trigger_event(
        &mut self,
        message_id: &str,
        wait_id: Option<&str>,
        stale: bool,
        remaining: &mut (usize, usize),
    ) -> Result<()> {
        let bytes = Self::trigger_address_bytes(message_id, wait_id, stale)?
            .checked_add(1024)
            .context("Current generated address overflow")?;
        remaining.0 = remaining
            .0
            .checked_sub(bytes)
            .context("Current generated footprint changed")?;
        remaining.1 = remaining
            .1
            .checked_sub(8)
            .context("Current generated footprint changed")?;
        // Move the admitted identifier into its original map slot.
        let id = super::transitions::wait_trigger_audit_id(message_id, wait_id, stale);
        self.observe(CurrentFamily::Event, id)
    }

    fn trigger_address_bytes(
        message_id: &str,
        wait_id: Option<&str>,
        stale: bool,
    ) -> Result<usize> {
        let suffix = if stale {
            Some(0)
        } else {
            wait_id.map_or(Some(0), |id| id.len().checked_add(1))
        }
        .context("Current generated suffix overflow")?;
        let prefix = if stale {
            super::transitions::WAIT_STALE_AUDIT_PREFIX
        } else {
            super::transitions::WAIT_TRIGGERED_AUDIT_PREFIX
        };
        message_id
            .len()
            .checked_add(suffix)
            .and_then(|size| size.checked_add(prefix.len()))
            .context("Current generated address overflow")
    }

    #[cfg(any(test, feature = "http-test-support"))]
    pub(in crate::runtime_db) fn finish(
        self,
        material: &mut InputReadMaterial<'_>,
        visit: impl FnOnce(&mut dyn FnMut(CurrentFamily, &str) -> Result<()>) -> Result<()>,
    ) -> Result<CommittedCurrentWrites> {
        self.finish_with_events(material, &[], visit)
    }

    #[cfg(any(test, feature = "http-test-support"))]
    pub(in crate::runtime_db) fn finish_with_events(
        self,
        material: &mut InputReadMaterial<'_>,
        canonical_events: &[crate::types::AuditEvent],
        visit: impl FnOnce(&mut dyn FnMut(CurrentFamily, &str) -> Result<()>) -> Result<()>,
    ) -> Result<CommittedCurrentWrites> {
        self.finish_with_records(material, canonical_events, &[], visit)
    }

    #[cfg(any(test, feature = "http-test-support"))]
    pub(in crate::runtime_db) fn finish_with_records(
        self,
        material: &mut InputReadMaterial<'_>,
        canonical_events: &[crate::types::AuditEvent],
        canonical_queue: &[crate::types::QueueEntryRecord],
        visit: impl FnOnce(&mut dyn FnMut(CurrentFamily, &str) -> Result<()>) -> Result<()>,
    ) -> Result<CommittedCurrentWrites> {
        self.finish_canonical_records(
            material,
            CanonicalEvents::Owned(canonical_events),
            canonical_queue,
            visit,
        )
    }

    pub(in crate::runtime_db) fn finish_with_audit_acks(
        self,
        material: &mut InputReadMaterial<'_>,
        canonical_events: &[super::transitions::AuditEventAck],
        visit: impl FnOnce(&mut dyn FnMut(CurrentFamily, &str) -> Result<()>) -> Result<()>,
    ) -> Result<CommittedCurrentWrites> {
        self.finish_with_shared_records(material, canonical_events, &[], visit)
    }

    pub(in crate::runtime_db) fn finish_with_shared_records(
        self,
        material: &mut InputReadMaterial<'_>,
        canonical_events: &[super::transitions::AuditEventAck],
        canonical_queue: &[crate::types::QueueEntryRecord],
        visit: impl FnOnce(&mut dyn FnMut(CurrentFamily, &str) -> Result<()>) -> Result<()>,
    ) -> Result<CommittedCurrentWrites> {
        self.finish_canonical_records(
            material,
            CanonicalEvents::Shared(canonical_events),
            canonical_queue,
            visit,
        )
    }

    fn finish_canonical_records(
        mut self,
        material: &mut InputReadMaterial<'_>,
        canonical_events: CanonicalEvents<'_>,
        canonical_queue: &[crate::types::QueueEntryRecord],
        visit: impl FnOnce(&mut dyn FnMut(CurrentFamily, &str) -> Result<()>) -> Result<()>,
    ) -> Result<CommittedCurrentWrites> {
        material.validate_binding(&self.scope)?;
        for guard in &self.guards {
            material.validate_guard_binding(guard)?;
        }
        let next_revision = self
            .base_revision
            .checked_add(1)
            .context("Current revision overflow")?;
        // A transaction can append more than one canonical Event, including
        // helpers without an ACK slot. Coalesce acknowledged rows at its
        // final waterline instead of trying to rewind past those inserts.
        let observed_revision = current_revision(self.tx, &self.scope)?;
        let revision = next_revision.max(observed_revision);
        let mut advanced = false;
        let mut queue_touched = false;
        let mut event_touched = false;
        visit(&mut |family, id| {
            queue_touched |= family == CurrentFamily::Queue;
            event_touched |= family == CurrentFamily::Event;
            // Prepared keys/tree slots already cover this in-place outcome.
            // A late address still needs admission and remains Unprepared.
            if !self
                .observed
                .keys()
                .any(|(f, key)| *f == family && key == id)
            {
                self.guards.push(
                    material.observe_native_footprint(
                        id.len()
                            .checked_mul(2)
                            .and_then(|bytes| bytes.checked_add(2048))
                            .context("Current ACK overflow")?,
                        16,
                    )?,
                );
                self.observed.insert(
                    (family, id.to_owned()),
                    CurrentAddressSlot {
                        original: OriginalAddress::Unprepared,
                        fact: None,
                        record: None,
                    },
                );
            }
            let slot = self
                .observed
                .iter_mut()
                .find(|((f, key), _)| *f == family && key == id)
                .map(|(_, slot)| slot)
                .expect("Current actual address slot");
            // One business write can appear in both the queued-message
            // effects and the explicit Queue write IDs. Publish it once.
            if slot.fact.is_some() {
                return Ok(());
            }
            let mut statement = self.tx.prepare_cached(family.sql())?;
            let mut rows = statement.query([id])?;
            let mut body = None;
            let mut original_owner = None;
            let fact = match (slot.original, rows.next()?) {
                (OriginalAddress::MayWrite | OriginalAddress::MayBirth, Some(row)) => {
                    ensure!(
                        row.get_ref(0)?.as_str()? == self.scope.agent_id,
                        "Current actual owner differs"
                    );
                    original_owner = row.get::<_, Option<u64>>(2)?;
                    ensure!(
                        match slot.original {
                            OriginalAddress::MayWrite =>
                                original_owner == Some(self.scope.identity_incarnation),
                            OriginalAddress::MayBirth =>
                                original_owner.is_none()
                                    || (family == CurrentFamily::Event
                                        && original_owner == Some(self.scope.identity_incarnation)
                                        && row.get::<_, Option<i64>>(3)?.is_some_and(|rev| rev
                                            > self.base_revision
                                            && rev <= revision)),
                            _ => false,
                        },
                        "Current {family:?} preimage ownership diverged ({:?}, owner generation {original_owner:?}, expected {}, row revision {:?}, scope waterline {}..={revision})",
                        slot.original,
                        self.scope.identity_incarnation,
                        row.get::<_, Option<i64>>(3)?,
                        self.base_revision,
                    );
                    let payload = row.get_ref(1)?.as_str()?;
                    let canonical_event = (family == CurrentFamily::Event)
                        .then(|| canonical_events.find(id))
                        .flatten();
                    let canonical_queue = (family == CurrentFamily::Queue)
                        .then(|| canonical_queue.iter().find(|queue| queue.message_id == id))
                        .flatten();
                    let shared_guard = if let Some((event, ack)) = canonical_event {
                        validate_canonical_payload(event, payload)?;
                        ack.and_then(|ack| ack.original_material())
                            .filter(|guard| material.validate_guard_binding(guard).is_ok())
                            .cloned()
                    } else {
                        None
                    };
                    let guard = if let Some(guard) = shared_guard {
                        guard
                    } else {
                        let (bytes, nodes) = if let Some((event, _)) = canonical_event {
                            crate::diagnostics::resource_io::cloned_value_material(event)?
                        } else if let Some(queue) = canonical_queue {
                            validate_canonical_payload(queue, payload)?;
                            crate::diagnostics::resource_io::cloned_value_material(queue)?
                        } else {
                            crate::diagnostics::resource_io::json_payload_material(payload)?
                        };
                        material.observe_native_footprint(bytes, nodes)?
                    };
                    let record = match family {
                        CurrentFamily::Queue => {
                            let record: crate::types::QueueEntryRecord = match canonical_queue {
                                Some(queue) => queue.clone(),
                                None => serde_json::from_str(payload)?,
                            };
                            ensure!(
                                record.message_id == id && record.agent_id == self.scope.agent_id,
                                "Current Queue body differs from its original address"
                            );
                            CurrentRecord::Queue(record)
                        }
                        CurrentFamily::Event => {
                            let record = match canonical_event {
                                Some((_, Some(ack))) => ack.body_ack(),
                                Some((event, None)) => {
                                    let event = event.clone();
                                    ensure!(
                                        event.id == id,
                                        "Current Event body differs from its address"
                                    );
                                    super::transitions::AuditEventAck::new(event)?
                                }
                                None => {
                                    let event: crate::types::AuditEvent =
                                        serde_json::from_str(payload)?;
                                    ensure!(
                                        event.id == id,
                                        "Current Event body differs from its address"
                                    );
                                    super::transitions::AuditEventAck::new(event)?
                                }
                            };
                            ensure!(
                                record.id == id,
                                "Current Event body differs from its address"
                            );
                            CurrentRecord::Event(record)
                        }
                    };
                    body = Some(Arc::new(OwnedCurrentRecord {
                        record,
                        revision,
                        _material: guard,
                        _address_material: self
                            .guards
                            .first()
                            .context("Current address material missing")?
                            .clone(),
                    }));
                    CurrentAddressFact::Qualified(revision)
                }
                (OriginalAddress::MayBirth, None) => CurrentAddressFact::Unborn,
                (OriginalAddress::MayWrite | OriginalAddress::AbsentOnly, None) => {
                    CurrentAddressFact::Absent
                }
                _ => CurrentAddressFact::Unprepared,
            };
            drop(rows);
            match fact {
                CurrentAddressFact::Qualified(_) => {
                    ensure!(
                        self.tx.execute(
                            family.stamp_sql(),
                            params![
                                id,
                                self.scope.identity_incarnation,
                                revision,
                                self.scope.agent_id,
                                original_owner
                            ],
                        )? == 1,
                        "Current {family:?} stamp lost its original ownership"
                    );
                    advanced = true;
                }
                CurrentAddressFact::Absent
                    if matches!(slot.original, OriginalAddress::MayWrite) =>
                {
                    self.tx.execute(
                        "INSERT INTO current_read_prune_tombstones VALUES(?1,?2,?3,?4,?5)
                         ON CONFLICT(agent_id,identity_incarnation,family,record_id)
                         DO UPDATE SET prune_revision=MAX(prune_revision,excluded.prune_revision)",
                        params![
                            self.scope.agent_id,
                            self.scope.identity_incarnation,
                            family.name(),
                            id,
                            revision
                        ],
                    )?;
                    advanced = true;
                }
                _ => {}
            }
            slot.fact = Some(fact);
            slot.record = body;
            Ok(())
        })?;
        self.observed.retain(|_, slot| slot.fact.is_some());
        let revision = if advanced {
            revision
        } else {
            observed_revision
        };
        let query_source = self.query_source.take();
        let queue_posture = queue_touched
            .then(|| super::current_query::queue_posture_tx(self.tx, &self.scope.agent_id))
            .transpose()?;
        let scheduler_events = event_touched
            .then(|| super::current_query::SchedulerEventFacts::read(self.tx, &self.scope.agent_id))
            .transpose()?;
        let mut writes = CommittedCurrentWrites {
            scope: self.scope,
            base_revision: u64::try_from(self.base_revision)?,
            revision: u64::try_from(revision)?,
            queue_posture,
            scheduler_events,
            addresses: self.observed,
            _material: self.guards,
            query: None,
            query_publication: None,
        };
        if let Some(source) = query_source {
            let publication = source.finish(self.tx, &writes, material)?;
            writes.query = Some(publication.next.clone());
            writes.query_publication = Some(Arc::new(publication));
        }
        Ok(writes)
    }
}

fn validate_canonical_payload(value: &impl serde::Serialize, payload: &str) -> Result<()> {
    struct MatchPayload<'a>(&'a [u8]);
    impl std::io::Write for MatchPayload<'_> {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 = self.0.strip_prefix(bytes).ok_or_else(|| {
                std::io::Error::other("Current canonical ACK differs from SQL payload")
            })?;
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    // Compare the original helper ACK without allocating or decoding a body.
    let mut matched = MatchPayload(payload.as_bytes());
    serde_json::to_writer(&mut matched, value)?;
    ensure!(
        matched.0.is_empty(),
        "Current canonical ACK differs from SQL payload"
    );
    Ok(())
}

impl CommittedCurrentWrites {
    pub(crate) fn qualify_notification(
        &self,
        event: &mut super::transitions::AuditEventAck,
    ) -> Result<()> {
        let record = self.event_notification(event)?;
        event.set_current_record(record);
        Ok(())
    }

    pub(crate) fn event_notification(
        &self,
        event: &crate::types::AuditEvent,
    ) -> Result<Option<CommittedEventRead>> {
        let Some((CurrentAddressFact::Qualified(_), Some(record))) =
            self.outcome(CurrentFamily::Event, &event.id)
        else {
            return Ok(None);
        };
        let CurrentRecord::Event(original) = record.record() else {
            anyhow::bail!("Current Event notification has another family");
        };
        ensure!(
            &**original == event,
            "Current Event notification differs from original ACK"
        );
        Ok(Some(CommittedEventRead(record.clone())))
    }

    pub(crate) fn prepared_query(query: Arc<super::current_query::CurrentQuery>) -> Self {
        Self {
            scope: query.scope.clone(),
            base_revision: query.revision,
            revision: query.revision,
            queue_posture: None,
            scheduler_events: None,
            addresses: BTreeMap::new(),
            _material: Vec::new(),
            query: Some(query),
            query_publication: None,
        }
    }

    pub(super) fn records(&self) -> impl Iterator<Item = &Arc<OwnedCurrentRecord>> {
        self.addresses
            .values()
            .filter_map(|slot| slot.record.as_ref())
    }

    pub(super) fn outcome(
        &self,
        family: CurrentFamily,
        id: &str,
    ) -> Option<(&CurrentAddressFact, Option<&Arc<OwnedCurrentRecord>>)> {
        self.addresses
            .iter()
            .find(|((f, key), _)| *f == family && key == id)
            .and_then(|(_, slot)| slot.fact.as_ref().map(|fact| (fact, slot.record.as_ref())))
    }
    #[cfg(test)]
    pub(in crate::runtime_db) fn slot_identity_for_fixture(
        &self,
        key: &(CurrentFamily, String),
    ) -> (usize, usize) {
        let (key, slot) = self
            .addresses
            .get_key_value(key)
            .expect("acknowledged address");
        (
            key.1.as_ptr() as usize,
            slot as *const CurrentAddressSlot as usize,
        )
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.addresses.is_empty()
    }

    pub(crate) fn is_complete(&self) -> bool {
        self.addresses.values().all(|slot| {
            slot.fact
                .as_ref()
                .is_some_and(|fact| !matches!(fact, CurrentAddressFact::Unprepared))
        })
    }

    #[cfg(test)]
    pub(crate) fn record(&self, key: &(CurrentFamily, String)) -> Option<&Arc<OwnedCurrentRecord>> {
        self.addresses.get(key)?.record.as_ref()
    }

    #[cfg(test)]
    pub(crate) fn facts(&self) -> BTreeMap<(CurrentFamily, String), CurrentAddressFact> {
        self.addresses
            .iter()
            .map(|(key, slot)| {
                (
                    key.clone(),
                    slot.fact.clone().expect("Current acknowledged slot"),
                )
            })
            .collect()
    }

    #[cfg(test)]
    pub(in crate::runtime_db) fn replace_record_for_fixture(
        &mut self,
        key: &(CurrentFamily, String),
        record: Arc<OwnedCurrentRecord>,
    ) {
        self.addresses
            .get_mut(key)
            .expect("Current fixture address")
            .record = Some(record);
    }

    #[cfg(test)]
    pub(in crate::runtime_db) fn qualifies(&self, key: &(CurrentFamily, String)) -> bool {
        matches!(
            self.addresses.get(key).and_then(|slot| slot.fact.as_ref()),
            Some(CurrentAddressFact::Qualified(_))
        )
    }

    #[cfg(test)]
    pub(in crate::runtime_db) fn weak_guard_for_fixture(&self) -> std::sync::Weak<BudgetViewGuard> {
        Arc::downgrade(self._material.last().expect("Current ACK material"))
    }

    pub(crate) fn validate_binding(
        &self,
        scope: &InputEvidenceScope,
        ledger: &crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
    ) -> Result<()> {
        ensure!(
            self.scope == *scope && self.revision >= self.base_revision,
            "Current ACK differs from original scope/revision"
        );
        for guard in &self._material {
            guard.validate_owned_material_binding(scope, ledger, 0)?;
        }
        if let Some(query) = &self.query {
            query.validate_binding(scope, ledger)?;
        }
        if let Some(publication) = &self.query_publication {
            publication.baseline.validate_binding(scope, ledger)?;
            ensure!(
                self.query
                    .as_ref()
                    .is_some_and(|query| Arc::ptr_eq(query, &publication.next)),
                "Current publication differs from its acknowledged query"
            );
        }
        for (key, slot) in &self.addresses {
            let fact = slot
                .fact
                .as_ref()
                .context("Current ACK omitted an outcome")?;
            let Some(record) = &slot.record else {
                ensure!(
                    !matches!(fact, CurrentAddressFact::Qualified(_)),
                    "Current ACK omitted an owning qualified body"
                );
                continue;
            };
            let (family, id) = key;
            record
                ._material
                .validate_owned_material_binding(scope, ledger, 0)?;
            ensure!(
                matches!(fact, CurrentAddressFact::Qualified(revision)
                    if *revision > 0 && *revision == record.revision
                         && u64::try_from(*revision).ok() == Some(self.revision))
                    && match record.record() {
                        CurrentRecord::Queue(value) =>
                            *family == CurrentFamily::Queue
                                && value.message_id == *id
                                && value.agent_id == scope.agent_id,
                        CurrentRecord::Event(value) =>
                            *family == CurrentFamily::Event && value.id == *id,
                    },
                "Current owning body differs from its ACK"
            );
        }
        // This flag is deliberately not a complete-domain attestation.
        if !self.is_complete() {
            tracing::debug!(agent_id=%scope.agent_id, "Current writer has unprepared addresses");
        }
        Ok(())
    }
}

pub(in crate::runtime_db) fn visit_effects(
    effects: &super::transitions::PostCommitEffects,
    visit: &mut dyn FnMut(CurrentFamily, &str) -> Result<()>,
) -> Result<()> {
    for event in &effects.audit_events {
        visit(CurrentFamily::Event, &event.id)?;
    }
    for message in &effects.queued_messages {
        visit(CurrentFamily::Queue, &message.id)?;
    }
    for id in &effects.removed_queue_message_ids {
        visit(CurrentFamily::Queue, id)?;
    }
    for id in &effects.current_queue_write_ids {
        visit(CurrentFamily::Queue, id)?;
    }
    Ok(())
}
