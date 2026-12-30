use super::super::*;
use super::support::*;
use crate::tool::ToolSpec;

struct FreeformPromptProvider;

#[async_trait]
impl AgentProvider for FreeformPromptProvider {
    async fn complete_turn(&self, _request: ProviderTurnRequest) -> Result<ProviderTurnResponse> {
        Ok(ProviderTurnResponse {
            normalized_token_usage: None,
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
            .filter(|tool| tool.name == "WaitFor")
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
    assert_eq!(tools[0].name, "WaitFor");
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
async fn preview_prompt_switches_apply_patch_from_json_to_codex_dsl_on_model_override() {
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

    let prompt = async || {
        runtime
            .preview_prompt("edit a file".into(), AuthorityClass::OperatorInstruction)
            .await
            .unwrap()
    };
    let json = &prompt().await.rendered_system_prompt;
    assert!(
        json.contains("Current ApplyPatch surface is a JSON/function tool"),
        "case=default_json"
    );
    assert!(
        !json.contains("Current ApplyPatch surface is Codex DSL freeform"),
        "case=default_json"
    );
    assert!(!json.contains("*** Begin Patch"), "case=default_json");
    assert!(!json.contains("*** End Patch"), "case=default_json");

    {
        let mut guard = runtime.begin_mutation().await.unwrap();
        guard.state.model_override = Some(
            crate::config::ModelRouteRef::parse_compatible("openai-codex/gpt-5.3-codex-spark")
                .unwrap(),
        );
        guard.persist_state(&runtime.inner.storage).await.unwrap();
    }

    let codex = &prompt().await.rendered_system_prompt;
    assert!(
        codex.contains("Current ApplyPatch surface is Codex DSL freeform"),
        "case=codex_override"
    );
    assert!(
        codex.contains("send raw `*** Begin Patch` / `*** End Patch` text directly"),
        "case=codex_override"
    );
    assert!(
        codex.contains("Use Codex DSL file hunks"),
        "case=codex_override"
    );
    assert!(
        !codex.contains("Current ApplyPatch surface is a JSON/function tool"),
        "case=codex_override"
    );
    assert!(
        !codex.contains("Do not put old/new prose text"),
        "case=codex_override"
    );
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

async fn with_image_generation_availability(
    runtime: &RuntimeHandle,
    call_selectable: bool,
) -> Vec<String> {
    let mut snapshot = (*runtime.inner.config_snapshot.load_full()).clone();
    snapshot.model_availability = vec![crate::types::ResolvedModelAvailability {
        model: "gpt-image-2".into(),
        provider: "openai".into(),
        provider_family: "openai".into(),
        endpoint: "default".into(),
        route_provider: "openai".into(),
        display_name: "GPT Image 2".into(),
        metadata_source: "fixture".into(),
        provider_configured: true,
        provider_source: None,
        transport: None,
        credential_source: None,
        credential_kind: None,
        credential_configured: call_selectable,
        available: call_selectable,
        unavailable_reason: (!call_selectable).then(|| "credential_missing".into()),
        failure_kind: None,
        failure_disposition: None,
        policy: Default::default(),
        advertised_metadata: None,
        resolved_capabilities: None,
        media: crate::types::MediaModelCapabilities {
            generate_image: crate::types::MediaOperationAvailability {
                call_selectable,
                ..Default::default()
            },
            ..Default::default()
        },
    }];
    runtime.inner.config_snapshot.store(Arc::new(snapshot));
    runtime
        .inner
        .resources
        .registry
        .invalidate(crate::runtime::resource_observation::ResourceInvalidation::ConfigurationChange)
        .unwrap();
    runtime.inner.resources.notify();
    let image_tool = runtime.filtered_tool_specs().await.unwrap();
    let visible = image_tool.iter().map(|tool| tool.name.clone()).collect();
    let preview = runtime
        .preview_prompt(
            "inspect image routing".into(),
            AuthorityClass::OperatorInstruction,
        )
        .await
        .unwrap();
    let generate_image_visible_in_preview =
        preview.rendered_system_prompt.contains("GenerateImage");
    assert_eq!(generate_image_visible_in_preview, call_selectable);
    visible
}

#[tokio::test]
async fn generate_image_visibility_uses_callable_route_for_preview_and_turns() {
    let home = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        home.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("done")),
        "default".into(),
        context_config(),
    )
    .unwrap();

    assert!(with_image_generation_availability(&runtime, true)
        .await
        .iter()
        .any(|name| name == "GenerateImage"));
    assert!(with_image_generation_availability(&runtime, false)
        .await
        .iter()
        .all(|name| name != "GenerateImage"));
    let visible = with_image_generation_availability(&runtime, true).await;
    let preview = runtime
        .preview_prompt(
            "inspect image routing".into(),
            AuthorityClass::OperatorInstruction,
        )
        .await
        .unwrap();
    assert!(visible.iter().any(|name| name == "GenerateImage"));
    assert!(preview.rendered_system_prompt.contains("GenerateImage"));
}

async fn assert_tool_visibility(
    runtime: &RuntimeHandle,
    case: &str,
    visible: &[&str],
    hidden: &[&str],
) {
    let tools = runtime
        .filtered_tool_specs()
        .await
        .unwrap_or_else(|e| panic!("case={case}: {e}"));
    for &name in visible {
        assert!(
            tools.iter().any(|tool| tool.name == name),
            "case={case}: missing {name}"
        );
    }
    for &name in hidden {
        assert!(
            !tools.iter().any(|tool| tool.name == name),
            "case={case}: unexpected {name}"
        );
    }
}

async fn set_execution_profile(runtime: &RuntimeHandle, profile: ExecutionProfile) {
    let mut guard = runtime.begin_mutation().await.unwrap();
    guard.state.execution_profile = profile;
    guard.persist_state(&runtime.inner.storage).await.unwrap();
}

#[tokio::test]
async fn filtered_tool_specs_without_host_keep_agent_and_command_tools_but_hide_internal_tools() {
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

    assert_tool_visibility(
        &runtime,
        "no_host",
        &[
            "InvokeAgent",
            "SendAgentMessage",
            "ExecCommand",
            "ApplyPatch",
        ],
        &[
            "CreateAgent",
            "GetAgent",
            "ListSubagents",
            "DeleteAgent",
            "CreateTimer",
            "SwitchWorkspace",
            "SpawnAgent",
            "CreateTask",
            "NotifyOperator",
        ],
    )
    .await;
    let baseline = runtime.agent_state().await.unwrap().execution_profile;
    set_execution_profile(
        &runtime,
        ExecutionProfile {
            process_execution_exposed: false,
            ..baseline.clone()
        },
    )
    .await;
    assert_tool_visibility(
        &runtime,
        "process_execution_disabled",
        &["ExecCommand"],
        &[],
    )
    .await;
    set_execution_profile(
        &runtime,
        ExecutionProfile {
            supports_managed_worktrees: false,
            ..baseline
        },
    )
    .await;
    assert_tool_visibility(
        &runtime,
        "managed_worktrees_disabled",
        &[],
        &["WorktreeTaskDiscard"],
    )
    .await;
}

#[tokio::test]
async fn filtered_tool_specs_follow_canonical_policy_for_public_named_agent() {
    use crate::types::{AgentCapabilityFamily, AgentCapabilityPolicyRule, AgentPolicyEffect};
    let (_home, host, runtime) = host_backed_test_runtime().await;
    let baseline = runtime.agent_capability_policy().await.unwrap().unwrap();
    let deny = |family, revision| {
        let mut policy = baseline.clone();
        policy.revision += revision;
        policy.rules.push(AgentCapabilityPolicyRule {
            family,
            effect: AgentPolicyEffect::Deny,
        });
        host.runtime_db()
            .agent_canonical_relations()
            .upsert_capability_policy(&policy)
            .unwrap();
    };
    assert_tool_visibility(
        &runtime,
        "public_named",
        &[
            "InvokeAgent",
            "SendAgentMessage",
            "ExecCommand",
            "ApplyPatch",
            "WaitFor",
        ],
        &[
            "CreateTimer",
            "ListTimers",
            "GetTimer",
            "EditTimerContent",
            "CancelTimer",
            "GetWorkspaceState",
            "AttachWorkspace",
            "DetachWorkspace",
            "SwitchWorkspace",
            "CreateWorktree",
            "RemoveWorktree",
            "GetAgent",
            "ListSubagents",
            "CreateAgent",
            "DeleteAgent",
            "SpawnAgent",
            "UseWorkspace",
            "EnterWorkspace",
            "ExitWorkspace",
        ],
    )
    .await;

    deny(AgentCapabilityFamily::AgentCreation, 1);
    assert_tool_visibility(
        &runtime,
        "deny_agent_creation",
        &["SendAgentMessage", "ExecCommand"],
        &["CreateAgent", "InvokeAgent", "SpawnAgent"],
    )
    .await;

    deny(AgentCapabilityFamily::AuthorityExpanding, 2);
    assert_tool_visibility(
        &runtime,
        "deny_authority_expanding",
        &["ExecCommand", "ApplyPatch"],
        &[
            "AttachWorkspace",
            "DetachWorkspace",
            "SwitchWorkspace",
            "CreateWorktree",
            "RemoveWorktree",
            "UseWorkspace",
            "EnterWorkspace",
            "ExitWorkspace",
        ],
    )
    .await;

    deny(AgentCapabilityFamily::LocalEnvironment, 3);
    assert_tool_visibility(
        &runtime,
        "no_shell_steward_keeps_core_and_agent_tools",
        &[
            "CreateTimer",
            "ListTimers",
            "GetTimer",
            "EditTimerContent",
            "CancelTimer",
            "GetAgent",
            "ListSubagents",
            "CreateAgent",
            "DeleteAgent",
            "AttachWorkspace",
            "DetachWorkspace",
            "SendAgentMessage",
            "WaitFor",
        ],
        &[
            "ExecCommand",
            "ExecCommandBatch",
            "ApplyPatch",
            "GetWorkspaceState",
            "SwitchWorkspace",
            "CreateWorktree",
            "RemoveWorktree",
        ],
    )
    .await;
}

#[tokio::test]
async fn has_shell_hides_cli_backed_tools_and_sections_while_preserving_replay_and_no_shell() {
    use crate::types::{AgentCapabilityFamily, AgentCapabilityPolicyRule, AgentPolicyEffect};

    let (_home, host, runtime) = host_backed_test_runtime().await;
    let agent_id = runtime.agent_id().await.unwrap();

    // Shell-enabled default agent: fewer model-visible tools than the
    // configured ToolRegistry surface (accounting for optional model-backed
    // tools that are absent from this fixture).
    let raw_count = runtime
        .inner
        .tools
        .tool_specs()
        .unwrap()
        .into_iter()
        .filter(|tool| {
            tool.name != crate::tool::names::X_SEARCH
                && tool.name != crate::tool::names::ADVISORY_DECISION
                && tool.name != crate::tool::names::GENERATE_IMAGE
        })
        .count();
    let (_, shell_tools, _, _, _) = runtime.provider_tool_selection().await.unwrap();
    assert_eq!(
        raw_count - shell_tools.len(),
        crate::tool::names::SHELL_HIDDEN_MODEL_TOOLS.len(),
        "shell-enabled default agent must hide exactly the CLI-backed tools"
    );
    for &hidden in crate::tool::names::SHELL_HIDDEN_MODEL_TOOLS {
        assert!(
            !shell_tools.iter().any(|tool| tool.name == hidden),
            "shell-enabled agent must hide {hidden}"
        );
    }

    // Both runtime.preview_prompt and host.preview_agent_prompt omit the retired sections
    // and the CreateAgent paragraph while keeping InvokeAgent/SendAgentMessage guidance.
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
        for omitted in [
            "tool_timer",
            "tool_workspace",
            "tool_get_agent",
            "tool_task_control",
            "tool_enqueue",
            "tool_work_item_read",
        ] {
            assert!(
                !preview.system_sections.iter().any(|s| s.name == omitted),
                "shell-enabled prompt must omit {omitted}"
            );
        }
        let invocation = preview
            .system_sections
            .iter()
            .find(|s| s.name == "tool_agent_invocation")
            .expect("tool_agent_invocation should remain present");
        assert!(!invocation.content.contains("CreateAgent"));
        assert!(invocation.content.contains("InvokeAgent"));
        let cli_contract = preview
            .system_sections
            .iter()
            .find(|s| s.name == "holon_cli_contract")
            .expect("holon_cli_contract should be present");
        assert!(cli_contract.content.contains("holon timer create"));
        assert!(cli_contract.content.contains("holon workspace status"));
        assert!(cli_contract.content.contains("holon agent get"));
    }

    // Underlying ToolRegistry stays dispatchable for replay compatibility.
    let (result, _) = runtime
        .inner
        .tools
        .execute(
            &runtime,
            &agent_id,
            &AuthorityClass::OperatorInstruction,
            &crate::tool::ToolCall {
                id: "replay-get-agent".into(),
                name: crate::tool::names::GET_AGENT.into(),
                input: serde_json::json!({}),
            },
        )
        .await
        .unwrap();
    assert!(!result.is_error(), "hidden tool must remain dispatchable");
    let (result, _) = runtime
        .inner
        .tools
        .execute(
            &runtime,
            &agent_id,
            &AuthorityClass::OperatorInstruction,
            &crate::tool::ToolCall {
                id: "replay-list-work-items".into(),
                name: crate::tool::names::LIST_WORK_ITEMS.into(),
                input: serde_json::json!({}),
            },
        )
        .await
        .unwrap();
    assert!(
        !result.is_error(),
        "hidden work item reads must remain dispatchable"
    );

    // No-shell steward profile (CoreAgent + Web, LocalEnvironment denied) retains timers & GetAgent.
    let mut policy = runtime.agent_capability_policy().await.unwrap().unwrap();
    policy.revision += 1;
    policy.rules = vec![
        AgentCapabilityPolicyRule {
            family: AgentCapabilityFamily::CoreAgent,
            effect: AgentPolicyEffect::Allow,
        },
        AgentCapabilityPolicyRule {
            family: AgentCapabilityFamily::Web,
            effect: AgentPolicyEffect::Allow,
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

    let (_, no_shell_tools, _, _, _) = runtime.provider_tool_selection().await.unwrap();
    for retained in [
        "CreateTimer",
        "ListTimers",
        "GetTimer",
        "EditTimerContent",
        "CancelTimer",
        "GetAgent",
        "ListTasks",
        "TaskStatus",
        "TaskInput",
        "TaskStop",
        "Enqueue",
        "ListWorkItems",
        "GetWorkItem",
    ] {
        assert!(
            no_shell_tools.iter().any(|tool| tool.name == retained),
            "no-shell-steward profile must retain {retained}"
        );
    }
    for preview in [
        runtime
            .preview_prompt(
                "inspect no-shell".into(),
                AuthorityClass::OperatorInstruction,
            )
            .await
            .unwrap(),
        host.preview_agent_prompt(
            &agent_id,
            "inspect no-shell".into(),
            AuthorityClass::OperatorInstruction,
        )
        .await
        .unwrap(),
    ] {
        assert!(preview
            .system_sections
            .iter()
            .any(|s| s.name == "tool_timer"));
        assert!(preview
            .system_sections
            .iter()
            .any(|s| s.name == "tool_get_agent"));
        assert!(!preview
            .system_sections
            .iter()
            .any(|s| s.name == "holon_cli_contract"));
    }
}

#[tokio::test]
async fn shell_hidden_compat_executes_allowed_hidden_tool_and_denies_disallowed_family_in_turn() {
    use crate::types::{AgentCapabilityFamily, AgentCapabilityPolicyRule, AgentPolicyEffect};

    struct ShellHiddenCompatProvider {
        calls: Mutex<usize>,
    }

    #[async_trait]
    impl AgentProvider for ShellHiddenCompatProvider {
        async fn complete_turn(
            &self,
            request: ProviderTurnRequest,
        ) -> Result<ProviderTurnResponse> {
            let mut calls = self.calls.lock().await;
            *calls += 1;
            if *calls == 1 {
                assert!(request.tools.iter().any(|t| t.name == "ExecCommand"));
                assert!(!request.tools.iter().any(|t| t.name == "GetAgent"));
                assert!(!request.tools.iter().any(|t| t.name == "CreateAgent"));
                return Ok(ProviderTurnResponse {
                    normalized_token_usage: None,
                    blocks: vec![
                        ModelBlock::ToolUse {
                            id: "compat-get-agent".into(),
                            name: "GetAgent".into(),
                            input: serde_json::json!({}),
                            kind: crate::provider::ModelToolCallKind::Function,
                            provider_data: None,
                        },
                        ModelBlock::ToolUse {
                            id: "compat-create-agent-denied".into(),
                            name: "CreateAgent".into(),
                            input: serde_json::json!({ "agent_id": "denied-child" }),
                            kind: crate::provider::ModelToolCallKind::Function,
                            provider_data: None,
                        },
                    ],
                    stop_reason: Some("tool_use".into()),
                    input_tokens: 100,
                    output_tokens: 50,
                    cache_usage: None,
                    provider_message_id: None,
                    provider_request_id: None,
                    request_diagnostics: None,
                });
            }
            Ok(ProviderTurnResponse {
                normalized_token_usage: None,
                blocks: vec![ModelBlock::Text {
                    text: "compat check complete".into(),
                }],
                stop_reason: Some("end_turn".into()),
                input_tokens: 100,
                output_tokens: 50,
                cache_usage: None,
                provider_message_id: None,
                provider_request_id: None,
                request_diagnostics: None,
            })
        }
    }

    let home = tempdir().unwrap();
    std::fs::write(
        home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )
    .unwrap();
    let mut config = crate::test_env::load_fixture_config(home.path()).unwrap();
    config.user_home_dir = None;
    let host = RuntimeHost::new_with_provider(
        config,
        Arc::new(ShellHiddenCompatProvider {
            calls: Mutex::new(0),
        }),
    )
    .unwrap();
    let runtime = host.default_runtime().await.unwrap();
    let agent_id = runtime.agent_id().await.unwrap();

    // Allow CoreAgent + LocalEnvironment (has_shell == true), but explicitly deny AgentCreation.
    let mut policy = runtime.agent_capability_policy().await.unwrap().unwrap();
    policy.revision += 1;
    policy.rules = vec![
        AgentCapabilityPolicyRule {
            family: AgentCapabilityFamily::CoreAgent,
            effect: AgentPolicyEffect::Allow,
        },
        AgentCapabilityPolicyRule {
            family: AgentCapabilityFamily::LocalEnvironment,
            effect: AgentPolicyEffect::Allow,
        },
        AgentCapabilityPolicyRule {
            family: AgentCapabilityFamily::AgentCreation,
            effect: AgentPolicyEffect::Deny,
        },
    ];
    host.runtime_db()
        .agent_canonical_relations()
        .upsert_capability_policy(&policy)
        .unwrap();

    let message = MessageEnvelope::new(
        agent_id.clone(),
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: Some("operator".into()),
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "exercise shell hidden compat in turn".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::CliPrompt,
        AdmissionContext::LocalProcess,
    );
    runtime
        .process_interactive_message(
            &message,
            LoopControlOptions {
                max_tool_rounds: None,
            },
        )
        .await
        .unwrap();

    let executions = runtime.storage().read_recent_tool_executions(10).unwrap();
    let get_agent = executions
        .iter()
        .find(|record| record.tool_name == "GetAgent")
        .expect("GetAgent execution should be recorded");
    assert_eq!(
        get_agent.status,
        crate::types::ToolExecutionStatus::Success,
        "allowed shell-hidden tool must succeed via shell_hidden_compat: {get_agent:?}"
    );

    let create_agent = executions
        .iter()
        .find(|record| record.tool_name == "CreateAgent")
        .expect("CreateAgent execution should be recorded");
    assert_eq!(
        create_agent.status,
        crate::types::ToolExecutionStatus::Error
    );
    let error_kind = create_agent
        .output
        .get("error")
        .and_then(|value| value.get("kind"))
        .and_then(serde_json::Value::as_str)
        .or_else(|| {
            create_agent
                .output
                .get("tool_error")
                .and_then(|value| value.get("kind"))
                .and_then(serde_json::Value::as_str)
        });
    assert_eq!(
        error_kind,
        Some("agent_capability_not_allowed"),
        "denied family must fail capability policy rather than tool_not_exposed_for_round: {create_agent:?}"
    );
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

    let mut config = crate::test_env::load_fixture_config(home.path()).unwrap();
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
async fn web_provider_discovery_shares_visibility_and_admission() {
    use holon_web_retrieval::{WebProviderConfig, WebProviderKind};
    let (_home, host, runtime) = host_backed_test_runtime().await;
    let agent_id = runtime.agent_id().await.unwrap();
    let execute = async |name: &str, input| {
        let call = crate::tool::ToolCall {
            id: format!("discovery-{name}"),
            name: name.into(),
            input,
        };
        runtime
            .inner
            .tools
            .execute(
                &runtime,
                &agent_id,
                &AuthorityClass::OperatorInstruction,
                &call,
            )
            .await
    };
    let baseline = runtime.inner.config_snapshot.load_full();
    let check_discovery =
        async |case: &str, kind: WebProviderKind, provider: &str, expected: serde_json::Value| {
            let mut snapshot = (*baseline).clone();
            let web = &mut snapshot.web_config;
            web.providers.clear();
            web.providers.insert(
                "fixture".into(),
                WebProviderConfig {
                    base_url: matches!(kind, WebProviderKind::Brave)
                        .then(|| "http://127.0.0.1:1/non-public-endpoint".into()),
                    kind,
                    engine_id: None,
                    api_key: "fixture-only-key".into(),
                    command: None,
                    output: None,
                    limits: Default::default(),
                    model_route: None,
                },
            );
            for (enabled, payload) in [
                (true, expected),
                (false, serde_json::json!({"providers":[]})),
            ] {
                if case == "ListWebSearchProviders" {
                    snapshot.web_config.search.enabled = enabled;
                } else {
                    snapshot.web_config.fetch.enabled = enabled;
                }
                runtime
                    .inner
                    .config_snapshot
                    .store(Arc::new(snapshot.clone()));
                let (result, _) = execute(case, serde_json::json!({}))
                    .await
                    .unwrap_or_else(|e| panic!("case={case} enabled={enabled}: {e}"));
                let mut actual = result
                    .envelope
                    .result
                    .unwrap_or_else(|| panic!("case={case} enabled={enabled}: missing result"));
                if let Some(fields) = actual.as_object_mut() {
                    fields.remove("output_ref");
                }
                assert_eq!(actual, payload, "case={case} enabled={enabled}");
            }
            let err = execute(case, serde_json::json!({"provider":provider}))
                .await
                .expect_err(&format!("case={case}: unexpected provider argument"));
            assert_eq!(
                crate::runtime_error::describe_runtime_error(&err).code,
                "invalid_tool_input",
                "case={case}"
            );
        };
    check_discovery(
        "ListWebSearchProviders",
        WebProviderKind::Brave,
        "duckduckgo",
        serde_json::json!({"providers":[
            {"provider_id":"duckduckgo","source":"builtin"},
            {"provider_id":"fixture","source":"configured"},
        ]}),
    )
    .await;
    check_discovery(
        "ListWebFetchProviders",
        WebProviderKind::DeepSeek,
        "fixture",
        serde_json::json!({"providers":[
            {"provider_id":null,"kind":"local_http","extract_modes":["auto","text","raw"]},
            {"provider_id":"fixture","kind":"deepseek","extract_modes":["auto"]},
        ]}),
    )
    .await;

    let mut snapshot = (*baseline).clone();
    snapshot.web_config.search.enabled = true;
    snapshot.web_config.fetch.enabled = true;
    runtime.inner.config_snapshot.store(Arc::new(snapshot));
    let names = [
        "WebSearch",
        "ListWebSearchProviders",
        "WebFetch",
        "ListWebFetchProviders",
    ];
    // Discovery is callable but not advertised to the model.
    assert_tool_visibility(
        &runtime,
        "web_allowed",
        &["WebSearch", "WebFetch"],
        &["ListWebSearchProviders", "ListWebFetchProviders"],
    )
    .await;
    let mut policy = runtime.agent_capability_policy().await.unwrap().unwrap();
    policy.revision += 1;
    policy.rules.push(crate::types::AgentCapabilityPolicyRule {
        family: crate::types::AgentCapabilityFamily::Web,
        effect: crate::types::AgentPolicyEffect::Deny,
    });
    host.runtime_db()
        .agent_canonical_relations()
        .upsert_capability_policy(&policy)
        .unwrap();
    assert_tool_visibility(&runtime, "web_denied", &[], &names).await;
    for case in names {
        let error = execute(case, serde_json::json!({}))
            .await
            .expect_err(&format!("case={case}: web denied"));
        assert_eq!(
            crate::runtime_error::describe_runtime_error(&error).code,
            "agent_capability_not_allowed",
            "case={case}"
        );
    }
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
        let mut config = crate::test_env::load_fixture_config(home.path()).unwrap();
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
        Some(crate::types::AgentMessageDerivedGrant::LocalPeerMessage)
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
async fn execution_profile_rejects_disabled_commands_children_and_worktrees() {
    use crate::types::ChildAgentWorkspaceMode::{Inherit, Worktree};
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

    let baseline = runtime.agent_state().await.unwrap().execution_profile;
    let no_background = ExecutionProfile {
        allow_background_tasks: false,
        ..baseline.clone()
    };
    let no_process = ExecutionProfile {
        process_execution_exposed: false,
        ..baseline.clone()
    };
    for (case, profile, expected) in [
        (
            "command_no_process",
            no_process,
            "process execution is disabled",
        ),
        (
            "command_no_background",
            no_background.clone(),
            "background tasks are disabled",
        ),
    ] {
        set_execution_profile(&runtime, profile).await;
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
            .expect_err(&format!("case={case}: command must be rejected"));
        assert!(err.to_string().contains(expected), "case={case}: {err}");
    }

    for (case, mode) in [
        ("inherited_child_no_background", Inherit),
        ("worktree_child_no_background", Worktree),
    ] {
        set_execution_profile(&runtime, no_background.clone()).await;
        let err = runtime
            .schedule_child_agent_task(
                "demo".into(),
                "prompt".into(),
                AuthorityClass::OperatorInstruction,
                mode,
            )
            .await
            .expect_err(&format!("case={case}: child must be rejected"));
        assert!(
            err.to_string().contains("background tasks are disabled"),
            "case={case}: {err}"
        );
    }

    let case = "managed_worktrees_disabled";
    set_execution_profile(
        &runtime,
        ExecutionProfile {
            supports_managed_worktrees: false,
            ..baseline
        },
    )
    .await;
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
        .expect_err(&format!("case={case}: worktree must be rejected"));
    assert!(
        err.to_string().contains("git_worktree_root is disabled"),
        "case={case}: {err}"
    );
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
        frozen_history_selection: crate::context::HistorySelectionMetadata::default(),
        frozen_projection_budget: None,
        frozen_recent_message_limit: None,
        _resource_read_material: None,
        deletion_fence: None,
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
            agents_md_warnings: Vec::new(),
        },
    };

    assert_eq!(
        current_input_summary(&prompt),
        "Fix the failing benchmark output."
    );
}

#[tokio::test]
async fn get_agent_reports_self_unloaded_peer_and_supervised_child() {
    use crate::types::{
        AgentIdentityRecord, AgentKind, AgentOwnership, AgentProfilePreset, AgentVisibility,
    };

    let (_home, host, runtime) = host_backed_test_runtime().await;

    let get = async |case: &str, input| {
        crate::tool::tools::execute_builtin_tool(
            &runtime,
            "default",
            &AuthorityClass::OperatorInstruction,
            &crate::tool::ToolCall {
                id: format!("agent-get-{case}"),
                name: "GetAgent".into(),
                input,
            },
        )
        .await
    };
    let summary = async |case: &str, input| {
        let result = get(case, input)
            .await
            .unwrap_or_else(|e| panic!("case={case}: {e}"));
        assert!(!result.is_error(), "case={case}: GetAgent failed");
        assert!(
            serde_json::to_string(&result.envelope)
                .unwrap()
                .contains(case),
            "case={case}: missing agent id"
        );
        let payload = result
            .envelope
            .result
            .unwrap_or_else(|| panic!("case={case}: missing result"));
        serde_json::from_value::<crate::types::GetAgentResult>(payload)
            .unwrap_or_else(|e| panic!("case={case}: {e}"))
    };
    let current_agent_id = runtime.agent_state().await.unwrap().id;
    let compact = summary("default", serde_json::json!({})).await;
    assert_eq!(compact.agent.agent.id, current_agent_id, "case=default");
    assert!(compact.agent.active_children.is_empty(), "case=default");
    assert!(
        get("removed_full", serde_json::json!({"detail":"full"}))
            .await
            .is_err(),
        "case=removed_full: must reject former full mode"
    );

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
    let case = "observer-bot";
    assert!(
        host.try_get_loaded_runtime(case).await.is_none(),
        "case={case}: must start unloaded"
    );
    let peer = summary(case, serde_json::json!({"agent_id":case})).await;
    assert_eq!(peer.agent.agent.id, case, "case={case}");
    assert!(
        host.try_get_loaded_runtime(case).await.is_none(),
        "case={case}: must stay unloaded"
    );

    let child = AgentIdentityRecord::new(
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
    let case = "child_agentget_test";
    let child = summary(case, serde_json::json!({"agent_id":case})).await;
    assert_eq!(child.agent.agent.id, case, "case={case}");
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
