use crate::*;
use rusqlite::{params, OptionalExtension};

const BINDING_COLUMNS: &str = "binding_id,owner_agent_id,kind,generation,notify_policy,\
    quiet_window_ms,max_hold_ms,status,config_json,remote_checkpoint,gap_detected,last_error,\
    created_at,updated_at,stop_reason";

impl InboxStore {
    /// Create at generation 1, or update configuration without replacing the
    /// binding's identity, generation, checkpoint or recorded health. Use
    /// the fenced lifecycle methods for existing bindings' status changes.
    pub fn upsert_binding(
        &mut self,
        spec: &BindingSpec,
        now: DateTime<Utc>,
    ) -> Result<InboxBinding> {
        if spec.binding_id.is_empty() || spec.owner_agent_id.is_empty() {
            return Err(InboxError::Invalid(
                "binding and owner IDs must be nonempty",
            ));
        }
        if spec.quiet_window_ms > i64::MAX as u64 || spec.max_hold_ms > i64::MAX as u64 {
            return Err(InboxError::Invalid("binding wake window out of range"));
        }
        let tx = self.write()?;
        if let Some(old) = binding(&tx, &spec.binding_id)? {
            if old.spec.owner_agent_id != spec.owner_agent_id || old.spec.kind != spec.kind {
                return Err(InboxError::ScopeMismatch);
            }
            if old.spec.status != spec.status {
                return Err(InboxError::Invalid(
                    "change binding status using a generation fence",
                ));
            }
        }
        tx.execute(
            "INSERT INTO inbox_bindings
                (binding_id,owner_agent_id,kind,notify_policy,quiet_window_ms,max_hold_ms,
                 status,config_json,created_at,updated_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?9)
             ON CONFLICT(binding_id) DO UPDATE SET notify_policy=excluded.notify_policy,
                 quiet_window_ms=excluded.quiet_window_ms,max_hold_ms=excluded.max_hold_ms,
                 config_json=excluded.config_json,updated_at=excluded.updated_at",
            params![
                spec.binding_id,
                spec.owner_agent_id,
                spec.kind.sql(),
                spec.notify_policy.sql(),
                spec.quiet_window_ms,
                spec.max_hold_ms,
                spec.status.sql(),
                spec.config.to_string(),
                stamp(now)
            ],
        )?;
        finish_binding(tx, &spec.binding_id)
    }

    /// Create a binding at generation 1 if it does not yet exist, or return the
    /// existing binding unmodified. Unlike `upsert_binding`, this never
    /// overwrites an existing binding's policy/config and never reactivates a
    /// revoked binding.
    pub fn ensure_binding_if_absent(
        &mut self,
        spec: &BindingSpec,
        now: DateTime<Utc>,
    ) -> Result<InboxBinding> {
        if spec.binding_id.is_empty() || spec.owner_agent_id.is_empty() {
            return Err(InboxError::Invalid(
                "binding and owner IDs must be nonempty",
            ));
        }
        if spec.quiet_window_ms > i64::MAX as u64 || spec.max_hold_ms > i64::MAX as u64 {
            return Err(InboxError::Invalid("binding wake window out of range"));
        }
        let tx = self.write()?;
        if let Some(old) = binding(&tx, &spec.binding_id)? {
            if old.spec.owner_agent_id != spec.owner_agent_id || old.spec.kind != spec.kind {
                return Err(InboxError::ScopeMismatch);
            }
            return Ok(old);
        }
        tx.execute(
            "INSERT INTO inbox_bindings
                (binding_id,owner_agent_id,kind,notify_policy,quiet_window_ms,max_hold_ms,
                 status,config_json,created_at,updated_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?9)",
            params![
                spec.binding_id,
                spec.owner_agent_id,
                spec.kind.sql(),
                spec.notify_policy.sql(),
                spec.quiet_window_ms,
                spec.max_hold_ms,
                spec.status.sql(),
                spec.config.to_string(),
                stamp(now)
            ],
        )?;
        finish_binding(tx, &spec.binding_id)
    }

    pub fn get_binding(&self, owner: &str, id: &str) -> Result<Option<InboxBinding>> {
        let binding = binding(&self.conn, id)?;
        match binding {
            Some(b) if b.spec.owner_agent_id != owner => Err(InboxError::ScopeMismatch),
            other => Ok(other),
        }
    }

    pub fn list_bindings(&self, owner: &str) -> Result<Vec<InboxBinding>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {BINDING_COLUMNS} FROM inbox_bindings WHERE owner_agent_id=?1
             ORDER BY binding_id"
        ))?;
        let rows = stmt.query_map([owner], read_binding)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn list_all_bindings_by_kind(&self, kind: BindingKind) -> Result<Vec<InboxBinding>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {BINDING_COLUMNS} FROM inbox_bindings WHERE kind=?1
             ORDER BY owner_agent_id, binding_id"
        ))?;
        let rows = stmt.query_map([kind.sql()], read_binding)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn set_binding_health(
        &mut self,
        scope: BindingScope<'_>,
        status: BindingStatus,
        last_error: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<InboxBinding> {
        self.set_binding_health_with_evidence(scope, status, last_error, None, now)
    }

    pub fn set_mcp_subscription_failure(
        &mut self,
        scope: BindingScope<'_>,
        last_error: &str,
        evidence: Option<McpSubscriptionFailureKind>,
        now: DateTime<Utc>,
    ) -> Result<InboxBinding> {
        self.set_mcp_subscription_failure_with_gap(scope, last_error, evidence, false, now)
    }

    pub fn set_mcp_subscription_failure_with_gap(
        &mut self,
        scope: BindingScope<'_>,
        last_error: &str,
        evidence: Option<McpSubscriptionFailureKind>,
        gap_detected: bool,
        now: DateTime<Utc>,
    ) -> Result<InboxBinding> {
        self.set_binding_health_with_evidence_and_gap(
            scope,
            BindingStatus::Degraded,
            Some(last_error),
            evidence,
            gap_detected.then_some(true),
            now,
        )
    }

    fn set_binding_health_with_evidence(
        &mut self,
        scope: BindingScope<'_>,
        status: BindingStatus,
        last_error: Option<&str>,
        evidence: Option<McpSubscriptionFailureKind>,
        now: DateTime<Utc>,
    ) -> Result<InboxBinding> {
        self.set_binding_health_with_evidence_and_gap(
            scope, status, last_error, evidence, None, now,
        )
    }

    fn set_binding_health_with_evidence_and_gap(
        &mut self,
        scope: BindingScope<'_>,
        status: BindingStatus,
        last_error: Option<&str>,
        evidence: Option<McpSubscriptionFailureKind>,
        gap_detected: Option<bool>,
        now: DateTime<Utc>,
    ) -> Result<InboxBinding> {
        let tx = self.write()?;
        let old = scoped_binding(&tx, scope)?;
        if evidence.is_some() && old.spec.kind != BindingKind::McpSubscription {
            return Err(InboxError::ScopeMismatch);
        }
        if old.spec.status != status
            && (old.spec.status == BindingStatus::Revoked || status == BindingStatus::Revoked)
        {
            return Err(InboxError::Invalid(
                "revocation or reuse requires a generation bump",
            ));
        }
        tx.execute(
            "UPDATE inbox_bindings SET status=?2,last_error=?3,updated_at=?4,mcp_failure_kind=?5,
             stop_reason=NULL,gap_detected=COALESCE(?6,gap_detected)
             WHERE binding_id=?1",
            params![
                scope.binding_id,
                status.sql(),
                last_error,
                stamp(now),
                evidence.map(McpSubscriptionFailureKind::sql),
                gap_detected
            ],
        )?;
        finish_binding(tx, scope.binding_id)
    }

    /// A pump can finish after a same-generation pause or a worker replacement.
    pub fn record_mcp_disconnect_if_active(
        &mut self,
        scope: BindingScope<'_>,
        config: &serde_json::Value,
        still_live: impl FnOnce() -> bool,
    ) -> Result<bool> {
        let tx = self.write()?;
        let binding = scoped_binding(&tx, scope)?;
        if binding.spec.kind != BindingKind::McpSubscription
            || binding.spec.status != BindingStatus::Active
            || &binding.spec.config != config
            || !still_live()
        {
            return Ok(false);
        }
        tx.execute(
            "UPDATE inbox_bindings SET status='degraded',last_error=?2,
             mcp_failure_kind=NULL,updated_at=?3 WHERE binding_id=?1",
            params![
                scope.binding_id,
                "MCP event stream disconnected during automatic recovery",
                stamp(Utc::now())
            ],
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// Compare against the stream's last committed progress, not a fresh read
    /// after termination. A stale worker must not even degrade its successor.
    pub fn record_mcp_cursor_expiry_if_current(
        &mut self,
        scope: BindingScope<'_>,
        config: &serde_json::Value,
        expected_checkpoint: Option<&str>,
        allow_new_baseline: bool,
        persist_gap: bool,
        still_live: impl FnOnce() -> bool,
    ) -> Result<bool> {
        let tx = self.write()?;
        let binding = scoped_binding(&tx, scope)?;
        if binding.spec.kind != BindingKind::McpSubscription
            || !matches!(
                binding.spec.status,
                BindingStatus::Opening | BindingStatus::Active | BindingStatus::Degraded
            )
            || &binding.spec.config != config
            || binding.remote_checkpoint.as_deref() != expected_checkpoint
            || !still_live()
        {
            return Ok(false);
        }
        let evidence = if allow_new_baseline {
            McpSubscriptionFailureKind::CursorExpired
        } else {
            McpSubscriptionFailureKind::CursorExpiredStopped
        };
        tx.execute(
            "UPDATE inbox_bindings SET status='degraded',mcp_failure_kind=?2,
             last_error=?3,stop_reason=NULL,updated_at=?4,
             gap_detected=CASE WHEN ?5 THEN 1 ELSE gap_detected END,
             remote_checkpoint=CASE WHEN ?5 AND ?6 THEN NULL ELSE remote_checkpoint END
             WHERE binding_id=?1",
            params![
                scope.binding_id, evidence.sql(),
                if persist_gap { "MCP events/stream: CURSOR_EXPIRED" } else {
                    "failed to persist cursor_expired gap; preserving old cursor until gap is durably recorded"
                },
                stamp(Utc::now()), persist_gap, allow_new_baseline
            ],
        )?;
        tx.commit()?;
        Ok(true)
    }

    pub fn set_binding_status(
        &mut self,
        scope: BindingScope<'_>,
        status: BindingStatus,
        now: DateTime<Utc>,
    ) -> Result<InboxBinding> {
        let tx = self.write()?;
        let old = scoped_binding(&tx, scope)?;
        if old.spec.status != status
            && (old.spec.status == BindingStatus::Revoked || status == BindingStatus::Revoked)
        {
            return Err(InboxError::Invalid(
                "revocation or reuse requires a generation bump",
            ));
        }
        tx.execute(
            "UPDATE inbox_bindings SET status=?2,
             last_error=CASE WHEN ?2='active' THEN NULL ELSE last_error END,
             mcp_failure_kind=CASE WHEN ?2='degraded' THEN mcp_failure_kind ELSE NULL END,
             stop_reason=NULL,
             updated_at=?3
             WHERE binding_id=?1",
            params![scope.binding_id, status.sql(), stamp(now)],
        )?;
        finish_binding(tx, scope.binding_id)
    }

    /// Update an MCP subscription's persisted `config_json` in place without
    /// bumping `generation` or deleting committed entries / pending deliveries
    /// (used for explicit Collect <-> Push migration and rollback).
    pub fn update_mcp_subscription_config_in_place(
        &mut self,
        scope: BindingScope<'_>,
        config: &serde_json::Value,
        clear_checkpoint: bool,
        set_gap_detected: bool,
        status: BindingStatus,
        now: DateTime<Utc>,
    ) -> Result<InboxBinding> {
        let mut updated = self.update_mcp_subscription_configs_in_place_batch(
            &[(scope, config, clear_checkpoint, set_gap_detected, status)],
            now,
        )?;
        Ok(updated.pop().expect("single update returns one binding"))
    }

    /// Atomically update a batch of MCP subscriptions' persisted `config_json`
    /// in place within a single SQLite transaction, preserving `generation`,
    /// committed `inbox_entries`, and unsettled `inbox_source_pending_deliveries`.
    ///
    /// Clears `last_error` when transitioning to `active` or `opening`, and
    /// preserves `stop_reason` when `status` remains `paused`.
    pub fn update_mcp_subscription_configs_in_place_batch(
        &mut self,
        updates: &[(
            BindingScope<'_>,
            &serde_json::Value,
            bool,
            bool,
            BindingStatus,
        )],
        now: DateTime<Utc>,
    ) -> Result<Vec<InboxBinding>> {
        let tx = self.write()?;
        let stamped = stamp(now);
        let mut results = Vec::with_capacity(updates.len());
        for &(scope, config, clear_checkpoint, set_gap_detected, status) in updates {
            let old = scoped_binding(&tx, scope)?;
            if old.spec.kind != BindingKind::McpSubscription {
                return Err(InboxError::ScopeMismatch);
            }
            if old.spec.status == BindingStatus::Revoked || status == BindingStatus::Revoked {
                return Err(InboxError::Invalid(
                    "revocation or reuse requires a generation bump",
                ));
            }
            let config_json = serde_json::to_string(config)
                .map_err(|_| InboxError::Invalid("invalid binding config"))?;
            tx.execute(
                "UPDATE inbox_bindings
                 SET config_json=?2,
                     remote_checkpoint=CASE WHEN ?3 THEN NULL ELSE remote_checkpoint END,
                     gap_detected=CASE WHEN ?4 THEN 1 ELSE gap_detected END,
                     status=?5,
                     last_error=CASE WHEN ?5 IN ('active', 'opening') THEN NULL ELSE last_error END,
                     mcp_failure_kind=CASE WHEN ?5='degraded' THEN mcp_failure_kind ELSE NULL END,
                     stop_reason=CASE WHEN ?5='paused' THEN stop_reason ELSE NULL END,
                     updated_at=?6
                 WHERE binding_id=?1",
                params![
                    scope.binding_id,
                    config_json,
                    clear_checkpoint,
                    set_gap_detected,
                    status.sql(),
                    stamped
                ],
            )?;
            results.push(binding(&tx, scope.binding_id)?.ok_or(InboxError::BindingNotFound)?);
        }
        tx.commit()?;
        Ok(results)
    }

    /// Fence the previous source incarnation, discard its polling progress
    /// and cancel its active claim routes. Retain all previously received entries.
    pub fn bump_or_revoke_binding_generation(
        &mut self,
        scope: BindingScope<'_>,
        status: BindingStatus,
        now: DateTime<Utc>,
    ) -> Result<InboxBinding> {
        let tx = self.write()?;
        scoped_binding(&tx, scope)?;
        if scope.generation == i64::MAX as u64 {
            return Err(InboxError::Invalid("binding generation exhausted"));
        }
        let now = stamp(now);
        let stop_reason =
            (status == BindingStatus::Revoked).then_some(BindingStopReason::Revoked.sql());
        tx.execute(
            "UPDATE inbox_bindings SET generation=generation+1,status=?2,
             remote_checkpoint=NULL,gap_detected=0,last_error=NULL,mcp_failure_kind=NULL,
             stop_reason=?3,updated_at=?4 WHERE binding_id=?1",
            params![scope.binding_id, status.sql(), stop_reason, now],
        )?;
        tx.execute(
            "UPDATE inbox_wait_claims SET admission_status='cancelled',updated_at=?4
             WHERE owner_agent_id=?1 AND binding_id=?2 AND binding_generation=?3
               AND admission_status IN ('armed','matched_pending')",
            params![
                scope.owner_agent_id,
                scope.binding_id,
                scope.generation,
                now
            ],
        )?;
        crate::source_streams::invalidate_binding_generation_pending_tx(
            &tx,
            scope.binding_id,
            scope.generation,
            Some(&now),
        )?;
        finish_binding(tx, scope.binding_id)
    }
}

fn finish_binding(tx: Transaction<'_>, id: &str) -> Result<InboxBinding> {
    let result = binding(&tx, id)?.ok_or(InboxError::BindingNotFound)?;
    tx.commit()?;
    Ok(result)
}

pub(crate) fn scoped_binding(conn: &Connection, scope: BindingScope<'_>) -> Result<InboxBinding> {
    let b = binding(conn, scope.binding_id)?.ok_or(InboxError::BindingNotFound)?;
    if b.spec.owner_agent_id != scope.owner_agent_id {
        return Err(InboxError::ScopeMismatch);
    }
    if b.generation != scope.generation {
        return Err(InboxError::StaleGeneration {
            expected: b.generation,
            supplied: scope.generation,
        });
    }
    Ok(b)
}

fn binding(conn: &Connection, id: &str) -> Result<Option<InboxBinding>> {
    Ok(conn
        .query_row(
            &format!("SELECT {BINDING_COLUMNS} FROM inbox_bindings WHERE binding_id=?1"),
            [id],
            read_binding,
        )
        .optional()?)
}

/// Read a binding by ID for sibling modules that hold a transaction.
pub(crate) fn binding_by_id(conn: &Connection, id: &str) -> Result<Option<InboxBinding>> {
    binding(conn, id)
}

fn read_binding(row: &Row<'_>) -> rusqlite::Result<InboxBinding> {
    let stop_reason: Option<String> = row.get(14)?;
    Ok(InboxBinding {
        spec: BindingSpec {
            binding_id: row.get(0)?,
            owner_agent_id: row.get(1)?,
            kind: BindingKind::read(row, 2)?,
            notify_policy: NotifyPolicy::read(row, 4)?,
            quiet_window_ms: row.get(5)?,
            max_hold_ms: row.get(6)?,
            status: BindingStatus::read(row, 7)?,
            config: parse_column(row, 8, |s| Ok(serde_json::from_str(s)?))?,
        },
        generation: row.get(3)?,
        stop_reason: stop_reason.as_deref().and_then(BindingStopReason::from_sql),
        remote_checkpoint: row.get(9)?,
        gap_detected: row.get(10)?,
        last_error: row.get(11)?,
        created_at: date(row, 12)?,
        updated_at: date(row, 13)?,
    })
}
