//! Immutable records published with the mutation owner's posture generation.

use std::{collections::BTreeMap, sync::Arc};

use anyhow::{ensure, Result};

use super::mutation_owner::PublicationToken;
use super::resident_input_evidence::{CapturedInputEvidence, ResidentInputEvidence};
use super::resident_scheduling::{CapturedScheduling, ResidentSchedulingDomain};
use super::resident_task::{CapturedTasks, ResidentTaskDomain};
use super::resident_work::{CapturedWork, ResidentWorkDomain};
use crate::types::{AgentIdentityRecord, AgentState, ContextEpisodeRecord};

#[derive(Debug, Clone)]
pub struct AgentSnapshot {
    pub token: PublicationToken,
    pub(crate) state: Arc<AgentState>,
    pub identity: Option<Arc<AgentIdentityRecord>>,
    pub(crate) queue_posture: Option<crate::queue::QueuePostureFacts>,
    pub(crate) scheduler_events: Option<crate::runtime_db::current_query::SchedulerEventFacts>,
    // None is an unprepared domain, never a ready empty collection.
    pub(crate) episodes: Option<Arc<ResidentEpisodes>>,
    pub(crate) input_evidence: Option<Arc<ResidentInputEvidence>>,
    pub(crate) work: Option<Arc<ResidentWorkDomain>>,
    pub(crate) tasks: Option<Arc<ResidentTaskDomain>>,
    pub(crate) scheduling: Option<Arc<ResidentSchedulingDomain>>,
    /// Sparse original-ACK bodies, never complete Queue/Event query coverage.
    pub(crate) current: Option<Arc<crate::runtime_db::current_read_writes::CommittedCurrentWrites>>,
}

/// Only the selected immutable records survive request preparation. This value
/// never retains the published root or a resident domain's maps.
#[derive(Debug)]
pub(crate) struct CapturedAgentContext {
    pub token: PublicationToken,
    pub state: Arc<AgentState>,
    pub identity: Option<Arc<AgentIdentityRecord>>,
    pub episode_candidate_limit: usize,
    pub episodes: Vec<Arc<ContextEpisodeRecord>>,
    pub input_evidence: Option<CapturedInputEvidence>,
    pub work: Option<CapturedWork>,
    pub tasks: Option<CapturedTasks>,
    pub scheduling: Option<CapturedScheduling>,
}

impl AgentSnapshot {
    pub(crate) fn capture_context(&self, episode_limit: usize) -> Result<CapturedAgentContext> {
        let episodes = self
            .episodes
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("episode domain requires preparation"))?
            .selected(episode_limit)?;
        Ok(CapturedAgentContext {
            token: self.token,
            state: self.state.clone(),
            identity: self.identity.clone(),
            episode_candidate_limit: episode_limit,
            episodes,
            input_evidence: None,
            work: None,
            tasks: None,
            scheduling: None,
        })
    }
}

/// The loader must establish lifecycle/adoption scope before constructing this
/// window. Membership in an agent_id-only repository query is not that proof.
#[derive(Debug, Clone)]
pub(crate) struct ResidentEpisodes {
    agent_id: String,
    identity_incarnation: u64,
    limit: usize,
    is_exhaustive: bool,
    by_id: BTreeMap<String, Arc<ContextEpisodeRecord>>,
    recent_ids: Vec<String>,
}

impl ResidentEpisodes {
    pub(crate) fn belongs_to(&self, agent_id: &str, incarnation: u64) -> bool {
        self.agent_id == agent_id && self.identity_incarnation == incarnation
    }

    pub(crate) fn bootstrap(
        agent_id: &str,
        identity_incarnation: u64,
        limit: usize,
        is_exhaustive: bool,
        qualified_records: Vec<ContextEpisodeRecord>,
    ) -> Result<Self> {
        ensure!(
            identity_incarnation > 0,
            "resident episodes need a durable incarnation"
        );
        let mut resident = Self {
            agent_id: agent_id.to_owned(),
            identity_incarnation,
            limit,
            is_exhaustive,
            by_id: BTreeMap::new(),
            recent_ids: Vec::new(),
        };
        for record in qualified_records {
            resident.insert(record)?;
        }
        resident.order_and_bound();
        Ok(resident)
    }

    /// Exact committed additions only. Existing immutable records are shared;
    /// callers retain the old published root until this candidate is published.
    pub(crate) fn with_committed(
        &self,
        identity_incarnation: u64,
        additions: &[ContextEpisodeRecord],
        removals: &[String],
    ) -> Result<Option<Self>> {
        ensure!(
            self.identity_incarnation == identity_incarnation,
            "resident episode incarnation mismatch"
        );
        let mut next = self.clone();
        if !self.is_exhaustive && removals.iter().any(|id| self.by_id.contains_key(id)) {
            // A discarded tail may now contain a top-K record. Hydration must
            // establish coverage before this domain can be ready again.
            return Ok(None);
        }
        for id in removals {
            next.by_id.remove(id);
        }
        for record in additions {
            next.insert(record.clone())?;
        }
        next.order_and_bound();
        Ok(Some(next))
    }

    pub(super) fn covers(&self, limit: usize) -> bool {
        limit <= self.limit
    }

    pub(crate) fn is_exhaustive(&self) -> bool {
        self.is_exhaustive
    }

    pub(crate) fn resident_ids(&self) -> impl ExactSizeIterator<Item = &String> {
        self.by_id.keys()
    }

    /// When `is_exhaustive` is true (`!has_more`), all canonical episodes in
    /// the scope are already resident, so expanding `limit` requires no SQL
    /// scan once canonical existence is verified.
    pub(crate) fn with_expanded_exhaustive_limit(&self, limit: usize) -> Self {
        let mut next = self.clone();
        if next.is_exhaustive && limit > next.limit {
            next.limit = limit;
            next.order_and_bound();
        }
        next
    }

    pub(crate) fn selected(&self, limit: usize) -> Result<Vec<Arc<ContextEpisodeRecord>>> {
        ensure!(
            self.covers(limit),
            "episode window expansion needs explicit hydration"
        );
        Ok(self
            .recent_ids
            .iter()
            .take(limit)
            .rev()
            .map(|id| {
                self.get(id)
                    .expect("resident recent index points to a record")
            })
            .collect())
    }

    pub(crate) fn get(&self, id: &str) -> Option<Arc<ContextEpisodeRecord>> {
        self.by_id.get(id).cloned()
    }

    fn insert(&mut self, record: ContextEpisodeRecord) -> Result<()> {
        ensure!(
            record.agent_id == self.agent_id,
            "resident episode agent mismatch"
        );
        if let Some(existing) = self.by_id.get(&record.id) {
            ensure!(
                existing.as_ref() == &record,
                "immutable resident episode conflict"
            );
        } else {
            self.by_id.insert(record.id.clone(), Arc::new(record));
        }
        Ok(())
    }

    fn order_and_bound(&mut self) {
        if self.by_id.len() > self.limit {
            self.is_exhaustive = false;
        }
        let mut records = self.by_id.values().collect::<Vec<_>>();
        // Match the canonical recent query, including its deterministic ties.
        records.sort_by(|a, b| {
            b.finalized_at
                .cmp(&a.finalized_at)
                .then_with(|| b.created_at.cmp(&a.created_at))
                .then_with(|| a.id.cmp(&b.id))
        });
        self.recent_ids = records
            .into_iter()
            .take(self.limit)
            .map(|record| record.id.clone())
            .collect();
        self.by_id.retain(|id, _| self.recent_ids.contains(id));
    }
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
mod tests;
