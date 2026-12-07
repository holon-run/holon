use super::*;
use crate::section;
use std::path::PathBuf;

#[test]
fn borrowed_sections_preserve_canonical_json_bytes_and_stability_filter() {
    let sections = [
        PromptStability::Stable,
        PromptStability::AgentScoped,
        PromptStability::TurnScoped,
    ]
    .into_iter()
    .enumerate()
    .map(|(index, stability)| PromptSection {
        content: "\"\\\n\t\u{0000}中文🙂".into(),
        id: "id".into(),
        layout: if index == 0 {
            PromptLayout::SharedPrefix
        } else {
            PromptLayout::ScopedSuffix
        },
        name: "name".into(),
        stability,
    })
    .collect::<Vec<_>>();
    for stable_only in [false, true] {
        let legacy = sections
            .iter()
            .filter(|s| !stable_only || s.stability != PromptStability::TurnScoped)
            .collect::<Vec<_>>();
        let expected = serde_json::to_vec(&serde_json::to_value(legacy).unwrap()).unwrap();
        assert_eq!(
            serde_json::to_vec(&Sections {
                sections: &sections,
                stable_only
            })
            .unwrap(),
            expected
        );
    }
    assert_eq!(
        serde_json::to_vec(&Sections {
            sections: &[],
            stable_only: true
        })
        .unwrap(),
        b"[]"
    );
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
fn streamed_fingerprints_match_canonical_payloads() {
    use sha2::{Digest, Sha256};

    for (index, text) in [
        String::new(),
        "\"\\\n\t\r\u{0000}".into(),
        "中文🙂\u{2028}".into(),
        "long prompt section ".repeat(4096),
    ]
    .into_iter()
    .enumerate()
    {
        let mut session = AgentState::new("agent-\"中文");
        session.working_memory.compression_epoch = index as u64;
        let mut execution = sample_execution_snapshot();
        execution.cwd.push(format!("round-{index}"));
        let system = vec![
            section("stable", PromptStability::Stable, text.clone()),
            section("turn", PromptStability::TurnScoped, text.clone()),
        ];
        let context = vec![
            section("agent", PromptStability::AgentScoped, text.clone()),
            section("turn", PromptStability::TurnScoped, text),
        ];
        let tools = if index == 0 {
            vec![]
        } else {
            vec![ToolSpec {
                name: "tool-\"中文".into(),
                description: "description\n".into(),
                input_schema: json!({"z": [null, true, 1.5], "a": {"z": 2, "a": "中"}}),
                freeform_grammar: Some(holon_domain::ToolFreeformGrammar {
                    syntax: "lark".into(),
                    definition: "start: \"test\"".into(),
                }),
            }]
        };
        let legacy_context = json!({
            "agent_id": session.id,
            "compression_epoch": session.working_memory.compression_epoch,
            "execution_semantics": execution_semantic_cache_payload(&execution),
            "system_sections": system,
            "context_sections": context,
            "tools": tools,
        });
        let expected = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&legacy_context).unwrap())
        );
        assert_eq!(
            prompt_context_fingerprint(&session, &execution, &system, &context, &tools),
            expected
        );
        let identity = PromptCacheIdentity {
            agent_id: session.id.clone(),
            compression_epoch: session.working_memory.compression_epoch,
            prompt_cache_key: String::new(),
            context_fingerprint: String::new(),
        };
        assert_eq!(
            reprojected_context_fingerprint(&identity, &execution, &system, &context, &tools),
            expected
        );
        let stable_system = system
            .iter()
            .filter(|s| s.stability != PromptStability::TurnScoped)
            .collect::<Vec<_>>();
        let stable_context = context
            .iter()
            .filter(|s| s.stability != PromptStability::TurnScoped)
            .collect::<Vec<_>>();
        let legacy_scope = json!({
            "agent_id": session.id,
            "execution_semantics": execution_semantic_cache_payload(&execution),
            "stable_system_sections": stable_system,
            "stable_context_sections": stable_context,
            "tools": tools,
        });
        assert_eq!(
            prompt_cache_scope_fingerprint(&session, &execution, &system, &context, &tools),
            format!(
                "{:x}",
                Sha256::digest(serde_json::to_vec(&legacy_scope).unwrap())
            )
        );
        let sections = system.iter().chain(&context).collect::<Vec<_>>();
        assert_eq!(
            section_fingerprint(&sections),
            format!(
                "{:x}",
                Sha256::digest(serde_json::to_vec(&sections).unwrap())
            )
        );
    }
}

#[test]
fn layout_and_tool_schema_changes_invalidate_full_and_scoped_identity() {
    let execution = sample_execution_snapshot();
    let system = vec![
        crate::shared_section(
            "contract",
            PromptStability::Stable,
            "same rendered bytes".into(),
        ),
        crate::section(
            "agent",
            PromptStability::AgentScoped,
            "same scoped suffix".into(),
        ),
    ];
    let tool = ToolSpec {
        name: "ExecCommand".into(),
        description: "Run a command".into(),
        input_schema: json!({"type": "object"}),
        freeform_grammar: None,
    };
    let tools = vec![tool.clone()];
    let original_context = context("agent-one", 0, &execution, &system, &[], &tools);
    let original_scope = scope("agent-one", &execution, &system, &[], &tools);
    let mut scoped_layout = system.clone();
    scoped_layout[0].layout = PromptLayout::ScopedSuffix;
    assert_eq!(render_sections(&system), render_sections(&scoped_layout));
    assert_ne!(
        original_context,
        context("agent-one", 0, &execution, &scoped_layout, &[], &tools)
    );
    assert_ne!(
        original_scope,
        scope("agent-one", &execution, &scoped_layout, &[], &tools)
    );
    let mut changed_tool = tool;
    changed_tool.input_schema = json!({"type": "object", "required": ["cmd"]});
    let changed_tools = vec![changed_tool];
    assert_ne!(
        original_context,
        context("agent-one", 0, &execution, &system, &[], &changed_tools)
    );
    assert_ne!(
        original_scope,
        scope("agent-one", &execution, &system, &[], &changed_tools)
    );
    assert_ne!(
        original_scope,
        scope("agent-two", &execution, &system, &[], &tools)
    );
}

#[test]
fn prompt_cache_scope_and_diagnostics_separate_stable_agent_and_turn_scoped_sections() {
    let mut session = AgentState::new("default");
    session.turn_index = 1;
    let execution = sample_execution_snapshot();
    let tools = vec![ToolSpec {
        name: "ExecCommand".into(),
        description: "Run a command".into(),
        input_schema: serde_json::json!({"type": "object"}),
        freeform_grammar: None,
    }];
    let first_system = vec![
        section("identity", PromptStability::Stable, "stable system".into()),
        section(
            "event_turn",
            PromptStability::TurnScoped,
            "first event metadata".into(),
        ),
    ];
    let first_context = vec![
        section(
            "working_memory",
            PromptStability::AgentScoped,
            "durable plan one".into(),
        ),
        section(
            "current_input",
            PromptStability::TurnScoped,
            "first operator prompt".into(),
        ),
    ];
    let first_scope =
        prompt_cache_scope_fingerprint(&session, &execution, &first_system, &first_context, &tools);
    let first_full =
        prompt_context_fingerprint(&session, &execution, &first_system, &first_context, &tools);
    let first_diag = prompt_cache_scope_diagnostics(&first_system, &first_context);

    // Changing only TurnScoped sections and turn_index changes the full context
    // fingerprint and turn-scoped diagnostics, but keeps cache scope stable.
    session.turn_index = 2;
    let second_system = vec![
        section("identity", PromptStability::Stable, "stable system".into()),
        section(
            "event_turn",
            PromptStability::TurnScoped,
            "second event metadata".into(),
        ),
    ];
    let second_context = vec![
        section(
            "working_memory",
            PromptStability::AgentScoped,
            "durable plan one".into(),
        ),
        section(
            "current_input",
            PromptStability::TurnScoped,
            "second operator prompt".into(),
        ),
    ];
    let second_scope = prompt_cache_scope_fingerprint(
        &session,
        &execution,
        &second_system,
        &second_context,
        &tools,
    );
    let second_full = prompt_context_fingerprint(
        &session,
        &execution,
        &second_system,
        &second_context,
        &tools,
    );
    let second_diag = prompt_cache_scope_diagnostics(&second_system, &second_context);

    assert_ne!(first_full, second_full);
    assert_eq!(first_scope, second_scope);
    assert_eq!(
        prompt_cache_key(&session.id, &first_scope),
        prompt_cache_key(&session.id, &second_scope)
    );
    assert_eq!(first_diag.cacheable_system_sections, 1);
    assert_eq!(first_diag.cacheable_context_sections, 1);
    assert_eq!(first_diag.turn_scoped_system_sections, 1);
    assert_eq!(first_diag.turn_scoped_context_sections, 1);
    assert_eq!(
        first_diag.cacheable_system_fingerprint,
        second_diag.cacheable_system_fingerprint
    );
    assert_eq!(
        first_diag.cacheable_context_fingerprint,
        second_diag.cacheable_context_fingerprint
    );
    assert_ne!(
        first_diag.turn_scoped_fingerprint,
        second_diag.turn_scoped_fingerprint
    );

    // Changing either a Stable system section or an AgentScoped context section invalidates scope.
    let mut changed_stable = second_system.clone();
    changed_stable[0].content = "changed stable system".into();
    let changed_stable_scope = prompt_cache_scope_fingerprint(
        &session,
        &execution,
        &changed_stable,
        &second_context,
        &tools,
    );
    assert_ne!(second_scope, changed_stable_scope, "case=stable_system");
    assert_ne!(
        prompt_cache_key(&session.id, &second_scope),
        prompt_cache_key(&session.id, &changed_stable_scope),
        "case=stable_system"
    );

    let mut changed_agent = second_context.clone();
    changed_agent[0].content = "durable plan two".into();
    let changed_agent_scope = prompt_cache_scope_fingerprint(
        &session,
        &execution,
        &second_system,
        &changed_agent,
        &tools,
    );
    assert_ne!(second_scope, changed_agent_scope, "case=agent_context");
    assert_ne!(
        prompt_cache_key(&session.id, &second_scope),
        prompt_cache_key(&session.id, &changed_agent_scope),
        "case=agent_context"
    );
}

#[test]
fn prompt_cache_key_tracks_workspace_path_semantics_but_ignores_root_bookkeeping_id() {
    let session = AgentState::new("default");
    let system_sections = vec![section(
        "identity",
        PromptStability::Stable,
        "stable system".into(),
    )];
    let context_sections = vec![section(
        "working_memory",
        PromptStability::AgentScoped,
        "durable plan".into(),
    )];
    let base_execution = sample_execution_snapshot();
    let base_scope = prompt_cache_scope_fingerprint(
        &session,
        &base_execution,
        &system_sections,
        &context_sections,
        &[],
    );

    let mut bookkeeping_only = base_execution.clone();
    bookkeeping_only.execution_root_id = Some("canonical_root:workspace-2".into());
    let bookkeeping_scope = prompt_cache_scope_fingerprint(
        &session,
        &bookkeeping_only,
        &system_sections,
        &context_sections,
        &[],
    );
    assert_eq!(base_scope, bookkeeping_scope, "case=bookkeeping_id_only");

    let mut changed_paths = base_execution;
    changed_paths.workspace_anchor = PathBuf::from("/other-repo");
    changed_paths.execution_root = PathBuf::from("/other-repo");
    changed_paths.cwd = PathBuf::from("/other-repo/src");
    let changed_paths_scope = prompt_cache_scope_fingerprint(
        &session,
        &changed_paths,
        &system_sections,
        &context_sections,
        &[],
    );
    assert_ne!(base_scope, changed_paths_scope, "case=workspace_paths");
}
