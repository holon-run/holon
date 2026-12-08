use std::time::{Duration, Instant};

use anyhow::{ensure, Context, Result};
use chrono::{Datelike, TimeDelta, Utc};

use super::{
    RuntimeConfigFile, DEFAULT_INBOX_ACKED_RETENTION_SECS, DEFAULT_INBOX_PRUNE_INTERVAL_SECS,
};

pub(crate) struct InboxRetention {
    pub acked: TimeDelta,
    pub interval: Option<Duration>,
}

impl InboxRetention {
    pub fn resolve(config: &RuntimeConfigFile) -> Result<Self> {
        let acked_secs = config
            .inbox_acked_retention_secs
            .unwrap_or(DEFAULT_INBOX_ACKED_RETENTION_SECS);
        ensure!(
            acked_secs > 0,
            "runtime.inbox_acked_retention_secs must be positive"
        );
        let acked = i64::try_from(acked_secs)
            .ok()
            .and_then(TimeDelta::try_seconds)
            .context("runtime.inbox_acked_retention_secs is out of range")?;
        // The ledger compares fixed-width UTC timestamps as SQLite text.
        ensure!(
            Utc::now()
                .checked_sub_signed(acked)
                .is_some_and(|cutoff| (0..=9999).contains(&cutoff.year())),
            "runtime.inbox_acked_retention_secs would put the cutoff outside four-digit UTC years"
        );

        let interval = Duration::from_secs(
            config
                .inbox_prune_interval_secs
                .unwrap_or(DEFAULT_INBOX_PRUNE_INTERVAL_SECS),
        );
        // Tokio's time driver stores deadlines as u64 milliseconds.
        ensure!(
            interval.as_millis() < u128::from(u64::MAX)
                && Instant::now().checked_add(interval).is_some(),
            "runtime.inbox_prune_interval_secs is out of range for the daemon timer"
        );
        Ok(Self {
            acked,
            interval: (!interval.is_zero()).then_some(interval),
        })
    }
}
