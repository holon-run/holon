//! Experimental host-side inbox. Never trusts plugin-supplied execution identity.
//! This is not wired into the production runtime's transition transaction.
use std::path::Path;

use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub const PROFILE: &str = "holon.events/0.1";

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Event {
    pub event_id: String,
    pub source_id: String,
    pub event_type: String,
    pub subject: String,
    pub occurred_at: String,
    pub data: Map<String, Value>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Subscription {
    pub subscription_id: String,
    pub generation: String,
    pub source_id: String,
    pub subject: String,
    pub status: String,
    pub start_cursor: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Delivery {
    pub cursor: u64,
    pub event: Event,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Page {
    pub subscription_id: String,
    pub generation: String,
    pub events: Vec<Delivery>,
    pub next_cursor: u64,
}

/// owner/connection are established by the host, never read from MCP data.
pub struct Inbox {
    db: Connection,
    owner: String,
    connection: String,
}

fn cursor(value: u64) -> Result<i64> {
    Ok(i64::try_from(value).context("cursor exceeds profile integer range")?)
}

fn nonempty(value: &str) -> Result<()> {
    ensure!(
        !value.is_empty() && value.len() <= 1024,
        "invalid identifier"
    );
    Ok(())
}

impl Inbox {
    pub fn open(path: &Path, owner: &str, connection: &str) -> Result<Self> {
        nonempty(owner)?;
        nonempty(connection)?;
        let db = Connection::open(path)?;
        db.busy_timeout(std::time::Duration::from_secs(5))?;
        db.execute_batch(
            "PRAGMA foreign_keys=ON;
             CREATE TABLE IF NOT EXISTS event_handles(
               handle TEXT PRIMARY KEY, owner TEXT NOT NULL, connection TEXT NOT NULL,
               remote TEXT NOT NULL, generation TEXT NOT NULL, source TEXT NOT NULL,
               subject TEXT NOT NULL, position INTEGER NOT NULL,
               UNIQUE(owner,connection,remote,generation));
             CREATE TABLE IF NOT EXISTS event_inbox(
               handle TEXT NOT NULL REFERENCES event_handles(handle),
               id TEXT NOT NULL, position INTEGER NOT NULL, kind TEXT NOT NULL,
               payload TEXT NOT NULL, PRIMARY KEY(handle,id), UNIQUE(handle,position));
             CREATE TABLE IF NOT EXISTS event_waits(
               id TEXT PRIMARY KEY, handle TEXT NOT NULL REFERENCES event_handles(handle),
               kind TEXT NOT NULL, after INTEGER NOT NULL, state TEXT NOT NULL,
               event_id TEXT);",
        )?;
        Ok(Self {
            db,
            owner: owner.into(),
            connection: connection.into(),
        })
    }

    /// A failed profile negotiation cannot silently fall back to ordinary tools.
    pub fn attach(&mut self, descriptor: &Value, sub: &Subscription) -> Result<String> {
        ensure!(descriptor["profile"] == PROFILE, "incompatible profile");
        ensure!(
            sub.status == "active" && sub.start_cursor == 0,
            "unsupported subscription"
        );
        for id in [
            &sub.subscription_id,
            &sub.generation,
            &sub.source_id,
            &sub.subject,
        ] {
            nonempty(id)?;
        }
        ensure!(
            descriptor["sources"].as_array().is_some_and(|sources| {
                sources
                    .iter()
                    .any(|source| source["source_id"] == sub.source_id)
            }),
            "source not advertised"
        );
        let handle = format!("event-sub:{}", uuid::Uuid::new_v4());
        self.db.execute(
            "INSERT INTO event_handles VALUES(?1,?2,?3,?4,?5,?6,?7,0)
             ON CONFLICT(owner,connection,remote,generation) DO NOTHING",
            params![
                handle,
                self.owner,
                self.connection,
                sub.subscription_id,
                sub.generation,
                sub.source_id,
                sub.subject
            ],
        )?;
        let (id, source, subject): (String, String, String) = self.db.query_row(
            "SELECT handle,source,subject FROM event_handles
             WHERE owner=?1 AND connection=?2 AND remote=?3 AND generation=?4",
            params![
                self.owner,
                self.connection,
                sub.subscription_id,
                sub.generation
            ],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        ensure!(
            source == sub.source_id && subject == sub.subject,
            "subscription changed"
        );
        Ok(id)
    }

    fn subscription(&self, handle: &str) -> Result<(String, String, String, String, u64)> {
        Ok(self
            .db
            .query_row(
                "SELECT remote,generation,source,subject,position FROM event_handles
             WHERE handle=?1 AND owner=?2 AND connection=?3",
                params![handle, self.owner, self.connection],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .context("unknown or foreign local handle")?)
    }

    pub fn position(&self, handle: &str) -> Result<u64> {
        Ok(self.subscription(handle)?.4)
    }

    /// Commit receipt, deduplication, cursor advancement and matching together.
    /// Only after this returns may the transport send events.ack.
    pub fn accept(&mut self, handle: &str, page: &Page) -> Result<u64> {
        let (remote, generation, source, subject, position) = self.subscription(handle)?;
        ensure!(
            page.subscription_id == remote && page.generation == generation,
            "stale delivery"
        );
        ensure!(page.events.len() <= 100, "oversized page");
        cursor(page.next_cursor)?;
        let tx = self.db.transaction()?;
        let mut previous = 0;
        for delivery in &page.events {
            let event = &delivery.event;
            nonempty(&event.event_id)?;
            nonempty(&event.event_type)?;
            chrono::DateTime::parse_from_rfc3339(&event.occurred_at)?;
            ensure!(
                event.source_id == source && event.subject == subject,
                "unrelated event"
            );
            ensure!(
                delivery.cursor > previous && delivery.cursor <= page.next_cursor,
                "invalid delivery order"
            );
            previous = delivery.cursor;
            let serialized = serde_json::to_string(event)?;
            ensure!(
                serialized.len() <= 65_536,
                "event exceeds prototype payload limit"
            );
            let old: Option<(i64, String)> = tx
                .query_row(
                    "SELECT position,payload FROM event_inbox WHERE handle=?1 AND id=?2",
                    params![handle, event.event_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if let Some((old_position, old_payload)) = old {
                ensure!(
                    old_position == cursor(delivery.cursor)? && old_payload == serialized,
                    "event identity conflict"
                );
            } else {
                ensure!(
                    delivery.cursor > position,
                    "unknown event behind durable cursor"
                );
                tx.execute(
                    "INSERT INTO event_inbox VALUES(?1,?2,?3,?4,?5)",
                    params![
                        handle,
                        event.event_id,
                        cursor(delivery.cursor)?,
                        event.event_type,
                        serialized
                    ],
                )?;
            }
        }
        let through = position.max(page.next_cursor);
        tx.execute(
            "UPDATE event_handles SET position=?2 WHERE handle=?1",
            params![handle, cursor(through)?],
        )?;
        Self::match_waits(&tx, handle)?;
        tx.commit()?;
        Ok(through)
    }

    /// after is explicit: replay retained events, or wait beyond a known cursor.
    /// The transaction also checks the inbox, closing arrival-before-bind races.
    pub fn bind(&mut self, handle: &str, wait: &str, kind: &str, after: u64) -> Result<()> {
        let position = self.position(handle)?;
        nonempty(wait)?;
        nonempty(kind)?;
        ensure!(after <= position, "wait cursor beyond received history");
        let tx = self.db.transaction()?;
        let old: Option<(String, String, i64)> = tx
            .query_row(
                "SELECT handle,kind,after FROM event_waits WHERE id=?1",
                [wait],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        if let Some(old) = old {
            ensure!(
                old == (handle.into(), kind.into(), cursor(after)?),
                "wait identity conflict"
            );
        } else {
            tx.execute(
                "INSERT INTO event_waits VALUES(?1,?2,?3,?4,'active',NULL)",
                params![wait, handle, kind, cursor(after)?],
            )?;
        }
        Self::match_waits(&tx, handle)?;
        tx.commit()?;
        Ok(())
    }

    fn match_waits(tx: &Transaction<'_>, handle: &str) -> Result<()> {
        tx.execute(
            "UPDATE event_waits SET state='matched', event_id=(
               SELECT e.id FROM event_inbox e WHERE e.handle=event_waits.handle
                 AND e.kind=event_waits.kind AND e.position>event_waits.after
               ORDER BY e.position LIMIT 1)
             WHERE handle=?1 AND state='active' AND EXISTS(
               SELECT 1 FROM event_inbox e WHERE e.handle=event_waits.handle
                 AND e.kind=event_waits.kind AND e.position>event_waits.after)",
            [handle],
        )?;
        Ok(())
    }

    /// A matched receipt is replayable until the host confirms durable wake admission.
    pub fn ready(&self, handle: &str, wait: &str) -> Result<Option<Event>> {
        self.subscription(handle)?;
        let payload: Option<String> = self
            .db
            .query_row(
                "SELECT e.payload FROM event_waits w JOIN event_inbox e
             ON e.handle=w.handle AND e.id=w.event_id
             WHERE w.id=?1 AND w.handle=?2 AND w.state='matched'",
                params![wait, handle],
                |r| r.get(0),
            )
            .optional()?;
        payload
            .map(|value| Ok(serde_json::from_str(&value)?))
            .transpose()
    }

    pub fn settle(&mut self, handle: &str, wait: &str, cancelled: bool) -> Result<()> {
        self.subscription(handle)?;
        self.db.execute(
            "UPDATE event_waits SET state=?3 WHERE id=?1 AND handle=?2
             AND (state='matched' OR (state='active' AND ?4))",
            params![
                wait,
                handle,
                if cancelled { "cancelled" } else { "consumed" },
                cancelled
            ],
        )?;
        Ok(())
    }
}
