use std::{collections::BTreeMap, path::PathBuf, sync::Arc};

use chrono::{Duration, Utc};
use holon_domain::{
    work_item_scheduling::{
        WorkItemCandidateClass, WorkItemFocus, WorkItemSchedulingProjection,
        WorkItemSchedulingReasonCode,
    },
    ActiveSkillRecord, ActiveWorkspaceEntry, AgentIdentityView, AgentKind, AgentMemorySource,
    AgentOwnership, AgentProfilePreset, AgentRegistryStatus, AgentState, AgentVisibility,
    AgentsMdKind, AgentsMdScope, AgentsMdSource, AuthorityClass, BriefRecord, ContextConfig,
    ContextEpisodeRecord, EpisodeBoundaryReason, LiveInputBatchRecord, LiveInputSafePoint,
    LoadedAgentMemory, LoadedAgentsMd, MessageBody, MessageEnvelope, MessageKind, MessageOrigin,
    Priority, ProjectionRecoveryNotice, SkillActivationSource, SkillActivationState,
    SkillCatalogEntry, SkillScope, SkillsRuntimeView, TaskKind, TaskRecord, TaskStatus, ToolSpec,
    TurnRecord, TurnReplayProvenance, WorkItemReadiness, WorkItemRecord, WorkItemSchedulingState,
    WorkItemState, WorktreeSession, AGENT_HOME_WORKSPACE_ID,
};
use holon_system::{
    ExecutionProfile, ExecutionSnapshot, WorkspaceAccessMode, WorkspaceProjectionKind,
};

use crate::{
    assembly::{assemble_context, ContextAssemblyInput, RecoveryContext},
    assert_stability_monotonic,
    effective_prompt::RenderedPrompt,
    fingerprint::digest,
    first_stability_monotonicity_violation,
    history::{CapturedHistory, ProjectionHistoryObservations, TurnHistoryObservations},
    is_stability_monotonic,
    provider_request::build_provider_turn_request,
    records::CapturedRecords,
    render::work_items::ContextWorkQueue,
    section, shared_prefix_len,
    tools::ToolPromptContext,
    PromptStability,
};

#[derive(Default)]
struct EmptyHistory;

impl TurnHistoryObservations for EmptyHistory {
    fn message_belongs_to_turn(&self, _: &TurnRecord, _: &str) -> bool {
        false
    }

    fn brief_text<'a>(&'a self, brief: &'a BriefRecord) -> &'a str {
        &brief.text
    }

    fn trigger_summary_valid(&self, _: &TurnRecord) -> bool {
        true
    }
}

impl ProjectionHistoryObservations for EmptyHistory {
    fn assigned_turn_for_message(&self, _: &str) -> Option<&str> {
        None
    }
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

fn sample_execution() -> ExecutionSnapshot {
    let profile = ExecutionProfile::default();
    ExecutionSnapshot {
        profile: profile.clone(),
        policy: profile.policy_snapshot(),
        attached_workspaces: Vec::new(),
        workspace_id: Some("ws-main".into()),
        workspace_anchor: PathBuf::from("/workspace/repo"),
        execution_root: PathBuf::from("/workspace/repo"),
        cwd: PathBuf::from("/workspace/repo"),
        execution_root_id: Some("canonical_root:ws-main".into()),
        projection_kind: Some(WorkspaceProjectionKind::CanonicalRoot),
        access_mode: Some(WorkspaceAccessMode::SharedRead),
        worktree_root: None,
        execution_roots: Vec::new(),
    }
}

fn sample_agents_md() -> LoadedAgentsMd {
    LoadedAgentsMd {
        user_global_source: Some(AgentsMdSource {
            scope: AgentsMdScope::UserGlobal,
            kind: AgentsMdKind::AgentsMd,
            path: PathBuf::from("/home/operator/.agents/AGENTS.md"),
            content: "Prefer concise answers.".into(),
            truncated: false,
            total_chars: "Prefer concise answers.".chars().count(),
        }),
        agent_source: Some(AgentsMdSource {
            scope: AgentsMdScope::Agent,
            kind: AgentsMdKind::AgentsMd,
            path: PathBuf::from("/agent-home/AGENTS.md"),
            content: "Keep edits minimal.".into(),
            truncated: false,
            total_chars: "Keep edits minimal.".chars().count(),
        }),
        workspace_source: Some(AgentsMdSource {
            scope: AgentsMdScope::Workspace,
            kind: AgentsMdKind::AgentsMd,
            path: PathBuf::from("/workspace/repo/AGENTS.md"),
            content: "Run cargo check before opening a PR.".into(),
            truncated: false,
            total_chars: "Run cargo check before opening a PR.".chars().count(),
        }),
        ..LoadedAgentsMd::default()
    }
}

fn sample_memory() -> LoadedAgentMemory {
    LoadedAgentMemory {
        operator_source: Some(AgentMemorySource {
            path: PathBuf::from("/agent-home/memory/operator.md"),
            content: "Reply in Chinese.".into(),
            total_chars: 17,
            truncated: false,
        }),
        self_source: Some(AgentMemorySource {
            path: PathBuf::from("/agent-home/memory/self.md"),
            content: "Track active work items.".into(),
            total_chars: 24,
            truncated: false,
        }),
        ..LoadedAgentMemory::default()
    }
}

fn sample_skills(include_active: bool) -> SkillsRuntimeView {
    SkillsRuntimeView {
        discoverable_skills: vec![SkillCatalogEntry {
            skill_id: "workspace:review".into(),
            root_id: "workspace:root".into(),
            skill_dir: "review".into(),
            name: "review".into(),
            description: "Evidence-backed review workflow".into(),
            path: PathBuf::from("/workspace/repo/skills/review/SKILL.md"),
            scope: SkillScope::Workspace,
        }]
        .into(),
        active_skills: if include_active {
            vec![ActiveSkillRecord {
                skill_id: "workspace:review".into(),
                name: "review".into(),
                path: PathBuf::from("/workspace/repo/skills/review/SKILL.md"),
                scope: SkillScope::Workspace,
                agent_id: "default".into(),
                activation_source: SkillActivationSource::ImplicitFromCatalog,
                activation_state: SkillActivationState::TurnActive,
                activated_at_turn: 4,
            }]
        } else {
            Vec::new()
        },
        ..SkillsRuntimeView::default()
    }
}

fn sample_episodes() -> Vec<Arc<ContextEpisodeRecord>> {
    let base = Utc::now();
    vec![
        Arc::new(ContextEpisodeRecord {
            id: "ep_alpha_cache".into(),
            agent_id: "default".into(),
            workspace_id: AGENT_HOME_WORKSPACE_ID.into(),
            created_at: base - Duration::hours(4),
            finalized_at: base - Duration::hours(3),
            start_turn_index: 1,
            end_turn_index: 2,
            start_message_count: Some(1),
            end_message_count: Some(4),
            boundary_reason: EpisodeBoundaryReason::WaitBoundary,
            current_work_item_id: Some("work_alpha".into()),
            objective: Some("Optimize zephyr prefix layering".into()),
            work_summary: Some("zephyr stabilization".into()),
            scope_hints: Vec::new(),
            source_turn_ids: vec!["turn-1".into()],
            source_refs: vec!["turn:turn-1".into()],
            generated_by: None,
            working_set_files: vec!["crates/holon-context/src/assembly.rs".into()],
            decisions: Vec::new(),
            carry_forward: Vec::new(),
            waiting_on: Vec::new(),
        }),
        Arc::new(ContextEpisodeRecord {
            id: "ep_beta_transport".into(),
            agent_id: "default".into(),
            workspace_id: AGENT_HOME_WORKSPACE_ID.into(),
            created_at: base - Duration::hours(2),
            finalized_at: base - Duration::hours(1),
            start_turn_index: 3,
            end_turn_index: 4,
            start_message_count: Some(5),
            end_message_count: Some(8),
            boundary_reason: EpisodeBoundaryReason::WaitBoundary,
            current_work_item_id: Some("work_beta".into()),
            objective: Some("Repair quasar separator joins".into()),
            work_summary: Some("quasar separator cleanup".into()),
            scope_hints: Vec::new(),
            source_turn_ids: vec!["turn-3".into()],
            source_refs: vec!["turn:turn-3".into()],
            generated_by: None,
            working_set_files: vec![
                "crates/holon-provider/src/provider/transports/openai/chat/plan.rs".into(),
            ],
            decisions: Vec::new(),
            carry_forward: Vec::new(),
            waiting_on: Vec::new(),
        }),
    ]
}

fn sample_task(id: &str, summary: &str) -> TaskRecord {
    let now = Utc::now();
    TaskRecord {
        id: id.into(),
        agent_id: "default".into(),
        kind: TaskKind::CommandTask,
        status: TaskStatus::Running,
        created_at: now,
        updated_at: now,
        parent_message_id: None,
        work_item_id: Some("work_current".into()),
        summary: Some(summary.into()),
        detail: Some(serde_json::json!({
            "cmd": "cargo test",
            "workdir": "/workspace/repo",
        })),
        recovery: None,
    }
}

fn sample_agent(with_worktree: bool, with_recovery_notice: bool) -> AgentState {
    let mut agent = AgentState::new("default");
    if with_worktree {
        agent.worktree_session = Some(WorktreeSession {
            original_cwd: PathBuf::from("/workspace/repo"),
            original_branch: "main".into(),
            worktree_path: PathBuf::from("/workspace/worktree-5562"),
            worktree_branch: "task-5562".into(),
        });
    }
    if with_recovery_notice {
        agent.active_workspace_entry = Some(ActiveWorkspaceEntry {
            workspace_id: holon_domain::agent_home_workspace_id(&agent.id),
            workspace_anchor: PathBuf::from("/agent-home"),
            execution_root_id: "agent_home".into(),
            execution_root: PathBuf::from("/agent-home"),
            projection_kind: WorkspaceProjectionKind::CanonicalRoot,
            access_mode: WorkspaceAccessMode::ExclusiveWrite,
            cwd: PathBuf::from("/agent-home"),
            occupancy_id: None,
            projection_metadata: None,
        });
        agent.projection_recovery_notice = Some(Box::new(ProjectionRecoveryNotice {
            old_execution_root_id: "git_worktree_root:old".into(),
            old_execution_root: PathBuf::from("/workspace/missing-worktree"),
            old_workspace_id: None,
            last_known_repo: None,
            last_known_branch: None,
            last_known_head_commit: None,
            unavailable_reason: None,
        }));
    }
    agent
}

fn operator_msg(id: &str, text: &str) -> MessageEnvelope {
    let mut msg = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: Some("operator:jolestar".into()),
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text { text: text.into() },
    );
    msg.id = id.into();
    msg
}

fn event_msg(id: &str, origin: MessageOrigin, text: &str) -> MessageEnvelope {
    let mut msg = MessageEnvelope::new(
        "default",
        MessageKind::WebhookEvent,
        origin,
        AuthorityClass::IntegrationSignal,
        Priority::Normal,
        MessageBody::Text { text: text.into() },
    );
    msg.id = id.into();
    msg
}

struct AssembleParams<'a> {
    agent: &'a AgentState,
    execution: &'a ExecutionSnapshot,
    skills: &'a SkillsRuntimeView,
    message: &'a MessageEnvelope,
    episodes: &'a [Arc<ContextEpisodeRecord>],
    active_tasks: &'a [TaskRecord],
    current_work_item: Option<&'a WorkItemRecord>,
    notes: Option<&'a str>,
    mcp_usage: Option<String>,
    include_media_tools: bool,
    current_turn: Option<&'a TurnRecord>,
    recovery_source: Option<RecoveryContext<'a>>,
    recovered_inputs: &'a Vec<MessageEnvelope>,
}

fn build_full_rendered_prompt(params: AssembleParams<'_>) -> RenderedPrompt {
    let config = ContextConfig {
        prompt_budget_estimated_tokens: 16_384,
        max_relevant_episodes: 2,
        ..ContextConfig::default()
    };
    let history = EmptyHistory;
    let plans = BTreeMap::new();
    let work_queue = ContextWorkQueue {
        current: params.current_work_item.cloned(),
        ..Default::default()
    };
    let recovered_inputs = params.recovered_inputs;
    let operator_lookup = move |turn_id: &str| {
        if turn_id == "turn-replay-1" {
            CapturedRecords::new(recovered_inputs)
        } else {
            CapturedRecords::empty()
        }
    };
    let input = ContextAssemblyInput {
        admission_planning: false,
        config: &config,
        agent: params.agent,
        execution: params.execution,
        skills: params.skills,
        current_message: params.message,
        current_input_notice: None,
        continuation: None,
        recovery_source: params.recovery_source,
        continuation_anchor_messages: &[],
        history: CapturedHistory {
            observations: &history,
            turn_records: CapturedRecords::empty(),
            messages: CapturedRecords::empty(),
            briefs: CapturedRecords::empty(),
            tools: CapturedRecords::empty(),
            transcript: CapturedRecords::empty(),
        },
        active_wait_conditions: &[],
        episodes: params.episodes,
        work_queue: &work_queue,
        current_work_item: work_queue.current.as_ref(),
        active_task_count: params.active_tasks.len(),
        active_tasks: params.active_tasks,
        task_inspection_surface: crate::render::tasks::TaskInspectionSurface::HolonCli,
        plan_observations: &plans,
        notes: params.notes,
        current_turn: params.current_turn,
        current_input_projection: None,
        completion_report: &|_| None,
        render_pending_task_results: &|| None,
        operator_inputs: &operator_lookup,
        command_preview: holon_tools::helpers::command_preview,
        current_work_scheduling: |item, _| WorkItemSchedulingProjection {
            work_item: item.clone(),
            scheduling_state: WorkItemSchedulingState::Runnable,
            readiness: WorkItemReadiness::Runnable,
            candidate_class: WorkItemCandidateClass::CurrentRunnable,
            focus: WorkItemFocus::Current,
            is_current: true,
            is_runnable: true,
            has_active_waits: false,
            has_active_task_waits: false,
            has_triggered_waits: false,
            last_triggered_at: None,
            current_todo: None,
            active_wait_conditions: Vec::new(),
            reason_code: WorkItemSchedulingReasonCode::Runnable,
            diagnostics: Vec::new(),
        },
        max_active_work_refs: 12,
    };

    let assembly = assemble_context(&input, config.prompt_budget_estimated_tokens, false)
        .expect("context assembly should succeed");

    let mut tools = vec![ToolSpec {
        name: "ExecCommand".into(),
        description: "Run a shell command".into(),
        input_schema: serde_json::json!({"type": "object"}),
        freeform_grammar: None,
    }];
    if params.include_media_tools {
        tools.push(
            holon_tools::builtins::view_image::definition()
                .expect("view_image tool spec")
                .spec,
        );
    }

    let mut prompt = RenderedPrompt::assemble(
        params.agent,
        params.execution,
        params.message,
        std::path::Path::new("/workspace/repo"),
        &sample_identity(),
        &sample_agents_md(),
        &sample_memory(),
        params.skills,
        &tools,
        ToolPromptContext::default(),
        params.mcp_usage,
        assembly.plan.sections,
        assembly.projection_evidence,
        assembly.plan.evidence,
    );
    if params.include_media_tools {
        prompt.with_media_tool_defaults(params.execution, &tools);
    }
    prompt
}

#[test]
fn stability_monotonicity_helper_detects_violations() {
    let valid_system = vec![
        section("identity", PromptStability::Stable, "sys".into()),
        section(
            "agent_contract",
            PromptStability::AgentScoped,
            "agent".into(),
        ),
        section("response_language", PromptStability::Stable, "lang".into()),
    ];
    let valid_context = vec![
        section("agent", PromptStability::AgentScoped, "a".into()),
        section("context_contract", PromptStability::AgentScoped, "c".into()),
        section("event_turn", PromptStability::TurnScoped, "e".into()),
        section("current_input", PromptStability::TurnScoped, "i".into()),
    ];
    assert!(is_stability_monotonic(&valid_system, &valid_context));
    assert_stability_monotonic(&valid_system, &valid_context);

    // TurnScoped inside system followed by AgentScoped in system.
    let bad_system = vec![
        section("event_turn", PromptStability::TurnScoped, "e".into()),
        section("agent_contract", PromptStability::AgentScoped, "a".into()),
    ];
    let (turn_sec, non_turn_sec) =
        first_stability_monotonicity_violation(&bad_system, &valid_context)
            .expect("violation expected");
    assert_eq!(turn_sec.id, "event_turn");
    assert_eq!(non_turn_sec.id, "agent_contract");

    // TurnScoped in context followed by AgentScoped in context.
    let bad_context = vec![
        section("agent", PromptStability::AgentScoped, "a".into()),
        section("current_work_item", PromptStability::TurnScoped, "w".into()),
        section("context_contract", PromptStability::AgentScoped, "c".into()),
    ];
    let (turn_sec, non_turn_sec) =
        first_stability_monotonicity_violation(&valid_system, &bad_context)
            .expect("violation expected");
    assert_eq!(turn_sec.id, "current_work_item");
    assert_eq!(non_turn_sec.id, "context_contract");
}

#[test]
fn known_context_candidate_policies_have_unique_ids_and_non_overlapping_render_orders() {
    use std::collections::BTreeSet;

    let mut ids = BTreeSet::new();
    let mut orders = BTreeSet::new();
    for &(id, _, _, render_order) in crate::assembly::KNOWN_CONTEXT_CANDIDATE_POLICIES {
        assert!(ids.insert(id), "duplicate candidate policy id `{id}`");
        assert!(
            orders.insert(render_order),
            "duplicate render_order {render_order} for candidate `{id}`"
        );
        assert!(
            (10..=40).contains(&render_order) || (45..=195).contains(&render_order),
            "candidate `{id}` render_order {render_order} falls outside documented 10..=40 / 45..=195 zones"
        );
    }
}

#[test]
fn arbitrary_input_combinations_are_stability_monotonic_with_response_language_last() {
    let execution = sample_execution();
    let episodes = sample_episodes();
    let work_item =
        WorkItemRecord::new("default", "Stabilize prompt layering", WorkItemState::Open);
    let tasks = vec![sample_task("task-1", "Run cargo test")];

    let recovered_msg = operator_msg("msg-recovered-op", "Recovered operator instruction");
    let mut replay_turn = TurnRecord::new("default", "turn-replay-1", 5);
    replay_turn.replay = Some(TurnReplayProvenance {
        source_message_id: "msg-origin".into(),
        source_turn_id: "turn-origin".into(),
        reason: "provider_recovery".into(),
        prior_terminal: None,
    });
    replay_turn.input_message_ids = vec![recovered_msg.id.clone()];
    replay_turn.live_input_batches = vec![LiveInputBatchRecord {
        activation_id: "act-1".into(),
        safe_point: LiveInputSafePoint::new("act-1", 1),
        cutoff: Utc::now(),
        max_items: 8,
        max_bytes: 24 * 1024,
        rendered_bytes: 0,
        result_identities: Vec::new(),
        ordinary_message_ids: vec!["msg-live-1".into()],
        items: vec![holon_domain::IdleInputBatchItem {
            message_id: "msg-live-1".into(),
            source_ref: "message:msg-live-1".into(),
            rendered: "Live operator follow-up".into(),
        }],
    }];

    let root_msg = operator_msg("msg-root", "Original task root");
    let mut source_turn = TurnRecord::new("default", "turn-source-1", 4);
    source_turn.input_message_ids = vec![root_msg.id.clone()];
    source_turn.live_input_batches = vec![LiveInputBatchRecord {
        activation_id: "act-source".into(),
        safe_point: LiveInputSafePoint::new("act-source", 1),
        cutoff: Utc::now(),
        max_items: 8,
        max_bytes: 24 * 1024,
        rendered_bytes: 0,
        result_identities: Vec::new(),
        ordinary_message_ids: vec!["msg-source-live".into()],
        items: vec![holon_domain::IdleInputBatchItem {
            message_id: "msg-source-live".into(),
            source_ref: "message:msg-source-live".into(),
            rendered: "Source turn live input".into(),
        }],
    }];
    let source_turns = [source_turn];
    let recovered_inputs = vec![recovered_msg];

    let message_cases = [
        (
            "ordinary_operator",
            operator_msg("msg-op", "Continue optimizing zephyr layering."),
            false,
            false,
        ),
        (
            "constrained_repair",
            operator_msg(
                "msg-repair",
                "Fix only file: crates/holon-context/src/assembly.rs for zephyr. Run exactly: cargo test",
            ),
            false,
            true,
        ),
        (
            "event_turn_webhook",
            event_msg(
                "msg-event-webhook",
                MessageOrigin::Webhook {
                    source: "github".into(),
                    event_type: Some("check_suite".into()),
                },
                "GitHub check_suite completed for zephyr",
            ),
            true,
            false,
        ),
        (
            "event_turn_timer",
            event_msg(
                "msg-event-timer",
                MessageOrigin::Timer {
                    timer_id: "timer-5562".into(),
                },
                "Scheduled timer fired for quasar",
            ),
            true,
            false,
        ),
    ];

    for (case_name, msg, expect_event_turn, expect_constrained_repair) in message_cases {
        for (with_mcp, with_media, with_recovery) in [
            (false, false, false),
            (true, false, false),
            (true, true, true),
        ] {
            let agent = sample_agent(true, with_recovery);
            let skills = sample_skills(true);
            let recovery_source = with_recovery.then_some(RecoveryContext {
                root_message: &root_msg,
                predecessor_attempt_id: "attempt-1",
                predecessors: &[],
                source_turns: &source_turns,
            });
            let prompt = build_full_rendered_prompt(AssembleParams {
                agent: &agent,
                execution: &execution,
                skills: &skills,
                message: &msg,
                episodes: &episodes,
                active_tasks: &tasks,
                current_work_item: Some(&work_item),
                notes: Some("Agent home notes catalog: release-notes.md"),
                mcp_usage: with_mcp.then(|| "Use bound MCP connector tools explicitly.".into()),
                include_media_tools: with_media,
                current_turn: with_recovery.then_some(&replay_turn),
                recovery_source,
                recovered_inputs: &recovered_inputs,
            });

            // 1. system_sections has 0 TurnScoped sections and ends with response_language.
            assert!(
                prompt
                    .system_sections
                    .iter()
                    .all(|s| s.stability != PromptStability::TurnScoped),
                "case={case_name}: system_sections must never contain TurnScoped sections"
            );
            assert_eq!(
                prompt.system_sections.last().map(|s| s.name.as_str()),
                Some("response_language"),
                "case={case_name}: response_language must be last in system_sections"
            );
            if with_mcp {
                let conn_idx = prompt
                    .system_sections
                    .iter()
                    .position(|s| s.name == "connector_usage_contract")
                    .expect("connector_usage_contract should be present");
                let lang_idx = prompt
                    .system_sections
                    .iter()
                    .position(|s| s.name == "response_language")
                    .expect("response_language should be present");
                assert!(
                    conn_idx < lang_idx,
                    "case={case_name}: connector_usage_contract must precede response_language"
                );
            }

            // 2. Full system_sections + context_sections is strictly stability-monotonic,
            // and every emitted context section is explicitly registered (no u16::MAX fallback).
            assert_stability_monotonic(&prompt.system_sections, &prompt.context_sections);
            for sec in &prompt.context_sections {
                assert!(
                    crate::assembly::KNOWN_CONTEXT_CANDIDATE_POLICIES
                        .iter()
                        .any(|&(known_id, _, _, _)| known_id == sec.id),
                    "case={case_name}: context section `{}` is missing an explicit policy entry",
                    sec.id
                );
            }

            // 3. Check exact section placements and stabilities in context_sections.
            let ctx_names: Vec<&str> = prompt
                .context_sections
                .iter()
                .map(|s| s.name.as_str())
                .collect();
            let pos = |name: &str| {
                ctx_names
                    .iter()
                    .position(|n| *n == name)
                    .unwrap_or_else(|| {
                        panic!("case={case_name}: missing `{name}` in {ctx_names:?}")
                    })
            };
            let stability_of = |name: &str| {
                prompt
                    .context_sections
                    .iter()
                    .find(|s| s.name == name)
                    .unwrap_or_else(|| panic!("case={case_name}: missing `{name}`"))
                    .stability
            };

            // AgentScoped prefix 10..=40 in order:
            let agent_scoped_expected = [
                "agent",
                "execution_environment",
                "worktree_session",
                "skills_catalog",
                "agent_home_notes_catalog",
                "context_contract",
            ];
            for name in agent_scoped_expected {
                assert_eq!(
                    stability_of(name),
                    PromptStability::AgentScoped,
                    "case={case_name}: `{name}` must be AgentScoped"
                );
            }
            for pair in agent_scoped_expected.windows(2) {
                assert!(
                    pos(pair[0]) < pos(pair[1]),
                    "case={case_name}: `{}` must precede `{}`",
                    pair[0],
                    pair[1]
                );
            }

            // Relabeled TurnScoped sections:
            for name in [
                "active_tasks",
                "relevant_episode_memory",
                "active_skills",
                "current_work_item",
            ] {
                assert_eq!(
                    stability_of(name),
                    PromptStability::TurnScoped,
                    "case={case_name}: `{name}` must be TurnScoped"
                );
                assert!(
                    pos("context_contract") < pos(name),
                    "case={case_name}: `context_contract` must precede `{name}`"
                );
            }

            if expect_event_turn {
                let sec = prompt
                    .context_sections
                    .iter()
                    .find(|s| s.name == "event_turn")
                    .expect("event_turn must be in context_sections");
                assert_eq!(sec.stability, PromptStability::TurnScoped);
                assert!(sec
                    .content
                    .contains("overrides broader default guidance for this turn"));
                assert!(pos("context_contract") < pos("event_turn"));
                assert!(pos("event_turn") < pos("current_work_item"));
            } else {
                assert!(!ctx_names.contains(&"event_turn"));
            }

            if expect_constrained_repair {
                let sec = prompt
                    .context_sections
                    .iter()
                    .find(|s| s.name == "constrained_repair")
                    .expect("constrained_repair must be in context_sections");
                assert_eq!(sec.stability, PromptStability::TurnScoped);
                assert!(sec
                    .content
                    .contains("overrides broader default guidance for this turn"));
                assert!(pos("context_contract") < pos("constrained_repair"));
                assert!(pos("constrained_repair") < pos("current_work_item"));
            } else {
                assert!(!ctx_names.contains(&"constrained_repair"));
            }

            if with_recovery {
                assert_eq!(
                    stability_of("workspace_recovery"),
                    PromptStability::TurnScoped
                );
                assert!(pos("context_contract") < pos("workspace_recovery"));
                assert!(pos("workspace_recovery") < pos("current_work_item"));

                // recovered_operator_inputs has explicit policy (Critical, Last, 194)
                // between recovery_input_batches (192) and current_live_input_batches (195).
                assert_eq!(
                    stability_of("recovered_operator_inputs"),
                    PromptStability::TurnScoped
                );
                assert!(pos("recovery_input_batches") < pos("recovered_operator_inputs"));
                assert!(pos("recovered_operator_inputs") < pos("current_live_input_batches"));
            }
        }
    }
}

#[test]
fn cross_turn_dynamic_changes_keep_cache_key_anthropic_prefix_and_openai_prefix_constant() {
    let agent = sample_agent(true, false);
    let execution = sample_execution();
    let episodes = sample_episodes();
    let work_item = WorkItemRecord::new(
        "default",
        "Preserve KV cache across turns",
        WorkItemState::Open,
    );

    let empty_recovered = Vec::new();
    let baseline = build_full_rendered_prompt(AssembleParams {
        agent: &agent,
        execution: &execution,
        skills: &sample_skills(false),
        message: &operator_msg("msg-base", "Investigate zephyr behavior."),
        episodes: &episodes,
        active_tasks: &[],
        current_work_item: Some(&work_item),
        notes: Some("Agent home notes catalog: notes.md"),
        mcp_usage: Some("Use bound connectors via MCP.".into()),
        include_media_tools: false,
        current_turn: None,
        recovery_source: None,
        recovered_inputs: &empty_recovered,
    });

    // Variant 1: background active tasks list changes (0 -> 2 running tasks).
    let with_tasks = build_full_rendered_prompt(AssembleParams {
        agent: &agent,
        execution: &execution,
        skills: &sample_skills(false),
        message: &operator_msg("msg-tasks", "Investigate zephyr behavior."),
        episodes: &episodes,
        active_tasks: &[
            sample_task("task-a", "Run unit tests"),
            sample_task("task-b", "Run lint"),
        ],
        current_work_item: Some(&work_item),
        notes: Some("Agent home notes catalog: notes.md"),
        mcp_usage: Some("Use bound connectors via MCP.".into()),
        include_media_tools: false,
        current_turn: None,
        recovery_source: None,
        recovered_inputs: &empty_recovered,
    });
    assert!(with_tasks
        .context_sections
        .iter()
        .any(|s| s.name == "active_tasks"));

    // Variant 2: user message flips relevant_episode_memory ranking (beta first instead of alpha).
    let flipped_episode = build_full_rendered_prompt(AssembleParams {
        agent: &agent,
        execution: &execution,
        skills: &sample_skills(false),
        message: &operator_msg("msg-ep", "Inspect quasar separator joins."),
        episodes: &episodes,
        active_tasks: &[],
        current_work_item: Some(&work_item),
        notes: Some("Agent home notes catalog: notes.md"),
        mcp_usage: Some("Use bound connectors via MCP.".into()),
        include_media_tools: false,
        current_turn: None,
        recovery_source: None,
        recovered_inputs: &empty_recovered,
    });
    let base_ep = baseline
        .context_sections
        .iter()
        .find(|s| s.name == "relevant_episode_memory")
        .expect("baseline should have relevant_episode_memory");
    let flipped_ep = flipped_episode
        .context_sections
        .iter()
        .find(|s| s.name == "relevant_episode_memory")
        .expect("flipped should have relevant_episode_memory");
    assert_ne!(
        base_ep.content, flipped_ep.content,
        "test fixture must actually change episode ranking"
    );

    // Variant 3: switching from ordinary operator turn to event_turn (and active_skills).
    let event_turn = build_full_rendered_prompt(AssembleParams {
        agent: &agent,
        execution: &execution,
        skills: &sample_skills(true),
        message: &event_msg(
            "msg-webhook",
            MessageOrigin::Webhook {
                source: "github".into(),
                event_type: Some("pull_request_review".into()),
            },
            "Review comment posted on PR",
        ),
        episodes: &episodes,
        active_tasks: &[sample_task("task-c", "Background CI watcher")],
        current_work_item: Some(&work_item),
        notes: Some("Agent home notes catalog: notes.md"),
        mcp_usage: Some("Use bound connectors via MCP.".into()),
        include_media_tools: false,
        current_turn: None,
        recovery_source: None,
        recovered_inputs: &empty_recovered,
    });
    assert!(event_turn
        .context_sections
        .iter()
        .any(|s| s.name == "event_turn"));
    assert!(event_turn
        .context_sections
        .iter()
        .any(|s| s.name == "active_skills"));

    // Variant 4: constrained_repair operator turn.
    let constrained = build_full_rendered_prompt(AssembleParams {
        agent: &agent,
        execution: &execution,
        skills: &sample_skills(false),
        message: &operator_msg(
            "msg-constrained",
            "Edit only file: crates/holon-context/src/assembly.rs. Run exactly: cargo test",
        ),
        episodes: &episodes,
        active_tasks: &[],
        current_work_item: Some(&work_item),
        notes: Some("Agent home notes catalog: notes.md"),
        mcp_usage: Some("Use bound connectors via MCP.".into()),
        include_media_tools: false,
        current_turn: None,
        recovery_source: None,
        recovered_inputs: &empty_recovered,
    });
    assert!(constrained
        .context_sections
        .iter()
        .any(|s| s.name == "constrained_repair"));

    let extract_invariants = |prompt: &RenderedPrompt| {
        let req = build_provider_turn_request(prompt, Vec::new(), None, None)
            .expect("provider turn request should build");
        // Anthropic stable system prefix: all system_blocks + non-TurnScoped context_blocks + breakpoints.
        let anthropic_stable_prefix: Vec<(String, PromptStability, bool)> = req
            .prompt_frame
            .system_blocks
            .iter()
            .chain(
                req.prompt_frame
                    .context_blocks
                    .iter()
                    .filter(|b| b.stability != PromptStability::TurnScoped),
            )
            .map(|b| (b.text.clone(), b.stability, b.cache_breakpoint))
            .collect();

        // Confirm breakpoints sit at SharedPrefix end and end of AgentScoped context.
        let shared_end = shared_prefix_len(&prompt.system_sections);
        assert!(shared_end > 0);
        assert!(req.prompt_frame.system_blocks[shared_end - 1].cache_breakpoint);
        let stable_ctx_count = req
            .prompt_frame
            .context_blocks
            .iter()
            .take_while(|b| b.stability != PromptStability::TurnScoped)
            .count();
        assert!(stable_ctx_count > 0);
        assert!(req.prompt_frame.context_blocks[stable_ctx_count - 1].cache_breakpoint);

        // OpenAI system + contiguous AgentScoped context prefix fingerprint.
        let openai_system = req.prompt_frame.system_prompt.clone();
        let full_context_wire: String = req
            .prompt_frame
            .context_blocks
            .iter()
            .map(|b| b.text.as_str())
            .collect();
        assert_eq!(full_context_wire, prompt.rendered_context_attachment);
        assert!(
            !full_context_wire.contains("\n\n\n\n"),
            "rendered context blocks must not contain four-newline separators"
        );
        let stable_context_prefix: String = req
            .prompt_frame
            .context_blocks
            .iter()
            .take_while(|b| b.stability != PromptStability::TurnScoped)
            .map(|b| b.text.as_str())
            .collect();
        assert!(
            full_context_wire.starts_with(&stable_context_prefix),
            "context wire must start with exact contiguous AgentScoped context prefix"
        );
        let openai_prefix_fingerprint = digest(&(&openai_system, &stable_context_prefix));

        (
            prompt.cache_identity.prompt_cache_key.clone(),
            anthropic_stable_prefix,
            openai_prefix_fingerprint,
        )
    };

    let (base_key, base_anthropic, base_openai) = extract_invariants(&baseline);
    for (label, variant) in [
        ("active_tasks_changed", &with_tasks),
        ("episode_ranking_flipped", &flipped_episode),
        ("event_turn_with_active_skills", &event_turn),
        ("constrained_repair", &constrained),
    ] {
        let (key, anthropic, openai) = extract_invariants(variant);
        assert_eq!(key, base_key, "variant={label}: prompt_cache_key drifted");
        assert_eq!(
            anthropic, base_anthropic,
            "variant={label}: Anthropic stable system prefix/breakpoints drifted"
        );
        assert_eq!(
            openai, base_openai,
            "variant={label}: OpenAI system + AgentScoped context prefix fingerprint drifted"
        );
        assert_ne!(
            variant.cache_identity.context_fingerprint, baseline.cache_identity.context_fingerprint,
            "variant={label}: full context_fingerprint must still reflect turn-scoped differences"
        );
    }
}
