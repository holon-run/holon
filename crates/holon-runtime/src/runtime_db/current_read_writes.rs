//! Original Queue/Event observations. A later canonical read is not authority.
use std::{collections::BTreeMap, sync::Arc};

use anyhow::{ensure, Context, Result};
use rusqlite::{params, OptionalExtension, Transaction};
use sha2::{Digest, Sha256};

use super::input_evidence_snapshot::read_material::InputReadMaterial;
use crate::runtime::{
    input_evidence_budget::BudgetViewGuard, resident_input_evidence::InputEvidenceScope,
};

pub(super) use holon_storage::schema::CURRENT_READ_WRITES_VERSION as VERSION;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum CurrentFamily {
    Queue,
    Event,
}

/// Unborn preserves first-birth eligibility; deletion and refusal fence an ID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CurrentAddressFact {
    Qualified(String),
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
    pub(super) content_digest: String,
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
            Self::Queue => "SELECT agent_id,payload_json FROM queue_entries WHERE message_id=?1",
            Self::Event => "SELECT agent_id,data_json FROM audit_events WHERE audit_event_id=?1",
        }
    }
}

fn current_read_table(family: CurrentFamily) -> (&'static str, &'static str) {
    match family {
        CurrentFamily::Queue => ("queue_entries", "message_id"),
        CurrentFamily::Event => ("audit_events", "audit_event_id"),
    }
}

pub(super) fn current_read_revision_on(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
) -> Result<i64> {
    let revision: i64 = tx.query_row(
        "SELECT COALESCE(MAX(revision),0) FROM (
             SELECT current_read_revision AS revision
               FROM queue_entries
              WHERE agent_id=?1 AND current_read_identity_incarnation=?2
             UNION ALL
             SELECT current_read_revision AS revision
               FROM audit_events
              WHERE agent_id=?1 AND current_read_identity_incarnation=?2
             UNION ALL
             SELECT revision
               FROM current_read_prune_tombstones
              WHERE agent_id=?1 AND identity_incarnation=?2
         )",
        params![scope.agent_id, scope.identity_incarnation],
        |row| row.get(0),
    )?;
    Ok(revision)
}

fn current_read_body_is_qualified(
    tx: &Transaction<'_>,
    family: CurrentFamily,
    agent_id: &str,
    id: &str,
    identity_incarnation: u64,
    payload: &str,
) -> Result<bool> {
    let (table, id_column) = current_read_table(family);
    let sql = format!(
        "SELECT current_read_identity_incarnation,current_read_revision,current_read_content_digest
           FROM {table}
          WHERE agent_id=?1 AND {id_column}=?2"
    );
    let row: Option<(Option<i64>, Option<i64>, Option<String>)> = tx
        .query_row(&sql, params![agent_id, id], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .optional()?;
    Ok(row.is_some_and(|(incarnation, revision, content_digest)| {
        incarnation == i64::try_from(identity_incarnation).ok()
            && revision.is_some_and(|revision| revision > 0)
            && content_digest.as_deref() == Some(digest(payload).as_str())
    }))
}

fn current_read_tombstone_state(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    family: CurrentFamily,
    id: &str,
) -> Result<Option<String>> {
    tx.query_row(
        "SELECT qualification_state
           FROM current_read_prune_tombstones
          WHERE agent_id=?1 AND identity_incarnation=?2 AND family=?3 AND record_id=?4",
        params![
            scope.agent_id,
            scope.identity_incarnation,
            family.name(),
            id
        ],
        |row| row.get(0),
    )
    .optional()
    .map_err(Into::into)
}

fn current_read_address_known(
    tx: &Transaction<'_>,
    family: CurrentFamily,
    id: &str,
) -> Result<bool> {
    let (table, id_column) = current_read_table(family);
    let sql = format!(
        "SELECT EXISTS(SELECT 1 FROM {table} WHERE {id_column}=?1)
              OR EXISTS(
                   SELECT 1 FROM current_read_prune_tombstones
                    WHERE family=?2 AND record_id=?1
                 )"
    );
    Ok(tx.query_row(&sql, params![id, family.name()], |row| row.get(0))?)
}

fn persist_current_read_fact(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    family: CurrentFamily,
    id: &str,
    revision: i64,
    state: &str,
    content_digest: Option<&str>,
) -> Result<()> {
    let (table, id_column) = current_read_table(family);
    if state == "qualified" {
        let sql = format!(
            "UPDATE {table}
                SET current_read_identity_incarnation=?1,
                    current_read_revision=?2,
                    current_read_content_digest=?3
              WHERE agent_id=?4 AND {id_column}=?5"
        );
        ensure!(
            tx.execute(
                &sql,
                params![
                    scope.identity_incarnation,
                    revision,
                    content_digest,
                    scope.agent_id,
                    id
                ],
            )? == 1,
            "Current qualified body disappeared"
        );
        tx.execute(
            "DELETE FROM current_read_prune_tombstones
              WHERE agent_id=?1 AND identity_incarnation=?2 AND family=?3 AND record_id=?4",
            params![
                scope.agent_id,
                scope.identity_incarnation,
                family.name(),
                id
            ],
        )?;
    } else {
        tx.execute(
            "INSERT INTO current_read_prune_tombstones
                (agent_id,identity_incarnation,family,record_id,revision,qualification_state)
             VALUES(?1,?2,?3,?4,?5,?6)
             ON CONFLICT(agent_id,identity_incarnation,family,record_id)
             DO UPDATE SET revision=excluded.revision,
                           qualification_state=excluded.qualification_state",
            params![
                scope.agent_id,
                scope.identity_incarnation,
                family.name(),
                id,
                revision,
                state
            ],
        )?;
    }
    Ok(())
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
        let base_revision = current_read_revision_on(tx, scope)?;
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
        let original = if let Some(row) = rows.next()? {
            let owner = row.get_ref(0)?;
            let payload = row.get_ref(1)?.as_str()?;
            let qualified = owner.as_str().ok() == Some(scope.agent_id.as_str())
                && current_read_body_is_qualified(
                    tx,
                    family,
                    &scope.agent_id,
                    &id,
                    scope.identity_incarnation,
                    payload,
                )?;
            if qualified {
                OriginalAddress::MayWrite
            } else {
                OriginalAddress::Unprepared
            }
        } else {
            let state = current_read_tombstone_state(tx, scope, family, &id)?;
            if self.active && state.as_deref() == Some("unborn") {
                OriginalAddress::MayBirth
            } else if matches!(state.as_deref(), Some("unborn" | "absent")) {
                OriginalAddress::AbsentOnly
            } else if self.active && !current_read_address_known(tx, family, &id)? {
                OriginalAddress::MayBirth
            } else {
                OriginalAddress::Unprepared
            }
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
        let revision = self
            .base_revision
            .checked_add(1)
            .context("Current revision overflow")?;
        let mut touched = false;
        let mut queue_touched = false;
        let mut event_touched = false;
        visit(&mut |family, id| {
            touched = true;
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
            let mut statement = self.tx.prepare_cached(family.sql())?;
            let mut rows = statement.query([id])?;
            let mut body = None;
            let fact = match (slot.original, rows.next()?) {
                (OriginalAddress::MayWrite | OriginalAddress::MayBirth, Some(row)) => {
                    ensure!(
                        row.get_ref(0)?.as_str()? == self.scope.agent_id,
                        "Current actual owner differs"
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
                        content_digest: digest(payload),
                        _material: guard,
                        _address_material: self
                            .guards
                            .first()
                            .context("Current address material missing")?
                            .clone(),
                    }));
                    CurrentAddressFact::Qualified(digest(payload))
                }
                (OriginalAddress::MayBirth, None) => CurrentAddressFact::Unborn,
                (OriginalAddress::MayWrite | OriginalAddress::AbsentOnly, None) => {
                    CurrentAddressFact::Absent
                }
                _ => CurrentAddressFact::Unprepared,
            };
            let (state, hash) = match &fact {
                CurrentAddressFact::Qualified(hash) => ("qualified", Some(hash.as_str())),
                CurrentAddressFact::Unborn => ("unborn", None),
                CurrentAddressFact::Absent => ("absent", None),
                CurrentAddressFact::Unprepared => ("unprepared", None),
            };
            persist_current_read_fact(self.tx, &self.scope, family, id, revision, state, hash)?;
            slot.fact = Some(fact);
            slot.record = body;
            Ok(())
        })?;
        self.observed.retain(|_, slot| slot.fact.is_some());
        let revision = if touched {
            ensure!(
                current_read_revision_on(self.tx, &self.scope)? >= revision,
                "Current original revision changed"
            );
            revision
        } else {
            self.base_revision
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

pub(super) fn digest(payload: &str) -> String {
    format!("{:x}", Sha256::digest(payload.as_bytes()))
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
            self.scope == *scope
                && (self.revision == self.base_revision
                    || self.base_revision.checked_add(1) == Some(self.revision)),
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
                matches!(fact, CurrentAddressFact::Qualified(hash)
                    if hash == &record.content_digest)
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
        ensure!(
            self.addresses.values().all(|slot| match &slot.fact {
                Some(CurrentAddressFact::Qualified(hash)) =>
                    hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()),
                Some(
                    CurrentAddressFact::Unborn
                    | CurrentAddressFact::Absent
                    | CurrentAddressFact::Unprepared,
                ) => true,
                None => false,
            }),
            "Current ACK omitted a qualified digest"
        );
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
