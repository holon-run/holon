use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use uuid::Uuid;

use super::{
    failure, storage_error, Ack, AckRequest, CursorEvent, EnsureRequest, Event, Page, ReadRequest,
    RpcResult, Subscription, SubscriptionRef, SubscriptionStatus, MAX_READ_LIMIT, SOURCE_ID,
};

// SQLite belongs only to this fixture. No runtime state or routing is stored.
pub(super) struct Store(Mutex<Connection>);

struct StoredSubscription {
    value: Subscription,
    read_cursor: u64,
    acked_cursor: u64,
}

impl Store {
    pub(super) fn open(path: &Path) -> anyhow::Result<Self> {
        let connection = Connection::open(path)?;
        connection.busy_timeout(Duration::from_secs(1))?;
        connection.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE IF NOT EXISTS event_subscriptions (
                 subscription_id TEXT PRIMARY KEY,
                 request_key TEXT NOT NULL UNIQUE,
                 generation TEXT NOT NULL,
                 source_id TEXT NOT NULL,
                 subject TEXT NOT NULL,
                 status TEXT NOT NULL CHECK(status IN ('active', 'cancelled')),
                 read_cursor INTEGER NOT NULL DEFAULT 0 CHECK(read_cursor >= 0),
                 acked_cursor INTEGER NOT NULL DEFAULT 0
                     CHECK(acked_cursor >= 0 AND acked_cursor <= read_cursor)
             );
             CREATE TABLE IF NOT EXISTS event_log (
                 seq INTEGER PRIMARY KEY AUTOINCREMENT,
                 event_id TEXT NOT NULL UNIQUE,
                 source_id TEXT NOT NULL,
                 subject TEXT NOT NULL,
                 envelope TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS event_subject ON event_log(source_id, subject, seq);",
        )?;
        Ok(Self(Mutex::new(connection)))
    }

    fn lock(&self) -> RpcResult<MutexGuard<'_, Connection>> {
        self.0
            .lock()
            .map_err(|_| storage_error("event database lock poisoned"))
    }

    pub(super) fn ensure(&self, args: EnsureRequest, fixture: &Path) -> RpcResult<Subscription> {
        if args.request_key.is_empty() {
            return Err(failure("invalid_arguments", "request_key must be nonempty"));
        }
        let mut connection = self.lock()?;
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage_error)?;
        let existing = tx
            .query_row(
                "SELECT subscription_id, generation FROM event_subscriptions WHERE request_key = ?",
                [&args.request_key],
                |row| {
                    Ok(SubscriptionRef {
                        subscription_id: row.get(0)?,
                        generation: row.get(1)?,
                    })
                },
            )
            .optional()
            .map_err(storage_error)?;
        let subscription = if let Some(reference) = existing {
            let original = lookup(&tx, &reference)?.value;
            if original.source_id != args.source_id || original.subject != args.subject {
                return Err(failure(
                    "request_conflict",
                    "request_key belongs to different parameters",
                ));
            }
            original
        } else {
            if args.source_id != SOURCE_ID {
                return Err(failure("unknown_source", "only fake-ci is available"));
            }
            if args.subject.is_empty() {
                return Err(failure("invalid_arguments", "subject must be nonempty"));
            }
            let subscription = Subscription {
                subscription_id: Uuid::new_v4().to_string(),
                generation: Uuid::new_v4().to_string(),
                source_id: args.source_id,
                subject: args.subject,
                status: SubscriptionStatus::Active,
                start_cursor: 0,
            };
            tx.execute(
                "INSERT INTO event_subscriptions
                 (subscription_id, request_key, generation, source_id, subject, status)
                 VALUES (?, ?, ?, ?, ?, 'active')",
                params![
                    subscription.subscription_id,
                    args.request_key,
                    subscription.generation,
                    subscription.source_id,
                    subscription.subject,
                ],
            )
            .map_err(storage_error)?;
            subscription
        };
        import(&tx, fixture)?;
        tx.commit().map_err(storage_error)?;
        Ok(subscription)
    }

    pub(super) fn status(&self, reference: SubscriptionRef) -> RpcResult<Subscription> {
        let connection = self.lock()?;
        Ok(lookup(&connection, &reference)?.value)
    }

    pub(super) fn cancel(&self, reference: SubscriptionRef) -> RpcResult<Subscription> {
        let mut connection = self.lock()?;
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage_error)?;
        let mut subscription = lookup(&tx, &reference)?.value;
        tx.execute(
            "UPDATE event_subscriptions SET status = 'cancelled' WHERE subscription_id = ?",
            [&subscription.subscription_id],
        )
        .map_err(storage_error)?;
        subscription.status = SubscriptionStatus::Cancelled;
        tx.commit().map_err(storage_error)?;
        Ok(subscription)
    }

    pub(super) fn read(&self, args: ReadRequest, fixture: &Path) -> RpcResult<Page> {
        if !(1..=MAX_READ_LIMIT).contains(&args.limit) {
            return Err(failure("invalid_limit", "limit must be in 1..100"));
        }
        let mut connection = self.lock()?;
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage_error)?;
        let stored = lookup(
            &tx,
            &SubscriptionRef {
                subscription_id: args.subscription_id,
                generation: args.generation,
            },
        )?;
        if stored.value.status == SubscriptionStatus::Cancelled {
            return Err(failure(
                "subscription_cancelled",
                "subscription is cancelled",
            ));
        }
        // Only a delivered cursor can resume the stream. This also prevents
        // skipping unread entries and then acknowledging them via a high-water mark.
        if args.after > stored.read_cursor {
            return Err(failure(
                "invalid_cursor",
                "after is not a previously delivered cursor for this subscription",
            ));
        }
        import(&tx, fixture)?;
        // A filtered append-only sequence is stable. Its rank (not the global
        // SQLite sequence) is the subscription/generation-scoped cursor.
        let events = {
            let mut query = tx
                .prepare(
                    "SELECT envelope FROM event_log WHERE source_id = ? AND subject = ?
                     ORDER BY seq LIMIT ? OFFSET ?",
                )
                .map_err(storage_error)?;
            let rows = query
                .query_map(
                    params![
                        stored.value.source_id,
                        stored.value.subject,
                        args.limit,
                        args.after as i64,
                    ],
                    |row| row.get::<_, String>(0),
                )
                .map_err(storage_error)?;
            let mut events = Vec::new();
            for (index, row) in rows.enumerate() {
                events.push(CursorEvent {
                    cursor: args.after + index as u64 + 1,
                    event: serde_json::from_str(&row.map_err(storage_error)?)
                        .map_err(storage_error)?,
                });
            }
            events
        };
        let next_cursor = events.last().map_or(args.after, |event| event.cursor);
        tx.execute(
            "UPDATE event_subscriptions SET read_cursor = MAX(read_cursor, ?)
             WHERE subscription_id = ?",
            params![next_cursor as i64, stored.value.subscription_id],
        )
        .map_err(storage_error)?;
        tx.commit().map_err(storage_error)?;
        Ok(Page {
            subscription_id: stored.value.subscription_id,
            generation: stored.value.generation,
            events,
            next_cursor,
        })
    }

    pub(super) fn ack(&self, args: AckRequest) -> RpcResult<Ack> {
        let mut connection = self.lock()?;
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage_error)?;
        let stored = lookup(
            &tx,
            &SubscriptionRef {
                subscription_id: args.subscription_id,
                generation: args.generation,
            },
        )?;
        if args.through > stored.read_cursor {
            return Err(failure(
                "invalid_cursor",
                "cannot acknowledge an unread or future cursor",
            ));
        }
        // Cancellation prevents future reads, but a host can still acknowledge
        // an already delivered page after cancelling.
        let acked_cursor = stored.acked_cursor.max(args.through);
        tx.execute(
            "UPDATE event_subscriptions SET acked_cursor = ? WHERE subscription_id = ?",
            params![acked_cursor as i64, stored.value.subscription_id],
        )
        .map_err(storage_error)?;
        tx.commit().map_err(storage_error)?;
        Ok(Ack { acked_cursor })
    }
}

fn lookup(connection: &Connection, reference: &SubscriptionRef) -> RpcResult<StoredSubscription> {
    let stored = connection
        .query_row(
            "SELECT generation, source_id, subject, status, read_cursor, acked_cursor
             FROM event_subscriptions WHERE subscription_id = ?",
            [&reference.subscription_id],
            |row| {
                Ok(StoredSubscription {
                    value: Subscription {
                        subscription_id: reference.subscription_id.clone(),
                        generation: row.get(0)?,
                        source_id: row.get(1)?,
                        subject: row.get(2)?,
                        status: if row.get::<_, String>(3)? == "active" {
                            SubscriptionStatus::Active
                        } else {
                            SubscriptionStatus::Cancelled
                        },
                        start_cursor: 0,
                    },
                    read_cursor: row.get::<_, i64>(4)? as u64,
                    acked_cursor: row.get::<_, i64>(5)? as u64,
                })
            },
        )
        .optional()
        .map_err(storage_error)?
        .ok_or_else(|| failure("unknown_subscription", "subscription does not exist"))?;
    if stored.value.generation != reference.generation {
        return Err(failure(
            "stale_generation",
            "generation does not match this subscription",
        ));
    }
    Ok(stored)
}

fn import(tx: &Transaction<'_>, fixture: &Path) -> RpcResult<()> {
    let bytes = std::fs::read(fixture).map_err(|error| failure("fixture_unavailable", error))?;
    let events: Vec<Event> =
        serde_json::from_slice(&bytes).map_err(|error| failure("invalid_fixture", error))?;
    for event in events {
        event.validate()?;
        let envelope = serde_json::to_string(&event).map_err(storage_error)?;
        let existing: Option<String> = tx
            .query_row(
                "SELECT envelope FROM event_log WHERE event_id = ?",
                [&event.event_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(storage_error)?;
        if let Some(original) = existing {
            if serde_json::from_str::<Event>(&original).map_err(storage_error)? != event {
                return Err(failure(
                    "event_conflict",
                    format!("event_id {} has different content", event.event_id),
                ));
            }
        } else {
            tx.execute(
                "INSERT INTO event_log (event_id, source_id, subject, envelope) VALUES (?, ?, ?, ?)",
                params![event.event_id, event.source_id, event.subject, envelope],
            )
            .map_err(storage_error)?;
        }
    }
    // Caller commits fixture import, subscription changes and read high-water
    // marks together. A conflict cannot partially import a fixture.
    Ok(())
}
