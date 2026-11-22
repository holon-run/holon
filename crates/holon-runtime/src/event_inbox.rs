//! Experimental host-only inbox. A plugin can supply event data, not routing
//! authority. No daemon, agent tool or public HTTP surface enables this yet.
pub mod mcp;

use std::path::Path;

use anyhow::{ensure, Context, Result};
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub const PAGE_LIMIT: usize = 50;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Event {
    pub event_id: String,
    pub name: String,
    pub timestamp: DateTime<Utc>,
    pub data: Value,
}

#[derive(Debug, PartialEq)]
pub struct Delivery {
    pub position: i64,
    pub event: Event,
    pub notified: bool,
    pub consumed: bool,
}

/// Operator-approved concrete binding; plugin responses never populate it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Binding {
    pub owner: String,
    pub installation: String,
    pub name: String,
    pub arguments: Map<String, Value>,
}

#[derive(Debug)]
pub struct PollPosition {
    binding: Binding,
    cursor: Option<String>,
    revision: i64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PollPage {
    result_type: String,
    events: Vec<Event>,
    cursor: Value, // required field, even when null
    truncated: bool,
    has_more: bool,
    next_poll_ms: Option<u64>,
}

#[derive(Debug, PartialEq)]
pub struct Receipt {
    pub inserted: usize,
    pub has_more: bool,
    pub next_poll_ms: Option<u64>,
    /// Sticky until a future explicit reconciliation flow.
    pub gap_detected: bool,
}

pub struct Inbox(Connection);

impl Inbox {
    /// Use a host-owned local database, separate from the runtime scheduler DB.
    pub fn open(path: &Path) -> Result<Self> {
        let db = Connection::open(path)?;
        db.execute_batch(
            "PRAGMA foreign_keys=ON;
             CREATE TABLE IF NOT EXISTS event_binding (
                id TEXT PRIMARY KEY, binding TEXT NOT NULL,
                cursor TEXT, revision INTEGER NOT NULL DEFAULT 0,
                gap INTEGER NOT NULL DEFAULT 0
             );
             CREATE TABLE IF NOT EXISTS event_delivery (
                position INTEGER PRIMARY KEY,
                binding_id TEXT NOT NULL REFERENCES event_binding(id),
                event_id TEXT NOT NULL, event TEXT NOT NULL,
                notified INTEGER NOT NULL DEFAULT 0,
                consumed INTEGER NOT NULL DEFAULT 0,
                UNIQUE(binding_id,event_id)
             );
             CREATE INDEX IF NOT EXISTS event_delivery_by_binding
                ON event_delivery(binding_id,position);",
        )?;
        Ok(Self(db))
    }

    /// Ensure a stable local subscription. A different installation/owner or
    /// filter must be given a different handle, never a cursor from this one.
    pub fn bind(&mut self, id: &str, binding: &Binding) -> Result<()> {
        ensure!(
            [id, &binding.owner, &binding.installation, &binding.name]
                .iter()
                .all(|s| !s.trim().is_empty()),
            "empty binding identity"
        );
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let stored: Option<String> = tx
            .query_row("SELECT binding FROM event_binding WHERE id=?1", [id], |r| {
                r.get(0)
            })
            .optional()?;
        if let Some(stored) = stored {
            ensure!(
                serde_json::from_str::<Binding>(&stored)? == *binding,
                "binding conflict"
            );
        } else {
            tx.execute(
                "INSERT INTO event_binding(id,binding) VALUES (?1,?2)",
                params![id, serde_json::to_string(binding)?],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    fn position(&self, owner: &str, id: &str) -> Result<PollPosition> {
        let (binding, cursor, revision): (String, Option<String>, i64) = self.0.query_row(
            "SELECT binding,cursor,revision FROM event_binding WHERE id=?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        let binding: Binding = serde_json::from_str(&binding)?;
        ensure!(
            binding.owner == owner,
            "inbox binding does not belong to caller"
        );
        Ok(PollPosition {
            binding,
            cursor,
            revision,
        })
    }

    fn accept(&mut self, id: &str, expected: &PollPosition, page: PollPage) -> Result<Receipt> {
        let cursor = match &page.cursor {
            Value::String(cursor) if !cursor.is_empty() => Some(cursor.as_str()),
            // Deliberate MVP boundary: this first slice requires replay.
            _ => anyhow::bail!("replayable MCP polling requires a nonempty cursor"),
        };
        ensure!(
            page.result_type == "complete",
            "unsupported MCP poll result type"
        );
        ensure!(
            page.events.len() <= PAGE_LIMIT,
            "MCP poll exceeded maxEvents"
        );
        ensure!(
            expected.cursor.is_some() || page.events.is_empty(),
            "bootstrap returned historical events"
        );
        ensure!(
            !(page.has_more || !page.events.is_empty()) || cursor != expected.cursor.as_deref(),
            "MCP poll did not advance its cursor"
        );
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        ensure!(
            tx.execute(
                "UPDATE event_binding SET cursor=?2,revision=revision+1,gap=gap OR ?3
                 WHERE id=?1 AND revision=?4",
                params![id, cursor, page.truncated, expected.revision],
            )? == 1,
            "stale poll response"
        );
        let mut inserted = 0;
        for event in page.events {
            ensure!(
                event.name == expected.binding.name,
                "event outside the bound name"
            );
            ensure!(!event.event_id.trim().is_empty(), "empty event ID");
            inserted += tx.execute(
                "INSERT INTO event_delivery(binding_id,event_id,event) VALUES (?1,?2,?3)
                 ON CONFLICT(binding_id,event_id) DO NOTHING",
                params![id, event.event_id, serde_json::to_string(&event)?],
            )?;
        }
        let gap_detected =
            tx.query_row("SELECT gap FROM event_binding WHERE id=?1", [id], |r| {
                r.get(0)
            })?;
        tx.commit()?;
        Ok(Receipt {
            inserted,
            has_more: page.has_more,
            next_poll_ms: page.next_poll_ms.map(|ms| ms.max(1_000)),
            gap_detected,
        })
    }

    /// Read history, including consumed occurrences; used for position-based waits.
    pub fn list(&self, owner: &str, id: &str, after: i64) -> Result<Vec<Delivery>> {
        self.rows(owner, id, after, false)
    }

    /// Durable notification intents. The host can coalesce them before sending.
    pub fn pending_notifications(&self, owner: &str, id: &str) -> Result<Vec<Delivery>> {
        self.rows(owner, id, 0, true)
    }

    fn rows(&self, owner: &str, id: &str, after: i64, pending_only: bool) -> Result<Vec<Delivery>> {
        self.position(owner, id)?;
        let mut stmt = self.0.prepare(
            "SELECT position,event,notified,consumed FROM event_delivery
             WHERE binding_id=?1 AND position>?2 AND (NOT ?3 OR (NOT notified AND NOT consumed))
             ORDER BY position LIMIT ?4",
        )?;
        let mut rows = stmt.query(params![id, after, pending_only, PAGE_LIMIT])?;
        let mut deliveries = Vec::new();
        while let Some(row) = rows.next()? {
            deliveries.push(Delivery {
                position: row.get(0)?,
                event: serde_json::from_str(&row.get::<_, String>(1)?)?,
                notified: row.get(2)?,
                consumed: row.get(3)?,
            });
        }
        Ok(deliveries)
    }

    pub fn mark_notified(&self, owner: &str, id: &str, position: i64) -> Result<()> {
        self.mark(owner, id, position, false)
    }

    /// Agent consumption is a local acknowledgement, not an MCP message.
    pub fn ack(&self, owner: &str, id: &str, position: i64) -> Result<()> {
        self.mark(owner, id, position, true)
    }

    fn mark(&self, owner: &str, id: &str, position: i64, consume: bool) -> Result<()> {
        self.position(owner, id)?;
        let changed = self.0.execute(
            if consume {
                "UPDATE event_delivery SET consumed=1 WHERE binding_id=?1 AND position=?2"
            } else {
                "UPDATE event_delivery SET notified=1 WHERE binding_id=?1 AND position=?2"
            },
            params![id, position],
        )?;
        (changed == 1)
            .then_some(())
            .context("unknown inbox delivery")
    }
}
