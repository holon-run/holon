use super::*;

impl RuntimeHost {
    pub async fn remote_message(
        &self,
        principal: String,
        target: String,
        text: String,
        declared: Option<String>,
        invoke: bool,
    ) -> Result<crate::types::AgentMessageDeliveryReceipt> {
        let runtime = self.get_operator_agent(&target).await?;
        let prepared = Self::prepare_remote_message(
            principal,
            target,
            runtime.instance_incarnation(),
            text,
            declared,
            invoke,
        )?;
        Ok(self.deliver_agent_message(&prepared, None).await?.receipt)
    }

    pub(crate) fn prepare_remote_message(
        principal: String,
        target: String,
        incarnation: u64,
        text: String,
        declared: Option<String>,
        invoke: bool,
    ) -> Result<crate::runtime::PreparedAgentMessageDelivery> {
        use holon_domain::{AgentMessageCallerContext, AgentMessagePrincipalKind, RemoteMessage};
        let remote = RemoteMessage {
            declared_caller_agent_id: declared,
            invoke,
            reply: None,
        };
        let caller = AgentMessageCallerContext {
            caller_principal: principal,
            caller_agent_id: None,
            principal_kind: AgentMessagePrincipalKind::Operator,
            route: "operator_control".into(),
            origin: MessageOrigin::System {
                subsystem: remote.source().into(),
            },
            authority_class: AuthorityClass::RuntimeInstruction,
            delivery_surface: MessageDeliverySurface::RuntimeSystem,
            admission_context: AdmissionContext::RuntimeOwned,
            current_turn_id: None,
            current_task_id: None,
            current_work_item_id: None,
            inherited_routing_context: None,
            routing_activation_id: None,
        };
        let mut prepared = crate::runtime::AgentMessageDeliveryService::prepare(
            AgentMessageSendRequest {
                target_agent_id: target,
                content: MessageBody::Text { text },
                client_idempotency_key: crate::ids::message_id(),
                correlation_id: None,
                causation_id: None,
                requested_priority: Some(Priority::Normal),
                forward: false,
                reply_context_id: None,
            },
            caller,
        )?;
        prepared.record.expected_incarnation = Some(incarnation);
        prepared.record.routing_context = None;
        prepared.message.routing_context = None;
        prepared
            .message
            .source_refs
            .insert("remote_source".into(), remote.source().into());
        if let Some(id) = &remote.declared_caller_agent_id {
            prepared
                .message
                .source_refs
                .insert("declared_caller_agent_id".into(), id.clone());
        }
        if invoke {
            prepared.message.source_refs.insert(
                "remote_reply".into(),
                "SendAgentMessage(remote_reply=true)".into(),
            );
        }
        prepared.record.remote = Some(remote);
        Ok(prepared)
    }

    pub fn remote_invocation(&self, principal: &str, id: &str) -> Result<Option<Value>> {
        self.runtime_db()
            .agent_message_deliveries()
            .remote_invocation(principal, id)
    }

    async fn deliver_to_current_runtime(
        &self,
        prepared: &crate::runtime::PreparedAgentMessageDelivery,
    ) -> Result<(
        RuntimeHandle,
        u64,
        crate::types::AgentMessageDeliveryReceipt,
    )> {
        for _ in 0..3 {
            let runtime = self
                .get_or_create_agent(&prepared.record.target_agent_id)
                .await?;
            let baseline = runtime.agent_state().await?.turn_index;
            match runtime
                .agent_message_delivery_service()
                .deliver(prepared)
                .await
            {
                Ok(receipt) => return Ok((runtime, baseline, receipt)),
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

    pub(super) async fn deliver_agent_message(
        &self,
        prepared: &crate::runtime::PreparedAgentMessageDelivery,
        task_id: Option<&str>,
    ) -> Result<AgentMessageAdmission> {
        let target_agent_id = &prepared.record.target_agent_id;
        let identity = self.agent_identity_record(target_agent_id)?;
        let (identity, runtime, target_turn_baseline, receipt) = match identity {
            Some(identity) if identity.status == AgentRegistryStatus::Active => {
                match self.deliver_to_current_runtime(prepared).await {
                    Ok((runtime, target_turn_baseline, receipt)) => (
                        Some(identity),
                        Some(runtime),
                        Some(target_turn_baseline),
                        receipt,
                    ),
                    Err(activation_error) => {
                        let latest_identity = self.agent_identity_record(target_agent_id)?;
                        if latest_identity
                            .as_ref()
                            .is_none_or(|latest| latest.status != AgentRegistryStatus::Active)
                        {
                            let receipt = self
                                .runtime_db()
                                .agent_message_deliveries()
                                .admit_without_queue(&prepared.record)?;
                            (
                                Some(latest_identity.unwrap_or(identity)),
                                None,
                                None,
                                receipt,
                            )
                        } else {
                            return Err(activation_error);
                        }
                    }
                }
            }
            _ => {
                let receipt = self
                    .runtime_db()
                    .agent_message_deliveries()
                    .admit_without_queue(&prepared.record)?;
                (identity, None, None, receipt)
            }
        };
        if receipt.outcome != AgentMessageDeliveryOutcome::Accepted {
            if matches!(
                receipt.rejection_code,
                Some(
                    AgentMessageDeliveryRejectionCode::TargetNotFound
                        | AgentMessageDeliveryRejectionCode::MessageNotAuthorized
                )
            ) {
                let mut error = RuntimeError::not_found(
                    "agent_target_unavailable",
                    "agent target was not found or is not available to this caller",
                )
                .with_recovery_hint(
                    "use an agent id already available through the caller's authorized agent context",
                );
                if let Some(task_id) = task_id {
                    error = error.with_safe_context("task_id", task_id);
                }
                return Err(anyhow!(error));
            }
            if matches!(
                receipt.rejection_code,
                Some(AgentMessageDeliveryRejectionCode::MessageChainBudgetExhausted)
            ) {
                let mut error = RuntimeError::policy(
                    "message_chain_budget_exhausted",
                    "this agent message chain has exhausted its shared delivery allowance",
                )
                .with_recovery_hint(
                    "stop sending from this activation; any further delivery requires an independent input",
                );
                if let Some(task_id) = task_id {
                    error = error.with_safe_context("task_id", task_id);
                }
                return Err(anyhow!(error));
            }
            return Err(anyhow!(
                "agent message delivery {} was rejected: {:?}",
                receipt.delivery_id,
                receipt.rejection_code
            ));
        }
        let identity = identity.ok_or_else(|| {
            anyhow!(RuntimeError::not_found(
                "agent_target_unavailable",
                "agent target was not found or is not available to this caller",
            )
            .with_recovery_hint(
                "use an agent id already available through the caller's authorized agent context",
            ))
        })?;
        let runtime = runtime.ok_or_else(|| {
            anyhow!(
                "accepted delivery {} targets an inactive agent",
                receipt.delivery_id
            )
        })?;
        let target_turn_baseline = target_turn_baseline.ok_or_else(|| {
            anyhow!(
                "accepted delivery {} is missing its pre-delivery turn baseline",
                receipt.delivery_id
            )
        })?;

        Ok(AgentMessageAdmission {
            identity,
            receipt,
            target_turn_baseline,
            target_incarnation: runtime.instance_incarnation(),
        })
    }
}
