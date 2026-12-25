//! Pending-queue management API (issue #5859): diagnostics, promote, inject,
//! and discard.
//!
//! All actions compete atomically with queue claim/admission through the
//! writer transaction. Views are metadata-only and never decode message
//! bodies. See docs/rfcs/queue-management-api.md.

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use holon_client::wire::{
    DiscardQueueMessageResponse, InjectQueueMessageResponse, PromoteQueueMessageResponse,
    QueueInjectionState, QueueInjectionStatus, QueueMessageAction, QueueMessageInspection,
    QueueMessageSummary, QueueMessagesPage, QueueMessagesQuery,
};
use holon_domain::{AuditEvent, Priority};
use holon_storage::codec::{parse_timestamp, timestamp};
use rusqlite::{params, Connection, OptionalExtension, Transaction};

use super::input_withdrawal::{withdraw_input, InputWithdrawalError};
use super::RuntimeDb;

/// Rejection of a queue-management action with a stable machine code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueMessageActionRejection {
    pub code: &'static str,
    pub message: String,
}

impl std::fmt::Display for QueueMessageActionRejection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for QueueMessageActionRejection {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueueMessageActionError {
    NotFound,
    Rejected(QueueMessageActionRejection),
}

const PRIORITY_RANK: &str =
    "CASE q.priority WHEN 'interject' THEN 0 WHEN 'next' THEN 1 WHEN 'normal' THEN 2 ELSE 3 END";

fn priority_wire(priority: &str) -> Priority {
    serde_json::from_value(serde_json::Value::String(priority.to_owned()))
        .unwrap_or(Priority::Normal)
}

fn priority_filter_value(priority: Priority) -> String {
    serde_json::to_value(priority)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_else(|| "normal".into())
}

struct PendingRow {
    message_id: String,
    priority: String,
    status: String,
    kind: Option<String>,
    origin_kind: Option<String>,
    work_item_id: Option<String>,
    task_id: Option<String>,
    message_seq: Option<i64>,
    created_at: String,
    enqueued_at: Option<String>,
    operator_barrier: bool,
    task_rejoin: bool,
    result_scanner: bool,
    recovery_owner: Option<String>,
    lineage_root: Option<String>,
    updated_at: String,
    payload_json: String,
}

const PENDING_COLUMNS: &str = "q.message_id, q.priority, q.status,
        json_extract(m.payload_json,'$.kind'),
        json_extract(m.payload_json,'$.origin.kind'),
        json_extract(m.payload_json,'$.work_item_id'),
        json_extract(m.payload_json,'$.origin.task_id'),
        o.message_seq, COALESCE(m.created_at, q.created_at), q.created_at,
        COALESCE(o.operator_barrier,0), COALESCE(o.task_rejoin,0),
        COALESCE(o.result_scanner,0), o.recovery_owner, o.lineage_root,
        q.updated_at, q.payload_json";

const PENDING_SOURCE: &str = "FROM queue_entries q
         LEFT JOIN messages m ON m.agent_id=q.agent_id AND m.evidence_id=q.message_id
         LEFT JOIN queue_dispatch_order o ON o.agent_id=q.agent_id AND o.message_id=q.message_id";

fn map_pending_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<PendingRow> {
    Ok(PendingRow {
        message_id: row.get(0)?,
        priority: row.get(1)?,
        status: row.get(2)?,
        kind: row.get(3)?,
        origin_kind: row.get(4)?,
        work_item_id: row.get(5)?,
        task_id: row.get(6)?,
        message_seq: row.get(7)?,
        created_at: row.get(8)?,
        enqueued_at: row.get::<_, Option<String>>(9)?,
        operator_barrier: row.get(10)?,
        task_rejoin: row.get(11)?,
        result_scanner: row.get(12)?,
        recovery_owner: row.get(13)?,
        lineage_root: row.get(14)?,
        updated_at: row.get(15)?,
        payload_json: row.get(16)?,
    })
}

fn waiting_ms(created_at: &str, now: DateTime<Utc>) -> u64 {
    parse_timestamp(created_at)
        .map(|created| now.signed_duration_since(created).num_milliseconds().max(0) as u64)
        .unwrap_or(0)
}

impl PendingRow {
    fn summary(&self, now: DateTime<Utc>, position: u64) -> QueueMessageSummary {
        QueueMessageSummary {
            message_id: self.message_id.clone(),
            priority: priority_wire(&self.priority),
            status: self.status.clone(),
            kind: self.kind.clone(),
            origin_kind: self.origin_kind.clone(),
            authority_class: None,
            delivery_surface: None,
            work_item_id: self.work_item_id.clone(),
            task_id: self.task_id.clone(),
            created_at: self.created_at.clone(),
            enqueued_at: self.enqueued_at.clone(),
            waiting_ms: waiting_ms(&self.created_at, now),
            position_in_priority: position,
        }
    }
}

fn pending_filters(priority: &Option<String>, query: &QueueMessagesQuery) -> (String, Vec<String>) {
    let mut filters = String::new();
    let mut args: Vec<String> = Vec::new();
    if let Some(priority) = priority {
        args.push(priority.clone());
        filters.push_str(&format!(" AND q.priority = ?{}", args.len() + 1));
    }
    if let Some(origin) = &query.origin_kind {
        args.push(origin.clone());
        filters.push_str(&format!(
            " AND COALESCE(json_extract(m.payload_json,'$.origin.kind'),'') = ?{}",
            args.len() + 1
        ));
    }
    if let Some(created_before) = &query.created_before {
        args.push(created_before.clone());
        filters.push_str(&format!(
            " AND COALESCE(m.created_at, q.created_at) <= ?{}",
            args.len() + 1
        ));
    }
    (filters, args)
}

impl RuntimeDb {
    /// Dispatch-ordered metadata view of pending queue entries.
    pub fn queue_messages(
        &self,
        agent_id: &str,
        query: &QueueMessagesQuery,
    ) -> Result<Option<QueueMessagesPage>> {
        let offset = query
            .cursor_offset()
            .map_err(anyhow::Error::msg)?
            .unwrap_or(0);
        let limit = usize::from(query.limit.unwrap_or(50).clamp(1, 200));
        let priority = query
            .priority
            .as_ref()
            .map(|p| priority_filter_value(p.clone()));
        let now = Utc::now();
        self.with_read(|conn| {
            let (filters, filter_args) = pending_filters(&priority, query);
            let total: i64 = {
                let mut args: Vec<String> = vec![agent_id.to_owned()];
                args.extend(filter_args.iter().cloned());
                conn.query_row(
                    &format!(
                        "SELECT COUNT(*) FROM queue_entries q
                         LEFT JOIN messages m ON m.agent_id=q.agent_id AND m.evidence_id=q.message_id
                         WHERE q.agent_id=?1 AND q.status IN ('queued','interrupted'){filters}"
                    ),
                    rusqlite::params_from_iter(args.iter().map(|a| a.as_str())),
                    |row| row.get(0),
                )?
            };
            let mut entries = Vec::new();
            {
                let mut args: Vec<String> = vec![agent_id.to_owned()];
                args.extend(filter_args.iter().cloned());
                let offset_index = args.len() + 1;
                let limit_index = args.len() + 2;
                let mut bound: Vec<Box<dyn rusqlite::types::ToSql>> =
                    args.iter().map(|a| Box::new(a.clone()) as Box<dyn rusqlite::types::ToSql>).collect();
                bound.push(Box::new(offset as i64));
                bound.push(Box::new(limit as i64));
                let sql = format!(
                    "SELECT {PENDING_COLUMNS},
                            ROW_NUMBER() OVER (
                                PARTITION BY q.priority
                                ORDER BY COALESCE(o.message_seq, 9223372036854775807),
                                         q.created_at, q.message_id
                            ) AS class_position
                     {PENDING_SOURCE}
                     WHERE q.agent_id=?1 AND q.status IN ('queued','interrupted'){filters}
                     ORDER BY {PRIORITY_RANK},
                              COALESCE(o.message_seq, 9223372036854775807),
                              q.created_at, q.message_id
                     LIMIT ?{} OFFSET ?{}",
                    limit_index,
                    offset_index
                );
                let mut statement = conn.prepare(&sql)?;
                let rows = statement.query_map(
                    rusqlite::params_from_iter(bound.iter().map(|a| a.as_ref())),
                    |row| Ok((map_pending_row(row)?, row.get::<_, i64>(17)?)),
                )?;
                for row in rows {
                    let (pending, position) = row?;
                    entries.push(pending.summary(now, position.saturating_sub(1) as u64));
                }
            }
            let next_cursor = if (offset as usize + entries.len()) < total as usize
                && entries.len() == limit
            {
                Some((offset + entries.len() as u64).to_string())
            } else {
                None
            };
            Ok(Some(QueueMessagesPage {
                agent_id: agent_id.to_owned(),
                total: total.max(0) as u64,
                entries,
                next_cursor,
            }))
        })
    }

    /// Extended diagnostics for one pending queue entry.
    pub fn inspect_queue_message(
        &self,
        agent_id: &str,
        message_id: &str,
    ) -> Result<Option<QueueMessageInspection>> {
        let now = Utc::now();
        self.with_read(|conn| {
            let pending = conn
                .query_row(
                    &format!(
                        "SELECT {PENDING_COLUMNS} {PENDING_SOURCE}
                         WHERE q.agent_id=?1 AND q.message_id=?2
                           AND q.status IN ('queued','interrupted')"
                    ),
                    params![agent_id, message_id],
                    map_pending_row,
                )
                .optional()?;
            let Some(pending) = pending else {
                return Ok(None);
            };
            let injection = injection_status_tx(conn, agent_id, &pending)?;
            let position = class_position_tx(conn, agent_id, &pending)?;
            let entry = pending.summary(now, position);
            let mut available_actions = Vec::new();
            let mut notes = Vec::new();
            if pending.priority != "interject" {
                available_actions.push(QueueMessageAction::Promote);
            } else {
                notes.push("interject priority is above `next`; promotion does not apply".into());
            }
            let injectable = pending.priority != "interject"
                && pending.kind.as_deref() != Some("task_result")
                && pending.origin_kind.as_deref() != Some("timer")
                && !pending.operator_barrier
                && pending.status == "queued";
            if injectable {
                available_actions.push(QueueMessageAction::Inject);
            } else {
                notes.push(format!(
                    "inject unavailable (status={}, kind={:?}, origin={:?}, operator_barrier={})",
                    pending.status, pending.kind, pending.origin_kind, pending.operator_barrier
                ));
            }
            match discard_class(&pending) {
                DiscardClass::Operator | DiscardClass::Droppable => {
                    available_actions.push(QueueMessageAction::Discard)
                }
                DiscardClass::Barrier(code, note) => notes.push(format!("{code}: {note}")),
            }
            if pending.status == "interrupted" {
                notes.push("entry is interrupted and waits for recovery before admission".into());
            }
            if pending.task_rejoin {
                notes.push(
                    "task-rejoin barrier: settlement owns this entry; discard is rejected".into(),
                );
            }
            if pending.result_scanner || pending.lineage_root.is_some() {
                notes.push(
                    "recovery barrier: discard is rejected while recovery owns this entry".into(),
                );
            }
            if let Some(owner) = &pending.recovery_owner {
                notes.push(format!("recovery owner: {owner}"));
            }
            Ok(Some(QueueMessageInspection {
                entry,
                message_seq: pending.message_seq,
                available_actions,
                injection_request: injection,
                notes,
            }))
        })
    }

    /// Promote a pending entry to the head of the `next` priority class.
    /// Durable: the ordering hint survives restart via `queue_dispatch_order`.
    pub fn promote_queue_message(
        &self,
        agent_id: &str,
        message_id: &str,
        now: DateTime<Utc>,
    ) -> Result<Result<PromoteQueueMessageResponse, QueueMessageActionError>> {
        self.transaction(|tx| {
            let pending = load_pending_tx(tx, agent_id, message_id)?;
            let Some(pending) = pending else {
                return Ok(Err(QueueMessageActionError::NotFound));
            };
            if pending.priority == "interject" {
                return Ok(Err(QueueMessageActionError::Rejected(
                    QueueMessageActionRejection {
                        code: "interject_not_promotable",
                        message: "interject priority is above `next` and cannot be promoted"
                            .into(),
                    },
                )));
            }
            let previous_priority = Some(priority_wire(&pending.priority));
            if pending.priority == "next" {
                let ahead = class_position_tx(tx, agent_id, &pending)?;
                if ahead == 0 {
                    // Idempotent: still reports readiness so callers can
                    // request re-evaluation without mutating state.
                    return Ok(Ok(PromoteQueueMessageResponse {
                        agent_id: agent_id.to_owned(),
                        message_id: message_id.to_owned(),
                        promoted: false,
                        previous_priority,
                        at_head: true,
                        still_pending: true,
                    }));
                }
            }
            let head_seq: i64 = tx.query_row(
                "SELECT COALESCE(MIN(COALESCE(o.message_seq, 9223372036854775807)), 0) - 1
                 FROM queue_dispatch_order o
                 JOIN queue_entries q ON q.agent_id=o.agent_id AND q.message_id=o.message_id
                 WHERE o.agent_id=?1 AND q.priority='next'
                   AND q.status IN ('queued','interrupted') AND q.message_id != ?2",
                params![agent_id, message_id],
                |row| row.get(0),
            )?;
            let updated_at = timestamp(now);
            let updated = tx
                .execute(
                    "UPDATE queue_entries
                        SET priority='next', updated_at=?3, payload_json=?4
                      WHERE agent_id=?1 AND message_id=?2
                        AND status IN ('queued','interrupted') AND priority != 'interject'",
                    params![
                        agent_id,
                        message_id,
                        updated_at,
                        rewritten_payload_json(
                            &pending.payload_json,
                            &pending.status,
                            &updated_at,
                            Some("next")
                        )?
                    ],
                )
                .context("promote queue entry")?;
            if updated != 1 {
                return Ok(Err(QueueMessageActionError::Rejected(
                    QueueMessageActionRejection {
                        code: "already_claimed",
                        message: "claim raced the promotion; re-inspect the entry".into(),
                    },
                )));
            }
            let ordered = tx.execute(
                "UPDATE queue_dispatch_order SET message_seq=?3
                  WHERE agent_id=?1 AND message_id=?2",
                params![agent_id, message_id, head_seq],
            )?;
            if ordered == 0 {
                tx.execute(
                    "INSERT OR IGNORE INTO queue_dispatch_order (
                        agent_id, message_id, message_seq, created_at,
                        task_rejoin, operator_barrier, operator_label,
                        recovery_owner, result_scanner, lineage_root
                     ) VALUES (?1,?2,?3,?4,0,0,0,NULL,0,NULL)",
                    params![agent_id, message_id, head_seq, updated_at],
                )?;
            }
            let still_pending: bool = tx.query_row(
                "SELECT status IN ('queued','interrupted') FROM queue_entries
                  WHERE agent_id=?1 AND message_id=?2",
                params![agent_id, message_id],
                |row| row.get(0),
            )?;
            let at_head: i64 = tx.query_row(
                "SELECT COUNT(*) FROM queue_entries q
                 LEFT JOIN queue_dispatch_order o ON o.agent_id=q.agent_id AND o.message_id=q.message_id
                 WHERE q.agent_id=?1 AND q.status IN ('queued','interrupted') AND q.priority='next'
                   AND q.message_id != ?2
                   AND COALESCE(o.message_seq, 9223372036854775807) <= ?3",
                params![agent_id, message_id, head_seq],
                |row| row.get(0),
            )?;
            let event = AuditEvent::legacy(
                "queue_message_promoted",
                serde_json::json!({
                    "agent_id": agent_id,
                    "message_id": message_id,
                    "previous_priority": pending.priority,
                    "promoted_at": updated_at,
                }),
            );
            super::evidence::append_audit_event_tx(tx, Some(agent_id), &event)?;
            Ok(Ok(PromoteQueueMessageResponse {
                agent_id: agent_id.to_owned(),
                message_id: message_id.to_owned(),
                promoted: true,
                previous_priority,
                at_head: at_head == 0,
                still_pending,
            }))
        })
    }

    /// Request safe-point injection of a queued message into the currently
    /// open turn. The request is an ordering hint; delivery goes through the
    /// ordinary live-input attachment path exactly once.
    pub fn inject_queue_message(
        &self,
        agent_id: &str,
        message_id: &str,
        expected_turn_id: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<Result<InjectQueueMessageResponse, QueueMessageActionError>> {
        self.transaction(|tx| {
            let pending = load_pending_tx(tx, agent_id, message_id)?;
            let Some(pending) = pending else {
                return Ok(Err(QueueMessageActionError::NotFound));
            };
            if pending.status != "queued" {
                return Ok(Err(QueueMessageActionError::Rejected(
                    QueueMessageActionRejection {
                        code: "not_injectable",
                        message: format!(
                            "only queued entries can be injected (status: {})",
                            pending.status
                        ),
                    },
                )));
            }
            if pending.priority == "interject"
                || pending.kind.as_deref() == Some("task_result")
                || pending.origin_kind.as_deref() == Some("timer")
                || pending.operator_barrier
            {
                return Ok(Err(QueueMessageActionError::Rejected(
                    QueueMessageActionRejection {
                        code: "not_injectable",
                        message: "message does not meet interjection conditions (interject \
                                  priority, task result, timer wake, or operator barrier)"
                            .into(),
                    },
                )));
            }
            let open_turn: Option<String> = open_turn_id_tx(tx, agent_id)?;
            let Some(turn_id) = open_turn else {
                return Ok(Err(QueueMessageActionError::Rejected(
                    QueueMessageActionRejection {
                        code: "no_active_turn",
                        message: "no open turn; queued input is delivered by normal dispatch"
                            .into(),
                    },
                )));
            };
            if let Some(expected) = expected_turn_id {
                if expected != turn_id {
                    return Ok(Err(QueueMessageActionError::Rejected(
                        QueueMessageActionRejection {
                            code: "turn_changed",
                            message: format!(
                                "expected turn {expected} is not the open turn {turn_id}; \
                                 injection never retargets to another turn"
                            ),
                        },
                    )));
                }
            }
            let existing: Option<String> = tx
                .query_row(
                    "SELECT turn_id FROM queue_injection_requests
                      WHERE agent_id=?1 AND message_id=?2",
                    params![agent_id, message_id],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(requested_turn) = existing {
                if requested_turn != turn_id {
                    return Ok(Err(QueueMessageActionError::Rejected(
                        QueueMessageActionRejection {
                            code: "turn_changed",
                            message: format!(
                                "injection request targeted turn {requested_turn} which is no \
                                 longer the open turn; refusing to retarget"
                            ),
                        },
                    )));
                }
                return Ok(Ok(InjectQueueMessageResponse {
                    agent_id: agent_id.to_owned(),
                    message_id: message_id.to_owned(),
                    turn_id,
                    state: injection_state(&pending),
                    first_request: false,
                }));
            }
            tx.execute(
                "INSERT INTO queue_injection_requests (agent_id, message_id, turn_id, requested_at)
                 VALUES (?1,?2,?3,?4)",
                params![agent_id, message_id, turn_id, timestamp(now)],
            )?;
            let event = AuditEvent::legacy(
                "queue_message_inject_requested",
                serde_json::json!({
                    "agent_id": agent_id,
                    "message_id": message_id,
                    "turn_id": turn_id,
                    "requested_at": timestamp(now),
                }),
            );
            super::evidence::append_audit_event_tx(tx, Some(agent_id), &event)?;
            Ok(Ok(InjectQueueMessageResponse {
                agent_id: agent_id.to_owned(),
                message_id: message_id.to_owned(),
                turn_id,
                state: QueueInjectionState::Requested,
                first_request: true,
            }))
        })
    }

    /// Discard a pending queue entry. Operator input keeps the withdrawal
    /// guarantee (terminal `withdrawn`, body deleted); other origins end in
    /// terminal `dropped` with the body retained for audit.
    pub fn discard_queue_message(
        &self,
        agent_id: &str,
        message_id: &str,
        reason: &str,
        confirm: bool,
        now: DateTime<Utc>,
    ) -> Result<Result<DiscardQueueMessageResponse, QueueMessageActionError>> {
        let trimmed = reason.trim().to_owned();
        if trimmed.is_empty() {
            return Ok(Err(QueueMessageActionError::Rejected(
                QueueMessageActionRejection {
                    code: "reason_required",
                    message: "discard requires an explicit reason for the audit trail".into(),
                },
            )));
        }
        // Operator input delegates to the withdrawal contract, then records
        // the discard reason on top of the withdrawal audit.
        let origin_kind: Option<String> = self.with_read(|conn| {
            Ok(conn
                .query_row(
                    "SELECT json_extract(payload_json,'$.origin.kind') FROM messages
                      WHERE evidence_id=?1 AND agent_id=?2",
                    params![message_id, agent_id],
                    |row| row.get(0),
                )
                .optional()?
                .flatten())
        })?;
        if origin_kind.as_deref() == Some("operator") {
            if !confirm {
                return Ok(Err(QueueMessageActionError::Rejected(
                    QueueMessageActionRejection {
                        code: "confirm_required",
                        message: "discarding operator-submitted input requires confirm=true; \
                                  the exclusive body will be deleted"
                            .into(),
                    },
                )));
            }
            let withdrawal = withdraw_input(self, agent_id, message_id, now)?;
            let outcome = match withdrawal {
                Ok(outcome) => outcome,
                Err(InputWithdrawalError::NotFound) => {
                    return Ok(Err(QueueMessageActionError::NotFound))
                }
                Err(InputWithdrawalError::NotOperatorInput) => {
                    return Ok(Err(QueueMessageActionError::Rejected(
                        QueueMessageActionRejection {
                            code: "not_discardable",
                            message: "message reclassified concurrently; re-inspect the entry"
                                .into(),
                        },
                    )))
                }
                Err(InputWithdrawalError::AlreadyClaimed { status }) => {
                    return Ok(Err(QueueMessageActionError::Rejected(
                        QueueMessageActionRejection {
                            code: "already_claimed",
                            message: format!(
                                "input already claimed for execution (status: {status}); stop \
                                 the execution and delete the turn after settlement"
                            ),
                        },
                    )))
                }
            };
            let discarded_at = outcome.withdrawn_at.clone();
            // The discard reason marker is written in a separate transaction
            // after the withdrawal commit: a crash between the two loses only
            // this reason annotation, never the withdrawal audit trail itself.
            // Accepted trade-off (see #5859 review); the withdrawal contract
            // remains the source of truth for the terminal state.
            self.transaction(|tx| {
                append_discard_audit_event_tx(
                    tx,
                    agent_id,
                    message_id,
                    &discarded_at,
                    "withdrawn",
                    &trimmed,
                )?;
                // Withdrawal is terminal: the injection request is consumed.
                consume_injection_request_tx(tx, agent_id, message_id)?;
                Ok(())
            })?;
            return Ok(Ok(DiscardQueueMessageResponse {
                agent_id: agent_id.to_owned(),
                message_id: message_id.to_owned(),
                status: "withdrawn".into(),
                discarded_at,
                first_discard: outcome.first_withdrawal,
                reason: trimmed.clone(),
            }));
        }
        self.transaction(|tx| {
            let pending = load_pending_tx(tx, agent_id, message_id)?;
            let Some(pending) = pending else {
                return Ok(Err(QueueMessageActionError::NotFound));
            };
            if pending.status == "dropped" || pending.status == "withdrawn" {
                return Ok(Ok(DiscardQueueMessageResponse {
                    agent_id: agent_id.to_owned(),
                    message_id: message_id.to_owned(),
                    status: pending.status.clone(),
                    discarded_at: pending.updated_at.clone(),
                    first_discard: false,
                    reason: trimmed.clone(),
                }));
            }
            if pending.status != "queued" {
                return Ok(Err(QueueMessageActionError::Rejected(
                    QueueMessageActionRejection {
                        code: "already_claimed",
                        message: format!(
                            "message already claimed for execution (status: {}); stop the \
                             execution and settle the turn instead",
                            pending.status
                        ),
                    },
                )));
            }
            match discard_class(&pending) {
                DiscardClass::Operator => {
                    return Ok(Err(QueueMessageActionError::Rejected(
                        QueueMessageActionRejection {
                            code: "confirm_required",
                            message: "operator input routed to the withdrawal contract; \
                                      confirm=true is required"
                                .into(),
                        },
                    )))
                }
                DiscardClass::Droppable => {}
                DiscardClass::Barrier(code, note) => {
                    return Ok(Err(QueueMessageActionError::Rejected(
                        QueueMessageActionRejection {
                            code,
                            message: note,
                        },
                    )))
                }
            }
            let discarded_at = timestamp(now);
            let updated = tx
                .execute(
                    "UPDATE queue_entries
                        SET status='dropped', updated_at=?3, payload_json=?4
                      WHERE agent_id=?1 AND message_id=?2 AND status='queued'",
                    params![
                        agent_id,
                        message_id,
                        discarded_at,
                        rewritten_payload_json(
                            &pending.payload_json,
                            "dropped",
                            &discarded_at,
                            None
                        )?
                    ],
                )
                .context("discard queue entry")?;
            if updated != 1 {
                return Ok(Err(QueueMessageActionError::Rejected(
                    QueueMessageActionRejection {
                        code: "already_claimed",
                        message: "claim raced the discard; re-inspect the entry".into(),
                    },
                )));
            }
            // Drop is terminal: the injection request is consumed.
            consume_injection_request_tx(tx, agent_id, message_id)?;
            append_discard_audit_event_tx(
                tx,
                agent_id,
                message_id,
                &discarded_at,
                "dropped",
                &trimmed,
            )?;
            Ok(Ok(DiscardQueueMessageResponse {
                agent_id: agent_id.to_owned(),
                message_id: message_id.to_owned(),
                status: "dropped".into(),
                discarded_at,
                first_discard: true,
                reason: trimmed.clone(),
            }))
        })
    }
}

enum DiscardClass {
    Operator,
    Droppable,
    Barrier(&'static str, String),
}

fn discard_class(pending: &PendingRow) -> DiscardClass {
    if pending.origin_kind.as_deref() == Some("operator") {
        return DiscardClass::Operator;
    }
    if pending.origin_kind.as_deref() == Some("timer") {
        return DiscardClass::Barrier(
            "timer_wake",
            "timer wake messages cannot be discarded: dropping one would silently lose the \
             wake; cancel the timer instead"
                .into(),
        );
    }
    if pending.task_rejoin || pending.kind.as_deref() == Some("task_result") {
        return DiscardClass::Barrier(
            "task_result_barrier",
            "task-result rejoin messages cannot be discarded; resolve the task or stop the \
             dependent turn instead"
                .into(),
        );
    }
    if pending.result_scanner || pending.lineage_root.is_some() {
        return DiscardClass::Barrier(
            "recovery_barrier",
            "recovery-owned messages cannot be discarded while startup recovery owns them".into(),
        );
    }
    DiscardClass::Droppable
}

fn load_pending_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    message_id: &str,
) -> Result<Option<PendingRow>> {
    Ok(tx
        .query_row(
            &format!(
                "SELECT {PENDING_COLUMNS} {PENDING_SOURCE}
                 WHERE q.agent_id=?1 AND q.message_id=?2"
            ),
            params![agent_id, message_id],
            map_pending_row,
        )
        .optional()?)
}

fn class_position_tx(conn: &Connection, agent_id: &str, pending: &PendingRow) -> Result<u64> {
    let ahead: i64 = conn.query_row(
        "SELECT COUNT(*) FROM queue_entries q
         LEFT JOIN queue_dispatch_order o ON o.agent_id=q.agent_id AND o.message_id=q.message_id
         WHERE q.agent_id=?1 AND q.status IN ('queued','interrupted') AND q.priority=?2
           AND (COALESCE(o.message_seq, 9223372036854775807) < ?3
                OR (COALESCE(o.message_seq, 9223372036854775807) = ?3
                    AND (q.created_at < ?4
                         OR (q.created_at = ?4 AND q.message_id < ?5))))",
        params![
            agent_id,
            pending.priority,
            pending.message_seq.unwrap_or(i64::MAX),
            pending.created_at,
            pending.message_id
        ],
        |row| row.get(0),
    )?;
    Ok(ahead.max(0) as u64)
}

fn open_turn_id_tx(tx: &Transaction<'_>, agent_id: &str) -> Result<Option<String>> {
    Ok(tx
        .query_row(
            "SELECT turn_id FROM turn_records
              WHERE agent_id=?1 AND terminal_kind IS NULL
              ORDER BY turn_index DESC, created_at DESC LIMIT 1",
            params![agent_id],
            |row| row.get(0),
        )
        .optional()?)
}

fn injection_state(pending: &PendingRow) -> QueueInjectionState {
    if pending.status == "queued" || pending.status == "interrupted" {
        QueueInjectionState::Requested
    } else {
        QueueInjectionState::Received
    }
}

fn injection_status_tx(
    conn: &Connection,
    agent_id: &str,
    pending: &PendingRow,
) -> Result<Option<QueueInjectionStatus>> {
    let existing: Option<(String, String)> = conn
        .query_row(
            "SELECT turn_id, requested_at FROM queue_injection_requests
              WHERE agent_id=?1 AND message_id=?2",
            params![agent_id, pending.message_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    Ok(
        existing.map(|(turn_id, requested_at)| QueueInjectionStatus {
            turn_id,
            requested_at,
            state: injection_state(pending),
        }),
    )
}

fn rewritten_payload_json(
    payload_json: &str,
    status: &str,
    updated_at: &str,
    priority: Option<&str>,
) -> Result<String> {
    let mut payload: serde_json::Value = serde_json::from_str(payload_json)?;
    if let Some(record) = payload.as_object_mut() {
        record.insert("status".into(), serde_json::Value::String(status.into()));
        record.insert(
            "updated_at".into(),
            serde_json::Value::String(updated_at.into()),
        );
        if let Some(priority) = priority {
            record.insert(
                "priority".into(),
                serde_json::Value::String(priority.into()),
            );
        }
    }
    Ok(serde_json::to_string(&payload)?)
}

fn append_discard_audit_event_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    message_id: &str,
    discarded_at: &str,
    status: &str,
    reason: &str,
) -> Result<()> {
    let event = AuditEvent::legacy(
        "queue_message_discarded",
        serde_json::json!({
            "agent_id": agent_id,
            "message_id": message_id,
            "discarded_at": discarded_at,
            "status": status,
            "reason": reason,
        }),
    );
    super::evidence::append_audit_event_tx(tx, Some(agent_id), &event)?;
    Ok(())
}

/// Message ids with pending injection requests for the given turn, used only
/// as an ordering hint by live input attachment. Admission rules are
/// unaffected. Scoping to the turn the request targeted keeps a settled
/// turn's requests from hoisting messages in later turns (RFC §4: queue
/// admission consumes the request exactly once).
pub(crate) fn requested_injection_message_ids_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    turn_id: &str,
) -> Result<Vec<String>> {
    let mut statement = tx.prepare(
        "SELECT message_id FROM queue_injection_requests WHERE agent_id=?1 AND turn_id=?2",
    )?;
    let rows = statement.query_map(params![agent_id, turn_id], |row| row.get(0))?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}

/// Consume an injection request when its message is admitted by a claim or
/// reaches a terminal discard state. Idempotent; deliberately not an error
/// when no request exists.
pub(crate) fn consume_injection_request_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    message_id: &str,
) -> Result<()> {
    tx.execute(
        "DELETE FROM queue_injection_requests WHERE agent_id=?1 AND message_id=?2",
        params![agent_id, message_id],
    )?;
    Ok(())
}

/// Consume injection requests targeted at a turn that settles without
/// admitting them. Idempotent.
pub(crate) fn consume_injection_requests_for_turn_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    turn_id: &str,
) -> Result<()> {
    tx.execute(
        "DELETE FROM queue_injection_requests WHERE agent_id=?1 AND turn_id=?2",
        params![agent_id, turn_id],
    )?;
    Ok(())
}
