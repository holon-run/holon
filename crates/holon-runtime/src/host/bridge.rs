use super::*;

impl RuntimeHostBridge {
    pub(crate) async fn drain_task_worktree_child(
        &self,
        child_id: &str,
        child_incarnation: u64,
    ) -> Result<bool> {
        self.host()?
            .drain_task_worktree_child(child_id, child_incarnation)
            .await
    }

    pub(crate) fn reserve_real_reference_cleanup_lease(
        &self,
        target: &crate::host_registry::CheckoutFenceTarget,
        verify_and_handoff: impl FnOnce(
            &[crate::runtime::workspace::WorkspaceExecutionObservation],
        ) -> Result<()>,
    ) -> Result<WorkspaceCleanupLeaseGuard> {
        self.host()?
            .inner
            .registry
            .reserve_real_reference_cleanup_lease(target, verify_and_handoff)
    }

    pub(crate) fn enter_checkout_admission(
        &self,
        target: &crate::host_registry::CheckoutFenceTarget,
    ) -> Result<crate::host_registry::CheckoutAdmissionGuard> {
        self.host()?.inner.registry.enter_checkout_admission(target)
    }

    pub(crate) fn admit_checkout_execution(
        &self,
        target: &crate::host_registry::CheckoutFenceTarget,
        observation: crate::runtime::workspace::WorkspaceExecutionObservation,
    ) -> Result<crate::host_registry::CheckoutExecutionGuard> {
        self.host()?
            .inner
            .registry
            .admit_checkout_execution(target, observation)
    }

    pub(crate) fn live_execution_observations(
        &self,
    ) -> Result<Vec<crate::runtime::workspace::WorkspaceExecutionObservation>> {
        Ok(self.host()?.inner.registry.live_execution_observations())
    }

    pub(crate) fn has_active_cleanup_lease(
        &self,
        target: &crate::host_registry::CheckoutFenceTarget,
    ) -> Result<bool> {
        Ok(self.host()?.inner.registry.has_active_cleanup_lease(target))
    }

    #[cfg(all(test, holon_lib_test_shard = "a"))]
    pub(crate) fn observe_acp(
        &self,
        observe: impl FnOnce(&mut crate::runtime::AcpSmokeObservation),
    ) {
        if let Some(host) = self.inner.upgrade() {
            if let Some(probe) = host.acp_smoke.lock().unwrap().as_mut() {
                observe(probe);
            }
        }
    }

    pub(crate) fn input_evidence_budget(
        &self,
    ) -> Result<crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger> {
        Ok(self.host()?.inner.input_evidence_budget.clone())
    }
    pub(super) fn host(&self) -> Result<RuntimeHost> {
        let inner = self
            .inner
            .upgrade()
            .ok_or_else(|| anyhow!("runtime host is no longer available"))?;
        Ok(RuntimeHost { inner })
    }

    pub(crate) fn mcp_prompt_usage(
        &self,
        agent_id: &str,
        agent_home: &std::path::Path,
        tools: &[crate::tool::ToolSpec],
    ) -> Option<String> {
        self.host()
            .ok()?
            .mcp_prompt_usage(agent_id, agent_home, tools)
    }

    pub(crate) fn claim_reserved_mutation_owner(
        &self,
        agent_id: &str,
        identity_incarnation: u64,
    ) -> Result<(MutationOwner, MutationReservation)> {
        self.host()?.inner.mutation_owners.claim_reserved(
            agent_id,
            identity_incarnation,
            self.owner_activation,
        )
    }

    pub(crate) fn mutation_owner_for(
        &self,
        agent_id: &str,
        identity_incarnation: u64,
    ) -> Result<MutationOwner> {
        self.host()?
            .inner
            .mutation_owners
            .current_owner(agent_id, identity_incarnation)
    }

    pub(crate) async fn reconcile_retiring_original_scope(
        &self,
        agent_id: &str,
        incarnation: u64,
    ) -> Result<()> {
        anyhow::ensure!(
            incarnation > 0,
            "retirement scope has no original incarnation"
        );
        let host = self.host()?;
        // reserve_mutation_scopes resolves the original complete witness group
        // before returning. No activation or installation through the old token.
        let reservations = host
            .reserve_mutation_scopes(&[(agent_id.to_owned(), incarnation)])
            .await?;
        anyhow::ensure!(
            reservations.len() == 1
                && reservations[0].agent_id() == agent_id
                && reservations[0].identity_incarnation() == incarnation,
            "retirement reconciliation changed its original scope"
        );
        drop(reservations);
        Ok(())
    }

    pub(crate) async fn install_mutation_metadata(
        &self,
        agent_id: &str,
        incarnation: u64,
        facts: &IdentityMutationFacts,
    ) -> Result<()> {
        let host = self.host()?;
        if let Some(identity) = &facts.identity {
            anyhow::ensure!(
                identity.agent_id == agent_id,
                "metadata identity scope mismatch"
            );
            let current = host.agent_identity_record(agent_id)?;
            if current.as_ref().is_none_or(|current| {
                current.incarnation < identity.incarnation
                    || (current.incarnation == identity.incarnation
                        && current.revision <= identity.revision)
            }) {
                host.cache_agent_identity(identity)?;
            }
        } else {
            host.inner
                .registry
                .forget_agent_identity(agent_id, incarnation);
            host.inner
                .mutation_owners
                .forget_agent_list(agent_id, incarnation);
        }
        let close_admission = facts.state.is_none()
            || facts.identity.as_ref().is_none_or(|identity| {
                identity.incarnation != incarnation
                    || identity.status != AgentRegistryStatus::Active
            });
        if close_admission {
            // Closing admission is synchronous. Never unload/join a runtime
            // while holding the reservation its accepted mutations may need.
            let registry = host.inner.runtimes.read().await;
            if let Some(slot) = registry
                .constructing
                .get(agent_id)
                .filter(|slot| slot.incarnation == incarnation)
            {
                slot.admission_closed.store(true, Ordering::Release);
            }
            for runtime in registry
                .agents
                .get(agent_id)
                .map(|entry| &entry.runtime)
                .into_iter()
                .chain(registry.unloading_mutations.values())
                .chain(
                    registry
                        .temporary_runtimes
                        .values()
                        .map(|entry| &entry.runtime),
                )
            {
                if runtime.instance_agent_id() == agent_id
                    && runtime.instance_incarnation() == incarnation
                {
                    runtime.close_execution_admission();
                }
            }
        }
        Ok(())
    }

    pub(crate) async fn runtime_for_mutation(
        &self,
        reservation: &MutationReservation,
    ) -> Result<Option<RuntimeHandle>> {
        let host = self.host()?;
        let registry = host.inner.runtimes.read().await;
        let active = registry
            .agents
            .get(reservation.agent_id())
            .map(|entry| &entry.runtime)
            .filter(|runtime| runtime.owns_mutation_reservation(reservation));
        Ok(active
            .or_else(|| {
                registry
                    .unloading_mutations
                    .values()
                    .find(|runtime| runtime.owns_mutation_reservation(reservation))
            })
            .or_else(|| {
                registry
                    .temporary_runtimes
                    .get(reservation.agent_id())
                    .map(|entry| &entry.runtime)
                    .filter(|runtime| runtime.owns_mutation_reservation(reservation))
            })
            .cloned())
    }

    pub(crate) async fn wait_for_bootstrap_ready(&self) -> Result<()> {
        self.host()?.wait_for_bootstrap_ready().await
    }

    /// Test seam (#4988): park a runtime bootstrap before any bootstrap
    /// mutation starts. Missing hosts are not a bootstrap failure.
    #[cfg(any(test, feature = "http-test-support"))]
    pub(crate) async fn wait_for_runtime_bootstrap_hold_for_test(&self, agent_id: &str) {
        if let Ok(host) = self.host() {
            host.wait_for_runtime_bootstrap_hold_for_test(agent_id)
                .await;
        }
    }

    pub(crate) async fn wait_for_startup_dispatch(&self) -> Result<bool> {
        self.host()?.inner.startup_dispatch.wait().await
    }

    pub(crate) fn skills_registry(&self) -> Result<Arc<RwLock<SkillsRegistry>>> {
        Ok(self.host()?.skills_registry())
    }

    pub(crate) async fn identity_for_agent(
        &self,
        agent_id: &str,
    ) -> Result<Option<AgentIdentityRecord>> {
        let host = self.host()?;
        let agent_id = agent_id.to_string();
        spawn_blocking(move || host.agent_identity_record(&agent_id)).await?
    }

    pub(crate) async fn preflight_agent_cleanup(
        &self,
        caller: &RuntimeHandle,
        agent_id: &str,
        incarnation: u64,
    ) -> Result<crate::types::AgentCleanupPreflight> {
        self.host()?
            .preflight_agent_cleanup_for_agent(caller, agent_id, incarnation)
            .await
    }

    pub(crate) async fn delete_supervised_child(
        &self,
        caller: &RuntimeHandle,
        agent_id: &str,
        incarnation: u64,
    ) -> Result<AgentDeletionJob> {
        self.host()?
            .begin_parent_agent_deletion(caller, agent_id, incarnation)
            .await
    }

    pub(crate) async fn activate_agent_deletion(&self, agent_id: &str) -> Result<()> {
        let host = self.host()?;
        let read_host = host.clone();
        let read_agent_id = agent_id.to_string();
        spawn_blocking(move || {
            let identity = read_host
                .runtime_db()
                .agent_identities()
                .latest(&read_agent_id)?
                .ok_or_else(|| {
                    anyhow!("agent {read_agent_id} identity not found after deletion admission")
                })?;
            read_host.cache_agent_identity(&identity)
        })
        .await??;
        host.unload_runtime(agent_id).await;
        host.notify_deletion_coordinator();
        Ok(())
    }

    pub(crate) async fn canonical_relations_for_agent(
        &self,
        agent_id: &str,
    ) -> Result<Option<crate::types::AgentCanonicalRelationsProjection>> {
        let db = self.host()?.runtime_db().clone();
        let agent_id = agent_id.to_string();
        spawn_blocking(move || db.agent_canonical_relations().latest(&agent_id)).await?
    }

    pub(crate) async fn child_summaries(
        &self,
        parent_agent_id: &str,
    ) -> Result<Vec<ChildAgentSummary>> {
        self.host()?.child_agent_summaries(parent_agent_id).await
    }

    /// Get a full AgentSummary for a given agent_id without starting an
    /// unloaded target runtime.
    pub(crate) async fn agent_summary_for(
        &self,
        agent_id: &str,
    ) -> Result<crate::runtime::OwnedAgentSummaryRead> {
        self.host()?
            .local_agent_summary(agent_id)
            .await
            .map_err(|error| match error {
                PublicAgentError::Runtime(error) => error,
                error => error.into(),
            })
    }

    pub(crate) async fn child_turn_index(&self, agent_id: &str) -> Result<u64> {
        let summary = self.agent_summary_for(agent_id).await?;
        Ok(summary.agent.turn_index)
    }

    pub(crate) async fn agent_status_projection_for(
        &self,
        agent_id: &str,
    ) -> Result<LightweightAgentStateProjection> {
        self.host()?
            .local_agent_lightweight_projection(agent_id)
            .await
            .map_err(|error| match error {
                PublicAgentError::Runtime(error) => error,
                error => error.into(),
            })
    }

    pub(crate) async fn child_observability(
        &self,
        target: &crate::types::TaskTargetRef,
    ) -> Result<Option<crate::types::ChildAgentObservabilitySnapshot>> {
        let host = self.host()?;
        let Some(identity) = host.agent_identity_record(&target.agent_id)? else {
            return Ok(None);
        };
        // A missing legacy incarnation can only refer to the first identity.
        let incarnation = target.incarnation.unwrap_or(1);
        if target.kind != crate::types::TaskTargetKind::ChildAgent
            || identity.incarnation != incarnation
            || identity.status != AgentRegistryStatus::Active
            || !host.agent_data_dir(&target.agent_id).exists()
        {
            return Ok(None);
        }
        if let Some(runtime) = host.try_get_loaded_runtime(&target.agent_id).await {
            if runtime.instance_incarnation() != incarnation {
                return Ok(None);
            }
            return Ok(Some(runtime.child_agent_observability().await?));
        }
        Ok(Some(
            host.acquire_cold_summary(&identity)
                .await?
                .observability()?,
        ))
    }

    pub(crate) async fn reusable_agent_exists(&self, agent_id: &str) -> Result<bool> {
        let host = self.host()?;
        let Some(identity) = host.agent_identity_record(agent_id)? else {
            return Ok(false);
        };
        Ok(
            identity.status == AgentRegistryStatus::Active
                && host.agent_data_dir(agent_id).exists(),
        )
    }

    pub(crate) async fn spawn_child_task(
        &self,
        parent_runtime: RuntimeHandle,
        task: &TaskRecord,
        prompt: String,
        authority_class: AuthorityClass,
        worktree: bool,
        template: Option<String>,
        name: Option<String>,
        model_resolution: AgentModelResolution,
    ) -> Result<ChildTaskSpawn> {
        #[cfg(test)]
        if let Some(error) = self.host()?.inner.spawn_child_error.lock().unwrap().take() {
            return Err(error);
        }
        self.host()?
            .spawn_child_task(
                parent_runtime,
                task,
                prompt,
                authority_class,
                worktree,
                template,
                name,
                model_resolution,
            )
            .await
    }

    pub(crate) async fn invoke_existing_agent(
        &self,
        task: &TaskRecord,
        target_agent_id: &str,
        message_text: String,
        authority_class: AuthorityClass,
    ) -> Result<ChildTaskSpawn> {
        Box::pin(self.host()?.invoke_existing_agent(
            task,
            target_agent_id,
            message_text,
            authority_class,
        ))
        .await
    }

    pub(crate) async fn deliver_agent_message(
        &self,
        prepared: &crate::runtime::PreparedAgentMessageDelivery,
    ) -> Result<AgentMessageAdmission> {
        Box::pin(self.host()?.deliver_agent_message(prepared, None)).await
    }

    pub(crate) async fn create_agent(
        &self,
        parent_runtime: RuntimeHandle,
        request: CreateAgentRequest,
    ) -> Result<AgentCreateResult> {
        self.host()?.create_agent(parent_runtime, request).await
    }

    pub(crate) async fn record_operator_notification(
        &self,
        agent_id: &str,
        record: &OperatorNotificationRecord,
    ) -> Result<()> {
        let runtime = self.host()?.get_or_create_agent(agent_id).await?;
        runtime.persist_operator_notification(record).await
    }

    pub(crate) async fn submit_operator_notification_delivery(
        &self,
        agent_id: &str,
        record: &OperatorNotificationRecord,
    ) -> Result<()> {
        let runtime = self.host()?.get_or_create_agent(agent_id).await?;
        let _ = runtime
            .submit_operator_notification_delivery(record)
            .await?;
        Ok(())
    }

    pub(crate) async fn await_agent_invocation_terminal_result(
        &self,
        child_agent_id: &str,
        _child_turn_baseline: u64,
        delivery_id: Option<&str>,
        invocation_task_id: &str,
        worktree: bool,
    ) -> Result<ChildTaskTerminalResult> {
        if let Some(delivery_id) = delivery_id {
            return self
                .host()?
                .await_invocation_delivery_terminal_result(
                    child_agent_id,
                    delivery_id,
                    invocation_task_id,
                    worktree,
                )
                .await;
        }
        anyhow::bail!("source-bound child invocations require canonical resolution")
    }

    pub(crate) async fn resolve_supervised_invocation_with_roles(
        &self,
        task: &TaskRecord,
        child_agent_id: &str,
        worktree: bool,
        task_roles: &mut Vec<crate::runtime::TaskParentTurnSession>,
    ) -> Result<ChildInvocationResolution> {
        self.host()?
            .resolve_supervised_invocation_with_roles(task, child_agent_id, worktree, task_roles)
            .await
    }

    pub(crate) async fn supervised_invocation_observation(
        &self,
        task: &TaskRecord,
    ) -> Result<Value> {
        self.host()?.supervised_invocation_observation(task).await
    }

    pub(crate) fn agent_message_delivery_rowid(&self, delivery_id: &str) -> Result<i64> {
        self.host()?
            .runtime_db()
            .agent_message_deliveries()
            .rowid(delivery_id)?
            .ok_or_else(|| {
                anyhow!(
                    "accepted agent message delivery {delivery_id} is missing from the durable ledger"
                )
            })
    }

    pub(crate) async fn deleted_task_target_result(
        &self,
        agent_id: &str,
        incarnation: Option<u64>,
    ) -> Result<Option<ChildTaskTerminalResult>> {
        self.host()?
            .deleted_task_target_result(agent_id, incarnation)
            .await
    }

    pub(crate) async fn await_agent_message(
        &self,
        recipient_agent_id: &str,
        sender_agent_id: &str,
        after_delivery_rowid: i64,
        expected_incarnation: Option<u64>,
        waiting_task_id: Option<&str>,
    ) -> Result<ChildTaskTerminalResult> {
        self.host()?
            .await_agent_message(
                recipient_agent_id,
                sender_agent_id,
                after_delivery_rowid,
                expected_incarnation,
                waiting_task_id,
            )
            .await
    }

    #[cfg(test)]
    pub(crate) async fn stop_private_agent_for_task_stop(
        &self,
        original: Arc<crate::runtime_db::task_stop::TaskStopRecord>,
    ) -> Result<TaskStopChildRetirement> {
        self.host()?
            .stop_private_agent_for_task_stop(original)
            .await
    }

    pub(crate) async fn deliver_child_followup(
        &self,
        parent_agent_id: &str,
        task_id: &str,
        child_agent_id: &str,
        input: &str,
        authority_class: AuthorityClass,
    ) -> Result<bool> {
        if !self.reusable_agent_exists(child_agent_id).await? {
            return Ok(false);
        }
        let runtime = match self.host()?.get_or_create_agent(child_agent_id).await {
            Ok(runtime) => runtime,
            Err(error) => {
                if !self.reusable_agent_exists(child_agent_id).await? {
                    return Ok(false);
                }
                return Err(error);
            }
        };
        let mut message = crate::types::MessageEnvelope::new(
            child_agent_id.to_string(),
            crate::types::MessageKind::InternalFollowup,
            crate::types::MessageOrigin::Task {
                task_id: task_id.to_string(),
            },
            authority_class.clone(),
            crate::types::Priority::Normal,
            crate::types::MessageBody::Text {
                text: input.to_string(),
            },
        )
        .with_admission(
            crate::types::MessageDeliverySurface::RuntimeSystem,
            crate::types::AdmissionContext::RuntimeOwned,
        );
        message.metadata = Some(json!({
            "delegated_task_id": task_id,
            "parent_agent_id": parent_agent_id,
            "child_agent_id": child_agent_id,
            "followup_via": "task_input",
            "delegated_authority_class": authority_class,
        }));
        self.enqueue_child_followup(runtime, message).await
    }

    pub(super) async fn enqueue_child_followup(
        &self,
        mut runtime: RuntimeHandle,
        message: MessageEnvelope,
    ) -> Result<bool> {
        for _ in 0..3 {
            match runtime.enqueue(message.clone()).await {
                Ok(_) => return Ok(true),
                Err(error)
                    if describe_runtime_error(&error).code == "runtime_instance_retiring" =>
                {
                    runtime = match self.host()?.get_or_create_agent(&message.agent_id).await {
                        Ok(runtime) => runtime,
                        Err(error) => {
                            if !self.reusable_agent_exists(&message.agent_id).await? {
                                return Ok(false);
                            }
                            return Err(error);
                        }
                    };
                }
                Err(error) => return Err(error),
            }
        }
        Err(crate::runtime::execution_admission::closed_error())
    }

    pub(crate) async fn acquire_workspace_occupancy(
        &self,
        workspace_id: &str,
        execution_root_id: &str,
        holder_agent_id: &str,
        access_mode: WorkspaceAccessMode,
    ) -> Result<Option<WorkspaceOccupancyRecord>> {
        self.host()?.acquire_workspace_occupancy(
            workspace_id,
            execution_root_id,
            holder_agent_id,
            access_mode,
        )
    }

    pub(crate) async fn release_workspace_occupancy(
        &self,
        occupancy_id: &str,
    ) -> Result<Option<WorkspaceOccupancyRecord>> {
        self.host()?.release_workspace_occupancy(occupancy_id)
    }

    pub(crate) fn workspace_occupancy_by_id(
        &self,
        occupancy_id: &str,
    ) -> Result<Option<WorkspaceOccupancyRecord>> {
        self.host()?.workspace_occupancy_by_id(occupancy_id)
    }

    pub(crate) async fn workspace_occupancies(&self) -> Result<Vec<WorkspaceOccupancyRecord>> {
        self.host()?.workspace_occupancies()
    }

    pub(crate) async fn acquire_workspace_cleanup_lease(
        &self,
        execution_root_id: &str,
    ) -> Result<WorkspaceCleanupLeaseGuard> {
        self.host()?
            .acquire_workspace_cleanup_lease(execution_root_id)
    }

    pub(crate) async fn workspace_entry_by_id(
        &self,
        workspace_id: &str,
    ) -> Result<Option<WorkspaceEntry>> {
        Ok(self
            .host()?
            .workspace_entries()?
            .into_iter()
            .find(|entry| entry.workspace_id == workspace_id))
    }

    pub(crate) async fn ensure_workspace_entry(
        &self,
        workspace_anchor: PathBuf,
    ) -> Result<WorkspaceEntry> {
        self.host()?.ensure_workspace_entry(workspace_anchor)
    }
}
