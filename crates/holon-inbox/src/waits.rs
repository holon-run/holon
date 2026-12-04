use crate::{
    bindings::scoped_binding,
    read::{positions, validate_floor},
    *,
};
use rusqlite::{params, OptionalExtension};

const CLAIM_COLUMNS: &str = "wait_id,wait_generation,owner_agent_id,work_item_id,binding_id,\
    binding_generation,after_position,subject,matched_entry_id,matched_position,\
    admission_status,created_at,updated_at";

impl InboxStore {
    /// Persist an exact wait, or claim the earliest matching retained entry.
    /// Repeating the same wait key and arguments returns its existing state.
    pub fn arm_wait_claim(&mut self, arm: ArmWait<'_>, now: DateTime<Utc>) -> Result<WaitClaim> {
        let scope = arm.binding;
        if arm.wait_id.is_empty()
            || arm.wait_generation > i64::MAX as u64
            || arm.after_position > i64::MAX as u64
        {
            return Err(InboxError::Invalid("invalid wait key or position"));
        }
        let key = WaitKey {
            owner_agent_id: scope.owner_agent_id,
            wait_id: arm.wait_id,
            wait_generation: arm.wait_generation,
        };
        let tx = self.write()?;
        let binding = scoped_binding(&tx, scope)?;
        if let Some(old) = claim(&tx, key)? {
            if old.binding_id != scope.binding_id
                || old.binding_generation != scope.generation
                || old.after_position != arm.after_position
                || old.subject.as_deref() != arm.subject
                || old.work_item_id.as_deref() != arm.work_item_id
            {
                return Err(InboxError::Invalid(
                    "wait key already has a different matcher",
                ));
            }
            tx.commit()?;
            return Ok(old);
        }
        if binding.spec.status == BindingStatus::Revoked {
            return Err(InboxError::BindingInactive(binding.spec.status));
        }
        let (_, floor) = positions(&tx, scope.owner_agent_id)?;
        validate_floor(arm.after_position, floor)?;
        // ACK state is intentionally not a predicate. A previously matched
        // entry never satisfies another wait, even if its route was cancelled.
        let matched = tx
            .query_row(
                "SELECT e.entry_id,e.position FROM inbox_entries e
                 WHERE e.owner_agent_id=?1 AND e.binding_id=?2 AND e.binding_generation=?3
                   AND e.position>?4 AND (?5 IS NULL OR e.subject=?5)
                   AND NOT EXISTS (SELECT 1 FROM inbox_wait_claims w
                     WHERE w.owner_agent_id=e.owner_agent_id AND w.binding_id=e.binding_id
                       AND w.binding_generation=e.binding_generation AND w.matched_entry_id=e.entry_id)
                 ORDER BY e.position LIMIT 1",
                params![scope.owner_agent_id, scope.binding_id, scope.generation, arm.after_position, arm.subject],
                |r| Ok(EntryRef { entry_id: r.get(0)?, position: r.get(1)? }),
            )
            .optional()?;
        let status = if matched.is_some() {
            WaitStatus::MatchedPending
        } else if matches!(
            binding.spec.status,
            BindingStatus::Opening | BindingStatus::Active | BindingStatus::Degraded
        ) {
            WaitStatus::Armed
        } else {
            return Err(InboxError::BindingInactive(binding.spec.status));
        };
        tx.execute(
            "INSERT INTO inbox_wait_claims (wait_id,wait_generation,owner_agent_id,work_item_id,
                binding_id,binding_generation,after_position,subject,matched_entry_id,
                matched_position,admission_status,created_at,updated_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?12)",
            params![
                arm.wait_id,
                arm.wait_generation,
                scope.owner_agent_id,
                arm.work_item_id,
                scope.binding_id,
                scope.generation,
                arm.after_position,
                arm.subject,
                matched.as_ref().map(|e| &e.entry_id),
                matched.as_ref().map(|e| e.position),
                status.sql(),
                stamp(now),
            ],
        )?;
        finish_claim(tx, key)
    }

    /// Read pending claims (non-destructive). A bridge may retry the same
    /// claim until it records admission or cancellation.
    pub fn take_matched_wait_claims(
        &self,
        owner: &str,
        limit: Option<u64>,
    ) -> Result<Vec<WaitClaim>> {
        let limit = limit
            .unwrap_or(self.config.default_page_limit)
            .min(self.config.max_page_limit);
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {CLAIM_COLUMNS} FROM inbox_wait_claims
             WHERE owner_agent_id=?1 AND admission_status='matched_pending'
             ORDER BY matched_position,rowid LIMIT ?2"
        ))?;
        let rows = stmt.query_map(params![owner, limit], read_claim)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn mark_wait_admitted(
        &mut self,
        key: WaitKey<'_>,
        now: DateTime<Utc>,
    ) -> Result<WaitClaim> {
        self.transition_wait(key, WaitStatus::Admitted, now)
    }

    pub fn cancel_wait_claim(&mut self, key: WaitKey<'_>, now: DateTime<Utc>) -> Result<WaitClaim> {
        self.transition_wait(key, WaitStatus::Cancelled, now)
    }

    fn transition_wait(
        &mut self,
        key: WaitKey<'_>,
        target: WaitStatus,
        now: DateTime<Utc>,
    ) -> Result<WaitClaim> {
        let tx = self.write()?;
        let old = claim(&tx, key)?.ok_or(InboxError::WaitNotFound)?;
        if old.admission_status == target {
            tx.commit()?;
            return Ok(old);
        }
        if !matches!(
            (old.admission_status, target),
            (WaitStatus::Armed, WaitStatus::Cancelled)
                | (
                    WaitStatus::MatchedPending,
                    WaitStatus::Cancelled | WaitStatus::Admitted
                )
        ) {
            return Err(InboxError::InvalidWaitTransition(old.admission_status));
        }
        tx.execute(
            "UPDATE inbox_wait_claims SET admission_status=?4,updated_at=?5
             WHERE wait_id=?1 AND wait_generation=?2 AND owner_agent_id=?3",
            params![
                key.wait_id,
                key.wait_generation,
                key.owner_agent_id,
                target.sql(),
                stamp(now)
            ],
        )?;
        finish_claim(tx, key)
    }
}

pub(crate) fn match_arrival(
    conn: &Connection,
    binding: &InboxBinding,
    subject: Option<&str>,
    entry: &EntryRef,
    now: &str,
) -> Result<()> {
    conn.execute(
        "UPDATE inbox_wait_claims
         SET matched_entry_id=?6,matched_position=?5,admission_status='matched_pending',updated_at=?7
         WHERE rowid=(SELECT rowid FROM inbox_wait_claims
             WHERE owner_agent_id=?1 AND binding_id=?2 AND binding_generation=?3
               AND (subject IS NULL OR subject=?4) AND after_position<?5
               AND admission_status='armed' ORDER BY created_at,rowid LIMIT 1)",
        params![
            binding.spec.owner_agent_id, binding.spec.binding_id, binding.generation,
            subject, entry.position, entry.entry_id, now,
        ],
    )?;
    Ok(())
}

fn finish_claim(tx: Transaction<'_>, key: WaitKey<'_>) -> Result<WaitClaim> {
    let updated = claim(&tx, key)?.ok_or(InboxError::WaitNotFound)?;
    tx.commit()?;
    Ok(updated)
}

fn claim(conn: &Connection, key: WaitKey<'_>) -> Result<Option<WaitClaim>> {
    if key.wait_generation > i64::MAX as u64 {
        return Err(InboxError::Invalid("wait generation out of range"));
    }
    let found = conn
        .query_row(
            &format!(
                "SELECT {CLAIM_COLUMNS} FROM inbox_wait_claims
                      WHERE wait_id=?1 AND wait_generation=?2"
            ),
            params![key.wait_id, key.wait_generation],
            read_claim,
        )
        .optional()?;
    match found {
        Some(c) if c.owner_agent_id != key.owner_agent_id => Err(InboxError::ScopeMismatch),
        other => Ok(other),
    }
}

fn read_claim(row: &Row<'_>) -> rusqlite::Result<WaitClaim> {
    Ok(WaitClaim {
        wait_id: row.get(0)?,
        wait_generation: row.get(1)?,
        owner_agent_id: row.get(2)?,
        work_item_id: row.get(3)?,
        binding_id: row.get(4)?,
        binding_generation: row.get(5)?,
        after_position: row.get(6)?,
        subject: row.get(7)?,
        matched: match row.get::<_, Option<String>>(8)? {
            Some(entry_id) => Some(EntryRef {
                entry_id,
                position: row.get(9)?,
            }),
            None => None,
        },
        admission_status: WaitStatus::read(row, 10)?,
        created_at: date(row, 11)?,
        updated_at: date(row, 12)?,
    })
}
