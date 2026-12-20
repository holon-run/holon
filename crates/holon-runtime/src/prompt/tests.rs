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
