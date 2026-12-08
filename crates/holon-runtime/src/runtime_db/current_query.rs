//! Complete selected Current membership, distinct from a sparse writer ACK.
use std::{collections::BTreeMap, sync::Arc};

use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension, Transaction};

use super::current_read_writes::{
    address_was_pruned, current_revision, CommittedEventRead, CurrentAddressFact, CurrentFamily,
    CurrentRecord, OwnedCurrentRecord,
};
use crate::runtime::{
    input_evidence_budget::InputEvidenceBudgetLedger, resident_input_evidence::InputEvidenceScope,
};

mod event_page;
#[cfg(any(test, feature = "http-test-support"))]
pub use event_page::append_qualified_event_for_fixture;
#[cfg(any(test, feature = "http-test-support"))]
pub(crate) use event_page::prepare_event_page;
#[cfg(test)]
mod source_fixture;
pub(crate) use event_page::prepare_event_page_with_scan;
pub use event_page::{EventPageScan, PreparedEventPage};
#[cfg(test)]
pub(crate) use source_fixture::remove_qualified_terminal_queue_for_fixture;

// Place the scope first so both finite history and live intervals can scan the
// same generation's sequence index; a restored copy of a pruned ID stays hidden.
const CURRENT_EVENT_SCOPE: &str = "agent_id=?1 AND identity_incarnation=?2
     AND NOT EXISTS(SELECT 1 FROM current_read_prune_tombstones p
                    WHERE p.family='event' AND p.record_id=audit_events.audit_event_id)";

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub(crate) struct CurrentSelection {
    pub queue_ids: std::collections::BTreeSet<String>,
    pub events_after: Option<u64>,
}

/// Counts are bounded metadata, never body qualification or JSON material.
pub(crate) fn summary_counts(
    connection: &rusqlite::Connection,
    agent_id: &str,
) -> Result<(usize, usize)> {
    let briefs = connection.query_row(
        "SELECT COUNT(*) FROM (SELECT 1 FROM briefs WHERE agent_id=?1 LIMIT 50)",
        [agent_id],
        |row| row.get(0),
    )?;
    let events = connection.query_row(
        "SELECT COUNT(*) FROM (SELECT 1 FROM audit_events WHERE agent_id=?1 LIMIT 100)",
        [agent_id],
        |row| row.get(0),
    )?;
    Ok((briefs, events))
}

/// Metadata only: these facts never grant Queue or Event body capabilities.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CurrentSchedulerMetadata {
    pub has_interrupted_replay: bool,
    pub has_queued_input: bool,
    pub latest_runtime_error: Option<chrono::DateTime<chrono::Utc>>,
    pub recent_brief_count: usize,
    pub recent_event_count: usize,
}

/// Error metadata from the scheduler's bounded Event window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SchedulerEventFacts {
    pub event_cursor: u64,
    pub latest_runtime_error: Option<chrono::DateTime<chrono::Utc>>,
}

/// Minimal Event facts from an original transaction, without Current bodies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CommittedSchedulerEventFacts {
    pub scope: InputEvidenceScope,
    pub facts: SchedulerEventFacts,
}

impl SchedulerEventFacts {
    pub(crate) fn read(connection: &rusqlite::Connection, agent_id: &str) -> Result<Self> {
        super::repositories::scheduler_event_facts_on(connection, agent_id)
    }
}

pub(crate) fn has_queued_input(tx: &Transaction<'_>, agent_id: &str) -> Result<bool> {
    Ok(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM queue_entries WHERE agent_id=?1 AND status='queued')",
        [agent_id],
        |row| row.get(0),
    )?)
}

pub(crate) fn pending_queue_count(connection: &Connection, agent_id: &str) -> Result<usize> {
    let mut query = connection.prepare_cached(
        "SELECT COUNT(*) FROM queue_entries WHERE agent_id=?1 AND status IN ('queued','interrupted')",
    )?;
    Ok(query.query_row([agent_id], |row| row.get(0))?)
}

pub(crate) fn queue_posture_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
) -> Result<crate::queue::QueuePostureFacts> {
    let mut query = tx.prepare_cached(
        "SELECT COUNT(*), COALESCE(MAX(status='queued'),0), COALESCE(MAX(status='interrupted'),0)
         FROM queue_entries WHERE agent_id=?1 AND status IN ('queued','interrupted')",
    )?;
    Ok(query.query_row([agent_id], |row| {
        Ok(crate::queue::QueuePostureFacts {
            pending: row.get(0)?,
            has_queued: row.get(1)?,
            has_interrupted: row.get(2)?,
        })
    })?)
}

pub(crate) fn scheduler_metadata(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
) -> Result<CurrentSchedulerMetadata> {
    scheduler_metadata_with_facts(tx, scope, None, None)
}

fn scheduler_metadata_with_facts(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    queue: Option<crate::queue::QueuePostureFacts>,
    events: Option<SchedulerEventFacts>,
) -> Result<CurrentSchedulerMetadata> {
    let (has_queued, has_interrupted) = match queue {
        Some(queue) => (queue.has_queued, queue.has_interrupted),
        None => tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM queue_entries WHERE agent_id=?1 AND status='queued'),
                    EXISTS(SELECT 1 FROM queue_entries WHERE agent_id=?1 AND status='interrupted')",
            [&scope.agent_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?,
    };
    let events = match events {
        Some(events) => events,
        None => SchedulerEventFacts::read(tx, &scope.agent_id)?,
    };
    let (recent_brief_count, recent_event_count) = summary_counts(tx, &scope.agent_id)?;
    Ok(CurrentSchedulerMetadata {
        has_interrupted_replay: has_interrupted,
        has_queued_input: has_queued,
        latest_runtime_error: events.latest_runtime_error,
        recent_brief_count,
        recent_event_count,
    })
}

impl CurrentSelection {
    pub(crate) fn covers(&self, other: &Self) -> bool {
        other.queue_ids.is_subset(&self.queue_ids)
            && other
                .events_after
                .is_none_or(|after| self.events_after.is_some_and(|base| base <= after))
    }
}

#[derive(Debug)]
pub(crate) struct CurrentQuery {
    pub scope: InputEvidenceScope,
    pub revision: u64,
    pub event_cursor: u64,
    pub selection: CurrentSelection,
    pub identity: Arc<crate::types::AgentIdentityRecord>,
    pub scheduler: CurrentSchedulerMetadata,
    queue: BTreeMap<String, Option<Arc<OwnedCurrentRecord>>>,
    events: BTreeMap<u64, Arc<OwnedCurrentRecord>>,
    ledger: InputEvidenceBudgetLedger,
}

/// Frozen under the mutation owner before business SQL. It owns no Root.
#[derive(Debug)]
pub(crate) struct CurrentQuerySource {
    pub baseline: Arc<CurrentQuery>,
    pub selection: Arc<CurrentSelection>,
    pub owner_epoch: u64,
    pub roles: crate::runtime::current_queries::CurrentRoles,
}

#[derive(Debug)]
pub(crate) struct CurrentQueryPublication {
    pub baseline: Arc<CurrentQuery>,
    pub next: Arc<CurrentQuery>,
}

#[derive(Debug)]
pub(crate) struct CapturedCurrent {
    pub event_cursor: u64,
    pub events: Vec<Arc<OwnedCurrentRecord>>,
    _queue: Vec<Option<Arc<OwnedCurrentRecord>>>,
}

impl CapturedCurrent {
    pub(crate) fn events(&self) -> impl DoubleEndedIterator<Item = &crate::types::AuditEvent> {
        self.events.iter().map(|body| match body.record() {
            CurrentRecord::Event(event) => &**event,
            _ => unreachable!("Current Event membership has a different family"),
        })
    }
}

impl CurrentQuery {
    pub(crate) fn queue_record(&self, id: &str) -> Result<Option<&Arc<OwnedCurrentRecord>>> {
        self.queue
            .get(id)
            .map(Option::as_ref)
            .context("Current Queue membership needs preparation")
    }

    pub(crate) fn validate_binding(
        &self,
        scope: &InputEvidenceScope,
        ledger: &InputEvidenceBudgetLedger,
    ) -> Result<()> {
        ensure!(
            self.scope == *scope && self.ledger.same_ledger(ledger),
            "Current query scope or ledger differs"
        );
        Ok(())
    }

    pub(crate) fn capture(
        &self,
        selection: &CurrentSelection,
        ledger: &InputEvidenceBudgetLedger,
    ) -> Result<CapturedCurrent> {
        self.validate_binding(&self.scope, ledger)?;
        ensure!(
            self.selection.covers(selection)
                && selection
                    .events_after
                    .is_none_or(|after| after <= self.event_cursor),
            "Current query needs preparation"
        );
        let events = self
            .events
            .iter()
            .filter(|(seq, _)| selection.events_after.is_some_and(|after| **seq > after))
            .map(|(_, body)| body.clone())
            .collect();
        let queue = selection
            .queue_ids
            .iter()
            .map(|id| {
                self.queue
                    .get(id)
                    .cloned()
                    .context("Current Queue membership needs preparation")
            })
            .collect::<Result<_>>()?;
        Ok(CapturedCurrent {
            event_cursor: self.event_cursor,
            events,
            _queue: queue,
        })
    }
}

impl CurrentQuerySource {
    pub(in crate::runtime_db) fn validate_tx(
        &self,
        tx: &Transaction<'_>,
        scope: &InputEvidenceScope,
        revision: u64,
        ledger: &InputEvidenceBudgetLedger,
    ) -> Result<()> {
        self.roles
            .validate(scope, self.owner_epoch, &self.selection)?;
        self.baseline.validate_binding(scope, self.roles.ledger())?;
        self.baseline.validate_binding(scope, ledger)?;
        ensure!(
            revision == self.baseline.revision
                && self.baseline.selection.covers(&self.selection)
                && event_cursor(tx, scope)? == self.baseline.event_cursor
                && scheduler_metadata(tx, scope)? == self.baseline.scheduler,
            "Current writer query baseline needs preparation"
        );
        // No body decode or new authority. Revalidate the exact selection and
        // the canonical revisions that backed its accepted bodies.
        if let Some(after) = self.selection.events_after {
            let count: usize = tx.query_row(
                &format!("SELECT COUNT(*) FROM audit_events WHERE {CURRENT_EVENT_SCOPE} AND event_seq>?3 AND event_seq<=?4"),
                params![scope.agent_id, scope.identity_incarnation, after, self.baseline.event_cursor], |row| row.get(0),
            )?;
            ensure!(
                count
                    == self
                        .baseline
                        .events
                        .range((std::ops::Bound::Excluded(after), std::ops::Bound::Unbounded))
                        .count(),
                "Current Event interval changed outside its original writers"
            );
            for body in self.baseline.events.values().filter(|body| {
                matches!(body.record(), CurrentRecord::Event(event) if event.event_seq > after)
            }) {
                validate_body(tx, scope, CurrentFamily::Event, body)?;
            }
        }
        for id in &self.selection.queue_ids {
            match self
                .baseline
                .queue
                .get(id)
                .context("Current Queue source needs preparation")?
            {
                Some(body) => validate_body(tx, scope, CurrentFamily::Queue, body)?,
                None => {
                    if !address_was_pruned(tx, CurrentFamily::Queue, id)? {
                        ensure!(
                            !tx.query_row(
                                "SELECT EXISTS(SELECT 1 FROM queue_entries WHERE message_id=?1)",
                                [id],
                                |row| row.get::<_, bool>(0)
                            )?,
                            "Current absent Queue address changed"
                        );
                    }
                }
            }
        }
        Ok(())
    }

    pub(in crate::runtime_db) fn finish(
        &self,
        tx: &Transaction<'_>,
        writes: &super::current_read_writes::CommittedCurrentWrites,
    ) -> Result<CurrentQueryPublication> {
        let mut queue = BTreeMap::new();
        for id in &self.selection.queue_ids {
            let body = match writes.outcome(CurrentFamily::Queue, id) {
                Some((CurrentAddressFact::Qualified(_), Some(body))) => Some(body.clone()),
                Some((CurrentAddressFact::Unborn | CurrentAddressFact::Absent, None)) => None,
                Some(_) => anyhow::bail!("Current Queue writer needs preparation"),
                None => self
                    .baseline
                    .queue
                    .get(id)
                    .cloned()
                    .context("Current Queue source needs preparation")?,
            };
            queue.insert(id.clone(), body);
        }
        let cursor = event_cursor(tx, &writes.scope)?;
        let mut events = BTreeMap::new();
        if let Some(after) = self.selection.events_after {
            for (seq, body) in &self.baseline.events {
                if *seq > after {
                    events.insert(*seq, body.clone());
                }
            }
            for body in writes.records() {
                if let CurrentRecord::Event(event) = body.record() {
                    if event.event_seq > after {
                        events.insert(event.event_seq, body.clone());
                    }
                }
            }
            // Sparse ACKs do not prove that all inserted rows were returned.
            let actual: usize = tx.query_row(
                "SELECT COUNT(*) FROM audit_events WHERE agent_id=?1 AND event_seq>?2 AND event_seq<=?3",
                params![writes.scope.agent_id, after, cursor], |row| row.get(0),
            )?;
            ensure!(
                actual == events.len(),
                "Current Event ACK omitted selected membership: canonical={actual}, selected={}, after={after}, cursor={cursor}",
                events.len()
            );
            for body in events.values() {
                let CurrentRecord::Event(event) = body.record() else {
                    unreachable!()
                };
                ensure!(
                    !writes
                        .outcome(CurrentFamily::Event, &event.id)
                        .is_some_and(|(fact, _)| {
                            !matches!(fact, CurrentAddressFact::Qualified(_))
                        }),
                    "Current Event writer invalidated selected membership"
                );
            }
        }
        let next = Arc::new(CurrentQuery {
            scope: self.baseline.scope.clone(),
            revision: writes.revision,
            event_cursor: cursor,
            selection: self.selection.as_ref().clone(),
            identity: self.baseline.identity.clone(),
            scheduler: scheduler_metadata_with_facts(
                tx,
                &writes.scope,
                writes.queue_posture,
                writes.scheduler_events,
            )?,
            queue,
            events,
            ledger: self.roles.ledger().clone(),
        });
        Ok(CurrentQueryPublication {
            baseline: self.baseline.clone(),
            next,
        })
    }
}

fn validate_body(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    family: CurrentFamily,
    body: &OwnedCurrentRecord,
) -> Result<()> {
    let id = match body.record() {
        CurrentRecord::Queue(queue) => &queue.message_id,
        CurrentRecord::Event(event) => &event.id,
    };
    let mut statement = tx.prepare_cached(family.sql())?;
    let mut rows = statement.query([id])?;
    let row = rows.next()?.context("Current accepted body was removed")?;
    let revision = body.revision.context("Current body has no live revision")?;
    ensure!(
        row.get_ref(0)?.as_str()? == scope.agent_id
            && row.get::<_, Option<u64>>(2)? == Some(scope.identity_incarnation)
            && row.get::<_, Option<i64>>(3)? == Some(revision)
            && !address_was_pruned(tx, family, id)?,
        "Current accepted body changed outside its original writer"
    );
    Ok(())
}

pub(crate) fn event_cursor(tx: &Transaction<'_>, scope: &InputEvidenceScope) -> Result<u64> {
    Ok(tx.query_row(
        &format!("SELECT COALESCE(MAX(event_seq),0) FROM audit_events WHERE {CURRENT_EVENT_SCOPE}"),
        params![scope.agent_id, scope.identity_incarnation],
        |row| row.get(0),
    )?)
}

/// Explicit read-TX preparation. Never called from a pure capture.
pub(crate) fn prepare(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    selection: Option<&CurrentSelection>,
    ledger: &InputEvidenceBudgetLedger,
    limits: (usize, usize),
) -> Result<Arc<CurrentQuery>> {
    prepare_inner(tx, scope, selection, ledger, limits, None)
}

pub(crate) fn prepare_with_scope_read(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    selection: Option<&CurrentSelection>,
    ledger: &InputEvidenceBudgetLedger,
    limits: (usize, usize),
    scope_read: &super::context_inputs::ContextScopeRead<'_>,
) -> Result<Arc<CurrentQuery>> {
    prepare_inner(tx, scope, selection, ledger, limits, Some(scope_read))
}

fn prepare_inner(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    selection: Option<&CurrentSelection>,
    ledger: &InputEvidenceBudgetLedger,
    _limits: (usize, usize),
    scope_read: Option<&super::context_inputs::ContextScopeRead<'_>>,
) -> Result<Arc<CurrentQuery>> {
    let mut timer = crate::diagnostics::attribution::CURRENT_QUERY_PREPARE.start();
    let active = tx.query_row(
        "SELECT status='active' AND json_extract(payload_json,'$.agent_id')=?1 AND CASE WHEN json_type(payload_json,'$.incarnation') IS NULL THEN 1 WHEN json_type(payload_json,'$.incarnation')='integer' THEN json_extract(payload_json,'$.incarnation') END=?2 AND json_extract(payload_json,'$.status')=status FROM agent_identities WHERE agent_id=?1",
        params![scope.agent_id, scope.identity_incarnation], |row| row.get::<_, bool>(0),
    ).optional()?.unwrap_or(false);
    ensure!(active, "Current query requires an active exact identity");
    let identity = if let Some(scope_read) = scope_read {
        scope_read.validate(tx, scope)?;
        let identity = scope_read
            .facts()
            .identity
            .as_ref()
            .context("Current identity is absent")?;
        Arc::new(identity.clone())
    } else {
        Arc::new(
            super::context_inputs::ContextDurableRead::new(tx, &scope.agent_id)
                .identity_fact()?
                .context("Current identity is absent")?,
        )
    };
    ensure!(
        identity.agent_id == scope.agent_id
            && identity.incarnation == scope.identity_incarnation
            && identity.status == crate::types::AgentRegistryStatus::Active,
        "Current identity differs"
    );
    let cursor = event_cursor(tx, scope)?;
    let baseline = CurrentSelection {
        events_after: Some(cursor),
        ..Default::default()
    };
    let selection = selection.unwrap_or(&baseline);
    ensure!(
        selection.events_after.is_none_or(|after| after <= cursor),
        "Current query frontier is not prepared"
    );
    let revision = u64::try_from(current_revision(tx, scope)?)?;
    let mut queue = BTreeMap::new();
    for id in &selection.queue_ids {
        queue.insert(
            id.clone(),
            load_body(tx, scope, ledger, CurrentFamily::Queue, id)?,
        );
    }
    let mut events = BTreeMap::new();
    if let Some(after) = selection.events_after {
        let mut statement = tx.prepare(&format!(
            "SELECT audit_event_id,event_seq FROM audit_events WHERE {CURRENT_EVENT_SCOPE} AND event_seq>?3 AND event_seq<=?4 ORDER BY event_seq",
        ))?;
        let mut rows = statement.query(params![
            scope.agent_id,
            scope.identity_incarnation,
            after,
            cursor
        ])?;
        while let Some(row) = rows.next()? {
            let id = row.get_ref(0)?.as_str()?;
            let seq: u64 = row.get(1)?;
            let body = load_body(tx, scope, ledger, CurrentFamily::Event, id)?
                .context("Current Event body is absent")?;
            ensure!(
                matches!(body.record(), CurrentRecord::Event(event) if event.event_seq == seq),
                "Current Event sequence differs from its original body"
            );
            events.insert(seq, body);
        }
    }
    timer.rows(events.len().saturating_add(queue.len()));
    Ok(Arc::new(CurrentQuery {
        scope: scope.clone(),
        revision,
        event_cursor: cursor,
        selection: CurrentSelection {
            queue_ids: selection.queue_ids.clone(),
            events_after: Some(selection.events_after.unwrap_or(cursor)),
        },
        identity,
        scheduler: scheduler_metadata(tx, scope)?,
        queue,
        events,
        ledger: ledger.clone(),
    }))
}

/// Reattach live read capabilities to exact Events from a committed Tool receipt.
pub(crate) fn restore_tool_result_event_reads_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    ledger: &InputEvidenceBudgetLedger,
    _limits: (usize, usize),
    events: &mut [super::transitions::AuditEventAck],
) -> Result<()> {
    if events.is_empty() {
        return Ok(());
    }
    for event in events {
        let body = load_body(tx, scope, ledger, CurrentFamily::Event, &event.id)?
            .context("committed tool result Event is absent")?;
        let read = CommittedEventRead(body);
        ensure!(
            read.event() == &**event,
            "committed tool result Event differs from its receipt"
        );
        event.set_current_record(Some(read));
    }
    Ok(())
}

fn load_body(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    ledger: &InputEvidenceBudgetLedger,
    family: CurrentFamily,
    id: &str,
) -> Result<Option<Arc<OwnedCurrentRecord>>> {
    if address_was_pruned(tx, family, id)? {
        return Ok(None);
    }
    let mut statement = tx.prepare_cached(family.sql())?;
    let mut rows = statement.query([id])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let payload = row.get_ref(1)?.as_str()?;
    ensure!(
        row.get_ref(0)?.as_str()? == scope.agent_id,
        "Current body owner differs"
    );
    let revision = row
        .get::<_, Option<i64>>(3)?
        .filter(|&revision| revision > 0)
        .context("Current body needs original writer preparation")?;
    ensure!(
        row.get::<_, Option<u64>>(2)? == Some(scope.identity_incarnation),
        "Current body generation differs"
    );
    decode_body(scope, ledger, family, id, payload, Some(revision), None).map(Some)
}

// Shared decoding, not read authority. Live callers validate qualification
// first; finite history selects committed rows by exact owner.
fn decode_body(
    scope: &InputEvidenceScope,
    ledger: &InputEvidenceBudgetLedger,
    family: CurrentFamily,
    id: &str,
    payload: &str,
    revision: Option<i64>,
    costs: Option<&mut event_page::EventPageCosts>,
) -> Result<Arc<OwnedCurrentRecord>> {
    let record = match family {
        CurrentFamily::Queue => {
            let queue: crate::types::QueueEntryRecord = serde_json::from_str(payload)?;
            ensure!(
                queue.message_id == id && queue.agent_id == scope.agent_id,
                "Current Queue body address differs"
            );
            CurrentRecord::Queue(queue)
        }
        CurrentFamily::Event => {
            let started = std::time::Instant::now();
            let event: crate::types::AuditEvent = serde_json::from_str(payload)?;
            if let Some(costs) = costs {
                costs.decode += started.elapsed();
            }
            ensure!(event.id == id, "Current Event body address differs");
            CurrentRecord::Event(super::transitions::AuditEventAck::new(event)?)
        }
    };
    Ok(Arc::new(OwnedCurrentRecord {
        record,
        revision,
        scope: scope.clone(),
        ledger: ledger.clone(),
    }))
}
