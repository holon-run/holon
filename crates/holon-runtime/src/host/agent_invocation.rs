use super::*;

impl RuntimeHost {
    #[inline(never)]
    pub(super) fn spawn_child_task<'a>(
        &'a self,
        parent_runtime: RuntimeHandle,
        task: &'a TaskRecord,
        prompt: String,
        authority_class: AuthorityClass,
        worktree: bool,
        template: Option<String>,
        name: Option<String>,
        model_resolution: AgentModelResolution,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<ChildTaskSpawn>> + Send + 'a>>
    {
        // Finish construction before polling beneath nested tool dispatch;
        // retain the original task and cancellation ownership.
        Box::pin(self.spawn_child_task_inner(
            parent_runtime,
            task,
            prompt,
            authority_class,
            worktree,
            template,
            name,
            model_resolution,
            None,
        ))
    }

    pub(super) async fn spawn_child_task_inner(
        &self,
        parent_runtime: RuntimeHandle,
        task: &TaskRecord,
        prompt: String,
        authority_class: AuthorityClass,
        worktree: bool,
        template: Option<String>,
        name: Option<String>,
        model_resolution: AgentModelResolution,
        original_source: Option<&crate::runtime::OriginalChildTaskProducer>,
    ) -> Result<ChildTaskSpawn> {
        let parent_state = parent_runtime.agent_state().await?;
        let parent_agent_home = self.agent_data_dir(&parent_state.id);
        let child_identity = self
            .create_child_identity(
                &parent_state.id,
                task,
                template.as_deref(),
                name.as_deref(),
                &parent_agent_home,
            )
            .await?;
        let child_agent_id = child_identity.agent_id.clone();
        let child_incarnation = child_identity.incarnation;
        self.finish_child_task_spawn(
            parent_runtime,
            task,
            prompt,
            authority_class,
            worktree,
            model_resolution,
            original_source,
            parent_state,
            child_identity,
        )
        .await
        .context(ChildTaskSpawnFailure {
            child_agent_id,
            child_incarnation,
        })
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    fn finish_child_task_spawn<'a>(
        &'a self,
        parent_runtime: RuntimeHandle,
        task: &'a TaskRecord,
        prompt: String,
        authority_class: AuthorityClass,
        worktree: bool,
        model_resolution: AgentModelResolution,
        original_source: Option<&'a crate::runtime::OriginalChildTaskProducer>,
        parent_state: AgentState,
        child_identity: AgentIdentityRecord,
    ) -> Pin<Box<impl Future<Output = Result<ChildTaskSpawn>> + Send + 'a>> {
        // Construct each sequential phase in its own boxed future so dead
        // temporaries from child bootstrap and input enqueue do not occupy
        // stack space beneath deep worktree/transition commits.
        Box::pin(async move {
            let child_incarnation = child_identity.incarnation;
            if let Some(source) = original_source {
                source.original_spawn_identity_created(&child_identity)?;
                #[cfg(test)]
                source.wait_original_spawn_identity_gate_for_test().await?;
            }
            #[cfg(test)]
            {
                let after_identity = {
                    let mut slot = self.inner.spawn_child_fault.lock().unwrap();
                    if matches!(
                        slot.as_ref(),
                        Some(SpawnChildFaultForTest::AfterIdentityCreated(_))
                    ) {
                        slot.take()
                    } else {
                        None
                    }
                };
                if let Some(SpawnChildFaultForTest::AfterIdentityCreated(error)) = after_identity {
                    return Err(error);
                }
            }
            let (child_runtime, child_turn_baseline) = self
                .bootstrap_spawned_child_runtime(
                    task,
                    &model_resolution,
                    &parent_state,
                    &child_identity,
                )
                .await?;

            let mut task_detail = json!({
                "child_agent_id": child_identity.agent_id,
                "target": {
                    "kind": "child_agent",
                    "agent_id": child_identity.agent_id,
                    "incarnation": child_identity.incarnation,
                },
                "child_turn_baseline": child_turn_baseline,
                "child_kind": AgentKind::Child,
                "child_visibility": AgentVisibility::Private,
                "child_ownership": AgentOwnership::ParentSupervised,
                "child_profile_preset": AgentProfilePreset::PrivateChild,
                "wait_policy": task.wait_policy(),
                "workspace_mode": if worktree { "worktree" } else { "inherit" },
                "model_resolution": model_resolution,
            });

            if worktree {
                task_detail["worktree"] = self
                    .attach_spawned_child_worktree(
                        &parent_runtime,
                        &child_runtime,
                        task,
                        &prompt,
                        &authority_class,
                        &parent_state.id,
                        original_source,
                    )
                    .await?;
            }

            let message = self
                .admit_spawned_child_initial_input(
                    &parent_runtime,
                    &child_runtime,
                    task,
                    prompt,
                    authority_class,
                    &parent_state.id,
                    &child_identity.agent_id,
                    child_incarnation,
                    original_source,
                )
                .await?;
            task_detail["source_message_id"] = json!(message.id);
            task_detail["source_turn_id"] = json!(message.turn_id);

            task_detail["target_identity_incarnation"] = json!(child_identity.incarnation);
            Ok::<ChildTaskSpawn, anyhow::Error>(ChildTaskSpawn {
                child_agent_id: child_identity.agent_id,
                child_turn_baseline,
                delivery_id: None,
                task_detail,
            })
        })
    }

    #[inline(never)]
    fn bootstrap_spawned_child_runtime<'a>(
        &'a self,
        task: &'a TaskRecord,
        model_resolution: &'a AgentModelResolution,
        parent_state: &'a AgentState,
        child_identity: &'a AgentIdentityRecord,
    ) -> Pin<Box<impl Future<Output = Result<(RuntimeHandle, u64)>> + Send + 'a>> {
        Box::pin(async move {
            let child_runtime = self.get_or_create_agent(&child_identity.agent_id).await?;
            child_runtime
                .inherit_from_parent_state(parent_state)
                .await?;
            if let Some(driver) = execution_driver_from_task_detail(task) {
                let acp = !driver.is_native();
                child_runtime.apply_execution_driver(driver).await?;
                if let Some(model) = task
                    .detail
                    .as_ref()
                    .filter(|_| acp)
                    .and_then(|d| d["acp_model"].as_str())
                {
                    self.runtime_db()
                        .set_acp_model_request(child_identity.clone(), Some(model.to_owned()))
                        .await?;
                }
            }
            apply_spawn_model_resolution(&child_runtime, model_resolution).await?;
            let child_turn_baseline = child_runtime.agent_state().await?.turn_index;
            Ok((child_runtime, child_turn_baseline))
        })
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    fn attach_spawned_child_worktree<'a>(
        &'a self,
        parent_runtime: &'a RuntimeHandle,
        child_runtime: &'a RuntimeHandle,
        task: &'a TaskRecord,
        prompt: &'a str,
        authority_class: &'a AuthorityClass,
        parent_agent_id: &'a str,
        original_source: Option<&'a crate::runtime::OriginalChildTaskProducer>,
    ) -> Pin<Box<impl Future<Output = Result<serde_json::Value>> + Send + 'a>> {
        Box::pin(async move {
            let seed = if let Some(source) = original_source {
                parent_runtime
                    .prepare_managed_worktree_for_original_child_spawn(&task.id, source)
                    .await?
            } else {
                parent_runtime
                    .prepare_managed_worktree_for_task(&task.id)
                    .await?
            };
            parent_runtime
                .persist_transcript_evidence(&TranscriptEntry::new(
                    parent_agent_id.to_owned(),
                    TranscriptEntryKind::SubagentPrompt,
                    None,
                    None,
                    json!({
                        "prompt": prompt,
                        "authority_class": authority_class,
                        "task_id": task.id,
                        "workspace_root": seed.worktree_path,
                    }),
                ))
                .await?;
            child_runtime.enter_managed_worktree(seed.clone()).await?;
            let mut worktree_detail = seed.task_worktree_detail();
            if matches!(
                task.recovery.as_ref(),
                Some(
                    crate::types::TaskRecoverySpec::ChildAgentTask {
                        lifecycle_disposition:
                            crate::types::AgentLifecycleDisposition::DeleteOnTerminal,
                        ..
                    } | crate::types::TaskRecoverySpec::AgentInvocation {
                        lifecycle_disposition:
                            crate::types::AgentLifecycleDisposition::DeleteOnTerminal,
                        ..
                    }
                )
            ) {
                worktree_detail["generation"] = child_runtime
                    .bind_new_task_worktree_generation(parent_runtime, &task.id, &seed)
                    .await?;
            }
            Ok(worktree_detail)
        })
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    fn admit_spawned_child_initial_input<'a>(
        &'a self,
        parent_runtime: &'a RuntimeHandle,
        child_runtime: &'a RuntimeHandle,
        task: &'a TaskRecord,
        prompt: String,
        authority_class: AuthorityClass,
        parent_agent_id: &'a str,
        child_agent_id: &'a str,
        child_incarnation: u64,
        #[cfg_attr(not(test), allow(unused_variables))] original_source: Option<
            &'a crate::runtime::OriginalChildTaskProducer,
        >,
    ) -> Pin<Box<impl Future<Output = Result<crate::types::MessageEnvelope>> + Send + 'a>> {
        Box::pin(async move {
            let mut message = crate::types::MessageEnvelope::new(
                child_agent_id.to_owned(),
                crate::types::MessageKind::InternalFollowup,
                crate::types::MessageOrigin::Task {
                    task_id: task.id.clone(),
                },
                authority_class.clone(),
                crate::types::Priority::Normal,
                crate::types::MessageBody::Text { text: prompt },
            )
            .with_admission(
                crate::types::MessageDeliverySurface::RuntimeSystem,
                crate::types::AdmissionContext::RuntimeOwned,
            );
            message.metadata = Some(json!({
                "spawn_preset": AgentProfilePreset::PrivateChild,
                "delegated_task_id": task.id,
                "supervision_task_id": task.id,
                "parent_agent_id": parent_agent_id,
                "child_agent_id": child_agent_id,
                "parent_supervised": true,
                "delegated_authority_class": authority_class,
                "child_incarnation": child_incarnation,
            }));
            // Worktree preparation persists task metadata before source admission.
            let admission_task = parent_runtime
                .storage()
                .latest_task_record(&task.id)?
                .context("supervised invocation parent task missing before admission")?;
            #[cfg(test)]
            {
                let before_enqueue = {
                    let mut slot = self.inner.spawn_child_fault.lock().unwrap();
                    if matches!(
                        slot.as_ref(),
                        Some(SpawnChildFaultForTest::BeforeInitialInputCommit(_))
                    ) {
                        slot.take()
                    } else {
                        None
                    }
                };
                if let Some(SpawnChildFaultForTest::BeforeInitialInputCommit(error)) =
                    before_enqueue
                {
                    return Err(error);
                }
            }
            #[cfg(test)]
            let fault = original_source
                .and_then(|source| source.take_original_spawn_enqueue_fault_for_test())
                .or_else(|| {
                    let mut slot = self.inner.spawn_child_fault.lock().unwrap();
                    if matches!(
                        slot.as_ref(),
                        Some(SpawnChildFaultForTest::AfterInitialInputCommitBeforeReceipt)
                    ) {
                        let _ = slot.take();
                        Some(
                            crate::runtime_db::transitions::TransitionFaultPoint::BeforeCacheUpdate,
                        )
                    } else {
                        None
                    }
                });
            #[cfg(test)]
            let message = match fault {
                Some(fault) => {
                    child_runtime
                        .enqueue_supervised_invocation_with_fault_for_test(
                            message,
                            &admission_task,
                            child_incarnation,
                            fault,
                        )
                        .await?
                }
                None => {
                    child_runtime
                        .enqueue_supervised_invocation(message, &admission_task, child_incarnation)
                        .await?
                }
            };
            #[cfg(not(test))]
            let message = child_runtime
                .enqueue_supervised_invocation(message, &admission_task, child_incarnation)
                .await?;
            Ok(message)
        })
    }

    pub(super) async fn invoke_existing_agent(
        &self,
        task: &TaskRecord,
        target_agent_id: &str,
        message_text: String,
        authority_class: AuthorityClass,
    ) -> Result<ChildTaskSpawn> {
        let canonical_relations = self
            .runtime_db()
            .agent_canonical_relations()
            .latest(target_agent_id)?;
        let active_supervision = canonical_relations
            .as_ref()
            .and_then(|relations| relations.supervision.as_ref())
            .filter(|supervision| {
                supervision.supervisor_agent_id == task.agent_id
                    && matches!(
                        supervision.state,
                        AgentSupervisionState::Active | AgentSupervisionState::CleanupRequired
                    )
            });
        let (principal_kind, route) = if active_supervision.is_some() {
            (
                AgentMessagePrincipalKind::SupervisingParent,
                "supervision_follow_up",
            )
        } else {
            (AgentMessagePrincipalKind::PeerAgent, "agent_invocation")
        };
        let caller = AgentMessageCallerContext {
            caller_principal: format!("agent:{}", task.agent_id),
            caller_agent_id: Some(task.agent_id.clone()),
            principal_kind,
            route: route.into(),
            origin: MessageOrigin::Task {
                task_id: task.id.clone(),
            },
            authority_class,
            delivery_surface: MessageDeliverySurface::RuntimeSystem,
            admission_context: AdmissionContext::RuntimeOwned,
            current_turn_id: task
                .detail
                .as_ref()
                .and_then(|detail| detail.get("parent_turn_id"))
                .and_then(Value::as_str)
                .map(str::to_string),
            current_task_id: Some(task.id.clone()),
            current_work_item_id: task.work_item_id.clone(),
            inherited_routing_context: None,
            routing_activation_id: None,
        };
        let mut prepared = crate::runtime::AgentMessageDeliveryService::prepare(
            AgentMessageSendRequest {
                target_agent_id: target_agent_id.to_string(),
                content: MessageBody::Text { text: message_text },
                client_idempotency_key: task.id.clone(),
                correlation_id: Some(task.id.clone()),
                causation_id: task.parent_message_id.clone(),
                requested_priority: Some(Priority::Normal),
                forward: false,
                reply_context_id: None,
            },
            caller,
        )?;
        prepared
            .message
            .metadata
            .as_mut()
            .and_then(Value::as_object_mut)
            .expect("agent message delivery metadata is an object")
            .insert(
                "agent_message_reply_expectation".into(),
                json!({
                    "mode": "required",
                    "sender_agent_id": task.agent_id,
                    "waiting_task_id": task.id,
                    "request_message_id": prepared.message.id,
                    "request_delivery_id": prepared.record.delivery_id,
                    "completion_policy": "first_followup_durable_message",
                }),
            );
        let admission = self
            .deliver_agent_message(&prepared, Some(&task.id))
            .await?;
        let identity = admission.identity;
        let receipt = admission.receipt;
        let child_turn_baseline = admission.target_turn_baseline;

        let mut task_detail = json!({
            "target_agent_id": target_agent_id,
            "target": {
                "kind": "agent_message_wait",
                "agent_id": target_agent_id,
                "incarnation": admission.target_incarnation,
            },
            "target_identity_incarnation": identity.incarnation,
            "target_agent_kind": identity.kind,
            "target_agent_visibility": identity.visibility,
            "target_agent_ownership": identity.ownership(),
            "target_agent_profile_preset": identity.profile_preset(),
            "child_turn_baseline": child_turn_baseline,
            "created_new_subagent": false,
            "delivery_id": receipt.delivery_id,
            "delivery_state": receipt.state,
        });
        if identity.kind == AgentKind::Child {
            task_detail["child_agent_id"] = json!(target_agent_id);
        }
        Ok(ChildTaskSpawn {
            child_agent_id: target_agent_id.to_string(),
            child_turn_baseline,
            delivery_id: Some(receipt.delivery_id),
            task_detail,
        })
    }

    #[cfg(test)]
    pub(super) async fn spawn_public_named_agent(
        &self,
        parent_runtime: RuntimeHandle,
        agent_id: &str,
        initial_message: Option<String>,
        authority_class: AuthorityClass,
        template: Option<String>,
        model_resolution: AgentModelResolution,
    ) -> Result<AgentCreateResult> {
        let parent_state = parent_runtime.agent_state().await?;
        let parent_agent_home = self.agent_data_dir(&parent_state.id);
        let lineage_parent_agent_id = parent_state.id.clone();
        let default_initial_message = initial_message.is_none();
        let desired = AgentBootstrapDesiredState {
            execution_driver: None,
            acp_model: None,
            template,
            catalog_agent_home: Some(parent_agent_home),
            workspace: Some(AgentBootstrapWorkspaceState {
                attached_workspaces:
                    crate::runtime::workspace::inherited_attached_workspaces_for_agent(
                        &parent_state,
                        agent_id,
                    ),
                execution_profile: parent_state.execution_profile.clone(),
                inherited_model_override: parent_state.model_override.clone(),
                inherited_model_override_service_tier: parent_state.model_override_service_tier,
                inherited_model_override_reasoning_effort: parent_state
                    .model_override_reasoning_effort
                    .clone(),
            }),
            model_resolution: Some(model_resolution),
            initial_message: initial_message.map(|text| AgentBootstrapInitialMessage {
                message_id: format!("agent_bootstrap_message:{agent_id}"),
                text,
                authority_class,
                creator_agent_id: parent_state.id,
            }),
            default_initial_message,
            initial_response_language: None,
        };
        self.create_public_named_agent_with_bootstrap(
            agent_id,
            Some(&lineage_parent_agent_id),
            None,
            desired,
            AgentBootstrapExecution::Inline,
        )
        .await
    }

    fn supervised_invocation_source(
        &self,
        task: &TaskRecord,
        child_agent_id: &str,
    ) -> Result<(AgentIdentityRecord, crate::types::MessageEnvelope)> {
        let blocked = ChildInvocationReason::IdentityMismatch;
        let identity = self.agent_identity_record(child_agent_id)?.ok_or(blocked)?;
        let target = task.target().ok_or(blocked)?;
        anyhow::ensure!(
            identity.status == AgentRegistryStatus::Active
                && identity.kind == AgentKind::Child
                && identity.ownership() == AgentOwnership::ParentSupervised
                && identity.parent_agent_id.as_deref() == Some(task.agent_id.as_str())
                && identity.delegated_from_task_id.as_deref() == Some(task.id.as_str())
                && target.agent_id == child_agent_id
                && target.kind == crate::types::TaskTargetKind::ChildAgent
                && target
                    .incarnation
                    .map_or(identity.incarnation == 1, |incarnation| incarnation
                        == identity.incarnation),
            blocked
        );
        let relations = self
            .runtime_db()
            .agent_canonical_relations()
            .latest(child_agent_id)?
            .ok_or(blocked)?;
        anyhow::ensure!(
            relations.supervision.as_ref().is_some_and(|supervision| {
                supervision.supervisor_agent_id == task.agent_id
                    && supervision.child_agent_id == child_agent_id
                    && supervision.delegated_from_task_id.as_deref() == Some(task.id.as_str())
                    && supervision.state == AgentSupervisionState::Active
            }) && relations
                .lifecycle_attachment
                .as_ref()
                .is_some_and(|attachment| {
                    attachment.attachment
                        == crate::domain::agent::AgentLifecycleAttachment::SupervisionAttached
                }),
            blocked
        );
        let is_source = |message: &crate::types::MessageEnvelope| {
            matches!(&message.origin, crate::types::MessageOrigin::Task { task_id } if task_id == &task.id)
                && message.agent_id == child_agent_id
                && message.kind == crate::types::MessageKind::InternalFollowup
                && message.metadata.as_ref().is_some_and(|metadata| {
                    metadata["parent_agent_id"].as_str() == Some(task.agent_id.as_str())
                        && metadata["supervision_task_id"].as_str() == Some(task.id.as_str())
                        && metadata["child_agent_id"].as_str() == Some(child_agent_id)
                        && metadata["parent_supervised"].as_bool() == Some(true)
                        && metadata
                            .get("child_incarnation")
                            .map_or(identity.incarnation == 1, |incarnation| {
                                incarnation.as_u64() == Some(identity.incarnation)
                            })
                })
        };
        let source_id = task
            .detail
            .as_ref()
            .and_then(|detail| detail["source_message_id"].as_str());
        let message = if let Some(source_id) = source_id {
            let message = self
                .runtime_db()
                .messages()
                .by_id(Some(child_agent_id), source_id)?
                .ok_or(ChildInvocationReason::MissingInvocationBinding)?;
            anyhow::ensure!(is_source(&message), ChildInvocationReason::SourceMismatch);
            message
        } else {
            // Legacy linkage may be recovered only from a unique task-origin input.
            let mut sources = self
                .runtime_db()
                .messages()
                .supervised_invocation_sources(child_agent_id, &task.id)?
                .into_iter();
            let source = sources
                .next()
                .ok_or(ChildInvocationReason::MissingInvocationBinding)?;
            anyhow::ensure!(
                sources.next().is_none(),
                ChildInvocationReason::AmbiguousInvocationBinding
            );
            anyhow::ensure!(is_source(&source), ChildInvocationReason::SourceMismatch);
            source
        };
        if let Some(turn_id) = task
            .detail
            .as_ref()
            .and_then(|detail| detail["source_turn_id"].as_str())
        {
            anyhow::ensure!(
                message.turn_id.as_deref() == Some(turn_id),
                ChildInvocationReason::SourceMismatch
            );
        }
        Ok((identity, message))
    }

    /// The identity fence is durable cancellation evidence, even after private
    /// rows disappear. A replacement never inherits the old invocation.
    pub(super) fn deleted_target_result(
        &self,
        agent_id: &str,
        expected_incarnation: Option<u64>,
    ) -> Result<Option<ChildTaskTerminalResult>> {
        let target = crate::types::TaskTargetRef {
            kind: crate::types::TaskTargetKind::ChildAgent,
            agent_id: agent_id.to_string(),
            incarnation: expected_incarnation,
        };
        if !self.runtime_db().with_read(|connection| {
            crate::runtime_db::repositories::task_target_is_deleted(connection, &target)
        })? {
            return Ok(None);
        }
        let expected = expected_incarnation.unwrap_or(1);
        Ok(Some(ChildTaskTerminalResult {
            status: TaskStatus::Cancelled,
            text: format!(
                "Agent {agent_id} incarnation {expected}: target agent was deleted; invocation cancelled."
            ),
            task_detail: Some(json!({
                "target_deleted": true,
                "target_incarnation": expected,
                "cancellation_reason": "agent_deleted",
            })),
        }))
    }

    pub(super) async fn deleted_task_target_result(
        &self,
        agent_id: &str,
        expected_incarnation: Option<u64>,
    ) -> Result<Option<ChildTaskTerminalResult>> {
        let host = self.clone();
        let agent_id = agent_id.to_string();
        spawn_blocking(move || host.deleted_target_result(&agent_id, expected_incarnation)).await?
    }

    #[cfg(test)]
    pub(super) async fn resolve_supervised_invocation(
        &self,
        task: &TaskRecord,
        child_agent_id: &str,
        worktree: bool,
    ) -> Result<ChildInvocationResolution> {
        self.resolve_supervised_invocation_with_roles(
            task,
            child_agent_id,
            worktree,
            &mut Vec::new(),
        )
        .await
    }

    pub(super) async fn resolve_supervised_invocation_with_roles(
        &self,
        task: &TaskRecord,
        child_agent_id: &str,
        worktree: bool,
        task_roles: &mut Vec<crate::runtime::TaskParentTurnSession>,
    ) -> Result<ChildInvocationResolution> {
        let incarnation = task.target().and_then(|target| target.incarnation);
        if let Some(result) = self
            .deleted_task_target_result(child_agent_id, incarnation)
            .await?
        {
            return Ok(ChildInvocationResolution::Ready(result));
        }
        let evidence = async {
            let host = self.clone();
            let task = task.clone();
            let binding_child_agent_id = child_agent_id.to_string();
            let binding = spawn_blocking(move || {
                use crate::domain::execution_protocol::ExecutionSourceIdentity;
                let child_agent_id = binding_child_agent_id;
                let (identity, source) =
                    host.supervised_invocation_source(&task, &child_agent_id)?;
                let execution = host
                    .runtime_db()
                    .transitions()
                    .load_execution_protocol_state_if_initialized(&child_agent_id)?
                    .ok_or(ChildInvocationReason::AwaitingAdmission)?;
                let mut roots = execution.attempts.values().filter(|attempt| {
                    attempt.recovery_of_attempt_id.is_none()
                        && attempt.source_message_id.as_deref() == Some(source.id.as_str())
                        && matches!(&attempt.source.identity,
                        ExecutionSourceIdentity::QueueMessage { message_id }
                        | ExecutionSourceIdentity::InternalFollowup { message_id }
                        if message_id == &source.id)
                });
                let root = roots
                    .next()
                    .ok_or(ChildInvocationReason::AwaitingAdmission)?;
                anyhow::ensure!(
                    roots.next().is_none(),
                    ChildInvocationReason::AmbiguousInvocationBinding
                );
                anyhow::ensure!(
                    root.agent_id == child_agent_id && root.turn_id == source.turn_id,
                    ChildInvocationReason::SourceMismatch
                );
                let storage = host.agent_storage(&child_agent_id)?;
                if let Some(baseline) = task
                    .detail
                    .as_ref()
                    .and_then(|detail| detail["child_turn_baseline"].as_u64())
                {
                    if let Some(turn_id) = root.turn_id.as_deref() {
                        if let Some(turn) = host
                            .runtime_db()
                            .turn_records()
                            .by_id(Some(&child_agent_id), turn_id)?
                        {
                            anyhow::ensure!(
                                turn.turn_index > baseline,
                                ChildInvocationReason::SourceMismatch
                            );
                        }
                    }
                }
                Ok::<_, anyhow::Error>((
                    storage,
                    identity,
                    source,
                    root.attempt_id.clone(),
                    root.turn_id.clone(),
                ))
            })
            .await??;
            let (storage, identity, source, root_activation_id, root_turn_id) = binding;
            let Some(evidence) = self
                .canonical_invocation_terminal_evidence(
                    &storage,
                    child_agent_id,
                    &source.id,
                    root_activation_id,
                    root_turn_id,
                    true,
                    identity.incarnation,
                    task_roles,
                )
                .await?
            else {
                return Ok(ChildInvocationResolution::Pending(
                    ChildInvocationReason::AwaitingContinuation,
                ));
            };
            let mut result = self
                .invocation_terminal_result(&storage, &identity, &source.id, evidence, worktree)
                .await?;
            if let Some(detail) = result.task_detail.as_mut() {
                detail
                    .as_object_mut()
                    .expect("invocation detail object")
                    .remove("delivery_id");
                detail["source_message_id"] = json!(source.id);
                detail["source_turn_id"] = json!(source.turn_id);
                detail["target_incarnation"] = json!(identity.incarnation);
            }
            Ok::<_, anyhow::Error>(ChildInvocationResolution::Ready(result))
        }
        .await;
        if evidence.is_err() {
            if let Some(result) = self
                .deleted_task_target_result(child_agent_id, incarnation)
                .await?
            {
                return Ok(ChildInvocationResolution::Ready(result));
            }
        }
        match evidence {
            Err(error) => match error.downcast_ref::<ChildInvocationReason>().copied() {
                Some(
                    reason @ (ChildInvocationReason::AwaitingAdmission
                    | ChildInvocationReason::AwaitingContinuation),
                ) => Ok(ChildInvocationResolution::Pending(reason)),
                Some(reason) => Ok(ChildInvocationResolution::RecoveryBlocked(reason)),
                None => Err(error),
            },
            result => result,
        }
    }

    pub(super) async fn await_invocation_delivery_terminal_result(
        &self,
        child_agent_id: &str,
        delivery_id: &str,
        invocation_task_id: &str,
        worktree: bool,
    ) -> Result<ChildTaskTerminalResult> {
        let incarnation = loop {
            let db = self.runtime_db().clone();
            let task_id = invocation_task_id.to_string();
            match spawn_blocking(move || db.tasks().latest(&task_id)).await? {
                Ok(task) => {
                    break task
                        .as_ref()
                        .and_then(TaskRecord::target)
                        .and_then(|target| target.incarnation);
                }
                Err(error)
                    if error
                        .downcast_ref::<crate::runtime_db::RuntimeDbRetryableError>()
                        .is_some() =>
                {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                Err(error) => return Err(error),
            }
        };
        let identity = loop {
            match self
                .deleted_task_target_result(child_agent_id, incarnation)
                .await
            {
                Ok(Some(result)) => return Ok(result),
                Ok(None) => {}
                Err(error)
                    if error
                        .downcast_ref::<crate::runtime_db::RuntimeDbRetryableError>()
                        .is_some() =>
                {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
                Err(error) => return Err(error),
            }
            match self.active_agent_identity_async(child_agent_id).await {
                Ok(identity) => break identity,
                Err(error)
                    if error
                        .downcast_ref::<crate::runtime_db::RuntimeDbRetryableError>()
                        .is_some() =>
                {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                Err(error) => return Err(error),
            }
        };
        anyhow::ensure!(
            incarnation.map_or(identity.incarnation == 1, |value| value
                == identity.incarnation),
            ChildInvocationReason::IdentityMismatch
        );
        let storage = self.agent_storage(child_agent_id)?;
        let mut runtime_started = false;
        let mut task_roles = Vec::new();
        loop {
            match self
                .deleted_task_target_result(child_agent_id, incarnation)
                .await
            {
                Ok(Some(result)) => return Ok(result),
                Ok(None) => {}
                Err(error)
                    if error
                        .downcast_ref::<crate::runtime_db::RuntimeDbRetryableError>()
                        .is_some() =>
                {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
                Err(error) => return Err(error),
            }
            let evidence = self
                .invocation_delivery_terminal_evidence(
                    &storage,
                    child_agent_id,
                    delivery_id,
                    invocation_task_id,
                    identity.incarnation,
                    &mut task_roles,
                )
                .await;
            match evidence {
                Ok(Some(evidence)) => match self
                    .invocation_terminal_result(
                        &storage,
                        &identity,
                        delivery_id,
                        evidence,
                        worktree,
                    )
                    .await
                {
                    Ok(result) => return Ok(result),
                    Err(error)
                        if error
                            .downcast_ref::<crate::runtime_db::RuntimeDbRetryableError>()
                            .is_some() =>
                    {
                        tracing::debug!(error = %error, "invocation terminal projection reader unavailable; retrying");
                    }
                    Err(error) => return Err(error),
                },
                Ok(None) => {
                    if !runtime_started {
                        match self
                            .activate_agent_observed_for_incarnation(
                                child_agent_id,
                                RuntimeActivationReason::ChildSupervision,
                                None,
                                Some(identity.incarnation),
                            )
                            .await
                        {
                            Ok(_runtime) => runtime_started = true,
                            Err(error)
                                if error
                                    .downcast_ref::<crate::runtime_db::RuntimeDbRetryableError>()
                                    .is_some() =>
                            {
                                tracing::debug!(error = %error, "invocation activation reader unavailable; retrying");
                            }
                            Err(error)
                                if matches!(
                                    error.downcast_ref::<PublicAgentError>(),
                                    Some(
                                        PublicAgentError::Deleting { .. }
                                            | PublicAgentError::Deleted { .. }
                                    )
                                ) =>
                            {
                                // The deletion fence atomically records delivery cancellation.
                                tracing::debug!(error = %error, "invocation target deletion fenced; reading cancellation evidence");
                            }
                            Err(error)
                                if describe_runtime_error(&error).code
                                    == "agent_incarnation_mismatch" =>
                            {
                                // Resolve cancellation on the next iteration; no replacement was activated.
                            }
                            Err(error) => {
                                // A reader wait can span deletion during cold construction.
                                // The original target's durable fence still proves cancellation.
                                if let Some(result) = self
                                    .deleted_task_target_result(
                                        child_agent_id,
                                        Some(identity.incarnation),
                                    )
                                    .await?
                                {
                                    return Ok(result);
                                }
                                return Err(error);
                            }
                        }
                    }
                }
                Err(error)
                    if error
                        .downcast_ref::<crate::runtime_db::RuntimeDbRetryableError>()
                        .is_some() =>
                {
                    tracing::debug!(error = %error, "invocation monitor reader unavailable; retaining recovery responsibility");
                }
                Err(error) => return Err(error),
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    pub(super) async fn await_agent_message(
        &self,
        recipient_agent_id: &str,
        sender_agent_id: &str,
        after_delivery_rowid: i64,
        expected_incarnation: Option<u64>,
        waiting_task_id: Option<&str>,
    ) -> Result<ChildTaskTerminalResult> {
        let storage = self.agent_storage(recipient_agent_id)?;
        loop {
            match self
                .deleted_task_target_result(sender_agent_id, expected_incarnation)
                .await
            {
                Ok(Some(result)) => return Ok(result),
                Ok(None) => {}
                Err(error)
                    if error
                        .downcast_ref::<crate::runtime_db::RuntimeDbRetryableError>()
                        .is_some() =>
                {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
                Err(error) => return Err(error),
            }
            let db = self.runtime_db().clone();
            let read_storage = storage.clone();
            let recipient = recipient_agent_id.to_string();
            let sender = sender_agent_id.to_string();
            let waiting_task_id = waiting_task_id.map(str::to_owned);
            let reply = spawn_blocking(move || -> Result<_> {
                if let Some(identity) = db.agent_identities().latest(&sender)? {
                    anyhow::ensure!(
                        expected_incarnation.map_or(identity.incarnation == 1, |value| value
                            == identity.incarnation),
                        ChildInvocationReason::IdentityMismatch
                    );
                }
                if let Some(task_id) = waiting_task_id {
                    return db.agent_message_deliveries().resolve_message_wait(&task_id)?
                        .map(|outcome| {
                            anyhow::ensure!(outcome.owner_agent_id == recipient
                                && outcome.target_agent_id == sender,
                                "message wait outcome belongs to another route");
                            outcome.terminal_result(&read_storage, after_delivery_rowid)
                        }).transpose();
                }
                let Some(delivery) = db
                    .agent_message_deliveries()
                    .first_accepted_from_sender_after(&recipient, &sender, after_delivery_rowid)?
                else {
                    return Ok(None);
                };
                let message_id = delivery.message_id.clone().ok_or_else(|| {
                    anyhow!(
                        "accepted agent message delivery {} is missing its message id",
                        delivery.delivery_id
                    )
                })?;
                let message = read_storage
                    .read_message_by_id(&message_id)?
                    .ok_or_else(|| {
                        anyhow!(
                            "accepted agent message delivery {} is missing message {}",
                            delivery.delivery_id,
                            message_id
                        )
                    })?;
                Ok(Some(ChildTaskTerminalResult {
                    status: TaskStatus::Completed,
                    text: format!("Agent reply received; see message {} / delivery {}.",
                        message.id, delivery.delivery_id),
                    task_detail: Some(json!({
                        "message_wait_satisfied": true, "sender_agent_id": sender,
                        "recipient_agent_id": recipient, "response_delivery_id": delivery.delivery_id,
                        "message_id": message_id, "message_wait_after_delivery_rowid": after_delivery_rowid,
                        "business_completion": false,
                    })),
                }))
            })
            .await?;
            match reply {
                Ok(Some(result)) => return Ok(result),
                Ok(None) => {}
                Err(error)
                    if error
                        .downcast_ref::<crate::runtime_db::RuntimeDbRetryableError>()
                        .is_some() =>
                {
                    tracing::debug!(error = %error, "message monitor reader unavailable; retaining recovery responsibility");
                }
                Err(error) => return Err(error),
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    pub(super) async fn invocation_delivery_terminal_evidence(
        &self,
        storage: &AppStorage,
        child_agent_id: &str,
        delivery_id: &str,
        invocation_task_id: &str,
        child_incarnation: u64,
        task_roles: &mut Vec<crate::runtime::TaskParentTurnSession>,
    ) -> Result<Option<InvocationTerminalEvidence>> {
        let Some(delivery) = self
            .runtime_db()
            .agent_message_deliveries()
            .latest(delivery_id)?
        else {
            return Ok(Some(InvocationTerminalEvidence {
                status: TaskStatus::Failed,
                text: format!(
                    "agent invocation failed: delivery {delivery_id} is missing from the durable ledger"
                ),
                activation_id: None,
                turn_id: None,
                completion_ref: None,
            }));
        };
        anyhow::ensure!(
            delivery.target_agent_id == child_agent_id,
            "delivery {delivery_id} targets {}, not {child_agent_id}",
            delivery.target_agent_id
        );
        anyhow::ensure!(
            delivery.caller.current_task_id.as_deref() == Some(invocation_task_id)
                && delivery.correlation_id.as_deref() == Some(invocation_task_id),
            "delivery {delivery_id} does not belong to invocation task {invocation_task_id}"
        );
        match delivery.state {
            AgentMessageDeliveryState::Failed | AgentMessageDeliveryState::Rejected => {
                return Ok(Some(InvocationTerminalEvidence {
                    status: TaskStatus::Failed,
                    text: format!(
                        "agent invocation delivery {delivery_id} failed: {}",
                        delivery
                            .diagnostic
                            .as_deref()
                            .unwrap_or("target execution was rejected before completion")
                    ),
                    activation_id: delivery.activation_id,
                    turn_id: delivery.turn_id,
                    completion_ref: None,
                }));
            }
            AgentMessageDeliveryState::CancelledByDeletion => {
                return Ok(Some(InvocationTerminalEvidence {
                    status: TaskStatus::Cancelled,
                    text: format!(
                        "agent invocation delivery {delivery_id} was cancelled because the target agent was deleted"
                    ),
                    activation_id: delivery.activation_id,
                    turn_id: delivery.turn_id,
                    completion_ref: None,
                }));
            }
            AgentMessageDeliveryState::Queued | AgentMessageDeliveryState::Dispatched
                if delivery.activation_id.is_none() =>
            {
                return Ok(None);
            }
            AgentMessageDeliveryState::Queued
            | AgentMessageDeliveryState::Dispatched
            | AgentMessageDeliveryState::Consumed => {}
        }
        let Some(root_activation_id) = delivery.activation_id.clone() else {
            return Ok(Some(InvocationTerminalEvidence {
                status: TaskStatus::Failed,
                text: format!(
                    "agent invocation delivery {delivery_id} was consumed without a canonical execution binding"
                ),
                activation_id: None,
                turn_id: delivery.turn_id,
                completion_ref: None,
            }));
        };
        self.canonical_invocation_terminal_evidence(
            storage,
            child_agent_id,
            delivery_id,
            root_activation_id,
            delivery.turn_id,
            matches!(
                delivery.state,
                AgentMessageDeliveryState::Queued | AgentMessageDeliveryState::Dispatched
            ),
            child_incarnation,
            task_roles,
        )
        .await
    }

    pub(super) async fn supervised_invocation_observation(
        &self,
        task: &TaskRecord,
    ) -> Result<Value> {
        use crate::domain::execution_protocol::ExecutionSourceIdentity;

        let Some(target) = task.target() else {
            return Ok(Value::Null);
        };
        let mut observation = json!({ "steps": [] });
        let result = async {
            let (identity, source) = self.supervised_invocation_source(task, &target.agent_id)?;
            observation["source_message_id"] = json!(source.id);
            let execution = self
                .runtime_db()
                .transitions()
                .load_execution_protocol_state_if_initialized(&target.agent_id)?
                .ok_or(ChildInvocationReason::AwaitingAdmission)?;
            let root =
                unique_invocation_continuation(execution.attempts.values().filter(|attempt| {
                    attempt.source_message_id.as_deref() == Some(&source.id)
                        && matches!(&attempt.source.identity,
                            ExecutionSourceIdentity::QueueMessage { message_id }
                            | ExecutionSourceIdentity::InternalFollowup { message_id }
                            if message_id == &source.id)
                }))?
                .ok_or(ChildInvocationReason::AwaitingAdmission)?;
            observation["root_attempt_id"] = json!(root.attempt_id);
            let storage = self.agent_storage(&target.agent_id)?;
            self.observed_invocation_terminal_evidence(
                &storage,
                &target.agent_id,
                &source.id,
                root.attempt_id.clone(),
                root.turn_id.clone(),
                true,
                identity.incarnation,
                &mut Vec::new(),
                &mut observation,
            )
            .await
        }
        .await;
        match result {
            Ok(evidence) => {
                observation["resolution"] = json!(if evidence.is_some() {
                    "ready"
                } else {
                    "pending"
                });
            }
            Err(error) => {
                let Some(reason) = error.downcast_ref::<ChildInvocationReason>() else {
                    return Err(error);
                };
                observation["reason"] = json!(reason);
            }
        }
        Ok(observation)
    }
}
