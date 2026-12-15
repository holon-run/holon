use crate::*;
use chrono::TimeDelta;
use rusqlite::params;

impl InboxStore {
    /// Return the committed head to cover if the bridge successfully admits
    /// this wake. This read does not claim or dispatch anything.
    pub fn list_due_agent_wakes(&self, now: DateTime<Utc>) -> Result<Vec<DueWake>> {
        let mut stmt = self.conn.prepare(
            "SELECT owner_agent_id,eligible_wake_position,head_position,wake_instance,discharged_position FROM inbox_agent_state
             WHERE eligible_wake_position>discharged_position
               AND (wake_hold_until IS NULL OR wake_hold_until<=?1)
               AND (next_wake_retry_at IS NULL OR next_wake_retry_at<=?1)
             ORDER BY owner_agent_id",
        )?;
        let due = stmt.query_map([stamp(now)], |row| {
            Ok(DueWake {
                owner_agent_id: row.get(0)?,
                eligible_wake_position: row.get(1)?,
                through_position: row.get(2)?,
                instance: row.get(3)?,
                after_position: row.get(4)?,
            })
        })?;
        Ok(due.collect::<rusqlite::Result<_>>()?)
    }

    pub fn mark_wake_discharged(
        &mut self,
        owner: &str,
        through_position: u64,
        now: DateTime<Utc>,
    ) -> Result<()> {
        self.discharge_wake(owner, None, through_position, now)
    }

    pub fn discharge_batch(&mut self, wake: &DueWake, now: DateTime<Utc>) -> Result<()> {
        self.discharge_wake(
            &wake.owner_agent_id,
            Some(&wake.instance),
            wake.through_position,
            now,
        )
    }

    fn discharge_wake(
        &mut self,
        owner: &str,
        instance: Option<&str>,
        through_position: u64,
        now: DateTime<Utc>,
    ) -> Result<()> {
        let tx = self.write()?;
        let (head_position, _) = read::positions(&tx, owner)?;
        if through_position > head_position {
            return Err(InboxError::PositionBeyondHead { head_position });
        }
        // A newer eligible event may have committed between listing and
        // discharge. Its window belongs to the next dispatch.
        tx.execute(
            "UPDATE inbox_agent_state SET discharged_position=?2,
                 wake_window_started_at=CASE WHEN eligible_wake_position<=?2
                     THEN NULL ELSE wake_window_started_at END,
                 wake_hold_until=CASE WHEN eligible_wake_position<=?2
                     THEN NULL ELSE wake_hold_until END,
                 wake_attempts=0,next_wake_retry_at=NULL,last_wake_error=NULL,updated_at=?3
             WHERE owner_agent_id=?1 AND discharged_position<?2 AND (?4 IS NULL OR wake_instance=?4)",
            params![owner, through_position, stamp(now), instance],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Record a sanitized bridge failure while there is still a pending wake.
    /// Bridge callers serialize submissions/retries per owner.
    pub fn record_wake_failure(
        &mut self,
        owner: &str,
        error: &str,
        next_retry_at: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> Result<()> {
        let tx = self.write()?;
        tx.execute(
            "UPDATE inbox_agent_state SET wake_attempts=wake_attempts+1,next_wake_retry_at=?2,
                 last_wake_error=?3,updated_at=?4
             WHERE owner_agent_id=?1 AND eligible_wake_position>discharged_position",
            params![owner, stamp(next_retry_at), error, stamp(now)],
        )?;
        tx.commit()?;
        Ok(())
    }
}

pub(crate) fn advance_gate(
    conn: &Connection,
    binding: &InboxBinding,
    class: WakeClass,
    position: u64,
    now: DateTime<Utc>,
) -> Result<()> {
    if binding.spec.notify_policy == NotifyPolicy::Quiet || class == WakeClass::RecordOnly {
        return Ok(());
    }
    let owner = &binding.spec.owner_agent_id;
    match (class, binding.spec.quiet_window_ms) {
        (WakeClass::Immediate, _) => {
            conn.execute(
                "UPDATE inbox_agent_state SET eligible_wake_position=?2,
                     wake_hold_until=NULL,wake_window_started_at=NULL WHERE owner_agent_id=?1",
                params![owner, position],
            )?;
        }
        (WakeClass::Windowed, 0) => {
            conn.execute(
                "UPDATE inbox_agent_state SET eligible_wake_position=?2 WHERE owner_agent_id=?1",
                params![owner, position],
            )?;
        }
        (WakeClass::Windowed, quiet_ms) => {
            let started = conn
                .query_row(
                    "SELECT wake_window_started_at FROM inbox_agent_state WHERE owner_agent_id=?1",
                    [owner],
                    |row| opt_date(row, 0),
                )?
                .unwrap_or(now);
            let quiet = advance_time(now, TimeDelta::milliseconds(quiet_ms as i64))?;
            let hold_until = if binding.spec.max_hold_ms == 0 {
                quiet
            } else {
                let cap = advance_time(
                    started,
                    TimeDelta::milliseconds(binding.spec.max_hold_ms as i64),
                )?;
                cap.min(quiet)
            };
            conn.execute(
                "UPDATE inbox_agent_state SET eligible_wake_position=?2,wake_window_started_at=?3,
                     wake_hold_until=?4 WHERE owner_agent_id=?1",
                params![owner, position, stamp(started), stamp(hold_until)],
            )?;
        }
        (WakeClass::RecordOnly, _) => unreachable!(),
    }
    Ok(())
}
