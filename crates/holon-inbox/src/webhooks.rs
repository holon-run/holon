use crate::*;
use rusqlite::{params, OptionalExtension};
use sha2::{Digest, Sha256};

/// Columns joined as `w.webhook_name` (0) then `b` binding columns 1..=15.
const WEBHOOK_JOIN_COLUMNS: &str = "w.webhook_name,b.binding_id,b.owner_agent_id,b.kind,
    b.generation,b.notify_policy,b.quiet_window_ms,b.max_hold_ms,b.status,
    b.remote_checkpoint,b.gap_detected,b.last_error,b.created_at,b.updated_at,b.config_json,
    b.stop_reason";

impl InboxStore {
    /// Idempotently create or update a named webhook binding and return its
    /// full capability token. A previously revoked binding is reactivated
    /// with a generation bump and a fresh token, fencing the old one.
    pub fn ensure_webhook_binding(
        &mut self,
        owner: &str,
        name: &str,
        options: WebhookOptions,
        token_fn: impl FnOnce() -> String,
        now: DateTime<Utc>,
    ) -> Result<WebhookEnsureOutcome> {
        validate_webhook_identity(owner, name)?;
        if options.quiet_window_ms > i64::MAX as u64 || options.max_hold_ms > i64::MAX as u64 {
            return Err(InboxError::Invalid("binding wake window out of range"));
        }
        let tx = self.write()?;
        let existing = webhook_by_name(&tx, owner, name)?;
        let (token, fresh) = match &existing {
            Some(existing) if existing.spec.status == BindingStatus::Revoked => {
                if existing.generation == i64::MAX as u64 {
                    return Err(InboxError::Invalid("binding generation exhausted"));
                }
                (token_fn(), true)
            }
            Some(existing) => {
                if existing.spec.kind != BindingKind::Webhook {
                    return Err(InboxError::ScopeMismatch);
                }
                let token = tx
                    .query_row(
                        "SELECT token_secret FROM inbox_webhook_tokens WHERE binding_id=?1",
                        [&existing.spec.binding_id],
                        |row| row.get::<_, String>(0),
                    )
                    .optional()?;
                (
                    token.ok_or(InboxError::Invalid("webhook token row missing"))?,
                    false,
                )
            }
            None => (token_fn(), true),
        };
        let stamped = stamp(now);
        let binding_id = webhook_binding_id(owner, name);
        let config = options.filters.as_ref().map_or_else(
            || "{}".to_string(),
            |filters| serde_json::json!({ "filters": filters }).to_string(),
        );
        match &existing {
            None => {
                tx.execute(
                    "INSERT INTO inbox_bindings
                        (binding_id,owner_agent_id,kind,notify_policy,quiet_window_ms,max_hold_ms,
                         status,config_json,created_at,updated_at)
                     VALUES (?1,?2,'webhook',?3,?4,?5,'active',?6,?7,?7)",
                    params![
                        binding_id,
                        owner,
                        options.notify_policy.sql(),
                        options.quiet_window_ms,
                        options.max_hold_ms,
                        config,
                        stamped
                    ],
                )?;
                insert_token_row(&tx, &binding_id, owner, name, &token, &stamped)?;
            }
            Some(existing) if existing.spec.status == BindingStatus::Revoked => {
                tx.execute(
                    "UPDATE inbox_bindings SET generation=generation+1,status='active',
                         remote_checkpoint=NULL,gap_detected=0,last_error=NULL,stop_reason=NULL,
                         updated_at=?2,config_json=?3
                     WHERE binding_id=?1",
                    params![binding_id, stamped, config],
                )?;
                cancel_generation_claims(&tx, owner, &binding_id, existing.generation, &stamped)?;
                rotate_token_row(&tx, &binding_id, &token, &stamped)?;
            }
            Some(_) => {
                tx.execute(
                    "UPDATE inbox_bindings SET notify_policy=?2,quiet_window_ms=?3,max_hold_ms=?4,
                         status='active',updated_at=?5,config_json=?6 WHERE binding_id=?1",
                    params![
                        binding_id,
                        options.notify_policy.sql(),
                        options.quiet_window_ms,
                        options.max_hold_ms,
                        stamped,
                        config
                    ],
                )?;
            }
        }
        let binding =
            crate::bindings::binding_by_id(&tx, &binding_id)?.ok_or(InboxError::BindingNotFound)?;
        tx.commit()?;
        Ok(WebhookEnsureOutcome {
            binding,
            webhook_name: name.to_string(),
            token,
            rotated: fresh,
        })
    }

    /// Sanitized listing for control-plane reads; never exposes the token.
    pub fn list_webhook_bindings(&self, owner: &str) -> Result<Vec<WebhookBindingSummary>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {WEBHOOK_JOIN_COLUMNS},w.token_fingerprint
             FROM inbox_webhook_tokens w JOIN inbox_bindings b USING (binding_id)
             WHERE w.owner_agent_id=?1 ORDER BY w.webhook_name"
        ))?;
        let rows = stmt.query_map([owner], read_summary)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Rotate the token of a named webhook binding, bumping its generation so
    /// the previous token stops resolving immediately.
    pub fn rotate_webhook_binding(
        &mut self,
        owner: &str,
        name: &str,
        new_token: &str,
        now: DateTime<Utc>,
    ) -> Result<WebhookEnsureOutcome> {
        validate_webhook_identity(owner, name)?;
        validate_token(new_token)?;
        let tx = self.write()?;
        let existing = webhook_by_name(&tx, owner, name)?.ok_or(InboxError::BindingNotFound)?;
        if existing.spec.kind != BindingKind::Webhook {
            return Err(InboxError::ScopeMismatch);
        }
        if existing.spec.status == BindingStatus::Revoked {
            return Err(InboxError::BindingInactive(existing.spec.status));
        }
        if existing.generation == i64::MAX as u64 {
            return Err(InboxError::Invalid("binding generation exhausted"));
        }
        let stamped = stamp(now);
        let binding_id = existing.spec.binding_id.clone();
        tx.execute(
            "UPDATE inbox_bindings SET generation=generation+1,status='active',
                 last_error=NULL,stop_reason=NULL,updated_at=?2 WHERE binding_id=?1",
            params![binding_id, stamped],
        )?;
        cancel_generation_claims(&tx, owner, &binding_id, existing.generation, &stamped)?;
        rotate_token_row(&tx, &binding_id, new_token, &stamped)?;
        let binding =
            crate::bindings::binding_by_id(&tx, &binding_id)?.ok_or(InboxError::BindingNotFound)?;
        tx.commit()?;
        Ok(WebhookEnsureOutcome {
            binding,
            webhook_name: name.to_string(),
            token: new_token.to_string(),
            rotated: true,
        })
    }

    /// Revoke a named webhook binding: the generation bump fences the token,
    /// the binding becomes `revoked`, and inbound tokens stop resolving.
    pub fn revoke_webhook_binding(
        &mut self,
        owner: &str,
        name: &str,
        now: DateTime<Utc>,
    ) -> Result<InboxBinding> {
        validate_webhook_identity(owner, name)?;
        let tx = self.write()?;
        let existing = webhook_by_name(&tx, owner, name)?.ok_or(InboxError::BindingNotFound)?;
        if existing.spec.kind != BindingKind::Webhook {
            return Err(InboxError::ScopeMismatch);
        }
        if existing.spec.status == BindingStatus::Revoked {
            return Err(InboxError::BindingInactive(existing.spec.status));
        }
        if existing.generation == i64::MAX as u64 {
            return Err(InboxError::Invalid("binding generation exhausted"));
        }
        let stamped = stamp(now);
        let binding_id = existing.spec.binding_id.clone();
        tx.execute(
            "UPDATE inbox_bindings SET generation=generation+1,status='revoked',
                 stop_reason='revoked',updated_at=?2
             WHERE binding_id=?1",
            params![binding_id, stamped],
        )?;
        cancel_generation_claims(&tx, owner, &binding_id, existing.generation, &stamped)?;
        let binding =
            crate::bindings::binding_by_id(&tx, &binding_id)?.ok_or(InboxError::BindingNotFound)?;
        tx.commit()?;
        Ok(binding)
    }

    /// Resolve an inbound capability token to its live webhook binding.
    /// Degraded bindings remain retryable; revoked or rotated tokens do not
    /// resolve.
    pub fn resolve_active_webhook_by_token(&self, token: &str) -> Result<Option<ResolvedWebhook>> {
        if token.is_empty() {
            return Ok(None);
        }
        let digest = format!("{:x}", Sha256::digest(token.as_bytes()));
        let resolved = self
            .conn
            .query_row(
                &format!(
                    "SELECT {WEBHOOK_JOIN_COLUMNS}
                     FROM inbox_webhook_tokens w JOIN inbox_bindings b USING (binding_id)
                     WHERE w.token_sha256=?1"
                ),
                [digest],
                read_webhook_binding,
            )
            .optional()?;
        match resolved {
            None => Ok(None),
            Some((binding, webhook_name)) => {
                if !matches!(
                    binding.spec.status,
                    BindingStatus::Active | BindingStatus::Degraded
                ) {
                    return Ok(None);
                }
                Ok(Some(ResolvedWebhook {
                    binding,
                    webhook_name,
                }))
            }
        }
    }
}

fn validate_webhook_identity(owner: &str, name: &str) -> Result<()> {
    if owner.is_empty() || name.is_empty() {
        return Err(InboxError::Invalid(
            "webhook owner and name must be nonempty",
        ));
    }
    if name.len() > 128 || name.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(InboxError::Invalid(
            "webhook name must be short and whitespace-free",
        ));
    }
    Ok(())
}

fn validate_token(token: &str) -> Result<()> {
    if token.len() < 16 || token.len() > 256 {
        return Err(InboxError::Invalid("webhook token length out of range"));
    }
    Ok(())
}

/// Deterministic stable identity so ensure stays idempotent without a
/// separate lookup key.
fn webhook_binding_id(owner: &str, name: &str) -> String {
    format!("webhook:{owner}:{name}")
}

fn token_fingerprint(token: &str) -> String {
    token
        .chars()
        .take(16)
        .collect::<String>()
        .to_ascii_lowercase()
}

fn insert_token_row(
    tx: &Transaction<'_>,
    binding_id: &str,
    owner: &str,
    name: &str,
    token: &str,
    stamped: &str,
) -> Result<()> {
    validate_token(token)?;
    tx.execute(
        "INSERT INTO inbox_webhook_tokens
            (binding_id,owner_agent_id,webhook_name,token_sha256,token_fingerprint,
             token_secret,created_at,updated_at)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?7)
         ON CONFLICT(binding_id) DO UPDATE SET
            token_sha256=excluded.token_sha256,token_fingerprint=excluded.token_fingerprint,
            token_secret=excluded.token_secret,updated_at=excluded.updated_at",
        params![
            binding_id,
            owner,
            name,
            format!("{:x}", Sha256::digest(token.as_bytes())),
            token_fingerprint(token),
            token,
            stamped
        ],
    )?;
    Ok(())
}

fn rotate_token_row(
    tx: &Transaction<'_>,
    binding_id: &str,
    token: &str,
    stamped: &str,
) -> Result<()> {
    validate_token(token)?;
    let changed = tx.execute(
        "UPDATE inbox_webhook_tokens SET token_sha256=?2,token_fingerprint=?3,
             token_secret=?4,updated_at=?5 WHERE binding_id=?1",
        params![
            binding_id,
            format!("{:x}", Sha256::digest(token.as_bytes())),
            token_fingerprint(token),
            token,
            stamped
        ],
    )?;
    if changed == 0 {
        return Err(InboxError::Invalid("webhook token row missing"));
    }
    Ok(())
}

fn cancel_generation_claims(
    tx: &Transaction<'_>,
    owner: &str,
    binding_id: &str,
    generation: u64,
    stamped: &str,
) -> Result<()> {
    tx.execute(
        "UPDATE inbox_wait_claims SET admission_status='cancelled',updated_at=?4
         WHERE owner_agent_id=?1 AND binding_id=?2 AND binding_generation=?3
           AND admission_status IN ('armed','matched_pending')",
        params![owner, binding_id, generation, stamped],
    )?;
    Ok(())
}

fn webhook_by_name(conn: &Connection, owner: &str, name: &str) -> Result<Option<InboxBinding>> {
    Ok(conn
        .query_row(
            &format!(
                "SELECT {WEBHOOK_JOIN_COLUMNS}
                 FROM inbox_webhook_tokens w JOIN inbox_bindings b USING (binding_id)
                 WHERE w.owner_agent_id=?1 AND w.webhook_name=?2"
            ),
            params![owner, name],
            |row| read_webhook_binding(row).map(|(binding, _)| binding),
        )
        .optional()?)
}

/// `WEBHOOK_JOIN_COLUMNS` order: webhook_name(0), binding_id(1), owner(2),
/// kind(3), generation(4), notify_policy(5), quiet_window_ms(6),
/// max_hold_ms(7), status(8), remote_checkpoint(9), gap_detected(10),
/// last_error(11), created_at(12), updated_at(13), config_json(14),
/// stop_reason(15).
fn read_webhook_binding(row: &Row<'_>) -> rusqlite::Result<(InboxBinding, String)> {
    let stop_reason: Option<String> = row.get(15)?;
    let binding = InboxBinding {
        spec: BindingSpec {
            binding_id: row.get(1)?,
            owner_agent_id: row.get(2)?,
            kind: BindingKind::read(row, 3)?,
            notify_policy: NotifyPolicy::read(row, 5)?,
            quiet_window_ms: row.get(6)?,
            max_hold_ms: row.get(7)?,
            status: BindingStatus::read(row, 8)?,
            config: parse_column(row, 14, |s| Ok(serde_json::from_str(s)?))?,
        },
        generation: row.get(4)?,
        stop_reason: stop_reason.as_deref().and_then(BindingStopReason::from_sql),
        remote_checkpoint: row.get(9)?,
        gap_detected: row.get(10)?,
        last_error: row.get(11)?,
        created_at: date(row, 12)?,
        updated_at: date(row, 13)?,
    };
    Ok((binding, row.get(0)?))
}

fn read_summary(row: &Row<'_>) -> rusqlite::Result<WebhookBindingSummary> {
    let (binding, webhook_name) = read_webhook_binding(row)?;
    let token_fingerprint = row.get(16)?;
    let filters = binding
        .spec
        .config
        .get("filters")
        .map(serde::Deserialize::deserialize)
        .transpose()
        .map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(
                14,
                rusqlite::types::Type::Text,
                Box::new(error),
            )
        })?
        .flatten();
    Ok(WebhookBindingSummary {
        binding_id: binding.spec.binding_id,
        owner_agent_id: binding.spec.owner_agent_id,
        webhook_name,
        generation: binding.generation,
        status: binding.spec.status,
        notify_policy: binding.spec.notify_policy,
        quiet_window_ms: binding.spec.quiet_window_ms,
        max_hold_ms: binding.spec.max_hold_ms,
        token_fingerprint,
        filters,
        gap_detected: binding.gap_detected,
        last_error: binding.last_error,
        created_at: binding.created_at,
        updated_at: binding.updated_at,
    })
}
