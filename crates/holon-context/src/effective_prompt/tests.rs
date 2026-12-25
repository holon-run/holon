use std::path::PathBuf;

use holon_domain::{
    AgentKind, AgentOwnership, AgentProfilePreset, AgentRegistryStatus, AgentVisibility,
    AgentsMdKind, AgentsMdSource, AuthorityClass, MessageBody, MessageKind, MessageOrigin,
    Priority,
};

use crate::PromptLayout;

use super::*;

#[derive(Clone)]
struct PromptFixture {
    identity: AgentIdentityView,
    agent_home: PathBuf,
    execution: ExecutionSnapshot,
    loaded_agents_md: LoadedAgentsMd,
    rendered: RenderedPrompt,
}

impl std::ops::Deref for PromptFixture {
    type Target = RenderedPrompt;

    fn deref(&self) -> &Self::Target {
        &self.rendered
    }
}

impl std::ops::DerefMut for PromptFixture {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.rendered
    }
}

impl PromptFixture {
    fn render_dump(&self) -> String {
        self.rendered.render_dump(
            &self.agent_home,
            &self.identity,
            &self.execution,
            &self.loaded_agents_md,
        )
    }

    fn with_media_tool_defaults(mut self, tools: &[ToolSpec]) -> Self {
        self.rendered
            .with_media_tool_defaults(&self.execution, tools);
        self
    }
}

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

fn sample_cache_identity() -> PromptCacheIdentity {
    PromptCacheIdentity {
        agent_id: "default".into(),
        prompt_cache_key: "default".into(),
        context_fingerprint: "fingerprint-default".into(),
        compression_epoch: 1,
    }
}

fn sample_execution_snapshot() -> ExecutionSnapshot {
    ExecutionSnapshot {
        profile: holon_system::ExecutionProfile::default(),
        policy: holon_system::ExecutionProfile::default().policy_snapshot(),
        attached_workspaces: vec![],
        workspace_id: Some("workspace-1".into()),
        workspace_anchor: PathBuf::from("/repo"),
        execution_root: PathBuf::from("/repo"),
        cwd: PathBuf::from("/repo/src"),
        execution_root_id: Some("canonical_root:workspace-1".into()),
        projection_kind: Some(holon_system::types::WorkspaceProjectionKind::CanonicalRoot),
        access_mode: Some(holon_system::types::WorkspaceAccessMode::SharedRead),
        worktree_root: None,
        execution_roots: Vec::new(),
    }
}

#[test]
fn prompt_dump_includes_topology_and_ids() {
    let prompt = PromptFixture {
        identity: sample_identity(),
        agent_home: PathBuf::from("/tmp/agent-home"),
        execution: ExecutionSnapshot {
            profile: holon_system::ExecutionProfile::default(),
            policy: holon_system::ExecutionProfile::default().policy_snapshot(),
            attached_workspaces: vec![],
            workspace_id: Some("workspace-1".into()),
            workspace_anchor: PathBuf::from("/repo"),
            execution_root: PathBuf::from("/repo"),
            cwd: PathBuf::from("/repo/src"),
            execution_root_id: Some("canonical_root:workspace-1".into()),
            projection_kind: Some(holon_system::types::WorkspaceProjectionKind::CanonicalRoot),
            access_mode: Some(holon_system::types::WorkspaceAccessMode::SharedRead),
            worktree_root: None,
            execution_roots: Vec::new(),
        },
        loaded_agents_md: LoadedAgentsMd {
            user_global_source: None,
            agent_source: Some(AgentsMdSource {
                scope: holon_domain::AgentsMdScope::Agent,
                kind: AgentsMdKind::AgentsMd,
                path: PathBuf::from("/tmp/agent-home/AGENTS.md"),
                content: "agent guidance".into(),
                truncated: false,
                total_chars: "agent guidance".chars().count(),
            }),
            workspace_source: Some(AgentsMdSource {
                scope: holon_domain::AgentsMdScope::Workspace,
                kind: AgentsMdKind::ClaudeMdFallback,
                path: PathBuf::from("/repo/CLAUDE.md"),
                content: "workspace guidance".into(),
                truncated: false,
                total_chars: "workspace guidance".chars().count(),
            }),
            ..LoadedAgentsMd::default()
        }
        .into(),
        rendered: RenderedPrompt {
            cache_identity: sample_cache_identity(),
            system_sections: vec![
                PromptSection {
                    name: "test_section".to_string(),
                    id: "test-stable-id-123".to_string(),
                    content: "Test content here".to_string(),
                    stability: PromptStability::Stable,
                    layout: PromptLayout::SharedPrefix,
                },
                PromptSection {
                    name: "agent_agents_md".to_string(),
                    id: "agent_agents_md".to_string(),
                    content: "agent guidance".to_string(),
                    stability: PromptStability::AgentScoped,
                    layout: PromptLayout::ScopedSuffix,
                },
            ],
            context_sections: vec![PromptSection {
                name: "context_section".to_string(),
                id: "ctx-id-456".to_string(),
                content: "Context content".to_string(),
                stability: PromptStability::AgentScoped,
                layout: PromptLayout::ScopedSuffix,
            }],
            rendered_system_prompt: "rendered system".to_string(),
            rendered_context_attachment: "rendered context".to_string(),
            projection_owner: ProjectionOwner::AgentLifecycle {
                agent_id: "default".into(),
            },
            projection_binding: None,
            projection_turn_id: None,
            projection_evidence: ProjectionEvidenceIndex::new(),
            context_plan_evidence: ContextPlanEvidence {
                total_budget_estimated_tokens: 100,
                allocated_estimated_tokens: 20,
                decisions: vec![crate::planner::ContextPlanDecision {
                    candidate_id: "context_section".to_string(),
                    section_name: "context_section".to_string(),
                    requested_estimated_tokens: 40,
                    minimum_estimated_tokens: 10,
                    allocated_estimated_tokens: 20,
                    outcome: crate::planner::ContextPlanOutcome::Truncated,
                    reason: crate::planner::ContextPlanReason::TruncatedToRemainingBudget,
                }],
            },
            agents_md_warnings: Vec::new(),
        },
    };

    let dump = prompt.render_dump();

    assert!(dump.contains("## Prompt Topology"));
    assert!(dump.contains("Agent home: /tmp/agent-home"));
    assert!(dump.contains("Workspace anchor: /repo"));
    assert!(dump.contains("Execution root: /repo"));
    assert!(dump.contains("Cwd: /repo/src"));
    assert!(dump.contains("User-global AGENTS.md: not evaluated"));
    assert!(dump.contains("Agent AGENTS.md: /tmp/agent-home/AGENTS.md (AGENTS.md)"));
    assert!(dump.contains("Workspace AGENTS.md: /repo/CLAUDE.md (CLAUDE.md fallback)"));
    assert!(dump.contains("Section inventory:"));
    assert!(dump.contains("  - system: total=2, stable=1, agent_scoped=1, turn_scoped=0"));
    assert!(dump.contains("  - context: total=1, stable=0, agent_scoped=1, turn_scoped=0"));
    assert!(dump.contains("Rendered system chars: 15"));
    assert!(dump.contains("Rendered context chars: 16"));
    assert!(dump.contains(
        "#1 [test_section] (id: test-stable-id-123, stability: Stable, cache scope: included"
    ));
    assert!(dump.contains(
        "#1 [context_section] (id: ctx-id-456, stability: AgentScoped, cache scope: included"
    ));
    assert!(dump.contains("Context budget plan:"));
    assert!(dump.contains("total estimated tokens: 100"));
    assert!(dump.contains(
        "[context_section] section=context_section outcome=truncated reason=truncated_to_remaining_budget requested=40 minimum=10 allocated=20"
    ));
    assert!(dump.contains("Shared system prefix: sections=1, chars="));
    assert!(dump.contains("[test_section][id: test-stable-id-123][Stable][SharedPrefix]"));
    assert!(dump.contains("[context_section][id: ctx-id-456][AgentScoped][ScopedSuffix]"));
    assert!(dump.contains("agent guidance"));
}

#[test]
fn media_defaults_keep_route_identifiers_out_of_system_and_cache_scope() {
    let prompt = PromptFixture {
        identity: sample_identity(),
        agent_home: PathBuf::from("/tmp/agent-home"),
        execution: sample_execution_snapshot(),
        loaded_agents_md: LoadedAgentsMd::default().into(),
        rendered: RenderedPrompt {
            cache_identity: sample_cache_identity(),
            system_sections: Vec::new(),
            context_sections: Vec::new(),
            rendered_system_prompt: String::new(),
            rendered_context_attachment: String::new(),
            projection_owner: ProjectionOwner::AgentLifecycle {
                agent_id: "default".into(),
            },
            projection_binding: None,
            projection_turn_id: None,
            projection_evidence: ProjectionEvidenceIndex::new(),
            context_plan_evidence: ContextPlanEvidence::default(),
            agents_md_warnings: Vec::new(),
        },
    };
    assert!(prompt
        .clone()
        .with_media_tool_defaults(&[])
        .system_sections
        .is_empty());
    let media_tools = [
        holon_tools::builtins::view_image::definition()
            .unwrap()
            .spec,
        holon_tools::builtins::generate_image::definition()
            .unwrap()
            .spec,
    ];
    assert_eq!(media_tools.len(), 2);
    for visible_tools in [
        vec![holon_tools::names::VIEW_IMAGE],
        vec![holon_tools::names::GENERATE_IMAGE],
        vec![
            holon_tools::names::VIEW_IMAGE,
            holon_tools::names::GENERATE_IMAGE,
        ],
    ] {
        let tools = media_tools
            .iter()
            .filter(|tool| visible_tools.contains(&tool.name.as_str()))
            .cloned()
            .collect::<Vec<_>>();
        let first = prompt.clone().with_media_tool_defaults(&tools);
        assert!(first.context_sections.is_empty());
        assert!(first
            .rendered_system_prompt
            .contains("omission preserves configured/default routing"));
        assert!(first
            .rendered_system_prompt
            .contains("Exact overrides do not silently fall back"));
        assert!(first
            .rendered_system_prompt
            .contains("rejected overrides report callable route candidates"));
        assert!(!first
            .rendered_system_prompt
            .contains("ListModelProviders/ListProviderModels"));
        assert!(!first
            .rendered_system_prompt
            .contains("default candidate: available"));
        assert!(!first
            .rendered_system_prompt
            .contains("default candidate: unavailable"));
        if visible_tools.contains(&holon_tools::names::GENERATE_IMAGE) {
            assert!(first
                .rendered_system_prompt
                .contains("final output_format defaults to PNG"));
        }
        let repeated = first.clone().with_media_tool_defaults(&tools);
        assert_eq!(repeated.system_sections.len(), 1);
        assert_eq!(
            first.rendered_system_prompt,
            repeated.rendered_system_prompt
        );
        assert_eq!(
            first.cache_identity.prompt_cache_key,
            repeated.cache_identity.prompt_cache_key
        );
        assert_eq!(
            first.cache_identity.context_fingerprint,
            repeated.cache_identity.context_fingerprint
        );
    }
    let mut canonical = prompt;
    canonical.system_sections = build_system_sections(
        &sample_identity(),
        &sample_message(),
        Path::new("/repo"),
        &LoadedAgentsMd::default(),
        &LoadedAgentMemory::default(),
        &SkillsRuntimeView::default(),
        &media_tools,
        ToolPromptContext::default(),
    );
    let prefix = shared_prefix_fingerprint(&canonical.system_sections);
    let updated = canonical.with_media_tool_defaults(&media_tools);
    assert_eq!(
        updated.system_sections.last().unwrap().name,
        "response_language"
    );
    assert_eq!(prefix, shared_prefix_fingerprint(&updated.system_sections));
    let media = updated
        .system_sections
        .iter()
        .find(|section| section.name == "media_tool_defaults")
        .unwrap();
    assert_eq!(media.layout, PromptLayout::ScopedSuffix);
    assert_eq!(
        updated.rendered_system_prompt,
        render_sections(&updated.system_sections)
    );
}

#[test]
fn history_reprojection_budget_uses_only_remaining_context_budget() {
    let mut prompt = PromptFixture {
        identity: sample_identity(),
        agent_home: PathBuf::from("/tmp/agent-home"),
        execution: sample_execution_snapshot(),
        loaded_agents_md: LoadedAgentsMd::default().into(),
        rendered: RenderedPrompt {
            cache_identity: sample_cache_identity(),
            system_sections: Vec::new(),
            context_sections: Vec::new(),
            rendered_system_prompt: String::new(),
            rendered_context_attachment: String::new(),
            projection_owner: ProjectionOwner::AgentLifecycle {
                agent_id: "default".into(),
            },
            projection_binding: None,
            projection_turn_id: None,
            projection_evidence: ProjectionEvidenceIndex::new(),
            context_plan_evidence: ContextPlanEvidence {
                total_budget_estimated_tokens: 100,
                allocated_estimated_tokens: 90,
                decisions: vec![
                    crate::planner::ContextPlanDecision {
                        candidate_id: "current_input".into(),
                        section_name: "current_input".into(),
                        requested_estimated_tokens: 70,
                        minimum_estimated_tokens: 70,
                        allocated_estimated_tokens: 70,
                        outcome: crate::planner::ContextPlanOutcome::Full,
                        reason: crate::planner::ContextPlanReason::SelectedFull,
                    },
                    crate::planner::ContextPlanDecision {
                        candidate_id: "recent_turns".into(),
                        section_name: "recent_turns".into(),
                        requested_estimated_tokens: 20,
                        minimum_estimated_tokens: 0,
                        allocated_estimated_tokens: 20,
                        outcome: crate::planner::ContextPlanOutcome::Full,
                        reason: crate::planner::ContextPlanReason::SelectedFull,
                    },
                ],
            },
            agents_md_warnings: Vec::new(),
        },
    };

    assert_eq!(prompt.history_reprojection_budget(64), 30);
    prompt.context_plan_evidence.total_budget_estimated_tokens = 20;
    assert_eq!(prompt.history_reprojection_budget(64), 0);
}

#[test]
fn prompt_dump_marks_turn_scoped_sections_as_turn_only() {
    let prompt = PromptFixture {
        identity: sample_identity(),
        agent_home: PathBuf::from("/tmp/agent-home"),
        execution: sample_execution_snapshot(),
        loaded_agents_md: LoadedAgentsMd::default().into(),
        rendered: RenderedPrompt {
            cache_identity: sample_cache_identity(),
            system_sections: vec![PromptSection {
                name: "constrained_repair".to_string(),
                id: "constrained_repair".to_string(),
                content: "limit edits to src/prompt/mod.rs".to_string(),
                stability: PromptStability::TurnScoped,
                layout: PromptLayout::ScopedSuffix,
            }],
            context_sections: vec![PromptSection {
                name: "current_input".to_string(),
                id: "current_input".to_string(),
                content: "inspect prompt assembly".to_string(),
                stability: PromptStability::TurnScoped,
                layout: PromptLayout::ScopedSuffix,
            }],
            rendered_system_prompt: "rendered turn system".to_string(),
            rendered_context_attachment: "rendered turn context".to_string(),
            projection_owner: ProjectionOwner::AgentLifecycle {
                agent_id: "default".into(),
            },
            projection_binding: None,
            projection_turn_id: None,
            projection_evidence: ProjectionEvidenceIndex::new(),
            context_plan_evidence: ContextPlanEvidence::default(),
            agents_md_warnings: Vec::new(),
        },
    };

    let dump = prompt.render_dump();

    assert!(dump.contains("  - system: total=1, stable=0, agent_scoped=0, turn_scoped=1"));
    assert!(dump.contains("  - context: total=1, stable=0, agent_scoped=0, turn_scoped=1"));
    assert!(dump.contains("Shared system prefix: sections=0, chars=0, fingerprint="));
    assert!(dump.contains(
        "#1 [constrained_repair] (id: constrained_repair, stability: TurnScoped, cache scope: turn-only"
    ));
    assert!(dump.contains(
        "#1 [current_input] (id: current_input, stability: TurnScoped, cache scope: turn-only"
    ));
}

#[test]
fn projection_manifest_uses_unified_weighted_token_estimator_for_system_and_context() {
    let long_cjk = "中文上下文预算规划测试文本内容。".repeat(120); // 1,920 CJK chars
    let expected_tokens = crate::budget::estimate_text_tokens(&long_cjk);
    // Must not underestimate 4-6x like naive chars/4 (1920/4 = 480); 1.4 tok/char => 2,688.
    assert_eq!(expected_tokens, 2_688);

    let ctx_section = PromptSection {
        name: "current_input".to_string(),
        id: "current_input".to_string(),
        content: long_cjk.clone(),
        stability: PromptStability::TurnScoped,
        layout: PromptLayout::ScopedSuffix,
    };
    let expected_ctx_section_tokens = crate::budget::estimate_section_tokens(&ctx_section);
    let plan = crate::planner::plan_context(
        vec![crate::planner::ContextCandidate::new(
            ctx_section.clone(),
            Some(ctx_section.clone()),
            crate::planner::ContextCandidatePolicy {
                priority: crate::planner::RetentionPriority::Critical,
                drop_tier: crate::planner::DropTier::Last,
                render_order: 100,
                pinned: true,
            },
        )],
        10_000,
    )
    .unwrap();

    let prompt = PromptFixture {
        identity: sample_identity(),
        agent_home: PathBuf::from("/tmp/agent-home"),
        execution: sample_execution_snapshot(),
        loaded_agents_md: LoadedAgentsMd::default(),
        rendered: RenderedPrompt {
            cache_identity: sample_cache_identity(),
            system_sections: vec![PromptSection {
                name: "identity".to_string(),
                id: "identity".to_string(),
                content: long_cjk.clone(),
                stability: PromptStability::Stable,
                layout: PromptLayout::SharedPrefix,
            }],
            context_sections: plan.sections,
            rendered_system_prompt: long_cjk.clone(),
            rendered_context_attachment: long_cjk,
            projection_owner: ProjectionOwner::AgentLifecycle {
                agent_id: "default".into(),
            },
            projection_binding: None,
            projection_turn_id: None,
            projection_evidence: ProjectionEvidenceIndex::new(),
            context_plan_evidence: plan.evidence,
            agents_md_warnings: Vec::new(),
        },
    };

    let manifest = prompt.projection_manifest();
    let sys_entry = manifest
        .system_sections
        .iter()
        .find(|s| s.section_name == "identity")
        .expect("system section");
    let ctx_entry = manifest
        .context_sections
        .iter()
        .find(|s| s.section_name == "current_input")
        .expect("context section");
    assert_eq!(sys_entry.allocated_estimated_tokens, expected_tokens);
    assert_eq!(
        ctx_entry.allocated_estimated_tokens,
        expected_ctx_section_tokens
    );
    // Both system and context sections use the exact same weighted estimator;
    // the only difference is the real "## current_input\n...\n\n" framing.
    assert!(
        ctx_entry.allocated_estimated_tokens >= sys_entry.allocated_estimated_tokens
            && ctx_entry.allocated_estimated_tokens - sys_entry.allocated_estimated_tokens <= 8
    );

    // Real section framing overhead uses "## {name}\n{content}\n\n" and linear truncation fits.
    let sec = PromptSection {
        name: "notes".into(),
        id: "notes".into(),
        content: "中文内容".repeat(50),
        stability: PromptStability::AgentScoped,
        layout: PromptLayout::ScopedSuffix,
    };
    assert_eq!(
        crate::budget::estimate_section_tokens(&sec),
        crate::budget::estimate_text_tokens(&format!("## {}\n{}\n\n", sec.name, sec.content))
    );
    let truncated =
        crate::budget::truncate_section_content("prefix: ", &sec.content, 40, Some(" [cut]"));
    assert!(crate::budget::estimate_text_tokens(&truncated) <= 40);
    assert!(truncated.ends_with("... [cut]"));
}

#[test]
fn oversized_agents_md_truncates_workspace_with_notice_and_prompts_agent_compaction() {
    let single_oversized_tail = "SINGLE_FILE_TAIL_SENTINEL";
    let single_oversized = format!("{}{single_oversized_tail}", "a".repeat(16_100));
    let single_total_chars = single_oversized.chars().count();
    let mut workspace_source = AgentsMdSource {
        scope: holon_domain::AgentsMdScope::Workspace,
        kind: AgentsMdKind::AgentsMd,
        path: PathBuf::from("/repo/AGENTS.md"),
        content: single_oversized.clone(),
        truncated: false,
        total_chars: single_total_chars,
    };
    workspace_source.truncate_to_budget(holon_domain::AGENTS_MD_FILE_SOFT_LIMIT_CHARS);
    let single_loaded = LoadedAgentsMd {
        workspace_source: Some(workspace_source),
        workspace_status: holon_domain::AgentsMdLoadStatus::Loaded,
        ..LoadedAgentsMd::default()
    };

    let single_prompt = RenderedPrompt::assemble(
        &AgentState::new("default"),
        &sample_execution_snapshot(),
        &sample_message(),
        Path::new("/repo"),
        &sample_identity(),
        &single_loaded,
        &LoadedAgentMemory::default(),
        &SkillsRuntimeView::default(),
        &[],
        ToolPromptContext::default(),
        None,
        Vec::new(),
        ProjectionEvidenceIndex::new(),
        ContextPlanEvidence::default(),
    );
    assert_eq!(single_prompt.agents_md_warnings.len(), 1);
    assert_eq!(
        single_prompt.agents_md_warnings[0].kind,
        "file_soft_limit_exceeded"
    );
    assert_eq!(
        single_prompt.agents_md_warnings[0].char_count,
        single_total_chars
    );
    assert!(
        !single_prompt
            .rendered_system_prompt
            .contains(single_oversized_tail),
        "oversized workspace AGENTS.md tail must be truncated on injection"
    );
    assert!(single_prompt
        .rendered_system_prompt
        .contains("truncated at the auto-load budget"));
    assert!(single_prompt
        .rendered_system_prompt
        .contains(&format!("of {single_total_chars} characters")));
    let dump = single_prompt.render_dump(
        Path::new("/tmp/agent-home"),
        &sample_identity(),
        &sample_execution_snapshot(),
        &single_loaded,
    );
    assert!(dump.contains("AGENTS.md budget warnings:"));
    assert!(dump.contains("file_soft_limit_exceeded"));
    assert!(dump.contains(&format!("total_chars={single_total_chars}, truncated=true")));

    // Three layers each under 16,000 chars (12,000 each = 36,000 > 32,000 combined)
    let make_layer = |marker: &str| format!("{}{marker}", "b".repeat(12_000));
    let user_body = make_layer("USER_LAYER_TAIL");
    let agent_body = make_layer("AGENT_LAYER_TAIL");
    let ws_body = make_layer("WORKSPACE_LAYER_TAIL");
    let combined_loaded = LoadedAgentsMd {
        user_global_source: Some(AgentsMdSource {
            scope: holon_domain::AgentsMdScope::UserGlobal,
            kind: AgentsMdKind::AgentsMd,
            path: PathBuf::from("/home/user/.agents/AGENTS.md"),
            total_chars: user_body.chars().count(),
            content: user_body.clone(),
            truncated: false,
        }),
        user_global_status: holon_domain::AgentsMdLoadStatus::Loaded,
        agent_source: Some(AgentsMdSource {
            scope: holon_domain::AgentsMdScope::Agent,
            kind: AgentsMdKind::AgentsMd,
            path: PathBuf::from("/tmp/agent-home/AGENTS.md"),
            total_chars: agent_body.chars().count(),
            content: agent_body.clone(),
            truncated: false,
        }),
        agent_status: holon_domain::AgentsMdLoadStatus::Loaded,
        workspace_source: Some(AgentsMdSource {
            scope: holon_domain::AgentsMdScope::Workspace,
            kind: AgentsMdKind::AgentsMd,
            path: PathBuf::from("/repo/AGENTS.md"),
            total_chars: ws_body.chars().count(),
            content: ws_body.clone(),
            truncated: false,
        }),
        workspace_status: holon_domain::AgentsMdLoadStatus::Loaded,
    };
    let combined_prompt = RenderedPrompt::assemble(
        &AgentState::new("default"),
        &sample_execution_snapshot(),
        &sample_message(),
        Path::new("/repo"),
        &sample_identity(),
        &combined_loaded,
        &LoadedAgentMemory::default(),
        &SkillsRuntimeView::default(),
        &[],
        ToolPromptContext::default(),
        None,
        Vec::new(),
        ProjectionEvidenceIndex::new(),
        ContextPlanEvidence::default(),
    );
    assert_eq!(combined_prompt.agents_md_warnings.len(), 1);
    assert_eq!(
        combined_prompt.agents_md_warnings[0].kind,
        "total_soft_limit_exceeded"
    );
    assert!(combined_prompt.rendered_system_prompt.contains(&user_body));
    assert!(combined_prompt.rendered_system_prompt.contains(&agent_body));
    assert!(combined_prompt.rendered_system_prompt.contains(&ws_body));
    assert!(combined_prompt
        .rendered_system_prompt
        .contains("[budget notice:"));
    assert!(combined_prompt
        .rendered_system_prompt
        .contains("32000-character combined budget"));
    assert!(combined_prompt
        .rendered_system_prompt
        .contains("memory/operator.md"));
}
