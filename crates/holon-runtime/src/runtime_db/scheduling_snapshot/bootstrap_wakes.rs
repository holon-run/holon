//! A finite first-Wake capability for the original cold normalization actor.
use super::*;
use crate::runtime_db::input_evidence_snapshot::require_existing_owned_input_evidence_tx;
use crate::types::{MessageEnvelope, MessageKind, MessageOrigin, QueueEntryStatus, TimerStatus};

pub(crate) struct BootstrapWakeMaterial<'tx, 'conn> {
    tx: &'tx Transaction<'conn>,
    scope: InputEvidenceScope,
    request: SchedulingDomainLoadRequest,
    ledger: InputEvidenceBudgetLedger,
}
pub(crate) struct BootstrapWakeCleanup<'tx, 'conn> {
    existing: ExistingSchedulingMaintenanceProof<'tx, 'conn>,
    new_wakes: BTreeMap<SchedulingKey, (SchedulingWakeFact, MessageEnvelope)>,
    request: SchedulingDomainLoadRequest,
}
fn load_request(ledger: &InputEvidenceBudgetLedger) -> Result<SchedulingDomainLoadRequest> {
    let limits = ledger.limits();
    Ok(SchedulingDomainLoadRequest {
        capture: SchedulingCaptureRequest::current(),
        record_limit: usize::try_from(limits.record_limit)?.min(MAX_RECORDS),
        byte_limit: usize::try_from(
            limits
                .history_per_agent_bytes
                .checked_add(limits.pending_per_agent_bytes)
                .context("bootstrap Scheduling limit overflow")?,
        )?
        .min(MAX_BYTES),
    })
}
pub(crate) fn prepare_bootstrap_wake_normalization_tx<'tx, 'conn>(
    tx: &'tx Transaction<'conn>,
    scope: &InputEvidenceScope,
    ledger: &InputEvidenceBudgetLedger,
) -> Result<BootstrapWakeMaterial<'tx, 'conn>> {
    let material = prepare_selected_wake_normalization_tx(tx, scope, ledger)?;
    prepare_pending_terminal_sources_tx(tx, scope)?;
    Ok(material)
}

pub(crate) fn prepare_selected_wake_normalization_tx<'tx, 'conn>(
    tx: &'tx Transaction<'conn>,
    scope: &InputEvidenceScope,
    ledger: &InputEvidenceBudgetLedger,
) -> Result<BootstrapWakeMaterial<'tx, 'conn>> {
    let request = load_request(ledger)?;
    loader::scope_identity(
        tx,
        scope,
        crate::runtime::versioned_domain::ScopeLiveness::ActiveOnly,
    )?
    .context(SchedulingSnapshotError::RetiredScope)?;
    // Preserve the original logical pending gate before native JSON parsing.
    crate::runtime_db::bootstrap_inputs::pending_metadata_tx(tx, scope, ledger)?;
    Ok(BootstrapWakeMaterial {
        tx,
        scope: scope.clone(),
        request,
        ledger: ledger.clone(),
    })
}
fn prepare_pending_terminal_sources_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
) -> Result<()> {
    let sources = repositories::PENDING_TERMINAL_TIMER_WAKE_SOURCES;
    let sql = format!(
        "SELECT q.message_id, m.evidence_id
         FROM {sources} AND t.agent_id = ?1
         ORDER BY w.timer_id, w.message_id"
    );
    let mut statement = tx.prepare(&sql)?;
    let mut rows = statement.query([&scope.agent_id])?;
    while let Some(row) = rows.next()? {
        let message_id = row.get_ref(0)?.as_str()?;
        ensure!(
            row.get_ref(1)?.as_str()? == message_id,
            "bootstrap terminal Message evidence ID differs"
        );
        require_existing_owned_input_evidence_tx(
            tx,
            scope,
            &InputEvidenceKey::new(InputEvidenceFamily::Message, message_id),
        )?;
    }
    Ok(())
}
fn validate_source(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    message: &MessageEnvelope,
) -> Result<()> {
    ensure!(
        message.agent_id == scope.agent_id
            && message.kind == MessageKind::TimerTick
            && message.message_seq.is_some_and(|n| n > 0),
        "new bootstrap Wake lacks actual TimerTick source"
    );
    let (owner, seq, raw): (String, u64, String) = tx.query_row(
        "SELECT agent_id,message_seq,payload_json FROM messages WHERE message_id=?1",
        [&message.id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let actual = repositories::decode_message_payload(&raw)?;
    ensure!(
        owner == scope.agent_id && Some(seq) == message.message_seq && actual == *message,
        "bootstrap Wake source differs from canonical Message"
    );
    require_existing_owned_input_evidence_tx(
        tx,
        scope,
        &InputEvidenceKey::new(InputEvidenceFamily::Message, &message.id),
    )
}
impl<'tx, 'conn> BootstrapWakeMaterial<'tx, 'conn> {
    pub(in crate::runtime_db) fn observe_inputs_tx(
        self,
        tx: &'tx Transaction<'conn>,
        input: &repositories::TimerWakeNormalizationInput,
    ) -> Result<BootstrapWakeCleanup<'tx, 'conn>> {
        ensure!(
            std::ptr::eq(tx, self.tx),
            "bootstrap Wake selection crossed transaction"
        );
        let mut existing_keys = BTreeSet::new();
        let mut possible_new = BTreeMap::new();

        for (timer, message, _) in &input.pending_wakes {
            existing_keys.insert(SchedulingKey::new(SchedulingFamily::Timer, timer));
            existing_keys.insert(SchedulingKey::wake(timer, message));
        }
        for (entry, message) in &input.live_messages {
            let MessageOrigin::Timer { timer_id } = &message.origin else {
                continue;
            };
            ensure!(
                entry.agent_id == self.scope.agent_id
                    && message.agent_id == self.scope.agent_id
                    && entry.message_id == message.id
                    && matches!(
                        entry.status,
                        QueueEntryStatus::Queued | QueueEntryStatus::Interrupted
                    ),
                "bootstrap Wake queue/source scope differs"
            );
            let key = SchedulingKey::new(SchedulingFamily::Timer, timer_id);
            let Some(timer) = stored::read_stored(tx, &key, &self.scope.agent_id)? else {
                continue;
            };
            existing_keys.insert(key);
            let wake_key = SchedulingKey::wake(timer_id, &message.id);
            if stored::exists_global(tx, &wake_key)? {
                existing_keys.insert(wake_key);
                continue;
            }
            let CanonicalSchedulingFact::Timer(timer) = timer.fact else {
                unreachable!()
            };
            if !matches!(
                timer.status,
                TimerStatus::Active | TimerStatus::Paused | TimerStatus::Completed
            ) {
                continue;
            }
            validate_source(tx, &self.scope, message)?;
            let (owner,id,status,raw):(String,String,String,String)=tx.query_row("SELECT agent_id,message_id,status,payload_json FROM queue_entries WHERE message_id=?1",[&message.id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))?;
            ensure!(
                owner == self.scope.agent_id
                    && id == message.id
                    && matches!(status.as_str(), "queued" | "interrupted")
                    && repositories::decode_queue_entry_payload(&raw)? == *entry,
                "bootstrap Wake queue changed before preparation"
            );
            let fire_count = message
                .metadata
                .as_ref()
                .and_then(|m| m.get("timer_fire_count"))
                .and_then(serde_json::Value::as_u64)
                .unwrap_or_else(|| timer.fire_count.max(1));
            let at = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(
                entry.created_at.timestamp_millis(),
            )
            .context("bootstrap Wake timestamp outside canonical range")?;
            let expected = SchedulingWakeFact {
                agent_id: self.scope.agent_id.clone(),
                timer_id: timer_id.clone(),
                message_id: message.id.clone(),
                fire_count,
                status: SchedulingWakeStatus::Pending,
                created_at: at,
                updated_at: at,
                incorporated_at: None,
                cancelled_at: None,
            };
            possible_new.insert(wake_key, (expected, message.clone()));
        }
        if !possible_new.is_empty() {
            ensure_sealed_tx(tx, &self.scope)?;
            let revision = loader::current(tx, &self.scope)?.map_or(1, |c| c.revision);
            for key in possible_new.keys() {
                let (timer, _) = key.wake_pair()?;
                let timer_key = SchedulingKey::new(SchedulingFamily::Timer, timer);
                ensure!(
                    matches!(ownership::ownership(tx, &self.scope, &timer_key)?,
                    ownership::Ownership::Published(r) if r <= revision),
                    SchedulingSnapshotError::NeedsPreparation(timer_key)
                );
                ensure!(
                    ownership::ownership(tx, &self.scope, key)? == ownership::Ownership::Missing,
                    "bootstrap cannot reuse a pruned or foreign Scheduling Wake"
                );
            }
        }
        let existing = prepare_existing_scheduling_maintenance_tx(
            tx,
            &self.scope,
            &existing_keys,
            &self.request,
            &self.ledger,
        )?;
        for key in possible_new.keys() {
            let (timer, _) = key.wake_pair()?;
            ensure!(
                existing
                    .inner
                    .before
                    .get(&SchedulingKey::new(SchedulingFamily::Timer, &timer))
                    .is_some_and(Option::is_some),
                SchedulingSnapshotError::NeedsPreparation(SchedulingKey::new(
                    SchedulingFamily::Timer,
                    timer
                ))
            );
        }
        Ok(BootstrapWakeCleanup {
            existing,
            new_wakes: possible_new,
            request: self.request,
        })
    }
}
impl BootstrapWakeCleanup<'_, '_> {
    pub(crate) fn finish_tx(
        mut self,
        tx: &Transaction<'_>,
        actual_pairs: &BTreeSet<(String, String)>,
    ) -> Result<SchedulingMaintenanceAck> {
        let actual = actual_pairs
            .iter()
            .map(|(timer, message)| SchedulingKey::wake(timer, message))
            .collect::<BTreeSet<_>>();
        ensure!(
            actual
                .iter()
                .all(|key| self.existing.targets.contains_key(key)
                    || self.new_wakes.contains_key(key)),
            "bootstrap Wake actual footprint exceeds closed preparation"
        );
        let existing_actual = actual
            .iter()
            .filter(|key| self.existing.targets.contains_key(*key))
            .cloned()
            .collect();
        let ValidatedMaintenance {
            mut selected,
            mut changed,
            current,
            reactivated,
            republish,
            ..
        } = validate_actual(
            tx,
            &mut self.existing,
            &existing_actual,
            &self.request,
            false,
        )?;
        let mut first_wakes = BTreeSet::new();
        for (key, (expected, source)) in &self.new_wakes {
            let value = stored::read_stored(tx, key, &self.existing.inner.scope.agent_id)?;
            ensure!(
                value.is_none() || actual.contains(key),
                "bootstrap inserted an undeclared new Wake"
            );
            let Some(value) = value else {
                continue;
            };
            ensure!(
                matches!(&value.fact,CanonicalSchedulingFact::TimerWake(actual) if actual==expected),
                "bootstrap new Wake differs from its frozen Timer/Message source"
            );
            validate_source(tx, &self.existing.inner.scope, source)?;
            first_wakes.insert(key.clone());
            selected.insert(key.clone());
            changed = true;
        }
        let revision = self
            .existing
            .inner
            .base_revision
            .checked_add(u64::from(changed))
            .context("bootstrap Wake revision overflow")?;
        for key in republish.iter().chain(&first_wakes) {
            ownership::publish_owned(tx, &self.existing.inner.scope, key, revision)?;
        }
        let invalidation = if changed {
            invalidate_coverage_tx(
                tx,
                &self.existing.inner.scope,
                current,
                revision,
                reactivated,
                first_wakes,
                &BTreeSet::new(),
            )?;
            Some(SchedulingScopeInvalidation {
                base_revision: self.existing.inner.base_revision,
                revision,
            })
        } else {
            None
        };
        Ok(SchedulingMaintenanceAck {
            _scope: self.existing.inner.scope.clone(),
            qualified_actual_keys: selected,
            invalidation,
        })
    }

    /// Read-only proof that `scheduling_domain_current` already exists at a
    /// matching revision and zero target or live-frontier scheduling drift
    /// requires a write transaction.
    pub(crate) fn finish_noop_probe_tx(
        mut self,
        tx: &Transaction<'_>,
    ) -> Result<Option<SchedulingMaintenanceAck>> {
        if !self.new_wakes.is_empty() || !self.existing.inner.had_coverage {
            return Ok(None);
        }
        if self
            .existing
            .targets
            .values()
            .any(|target| !target.was_published)
        {
            return Ok(None);
        }
        ensure_sealed_tx(tx, &self.existing.inner.scope)?;
        let empty = BTreeSet::new();
        let ValidatedMaintenance {
            selected,
            changed,
            current,
            reactivated,
            pruned,
            republish,
        } = validate_actual(tx, &mut self.existing, &empty, &self.request, false)?;
        let Some(current) = current else {
            return Ok(None);
        };
        if changed
            || !selected.is_empty()
            || !reactivated.is_empty()
            || !pruned.is_empty()
            || !republish.is_empty()
            || current.revision != self.existing.inner.base_revision
            || loader::unpublished_history(&current)
        {
            return Ok(None);
        }
        for key in self.existing.targets.keys() {
            match ownership::ownership(tx, &self.existing.inner.scope, key)? {
                ownership::Ownership::Published(member_revision)
                    if member_revision <= current.revision => {}
                _ => return Ok(None),
            }
        }
        for (family, complete, published_set) in [
            (
                SchedulingFamily::Timer,
                current.active_timers_complete,
                &current.active_timers,
            ),
            (
                SchedulingFamily::TimerWake,
                current.pending_wakes_complete,
                &current.pending_wakes,
            ),
            (
                SchedulingFamily::ExternalTrigger,
                current.active_triggers_complete,
                &current.active_triggers,
            ),
        ] {
            for key in loader::live_ids(tx, &self.existing.inner.scope, family)? {
                match ownership::ownership(tx, &self.existing.inner.scope, &key)? {
                    ownership::Ownership::Published(member_revision)
                        if member_revision <= current.revision
                            && (!complete || published_set.contains(&key)) => {}
                    ownership::Ownership::Pruned | ownership::Ownership::Foreign => {}
                    _ => return Ok(None),
                }
            }
        }
        Ok(Some(SchedulingMaintenanceAck {
            _scope: self.existing.inner.scope.clone(),
            qualified_actual_keys: BTreeSet::new(),
            invalidation: None,
        }))
    }
}

#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
#[path = "bootstrap_wake_tests.rs"]
mod tests;
