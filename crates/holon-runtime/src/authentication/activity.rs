//! Daemon-local idle activity. Durable credential state is still read at admission.

use std::{collections::HashMap, sync::Mutex, time::Duration};

use anyhow::Result;
use chrono::{DateTime, Utc};

use super::AuthSessionRecord;
use crate::runtime_db::RuntimeDb;

#[derive(Default)]
pub struct SessionActivity {
    entries: Mutex<HashMap<String, Activity>>,
    checkpoint: Mutex<()>,
}

struct Activity {
    last_seen_at: DateTime<Utc>,
    persisted_at: DateTime<Utc>,
    expires_at: Option<DateTime<Utc>>,
}

pub(crate) fn checkpoint_interval(idle_ttl: Duration) -> Duration {
    (idle_ttl / 4).min(Duration::from_secs(60))
}

impl SessionActivity {
    pub fn forget(&self, digest: &str) {
        self.entries.lock().unwrap().remove(digest);
    }

    pub fn is_active(
        &self,
        session: &mut AuthSessionRecord,
        now: DateTime<Utc>,
        idle_ttl: Duration,
    ) -> bool {
        let mut entries = self.entries.lock().unwrap();
        if let Some(activity) = entries.get(&session.session_digest) {
            session.last_seen_at = session.last_seen_at.max(activity.last_seen_at);
        }
        let active = session.is_active_at(now, idle_ttl);
        if !active {
            entries.remove(&session.session_digest);
        }
        active
    }

    /// Check idle expiry and advance activity under one lock, including concurrent requests.
    pub fn touch(
        &self,
        session: &mut AuthSessionRecord,
        now: DateTime<Utc>,
        idle_ttl: Duration,
    ) -> bool {
        let mut entries = self.entries.lock().unwrap();
        if let Some(activity) = entries.get(&session.session_digest) {
            session.last_seen_at = session.last_seen_at.max(activity.last_seen_at);
        }
        if !session.is_active_at(now, idle_ttl) {
            entries.remove(&session.session_digest);
            return false;
        }
        let persisted_at = session.last_seen_at;
        let activity = entries
            .entry(session.session_digest.clone())
            .or_insert(Activity {
                last_seen_at: persisted_at,
                persisted_at,
                expires_at: session.expires_at,
            });
        activity.last_seen_at = activity.last_seen_at.max(session.last_seen_at).max(now);
        session.last_seen_at = activity.last_seen_at;
        true
    }

    /// Snapshot without holding the activity lock during SQL; failed saves remain dirty.
    pub(crate) fn checkpoint(
        &self,
        db: &RuntimeDb,
        now: DateTime<Utc>,
        idle_ttl: Duration,
    ) -> Result<()> {
        let _checkpoint = self.checkpoint.lock().unwrap();
        let pending: Vec<_> = self
            .entries
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, activity)| activity.last_seen_at > activity.persisted_at)
            .map(|(digest, activity)| (digest.clone(), activity.last_seen_at))
            .collect();
        if !pending.is_empty() {
            db.authentication().checkpoint_session_activity(&pending)?;
        }
        let mut entries = self.entries.lock().unwrap();
        for (digest, saved_at) in pending {
            if let Some(activity) = entries.get_mut(&digest) {
                activity.persisted_at = activity.persisted_at.max(saved_at);
            }
        }
        let idle_ttl = chrono::Duration::from_std(idle_ttl).unwrap_or_default();
        entries.retain(|_, activity| {
            activity.last_seen_at > activity.persisted_at
                || (activity.expires_at.is_none_or(|expiry| expiry > now)
                    && now.signed_duration_since(activity.last_seen_at) < idle_ttl)
        });
        Ok(())
    }
}

#[cfg(all(test, any(holon_lib_test_shard = "d", holon_lib_test_shard = "core-b")))]
mod tests;
