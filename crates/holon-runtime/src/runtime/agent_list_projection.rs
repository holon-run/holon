//! Small, committed Agent list entries. Preparation belongs to the producer.

use std::{cmp::Reverse, fmt, sync::Arc};

use anyhow::{ensure, Context, Result};
use chrono::{DateTime, Utc};
use rusqlite::Transaction;

use super::{
    input_evidence_budget::InputEvidenceBudgetLedger,
    lightweight_agent_list_waiting_reason,
    resident_scheduling::ResidentSchedulingDomain,
    resident_work::{derive_ranked_work_posture, ResidentWorkDomain, WorkCaptureRequest},
    try_agent_model_list_summary_for_fields, AgentModelSummaryFields,
};
use crate::{
    config::{ModelListCatalog, ModelRouteRef, ServiceTier},
    host::agent_list_queries::roster,
    host_registry::RuntimeRegistry,
    queue::QueuePostureFacts,
    runtime_db::{context_inputs::ContextDurableRead, current_query::queue_posture_tx, RuntimeDb},
    storage::derive_agent_posture_from_state,
    types::{
        ActiveWorkspaceEntry, AgentIdentityRecord, AgentIdentityView, AgentLifecycleAttachment,
        AgentListEntry, AgentListWorkspaceEntry, AgentPostureProjection, AgentRegistryStatus,
        AgentRosterMembership, AgentSchedulingPosture, AgentState, AgentStatus,
        OperatorAttentionProjection, WaitingReason,
    },
    work_item_scheduling::{compare_queue_work_rank, queue_work_rank, QueueWorkRank},
};

pub(super) const PUBLICATION_OPERATION: &str = "observer publication";

/// A listed member must be readable before a complete list can be returned.
#[derive(Debug, Clone, Copy, thiserror::Error)]
pub(crate) enum AgentListUnavailable {
    #[error("identity changed")]
    IdentityChanged,
    #[error("publication missing")]
    Missing,
    #[error("reconciliation pending")]
    ReconciliationPending,
    #[error("identity revision changed")]
    RevisionChanged,
    #[error("owner publication changed")]
    OwnerChanged,
    #[error("publication repair pending")]
    RepairPending,
    #[error("publication unlisted")]
    Unlisted,
}

pub(super) fn trace_preparation_failure(identity: &AgentIdentityRecord, error: &anyhow::Error) {
    let descriptor = crate::runtime_error::describe_runtime_error(error);
    let causes = crate::runtime_error::collect_runtime_error_source_chain(error);
    tracing::warn!(
        agent_id = %identity.agent_id,
        incarnation = identity.incarnation,
        identity_revision = identity.revision,
        code = %descriptor.code,
        retryable = descriptor.retryable,
        context = ?descriptor.safe_context,
        causes = ?causes,
        "could not prepare Agent list publication"
    );
}

pub(crate) fn is_list_publication_candidate(identity: &AgentIdentityRecord) -> bool {
    matches!(
        identity.status,
        AgentRegistryStatus::Active | AgentRegistryStatus::Deleting
    )
}

#[derive(Debug, Clone)]
pub(crate) struct AgentListRosterMeta {
    pub canonical_attachment: Option<AgentLifecycleAttachment>,
    pub canonical_lineage_parent: Option<String>,
    pub direct_supervisor_agent_id: Option<String>,
    pub cleanup_since: Option<DateTime<Utc>>,
    pub deletion_since: Option<DateTime<Utc>>,
}

impl AgentListRosterMeta {
    pub(crate) fn effective_attachment(
        &self,
        identity: &AgentIdentityRecord,
    ) -> AgentLifecycleAttachment {
        self.canonical_attachment.unwrap_or_else(|| {
            if identity.ownership() == crate::types::AgentOwnership::SelfOwned {
                AgentLifecycleAttachment::Independent
            } else {
                AgentLifecycleAttachment::SupervisionAttached
            }
        })
    }

    pub(crate) fn effective_lineage_parent<'a>(
        &'a self,
        identity: &'a AgentIdentityRecord,
    ) -> Option<&'a str> {
        if let Some(parent) = self.canonical_lineage_parent.as_deref() {
            return Some(parent);
        }
        match (
            identity.lineage_parent_agent_id.as_deref(),
            identity.parent_agent_id.as_deref(),
        ) {
            (Some(lineage_parent), Some(parent)) if lineage_parent != parent => None,
            (Some(parent), _) | (_, Some(parent)) => Some(parent),
            (None, None) => None,
        }
    }
}

#[derive(Debug)]
pub(crate) struct AgentListProjection {
    pub(super) identity_revision: u64,
    status: AgentStatus,
    pending: usize,
    current_run_id: Option<String>,
    waiting_reason: Option<WaitingReason>,
    workspace: Option<ActiveWorkspaceEntry>,
    attached_workspaces: Vec<AgentListWorkspaceEntry>,
    model_override: Option<ModelRouteRef>,
    model_override_reasoning_effort: Option<String>,
    model_override_service_tier: Option<ServiceTier>,
    last_requested_model: Option<ModelRouteRef>,
    last_active_model: Option<ModelRouteRef>,
    execution_driver: crate::types::AgentExecutionDriver,
    acp_last_confirmed_model: Option<String>,
    acp_last_confirmed_thinking_level: Option<String>,
    loaded_posture: AgentPostureProjection,
    // When both modes agree, share the loaded value.
    cold_posture: Option<AgentPostureProjection>,
    roster_meta: AgentListRosterMeta,
    has_open_work_or_wait: bool,
    loaded_attention: Option<OperatorAttentionProjection>,
    cold_attention: Option<Option<OperatorAttentionProjection>>,
}

impl AgentListProjection {
    #[allow(clippy::too_many_arguments)]
    fn new(
        identity: &AgentIdentityRecord,
        state: &AgentState,
        attached_workspaces: Vec<AgentListWorkspaceEntry>,
        loaded_posture: AgentPostureProjection,
        cold_posture: AgentPostureProjection,
        roster_meta: AgentListRosterMeta,
        has_open_work_or_wait: bool,
        loaded_attention: Option<OperatorAttentionProjection>,
        cold_attention: Option<OperatorAttentionProjection>,
    ) -> Self {
        let cold_posture = (cold_posture != loaded_posture).then_some(cold_posture);
        let cold_attention = (cold_attention != loaded_attention).then_some(cold_attention);
        Self {
            identity_revision: identity.revision,
            status: state.status.clone(),
            pending: state.pending,
            current_run_id: state.current_run_id.clone(),
            waiting_reason: lightweight_agent_list_waiting_reason(state),
            workspace: state
                .active_workspace_entry
                .clone()
                .map(ActiveWorkspaceEntry::without_projection_metadata),
            attached_workspaces,
            model_override: state.model_override.clone(),
            model_override_reasoning_effort: state.model_override_reasoning_effort.clone(),
            model_override_service_tier: state.model_override_service_tier,
            last_requested_model: state.last_requested_model.clone(),
            last_active_model: state.last_active_model.clone(),
            execution_driver: state.execution_driver.clone(),
            acp_last_confirmed_model: state
                .acp_session_state
                .as_ref()
                .and_then(|session| session.current_model.clone()),
            acp_last_confirmed_thinking_level: state
                .acp_session_state
                .as_ref()
                .and_then(|session| session.current_thinking_level.clone()),
            loaded_posture,
            cold_posture,
            roster_meta,
            has_open_work_or_wait,
            loaded_attention,
            cold_attention,
        }
    }

    pub(super) fn unlisted_deleting(identity: &AgentIdentityRecord) -> Self {
        let mut absent = AgentState::new(identity.agent_id.clone());
        absent.status = AgentStatus::Stopped;
        let posture = AgentPostureProjection {
            posture: AgentSchedulingPosture::Stopped,
            reason: "agent is deleting".into(),
            work_item_id: None,
            task_id: None,
            run_id: None,
        };
        Self::new(
            identity,
            &absent,
            Vec::new(),
            posture.clone(),
            posture,
            AgentListRosterMeta {
                canonical_attachment: None,
                canonical_lineage_parent: None,
                direct_supervisor_agent_id: None,
                cleanup_since: None,
                deletion_since: None,
            },
            false,
            None,
            None,
        )
    }

    pub(crate) fn roster_meta(&self) -> &AgentListRosterMeta {
        &self.roster_meta
    }

    pub(crate) fn execution_driver(&self) -> &crate::types::AgentExecutionDriver {
        &self.execution_driver
    }

    pub(crate) fn acp_last_confirmed_model(&self) -> Option<&str> {
        self.acp_last_confirmed_model.as_deref()
    }

    pub(crate) fn acp_last_confirmed_thinking_level(&self) -> Option<&str> {
        self.acp_last_confirmed_thinking_level.as_deref()
    }

    pub(crate) fn workspace_execution_root_and_access<'a>(
        &'a self,
        agent_id: &str,
        fallback_agent_home: &'a std::path::Path,
    ) -> (
        &'a std::path::Path,
        Option<crate::system::WorkspaceAccessMode>,
    ) {
        if let Some(entry) = self.workspace.as_ref() {
            let attached_ids = self
                .attached_workspaces
                .iter()
                .map(|ws| ws.workspace_id.clone())
                .collect::<Vec<_>>();
            let effective = super::workspace::effective_access_for_active_entry(
                agent_id,
                &attached_ids,
                Some(entry),
                None,
            );
            (
                entry.execution_root.as_path(),
                effective.to_legacy_access_mode(),
            )
        } else {
            (fallback_agent_home, None)
        }
    }

    pub(crate) fn effective_posture(&self, loaded: bool) -> &AgentPostureProjection {
        if loaded {
            &self.loaded_posture
        } else {
            self.cold_posture.as_ref().unwrap_or(&self.loaded_posture)
        }
    }

    pub(crate) fn effective_attention(
        &self,
        identity_status: AgentRegistryStatus,
        loaded: bool,
        live: Option<&crate::host::roster_attention::LivePrompt>,
    ) -> Option<OperatorAttentionProjection> {
        let base = if loaded {
            self.loaded_attention.clone()
        } else {
            self.cold_attention
                .as_ref()
                .unwrap_or(&self.loaded_attention)
                .clone()
        };
        if identity_status == AgentRegistryStatus::Deleting {
            base
        } else {
            roster::overlay_live_attention(base, live)
        }
    }

    pub(crate) fn is_hot(
        &self,
        identity: &AgentIdentityRecord,
        loaded: bool,
        live: Option<&crate::host::roster_attention::LivePrompt>,
    ) -> bool {
        if identity.status == AgentRegistryStatus::Deleting {
            return self.roster_meta.deletion_since.is_some();
        }
        let attention = self.effective_attention(identity.status, loaded, live);
        roster::is_roster_member_hot(
            identity.status,
            self.roster_meta.effective_attachment(identity),
            &self.status,
            self.pending,
            self.has_open_work_or_wait,
            self.effective_posture(loaded).posture,
            attention.is_some(),
        )
    }

    pub(crate) fn to_entry<'a>(
        &self,
        identity: &AgentIdentityRecord,
        loaded: bool,
        catalog: impl Into<ModelListCatalog<'a>>,
        default_agent_id: &str,
        acp_model: Option<holon_domain::AcpModelView>,
    ) -> Result<AgentListEntry> {
        let posture = self.effective_posture(loaded);
        let model = try_agent_model_list_summary_for_fields(
            catalog.into(),
            AgentModelSummaryFields {
                model_override: self.model_override.as_ref(),
                model_override_reasoning_effort: self.model_override_reasoning_effort.as_deref(),
                model_override_service_tier: self.model_override_service_tier,
                last_requested_model: self.last_requested_model.as_ref(),
                last_active_model: self.last_active_model.as_ref(),
            },
        )?;
        let runtime_model = holon_domain::RuntimeModelView::for_driver(
            &self.execution_driver,
            &holon_domain::SlimAgentModelDto::from(&model),
            acp_model.as_ref(),
        );
        Ok(AgentListEntry {
            roster: AgentRosterMembership {
                lifecycle_attachment: self.roster_meta.effective_attachment(identity),
                direct_supervisor_agent_id: self.roster_meta.direct_supervisor_agent_id.clone(),
                root_supervisor_agent_id: None,
                operator_attention: self.effective_attention(identity.status, loaded, None),
                folded_subagent_count: 0,
            },
            observation: None,
            identity: AgentIdentityView::from_record(identity, default_agent_id),
            lifecycle: holon_domain::AgentLifecycleHint::from_identity_and_status(
                &identity.agent_id,
                identity.status,
                self.status.clone(),
            ),
            status: self.status.clone(),
            scheduling_posture: posture.clone(),
            pending: self.pending,
            current_run_id: self.current_run_id.clone(),
            waiting_reason: self.waiting_reason,
            model,
            execution_driver: Some(self.execution_driver.clone()),
            runtime_model: Some(runtime_model),
            active_workspace_entry: self.workspace.clone(),
            attached_workspaces: self.attached_workspaces.clone(),
        })
    }
}

pub(crate) struct AgentListProjectionSource {
    pub(super) db: RuntimeDb,
    registry: RuntimeRegistry,
    _ledger: InputEvidenceBudgetLedger,
}

impl fmt::Debug for AgentListProjectionSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentListProjectionSource")
            .field("db", &self.db.path())
            .finish_non_exhaustive()
    }
}

impl AgentListProjectionSource {
    pub(crate) fn new(
        db: RuntimeDb,
        registry: RuntimeRegistry,
        ledger: InputEvidenceBudgetLedger,
    ) -> Self {
        Self {
            db,
            registry,
            _ledger: ledger,
        }
    }

    pub(super) fn identity(&self, agent_id: &str) -> Result<Option<AgentIdentityRecord>> {
        self.registry.agent_identity_record(agent_id)
    }

    pub(super) fn matches_identity(&self, identity: &AgentIdentityRecord) -> bool {
        self.registry.matches_agent_identity(identity)
    }

    pub(super) fn read(
        &self,
        tx: &Transaction<'_>,
        identity: &AgentIdentityRecord,
        expected_state: Option<&AgentState>,
    ) -> Result<AgentListProjection> {
        let is_deleting = identity.status == AgentRegistryStatus::Deleting;
        let rel = self.db.observer_sync().collect_single_list_relation_row(
            tx,
            &identity.agent_id,
            is_deleting,
        )?;
        if is_deleting && rel.deletion_since.is_none() {
            return Ok(AgentListProjection::unlisted_deleting(identity));
        }
        let canonical_attachment = match rel.attachment.as_deref() {
            Some("independent") => Some(AgentLifecycleAttachment::Independent),
            Some("supervision_attached") => Some(AgentLifecycleAttachment::SupervisionAttached),
            None => None,
            Some(_) => anyhow::bail!("invalid roster lifecycle attachment"),
        };
        let attachment = roster::resolve_attachment(rel.attachment.as_deref(), identity)?;
        let direct_supervisor_agent_id = if attachment == AgentLifecycleAttachment::Independent {
            None
        } else {
            rel.supervisor.or_else(|| {
                roster::resolve_legacy_supervisor_tx(
                    tx,
                    identity,
                    attachment,
                    rel.has_canonical_supervision,
                )
            })
        };
        let parse_ts = |value: Option<String>| -> Result<Option<DateTime<Utc>>> {
            value
                .as_deref()
                .map(|ts| ts.parse().context("invalid roster timestamp"))
                .transpose()
        };
        let cleanup_since = parse_ts(rel.cleanup_since)?;
        let deletion_since = parse_ts(rel.deletion_since)?;
        let roster_meta = AgentListRosterMeta {
            canonical_attachment,
            canonical_lineage_parent: rel.lineage_parent,
            direct_supervisor_agent_id,
            cleanup_since,
            deletion_since,
        };
        let facts = ContextDurableRead::new(tx, &identity.agent_id).scope_facts()?;
        ensure!(
            facts.identity.as_ref() == Some(identity),
            "list identity changed"
        );
        ensure!(
            expected_state.is_none_or(|expected| facts.state.as_deref() == Some(expected)),
            "list State differs from the committed ACK"
        );
        let state = facts.state.unwrap_or_else(|| {
            let mut absent = AgentState::new(identity.agent_id.clone());
            absent.status = AgentStatus::Stopped;
            Arc::new(absent)
        });
        let attached_workspaces = self.db.agent_secondary_workspace_list_entries(&state);
        if is_deleting {
            let posture = AgentPostureProjection {
                posture: AgentSchedulingPosture::Stopped,
                reason: "agent deletion needs attention".into(),
                work_item_id: None,
                task_id: None,
                run_id: None,
            };
            let attention = roster::derive_operator_attention(
                identity,
                &state,
                &posture,
                deletion_since,
                cleanup_since,
                std::iter::empty(),
                std::iter::empty(),
            );
            return Ok(AgentListProjection::new(
                identity,
                &state,
                attached_workspaces,
                posture.clone(),
                posture,
                roster_meta,
                false,
                attention.clone(),
                attention,
            ));
        }
        let (loaded, cold, has_open_work_or_wait, loaded_attention, cold_attention) =
            if let Some(posture) = derive_agent_posture_from_state(&state, false)? {
                let has_open_work_or_wait = attachment
                    == AgentLifecycleAttachment::SupervisionAttached
                    && state.status == AgentStatus::Stopped
                    && has_open_work_or_wait_tx(tx, &identity.agent_id)?;
                let attention = roster::derive_operator_attention(
                    identity,
                    &state,
                    &posture,
                    None,
                    cleanup_since,
                    std::iter::empty(),
                    std::iter::empty(),
                );
                (
                    posture.clone(),
                    posture,
                    has_open_work_or_wait,
                    attention.clone(),
                    attention,
                )
            } else {
                let queue = queue_posture_tx(tx, &identity.agent_id)?;
                if let Some(posture) = derive_agent_posture_from_state(&state, queue.has_queued)? {
                    let attention = roster::derive_operator_attention(
                        identity,
                        &state,
                        &posture,
                        None,
                        cleanup_since,
                        std::iter::empty(),
                        std::iter::empty(),
                    );
                    (
                        posture.clone(),
                        posture,
                        false,
                        attention.clone(),
                        attention,
                    )
                } else {
                    read_work_postures(tx, identity, &state, queue, cleanup_since)?
                }
            };
        Ok(AgentListProjection::new(
            identity,
            &state,
            attached_workspaces,
            loaded,
            cold,
            roster_meta,
            has_open_work_or_wait,
            loaded_attention,
            cold_attention,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn from_state(
        &self,
        identity: &AgentIdentityRecord,
        state: &AgentState,
        queue: Option<QueuePostureFacts>,
        work: Option<&ResidentWorkDomain>,
        scheduling: Option<&ResidentSchedulingDomain>,
        previous_meta: Option<&AgentListRosterMeta>,
    ) -> Result<Option<AgentListProjection>> {
        ensure!(state.id == identity.agent_id, "list State scope differs");
        if identity.status != AgentRegistryStatus::Active {
            return Ok(None);
        }
        let Some(meta) = previous_meta else {
            return Ok(None);
        };
        let attached_workspaces = self.db.agent_secondary_workspace_list_entries(state);
        let posture =
            derive_agent_posture_from_state(state, queue.is_some_and(|queue| queue.has_queued))?;
        if let Some(posture) = posture {
            let has_open_work_or_wait = if meta.effective_attachment(identity)
                == AgentLifecycleAttachment::SupervisionAttached
                && state.status == AgentStatus::Stopped
            {
                let Some(work) = work.filter(|w| w.coverage().live_complete) else {
                    return Ok(None);
                };
                let captured = work.capture(&WorkCaptureRequest::current())?;
                !captured.context_active_wait_conditions()?.is_empty()
                    || !captured.queue_work_ranks(state, &[])?.is_empty()
            } else {
                false
            };
            let attention = roster::derive_operator_attention(
                identity,
                state,
                &posture,
                None,
                meta.cleanup_since,
                std::iter::empty(),
                std::iter::empty(),
            );
            return Ok(Some(AgentListProjection::new(
                identity,
                state,
                attached_workspaces,
                posture.clone(),
                posture,
                meta.clone(),
                has_open_work_or_wait,
                attention.clone(),
                attention,
            )));
        }
        let (Some(queue), Some(work), Some(scheduling)) = (queue, work, scheduling) else {
            return Ok(None);
        };
        if !work.coverage().live_complete
            || work.coverage().nonopen.limit < super::resident_work::WORK_NONOPEN_WINDOW
            || !scheduling.coverage().active_triggers_complete
        {
            return Ok(None);
        }
        ensure!(
            work.scope().agent_id == state.id
                && work.scope().identity_incarnation == identity.incarnation
                && scheduling.scope() == work.scope(),
            "list Work and Scheduling scope differs"
        );
        let work = work.capture(&WorkCaptureRequest::current())?;
        let triggers = scheduling
            .active_default_trigger()?
            .map_or(&[][..], std::slice::from_ref);
        let ranked = work.queue_work_ranks(state, triggers)?;
        let mut waits = work.context_active_wait_conditions()?;
        let has_open_work_or_wait = !ranked.is_empty() || !waits.is_empty();
        let loaded = derive_ranked_work_posture(state, false, &ranked, waits.iter().copied())?;
        let loaded_attention = roster::derive_operator_attention(
            identity,
            state,
            &loaded,
            None,
            meta.cleanup_since,
            ranked.iter().map(|rank| rank.work_item),
            waits.iter().copied(),
        );
        let (cold, cold_attention) =
            match derive_agent_posture_from_state(state, queue.has_interrupted)? {
                Some(posture) => {
                    let attention = roster::derive_operator_attention(
                        identity,
                        state,
                        &posture,
                        None,
                        meta.cleanup_since,
                        ranked.iter().map(|rank| rank.work_item),
                        waits.iter().copied(),
                    );
                    (posture, attention)
                }
                None => {
                    waits.sort_unstable_by(|left, right| {
                        (
                            Reverse(left.updated_at.timestamp_millis()),
                            Reverse(left.created_at.timestamp_millis()),
                            &left.id,
                        )
                            .cmp(&(
                                Reverse(right.updated_at.timestamp_millis()),
                                Reverse(right.created_at.timestamp_millis()),
                                &right.id,
                            ))
                    });
                    let posture =
                        derive_ranked_work_posture(state, false, &ranked, waits.iter().copied())?;
                    let attention = roster::derive_operator_attention(
                        identity,
                        state,
                        &posture,
                        None,
                        meta.cleanup_since,
                        ranked.iter().map(|rank| rank.work_item),
                        waits.iter().copied(),
                    );
                    (posture, attention)
                }
            };
        Ok(Some(AgentListProjection::new(
            identity,
            state,
            attached_workspaces,
            loaded,
            cold,
            meta.clone(),
            has_open_work_or_wait,
            loaded_attention,
            cold_attention,
        )))
    }
}

fn has_open_work_or_wait_tx(tx: &Transaction<'_>, agent_id: &str) -> Result<bool> {
    let exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM work_items WHERE agent_id = ?1 AND state = 'open')
         OR EXISTS(SELECT 1 FROM wait_conditions WHERE agent_id = ?1 AND status = 'active')",
        [agent_id],
        |row| row.get(0),
    )?;
    Ok(exists)
}

// Read the live inputs only. Non-open Work ranks as completing/completed and
// cannot be selected by the list posture policy.
#[allow(clippy::type_complexity)]
fn read_work_postures(
    tx: &Transaction<'_>,
    identity: &AgentIdentityRecord,
    state: &AgentState,
    queue: QueuePostureFacts,
    cleanup_since: Option<DateTime<Utc>>,
) -> Result<(
    AgentPostureProjection,
    AgentPostureProjection,
    bool,
    Option<OperatorAttentionProjection>,
    Option<OperatorAttentionProjection>,
)> {
    use crate::runtime_db::repositories::{context_active_waits_on, context_open_work_items_on};

    let works = context_open_work_items_on(tx, &state.id)?;
    let waits = context_active_waits_on(tx, &state.id)?;
    let has_open_work_or_wait = !works.is_empty() || !waits.is_empty();
    if works.is_empty() {
        let mut loaded_waits = Vec::new();
        for wait in &waits {
            crate::runtime_db::repositories::reserve_source_vec_slot(&mut loaded_waits)?;
            loaded_waits.push(wait);
        }
        loaded_waits.sort_unstable_by(|left, right| {
            (Reverse(left.updated_at), Reverse(left.created_at), &left.id).cmp(&(
                Reverse(right.updated_at),
                Reverse(right.created_at),
                &right.id,
            ))
        });
        let loaded = derive_ranked_work_posture(state, false, &[], loaded_waits.iter().copied())?;
        let cold = derive_agent_posture_from_state(state, queue.has_interrupted)?
            .unwrap_or_else(|| loaded.clone());
        let loaded_attention = roster::derive_operator_attention(
            identity,
            state,
            &loaded,
            None,
            cleanup_since,
            std::iter::empty(),
            loaded_waits.iter().copied(),
        );
        let cold_attention = roster::derive_operator_attention(
            identity,
            state,
            &cold,
            None,
            cleanup_since,
            std::iter::empty(),
            waits.iter(),
        );
        return Ok((
            loaded,
            cold,
            has_open_work_or_wait,
            loaded_attention,
            cold_attention,
        ));
    }
    let triggers = holon_storage::external_trigger::active_external_triggers_on(tx, &state.id)?;
    let suspended = holon_storage::work_item::suspended_work_item_ids_on(tx, &state.id)?;
    ensure!(
        works.iter().all(|work| work.agent_id == state.id)
            && waits.iter().all(|wait| wait.agent_id == state.id)
            && triggers
                .iter()
                .all(|trigger| trigger.target_agent_id == state.id),
        "list posture inputs differ from State scope",
    );
    ensure!(triggers.len() <= 1, "multiple active default Triggers");
    let mut ranks: Vec<QueueWorkRank<'_>> = Vec::new();
    for work in &works {
        crate::runtime_db::repositories::reserve_source_vec_slot(&mut ranks)?;
        ranks.push(queue_work_rank(
            work,
            state.current_work_item_id.as_deref() == Some(&work.id),
            suspended.binary_search(&work.id).is_ok(),
            waits.iter(),
            &|id| {
                triggers
                    .first()
                    .filter(|trigger| trigger.external_trigger_id == id)
                    .and_then(|trigger| trigger.last_delivered_at)
            },
        ));
    }
    ranks.sort_unstable_by(compare_queue_work_rank);
    let mut loaded_waits = Vec::new();
    for wait in &waits {
        crate::runtime_db::repositories::reserve_source_vec_slot(&mut loaded_waits)?;
        loaded_waits.push(wait);
    }
    loaded_waits.sort_unstable_by(|left, right| {
        (Reverse(left.updated_at), Reverse(left.created_at), &left.id).cmp(&(
            Reverse(right.updated_at),
            Reverse(right.created_at),
            &right.id,
        ))
    });
    let loaded = derive_ranked_work_posture(state, false, &ranks, loaded_waits.iter().copied())?;
    let loaded_attention = roster::derive_operator_attention(
        identity,
        state,
        &loaded,
        None,
        cleanup_since,
        works.iter(),
        loaded_waits.iter().copied(),
    );
    let cold = match derive_agent_posture_from_state(state, queue.has_interrupted)? {
        Some(posture) => posture,
        None => derive_ranked_work_posture(state, false, &ranks, waits.iter())?,
    };
    let cold_attention = roster::derive_operator_attention(
        identity,
        state,
        &cold,
        None,
        cleanup_since,
        works.iter(),
        waits.iter(),
    );
    Ok((
        loaded,
        cold,
        has_open_work_or_wait,
        loaded_attention,
        cold_attention,
    ))
}
