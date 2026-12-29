//! Immutable records published with the mutation owner's posture generation.

use std::{collections::BTreeMap, sync::Arc};

use anyhow::{ensure, Result};

use super::mutation_owner::PublicationToken;
use super::resident_input_evidence::{InputEvidenceFamily, InputEvidenceKey, InputEvidenceScope};
use super::resident_scheduling::{CapturedScheduling, ResidentSchedulingDomain};
use super::resident_task::{CapturedTasks, ResidentTaskDomain};
use super::resident_work::{CapturedWork, ResidentWorkDomain};
use crate::domain::execution_protocol::{ExecutionProtocolState, WorkItemExecutionRecord};
use crate::types::{AgentIdentityRecord, AgentState, BriefRecord, ContextEpisodeRecord};

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum SchedulerObserverReadError {
    #[error("scheduler observer facts require publication")]
    Unpublished,
}

/// Lightweight in-memory observer facts retained on [`AgentSnapshot`] after
/// retiring closed-world `ResidentInputEvidence` (`#6049`, Stage 7):
/// - chronological (oldest-to-newest) top `<= SCHEDULER_BRIEF_LIMIT` (64)
///   qualified `BriefRecord`s for `latest_success` and child observability (16);
/// - canonical `WorkItemExecutionRecord` states (`Some` when
///   `execution_protocol_partitions` is initialized for `scope.agent_id`).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SchedulerObserverFacts {
    pub scope: InputEvidenceScope,
    pub recent_briefs: Vec<Arc<BriefRecord>>,
    pub execution_work_items: Option<BTreeMap<String, WorkItemExecutionRecord>>,
}

impl SchedulerObserverFacts {
    pub(crate) fn new(
        scope: InputEvidenceScope,
        recent_briefs: Vec<Arc<BriefRecord>>,
        execution_work_items: Option<BTreeMap<String, WorkItemExecutionRecord>>,
    ) -> Self {
        let mut by_id = BTreeMap::<String, Arc<BriefRecord>>::new();
        for brief in recent_briefs {
            by_id.insert(brief.id.clone(), brief);
        }
        let mut sorted: Vec<Arc<BriefRecord>> = by_id.into_values().collect();
        sorted.sort_by(|left, right| {
            holon_storage::codec::timestamp(left.created_at)
                .cmp(&holon_storage::codec::timestamp(right.created_at))
                .then_with(|| left.id.cmp(&right.id))
        });
        let limit = super::scheduler::SCHEDULER_BRIEF_LIMIT;
        if sorted.len() > limit {
            let drop_count = sorted.len() - limit;
            sorted.drain(..drop_count);
        }
        Self {
            scope,
            recent_briefs: sorted,
            execution_work_items,
        }
    }

    pub(crate) fn empty(scope: InputEvidenceScope) -> Self {
        Self {
            scope,
            recent_briefs: Vec::new(),
            execution_work_items: None,
        }
    }

    pub(crate) fn belongs_to(&self, scope: &InputEvidenceScope) -> bool {
        &self.scope == scope
    }

    pub(crate) fn with_committed_arc(
        this: &Arc<Self>,
        scope: &InputEvidenceScope,
        briefs: &[BriefRecord],
        execution_protocol: Option<&ExecutionProtocolState>,
        delta: &super::resident_input_evidence::CommittedInputRegistration,
    ) -> Result<Option<Arc<Self>>> {
        ensure!(
            this.belongs_to(scope),
            "scheduler observer facts belong to a different scope"
        );
        for brief in briefs.iter().chain(delta.observer_briefs.iter()) {
            ensure!(
                brief.agent_id == scope.agent_id,
                "committed Brief crossed agent scope"
            );
        }
        if let Some(protocol) = execution_protocol {
            ensure!(
                protocol.agent_id == scope.agent_id,
                "committed ExecutionProtocolState crossed agent scope"
            );
        }
        let pruned_brief_ids: std::collections::BTreeSet<&str> = delta
            .pruned_keys
            .iter()
            .filter(|key| key.family == InputEvidenceFamily::Brief)
            .map(|key| key.id.as_str())
            .collect();
        let pruned_work_ids: std::collections::BTreeSet<&str> = delta
            .pruned_keys
            .iter()
            .filter(|key| key.family == InputEvidenceFamily::WorkExecution)
            .map(|key| key.id.as_str())
            .collect();
        let had_full_window = this.recent_briefs.len() >= super::scheduler::SCHEDULER_BRIEF_LIMIT;
        if had_full_window
            && this
                .recent_briefs
                .iter()
                .any(|brief| pruned_brief_ids.contains(brief.id.as_str()))
        {
            // A full top-64 window lost a member; mark unpublished so the next
            // observer/scheduler preparation refills the exact top-64 tail.
            return Ok(None);
        }
        if briefs.is_empty()
            && delta.observer_briefs.is_empty()
            && execution_protocol.is_none()
            && delta.observer_work_executions.is_empty()
            && !delta.execution_partition_initialized
            && pruned_brief_ids.is_empty()
            && pruned_work_ids.is_empty()
        {
            return Ok(Some(Arc::clone(this)));
        }
        let mut merged: Vec<Arc<BriefRecord>> = this
            .recent_briefs
            .iter()
            .filter(|brief| !pruned_brief_ids.contains(brief.id.as_str()))
            .cloned()
            .collect();
        for brief in briefs.iter().chain(delta.observer_briefs.iter()) {
            if !pruned_brief_ids.contains(brief.id.as_str()) {
                merged.push(Arc::new(brief.clone()));
            }
        }
        let mut execution_work_items = match execution_protocol {
            Some(protocol) => Some(protocol.work_items.clone()),
            None => this.execution_work_items.clone(),
        };
        if delta.execution_partition_initialized && execution_work_items.is_none() {
            execution_work_items = Some(BTreeMap::new());
        }
        for (work_item_id, record) in &delta.observer_work_executions {
            if !pruned_work_ids.contains(work_item_id.as_str()) {
                execution_work_items
                    .get_or_insert_with(BTreeMap::new)
                    .insert(work_item_id.clone(), record.clone());
            }
        }
        if let Some(items) = execution_work_items.as_mut() {
            for id in &pruned_work_ids {
                items.remove(*id);
            }
        }
        let next = Self::new(scope.clone(), merged, execution_work_items);
        if &next == this.as_ref() {
            return Ok(Some(Arc::clone(this)));
        }
        Ok(Some(Arc::new(next)))
    }

    pub(crate) fn latest_success_at(&self) -> Option<chrono::DateTime<chrono::Utc>> {
        self.recent_briefs
            .iter()
            .filter(|brief| brief.kind.is_success())
            .map(|brief| brief.created_at)
            .max()
    }

    pub(crate) fn observability_briefs(&self) -> Vec<Arc<BriefRecord>> {
        let keep = 16usize;
        let start = self.recent_briefs.len().saturating_sub(keep);
        self.recent_briefs[start..].to_vec()
    }

    pub(crate) fn execution_snapshot(&self) -> Option<ExecutionProtocolState> {
        self.execution_work_items
            .as_ref()
            .map(|work_items| ExecutionProtocolState {
                agent_id: self.scope.agent_id.clone(),
                attempts: BTreeMap::new(),
                work_items: work_items.clone(),
                outcomes: BTreeMap::new(),
            })
    }
}

#[derive(Debug, Clone)]
pub struct AgentSnapshot {
    pub token: PublicationToken,
    pub(crate) state: Arc<AgentState>,
    pub identity: Option<Arc<AgentIdentityRecord>>,
    pub(crate) queue_posture: Option<crate::queue::QueuePostureFacts>,
    pub(crate) scheduler_events: Option<crate::runtime_db::current_query::SchedulerEventFacts>,
    // None is an unprepared domain, never a ready empty collection.
    pub(crate) episodes: Option<Arc<ResidentEpisodes>>,
    pub(crate) scheduler_observer: Option<Arc<SchedulerObserverFacts>>,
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
