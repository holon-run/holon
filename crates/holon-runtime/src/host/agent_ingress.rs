use super::*;
use crate::types::AgentLifecycleAttachment;

impl RuntimeHost {
    pub async fn get_public_agent_for_external_ingress(
        &self,
        agent_id: &str,
    ) -> std::result::Result<RuntimeHandle, PublicAgentError> {
        let identity = self.active_agent_identity(agent_id)?;
        self.ensure_external_ingress_attachment(&identity)?;
        self.get_active_agent_for_message_ingress(
            agent_id,
            RuntimeActivationReason::ExternalIngress,
            identity.incarnation,
        )
        .await
    }

    /// Unbound external ingress stays fenced off from supervised subagents:
    /// admission follows the orthogonal lifecycle attachment, not visibility
    /// (#5180). Explicit external-trigger and message-policy grants keep
    /// their own admission paths.
    fn ensure_external_ingress_attachment(
        &self,
        identity: &AgentIdentityRecord,
    ) -> std::result::Result<(), PublicAgentError> {
        let attachment = self
            .runtime_db()
            .agent_canonical_relations()
            .latest(&identity.agent_id)
            .map_err(PublicAgentError::Runtime)?
            .and_then(|relations| relations.lifecycle_attachment)
            .map(|record| record.attachment)
            .unwrap_or_else(|| match identity.ownership() {
                AgentOwnership::SelfOwned => AgentLifecycleAttachment::Independent,
                AgentOwnership::ParentSupervised => AgentLifecycleAttachment::SupervisionAttached,
            });
        if attachment != AgentLifecycleAttachment::Independent {
            return Err(PublicAgentError::Private {
                agent_id: identity.agent_id.clone(),
            });
        }
        Ok(())
    }

    /// Operator visibility is not an external/peer ingress grant.
    pub async fn get_agent_for_operator_prompt(
        &self,
        agent_id: &str,
    ) -> std::result::Result<RuntimeHandle, PublicAgentError> {
        let identity = self.active_agent_identity(agent_id)?;
        // Durable admission only (#4988): a POST /prompt receipt is issued
        // once the message and its recoverable scheduling intent are
        // committed. The receipt therefore must not wait for agent
        // activation bootstrap or the provider; the activated runtime task
        // settles bootstrap failures (including quarantine fencing) in the
        // background while the queued message remains recoverable.
        self.ensure_agent_not_stopped(agent_id)?;
        self.activate_agent_observed_for_incarnation(
            agent_id,
            RuntimeActivationReason::OperatorControl,
            None,
            Some(identity.incarnation),
        )
        .await
        .map_err(Self::public_activation_error)
    }

    async fn get_active_agent_for_message_ingress(
        &self,
        agent_id: &str,
        reason: RuntimeActivationReason,
        incarnation: u64,
    ) -> std::result::Result<RuntimeHandle, PublicAgentError> {
        self.ensure_agent_not_stopped(agent_id)?;
        let runtime = self
            .activate_agent_observed_for_incarnation(agent_id, reason, None, Some(incarnation))
            .await
            .map_err(Self::public_activation_error)?;
        let instance_incarnation = runtime.instance_incarnation();
        self.await_bootstrap_isolating_local_failure(&runtime, agent_id, instance_incarnation)
            .await
            .map_err(PublicAgentError::Runtime)?;
        Ok(runtime)
    }

    fn ensure_agent_not_stopped(
        &self,
        agent_id: &str,
    ) -> std::result::Result<(), PublicAgentError> {
        let state = self
            .agent_storage(agent_id)
            .map_err(PublicAgentError::Runtime)?
            .read_agent()
            .map_err(PublicAgentError::Runtime)?
            .unwrap_or_else(|| AgentState::new(agent_id.to_string()));
        if state.status == AgentStatus::Stopped {
            return Err(PublicAgentError::Stopped {
                agent_id: agent_id.to_string(),
            });
        }
        Ok(())
    }

    pub async fn control_public_agent(
        &self,
        agent_id: &str,
        action: crate::types::ControlAction,
    ) -> std::result::Result<RuntimeHandle, PublicAgentError> {
        let runtime = self.get_public_agent(agent_id).await?;
        let admission = runtime
            .execution_admission_lease()
            .map_err(PublicAgentError::Runtime)?;
        let (control_key, invocation) = runtime.freeze_direct_control(
            action.clone(),
            crate::types::AuthorityClass::OperatorInstruction,
        );
        let was_stopped = matches!(
            runtime
                .agent_state()
                .await
                .map_err(PublicAgentError::Runtime)?
                .status,
            AgentStatus::Stopped
        );
        if action.is_start() && was_stopped {
            let host = self.clone();
            let agent_id = agent_id.to_owned();
            // Host accepts the entire handoff before retiring the old instance.
            // Its closed runtime task admission must never be reopened.
            return self
                .run_owned_external_mutation(async move {
                    host.drain_runtime_scope(
                        &agent_id,
                        Some(runtime.instance_incarnation()),
                        Some(runtime.instance_owner_epoch()),
                    )
                    .await?;
                    runtime
                        .apply_host_admitted_control(control_key, invocation, admission)
                        .await?;
                    host.notify_runtime_recovery(&agent_id).await;
                    host.get_public_agent(&agent_id)
                        .await
                        .map_err(|error| anyhow!(error))
                })
                .await
                .map_err(PublicAgentError::Runtime);
        }
        runtime
            .control_command_admitted(control_key, invocation, admission)
            .await
            .map_err(PublicAgentError::Runtime)?;
        if matches!(action, crate::types::ControlAction::Stop) {
            let _ = self.evict_agent_mcp_sessions(agent_id).await;
        }
        self.notify_runtime_recovery(agent_id).await;
        Ok(runtime)
    }

    pub async fn abort_public_agent_current_run(
        &self,
        agent_id: &str,
        request: crate::runtime::CurrentRunAbortRequest,
    ) -> std::result::Result<crate::runtime::CurrentRunAbortOutcome, PublicAgentError> {
        let stop_after_abort = matches!(
            request.mode,
            crate::runtime::CurrentRunAbortMode::StopAfterAbort
        );
        let runtime = self.get_public_agent(agent_id).await?;
        let outcome = runtime
            .abort_current_run(request)
            .await
            .map_err(PublicAgentError::Runtime)?;
        if stop_after_abort {
            let _ = self.evict_agent_mcp_sessions(agent_id).await;
        }
        Ok(outcome)
    }

    pub async fn enqueue_public_work_item(
        &self,
        agent_id: &str,
        objective: String,
        principal_id: String,
    ) -> std::result::Result<(RuntimeHandle, crate::types::WorkItemRecord), PublicAgentError> {
        let runtime = self.get_public_agent(agent_id).await?;
        let record = runtime
            .create_operator_work_item(objective, principal_id)
            .await
            .map_err(PublicAgentError::Runtime)?;
        Ok((runtime, record))
    }

    pub async fn deliver_external_callback(
        &self,
        agent_id: &str,
        incarnation: u64,
        descriptor_id: &str,
        payload: crate::types::CallbackDeliveryPayload,
    ) -> Result<crate::types::CallbackDeliveryResult> {
        for _ in 0..3 {
            let identity = self
                .active_agent_identity(agent_id)
                .map_err(|error| match error {
                    PublicAgentError::Runtime(error) => error,
                    other => other.into(),
                })?;
            if identity.incarnation != incarnation {
                return Err(RuntimeError::policy(
                    "agent_incarnation_mismatch",
                    "callback target incarnation changed before activation",
                )
                .into());
            }
            let runtime = if self.is_persistent_independent_agent(&identity)? {
                self.get_active_agent_for_message_ingress(
                    agent_id,
                    RuntimeActivationReason::ExternalIngress,
                    incarnation,
                )
                .await
                .map_err(|error| match error {
                    PublicAgentError::Runtime(error) => error,
                    other => other.into(),
                })?
            } else {
                self.activate_agent_observed_for_incarnation(
                    agent_id,
                    RuntimeActivationReason::ExternalIngress,
                    None,
                    Some(incarnation),
                )
                .await?
            };
            match runtime
                .deliver_callback(descriptor_id, payload.clone())
                .await
            {
                Ok(result) => return Ok(result),
                Err(error)
                    if describe_runtime_error(&error).code == "runtime_instance_retiring" =>
                {
                    continue;
                }
                Err(error) => return Err(error),
            }
        }
        Err(crate::runtime::execution_admission::closed_error())
    }

    fn callback_discovery_request(
        &self,
    ) -> Result<crate::runtime_db::scheduling_snapshot::SchedulingDomainLoadRequest> {
        let limits = self.inner.input_evidence_budget.limits();
        Ok(
            crate::runtime_db::scheduling_snapshot::SchedulingDomainLoadRequest {
                capture: crate::runtime::resident_scheduling::SchedulingCaptureRequest::current(),
                byte_limit: usize::try_from(
                    limits
                        .history_per_agent_bytes
                        .checked_add(limits.pending_per_agent_bytes)
                        .context("callback discovery byte limit overflow")?,
                )?,
                record_limit: usize::try_from(limits.record_limit)?,
            },
        )
    }

    pub fn resolve_external_trigger_locator(
        &self,
        callback_token: &str,
    ) -> Result<
        Option<(
            crate::runtime_db::scheduling_snapshot::ExternalTriggerTokenLocator,
            u64,
        )>,
    > {
        let token_hash = hash_callback_token(callback_token);
        let request = self.callback_discovery_request()?;
        self.runtime_db().transaction(|tx| {
            let Some(locator) =
                crate::runtime_db::scheduling_snapshot::discover_external_trigger_token_tx(
                    tx,
                    &token_hash,
                    &request,
                    &self.inner.input_evidence_budget,
                )?
            else {
                return Ok(None);
            };
            // Bind capability discovery and identity to one database snapshot.
            Ok(
                holon_storage::conversation::active_agent_identity(tx, &locator.target_agent_id)?
                    .map(|identity| (locator, identity.agent_incarnation)),
            )
        })
    }

    fn read_external_trigger_token_compatibility(
        &self,
        callback_token: &str,
    ) -> Result<Option<crate::runtime_db::scheduling_snapshot::ExternalTriggerTokenRecordRead>>
    {
        let token_hash = hash_callback_token(callback_token);
        let request = self.callback_discovery_request()?;
        self.runtime_db().transaction(|tx| {
            crate::runtime_db::scheduling_snapshot::read_external_trigger_token_compatibility_tx(
                tx,
                &token_hash,
                &request,
                &self.inner.input_evidence_budget,
            )
        })
    }

    pub async fn resolve_external_trigger(
        &self,
        callback_token: &str,
    ) -> Result<Option<(RuntimeHandle, ExternalTriggerRecord)>> {
        let Some(read) = self.read_external_trigger_token_compatibility(callback_token)? else {
            return Ok(None);
        };
        // This legacy adapter retains all decoded material across activation.
        let runtime = self
            .get_or_create_agent(&read.record().target_agent_id)
            .await?;
        Ok(Some((runtime, read.into_record())))
    }

    pub async fn resolve_external_trigger_record(
        &self,
        callback_token: &str,
    ) -> Result<Option<(String, ExternalTriggerRecord)>> {
        let Some(read) = self.read_external_trigger_token_compatibility(callback_token)? else {
            return Ok(None);
        };
        let agent_id = read.record().target_agent_id.clone();
        Ok(Some((agent_id, read.into_record())))
    }
}
