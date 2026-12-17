//! Owner-scoped, standalone SQLite inbox ledger. Callers authorize owners and
//! bindings before calling this store; it does not dispatch, poll, or open the
//! runtime database. All timestamps used in state transitions are caller supplied.
//!
//! The retained floor is the inclusive end of the pruned prefix. List reads and
//! new wait registrations reject cursors below it (including zero once the
//! floor advances). A cursor at the floor is valid. Retention stops at the
//! first ineligible entry, leaving no holes above the floor.

mod bindings;
mod business_keys;
mod filters;
mod intake;
mod read;
mod retention;
mod source_streams;
#[cfg(test)]
mod source_streams_tests;
mod subscriptions;
mod types;
mod waits;
mod wake;
mod webhooks;

pub use business_keys::{BusinessKey, BusinessKeys};
pub use filters::{BindingFilters, EventFilter, EventMatch};
pub use source_streams::*;
pub use subscriptions::mcp_subscription_binding_id;
pub use types::*;

use chrono::{DateTime, SecondsFormat, Utc};
use rusqlite::{Connection, Row, Transaction, TransactionBehavior};
use std::{path::Path, time::Duration};

const SCHEMA_VERSION: i64 = 8;
const V3_MIGRATION: &str = "ALTER TABLE inbox_bindings ADD COLUMN mcp_failure_kind TEXT";
// SQLite application ID: ASCII "HINB". Refuse to initialize unrelated files.
const APPLICATION_ID: i64 = 0x4849_4e42;

/// In-place v1 -> v2 upgrade: only the webhook token table is added, so the
/// migration is a single idempotent batch inside the opening transaction.
const V2_MIGRATION: &str = "CREATE TABLE IF NOT EXISTS inbox_webhook_tokens (
    binding_id       TEXT PRIMARY KEY REFERENCES inbox_bindings(binding_id) ON DELETE CASCADE,
    owner_agent_id   TEXT NOT NULL,
    webhook_name     TEXT NOT NULL,
    token_sha256     TEXT NOT NULL UNIQUE,
    token_fingerprint TEXT NOT NULL,
    token_secret     TEXT NOT NULL,
    created_at       TEXT NOT NULL,
    updated_at       TEXT NOT NULL,
    UNIQUE (owner_agent_id, webhook_name)
);
CREATE INDEX IF NOT EXISTS idx_inbox_webhook_tokens_owner
    ON inbox_webhook_tokens (owner_agent_id, webhook_name);
";

const V4_MIGRATION: &str = include_str!("schema_business_keys.sql");
const V5_MIGRATION: &str =
    "ALTER TABLE inbox_entries ADD COLUMN wake_filter_suppressed INTEGER NOT NULL DEFAULT 0";
const V6_MIGRATION: &str = include_str!("schema_wake_batches.sql");
const V7_MIGRATION: &str = include_str!("schema_source_streams.sql");
const V8_MIGRATION: &str = include_str!("schema_stop_reason.sql");

pub struct InboxStore {
    conn: Connection,
    config: InboxConfig,
}

impl InboxStore {
    pub fn max_payload_bytes(&self) -> u64 {
        self.config.max_payload_bytes
    }

    pub fn inbox_config(&self) -> &InboxConfig {
        &self.config
    }

    /// Open or create a dedicated inbox database; never initialize a nonempty
    /// foreign database. File-backed connections require WAL.
    pub fn open(path: impl AsRef<Path>, config: InboxConfig) -> Result<Self> {
        Self::initialize(Connection::open(path)?, config, true)
    }

    pub fn open_in_memory(config: InboxConfig) -> Result<Self> {
        Self::initialize(Connection::open_in_memory()?, config, false)
    }

    fn initialize(mut conn: Connection, config: InboxConfig, file: bool) -> Result<Self> {
        if config.default_page_limit == 0
            || config.default_page_limit > config.max_page_limit
            || config.max_page_limit >= i64::MAX as u64
            || config.max_unread_count > i64::MAX as u64
            || config.max_unread_bytes > i64::MAX as u64
            || config.max_payload_bytes > i64::MAX as u64
            || config.dedup_tombstone_ttl <= chrono::TimeDelta::zero()
            || config.max_pending_deliveries_per_stream == 0
            || config.max_pending_deliveries_per_stream > i64::MAX as u64
            || config.max_pending_payload_bytes_per_stream == 0
            || config.max_pending_payload_bytes_per_stream > i64::MAX as u64
            || config.source_dedup_tombstone_ttl <= chrono::TimeDelta::zero()
            || config.max_source_dedup_entries_per_stream == 0
            || config.max_source_dedup_entries_per_stream > i64::MAX as u64
        {
            return Err(InboxError::Invalid("invalid inbox limits"));
        }
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.pragma_update(None, "foreign_keys", true)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let app_id: i64 = tx.pragma_query_value(None, "application_id", |r| r.get(0))?;
        let version: i64 = tx.pragma_query_value(None, "user_version", |r| r.get(0))?;
        match (app_id, version) {
            (APPLICATION_ID, SCHEMA_VERSION) => {}
            (APPLICATION_ID, 1..=7) => {
                if version == 1 {
                    tx.execute_batch(V2_MIGRATION)?;
                }
                if version < 3 {
                    tx.execute_batch(V3_MIGRATION)?;
                }
                if version < 4 {
                    tx.execute_batch(V4_MIGRATION)?;
                }
                if version < 5 {
                    tx.execute_batch(V5_MIGRATION)?;
                }
                if version < 6 {
                    tx.execute_batch(V6_MIGRATION)?;
                }
                if version < 7 {
                    tx.execute_batch(V7_MIGRATION)?;
                }
                tx.execute_batch(V8_MIGRATION)?;
                tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
            }
            (0, 0) => {
                let occupied: bool =
                    tx.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema)", [], |row| {
                        row.get(0)
                    })?;
                if occupied {
                    return Err(InboxError::Invalid("not an empty inbox database"));
                }
                tx.execute_batch(include_str!("schema.sql"))?;
                tx.pragma_update(None, "application_id", APPLICATION_ID)?;
                tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
            }
            _ => return Err(InboxError::Invalid("not a supported inbox database")),
        }
        tx.commit()?;
        if file {
            let mode: String = conn.query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))?;
            if !mode.eq_ignore_ascii_case("wal") {
                return Err(InboxError::Invalid("file-backed inbox requires WAL"));
            }
        }
        Ok(Self { conn, config })
    }

    fn write(&mut self) -> Result<Transaction<'_>> {
        Ok(self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?)
    }
}

// Fixed-width UTC text makes SQLite range comparisons precise and unambiguous.
fn stamp(value: DateTime<Utc>) -> String {
    value.to_rfc3339_opts(SecondsFormat::Nanos, true)
}

fn parse_column<T>(
    row: &Row<'_>,
    index: usize,
    parse: impl FnOnce(&str) -> std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>,
) -> rusqlite::Result<T> {
    parse(row.get_ref(index)?.as_str()?).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(index, rusqlite::types::Type::Text, error)
    })
}

fn date(row: &Row<'_>, index: usize) -> rusqlite::Result<DateTime<Utc>> {
    parse_column(
        row,
        index,
        |s| Ok(DateTime::parse_from_rfc3339(s)?.to_utc()),
    )
}

fn opt_date(row: &Row<'_>, index: usize) -> rusqlite::Result<Option<DateTime<Utc>>> {
    if matches!(row.get_ref(index)?, rusqlite::types::ValueRef::Null) {
        Ok(None)
    } else {
        date(row, index).map(Some)
    }
}

fn advance_time(now: DateTime<Utc>, duration: chrono::TimeDelta) -> Result<DateTime<Utc>> {
    now.checked_add_signed(duration)
        .ok_or(InboxError::Invalid("timestamp out of range"))
}
