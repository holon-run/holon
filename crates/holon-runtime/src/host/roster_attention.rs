//! Metadata-only view of live ACP prompts. The ACP registry owns each entry's
//! lifetime; audit history is not evidence that a prompt still awaits input.

use super::{HostInner, RuntimeHostBridge};
use chrono::{DateTime, Utc};
use std::{
    collections::BTreeMap,
    sync::{Mutex, Weak},
};

#[derive(Clone, Copy, Debug)]
pub(crate) struct LivePrompt {
    pub since: DateTime<Utc>,
    pub reason: &'static str,
}

#[derive(Default)]
pub(super) struct RosterAttention(Mutex<BTreeMap<String, BTreeMap<String, LivePrompt>>>);

impl RosterAttention {
    pub(super) fn capture<T>(
        &self,
        read_first_rows: impl FnOnce() -> T,
    ) -> (T, BTreeMap<String, LivePrompt>) {
        let live = self.0.lock().unwrap_or_else(|err| err.into_inner());
        // The first SQLite read pins its committed view while prompt
        // registration/settlement is frozen. Release before building projections.
        let rows = read_first_rows();
        let oldest = live
            .iter()
            .filter_map(|(id, prompts)| {
                let prompt = prompts.values().min_by_key(|prompt| prompt.since)?;
                Some((id.clone(), *prompt))
            })
            .collect();
        (rows, oldest)
    }

    pub(super) fn snapshot(&self) -> BTreeMap<String, LivePrompt> {
        let live = self.0.lock().unwrap_or_else(|err| err.into_inner());
        live.iter()
            .filter_map(|(id, prompts)| {
                let prompt = prompts.values().min_by_key(|prompt| prompt.since)?;
                Some((id.clone(), *prompt))
            })
            .collect()
    }
}

#[derive(Debug)]
pub(crate) struct RosterPromptGuard {
    inner: Weak<HostInner>,
    agent_id: String,
    interaction_id: String,
}

impl RuntimeHostBridge {
    pub(crate) fn track_roster_prompt(
        &self,
        agent_id: &str,
        interaction_id: &str,
        since: DateTime<Utc>,
        reason: &'static str,
    ) -> Option<RosterPromptGuard> {
        let inner = self.inner.upgrade()?;
        inner
            .roster_attention
            .0
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .entry(agent_id.into())
            .or_default()
            .insert(interaction_id.into(), LivePrompt { since, reason });
        Some(RosterPromptGuard {
            inner: self.inner.clone(),
            agent_id: agent_id.into(),
            interaction_id: interaction_id.into(),
        })
    }
}

impl Drop for RosterPromptGuard {
    fn drop(&mut self) {
        let Some(inner) = self.inner.upgrade() else {
            return;
        };
        let mut live = inner
            .roster_attention
            .0
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        if let Some(prompts) = live.get_mut(&self.agent_id) {
            prompts.remove(&self.interaction_id);
            if prompts.is_empty() {
                live.remove(&self.agent_id);
            }
        }
    }
}
