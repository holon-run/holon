//! Durable responsibility observations, daily reminder scan scheduling, and
//! ordinary internal-message outbox.
//! No model response is parsed and no age threshold deletes an identity.
use super::{migrations::timestamp, reclamation::*, RuntimeDb};
use crate::types::*;
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use rusqlite::{params, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};

/// Daily cadence for ordinary parent reminder candidate discovery (24h).
pub(crate) const SUBAGENT_REMINDER_SCAN_INTERVAL: chrono::Duration = chrono::Duration::hours(24);
/// Minimum continuous idle duration before an ordinary parent reminder may be emitted (7 × 24h).
pub(crate) const SUBAGENT_REMINDER_IDLE_THRESHOLD: chrono::Duration = chrono::Duration::days(7);
/// Minimum interval after a successful reminder delivery before reminding again for the same subagent (7 × 24h).
pub(crate) const SUBAGENT_REMINDER_REPEAT_INTERVAL: chrono::Duration = chrono::Duration::days(7);
/// Maximum parent reminder delivery rate: at most one delivered batch per parent per 24h.
pub(crate) const SUBAGENT_REMINDER_PARENT_DAILY_COOLDOWN: chrono::Duration =
    chrono::Duration::hours(24);
/// Maximum number of idle subagents combined into one parent reminder batch.
pub(crate) const SUBAGENT_REMINDER_MAX_BATCH_SIZE: usize = 16;
/// `runtime_metadata` key storing durable daily scan progress and next-due timestamp.
pub(crate) const SUBAGENT_REMINDER_SCAN_STATE_KEY: &str = "subagent_reminder_daily_scan_state";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CandidateFact {
    child: String,
    parent: String,
    incarnation: u64,
    evidence: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct ReminderDailyScanState {
    /// When `Some(cursor)`, a daily scan round is in progress and the next page
    /// resumes strictly after `cursor` (`""` starts from the beginning).
    /// When `None`, no round is active and the next round starts at `next_due_at`.
    pub in_progress_cursor: Option<String>,
    /// Timestamp when the active or most recent daily round started.
    pub round_started_at: Option<DateTime<Utc>>,
    /// Timestamp when the next daily scan round becomes due once idle.
    pub next_due_at: DateTime<Utc>,
    /// Timestamp when the most recent daily scan round completed.
    pub last_completed_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct ReminderScan {
    /// Whether this call actually executed a scan page (false when disabled or not yet due).
    pub ran: bool,
    /// Number of supervised children examined.
    pub observed: usize,
    /// Number of observation rows inserted, updated, or cleared.
    pub changed: usize,
    /// Whether more pages remain in the active daily scan round.
    pub has_more: bool,
    /// Persisted cursor after this call (`Some(...)` while a round still has pages).
    pub cursor: Option<String>,
    /// Next scheduled daily scan timestamp.
    pub next_due_at: Option<DateTime<Utc>>,
    /// Number of parent reminder outbox batches staged.
    pub staged_outbox: usize,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct OrphanSupervisionScan {
    pub observed: usize,
    pub changed: usize,
    pub cursor: Option<String>,
}

fn parse_utc(raw: &str) -> Result<DateTime<Utc>> {
    Ok(DateTime::parse_from_rfc3339(raw)
        .with_context(|| format!("invalid RFC3339 timestamp in reclamation table: {raw}"))?
        .with_timezone(&Utc))
}

fn load_daily_scan_state_tx(tx: &Transaction<'_>) -> Result<Option<ReminderDailyScanState>> {
    let raw: Option<String> = tx
        .query_row(
            "SELECT value FROM runtime_metadata WHERE key = ?1",
            [SUBAGENT_REMINDER_SCAN_STATE_KEY],
            |r| r.get(0),
        )
        .optional()?;
    raw.map(|json| {
        serde_json::from_str(&json)
            .context("decoding subagent reminder daily scan state from runtime_metadata")
    })
    .transpose()
}

fn save_daily_scan_state_tx(
    tx: &Transaction<'_>,
    state: &ReminderDailyScanState,
    now: DateTime<Utc>,
) -> Result<()> {
    let encoded = serde_json::to_string(state)?;
    let ts = timestamp(now);
    tx.execute(
        "INSERT INTO runtime_metadata (key, value, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?3)
         ON CONFLICT(key) DO UPDATE SET
           value = excluded.value,
           updated_at = excluded.updated_at",
        params![SUBAGENT_REMINDER_SCAN_STATE_KEY, encoded, ts],
    )?;
    Ok(())
}

fn fact_tx(tx: &Transaction<'_>, child: &str) -> Result<Option<CandidateFact>> {
    if !retirable_child_tx(tx, child)? {
        return Ok(None);
    }
    let relations =
        super::agent_relations::canonical_relations_from_connection(tx, child)?.unwrap();
    let supervision = relations.supervision.unwrap();
    let incarnation = tx.query_row(
        "SELECT COALESCE(json_extract(payload_json, '$.incarnation'), 1) FROM agent_identities WHERE agent_id = ?1",
        [child],
        |r| r.get(0),
    )?;
    // Include the current effective supervision edge, not creation lineage.
    // A transfer, supervision revision change, or incarnation change resets observation.
    let evidence = serde_json::to_string(&(
        idle_evidence_tx(tx, child)?,
        supervision.supervision_id,
        supervision.supervisor_agent_id.clone(),
        supervision.revision,
        relations.durability.as_ref().map(|d| d.revision),
        relations.lifecycle_attachment.as_ref().map(|a| a.revision),
    ))?;
    Ok(Some(CandidateFact {
        child: child.into(),
        parent: supervision.supervisor_agent_id,
        incarnation,
        evidence,
    }))
}

fn parent_can_receive_tx(tx: &Transaction<'_>, parent: &str) -> Result<bool> {
    let payload: Option<String> = tx
        .query_row(
            "SELECT s.payload_json FROM agent_states s JOIN agent_identities i USING(agent_id) WHERE i.agent_id = ?1 AND i.status = 'active'",
            [parent],
            |r| r.get(0),
        )
        .optional()?;
    let Some(payload) = payload else {
        return Ok(false);
    };
    let state: AgentState = serde_json::from_str(&payload)?;
    if state.status == AgentStatus::Stopped
        || state
            .turn_budget
            .as_ref()
            .is_some_and(|b| state.turn_index.saturating_sub(b.run_start_turn_index) >= b.max_turns)
    {
        return Ok(false);
    }
    let relations = super::agent_relations::canonical_relations_from_connection(tx, parent)?;
    Ok(relations.is_some_and(|r| {
        r.resolution == AgentCanonicalResolution::Resolved
            && r.capability_policy
                .is_some_and(|p| p.allows(AgentCapabilityFamily::AgentCreation))
    }))
}

/// Transient "parent is busy" state. Unlike [`parent_can_receive_tx`], which is
/// a durable eligibility gate, this only defers a reminder so a running parent
/// is not interrupted. Durable retention state (open work items, timers) is not
/// "busy".
fn parent_busy_blocker_tx(tx: &Transaction<'_>, parent: &str) -> Result<Option<String>> {
    let state: Option<(String, bool)> = tx
        .query_row(
            "SELECT s.payload_json, EXISTS(SELECT 1 FROM queue_entries
          WHERE agent_id=?1 AND status IN ('queued','interrupted'))
         FROM agent_states s JOIN agent_identities i USING(agent_id)
         WHERE i.agent_id=?1 AND i.status='active'",
            [parent],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((payload, pending)) = state else {
        return Ok(Some("parent_unavailable".into()));
    };
    let state: AgentState = serde_json::from_str(&payload)?;
    if matches!(
        state.status,
        AgentStatus::Booting | AgentStatus::AwakeRunning | AgentStatus::AwaitingTask
    ) || state.current_run_id.is_some()
        || pending
        || state.has_pending_wake()
    {
        return Ok(Some("parent_running".into()));
    }
    for (reason, sql) in [
        (
            "parent_active_task",
            "SELECT EXISTS(SELECT 1 FROM tasks WHERE owner_agent_id = ?1 AND status IN ('queued','running','cancelling'))",
        ),
        (
            "parent_queued_input",
            "SELECT EXISTS(SELECT 1 FROM queue_entries WHERE agent_id = ?1 AND status IN ('queued','dequeued','interrupted'))",
        ),
        (
            "parent_accepted_delivery",
            "SELECT EXISTS(SELECT 1 FROM agent_message_deliveries WHERE target_agent_id = ?1 AND state IN ('queued','dispatched'))",
        ),
    ] {
        if tx.query_row(sql, [parent], |row| row.get::<_, bool>(0))? {
            return Ok(Some(reason.into()));
        }
    }
    Ok(None)
}

fn record_orphaned_child_tx(tx: &Transaction<'_>, child: &str, now: DateTime<Utc>) -> Result<bool> {
    let Some(mut fact) = fact_tx(tx, child)? else {
        return Ok(false);
    };
    let parent_active: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM agent_identities WHERE agent_id = ?1 AND status = 'active')",
        [&fact.parent],
        |r| r.get(0),
    )?;
    if parent_active {
        return Ok(false);
    }
    super::agent_relations::transition_supervision_state_tx(
        tx,
        child,
        AgentSupervisionState::CleanupRequired,
        0,
        now,
    )?;
    fact = fact_tx(tx, child)?
        .expect("supervision remains canonical after cleanup-required transition");
    let blocker = idle_blocker_tx(tx, child)?;
    let previous: Option<(String, String, Option<String>, bool)> = tx
        .query_row(
            "SELECT parent_agent_id, evidence, blocker, orphaned
             FROM subagent_cleanup_observations
             WHERE child_agent_id = ?1",
            [child],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    match previous {
        Some((prev_parent, prev_evidence, prev_blocker, true))
            if prev_parent == fact.parent && prev_evidence == fact.evidence =>
        {
            if prev_blocker != blocker {
                tx.execute(
                    "UPDATE subagent_cleanup_observations SET blocker = ?2 WHERE child_agent_id = ?1",
                    params![child, blocker],
                )?;
                return Ok(true);
            }
            Ok(false)
        }
        _ => {
            tx.execute(
                "INSERT INTO subagent_cleanup_observations(
                    child_agent_id, parent_agent_id, evidence, observed_since,
                    next_reminder_at, blocker, orphaned, notice_id
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1, NULL)
                 ON CONFLICT(child_agent_id) DO UPDATE SET
                    parent_agent_id = excluded.parent_agent_id,
                    evidence = excluded.evidence,
                    observed_since = excluded.observed_since,
                    next_reminder_at = excluded.next_reminder_at,
                    blocker = excluded.blocker,
                    orphaned = 1,
                    notice_id = NULL",
                params![
                    child,
                    fact.parent,
                    fact.evidence,
                    timestamp(now),
                    timestamp(now + SUBAGENT_REMINDER_IDLE_THRESHOLD),
                    blocker,
                ],
            )?;
            Ok(true)
        }
    }
}

/// Revalidate every candidate in a pending parent outbox batch against current
/// supervision, incarnation, activity evidence, live execution blockers, and
/// the 7×24h continuous idle threshold (also catching upgraded legacy
/// short-window pending records).
fn validate_pending_outbox_candidates_tx(
    tx: &Transaction<'_>,
    parent: &str,
    message_id: &str,
    now: DateTime<Utc>,
) -> Result<bool> {
    let json: Option<String> = tx
        .query_row(
            "SELECT candidates_json
             FROM subagent_cleanup_outbox
             WHERE parent_agent_id = ?1 AND message_id = ?2 AND state = 'pending'",
            params![parent, message_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(json) = json else {
        return Ok(false);
    };
    let Ok(facts) = serde_json::from_str::<Vec<CandidateFact>>(&json) else {
        return Ok(false);
    };
    if facts.is_empty() {
        return Ok(false);
    }
    let mut all_valid = true;
    for fact in &facts {
        let current = fact_tx(tx, &fact.child)?;
        let fact_matches = current.as_ref().is_some_and(|c| {
            c.parent == parent
                && c.parent == fact.parent
                && c.incarnation == fact.incarnation
                && c.evidence == fact.evidence
        });
        if !fact_matches || execution_blocker_tx(tx, &fact.child)?.is_some() {
            all_valid = false;
            continue;
        }
        let obs: Option<(String, String, String, String, bool)> = tx
            .query_row(
                "SELECT parent_agent_id, evidence, observed_since, next_reminder_at, orphaned
                 FROM subagent_cleanup_observations
                 WHERE child_agent_id = ?1",
                [&fact.child],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;
        let Some((obs_parent, obs_evidence, observed_since_raw, next_reminder_raw, obs_orphaned)) =
            obs
        else {
            all_valid = false;
            continue;
        };
        if obs_orphaned || obs_parent != fact.parent || obs_evidence != fact.evidence {
            all_valid = false;
            continue;
        }
        let (Ok(observed_since), Ok(next_reminder_at)) = (
            parse_utc(&observed_since_raw),
            parse_utc(&next_reminder_raw),
        ) else {
            all_valid = false;
            continue;
        };
        let min_due = observed_since + SUBAGENT_REMINDER_IDLE_THRESHOLD;
        if next_reminder_at < min_due {
            // Upgrade legacy short-window observation (e.g. 600s grace) to the
            // 7×24h continuous idle threshold without advancing observed_since.
            tx.execute(
                "UPDATE subagent_cleanup_observations
                 SET next_reminder_at = ?2
                 WHERE child_agent_id = ?1 AND evidence = ?3 AND orphaned = 0",
                params![fact.child, timestamp(min_due), fact.evidence],
            )?;
            all_valid = false;
            continue;
        }
        if now < min_due || now < next_reminder_at {
            all_valid = false;
        }
    }
    Ok(all_valid)
}

impl RuntimeDb {
    /// Cheap read-only check whether the daily ordinary parent reminder scan is
    /// due (or resuming a persisted mid-round cursor).
    pub(crate) fn subagent_reminder_scan_is_due(&self, now: DateTime<Utc>) -> Result<bool> {
        let Some(state) = self.subagent_reminder_scan_state()? else {
            return Ok(true);
        };
        Ok(state.in_progress_cursor.is_some() || now >= state.next_due_at)
    }

    pub(crate) fn subagent_reminder_scan_state(&self) -> Result<Option<ReminderDailyScanState>> {
        self.with_read(|connection| {
            let tx = connection.unchecked_transaction()?;
            load_daily_scan_state_tx(&tx)
        })
    }

    /// Bounded keyset scan exclusively for orphaned supervised children whose
    /// current supervisor identity is no longer active. Kept separate from the
    /// daily parent reminder gate so operator orphan notices retain their
    /// original sweep cadence even when reminders are disabled or not due.
    pub(crate) fn scan_orphaned_subagent_supervisions(
        &self,
        after: Option<&str>,
        limit: usize,
        now: DateTime<Utc>,
    ) -> Result<OrphanSupervisionScan> {
        if limit == 0 {
            return Ok(OrphanSupervisionScan::default());
        }
        self.transaction(|tx| {
            let mut children = {
                let mut stmt = tx.prepare(
                    "SELECT s.child_agent_id
                     FROM agent_supervisions s
                     JOIN agent_identities child ON child.agent_id = s.child_agent_id
                     LEFT JOIN agent_identities parent
                       ON parent.agent_id = s.supervisor_agent_id
                      AND parent.status = 'active'
                     WHERE s.state IN ('active', 'cleanup_required')
                       AND child.status = 'active'
                       AND parent.agent_id IS NULL
                       AND s.supervision_id = (
                           SELECT latest.supervision_id
                           FROM agent_supervisions latest
                           WHERE latest.child_agent_id = s.child_agent_id
                           ORDER BY latest.revision DESC, latest.updated_at DESC, latest.supervision_id DESC
                           LIMIT 1
                       )
                       AND s.child_agent_id > ?1
                     ORDER BY s.child_agent_id ASC
                     LIMIT ?2",
                )?;
                let rows = stmt
                    .query_map(
                        params![
                            after.unwrap_or(""),
                            i64::try_from(limit.saturating_add(1)).unwrap_or(i64::MAX)
                        ],
                        |r| r.get::<_, String>(0),
                    )?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                rows
            };
            let has_more = children.len() > limit;
            if has_more {
                children.truncate(limit);
            }
            let mut outcome = OrphanSupervisionScan {
                observed: children.len(),
                changed: 0,
                cursor: if has_more {
                    children.last().cloned()
                } else {
                    None
                },
            };
            for child in children {
                if record_orphaned_child_tx(tx, &child, now)? {
                    outcome.changed += 1;
                }
            }
            Ok(outcome)
        })
    }

    /// Execute one bounded keyset page of the daily ordinary parent reminder
    /// discovery round, atomically persisting round progress and next-due
    /// schedule in `runtime_metadata`.
    ///
    /// - Returns `ran = false` without scanning when `reminders_enabled` is
    ///   false or the persisted `next_due_at` has not been reached and no
    ///   in-progress round cursor exists.
    /// - Resumes mid-round cursors across restarts without restarting or
    ///   dropping remaining pages.
    /// - When a round reaches its final page, sets `next_due_at = now + 24h`,
    ///   so multi-day downtime collapses into a single catch-up round and
    ///   restarts within 24h neither re-run completed rounds nor push out
    ///   `next_due_at`.
    pub(crate) fn scan_subagent_reminder_page(
        &self,
        limit: usize,
        now: DateTime<Utc>,
        reminders_enabled: bool,
    ) -> Result<ReminderScan> {
        if !reminders_enabled || limit == 0 {
            return Ok(ReminderScan::default());
        }
        self.transaction(|tx| {
            let state = load_daily_scan_state_tx(tx)?;
            let (after, round_started_at) = match &state {
                Some(existing) => match existing.in_progress_cursor.as_deref() {
                    Some(cursor) => (
                        cursor.to_string(),
                        existing.round_started_at.unwrap_or(now),
                    ),
                    None if now < existing.next_due_at => {
                        return Ok(ReminderScan {
                            ran: false,
                            next_due_at: Some(existing.next_due_at),
                            ..Default::default()
                        });
                    }
                    None => (String::new(), now),
                },
                None => (String::new(), now),
            };

            let mut children = {
                let mut stmt = tx.prepare(
                    "SELECT s.child_agent_id
                     FROM agent_supervisions s
                     JOIN agent_identities i ON i.agent_id = s.child_agent_id
                     WHERE s.state IN ('active', 'cleanup_required')
                       AND i.status = 'active'
                       AND s.supervision_id = (
                           SELECT latest.supervision_id
                           FROM agent_supervisions latest
                           WHERE latest.child_agent_id = s.child_agent_id
                           ORDER BY latest.revision DESC, latest.updated_at DESC, latest.supervision_id DESC
                           LIMIT 1
                       )
                       AND s.child_agent_id > ?1
                     ORDER BY s.child_agent_id ASC
                     LIMIT ?2",
                )?;
                let rows = stmt
                    .query_map(
                        params![
                            after,
                            i64::try_from(limit.saturating_add(1)).unwrap_or(i64::MAX)
                        ],
                        |r| r.get::<_, String>(0),
                    )?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                rows
            };
            let has_more = children.len() > limit;
            if has_more {
                children.truncate(limit);
            }
            let next_cursor = if has_more {
                children.last().cloned()
            } else {
                None
            };

            let mut outcome = ReminderScan {
                ran: true,
                observed: children.len(),
                changed: 0,
                has_more,
                cursor: next_cursor.clone(),
                next_due_at: None,
                staged_outbox: 0,
            };

            let mut parents = std::collections::BTreeSet::new();
            for child in children {
                let Some(fact) = fact_tx(tx, &child)? else {
                    continue;
                };
                let parent_active: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM agent_identities WHERE agent_id = ?1 AND status = 'active')",
                    [&fact.parent],
                    |r| r.get(0),
                )?;
                if !parent_active {
                    if record_orphaned_child_tx(tx, &child, now)? {
                        outcome.changed += 1;
                    }
                    continue;
                }
                // Active execution breaks the continuous idle streak. Clear any
                // non-orphaned idle observation so the 7-day clock starts fresh
                // once the child becomes idle again.
                if execution_blocker_tx(tx, &child)?.is_some() {
                    let deleted = tx.execute(
                        "DELETE FROM subagent_cleanup_observations
                         WHERE child_agent_id = ?1 AND orphaned = 0",
                        [&child],
                    )?;
                    if deleted > 0 {
                        outcome.changed += 1;
                    }
                    continue;
                }
                let blocker = idle_blocker_tx(tx, &child)?;
                let previous: Option<(String, String, String, String, Option<String>, bool)> = tx
                    .query_row(
                        "SELECT parent_agent_id, evidence, observed_since, next_reminder_at, blocker, orphaned
                         FROM subagent_cleanup_observations
                         WHERE child_agent_id = ?1",
                        [&child],
                        |r| {
                            Ok((
                                r.get(0)?,
                                r.get(1)?,
                                r.get(2)?,
                                r.get(3)?,
                                r.get(4)?,
                                r.get(5)?,
                            ))
                        },
                    )
                    .optional()?;
                match previous {
                    // Only identity/supervision/activity evidence, active execution,
                    // or orphan transitions restart the 7-day idle window. A changed
                    // retention hint refreshes blocker text without extending due time.
                    Some((
                        prev_parent,
                        prev_evidence,
                        prev_observed_since,
                        prev_next_reminder_at,
                        prev_blocker,
                        false,
                    )) if prev_parent == fact.parent && prev_evidence == fact.evidence => {
                        match (
                            parse_utc(&prev_observed_since),
                            parse_utc(&prev_next_reminder_at),
                        ) {
                            (Ok(observed_since), Ok(next_reminder_at)) => {
                                let min_due = observed_since + SUBAGENT_REMINDER_IDLE_THRESHOLD;
                                if next_reminder_at < min_due {
                                    tx.execute(
                                        "UPDATE subagent_cleanup_observations
                                         SET next_reminder_at = ?2, blocker = ?3
                                         WHERE child_agent_id = ?1",
                                        params![child, timestamp(min_due), blocker],
                                    )?;
                                    outcome.changed += 1;
                                } else if prev_blocker != blocker {
                                    tx.execute(
                                        "UPDATE subagent_cleanup_observations
                                         SET blocker = ?2
                                         WHERE child_agent_id = ?1",
                                        params![child, blocker],
                                    )?;
                                    outcome.changed += 1;
                                }
                            }
                            _ => {
                                tx.execute(
                                    "UPDATE subagent_cleanup_observations
                                     SET observed_since = ?2, next_reminder_at = ?3, blocker = ?4
                                     WHERE child_agent_id = ?1",
                                    params![
                                        child,
                                        timestamp(now),
                                        timestamp(now + SUBAGENT_REMINDER_IDLE_THRESHOLD),
                                        blocker,
                                    ],
                                )?;
                                outcome.changed += 1;
                            }
                        }
                    }
                    _ => {
                        tx.execute(
                            "INSERT INTO subagent_cleanup_observations(
                                child_agent_id, parent_agent_id, evidence, observed_since,
                                next_reminder_at, blocker, orphaned, notice_id
                             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, NULL)
                             ON CONFLICT(child_agent_id) DO UPDATE SET
                                parent_agent_id = excluded.parent_agent_id,
                                evidence = excluded.evidence,
                                observed_since = excluded.observed_since,
                                next_reminder_at = excluded.next_reminder_at,
                                blocker = excluded.blocker,
                                orphaned = 0,
                                notice_id = NULL",
                            params![
                                child,
                                fact.parent,
                                fact.evidence,
                                timestamp(now),
                                timestamp(now + SUBAGENT_REMINDER_IDLE_THRESHOLD),
                                blocker,
                            ],
                        )?;
                        outcome.changed += 1;
                    }
                }
                parents.insert(fact.parent);
            }

            for parent in parents {
                if !parent_can_receive_tx(tx, &parent)? {
                    continue;
                }
                let previous: Option<(String, String, String)> = tx
                    .query_row(
                        "SELECT message_id, state, created_at
                         FROM subagent_cleanup_outbox
                         WHERE parent_agent_id = ?1",
                        [&parent],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .optional()?;
                if let Some((id, state, created)) = previous {
                    if state == "pending" {
                        let already_queued: bool = tx.query_row(
                            "SELECT EXISTS(SELECT 1 FROM queue_entries WHERE message_id = ?1)",
                            [&id],
                            |r| r.get(0),
                        )?;
                        if already_queued
                            || validate_pending_outbox_candidates_tx(tx, &parent, &id, now)?
                        {
                            continue;
                        }
                        // Pending batch became stale (e.g. activity/transfer/incarnation
                        // change or upgraded short-window record): settle without
                        // consuming quota, then evaluate current due candidates.
                        tx.execute(
                            "UPDATE subagent_cleanup_outbox
                             SET state = 'settled'
                             WHERE message_id = ?1 AND state = 'pending'",
                            [&id],
                        )?;
                    } else if state == "queued" {
                        let in_queue: bool = tx.query_row(
                            "SELECT EXISTS(SELECT 1 FROM queue_entries WHERE message_id = ?1 AND status IN ('queued','dequeued','interrupted'))",
                            [&id],
                            |r| r.get(0),
                        )?;
                        let within_daily_cooldown = parse_utc(&created)
                            .map(|delivered_at| {
                                now < delivered_at + SUBAGENT_REMINDER_PARENT_DAILY_COOLDOWN
                            })
                            .unwrap_or(false);
                        if in_queue || within_daily_cooldown {
                            continue;
                        }
                    }
                    // `state == "settled"` means a previous batch was invalidated
                    // before delivery and must not consume parent daily quota.
                }

                let due = {
                    let mut stmt = tx.prepare(
                        "SELECT o.child_agent_id, o.evidence, o.observed_since, o.next_reminder_at
                         FROM subagent_cleanup_observations o
                         JOIN agent_identities i ON i.agent_id = o.child_agent_id
                         WHERE o.parent_agent_id = ?1
                           AND o.orphaned = 0
                           AND i.status = 'active'
                           AND o.next_reminder_at <= ?2
                         ORDER BY o.next_reminder_at ASC, o.child_agent_id ASC
                         LIMIT ?3",
                    )?;
                    let rows = stmt
                        .query_map(
                            params![
                                parent,
                                timestamp(now + chrono::Duration::seconds(1)),
                                i64::try_from(SUBAGENT_REMINDER_MAX_BATCH_SIZE).unwrap_or(16),
                            ],
                            |r| {
                                Ok((
                                    r.get::<_, String>(0)?,
                                    r.get::<_, String>(1)?,
                                    r.get::<_, String>(2)?,
                                    r.get::<_, String>(3)?,
                                ))
                            },
                        )?
                        .collect::<rusqlite::Result<Vec<_>>>()?;
                    rows
                };
                let mut facts = Vec::new();
                let mut hints = std::collections::BTreeMap::new();
                for (child, evidence, observed_since_raw, next_reminder_raw) in due {
                    let (Ok(observed_since), Ok(next_reminder_at)) =
                        (parse_utc(&observed_since_raw), parse_utc(&next_reminder_raw))
                    else {
                        continue;
                    };
                    if now < observed_since + SUBAGENT_REMINDER_IDLE_THRESHOLD
                        || now < next_reminder_at
                    {
                        continue;
                    }
                    let Some(fact) = fact_tx(tx, &child)? else {
                        tx.execute(
                            "DELETE FROM subagent_cleanup_observations
                             WHERE child_agent_id = ?1 AND orphaned = 0",
                            [&child],
                        )?;
                        continue;
                    };
                    // Only live execution suppresses a reminder. Retention state
                    // (open work items, timers) is attached as informational context.
                    if fact.parent == parent
                        && fact.evidence == evidence
                        && execution_blocker_tx(tx, &child)?.is_none()
                    {
                        hints.insert(child.clone(), idle_blocker_tx(tx, &child)?);
                        facts.push(fact);
                    }
                }
                if facts.is_empty() {
                    continue;
                }
                let list = facts
                    .iter()
                    .map(|f| match hints.get(&f.child).and_then(|hint| hint.as_deref()) {
                        Some(reason) => format!("{} (incarnation {}, {})", f.child, f.incarnation, reason),
                        None => format!("{} (incarnation {})", f.child, f.incarnation),
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                let message = MessageEnvelope::new(
                    &parent,
                    MessageKind::InternalFollowup,
                    MessageOrigin::System {
                        subsystem: "subagent_reclamation".into(),
                    },
                    AuthorityClass::RuntimeInstruction,
                    Priority::Background,
                    MessageBody::Text {
                        text: format!(
                            "Supervised subagents have been continuously idle for at least 7 days: {list}. \
                             You may continue to keep any subagent whose context or ongoing work is still needed; \
                             this reminder does not require or urge deletion. Retention state such as an open work item \
                             or timer is informational context only. If you decide a subagent is no longer needed, \
                             use ListSubagents with include_cleanup=true to inspect current identity and blockers, \
                             and DeleteAgent only when safe and appropriate. No special reply format is required; \
                             taking no action leaves every subagent retained and never authorizes deletion."
                        ),
                    },
                )
                .with_admission(
                    MessageDeliverySurface::RuntimeSystem,
                    AdmissionContext::RuntimeOwned,
                );
                // Weekly per-subagent quota and daily parent quota are NOT
                // consumed here; they advance only when `acknowledge_subagent_reminder`
                // confirms actual delivery into the parent's queue.
                tx.execute(
                    "INSERT INTO subagent_cleanup_outbox(
                        parent_agent_id, message_id, created_at, state, message_json, candidates_json
                     ) VALUES (?1, ?2, ?3, 'pending', ?4, ?5)
                     ON CONFLICT(parent_agent_id) DO UPDATE SET
                        message_id = excluded.message_id,
                        created_at = excluded.created_at,
                        state = excluded.state,
                        message_json = excluded.message_json,
                        candidates_json = excluded.candidates_json",
                    params![
                        parent,
                        message.id,
                        timestamp(now),
                        serde_json::to_string(&message)?,
                        serde_json::to_string(&facts)?,
                    ],
                )?;
                outcome.staged_outbox += 1;
            }

            let next_state = if has_more {
                ReminderDailyScanState {
                    in_progress_cursor: next_cursor,
                    round_started_at: Some(round_started_at),
                    next_due_at: round_started_at + SUBAGENT_REMINDER_SCAN_INTERVAL,
                    last_completed_at: state.as_ref().and_then(|s| s.last_completed_at),
                }
            } else {
                ReminderDailyScanState {
                    in_progress_cursor: None,
                    round_started_at: Some(round_started_at),
                    next_due_at: now + SUBAGENT_REMINDER_SCAN_INTERVAL,
                    last_completed_at: Some(now),
                }
            };
            outcome.next_due_at = Some(next_state.next_due_at);
            save_daily_scan_state_tx(tx, &next_state, now)?;
            Ok(outcome)
        })
    }

    /// Run bounded pages until the currently due daily scan round reaches its
    /// final page (or return immediately when disabled / not yet due).
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn scan_subagent_reminder_round(
        &self,
        page_limit: usize,
        now: DateTime<Utc>,
        reminders_enabled: bool,
    ) -> Result<ReminderScan> {
        let mut total = ReminderScan::default();
        loop {
            let page = self.scan_subagent_reminder_page(page_limit, now, reminders_enabled)?;
            if !page.ran {
                total.next_due_at = page.next_due_at;
                return Ok(total);
            }
            total.ran = true;
            total.observed += page.observed;
            total.changed += page.changed;
            total.staged_outbox += page.staged_outbox;
            total.has_more = page.has_more;
            total.cursor = page.cursor;
            total.next_due_at = page.next_due_at;
            if !page.has_more {
                return Ok(total);
            }
        }
    }

    /// A durable outbox ID is reused across enqueue/ack crashes.
    pub(crate) fn pending_subagent_reminders(
        &self,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<MessageEnvelope>> {
        self.with_read(|connection| {
            let mut stmt = connection.prepare(
                "SELECT message_json FROM subagent_cleanup_outbox WHERE state='pending' AND \
                parent_agent_id NOT LIKE 'operator:%' AND parent_agent_id>?1 ORDER BY \
                parent_agent_id LIMIT ?2",
            )?;
            let rows = stmt
                .query_map(params![after.unwrap_or(""), limit], |r| {
                    r.get::<_, String>(0)
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows.into_iter()
                .map(|s| Ok(serde_json::from_str(&s)?))
                .collect()
        })
    }

    /// Pre-delivery recheck for a staged parent reminder.
    ///
    /// - Defers without settling when the parent is stopped, budget-exhausted,
    ///   lacks `AgentCreation`, or is transiently busy.
    /// - Treats an already durable `queue_entries` row as authoritative on replay.
    /// - Settles without delivering (and without consuming quota) when any
    ///   candidate changed activity/incarnation/supervision, has active execution,
    ///   or fails the 7×24h continuous idle threshold (including upgraded legacy
    ///   short-window pending records).
    pub(crate) fn subagent_reminder_is_current(
        &self,
        message: &MessageEnvelope,
        now: DateTime<Utc>,
    ) -> Result<bool> {
        self.transaction(|tx| {
            // An already durable queue admission is authoritative on replay.
            // Check it before live parent checks: the admitted reminder itself
            // may be what makes the parent busy or stopped, and an idempotent
            // replay must not fail as stale.
            let queued: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM queue_entries WHERE message_id = ?1)",
                [&message.id],
                |r| r.get(0),
            )?;
            if queued {
                return Ok(true);
            }
            if !parent_can_receive_tx(tx, &message.agent_id)? {
                return Ok(false);
            }
            if parent_busy_blocker_tx(tx, &message.agent_id)?.is_some() {
                // Defer, do not settle: the outbox is retried when the parent is idle.
                return Ok(false);
            }
            if !validate_pending_outbox_candidates_tx(tx, &message.agent_id, &message.id, now)? {
                tx.execute(
                    "UPDATE subagent_cleanup_outbox
                     SET state = 'settled'
                     WHERE message_id = ?1 AND state = 'pending'",
                    [&message.id],
                )?;
                return Ok(false);
            }
            Ok(true)
        })
    }

    /// Record actual delivery of a pending parent reminder or operator notice.
    ///
    /// For ordinary parent reminders, this is the sole place that consumes the
    /// parent's 24h daily delivery slot and advances each reminded subagent's
    /// `next_reminder_at` by 7×24h from actual delivery time `now`.
    pub(crate) fn acknowledge_subagent_reminder(&self, id: &str, now: DateTime<Utc>) -> Result<()> {
        self.transaction(|tx| {
            let row: Option<(String, String)> = tx
                .query_row(
                    "SELECT parent_agent_id, candidates_json
                     FROM subagent_cleanup_outbox
                     WHERE message_id = ?1 AND state = 'pending'",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((parent_agent_id, candidates_json)) = row else {
                return Ok(());
            };
            tx.execute(
                "UPDATE subagent_cleanup_outbox
                 SET state = 'queued', created_at = ?2
                 WHERE message_id = ?1 AND state = 'pending'",
                params![id, timestamp(now)],
            )?;
            if !parent_agent_id.starts_with("operator:") {
                let facts: Vec<CandidateFact> = serde_json::from_str(&candidates_json)?;
                let next_at = timestamp(now + SUBAGENT_REMINDER_REPEAT_INTERVAL);
                for fact in facts {
                    tx.execute(
                        "UPDATE subagent_cleanup_observations
                         SET next_reminder_at = ?2
                         WHERE child_agent_id = ?1
                           AND parent_agent_id = ?3
                           AND evidence = ?4
                           AND orphaned = 0",
                        params![fact.child, next_at, fact.parent, fact.evidence],
                    )?;
                }
            }
            Ok(())
        })
    }

    #[cfg(test)]
    pub(crate) fn subagent_cleanup_candidates(
        &self,
        parent: &str,
        limit: usize,
    ) -> Result<Vec<SubagentCleanupCandidate>> {
        self.with_read(|connection| {
            let tx = connection.unchecked_transaction()?;
            let children = {
                let mut stmt = tx.prepare(
                    "SELECT s.child_agent_id
                     FROM agent_supervisions s
                     WHERE s.supervisor_agent_id = ?1
                       AND s.state IN ('active','cleanup_required')
                       AND s.supervision_id = (
                           SELECT latest.supervision_id
                           FROM agent_supervisions latest
                           WHERE latest.child_agent_id = s.child_agent_id
                           ORDER BY latest.revision DESC, latest.updated_at DESC, latest.supervision_id DESC
                           LIMIT 1
                       )
                     ORDER BY s.child_agent_id
                     LIMIT ?2",
                )?;
                let rows = stmt
                    .query_map(params![parent, limit], |r| r.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                rows
            };
            let mut candidates = Vec::new();
            for child in children {
                if let Some(fact) = fact_tx(&tx, &child)? {
                    let observed_since = tx
                        .query_row(
                            "SELECT observed_since FROM subagent_cleanup_observations WHERE child_agent_id=?1 AND evidence=?2",
                            params![child, fact.evidence],
                            |r| r.get(0),
                        )
                        .optional()?;
                    candidates.push(SubagentCleanupCandidate {
                        agent_id: child,
                        incarnation: fact.incarnation,
                        blocker: parent_cleanup_blocker_tx(&tx, &fact.child)?,
                        observed_since,
                    });
                }
            }
            Ok(candidates)
        })
    }

    /// Persist the exact operator brief before publication so retries keep its ID.
    pub(crate) fn orphan_cleanup_notice(
        &self,
        operator: &str,
        limit: usize,
    ) -> Result<Option<BriefRecord>> {
        self.transaction(|tx| {
            let existing: Option<String> = tx
                .query_row(
                    "SELECT message_json FROM subagent_cleanup_outbox WHERE parent_agent_id=?1 AND state='pending'",
                    [format!("operator:{operator}")],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(json) = existing {
                return Ok(Some(serde_json::from_str(&json)?));
            }
            let children = {
                let mut stmt = tx.prepare(
                    "SELECT o.child_agent_id, o.parent_agent_id FROM subagent_cleanup_observations \
                    o JOIN agent_identities i ON i.agent_id = o.child_agent_id WHERE o.orphaned = 1 \
                    AND o.notice_id IS NULL AND i.status = 'active' ORDER BY o.child_agent_id LIMIT \
                    ?1",
                )?;
                let rows = stmt
                    .query_map([limit], |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                rows
            };
            let failures = {
                let mut stmt = tx.prepare(
                    "SELECT j.payload_json FROM agent_deletion_jobs j WHERE \
                    j.status='retryable_failed' AND \
                    json_extract(j.payload_json,'$.mode')='parent_cleanup' AND \
                    json_extract(j.payload_json,'$.attempts')>=3 AND NOT EXISTS(SELECT 1 FROM \
                    subagent_cleanup_failure_notices n WHERE n.notice_key=j.deletion_id || ':' \
                    || j.phase || ':' || \
                    COALESCE(json_extract(j.payload_json,'$.last_error'),'')) ORDER BY \
                    j.updated_at,j.deletion_id LIMIT ?1",
                )?;
                let rows = stmt
                    .query_map([limit], |r| r.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                rows.into_iter()
                    .map(|json| serde_json::from_str::<AgentDeletionJob>(&json))
                    .collect::<serde_json::Result<Vec<_>>>()?
            };
            if children.is_empty() && failures.is_empty() {
                return Ok(None);
            }
            let mut descriptions = children
                .iter()
                .map(|(child, parent)| format!("{child} (parent {parent} unavailable)"))
                .collect::<Vec<_>>();
            descriptions.extend(failures.iter().map(|j| {
                format!(
                    "{} (cleanup {:?} repeatedly blocked: {})",
                    j.agent_id,
                    j.phase,
                    j.last_error.as_deref().unwrap_or("unknown failure")
                )
            }));
            let text = descriptions.join(", ");
            let brief = BriefRecord::new(
                operator,
                BriefKind::Ack,
                format!(
                    "Subagent cleanup requires operator attention: {text}. Unresolved supervision \
                    or failed cleanup needs review through the authorized control plane. No \
                    automatic age-based deletion is performed."
                ),
                None,
                None,
            );
            tx.execute(
                "INSERT INTO \
                subagent_cleanup_outbox(parent_agent_id,message_id,created_at,state,message_json,candidates_json) \
                VALUES(?1,?2,?3,'pending',?4,'[]') ON CONFLICT(parent_agent_id) DO UPDATE \
                SET \
                message_id=excluded.message_id,created_at=excluded.created_at,state=excluded.state,message_json=excluded.message_json",
                params![
                    format!("operator:{operator}"),
                    brief.id,
                    timestamp(brief.created_at),
                    serde_json::to_string(&brief)?
                ],
            )?;
            for (child, _) in children {
                tx.execute(
                    "UPDATE subagent_cleanup_observations SET notice_id=?2 WHERE child_agent_id=?1",
                    params![child, brief.id],
                )?;
            }
            for job in failures {
                let phase = serde_json::to_value(job.phase)?
                    .as_str()
                    .unwrap()
                    .to_string();
                let key = format!(
                    "{}:{}:{}",
                    job.deletion_id,
                    phase,
                    job.last_error.as_deref().unwrap_or("")
                );
                tx.execute(
                    "INSERT OR IGNORE INTO subagent_cleanup_failure_notices(notice_key,brief_id) VALUES(?1,?2)",
                    params![key, brief.id],
                )?;
            }
            Ok(Some(brief))
        })
    }
}

#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
mod tests;
