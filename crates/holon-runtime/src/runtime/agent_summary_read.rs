//! Scheduling observations follow the original summary DTO until serialization.
use super::resident_scheduling::CapturedScheduling;
use super::scheduling_output::{project_selected_scheduling_records, SchedulingReadMaterial};
use super::*;
use crate::types::AgentPostureProjection;
use std::ops::Deref;

/// The JSON representation is the original `AgentSummary`.
pub struct OwnedAgentSummaryRead {
    summary: AgentSummary,
    material: AgentSummaryReadMaterial,
}
pub(crate) struct AgentSummaryReadMaterial {
    _scheduling: SchedulingReadMaterial,
    _resources: Option<super::resource_observation::InstructionResourceRead>,
}
struct SummaryWire {
    bytes: Vec<u8>,
    _material: AgentSummaryReadMaterial,
}
impl AsRef<[u8]> for SummaryWire {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}
impl OwnedAgentSummaryRead {
    pub(crate) fn new(summary: AgentSummary, scheduling: SchedulingReadMaterial) -> Self {
        Self {
            summary,
            material: AgentSummaryReadMaterial {
                _scheduling: scheduling,
                _resources: None,
            },
        }
    }

    pub(super) fn with_resources(
        mut self,
        resources: super::resource_observation::InstructionResourceRead,
    ) -> Self {
        self.material._resources = Some(resources);
        self
    }

    pub fn into_json_bytes(self) -> Result<tokio_util::bytes::Bytes> {
        let bytes = serde_json::to_vec(&self.summary)?;
        Ok(tokio_util::bytes::Bytes::from_owner(SummaryWire {
            bytes,
            _material: self.material,
        }))
    }
}
impl Deref for OwnedAgentSummaryRead {
    type Target = AgentSummary;
    fn deref(&self) -> &Self::Target {
        &self.summary
    }
}
impl std::fmt::Debug for OwnedAgentSummaryRead {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(&self.summary, formatter)
    }
}
impl serde::Serialize for OwnedAgentSummaryRead {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serde::Serialize::serialize(&self.summary, serializer)
    }
}

pub(crate) fn active_trigger_summaries<'a>(
    records: impl IntoIterator<Item = &'a ExternalTriggerRecord>,
) -> Result<Vec<ExternalTriggerSummary>> {
    let mut summaries = Vec::new();
    for record in records
        .into_iter()
        .filter(|record| record.status == ExternalTriggerStatus::Active)
    {
        crate::runtime_db::repositories::reserve_source_vec_slot(&mut summaries)?;
        let record = super::scheduling_output::external_trigger_state_snapshot(record)?;
        summaries.push(ExternalTriggerSummary {
            external_trigger_id: record.external_trigger_id,
            target_agent_id: record.target_agent_id,
            scope: record.scope,
            delivery_mode: record.delivery_mode,
            status: record.status,
            delivery_count: record.delivery_count,
            created_at: record.created_at,
            revoked_at: record.revoked_at,
            last_delivered_at: record.last_delivered_at,
        });
    }
    Ok(summaries)
}
impl RuntimeHandle {
    pub(in crate::runtime) async fn capture_summary_scheduler(
        &self,
    ) -> Result<(
        super::state_mutation::PreparedSchedulerRead,
        AgentIdentityView,
        crate::runtime_db::current_query::CurrentSchedulerMetadata,
        super::resource_observation::InstructionResourceRead,
    )> {
        let root = self
            .capture_observer_root_async(&self.inner.runtime_db)
            .await?;
        self.summary_scheduler_from_root(&root)
    }

    fn summary_scheduler_from_root(
        &self,
        root: &super::resident_state::AgentSnapshot,
    ) -> Result<(
        super::state_mutation::PreparedSchedulerRead,
        AgentIdentityView,
        crate::runtime_db::current_query::CurrentSchedulerMetadata,
        super::resource_observation::InstructionResourceRead,
    )> {
        let (read, identity, metadata) = self.roster_scheduler_from_root(root)?;
        let resources =
            self.capture_instruction_resources(root, &self.inner.config_snapshot.load_full())?;
        Ok((read, identity, metadata, resources))
    }

    pub(super) fn roster_scheduler_from_root(
        &self,
        root: &super::resident_state::AgentSnapshot,
    ) -> Result<(
        super::state_mutation::PreparedSchedulerRead,
        AgentIdentityView,
        crate::runtime_db::current_query::CurrentSchedulerMetadata,
    )> {
        let query = self
            .roster_query_from_root(root)?
            .context("Summary Current identity needs preparation")?;
        let read = self.capture_operator_scheduler_from_root(root, self.now())?;
        let identity =
            AgentIdentityView::from_record(&query.identity, &self.inner.default_agent_id);
        Ok((read, identity, query.scheduler))
    }

    fn roster_query_from_root<'a>(
        &self,
        root: &'a super::resident_state::AgentSnapshot,
    ) -> Result<Option<&'a crate::runtime_db::current_query::CurrentQuery>> {
        anyhow::ensure!(
            root.state.id == self.inner.mutation_owner.agent_id()
                && root.token.identity_incarnation == self.inner.identity_incarnation,
            "Summary root scope differs"
        );
        let Some(query) = root
            .current
            .as_ref()
            .and_then(|current| current.query.as_ref())
        else {
            return Ok(None);
        };
        anyhow::ensure!(
            query.scope.agent_id == root.state.id
                && query.scope.identity_incarnation == root.token.identity_incarnation,
            "Summary Current scope differs"
        );
        query.validate_binding(&query.scope, &self.inner.input_evidence_budget)?;
        anyhow::ensure!(
            query.identity.agent_id == root.state.id
                && query.identity.incarnation == root.token.identity_incarnation
                && query.identity.status == crate::types::AgentRegistryStatus::Active,
            "Summary identity differs"
        );
        Ok(Some(query))
    }

    pub(crate) fn agent_list_entry_from_projection(
        &self,
        identity: &crate::types::AgentIdentityRecord,
        projection: &super::agent_list_projection::AgentListProjection,
        acp_model: Option<holon_domain::AcpModelView>,
    ) -> Result<crate::types::AgentListEntry> {
        projection.to_entry(
            identity,
            true,
            &self.inner.config_snapshot.load().model_catalog,
            &self.inner.default_agent_id,
            acp_model,
        )
    }

    pub(crate) async fn agent_tree_entry_read(
        &self,
        expected_identity: &crate::types::AgentIdentityRecord,
    ) -> Result<crate::types::AgentListEntry> {
        self.check_roster_identity(expected_identity)?;
        let root = self
            .capture_observer_root_async(&self.inner.runtime_db)
            .await?;
        let query = self
            .roster_query_from_root(&root)?
            .context("Summary Current identity needs preparation")?;
        let posture = match crate::storage::derive_agent_posture_from_state(
            &root.state,
            query.scheduler.has_queued_input,
        )? {
            Some(posture) => posture,
            None => {
                self.capture_operator_scheduler_from_root(&root, self.now())?
                    .scheduling_posture
            }
        };
        let acp_model = if !root.state.execution_driver.is_native() {
            let cache_key = self.acp_model_cache_key_for_state(&root.state);
            let request = self
                .runtime_db()
                .acp_model_request(&root.state.id, query.identity.incarnation)
                .await?;
            let cached_choices = cache_key
                .as_ref()
                .and_then(|key| self.acp_model_cache().get(key));
            let last_confirmed = super::acp_model::LastConfirmedAcpState::from_session(
                root.state.acp_session_state.as_deref(),
            );
            Some(self.live_acp_model_view(
                &root.state.execution_driver,
                last_confirmed,
                request,
                cached_choices,
            ))
        } else {
            None
        };
        self.agent_list_entry_from_state(&root.state, &query.identity, posture, acp_model)
    }

    fn check_roster_identity(&self, identity: &crate::types::AgentIdentityRecord) -> Result<()> {
        anyhow::ensure!(
            identity.agent_id == self.inner.mutation_owner.agent_id()
                && identity.incarnation == self.inner.identity_incarnation,
            "roster identity differs from loaded owner"
        );
        Ok(())
    }

    fn agent_list_entry_from_state(
        &self,
        agent: &AgentState,
        identity: &crate::types::AgentIdentityRecord,
        scheduling_posture: AgentPostureProjection,
        acp_model: Option<holon_domain::AcpModelView>,
    ) -> Result<crate::types::AgentListEntry> {
        let model = super::try_agent_model_list_summary_for_catalog(
            &self.inner.config_snapshot.load_full().model_catalog,
            agent,
        )?;
        let runtime_model = holon_domain::RuntimeModelView::for_driver(
            &agent.execution_driver,
            &holon_domain::SlimAgentModelDto::from(&model),
            acp_model.as_ref(),
        );
        let attached_workspaces = self
            .inner
            .runtime_db
            .agent_secondary_workspace_list_entries(agent);
        Ok(crate::types::AgentListEntry {
            roster: Default::default(),
            observation: None,
            identity: AgentIdentityView::from_record(identity, &self.inner.default_agent_id),
            lifecycle: holon_domain::AgentLifecycleHint::from_status(
                &agent.id,
                agent.status.clone(),
            ),
            status: agent.status.clone(),
            scheduling_posture,
            pending: agent.pending,
            current_run_id: agent.current_run_id.clone(),
            waiting_reason: super::lightweight_agent_list_waiting_reason(agent),
            model,
            execution_driver: Some(agent.execution_driver.clone()),
            runtime_model: Some(runtime_model),
            active_workspace_entry: agent
                .active_workspace_entry
                .clone()
                .map(crate::types::ActiveWorkspaceEntry::without_projection_metadata),
            attached_workspaces,
        })
    }

    pub(super) fn summary_triggers_from_capture(
        &self,
        selected: CapturedScheduling,
    ) -> Result<(Vec<ExternalTriggerSummary>, SchedulingReadMaterial)> {
        let (timers, triggers, material) = project_selected_scheduling_records(selected, 0)?;
        debug_assert!(timers.is_empty());
        // Only the final public scalar subset is copied; the body stays shared.
        Ok((
            active_trigger_summaries(triggers.iter().map(|row| &**row))?,
            material,
        ))
    }
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
#[path = "agent_summary_read_tests.rs"]
mod tests;

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
#[path = "agent_summary_cut_tests.rs"]
mod cut_tests;
