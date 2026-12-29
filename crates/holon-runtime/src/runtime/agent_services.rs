use anyhow::{anyhow, Result};
use std::future::Future;
use std::pin::Pin;

use super::RuntimeHandle;
use crate::runtime_error::{
    collect_runtime_error_source_chain, describe_runtime_error, RuntimeError, RuntimeErrorDomain,
};
use crate::types::{
    AdmissionContext, AgentCreateResult, AgentInvocationReceipt, AgentMessageCallerContext,
    AgentMessageDeliveryReceipt, AgentMessagePrincipalKind, AgentMessageSendRequest,
    AgentModelResolution, AgentSupervisionState, AuthorityClass, CreateAgentRequest,
    InvokeAgentRequest, InvokeAgentTarget, MessageDeliverySurface, MessageOrigin, TaskHandle,
    TaskRecord, TaskStatus,
};

pub(crate) struct AgentCreationService<'a> {
    runtime: &'a RuntimeHandle,
}

pub struct AgentInvocationService<'a> {
    runtime: &'a RuntimeHandle,
}

pub struct AgentMessagingService<'a> {
    runtime: &'a RuntimeHandle,
}

impl RuntimeHandle {
    pub async fn template_execution_driver(
        &self,
        template: &str,
    ) -> Result<Option<crate::types::AgentExecutionDriver>> {
        crate::agent_template::execution_driver_for_template(
            self.user_home().as_deref(),
            &self.agent_home(),
            template,
        )
        .await
    }

    pub(crate) async fn list_subagents(
        &self,
        limit: Option<usize>,
        cursor: Option<&str>,
        include_cleanup: bool,
    ) -> Result<crate::types::SubagentListPage> {
        drop(
            self.observer_ready_root_bounded(&self.inner.runtime_db)
                .await?,
        );
        self.inner.runtime_db.list_subagents(
            self.inner.mutation_owner.agent_id(),
            limit.unwrap_or(crate::types::DEFAULT_SUBAGENT_LIST_LIMIT),
            cursor,
            include_cleanup,
        )
    }

    pub(crate) async fn preflight_agent_cleanup(
        &self,
        agent_id: &str,
        incarnation: u64,
    ) -> Result<crate::types::AgentCleanupPreflight> {
        let _admission = self.execution_admission_lease()?;
        let bridge = self
            .inner
            .host_bridge
            .as_ref()
            .ok_or_else(|| anyhow!("agent cleanup preflight requires a host bridge"))?;
        bridge
            .preflight_agent_cleanup(self, agent_id, incarnation)
            .await
    }

    pub(crate) async fn delete_supervised_child(
        &self,
        agent_id: &str,
        incarnation: u64,
    ) -> Result<crate::types::AgentDeletionJob> {
        let _admission = self.execution_admission_lease()?;
        let bridge = self
            .inner
            .host_bridge
            .as_ref()
            .ok_or_else(|| anyhow!("agent cleanup requires a host bridge"))?;
        bridge
            .delete_supervised_child(self, agent_id, incarnation)
            .await
    }

    pub(crate) fn agent_creation_service(&self) -> AgentCreationService<'_> {
        AgentCreationService { runtime: self }
    }

    pub fn agent_invocation_service(&self) -> AgentInvocationService<'_> {
        AgentInvocationService { runtime: self }
    }

    pub fn agent_messaging_service(&self) -> AgentMessagingService<'_> {
        AgentMessagingService { runtime: self }
    }
}

impl AgentCreationService<'_> {
    pub(crate) async fn create(&self, request: CreateAgentRequest) -> Result<AgentCreateResult> {
        let _admission = self.runtime.execution_admission_lease()?;
        let bridge = self
            .runtime
            .inner
            .host_bridge
            .clone()
            .ok_or_else(|| anyhow!("agent creation requires a host bridge"))?;
        bridge.create_agent(self.runtime.clone(), request).await
    }
}

impl AgentMessagingService<'_> {
    pub(crate) async fn reply_remote(
        &self,
        turn_id: &str,
        selector: Option<&str>,
        reply: String,
    ) -> Result<serde_json::Value> {
        let _admission = self.runtime.execution_admission_lease()?;
        let agent = self.runtime.agent_id().await?;
        self.runtime
            .inner
            .runtime_db
            .agent_message_deliveries()
            .reply_remote(&agent, turn_id, selector, reply)
    }

    pub async fn send(
        &self,
        request: AgentMessageSendRequest,
        authority_class: AuthorityClass,
    ) -> Result<AgentMessageDeliveryReceipt> {
        let _admission = self.runtime.execution_admission_lease()?;
        let bridge = self
            .runtime
            .inner
            .host_bridge
            .clone()
            .ok_or_else(|| anyhow!("agent messaging requires a host bridge"))?;
        let caller_agent_id = self.runtime.agent_id().await?;
        let state = self.runtime.agent_state().await?;
        let reply_context = self
            .runtime
            .inner
            .runtime_db
            .agent_message_deliveries()
            .resolve_reply_context(
                &caller_agent_id,
                state
                    .current_execution_binding
                    .as_ref()
                    .map(|binding| binding.turn_id.as_str())
                    .or(state.current_turn_id.as_deref()),
                request.reply_context_id.as_deref(),
                &request.target_agent_id,
                request.forward,
            )?;
        if let (Some(context), Some(binding)) = (&reply_context, &state.current_execution_binding) {
            if binding
                .activation_id
                .as_deref()
                .is_some_and(|id| id != context.activation_id)
            {
                return Err(RuntimeError::policy(
                    "agent_reply_context_invalid",
                    "current execution binding no longer matches the selected route activation",
                )
                .into());
            }
        }
        let principal_kind = bridge
            .canonical_relations_for_agent(&request.target_agent_id)
            .await?
            .and_then(|relations| relations.supervision)
            .filter(|supervision| {
                supervision.supervisor_agent_id == caller_agent_id
                    && matches!(
                        supervision.state,
                        AgentSupervisionState::Active | AgentSupervisionState::CleanupRequired
                    )
            })
            .map(|_| AgentMessagePrincipalKind::SupervisingParent)
            .unwrap_or(AgentMessagePrincipalKind::PeerAgent);
        let route = match principal_kind {
            AgentMessagePrincipalKind::SupervisingParent => "supervision_follow_up",
            AgentMessagePrincipalKind::PeerAgent => "agent_message",
            _ => unreachable!("agent messaging service only derives agent principals"),
        };
        let caller = AgentMessageCallerContext {
            caller_principal: format!("agent:{caller_agent_id}"),
            caller_agent_id: Some(caller_agent_id),
            principal_kind,
            route: route.into(),
            origin: MessageOrigin::System {
                subsystem: "agent_message".into(),
            },
            authority_class,
            delivery_surface: MessageDeliverySurface::RuntimeSystem,
            admission_context: AdmissionContext::RuntimeOwned,
            current_turn_id: reply_context
                .as_ref()
                .map(|context| context.turn_id.clone())
                .or(state.current_turn_id),
            current_task_id: None,
            current_work_item_id: state
                .current_turn_work_item_id
                .or(state.current_work_item_id),
            inherited_routing_context: reply_context
                .as_ref()
                .map(|context| context.routing_context.clone()),
            routing_activation_id: reply_context.map(|context| context.activation_id),
        };
        let prepared = crate::runtime::AgentMessageDeliveryService::prepare(request, caller)?;
        Ok(bridge.deliver_agent_message(&prepared).await?.receipt)
    }
}

impl AgentInvocationService<'_> {
    pub fn invoke<'a>(
        &'a self,
        request: InvokeAgentRequest,
    ) -> Pin<Box<dyn Future<Output = Result<AgentInvocationReceipt>> + Send + 'a>> {
        self.invoke_with_execution_driver(request, None, None)
    }

    pub fn invoke_with_execution_driver<'a>(
        &'a self,
        request: InvokeAgentRequest,
        execution_driver: Option<crate::types::AgentExecutionDriver>,
        acp_model: Option<String>,
    ) -> Pin<Box<dyn Future<Output = Result<AgentInvocationReceipt>> + Send + 'a>> {
        Box::pin(async move {
            let _admission = self.runtime.execution_admission_lease()?;
            let message = request.message;
            if message.trim().is_empty() {
                return Err(anyhow!("agent invocation requires a non-empty message"));
            }
            let bridge = self
                .runtime
                .inner
                .host_bridge
                .clone()
                .ok_or_else(|| anyhow!("agent invocation requires a host bridge"))?;
            let summary = super::tasks::spawn_agent_task_label(&message);
            match request.target {
                InvokeAgentTarget::ExistingAgent {
                    agent_id,
                    reply_timeout_ms,
                } => {
                    self.invoke_existing_agent_target(
                        bridge,
                        summary,
                        message,
                        request.authority_class,
                        agent_id,
                        reply_timeout_ms,
                    )
                    .await
                }
                InvokeAgentTarget::NewSubagent {
                    template,
                    name,
                    workspace_mode,
                    model_resolution,
                } => {
                    self.invoke_new_subagent_target(
                        bridge,
                        summary,
                        message,
                        request.authority_class,
                        template,
                        name,
                        workspace_mode,
                        model_resolution,
                        execution_driver,
                        acp_model,
                    )
                    .await
                }
            }
        })
    }

    #[inline(never)]
    fn invoke_existing_agent_target<'a>(
        &'a self,
        bridge: crate::host::RuntimeHostBridge,
        summary: String,
        message: String,
        authority_class: AuthorityClass,
        agent_id: String,
        reply_timeout_ms: Option<u64>,
    ) -> Pin<Box<dyn Future<Output = Result<AgentInvocationReceipt>> + Send + 'a>> {
        Box::pin(async move {
            let task = self
                .runtime
                .create_agent_message_wait_task(
                    summary,
                    message.clone(),
                    agent_id.clone(),
                    authority_class.clone(),
                    reply_timeout_ms,
                )
                .await?;
            let mut admitted = match bridge
                .invoke_existing_agent(&task, &agent_id, message, authority_class.clone())
                .await
            {
                Ok(admitted) => admitted,
                Err(error) => {
                    self.runtime
                        .fail_agent_invocation_task(&task, &error)
                        .await?;
                    if describe_runtime_error(&error).code == "agent_target_unavailable" {
                        return Err(error);
                    }
                    let direct_cause = collect_runtime_error_source_chain(&error)
                        .last()
                        .cloned()
                        .unwrap_or_else(|| "agent message wait admission failed".to_string());
                    return Err(error.context(
                        RuntimeError::new(
                            RuntimeErrorDomain::Task,
                            "agent_invocation_failed",
                            format!("failed to invoke agent: {direct_cause}"),
                        )
                        .with_safe_context("task_id", &task.id)
                        .with_recovery_hint("correct the target agent or message and retry"),
                    ));
                }
            };
            let delivery_id = admitted.delivery_id.clone().ok_or_else(|| {
                anyhow!("accepted agent message invocation is missing its delivery id")
            })?;
            let after_delivery_rowid = bridge.agent_message_delivery_rowid(&delivery_id)?;
            admitted.task_detail["created_new_subagent"] = serde_json::json!(false);
            admitted.task_detail["request_delivery_id"] = serde_json::json!(&delivery_id);
            if let Some(detail) = admitted.task_detail.as_object_mut() {
                detail.remove("delivery_id");
            }
            admitted.task_detail["message_wait_after_delivery_rowid"] =
                serde_json::json!(after_delivery_rowid);
            admitted.task_detail["business_completion"] = serde_json::json!(false);
            let queued_task = self
                .runtime
                .start_agent_message_wait_monitor(
                    task,
                    authority_class,
                    agent_id.clone(),
                    delivery_id,
                    after_delivery_rowid,
                    admitted.task_detail,
                    false,
                )
                .await?;
            Ok(AgentInvocationReceipt {
                agent_id,
                created: false,
                task_handle: TaskHandle::from_task_record(&queued_task, None),
            })
        })
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    fn invoke_new_subagent_target<'a>(
        &'a self,
        bridge: crate::host::RuntimeHostBridge,
        summary: String,
        message: String,
        authority_class: AuthorityClass,
        template: Option<String>,
        name: Option<String>,
        workspace_mode: crate::types::ChildAgentWorkspaceMode,
        model_resolution: Option<AgentModelResolution>,
        execution_driver: Option<crate::types::AgentExecutionDriver>,
        acp_model: Option<String>,
    ) -> Pin<Box<dyn Future<Output = Result<AgentInvocationReceipt>> + Send + 'a>> {
        // Split preparation, child spawn, and monitor activation into separate
        // boxed futures so sibling sub-futures do not bloat the poll stack
        // frame beneath worktree creation and transition commits.
        Box::pin(async move {
            let model_resolution = required_model_resolution(model_resolution)?;
            let task = self
                .prepare_new_subagent_invocation_task(
                    summary,
                    message.clone(),
                    authority_class.clone(),
                    workspace_mode,
                    template.as_deref(),
                    execution_driver,
                    acp_model,
                )
                .await?;
            let admitted = self
                .admit_new_subagent_child_task(
                    &bridge,
                    &task,
                    message,
                    authority_class.clone(),
                    workspace_mode.is_worktree(),
                    template,
                    name,
                    model_resolution,
                )
                .await?;
            self.finalize_new_subagent_invocation_monitor(
                task,
                authority_class,
                workspace_mode.is_worktree(),
                admitted,
            )
            .await
        })
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    fn prepare_new_subagent_invocation_task<'a>(
        &'a self,
        summary: String,
        message: String,
        authority_class: AuthorityClass,
        workspace_mode: crate::types::ChildAgentWorkspaceMode,
        template: Option<&'a str>,
        execution_driver: Option<crate::types::AgentExecutionDriver>,
        acp_model: Option<String>,
    ) -> Pin<Box<dyn Future<Output = Result<TaskRecord>> + Send + 'a>> {
        Box::pin(async move {
            let mut task = self
                .runtime
                .create_agent_invocation_task(
                    summary,
                    message,
                    authority_class,
                    None,
                    true,
                    workspace_mode,
                )
                .await?;
            let driver = match match execution_driver {
                Some(driver) => Ok(Some(driver)),
                None => match template {
                    Some(template) => self.runtime.template_execution_driver(template).await,
                    None => Ok(None),
                },
            } {
                Ok(driver) => driver,
                Err(error) => {
                    let (status, judgment) = self
                        .runtime
                        .fail_new_subagent_invocation_task(&task, &error, None, true)
                        .await;
                    return Err(agent_invocation_admission_error(
                        &task,
                        error,
                        Some((status, judgment)),
                    ));
                }
            };
            if let Some(driver) = driver {
                let mut detail = task.detail.clone().unwrap_or_else(|| serde_json::json!({}));
                detail["execution_driver"] = serde_json::to_value(&driver)?;
                if let Some(model) = acp_model {
                    detail["acp_model"] = serde_json::Value::String(model);
                }
                task.detail = Some(detail);
            }
            Ok(task)
        })
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    fn admit_new_subagent_child_task<'a>(
        &'a self,
        bridge: &'a crate::host::RuntimeHostBridge,
        task: &'a TaskRecord,
        message: String,
        authority_class: AuthorityClass,
        worktree: bool,
        template: Option<String>,
        name: Option<String>,
        model_resolution: AgentModelResolution,
    ) -> Pin<Box<dyn Future<Output = Result<crate::host::ChildTaskSpawn>> + Send + 'a>> {
        Box::pin(async move {
            match bridge
                .spawn_child_task(
                    self.runtime.clone(),
                    task,
                    message,
                    authority_class,
                    worktree,
                    template,
                    name,
                    model_resolution,
                )
                .await
            {
                Ok(admitted) => Ok(admitted),
                Err(error) => {
                    let known_child = error
                        .downcast_ref::<crate::host::ChildTaskSpawnFailure>()
                        .or_else(|| {
                            error.chain().find_map(|cause| {
                                cause.downcast_ref::<crate::host::ChildTaskSpawnFailure>()
                            })
                        })
                        .map(|failure| {
                            (
                                failure.child_agent_id().to_owned(),
                                failure.child_incarnation(),
                            )
                        });
                    let indeterminate =
                        crate::runtime_db::persistence::persistence_certainty(&error)
                            == Some(crate::runtime_db::PersistenceCertainty::Indeterminate);
                    let spawn_terminated_before_identity = known_child.is_none() && !indeterminate;
                    let (status, judgment) = self
                        .runtime
                        .fail_new_subagent_invocation_task(
                            task,
                            &error,
                            known_child,
                            spawn_terminated_before_identity,
                        )
                        .await;
                    Err(agent_invocation_admission_error(
                        task,
                        error,
                        Some((status, judgment)),
                    ))
                }
            }
        })
    }

    #[inline(never)]
    fn finalize_new_subagent_invocation_monitor<'a>(
        &'a self,
        task: TaskRecord,
        authority_class: AuthorityClass,
        worktree: bool,
        mut admitted: crate::host::ChildTaskSpawn,
    ) -> Pin<Box<dyn Future<Output = Result<AgentInvocationReceipt>> + Send + 'a>> {
        Box::pin(async move {
            admitted.task_detail["created_new_subagent"] = serde_json::json!(true);
            let admitted_child_id = admitted.child_agent_id.clone();
            let admitted_incarnation = admitted
                .task_detail
                .get("target_identity_incarnation")
                .and_then(serde_json::Value::as_u64)
                .or_else(|| {
                    admitted
                        .task_detail
                        .get("target")
                        .and_then(|target| target.get("incarnation"))
                        .and_then(serde_json::Value::as_u64)
                })
                .unwrap_or(1);
            let admitted_detail_backup = admitted.task_detail.clone();
            let queued_task = match self
                .runtime
                .start_agent_invocation_monitor(
                    task.clone(),
                    authority_class,
                    worktree,
                    admitted.child_agent_id.clone(),
                    admitted.child_turn_baseline,
                    admitted.delivery_id,
                    admitted.task_detail,
                    false,
                )
                .await
            {
                Ok(queued_task) => queued_task,
                Err(error) => {
                    let mut failed_base = task.clone();
                    failed_base.detail = Some(
                        self.runtime
                            .task_detail_preserving_rejoin_contract(&task, admitted_detail_backup),
                    );
                    let (status, judgment) = self
                        .runtime
                        .fail_new_subagent_invocation_task(
                            &failed_base,
                            &error,
                            Some((admitted_child_id, admitted_incarnation)),
                            false,
                        )
                        .await;
                    return Err(agent_invocation_admission_error(
                        &task,
                        error,
                        Some((status, judgment)),
                    ));
                }
            };
            Ok(AgentInvocationReceipt {
                agent_id: admitted.child_agent_id,
                created: true,
                task_handle: TaskHandle::from_task_record(&queued_task, None),
            })
        })
    }
}

pub(super) fn required_model_resolution(
    resolution: Option<AgentModelResolution>,
) -> Result<AgentModelResolution> {
    resolution.ok_or_else(|| anyhow!("new subagent invocation requires model resolution"))
}

fn agent_invocation_admission_error(
    task: &TaskRecord,
    error: anyhow::Error,
    initial_input_delivery: Option<(TaskStatus, crate::types::InitialInputDeliveryJudgment)>,
) -> anyhow::Error {
    let (message, retryable, default_hint) = if error
        .downcast_ref::<crate::skills::RemoteSkillArchiveFetchFailed>()
        .is_some()
    {
        let descriptor = describe_runtime_error(&error);
        (
            format!("failed to invoke agent: {}", descriptor.operator_message),
            descriptor.retryable,
            descriptor.recovery_hint,
        )
    } else {
        let direct_cause = collect_runtime_error_source_chain(&error)
            .last()
            .cloned()
            .unwrap_or_else(|| "agent invocation admission failed".to_string());
        (
            format!("failed to invoke agent: {direct_cause}"),
            false,
            initial_input_delivery.is_none().then(|| {
                "correct the template, model, or workspace configuration and retry".to_string()
            }),
        )
    };
    if let Some((task_status, judgment)) = initial_input_delivery {
        let mut tool_error = crate::tool::ToolError::new("agent_invocation_failed", message)
            .with_domain(RuntimeErrorDomain::Task)
            .with_retryable(retryable)
            .with_details(serde_json::json!({
                "task_id": task.id,
                "task_status": task_status,
                "initial_input_delivery": judgment,
            }));
        tool_error = tool_error.with_recovery_hint(default_hint.unwrap_or(judgment.next_step));
        return error.context(tool_error);
    }
    let mut invocation_error =
        RuntimeError::new(RuntimeErrorDomain::Task, "agent_invocation_failed", message)
            .with_retryable(retryable);
    if let Some(hint) = default_hint {
        invocation_error = invocation_error.with_recovery_hint(hint);
    }
    error.context(invocation_error.with_safe_context("task_id", &task.id))
}

pub(super) fn failed_invocation_task(task: &TaskRecord, error: &anyhow::Error) -> TaskRecord {
    let mut detail = task.detail.clone().unwrap_or_else(|| serde_json::json!({}));
    let message = if error
        .downcast_ref::<crate::skills::RemoteSkillArchiveFetchFailed>()
        .is_some()
    {
        describe_runtime_error(error).operator_message
    } else {
        error.to_string()
    };
    detail["error"] = serde_json::json!(message);
    TaskRecord {
        status: TaskStatus::Failed,
        updated_at: chrono::Utc::now(),
        detail: Some(detail),
        ..task.clone()
    }
}
