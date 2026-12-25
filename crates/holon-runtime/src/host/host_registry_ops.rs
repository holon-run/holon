use super::*;

impl RuntimeHost {
    pub fn workspace_entries(&self) -> Result<Vec<WorkspaceEntry>> {
        self.inner.registry.workspace_entries()
    }

    pub fn workspace_occupancies(&self) -> Result<Vec<WorkspaceOccupancyRecord>> {
        self.inner.registry.workspace_occupancies()
    }

    pub fn agent_identity_record(&self, agent_id: &str) -> Result<Option<AgentIdentityRecord>> {
        self.inner.registry.agent_identity_record(agent_id)
    }

    pub(crate) fn agent_identity_records(&self) -> Result<Vec<AgentIdentityRecord>> {
        self.inner.registry.agent_identity_records()
    }

    #[cfg(any(test, feature = "http-test-support"))]
    pub fn append_agent_identity(&self, record: &AgentIdentityRecord) -> Result<()> {
        self.inner.registry.append_agent_identity(record)?;
        self.prepare_agent_list_identity(record);
        Ok(())
    }

    pub(crate) fn cache_agent_identity(&self, record: &AgentIdentityRecord) -> Result<()> {
        let previous = self
            .inner
            .registry
            .agent_identity_record(&record.agent_id)?;
        self.inner.registry.cache_agent_identity(record)?;
        if let Some(previous) =
            previous.filter(|previous| previous.incarnation != record.incarnation)
        {
            self.inner
                .mutation_owners
                .forget_agent_list(&previous.agent_id, previous.incarnation);
        }
        self.prepare_agent_list_identity(record);
        Ok(())
    }

    pub(super) fn prepare_agent_list_identity(&self, identity: &AgentIdentityRecord) {
        let owners = &self.inner.mutation_owners;
        if !crate::runtime::agent_list_projection::is_list_publication_candidate(identity) {
            owners.forget_agent_list(&identity.agent_id, identity.incarnation);
            return;
        }
        // Caching a Deleting identity must never block on SQLite readers (e.g.
        // under reader saturation while fencing a cold activation). Newly
        // Deleting agents start unlisted; startup seeding and NeedsAttention
        // parking refresh from storage explicitly.
        if identity.status == AgentRegistryStatus::Deleting {
            owners.prepare_deleting_agent_list(identity);
            return;
        }
        if let Err(error) = owners.seed_agent_list(std::slice::from_ref(identity), false) {
            warn!(agent_id = %identity.agent_id, %error, "could not seed Agent list publication");
        }
    }

    pub(crate) fn refresh_agent_list_identity(&self, identity: &AgentIdentityRecord) {
        let owners = &self.inner.mutation_owners;
        if !crate::runtime::agent_list_projection::is_list_publication_candidate(identity) {
            owners.forget_agent_list(&identity.agent_id, identity.incarnation);
            return;
        }
        if let Err(error) = owners.seed_agent_list(std::slice::from_ref(identity), true) {
            warn!(agent_id = %identity.agent_id, %error, "could not refresh Agent list publication");
        }
    }

    pub(super) fn refresh_agent_list(&self) -> Result<()> {
        self.inner
            .mutation_owners
            .seed_agent_list(&self.agent_identity_records()?, true)
    }

    pub(super) fn workspace_occupancy_by_id(
        &self,
        occupancy_id: &str,
    ) -> Result<Option<WorkspaceOccupancyRecord>> {
        self.inner.registry.workspace_occupancy_by_id(occupancy_id)
    }

    pub(super) fn acquire_workspace_occupancy(
        &self,
        workspace_id: &str,
        execution_root_id: &str,
        holder_agent_id: &str,
        access_mode: WorkspaceAccessMode,
    ) -> Result<Option<WorkspaceOccupancyRecord>> {
        self.inner.registry.acquire_workspace_occupancy(
            workspace_id,
            execution_root_id,
            holder_agent_id,
            access_mode,
        )
    }

    pub(super) fn release_workspace_occupancy(
        &self,
        occupancy_id: &str,
    ) -> Result<Option<WorkspaceOccupancyRecord>> {
        self.inner
            .registry
            .release_workspace_occupancy(occupancy_id)
    }

    pub(crate) fn acquire_workspace_cleanup_lease(
        &self,
        execution_root_id: &str,
    ) -> Result<WorkspaceCleanupLeaseGuard> {
        self.inner
            .registry
            .acquire_workspace_cleanup_lease(execution_root_id)
    }

    pub(crate) fn reserve_real_reference_cleanup_lease(
        &self,
        target: &crate::host_registry::CheckoutFenceTarget,
        verify_and_handoff: impl FnOnce(
            &[crate::runtime::workspace::WorkspaceExecutionObservation],
        ) -> Result<()>,
    ) -> Result<WorkspaceCleanupLeaseGuard> {
        self.inner
            .registry
            .reserve_real_reference_cleanup_lease(target, verify_and_handoff)
    }

    pub(crate) fn acquire_workspace_reconciliation_lease(
        &self,
        execution_root_id: &str,
    ) -> Result<WorkspaceCleanupLeaseGuard> {
        self.inner
            .registry
            .acquire_workspace_reconciliation_lease(execution_root_id)
    }

    pub(crate) fn acquire_workspace_reconciliation_lease_with_live_executions(
        &self,
        execution_root_id: &str,
    ) -> Result<(
        WorkspaceCleanupLeaseGuard,
        Vec<crate::runtime::workspace::WorkspaceExecutionObservation>,
    )> {
        self.inner
            .registry
            .acquire_workspace_reconciliation_lease_with_live_executions(execution_root_id)
    }

    pub(crate) fn live_execution_observations(
        &self,
    ) -> Vec<crate::runtime::workspace::WorkspaceExecutionObservation> {
        self.inner.registry.live_execution_observations()
    }

    pub(crate) fn has_active_cleanup_lease(
        &self,
        target: &crate::host_registry::CheckoutFenceTarget,
    ) -> bool {
        self.inner.registry.has_active_cleanup_lease(target)
    }

    #[cfg(test)]
    pub(crate) fn registry_for_test(&self) -> &crate::host_registry::RuntimeRegistry {
        &self.inner.registry
    }

    pub fn ensure_workspace_entry(&self, workspace_anchor: PathBuf) -> Result<WorkspaceEntry> {
        self.inner.registry.ensure_workspace_entry(workspace_anchor)
    }

    pub fn agent_data_dir(&self, agent_id: &str) -> PathBuf {
        self.config().data_dir.join("agents").join(agent_id)
    }

    pub(crate) fn is_temporary_agent_id(agent_id: &str) -> bool {
        agent_id.starts_with(TEMP_AGENT_PREFIX)
    }

    pub(super) fn validate_agent_id(&self, agent_id: &str) -> Result<()> {
        self.inner.registry.validate_agent_id(agent_id)
    }
}
