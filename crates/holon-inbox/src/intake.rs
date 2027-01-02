use crate::{bindings::scoped_binding, waits::match_arrival, wake::advance_gate, *};
use rusqlite::{params, OptionalExtension};
use sha2::{Digest, Sha256};

struct ExpectedBinding<'a> {
    checkpoint: Option<Option<&'a str>>,
    config: &'a serde_json::Value,
    stale_error: &'static str,
}

impl InboxStore {
    /// Local health events must not advance source progress or match a wait
    /// on that source. Recheck the source in the same transaction as intake.
    pub fn ingest_mcp_outage_if_current(
        &mut self,
        scope: BindingScope<'_>,
        expected_config: &serde_json::Value,
        incident_id: &str,
        now: DateTime<Utc>,
    ) -> Result<Option<Receipt>> {
        let limits = self.config.clone();
        let tx = self.write()?;
        let Some(source) = bindings::binding_by_id(&tx, scope.binding_id)? else {
            return Ok(None);
        };
        if source.spec.owner_agent_id != scope.owner_agent_id
            || source.generation != scope.generation
            || source.spec.kind != BindingKind::McpSubscription
            || source.spec.status != BindingStatus::Degraded
            || &source.spec.config != expected_config
        {
            return Ok(None);
        }
        let local_id = format!("local:mcp-health:{}", scope.owner_agent_id);
        tx.execute(
            "INSERT INTO inbox_bindings
             (binding_id,owner_agent_id,kind,notify_policy,quiet_window_ms,max_hold_ms,
              status,config_json,created_at,updated_at)
             VALUES (?1,?2,'external_trigger','coalesced',?3,?4,'active','{}',?5,?5)
             ON CONFLICT(binding_id) DO UPDATE SET
                quiet_window_ms=excluded.quiet_window_ms,max_hold_ms=excluded.max_hold_ms,
                updated_at=excluded.updated_at
             WHERE owner_agent_id=excluded.owner_agent_id AND kind=excluded.kind AND status='active'",
            params![
                local_id,
                scope.owner_agent_id,
                source.spec.quiet_window_ms,
                source.spec.max_hold_ms,
                stamp(now)
            ],
        )?;
        let local = bindings::binding_by_id(&tx, &local_id)?.ok_or(InboxError::BindingNotFound)?;
        if local.spec.kind != BindingKind::ExternalTrigger
            || local.spec.owner_agent_id != scope.owner_agent_id
            || local.spec.status != BindingStatus::Active
        {
            return Ok(None);
        }
        let summary = format!(
            "Subscription {} is still unavailable after automatic recovery. Run holon inbox sub doctor.",
            scope.binding_id
        );
        let event = IncomingEvent {
            external_event_id: Some(incident_id),
            business_keys: BusinessKeys::default(),
            source: "holon.inbox",
            event_name: "mcp.subscription.unavailable",
            subject: None,
            group_key: None,
            wake_class: if source.spec.notify_policy == NotifyPolicy::Quiet {
                WakeClass::RecordOnly
            } else {
                WakeClass::Windowed
            },
            summary: &summary,
            provenance: &serde_json::json!({"origin":"local_subscription_health"}),
            occurred_at: now,
            payload: None,
        };
        let receipt = ingest_one(&tx, &limits, &local, event, false, now)?;
        tx.commit()?;
        Ok(Some(receipt))
    }

    pub fn ingest(
        &mut self,
        scope: BindingScope<'_>,
        event: IncomingEvent<'_>,
        now: DateTime<Utc>,
    ) -> Result<Receipt> {
        let mut receipts = self.ingest_batch(scope, &[event], BatchProgress::default(), now)?;
        Ok(receipts.remove(0))
    }

    /// Atomically commit a single binding's page and polling progress. A
    /// rejected page leaves only any applicable health/quarantine evidence.
    pub fn ingest_batch(
        &mut self,
        scope: BindingScope<'_>,
        events: &[IncomingEvent<'_>],
        progress: BatchProgress<'_>,
        now: DateTime<Utc>,
    ) -> Result<Vec<Receipt>> {
        self.ingest_batch_inner(
            scope,
            events,
            progress.remote_checkpoint.map(Some),
            progress.gap_detected,
            false,
            None,
            now,
        )
    }

    /// Atomically transition an `opening` (or recover a `degraded`) binding to
    /// `active` while committing its initial page and remote checkpoint in one
    /// SQLite transaction.
    pub fn activate_and_ingest_batch(
        &mut self,
        scope: BindingScope<'_>,
        events: &[IncomingEvent<'_>],
        progress: BatchProgress<'_>,
        now: DateTime<Utc>,
    ) -> Result<Vec<Receipt>> {
        self.ingest_batch_inner(
            scope,
            events,
            progress.remote_checkpoint.map(Some),
            progress.gap_detected,
            true,
            None,
            now,
        )
    }

    /// Atomically commit a streaming batch and progress only when the stored
    /// binding configuration still matches `expected_config`.
    pub fn ingest_stream_batch_if_current(
        &mut self,
        scope: BindingScope<'_>,
        events: &[IncomingEvent<'_>],
        progress: BatchProgress<'_>,
        activate_opening: bool,
        expected_config: &serde_json::Value,
        now: DateTime<Utc>,
    ) -> Result<Vec<Receipt>> {
        self.ingest_batch_inner(
            scope,
            events,
            progress.remote_checkpoint.map(Some),
            progress.gap_detected,
            activate_opening,
            Some(ExpectedBinding {
                checkpoint: None,
                config: expected_config,
                stale_error: "stale stream batch",
            }),
            now,
        )
    }

    /// Commit a successful poll page, including its health and checkpoint.
    /// No cursor clears the checkpoint; an empty string leaves it unchanged.
    pub fn ingest_poll_page(
        &mut self,
        scope: BindingScope<'_>,
        events: &[IncomingEvent<'_>],
        cursor: Option<&str>,
        truncated: bool,
        now: DateTime<Utc>,
    ) -> Result<Vec<Receipt>> {
        self.ingest_poll_page_checked(scope, events, cursor, truncated, now, None)
    }

    /// Compare the request snapshot inside the same transaction as the receipts.
    pub fn ingest_poll_page_if_current(
        &mut self,
        scope: BindingScope<'_>,
        events: &[IncomingEvent<'_>],
        cursor: Option<&str>,
        truncated: bool,
        now: DateTime<Utc>,
        expected_checkpoint: Option<&str>,
        expected_config: &serde_json::Value,
    ) -> Result<Vec<Receipt>> {
        self.ingest_poll_page_checked(
            scope,
            events,
            cursor,
            truncated,
            now,
            Some((expected_checkpoint, expected_config)),
        )
    }

    fn ingest_poll_page_checked(
        &mut self,
        scope: BindingScope<'_>,
        events: &[IncomingEvent<'_>],
        cursor: Option<&str>,
        truncated: bool,
        now: DateTime<Utc>,
        expected: Option<(Option<&str>, &serde_json::Value)>,
    ) -> Result<Vec<Receipt>> {
        let checkpoint = match cursor {
            Some("") => None,
            cursor => Some(cursor),
        };
        let expected = expected.map(|(checkpoint, config)| ExpectedBinding {
            checkpoint: Some(checkpoint),
            config,
            stale_error: "stale poll request",
        });
        self.ingest_batch_inner(
            scope,
            events,
            checkpoint,
            truncated.then_some(true),
            true,
            expected,
            now,
        )
    }

    fn ingest_batch_inner(
        &mut self,
        scope: BindingScope<'_>,
        events: &[IncomingEvent<'_>],
        // None keeps the existing value; Some(None) explicitly clears it.
        checkpoint: Option<Option<&str>>,
        gap_detected: Option<bool>,
        activate_opening: bool,
        expected: Option<ExpectedBinding<'_>>,
        now: DateTime<Utc>,
    ) -> Result<Vec<Receipt>> {
        let config = self.config.clone();
        let mut tx = self.write()?;
        let binding = scoped_binding(&tx, scope)?;
        if let Some(expected) = expected {
            let checkpoint_mismatch = expected
                .checkpoint
                .is_some_and(|cp| binding.remote_checkpoint.as_deref() != cp);
            if checkpoint_mismatch || &binding.spec.config != expected.config {
                return Err(InboxError::Invalid(expected.stale_error));
            }
        }
        let allowed = match binding.spec.status {
            BindingStatus::Active | BindingStatus::Degraded => true,
            BindingStatus::Opening => activate_opening,
            _ => false,
        };
        if !allowed {
            return Err(InboxError::BindingInactive(binding.spec.status));
        }
        let filters = BindingFilters::from_config(&binding.spec.config)?;
        let mut conflicting_key = None;
        let mut page = tx.savepoint()?;
        let result = (|| {
            let mut receipts = Vec::with_capacity(events.len());
            for event in events {
                if !filters.receives(*event) {
                    receipts.push(Receipt::Filtered);
                    continue;
                }
                match ingest_one(
                    &page,
                    &config,
                    &binding,
                    *event,
                    !filters.wakes(*event),
                    now,
                ) {
                    Ok(receipt) => receipts.push(receipt),
                    Err(error) => {
                        if matches!(error, InboxError::ExternalIdConflict { .. }) {
                            conflicting_key = event.external_event_id;
                        }
                        return Err(error);
                    }
                }
            }
            if checkpoint.is_some() || gap_detected.is_some() {
                page.execute(
                    "UPDATE inbox_bindings SET remote_checkpoint=?2,
                         gap_detected=COALESCE(?3,gap_detected),updated_at=?4 WHERE binding_id=?1",
                    params![
                        scope.binding_id,
                        checkpoint.unwrap_or(binding.remote_checkpoint.as_deref()),
                        gap_detected,
                        stamp(now)
                    ],
                )?;
            }
            Ok(receipts)
        })();

        match result {
            Ok(receipts) => {
                let should_activate = (activate_opening
                    && matches!(
                        binding.spec.status,
                        BindingStatus::Opening | BindingStatus::Degraded
                    ))
                    || (binding.spec.status == BindingStatus::Degraded && !receipts.is_empty());
                if should_activate {
                    page.execute(
                        "UPDATE inbox_bindings SET status='active',last_error=NULL,
                         mcp_failure_kind=NULL,stop_reason=NULL,updated_at=?2
                         WHERE binding_id=?1",
                        params![scope.binding_id, stamp(now)],
                    )?;
                }
                page.commit()?;
                tx.commit()?;
                Ok(receipts)
            }
            Err(mut error) => {
                page.rollback()?;
                page.commit()?; // release the rolled-back savepoint before writing health
                match &error {
                    InboxError::Backpressure(limit) => {
                        tx.execute(
                            "UPDATE inbox_bindings SET status='degraded',last_error=?2,
                             mcp_failure_kind=NULL,stop_reason=NULL,updated_at=?3
                             WHERE binding_id=?1",
                            params![scope.binding_id, backpressure_reason(*limit), stamp(now)],
                        )?;
                    }
                    InboxError::ExternalIdConflict { first } => {
                        // If the conflict was between two occurrences in this
                        // same rejected page, there is no committed first
                        // receipt to quarantine. Do not mark an expired row.
                        let quarantined = tx.execute(
                            "UPDATE inbox_dedup_tombstones SET conflict_quarantined=1
                             WHERE binding_id=?1 AND binding_generation=?2 AND external_event_id=?3
                               AND first_entry_id=?4 AND expires_at>?5",
                            params![
                                scope.binding_id,
                                scope.generation,
                                conflicting_key,
                                first.entry_id,
                                stamp(now)
                            ],
                        )?;
                        tx.execute(
                            "UPDATE inbox_bindings SET last_error='external_event_id payload conflict',
                                  mcp_failure_kind=NULL,updated_at=?2 WHERE binding_id=?1",
                            params![scope.binding_id, stamp(now)],
                        )?;
                        if quarantined == 0 {
                            // Never return an EntryRef whose insertion was rolled back.
                            error = InboxError::BatchExternalIdConflict;
                        }
                    }
                    _ => return Err(error),
                }
                tx.commit()?;
                Err(error)
            }
        }
    }
}

pub(crate) fn backpressure_reason(limit: Backpressure) -> &'static str {
    match limit {
        Backpressure::PayloadBytes => "max_payload_bytes exceeded",
        Backpressure::UnreadCount => "max_unread_count exceeded",
        Backpressure::UnreadBytes => "max_unread_bytes exceeded",
    }
}

pub(crate) fn ingest_one(
    conn: &Connection,
    config: &InboxConfig,
    binding: &InboxBinding,
    event: IncomingEvent<'_>,
    wake_filter_suppressed: bool,
    now: DateTime<Utc>,
) -> Result<Receipt> {
    let owner = &binding.spec.owner_agent_id;
    let binding_id = &binding.spec.binding_id;
    let generation = binding.generation;
    let bytes = event.payload.map_or(&[][..], |p| p.bytes);
    let size = bytes.len() as u64;
    if size > config.max_payload_bytes {
        return Err(InboxError::Backpressure(Backpressure::PayloadBytes));
    }
    let received_at = stamp(now);
    let digest = if event.external_event_id.is_some() || event.payload.is_some() {
        format!("{:x}", Sha256::digest(bytes))
    } else {
        String::new()
    };

    if let Some(key) = event.external_event_id {
        if let Some((first, original_digest)) = conn
            .query_row(
                "SELECT first_entry_id,first_position,payload_sha256 FROM inbox_dedup_tombstones
                 WHERE binding_id=?1 AND binding_generation=?2 AND external_event_id=?3 AND expires_at>?4",
                params![binding_id, generation, key, received_at],
                |row| Ok((entry_ref(row)?, row.get::<_, String>(2)?)),
            )
            .optional()?
        {
            return if original_digest == digest {
                Ok(Receipt::Duplicate(first))
            } else {
                Err(InboxError::ExternalIdConflict { first })
            };
        }
    } else if size == 0 {
        let existing = conn
            .query_row(
                "SELECT e.entry_id,e.position,COALESCE(s.discharged_position,0)
                 FROM inbox_entries e
                 LEFT JOIN inbox_agent_state s ON s.owner_agent_id=e.owner_agent_id
                 WHERE e.owner_agent_id=?1 AND e.acked_at IS NULL AND e.binding_id=?2
                   AND binding_generation=?3 AND external_event_id IS NULL AND payload_size=0
                   AND wake_filter_suppressed=?4
                 ORDER BY e.position DESC LIMIT 1",
                params![owner, binding_id, generation, wake_filter_suppressed],
                |row| {
                    Ok((
                        entry_ref(row)?,
                        row.get::<_, i64>(2).map(|value| value.max(0) as u64)?,
                    ))
                },
            )
            .optional()?;
        if let Some((existing, discharged_position)) = existing {
            // Coalesce a bare Ping only while the earlier one still sits in
            // the same pending wake batch (above the discharged watermark).
            // Once discharged, a fresh knock must advance a new position so
            // the external signal can wake the agent again.
            if existing.position > discharged_position {
                // Same occurrence: neither the wake gate nor an exact wait is
                // touched, even after the existing position was discharged.
                conn.execute(
                    "UPDATE inbox_entries SET received_at=MAX(received_at,?3)
                 WHERE owner_agent_id=?1 AND position=?2",
                    params![owner, existing.position, received_at],
                )?;
                return Ok(Receipt::CoalescedPing(existing));
            }
        }
    }

    conn.execute(
        "INSERT INTO inbox_agent_state (owner_agent_id,updated_at,wake_instance) VALUES (?1,?2,lower(hex(randomblob(16))))
         ON CONFLICT(owner_agent_id) DO NOTHING",
        params![owner, received_at],
    )?;
    let (head, count, unread_bytes): (u64, u64, u64) = conn.query_row(
        "SELECT head_position,unread_count,unread_bytes FROM inbox_agent_state WHERE owner_agent_id=?1",
        [owner],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    if count >= config.max_unread_count {
        return Err(InboxError::Backpressure(Backpressure::UnreadCount));
    }
    if unread_bytes + size > config.max_unread_bytes {
        return Err(InboxError::Backpressure(Backpressure::UnreadBytes));
    }
    if head == i64::MAX as u64 {
        return Err(InboxError::Invalid("inbox position exhausted"));
    }

    let position = head + 1;
    let entry_id: String = conn.query_row("SELECT lower(hex(randomblob(16)))", [], |r| r.get(0))?;
    let wake_eligible = !wake_filter_suppressed
        && binding.spec.notify_policy != NotifyPolicy::Quiet
        && event.wake_class != WakeClass::RecordOnly;
    conn.execute(
        "INSERT INTO inbox_entries (owner_agent_id,position,entry_id,binding_id,binding_generation,
            external_event_id,source,event_name,subject,group_key,wake_class,summary,payload_size,
            provenance_json,occurred_at,received_at,entity_key,operation_key,wake_filter_suppressed,wake_eligible)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20)",
        params![
            owner,
            position,
            entry_id,
            binding_id,
            generation,
            event.external_event_id,
            event.source,
            event.event_name,
            event.subject,
            event.group_key,
            event.wake_class.sql(),
            event.summary,
            size,
            event.provenance.to_string(),
            stamp(event.occurred_at),
            received_at,
            event.business_keys.entity(),
            event.business_keys.operation(),
            wake_filter_suppressed,
            wake_eligible,
        ],
    )?;
    if let Some(payload) = event.payload {
        conn.execute(
            "INSERT INTO inbox_payloads (entry_id,content_type,payload_sha256,payload_blob)
             VALUES (?1,?2,?3,?4)",
            params![entry_id, payload.content_type, digest, bytes],
        )?;
    }
    if let Some(key) = event.external_event_id {
        let expires_at = stamp(advance_time(now, config.dedup_tombstone_ttl)?);
        // An existing expired row is no longer an idempotency receipt even
        // when the periodic pruning job hasn't physically removed it yet.
        conn.execute(
            "INSERT INTO inbox_dedup_tombstones (binding_id,binding_generation,external_event_id,
                owner_agent_id,payload_sha256,first_entry_id,first_position,received_at,expires_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)
             ON CONFLICT(binding_id,binding_generation,external_event_id) DO UPDATE SET
                payload_sha256=excluded.payload_sha256,first_entry_id=excluded.first_entry_id,
                first_position=excluded.first_position,received_at=excluded.received_at,
                expires_at=excluded.expires_at,conflict_quarantined=0",
            params![
                binding_id,
                generation,
                key,
                owner,
                digest,
                entry_id,
                position,
                received_at,
                expires_at
            ],
        )?;
    }
    conn.execute(
        "UPDATE inbox_agent_state SET head_position=?2,unread_count=unread_count+1,
             unread_bytes=unread_bytes+?3,updated_at=?4 WHERE owner_agent_id=?1",
        params![owner, position, size, received_at],
    )?;
    let entry = EntryRef { entry_id, position };
    if wake_eligible {
        advance_gate(conn, binding, event.wake_class, position, now)?;
    }
    match_arrival(conn, binding, event.subject, &entry, &received_at)?;
    Ok(Receipt::Inserted(entry))
}

fn entry_ref(row: &Row<'_>) -> rusqlite::Result<EntryRef> {
    Ok(EntryRef {
        entry_id: row.get(0)?,
        position: row.get(1)?,
    })
}
