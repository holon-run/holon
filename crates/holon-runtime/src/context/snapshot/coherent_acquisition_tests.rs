use super::*;
use crate::{
    domain::execution_protocol::ExecutionProtocolState,
    projection_eval::HistorySelector,
    runtime::mutation_owner::PublicationToken,
    runtime_db::context_inputs::ContextDurableRead,
    types::{BriefContentSource, BriefContentSourceRelation, BriefKind, Priority, TurnOwner},
};
use std::cell::{Cell, RefCell};

fn message(text: &str) -> MessageEnvelope {
    MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text { text: text.into() },
    )
}
fn captured(agent: &AgentState, limit: usize) -> CapturedAgentContext {
    CapturedAgentContext {
        input_evidence: None,
        work: None,
        tasks: None,
        scheduling: None,
        token: PublicationToken {
            identity_incarnation: 1,
            owner_epoch: 1,
            generation: 1,
        },
        identity: None,
        state: Arc::new(agent.clone()),
        episode_candidate_limit: limit,
        episodes: vec![],
    }
}
fn append_turn(storage: &AppStorage, id: &str, index: u64, work: &WorkItemRecord, text: &str) {
    let mut input = message(text);
    input.turn_id = Some(id.into());
    input.work_item_id = Some(work.id.clone());
    storage.append_message(&input).unwrap();
    let mut entry = TranscriptEntry::new(
        "default",
        TranscriptEntryKind::AssistantRound,
        Some(1),
        None,
        serde_json::json!({"turn_id":id,"blocks":[{"type":"text","text":text}]}),
    );
    entry.created_at = chrono::DateTime::from_timestamp(i64::try_from(index).unwrap(), 0).unwrap();
    storage.append_transcript_entry(&entry).unwrap();
    let mut brief = BriefRecord::new("default", BriefKind::Result, "stored fallback", None, None);
    brief.turn_id = Some(id.into());
    brief.work_item_id = Some(work.id.clone());
    brief.content_source = BriefContentSource::TranscriptEntry {
        entry_id: entry.id.clone(),
        relation: BriefContentSourceRelation::Finalizes,
    };
    storage.append_brief(&brief).unwrap();
    let mut turn = TurnRecord::new("default", id, index);
    turn.created_at = entry.created_at;
    turn.owner = Some(TurnOwner::WorkItem {
        work_item_id: work.id.clone(),
    });
    turn.current_work_item_id = Some(work.id.clone());
    turn.input_message_ids.push(input.id.clone());
    turn.produced_brief_ids.push(brief.id);
    turn.trigger = Some(crate::types::TurnTriggerSummary::from_message(&input));
    storage.append_turn(&turn).unwrap();
}
struct Resources {
    calls: Cell<usize>,
    notes: RefCell<String>,
}
impl ContextResources for Resources {
    fn plan(&self, _: &WorkItemRecord) -> Result<Option<WorkItemPlanArtifact>> {
        self.calls.set(self.calls.get() + 1);
        Ok(None)
    }
    fn notes(&self) -> Option<String> {
        self.calls.set(self.calls.get() + 1);
        Some(self.notes.borrow().clone())
    }
}

#[test]
fn both_history_windows_and_brief_dependencies_use_one_view_then_select_without_capabilities() {
    let directory = tempfile::tempdir().unwrap();
    let storage = AppStorage::new_for_test(directory.path()).unwrap();
    let work_a = WorkItemRecord::new("default", "owner A", crate::types::WorkItemState::Open);
    let work_b = WorkItemRecord::new("default", "owner B", crate::types::WorkItemState::Open);
    storage.append_work_item(&work_a).unwrap();
    storage.append_work_item(&work_b).unwrap();
    let current_message = message("current mandatory root");
    let mut agent = AgentState::new("default");
    agent.current_work_item_id = Some(work_a.id.clone());
    agent.current_execution_binding = Some(crate::types::WorkItemExecutionBinding {
        activation_id: Some("fixture-activation".into()),
        admission_provenance: None,
        source_message_id: current_message.id.clone(),
        turn_id: "fixture-current-turn".into(),
        owner: Some(TurnOwner::WorkItem {
            work_item_id: work_a.id.clone(),
        }),
        work_item_id: Some(work_a.id.clone()),
        claimed_work_revision: Some(work_a.revision),
    });
    storage.write_agent_for_fixture(&agent).unwrap();
    append_turn(&storage, "turn-a", 1, &work_a, "owner-A-original-body");
    append_turn(&storage, "turn-b", 2, &work_b, "agent-tail-B-original-body");
    let config = ContextConfig {
        recent_messages: 1,
        recent_briefs: 0,
        recent_episode_candidates: 2,
        prompt_budget_estimated_tokens: 64_000,
        ..ContextConfig::default()
    };
    let history_policy = ContextHistoryPreparation {
        work_item_scoped_window: 64,
        window_source: "env",
    };
    let execution = super::super::tests::execution_snapshot_for(&agent);
    let resident = captured(&agent, 2);
    let db = storage.runtime_db().unwrap().unwrap();
    let mut connection = db.connection().unwrap();
    let read = connection
        .transaction_with_behavior(rusqlite::TransactionBehavior::Deferred)
        .unwrap();
    // The next commit changes canonical turn/brief/transcript evidence while
    // the reader's first SELECT pins the older WAL view.
    let _: i64 = read
        .query_row("SELECT COUNT(*) FROM agent_states", [], |row| row.get(0))
        .unwrap();
    append_turn(
        &storage,
        "turn-a-late",
        3,
        &work_a,
        "late-A-must-not-enter-snapshot",
    );
    let durable = acquire_durable_context(
        &ContextDurableRead::new(&read, "default"),
        &agent,
        &execution,
        &SkillsRuntimeView::default(),
        &current_message,
        None,
        &config,
        history_policy,
        &resident,
    )
    .unwrap();
    assert_eq!(durable.data.history.turn_records.len(), 1);
    assert_eq!(durable.data.history.turn_records[0].turn_id, "turn-a");
    assert_eq!(
        durable.data.history_selection.selector,
        HistorySelector::WorkItemScoped
    );
    assert_eq!(
        durable.data.history_selection.window_scope,
        "work_item_owner"
    );
    assert_eq!(durable.data.history_selection.window_limit, 64);
    assert_eq!(durable.data.history_selection.window_source, "env");
    assert_eq!(durable.data.history_selection.turns_loaded, 1);
    read.commit().unwrap();
    drop(connection);
    let resources = Resources {
        calls: Cell::new(0),
        notes: RefCell::new("notes-first-observation".into()),
    };
    let snapshot = observe_context_resources(durable, &resources, 7).unwrap();
    let calls = resources.calls.get();
    *resources.notes.borrow_mut() = "late-file-must-not-enter-snapshot".into();
    let built =
        build_context_from_snapshot(&snapshot, config.prompt_budget_estimated_tokens).unwrap();
    let reprojection = built.recent_turns_reprojection.unwrap();
    let scoped_render = reproject_recent_turns(&reprojection, 64_000)
        .unwrap()
        .content;
    assert!(scoped_render.contains("owner-A-original-body"));
    assert!(!scoped_render.contains("agent-tail-B-original-body"));
    assert!(!scoped_render.contains("late-A-must-not-enter-snapshot"));
    assert_eq!(snapshot.history_policy(), history_policy);
    assert_eq!(snapshot.resources().generation, 7);
    assert!(!snapshot.resources().digest.is_empty());
    assert!(built
        .sections
        .iter()
        .any(|section| section.content.contains("notes-first-observation")));
    assert!(!built.sections.iter().any(|section| section
        .content
        .contains("late-file-must-not-enter-snapshot")));
    assert_eq!(resources.calls.get(), calls);
    let identity = crate::types::AgentIdentityView::from_record(
        &crate::types::AgentIdentityRecord::new(
            "default",
            crate::types::AgentKind::Default,
            crate::types::AgentVisibility::Public,
            crate::types::AgentOwnership::SelfOwned,
            crate::types::AgentProfilePreset::PublicNamed,
            None,
            None,
        ),
        "default",
    );
    let prompt = crate::prompt::build_effective_prompt_from_context_snapshot(
        &snapshot,
        directory.path(),
        directory.path(),
        &identity,
        crate::types::LoadedAgentsMd::default(),
        crate::types::LoadedAgentMemory::default(),
        &[],
        crate::prompt::ToolPromptContext::default(),
        None,
    )
    .unwrap();
    assert_eq!(prompt.history_policy(), history_policy);
    assert_eq!(
        prompt.frozen_projection_budget(),
        Some(config.turn_projection_budget())
    );
    assert_eq!(prompt.frozen_recent_message_limit(), Some(1));
    assert!(prompt
        .rendered_context_attachment
        .contains("owner-A-original-body"));
    assert!(!prompt
        .rendered_context_attachment
        .contains("agent-tail-B-original-body"));
    let evidence = prompt.projection_evidence.get("recent_turns").unwrap();
    assert!(evidence
        .iter()
        .any(|entry| entry.reference == "turn:turn-a"));
    assert!(!evidence
        .iter()
        .any(|entry| entry.reference == "turn:turn-b"));
    let retry = [512, 128, 64, 16, 1]
        .into_iter()
        .find_map(|budget| prompt.reproject_recent_turns(budget, &[]))
        .expect("a smaller budget eventually changes the history attachment");
    let selected_retry = retry.recent_turns_reprojection.as_ref().unwrap();
    let frozen_retry = reproject_recent_turns(selected_retry, 64_000)
        .unwrap()
        .content;
    assert!(frozen_retry.contains("owner-A-original-body"));
    assert!(!frozen_retry.contains("agent-tail-B-original-body"));
    assert!(!frozen_retry.contains("late-A-must-not-enter-snapshot"));
    assert_eq!(retry.context_snapshot_id(), prompt.context_snapshot_id());
    assert_eq!(resources.calls.get(), calls);
    // A subsequent explicit acquisition, unlike a budget retry,
    // sees the new evidence and remains the only place with SQL capability.
    let mut connection = db.connection().unwrap();
    let read = connection
        .transaction_with_behavior(rusqlite::TransactionBehavior::Deferred)
        .unwrap();
    let fresh = acquire_durable_context(
        &ContextDurableRead::new(&read, "default"),
        &agent,
        &execution,
        &SkillsRuntimeView::default(),
        &current_message,
        None,
        &config,
        history_policy,
        &resident,
    )
    .unwrap();
    assert_eq!(fresh.data.history.turn_records.len(), 2);
    assert_eq!(fresh.data.history.turn_records[0].turn_id, "turn-a");
    assert_eq!(fresh.data.history.turn_records[1].turn_id, "turn-a-late");
}

struct NoReads;
#[allow(unused_variables)]
impl ContextInputs for NoReads {
    fn anchor_messages(&self) -> Result<Vec<MessageEnvelope>> {
        panic!("durable reads must not precede resident scope validation")
    }
    fn message_by_id(&self, id: &str) -> Result<Option<MessageEnvelope>> {
        panic!("durable reads must not precede resident scope validation")
    }
    fn assigned_turn_for_message(&self, id: &str) -> Result<Option<String>> {
        panic!("durable reads must not precede resident scope validation")
    }
    fn briefs(&self, limit: usize) -> Result<Vec<BriefRecord>> {
        panic!("durable reads must not precede resident scope validation")
    }
    fn brief_by_id(&self, id: &str) -> Result<Option<BriefRecord>> {
        panic!("durable reads must not precede resident scope validation")
    }
    fn latest_completion_brief_for_work_item(
        &self,
        id: &str,
    ) -> Result<Option<crate::runtime_db::context_inputs::CompletionBriefInput<'_>>> {
        panic!("durable reads must not precede resident scope validation")
    }
    fn admitted_settlement_inputs(
        &self,
        agent_id: &str,
        activation_id: &str,
        current_message_id: &str,
        reply_limit: usize,
    ) -> Result<Vec<crate::context::inputs::AdmittedSettlementInput>> {
        panic!("durable reads must not precede resident scope validation")
    }
    fn tools(&self, limit: usize) -> Result<Vec<ToolContextProjection>> {
        panic!("durable reads must not precede resident scope validation")
    }
    fn tool_by_id(&self, id: &str) -> Result<Option<ToolContextProjection>> {
        panic!("durable reads must not precede resident scope validation")
    }
    fn turns(&self, limit: usize) -> Result<Vec<TurnRecord>> {
        panic!("durable reads must not precede resident scope validation")
    }
    fn turns_for_owner(&self, owner: &TurnOwner, limit: usize) -> Result<Vec<TurnRecord>> {
        panic!("durable reads must not precede resident scope validation")
    }
    fn turn_by_id(&self, id: &str) -> Result<Option<TurnRecord>> {
        panic!("durable reads must not precede resident scope validation")
    }
    fn transcript(&self, limit: usize) -> Result<Vec<TranscriptEntry>> {
        panic!("durable reads must not precede resident scope validation")
    }
    fn transcript_for_turns(&self, ids: &[String]) -> Result<Vec<TranscriptEntry>> {
        panic!("durable reads must not precede resident scope validation")
    }
    fn transcript_by_id(&self, id: &str) -> Result<Option<TranscriptEntry>> {
        panic!("durable reads must not precede resident scope validation")
    }
    fn execution_protocol_state(&self, agent_id: &str) -> Result<Option<ExecutionProtocolState>> {
        panic!("durable reads must not precede resident scope validation")
    }
    fn active_waits(&self, agent_id: &str) -> Result<Vec<WaitConditionRecord>> {
        panic!("durable reads must not precede resident scope validation")
    }
    fn work_queue(&self) -> Result<WorkQueueReadModel> {
        panic!("durable reads must not precede resident scope validation")
    }
    fn work_item(&self, id: &str) -> Result<Option<WorkItemRecord>> {
        panic!("durable reads must not precede resident scope validation")
    }
    /// Existing active_for_agent ordering, unbounded so count and display share a view.
    fn active_tasks(&self, agent_id: &str) -> Result<Vec<TaskRecord>> {
        panic!("durable reads must not precede resident scope validation")
    }
    fn completion_delivery_summaries<'a>(
        &self,
        agent_id: &str,
        work_item_ids: impl Iterator<Item = &'a str>,
    ) -> Result<Vec<(String, String)>> {
        panic!("durable reads must not precede resident scope validation")
    }
    fn admitted_settlements(
        &self,
        agent_id: &str,
        activation_id: &str,
    ) -> Result<Vec<TaskResultSettlementRecord>> {
        panic!("durable reads must not precede resident scope validation")
    }
}

#[test]
fn scoped_selector_without_frozen_window_fails_before_any_durable_query() {
    let agent = AgentState::new("default");
    let execution = super::super::tests::execution_snapshot_for(&agent);
    let config = ContextConfig::default();
    let result = acquire_durable_context(
        &NoReads,
        &agent,
        &execution,
        &SkillsRuntimeView::default(),
        &message("root"),
        None,
        &config,
        ContextHistoryPreparation {
            work_item_scoped_window: 0,
            window_source: "invalid",
        },
        &captured(&agent, config.recent_episode_candidates),
    );
    assert!(result.is_err());
}

#[test]
fn both_resident_policy_limit_mismatches_fail_before_any_durable_query() {
    let agent = AgentState::new("default");
    let execution = super::super::tests::execution_snapshot_for(&agent);
    let current_message = message("root");
    for (capture_limit, request_limit) in [(12, 4), (4, 12)] {
        let resident = captured(&agent, capture_limit);
        let config = ContextConfig {
            recent_episode_candidates: request_limit,
            ..ContextConfig::default()
        };
        let result = acquire_durable_context(
            &NoReads,
            &agent,
            &execution,
            &SkillsRuntimeView::default(),
            &current_message,
            None,
            &config,
            ContextHistoryPreparation::default(),
            &resident,
        );
        assert!(result.is_err());
    }
}
