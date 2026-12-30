#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn invoke_agent_new_subagent_persists_builtin_acp_profiles() {
    let home = tempdir().unwrap();
    let profiles = ["dsh", "codex", "claude-code"];
    // Admission may wake the worker. Never resolve a real CLI on the test host.
    let overrides = profiles
        .map(|name| (name, json!({"program":home.path().join("missing")})))
        .into_iter()
        .collect::<std::collections::BTreeMap<_, _>>();
    fs::write(
        home.path().join("config.json"),
        json!({
            "model":{"default":"openai/gpt-5.4"},
            "runtime":{"acp":{"profiles":overrides}}
        })
        .to_string(),
    )
    .unwrap();
    let mut config = crate::test_env::load_fixture_config(home.path()).unwrap();
    config.user_home_dir = Some(home.path().to_path_buf());
    let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done"))).unwrap();
    host.ensure_default_agent_identity().unwrap();
    let parent = default_runtime_settled(&host).await;
    let caller = parent.agent_state().await.unwrap().id;
    for profile in profiles {
        let invocation = crate::tool::tools::invoke_agent::execute(
            &parent, &caller, &AuthorityClass::OperatorInstruction,
            &json!({
                "target":{"kind":"new_subagent","execution_driver":{"kind":"acp","harness_profile":profile}},
                "initial_message":"review"
            }),
        ).await.unwrap().envelope.result.unwrap();
        let child = host
            .get_or_create_agent(invocation["agent_id"].as_str().unwrap())
            .await
            .unwrap();
        let driver = child.agent_state().await.unwrap().execution_driver;
        assert_eq!(driver.harness_profile.as_deref(), Some(profile));
    }
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn creation_tools_select_acp_before_delivery_and_reject_mixed_models() {
    use crate::tool::tools::{create_agent, invoke_agent};
    use crate::types::AgentExecutionDriverKind;

    let (_home, host) = test_host();
    let parent = default_runtime_settled(&host).await;
    let caller = parent.agent_state().await.unwrap().id;
    let auth = AuthorityClass::OperatorInstruction;
    let template = parent.agent_home().join("agent_templates/acp-worker");
    fs::create_dir_all(&template).unwrap();
    fs::write(template.join("AGENTS.md"), "# ACP worker\n").unwrap();
    fs::write(template.join("template.toml"), r#"schema = "holon.agent_template.v1"
id = "acp-worker"
name = "ACP worker"
[execution]
driver = "acp"
harness_profile = "antigravity"
"#).unwrap();
    let driver = json!({"kind":"acp","harness_profile":"antigravity","role":"reviewer","model":"harness-model-x"});
    let native_model = json!({"provider":"anthropic","model":"claude-sonnet-4-6"});
    for fields in [
        json!({"execution_driver":{"kind":"unknown"}}),
        json!({"execution_driver":{"kind":"native","model":"x"}}),
        json!({"execution_driver":{"kind":"native","role":"x"}}),
        json!({"execution_driver":{"kind":"native","harness_profile":"x"}}),
        json!({"execution_driver": driver, "model":native_model}),
        json!({"template":"acp-worker","model":native_model}),
    ] {
        let mut create = fields.clone();
        create["agent_id"] = json!("invalid-combination");
        let mut target = fields.clone();
        target["kind"] = json!("new_subagent");
        let invoke = json!({"target":target,"initial_message":"review"});
        for error in [
            create_agent::execute(&parent,&caller,&auth,&create).await.unwrap_err(),
            invoke_agent::execute(&parent,&caller,&auth,&invoke).await.unwrap_err(),
        ] {
            let error = error.downcast_ref::<ToolError>().unwrap();
            assert_eq!(error.kind,"invalid_tool_input");
            if fields.get("model").is_some() {
                assert!(error.recovery_hint.as_deref().unwrap().contains("execution_driver.model"));
            }
        }
    }
    assert!(host.agent_identity_record("invalid-combination").unwrap().is_none());
    for (id,explicit) in [("template-acp",None), ("override-native",Some(json!({"kind":"native"})))] {
        create_agent::execute(&parent,&caller,&auth,&json!({
            "agent_id":id,"template":"acp-worker","execution_driver":explicit
        })).await.unwrap();
        let state = host.get_public_agent(id).await.unwrap().agent_state().await.unwrap();
        assert_eq!(state.execution_driver.is_native(),explicit.is_some());
        if explicit.is_none() {
            assert_eq!(state.execution_driver.harness_profile.as_deref(),Some("antigravity"));
        }
    }
    create_agent::execute(&parent,&caller,&auth,&json!({"agent_id":"direct-acp","execution_driver":driver})).await.unwrap();
    create_agent::execute(&parent,&caller,&auth,&json!({"agent_id":"direct-acp","execution_driver":{"kind":"native"}})).await.unwrap();
    let invocation = invoke_agent::execute(&parent,&caller,&auth,&json!({
        "target":{"kind":"new_subagent","execution_driver":driver},"initial_message":"review"
    })).await.unwrap().envelope.result.unwrap();
    for id in ["direct-acp",invocation["agent_id"].as_str().unwrap()] {
        let runtime = host.get_or_create_agent(id).await.unwrap();
        let mut state = runtime.agent_state().await.unwrap();
        assert_eq!(state.execution_driver.kind,AgentExecutionDriverKind::Acp);
        assert_eq!(state.execution_driver.harness_profile.as_deref(),Some("antigravity"));
        assert_eq!(state.execution_driver.role.as_deref(),Some("reviewer"));
        runtime.project_acp_model(&mut state).await.unwrap();
        assert_eq!(state.acp_model.unwrap().requested_model.as_deref(),Some("harness-model-x"));
    }
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn canonical_create_reuses_committed_agent_without_supervision_or_reconfiguration() {
    let (_home, host) = test_host();
    let parent = default_runtime_settled(&host).await;
    let parent_agent_id = agent_summary_settled(&parent)
        .await
        .identity
        .agent_id
        .clone();

    let created = parent
        .agent_creation_service()
        .create(CreateAgentRequest {
            execution_driver: None,
            acp_model: None,
            agent_id: "canonical-create".into(),
            name: Some("Canonical Create".into()),
            template: None,
            initial_message: Some("initial work".into()),
            authority_class: AuthorityClass::OperatorInstruction,
            model_resolution: Some(inherited_model_resolution("anthropic", "claude-sonnet-4-6")),
            lineage_parent_agent_id: Some(parent_agent_id),
            inherit_parent_runtime: true,
        })
        .await
        .unwrap();
    assert!(created.receipt.created);
    assert!(
        parent.storage().latest_task_records().unwrap().is_empty(),
        "independent create must not create a supervision task"
    );

    let target = host.get_public_agent("canonical-create").await.unwrap();
    let before = agent_summary_settled(&target).await;
    let before_bootstrap = host
        .runtime_db()
        .agent_bootstraps()
        .latest("canonical-create")
        .unwrap()
        .unwrap();
    let before_messages = target.storage().read_recent_messages(100).unwrap().len();

    let duplicate = parent
        .agent_creation_service()
        .create(CreateAgentRequest {
            execution_driver: None,
            acp_model: None,
            agent_id: "canonical-create".into(),
            name: Some("Ignored Rename".into()),
            template: Some("ignored-template".into()),
            initial_message: Some("must not be delivered".into()),
            authority_class: AuthorityClass::ExternalEvidence,
            model_resolution: Some(inherited_model_resolution("openai", "gpt-5.4")),
            lineage_parent_agent_id: None,
            inherit_parent_runtime: false,
        })
        .await
        .unwrap();
    assert!(!duplicate.receipt.created);

    let after = agent_summary_settled(&target).await;
    let after_bootstrap = host
        .runtime_db()
        .agent_bootstraps()
        .latest("canonical-create")
        .unwrap()
        .unwrap();
    assert_eq!(after.identity, before.identity);
    assert_eq!(after.agent.model_override, before.agent.model_override);
    assert_eq!(
        after.agent.model_override_reasoning_effort,
        before.agent.model_override_reasoning_effort
    );
    assert_eq!(
        after.agent.attached_workspaces,
        before.agent.attached_workspaces
    );
    assert_eq!(after_bootstrap.desired, before_bootstrap.desired);
    assert_eq!(
        target.storage().read_recent_messages(100).unwrap().len(),
        before_messages,
        "duplicate create must not deliver its initial message"
    );
    assert!(
        parent.storage().latest_task_records().unwrap().is_empty(),
        "duplicate create must not create an invocation task"
    );
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn canonical_new_subagent_rejects_missing_model_before_task_creation() {
    let (_home, host) = test_host();
    let parent = host.default_runtime().await.unwrap();
    let tasks_before = parent.storage().latest_task_records().unwrap();

    let error = parent
        .agent_invocation_service()
        .invoke(InvokeAgentRequest {
            target: InvokeAgentTarget::NewSubagent {
                template: None,
                name: None,
                workspace_mode: ChildAgentWorkspaceMode::Inherit,
                model_resolution: None,
            },
            message: "invalid invocation".into(),
            authority_class: AuthorityClass::OperatorInstruction,
        })
        .await
        .expect_err("missing model resolution must reject the invocation");

    assert_eq!(
        error.to_string(),
        "new subagent invocation requires model resolution"
    );
    assert_eq!(
        parent.storage().latest_task_records().unwrap(),
        tasks_before,
        "invalid invocation must not persist an orphaned queued task"
    );
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn local_peers_reach_retained_child_across_trees_without_reparenting() {
    use crate::types::{AgentMessageDerivedGrant, AgentMessagePrincipalKind};

    async fn spawn(parent: &RuntimeHandle) -> String {
        let created = invoke_new_subagent(
            parent,
            "initial work".into(),
            AuthorityClass::OperatorInstruction,
            None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(
            wait_for_terminal_task(parent, &created.task_handle.task_id)
                .await
                .status,
            TaskStatus::Completed
        );
        created.agent_id
    }

    let (_home, host) = test_host();
    let b = host.default_runtime().await.unwrap();
    host.create_named_agent("peer-a", None).await.unwrap();
    let a = host.get_public_agent("peer-a").await.unwrap();
    let c = spawn(&b).await;
    let d = spawn(&b).await;
    let e = spawn(&a).await;
    let config = host.config().as_ref().clone();
    let before = host
        .runtime_db()
        .agent_canonical_relations()
        .latest(&c)
        .unwrap()
        .unwrap();
    host.shutdown().await.unwrap();
    drop((a, b, host));

    // Cold target, then live retained target. No final brief can race the explicit reply.
    let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new(""))).unwrap();
    for id in ["peer-a", &d, &e] {
        let caller = host.get_or_create_agent(id).await.unwrap();
        caller.wait_for_bootstrap().await.unwrap();
        let sent = send_agent_message(&caller, &c, "peer-send", "hello C").await;
        let replay = send_agent_message(&caller, &c, "peer-send", "hello C").await;
        assert!(replay.idempotent_replay);
        assert_eq!(sent.delivery_id, replay.delivery_id);
        assert_eq!(
            sent.lifecycle_snapshot.derived_grant,
            Some(AgentMessageDerivedGrant::LocalPeerMessage)
        );
        let child = host.get_or_create_agent(&c).await.unwrap();
        wait_for_agent_inputs_settled(&child).await;
        let invoked = caller
            .agent_invocation_service()
            .invoke(InvokeAgentRequest {
                target: InvokeAgentTarget::ExistingAgent {
                    agent_id: c.clone(),
                    reply_timeout_ms: None,
                },
                message: "please reply directly".into(),
                authority_class: AuthorityClass::ExternalEvidence,
            })
            .await
            .unwrap();
        assert!(!invoked.created);
        wait_for_agent_inputs_settled(&child).await;
        let reply = send_agent_message(&child, id, &format!("response-{id}"), "ack").await;
        let task = wait_for_terminal_task(&caller, &invoked.task_handle.task_id).await;
        assert_eq!(task.status, TaskStatus::Completed);
        assert_eq!(task.agent_id, id);
        let detail = task.detail.unwrap();
        assert_eq!(detail["response_delivery_id"], reply.delivery_id);
        for delivery_id in [
            &sent.delivery_id[..],
            detail["request_delivery_id"].as_str().unwrap(),
        ] {
            let delivery = host
                .runtime_db()
                .agent_message_deliveries()
                .latest(delivery_id)
                .unwrap()
                .unwrap();
            assert_eq!(delivery.target_agent_id, c);
            assert_eq!(delivery.caller.caller_agent_id.as_deref(), Some(id));
            assert_eq!(
                delivery.caller.principal_kind,
                AgentMessagePrincipalKind::PeerAgent
            );
            if delivery_id != sent.delivery_id {
                assert_eq!(
                    delivery.caller.authority_class,
                    AuthorityClass::ExternalEvidence
                );
                assert_eq!(
                    delivery.admission_evidence.derived_grant,
                    Some(AgentMessageDerivedGrant::LocalPeerInvocation)
                );
            }
        }
    }
    assert_eq!(
        host.runtime_db()
            .agent_canonical_relations()
            .latest(&c)
            .unwrap()
            .unwrap(),
        before
    );
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn canonical_existing_invocation_preserves_target_configuration_and_relations() {
    let (_home, host) = test_host_with_silent_peer("canonical-existing");
    let parent = host.default_runtime().await.unwrap();
    let parent_agent_id = parent
        .agent_summary()
        .await
        .unwrap()
        .identity
        .agent_id
        .clone();
    parent
        .agent_creation_service()
        .create(CreateAgentRequest {
            execution_driver: None,
            acp_model: None,
            agent_id: "canonical-existing".into(),
            name: None,
            template: None,
            initial_message: None,
            authority_class: AuthorityClass::OperatorInstruction,
            model_resolution: Some(inherited_model_resolution("anthropic", "claude-sonnet-4-6")),
            lineage_parent_agent_id: Some(parent_agent_id.clone()),
            inherit_parent_runtime: true,
        })
        .await
        .unwrap();
    let target = host.get_public_agent("canonical-existing").await.unwrap();
    let before_summary = target.agent_summary().await.unwrap();
    let before_relations = host
        .operator_agent_detail("canonical-existing")
        .unwrap()
        .canonical_relations;
    let receipt = parent
        .agent_invocation_service()
        .invoke(InvokeAgentRequest {
            target: InvokeAgentTarget::ExistingAgent {
                reply_timeout_ms: None,
                agent_id: "canonical-existing".into(),
            },
            message: "continue existing work".into(),
            authority_class: AuthorityClass::ExternalEvidence,
        })
        .await
        .unwrap();

    assert!(!receipt.created);
    assert_eq!(receipt.agent_id, "canonical-existing");
    assert_eq!(receipt.task_handle.task_kind, AGENT_MESSAGE_WAIT_TASK_KIND);
    let task = parent
        .storage()
        .latest_task_record(&receipt.task_handle.task_id)
        .unwrap()
        .unwrap();
    assert_eq!(task.kind, TaskKind::AgentMessageWait);

    assert_eq!(
        task.target(),
        Some(crate::types::TaskTargetRef {
            kind: crate::types::TaskTargetKind::AgentMessageWait,
            agent_id: "canonical-existing".into(),
            incarnation: Some(before_summary.identity.incarnation),
        })
    );

    let after_summary = target.agent_summary().await.unwrap();
    let after_relations = host
        .operator_agent_detail("canonical-existing")
        .unwrap()
        .canonical_relations;
    assert_eq!(after_summary.identity, before_summary.identity);
    assert_eq!(
        after_summary.agent.model_override,
        before_summary.agent.model_override
    );
    assert_eq!(
        after_summary.agent.model_override_reasoning_effort,
        before_summary.agent.model_override_reasoning_effort
    );
    assert_eq!(
        after_summary.agent.attached_workspaces,
        before_summary.agent.attached_workspaces
    );
    assert_eq!(
        after_summary.agent.worktree_session,
        before_summary.agent.worktree_session
    );
    assert_eq!(after_relations, before_relations);

    wait_for_agent_inputs_settled(&target).await;
    let response = send_agent_message(
        &target,
        &parent_agent_id,
        "canonical-existing-response",
        "message accepted",
    )
    .await;
    let terminal = wait_for_terminal_task(&parent, &receipt.task_handle.task_id).await;
    assert_eq!(terminal.status, TaskStatus::Completed);
    let detail = terminal.detail.unwrap();
    assert_eq!(detail["sender_agent_id"], "canonical-existing");
    assert_eq!(detail["response_delivery_id"], response.delivery_id);
    assert_eq!(detail["business_completion"], false);
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn canonical_new_subagent_remains_reusable_after_invocation_and_restart() {
    let (_home, host) = test_host();
    let config = host.config().as_ref().clone();
    let parent = host.default_runtime().await.unwrap();

    let created = parent
        .agent_invocation_service()
        .invoke(InvokeAgentRequest {
            target: InvokeAgentTarget::NewSubagent {
                template: None,
                name: None,
                workspace_mode: ChildAgentWorkspaceMode::Inherit,
                model_resolution: Some(inherited_model_resolution("openai", "gpt-5.4")),
            },
            message: "first invocation".into(),
            authority_class: AuthorityClass::OperatorInstruction,
        })
        .await
        .unwrap();
    assert!(created.created);
    assert_eq!(created.task_handle.task_kind, ACTOR_INVOCATION_TASK_KIND);
    let first_terminal = wait_for_terminal_task(&parent, &created.task_handle.task_id).await;
    assert_eq!(first_terminal.status, TaskStatus::Completed);

    let child_identity = host
        .agent_identity_record(&created.agent_id)
        .unwrap()
        .expect("new subagent identity should remain recorded");
    assert_eq!(child_identity.status, AgentRegistryStatus::Active);
    assert_eq!(child_identity.durability, Some(AgentDurability::Ephemeral));
    assert!(host.agent_data_dir(&created.agent_id).exists());
    assert!(host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(&created.agent_id)
        .unwrap()
        .is_none());

    let reused = parent
        .agent_invocation_service()
        .invoke(InvokeAgentRequest {
            target: InvokeAgentTarget::ExistingAgent {
                reply_timeout_ms: None,
                agent_id: created.agent_id.clone(),
            },
            message: "second invocation".into(),
            authority_class: AuthorityClass::OperatorInstruction,
        })
        .await
        .unwrap();
    assert!(!reused.created);
    assert_eq!(reused.agent_id, created.agent_id);
    let child = host.get_or_create_agent(&created.agent_id).await.unwrap();
    // This needs only identity while the parent is processing the result.
    let parent_agent_id = host.config().default_agent_id.clone();
    wait_for_agent_inputs_settled(&child).await;
    send_agent_message(
        &child,
        &parent_agent_id,
        "canonical-new-subagent-reuse-response",
        "second invocation accepted",
    )
    .await;
    let second_terminal = wait_for_terminal_task(&parent, &reused.task_handle.task_id).await;
    assert_eq!(second_terminal.status, TaskStatus::Completed);

    host.shutdown().await.unwrap();
    drop(host);
    let restarted =
        RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done"))).unwrap();
    let restarted_identity = restarted
        .agent_identity_record(&created.agent_id)
        .unwrap()
        .expect("terminal invocation must not delete its target during restart convergence");
    assert_eq!(restarted_identity.status, AgentRegistryStatus::Active);
    assert!(restarted.agent_data_dir(&created.agent_id).exists());
    assert!(restarted
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(&created.agent_id)
        .unwrap()
        .is_none());
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn canonical_new_subagent_name_is_persisted_with_subagent_prefix() {
    let (_home, host) = test_host();
    let config = host.config().as_ref().clone();
    let parent = host.default_runtime().await.unwrap();

    let named = parent
        .agent_invocation_service()
        .invoke(InvokeAgentRequest {
            target: InvokeAgentTarget::NewSubagent {
                template: None,
                name: Some("  feat/pr-5160: subagent naming  ".into()),
                workspace_mode: ChildAgentWorkspaceMode::Inherit,
                model_resolution: Some(inherited_model_resolution("openai", "gpt-5.4")),
            },
            message: "named invocation".into(),
            authority_class: AuthorityClass::OperatorInstruction,
        })
        .await
        .unwrap();
    assert!(named.created);
    assert!(
        named.agent_id.starts_with(SUBAGENT_AGENT_PREFIX),
        "new subagent ids must use the subagent_ prefix: {}",
        named.agent_id
    );
    let named_identity = host
        .agent_identity_record(&named.agent_id)
        .unwrap()
        .expect("named subagent identity should be recorded");
    assert_eq!(
        named_identity.name.as_deref(),
        Some("feat/pr-5160: subagent naming")
    );
    assert_eq!(named_identity.kind, AgentKind::Child);

    let unnamed = parent
        .agent_invocation_service()
        .invoke(InvokeAgentRequest {
            target: InvokeAgentTarget::NewSubagent {
                template: None,
                name: None,
                workspace_mode: ChildAgentWorkspaceMode::Inherit,
                model_resolution: Some(inherited_model_resolution("openai", "gpt-5.4")),
            },
            message: "unnamed invocation".into(),
            authority_class: AuthorityClass::OperatorInstruction,
        })
        .await
        .unwrap();
    assert!(unnamed.created);
    assert!(
        unnamed.agent_id.starts_with(SUBAGENT_AGENT_PREFIX),
        "unnamed subagent ids must use the subagent_ prefix: {}",
        unnamed.agent_id
    );
    let unnamed_identity = host
        .agent_identity_record(&unnamed.agent_id)
        .unwrap()
        .expect("unnamed subagent identity should be recorded");
    assert_eq!(unnamed_identity.name, None);

    // Legacy tmp_child_ ids stay valid: a stored identity with the historical
    // prefix is still readable and active alongside new subagent_ children.
    let legacy = retained_cleanup_fixture(&host, "tmp_child_naming_compat");
    assert_eq!(
        host.agent_identity_record(&legacy.agent_id)
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Active
    );
    assert!(
        crate::host_registry::validate_agent_id_format(&legacy.agent_id).is_ok(),
        "legacy tmp_child_ ids must remain valid agent ids"
    );

    host.shutdown().await.unwrap();
    drop(host);
    let restarted =
        RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done"))).unwrap();
    let restarted_identity = restarted
        .agent_identity_record(&named.agent_id)
        .unwrap()
        .expect("named subagent identity should survive restart");
    assert_eq!(
        restarted_identity.name.as_deref(),
        Some("feat/pr-5160: subagent naming")
    );
    assert_eq!(restarted_identity.status, AgentRegistryStatus::Active);
    restarted.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn canonical_new_subagent_completes_after_terminal_transition_busy() {
    use crate::domain::execution_protocol::{
        ExecutionAttemptState, ExecutionOutcome, TurnOutcome, TurnSettlement,
    };
    use crate::provider::{ConversationMessage, ModelBlock, ModelToolCallKind};
    use crate::runtime_db::transitions::TransitionFaultPoint;

    const CHILD_PROMPT: &str = "4858-child-terminal-retry";
    const TOOL_ID: &str = "4858-get-agent";
    const FINAL_REPLY: &str = "child finished after terminal retry";

    #[derive(Clone, Default)]
    struct GatedProvider {
        child_calls: Arc<AtomicU64>,
        final_ready: Arc<Notify>,
        release_final: Arc<Notify>,
    }

    #[async_trait]
    impl AgentProvider for GatedProvider {
        fn select_model_lineage(
            &self,
            _: &crate::config::ModelRouteRef,
        ) -> Option<Arc<dyn AgentProvider>> {
            Some(Arc::new(self.clone()))
        }

        async fn complete_turn(
            &self,
            request: ProviderTurnRequest,
        ) -> Result<ProviderTurnResponse> {
            if !request
                .prompt_frame
                .cache
                .as_ref()
                .is_some_and(|cache| cache.agent_id.starts_with(SUBAGENT_AGENT_PREFIX))
            {
                return StubProvider::new("other turn").complete_turn(request).await;
            }
            match self.child_calls.fetch_add(1, Ordering::SeqCst) {
                0 => {
                    let mut response = StubProvider::new("unused").complete_turn(request).await?;
                    response.blocks = vec![ModelBlock::ToolUse {
                        id: TOOL_ID.into(),
                        name: "GetAgent".into(),
                        input: json!({}),
                        kind: ModelToolCallKind::Function,
                        provider_data: None,
                    }];
                    Ok(response)
                }
                1 => {
                    assert_eq!(
                        request
                            .conversation
                            .iter()
                            .filter_map(|message| match message {
                                ConversationMessage::UserToolResults(results) => Some(results),
                                _ => None,
                            })
                            .flatten()
                            .filter(|result| result.tool_use_id == TOOL_ID && !result.is_error)
                            .count(),
                        1
                    );
                    self.final_ready.notify_one();
                    self.release_final.notified().await;
                    StubProvider::new(FINAL_REPLY).complete_turn(request).await
                }
                stage => panic!("unexpected child provider stage {stage}"),
            }
        }
    }

    let provider = Arc::new(GatedProvider::default());
    let (_home, host) = test_host_with_provider(provider.clone());
    let parent = host.default_runtime().await.unwrap();
    let invocation = parent
        .agent_invocation_service()
        .invoke(InvokeAgentRequest {
            target: InvokeAgentTarget::NewSubagent {
                template: None,
                name: None,
                workspace_mode: ChildAgentWorkspaceMode::Inherit,
                model_resolution: Some(inherited_model_resolution("openai", "gpt-5.4")),
            },
            message: CHILD_PROMPT.into(),
            authority_class: AuthorityClass::OperatorInstruction,
        })
        .await
        .unwrap();
    assert!(invocation.created);
    tokio::time::timeout(Duration::from_secs(10), provider.final_ready.notified())
        .await
        .expect("child must reach the final provider round after GetAgent");
    let child = host
        .get_or_create_agent(&invocation.agent_id)
        .await
        .unwrap();
    child.inject_next_terminal_transition_fault(TransitionFaultPoint::BeforeCommitBusy);
    provider.release_final.notify_one();

    let task = wait_for_terminal_task(&parent, &invocation.task_handle.task_id).await;
    assert_eq!(task.kind, TaskKind::ActorInvocation);
    assert_eq!(task.status, TaskStatus::Completed);
    let turns = child.storage().read_recent_turns(10).unwrap();
    assert_eq!(turns.len(), 1, "the turn must not abort or replay");
    let turn = &turns[0];
    assert_eq!(
        turn.terminal.as_ref().unwrap().kind,
        TurnTerminalKind::Completed
    );
    assert_eq!(turn.tool_execution_ids.len(), 1);
    let execution = child
        .runtime_db()
        .transitions()
        .load_execution_protocol_state_if_initialized(&invocation.agent_id)
        .unwrap()
        .unwrap();
    assert_eq!(execution.attempts.len(), 1);
    assert_eq!(execution.outcomes.len(), 1);
    let attempt = execution.attempts.values().next().unwrap();
    assert_eq!(attempt.turn_id.as_deref(), Some(turn.turn_id.as_str()));
    assert_eq!(attempt.state, ExecutionAttemptState::Settled);
    let outcome = &execution.outcomes[attempt.terminal_outcome_id.as_ref().unwrap()];
    assert_eq!(outcome.attempt_id, attempt.attempt_id);
    assert!(matches!(
        &outcome.outcome,
        ExecutionOutcome::Turn(TurnSettlement {
            outcome: TurnOutcome::Completed,
            ..
        })
    ));
    let queue = host.runtime_db().queue_entries();
    let source = attempt.source_message_id.as_deref().unwrap();
    assert_eq!(
        queue.latest(source).unwrap().unwrap().status,
        QueueEntryStatus::Processed
    );

    let results: Vec<_> = parent
        .storage()
        .read_recent_messages(30)
        .unwrap()
        .into_iter()
        .filter(|message| {
            message.kind == MessageKind::TaskResult
                && matches!(&message.origin, MessageOrigin::Task { task_id } if task_id == &task.id)
        })
        .collect();
    assert_eq!(results.len(), 1, "deliver exactly one invocation result");
    assert_eq!(
        task.parent_message_id.as_deref(),
        Some(results[0].id.as_str())
    );
    assert_eq!(provider.child_calls.load(Ordering::SeqCst), 2);
}

#[cfg(holon_lib_test_shard = "d")]
#[test]
fn supervised_invocation_settles_after_same_turn_command_consumption() {
    run_supervised_command_consumption(false, false, false);
}

#[cfg(holon_lib_test_shard = "d")]
#[test]
fn supervised_invocation_settles_after_late_command_wait() {
    run_supervised_command_consumption(true, false, false);
}

#[cfg(holon_lib_test_shard = "d")]
#[test]
fn supervised_invocation_settles_after_late_command_wait_final_report() {
    run_supervised_command_consumption(true, true, false);
}

#[cfg(holon_lib_test_shard = "d")]
#[test]
fn supervised_invocation_legacy_late_wait_survives_provider_recovery() {
    run_supervised_command_consumption(true, false, true);
}

fn run_supervised_command_consumption(
    late_wait: bool,
    final_report: bool,
    provider_fallback: bool,
) {
    // The current-thread runtime polls the nested InvokeAgent and its
    // synchronous queue transaction on the same stack as the test.
    std::thread::Builder::new()
        .stack_size(4 * 1024 * 1024)
        .spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(assert_supervised_command_consumption(
                    late_wait,
                    final_report,
                    provider_fallback,
                ));
        })
        .unwrap()
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
}

async fn assert_supervised_command_consumption(
    late_wait: bool,
    final_report: bool,
    provider_fallback: bool,
) {
    use crate::domain::execution_protocol::{ExecutionOutcome, TurnOutcome, TurnSettlement};
    use crate::provider::{ConversationMessage, ModelBlock, ModelToolCallKind};
    use crate::runtime_db::task_result_settlement::{
        TaskResultSettlementDisposition, TaskResultSettlementState,
    };

    #[derive(Clone, Default)]
    struct ReproProvider {
        late_wait: bool,
        final_report: bool,
        provider_fallback: bool,
        parent: Arc<AsyncMutex<Option<RuntimeHandle>>>,
        parent_calls: Arc<AtomicU64>,
        child_calls: Arc<AtomicU64>,
        child_after_command: Arc<Notify>,
        release_child: Arc<Notify>,
        recovery_started: Arc<Notify>,
        release_recovery: Arc<Notify>,
        saw_live_result: Arc<AtomicBool>,
    }

    #[async_trait]
    impl AgentProvider for ReproProvider {
        fn select_model_lineage(
            &self,
            _: &crate::config::ModelRouteRef,
        ) -> Option<Arc<dyn AgentProvider>> {
            Some(Arc::new(self.clone()))
        }

        async fn complete_turn(
            &self,
            request: ProviderTurnRequest,
        ) -> Result<ProviderTurnResponse> {
            let parent_request =
                format!("{:?}", request.conversation).contains("repro-3678-parent");
            let tool = |id: &str, name: &str, input: Value| ModelBlock::ToolUse {
                id: id.into(),
                name: name.into(),
                input,
                kind: ModelToolCallKind::Function,
                provider_data: None,
            };
            let blocks = if parent_request {
                match self.parent_calls.fetch_add(1, Ordering::SeqCst) {
                    0 => vec![tool(
                        "repro-invoke",
                        "InvokeAgent",
                        json!({
                            "target": {"kind": "new_subagent", "workspace_mode": "inherit"},
                            "initial_message": "repro-3678-child"
                        }),
                    )],
                    1 => {
                        let parent = self.parent.lock().await.clone().unwrap();
                        let task = parent
                            .runtime_db()
                            .tasks()
                            .latest_for_agent("default", 20)?
                            .into_iter()
                            .find(|task| task.kind == TaskKind::ActorInvocation)
                            .expect("InvokeAgent must create a real supervised task");
                        vec![tool(
                            "repro-wait",
                            "WaitFor",
                            json!({
                                "wake": "task_result",
                                "resource": task.id,
                                "delivery": "silent",
                                "reason": "wait for the original child invocation"
                            }),
                        )]
                    }
                    _ => vec![ModelBlock::Text {
                        text: "repro parent resumed".into(),
                    }],
                }
            } else {
                match self.child_calls.fetch_add(1, Ordering::SeqCst) {
                    0 => vec![tool(
                        "repro-command",
                        "ExecCommand",
                        json!({
                            "cmd": "sleep 0.1; printf repro-nested-result",
                            "shell": "sh",
                            "login": false,
                            "yield_time_ms": 0
                        }),
                    )],
                    1 => {
                        self.child_after_command.notify_one();
                        self.release_child.notified().await;
                        if self.late_wait {
                            let parent = self.parent.lock().await.clone().unwrap();
                            let invocation = parent
                                .runtime_db()
                                .tasks()
                                .latest_for_agent("default", 20)?
                                .into_iter()
                                .find(|task| task.kind == TaskKind::ActorInvocation)
                                .unwrap();
                            let child_id = invocation.target().unwrap().agent_id;
                            let command = parent
                                .runtime_db()
                                .tasks()
                                .latest_for_agent(&child_id, 20)?
                                .into_iter()
                                .find(|task| task.kind == TaskKind::CommandTask)
                                .unwrap();
                            vec![tool(
                                "repro-late-wait",
                                "WaitFor",
                                json!({
                                    "wake": "task_result",
                                    "resource": command.id,
                                    "delivery": if self.final_report { "final" } else { "silent" },
                                    "reason": "consume the already completed nested command"
                                }),
                            )]
                        } else {
                            vec![ModelBlock::Text {
                                text: "repro child before live result".into(),
                            }]
                        }
                    }
                    2 if self.late_wait && self.final_report => vec![ModelBlock::Text {
                        text: "waiting to consume the completed command".into(),
                    }],
                    2 if self.provider_fallback => {
                        return Err(crate::provider::provider_turn_error(
                            "recover the admitted task result on a provider successor",
                            serde_json::from_value(json!({
                                "attempts": [],
                                "requested_model_ref": "openai/gpt-5.4",
                                "pending_fallback_model_ref": "openai/gpt-5.4",
                                "pending_fallback_disposition": "immediate"
                            }))?,
                            anyhow::anyhow!("test provider failure before output"),
                        ));
                    }
                    _ => {
                        if self.provider_fallback {
                            self.recovery_started.notify_one();
                            self.release_recovery.notified().await;
                        }
                        self.saw_live_result.store(
                                request.conversation.iter().any(|message| {
                                    matches!(message, ConversationMessage::UserText(text)
                                        if (self.late_wait || text.contains("Current live input batch"))
                                            && text.contains("repro-nested-result"))
                                }),
                                Ordering::SeqCst,
                            );
                        vec![ModelBlock::Text {
                            text: "repro child consumed command result".into(),
                        }]
                    }
                }
            };
            let mut response = StubProvider::new("unused").complete_turn(request).await?;
            response.blocks = blocks;
            Ok(response)
        }
    }

    let home = tempdir().unwrap();
    write_test_model_config(home.path());
    let mut config = crate::test_env::load_fixture_config(home.path()).unwrap();
    config.user_home_dir = Some(home.path().to_path_buf());
    config.default_agent_id = "default".into();
    let provider = Arc::new(ReproProvider {
        late_wait,
        final_report,
        provider_fallback,
        ..Default::default()
    });
    let host = RuntimeHost::new_with_provider(config, provider.clone()).unwrap();
    let parent = host.default_runtime().await.unwrap();
    *provider.parent.lock().await = Some(parent.clone());
    parent
        .enqueue(MessageEnvelope::new(
            "default",
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "repro-3678-parent".into(),
            },
        ))
        .await
        .unwrap();
    tokio::time::timeout(
        Duration::from_secs(10),
        provider.child_after_command.notified(),
    )
    .await
    .expect("child must execute the real background command tool");
    let invocation = parent
        .runtime_db()
        .tasks()
        .latest_for_agent("default", 20)
        .unwrap()
        .into_iter()
        .find(|task| task.kind == TaskKind::ActorInvocation)
        .unwrap();
    let child_id = invocation.target().unwrap().agent_id;
    let child = host.get_or_create_agent(&child_id).await.unwrap();
    let command = child
        .runtime_db()
        .tasks()
        .latest_for_agent(&child_id, 20)
        .unwrap()
        .into_iter()
        .find(|task| task.kind == TaskKind::CommandTask)
        .expect("ExecCommand must promote to a real command task");
    let command = wait_for_terminal_task(&child, &command.id).await;
    assert_eq!(
        command.status,
        TaskStatus::Completed,
        "background command failed: {command:?}"
    );
    tokio::time::timeout(Duration::from_secs(10), async {
        while parent
            .storage()
            .active_wait_conditions_for_agent("default")
            .unwrap()
            .is_empty()
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("parent must actually register its task-result wait before child final");
    provider.release_child.notify_one();
    if provider_fallback {
        tokio::time::timeout(
            Duration::from_secs(10),
            provider.recovery_started.notified(),
        )
        .await
        .unwrap_or_else(|_| {
            panic!(
                "the provider recovery must run before checking the final: calls={}, turns={:?}",
                provider.child_calls.load(Ordering::SeqCst),
                child.storage().read_recent_turns(4)
            )
        });
        let resolution = host
            .resolve_supervised_invocation(&invocation, &child_id, false)
            .await
            .unwrap();
        assert!(
            matches!(resolution, ChildInvocationResolution::Pending(_)),
            "a provider intermediate terminal must not publish a failed result: {resolution:?}"
        );
        assert_eq!(
            parent
                .storage()
                .latest_task_record(&invocation.id)
                .unwrap()
                .unwrap()
                .status,
            TaskStatus::Running
        );
        provider.release_recovery.notify_one();
    }
    wait_for_agent_inputs_settled(&child).await;
    let state = child.agent_state().await.unwrap();
    let terminal = state.last_turn_terminal.unwrap();
    assert_eq!(
        terminal.last_assistant_message.as_deref(),
        Some("repro child consumed command result")
    );
    if !late_wait {
        assert!(provider.saw_live_result.load(Ordering::SeqCst));
    }
    let turn_id = command.detail.as_ref().unwrap()["parent_turn_id"]
        .as_str()
        .unwrap();
    let turn = child.storage().read_turn_by_id(turn_id).unwrap().unwrap();
    let result = child
        .storage()
        .read_recent_messages(30)
        .unwrap()
        .into_iter()
        .find(|message| {
            message.kind == MessageKind::TaskResult
                && matches!(&message.origin, MessageOrigin::Task { task_id }
                        if task_id == &command.id)
        })
        .unwrap();
    if !late_wait {
        assert!(turn
            .live_input_batches
            .iter()
            .any(|batch| batch.items.iter().any(|item| item.message_id == result.id)));
    }
    let settlement = child
        .runtime_db()
        .task_result_settlements()
        .latest_for_message(&result.id)
        .unwrap()
        .unwrap();
    assert_eq!(settlement.state, TaskResultSettlementState::Settled);
    assert_eq!(
        settlement.disposition,
        Some(TaskResultSettlementDisposition::ModelDelivered)
    );
    let execution = host
        .runtime_db()
        .transitions()
        .load_execution_protocol_state_if_initialized(&child_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        execution.attempts.len(),
        if provider_fallback {
            3
        } else if late_wait {
            2
        } else {
            1
        },
        "late waits must reenter; inline consumption stays in the original execution"
    );
    assert!(!execution.attempts.values().any(|attempt| matches!(
        &attempt.source.identity,
        ExecutionSourceIdentity::TaskResult { task_id, .. } if task_id == &command.id
    )));
    if late_wait {
        let root = execution
            .attempts
            .values()
            .min_by_key(|attempt| attempt.source.generation)
            .unwrap();
        let outcome = &execution.outcomes[root.terminal_outcome_id.as_ref().unwrap()];
        assert!(matches!(
            &outcome.outcome,
            ExecutionOutcome::Turn(TurnSettlement {
                outcome: TurnOutcome::Wait { .. },
                work_item_effect: None,
            })
        ));
        assert!(execution.attempts.values().any(|attempt| matches!(
            &attempt.source.identity,
            ExecutionSourceIdentity::TriggeredWait { trigger_message_id, .. }
                if trigger_message_id == &result.id
        )));
        let consumer = execution
            .attempts
            .get(settlement.activation_id.as_ref().unwrap())
            .expect("the result must identify its actual consuming execution");
        assert!(
            matches!(
                &consumer.source.identity,
                ExecutionSourceIdentity::TriggeredWait { trigger_message_id, .. }
                    if trigger_message_id == &result.id
            ) || (provider_fallback
                && matches!(
                    &consumer.source.identity,
                    ExecutionSourceIdentity::RuntimeRecovery { .. }
                ))
        );
    }
    let completed = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let task = parent
                .storage()
                .latest_task_record(&invocation.id)
                .unwrap()
                .unwrap();
            if task.status == TaskStatus::Completed {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .is_ok();
    if completed {
        tokio::time::timeout(Duration::from_secs(10), async {
            while provider.parent_calls.load(Ordering::SeqCst) < 3 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the original parent wait must resume");
        wait_for_agent_inputs_settled(&parent).await;
    }
    let task = parent
        .storage()
        .latest_task_record(&invocation.id)
        .unwrap()
        .unwrap();
    let resolution = host
        .resolve_supervised_invocation(&task, &child_id, false)
        .await
        .unwrap();
    let waits = parent
        .storage()
        .active_wait_conditions_for_agent("default")
        .unwrap();
    let parent_calls = provider.parent_calls.load(Ordering::SeqCst);
    eprintln!(
        "repro-3678: command={:?}, settlement={:?}/{:?}, child_final={:?}, \
             child_attempts={}, resolver={resolution:?}, invocation={:?}, \
             parent_active_waits={}, parent_provider_calls={parent_calls}",
        command.status,
        settlement.state,
        settlement.disposition,
        terminal.last_assistant_message,
        execution.attempts.len(),
        task.status,
        waits.len()
    );
    host.shutdown().await.unwrap();
    assert!(
        completed,
        "child final and canonical same-turn ModelDelivered must settle the invocation; \
             actual={:?}, resolver={resolution:?}, parent_active_waits={}, \
             parent_provider_calls={parent_calls}",
        task.status,
        waits.len()
    );
    assert_eq!(task.status, TaskStatus::Completed);
    assert!(waits.is_empty());
    assert_eq!(parent_calls, 3, "parent must resume exactly once");
    let results = parent
        .storage()
        .read_recent_messages(30)
        .unwrap()
        .into_iter()
        .filter(|message| {
            message.kind == MessageKind::TaskResult
                && matches!(&message.origin, MessageOrigin::Task { task_id }
                        if task_id == &invocation.id)
        })
        .collect::<Vec<_>>();
    assert_eq!(results.len(), 1, "publish exactly one invocation result");
    if late_wait {
        let root = execution
            .attempts
            .values()
            .min_by_key(|attempt| attempt.source.generation)
            .unwrap();
        let outcome = &execution.outcomes[root.terminal_outcome_id.as_ref().unwrap()];
        assert!(matches!(
            &outcome.outcome,
            ExecutionOutcome::Turn(TurnSettlement {
                outcome: TurnOutcome::Wait { .. },
                work_item_effect: None,
            })
        ));
        if !final_report {
            assert_legacy_supervised_wait_snapshot(&host, &task, &child_id, &execution).await;
        }
    }
    let settlement = parent
        .runtime_db()
        .task_result_settlements()
        .latest_for_message(&results[0].id)
        .unwrap()
        .unwrap();
    assert_eq!(settlement.state, TaskResultSettlementState::Settled);
    assert_eq!(
        settlement.disposition,
        Some(TaskResultSettlementDisposition::ModelDelivered)
    );
}

async fn assert_legacy_supervised_wait_snapshot(
    host: &RuntimeHost,
    task: &TaskRecord,
    child_id: &str,
    execution: &crate::domain::execution_protocol::ExecutionProtocolState,
) {
    use crate::domain::execution_protocol::{ConversationOutcome, ExecutionOutcome};

    let root = execution
        .attempts
        .values()
        .min_by_key(|attempt| attempt.source.generation)
        .unwrap();
    let successor = execution
        .attempts
        .values()
        .find(|attempt| {
            matches!(
                &attempt.source.identity,
                ExecutionSourceIdentity::TriggeredWait { .. }
            )
        })
        .unwrap();
    let wait = host
        .agent_storage(child_id)
        .unwrap()
        .read_wait_conditions_for_turn(root.turn_id.as_ref().unwrap())
        .unwrap()
        .into_iter()
        .find(|wait| {
            matches!(&successor.source.identity,
                ExecutionSourceIdentity::TriggeredWait { wait_id, .. } if wait_id == &wait.id)
        })
        .unwrap();
    assert_eq!(wait.status, WaitConditionStatus::Resolved);
    let mut legacy = execution.clone();
    legacy
        .outcomes
        .get_mut(root.terminal_outcome_id.as_ref().unwrap())
        .unwrap()
        .outcome = ExecutionOutcome::Conversation(ConversationOutcome::Replied);
    let store = |state: &crate::domain::execution_protocol::ExecutionProtocolState| {
        host.runtime_db()
            .transaction(|tx| {
                // Simulate a pre-upgrade snapshot after the real runtime stopped.
                for table in [
                    "execution_protocol_outcomes",
                    "execution_protocol_attempts",
                    "execution_protocol_work_items",
                ] {
                    tx.execute(
                        &format!("DELETE FROM {table} WHERE agent_id = ?1"),
                        [child_id],
                    )?;
                }
                crate::runtime_db::transitions::persist_state_tx(tx, state)
            })
            .unwrap();
    };
    store(&legacy);
    let resolved = host
        .resolve_supervised_invocation(task, child_id, false)
        .await
        .unwrap();
    assert!(
        matches!(&resolved, ChildInvocationResolution::Ready(result)
            if result.status == TaskStatus::Completed
                && result.text == "repro child consumed command result"),
        "a legacy Replied root must resolve its exact historical wait: {resolved:?}"
    );
    let observation = host.supervised_invocation_observation(task).await.unwrap();
    assert_eq!(observation["resolution"], "ready");
    let steps = observation["steps"].as_array().unwrap();
    assert_eq!(steps.len(), execution.attempts.len());
    assert_eq!(steps[0]["attempt_id"], root.attempt_id);
    assert_eq!(steps[0]["outcome_kind"], "replied");
    let consumer_id = steps[0]["nested_results"][0]["consumer_attempt_id"]
        .as_str()
        .unwrap();
    assert_eq!(steps[1]["attempt_id"], successor.attempt_id);
    assert_eq!(steps.last().unwrap()["attempt_id"], consumer_id);
    assert!(!observation
        .to_string()
        .contains("repro child consumed command result"));
    if consumer_id != successor.attempt_id {
        for mismatch in [
            "predecessor",
            "identity",
            "binding",
            "generation",
            "source_revision",
            "source_message",
            "trust",
            "duplicate",
            "missing",
        ] {
            let mut changed = legacy.clone();
            let consumer = changed.attempts.get_mut(consumer_id).unwrap();
            match mismatch {
                "predecessor" => {
                    consumer.recovery_of_attempt_id = Some(root.attempt_id.clone())
                }
                "identity" => {
                    consumer.source.identity = ExecutionSourceIdentity::RuntimeRecovery {
                        recovery_id: "unrelated-recovery".into(),
                    }
                }
                "binding" => {
                    consumer.binding = ExecutionBinding::WorkItem {
                        work_item_id: "unrelated-owner".into(),
                    }
                }
                "generation" => consumer.source.generation = root.source.generation,
                "source_revision" => consumer.admitted_fences.source_revision = u64::MAX,
                "source_message" => {
                    consumer.source_message_id = Some("unrelated-result".into())
                }
                "trust" => {
                    consumer.provenance.trust =
                        crate::domain::execution_protocol::ExecutionTrust::ExternalEvidence
                }
                "duplicate" => {
                    let mut duplicate = consumer.clone();
                    duplicate.attempt_id = "ambiguous-recovery".into();
                    let mut outcome = changed.outcomes
                        [duplicate.terminal_outcome_id.as_ref().unwrap()]
                    .clone();
                    outcome.attempt_id = duplicate.attempt_id.clone();
                    outcome.outcome_id = "ambiguous-recovery-outcome".into();
                    duplicate.terminal_outcome_id = Some(outcome.outcome_id.clone());
                    changed.outcomes.insert(outcome.outcome_id.clone(), outcome);
                    changed
                        .attempts
                        .insert(duplicate.attempt_id.clone(), duplicate);
                }
                "missing" => {
                    let id = consumer.terminal_outcome_id.clone().unwrap();
                    changed.outcomes.remove(&id);
                    changed.attempts.remove(consumer_id);
                }
                _ => unreachable!(),
            }
            for historical in [true, false] {
                changed
                    .outcomes
                    .get_mut(root.terminal_outcome_id.as_ref().unwrap())
                    .unwrap()
                    .outcome = if historical {
                    ExecutionOutcome::Conversation(ConversationOutcome::Replied)
                } else {
                    execution.outcomes[root.terminal_outcome_id.as_ref().unwrap()]
                        .outcome
                        .clone()
                };
                store(&changed);
                let resolved = host
                    .resolve_supervised_invocation(task, child_id, false)
                    .await
                    .unwrap();
                assert!(
                    !matches!(resolved, ChildInvocationResolution::Ready(_)),
                    "{mismatch} must not authorize recovery (historical={historical}): {resolved:?}"
                );
            }
        }
        store(&legacy);
    }
    let store_wait = |wait: &WaitConditionRecord| {
        // Adversarial historical snapshots, not legal terminal-row updates.
        host.runtime_db()
            .transaction(|tx| {
                tx.execute(
                    "DELETE FROM wait_conditions WHERE wait_condition_id = ?1",
                    [&wait.id],
                )?;
                tx.execute(
                    "DELETE FROM conversation_source_revisions
                         WHERE source_kind = 'wait' AND source_id = ?1",
                    [&wait.id],
                )?;
                Ok(())
            })
            .unwrap();
        host.runtime_db().wait_conditions().upsert(wait).unwrap();
    };
    for mismatch in ["turn", "trigger", "task", "owner", "cancelled"] {
        let mut changed = wait.clone();
        match mismatch {
            "turn" => changed.turn_id = Some("unrelated-turn".into()),
            "trigger" => changed.trigger_message_id = Some("unrelated-result".into()),
            "task" => {
                changed.wake_sources = vec![WakeSource::TaskResult {
                    task_id: "unrelated-task".into(),
                }];
            }
            "owner" => changed.work_item_id = Some("unrelated-owner".into()),
            "cancelled" => changed.status = WaitConditionStatus::Cancelled,
            _ => unreachable!(),
        }
        store_wait(&changed);
        let resolved = host
            .resolve_supervised_invocation(task, child_id, false)
            .await
            .unwrap();
        assert!(
            !matches!(resolved, ChildInvocationResolution::Ready(_)),
            "{mismatch} must not authorize a legacy continuation"
        );
        store_wait(&wait);
    }
    for mismatch in [
        "trigger",
        "binding",
        "generation",
        "source_revision",
        "source_message",
        "trust",
        "duplicate",
    ] {
        let mut changed = legacy.clone();
        let candidate = changed.attempts.get_mut(&successor.attempt_id).unwrap();
        match mismatch {
            "trigger" => {
                let ExecutionSourceIdentity::TriggeredWait {
                    trigger_message_id, ..
                } = &mut candidate.source.identity
                else {
                    unreachable!()
                };
                *trigger_message_id = "unrelated-result".into();
            }
            "binding" => {
                candidate.binding = ExecutionBinding::WorkItem {
                    work_item_id: "unrelated-owner".into(),
                };
            }
            "generation" => candidate.source.generation = root.source.generation,
            "source_revision" => candidate.admitted_fences.source_revision = u64::MAX,
            "source_message" => candidate.source_message_id = Some("unrelated-result".into()),
            "trust" => {
                candidate.provenance.trust =
                    crate::domain::execution_protocol::ExecutionTrust::ExternalEvidence
            }
            "duplicate" => {
                let mut duplicate = candidate.clone();
                duplicate.attempt_id = "ambiguous-successor".into();
                let mut outcome =
                    changed.outcomes[duplicate.terminal_outcome_id.as_ref().unwrap()].clone();
                outcome.attempt_id = duplicate.attempt_id.clone();
                outcome.outcome_id = "ambiguous-successor-outcome".into();
                duplicate.terminal_outcome_id = Some(outcome.outcome_id.clone());
                changed.outcomes.insert(outcome.outcome_id.clone(), outcome);
                changed
                    .attempts
                    .insert(duplicate.attempt_id.clone(), duplicate);
            }
            _ => unreachable!(),
        }
        store(&changed);
        let resolved = host
            .resolve_supervised_invocation(task, child_id, false)
            .await
            .unwrap();
        assert!(
            !matches!(resolved, ChildInvocationResolution::Ready(_)),
            "{mismatch} must not authorize a legacy continuation"
        );
    }
    store(&legacy);
    let storage = host.agent_storage(child_id).unwrap();
    let parent_turn = host
        .invocation_turn_for_attempt(child_id, &legacy, root, |_| true)
        .unwrap()
        .unwrap();
    let nested = host
        .runtime_db()
        .tasks()
        .latest_for_agent(child_id, 20)
        .unwrap()
        .into_iter()
        .find(|task| {
            task.detail
                .as_ref()
                .and_then(|detail| detail["parent_turn_id"].as_str())
                == root.turn_id.as_deref()
        })
        .unwrap();
    let mut unstamped = legacy.clone();
    for attempt in unstamped.attempts.values_mut() {
        attempt.turn_id = None;
    }
    assert_eq!(
        host.invocation_task_result_continuation(
            &storage,
            &unstamped,
            &unstamped.attempts[&root.attempt_id],
            &parent_turn,
            &nested,
            host.runtime_db()
                .task_result_settlements()
                .latest_for_message(nested.parent_message_id.as_deref().unwrap())
                .unwrap()
                .as_ref(),
            &[],
        )
        .unwrap()
        .map(|attempt| &attempt.attempt_id),
        Some(&successor.attempt_id),
        "canonical assignment, not an optional Turn hint, binds a legacy result edge"
    );
    for candidate in [&legacy, &unstamped] {
        for mismatch in ["generation", "turn", "owner", "result", "task"] {
            let mut changed = nested.clone();
            match mismatch {
                "generation" => {
                    changed.detail.as_mut().unwrap()["rejoin_generation"] = json!(u64::MAX)
                }
                "turn" => {
                    changed.detail.as_mut().unwrap()["parent_turn_id"] = json!("unrelated")
                }
                "owner" => changed.work_item_id = Some("unrelated-owner".into()),
                "result" => changed.parent_message_id = Some("unrelated-result".into()),
                "task" => changed.id = "unrelated-task".into(),
                _ => unreachable!(),
            }
            assert!(
                host.invocation_task_result_continuation(
                    &storage,
                    candidate,
                    &candidate.attempts[&root.attempt_id],
                    &parent_turn,
                    &changed,
                    host.runtime_db()
                        .task_result_settlements()
                        .latest_for_message(nested.parent_message_id.as_deref().unwrap())
                        .unwrap()
                        .as_ref(),
                    &[],
                )
                .unwrap()
                .is_none(),
                "{mismatch} must not authorize a legacy task-result edge"
            );
        }
    }
    let turn = storage
        .read_turn_by_id(successor.turn_id.as_ref().unwrap())
        .unwrap()
        .unwrap();
    let mut changed = turn.clone();
    changed.input_message_ids.clear();
    changed.live_input_batches.clear();
    host.runtime_db().turn_records().upsert(&changed).unwrap();
    for candidate in [&legacy, &unstamped] {
        let continuation = host.invocation_task_result_continuation(
            &storage,
            candidate,
            &candidate.attempts[&root.attempt_id],
            &parent_turn,
            &nested,
            host.runtime_db()
                .task_result_settlements()
                .latest_for_message(nested.parent_message_id.as_deref().unwrap())
                .unwrap()
                .as_ref(),
            &[],
        );
        if consumer_id != successor.attempt_id {
            assert_eq!(
                continuation
                    .unwrap_err()
                    .downcast_ref::<ChildInvocationReason>(),
                Some(&ChildInvocationReason::SourceMismatch),
                "recovery without actual canonical source input must be rejected"
            );
        } else {
            assert_eq!(
                continuation
                    .unwrap_err()
                    .downcast_ref::<ChildInvocationReason>(),
                Some(&ChildInvocationReason::SourceMismatch),
                "recovery without actual canonical source input must be rejected"
            );
        }
    }
    host.runtime_db().turn_records().upsert(&turn).unwrap();
    store(execution);
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn recovered_actor_invocation_uses_its_original_terminal_not_later_child_output() {
    struct InvocationProvider {
        started: Notify,
        release: Notify,
        first: AtomicBool,
    }
    #[async_trait]
    impl AgentProvider for InvocationProvider {
        async fn complete_turn(
            &self,
            request: ProviderTurnRequest,
        ) -> anyhow::Result<ProviderTurnResponse> {
            let text = if !self.first.swap(true, Ordering::SeqCst) {
                self.started.notify_one();
                self.release.notified().await;
                "original invocation result"
            } else {
                "unrelated later result"
            };
            StubProvider::new(text).complete_turn(request).await
        }
    }

    for load_order in ["parent-first", "child-first", "child-unloaded"] {
        let home = tempdir().unwrap();
        write_test_model_config(home.path());
        let mut config = crate::test_env::load_fixture_config(home.path()).unwrap();
        config.user_home_dir = Some(home.path().to_path_buf());
        let provider = Arc::new(InvocationProvider {
            started: Notify::new(),
            release: Notify::new(),
            first: AtomicBool::new(false),
        });
        let host = RuntimeHost::new_with_provider(config.clone(), provider.clone()).unwrap();
        let parent = host.default_runtime().await.unwrap();
        let receipt = parent
            .agent_invocation_service()
            .invoke(InvokeAgentRequest {
                target: InvokeAgentTarget::NewSubagent {
                    template: None,
                    name: None,
                    workspace_mode: ChildAgentWorkspaceMode::Inherit,
                    model_resolution: Some(inherited_model_resolution("openai", "gpt-5.4")),
                },
                message: "finish this exact invocation".into(),
                authority_class: AuthorityClass::OperatorInstruction,
            })
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), provider.started.notified())
            .await
            .unwrap();
        let task_id = &receipt.task_handle.task_id;
        parent.abort_async_task_monitor_for_test(task_id).await;
        let original_task = parent
            .storage()
            .latest_task_record(task_id)
            .unwrap()
            .unwrap();
        assert_eq!(original_task.kind, TaskKind::ActorInvocation);
        assert!(matches!(
            original_task.recovery.as_ref(),
            Some(TaskRecoverySpec::AgentInvocation {
                created_new_subagent: true,
                lifecycle_disposition: crate::types::AgentLifecycleDisposition::Retain,
                ..
            })
        ));
        assert_eq!(
            original_task.target().unwrap().kind,
            crate::types::TaskTargetKind::ChildAgent
        );
        provider.release.notify_one();
        let child = host.get_or_create_agent(&receipt.agent_id).await.unwrap();
        let wait_for_turn = |turn_index| {
            let child = child.clone();
            async move {
                tokio::time::timeout(Duration::from_secs(5), async {
                    loop {
                        let state = child.agent_state().await.unwrap();
                        if state.last_turn_terminal.as_ref().is_some_and(|terminal| {
                            terminal.turn_index == turn_index && state.current_run_id.is_none()
                        }) {
                            return state.last_turn_terminal.unwrap();
                        }
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                })
                .await
                .expect("child must finish its admitted turn")
            }
        };
        let original_terminal = wait_for_turn(1).await;
        assert_eq!(
            original_terminal.last_assistant_message.as_deref(),
            Some("original invocation result")
        );
        child
            .enqueue(crate::types::MessageEnvelope::new(
                receipt.agent_id.clone(),
                crate::types::MessageKind::OperatorPrompt,
                crate::types::MessageOrigin::Operator {
                    actor_id: None,
                    actor_display_name: None,
                },
                AuthorityClass::OperatorInstruction,
                crate::types::Priority::Normal,
                crate::types::MessageBody::Text {
                    text: "independent later input".into(),
                },
            ))
            .await
            .unwrap();
        assert_eq!(
            wait_for_turn(2).await.last_assistant_message.as_deref(),
            Some("unrelated later result")
        );
        assert!(matches!(
            parent
                .storage()
                .latest_task_record(task_id)
                .unwrap()
                .unwrap()
                .status,
            TaskStatus::Queued | TaskStatus::Running
        ));
        host.shutdown().await.unwrap();
        drop(host);

        let restarted =
            RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("must not rerun")))
                .unwrap();
        if load_order == "child-first" {
            restarted
                .get_or_create_agent(&receipt.agent_id)
                .await
                .unwrap();
        }
        let parent = restarted.default_runtime().await.unwrap();
        if load_order == "parent-first" {
            restarted
                .get_or_create_agent(&receipt.agent_id)
                .await
                .unwrap();
        }
        let terminal = wait_for_terminal_task(&parent, task_id).await;
        assert_eq!(terminal.status, TaskStatus::Completed);
        let output = parent.task_output(task_id, false, 0).await.unwrap();
        assert!(
            output
                .task
                .output_preview
                .contains("original invocation result"),
            "{output:?}"
        );
        assert!(!output
            .task
            .output_preview
            .contains("unrelated later result"));
        assert!(!output.task.output_preview.contains("must not rerun"));
        let identity = restarted
            .agent_identity_record(&receipt.agent_id)
            .unwrap()
            .unwrap();
        assert_eq!(identity.status, AgentRegistryStatus::Active);
        assert_eq!(
            identity.incarnation,
            original_task.target().unwrap().incarnation.unwrap()
        );
        assert_eq!(
            restarted
                .agent_storage(&receipt.agent_id)
                .unwrap()
                .read_agent()
                .unwrap()
                .unwrap()
                .turn_index,
            2,
            "{load_order}: recovery must not execute another child turn"
        );
        restarted.shutdown().await.unwrap();
    }
}
