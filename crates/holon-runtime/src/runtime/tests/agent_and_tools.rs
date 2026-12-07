use super::super::*;
use super::support::*;
use crate::tool::ToolSpec;

struct FreeformPromptProvider;

#[async_trait]
impl AgentProvider for FreeformPromptProvider {
    async fn complete_turn(&self, _request: ProviderTurnRequest) -> Result<ProviderTurnResponse> {
        Ok(ProviderTurnResponse {
            normalized_token_usage: None,
            material: Default::default(),
            blocks: vec![ModelBlock::Text {
                text: "done".into(),
            }],
            stop_reason: Some("stop".into()),
            input_tokens: 0,
            output_tokens: 0,
            cache_usage: None,
            provider_message_id: None,
            provider_request_id: None,
            request_diagnostics: None,
        })
    }

    fn supports_freeform_grammar_tools(&self) -> bool {
        true
    }
}

struct FilteredPromptProvider {
    projections: std::sync::atomic::AtomicUsize,
}

#[async_trait]
impl AgentProvider for FilteredPromptProvider {
    async fn complete_turn(&self, request: ProviderTurnRequest) -> Result<ProviderTurnResponse> {
        StubProvider::new("done").complete_turn(request).await
    }

    fn prompt_tool_specs(&self, tools: &[ToolSpec]) -> Vec<ToolSpec> {
        self.projections.fetch_add(1, Ordering::SeqCst);
        tools
            .iter()
            .filter(|tool| tool.name == "GetAgent")
            .cloned()
            .collect()
    }
}

#[tokio::test]
async fn provider_tool_selection_projects_once_for_prompt_capture_and_continuations() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let provider = Arc::new(FilteredPromptProvider {
        projections: std::sync::atomic::AtomicUsize::new(0),
    });
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        provider.clone(),
        "default".into(),
        context_config(),
    )
    .unwrap();

    let (_, tools, _, _, _) = runtime.provider_tool_selection().await.unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].name, "GetAgent");
    assert_eq!(provider.projections.load(Ordering::SeqCst), 1);

    runtime
        .preview_prompt(
            "inspect this agent".into(),
            AuthorityClass::OperatorInstruction,
        )
        .await
        .unwrap();
    assert_eq!(provider.projections.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn attached_workspace_inheritance_preserves_execution_boundary() {
    let parent_home = tempdir().unwrap();
    let parent_workspace = tempdir().unwrap();
    let parent = RuntimeHandle::new(
        "default",
        parent_home.path().to_path_buf(),
        parent_workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("done")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    {
        let mut guard = parent.inner.agent.lock().await;
        guard.state.attached_workspaces = vec![
            crate::types::agent_home_workspace_id("default"),
            "repo-a".into(),
        ];
        guard.state.active_workspace_entry = Some(ActiveWorkspaceEntry {
            workspace_id: "repo-a".into(),
            workspace_anchor: parent_workspace.path().to_path_buf(),
            execution_root_id: "repo-a:canonical".into(),
            execution_root: parent_workspace.path().to_path_buf(),
            cwd: parent_workspace.path().to_path_buf(),
            projection_kind: WorkspaceProjectionKind::CanonicalRoot,
            projection_metadata: None,
            occupancy_id: None,
            access_mode: WorkspaceAccessMode::SharedRead,
        });
        guard.state.execution_profile.process_execution_exposed = false;
        guard.state.model_override = Some(
            crate::config::ModelRouteRef::parse_compatible("anthropic/claude-haiku-4-5").unwrap(),
        );
        guard.persist_state(&parent.inner.storage).unwrap();
    }
    let parent_state = parent.agent_state().await.unwrap();

    let child_home = tempdir().unwrap();
    let child_workspace = tempdir().unwrap();
    let child = RuntimeHandle::new(
        "release-bot",
        child_home.path().to_path_buf(),
        child_workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("done")),
        "default".into(),
        context_config(),
    )
    .unwrap();

    child
        .inherit_attached_workspaces_from_parent_state(&parent_state)
        .await
        .unwrap();
    let child_state = child.agent_state().await.unwrap();

    assert_eq!(
        child_state.attached_workspaces,
        vec![
            crate::types::agent_home_workspace_id("release-bot"),
            "repo-a".to_string()
        ]
    );
    assert!(child_state.active_workspace_entry.is_none());
    assert!(child_state.worktree_session.is_none());
    assert_eq!(
        child_state.execution_profile,
        parent_state.execution_profile
    );
    assert_eq!(child_state.model_override, parent_state.model_override);
}

#[tokio::test]
async fn agent_summary_reports_agents_md_sources_without_content() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let agent_agents_md = dir.path().join("AGENTS.md");
    let workspace_claude_md = workspace.path().join("CLAUDE.md");
    std::fs::write(&agent_agents_md, "agent-only secret").unwrap();
    std::fs::write(&workspace_claude_md, "workspace-only secret").unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("done")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    isolate_test_user_home(&runtime);

    let summary = runtime.agent_summary().await.unwrap();
    assert_eq!(
        summary
            .loaded_agents_md
            .agent_source
            .as_ref()
            .map(|source| source.path.clone()),
        Some(agent_agents_md)
    );
    assert_eq!(
        summary
            .loaded_agents_md
            .workspace_source
            .as_ref()
            .map(|source| source.path.clone()),
        Some(workspace_claude_md)
    );

    let json = serde_json::to_value(&summary).unwrap();
    assert!(json["loaded_agents_md"]["agent_source"]["content"].is_null());
    assert!(json["loaded_agents_md"]["workspace_source"]["content"].is_null());

    let mut legacy_json = json;
    legacy_json
        .as_object_mut()
        .expect("agent summary should serialize as object")
        .remove("lifecycle");
    let decoded: AgentSummary = serde_json::from_value(legacy_json).unwrap();
    assert_eq!(
        decoded.lifecycle,
        crate::types::AgentLifecycleHint::default()
    );
}

#[tokio::test]
async fn loaded_agents_md_uses_active_workspace_entry_anchor_without_legacy_anchor() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let worktree = tempdir().unwrap();
    let workspace_agents_md = workspace.path().join("AGENTS.md");
    std::fs::write(&workspace_agents_md, "workspace rules").unwrap();

    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("done")),
        "default".into(),
        context_config(),
    )
    .unwrap();

    {
        let mut guard = runtime.inner.agent.lock().await;
        guard.state.active_workspace_entry = Some(ActiveWorkspaceEntry {
            workspace_id: "workspace-1".into(),
            workspace_anchor: workspace.path().to_path_buf(),
            execution_root_id: RuntimeHandle::build_execution_root_id(
                "workspace-1",
                WorkspaceProjectionKind::GitWorktreeRoot,
                worktree.path(),
            )
            .unwrap(),
            execution_root: worktree.path().to_path_buf(),
            projection_kind: WorkspaceProjectionKind::GitWorktreeRoot,
            access_mode: WorkspaceAccessMode::ExclusiveWrite,
            cwd: worktree.path().to_path_buf(),
            occupancy_id: None,
            projection_metadata: None,
        });
        guard.persist_state(&runtime.inner.storage).unwrap();
    }

    let loaded = runtime.loaded_agents_md().await.unwrap();
    assert_eq!(
        loaded
            .workspace_source
            .as_ref()
            .map(|source| source.path.clone()),
        Some(workspace_agents_md)
    );
}

#[tokio::test]
async fn detached_agent_does_not_load_workspace_agents_md() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    std::fs::write(workspace.path().join("AGENTS.md"), "workspace rules").unwrap();

    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        InitialWorkspaceBinding::Detached,
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("done")),
        "default".into(),
        context_config(),
    )
    .unwrap();

    let loaded = runtime.loaded_agents_md().await.unwrap();
    assert!(loaded.workspace_source.is_none());
    assert_eq!(
        loaded.workspace_status,
        crate::types::AgentsMdLoadStatus::NotFound
    );
}

#[tokio::test]
async fn detached_agent_home_guidance_is_deduplicated_in_summary_and_preview() {
    let home = tempdir().unwrap();
    let path = home.path().join("AGENTS.md");
    let marker = "detached-agent-unique-guidance-3889";
    std::fs::write(&path, marker).unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        home.path().to_path_buf(),
        InitialWorkspaceBinding::Detached,
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("done")),
        "default".into(),
        context_config(),
    )
    .unwrap();

    let summary = runtime.agent_summary().await.unwrap();
    let loaded = &summary.loaded_agents_md;
    assert_eq!(loaded.agent_source.as_ref().unwrap().path, path);
    assert_eq!(
        loaded.agent_status,
        crate::types::AgentsMdLoadStatus::Loaded
    );
    assert!(loaded.workspace_source.is_none());
    assert_eq!(
        loaded.workspace_status,
        crate::types::AgentsMdLoadStatus::DuplicateOfAgentScope
    );
    assert!(!serde_json::to_string(&summary).unwrap().contains(marker));

    let preview = runtime
        .preview_prompt(
            "inspect guidance".into(),
            AuthorityClass::OperatorInstruction,
        )
        .await
        .unwrap();
    assert_eq!(
        crate::types::LoadedAgentsMdView::from(&*preview.loaded_agents_md),
        *loaded
    );
    assert_eq!(preview.rendered_system_prompt.matches(marker).count(), 1);
    assert!(preview
        .system_sections
        .iter()
        .any(|s| s.name == "agent_agents_md"));
    assert!(!preview
        .system_sections
        .iter()
        .any(|s| s.name == "workspace_agents_md"));
    assert!(preview.render_dump().contains("duplicate of agent scope"));
}

#[tokio::test]
async fn preview_prompt_lowers_apply_patch_contract_for_json_tool_providers() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("done")),
        "default".into(),
        context_config(),
    )
    .unwrap();

    let preview = runtime
        .preview_prompt("edit a file".into(), AuthorityClass::OperatorInstruction)
        .await
        .unwrap();

    assert!(preview
        .rendered_system_prompt
        .contains("Current ApplyPatch surface is a JSON/function tool"));
    assert!(!preview
        .rendered_system_prompt
        .contains("Current ApplyPatch surface is Codex DSL freeform"));
    assert!(!preview.rendered_system_prompt.contains("*** Begin Patch"));
    assert!(!preview.rendered_system_prompt.contains("*** End Patch"));
}

#[tokio::test]
async fn preview_prompt_keeps_json_apply_patch_for_generic_lineage_even_when_provider_supports_freeform(
) {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(FreeformPromptProvider),
        "default".into(),
        context_config(),
    )
    .unwrap();

    let preview = runtime
        .preview_prompt("edit a file".into(), AuthorityClass::OperatorInstruction)
        .await
        .unwrap();

    assert!(preview
        .rendered_system_prompt
        .contains("Current ApplyPatch surface is a JSON/function tool"));
    assert!(!preview
        .rendered_system_prompt
        .contains("Current ApplyPatch surface is Codex DSL freeform"));
}

#[tokio::test]
async fn preview_prompt_uses_codex_apply_patch_surface_even_when_prompt_tools_are_lowered() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("done")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    {
        let mut guard = runtime.begin_mutation().await.unwrap();
        guard.state.model_override = Some(
            crate::config::ModelRouteRef::parse_compatible("openai-codex/gpt-5.3-codex-spark")
                .unwrap(),
        );
        guard.persist_state(&runtime.inner.storage).await.unwrap();
    }

    let preview = runtime
        .preview_prompt("edit a file".into(), AuthorityClass::OperatorInstruction)
        .await
        .unwrap();

    assert!(preview
        .rendered_system_prompt
        .contains("Current ApplyPatch surface is Codex DSL freeform"));
    assert!(preview
        .rendered_system_prompt
        .contains("send raw `*** Begin Patch` / `*** End Patch` text directly"));
    assert!(preview
        .rendered_system_prompt
        .contains("Use Codex DSL file hunks"));
    assert!(!preview
        .rendered_system_prompt
        .contains("Current ApplyPatch surface is a JSON/function tool"));
    assert!(!preview
        .rendered_system_prompt
        .contains("Do not put old/new prose text"));
}

#[tokio::test]
async fn filtered_tool_specs_keep_exec_command_visible_when_process_execution_disabled() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("done")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    {
        let mut guard = runtime.inner.agent.lock().await;
        guard.state.execution_profile.process_execution_exposed = false;
        guard.persist_state(&runtime.inner.storage).unwrap();
    }
    let tools = runtime.filtered_tool_specs().await.unwrap();

    assert!(tools.iter().any(|tool| tool.name == "ExecCommand"));
}

#[tokio::test]
async fn filtered_tool_specs_expose_x_search_only_after_xai_activation() {
    let (home, _host, runtime) = host_backed_test_runtime().await;
    assert!(!runtime
        .filtered_tool_specs()
        .await
        .unwrap()
        .iter()
        .any(|tool| tool.name == crate::tool::names::X_SEARCH));

    let mut config = AppConfig::load_with_home(Some(home.path().to_path_buf())).unwrap();
    config.user_home_dir = None;
    config
        .providers
        .get_mut(&crate::config::ProviderId::openai())
        .unwrap()
        .credential = Some("openai-key".into());
    let mut xai = config
        .providers
        .get(&crate::config::ProviderId::openai())
        .unwrap()
        .clone();
    let xai_id = crate::config::ProviderId::parse("xai").unwrap();
    xai.id = xai_id.clone();
    xai.route_provider = xai_id.clone();
    xai.base_url = "https://api.x.ai/v1".into();
    xai.credential = Some("xai-key".into());
    xai.builtin_web_search = None;
    config.providers.insert(xai_id, xai);
    runtime.reload_config(&config).await.unwrap();

    assert!(runtime
        .filtered_tool_specs()
        .await
        .unwrap()
        .iter()
        .any(|tool| tool.name == crate::tool::names::X_SEARCH));
}

#[tokio::test]
async fn filtered_tool_specs_do_not_expose_worktree_discard() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("done")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    {
        let mut guard = runtime.inner.agent.lock().await;
        guard.state.execution_profile.supports_managed_worktrees = false;
        guard.persist_state(&runtime.inner.storage).unwrap();
    }
    let tools = runtime.filtered_tool_specs().await.unwrap();

    assert!(!tools.iter().any(|tool| tool.name == "WorktreeTaskDiscard"));
}

#[tokio::test]
async fn filtered_tool_specs_expose_no_public_task_creation_tool() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("done")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let tools = runtime.filtered_tool_specs().await.unwrap();

    assert!(!tools.iter().any(|tool| tool.name == "CreateTask"));
}

#[tokio::test]
async fn filtered_tool_specs_hide_notify_operator_for_normal_agents() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("done")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let tools = runtime.filtered_tool_specs().await.unwrap();
    assert!(!tools.iter().any(|tool| tool.name == "NotifyOperator"));
}

#[tokio::test]
async fn filtered_tool_specs_keep_agent_tools_visible_without_host_bridge() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("done")),
        "default".into(),
        context_config(),
    )
    .unwrap();

    let tools = runtime.filtered_tool_specs().await.unwrap();

    assert!(tools.iter().any(|tool| tool.name == "CreateAgent"));
    assert!(tools.iter().any(|tool| tool.name == "InvokeAgent"));
    assert!(tools.iter().any(|tool| tool.name == "SendAgentMessage"));
    assert!(!tools.iter().any(|tool| tool.name == "SpawnAgent"));
}

#[tokio::test]
async fn filtered_tool_specs_hide_agent_creation_family_when_canonical_policy_denies() {
    let (_home, host, runtime) = host_backed_test_runtime().await;
    let mut policy = runtime.agent_capability_policy().await.unwrap().unwrap();
    policy.revision += 1;
    policy.rules.push(crate::types::AgentCapabilityPolicyRule {
        family: crate::types::AgentCapabilityFamily::AgentCreation,
        effect: crate::types::AgentPolicyEffect::Deny,
    });
    host.runtime_db()
        .agent_canonical_relations()
        .upsert_capability_policy(&policy)
        .unwrap();
    let tools = runtime.filtered_tool_specs().await.unwrap();

    assert!(!tools.iter().any(|tool| tool.name == "CreateAgent"));
    assert!(!tools.iter().any(|tool| tool.name == "InvokeAgent"));
    assert!(tools.iter().any(|tool| tool.name == "SendAgentMessage"));
    assert!(!tools.iter().any(|tool| tool.name == "SpawnAgent"));
}

#[tokio::test]
async fn web_search_provider_discovery_shares_visibility_and_admission() {
    let (_home, host, runtime) = host_backed_test_runtime().await;
    let mut policy = runtime.agent_capability_policy().await.unwrap().unwrap();
    let agent_id = runtime.agent_id().await.unwrap();
    let execute = |name: &str, input| {
        let call = crate::tool::ToolCall {
            id: "web-provider-discovery-test".into(),
            name: name.into(),
            input,
        };
        let runtime = &runtime;
        let agent_id = &agent_id;
        async move {
            runtime
                .inner
                .tools
                .execute(
                    runtime,
                    agent_id,
                    &AuthorityClass::OperatorInstruction,
                    &call,
                )
                .await
        }
    };

    for (enabled, expected) in [
        (
            true,
            serde_json::json!({"providers":[
                {"provider_id":"duckduckgo","source":"builtin"},
                {"provider_id":"fixture","source":"configured"},
            ]}),
        ),
        (false, serde_json::json!({"providers":[]})),
    ] {
        let mut snapshot = (*runtime.inner.config_snapshot.load_full()).clone();
        snapshot.web_config.search.enabled = enabled;
        snapshot.web_config.providers.clear();
        snapshot.web_config.providers.insert(
            "fixture".into(),
            holon_web_retrieval::WebProviderConfig {
                kind: holon_web_retrieval::WebProviderKind::Brave,
                base_url: Some("http://127.0.0.1:1/non-public-endpoint".into()),
                engine_id: None,
                api_key: "fixture-only-key".into(),
                command: None,
                output: None,
                limits: Default::default(),
                model_route: None,
            },
        );
        runtime.inner.config_snapshot.store(Arc::new(snapshot));
        let (result, _) = execute("ListWebSearchProviders", serde_json::json!({}))
            .await
            .unwrap();
        let mut payload = result.envelope.result.unwrap();
        // The runtime adds this receipt field to tool results.
        payload.as_object_mut().unwrap().remove("output_ref");
        assert_eq!(payload, expected);
    }
    let bad_input = execute(
        "ListWebSearchProviders",
        serde_json::json!({"provider":"duckduckgo"}),
    )
    .await
    .unwrap_err();
    assert_eq!(
        crate::runtime_error::describe_runtime_error(&bad_input).code,
        "invalid_tool_input"
    );

    let mut snapshot = (*runtime.inner.config_snapshot.load_full()).clone();
    snapshot.web_config.search.enabled = true;
    runtime.inner.config_snapshot.store(Arc::new(snapshot));
    policy.revision += 1;
    policy.rules.push(crate::types::AgentCapabilityPolicyRule {
        family: crate::types::AgentCapabilityFamily::Web,
        effect: crate::types::AgentPolicyEffect::Deny,
    });
    host.runtime_db()
        .agent_canonical_relations()
        .upsert_capability_policy(&policy)
        .unwrap();
    let tools = runtime.filtered_tool_specs().await.unwrap();
    for name in ["WebSearch", "ListWebSearchProviders"] {
        assert!(!tools.iter().any(|tool| tool.name == name));
        let error = execute(name, serde_json::json!({})).await.unwrap_err();
        assert_eq!(
            crate::runtime_error::describe_runtime_error(&error).code,
            "agent_capability_not_allowed"
        );
    }
}

#[tokio::test]
async fn web_fetch_provider_discovery_shares_visibility_and_admission() {
    let (_home, host, runtime) = host_backed_test_runtime().await;
    let mut policy = runtime.agent_capability_policy().await.unwrap().unwrap();
    let agent_id = runtime.agent_id().await.unwrap();
    let execute = |name: &str, input| {
        let call = crate::tool::ToolCall {
            id: "web-fetch-provider-discovery-test".into(),
            name: name.into(),
            input,
        };
        let runtime = &runtime;
        let agent_id = &agent_id;
        async move {
            runtime
                .inner
                .tools
                .execute(
                    runtime,
                    agent_id,
                    &AuthorityClass::OperatorInstruction,
                    &call,
                )
                .await
        }
    };

    for (enabled, expected) in [
        (
            true,
            serde_json::json!({"providers":[
                {"provider_id":null,"kind":"local_http","extract_modes":["auto","text","raw"]},
                {"provider_id":"fixture","kind":"deepseek","extract_modes":["auto"]},
            ]}),
        ),
        (false, serde_json::json!({"providers":[]})),
    ] {
        let mut snapshot = (*runtime.inner.config_snapshot.load_full()).clone();
        snapshot.web_config.fetch.enabled = enabled;
        snapshot.web_config.providers.clear();
        snapshot.web_config.providers.insert(
            "fixture".into(),
            holon_web_retrieval::WebProviderConfig {
                kind: holon_web_retrieval::WebProviderKind::DeepSeek,
                base_url: None,
                engine_id: None,
                api_key: "fixture-only-key".into(),
                command: None,
                output: None,
                limits: Default::default(),
                model_route: None,
            },
        );
        runtime.inner.config_snapshot.store(Arc::new(snapshot));
        let (result, _) = execute("ListWebFetchProviders", serde_json::json!({}))
            .await
            .unwrap();
        let mut payload = result.envelope.result.unwrap();
        // The runtime adds this receipt field to tool results.
        payload.as_object_mut().unwrap().remove("output_ref");
        assert_eq!(payload, expected);
    }
    let bad_input = execute(
        "ListWebFetchProviders",
        serde_json::json!({"provider":"fixture"}),
    )
    .await
    .unwrap_err();
    assert_eq!(
        crate::runtime_error::describe_runtime_error(&bad_input).code,
        "invalid_tool_input"
    );

    let mut snapshot = (*runtime.inner.config_snapshot.load_full()).clone();
    snapshot.web_config.fetch.enabled = true;
    runtime.inner.config_snapshot.store(Arc::new(snapshot));
    policy.revision += 1;
    policy.rules.push(crate::types::AgentCapabilityPolicyRule {
        family: crate::types::AgentCapabilityFamily::Web,
        effect: crate::types::AgentPolicyEffect::Deny,
    });
    host.runtime_db()
        .agent_canonical_relations()
        .upsert_capability_policy(&policy)
        .unwrap();
    let tools = runtime.filtered_tool_specs().await.unwrap();
    for name in ["WebFetch", "ListWebFetchProviders"] {
        assert!(!tools.iter().any(|tool| tool.name == name));
        let error = execute(name, serde_json::json!({})).await.unwrap_err();
        assert_eq!(
            crate::runtime_error::describe_runtime_error(&error).code,
            "agent_capability_not_allowed"
        );
    }
}

#[tokio::test]
async fn filtered_tool_specs_keep_local_environment_visible_when_authority_expanding_denied() {
    let (_home, host, runtime) = host_backed_test_runtime().await;
    let mut policy = runtime.agent_capability_policy().await.unwrap().unwrap();
    policy.revision += 1;
    policy.rules.push(crate::types::AgentCapabilityPolicyRule {
        family: crate::types::AgentCapabilityFamily::AuthorityExpanding,
        effect: crate::types::AgentPolicyEffect::Deny,
    });
    host.runtime_db()
        .agent_canonical_relations()
        .upsert_capability_policy(&policy)
        .unwrap();

    let tools = runtime.filtered_tool_specs().await.unwrap();

    assert!(tools.iter().any(|tool| tool.name == "SwitchWorkspace"));
    assert!(tools.iter().any(|tool| tool.name == "CreateWorktree"));
    assert!(tools.iter().any(|tool| tool.name == "RemoveWorktree"));
    assert!(!tools.iter().any(|tool| tool.name == "UseWorkspace"));
    assert!(!tools.iter().any(|tool| tool.name == "EnterWorkspace"));
    assert!(!tools.iter().any(|tool| tool.name == "ExitWorkspace"));
}

#[tokio::test]
async fn filtered_tool_specs_keep_agent_creation_family_for_public_named_agent() {
    let (_home, _host, runtime) = host_backed_test_runtime().await;
    let tools = runtime.filtered_tool_specs().await.unwrap();

    assert!(tools.iter().any(|tool| tool.name == "CreateAgent"));
    assert!(tools.iter().any(|tool| tool.name == "InvokeAgent"));
    assert!(tools.iter().any(|tool| tool.name == "SendAgentMessage"));
    assert!(!tools.iter().any(|tool| tool.name == "SpawnAgent"));
    assert!(tools.iter().any(|tool| tool.name == "SwitchWorkspace"));
    assert!(tools.iter().any(|tool| tool.name == "AttachWorkspace"));
    assert!(!tools.iter().any(|tool| tool.name == "UseWorkspace"));
    assert!(!tools.iter().any(|tool| tool.name == "EnterWorkspace"));
    assert!(!tools.iter().any(|tool| tool.name == "ExitWorkspace"));
}

#[tokio::test]
async fn canonical_capability_policy_agrees_across_provider_preview_and_dispatch() {
    use crate::types::{AgentCapabilityFamily, AgentCapabilityPolicyRule, AgentPolicyEffect};

    for (preset, effect) in [
        (AgentProfilePreset::PublicNamed, AgentPolicyEffect::Deny),
        (AgentProfilePreset::PrivateChild, AgentPolicyEffect::Allow),
        (AgentProfilePreset::PrivateChild, AgentPolicyEffect::Deny),
    ] {
        let home = tempdir().unwrap();
        std::fs::write(
            home.path().join("config.json"),
            r#"{"model":{"default":"openai/gpt-5.4"}}"#,
        )
        .unwrap();
        let mut config = AppConfig::load_with_home(Some(home.path().to_path_buf())).unwrap();
        config.user_home_dir = None;
        let provider = Arc::new(ToolCaptureProvider {
            requests: Mutex::new(Vec::new()),
        });
        let host = RuntimeHost::new_with_provider(config, provider.clone()).unwrap();
        let mut identity = host.ensure_default_agent_identity().unwrap();
        let agent_id = identity.agent_id.clone();
        // Deliberately disagree with the legacy preset in the first two cases.
        identity.profile_preset = Some(preset);
        identity.revision += 1;
        host.runtime_db()
            .agent_identities()
            .upsert(&identity)
            .unwrap();
        host.cache_agent_identity(&identity).unwrap();
        let mut policy = host
            .runtime_db()
            .agent_canonical_relations()
            .latest(&agent_id)
            .unwrap()
            .and_then(|relations| relations.capability_policy)
            .unwrap();
        policy.revision += 1;
        // Unspecified families remain denied; no preset rules may fill them in.
        policy.rules = vec![
            AgentCapabilityPolicyRule {
                family: AgentCapabilityFamily::AgentCreation,
                effect,
            },
            AgentCapabilityPolicyRule {
                family: AgentCapabilityFamily::LocalEnvironment,
                effect: AgentPolicyEffect::Deny,
            },
        ];
        host.runtime_db()
            .agent_canonical_relations()
            .upsert_capability_policy(&policy)
            .unwrap();
        let runtime = host
            .default_runtime_bootstrapped_observed(None)
            .await
            .unwrap();
        assert_eq!(
            runtime.agent_identity_view().await.unwrap().profile_preset,
            preset
        );
        let allowed = effect == AgentPolicyEffect::Allow;

        let (_, tools, _, _, _) = runtime.provider_tool_selection().await.unwrap();
        assert_eq!(tools.iter().any(|tool| tool.name == "CreateAgent"), allowed);
        assert_eq!(tools.iter().any(|tool| tool.name == "InvokeAgent"), allowed);
        assert!(!tools.iter().any(|tool| tool.name == "GetAgent"));
        assert!(!tools.iter().any(|tool| tool.name == "RemoveWorktree"));
        for preview in [
            runtime
                .preview_prompt("inspect tools".into(), AuthorityClass::OperatorInstruction)
                .await
                .unwrap(),
            host.preview_agent_prompt(
                &agent_id,
                "inspect tools".into(),
                AuthorityClass::OperatorInstruction,
            )
            .await
            .unwrap(),
        ] {
            assert_eq!(
                preview
                    .system_sections
                    .iter()
                    .any(|section| section.name == "tool_agent_invocation"),
                allowed
            );
            assert!(!preview
                .system_sections
                .iter()
                .any(|section| section.name == "tool_workspace"));
        }

        let error = runtime
            .inner
            .tools
            .execute(
                &runtime,
                &agent_id,
                &AuthorityClass::OperatorInstruction,
                &crate::tool::ToolCall {
                    id: "local-environment-deny-probe".into(),
                    name: "RemoveWorktree".into(),
                    input: serde_json::Value::Null,
                },
            )
            .await
            .unwrap_err();
        assert_eq!(
            crate::runtime_error::describe_runtime_error(&error).code,
            "agent_capability_not_allowed"
        );

        // Malformed input proves admission without creating an agent.
        let error = runtime
            .inner
            .tools
            .execute(
                &runtime,
                &agent_id,
                &AuthorityClass::OperatorInstruction,
                &crate::tool::ToolCall {
                    id: "capability-policy-probe".into(),
                    name: "CreateAgent".into(),
                    input: serde_json::Value::Null,
                },
            )
            .await
            .unwrap_err();
        assert_eq!(
            crate::runtime_error::describe_runtime_error(&error).code
                == "agent_capability_not_allowed",
            !allowed
        );
        // The host owns this runtime's scheduler; do not race it with a fixture poll.
        let message = runtime
            .enqueue(
                MessageEnvelope::new(
                    &agent_id,
                    MessageKind::OperatorPrompt,
                    MessageOrigin::Operator {
                        actor_id: None,
                        actor_display_name: None,
                    },
                    AuthorityClass::OperatorInstruction,
                    Priority::Normal,
                    MessageBody::Text {
                        text: "inspect tools".into(),
                    },
                )
                .with_admission(
                    MessageDeliverySurface::HttpControlPrompt,
                    AdmissionContext::ControlAuthenticated,
                ),
            )
            .await
            .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if host
                    .runtime_db()
                    .queue_entries()
                    .latest(&message.id)
                    .unwrap()
                    .is_some_and(|entry| entry.status == QueueEntryStatus::Processed)
                {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("host did not process the capability-policy probe");
        let requests = provider.requests.lock().await;
        assert_eq!(requests.len(), 1);
        let names = requests.last().unwrap();
        assert_eq!(names.iter().any(|name| name == "CreateAgent"), allowed);
        assert_eq!(names.iter().any(|name| name == "InvokeAgent"), allowed);
        assert!(!names.iter().any(|name| name == "GetAgent"));
        assert!(!names.iter().any(|name| name == "RemoveWorktree"));
        drop(requests);
        host.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn invoke_agent_hides_unknown_and_unauthorized_targets() {
    let (_home, host, runtime) = host_backed_test_runtime().await;
    let unauthorized_target = host
        .create_named_agent("unauthorized-target", None)
        .await
        .unwrap();
    let message_policy_revision = host
        .runtime_db()
        .agent_canonical_relations()
        .latest(&unauthorized_target.agent_id)
        .unwrap()
        .and_then(|relations| relations.message_policy)
        .map_or(0, |policy| policy.revision)
        .saturating_add(1);
    host.runtime_db()
        .agent_canonical_relations()
        .upsert_message_policy(&crate::types::AgentMessagePolicyRecord {
            agent_id: unauthorized_target.agent_id,
            revision: message_policy_revision,
            default_effect: crate::types::AgentPolicyEffect::Deny,
            rules: vec![crate::types::AgentMessagePolicyRule {
                principal_kind: crate::types::AgentMessagePrincipalKind::PeerAgent,
                principal_id: None,
                route: Some("agent_invocation".into()),
                effect: crate::types::AgentPolicyEffect::Deny,
            }],
            created_at: unauthorized_target.created_at,
        })
        .unwrap();

    let mut descriptors = Vec::new();
    for target_agent_id in ["missing-target", "unauthorized-target"] {
        let error = crate::tool::tools::execute_builtin_tool(
            &runtime,
            "default",
            &AuthorityClass::OperatorInstruction,
            &crate::tool::ToolCall {
                id: format!("invoke-{target_agent_id}"),
                name: "InvokeAgent".into(),
                input: serde_json::json!({
                    "target": {
                        "kind": "existing_agent",
                        "agent_id": target_agent_id
                    },
                    "initial_message": "inspect target"
                }),
            },
        )
        .await
        .expect_err("unknown and unauthorized targets must reject");
        descriptors.push(crate::runtime_error::describe_runtime_error(&error));
    }

    for descriptor in &descriptors {
        assert_eq!(descriptor.code, "not_found");
        assert_eq!(
            descriptor.operator_message,
            "agent target was not found or is not available to this caller"
        );
        assert!(!descriptor.source_chain.join(" ").contains("missing-target"));
        assert!(!descriptor
            .source_chain
            .join(" ")
            .contains("unauthorized-target"));
    }
    assert_eq!(
        descriptors[0].operator_message,
        descriptors[1].operator_message
    );
}

#[tokio::test]
async fn send_agent_message_persists_delivery_and_hides_unavailable_targets() {
    let (_home, host, runtime) = host_backed_test_runtime().await;
    let target = host
        .create_named_agent("message-target", None)
        .await
        .unwrap();

    let result = crate::tool::tools::execute_builtin_tool(
        &runtime,
        "default",
        &AuthorityClass::OperatorInstruction,
        &crate::tool::ToolCall {
            id: "send-message-success".into(),
            name: "SendAgentMessage".into(),
            input: serde_json::json!({
                "agent_id": target.agent_id,
                "message": "durable peer message"
            }),
        },
    )
    .await
    .expect("authorized peer message should be accepted");
    assert!(!result.is_error());

    let target_runtime = host.get_public_agent("message-target").await.unwrap();
    let messages = target_runtime.storage().read_recent_messages(100).unwrap();
    let delivered = messages
        .iter()
        .find(|message| {
            matches!(
                &message.body,
                crate::types::MessageBody::Text { text } if text == "durable peer message"
            )
        })
        .expect("accepted message should be persisted in the target inbox");
    let delivery_id = delivered
        .metadata
        .as_ref()
        .and_then(|metadata| metadata.pointer("/agent_message_delivery/delivery_id"))
        .and_then(serde_json::Value::as_str)
        .unwrap();
    let delivery = host
        .runtime_db()
        .agent_message_deliveries()
        .latest(delivery_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        delivery.outcome,
        crate::types::AgentMessageDeliveryOutcome::Accepted
    );
    assert_eq!(delivery.target_agent_id, "message-target");
    assert_eq!(
        delivery.admission_evidence.derived_grant,
        Some(crate::types::AgentMessageDerivedGrant::PersistentIndependentPeerMessage)
    );

    let error = crate::tool::tools::execute_builtin_tool(
        &runtime,
        "default",
        &AuthorityClass::OperatorInstruction,
        &crate::tool::ToolCall {
            id: "send-message-missing".into(),
            name: "SendAgentMessage".into(),
            input: serde_json::json!({
                "agent_id": "missing-target",
                "message": "must not reveal target state"
            }),
        },
    )
    .await
    .expect_err("unknown targets must reject");
    let descriptor = crate::runtime_error::describe_runtime_error(&error);
    assert_eq!(descriptor.code, "not_found");
    assert_eq!(
        descriptor.operator_message,
        "agent target was not found or is not available to this caller"
    );
    assert!(!descriptor.source_chain.join(" ").contains("missing-target"));
}

async fn send_agent_message_with_round(
    runtime: &crate::runtime::RuntimeHandle,
    target_agent_id: &str,
    tool_call_id: &str,
    assistant_round_id: Option<&str>,
    message: &str,
) -> anyhow::Result<crate::tool::ToolResult> {
    crate::tool::tools::execute_builtin_tool_with_context(
        runtime,
        "default",
        &AuthorityClass::OperatorInstruction,
        &crate::tool::ToolCall {
            id: tool_call_id.to_string(),
            name: "SendAgentMessage".into(),
            input: serde_json::json!({
                "agent_id": target_agent_id,
                "message": message,
            }),
        },
        &crate::tool::spec::ToolExecutionContext {
            assistant_round_id: assistant_round_id.map(str::to_string),
            ..Default::default()
        },
    )
    .await
}

#[tokio::test]
async fn send_agent_message_round_scoped_key_replays_the_same_round_tool_call() {
    let (_home, host, runtime) = host_backed_test_runtime().await;
    let target = host
        .create_named_agent("round-replay-target", None)
        .await
        .unwrap();

    // Crash recovery re-executes the same durable tool call within the same
    // assistant round; the replay must hit the same delivery idempotency key.
    let first = send_agent_message_with_round(
        &runtime,
        &target.agent_id,
        "SendAgentMessage__holon_gemini_call_0",
        Some("tr_replay_round"),
        "same round payload",
    )
    .await
    .expect("first same-round send should be accepted");
    assert!(!first.is_error());
    let second = send_agent_message_with_round(
        &runtime,
        &target.agent_id,
        "SendAgentMessage__holon_gemini_call_0",
        Some("tr_replay_round"),
        "same round payload",
    )
    .await
    .expect("same-round replay should be accepted");
    assert!(!second.is_error());

    let first_receipt = first.envelope.result.as_ref().unwrap();
    let second_receipt = second.envelope.result.as_ref().unwrap();
    assert!(!first_receipt["idempotent_replay"].as_bool().unwrap());
    assert!(second_receipt["idempotent_replay"].as_bool().unwrap());
    assert_eq!(
        first_receipt["delivery_id"].as_str().unwrap(),
        second_receipt["delivery_id"].as_str().unwrap()
    );

    let target_runtime = host.get_public_agent("round-replay-target").await.unwrap();
    let inbox = target_runtime.storage().read_recent_messages(100).unwrap();
    let delivered = inbox
        .iter()
        .filter(|message| {
            matches!(
                &message.body,
                crate::types::MessageBody::Text { text } if text == "same round payload"
            )
        })
        .count();
    assert_eq!(delivered, 1, "replay must not enqueue a second message");
}

#[tokio::test]
async fn send_agent_message_round_scoped_key_splits_cross_round_gemini_tool_call_ids() {
    let (_home, host, runtime) = host_backed_test_runtime().await;
    let target = host
        .create_named_agent("round-split-target", None)
        .await
        .unwrap();
    // Gemini synthesizes the same tool-use id for the first tool call of
    // every round, so the round component is the only key separator.
    let gemini_call_zero = "SendAgentMessage__holon_gemini_call_0";

    let first = send_agent_message_with_round(
        &runtime,
        &target.agent_id,
        gemini_call_zero,
        Some("tr_cross_round_one"),
        "cross round payload",
    )
    .await
    .expect("first cross-round send should be accepted");
    let second = send_agent_message_with_round(
        &runtime,
        &target.agent_id,
        gemini_call_zero,
        Some("tr_cross_round_two"),
        "cross round payload",
    )
    .await
    .expect("cross-round send with the same tool call id should be accepted");
    let third = send_agent_message_with_round(
        &runtime,
        &target.agent_id,
        gemini_call_zero,
        Some("tr_cross_round_three"),
        "cross round payload with different request semantics",
    )
    .await
    .expect("cross-round send with a different request digest should be accepted");

    let mut delivery_ids = Vec::new();
    for result in [&first, &second, &third] {
        assert!(!result.is_error());
        let receipt = result.envelope.result.as_ref().unwrap();
        assert!(!receipt["idempotent_replay"].as_bool().unwrap());
        delivery_ids.push(receipt["delivery_id"].as_str().unwrap().to_string());
    }
    let unique: std::collections::HashSet<_> = delivery_ids.iter().cloned().collect();
    assert_eq!(
        unique.len(),
        3,
        "each assistant round must admit an independent delivery"
    );

    let target_runtime = host.get_public_agent("round-split-target").await.unwrap();
    let inbox = target_runtime.storage().read_recent_messages(100).unwrap();
    let delivered = inbox
        .iter()
        .filter(|message| {
            matches!(
                &message.body,
                crate::types::MessageBody::Text { text } if text == "cross round payload"
            )
        })
        .count();
    assert_eq!(delivered, 2);
}

#[tokio::test]
async fn send_agent_message_without_round_falls_back_to_the_legacy_key_shape() {
    let (_home, host, runtime) = host_backed_test_runtime().await;
    let target = host
        .create_named_agent("round-fallback-target", None)
        .await
        .unwrap();
    let legacy_tool_call = "toolu_legacy_no_round";

    // Without an assistant round the bare tool-call-id key is preserved, so
    // an identical retry still replays the original delivery.
    let first = send_agent_message_with_round(
        &runtime,
        &target.agent_id,
        legacy_tool_call,
        None,
        "fallback replay payload",
    )
    .await
    .expect("legacy-key first send should be accepted");
    assert!(!first.is_error());
    let second = send_agent_message_with_round(
        &runtime,
        &target.agent_id,
        legacy_tool_call,
        None,
        "fallback replay payload",
    )
    .await
    .expect("legacy-key replay should be accepted");
    let first_receipt = first.envelope.result.as_ref().unwrap();
    let second_receipt = second.envelope.result.as_ref().unwrap();
    assert!(second_receipt["idempotent_replay"].as_bool().unwrap());
    assert_eq!(
        first_receipt["delivery_id"].as_str().unwrap(),
        second_receipt["delivery_id"].as_str().unwrap()
    );

    // Known unfixed boundary: the bare key still collides across different
    // request semantics, preserving the legacy conflict behavior.
    let error = send_agent_message_with_round(
        &runtime,
        &target.agent_id,
        legacy_tool_call,
        None,
        "different semantics under the same bare key",
    )
    .await
    .expect_err("bare key with different request semantics must conflict");
    assert!(format!("{error:#}").contains("idempotency key"));
}

#[tokio::test]
async fn schedule_command_task_rejects_when_process_execution_disabled() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("done")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    {
        let mut guard = runtime.inner.agent.lock().await;
        guard.state.execution_profile.process_execution_exposed = false;
        guard.persist_state(&runtime.inner.storage).unwrap();
    }

    let err = runtime
        .schedule_command_task(
            "demo".into(),
            crate::types::CommandTaskSpec {
                cmd: "printf test".into(),
                workdir: None,
                shell: None,
                login: true,
                tty: false,
                yield_time_ms: 100,
                max_output_tokens: None,
                accepts_input: false,
                terminal_reentry: false,
            },
            AuthorityClass::OperatorInstruction,
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("process execution is disabled"));
}

#[tokio::test]
async fn schedule_inherited_child_agent_task_rejects_when_background_tasks_disabled() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("done")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    {
        let mut guard = runtime.inner.agent.lock().await;
        guard.state.execution_profile.allow_background_tasks = false;
        guard.persist_state(&runtime.inner.storage).unwrap();
    }

    let err = runtime
        .schedule_child_agent_task(
            "demo".into(),
            "prompt".into(),
            AuthorityClass::OperatorInstruction,
            crate::types::ChildAgentWorkspaceMode::Inherit,
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("background tasks are disabled"));
}

#[tokio::test]
async fn schedule_command_task_rejects_when_background_tasks_disabled() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("done")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    {
        let mut guard = runtime.inner.agent.lock().await;
        guard.state.execution_profile.allow_background_tasks = false;
        guard.persist_state(&runtime.inner.storage).unwrap();
    }

    let err = runtime
        .schedule_command_task(
            "demo".into(),
            crate::types::CommandTaskSpec {
                cmd: "printf test".into(),
                workdir: None,
                shell: None,
                login: true,
                tty: false,
                yield_time_ms: 100,
                max_output_tokens: None,
                accepts_input: false,
                terminal_reentry: false,
            },
            AuthorityClass::OperatorInstruction,
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("background tasks are disabled"));
}

#[tokio::test]
async fn stop_command_task_marks_cancelling_before_terminal_cancelled() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("done")),
        "default".into(),
        context_config(),
    )
    .unwrap();

    let task = runtime
        .schedule_command_task(
            "long sleep".into(),
            crate::types::CommandTaskSpec {
                cmd: "sleep 5".into(),
                workdir: None,
                shell: None,
                login: true,
                tty: false,
                yield_time_ms: 10,
                max_output_tokens: None,
                accepts_input: false,
                terminal_reentry: false,
            },
            AuthorityClass::OperatorInstruction,
        )
        .await
        .unwrap();

    let stopped = runtime
        .stop_task(&task.id, &AuthorityClass::OperatorInstruction)
        .await
        .unwrap();
    assert_eq!(stopped.status, TaskStatus::Cancelling);

    let current = runtime.task_record(&task.id).await.unwrap().unwrap();
    assert_eq!(current.status, TaskStatus::Cancelling);

    let not_ready = runtime.task_output(&task.id, false, 0).await.unwrap();
    assert_eq!(
        not_ready.retrieval_status,
        TaskOutputRetrievalStatus::NotReady
    );
    assert_eq!(not_ready.task.status, TaskStatus::Cancelling);

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let current = runtime.task_record(&task.id).await.unwrap().unwrap();
        if current.status == TaskStatus::Cancelled {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
}

#[tokio::test]
async fn second_stop_requests_force_stop_and_runner_terminates_process_before_cancelled() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("done")),
        "default".into(),
        context_config(),
    )
    .unwrap();

    let pid_file = dir.path().join("command-task.pid");
    let command = format!("echo $$ > {}; exec sleep 30", pid_file.display());
    let task = runtime
        .schedule_command_task(
            "force stop command".into(),
            crate::types::CommandTaskSpec {
                cmd: command,
                workdir: None,
                shell: Some("sh".into()),
                login: false,
                tty: false,
                yield_time_ms: 10,
                max_output_tokens: None,
                accepts_input: false,
                terminal_reentry: false,
            },
            AuthorityClass::OperatorInstruction,
        )
        .await
        .unwrap();

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    while !pid_file.exists() {
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    let pid = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .to_string();

    // `kill -0` only tells that the kernel still knows the pid: a reaped child
    // is gone, an unreaped one still answers. The runner reaps the child when it
    // observes the process exit, so a gone pid means the process terminated.
    let pid_alive = || {
        std::process::Command::new("kill")
            .arg("-0")
            .arg(&pid)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap()
            .success()
    };

    let stopped = runtime
        .stop_task(&task.id, &AuthorityClass::OperatorInstruction)
        .await
        .unwrap();
    assert_eq!(stopped.status, TaskStatus::Cancelling);
    assert_eq!(
        stopped
            .detail
            .as_ref()
            .and_then(|detail| detail.get("cancel_requested"))
            .and_then(serde_json::Value::as_bool),
        Some(true)
    );

    let force_stopped = runtime
        .stop_task(&task.id, &AuthorityClass::OperatorInstruction)
        .await
        .unwrap();
    assert_eq!(force_stopped.status, TaskStatus::Cancelling);
    assert_eq!(
        force_stopped
            .detail
            .as_ref()
            .and_then(|detail| detail.get("force_stop_requested"))
            .and_then(serde_json::Value::as_bool),
        Some(true)
    );

    // The runner terminates the child process before it commits the terminal
    // `Cancelled` state: observing the process exit reaps the child, so the pid
    // is already gone once the terminal state becomes visible. Assert that
    // ordering directly instead of polling for the transient "still Cancelling
    // while the pid is alive" overlap, which the runner may legitimately finish
    // before the first poll observes it.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    let terminated_before_cancelled = loop {
        let current = runtime.task_record(&task.id).await.unwrap().unwrap();
        if current.status == TaskStatus::Cancelled {
            break !pid_alive();
        }
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    };
    assert!(
        terminated_before_cancelled,
        "runner committed the terminal Cancelled state before terminating the child process"
    );

    assert!(!runtime
        .inner
        .task_handles
        .lock()
        .await
        .contains_key(&task.id));
    assert!(!pid_alive());

    let current = runtime.task_record(&task.id).await.unwrap().unwrap();
    assert_eq!(current.status, TaskStatus::Cancelled);
    assert_eq!(
        current
            .detail
            .as_ref()
            .and_then(|detail| detail.get("cancelled_reason"))
            .and_then(serde_json::Value::as_str),
        Some("force_stop_requested")
    );
    assert_eq!(
        current
            .detail
            .as_ref()
            .and_then(|detail| detail.get("cancel_requested"))
            .and_then(serde_json::Value::as_bool),
        Some(true)
    );
    assert_eq!(
        current
            .detail
            .as_ref()
            .and_then(|detail| detail.get("force_stop_requested"))
            .and_then(serde_json::Value::as_bool),
        Some(true)
    );
}

#[tokio::test]
async fn cancelling_task_ignores_late_running_status_update() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("done")),
        "default".into(),
        context_config(),
    )
    .unwrap();

    let task = TaskRecord {
        id: "regression-task".into(),
        agent_id: "default".into(),
        kind: TaskKind::CommandTask,
        status: TaskStatus::Cancelling,
        created_at: Utc::now(),
        updated_at: Utc::now(),
        parent_message_id: None,
        work_item_id: None,
        summary: Some("regression task".into()),
        detail: Some(serde_json::json!({
            "task_status": "cancelling"
        })),
        recovery: None,
    };
    persist_task_transition(&runtime, &task, "cancelling_task_fixture")
        .await
        .unwrap();

    let stale_running = TaskRecord {
        status: TaskStatus::Running,
        updated_at: Utc::now(),
        detail: Some(serde_json::json!({
            "task_status": "running"
        })),
        ..task.clone()
    };

    runtime
        .reduce_task_status_message(stale_running)
        .await
        .unwrap();

    let current = runtime.task_record(&task.id).await.unwrap().unwrap();
    assert_eq!(current.status, TaskStatus::Cancelling);
}

#[tokio::test]
async fn latest_task_list_entries_return_compact_projection() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("done")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let task = TaskRecord {
        id: "task-list-1".into(),
        agent_id: "default".into(),
        kind: TaskKind::CommandTask,
        status: TaskStatus::Running,
        created_at: Utc::now(),
        updated_at: Utc::now(),
        parent_message_id: None,
        work_item_id: None,
        summary: Some("watch logs".into()),
        detail: Some(serde_json::json!({
            "wait_policy": "blocking",
            "cmd": "tail -f app.log",
            "cmd_digest": crate::tool::helpers::command_digest("tail -f app.log"),
            "workdir": "/tmp/workspace",
            "shell": "/bin/bash",
            "login": false,
            "output_path": "/tmp/output.log",
            "output_summary": "large output summary should not appear in TaskList",
            "tty": false,
            "promoted_from_exec_command": false
        })),
        recovery: Some(TaskRecoverySpec::CommandTask {
            summary: "watch logs".into(),
            spec: crate::types::CommandTaskSpec {
                cmd: "tail -f app.log".into(),
                workdir: None,
                shell: None,
                login: true,
                tty: false,
                yield_time_ms: 100,
                max_output_tokens: None,
                accepts_input: false,
                terminal_reentry: true,
            },
            authority_class: AuthorityClass::OperatorInstruction,
            promoted_from_exec_command: false,
        }),
    };
    runtime
        .persist_task_transition(&task, "task_list_projection_fixture")
        .await
        .unwrap();

    let entries = runtime.latest_task_list_entries().await.unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].id, "task-list-1");
    assert_eq!(entries[0].status, TaskStatus::Running);
    assert_eq!(entries[0].summary.as_deref(), Some("watch logs"));
    assert_eq!(
        entries[0].wait_policy,
        crate::types::TaskWaitPolicy::Background
    );
    let command = entries[0]
        .command
        .as_ref()
        .expect("command projection should be present for command_task");
    assert_eq!(command.cmd.as_deref(), Some("tail -f app.log"));
    assert_eq!(
        command.cmd_digest,
        Some(crate::tool::helpers::command_digest("tail -f app.log"))
    );
    assert_eq!(command.workdir.as_deref(), Some("/tmp/workspace"));
    assert_eq!(command.shell.as_deref(), Some("/bin/bash"));
    assert_eq!(command.login, Some(false));
    assert_eq!(command.tty, Some(false));
    assert_eq!(command.output_path, None);
    assert_eq!(command.result_summary, None);
}

#[tokio::test]
async fn latest_task_list_entries_filters_to_active_statuses_only() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("done")),
        "default".into(),
        context_config(),
    )
    .unwrap();

    let active_task = TaskRecord {
        id: "task-active-1".into(),
        agent_id: "default".into(),
        kind: TaskKind::CommandTask,
        status: TaskStatus::Running,
        created_at: Utc::now(),
        updated_at: Utc::now(),
        parent_message_id: None,
        work_item_id: None,
        summary: Some("active task".into()),
        detail: Some(serde_json::json!({
            "task_status": "running",
            "wait_policy": "background"
        })),
        recovery: None,
    };
    runtime
        .persist_task_transition(&active_task, "task_list_active_fixture")
        .await
        .unwrap();

    let historical_running = TaskRecord {
        id: "task-historical".into(),
        agent_id: "default".into(),
        kind: TaskKind::CommandTask,
        status: TaskStatus::Running,
        created_at: Utc::now(),
        updated_at: Utc::now(),
        parent_message_id: None,
        work_item_id: None,
        summary: Some("historical active".into()),
        detail: Some(serde_json::json!({
            "task_status": "running",
            "wait_policy": "background"
        })),
        recovery: None,
    };
    runtime
        .persist_task_transition(&historical_running, "task_list_history_fixture")
        .await
        .unwrap();

    let historical_completed = TaskRecord {
        id: "task-historical".into(),
        agent_id: "default".into(),
        kind: TaskKind::CommandTask,
        status: TaskStatus::Completed,
        created_at: Utc::now(),
        updated_at: Utc::now(),
        parent_message_id: None,
        work_item_id: None,
        summary: Some("historical active".into()),
        detail: Some(serde_json::json!({
            "task_status": "completed",
            "wait_policy": "background"
        })),
        recovery: Some(TaskRecoverySpec::CommandTask {
            summary: "historical active".into(),
            spec: crate::types::CommandTaskSpec {
                cmd: "true".into(),
                workdir: None,
                shell: None,
                login: true,
                tty: false,
                yield_time_ms: 100,
                max_output_tokens: None,
                accepts_input: false,
                terminal_reentry: true,
            },
            authority_class: AuthorityClass::OperatorInstruction,
            promoted_from_exec_command: false,
        }),
    };
    runtime
        .persist_task_transition(&historical_completed, "task_list_completed_fixture")
        .await
        .unwrap();

    let other_agent_task = TaskRecord {
        id: "other-agent-task".into(),
        agent_id: "other".into(),
        kind: TaskKind::CommandTask,
        status: TaskStatus::Running,
        created_at: Utc::now(),
        updated_at: Utc::now(),
        parent_message_id: None,
        work_item_id: None,
        summary: Some("other agent".into()),
        detail: Some(serde_json::json!({
            "task_status": "running",
            "wait_policy": "background"
        })),
        recovery: None,
    };
    runtime.storage().append_task(&other_agent_task).unwrap();
    runtime
        .inner
        .runtime_db
        .tasks()
        .upsert(&other_agent_task)
        .unwrap();

    let entries = runtime
        .latest_task_list_entries_for_agent("default", usize::MAX)
        .await
        .unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].id, "task-active-1");
    assert_eq!(entries[0].status, TaskStatus::Running);
}

#[tokio::test]
async fn retired_task_output_is_not_advertised_or_dispatched() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("done")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let registry = crate::tool::ToolRegistry::new(runtime.workspace_root());
    assert!(!crate::tool::names::ALL_TOOL_NAMES.contains(&"TaskOutput"));
    assert!(registry.family_for_tool("TaskOutput").unwrap().is_none());
    let inventory = crate::tool::model_tool_schema_inventory().unwrap();
    assert!(!inventory["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|tool| tool["name"] == "TaskOutput"));

    let call = crate::tool::ToolCall {
        id: "retired-output".into(),
        name: "TaskOutput".into(),
        input: serde_json::json!({"task_id": "missing", "block": true, "timeout_ms": 1}),
    };
    let error = registry
        .execute(
            &runtime,
            "default",
            &AuthorityClass::OperatorInstruction,
            &call,
        )
        .await
        .unwrap_err();
    assert_eq!(
        error.downcast_ref::<crate::tool::ToolError>().unwrap().kind,
        "unknown_tool"
    );
    assert!(crate::tool::tools::execute_builtin_tool(
        &runtime,
        "default",
        &AuthorityClass::OperatorInstruction,
        &call,
    )
    .await
    .is_err());
}

#[tokio::test]
async fn list_tasks_tool_returns_bounded_metadata_and_accepts_legacy_alias() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("done")),
        "default".into(),
        context_config(),
    )
    .unwrap();

    for index in 0..3 {
        let task = TaskRecord {
            id: format!("task-active-{index}"),
            agent_id: "default".into(),
            kind: TaskKind::CommandTask,
            status: TaskStatus::Running,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            parent_message_id: None,
            work_item_id: None,
            summary: Some(format!("active task {index}")),
            detail: Some(serde_json::json!({
                "task_status": "running",
                "wait_policy": "background"
            })),
            recovery: None,
        };
        runtime
            .persist_task_transition(&task, "task_list_tool_fixture")
            .await
            .unwrap();
    }
    let other_agent_task = TaskRecord {
        id: "task-other-agent".into(),
        agent_id: "other-agent".into(),
        kind: TaskKind::CommandTask,
        status: TaskStatus::Running,
        created_at: Utc::now(),
        updated_at: Utc::now(),
        parent_message_id: None,
        work_item_id: None,
        summary: Some("other agent task".into()),
        detail: Some(serde_json::json!({
            "task_status": "running",
            "wait_policy": "background"
        })),
        recovery: None,
    };
    runtime.storage().append_task(&other_agent_task).unwrap();
    runtime
        .inner
        .runtime_db
        .tasks()
        .upsert(&other_agent_task)
        .unwrap();

    let registry = crate::tool::ToolRegistry::new(runtime.workspace_root());
    let (result, _) = registry
        .execute(
            &runtime,
            "other-agent",
            &AuthorityClass::OperatorInstruction,
            &crate::tool::ToolCall {
                id: "list-tasks".into(),
                name: "ListTasks".into(),
                input: serde_json::json!({ "limit": 1 }),
            },
        )
        .await
        .unwrap();
    let payload = result.envelope.result.expect("ListTasks result");
    assert_eq!(payload["total_active"], 3);
    assert_eq!(payload["returned"], 1);
    assert_eq!(payload["limit"], 1);
    assert_eq!(payload["tasks"].as_array().unwrap().len(), 1);
    assert_ne!(payload["tasks"][0]["id"], "task-other-agent");

    let (legacy_result, _) = registry
        .execute(
            &runtime,
            "other-agent",
            &AuthorityClass::OperatorInstruction,
            &crate::tool::ToolCall {
                id: "legacy-task-list".into(),
                name: "TaskList".into(),
                input: serde_json::json!({ "limit": 200 }),
            },
        )
        .await
        .unwrap();
    let legacy_payload = legacy_result.envelope.result.expect("TaskList result");
    assert_eq!(legacy_payload["total_active"], 3);
    assert_eq!(legacy_payload["returned"], 3);
    assert_eq!(legacy_payload["limit"], 100);
    assert_eq!(legacy_payload["tasks"].as_array().unwrap().len(), 3);
}

#[tokio::test]
async fn enter_git_worktree_root_rejects_when_managed_worktrees_disabled() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("done")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    {
        let mut guard = runtime.begin_mutation().await.unwrap();
        guard.state.execution_profile.supports_managed_worktrees = false;
        guard.persist_state(&runtime.inner.storage).await.unwrap();
    }
    let workspace_entry = WorkspaceEntry::new("ws-1", workspace.path().to_path_buf(), None);
    runtime.attach_workspace(&workspace_entry).await.unwrap();

    let err = runtime
        .enter_workspace(
            &workspace_entry,
            crate::system::WorkspaceProjectionKind::GitWorktreeRoot,
            crate::system::WorkspaceAccessMode::ExclusiveWrite,
            None,
            Some("feature-1".into()),
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("git_worktree_root is disabled"));
}

#[tokio::test]
async fn schedule_worktree_child_agent_task_rejects_when_background_tasks_disabled() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("done")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    {
        let mut guard = runtime.inner.agent.lock().await;
        guard.state.execution_profile.allow_background_tasks = false;
        guard.persist_state(&runtime.inner.storage).unwrap();
    }

    let err = runtime
        .schedule_child_agent_task(
            "demo".into(),
            "prompt".into(),
            AuthorityClass::OperatorInstruction,
            crate::types::ChildAgentWorkspaceMode::Worktree,
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("background tasks are disabled"));
}

#[test]
fn current_input_summary_extracts_body_from_context_section() {
    let prompt = EffectivePrompt {
        identity: AgentIdentityView {
            agent_id: "default".into(),
            name: None,
            kind: AgentKind::Default,
            visibility: AgentVisibility::Public,
            ownership: AgentOwnership::SelfOwned,
            profile_preset: AgentProfilePreset::PublicNamed,
            can_rename: false,
            status: AgentRegistryStatus::Active,
            is_default_agent: true,
            incarnation: 1,
            parent_agent_id: None,
            lineage_parent_agent_id: None,
            delegated_from_task_id: None
        },
        agent_home: PathBuf::from("/tmp/agent-home"),
        execution: ExecutionSnapshot {
            profile: ExecutionProfile::default(),
            policy: ExecutionProfile::default().policy_snapshot(),
            attached_workspaces: vec![],
            workspace_id: None,
            workspace_anchor: PathBuf::from("/tmp/agent-home"),
            execution_root: PathBuf::from("/tmp/agent-home"),
            cwd: PathBuf::from("/tmp/agent-home"),
            execution_root_id: None,
            projection_kind: None,
            access_mode: None,
            worktree_root: None,
            execution_roots: Vec::new(),
        },
        loaded_agents_md: LoadedAgentsMd::default().into(),
        loaded_agent_memory: LoadedAgentMemory::default().into(),
        recent_turns_reprojection: None,
        frozen_history_policy: crate::context::ContextHistoryPreparation::default(),
        frozen_projection_budget: None,
        frozen_recent_message_limit: None,
        _resource_read_material: None,
        rendered: holon_context::effective_prompt::RenderedPrompt {
            cache_identity: crate::prompt::PromptCacheIdentity {
                agent_id: "default".into(),
                prompt_cache_key: "default".into(),
                context_fingerprint: "fingerprint-default".into(),
                compression_epoch: 0
            },
            system_sections: vec![],
            context_sections: vec![PromptSection {
                layout: holon_context::PromptLayout::ScopedSuffix,
                name: "current_input".into(),
                id: "current_input".into(),
                content:
                    "Current input:\n- [operator][operator_instruction][OperatorPrompt] Fix the failing benchmark output."
                        .into(),
                stability: PromptStability::AgentScoped
            }],
            rendered_system_prompt: String::new(),
            rendered_context_attachment: String::new(),
            projection_owner: crate::projection_eval::ProjectionOwner::AgentLifecycle {
                agent_id: "default".into(),
            },
            projection_binding: None,
            projection_turn_id: None,
            projection_evidence: Default::default(),
            context_plan_evidence: Default::default(),
        },
    };

    assert_eq!(
        current_input_summary(&prompt),
        "Fix the failing benchmark output."
    );
}

#[tokio::test]
async fn get_agent_default_returns_current_agent_summary() {
    let (_home, _host, runtime) = host_backed_test_runtime().await;
    let current_agent_id = runtime.agent_state().await.unwrap().id;

    let result = crate::tool::tools::execute_builtin_tool(
        &runtime,
        "default",
        &AuthorityClass::OperatorInstruction,
        &crate::tool::ToolCall {
            id: "agent-get-default".into(),
            name: "GetAgent".into(),
            input: serde_json::json!({}),
        },
    )
    .await
    .expect("GetAgent with no args should succeed");
    assert!(
        !result.is_error(),
        "GetAgent default should not be an error"
    );
    let envelope = result.envelope;
    let envelope_str = serde_json::to_string(&envelope).unwrap();
    assert!(
        envelope_str.contains("default"),
        "GetAgent default should contain 'default' agent id"
    );
    let compact = envelope
        .result
        .clone()
        .expect("compact GetAgent result should be present");
    let compact: crate::types::GetAgentResult =
        serde_json::from_value(compact).expect("compact GetAgent result should deserialize");
    assert_eq!(compact.agent.agent.id, current_agent_id);

    assert!(compact.agent.active_children.is_empty());

    let removed_mode = crate::tool::tools::execute_builtin_tool(
        &runtime,
        "default",
        &AuthorityClass::OperatorInstruction,
        &crate::tool::ToolCall {
            id: "agent-get-removed-full".into(),
            name: "GetAgent".into(),
            input: serde_json::json!({"detail": "full"}),
        },
    )
    .await;
    assert!(
        removed_mode.is_err(),
        "GetAgent must reject the former full mode"
    );
}

#[tokio::test]
async fn timer_tools_manage_only_the_current_agent_lifecycle() {
    let (_home, host, runtime) = host_backed_test_runtime().await;
    let current_agent_id = runtime.agent_state().await.unwrap().id;
    host.create_named_agent("other-agent", None).await.unwrap();
    let other_runtime = host.get_public_agent("other-agent").await.unwrap();
    let other_timer = other_runtime
        .schedule_timer(300_000, None, Some("other agent timer".into()))
        .await
        .unwrap();

    let create = crate::tool::tools::execute_builtin_tool(
        &runtime,
        "default",
        &AuthorityClass::OperatorInstruction,
        &crate::tool::ToolCall {
            id: "create-timer".into(),
            name: "CreateTimer".into(),
            input: serde_json::json!({
                "duration_ms": 300_000,
                "interval_ms": 60_000,
                "summary": "repeat status check"
            }),
        },
    )
    .await
    .unwrap();
    let timer = create.envelope.result.unwrap();
    let timer_id = timer["id"].as_str().unwrap().to_string();
    assert_eq!(timer["agent_id"], current_agent_id);
    assert_eq!(timer["repeat"], true);
    assert_eq!(timer["instruction"], "repeat status check");
    assert_eq!(timer["summary"], timer["instruction"]);

    let list = crate::tool::tools::execute_builtin_tool(
        &runtime,
        "default",
        &AuthorityClass::OperatorInstruction,
        &crate::tool::ToolCall {
            id: "list-timers".into(),
            name: "ListTimers".into(),
            input: serde_json::json!({}),
        },
    )
    .await
    .unwrap()
    .envelope
    .result
    .unwrap();
    assert_eq!(list["returned"], 1);
    assert_eq!(list["timers"][0]["id"], timer_id);

    let get = crate::tool::tools::execute_builtin_tool(
        &runtime,
        "default",
        &AuthorityClass::OperatorInstruction,
        &crate::tool::ToolCall {
            id: "get-timer".into(),
            name: "GetTimer".into(),
            input: serde_json::json!({ "timer_id": timer_id }),
        },
    )
    .await
    .unwrap()
    .envelope
    .result
    .unwrap();
    assert_eq!(get["summary"], "repeat status check");

    let cross_agent = crate::tool::tools::execute_builtin_tool(
        &runtime,
        "default",
        &AuthorityClass::OperatorInstruction,
        &crate::tool::ToolCall {
            id: "get-other-timer".into(),
            name: "GetTimer".into(),
            input: serde_json::json!({ "timer_id": other_timer.id }),
        },
    )
    .await;
    assert_eq!(
        cross_agent
            .unwrap_err()
            .downcast_ref::<RuntimeError>()
            .unwrap()
            .descriptor()
            .code,
        "timer_not_found"
    );

    let cross_agent_cancel = crate::tool::tools::execute_builtin_tool(
        &runtime,
        "default",
        &AuthorityClass::OperatorInstruction,
        &crate::tool::ToolCall {
            id: "cancel-other-timer".into(),
            name: "CancelTimer".into(),
            input: serde_json::json!({ "timer_id": other_timer.id }),
        },
    )
    .await;
    assert_eq!(
        cross_agent_cancel
            .unwrap_err()
            .downcast_ref::<RuntimeError>()
            .unwrap()
            .descriptor()
            .code,
        "timer_not_found"
    );
    {
        let other_read = other_runtime
            .latest_timer(&other_timer.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(other_read.status, TimerStatus::Active);
    }

    let cancel = crate::tool::tools::execute_builtin_tool(
        &runtime,
        "default",
        &AuthorityClass::OperatorInstruction,
        &crate::tool::ToolCall {
            id: "cancel-timer".into(),
            name: "CancelTimer".into(),
            input: serde_json::json!({ "timer_id": timer_id }),
        },
    )
    .await
    .unwrap()
    .envelope
    .result
    .unwrap();
    assert_eq!(cancel["status"], "cancelled");

    let cancel_again = crate::tool::tools::execute_builtin_tool(
        &runtime,
        "default",
        &AuthorityClass::OperatorInstruction,
        &crate::tool::ToolCall {
            id: "cancel-timer-again".into(),
            name: "CancelTimer".into(),
            input: serde_json::json!({ "timer_id": timer_id }),
        },
    )
    .await
    .unwrap()
    .envelope
    .result
    .unwrap();
    assert_eq!(cancel_again["status"], "cancelled");
}

#[tokio::test]
async fn wait_for_timer_validation_returns_recoverable_tool_errors() {
    let (_home, _host, runtime) = host_backed_test_runtime().await;
    let agent_id = runtime.agent_state().await.unwrap().id;

    let wait_for = |id: &'static str, resource: String| {
        let call = crate::tool::ToolCall {
            id: id.into(),
            name: "WaitFor".into(),
            input: serde_json::json!({
                "wake": "timer",
                "resource": resource,
                "reason": "wait for timer",
                "delivery": "silent"
            }),
        };
        let runtime = runtime.clone();
        let agent_id = agent_id.clone();
        async move {
            crate::tool::tools::execute_builtin_tool(
                &runtime,
                &agent_id,
                &AuthorityClass::OperatorInstruction,
                &call,
            )
            .await
        }
    };

    let missing = wait_for("wait-missing-timer", "timer-does-not-exist".into())
        .await
        .expect("missing timer should be a tool result");
    let missing_error = missing.envelope.error.expect("missing timer error");
    assert_eq!(missing_error.kind, "invalid_tool_input");
    assert_eq!(
        missing_error.details.as_ref().unwrap()["code"],
        "timer_not_found"
    );
    let missing_final = crate::tool::tools::wait_for::prepare_settlement(
        &runtime,
        &agent_id,
        &AuthorityClass::OperatorInstruction,
        crate::tool::tools::wait_for::WaitForArgs {
            reason: Some("wait for timer in final delivery".into()),
            wake: Some(crate::tool::tools::wait_for::WaitForWakeArg::Timer),
            delivery: crate::tool::tools::wait_for::WaitForDeliveryArg::Final,
            work_item_id: None,
            resource: Some("timer-does-not-exist".into()),
            recheck_after_ms: None,
        },
    )
    .await
    .expect("invalid final timer should be a recoverable tool result");
    assert_eq!(
        missing_final
            .envelope
            .error
            .as_ref()
            .unwrap()
            .details
            .as_ref()
            .unwrap()["code"],
        "timer_not_found"
    );

    runtime
        .storage()
        .append_timer(&TimerRecord {
            id: "timer_foreign".into(),
            agent_id: "other-agent".into(),
            created_at: Utc::now(),
            duration_ms: 60_000,
            interval_ms: None,
            repeat: false,
            status: TimerStatus::Active,
            content: holon_domain::TimerContent::from_legacy_summary(Some("foreign timer".into())),
            next_fire_at: Some(Utc::now() + chrono::Duration::minutes(1)),
            last_fired_at: None,
            fire_count: 0,
            paused_remaining_ms: None,
            schedule_generation: 0,
            calendar: None,
        })
        .unwrap();
    let foreign = wait_for("wait-foreign-timer", "timer_foreign".into())
        .await
        .expect("foreign timer should be a tool result");
    let foreign_error = foreign.envelope.error.expect("foreign timer error");
    assert_eq!(foreign_error.kind, "invalid_tool_input");
    assert_eq!(
        foreign_error.details.as_ref().unwrap()["code"],
        "timer_agent_mismatch"
    );
    assert!(
        !foreign_error.message.contains("other-agent"),
        "cross-agent timer details must not be disclosed"
    );

    let cancelled_timer = runtime
        .schedule_timer(60_000, None, Some("cancelled timer".into()))
        .await
        .unwrap();
    runtime.cancel_timer(&cancelled_timer.id).await.unwrap();
    let cancelled = wait_for("wait-cancelled-timer", cancelled_timer.id.clone())
        .await
        .expect("cancelled timer should be a tool result");
    let cancelled_error = cancelled.envelope.error.expect("cancelled timer error");
    assert_eq!(cancelled_error.kind, "invalid_tool_input");
    assert_eq!(
        cancelled_error.details.as_ref().unwrap()["code"],
        "timer_cancelled"
    );

    let active_timer = runtime
        .schedule_timer(60_000, None, Some("active timer".into()))
        .await
        .unwrap();
    let active = wait_for("wait-active-timer", active_timer.id)
        .await
        .expect("active timer should register successfully");
    assert!(!active.is_error());
    assert!(active.should_sleep);

    let infer_timer = |resource: String| {
        let call = crate::tool::ToolCall {
            id: format!("infer-{resource}"),
            name: "WaitFor".into(),
            input: serde_json::json!({"resource": resource, "delivery": "silent"}),
        };
        let runtime = runtime.clone();
        let agent_id = agent_id.clone();
        async move {
            crate::tool::tools::execute_builtin_tool(
                &runtime,
                &agent_id,
                &AuthorityClass::OperatorInstruction,
                &call,
            )
            .await
            .unwrap()
        }
    };
    for timer_id in ["timer_missing", "timer_foreign"] {
        let result = infer_timer(timer_id.into()).await;
        assert!(!result.should_sleep);
        let error = result.envelope.error.unwrap();
        assert_eq!(error.kind, "timer_not_found");
        assert_eq!(
            error.domain,
            Some(crate::runtime_error::RuntimeErrorDomain::NotFound)
        );
    }
    let result = infer_timer(cancelled_timer.id).await;
    assert!(!result.should_sleep);
    assert_eq!(
        result.envelope.error.unwrap().details.unwrap()["code"],
        "timer_cancelled"
    );
    let timer = runtime.schedule_timer(60_000, None, None).await.unwrap();
    let result = infer_timer(timer.id.clone()).await;
    assert!(result.should_sleep);
    let payload = result.envelope.result.unwrap();
    assert_eq!(payload["wake"], "timer");
    assert_eq!(payload["wake_resolution"], "inferred_from_resource");
    assert_eq!(payload["reason_resolution"], "generated");
    assert_eq!(payload["reason"], format!("waiting for timer {}", timer.id));
}

#[tokio::test]
async fn get_agent_with_agent_id_returns_requested_agent() {
    use crate::types::{
        AgentIdentityRecord, AgentKind, AgentOwnership, AgentProfilePreset, AgentVisibility,
    };

    let (_home, host, runtime) = host_backed_test_runtime().await;

    let observer = AgentIdentityRecord::new(
        "observer-bot",
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    host.append_agent_identity(&observer).unwrap();
    host.runtime_db()
        .agent_identities()
        .upsert(&observer)
        .unwrap();
    let observer_storage = host.agent_storage("observer-bot").unwrap();
    observer_storage
        .write_agent_for_fixture(&crate::types::AgentState::new("observer-bot"))
        .unwrap();
    assert!(host.try_get_loaded_runtime("observer-bot").await.is_none());

    let result = crate::tool::tools::execute_builtin_tool(
        &runtime,
        "default",
        &AuthorityClass::OperatorInstruction,
        &crate::tool::ToolCall {
            id: "agent-get-target".into(),
            name: "GetAgent".into(),
            input: serde_json::json!({ "agent_id": "observer-bot" }),
        },
    )
    .await
    .expect("GetAgent with agent_id should succeed");
    assert!(
        !result.is_error(),
        "GetAgent with agent_id should not be an error"
    );
    let envelope_str = serde_json::to_string(&result.envelope).unwrap();
    assert!(
        envelope_str.contains("observer-bot"),
        "GetAgent result should contain requested agent id"
    );
    assert!(
        host.try_get_loaded_runtime("observer-bot").await.is_none(),
        "GetAgent must not start an unloaded target runtime"
    );
}

#[tokio::test]
async fn get_agent_with_agent_id_can_access_child() {
    use crate::types::{AgentKind, AgentOwnership, AgentProfilePreset, AgentVisibility};

    let (_home, host, runtime) = host_backed_test_runtime().await;

    let child = crate::types::AgentIdentityRecord::new(
        "child_agentget_test",
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some(host.config().default_agent_id.clone()),
        Some("task-agentget-test".into()),
    );
    host.append_agent_identity(&child).unwrap();

    let child_storage = host.agent_storage("child_agentget_test").unwrap();
    let mut child_state = crate::types::AgentState::new("child_agentget_test");
    child_state.status = crate::types::AgentStatus::AwakeRunning;
    child_storage.write_agent_for_fixture(&child_state).unwrap();

    let result = crate::tool::tools::execute_builtin_tool(
        &runtime,
        "default",
        &AuthorityClass::OperatorInstruction,
        &crate::tool::ToolCall {
            id: "agent-get-child".into(),
            name: "GetAgent".into(),
            input: serde_json::json!({ "agent_id": "child_agentget_test" }),
        },
    )
    .await
    .expect("GetAgent with child agent_id should succeed");
    assert!(
        !result.is_error(),
        "GetAgent with child should not be an error"
    );
    let envelope_str = serde_json::to_string(&result.envelope).unwrap();
    assert!(
        envelope_str.contains("child_agentget_test"),
        "GetAgent result should contain child agent id"
    );
}

#[tokio::test]
async fn create_worktree_tool_rejects_relative_or_home_prefixed_path() {
    let (_home, _host, runtime) = host_backed_test_runtime().await;
    let agent_id = runtime.agent_state().await.unwrap().id;

    for (index, bad) in ["worktrees/feature-x", "~/worktrees/feature-x"]
        .iter()
        .enumerate()
    {
        let call = crate::tool::ToolCall {
            id: format!("create-worktree-bad-path-{index}"),
            name: "CreateWorktree".into(),
            input: serde_json::json!({
                "workspace_id": "ws_validation_only",
                "branch": "feature/bad-path",
                "base_ref": "main",
                "path": bad,
            }),
        };
        let error = crate::tool::tools::execute_builtin_tool(
            &runtime,
            &agent_id,
            &AuthorityClass::OperatorInstruction,
            &call,
        )
        .await
        .unwrap_err();
        let tool_error = crate::tool::tool_error_from_anyhow(&error);
        assert_eq!(tool_error.kind, "invalid_tool_input", "{bad}: {error}");
        assert!(
            tool_error.message.contains("absolute filesystem path"),
            "{bad}: {}",
            tool_error.message
        );
        assert_eq!(
            tool_error.details.as_ref().unwrap()["field"],
            "path",
            "{bad}: {}",
            tool_error.message
        );
    }
}
