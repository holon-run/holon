use crate::*;
use rusqlite::{params, OptionalExtension};
use sha2::{Digest, Sha256};

fn delivery_mode_class(config: &serde_json::Value) -> Option<&str> {
    match config
        .get("delivery_mode")
        .and_then(serde_json::Value::as_str)
    {
        Some("poll") => Some("poll"),
        Some("push" | "stream") => Some("stream"),
        other => other,
    }
}

/// Deterministic binding ID for `(owner, installation_id, event_name, canonical_arguments_json)`.
pub fn mcp_subscription_binding_id(
    owner: &str,
    installation_id: &str,
    event_name: &str,
    canonical_arguments_json: &str,
) -> String {
    let mut hasher = Sha256::new();
    for part in [
        "mcp_subscription",
        owner,
        installation_id,
        event_name,
        canonical_arguments_json,
    ] {
        hasher.update((part.len() as u64).to_le_bytes());
        hasher.update(part.as_bytes());
    }
    let hex = format!("{:x}", hasher.finalize());
    format!("mcp:{}", &hex[..32])
}

impl InboxStore {
    /// Idempotently create or reactivate an MCP subscription binding in `opening`
    /// state while capturing the owner's `head_position` before intake opens.
    ///
    /// Repeating the identical subscription while `opening`, `active`, or
    /// `degraded` returns the existing binding without resetting its checkpoint.
    /// Reactivating a `revoked` or `paused` binding bumps its generation and
    /// clears stale polling progress.
    pub fn ensure_mcp_subscription_binding(
        &mut self,
        owner: &str,
        binding_id: &str,
        options: McpSubscriptionOptions,
        now: DateTime<Utc>,
    ) -> Result<McpSubscriptionEnsureOutcome> {
        if owner.is_empty() || binding_id.is_empty() {
            return Err(InboxError::Invalid(
                "binding and owner IDs must be nonempty",
            ));
        }
        if options.quiet_window_ms > i64::MAX as u64 || options.max_hold_ms > i64::MAX as u64 {
            return Err(InboxError::Invalid("binding wake window out of range"));
        }
        let tx = self.write()?;
        let start_position = tx
            .query_row(
                "SELECT head_position FROM inbox_agent_state WHERE owner_agent_id=?1",
                [owner],
                |row| row.get::<_, u64>(0),
            )
            .optional()?
            .unwrap_or(0);
        let stamped = stamp(now);
        let existing = crate::bindings::binding_by_id(&tx, binding_id)?;
        let created = match existing {
            None => {
                tx.execute(
                    "INSERT INTO inbox_bindings
                        (binding_id,owner_agent_id,kind,notify_policy,quiet_window_ms,max_hold_ms,
                         status,config_json,created_at,updated_at)
                     VALUES (?1,?2,'mcp_subscription',?3,?4,?5,'opening',?6,?7,?7)",
                    params![
                        binding_id,
                        owner,
                        options.notify_policy.sql(),
                        options.quiet_window_ms,
                        options.max_hold_ms,
                        options.config.to_string(),
                        stamped
                    ],
                )?;
                true
            }
            Some(existing) => {
                if existing.spec.owner_agent_id != owner
                    || existing.spec.kind != BindingKind::McpSubscription
                {
                    return Err(InboxError::ScopeMismatch);
                }
                match existing.spec.status {
                    BindingStatus::Opening | BindingStatus::Active | BindingStatus::Degraded => {
                        let existing_filters = BindingFilters::from_config(&existing.spec.config)?;
                        let next_filters = BindingFilters::from_config(&options.config)?;
                        let existing_exclusive = existing.spec.config.get("exclusive");
                        let next_exclusive = options.config.get("exclusive");
                        let existing_delivery_class = delivery_mode_class(&existing.spec.config);
                        let next_delivery_class = delivery_mode_class(&options.config);
                        if existing_filters != next_filters
                            || existing_exclusive != next_exclusive
                            || existing_delivery_class != next_delivery_class
                        {
                            if existing.generation == i64::MAX as u64 {
                                return Err(InboxError::Invalid("binding generation exhausted"));
                            }
                            tx.execute(
                                "UPDATE inbox_bindings
                                 SET generation=generation+1,notify_policy=?2,quiet_window_ms=?3,
                                     max_hold_ms=?4,status='opening',config_json=?5,
                                     remote_checkpoint=NULL,gap_detected=0,last_error=NULL,
                                     mcp_failure_kind=NULL,stop_reason=NULL,updated_at=?6
                                 WHERE binding_id=?1",
                                params![
                                    binding_id,
                                    options.notify_policy.sql(),
                                    options.quiet_window_ms,
                                    options.max_hold_ms,
                                    options.config.to_string(),
                                    stamped
                                ],
                            )?;
                            tx.execute(
                                "UPDATE inbox_wait_claims
                                 SET admission_status='cancelled',updated_at=?4
                                 WHERE owner_agent_id=?1 AND binding_id=?2 AND binding_generation=?3
                                   AND admission_status IN ('armed','matched_pending')",
                                params![owner, binding_id, existing.generation, stamped],
                            )?;
                            crate::source_streams::invalidate_binding_generation_pending_tx(
                                &tx,
                                binding_id,
                                existing.generation,
                                Some(&stamped),
                            )?;
                            true
                        } else {
                            tx.execute(
                                "UPDATE inbox_bindings
                                 SET notify_policy=?2,quiet_window_ms=?3,max_hold_ms=?4,
                                     config_json=?5,updated_at=?6
                                 WHERE binding_id=?1",
                                params![
                                    binding_id,
                                    options.notify_policy.sql(),
                                    options.quiet_window_ms,
                                    options.max_hold_ms,
                                    options.config.to_string(),
                                    stamped
                                ],
                            )?;
                            false
                        }
                    }
                    BindingStatus::Revoked | BindingStatus::Paused => {
                        if existing.generation == i64::MAX as u64 {
                            return Err(InboxError::Invalid("binding generation exhausted"));
                        }
                        tx.execute(
                            "UPDATE inbox_bindings
                             SET generation=generation+1,notify_policy=?2,quiet_window_ms=?3,
                                 max_hold_ms=?4,status='opening',config_json=?5,
                                 remote_checkpoint=NULL,gap_detected=0,last_error=NULL,
                                 mcp_failure_kind=NULL,stop_reason=NULL,updated_at=?6
                             WHERE binding_id=?1",
                            params![
                                binding_id,
                                options.notify_policy.sql(),
                                options.quiet_window_ms,
                                options.max_hold_ms,
                                options.config.to_string(),
                                stamped
                            ],
                        )?;
                        tx.execute(
                            "UPDATE inbox_wait_claims
                             SET admission_status='cancelled',updated_at=?4
                             WHERE owner_agent_id=?1 AND binding_id=?2 AND binding_generation=?3
                               AND admission_status IN ('armed','matched_pending')",
                            params![owner, binding_id, existing.generation, stamped],
                        )?;
                        crate::source_streams::invalidate_binding_generation_pending_tx(
                            &tx,
                            binding_id,
                            existing.generation,
                            Some(&stamped),
                        )?;
                        true
                    }
                }
            }
        };
        let binding =
            crate::bindings::binding_by_id(&tx, binding_id)?.ok_or(InboxError::BindingNotFound)?;
        tx.commit()?;
        Ok(McpSubscriptionEnsureOutcome {
            binding,
            start_position,
            created,
        })
    }

    /// List MCP subscription bindings owned by `owner`.
    pub fn list_mcp_subscription_bindings(&self, owner: &str) -> Result<Vec<InboxBinding>> {
        let bindings = self.list_bindings(owner)?;
        Ok(bindings
            .into_iter()
            .filter(|b| b.spec.kind == BindingKind::McpSubscription)
            .collect())
    }

    /// Read only the metadata needed to diagnose subscriptions. In particular,
    /// do not decode a row with the intake/worker's strict config decoder.
    pub fn mcp_subscription_diagnostic_rows(
        &self,
        owner: &str,
        binding_id: Option<&str>,
    ) -> Result<Vec<McpSubscriptionDiagnosticRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT binding_id,generation,status,config_json,remote_checkpoint IS NOT NULL,
                    gap_detected,mcp_failure_kind,stop_reason
             FROM inbox_bindings
             WHERE owner_agent_id=?1 AND kind='mcp_subscription' AND (?2 IS NULL OR binding_id=?2)
             ORDER BY binding_id",
        )?;
        let rows = stmt.query_map(params![owner, binding_id], |row| {
            let evidence: Option<String> = row.get(6).ok();
            let stop_reason: Option<String> = row.get(7).ok();
            Ok(McpSubscriptionDiagnosticRow {
                binding_id: row.get(0)?,
                generation: row.get(1)?,
                status: BindingStatus::read(row, 2)?,
                stop_reason: stop_reason.as_deref().and_then(BindingStopReason::from_sql),
                config_json: row.get(3).ok(),
                has_checkpoint: row.get(4)?,
                gap_detected: row.get(5)?,
                failure_kind: evidence
                    .as_deref()
                    .and_then(McpSubscriptionFailureKind::from_sql),
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Transition an active/opening/degraded MCP subscription out of active
    /// polling (into `paused`) with an optional structured stop reason, retaining
    /// all committed entries, matched wait claims, and pending wake watermarks.
    ///
    /// Normal retirement (`RetiredOnTerminal`) and TTL expiry (`Expired`) always
    /// clear `last_error` and `mcp_failure_kind`. Explicit revocation (`Revoked`)
    /// requires a generation bump via `bump_or_revoke_binding_generation`.
    pub fn retire_mcp_subscription_binding(
        &mut self,
        scope: BindingScope<'_>,
        stop_reason: Option<BindingStopReason>,
        last_error: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<InboxBinding> {
        if stop_reason == Some(BindingStopReason::Revoked) {
            return Err(InboxError::Invalid("revocation requires a generation bump"));
        }
        let tx = self.write()?;
        let binding = crate::bindings::scoped_binding(&tx, scope)?;
        if binding.spec.kind != BindingKind::McpSubscription {
            return Err(InboxError::ScopeMismatch);
        }
        if binding.spec.status == BindingStatus::Revoked {
            return Err(InboxError::BindingInactive(BindingStatus::Revoked));
        }
        let persisted_error = match stop_reason {
            Some(BindingStopReason::RetiredOnTerminal | BindingStopReason::Expired) => None,
            _ => last_error,
        };
        let stamped = stamp(now);
        tx.execute(
            "UPDATE inbox_bindings
             SET status='paused',stop_reason=?2,last_error=?3,mcp_failure_kind=NULL,updated_at=?4
             WHERE binding_id=?1",
            params![
                scope.binding_id,
                stop_reason.map(BindingStopReason::sql),
                persisted_error,
                stamped
            ],
        )?;
        crate::source_streams::invalidate_binding_generation_pending_tx(
            &tx,
            scope.binding_id,
            scope.generation,
            Some(&stamped),
        )?;
        let updated = crate::bindings::binding_by_id(&tx, scope.binding_id)?
            .ok_or(InboxError::BindingNotFound)?;
        tx.commit()?;
        Ok(updated)
    }

    /// Delete a freshly created MCP subscription binding when initial attachment
    /// fails before any inbox entry or pending delivery was committed for it.
    pub fn rollback_created_mcp_subscription_binding(
        &mut self,
        scope: BindingScope<'_>,
    ) -> Result<bool> {
        let tx = self.write()?;
        let binding = match crate::bindings::scoped_binding(&tx, scope) {
            Ok(binding) => binding,
            Err(InboxError::BindingNotFound | InboxError::StaleGeneration { .. }) => {
                return Ok(false);
            }
            Err(err) => return Err(err),
        };
        if binding.spec.kind != BindingKind::McpSubscription || binding.generation != 1 {
            return Ok(false);
        }
        let has_rows: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM inbox_entries WHERE binding_id=?1)
                 OR EXISTS(SELECT 1 FROM inbox_source_pending_deliveries WHERE binding_id=?1)
                 OR EXISTS(SELECT 1 FROM inbox_wait_claims WHERE binding_id=?1)",
            [scope.binding_id],
            |row| row.get(0),
        )?;
        if has_rows {
            return Ok(false);
        }
        let deleted = tx.execute(
            "DELETE FROM inbox_bindings WHERE binding_id=?1 AND owner_agent_id=?2 AND generation=?3",
            params![scope.binding_id, scope.owner_agent_id, scope.generation],
        )?;
        tx.commit()?;
        Ok(deleted > 0)
    }
}
