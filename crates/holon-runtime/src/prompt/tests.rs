use crate::types::{
    AgentIdentityView, AgentKind, AgentOwnership, AgentProfilePreset, AgentRegistryStatus,
    AgentVisibility, AgentsMdKind, AgentsMdSource, AuthorityClass, MessageBody, MessageKind,
    MessageOrigin, Priority,
};

use super::*;
use holon_context::{render_sections, system_prompt::build_system_sections};

fn sample_message() -> MessageEnvelope {
    MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "hello".into(),
        },
    )
}

fn sample_identity() -> AgentIdentityView {
    AgentIdentityView {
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
        delegated_from_task_id: None,
    }
}

#[test]
fn real_loader_guidance_is_injected_once_only_for_same_file() {
    let agent = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let marker = "unique-agent-workspace-guidance-3889";
    for root in [agent.path(), workspace.path()] {
        std::fs::write(root.join("AGENTS.md"), marker).unwrap();
    }

    for (root, expected_count) in [(agent.path(), 1), (workspace.path(), 2)] {
        let loaded = crate::agents_md::load_agents_md(None, agent.path(), Some(root)).unwrap();
        let sections = build_system_sections(
            &sample_identity(),
            &sample_message(),
            agent.path(),
            &loaded,
            &LoadedAgentMemory::default(),
            &SkillsRuntimeView::default(),
            &[],
            ToolPromptContext::default(),
        );
        let system = render_sections(&sections);
        assert_eq!(system.matches(marker).count(), expected_count);
        assert!(sections
            .iter()
            .any(|section| section.name == "agent_agents_md"));
        assert_eq!(
            sections
                .iter()
                .any(|section| section.name == "workspace_agents_md"),
            expected_count == 2
        );
        if expected_count == 1 {
            assert_eq!(
                holon_context::system_prompt::describe_agents_md_source(
                    None,
                    loaded.workspace_status,
                ),
                "duplicate of agent scope (guidance included there)"
            );
        }
    }
}

#[test]
fn effective_prompt_switches_system_and_active_tasks_surface_between_shell_and_no_shell() {
    use crate::{
        system::{
            ExecutionProfile, ExecutionSnapshot, WorkspaceAccessMode, WorkspaceProjectionKind,
        },
        tool::{dispatch::filter_model_tool_specs_for_policy, ToolRegistry},
        types::{TaskKind, TaskRecord, TaskStatus, ToolCapabilityFamily},
    };

    let dir = tempfile::tempdir().unwrap();
    let storage = AppStorage::new_for_test(dir.path()).unwrap();
    let now = chrono::Utc::now();
    storage
        .append_task(&TaskRecord {
            id: "task-shell-check".into(),
            agent_id: "default".into(),
            kind: TaskKind::CommandTask,
            status: TaskStatus::Running,
            created_at: now,
            updated_at: now,
            parent_message_id: None,
            work_item_id: None,
            summary: Some("Verify surface guidance".into()),
            detail: None,
            recovery: None,
        })
        .unwrap();

    let registry = ToolRegistry::new(dir.path().to_path_buf());
    let specs_with_families = registry.tool_specs_with_families().unwrap();
    let shell_tools = filter_model_tool_specs_for_policy(specs_with_families.clone(), |_| true);
    let no_shell_tools = filter_model_tool_specs_for_policy(specs_with_families, |family| {
        family != ToolCapabilityFamily::LocalEnvironment
    });

    let profile = ExecutionProfile::default();
    let execution = ExecutionSnapshot {
        profile: profile.clone(),
        policy: profile.policy_snapshot(),
        attached_workspaces: vec![],
        workspace_id: None,
        workspace_anchor: dir.path().to_path_buf(),
        execution_root: dir.path().to_path_buf(),
        cwd: dir.path().to_path_buf(),
        execution_root_id: None,
        projection_kind: Some(WorkspaceProjectionKind::CanonicalRoot),
        access_mode: Some(WorkspaceAccessMode::SharedRead),
        worktree_root: None,
        execution_roots: Vec::new(),
    };
    let session = AgentState::new("default");
    let message = sample_message();
    let identity = sample_identity();

    let shell_prompt = build_effective_prompt(
        &storage,
        &session,
        &execution,
        &message,
        &ContextConfig::default(),
        dir.path(),
        dir.path(),
        &identity,
        LoadedAgentsMd::default(),
        LoadedAgentMemory::default(),
        &SkillsRuntimeView::default(),
        &shell_tools,
        None,
    )
    .unwrap();
    let shell_active_tasks = shell_prompt
        .context_sections
        .iter()
        .find(|s| s.name == "active_tasks")
        .expect("active_tasks section for shell profile")
        .content
        .as_str();
    assert!(shell_active_tasks.contains("use holon task list for the full list"));
    assert!(shell_active_tasks
        .contains("status: use holon task status task-shell-check for lifecycle details"));
    for hidden in [
        "TaskStatus",
        "TaskInput",
        "TaskStop",
        "ListTasks",
        "GetAgent",
        "ListSubagents",
    ] {
        assert!(
            !shell_prompt.rendered_system_prompt.contains(hidden),
            "shell rendered_system_prompt must not mention hidden tool {hidden}"
        );
        assert!(
            !shell_active_tasks.contains(hidden),
            "shell active_tasks must not mention hidden tool {hidden}"
        );
    }

    let no_shell_prompt = build_effective_prompt(
        &storage,
        &session,
        &execution,
        &message,
        &ContextConfig::default(),
        dir.path(),
        dir.path(),
        &identity,
        LoadedAgentsMd::default(),
        LoadedAgentMemory::default(),
        &SkillsRuntimeView::default(),
        &no_shell_tools,
        None,
    )
    .unwrap();
    let no_shell_active_tasks = no_shell_prompt
        .context_sections
        .iter()
        .find(|s| s.name == "active_tasks")
        .expect("active_tasks section for no-shell profile")
        .content
        .as_str();
    assert!(no_shell_active_tasks.contains("use ListTasks for the full list"));
    assert!(no_shell_active_tasks
        .contains("status: use TaskStatus(task-shell-check) for lifecycle details"));
    assert!(no_shell_prompt
        .rendered_system_prompt
        .contains("`TaskStatus`"));
    assert!(no_shell_prompt
        .rendered_system_prompt
        .contains("never `GetAgent` for transcript dumps"));
}
