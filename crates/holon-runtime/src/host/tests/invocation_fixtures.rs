fn inherited_model_resolution(provider: &str, model: &str) -> AgentModelResolution {
    AgentModelResolution {
        requested: None,
        resolved_provider: provider.to_string(),
        resolved_model: model.to_string(),
        resolved_parameters: None,
        resolution_status: AgentModelResolutionStatus::Inherited,
        policy_notes: Vec::new(),
    }
}

fn test_child_supervision_task(agent_id: &str, task_id: &str) -> TaskRecord {
    let now = chrono::Utc::now();
    TaskRecord {
        id: task_id.to_string(),
        agent_id: agent_id.to_string(),
        kind: crate::types::TaskKind::ChildAgentTask,
        status: TaskStatus::Running,
        created_at: now,
        updated_at: now,
        parent_message_id: None,
        work_item_id: None,
        summary: None,
        detail: None,
        recovery: None,
    }
}

async fn wait_for_terminal_task(runtime: &RuntimeHandle, task_id: &str) -> TaskRecord {
    for _ in 0..100 {
        let task = runtime
            .storage()
            .latest_task_record(task_id)
            .unwrap()
            .expect("task should remain persisted");
        if matches!(
            task.status,
            TaskStatus::Completed | TaskStatus::Failed | TaskStatus::Cancelled
        ) {
            return task;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for task {task_id} to become terminal");
}

async fn wait_for_agent_inputs_settled(runtime: &RuntimeHandle) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let state = runtime.agent_state().await.unwrap();
            let entries = runtime.storage().latest_queue_entries().unwrap();
            if state.current_run_id.is_none()
                && entries.iter().all(|entry| {
                    !matches!(
                        entry.status,
                        QueueEntryStatus::Queued
                            | QueueEntryStatus::Dequeued
                            | QueueEntryStatus::Interrupted
                    )
                })
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("target inputs must settle before sending an out-of-turn report");
}

async fn send_agent_message(
    runtime: &RuntimeHandle,
    target_agent_id: &str,
    idempotency_key: &str,
    text: &str,
) -> crate::types::AgentMessageDeliveryReceipt {
    runtime
        .agent_messaging_service()
        .send(
            AgentMessageSendRequest {
                target_agent_id: target_agent_id.to_string(),
                content: MessageBody::Text {
                    text: text.to_string(),
                },
                client_idempotency_key: idempotency_key.to_string(),
                correlation_id: None,
                causation_id: None,
                requested_priority: Some(Priority::Normal),
                forward: false,
                reply_context_id: None,
            },
            AuthorityClass::RuntimeInstruction,
        )
        .await
        .unwrap()
}

async fn invoke_new_subagent(
    runtime: &RuntimeHandle,
    message: String,
    authority_class: AuthorityClass,
    template: Option<String>,
    model_request: Option<crate::types::AgentModelRequest>,
) -> anyhow::Result<crate::types::AgentInvocationReceipt> {
    let model_resolution = runtime
        .resolve_agent_model_request("InvokeAgent", model_request)
        .await?;
    runtime
        .agent_invocation_service()
        .invoke(InvokeAgentRequest {
            target: InvokeAgentTarget::NewSubagent {
                template,
                name: None,
                workspace_mode: ChildAgentWorkspaceMode::Inherit,
                model_resolution: Some(model_resolution),
            },
            message,
            authority_class,
        })
        .await
}

struct BlockingProvider {
    started: Arc<Notify>,
}

struct AbortObserved(Arc<AtomicBool>);

impl Drop for AbortObserved {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

#[async_trait]
impl AgentProvider for BlockingProvider {
    async fn complete_turn(
        &self,
        _request: ProviderTurnRequest,
    ) -> anyhow::Result<ProviderTurnResponse> {
        self.started.notify_waiters();
        std::future::pending::<anyhow::Result<ProviderTurnResponse>>().await
    }
}

fn provider_test_config(anthropic_token: Option<&str>) -> ProviderConfigFixture {
    let home = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let home_path = home.path().to_path_buf();
    let workspace_path = workspace.path().to_path_buf();
    let config = AppConfig {
        default_agent_id: "default".into(),
        default_agent_explicitly_configured: false,
        http_addr: "127.0.0.1:0".into(),
        callback_base_url: "http://127.0.0.1:0".into(),
        user_home_dir: None,
        home_dir: home_path.clone(),
        data_dir: home_path.clone(),
        socket_path: home_path.join("run").join("holon.sock"),
        workspace_dir: workspace_path,
        context_window_messages: 8,
        context_window_briefs: 8,
        compaction_trigger_messages: 10,
        compaction_keep_recent_messages: 4,
        prompt_budget_estimated_tokens: 4096,
        compaction_trigger_estimated_tokens: 2048,
        compaction_keep_recent_estimated_tokens: 768,
        recent_episode_candidates: 12,
        max_relevant_episodes: 3,
        control_token: Some("secret".into()),
        control_auth_mode: ControlAuthMode::Auto,
        auth: Default::default(),
        api_cors: Default::default(),
        api_projection: Default::default(),
        local_apps: Default::default(),
        config_file_path: home_path.join("config.json"),
        stored_config: Default::default(),
        default_model: ModelRouteRef::parse_compatible("anthropic/claude-sonnet-5").unwrap(),
        fallback_models: Vec::new(),
        vision_model: None,
        image_generation_model: None,
        vision_candidate_models: Vec::new(),
        runtime_max_output_tokens: 8192,
        default_tool_output_tokens: crate::tool::helpers::DEFAULT_TOOL_OUTPUT_TOKENS as u32,
        max_tool_output_tokens: crate::tool::helpers::MAX_TOOL_OUTPUT_TOKENS as u32,
        command_task_output_retention_bytes: 8 * 1024 * 1024,
        command_task_output_quota_bytes: 64 * 1024 * 1024,
        daemon_disk_monitor: Default::default(),
        disable_provider_fallback: false,
        tui_alternate_screen: crate::config::AltScreenMode::Auto,
        validated_model_overrides: std::collections::HashMap::new(),
        validated_unknown_model_fallback: None,
        model_discovery_cache: Default::default(),
        providers: provider_registry_for_tests(
            None,
            anthropic_token,
            PathBuf::from("/tmp/missing-codex-home"),
        ),
        web_config: crate::web::WebConfig::default(),
    };
    ProviderConfigFixture {
        _home: home,
        _workspace: workspace,
        config,
    }
}

async fn wait_for_brief_count(runtime: &RuntimeHandle, expected: usize) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if runtime.storage().read_recent_briefs(16).unwrap().len() >= expected {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {expected} briefs"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}
