use super::super::*;
use super::support::*;
use crate::types::{
    CompletionReportState, ToolExecutionStatus, WaitConditionKind, WaitConditionRecord,
    WaitConditionStatus, WakeSource, WorkItemContinuationState, WorkItemPlanStatus,
    WorkItemReadiness, WorkItemSchedulingState, AGENT_HOME_WORKSPACE_ID,
};

// Fixtures use the same qualified writer and owner publication as runtime
// changes; a raw Wait append cannot update the resident Work projection.
async fn publish_fixture_wait(
    runtime: &RuntimeHandle,
    wait: WaitConditionRecord,
    waiting_execution: bool,
) {
    use crate::domain::execution_protocol::{
        ExecutionProtocolCommand, SetWorkItemWaiting, WaitReference, WorkItemExecutionRecord,
        WorkItemExecutionState,
    };
    let mut work_items = Vec::new();
    let execution_protocol = if waiting_execution {
        let id = wait.work_item_id.as_ref().unwrap();
        let state = runtime
            .inner
            .runtime_db
            .transitions()
            .load_execution_protocol_state_if_initialized("default")
            .unwrap()
            .unwrap();
        let expected = state.work_items[id].clone();
        let mut work = runtime.storage().latest_work_item(id).unwrap().unwrap();
        let expected_revision = work.revision;
        work.revision += 1;
        work.updated_at = wait.updated_at;
        let source_revision = work.revision;
        work_items.push(crate::runtime_db::transitions::WorkItemMutation::Update {
            record: work,
            expected_revision,
        });
        crate::runtime_db::transitions::ExecutionProtocolTransition {
            bootstrap: None,
            commands: vec![ExecutionProtocolCommand::SetWorkItemWaiting(Box::new(
                SetWorkItemWaiting {
                    command_id: crate::ids::audit_event_id(),
                    work_item_id: id.clone(),
                    record: WorkItemExecutionRecord {
                        source_revision,
                        state: WorkItemExecutionState::Waiting {
                            generation: expected.generation() + 1,
                            wait: WaitReference {
                                wait_id: wait.id.clone(),
                            },
                        },
                    },
                    expected: Some(expected),
                },
            ))],
        }
    } else {
        Default::default()
    };
    let commit = {
        let mut owner = runtime.begin_mutation().await.unwrap();
        owner
            .commit_wait_transition(
                crate::ids::audit_event_id(),
                crate::runtime_db::transitions::WaitTransitionCommand {
                    agent_id: "default".into(),
                    work_items,
                    expected_wait_conditions: Vec::new(),
                    wait_conditions: vec![wait],
                    timer_wake: None,
                    task_result_admission: None,
                    agent_state: None,
                    audit_events: Vec::new(),
                    index_changes: Vec::new(),
                    notify_scheduler: true,
                    fault: None,
                },
                execution_protocol,
                None,
            )
            .await
            .unwrap()
    };
    runtime.apply_transition_commit(commit).await;
}

fn write_original_v81_work_fixture(
    home: &std::path::Path,
    work: &WorkItemRecord,
    state: &AgentState,
) {
    write_original_v81_work_wait_fixture(home, std::slice::from_ref(work), &[], state);
}

fn write_original_v81_work_wait_fixture(
    home: &std::path::Path,
    works: &[WorkItemRecord],
    waits: &[WaitConditionRecord],
    state: &AgentState,
) {
    use crate::runtime_db::{
        evidence::{upsert_agent_identity_tx, upsert_agent_state_tx},
        migrations::{apply_migration, ensure_migration_table, MIGRATIONS},
        repositories::timestamp,
    };
    let path = home.join(".holon/state/runtime.sqlite");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut connection = rusqlite::Connection::open(path).unwrap();
    ensure_migration_table(&connection).unwrap();
    for migration in MIGRATIONS
        .iter()
        .filter(|migration| migration.version <= 81)
    {
        apply_migration(&mut connection, migration).unwrap();
    }
    let tx = connection.transaction().unwrap();
    let identity = crate::types::AgentIdentityRecord::new(
        "default",
        crate::types::AgentKind::Named,
        crate::types::AgentVisibility::Public,
        crate::types::AgentOwnership::SelfOwned,
        crate::types::AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    upsert_agent_identity_tx(&tx, &identity).unwrap();
    for work in works {
        tx.execute("INSERT INTO work_items (work_item_id, agent_id, state, objective, plan_status, revision, current_focus, created_at, updated_at, completed_at, plan_artifact_path, last_turn_id, payload_json) VALUES (?1, ?2, 'open', ?3, ?8, ?4, 0, ?5, ?6, NULL, NULL, NULL, ?7)", rusqlite::params![work.id, work.agent_id, work.objective, work.revision as i64, timestamp(work.created_at), timestamp(work.updated_at), serde_json::to_string(work).unwrap(), crate::runtime_db::repositories::enum_string(&work.plan_status).unwrap()]).unwrap();
    }
    for wait in waits {
        use crate::runtime_db::repositories::enum_string;
        tx.execute("INSERT INTO wait_conditions (wait_condition_id,agent_id,work_item_id,status,kind,source,subject_ref,waiting_for,created_at,updated_at,expires_at,resolved_at,cancelled_at,last_turn_id,trigger_message_id,triggered_at,payload_json) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17)", rusqlite::params![wait.id,wait.agent_id,wait.work_item_id,enum_string(&wait.status).unwrap(),enum_string(&wait.kind).unwrap(),wait.source,wait.subject_ref,wait.waiting_for,timestamp(wait.created_at),timestamp(wait.updated_at),wait.expires_at.map(timestamp),wait.resolved_at.map(timestamp),wait.cancelled_at.map(timestamp),wait.turn_id,wait.trigger_message_id,wait.triggered_at.map(timestamp),serde_json::to_string(wait).unwrap()]).unwrap();
    }
    upsert_agent_state_tx(&tx, state).unwrap();
    tx.commit().unwrap();
}

// Hold the original claim's physical completion until the tool assertion ends.
// Source, assignment, started Turn and binding come from the production writers.
fn start_work_tool_execution_fixture<'a>(
    runtime: &'a RuntimeHandle,
    message_id: &'a str,
    turn_id: &'a str,
    work_item_id: Option<&'a str>,
    lifecycle: bool,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = scheduler_executor::ScheduledMessage> + Send + 'a>,
> {
    Box::pin(async move {
        let mut message = if lifecycle {
            MessageEnvelope::new(
                "default",
                MessageKind::SystemTick,
                MessageOrigin::System {
                    subsystem: "work_tool_fixture".into(),
                },
                AuthorityClass::RuntimeInstruction,
                Priority::Normal,
                MessageBody::Text {
                    text: "continue lifecycle for tool assertion".into(),
                },
            )
            .with_admission(
                MessageDeliverySurface::RuntimeSystem,
                AdmissionContext::RuntimeOwned,
            )
        } else {
            MessageEnvelope::new(
                "default",
                MessageKind::OperatorPrompt,
                MessageOrigin::Operator {
                    actor_id: Some("test".into()),
                    actor_display_name: None,
                },
                AuthorityClass::OperatorInstruction,
                Priority::Normal,
                MessageBody::Text {
                    text: "execute Work tool assertion".into(),
                },
            )
            .with_admission(
                MessageDeliverySurface::HttpControlPrompt,
                AdmissionContext::ControlAuthenticated,
            )
        };
        message.id = message_id.into();
        message.turn_id = Some(turn_id.into());
        message.work_item_id = work_item_id.map(ToString::to_string);
        let admitted = runtime.enqueue(message).await.unwrap();
        let scheduled = match scheduler_executor::SchedulerDecisionExecutor::new(runtime)
            .poll()
            .await
            .unwrap()
        {
            scheduler_executor::RunLoopPoll::Message(scheduled) => scheduled,
            _ => panic!("fixture source was not claimed"),
        };
        assert_eq!(scheduled.message.id, admitted.id);
        runtime
            .begin_dispatch_turn(
                &scheduled.message,
                None,
                None,
                scheduled
                    .dispatch_plan
                    .execution_admission_provenance
                    .clone(),
                &scheduled.dispatch_plan.prior_closure,
            )
            .await
            .unwrap();
        {
            let mutation = runtime.begin_mutation().await.unwrap();
            let binding = mutation.state.current_execution_binding.as_ref().unwrap();
            assert_eq!(binding.source_message_id, admitted.id);
            assert_eq!(binding.turn_id, turn_id);
            assert!(binding.activation_id.is_some());
            let captured = mutation
                .capture_test_input_evidence(std::collections::BTreeSet::from([
                    resident_input_evidence::InputEvidenceKey::new(
                        resident_input_evidence::InputEvidenceFamily::Message,
                        &admitted.id,
                    ),
                    resident_input_evidence::InputEvidenceKey::new(
                        resident_input_evidence::InputEvidenceFamily::Turn,
                        turn_id,
                    ),
                ]))
                .unwrap();
            assert_eq!(
                captured.message_turn_keys.get(&admitted.id),
                Some(&Some(turn_id.into()))
            );
            let source = provider_recovery::captured_message(&captured, &admitted.id)
                .unwrap()
                .unwrap();
            assert!(source.message_seq.is_some_and(|seq| seq > 0));
            assert_eq!(
                source,
                runtime
                    .storage()
                    .read_message_by_id(&admitted.id)
                    .unwrap()
                    .unwrap()
            );
            assert_eq!(source.id, admitted.id);
            let turn = provider_recovery::captured_turn(&captured, turn_id)
                .unwrap()
                .unwrap();
            assert_eq!(turn.run_id, mutation.state.current_run_id);
            assert_eq!(
                turn.trigger
                    .as_ref()
                    .and_then(|trigger| trigger.message_id.as_deref()),
                Some(admitted.id.as_str())
            );
        }
        scheduled
    })
}

fn legacy_blocking_payload_task_for_work_item(
    task_id: &str,
    work_item_id: Option<&str>,
) -> TaskRecord {
    TaskRecord {
        id: task_id.into(),
        agent_id: "default".into(),
        kind: TaskKind::CommandTask,
        status: TaskStatus::Running,
        created_at: Utc::now(),
        updated_at: Utc::now(),
        parent_message_id: None,
        work_item_id: work_item_id.map(ToString::to_string),
        summary: Some("legacy blocking command".into()),
        detail: Some(serde_json::json!({
            "wait_policy": "blocking",
            "work_item_id": work_item_id
        })),
        recovery: None,
    }
}

fn continuation_context_config() -> ContextConfig {
    ContextConfig {
        prompt_budget_estimated_tokens: 65536,
        compaction_trigger_estimated_tokens: 65536,
        turn_projection_budget_ratio: 1.0,
        compaction_keep_recent_estimated_tokens: 2048,
        ..context_config()
    }
}

async fn finalize_completion_with_report(
    runtime: &RuntimeHandle,
    work_item_id: &str,
    report_text: &str,
) -> WorkItemCompletionReportPromotion {
    match runtime
        .promote_work_item_completion_report_with_metadata(
            work_item_id.to_string(),
            report_text.to_string(),
            Vec::new(),
            None,
            None,
            Vec::new(),
        )
        .await
        .unwrap()
    {
        WorkItemCompletionReportPromotionOutcome::Promoted(promotion) => promotion,
        WorkItemCompletionReportPromotionOutcome::Unchanged(record) => {
            panic!("expected completion promotion for {}", record.id)
        }
    }
}

struct CompleteWorkItemReportProvider {
    work_item_id: String,
    report_text: Option<String>,
    validate_detached_sequence: bool,
    calls: Mutex<usize>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum UpdateCompletionReportPlacement {
    BeforeCompletion,
    AfterCompletion,
    BeforeUpdate,
}

struct UpdateThenCompleteWorkItemProvider {
    work_item_id: String,
    report_placement: UpdateCompletionReportPlacement,
    same_response: bool,
    calls: Mutex<usize>,
}

#[async_trait]
impl AgentProvider for UpdateThenCompleteWorkItemProvider {
    async fn complete_turn(&self, request: ProviderTurnRequest) -> Result<ProviderTurnResponse> {
        assert_valid_provider_tool_result_sequence(&request.conversation);
        let mut calls = self.calls.lock().await;
        *calls += 1;
        let call = *calls;
        let completion_round = if self.same_response { 1 } else { 2 };
        let mut blocks = Vec::new();
        if call == 1 {
            if self.report_placement == UpdateCompletionReportPlacement::BeforeUpdate {
                blocks.push(ModelBlock::Text {
                    text: "This report precedes the update and must not be promoted.".into(),
                });
            }
            blocks.push(ModelBlock::ToolUse {
                id: "update-before-completion".into(),
                name: "UpdateWorkItem".into(),
                input: serde_json::json!({
                    "work_item_id": self.work_item_id,
                    "objective": "updated before completion"
                }),
                kind: crate::provider::ModelToolCallKind::Function,
                provider_data: None,
            });
        }
        if call == completion_round {
            if self.report_placement == UpdateCompletionReportPlacement::BeforeCompletion {
                blocks.push(ModelBlock::Text {
                    text: "Updated and completed the tracked work.".into(),
                });
            }
            blocks.push(ModelBlock::ToolUse {
                id: "complete-after-update".into(),
                name: "CompleteWorkItem".into(),
                input: serde_json::json!({"work_item_id": self.work_item_id}),
                kind: crate::provider::ModelToolCallKind::Function,
                provider_data: None,
            });
        } else if call == completion_round + 1
            && self.report_placement != UpdateCompletionReportPlacement::BeforeCompletion
        {
            blocks.push(ModelBlock::Text {
                text: "Updated and completed the tracked work.".into(),
            });
        }
        assert!(!blocks.is_empty(), "unexpected provider call {call}");
        Ok(ProviderTurnResponse {
            normalized_token_usage: None,
            blocks,
            stop_reason: None,
            input_tokens: 10,
            output_tokens: 10,
            cache_usage: None,
            provider_message_id: None,
            provider_request_id: None,
            request_diagnostics: None,
        })
    }
}

struct DetachedCompletionThenWaitProvider {
    work_item_id: String,
    delivery: &'static str,
    calls: Mutex<usize>,
}

fn assert_valid_provider_tool_result_sequence(conversation: &[ConversationMessage]) {
    let mut seen_tool_result_ids = std::collections::HashSet::new();
    for (index, message) in conversation.iter().enumerate() {
        let ConversationMessage::UserToolResults(results) = message else {
            continue;
        };
        let previous = index
            .checked_sub(1)
            .and_then(|previous| conversation.get(previous))
            .expect("provider-visible tool results must follow an assistant tool use");
        let ConversationMessage::AssistantBlocks(blocks) = previous else {
            panic!("provider-visible tool results must immediately follow assistant blocks");
        };
        let tool_use_ids = blocks
            .iter()
            .filter_map(|block| match block {
                ModelBlock::ToolUse { id, .. } => Some(id.as_str()),
                _ => None,
            })
            .collect::<std::collections::HashSet<_>>();
        for result in results {
            assert!(
                tool_use_ids.contains(result.tool_use_id.as_str()),
                "tool result {} has no matching tool use in the immediately preceding assistant message",
                result.tool_use_id
            );
            assert!(
                seen_tool_result_ids.insert(result.tool_use_id.as_str()),
                "tool use {} produced more than one provider-visible result",
                result.tool_use_id
            );
        }
    }
}

fn assert_complete_work_item_deferred_result(conversation: &[ConversationMessage]) {
    let complete_tool_results = conversation
        .iter()
        .filter_map(|message| match message {
            ConversationMessage::UserToolResults(results) => Some(results),
            _ => None,
        })
        .flatten()
        .filter(|result| result.tool_use_id == "complete-work")
        .collect::<Vec<_>>();
    assert_eq!(
        complete_tool_results.len(),
        1,
        "CompleteWorkItem should have exactly one provider-visible result"
    );
    let deferred_result: serde_json::Value =
        serde_json::from_str(&complete_tool_results[0].content).unwrap();
    assert_eq!(
        deferred_result["result"]["disposition"].as_str(),
        Some("awaiting_completion_report")
    );
    let deferred_summary = deferred_result["summary_text"]
        .as_str()
        .expect("deferred CompleteWorkItem summary_text");
    assert!(deferred_summary.contains("completion is not committed yet"));
    assert!(deferred_summary.contains(
        "do not call CompleteWorkItem, WaitFor, PickWorkItem, or Sleep while this report is pending"
    ));
    assert!(deferred_summary.contains(
        "changes to its revision or the execution binding invalidate this pending completion"
    ));
}

fn assert_detached_followup_completion_sequence(conversation: &[ConversationMessage]) {
    let report_index = conversation
        .iter()
        .position(|message| {
            matches!(
                message,
                ConversationMessage::AssistantBlocks(blocks)
                    if blocks.iter().any(|block| matches!(
                        block,
                        ModelBlock::Text { text } if text == "done"
                    ))
            )
        })
        .expect("follow-up completion report should be provider-visible");
    let continuation_index = conversation
        .iter()
        .position(|message| {
            matches!(
                message,
                ConversationMessage::UserText(text)
                    if text.contains("was completed as a detached target")
            )
        })
        .expect("detached completion continuation should be provider-visible");
    assert!(report_index < continuation_index);
    assert_complete_work_item_deferred_result(conversation);
    assert!(
        conversation[report_index + 1..]
            .iter()
            .all(|message| !matches!(message, ConversationMessage::UserToolResults(_))),
        "follow-up report continuation request must not contain a second tool result"
    );
}

#[async_trait]
impl AgentProvider for CompleteWorkItemReportProvider {
    async fn complete_turn(&self, request: ProviderTurnRequest) -> Result<ProviderTurnResponse> {
        if self.validate_detached_sequence {
            assert_valid_provider_tool_result_sequence(&request.conversation);
        }
        let mut calls = self.calls.lock().await;
        *calls += 1;
        let call = *calls;
        if self.validate_detached_sequence && self.report_text.is_none() {
            match call {
                2 => assert_complete_work_item_deferred_result(&request.conversation),
                3 => assert_detached_followup_completion_sequence(&request.conversation),
                _ => {}
            }
        }
        let blocks = if call == 1 {
            let mut blocks = Vec::new();
            if let Some(report_text) = &self.report_text {
                blocks.push(ModelBlock::Text {
                    text: report_text.clone(),
                });
            }
            blocks.push(ModelBlock::ToolUse {
                id: "complete-work".into(),
                name: "CompleteWorkItem".into(),
                input: serde_json::json!({
                    "work_item_id": self.work_item_id.clone()
                }),
                kind: crate::provider::ModelToolCallKind::Function,
                provider_data: None,
            });
            blocks
        } else {
            vec![ModelBlock::Text {
                text: "done".into(),
            }]
        };
        Ok(ProviderTurnResponse {
            normalized_token_usage: None,
            blocks,
            stop_reason: None,
            input_tokens: 10,
            output_tokens: 10,
            cache_usage: None,
            provider_message_id: None,
            provider_request_id: None,
            request_diagnostics: None,
        })
    }
}

#[async_trait]
impl AgentProvider for DetachedCompletionThenWaitProvider {
    async fn complete_turn(&self, _request: ProviderTurnRequest) -> Result<ProviderTurnResponse> {
        let mut calls = self.calls.lock().await;
        *calls += 1;
        let blocks = match *calls {
            1 => vec![
                ModelBlock::Text {
                    text: "Detached target is complete.".into(),
                },
                ModelBlock::ToolUse {
                    id: "complete-detached-before-wait".into(),
                    name: "CompleteWorkItem".into(),
                    input: serde_json::json!({
                        "work_item_id": self.work_item_id
                    }),
                    kind: crate::provider::ModelToolCallKind::Function,
                    provider_data: None,
                },
            ],
            2 => vec![ModelBlock::ToolUse {
                id: "wait-after-detached-completion".into(),
                name: "WaitFor".into(),
                input: serde_json::json!({
                    "wake": "external",
                    "delivery": self.delivery,
                    "resource": "github:holon-run/holon#3055",
                    "reason": "verify detached completion publication scope"
                }),
                kind: crate::provider::ModelToolCallKind::Function,
                provider_data: None,
            }],
            3 if self.delivery == "final" => vec![ModelBlock::Text {
                text: "Waiting after detached completion.".into(),
            }],
            call => panic!("unexpected provider call {call}"),
        };
        Ok(ProviderTurnResponse {
            normalized_token_usage: None,
            blocks,
            stop_reason: None,
            input_tokens: 10,
            output_tokens: 10,
            cache_usage: None,
            provider_message_id: None,
            provider_request_id: None,
            request_diagnostics: None,
        })
    }
}

#[tokio::test]
async fn bound_followup_settles_without_resident_history() -> Result<()> {
    check_bound_followup(None, Attachment::Missing).await
}

#[tokio::test]
async fn bound_followup_recovers_after_rollback() -> Result<()> {
    check_bound_followup(Some(TransitionFaultPoint::BeforeCommit), Attachment::Unique).await
}

#[tokio::test]
async fn bound_followup_quarantines_missing_attachment() -> Result<()> {
    check_bound_followup(
        Some(TransitionFaultPoint::BeforeCommit),
        Attachment::Missing,
    )
    .await
}

#[tokio::test]
async fn bound_followup_quarantines_ambiguous_attachment() -> Result<()> {
    check_bound_followup(
        Some(TransitionFaultPoint::BeforeCommit),
        Attachment::Ambiguous,
    )
    .await
}

#[tokio::test]
async fn bound_followup_reads_back_lost_receipt() -> Result<()> {
    check_bound_followup(
        Some(TransitionFaultPoint::TerminalCommitAckLost),
        Attachment::Missing,
    )
    .await
}

#[derive(PartialEq)]
enum Attachment {
    Missing,
    Unique,
    Ambiguous,
}

async fn check_bound_followup(
    fault: Option<TransitionFaultPoint>,
    attachment: Attachment,
) -> Result<()> {
    let dir = tempdir()?;
    let workspace = tempdir()?;
    let new_runtime = |provider: Arc<dyn AgentProvider>| {
        RuntimeHandle::new(
            "default",
            dir.path().to_path_buf(),
            workspace.path().to_path_buf(),
            "http://127.0.0.1:7878".into(),
            provider,
            "default".into(),
            continuation_context_config(),
        )
    };
    let seed = new_runtime(Arc::new(StubProvider::new("unused")))?;
    let active = seed
        .create_work_item("continue".into(), None, None, vec![])
        .await?;
    seed.pick_work_item(active.id.clone()).await?;
    let detached = seed
        .create_work_item("deliver".into(), None, None, vec![])
        .await?;
    drop(seed);
    let provider = Arc::new(CompleteWorkItemReportProvider {
        work_item_id: detached.id.clone(),
        report_text: None,
        validate_detached_sequence: true,
        calls: Mutex::new(0),
    });
    let runtime = new_runtime(provider.clone())?;
    let mut message = MessageEnvelope::new(
        "default",
        MessageKind::InternalFollowup,
        MessageOrigin::System {
            subsystem: "test".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Next,
        MessageBody::Text {
            text: "deliver independent result".into(),
        },
    );
    message.work_item_id = Some(active.id);
    runtime.enqueue(message).await?;
    let scheduler = scheduler_executor::SchedulerDecisionExecutor::new(&runtime);
    let scheduler_executor::RunLoopPoll::Message(scheduled) = scheduler.poll().await? else {
        bail!("followup not claimed");
    };
    let message = scheduled.message;
    let run = scheduled.running_state.current_run_id.unwrap();
    let transition = runtime
        .process_message_with_plan_deferred(
            message.clone(),
            scheduled.dispatch_plan,
            &scheduled.scheduler_decision,
        )
        .await?;
    assert!(transition.provider_recovery_message.is_none());
    assert_eq!(*provider.calls.lock().await, 3);
    let result = runtime
        .latest_work_item(&detached.id)
        .await?
        .unwrap()
        .result_brief_id
        .unwrap();
    let error = {
        let mut guard = runtime.begin_mutation().await?;
        let inputs = guard.capture_test_input_evidence(std::collections::BTreeSet::from([
            resident_input_evidence::InputEvidenceKey::new(
                resident_input_evidence::InputEvidenceFamily::Message,
                &message.id,
            ),
            resident_input_evidence::InputEvidenceKey::new(
                resident_input_evidence::InputEvidenceFamily::Turn,
                &transition.terminal.turn_id,
            ),
            resident_input_evidence::InputEvidenceKey::new(
                resident_input_evidence::InputEvidenceFamily::Brief,
                &result,
            ),
        ]))?;
        assert!(guard
            .queue
            .peek_next_matching(|m| m.id == message.id)
            .is_none());
        guard.state.current_run_id = Some("different-run".into());
        let conflict = runtime
            .retry_started_dispatch(&guard, &message, &inputs, None)
            .unwrap_err();
        assert!(
            conflict.to_string().contains("unfinished different run"),
            "{conflict:#}"
        );
        guard.state.current_run_id = Some(run.clone());
        guard.unprepare_input_evidence_fixture().await?;
        anyhow::Error::new(crate::runtime::context_capture::ContextPreparationRetryExhausted)
    };
    let db = &runtime.inner.runtime_db;
    let turn_id = &transition.terminal.turn_id;
    let turn = || {
        runtime
            .inner
            .storage
            .read_turn_by_id(turn_id)
            .map(Option::unwrap)
    };
    assert!(turn()?.terminal.is_none());
    let rollback = fault == Some(TransitionFaultPoint::BeforeCommit);
    if let Some(fault) = fault {
        runtime.inject_next_terminal_transition_fault(fault);
        if rollback {
            runtime
                .inner
                .terminal_transition_faults
                .lock()
                .unwrap()
                .push_back(fault);
        }
    }
    let settlement = runtime
        .finish_scheduled_message_processing(&message, &run, std::time::Instant::now(), Err(error))
        .await;
    if rollback {
        let err = settlement.unwrap_err();
        assert!(
            runtime
                .inner
                .terminal_transition_faults
                .lock()
                .unwrap()
                .is_empty(),
            "{err:#}"
        );
        assert!(turn()?.terminal.is_none());
        assert_eq!(
            db.queue_entries().latest(&message.id)?.unwrap().status,
            QueueEntryStatus::Dequeued
        );
        // A followup can fail before its first live batch. Exercise both
        // that natural case and a durable batch attachment for this A/T.
        if attachment != Attachment::Missing {
            let mut attached = turn()?;
            let activation_id = scheduler_executor::canonical_activation_id(&message.id);
            attached
                .live_input_batches
                .push(crate::types::LiveInputBatchRecord {
                    safe_point: crate::types::LiveInputSafePoint::new(&activation_id, 1),
                    activation_id,
                    cutoff: runtime.now(),
                    max_items: 8,
                    max_bytes: 4096,
                    rendered_bytes: 0,
                    result_identities: vec![],
                    ordinary_message_ids: vec![],
                    items: vec![],
                });
            db.transaction(|tx| {
                assert_eq!(tx.execute("UPDATE turn_records SET payload_json=?1 WHERE turn_id=?2", rusqlite::params![serde_json::to_string(&attached)?, turn_id])?, 1);
                if attachment == Attachment::Ambiguous {
                    tx.execute("INSERT INTO turn_records(turn_id, turn_index, agent_id, created_at, payload_json)
                        SELECT 'other-turn', turn_index+1, agent_id, created_at, json_set(payload_json,'$.turn_id','other-turn')
                        FROM turn_records WHERE turn_id=?1", [turn_id])?;
                }
                Ok(())
            })?;
        }
        runtime.record_runtime_loop_failure(&err).await;
    } else {
        settlement?;
    }
    for _ in 0..2 {
        runtime.bootstrap_with_startup_observation(None).await?;
    }
    let entry = db.queue_entries().latest(&message.id)?.unwrap();
    assert_eq!(entry.status, QueueEntryStatus::Quarantined);
    assert_eq!(
        turn()?.terminal.map(|t| t.kind),
        (!rollback || attachment == Attachment::Unique).then_some(TurnTerminalKind::Interrupted)
    );
    assert_eq!(
        runtime
            .latest_work_item(&detached.id)
            .await?
            .unwrap()
            .result_brief_id
            .as_ref(),
        Some(&result)
    );
    assert_eq!(
        runtime
            .recent_briefs(20)
            .await?
            .iter()
            .filter(|b| b.id == result)
            .count(),
        1
    );
    let protocol = db
        .transitions()
        .load_execution_protocol_state_if_initialized("default")?
        .unwrap();
    let attempts: Vec<_> = protocol
        .attempts
        .values()
        .filter(|a| a.source_message_id.as_ref() == Some(&message.id))
        .collect();
    assert_eq!(attempts.len(), 1);
    assert_eq!(
        attempts[0].state,
        crate::domain::execution_protocol::ExecutionAttemptState::Interrupted
    );
    let events = runtime.storage().read_recent_events(200)?;
    let count = |kind: &str| events.iter().filter(|e| e.kind == kind).count();
    assert_eq!(count("unsettled_claim_reconciled"), usize::from(rollback));
    assert_eq!(count("turn_terminal_aborted"), 0);
    assert_eq!(count("completion_report_request_completed"), 1);
    assert_eq!(*provider.calls.lock().await, 3);
    assert!(runtime
        .inner
        .agent
        .lock()
        .await
        .queue
        .peek_next_matching(|m| m.id == message.id)
        .is_none());
    let mut next = MessageEnvelope::new(
        "default",
        MessageKind::InternalFollowup,
        MessageOrigin::System {
            subsystem: "test".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Next,
        MessageBody::Text {
            text: "independent input".into(),
        },
    );
    next.work_item_id = message.work_item_id.clone();
    let next = runtime.enqueue(next).await?;
    use scheduler_executor::RunLoopPoll;
    match scheduler.poll().await? {
        RunLoopPoll::Message(claimed) => assert_eq!(claimed.message.id, next.id),
        RunLoopPoll::Idle => bail!(
            "idle after enqueue: {:?}",
            db.queue_entries().latest(&next.id)?
        ),
        RunLoopPoll::Stopped(..) => bail!("runtime stopped"),
        RunLoopPoll::AuthorityBlocked => bail!("authority blocked"),
        _ => bail!("independent input was blocked"),
    }
    Ok(())
}

async fn assert_detached_completion_continues_current_execution(
    report_text: Option<&str>,
    expected_provider_calls: usize,
) {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let seed_runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("unused")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let active = seed_runtime
        .create_work_item("continue active objective".into(), None, None, Vec::new())
        .await
        .unwrap();
    seed_runtime
        .pick_work_item(active.id.clone())
        .await
        .unwrap();
    let detached = seed_runtime
        .create_work_item("complete detached target".into(), None, None, Vec::new())
        .await
        .unwrap();
    let provider = Arc::new(CompleteWorkItemReportProvider {
        work_item_id: detached.id.clone(),
        report_text: report_text.map(str::to_string),
        validate_detached_sequence: true,
        calls: Mutex::new(0),
    });
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        provider.clone(),
        "default".into(),
        continuation_context_config(),
    )
    .unwrap();
    let mut message = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: Some("control".into()),
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "continue active work while completing the detached target".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::HttpControlPrompt,
        AdmissionContext::ControlAuthenticated,
    );
    message.work_item_id = Some(active.id.clone());

    let mut runtime_task = tokio::spawn(runtime.clone().run());
    runtime.enqueue(message).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let detached_completed = runtime
                .latest_work_item(&detached.id)
                .await
                .unwrap()
                .is_some_and(|record| record.state == WorkItemState::Completed);
            let calls = *provider.calls.lock().await;
            let turn_finished = runtime
                .agent_state()
                .await
                .unwrap()
                .current_run_id
                .is_none();
            if detached_completed && calls >= expected_provider_calls && turn_finished {
                break;
            }
            if runtime_task.is_finished() {
                panic!(
                    "runtime exited before detached completion continued the current execution: {:#}",
                    (&mut runtime_task)
                        .await
                        .expect("runtime task join")
                        .expect_err("runtime unexpectedly completed")
                );
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("detached completion should continue and finish the current execution");
    runtime_task.abort();

    assert_eq!(*provider.calls.lock().await, expected_provider_calls);
    assert_eq!(
        runtime
            .latest_work_item(&active.id)
            .await
            .unwrap()
            .unwrap()
            .state,
        WorkItemState::Open
    );
    assert_eq!(
        runtime
            .latest_work_item(&detached.id)
            .await
            .unwrap()
            .unwrap()
            .state,
        WorkItemState::Completed
    );
    let state = runtime.agent_state().await.unwrap();
    assert_eq!(
        state.current_work_item_id.as_deref(),
        Some(active.id.as_str())
    );
    let tools = runtime.storage().read_recent_tool_executions(10).unwrap();
    let completion_tools = tools
        .iter()
        .filter(|tool| tool.tool_name == "CompleteWorkItem")
        .collect::<Vec<_>>();
    assert_eq!(completion_tools.len(), 1);
    assert_eq!(completion_tools[0].status, ToolExecutionStatus::Success);

    let transcript = runtime.storage().read_recent_transcript(20).unwrap();
    let complete_tool_result_refs = transcript
        .iter()
        .filter(|entry| entry.kind == crate::types::TranscriptEntryKind::ToolResults)
        .filter_map(|entry| entry.data.get("refs").and_then(|refs| refs.as_array()))
        .flatten()
        .filter(|reference| {
            reference
                .get("tool_call_id")
                .and_then(|value| value.as_str())
                == Some("complete-work")
        })
        .count();
    assert_eq!(
        complete_tool_result_refs, 1,
        "transcript should retain only the original provider-visible result"
    );

    let completed = runtime
        .latest_work_item(&detached.id)
        .await
        .unwrap()
        .unwrap();
    let result_brief_id = completed
        .result_brief_id
        .expect("detached completion should create one result brief");
    let briefs = runtime.recent_briefs(20).await.unwrap();
    assert_eq!(
        briefs
            .iter()
            .filter(|brief| brief.id == result_brief_id)
            .count(),
        1
    );
    if report_text.is_none() {
        let events = runtime.storage().read_recent_events(200).unwrap();
        assert!(events
            .iter()
            .any(|event| event.kind == "completion_report_request_completed"));
    }
}

#[tokio::test]
async fn detached_complete_work_item_with_same_round_report_continues_current_execution() {
    assert_detached_completion_continues_current_execution(Some("Detached target is complete."), 2)
        .await;
}

#[tokio::test]
async fn detached_complete_work_item_with_followup_report_continues_current_execution() {
    assert_detached_completion_continues_current_execution(None, 3).await;
}

/// A restart after `WaitFor(operator_input)` releases both focus and the turn
/// binding, so the finishing turn owns no WorkItem. Completing the same item
/// from that turn must be detached, not `work_item_execution_active`.
#[tokio::test]
async fn detached_completion_after_operator_wait_restart_completes_target() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let seed_runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("unused")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let work = seed_runtime
        .create_work_item(
            "wait for the operator before completing".into(),
            Some(WorkItemPlanStatus::NeedsInput),
            None,
            Vec::new(),
        )
        .await
        .unwrap();
    seed_runtime.pick_work_item(work.id.clone()).await.unwrap();
    seed_runtime
        .register_wait_for(
            "default",
            Some(work.id.clone()),
            WaitForWakeKind::OperatorInput,
            None,
            "operator decision required".into(),
            None,
        )
        .await
        .unwrap();
    let released = seed_runtime.agent_state().await.unwrap();
    assert!(released.current_work_item_id.is_none());
    assert!(released.current_turn_work_item_id.is_none());
    drop(seed_runtime);

    let provider = Arc::new(CompleteWorkItemReportProvider {
        work_item_id: work.id.clone(),
        report_text: Some("Detached target is complete.".into()),
        validate_detached_sequence: false,
        calls: Mutex::new(0),
    });
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        provider.clone(),
        "default".into(),
        continuation_context_config(),
    )
    .unwrap();

    // List, Get and Update the waiting item after the restart without picking it.
    let projection = runtime.storage().work_queue_prompt_projection().unwrap();
    assert!(projection
        .waiting_for_operator
        .iter()
        .any(|item| item.work_item.id == work.id));
    let listed = runtime.latest_work_item(&work.id).await.unwrap().unwrap();
    assert_eq!(listed.state, WorkItemState::Open);
    let updated = runtime
        .update_work_item_fields(
            work.id.clone(),
            Some("wait for the operator before completing (updated)".into()),
            Some(WorkItemPlanStatus::Ready),
            None,
            Some(vec![TodoItem {
                text: "phase-one".into(),
                state: crate::types::TodoItemState::Completed,
            }]),
            None,
        )
        .await
        .unwrap();
    assert!(updated.revision > work.revision);

    let message = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: Some("operator".into()),
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        // A normal prompt resumes the WorkItem wait and binds this turn to the
        // target. The release failure completed from an unbound turn instead,
        // so admit the interjection path that keeps the turn at agent
        // lifecycle scope while the WorkItem wait stays active.
        Priority::Interject,
        MessageBody::Text {
            text: "the operator answered; finish the tracked work".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::HttpControlPrompt,
        AdmissionContext::ControlAuthenticated,
    );
    assert!(message.work_item_id.is_none());

    let mut runtime_task = tokio::spawn(runtime.clone().run());
    runtime.enqueue(message).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let completed = runtime
                .latest_work_item(&work.id)
                .await
                .unwrap()
                .is_some_and(|record| record.state == WorkItemState::Completed);
            let turn_finished = runtime
                .agent_state()
                .await
                .unwrap()
                .current_run_id
                .is_none();
            if completed && turn_finished && *provider.calls.lock().await >= 2 {
                break;
            }
            if runtime_task.is_finished() {
                panic!(
                    "runtime exited before the restarted completion finished: {:#}",
                    (&mut runtime_task)
                        .await
                        .expect("runtime task join")
                        .expect_err("runtime unexpectedly completed")
                );
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("restarted detached completion should finish the current turn");
    runtime_task.abort();

    assert_eq!(*provider.calls.lock().await, 2);
    assert_eq!(
        runtime
            .latest_work_item(&work.id)
            .await
            .unwrap()
            .unwrap()
            .state,
        WorkItemState::Completed
    );
    let tools = runtime.storage().read_recent_tool_executions(10).unwrap();
    let completion_tools = tools
        .iter()
        .filter(|tool| tool.tool_name == "CompleteWorkItem")
        .collect::<Vec<_>>();
    assert_eq!(completion_tools.len(), 1);
    assert_eq!(completion_tools[0].status, ToolExecutionStatus::Success);
    let completion_output = completion_tools[0].output.to_string();
    assert!(
        completion_output.contains("\"completion_mode\":\"detached\""),
        "the waiting target must complete as a detached WorkItem: {completion_output}"
    );
}

/// The restored ownership rule still rejects a detached completion when the
/// open attempt belongs to the target WorkItem itself.
#[tokio::test]
async fn completion_target_owns_open_attempt_predicate_tracks_work_item_owner() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("unused")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let target = runtime
        .create_work_item("open attempt owner".into(), None, None, Vec::new())
        .await
        .unwrap();
    let other = runtime
        .create_work_item("unrelated target".into(), None, None, Vec::new())
        .await
        .unwrap();
    runtime.pick_work_item(target.id.clone()).await.unwrap();
    let _scheduled = start_work_tool_execution_fixture(
        &runtime,
        "message-open-owner",
        "turn-open-owner",
        Some(&target.id),
        false,
    )
    .await;
    let protocol = runtime
        .inner
        .runtime_db
        .transitions()
        .load_execution_protocol_state_if_initialized("default")
        .unwrap();
    assert!(super::super::tasks::completion_target_owns_open_attempt(
        protocol.as_ref(),
        &target.id
    ));
    assert!(!super::super::tasks::completion_target_owns_open_attempt(
        protocol.as_ref(),
        &other.id
    ));
}

async fn assert_detached_completion_then_wait_preserves_brief_scope(
    delivery: &'static str,
    expected_provider_calls: usize,
    expected_brief_count: usize,
) {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let seed_runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("unused")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let active = seed_runtime
        .create_work_item(
            "wait after detached completion".into(),
            None,
            None,
            Vec::new(),
        )
        .await
        .unwrap();
    seed_runtime
        .pick_work_item(active.id.clone())
        .await
        .unwrap();
    let detached = seed_runtime
        .create_work_item(
            "detached completion before wait".into(),
            None,
            None,
            Vec::new(),
        )
        .await
        .unwrap();
    let provider = Arc::new(DetachedCompletionThenWaitProvider {
        work_item_id: detached.id.clone(),
        delivery,
        calls: Mutex::new(0),
    });
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        provider.clone(),
        "default".into(),
        continuation_context_config(),
    )
    .unwrap();
    let mut message = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: Some("control".into()),
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "complete the detached target, then wait".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::HttpControlPrompt,
        AdmissionContext::ControlAuthenticated,
    );
    message.work_item_id = Some(active.id.clone());
    let message = runtime.enqueue(message).await.unwrap();
    let turn_id = message.turn_id.clone().expect("enqueued turn id");
    let mut runtime_task = tokio::spawn(runtime.clone().run());

    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let wait_active = runtime
                .storage()
                .active_wait_conditions_for_agent("default")
                .unwrap()
                .iter()
                .any(|wait| wait.work_item_id.as_deref() == Some(active.id.as_str()));
            let turn_finished = runtime
                .agent_state()
                .await
                .unwrap()
                .current_run_id
                .is_none();
            if wait_active && turn_finished {
                break;
            }
            if runtime_task.is_finished() {
                panic!(
                    "runtime exited before detached completion WaitFor settled: {:#}",
                    (&mut runtime_task)
                        .await
                        .expect("runtime task join")
                        .expect_err("runtime unexpectedly completed")
                );
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("detached completion WaitFor should settle");
    runtime_task.abort();

    assert_eq!(*provider.calls.lock().await, expected_provider_calls);
    assert_eq!(
        runtime
            .latest_work_item(&detached.id)
            .await
            .unwrap()
            .unwrap()
            .state,
        WorkItemState::Completed
    );
    let turn = runtime
        .storage()
        .read_turn_by_id(&turn_id)
        .unwrap()
        .expect("terminal Turn");
    assert_eq!(
        turn.terminal.as_ref().map(|terminal| terminal.kind),
        Some(TurnTerminalKind::Completed)
    );
    assert_eq!(
        turn.terminal
            .as_ref()
            .and_then(|terminal| terminal.no_brief_reason.as_ref()),
        None
    );
    assert_eq!(turn.produced_brief_ids.len(), expected_brief_count);
    assert_eq!(
        runtime
            .inner
            .runtime_db
            .queue_entries()
            .latest(&message.id)
            .unwrap()
            .unwrap()
            .status,
        QueueEntryStatus::Processed
    );
}

#[tokio::test]
async fn detached_completion_then_silent_wait_preserves_existing_brief() {
    assert_detached_completion_then_wait_preserves_brief_scope("silent", 2, 1).await;
}

#[tokio::test]
async fn detached_completion_then_final_wait_adds_exactly_one_brief() {
    assert_detached_completion_then_wait_preserves_brief_scope("final", 3, 2).await;
}

#[tokio::test]
async fn idle_detached_completion_rolls_back_work_item_brief_and_tool_evidence_together() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("unused")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let active = runtime
        .create_work_item("active objective".into(), None, None, Vec::new())
        .await
        .unwrap();
    runtime.pick_work_item(active.id.clone()).await.unwrap();
    let detached = runtime
        .create_work_item("detached target".into(), None, None, Vec::new())
        .await
        .unwrap();
    let WorkItemCompletionDispatch::Prepared(mut prepared) = runtime
        .prepare_work_item_completion_with_report(
            detached.id.clone(),
            WorkItemCompletionAuthority::Control,
            "Detached target is complete.".into(),
            Vec::new(),
            None,
            None,
            None,
            None,
            None,
            None,
            "control",
            Vec::new(),
        )
        .await
        .unwrap()
    else {
        panic!("idle detached completion should prepare an atomic commit");
    };
    prepared.tool_execution = Some(ToolExecutionRecord {
        id: "tool-execution-detached".into(),
        agent_id: "default".into(),
        work_item_id: Some(active.id.clone()),
        turn_index: 1,
        turn_id: None,
        tool_name: crate::tool::names::COMPLETE_WORK_ITEM.into(),
        created_at: Utc::now(),
        completed_at: Some(Utc::now()),
        duration_ms: 1,
        authority_class: AuthorityClass::OperatorInstruction,
        status: ToolExecutionStatus::Success,
        input: serde_json::json!({"work_item_id": detached.id}),
        output: serde_json::json!({"completed": true}),
        summary: "completed detached WorkItem".into(),
        call_binding: None,
        invocation_surface: None,
    });
    runtime.inject_next_transition_fault(
        crate::runtime_db::transitions::TransitionFaultPoint::AfterCanonicalWrites,
    );
    let error = runtime
        .commit_prepared_detached_work_item_completion(prepared, None)
        .await
        .expect_err("injected completion fault should fail the runtime loop");
    assert_injected_transition_fault(&error);

    let target = runtime
        .latest_work_item(&detached.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(target.state, WorkItemState::Open);
    assert!(target.result_brief_id.is_none());
    assert!(target.completion_intent.is_none());
    assert!(runtime
        .recent_briefs(20)
        .await
        .unwrap()
        .iter()
        .all(|brief| brief.work_item_id.as_deref() != Some(detached.id.as_str())));
    assert!(runtime
        .storage()
        .read_recent_tool_executions(20)
        .unwrap()
        .iter()
        .all(|tool| tool.tool_name != crate::tool::names::COMPLETE_WORK_ITEM));
    assert_eq!(
        runtime
            .latest_work_item(&active.id)
            .await
            .unwrap()
            .unwrap()
            .state,
        WorkItemState::Open
    );
}

struct AbandonCompletionReportProvider {
    work_item_id: String,
    calls: Mutex<usize>,
}

#[async_trait]
impl AgentProvider for AbandonCompletionReportProvider {
    async fn complete_turn(&self, _request: ProviderTurnRequest) -> Result<ProviderTurnResponse> {
        let mut calls = self.calls.lock().await;
        if *calls >= 3 {
            drop(calls);
            return std::future::pending::<Result<ProviderTurnResponse>>().await;
        }
        *calls += 1;
        Ok(ProviderTurnResponse {
            normalized_token_usage: None,
            blocks: vec![ModelBlock::ToolUse {
                id: format!("complete-work-{}", *calls),
                name: "CompleteWorkItem".into(),
                input: serde_json::json!({
                    "work_item_id": self.work_item_id.clone()
                }),
                kind: crate::provider::ModelToolCallKind::Function,
                provider_data: None,
            }],
            stop_reason: None,
            input_tokens: 10,
            output_tokens: 10,
            cache_usage: None,
            provider_message_id: None,
            provider_request_id: None,
            request_diagnostics: None,
        })
    }
}

struct CompletionReportCleanupProvider {
    work_item_id: String,
    report_path: std::path::PathBuf,
    runtime: Mutex<Option<RuntimeHandle>>,
    attempt_nested_lifecycle: bool,
    calls: Mutex<usize>,
    round1_tools: Mutex<Option<serde_json::Value>>,
}

#[async_trait]
impl AgentProvider for CompletionReportCleanupProvider {
    async fn complete_turn(&self, request: ProviderTurnRequest) -> Result<ProviderTurnResponse> {
        assert_valid_provider_tool_result_sequence(&request.conversation);
        let mut calls = self.calls.lock().await;
        *calls += 1;
        let request_tools_json = serde_json::to_value(&request.tools).unwrap();
        if *calls == 1 {
            *self.round1_tools.lock().await = Some(request_tools_json);
        } else {
            let expected_tools = self
                .round1_tools
                .lock()
                .await
                .clone()
                .expect("round 1 tools recorded");
            assert_eq!(
                request_tools_json, expected_tools,
                "pending completion report continuation rounds must keep ProviderTurnRequest.tools identical to round 1 to preserve KV cache prefix"
            );
            for name in [
                "ExecCommand",
                "ApplyPatch",
                "CreateWorkItem",
                "MemorySearch",
            ] {
                assert!(
                    request.tools.iter().any(|tool| tool.name == name),
                    "ordinary tool {name} must remain available during the report"
                );
            }
            assert!(
                request.tools.iter().all(|tool| tool.name != "Sleep"),
                "Sleep must stay hidden from the provider tool surface"
            );
            let runtime = self.runtime.lock().await.clone().unwrap();
            assert_ne!(
                runtime
                    .latest_work_item(&self.work_item_id)
                    .await?
                    .unwrap()
                    .state,
                WorkItemState::Completed,
                "text accompanying cleanup tools must not complete the WorkItem"
            );
            assert!(runtime
                .recent_briefs(10)
                .await?
                .iter()
                .all(|brief| brief.kind != BriefKind::Result));
            assert!(runtime
                .storage()
                .active_wait_conditions_for_agent("default")?
                .is_empty());
            if self.attempt_nested_lifecycle && *calls == 3 {
                assert!(request.conversation.iter().all(|message| match message {
                    ConversationMessage::AssistantBlocks(blocks) => blocks.iter().all(|block| {
                        !matches!(block, ModelBlock::ToolUse { id, .. } if id.starts_with("nested-"))
                    }),
                    _ => true,
                }));
            }
            if *calls > 2 && !(self.attempt_nested_lifecycle && *calls == 3) {
                let mut previous_ids = vec![format!("cleanup-report-tool-{}", *calls - 1)];
                if *calls == 3 + usize::from(self.attempt_nested_lifecycle) {
                    previous_ids.push("cleanup-report-batch-check".into());
                }
                for previous_id in previous_ids {
                    let results = request
                        .conversation
                        .iter()
                        .filter_map(|message| match message {
                            ConversationMessage::UserToolResults(results) => Some(results),
                            _ => None,
                        })
                        .flatten()
                        .filter(|result| result.tool_use_id == previous_id)
                        .collect::<Vec<_>>();
                    assert_eq!(
                        results.len(),
                        1,
                        "cleanup tool {previous_id} must have exactly one result"
                    );
                    assert!(!results[0].is_error, "{}", results[0].content);
                }
            }
        }
        let report_round = if self.attempt_nested_lifecycle && *calls == 2 {
            0
        } else {
            *calls - usize::from(self.attempt_nested_lifecycle && *calls > 2)
        };
        let blocks = match report_round {
            0 => vec![
                ModelBlock::Text {
                    text: "This text must not commit a recursive completion.".into(),
                },
                ModelBlock::ToolUse {
                    id: "nested-completion".into(),
                    name: "CompleteWorkItem".into(),
                    input: serde_json::json!({"work_item_id": self.work_item_id}),
                    kind: crate::provider::ModelToolCallKind::Function,
                    provider_data: None,
                },
                ModelBlock::ToolUse {
                    id: "nested-wait".into(),
                    name: "WaitFor".into(),
                    input: serde_json::json!({
                        "wake": "operator_input",
                        "reason": "must not replace pending completion",
                        "delivery": "silent"
                    }),
                    kind: crate::provider::ModelToolCallKind::Function,
                    provider_data: None,
                },
            ],
            1 => vec![ModelBlock::ToolUse {
                id: "complete-work".into(),
                name: "CompleteWorkItem".into(),
                input: serde_json::json!({
                    "work_item_id": self.work_item_id.clone()
                }),
                kind: crate::provider::ModelToolCallKind::Function,
                provider_data: None,
            }],
            2..=6 => {
                let path = self.report_path.display();
                let cmd = match report_round {
                    2 => format!("printf 'written\\n' > '{path}'"),
                    3 => {
                        assert_eq!(std::fs::read_to_string(&self.report_path)?, "written\n");
                        format!("printf 'verified\\n' >> '{path}'")
                    }
                    4 | 5 => {
                        assert_eq!(
                            std::fs::read_to_string(&self.report_path)?,
                            "written\nverified\n"
                        );
                        if report_round == 4 {
                            format!("cat '{path}'")
                        } else {
                            format!("rm '{path}'")
                        }
                    }
                    6 => {
                        assert!(!self.report_path.exists());
                        format!("test ! -e '{path}'")
                    }
                    _ => unreachable!(),
                };
                let mut blocks = vec![
                    ModelBlock::Text {
                        text: "Cleanup is in progress; this is not the final report.".into(),
                    },
                    ModelBlock::ToolUse {
                        id: format!("cleanup-report-tool-{}", *calls),
                        name: "ExecCommand".into(),
                        input: serde_json::json!({"cmd": cmd, "yield_time_ms": 30000}),
                        kind: crate::provider::ModelToolCallKind::Function,
                        provider_data: None,
                    },
                ];
                if report_round == 2 {
                    blocks.push(ModelBlock::ToolUse {
                        id: "cleanup-report-batch-check".into(),
                        name: "ExecCommand".into(),
                        input: serde_json::json!({
                            "cmd": format!("test -s '{path}'"),
                            "yield_time_ms": 30000
                        }),
                        kind: crate::provider::ModelToolCallKind::Function,
                        provider_data: None,
                    });
                }
                blocks
            }
            7 => {
                assert!(!self.report_path.exists());
                vec![ModelBlock::Text {
                    text: "All work is complete; final report delivered.".into(),
                }]
            }
            call => panic!("unexpected provider call {call}"),
        };
        Ok(ProviderTurnResponse {
            normalized_token_usage: None,
            blocks,
            stop_reason: None,
            input_tokens: 10,
            output_tokens: 10,
            cache_usage: None,
            provider_message_id: None,
            provider_request_id: None,
            request_diagnostics: None,
        })
    }
}

struct RevisionChangeCompletionReportProvider {
    work_item_id: String,
    calls: Mutex<usize>,
    followup_started: Arc<tokio::sync::Notify>,
    release_followup: Arc<tokio::sync::Notify>,
}

#[async_trait]
impl AgentProvider for RevisionChangeCompletionReportProvider {
    async fn complete_turn(&self, _request: ProviderTurnRequest) -> Result<ProviderTurnResponse> {
        let mut calls = self.calls.lock().await;
        *calls += 1;
        let call = *calls;
        drop(calls);
        let blocks = if call == 1 {
            vec![ModelBlock::ToolUse {
                id: "complete-work".into(),
                name: "CompleteWorkItem".into(),
                input: serde_json::json!({
                    "work_item_id": self.work_item_id.clone()
                }),
                kind: crate::provider::ModelToolCallKind::Function,
                provider_data: None,
            }]
        } else {
            self.followup_started.notify_one();
            self.release_followup.notified().await;
            vec![ModelBlock::Text {
                text: "This report arrived after the WorkItem changed.".into(),
            }]
        };
        Ok(ProviderTurnResponse {
            normalized_token_usage: None,
            blocks,
            stop_reason: None,
            input_tokens: 10,
            output_tokens: 10,
            cache_usage: None,
            provider_message_id: None,
            provider_request_id: None,
            request_diagnostics: None,
        })
    }
}

struct CompleteThenExecProvider {
    work_item_id: String,
    calls: Mutex<usize>,
}

#[async_trait]
impl AgentProvider for CompleteThenExecProvider {
    async fn complete_turn(&self, _request: ProviderTurnRequest) -> Result<ProviderTurnResponse> {
        let mut calls = self.calls.lock().await;
        *calls += 1;
        let blocks = if *calls == 1 {
            vec![
                ModelBlock::Text {
                    text: "Finished the tracked work.".into(),
                },
                ModelBlock::ToolUse {
                    id: "complete-work".into(),
                    name: "CompleteWorkItem".into(),
                    input: serde_json::json!({
                        "work_item_id": self.work_item_id.clone()
                    }),
                    kind: crate::provider::ModelToolCallKind::Function,
                    provider_data: None,
                },
                ModelBlock::ToolUse {
                    id: "verify".into(),
                    name: "ExecCommand".into(),
                    input: serde_json::json!({
                        "cmd": "printf 'verified'",
                        "shell": "sh"
                    }),
                    kind: crate::provider::ModelToolCallKind::Function,
                    provider_data: None,
                },
            ]
        } else {
            vec![ModelBlock::Text {
                text: "Verified after completion.".into(),
            }]
        };
        Ok(ProviderTurnResponse {
            normalized_token_usage: None,
            blocks,
            stop_reason: None,
            input_tokens: 10,
            output_tokens: 10,
            cache_usage: None,
            provider_message_id: None,
            provider_request_id: None,
            request_diagnostics: None,
        })
    }
}

struct StaleTextThenCompleteProvider {
    work_item_id: String,
    calls: Mutex<usize>,
}

#[async_trait]
impl AgentProvider for StaleTextThenCompleteProvider {
    async fn complete_turn(&self, _request: ProviderTurnRequest) -> Result<ProviderTurnResponse> {
        let mut calls = self.calls.lock().await;
        *calls += 1;
        let blocks = if *calls == 1 {
            vec![
                ModelBlock::Text {
                    text: "This text belongs to the GetAgent tool call.".into(),
                },
                ModelBlock::ToolUse {
                    id: "inspect".into(),
                    name: "GetAgent".into(),
                    input: serde_json::json!({}),
                    kind: crate::provider::ModelToolCallKind::Function,
                    provider_data: None,
                },
                ModelBlock::ToolUse {
                    id: "complete-work".into(),
                    name: "CompleteWorkItem".into(),
                    input: serde_json::json!({
                        "work_item_id": self.work_item_id.clone()
                    }),
                    kind: crate::provider::ModelToolCallKind::Function,
                    provider_data: None,
                },
            ]
        } else {
            vec![ModelBlock::Text {
                text: "Completed after inspection.".into(),
            }]
        };
        Ok(ProviderTurnResponse {
            normalized_token_usage: None,
            blocks,
            stop_reason: None,
            input_tokens: 10,
            output_tokens: 10,
            cache_usage: None,
            provider_message_id: None,
            provider_request_id: None,
            request_diagnostics: None,
        })
    }
}

struct MultiCompleteWorkItemReportProvider {
    work_item_ids: Vec<String>,
    report_texts: Vec<String>,
    calls: Mutex<usize>,
}

#[async_trait]
impl AgentProvider for MultiCompleteWorkItemReportProvider {
    async fn complete_turn(&self, _request: ProviderTurnRequest) -> Result<ProviderTurnResponse> {
        let mut calls = self.calls.lock().await;
        *calls += 1;
        let blocks = if *calls == 1 {
            let mut blocks = Vec::new();
            for (index, work_item_id) in self.work_item_ids.iter().enumerate() {
                if let Some(report_text) = self.report_texts.get(index) {
                    blocks.push(ModelBlock::Text {
                        text: report_text.clone(),
                    });
                }
                blocks.push(ModelBlock::ToolUse {
                    id: format!("complete-work-{index}"),
                    name: "CompleteWorkItem".into(),
                    input: serde_json::json!({
                        "work_item_id": work_item_id
                    }),
                    kind: crate::provider::ModelToolCallKind::Function,
                    provider_data: None,
                });
            }
            blocks
        } else {
            vec![ModelBlock::Text {
                text: "done".into(),
            }]
        };
        Ok(ProviderTurnResponse {
            normalized_token_usage: None,
            blocks,
            stop_reason: None,
            input_tokens: 10,
            output_tokens: 10,
            cache_usage: None,
            provider_message_id: None,
            provider_request_id: None,
            request_diagnostics: None,
        })
    }
}

#[test]
fn work_item_record_revision_defaults_for_old_records() {
    let value = serde_json::json!({
        "id": "work-old",
        "agent_id": "default",
        "workspace_id": "agent_home",
        "objective": "old record",
        "state": "open",
        "plan_status": "draft",
        "created_at": Utc::now(),
        "updated_at": Utc::now()
    });
    let record: WorkItemRecord = serde_json::from_value(value).unwrap();
    assert_eq!(record.revision, 1);
    assert!(record.plan_artifact.is_none());
    assert!(record.recheck_at.is_none());
    assert!(record.recheck_consumed_at.is_none());
}

#[tokio::test]
async fn work_item_mutations_atomically_track_execution_readiness() {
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

    let work = runtime
        .create_work_item("track execution readiness".into(), None, None, Vec::new())
        .await
        .unwrap();
    let execution = runtime
        .inner
        .runtime_db
        .transitions()
        .load_execution_protocol_state_if_initialized("default")
        .unwrap()
        .expect("create initializes execution protocol");
    let registered = execution
        .work_items
        .get(&work.id)
        .expect("create registers WorkItem");
    assert_eq!(registered.source_revision, work.revision);
    assert!(matches!(
        registered.state,
        crate::domain::execution_protocol::WorkItemExecutionState::Runnable { .. }
    ));

    let updated = runtime
        .update_work_item_fields(
            work.id.clone(),
            Some("track updated execution readiness".into()),
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();
    let execution = runtime
        .inner
        .runtime_db
        .transitions()
        .load_execution_protocol_state_if_initialized("default")
        .unwrap()
        .unwrap();
    let registered = execution.work_items.get(&work.id).unwrap();
    assert_eq!(registered.source_revision, updated.revision);
    assert!(matches!(
        registered.state,
        crate::domain::execution_protocol::WorkItemExecutionState::Runnable { .. }
    ));

    let blocked = runtime
        .update_work_item_fields(
            work.id.clone(),
            None,
            None,
            None,
            None,
            Some(Some("manual hold".into())),
        )
        .await
        .unwrap();
    let execution = runtime
        .inner
        .runtime_db
        .transitions()
        .load_execution_protocol_state_if_initialized("default")
        .unwrap()
        .unwrap();
    let registered = execution.work_items.get(&work.id).unwrap();
    assert_eq!(registered.source_revision, blocked.revision);
    assert!(matches!(
        &registered.state,
        crate::domain::execution_protocol::WorkItemExecutionState::Runnable { .. }
    ));

    let cleared = runtime
        .pick_work_item_with_reason_and_clear_blocker(
            work.id.clone(),
            Some("manual hold resolved".into()),
            true,
        )
        .await
        .unwrap()
        .current_work_item;
    let execution = runtime
        .inner
        .runtime_db
        .transitions()
        .load_execution_protocol_state_if_initialized("default")
        .unwrap()
        .unwrap();
    let registered = execution.work_items.get(&work.id).unwrap();
    assert_eq!(registered.source_revision, cleared.revision);
    assert!(matches!(
        registered.state,
        crate::domain::execution_protocol::WorkItemExecutionState::Runnable { .. }
    ));

    assert!(blocked.recheck_at.is_none());
    let mut waiting_execution = execution;
    let waiting_record = waiting_execution.work_items.get_mut(&work.id).unwrap();
    waiting_record.state = crate::domain::execution_protocol::WorkItemExecutionState::Waiting {
        generation: waiting_record.generation() + 1,
        wait: crate::domain::execution_protocol::WaitReference {
            wait_id: "wait-active".into(),
        },
    };
    {
        use crate::runtime_db::{
            input_evidence_snapshot::{
                register_committed_input_evidence_tx, CanonicalInputEvidence as Fact,
            },
            transitions::{execution_protocol_repository, PostCommitEffects, TransitionCommit},
        };
        let mut mutation = runtime.begin_mutation().await.unwrap();
        mutation
            .commit_transition(crate::ids::audit_event_id(), |scope| {
                runtime.inner.runtime_db.transaction(|tx| {
                    let previous = execution_protocol_repository::load_state_tx(tx, "default")?;
                    execution_protocol_repository::persist_repaired_state_tx(
                        tx,
                        &previous,
                        &waiting_execution,
                    )?;
                    let actual = execution_protocol_repository::load_state_tx(tx, "default")?;
                    let input_evidence_delta = register_committed_input_evidence_tx(
                        tx,
                        scope,
                        &[Fact::WorkExecution {
                            work_item_id: work.id.clone(),
                            record: actual.work_items[&work.id].clone(),
                        }],
                    )?;
                    Ok(TransitionCommit {
                        applied: true,
                        effects: Box::new(PostCommitEffects {
                            execution_protocol: Some(actual),
                            input_evidence_delta,
                            ..Default::default()
                        }),
                        ..Default::default()
                    })
                })
            })
            .await
            .unwrap();
    }
    let before = waiting_execution.work_items[&work.id].state.clone();
    let updated = runtime
        .update_work_item_fields(
            work.id.clone(),
            None,
            None,
            None,
            None,
            Some(Some("CI annotation".into())),
        )
        .await
        .unwrap();
    assert_eq!(updated.blocked_by.as_deref(), Some("CI annotation"));
    assert!(updated.recheck_at.is_none());
    let execution = runtime
        .inner
        .runtime_db
        .transitions()
        .load_execution_protocol_state_if_initialized("default")
        .unwrap()
        .unwrap();
    assert_eq!(execution.work_items[&work.id].state, before);
    assert_eq!(
        execution.work_items[&work.id].source_revision,
        updated.revision
    );
}

#[tokio::test(start_paused = true)]
async fn bounded_lifecycle_wait_observes_real_time_completion() {
    // A completion signal only real time can produce, standing in for
    // blocking-pool persistence finishing under CI load: paused virtual time
    // cannot advance it.
    let completed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let signal = completed.clone();
    tokio::task::spawn_blocking(move || {
        std::thread::sleep(std::time::Duration::from_millis(250));
        signal.store(true, std::sync::atomic::Ordering::Release);
    });

    let clock = controlled_clock();

    // The pre-fix pattern spends its fixed budget of virtual steps, each with
    // a single yield, long before 250ms of real time passes, so it must miss
    // the completion.
    let mut observed_by_fixed_budget = false;
    for _ in 0..100 {
        if completed.load(std::sync::atomic::Ordering::Acquire) {
            observed_by_fixed_budget = true;
            break;
        }
        advance_lifecycle_time(&clock, std::time::Duration::from_millis(20)).await;
    }
    assert!(
        !observed_by_fixed_budget,
        "a fixed virtual-only budget must not observe real-time completion"
    );

    // The bounded wall-clock wait observes the same predicate without
    // weakening it.
    wait_for_lifecycle_condition(
        &clock,
        "real-time completion observed within the wall budget",
        || completed.load(std::sync::atomic::Ordering::Acquire),
        || "blocking-pool signal never completed".to_string(),
    )
    .await;
    assert!(completed.load(std::sync::atomic::Ordering::Acquire));
}

#[tokio::test(start_paused = true)]
async fn runtime_wakes_itself_for_queued_redispatch_retry_deadline() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let clock = controlled_clock();
    let runtime = RuntimeHandle::new_with_clock(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("unused")),
        "default".into(),
        context_config(),
        clock.clone(),
    )
    .unwrap();
    let work_item = runtime
        .create_work_item("retry when eligible".into(), None, None, Vec::new())
        .await
        .unwrap();
    let tick_at = clock.now() - chrono::Duration::seconds(5);
    let mut previous_tick = MessageEnvelope::new(
        "default",
        MessageKind::SystemTick,
        MessageOrigin::System {
            subsystem: "work_queue".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Next,
        MessageBody::Text {
            text: "queued work item is available".into(),
        },
    );
    previous_tick.id = "prior-queued-tick".into();
    previous_tick.created_at = tick_at;
    previous_tick.work_item_id = Some(work_item.id.clone());
    previous_tick.metadata = Some(serde_json::json!({
        "work_queue": {
            "idempotency_key": "work_queue:queued_available:retry:1:generation:1",
            "reason": "queued_available",
            "work_item_id": work_item.id,
            "work_item_revision": work_item.revision,
            "work_item_generation": 1,
        }
    }));
    runtime.storage().append_message(&previous_tick).unwrap();
    {
        let mut guard = runtime.inner.agent.lock().await;
        guard.state.status = AgentStatus::AwakeIdle;
        guard.persist_state(&runtime.inner.storage).unwrap();
    }

    let runtime_task = tokio::spawn(runtime.clone().run());
    tokio::task::yield_now().await;
    advance_lifecycle_time(&clock, std::time::Duration::from_secs(55)).await;
    let events = wait_for_audit_events(
        &runtime,
        200,
        |events| {
            events.iter().any(|event| {
                event.kind == "system_tick_emitted"
                    && event.data.get("subsystem").and_then(|value| value.as_str())
                        == Some("work_queue")
                    && event.data["work_queue"]["work_item_id"] == work_item.id
            })
        },
        "queued work retry after backoff deadline",
    )
    .await;

    assert!(events.iter().any(|event| {
        event.kind == "system_tick_emitted"
            && event.data.get("subsystem").and_then(|value| value.as_str()) == Some("work_queue")
            && event.data["work_queue"]["work_item_id"] == work_item.id
    }));
    runtime_task.abort();
}

#[tokio::test]
async fn work_queue_projection_derives_scheduling_state_per_work_item() {
    use crate::domain::execution_protocol::WorkItemExecutionState;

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

    let runnable = runtime
        .create_work_item("runnable".into(), None, None, Vec::new())
        .await
        .unwrap();
    let external = runtime
        .create_work_item("external wait".into(), None, None, Vec::new())
        .await
        .unwrap();
    let task_wait = runtime
        .create_work_item("task wait".into(), None, None, Vec::new())
        .await
        .unwrap();
    let paused = runtime
        .create_work_item("yielded work".into(), None, None, Vec::new())
        .await
        .unwrap();
    let running = runtime
        .create_work_item("turn owner".into(), None, None, Vec::new())
        .await
        .unwrap();
    runtime.pick_work_item(paused.id.clone()).await.unwrap();
    runtime.pick_work_item(running.id.clone()).await.unwrap();
    let now = Utc::now();
    runtime
        .storage()
        .append_wait_condition(&WaitConditionRecord {
            id: "wait-external".into(),
            agent_id: "default".into(),
            work_item_id: Some(external.id.clone()),
            status: WaitConditionStatus::Active,
            kind: WaitConditionKind::External,
            source: Some("github".into()),
            subject_ref: Some("pull_request:1".into()),
            waiting_for: "checks".into(),
            wake_sources: vec![WakeSource::ExternalIngress {
                external_trigger_id: Some("trigger-external".into()),
            }],
            continuation: None,
            created_at: now,
            updated_at: now,
            expires_at: None,
            resolved_at: None,
            cancelled_at: None,
            turn_id: None,
            trigger_message_id: None,
            triggered_at: None,
        })
        .unwrap();
    runtime
        .storage()
        .append_task(&legacy_blocking_payload_task_for_work_item(
            "task-wait",
            Some(&task_wait.id),
        ))
        .unwrap();

    let read_execution = || {
        runtime
            .inner
            .runtime_db
            .transitions()
            .load_execution_protocol_state_if_initialized("default")
            .unwrap()
            .unwrap()
    };
    let before = read_execution();
    assert!(before.open_attempt().is_none());
    assert!(matches!(
        before.work_items[&paused.id].state,
        WorkItemExecutionState::Paused { .. }
    ));
    start_work_tool_execution_fixture(
        &runtime,
        "projection-active-message",
        "projection-active-turn",
        Some(&running.id),
        false,
    )
    .await;
    let during = read_execution();
    assert_eq!(during.work_items, before.work_items);
    assert!(matches!(
        during.open_attempt().map(|attempt| &attempt.binding),
        Some(binding) if binding == &crate::domain::execution_protocol::ExecutionBinding::for_work_item("default", running.id.as_str())
    ));
    let state = runtime.agent_state().await.unwrap();
    let posture = runtime.storage().agent_posture_projection(&state).unwrap();
    assert_eq!(
        posture.posture,
        crate::types::AgentSchedulingPosture::ActiveTurn
    );
    assert_eq!(posture.work_item_id.as_deref(), Some(running.id.as_str()));

    let projection = runtime.storage().work_queue_prompt_projection().unwrap();
    let state_for = |id: &str| {
        projection
            .items
            .iter()
            .find(|item| item.work_item.id == id)
            .map(|item| item.scheduling_state)
            .unwrap()
    };
    assert_eq!(state_for(&runnable.id), WorkItemSchedulingState::Runnable);
    assert_eq!(
        state_for(&external.id),
        WorkItemSchedulingState::WaitingExternal
    );
    assert_eq!(state_for(&task_wait.id), WorkItemSchedulingState::Runnable);
    assert_eq!(
        state_for(&paused.id),
        WorkItemSchedulingState::YieldedToWorkItem
    );
    assert!(projection
        .queued_runnable
        .iter()
        .any(|item| item.work_item.id == runnable.id));
    assert!(!projection
        .queued_runnable
        .iter()
        .any(|item| item.work_item.id == external.id || item.work_item.id == paused.id));
}

#[tokio::test]
async fn work_item_query_tools_return_current_open_done_views() {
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

    let active = runtime
        .create_work_item("finish active delivery".into(), None, None, Vec::new())
        .await
        .unwrap();
    runtime.pick_work_item(active.id.clone()).await.unwrap();
    std::fs::write(
        crate::work_item_plan::plan_path(runtime.agent_home().as_path(), &active.id),
        "Inspect query surface behavior.",
    )
    .unwrap();
    runtime
        .update_work_item_fields(
            active.id.clone(),
            None,
            None,
            None,
            Some(vec![crate::types::TodoItem {
                text: "inspect query surface".into(),
                state: crate::types::TodoItemState::InProgress,
            }]),
            None,
        )
        .await
        .unwrap();
    let queued = runtime
        .create_work_item("queued delivery".into(), None, None, Vec::new())
        .await
        .unwrap();
    let completed = runtime
        .create_work_item("completed delivery".into(), None, None, Vec::new())
        .await
        .unwrap();
    let completed = runtime
        .complete_work_item(completed.id.clone(), Vec::new())
        .await
        .unwrap();
    let completed = runtime
        .promote_work_item_completion_report(
            completed.id.clone(),
            "Completed delivery report.".into(),
            Some(7),
            Some(0),
            Vec::new(),
        )
        .await
        .unwrap();
    bind_turn_to_work_item(&runtime, &active.id).await;

    let registry = crate::tool::ToolRegistry::new(runtime.workspace_root());
    let (active_result, _) = registry
        .execute(
            &runtime,
            "default",
            &AuthorityClass::OperatorInstruction,
            &crate::tool::ToolCall {
                id: "active".into(),
                name: "ListWorkItems".into(),
                input: serde_json::json!({"filter": "current", "include_todo_list": true}),
            },
        )
        .await
        .unwrap();
    let active_payload = active_result.envelope.result.unwrap();
    let active_item = &active_payload["work_items"][0];
    assert_eq!(
        active_payload["context"]["current_work_item_id"].as_str(),
        Some(active.id.as_str())
    );
    assert_eq!(active_item["state"].as_str(), Some("open"));
    assert_eq!(active_item["focus"].as_str(), Some("current"));
    assert_eq!(active_item["readiness"].as_str(), Some("runnable"));
    assert_eq!(active_item["is_current"].as_bool(), Some(true));
    assert_eq!(active_item["is_runnable"].as_bool(), Some(true));
    assert_eq!(
        active_item["plan_artifact"]["preview"].as_str(),
        Some("Inspect query surface behavior.")
    );
    assert_eq!(
        active_item["plan_artifact"]["preview_complete"].as_bool(),
        Some(true)
    );
    assert_eq!(active_item["todo_list"].as_array().unwrap().len(), 1);
    assert_eq!(
        active_item["todo_list"][0]["state"].as_str(),
        Some("in_progress")
    );

    let now = Utc::now();
    publish_fixture_wait(
        &runtime,
        WaitConditionRecord {
            id: "weak-external-wait".into(),
            agent_id: "default".into(),
            work_item_id: Some(active.id.clone()),
            status: WaitConditionStatus::Active,
            kind: WaitConditionKind::External,
            source: Some("github".into()),
            subject_ref: Some("pull_request:1313".into()),
            waiting_for: "PR merged".into(),
            wake_sources: vec![WakeSource::ExternalIngress {
                external_trigger_id: Some("trigger-weak".into()),
            }],
            continuation: Some(serde_json::json!({
                "provider": "github",
                "subscription_id": "sub_1"
            })),
            created_at: now,
            updated_at: now,
            expires_at: None,
            resolved_at: None,
            cancelled_at: None,

            turn_id: None,
            trigger_message_id: None,
            triggered_at: None,
        },
        false,
    )
    .await;

    let (active_wait_result, _) = registry
        .execute(
            &runtime,
            "default",
            &AuthorityClass::OperatorInstruction,
            &crate::tool::ToolCall {
                id: "active-wait".into(),
                name: "ListWorkItems".into(),
                input: serde_json::json!({"filter": "current"}),
            },
        )
        .await
        .unwrap();
    let active_wait_payload = active_wait_result.envelope.result.unwrap();
    let wait = &active_wait_payload["work_items"][0]["active_wait_conditions"][0];
    assert_eq!(wait["id"].as_str(), Some("weak-external-wait"));
    assert_eq!(wait["external_recoverability"].as_str(), Some("weak"));
    assert_eq!(
        wait["continuation"]["subscription_id"].as_str(),
        Some("sub_1")
    );

    runtime.refresh_context_resources().await.unwrap();
    let summary = runtime.agent_summary().await.unwrap();
    let agent_wait = &summary.active_wait_conditions[0];
    assert_eq!(agent_wait.id, "weak-external-wait");
    let agent_wait = serde_json::to_value(agent_wait).unwrap();
    assert_eq!(agent_wait["external_recoverability"].as_str(), Some("weak"));

    let (list_result, _) = registry
        .execute(
            &runtime,
            "default",
            &AuthorityClass::OperatorInstruction,
            &crate::tool::ToolCall {
                id: "list".into(),
                name: "ListWorkItems".into(),
                input: serde_json::json!({"filter": "open", "limit": 10}),
            },
        )
        .await
        .unwrap();
    let list_payload = list_result.envelope.result.unwrap();
    let items = list_payload["work_items"].as_array().unwrap();
    assert_eq!(list_payload["total_matching"].as_u64(), Some(2));
    assert!(items
        .iter()
        .any(|item| item["id"].as_str() == Some(active.id.as_str())));
    assert!(items
        .iter()
        .any(|item| item["id"].as_str() == Some(queued.id.as_str())));
    assert!(!items
        .iter()
        .any(|item| item["id"].as_str() == Some(completed.id.as_str())));

    let (completed_result, _) = registry
        .execute(
            &runtime,
            "default",
            &AuthorityClass::OperatorInstruction,
            &crate::tool::ToolCall {
                id: "completed".into(),
                name: "GetWorkItem".into(),
                input: serde_json::json!({"work_item_id": completed.id}),
            },
        )
        .await
        .unwrap();
    let completed_payload = completed_result.envelope.result.unwrap();
    assert_eq!(
        completed_payload["work_item"]["state"].as_str(),
        Some("completed")
    );
    assert_eq!(
        completed_payload["work_item"]["focus"].as_str(),
        Some("completed")
    );
    assert_eq!(
        completed_payload["work_item"]["readiness"].as_str(),
        Some("completed")
    );
    assert_eq!(
        completed_payload["work_item"]["completion_report"]["text"].as_str(),
        Some("Completed delivery report.")
    );
    assert_eq!(
        completed_payload["work_item"]["completion_report"]["source"].as_str(),
        Some("result_brief")
    );
    assert_eq!(
        completed_payload["work_item"]["completion_report"]["brief_id"].as_str(),
        completed.result_brief_id.as_deref()
    );
    assert_eq!(
        completed_payload["work_item"]["completion_report"]["source_turn_index"].as_u64(),
        Some(7)
    );

    bind_turn_to_work_item(&runtime, completed.id.as_str()).await;
    let (fallback_result, _) = registry
        .execute(
            &runtime,
            "default",
            &AuthorityClass::OperatorInstruction,
            &crate::tool::ToolCall {
                id: "fallback-active".into(),
                name: "ListWorkItems".into(),
                input: serde_json::json!({"filter": "current"}),
            },
        )
        .await
        .unwrap();
    let fallback_payload = fallback_result.envelope.result.unwrap();
    assert_eq!(
        fallback_payload["context"]["current_work_item_id"].as_str(),
        Some(active.id.as_str())
    );
    assert_eq!(
        fallback_payload["work_items"][0]["id"].as_str(),
        Some(active.id.as_str())
    );
}

#[tokio::test]
async fn completing_work_item_does_not_fall_back_to_delivery_summary_report() {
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

    let work = runtime
        .create_work_item(
            "legacy delivery summary fallback".into(),
            None,
            None,
            Vec::new(),
        )
        .await
        .unwrap();
    let completed = runtime
        .complete_work_item(work.id.clone(), Vec::new())
        .await
        .unwrap();
    let summary = DeliverySummaryRecord::new(
        "default",
        completed.id.clone(),
        "Legacy delivery summary report.",
        Some(11),
        None,
    );
    runtime.storage().append_delivery_summary(&summary).unwrap();

    let registry = crate::tool::ToolRegistry::new(runtime.workspace_root());
    let (result, _) = registry
        .execute(
            &runtime,
            "default",
            &AuthorityClass::OperatorInstruction,
            &crate::tool::ToolCall {
                id: "completed".into(),
                name: "GetWorkItem".into(),
                input: serde_json::json!({"work_item_id": completed.id}),
            },
        )
        .await
        .unwrap();
    let payload = result.envelope.result.unwrap();
    assert_eq!(payload["work_item"]["state"].as_str(), Some("completing"));
    assert!(payload["work_item"]["completion_report"].is_null());
}

#[tokio::test]
async fn work_item_revision_increments_on_updates_and_completion() {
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

    let created = runtime
        .create_work_item("revision contract".into(), None, None, Vec::new())
        .await
        .unwrap();
    assert_eq!(created.revision, 1);

    let updated = runtime
        .update_work_item_fields(
            created.id.clone(),
            None,
            Some(WorkItemPlanStatus::Ready),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(updated.revision, 2);

    let completed = runtime
        .complete_work_item(updated.id.clone(), Vec::new())
        .await
        .unwrap();
    assert_eq!(completed.revision, 3);
}

#[tokio::test]
async fn work_item_completion_ignores_running_tasks_and_clears_explicit_waits() {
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

    let target = runtime
        .create_work_item("target".into(), None, None, Vec::new())
        .await
        .unwrap();
    let other = runtime
        .create_work_item("other".into(), None, None, Vec::new())
        .await
        .unwrap();
    let related_task = legacy_blocking_payload_task_for_work_item("task-target", Some(&target.id));
    runtime.storage().append_task(&related_task).unwrap();
    let unrelated_task = legacy_blocking_payload_task_for_work_item("task-other", Some(&other.id));
    runtime.storage().append_task(&unrelated_task).unwrap();
    let unscoped_task = legacy_blocking_payload_task_for_work_item("task-unscoped", None);
    runtime.storage().append_task(&unscoped_task).unwrap();

    let completed = runtime
        .complete_work_item(target.id.clone(), Vec::new())
        .await
        .unwrap();
    assert_eq!(completed.id, target.id);
    assert_eq!(completed.result_summary, None);

    let explicit_wait = runtime
        .create_work_item("explicit wait".into(), None, None, Vec::new())
        .await
        .unwrap();
    runtime
        .update_work_item_fields(
            explicit_wait.id.clone(),
            None,
            None,
            None,
            None,
            Some(Some("review the external result".into())),
        )
        .await
        .unwrap();

    let completed_wait = runtime
        .complete_work_item(explicit_wait.id.clone(), Vec::new())
        .await
        .unwrap();
    assert_eq!(completed_wait.state, WorkItemState::Completing);
    assert!(completed_wait.blocked_by.is_none());
}

#[tokio::test]
async fn work_item_query_tools_return_readiness_views() {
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

    let runnable = runtime
        .create_work_item("runnable work".into(), None, None, Vec::new())
        .await
        .unwrap();
    let waiting = runtime
        .create_work_item(
            "waiting work".into(),
            Some(WorkItemPlanStatus::NeedsInput),
            None,
            Vec::new(),
        )
        .await
        .unwrap();
    let blocked = runtime
        .create_work_item("blocked work".into(), None, None, Vec::new())
        .await
        .unwrap();
    runtime
        .update_work_item_fields(
            blocked.id.clone(),
            None,
            None,
            None,
            None,
            Some(Some("waiting for CI".into())),
        )
        .await
        .unwrap();
    let wait_condition_blocked = runtime
        .create_work_item("wait condition blocked".into(), None, None, Vec::new())
        .await
        .unwrap();
    let now = Utc::now();
    publish_fixture_wait(
        &runtime,
        WaitConditionRecord {
            id: "wait-external-only".into(),
            agent_id: "default".into(),
            work_item_id: Some(wait_condition_blocked.id.clone()),
            status: WaitConditionStatus::Active,
            kind: WaitConditionKind::External,
            source: Some("test".into()),
            subject_ref: Some("github:holon-run/holon#1459".into()),
            waiting_for: "waiting for follow-up review".into(),
            wake_sources: vec![WakeSource::ExternalIngress {
                external_trigger_id: None,
            }],
            continuation: None,
            created_at: now,
            updated_at: now,
            expires_at: None,
            resolved_at: None,
            cancelled_at: None,

            turn_id: None,
            trigger_message_id: None,
            triggered_at: None,
        },
        false,
    )
    .await;

    let registry = crate::tool::ToolRegistry::new(runtime.workspace_root());
    let list = |filter: &'static str| {
        let registry = &registry;
        let runtime = &runtime;
        async move {
            let (result, _) = registry
                .execute(
                    runtime,
                    "default",
                    &AuthorityClass::OperatorInstruction,
                    &crate::tool::ToolCall {
                        id: format!("list-{filter}"),
                        name: "ListWorkItems".into(),
                        input: serde_json::json!({"filter": filter}),
                    },
                )
                .await
                .unwrap();
            result.envelope.result.unwrap()
        }
    };

    let runnable_payload = list("runnable").await;
    assert_eq!(runnable_payload["total_matching"].as_u64(), Some(2));
    for id in [&runnable.id, &blocked.id] {
        assert!(runnable_payload["work_items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| {
                item["id"].as_str() == Some(id.as_str()) && item["readiness"] == "runnable"
            }));
    }

    let waiting_payload = list("waiting_for_operator").await;
    assert_eq!(waiting_payload["total_matching"].as_u64(), Some(1));
    assert_eq!(
        waiting_payload["work_items"][0]["id"].as_str(),
        Some(waiting.id.as_str())
    );
    assert_eq!(
        waiting_payload["work_items"][0]["readiness"].as_str(),
        Some("waiting_for_operator")
    );
    assert_eq!(
        waiting_payload["work_items"][0]["is_runnable"].as_bool(),
        Some(false)
    );

    let queued_payload = list("queued").await;
    assert_eq!(queued_payload["total_matching"].as_u64(), Some(2));
    let queued_ids = queued_payload["work_items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["id"].as_str())
        .collect::<Vec<_>>();
    assert!(queued_ids.contains(&runnable.id.as_str()));
    assert!(queued_ids.contains(&blocked.id.as_str()));
    assert!(!queued_ids.contains(&waiting.id.as_str()));
    assert!(!queued_ids.contains(&wait_condition_blocked.id.as_str()));

    let blocked_payload = list("blocked").await;
    assert_eq!(blocked_payload["total_matching"].as_u64(), Some(1));
    let blocked_items = blocked_payload["work_items"].as_array().unwrap();
    let wait_condition_view = blocked_items
        .iter()
        .find(|item| item["id"].as_str() == Some(wait_condition_blocked.id.as_str()))
        .expect("wait condition blocked item should be listed");
    assert_eq!(wait_condition_view["readiness"].as_str(), Some("blocked"));
}

#[tokio::test]
async fn work_item_tools_use_objective_plan_and_todo_list_shape() {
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

    let (create_result, _) = registry
        .execute(
            &runtime,
            "default",
            &AuthorityClass::OperatorInstruction,
            &crate::tool::ToolCall {
                id: "create".into(),
                name: "CreateWorkItem".into(),
                input: serde_json::json!({
                    "objective": "ship work item objective contract",
                    "plan_status": "ready",
                    "plan": "1. Inspect current contract\n2. Update tool shape\n3. Verify regression",
                    "todo_list": [
                        { "text": "inspect current contract", "state": "completed" },
                        { "text": "update tool shape", "state": "in_progress" },
                        { "text": "verify regression", "state": "pending" }
                    ]
                })
            },
        )
        .await
        .unwrap();
    let create_payload = create_result.envelope.result.unwrap();
    let work_item_id = create_payload["work_item"]["id"].as_str().unwrap();
    assert_eq!(
        create_payload["work_item"]["plan_status"].as_str(),
        Some("ready")
    );
    assert_eq!(
        create_payload["work_item"]["plan_artifact"]["preview"].as_str(),
        Some("1. Inspect current contract\n2. Update tool shape\n3. Verify regression")
    );
    let plan_path = create_payload["work_item"]["plan_artifact"]["path"]
        .as_str()
        .unwrap();
    assert!(std::path::Path::new(plan_path).is_file());
    assert_eq!(
        create_payload["work_item"]["plan_artifact"]["owner_agent_id"].as_str(),
        Some("default")
    );
    assert_eq!(
        create_payload["work_item"]["plan_artifact"]["workspace_id"].as_str(),
        Some(crate::types::agent_home_workspace_id("default").as_str())
    );
    assert_eq!(
        create_payload["work_item"]["plan_artifact"]["workspace_alias"].as_str(),
        Some(AGENT_HOME_WORKSPACE_ID)
    );
    assert_eq!(
        create_payload["work_item"]["plan_artifact"]["relative_path"].as_str(),
        Some(format!("work-items/{work_item_id}/plan.md").as_str())
    );
    assert_eq!(
        create_payload["work_item"]["todo_list"][0]["state"].as_str(),
        Some("completed")
    );
    assert_eq!(
        create_payload["work_item"]["todo_list"][1]["state"].as_str(),
        Some("in_progress")
    );
    assert_eq!(
        create_payload["work_item"]["todo_list"][2]["state"].as_str(),
        Some("pending")
    );
    assert!(create_payload["work_item"]["todo_list"][0]["status"].is_null());

    let (get_result, _) = registry
        .execute(
            &runtime,
            "default",
            &AuthorityClass::OperatorInstruction,
            &crate::tool::ToolCall {
                id: "get".into(),
                name: "GetWorkItem".into(),
                input: serde_json::json!({
                    "work_item_id": work_item_id,
                    "include_todo_list": true
                }),
            },
        )
        .await
        .unwrap();
    let get_payload = get_result.envelope.result.unwrap();
    assert_eq!(
        get_payload["work_item"]["todo_list"][1]["state"].as_str(),
        Some("in_progress")
    );
    assert!(get_payload["work_item"]["todo_list"][1]["status"].is_null());
    assert!(get_payload["work_item"]["plan"].is_null());
    assert_eq!(
        get_payload["work_item"]["plan_artifact"]["path"].as_str(),
        Some(plan_path)
    );

    let returned_items = get_payload["work_item"]["todo_list"].clone();
    let (update_result, _) = registry
        .execute(
            &runtime,
            "default",
            &AuthorityClass::OperatorInstruction,
            &crate::tool::ToolCall {
                id: "update".into(),
                name: "UpdateWorkItem".into(),
                input: serde_json::json!({
                    "work_item_id": work_item_id,
                    "todo_list": returned_items
                }),
            },
        )
        .await
        .unwrap();
    let update_payload = update_result.envelope.result.unwrap();
    assert_eq!(
        update_payload["work_item"]["todo_list"][1]["state"].as_str(),
        Some("in_progress")
    );
    assert!(update_payload["work_item"]["todo_list"][1]["status"].is_null());
}

#[tokio::test]
async fn work_item_plan_artifact_refreshes_after_direct_file_edit() {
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
    let work_item = runtime
        .create_work_item(
            "Refresh plan descriptor".into(),
            Some(WorkItemPlanStatus::Ready),
            Some("short plan".into()),
            Vec::new(),
        )
        .await
        .unwrap();

    let (first_result, _) = registry
        .execute(
            &runtime,
            "default",
            &AuthorityClass::OperatorInstruction,
            &crate::tool::ToolCall {
                id: "first".into(),
                name: "GetWorkItem".into(),
                input: serde_json::json!({"work_item_id": work_item.id.clone()}),
            },
        )
        .await
        .unwrap();
    let first_payload = first_result.envelope.result.unwrap();
    let artifact = &first_payload["work_item"]["plan_artifact"];
    let plan_path = artifact["path"].as_str().unwrap();
    let first_hash = artifact["hash"].as_str().unwrap().to_string();
    assert_eq!(artifact["preview"].as_str(), Some("short plan"));
    assert_eq!(artifact["preview_complete"].as_bool(), Some(true));

    std::fs::write(
        plan_path,
        format!("{}\nend", "expanded plan line\n".repeat(200)),
    )
    .unwrap();

    let (second_result, _) = registry
        .execute(
            &runtime,
            "default",
            &AuthorityClass::OperatorInstruction,
            &crate::tool::ToolCall {
                id: "second".into(),
                name: "GetWorkItem".into(),
                input: serde_json::json!({"work_item_id": work_item.id.clone()}),
            },
        )
        .await
        .unwrap();
    let second_payload = second_result.envelope.result.unwrap();
    let refreshed = &second_payload["work_item"]["plan_artifact"];
    assert_ne!(refreshed["hash"].as_str(), Some(first_hash.as_str()));
    assert!(refreshed["bytes"].as_u64().unwrap() > artifact["bytes"].as_u64().unwrap());
    assert_eq!(refreshed["preview_complete"].as_bool(), Some(false));
    assert!(refreshed["preview"]
        .as_str()
        .unwrap()
        .contains("expanded plan line"));
}

#[tokio::test]
async fn work_item_query_preserves_view_when_plan_artifact_is_missing() {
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
    let available_work_item = runtime
        .create_work_item(
            "Keep normal work item visible".into(),
            Some(WorkItemPlanStatus::Ready),
            Some("available plan".into()),
            Vec::new(),
        )
        .await
        .unwrap();
    let work_item = runtime
        .create_work_item(
            "Keep queryable when plan is missing".into(),
            Some(WorkItemPlanStatus::Ready),
            Some("plan body".into()),
            Vec::new(),
        )
        .await
        .unwrap();
    let plan_path = work_item.plan_artifact.as_ref().unwrap().path.clone();
    std::fs::remove_file(&plan_path).unwrap();
    let registry = crate::tool::ToolRegistry::new(runtime.workspace_root());

    let (get_result, _) = registry
        .execute(
            &runtime,
            "default",
            &AuthorityClass::OperatorInstruction,
            &crate::tool::ToolCall {
                id: "get-missing-plan".into(),
                name: "GetWorkItem".into(),
                input: serde_json::json!({
                    "work_item_id": work_item.id,
                    "include_todo_list": true
                }),
            },
        )
        .await
        .unwrap();
    let get_payload = get_result.envelope.result.unwrap();
    assert_eq!(
        get_payload["work_item"]["objective"].as_str(),
        Some("Keep queryable when plan is missing")
    );
    assert_eq!(
        get_payload["work_item"]["plan_artifact_status"].as_str(),
        Some("missing")
    );
    assert!(get_payload["work_item"]["plan_artifact"].is_null());
    assert!(get_payload["work_item"]["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .any(|diagnostic| diagnostic.as_str().is_some_and(|value| {
            value.contains("plan artifact missing")
                && value.contains(plan_path.to_string_lossy().as_ref())
        })));

    let (list_result, _) = registry
        .execute(
            &runtime,
            "default",
            &AuthorityClass::OperatorInstruction,
            &crate::tool::ToolCall {
                id: "list-missing-plan".into(),
                name: "ListWorkItems".into(),
                input: serde_json::json!({"filter": "all"}),
            },
        )
        .await
        .unwrap();
    let list_payload = list_result.envelope.result.unwrap();
    let listed = list_payload["work_items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"].as_str() == Some(work_item.id.as_str()))
        .expect("work item with missing plan should remain listed");
    assert_eq!(listed["plan_artifact_status"].as_str(), Some("missing"));
    assert!(listed["plan_artifact"].is_null());
    assert!(!plan_path.exists());
    let listed_available = list_payload["work_items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"].as_str() == Some(available_work_item.id.as_str()))
        .expect("normal work item should remain listed");
    assert_eq!(
        listed_available["plan_artifact_status"].as_str(),
        Some("available")
    );
}

#[tokio::test]
async fn work_item_query_reports_unreadable_plan_artifact() {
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
    let work_item = runtime
        .create_work_item(
            "Keep queryable when plan is unreadable".into(),
            Some(WorkItemPlanStatus::Ready),
            Some("plan body".into()),
            Vec::new(),
        )
        .await
        .unwrap();
    let plan_path = work_item.plan_artifact.as_ref().unwrap().path.clone();
    std::fs::remove_file(&plan_path).unwrap();
    std::fs::create_dir(&plan_path).unwrap();
    let registry = crate::tool::ToolRegistry::new(runtime.workspace_root());

    let (result, _) = registry
        .execute(
            &runtime,
            "default",
            &AuthorityClass::OperatorInstruction,
            &crate::tool::ToolCall {
                id: "get-unreadable-plan".into(),
                name: "GetWorkItem".into(),
                input: serde_json::json!({"work_item_id": work_item.id}),
            },
        )
        .await
        .unwrap();
    let payload = result.envelope.result.unwrap();
    assert_eq!(
        payload["work_item"]["plan_artifact_status"].as_str(),
        Some("unreadable")
    );
    assert!(payload["work_item"]["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .any(|diagnostic| {
            diagnostic
                .as_str()
                .is_some_and(|value| value.contains(plan_path.to_string_lossy().as_ref()))
        }));
}

#[tokio::test]
async fn turn_end_work_item_plan_artifact_refresh_covers_noop_change_and_missing() {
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

    // Unchanged artifact: turn-end commit is a noop and keeps the snapshot.
    let unchanged = runtime
        .create_work_item(
            "Keep unchanged artifact stable".into(),
            Some(WorkItemPlanStatus::NeedsInput),
            Some("unchanged plan".into()),
            Vec::new(),
        )
        .await
        .unwrap();
    bind_turn_to_work_item(&runtime, &unchanged.id).await;
    let committed = runtime
        .maybe_commit_turn_end_work_item_transition()
        .await
        .unwrap()
        .unwrap();
    assert_eq!(committed.id, unchanged.id);
    assert_eq!(committed.revision, unchanged.revision);
    assert_eq!(committed.plan_status, WorkItemPlanStatus::NeedsInput);
    assert_eq!(committed.plan_artifact, unchanged.plan_artifact);
    let latest = runtime
        .latest_work_item(&unchanged.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(latest.revision, unchanged.revision);

    // Directly edited artifact: turn end refreshes the snapshot and writes an
    // audit event.
    let changed = runtime
        .create_work_item(
            "Refresh artifact at turn end".into(),
            Some(WorkItemPlanStatus::Ready),
            Some("initial plan".into()),
            Vec::new(),
        )
        .await
        .unwrap();
    let original_artifact = changed.plan_artifact.clone().unwrap();
    let plan_path = original_artifact.path.clone();
    std::fs::write(&plan_path, "changed plan body").unwrap();
    bind_turn_to_work_item(&runtime, &changed.id).await;
    let committed = runtime
        .maybe_commit_turn_end_work_item_transition()
        .await
        .unwrap()
        .unwrap();
    assert_eq!(committed.id, changed.id);
    assert_eq!(committed.revision, changed.revision + 1);
    let execution = runtime
        .inner
        .runtime_db
        .transitions()
        .load_execution_protocol_state_if_initialized("default")
        .unwrap()
        .unwrap();
    assert_eq!(
        execution.work_items[&committed.id].source_revision,
        committed.revision
    );
    assert_eq!(committed.plan_status, WorkItemPlanStatus::Ready);
    assert_ne!(
        committed.plan_artifact.as_ref().unwrap().hash,
        original_artifact.hash
    );
    assert_eq!(
        committed.plan_artifact.as_ref().unwrap().preview,
        "changed plan body"
    );
    let latest = runtime
        .latest_work_item(&changed.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        latest.plan_artifact.as_ref().unwrap().hash,
        committed.plan_artifact.as_ref().unwrap().hash
    );
    let events = runtime.storage().read_recent_events(20).unwrap();
    let refreshed = events
        .iter()
        .find(|event| {
            event.kind == "work_item_plan_artifact_refreshed"
                && event.data["work_item_id"].as_str() == Some(changed.id.as_str())
        })
        .expect("plan artifact refresh event");
    assert!(refreshed.data.get("plan_artifact").is_none());
    assert_eq!(
        refreshed.data["plan_artifact_hash"].as_str(),
        Some(committed.plan_artifact.as_ref().unwrap().hash.as_str())
    );
    assert_eq!(
        refreshed.data["preview_complete"].as_bool(),
        Some(committed.plan_artifact.as_ref().unwrap().preview_complete)
    );

    // Deleted artifact: turn-end refresh is rejected and revision is unchanged.
    let missing = runtime
        .create_work_item(
            "Reject missing artifact".into(),
            Some(WorkItemPlanStatus::Ready),
            Some("plan that should not disappear".into()),
            Vec::new(),
        )
        .await
        .unwrap();
    let missing_path = missing.plan_artifact.as_ref().unwrap().path.clone();
    std::fs::remove_file(&missing_path).unwrap();
    bind_turn_to_work_item(&runtime, &missing.id).await;
    let error = runtime
        .maybe_commit_turn_end_work_item_transition()
        .await
        .unwrap_err();
    assert!(error.to_string().contains("missing plan artifact"));
    assert!(!missing_path.exists());
    let latest = runtime
        .latest_work_item(&missing.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(latest.revision, missing.revision);
}

#[tokio::test]
async fn complete_work_item_refreshes_latest_plan_artifact_snapshot() {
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
    let work = runtime
        .create_work_item(
            "Complete with latest artifact".into(),
            Some(WorkItemPlanStatus::Ready),
            Some("initial completion plan".into()),
            Vec::new(),
        )
        .await
        .unwrap();
    let plan_path = work.plan_artifact.as_ref().unwrap().path.clone();
    std::fs::write(&plan_path, "completion plan after direct edit").unwrap();
    let expected =
        crate::work_item_plan::describe_plan_artifact(&plan_path, &work.agent_id, &work.id)
            .unwrap();

    let completed = runtime
        .complete_work_item(work.id.clone(), Vec::new())
        .await
        .unwrap();

    assert_eq!(completed.state, WorkItemState::Completing);
    assert_eq!(completed.plan_status, WorkItemPlanStatus::Ready);
    assert_eq!(completed.plan_artifact.as_ref(), Some(&expected));
    let latest = runtime.latest_work_item(&work.id).await.unwrap().unwrap();
    assert_eq!(latest.plan_artifact.as_ref(), Some(&expected));
}

#[tokio::test]
async fn work_item_tool_validation_reports_targeted_errors() {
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
    let work_item = runtime
        .create_work_item(
            "Reject bad work item tool input".into(),
            None,
            None,
            Vec::new(),
        )
        .await
        .unwrap();

    let parse_error_of = |tool_error: &holon_domain::ToolError| -> String {
        tool_error
            .details
            .as_ref()
            .and_then(|details| details.get("parse_error"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let recovery_hint_of = |tool_error: &holon_domain::ToolError| -> String {
        tool_error
            .recovery_hint
            .as_deref()
            .unwrap_or_default()
            .to_string()
    };

    let cases: Vec<(
        &str,
        &str,
        serde_json::Value,
        Box<dyn Fn(&holon_domain::ToolError)>,
    )> = vec![
        (
            "get-work-item-rejects-legacy-include-plan",
            "GetWorkItem",
            serde_json::json!({"work_item_id": work_item.id.clone(), "include_plan": true}),
            Box::new(|error: &holon_domain::ToolError| {
                assert_eq!(error.kind, "invalid_tool_input");
                assert!(parse_error_of(error).contains("unknown field `include_plan`"));
            }),
        ),
        (
            "list-work-items-rejects-legacy-include-plan",
            "ListWorkItems",
            serde_json::json!({"filter": "current", "include_plan": true}),
            Box::new(|error: &holon_domain::ToolError| {
                assert_eq!(error.kind, "invalid_tool_input");
                assert!(parse_error_of(error).contains("unknown field `include_plan`"));
            }),
        ),
        (
            "pick-clear-blocker-requires-reason",
            "PickWorkItem",
            serde_json::json!({
                "work_item_id": work_item.id.clone(),
                "clear_blocker": true
            }),
            Box::new(|error: &holon_domain::ToolError| {
                assert_eq!(error.kind, "invalid_tool_input");
                assert!(error.message.contains("clear_blocker"));
                assert!(error.message.contains("reason"));
                assert!(recovery_hint_of(error).contains("inspection focus"));
            }),
        ),
        (
            "update-empty-objective-rejected",
            "UpdateWorkItem",
            serde_json::json!({
                "work_item_id": work_item.id.clone(),
                "objective": "   "
            }),
            Box::new(|error: &holon_domain::ToolError| {
                assert_eq!(error.kind, "invalid_tool_input");
                assert!(error.message.contains("objective"));
            }),
        ),
        (
            "update-old-plan-shape-returns-state-example-hint",
            "UpdateWorkItem",
            serde_json::json!({
                "work_item_id": "item-1",
                "todo_list": [
                    { "text": "inspect current handler", "status": "completed" }
                ]
            }),
            Box::new(|error: &holon_domain::ToolError| {
                assert_eq!(error.kind, "invalid_tool_input");
                let parse_error = parse_error_of(error);
                assert!(parse_error.contains("unknown field `status`"));
                assert!(parse_error.contains("state"));
                let recovery_hint = recovery_hint_of(error);
                assert!(recovery_hint.contains("work_item_id"));
                assert!(recovery_hint.contains("\"state\":\"completed\""));
                assert!(recovery_hint.contains("pending, in_progress, or completed"));
            }),
        ),
        (
            "update-missing-id-returns-top-level-field-hint",
            "UpdateWorkItem",
            serde_json::json!({
                "todo_list": [
                    { "text": "inspect current handler", "state": "completed" }
                ]
            }),
            Box::new(|error: &holon_domain::ToolError| {
                assert_eq!(error.kind, "invalid_tool_input");
                let recovery_hint = recovery_hint_of(error);
                assert!(recovery_hint.contains("UpdateWorkItem schema"));
                assert!(recovery_hint.contains("work_item_id"));
                assert!(recovery_hint.contains("\"state\":\"completed\""));
            }),
        ),
    ];

    for (case, tool_name, input, check) in cases {
        let tool_error = match registry
            .execute(
                &runtime,
                "default",
                &AuthorityClass::OperatorInstruction,
                &crate::tool::ToolCall {
                    id: format!("{case}-call"),
                    name: tool_name.into(),
                    input,
                },
            )
            .await
        {
            // Schema-level failures surface as Err; handler-level tool
            // failures are reported through the response envelope.
            Err(error) => crate::tool::tool_error_from_anyhow(&error),
            Ok(error) => error
                .0
                .envelope
                .error
                .as_ref()
                .unwrap_or_else(|| panic!("case={case}: expected a tool error"))
                .clone(),
        };
        check(&tool_error);
    }
}

#[tokio::test]
async fn update_work_item_can_refine_objective_and_todo_list_together() {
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
    let work_item = runtime
        .create_work_item("Fix issue #869".into(), None, None, Vec::new())
        .await
        .unwrap();

    let (update_result, _) = registry
        .execute(
            &runtime,
            "default",
            &AuthorityClass::OperatorInstruction,
            &crate::tool::ToolCall {
                id: "refine-target-and-plan".into(),
                name: "UpdateWorkItem".into(),
                input: serde_json::json!({
                    "work_item_id": work_item.id.clone(),
                    "objective": "Fix issue #869 by allowing objective refinement",
                    "todo_list": [
                        { "text": "extend UpdateWorkItem schema", "state": "completed" },
                        { "text": "verify target update persistence", "state": "in_progress" }
                    ]
                }),
            },
        )
        .await
        .unwrap();
    let payload = update_result.envelope.result.unwrap();
    assert_eq!(
        payload["work_item"]["objective"].as_str(),
        Some("Fix issue #869 by allowing objective refinement")
    );
    assert_eq!(
        payload["work_item"]["todo_list"][0]["state"].as_str(),
        Some("completed")
    );
    assert_eq!(
        payload["work_item"]["todo_list"][1]["state"].as_str(),
        Some("in_progress")
    );

    let latest = runtime
        .latest_work_item(&work_item.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        latest.objective,
        "Fix issue #869 by allowing objective refinement"
    );
}

#[tokio::test]
async fn persist_brief_binds_current_turn_work_item_and_commits_unique_created_event() {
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

    let work_item_id = seed_bound_work_item(&runtime, WorkItemState::Open, None, None).await;

    runtime
        .persist_brief(&BriefRecord::new(
            "default",
            BriefKind::Result,
            "bound brief",
            None,
            None,
        ))
        .await
        .unwrap();

    let briefs = runtime.recent_briefs(10).await.unwrap();
    assert_eq!(briefs.len(), 1);
    assert_eq!(
        briefs[0].work_item_id.as_deref(),
        Some(work_item_id.as_str())
    );

    let brief = BriefRecord::new(
        "default",
        BriefKind::Result,
        "atomic publication",
        None,
        None,
    );
    runtime.persist_brief(&brief).await.unwrap();
    // Duplicate publication (for example a retry after a crash between the
    // old record/event steps) must not produce a second brief_created event.
    runtime.persist_brief(&brief).await.unwrap();

    let events = runtime.storage().read_recent_events(usize::MAX).unwrap();
    let brief_created: Vec<_> = events
        .iter()
        .filter(|event| event.kind == "brief_created")
        .collect();
    assert_eq!(
        brief_created.len(),
        2,
        "bound brief plus exactly one created event for the republished brief"
    );
    let stored = runtime
        .brief_by_id(&brief.id)
        .await
        .unwrap()
        .expect("brief readable");
    assert_eq!(
        stored.created_event_seq,
        Some(brief_created[1].event_seq),
        "brief must link to its unique created event"
    );
}

#[tokio::test]
async fn create_callback_returns_default_ingress_with_current_turn_work_item() {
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

    seed_bound_work_item(&runtime, WorkItemState::Open, None, None).await;

    runtime
        .create_callback(
            "wait for review".into(),
            "github".into(),
            "review_submitted".into(),
            Some("pull_request:302".into()),
            CallbackDeliveryMode::WakeHint,
        )
        .await
        .unwrap();

    let descriptors = runtime.latest_external_triggers().await.unwrap();
    assert_eq!(descriptors.len(), 1);
    assert_eq!(descriptors[0].scope, ExternalTriggerScope::Agent);
}

#[tokio::test]
async fn interactive_tool_execution_binds_current_turn_work_item() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(OneToolThenTextProvider {
            calls: Mutex::new(0),
        }),
        "default".into(),
        ContextConfig {
            prompt_budget_estimated_tokens: 16384,
            compaction_keep_recent_estimated_tokens: 2048,
            ..context_config()
        },
    )
    .unwrap();

    let work_item = runtime
        .create_work_item("verify binding".into(), None, None, Vec::new())
        .await
        .unwrap();
    runtime.pick_work_item(work_item.id.clone()).await.unwrap();
    let message = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "run one verification command".into(),
        },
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

    let tools = runtime.storage().read_recent_tool_executions(10).unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].tool_name, "ExecCommand");
    assert_eq!(
        tools[0].work_item_id.as_deref(),
        Some(work_item.id.as_str())
    );
}

#[tokio::test]
async fn complete_work_item_promotes_same_round_report_and_binds_evidence() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let seed_runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("done")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let work_item = seed_runtime
        .create_work_item("ship completion report".into(), None, None, Vec::new())
        .await
        .unwrap();
    seed_runtime
        .pick_work_item(work_item.id.clone())
        .await
        .unwrap();

    let report_text = "Implemented completion report promotion and verified focused tests.";
    let expected_work_revision = seed_runtime
        .latest_work_item(&work_item.id)
        .await
        .unwrap()
        .unwrap()
        .revision;
    let provider = Arc::new(CompleteWorkItemReportProvider {
        work_item_id: work_item.id.clone(),
        report_text: Some(report_text.into()),
        validate_detached_sequence: false,
        calls: Mutex::new(0),
    });
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        provider.clone(),
        "default".into(),
        continuation_context_config(),
    )
    .unwrap();
    let mut message = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: Some("control".into()),
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "finish the tracked work".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::HttpControlPrompt,
        AdmissionContext::ControlAuthenticated,
    );
    message.work_item_id = Some(work_item.id.clone());

    let mut runtime_task = tokio::spawn(runtime.clone().run());
    runtime.enqueue(message.clone()).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            if runtime
                .storage()
                .read_recent_events(200)
                .unwrap()
                .iter()
                .any(|event| {
                    event.kind == "work_item_written"
                        && event.data["action"].as_str() == Some("completed")
                        && event.data["work_item_id"].as_str() == Some(work_item.id.as_str())
                })
            {
                break;
            }
            if runtime_task.is_finished() {
                panic!(
                    "runtime exited before completion commit: {:#}",
                    (&mut runtime_task)
                        .await
                        .expect("runtime task join")
                        .expect_err("runtime unexpectedly completed")
                );
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("timed out waiting for canonical completion commit");
    assert_eq!(
        *provider.calls.lock().await,
        1,
        "same-round completion must terminate the provider loop"
    );
    let state = runtime.agent_state().await.unwrap();
    assert_eq!(state.total_model_rounds, 1);
    assert_eq!(state.total_input_tokens, 10);
    assert_eq!(state.total_output_tokens, 10);

    let completed = runtime
        .latest_work_item(&work_item.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(completed.state, WorkItemState::Completed);
    assert_eq!(completed.result_summary, None);
    let briefs = runtime.recent_briefs(10).await.unwrap();
    let result_briefs = briefs
        .iter()
        .filter(|brief| brief.kind == BriefKind::Result && brief.text == report_text)
        .collect::<Vec<_>>();
    assert_eq!(
        result_briefs.len(),
        1,
        "completion report should produce exactly one user-facing result brief"
    );
    assert_eq!(
        result_briefs[0].work_item_id.as_deref(),
        Some(work_item.id.as_str())
    );
    assert_eq!(
        completed.result_brief_id.as_deref(),
        Some(result_briefs[0].id.as_str())
    );
    let completion_intent = completed
        .completion_intent
        .as_ref()
        .expect("completed work item should retain completion intent");
    assert_eq!(
        completion_intent.source_message_id.as_deref(),
        Some(message.id.as_str())
    );
    assert_eq!(
        completion_intent.source_turn_id.as_deref(),
        result_briefs[0].turn_id.as_deref()
    );
    assert_eq!(
        completion_intent.expected_work_revision,
        expected_work_revision
    );
    assert_eq!(completion_intent.report_state, CompletionReportState::Bound);
    assert_eq!(
        completion_intent.result_brief_id.as_deref(),
        Some(result_briefs[0].id.as_str())
    );
    assert_eq!(result_briefs[0].turn_index, Some(1));
    assert!(runtime
        .storage()
        .latest_delivery_summary(&work_item.id)
        .unwrap()
        .is_none());
    // The normal result brief is no longer suppressed — it coexists with the
    // promoted completion report brief.
    let normal_brief = briefs.iter().find(|brief| {
        brief.kind == BriefKind::Result
            && brief.related_message_id.as_deref() == Some(message.id.as_str())
    });
    assert!(
        normal_brief.is_some(),
        "normal terminal result brief should exist"
    );
    let tools = runtime.storage().read_recent_tool_executions(10).unwrap();
    let complete_tool = tools
        .iter()
        .find(|tool| tool.tool_name == "CompleteWorkItem")
        .expect("completion tool should be recorded");
    assert_eq!(
        complete_tool.work_item_id.as_deref(),
        Some(work_item.id.as_str())
    );
    let transcript = runtime.storage().read_recent_transcript(10).unwrap();
    let assistant_round = transcript
        .iter()
        .find(|entry| entry.kind == crate::types::TranscriptEntryKind::AssistantRound)
        .expect("assistant round should be recorded");
    assert_eq!(
        assistant_round.data["work_item_id"].as_str(),
        Some(work_item.id.as_str())
    );
    let tool_results = transcript
        .iter()
        .find(|entry| entry.kind == crate::types::TranscriptEntryKind::ToolResults)
        .expect("tool results should be recorded");
    // New format uses refs with provider_visible_text
    let refs = tool_results
        .data
        .get("refs")
        .and_then(|v| v.as_array())
        .expect("missing refs array in new format");
    let content = refs[0]
        .get("provider_visible_text")
        .and_then(|v| v.as_str())
        .expect("provider_visible_text");
    let tool_result: serde_json::Value = serde_json::from_str(content).unwrap();
    assert_eq!(
        tool_result["result"]["completion_report_promoted"].as_bool(),
        Some(true)
    );
    runtime_task.abort();
}

async fn assert_update_then_complete_work_item(
    work_item_bound: bool,
    report_placement: UpdateCompletionReportPlacement,
    same_response: bool,
) {
    use crate::domain::execution_protocol::{
        ExecutionAttemptState, ExecutionBinding, ExecutionOutcome, TurnAttribution, TurnOutcome,
        TurnSettlement, TurnWorkItemEffect, WorkItemExecutionState,
    };

    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let seed_runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("done")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let work_item = seed_runtime
        .create_work_item("complete after update".into(), None, None, Vec::new())
        .await
        .unwrap();
    seed_runtime
        .pick_work_item(work_item.id.clone())
        .await
        .unwrap();
    let provider = Arc::new(UpdateThenCompleteWorkItemProvider {
        work_item_id: work_item.id.clone(),
        report_placement,
        same_response,
        calls: Mutex::new(0),
    });
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        provider.clone(),
        "default".into(),
        continuation_context_config(),
    )
    .unwrap();
    let mut message = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: Some("control".into()),
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Interject,
        MessageBody::Text {
            text: "update and finish the focused work".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::HttpControlPrompt,
        AdmissionContext::ControlAuthenticated,
    );
    if work_item_bound {
        message.work_item_id = Some(work_item.id.clone());
    }
    runtime.enqueue(message.clone()).await.unwrap();
    let runtime_task = tokio::spawn(runtime.clone().run());
    let turn = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            if let Some(turn) = runtime
                .storage()
                .read_recent_turns(10)
                .unwrap()
                .into_iter()
                .find(|turn| {
                    turn.input_message_ids.contains(&message.id) && turn.terminal.is_some()
                })
            {
                break turn;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await;
    runtime_task.abort();
    let turn = turn.expect("completion should settle the admitted turn");
    assert_eq!(
        turn.terminal.as_ref().unwrap().kind,
        TurnTerminalKind::Completed,
        "completion failed: {:?}",
        runtime.storage().read_recent_events(30).unwrap()
    );
    let completed = runtime
        .latest_work_item(&work_item.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(completed.state, WorkItemState::Completed);
    assert_eq!(completed.objective, "updated before completion");
    let intent = completed.completion_intent.as_ref().unwrap();
    assert_eq!(intent.expected_work_revision, completed.revision - 1);
    assert!(intent.expected_work_revision > work_item.revision);
    assert_eq!(
        runtime
            .inner
            .runtime_db
            .queue_entries()
            .latest(&message.id)
            .unwrap()
            .unwrap()
            .status,
        QueueEntryStatus::Processed
    );
    let briefs = runtime.recent_briefs(10).await.unwrap();
    let report = briefs
        .iter()
        .find(|brief| Some(&brief.id) == completed.result_brief_id.as_ref())
        .expect("completion must publish its canonical report");
    assert_eq!(report.text, "Updated and completed the tracked work.");
    assert_eq!(report.turn_id.as_deref(), Some(turn.turn_id.as_str()));
    assert_eq!(
        briefs
            .iter()
            .filter(|brief| brief.text == report.text)
            .count(),
        1
    );
    let tools = runtime.storage().read_recent_tool_executions(10).unwrap();
    for name in ["UpdateWorkItem", "CompleteWorkItem"] {
        let tool = tools.iter().find(|tool| tool.tool_name == name).unwrap();
        assert_eq!(tool.status, ToolExecutionStatus::Success);
        assert!(turn.tool_execution_ids.contains(&tool.id));
    }
    let protocol = runtime
        .inner
        .runtime_db
        .transitions()
        .load_execution_protocol_state_if_initialized("default")
        .unwrap()
        .unwrap();
    let attempt = protocol
        .attempts
        .values()
        .find(|attempt| attempt.source_message_id.as_deref() == Some(message.id.as_str()))
        .unwrap();
    assert!(if work_item_bound {
        attempt.binding == ExecutionBinding::for_work_item("default", work_item.id.as_str())
    } else {
        matches!(&attempt.binding, ExecutionBinding::Agent {
            agent_id,
            attribution: TurnAttribution { work_item_id: None, interaction_id: Some(_) },
        } if agent_id == "default")
    });
    assert_eq!(attempt.state, ExecutionAttemptState::Settled);
    let outcomes = protocol
        .outcomes
        .values()
        .filter(|outcome| outcome.attempt_id == attempt.attempt_id)
        .collect::<Vec<_>>();
    assert_eq!(outcomes.len(), 1);
    assert!(if work_item_bound {
        assert_eq!(
            attempt.admitted_fences.work_item_source_revision,
            Some(work_item.revision)
        );
        matches!(&outcomes[0].outcome, ExecutionOutcome::Turn(TurnSettlement {
            outcome: TurnOutcome::Completed,
            work_item_effect: Some(TurnWorkItemEffect::Complete { completion }),
        }) if completion == &report.id)
    } else {
        matches!(
            &outcomes[0].outcome,
            ExecutionOutcome::Turn(TurnSettlement {
                outcome: TurnOutcome::Completed,
                work_item_effect: None,
            })
        )
    });
    assert!(matches!(
        protocol.work_items[&work_item.id].state,
        WorkItemExecutionState::Terminal { .. }
    ));
    assert_eq!(
        *provider.calls.lock().await,
        (if same_response { 1 } else { 2 })
            + usize::from(report_placement != UpdateCompletionReportPlacement::BeforeCompletion)
    );
}

#[tokio::test]
async fn conversation_update_then_complete_work_item_same_round() {
    assert_update_then_complete_work_item(
        false,
        UpdateCompletionReportPlacement::BeforeCompletion,
        false,
    )
    .await;
}

#[tokio::test]
async fn conversation_update_then_complete_work_item_deferred() {
    assert_update_then_complete_work_item(
        false,
        UpdateCompletionReportPlacement::AfterCompletion,
        false,
    )
    .await;
}

#[tokio::test]
async fn bound_update_then_complete_work_item_same_round() {
    assert_update_then_complete_work_item(
        true,
        UpdateCompletionReportPlacement::BeforeCompletion,
        false,
    )
    .await;
}

#[tokio::test]
async fn bound_update_then_complete_work_item_deferred() {
    assert_update_then_complete_work_item(
        true,
        UpdateCompletionReportPlacement::AfterCompletion,
        false,
    )
    .await;
}

#[tokio::test]
async fn conversation_update_then_complete_work_item_same_response() {
    assert_update_then_complete_work_item(
        false,
        UpdateCompletionReportPlacement::BeforeCompletion,
        true,
    )
    .await;
}

#[tokio::test]
async fn conversation_update_then_complete_work_item_same_response_deferred() {
    assert_update_then_complete_work_item(
        false,
        UpdateCompletionReportPlacement::AfterCompletion,
        true,
    )
    .await;
}

#[tokio::test]
async fn conversation_update_then_complete_work_item_discards_report_before_update() {
    assert_update_then_complete_work_item(
        false,
        UpdateCompletionReportPlacement::BeforeUpdate,
        true,
    )
    .await;
}

#[tokio::test]
async fn lifecycle_completion_registers_missing_legacy_work_item_execution() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let mut work_item = WorkItemRecord::new(
        "default",
        "complete pre-execution-protocol work",
        WorkItemState::Open,
    );
    work_item.plan_status = WorkItemPlanStatus::NeedsInput;
    let mut state = AgentState::new("default");
    state.current_work_item_id = Some(work_item.id.clone());
    write_original_v81_work_fixture(dir.path(), &work_item, &state);

    let provider = Arc::new(CompleteWorkItemReportProvider {
        work_item_id: work_item.id.clone(),
        report_text: Some("Closed the legacy tracked work.".into()),
        validate_detached_sequence: false,
        calls: Mutex::new(0),
    });
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        provider,
        "default".into(),
        continuation_context_config(),
    )
    .unwrap();
    let message = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: Some("control".into()),
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "close the legacy work item".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::HttpControlPrompt,
        AdmissionContext::ControlAuthenticated,
    );

    let mut runtime_task = tokio::spawn(runtime.clone().run());
    runtime.enqueue(message).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            if runtime
                .latest_work_item(&work_item.id)
                .await
                .unwrap()
                .is_some_and(|record| record.state == WorkItemState::Completed)
            {
                break;
            }
            if runtime_task.is_finished() {
                panic!(
                    "runtime exited before legacy completion commit: {:#}",
                    (&mut runtime_task)
                        .await
                        .expect("runtime task join")
                        .expect_err("runtime unexpectedly completed")
                );
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("timed out waiting for legacy completion commit");
    runtime_task.abort();

    let completed = runtime
        .latest_work_item(&work_item.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(completed.state, WorkItemState::Completed);
    let execution = runtime
        .inner
        .runtime_db
        .transitions()
        .load_execution_protocol_state_if_initialized("default")
        .unwrap()
        .unwrap();
    assert!(matches!(
        execution.work_items.get(&work_item.id).map(|record| &record.state),
        Some(crate::domain::execution_protocol::WorkItemExecutionState::Terminal {
            completion,
            ..
        }) if Some(completion.as_str()) == completed.result_brief_id.as_deref()
    ));
}

#[tokio::test]
async fn standalone_turn_writer_rejects_prepared_completion() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let seed_runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("done")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let caller = seed_runtime
        .create_work_item(
            "resume caller after completion".into(),
            None,
            None,
            Vec::new(),
        )
        .await
        .unwrap();
    seed_runtime
        .pick_work_item(caller.id.clone())
        .await
        .unwrap();
    let callee = seed_runtime
        .create_work_item("complete callee".into(), None, None, Vec::new())
        .await
        .unwrap();
    seed_runtime
        .pick_work_item(callee.id.clone())
        .await
        .unwrap();
    assert_eq!(
        seed_runtime
            .storage()
            .latest_work_item_continuations()
            .unwrap()
            .len(),
        1
    );

    let provider = Arc::new(CompleteWorkItemReportProvider {
        work_item_id: callee.id.clone(),
        report_text: Some("Callee work is complete.".into()),
        validate_detached_sequence: false,
        calls: Mutex::new(0),
    });
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        provider.clone(),
        "default".into(),
        continuation_context_config(),
    )
    .unwrap();
    let mut message = MessageEnvelope::new(
        "default",
        MessageKind::SystemTick,
        MessageOrigin::System {
            subsystem: "work_queue".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "finish the callee".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::RuntimeSystem,
        AdmissionContext::RuntimeOwned,
    );
    bind_autonomous_work_queue_tick(&mut message, &callee, "continue_active");
    let message = runtime.enqueue(message).await.unwrap();
    assert!(matches!(
        scheduler_executor::SchedulerDecisionExecutor::new(&runtime)
            .poll()
            .await
            .unwrap(),
        scheduler_executor::RunLoopPoll::Message(_)
    ));
    let activation_id = scheduler_executor::canonical_activation_id(&message.id);

    let transition = runtime
        .process_interactive_message_deferred_with_cleanup(
            &message,
            None,
            Some(ExecutionAdmissionProvenance::Canonical {
                scenario_class: scheduler::WORK_ITEM_AUTONOMOUS_CONTINUATION_SCENARIO,
                activation_id,
            }),
            LoopControlOptions {
                max_tool_rounds: None,
            },
            message
                .trace_context
                .as_ref()
                .map(crate::observability::TraceContext::child),
        )
        .await
        .unwrap();
    let error = runtime
        .persist_terminal_transition(&transition)
        .await
        .expect_err("standalone Turn persistence must not bypass CompletionCommit");

    assert_eq!(
        *provider.calls.lock().await,
        1,
        "CompleteWorkItem must still terminate the provider loop"
    );
    assert!(error
        .to_string()
        .contains("canonical queue terminal settlement"));
    assert_eq!(
        runtime
            .latest_work_item(&callee.id)
            .await
            .unwrap()
            .unwrap()
            .state,
        WorkItemState::Open
    );
    let state = runtime.agent_state().await.unwrap();
    assert_eq!(
        state.current_work_item_id.as_deref(),
        Some(callee.id.as_str())
    );
    assert_eq!(
        runtime
            .storage()
            .latest_work_item_continuations()
            .unwrap()
            .into_iter()
            .find(|frame| frame.active_work_item_id == callee.id)
            .map(|frame| frame.state),
        Some(WorkItemContinuationState::Active)
    );
}

#[tokio::test]
async fn atomic_completion_rolls_back_all_effects_on_transition_failure() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("unused")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let work_item = runtime
        .create_work_item("complete atomically".into(), None, None, Vec::new())
        .await
        .unwrap();
    runtime.pick_work_item(work_item.id.clone()).await.unwrap();
    let before = runtime
        .latest_work_item(&work_item.id)
        .await
        .unwrap()
        .unwrap();
    let state_before = runtime.agent_state().await.unwrap();
    let result_brief_ids_before = runtime
        .recent_briefs(100)
        .await
        .unwrap()
        .into_iter()
        .filter(|brief| {
            brief.kind == BriefKind::Result
                && brief.work_item_id.as_deref() == Some(work_item.id.as_str())
        })
        .map(|brief| brief.id)
        .collect::<Vec<_>>();

    runtime.inject_next_transition_fault(
        crate::runtime_db::transitions::TransitionFaultPoint::AfterCanonicalWrites,
    );
    let error = runtime
        .complete_work_item_with_report(
            work_item.id.clone(),
            WorkItemCompletionAuthority::Control,
            "Atomic completion report".into(),
            Vec::new(),
            Some(1),
            Some(1),
            Some("turn-atomic-completion".into()),
            Some("message-atomic-completion".into()),
            Some("assistant-round-atomic-completion".into()),
            Some("tool-call-atomic-completion".into()),
            Vec::new(),
        )
        .await
        .expect_err("injected transition fault should fail completion");
    assert_injected_transition_fault(&error);

    let after = runtime
        .latest_work_item(&work_item.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after, before);
    assert_eq!(runtime.agent_state().await.unwrap(), state_before);
    let result_brief_ids_after = runtime
        .recent_briefs(100)
        .await
        .unwrap()
        .into_iter()
        .filter(|brief| {
            brief.kind == BriefKind::Result
                && brief.work_item_id.as_deref() == Some(work_item.id.as_str())
        })
        .map(|brief| brief.id)
        .collect::<Vec<_>>();
    assert_eq!(result_brief_ids_after, result_brief_ids_before);
}

#[tokio::test]
async fn lifecycle_execution_can_complete_without_borrowing_work_item_authority() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("unused")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let work_item = runtime
        .create_work_item(
            "complete from lifecycle execution".into(),
            None,
            None,
            Vec::new(),
        )
        .await
        .unwrap();
    let execution_binding = WorkItemExecutionBinding {
        activation_id: Some("activation-lifecycle".into()),
        admission_provenance: None,
        source_message_id: "message-lifecycle".into(),
        turn_id: "turn-lifecycle".into(),
        owner: None,
        work_item_id: None,
        claimed_work_revision: None,
    };
    {
        let mut guard = runtime.begin_mutation().await.unwrap();
        guard.state.current_execution_binding = Some(execution_binding.clone());
        guard.persist_state(&runtime.inner.storage).await.unwrap();
    }

    let completed = runtime
        .complete_work_item_with_report(
            work_item.id.clone(),
            WorkItemCompletionAuthority::AgentExecution {
                binding: execution_binding,
                effective_work_item_id: None,
            },
            "Lifecycle completion report".into(),
            Vec::new(),
            Some(4),
            Some(2),
            Some("turn-lifecycle".into()),
            Some("message-lifecycle".into()),
            Some("assistant-round-lifecycle".into()),
            Some("tool-call-lifecycle".into()),
            Vec::new(),
        )
        .await
        .unwrap()
        .into_record();
    assert_eq!(completed.state, WorkItemState::Completed);
    let intent = completed.completion_intent.expect("completion intent");
    assert_eq!(intent.source_activation_id, None);
    assert_eq!(
        intent.source_message_id.as_deref(),
        Some("message-lifecycle")
    );
    assert_eq!(intent.source_turn_id.as_deref(), Some("turn-lifecycle"));
    assert_eq!(intent.expected_work_revision, work_item.revision);
}

#[tokio::test]
async fn control_completion_ignores_unrelated_execution_binding() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("unused")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let target = runtime
        .create_work_item("control completion target".into(), None, None, Vec::new())
        .await
        .unwrap();
    let active = runtime
        .create_work_item("active agent execution".into(), None, None, Vec::new())
        .await
        .unwrap();
    {
        let mut guard = runtime.begin_mutation().await.unwrap();
        guard.state.status = AgentStatus::AwakeRunning;
        guard.state.current_run_id = Some("run-active".into());
        guard.state.current_work_item_id = Some(active.id.clone());
        guard.state.current_turn_work_item_id = Some(active.id.clone());
        guard.state.current_execution_binding = Some(WorkItemExecutionBinding {
            activation_id: Some("activation-active".into()),
            admission_provenance: None,
            source_message_id: "message-active".into(),
            turn_id: "turn-active".into(),
            owner: None,
            work_item_id: Some(active.id.clone()),
            claimed_work_revision: Some(active.revision),
        });
        guard.persist_state(&runtime.inner.storage).await.unwrap();
    }

    let completed = runtime
        .complete_work_item_with_report(
            target.id.clone(),
            WorkItemCompletionAuthority::Control,
            "Completed through authenticated control.".into(),
            Vec::new(),
            None,
            None,
            None,
            None,
            None,
            None,
            Vec::new(),
        )
        .await
        .expect("control authority should not borrow the active execution binding")
        .into_record();

    assert_eq!(completed.state, WorkItemState::Completed);
    let intent = completed.completion_intent.expect("completion intent");
    assert_eq!(intent.source_activation_id, None);
    assert_eq!(intent.source_message_id, None);
    assert_eq!(intent.source_turn_id, None);
    let state = runtime.agent_state().await.unwrap();
    assert_eq!(state.status, AgentStatus::AwakeRunning);
    assert_eq!(state.current_run_id.as_deref(), Some("run-active"));
    assert_eq!(
        state.current_work_item_id.as_deref(),
        Some(active.id.as_str())
    );
    assert_eq!(
        state.current_turn_work_item_id.as_deref(),
        Some(active.id.as_str())
    );
    assert_eq!(
        state
            .current_execution_binding
            .as_ref()
            .and_then(|binding| binding.work_item_id.as_deref()),
        Some(active.id.as_str())
    );
}

#[tokio::test]
async fn work_item_execution_completes_an_unrelated_work_item_detached() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("unused")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let active = runtime
        .create_work_item("active execution".into(), None, None, Vec::new())
        .await
        .unwrap();
    let unrelated = runtime
        .create_work_item("unrelated completion target".into(), None, None, Vec::new())
        .await
        .unwrap();
    let execution_binding = WorkItemExecutionBinding {
        activation_id: Some("activation-active".into()),
        admission_provenance: None,
        source_message_id: "message-active".into(),
        turn_id: "turn-active".into(),
        owner: None,
        work_item_id: Some(active.id.clone()),
        claimed_work_revision: Some(active.revision),
    };
    {
        let mut guard = runtime.begin_mutation().await.unwrap();
        guard.state.status = AgentStatus::AwakeRunning;
        guard.state.current_run_id = Some("run-active".into());
        guard.state.current_work_item_id = Some(active.id.clone());
        guard.state.current_turn_work_item_id = Some(active.id.clone());
        guard.state.current_execution_binding = Some(execution_binding.clone());
        guard.persist_state(&runtime.inner.storage).await.unwrap();
    }

    let completed = runtime
        .complete_work_item_with_report(
            unrelated.id.clone(),
            WorkItemCompletionAuthority::AgentExecution {
                binding: execution_binding,
                effective_work_item_id: Some(active.id.clone()),
            },
            "Completed detached from the active WorkItem execution.".into(),
            Vec::new(),
            Some(1),
            Some(1),
            Some("turn-active".into()),
            Some("message-active".into()),
            Some("assistant-round-active".into()),
            Some("tool-call-active".into()),
            Vec::new(),
        )
        .await
        .expect("unrelated WorkItem completion should use detached settlement")
        .into_record();
    assert_eq!(completed.state, WorkItemState::Completed);
    assert_eq!(
        completed
            .completion_intent
            .as_ref()
            .and_then(|intent| intent.source_activation_id.as_deref()),
        None
    );
    let state = runtime.agent_state().await.unwrap();
    assert_eq!(state.status, AgentStatus::AwakeRunning);
    assert_eq!(state.current_run_id.as_deref(), Some("run-active"));
    assert_eq!(
        state.current_work_item_id.as_deref(),
        Some(active.id.as_str())
    );
    assert_eq!(
        state.current_turn_work_item_id.as_deref(),
        Some(active.id.as_str())
    );
    assert_eq!(
        state
            .current_execution_binding
            .as_ref()
            .and_then(|binding| binding.work_item_id.as_deref()),
        Some(active.id.as_str())
    );
}

#[tokio::test]
async fn control_work_commands_reject_cross_work_item_writes_during_an_open_attempt() {
    use crate::runtime_db::transitions::WorkCommandLane;

    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("unused")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let active = runtime
        .create_work_item("active execution owner".into(), None, None, Vec::new())
        .await
        .unwrap();
    runtime.pick_work_item(active.id.clone()).await.unwrap();
    let target = runtime
        .create_work_item(
            "unrelated control command target".into(),
            None,
            None,
            Vec::new(),
        )
        .await
        .unwrap();
    let _scheduled = start_work_tool_execution_fixture(
        &runtime,
        "message-active",
        "turn-active",
        Some(&active.id),
        false,
    )
    .await;
    let before_state = runtime.agent_state().await.unwrap();

    let completion = runtime
        .complete_work_item_with_report(
            target.id.clone(),
            WorkItemCompletionAuthority::Control,
            "Must not complete while another WorkItem is executing.".into(),
            Vec::new(),
            None,
            None,
            None,
            None,
            None,
            None,
            Vec::new(),
        )
        .await
        .map(|_| ());
    let pick = runtime
        .pick_work_item_in_lane(target.id.clone(), None, false, Some(WorkCommandLane::Idle))
        .await
        .map(|_| ());
    let update = runtime
        .update_work_item_fields_in_lane(
            target.id.clone(),
            Some("proposed control update".into()),
            None,
            None,
            None,
            Some(WorkCommandLane::Idle),
        )
        .await
        .map(|_| ());
    for result in [completion, pick, update] {
        let error = result.expect_err("control command must reject the open agent lane");
        assert_eq!(
            error
                .chain()
                .find_map(|cause| cause.downcast_ref::<crate::runtime_error::RuntimeError>())
                .map(|error| error.descriptor().code.as_str()),
            Some("work_item_execution_active"),
            "{error:#}"
        );
    }
    assert_eq!(runtime.agent_state().await.unwrap(), before_state);
    assert_eq!(
        runtime.latest_work_item(&target.id).await.unwrap().unwrap(),
        target
    );
}

/// Rewrite the open attempt's payload hints. These are preallocated or replay
/// hints, never the authoritative live turn identity.
fn rewrite_open_attempt_hints(
    runtime: &RuntimeHandle,
    turn_id: Option<&str>,
    source_message_id: Option<&str>,
    recovery_of_attempt_id: Option<&str>,
) {
    let protocol = runtime
        .inner
        .runtime_db
        .transitions()
        .load_execution_protocol_state_if_initialized("default")
        .unwrap()
        .expect("the fixture left canonical execution state");
    let mut attempt = protocol
        .open_attempt()
        .expect("the fixture left an open attempt")
        .clone();
    attempt.turn_id = turn_id.map(ToString::to_string);
    attempt.source_message_id = source_message_id.map(ToString::to_string);
    attempt.recovery_of_attempt_id = recovery_of_attempt_id.map(ToString::to_string);
    let lifecycle_state = serde_json::to_value(attempt.state)
        .unwrap()
        .as_str()
        .unwrap()
        .to_string();
    runtime
        .inner
        .runtime_db
        .transaction(|tx| {
            tx.execute(
                "INSERT INTO execution_protocol_attempts (
                   agent_id, attempt_id, lifecycle_state, source_identity_json,
                   source_generation, recovery_of_attempt_id, payload_json
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(agent_id, attempt_id) DO UPDATE SET
                   lifecycle_state = excluded.lifecycle_state,
                   recovery_of_attempt_id = excluded.recovery_of_attempt_id,
                   payload_json = excluded.payload_json",
                rusqlite::params![
                    attempt.agent_id,
                    attempt.attempt_id,
                    lifecycle_state,
                    serde_json::to_string(&attempt.source.identity).unwrap(),
                    attempt.source.generation as i64,
                    attempt.recovery_of_attempt_id,
                    serde_json::to_string(&attempt).unwrap(),
                ],
            )?;
            Ok(())
        })
        .unwrap();
}

#[tokio::test]
async fn detached_completion_from_live_turn_ignores_stale_attempt_hints() {
    use crate::runtime_db::transitions::WorkCommandLane;

    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("unused")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let active = runtime
        .create_work_item("active execution".into(), None, None, Vec::new())
        .await
        .unwrap();
    runtime.pick_work_item(active.id.clone()).await.unwrap();
    let fallback_target = runtime
        .create_work_item("fallback detached target".into(), None, None, Vec::new())
        .await
        .unwrap();
    let explicit_target = runtime
        .create_work_item("explicit detached target".into(), None, None, Vec::new())
        .await
        .unwrap();
    let _scheduled = start_work_tool_execution_fixture(
        &runtime,
        "message-active",
        "turn-active",
        Some(&active.id),
        false,
    )
    .await;
    let binding = runtime
        .agent_state()
        .await
        .unwrap()
        .current_execution_binding
        .expect("the live turn owns an execution binding");
    assert_eq!(binding.turn_id, "turn-active");
    // A recovery successor attempt carries replay hints instead of the live turn
    // identity; completion must not degrade to the idle lane because of them.
    rewrite_open_attempt_hints(
        &runtime,
        Some("turn-successor"),
        Some("attempt-predecessor"),
        Some("attempt-predecessor"),
    );

    let completed = runtime
        .complete_work_item_with_report(
            fallback_target.id.clone(),
            WorkItemCompletionAuthority::AgentExecution {
                binding: binding.clone(),
                effective_work_item_id: Some(active.id.clone()),
            },
            "Detached completion issued from the live turn.".into(),
            Vec::new(),
            Some(1),
            Some(1),
            Some(binding.turn_id.clone()),
            Some(binding.source_message_id.clone()),
            None,
            None,
            Vec::new(),
        )
        .await
        .expect("a live turn owns its detached completion lane")
        .into_record();
    assert_eq!(completed.state, WorkItemState::Completed);

    let WorkItemCompletionDispatch::Prepared(prepared) = runtime
        .prepare_work_item_completion_with_report(
            explicit_target.id.clone(),
            WorkItemCompletionAuthority::AgentExecution {
                binding: binding.clone(),
                effective_work_item_id: Some(active.id.clone()),
            },
            "Explicit issuing lane detached completion.".into(),
            Vec::new(),
            Some(1),
            Some(1),
            Some(binding.turn_id.clone()),
            Some(binding.source_message_id.clone()),
            None,
            None,
            "live_turn_tool_execution",
            Vec::new(),
        )
        .await
        .unwrap()
    else {
        panic!("a detached target should prepare an atomic commit");
    };
    assert_eq!(prepared.settlement, WorkItemCompletionSettlement::Detached);
    let committed = runtime
        .commit_prepared_detached_work_item_completion(
            prepared,
            Some(WorkCommandLane::for_binding(&binding)),
        )
        .await
        .expect("the issuing turn owns its detached completion commit");
    assert_eq!(committed.work_item.state, WorkItemState::Completed);
    assert!(
        runtime
            .storage()
            .read_recent_events(64)
            .unwrap()
            .iter()
            .all(|event| event.kind != "runtime_error"),
        "a live-turn detached completion must not record a runtime error"
    );
    let state = runtime.agent_state().await.unwrap();
    assert_eq!(
        state
            .current_execution_binding
            .as_ref()
            .map(|binding| binding.turn_id.as_str()),
        Some("turn-active")
    );
}

#[tokio::test]
async fn work_command_turn_lane_tracks_the_live_turn() {
    use crate::runtime_db::transitions::WorkCommandLane;

    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("unused")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let active = runtime
        .create_work_item("active execution".into(), None, None, Vec::new())
        .await
        .unwrap();
    runtime.pick_work_item(active.id.clone()).await.unwrap();
    let target = runtime
        .create_work_item("turn lane target".into(), None, None, Vec::new())
        .await
        .unwrap();
    let _scheduled = start_work_tool_execution_fixture(
        &runtime,
        "message-active",
        "turn-active",
        Some(&active.id),
        false,
    )
    .await;
    rewrite_open_attempt_hints(&runtime, None, None, None);

    let stale = runtime
        .pick_work_item_in_lane(
            target.id.clone(),
            None,
            false,
            Some(WorkCommandLane::Turn {
                turn_id: "turn-ended".into(),
                message_id: "message-ended".into(),
            }),
        )
        .await
        .map(|_| ());
    assert_eq!(
        stale
            .expect_err("a command issued for an ended turn must stay stale")
            .chain()
            .find_map(|cause| cause.downcast_ref::<crate::runtime_error::RuntimeError>())
            .map(|error| error.descriptor().code.as_str()),
        Some("work_item_execution_binding_stale")
    );

    let live = runtime
        .pick_work_item_in_lane(
            target.id.clone(),
            None,
            false,
            Some(WorkCommandLane::Turn {
                turn_id: "turn-active".into(),
                message_id: "message-active".into(),
            }),
        )
        .await
        .expect("the live turn owns the command lane");
    assert_eq!(live.current_work_item.id, target.id);
}

#[tokio::test]
async fn runtime_generated_recovery_lane_conflict_requeues_instead_of_aborting() {
    let lane_conflict = || {
        anyhow::Error::new(
            crate::runtime_error::RuntimeError::new(
                crate::runtime_error::RuntimeErrorDomain::Conflict,
                "work_item_execution_active",
                "work command requires the agent execution lane to be idle",
            )
            .with_safe_context("agent_id", "default"),
        )
    };
    let recovery = MessageEnvelope::new(
        "default",
        MessageKind::InternalFollowup,
        MessageOrigin::System {
            subsystem: "model_lineage_recovery".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Next,
        MessageBody::Text {
            text: "recover the failed provider lineage".into(),
        },
    );
    let operator = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "operator input".into(),
        },
    );
    assert!(runtime_generated_recovery_input(&recovery));
    assert!(!runtime_generated_recovery_input(&operator));
    assert_eq!(
        runtime_error_queue_settlement(
            &recovery.kind,
            runtime_generated_recovery_input(&recovery),
            &lane_conflict(),
        ),
        (
            QueueEntryStatus::Interrupted,
            "runtime_generated_lane_conflict_requeued"
        )
    );
    // Operator input keeps its terminal settlement.
    assert_eq!(
        runtime_error_queue_settlement(
            &operator.kind,
            runtime_generated_recovery_input(&operator),
            &lane_conflict(),
        ),
        (QueueEntryStatus::Aborted, "runtime_error")
    );
}

#[tokio::test]
async fn completion_retry_rejects_replaced_execution_binding() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("unused")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let target = runtime
        .create_work_item("completion retry target".into(), None, None, Vec::new())
        .await
        .unwrap();
    let execution_binding = WorkItemExecutionBinding {
        activation_id: Some("activation-original".into()),
        admission_provenance: None,
        source_message_id: "message-original".into(),
        turn_id: "turn-original".into(),
        owner: None,
        work_item_id: Some(target.id.clone()),
        claimed_work_revision: Some(target.revision),
    };
    {
        let mut guard = runtime.begin_mutation().await.unwrap();
        guard.state.current_execution_binding = Some(execution_binding.clone());
        guard.persist_state(&runtime.inner.storage).await.unwrap();
    }
    runtime.inject_completion_binding_replacement_before_commit(WorkItemExecutionBinding {
        activation_id: Some("activation-replacement".into()),
        admission_provenance: None,
        source_message_id: "message-replacement".into(),
        turn_id: "turn-replacement".into(),
        owner: None,
        work_item_id: Some(target.id.clone()),
        claimed_work_revision: Some(target.revision),
    });

    let error = runtime
        .complete_work_item_with_report(
            target.id.clone(),
            WorkItemCompletionAuthority::AgentExecution {
                binding: execution_binding,
                effective_work_item_id: Some(target.id.clone()),
            },
            "Must not commit after authority changes.".into(),
            Vec::new(),
            Some(1),
            Some(1),
            Some("turn-original".into()),
            Some("message-original".into()),
            Some("assistant-round-original".into()),
            Some("tool-call-original".into()),
            Vec::new(),
        )
        .await
        .expect_err("retry must revalidate the execution binding");
    assert_eq!(
        error
            .downcast_ref::<crate::runtime_error::RuntimeError>()
            .map(|error| error.descriptor().code.as_str()),
        Some("work_item_execution_binding_stale")
    );
    let unchanged = runtime.latest_work_item(&target.id).await.unwrap().unwrap();
    assert_eq!(unchanged.state, WorkItemState::Open);
    assert!(unchanged.completion_intent.is_none());
    assert!(unchanged.result_brief_id.is_none());
    assert!(runtime
        .recent_briefs(10)
        .await
        .unwrap()
        .iter()
        .all(|brief| {
            brief.kind != BriefKind::Result
                || brief.work_item_id.as_deref() != Some(target.id.as_str())
        }));
}

#[tokio::test]
async fn followup_final_report_completes_child_and_resumes_caller() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let seed_runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("done")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let caller = seed_runtime
        .create_work_item(
            "resume caller after child completion".into(),
            None,
            None,
            Vec::new(),
        )
        .await
        .unwrap();
    seed_runtime
        .pick_work_item(caller.id.clone())
        .await
        .unwrap();
    let completed_work = seed_runtime
        .create_work_item(
            "complete child without preceding report".into(),
            None,
            None,
            Vec::new(),
        )
        .await
        .unwrap();
    seed_runtime
        .pick_work_item(completed_work.id.clone())
        .await
        .unwrap();

    let provider = Arc::new(CompleteWorkItemReportProvider {
        work_item_id: completed_work.id.clone(),
        report_text: None,
        validate_detached_sequence: false,
        calls: Mutex::new(0),
    });
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        provider.clone(),
        "default".into(),
        continuation_context_config(),
    )
    .unwrap();
    let mut message = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: Some("control".into()),
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "complete the child and return to the caller".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::HttpControlPrompt,
        AdmissionContext::ControlAuthenticated,
    );
    message.work_item_id = Some(completed_work.id.clone());

    let mut runtime_task = tokio::spawn(runtime.clone().run());
    runtime.enqueue(message).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            let completed = runtime
                .latest_work_item(&completed_work.id)
                .await
                .unwrap()
                .is_some_and(|record| record.state == WorkItemState::Completed);
            let caller_resumed = runtime
                .agent_state()
                .await
                .unwrap()
                .current_work_item_id
                .as_deref()
                == Some(caller.id.as_str());
            if completed && caller_resumed {
                break;
            }
            if runtime_task.is_finished() {
                panic!(
                    "runtime exited before follow-up completion resumed the caller: {:#}",
                    (&mut runtime_task)
                        .await
                        .expect("runtime task join")
                        .expect_err("runtime unexpectedly completed")
                );
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("timed out waiting for follow-up completion and continuation resume");
    runtime_task.abort();

    assert!(
        *provider.calls.lock().await >= 2,
        "completion report handshake requires a follow-up provider round"
    );
    let completed = runtime
        .latest_work_item(&completed_work.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(completed.state, WorkItemState::Completed);
    assert!(completed.result_brief_id.is_some());
    assert!(completed.completion_intent.is_some());
    let state = runtime.agent_state().await.unwrap();
    assert_eq!(
        state.current_work_item_id.as_deref(),
        Some(caller.id.as_str())
    );
    assert!(state.current_turn_work_item_id.is_none());
    assert!(state.current_execution_binding.is_none());
    let continuations = runtime.storage().latest_work_item_continuations().unwrap();
    assert!(
        continuations.iter().any(|frame| {
            frame.suspended_work_item_id == caller.id
                && frame.active_work_item_id == completed_work.id
                && frame.state == WorkItemContinuationState::Resumed
        }),
        "follow-up completion must resume the active continuation"
    );

    let restarted = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("unused")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let restarted_completed = restarted
        .latest_work_item(&completed_work.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(restarted_completed.state, WorkItemState::Completed);
    assert!(restarted_completed.result_brief_id.is_some());
    assert_eq!(
        restarted
            .agent_state()
            .await
            .unwrap()
            .current_work_item_id
            .as_deref(),
        Some(caller.id.as_str())
    );
}

// These completion cases require an actual dispatch for automatic Memory.
// Keep its original physical completion guard until the original settlement.
fn start_completion_test_source(
    runtime: &RuntimeHandle,
    message: MessageEnvelope,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = scheduler_executor::ScheduledMessage> + Send + '_>,
> {
    Box::pin(async move {
        let source = runtime.enqueue(message).await.unwrap();
        let scheduler_executor::RunLoopPoll::Message(scheduled) =
            scheduler_executor::SchedulerDecisionExecutor::new(runtime)
                .poll()
                .await
                .unwrap()
        else {
            panic!("completion fixture source must be claimed");
        };
        assert_eq!(scheduled.message.id, source.id);
        runtime
            .begin_dispatch_turn(
                &scheduled.message,
                None,
                None,
                scheduled
                    .dispatch_plan
                    .execution_admission_provenance
                    .clone(),
                &scheduled.dispatch_plan.prior_closure,
            )
            .await
            .unwrap();
        scheduled
    })
}

#[tokio::test]
async fn completion_intent_does_not_borrow_mismatched_execution_identity() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("unused")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let active = runtime
        .create_work_item("active execution".into(), None, None, Vec::new())
        .await
        .unwrap();
    let unrelated = runtime
        .create_work_item(
            "completed outside active execution".into(),
            None,
            None,
            Vec::new(),
        )
        .await
        .unwrap();
    runtime.pick_work_item(active.id.clone()).await.unwrap();
    let mut message = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "continue active execution".into(),
        },
    );
    message.turn_id = Some("turn-active-execution".into());
    let _scheduled = start_completion_test_source(&runtime, message).await;

    let completed = runtime
        .complete_work_item(unrelated.id.clone(), Vec::new())
        .await
        .unwrap();
    let intent = completed
        .completion_intent
        .as_ref()
        .expect("completion intent");
    assert_eq!(intent.source_activation_id, None);
    assert_eq!(intent.source_message_id, None);
    assert_eq!(intent.source_turn_id, None);
    assert_eq!(intent.expected_work_revision, unrelated.revision);
}

#[tokio::test]
async fn turn_end_marks_unbound_completion_report_missing_and_persists_restart() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("unused")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let work_item = runtime
        .create_work_item(
            "complete without a final report".into(),
            None,
            None,
            Vec::new(),
        )
        .await
        .unwrap();
    runtime.pick_work_item(work_item.id.clone()).await.unwrap();
    let mut message = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "complete without reporting".into(),
        },
    );
    message.work_item_id = Some(work_item.id.clone());
    message.turn_id = Some("turn-missing-completion-report".into());
    let scheduled = start_completion_test_source(&runtime, message).await;
    let message = scheduled.message.clone();

    let completed = runtime
        .complete_work_item(work_item.id.clone(), Vec::new())
        .await
        .unwrap();
    assert_eq!(
        completed
            .completion_intent
            .as_ref()
            .expect("completion intent")
            .report_state,
        CompletionReportState::Pending
    );
    let execution_before_missing = runtime
        .inner
        .runtime_db
        .transitions()
        .load_execution_protocol_state_if_initialized("default")
        .unwrap()
        .unwrap()
        .work_items[&work_item.id]
        .clone();
    {
        let mut guard = runtime.begin_mutation().await.unwrap();
        guard.state.last_turn_terminal = Some(TurnTerminalRecord {
            turn_id: message.turn_id.clone().unwrap(),
            turn_index: guard.state.turn_index,
            kind: TurnTerminalKind::Completed,
            reason: None,
            last_assistant_message: None,
            no_brief_reason: None,
            checkpoint: None,
            completed_at: Utc::now(),
            duration_ms: 10,
        });
        guard.persist_state(&runtime.inner.storage).await.unwrap();
    }

    assert!(
        runtime
            .maybe_commit_turn_end_work_item_transition()
            .await
            .unwrap()
            .is_none(),
        "completion should already have released the turn work item focus"
    );
    let missing = runtime
        .latest_work_item(&work_item.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(missing.result_brief_id, None);
    let execution_after_missing = runtime
        .inner
        .runtime_db
        .transitions()
        .load_execution_protocol_state_if_initialized("default")
        .unwrap()
        .unwrap();
    assert_eq!(missing.state, WorkItemState::Completing);
    assert_eq!(
        execution_after_missing.work_items[&work_item.id], execution_before_missing,
        "report metadata on Completing Work must preserve the execution record"
    );
    assert_eq!(
        missing
            .completion_intent
            .as_ref()
            .expect("completion intent")
            .report_state,
        CompletionReportState::Missing
    );

    // All Missing/Completing assertions above retain the original purpose.
    // Close the actual dispatch before testing durable metadata on restart.
    finish_claimed_test_run(&runtime).await;
    let mut terminal = terminal_transition_from_started_turn(&runtime, &message);
    terminal.terminal.kind = TurnTerminalKind::Aborted;
    terminal.terminal.reason = Some("completion report missing".into());
    terminal.terminal.no_brief_reason = Some(crate::types::TurnNoBriefReason::Aborted);
    terminal.turn_record.terminal = Some(crate::types::TurnTerminalSummary::from_terminal(
        &terminal.terminal,
    ));
    runtime
        .commit_queue_terminal_settlement(
            QueueEntryRecord {
                message_id: message.id.clone(),
                agent_id: message.agent_id.clone(),
                priority: message.priority.clone(),
                status: QueueEntryStatus::Aborted,
                created_at: message.created_at,
                updated_at: Utc::now(),
            },
            Vec::new(),
            true,
            Some(&terminal),
        )
        .await
        .unwrap();
    drop(scheduled);
    drop(runtime);

    let restarted = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("unused")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    assert_eq!(
        restarted
            .latest_work_item(&work_item.id)
            .await
            .unwrap()
            .unwrap()
            .completion_intent,
        missing.completion_intent
    );
}

#[tokio::test]
async fn complete_work_item_followed_by_same_round_tool_keeps_terminal_brief() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let seed_runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("done")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let work_item = seed_runtime
        .create_work_item("complete then verify".into(), None, None, Vec::new())
        .await
        .unwrap();
    seed_runtime
        .pick_work_item(work_item.id.clone())
        .await
        .unwrap();

    let provider = Arc::new(CompleteThenExecProvider {
        work_item_id: work_item.id.clone(),
        calls: Mutex::new(0),
    });
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        provider.clone(),
        "default".into(),
        continuation_context_config(),
    )
    .unwrap();
    let mut message = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: Some("control".into()),
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "complete and verify".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::HttpControlPrompt,
        AdmissionContext::ControlAuthenticated,
    );
    message.work_item_id = Some(work_item.id.clone());

    let mut runtime_task = tokio::spawn(runtime.clone().run());
    runtime.enqueue(message).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            if runtime
                .storage()
                .read_recent_events(200)
                .unwrap()
                .iter()
                .any(|event| {
                    event.kind == "work_item_written"
                        && event.data["action"].as_str() == Some("completed")
                        && event.data["work_item_id"].as_str() == Some(work_item.id.as_str())
                })
            {
                break;
            }
            if runtime_task.is_finished() {
                panic!(
                    "runtime exited before completion commit: {:#}",
                    (&mut runtime_task)
                        .await
                        .expect("runtime task join")
                        .expect_err("runtime unexpectedly completed")
                );
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("timed out waiting for canonical completion commit");

    assert_eq!(
        *provider.calls.lock().await,
        1,
        "CompleteWorkItem must terminate the provider loop"
    );
    assert_eq!(
        runtime
            .latest_work_item(&work_item.id)
            .await
            .unwrap()
            .unwrap()
            .state,
        WorkItemState::Completed
    );
    let briefs = runtime.recent_briefs(10).await.unwrap();
    assert!(briefs.iter().any(|brief| {
        brief.kind == BriefKind::Result && brief.text == "Finished the tracked work."
    }));
    assert!(briefs
        .iter()
        .all(|brief| brief.text != "Verified after completion."));
    assert!(runtime
        .storage()
        .read_recent_tool_executions(10)
        .unwrap()
        .iter()
        .all(|tool| tool.tool_name != "ExecCommand"));
    runtime_task.abort();
}

#[tokio::test]
async fn complete_work_item_uses_followup_report_after_text_before_other_tool() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let seed_runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("done")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let work_item = seed_runtime
        .create_work_item("complete after another tool".into(), None, None, Vec::new())
        .await
        .unwrap();
    seed_runtime
        .pick_work_item(work_item.id.clone())
        .await
        .unwrap();

    let provider = Arc::new(StaleTextThenCompleteProvider {
        work_item_id: work_item.id.clone(),
        calls: Mutex::new(0),
    });
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        provider.clone(),
        "default".into(),
        continuation_context_config(),
    )
    .unwrap();
    let mut message = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: Some("control".into()),
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "inspect then complete".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::HttpControlPrompt,
        AdmissionContext::ControlAuthenticated,
    );
    message.work_item_id = Some(work_item.id.clone());

    let mut runtime_task = tokio::spawn(runtime.clone().run());
    runtime.enqueue(message).await.unwrap();
    let completion_timeout = if std::env::var_os("CARGO_LLVM_COV").is_some() {
        std::time::Duration::from_secs(180)
    } else {
        std::time::Duration::from_secs(30)
    };
    let completion = tokio::time::timeout(completion_timeout, async {
        loop {
            if runtime
                .latest_work_item(&work_item.id)
                .await
                .unwrap()
                .is_some_and(|record| record.state == WorkItemState::Completed)
            {
                break;
            }
            if runtime_task.is_finished() {
                panic!(
                    "runtime exited before follow-up completion commit: {:#}",
                    (&mut runtime_task)
                        .await
                        .expect("runtime task join")
                        .expect_err("runtime unexpectedly completed")
                );
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await;
    if completion.is_err() {
        let calls = *provider.calls.lock().await;
        let latest = runtime.latest_work_item(&work_item.id).await.unwrap();
        let event_kinds = runtime
            .storage()
            .read_recent_events(50)
            .unwrap()
            .into_iter()
            .map(|event| event.kind)
            .collect::<Vec<_>>();
        panic!(
            "timed out waiting for follow-up completion commit: calls={calls}, latest={latest:?}, events={event_kinds:?}"
        );
    }
    runtime_task.abort();

    let completed = runtime
        .latest_work_item(&work_item.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(completed.state, WorkItemState::Completed);
    let result_brief_id = completed
        .result_brief_id
        .as_deref()
        .expect("follow-up report should create a result brief");
    let briefs = runtime.recent_briefs(10).await.unwrap();
    assert!(briefs.iter().any(|brief| {
        brief.id == result_brief_id && brief.text == "Completed after inspection."
    }));
    assert!(briefs
        .iter()
        .all(|brief| brief.text != "This text belongs to the GetAgent tool call."));
    let transcript = runtime.storage().read_recent_transcript(10).unwrap();
    let tool_results = transcript
        .iter()
        .find(|entry| entry.kind == crate::types::TranscriptEntryKind::ToolResults)
        .expect("tool results should be recorded");
    // New format uses refs
    let refs = tool_results
        .data
        .get("refs")
        .and_then(|v| v.as_array())
        .expect("missing refs array in new format");
    let completion_ref = refs
        .iter()
        .find(|ref_entry| {
            ref_entry.get("tool_call_id").and_then(|v| v.as_str()) == Some("complete-work")
        })
        .expect("completion result should be recorded");
    let content = completion_ref
        .get("provider_visible_text")
        .and_then(|v| v.as_str())
        .expect("provider_visible_text");
    let content_json: serde_json::Value = serde_json::from_str(content).unwrap();
    assert_eq!(
        content_json["result"]["disposition"].as_str(),
        Some("awaiting_completion_report")
    );
}

#[tokio::test]
async fn promoted_completion_report_resumes_next_queued_work_item_via_system_tick() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let seed_runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("done")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let active = seed_runtime
        .create_work_item("finish active work".into(), None, None, Vec::new())
        .await
        .unwrap();
    seed_runtime
        .pick_work_item(active.id.clone())
        .await
        .unwrap();
    let queued = seed_runtime
        .create_work_item("resume queued work".into(), None, None, Vec::new())
        .await
        .unwrap();

    let provider = Arc::new(CompleteWorkItemReportProvider {
        work_item_id: active.id.clone(),
        report_text: Some("Active work is complete.".into()),
        validate_detached_sequence: false,
        calls: Mutex::new(0),
    });
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        provider,
        "default".into(),
        continuation_ready_context_config(&workspace, 16_000),
    )
    .unwrap();
    let mut message = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: Some("control".into()),
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "finish active work".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::HttpControlPrompt,
        AdmissionContext::ControlAuthenticated,
    );
    message.work_item_id = Some(active.id.clone());

    let mut runtime_task = tokio::spawn(runtime.clone().run());
    runtime.enqueue(message).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            let active_completed = runtime
                .latest_work_item(&active.id)
                .await
                .unwrap()
                .is_some_and(|record| record.state == WorkItemState::Completed);
            let tick_emitted = runtime
                .storage()
                .read_recent_messages(10)
                .unwrap()
                .iter()
                .any(|message| {
                    matches!(
                        (&message.kind, &message.origin),
                        (MessageKind::SystemTick, MessageOrigin::System { subsystem })
                            if subsystem == "work_queue"
                    )
                });
            if active_completed && tick_emitted {
                break;
            }
            if runtime_task.is_finished() {
                panic!(
                    "runtime exited before completion and queued-work tick: {:#}",
                    (&mut runtime_task)
                        .await
                        .expect("runtime task join")
                        .expect_err("runtime unexpectedly completed")
                );
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("completion should emit the next queued WorkItem tick");
    runtime_task.abort();

    let messages = runtime.storage().read_recent_messages(10).unwrap();
    let tick = messages
        .iter()
        .find(|message| {
            matches!(
                (&message.kind, &message.origin),
                (MessageKind::SystemTick, MessageOrigin::System { subsystem }) if subsystem == "work_queue"
            )
        })
        .expect("queued runnable work item should be resumed by work queue tick");
    assert_eq!(tick.work_item_id.as_deref(), Some(queued.id.as_str()));
    assert_eq!(
        tick.metadata
            .as_ref()
            .and_then(|metadata| metadata.get("work_queue"))
            .and_then(|metadata| metadata.get("reason"))
            .and_then(|value| value.as_str()),
        Some("queued_available")
    );
}

#[tokio::test]
async fn complete_work_item_without_same_round_report_uses_followup_final_text() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let seed_runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("done")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let work_item = seed_runtime
        .create_work_item("complete without report".into(), None, None, Vec::new())
        .await
        .unwrap();
    seed_runtime
        .pick_work_item(work_item.id.clone())
        .await
        .unwrap();

    let provider = Arc::new(CompleteWorkItemReportProvider {
        work_item_id: work_item.id.clone(),
        report_text: None,
        validate_detached_sequence: false,
        calls: Mutex::new(0),
    });
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        provider.clone(),
        "default".into(),
        continuation_context_config(),
    )
    .unwrap();
    let mut message = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: Some("control".into()),
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "finish the tracked work".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::HttpControlPrompt,
        AdmissionContext::ControlAuthenticated,
    );
    message.work_item_id = Some(work_item.id.clone());

    let mut runtime_task = tokio::spawn(runtime.clone().run());
    runtime.enqueue(message).await.unwrap();
    let completion = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            if runtime
                .latest_work_item(&work_item.id)
                .await
                .unwrap()
                .is_some_and(|record| record.state == WorkItemState::Completed)
            {
                break;
            }
            if runtime_task.is_finished() {
                panic!(
                    "runtime exited before follow-up completion commit: {:#}",
                    (&mut runtime_task)
                        .await
                        .expect("runtime task join")
                        .expect_err("runtime unexpectedly completed")
                );
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await;
    if completion.is_err() {
        let calls = *provider.calls.lock().await;
        let latest = runtime.latest_work_item(&work_item.id).await.unwrap();
        let event_kinds = runtime
            .storage()
            .read_recent_events(50)
            .unwrap()
            .into_iter()
            .map(|event| event.kind)
            .collect::<Vec<_>>();
        panic!(
            "timed out waiting for follow-up completion commit: calls={calls}, latest={latest:?}, events={event_kinds:?}"
        );
    }

    assert_eq!(
        *provider.calls.lock().await,
        2,
        "tool-only completion should request one follow-up text round"
    );
    let completed = runtime
        .latest_work_item(&work_item.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(completed.state, WorkItemState::Completed);
    let result_brief_id = completed
        .result_brief_id
        .as_deref()
        .expect("follow-up report should create a result brief");
    let briefs = runtime.recent_briefs(10).await.unwrap();
    let result_briefs = briefs
        .iter()
        .filter(|brief| brief.kind == BriefKind::Result && brief.text == "done")
        .collect::<Vec<_>>();
    assert_eq!(result_briefs.len(), 1);
    assert_eq!(result_briefs[0].id, result_brief_id);

    let tools = runtime.storage().read_recent_tool_executions(10).unwrap();
    let completion_tools = tools
        .iter()
        .filter(|tool| tool.tool_name == "CompleteWorkItem")
        .collect::<Vec<_>>();
    assert_eq!(completion_tools.len(), 1);
    assert_eq!(
        completion_tools[0].status,
        crate::types::ToolExecutionStatus::Success
    );

    let transcript = runtime.storage().read_recent_transcript(10).unwrap();
    let tool_results = transcript
        .iter()
        .find(|entry| entry.kind == crate::types::TranscriptEntryKind::ToolResults)
        .expect("tool results should be recorded");
    // New format uses refs
    let refs = tool_results
        .data
        .get("refs")
        .and_then(|v| v.as_array())
        .expect("missing refs array in new format");
    let content = refs[0]
        .get("provider_visible_text")
        .and_then(|v| v.as_str())
        .expect("provider_visible_text");
    let tool_result: serde_json::Value = serde_json::from_str(content).unwrap();
    assert_eq!(
        tool_result["result"]["disposition"].as_str(),
        Some("awaiting_completion_report")
    );
    let events = runtime.storage().read_recent_events(200).unwrap();
    assert!(events
        .iter()
        .any(|event| event.kind == "completion_report_request_created"));
    assert!(events
        .iter()
        .any(|event| event.kind == "completion_report_request_completed"));
    assert!(events
        .iter()
        .all(|event| event.kind != "tool_execution_failed"));
    runtime_task.abort();
}

#[tokio::test]
async fn abandoned_completion_report_protocol_interrupts_deferred_tool_atomically() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let seed_runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("done")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let work_item = seed_runtime
        .create_work_item(
            "abandon completion report protocol".into(),
            None,
            None,
            Vec::new(),
        )
        .await
        .unwrap();
    seed_runtime
        .pick_work_item(work_item.id.clone())
        .await
        .unwrap();

    let provider = Arc::new(AbandonCompletionReportProvider {
        work_item_id: work_item.id.clone(),
        calls: Mutex::new(0),
    });
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        provider.clone(),
        "default".into(),
        continuation_context_config(),
    )
    .unwrap();
    let mut message = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: Some("control".into()),
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "finish the tracked work".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::HttpControlPrompt,
        AdmissionContext::ControlAuthenticated,
    );
    message.work_item_id = Some(work_item.id.clone());

    let mut runtime_task = tokio::spawn(runtime.clone().run());
    runtime.enqueue(message).await.unwrap();
    let abandonment = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            let interrupted_tool_id = runtime
                .storage()
                .read_recent_tool_executions(10)
                .unwrap()
                .into_iter()
                .find(|tool| {
                    tool.tool_name == "CompleteWorkItem"
                        && tool.status == crate::types::ToolExecutionStatus::Interrupted
                })
                .map(|tool| tool.id);
            let terminal_projected = interrupted_tool_id.is_some_and(|tool_id| {
                runtime
                    .storage()
                    .read_recent_turns(10)
                    .unwrap()
                    .iter()
                    .any(|turn| {
                        turn.tool_execution_ids.contains(&tool_id)
                            && turn
                                .terminal
                                .as_ref()
                                .is_some_and(|terminal| terminal.kind == TurnTerminalKind::Aborted)
                    })
            });
            if terminal_projected {
                break;
            }
            if runtime_task.is_finished() {
                panic!(
                    "runtime exited before the deferred completion tool and terminal were projected: {:#}",
                    (&mut runtime_task)
                        .await
                        .expect("runtime task join")
                        .expect_err("runtime unexpectedly completed")
                );
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await;
    if abandonment.is_err() {
        let calls = *provider.calls.lock().await;
        let tools = runtime.storage().read_recent_tool_executions(10).unwrap();
        let turns = runtime.storage().read_recent_turns(10).unwrap();
        let state = runtime.agent_state().await.unwrap();
        let events = runtime
            .storage()
            .read_recent_events(200)
            .unwrap()
            .into_iter()
            .map(|event| event.kind)
            .collect::<Vec<_>>();
        panic!(
            "timed out waiting for completion report protocol abandonment: calls={calls}, tools={tools:?}, turns={turns:?}, terminal={:?}, events={events:?}, runtime_finished={}",
            state.last_turn_terminal,
            runtime_task.is_finished()
        );
    }

    assert_eq!(*provider.calls.lock().await, 3);
    let current = runtime
        .latest_work_item(&work_item.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(current.state, WorkItemState::Open);
    assert!(current.result_brief_id.is_none());
    assert!(current.completion_intent.is_none());
    assert!(
        runtime
            .recent_briefs(10)
            .await
            .unwrap()
            .iter()
            .all(|brief| brief.kind != BriefKind::Result),
        "abandoned completion report protocol must not create a result brief"
    );
    assert!(
        runtime
            .recent_briefs(10)
            .await
            .unwrap()
            .iter()
            .any(|brief| brief.kind == BriefKind::Failure),
        "operator-visible protocol abandonment must promote a failure brief"
    );

    let tools = runtime.storage().read_recent_tool_executions(10).unwrap();
    let completion_tools = tools
        .iter()
        .filter(|tool| tool.tool_name == "CompleteWorkItem")
        .collect::<Vec<_>>();
    assert_eq!(completion_tools.len(), 1);
    assert_eq!(
        completion_tools[0].status,
        crate::types::ToolExecutionStatus::Interrupted
    );
    assert_eq!(
        completion_tools[0].output["reason"],
        "report_protocol_abandoned"
    );
    let completed_at = completion_tools[0]
        .completed_at
        .expect("interrupted execution must record completion time");
    assert_eq!(
        completion_tools[0].duration_ms,
        completed_at
            .signed_duration_since(completion_tools[0].created_at)
            .num_milliseconds()
            .max(0) as u64
    );

    let terminal = runtime
        .storage()
        .read_recent_turns(10)
        .unwrap()
        .into_iter()
        .find(|turn| {
            turn.tool_execution_ids.contains(&completion_tools[0].id) && turn.terminal.is_some()
        })
        .and_then(|turn| turn.terminal)
        .expect("protocol abandonment must write a terminal Turn");
    assert_eq!(terminal.kind, TurnTerminalKind::Aborted);
    assert_eq!(terminal.no_brief_reason, None);
    let events = runtime.storage().read_recent_events(200).unwrap();
    assert!(events
        .iter()
        .any(|event| event.kind == "completion_report_request_abandoned"));
    assert!(events
        .iter()
        .all(|event| event.kind != "tool_execution_failed"));
    runtime_task.abort();
}

#[tokio::test]
async fn completion_report_allows_five_cleanup_tool_rounds_before_final_text() {
    assert_completion_report_cleanup(None, false).await;
}

#[tokio::test]
async fn completion_report_survives_private_compaction_before_final_text() {
    assert_completion_report_cleanup_with_compaction(
        None,
        false,
        Some(ReportCheckpointOutput::Text),
    )
    .await;
}

#[tokio::test]
async fn completion_report_survives_empty_private_compaction() {
    assert_completion_report_cleanup_with_compaction(
        None,
        false,
        Some(ReportCheckpointOutput::Empty),
    )
    .await;
}

#[tokio::test]
async fn completion_report_survives_reasoning_only_private_compaction() {
    assert_completion_report_cleanup_with_compaction(
        None,
        false,
        Some(ReportCheckpointOutput::ReasoningOnly),
    )
    .await;
}

#[tokio::test]
async fn completion_report_cleanup_obeys_generic_tool_round_limit() {
    assert_completion_report_cleanup(Some(2), false).await;
}

#[tokio::test]
async fn completion_report_rejects_nested_lifecycle_tools_before_cleanup() {
    assert_completion_report_cleanup(None, true).await;
}

async fn assert_completion_report_cleanup(
    max_tool_rounds: Option<usize>,
    attempt_nested_lifecycle: bool,
) {
    assert_completion_report_cleanup_with_compaction(
        max_tool_rounds,
        attempt_nested_lifecycle,
        None,
    )
    .await;
}

async fn assert_completion_report_cleanup_with_compaction(
    max_tool_rounds: Option<usize>,
    attempt_nested_lifecycle: bool,
    checkpoint_output: Option<ReportCheckpointOutput>,
) {
    let force_compaction = checkpoint_output.is_some();
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let seed_runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("done")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let work_item = seed_runtime
        .create_work_item("completion report cleanup".into(), None, None, Vec::new())
        .await
        .unwrap();
    seed_runtime
        .pick_work_item(work_item.id.clone())
        .await
        .unwrap();

    let report_path = workspace.path().join("completion-report-cleanup.txt");
    let provider = Arc::new(CompletionReportCleanupProvider {
        work_item_id: work_item.id.clone(),
        report_path: report_path.clone(),
        runtime: Mutex::new(None),
        attempt_nested_lifecycle,
        calls: Mutex::new(0),
        round1_tools: Mutex::new(None),
    });
    let compaction_provider = Arc::new(ReportCompactionProvider {
        inner: provider.clone(),
        checkpoint_output: checkpoint_output.unwrap_or(ReportCheckpointOutput::Text),
        checkpoint_calls: Mutex::new(0),
        response_calls: Mutex::new(0),
    });
    let runtime_provider: Arc<dyn AgentProvider> = if force_compaction {
        compaction_provider.clone()
    } else {
        provider.clone()
    };
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        runtime_provider,
        "default".into(),
        if force_compaction {
            report_compaction_context_config(&workspace)
        } else {
            continuation_context_config()
        },
    )
    .unwrap();
    *provider.runtime.lock().await = Some(runtime.clone());
    let mut message = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: Some("control".into()),
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "finish the tracked work".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::HttpControlPrompt,
        AdmissionContext::ControlAuthenticated,
    );
    message.work_item_id = Some(work_item.id.clone());

    if max_tool_rounds.is_none() {
        let runtime_task = tokio::spawn(runtime.clone().run());
        runtime.enqueue(message.clone()).await.unwrap();
        let settled = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                let entry = runtime
                    .inner
                    .runtime_db
                    .queue_entries()
                    .latest(&message.id)
                    .unwrap()
                    .unwrap();
                if entry.status == QueueEntryStatus::Processed {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await;
        runtime_task.abort();
        settled.expect("completion report queue did not settle after checkpoint");
        if force_compaction {
            let _ = checkpoint_output;
            assert_eq!(
                *compaction_provider.checkpoint_calls.lock().await,
                0,
                "synchronous private checkpoint round is retired and must not be requested"
            );
        }
    } else {
        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            runtime.process_interactive_message(&message, LoopControlOptions { max_tool_rounds }),
        )
        .await
        .expect("timed out waiting for the cleanup completion report")
        .unwrap();
    }
    *provider.runtime.lock().await = None;

    if let Some(limit) = max_tool_rounds {
        assert_eq!(*provider.calls.lock().await, limit);
        let work_item = runtime
            .latest_work_item(&work_item.id)
            .await
            .unwrap()
            .unwrap();
        assert_ne!(work_item.state, WorkItemState::Completed);
        assert!(work_item.result_brief_id.is_none());
        let turns = runtime.storage().read_recent_turns(10).unwrap();
        assert_eq!(turns.len(), 1);
        let terminal = turns[0].terminal.as_ref().unwrap();
        assert_eq!(terminal.kind, TurnTerminalKind::Aborted);
        assert_eq!(std::fs::read_to_string(&report_path).unwrap(), "written\n");
        std::fs::remove_file(&report_path).unwrap();
        return;
    }

    assert_eq!(
        *provider.calls.lock().await,
        7 + usize::from(attempt_nested_lifecycle)
    );
    assert!(!report_path.exists());
    let completed = runtime
        .latest_work_item(&work_item.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(completed.state, WorkItemState::Completed);
    assert!(completed.result_brief_id.is_some());
    assert!(runtime
        .recent_briefs(10)
        .await
        .unwrap()
        .iter()
        .any(|brief| brief.kind == BriefKind::Result
            && brief.text == "All work is complete; final report delivered."));

    let tools = runtime.storage().read_recent_tool_executions(10).unwrap();
    let completion_tools = tools
        .iter()
        .filter(|tool| tool.tool_name == "CompleteWorkItem")
        .collect::<Vec<_>>();
    assert_eq!(completion_tools.len(), 1);
    assert_eq!(completion_tools[0].status, ToolExecutionStatus::Success);
    assert_eq!(
        tools
            .iter()
            .filter(|tool| tool.tool_name == "ExecCommand")
            .count(),
        6,
        "all six cleanup tools across five ordinary tool rounds should execute"
    );

    assert!(tools
        .iter()
        .all(|tool| tool.status == ToolExecutionStatus::Success));

    let transcript = runtime.storage().read_recent_transcript(20).unwrap();
    assert!(!transcript.iter().any(|entry| {
        entry.kind == crate::types::TranscriptEntryKind::ContinuationPrompt
            && entry.data.get("reason").and_then(|value| value.as_str())
                == Some("completion_report_fallback_notice")
    }));

    let events = runtime.storage().read_recent_events(200).unwrap();
    if force_compaction {
        assert!(
            events.iter().any(|event| {
                event.kind == "turn_local_compaction_applied" && event.data["cut_advanced"] == true
            }),
            "forced compaction must advance ActiveCompactionCut"
        );
        assert!(!events.iter().any(|event| {
            event.kind == "assistant_round_recorded"
                && event.data["round_purpose"] == "runtime_checkpoint"
        }));
        assert!(!events
            .iter()
            .any(|event| event.kind == "turn_local_checkpoint_resume_requested"));
        assert_eq!(
            runtime
                .recent_briefs(10)
                .await
                .unwrap()
                .iter()
                .filter(|brief| brief.kind == BriefKind::Result)
                .count(),
            1
        );
    }
    assert!(events
        .iter()
        .all(|event| event.kind != "report_fallback_notice_injected"));
    assert_eq!(
        events
            .iter()
            .filter(|event| event.kind == "completion_report_request_completed")
            .count(),
        1
    );
    let turns = runtime.storage().read_recent_turns(10).unwrap();
    assert_eq!(turns.len(), 1);
    assert_eq!(
        turns[0].terminal.as_ref().unwrap().kind,
        TurnTerminalKind::Completed
    );
}

async fn assert_invalidated_completion_report_binding_interrupts_deferred_tool(
    work_item_bound: bool,
) {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let seed_runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("done")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let work_item = seed_runtime
        .create_work_item(
            "invalidate completion report binding".into(),
            None,
            None,
            Vec::new(),
        )
        .await
        .unwrap();
    seed_runtime
        .pick_work_item(work_item.id.clone())
        .await
        .unwrap();

    let followup_started = Arc::new(tokio::sync::Notify::new());
    let release_followup = Arc::new(tokio::sync::Notify::new());
    let provider = Arc::new(RevisionChangeCompletionReportProvider {
        work_item_id: work_item.id.clone(),
        calls: Mutex::new(0),
        followup_started: followup_started.clone(),
        release_followup: release_followup.clone(),
    });
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        provider,
        "default".into(),
        continuation_context_config(),
    )
    .unwrap();
    let mut message = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: Some("control".into()),
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "finish the tracked work".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::HttpControlPrompt,
        AdmissionContext::ControlAuthenticated,
    );
    if work_item_bound {
        message.work_item_id = Some(work_item.id.clone());
    }

    let runtime_task = tokio::spawn(runtime.clone().run());
    runtime.enqueue(message.clone()).await.unwrap();
    tokio::time::timeout(
        std::time::Duration::from_secs(3),
        followup_started.notified(),
    )
    .await
    .expect("follow-up completion report round should start");
    let protocol = runtime
        .inner
        .runtime_db
        .transitions()
        .load_execution_protocol_state_if_initialized("default")
        .unwrap()
        .unwrap();
    let attempt = protocol
        .attempts
        .values()
        .find(|attempt| attempt.source_message_id.as_deref() == Some(message.id.as_str()))
        .unwrap();
    assert!(if work_item_bound {
        attempt.binding
            == crate::domain::execution_protocol::ExecutionBinding::for_work_item(
                "default",
                work_item.id.as_str(),
            )
    } else {
        matches!(
            &attempt.binding,
            crate::domain::execution_protocol::ExecutionBinding::Agent {
                agent_id,
                attribution: crate::domain::execution_protocol::TurnAttribution {
                    work_item_id: None,
                    interaction_id: Some(_),
                },
            } if agent_id == "default"
        )
    });
    runtime
        .update_work_item_fields(
            work_item.id.clone(),
            Some("changed while awaiting completion report".into()),
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();
    release_followup.notify_one();

    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            let interrupted_tool_id = runtime
                .storage()
                .read_recent_tool_executions(10)
                .unwrap()
                .into_iter()
                .find(|tool| {
                    tool.tool_name == "CompleteWorkItem"
                        && tool.status == crate::types::ToolExecutionStatus::Interrupted
                })
                .map(|tool| tool.id);
            if interrupted_tool_id.is_some_and(|tool_id| {
                runtime
                    .storage()
                    .read_recent_turns(10)
                    .unwrap()
                    .iter()
                    .any(|turn| {
                        turn.tool_execution_ids.contains(&tool_id)
                            && turn
                                .terminal
                                .as_ref()
                                .is_some_and(|terminal| terminal.kind == TurnTerminalKind::Aborted)
                    })
            }) {
                break;
            }
            assert!(
                !runtime_task.is_finished(),
                "runtime exited before invalidated completion report settlement"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("invalidated completion report should settle atomically");

    let current = runtime
        .latest_work_item(&work_item.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(current.state, WorkItemState::Open);
    assert!(current.result_brief_id.is_none());
    assert!(current.completion_intent.is_none());
    assert!(
        runtime
            .recent_briefs(10)
            .await
            .unwrap()
            .iter()
            .all(|brief| brief.kind != BriefKind::Result),
        "invalidated completion report binding must not create a result brief"
    );
    let tools = runtime.storage().read_recent_tool_executions(10).unwrap();
    let completion_tool = tools
        .iter()
        .find(|tool| tool.tool_name == "CompleteWorkItem")
        .expect("completion tool execution");
    assert_eq!(
        completion_tool.status,
        crate::types::ToolExecutionStatus::Interrupted
    );
    assert_eq!(
        completion_tool.output["reason"],
        "work_item_revision_changed"
    );
    let events = runtime.storage().read_recent_events(200).unwrap();
    assert!(events
        .iter()
        .any(|event| event.kind == "completion_report_request_invalidated"));
    assert!(events
        .iter()
        .all(|event| event.kind != "tool_execution_failed"));
    runtime_task.abort();
}

#[tokio::test]
async fn invalidated_completion_report_binding_interrupts_deferred_tool_atomically() {
    assert_invalidated_completion_report_binding_interrupts_deferred_tool(true).await;
}

#[tokio::test]
async fn invalidated_conversation_completion_report_interrupts_deferred_tool_atomically() {
    assert_invalidated_completion_report_binding_interrupts_deferred_tool(false).await;
}

#[tokio::test]
async fn complete_work_item_is_a_hard_turn_boundary() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let seed_runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("done")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let first = seed_runtime
        .create_work_item("first completion".into(), None, None, Vec::new())
        .await
        .unwrap();
    let second = seed_runtime
        .create_work_item("second completion".into(), None, None, Vec::new())
        .await
        .unwrap();
    seed_runtime.pick_work_item(first.id.clone()).await.unwrap();

    let provider = Arc::new(MultiCompleteWorkItemReportProvider {
        work_item_ids: vec![first.id.clone(), second.id.clone()],
        report_texts: vec![
            "Finished the first work item.".into(),
            "Finished the second work item.".into(),
        ],
        calls: Mutex::new(0),
    });
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        provider.clone(),
        "default".into(),
        continuation_context_config(),
    )
    .unwrap();
    let mut message = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: Some("control".into()),
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "finish both tracked items".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::HttpControlPrompt,
        AdmissionContext::ControlAuthenticated,
    );
    message.work_item_id = Some(first.id.clone());

    let mut runtime_task = tokio::spawn(runtime.clone().run());
    runtime.enqueue(message).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            if runtime
                .storage()
                .read_recent_events(200)
                .unwrap()
                .iter()
                .any(|event| {
                    event.kind == "work_item_written"
                        && event.data["action"].as_str() == Some("completed")
                        && event.data["work_item_id"].as_str() == Some(first.id.as_str())
                })
            {
                break;
            }
            if runtime_task.is_finished() {
                panic!(
                    "runtime exited before completion commit: {:#}",
                    (&mut runtime_task)
                        .await
                        .expect("runtime task join")
                        .expect_err("runtime unexpectedly completed")
                );
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("timed out waiting for canonical completion commit");

    let completion_turn = runtime
        .storage()
        .read_recent_turns(10)
        .unwrap()
        .into_iter()
        .find(|turn| turn.completed_work_item_ids.contains(&first.id))
        .expect("completion commit must write the terminal Turn");
    assert_eq!(
        completion_turn.tool_execution_ids.len(),
        1,
        "CompleteWorkItem must stop later tools in the same provider round"
    );
    assert_eq!(
        completion_turn.completed_work_item_ids,
        vec![first.id.clone()],
        "the terminal Turn must settle only the first completion"
    );
    assert!(
        completion_turn.terminal.is_some(),
        "the completion commit must own the terminal Turn write"
    );
    assert_eq!(
        runtime
            .latest_work_item(&first.id)
            .await
            .unwrap()
            .unwrap()
            .state,
        WorkItemState::Completed,
        "the first completion must commit through the queue terminal transaction"
    );
    assert_eq!(
        runtime
            .latest_work_item(&second.id)
            .await
            .unwrap()
            .unwrap()
            .state,
        WorkItemState::Open,
        "tools after CompleteWorkItem must not execute"
    );
    runtime_task.abort();
}

#[tokio::test]
async fn repeated_complete_work_item_does_not_overwrite_existing_report() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let seed_runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("done")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let work_item = seed_runtime
        .create_work_item("already completed".into(), None, None, Vec::new())
        .await
        .unwrap();
    let completed = seed_runtime
        .complete_work_item(work_item.id.clone(), Vec::new())
        .await
        .unwrap();
    seed_runtime
        .promote_work_item_completion_report(
            completed.id.clone(),
            "Original completion report".into(),
            None,
            None,
            Vec::new(),
        )
        .await
        .unwrap();

    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(CompleteWorkItemReportProvider {
            work_item_id: work_item.id.clone(),
            report_text: Some("Replacement report should not be promoted".into()),
            validate_detached_sequence: false,
            calls: Mutex::new(0),
        }),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let message = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "repeat completion".into(),
        },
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

    let completed = runtime
        .latest_work_item(&work_item.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(completed.result_summary, None);
    let result_brief_id = completed
        .result_brief_id
        .as_deref()
        .expect("original result brief id should remain");
    let brief = runtime
        .storage()
        .read_brief_by_id(result_brief_id)
        .unwrap()
        .expect("original result brief should remain");
    assert_eq!(brief.text, "Original completion report");
    assert!(runtime
        .storage()
        .latest_delivery_summary(&work_item.id)
        .unwrap()
        .is_none());
    let transcript = runtime.storage().read_recent_transcript(10).unwrap();
    let tool_results = transcript
        .iter()
        .find(|entry| entry.kind == crate::types::TranscriptEntryKind::ToolResults)
        .expect("tool results should be recorded");
    // New format uses refs
    let refs = tool_results
        .data
        .get("refs")
        .and_then(|v| v.as_array())
        .expect("missing refs array in new format");
    let content = refs[0]
        .get("provider_visible_text")
        .and_then(|v| v.as_str())
        .expect("provider_visible_text");
    let tool_result: serde_json::Value = serde_json::from_str(content).unwrap();
    assert_eq!(
        tool_result["result"]["completed_transition"].as_bool(),
        Some(false)
    );
    assert_ne!(
        tool_result["result"]["completion_report_promoted"].as_bool(),
        Some(true)
    );
}

#[tokio::test]
async fn conflicting_completion_report_promotion_keeps_first_canonical_brief() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("unused")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let work_item = runtime
        .create_work_item("bind one canonical report".into(), None, None, Vec::new())
        .await
        .unwrap();
    let completed = runtime
        .complete_work_item(work_item.id.clone(), Vec::new())
        .await
        .unwrap();
    let first = runtime
        .promote_work_item_completion_report(
            completed.id.clone(),
            "First canonical completion report".into(),
            None,
            None,
            Vec::new(),
        )
        .await
        .unwrap();
    let first_brief_id = first
        .result_brief_id
        .clone()
        .expect("first promotion should bind a brief");

    let repeated = runtime
        .promote_work_item_completion_report(
            completed.id.clone(),
            "Conflicting replacement report".into(),
            None,
            None,
            Vec::new(),
        )
        .await
        .unwrap();

    assert_eq!(
        repeated.result_brief_id.as_deref(),
        Some(first_brief_id.as_str())
    );
    assert_eq!(
        repeated
            .completion_intent
            .as_ref()
            .expect("completion intent")
            .result_brief_id
            .as_deref(),
        Some(first_brief_id.as_str())
    );
    assert_eq!(
        runtime
            .storage()
            .read_brief_by_id(&first_brief_id)
            .unwrap()
            .expect("first canonical brief")
            .text,
        "First canonical completion report"
    );
    assert!(runtime
        .recent_briefs(10)
        .await
        .unwrap()
        .iter()
        .all(|brief| brief.text != "Conflicting replacement report"));
}

#[tokio::test]
async fn operator_prompt_completion_uses_pre_tool_effective_work_item_as_bound_target() {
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
    let work_item = runtime
        .create_work_item("operator prompt completion".into(), None, None, Vec::new())
        .await
        .unwrap();
    runtime.pick_work_item(work_item.id.clone()).await.unwrap();
    let _scheduled = start_work_tool_execution_fixture(
        &runtime,
        "message-operator-prompt",
        "turn-operator-prompt",
        None,
        false,
    )
    .await;
    assert!(runtime
        .agent_state()
        .await
        .unwrap()
        .current_execution_binding
        .unwrap()
        .work_item_id
        .is_none());

    let registry = crate::tool::ToolRegistry::new(runtime.workspace_root());
    let (result, _) = registry
        .execute_with_context(
            &runtime,
            "default",
            &AuthorityClass::OperatorInstruction,
            &crate::tool::ToolCall {
                id: "complete-operator-prompt".into(),
                name: "CompleteWorkItem".into(),
                input: serde_json::json!({"work_item_id": work_item.id}),
            },
            &crate::tool::spec::ToolExecutionContext {
                completion_report_candidate: Some(crate::tool::spec::CompletionReportCandidate {
                    text: "Operator prompt work is complete.".into(),
                    citations: Vec::new(),
                    source_turn_index: 1,
                    source_round: 1,
                    source_turn_id: Some("turn-operator-prompt".into()),
                    source_message_id: Some("message-operator-prompt".into()),
                    source_assistant_round_id: "assistant-round-operator-prompt".into(),
                    source_tool_call_id: "complete-operator-prompt".into(),
                }),
                effective_work_item_id: Some(work_item.id.clone()),
                turn_id: None,
                assistant_round_id: None,
                message_id: None,
                tool_call_id: None,
                trace_context: None,
                external_command_attempt: None,
                decision_tool_calls: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            },
        )
        .await
        .unwrap();

    assert!(result.terminal_transition);
    assert_eq!(
        result
            .runtime_state
            .prepared_work_item_completion
            .as_ref()
            .expect("bound completion should prepare a terminal commit")
            .settlement,
        WorkItemCompletionSettlement::BoundExecution
    );
    assert_eq!(
        result.envelope.result.unwrap()["completion_mode"].as_str(),
        Some("bound_execution")
    );
}

#[tokio::test]
async fn complete_work_item_with_unfinished_todos_returns_structured_warning() {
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
    let work_item = runtime
        .create_work_item("finish todos".into(), None, None, Vec::new())
        .await
        .unwrap();
    runtime
        .update_work_item_fields(
            work_item.id.clone(),
            None,
            None,
            None,
            Some(vec![
                TodoItem {
                    text: "still pending".into(),
                    state: TodoItemState::Pending,
                },
                TodoItem {
                    text: "actively checking".into(),
                    state: TodoItemState::InProgress,
                },
            ]),
            None,
        )
        .await
        .unwrap();
    let work_item = runtime
        .latest_work_item(&work_item.id)
        .await
        .unwrap()
        .unwrap();
    let _scheduled = start_work_tool_execution_fixture(
        &runtime,
        "message-complete-with-warning",
        "turn-complete-with-warning",
        Some(&work_item.id),
        false,
    )
    .await;

    let registry = crate::tool::ToolRegistry::new(runtime.workspace_root());
    let (result, _) = registry
        .execute_with_context(
            &runtime,
            "default",
            &AuthorityClass::OperatorInstruction,
            &crate::tool::ToolCall {
                id: "complete".into(),
                name: "CompleteWorkItem".into(),
                input: serde_json::json!({"work_item_id": work_item.id}),
            },
            &crate::tool::spec::ToolExecutionContext {
                completion_report_candidate: Some(crate::tool::spec::CompletionReportCandidate {
                    text: "Completed with unfinished todos.".into(),
                    citations: vec![crate::types::Citation {
                        url: "https://example.com/completion".into(),
                        title: Some("Completion source".into()),
                    }],
                    source_turn_index: 1,
                    source_round: 1,
                    source_turn_id: Some("turn-complete-with-warning".into()),
                    source_message_id: Some("message-complete-with-warning".into()),
                    source_assistant_round_id: "assistant-round-complete".into(),
                    source_tool_call_id: "complete".into(),
                }),
                effective_work_item_id: Some(work_item.id.clone()),
                turn_id: None,
                assistant_round_id: None,
                message_id: None,
                tool_call_id: None,
                trace_context: None,
                external_command_attempt: None,
                decision_tool_calls: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            },
        )
        .await
        .unwrap();
    assert!(result.terminal_transition);
    let prepared = result
        .runtime_state
        .prepared_work_item_completion
        .as_ref()
        .expect("completion tool should prepare a terminal commit");
    let payload = result.envelope.result.unwrap();
    assert_eq!(
        payload["warnings"][0]["kind"].as_str(),
        Some("unfinished_todos")
    );
    assert_eq!(payload["warnings"][0]["pending_count"].as_u64(), Some(1));
    assert_eq!(
        payload["warnings"][0]["in_progress_count"].as_u64(),
        Some(1)
    );
    let completed_event = prepared
        .audit_events
        .iter()
        .find(|event| {
            event.kind == "work_item_written" && event.data["action"].as_str() == Some("completed")
        })
        .expect("prepared completion should include the completed event");
    assert_eq!(
        completed_event.data["work_item_id"].as_str(),
        Some(work_item.id.as_str())
    );
    assert!(completed_event.data.get("record").is_none());
    let durable = runtime
        .latest_work_item(&work_item.id)
        .await
        .unwrap()
        .expect("durable work item");
    assert_eq!(durable.state, WorkItemState::Open);
    assert!(runtime
        .storage()
        .read_brief_by_id(&prepared.brief.id)
        .unwrap()
        .is_none());
    let brief = &prepared.brief;
    assert_eq!(
        brief.citations,
        Some(vec![crate::types::Citation {
            url: "https://example.com/completion".into(),
            title: Some("Completion source".into()),
        }])
    );
}

#[tokio::test]
async fn runtime_sleeps_after_processing() {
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
    let runtime_task = tokio::spawn(runtime.clone().run());

    let message = MessageEnvelope::new(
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
    );
    let message_id = message.id.clone();
    runtime.enqueue(message).await.unwrap();
    wait_for_audit_events(
        &runtime,
        100,
        |events| {
            events.iter().any(|settled| {
                settled.kind == "queue_entry_settled"
                    && settled.data["message_id"].as_str() == Some(message_id.as_str())
                    && events.iter().any(|event| {
                        event.event_seq > settled.event_seq
                            && event.kind == "agent_state_changed"
                            && event.data["status"].as_str() == Some("asleep")
                    })
            })
        },
        "sleep after message processing",
    )
    .await;

    let state = runtime.agent_state().await.unwrap();
    assert_eq!(state.status, AgentStatus::Asleep);
    runtime_task.abort();
}

#[tokio::test]
async fn turn_end_work_item_commit_ignores_unfinished_turn_binding() {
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

    let work = runtime
        .create_work_item("no terminal yet".into(), None, None, Vec::new())
        .await
        .unwrap();
    {
        let mut guard = runtime.inner.agent.lock().await;
        guard.state.turn_index = 7;
        guard.state.current_turn_work_item_id = Some(work.id.clone());
        guard.state.last_turn_terminal = None;
        guard.persist_state(&runtime.inner.storage).unwrap();
    }

    let committed = runtime
        .maybe_commit_turn_end_work_item_transition()
        .await
        .unwrap();
    assert!(committed.is_none());
    assert_eq!(
        runtime
            .agent_state()
            .await
            .unwrap()
            .current_turn_work_item_id
            .as_deref(),
        Some(work.id.as_str())
    );
    assert_eq!(
        runtime
            .latest_work_item(&work.id)
            .await
            .unwrap()
            .unwrap()
            .revision,
        1
    );
}

#[tokio::test]
async fn turn_end_work_item_commit_preserves_state_and_blocker_across_outcomes() {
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

    // An ordinary completed turn leaves an open item open with no blocker and
    // clears the turn binding.
    let work_item_id = seed_bound_work_item(&runtime, WorkItemState::Open, None, None).await;
    let committed = runtime
        .maybe_commit_turn_end_work_item_transition()
        .await
        .unwrap()
        .unwrap();
    assert_eq!(committed.id, work_item_id);
    assert_eq!(committed.state, WorkItemState::Open);
    assert!(committed.blocked_by.is_none());
    assert!(runtime
        .agent_state()
        .await
        .unwrap()
        .current_turn_work_item_id
        .is_none());

    // A failed (aborted) turn keeps the item open without inventing a blocker.
    let work_item_id = seed_bound_work_item(&runtime, WorkItemState::Open, None, None).await;
    {
        let mut guard = runtime.inner.agent.lock().await;
        guard.state.last_turn_terminal = Some(TurnTerminalRecord {
            turn_id: "test-turn".into(),
            turn_index: guard.state.turn_index,
            kind: TurnTerminalKind::Aborted,
            reason: None,
            last_assistant_message: Some("provider context_length_exceeded".into()),
            no_brief_reason: None,
            checkpoint: None,
            completed_at: Utc::now(),
            duration_ms: 42,
        });
        guard.persist_state(&runtime.inner.storage).unwrap();
    }
    let committed = runtime
        .maybe_commit_turn_end_work_item_transition()
        .await
        .unwrap()
        .unwrap();
    assert_eq!(committed.id, work_item_id);
    assert_eq!(committed.state, WorkItemState::Open);
    assert!(committed.blocked_by.is_none());

    // A failed turn also preserves an existing blocker annotation.
    let work_item_id = seed_bound_work_item(
        &runtime,
        WorkItemState::Open,
        None,
        Some("Waiting for reviewer response."),
    )
    .await;
    {
        let mut guard = runtime.begin_mutation().await.unwrap();
        guard.state.last_turn_terminal = Some(TurnTerminalRecord {
            turn_id: "test-turn".into(),
            turn_index: guard.state.turn_index,
            kind: TurnTerminalKind::Aborted,
            reason: None,
            last_assistant_message: Some("provider timeout".into()),
            no_brief_reason: None,
            checkpoint: None,
            completed_at: Utc::now(),
            duration_ms: 42,
        });
        guard.persist_state(&runtime.inner.storage).await.unwrap();
    }
    let committed = runtime
        .maybe_commit_turn_end_work_item_transition()
        .await
        .unwrap()
        .unwrap();
    assert_eq!(committed.id, work_item_id);
    assert_eq!(committed.state, WorkItemState::Open);
    assert_eq!(
        committed.blocked_by.as_deref(),
        Some("Waiting for reviewer response.")
    );

    // A turn-end commit that refreshes plan artifact metadata still preserves
    // the explicit blocker annotation.
    let work_item_id = seed_bound_work_item(
        &runtime,
        WorkItemState::Open,
        None,
        Some("Waiting for CI result."),
    )
    .await;
    std::fs::write(
        crate::work_item_plan::plan_path(runtime.agent_home().as_path(), &work_item_id),
        "1. Track CI\n2. Report result\n",
    )
    .unwrap();
    let committed = runtime
        .maybe_commit_turn_end_work_item_transition()
        .await
        .unwrap()
        .unwrap();
    assert_eq!(committed.id, work_item_id);
    assert_eq!(committed.state, WorkItemState::Open);
    assert_eq!(
        committed.blocked_by.as_deref(),
        Some("Waiting for CI result.")
    );
    assert!(committed.plan_artifact.is_some());

    // An active blocking task does not turn into a work item blocker.
    let work_item_id = seed_bound_work_item(&runtime, WorkItemState::Open, None, None).await;
    mark_blocking_task(&runtime, "blocking-wait").await;
    let committed = runtime
        .maybe_commit_turn_end_work_item_transition()
        .await
        .unwrap()
        .unwrap();
    assert_eq!(committed.id, work_item_id);
    assert_eq!(committed.state, WorkItemState::Open);
    assert_eq!(committed.blocked_by.as_deref(), None);
    // Settle the blocking task so it does not leak into later closure
    // derivations in this shared runtime.
    runtime
        .persist_task_transition(
            &TaskRecord {
                id: "blocking-wait".into(),
                agent_id: "default".into(),
                kind: TaskKind::CommandTask,
                status: TaskStatus::Completed,
                created_at: Utc::now(),
                updated_at: Utc::now(),
                parent_message_id: None,
                work_item_id: None,
                summary: Some("blocking command".into()),
                detail: Some(serde_json::json!({
                    "wait_policy": "blocking"
                })),
                recovery: None,
            },
            "blocking_task_fixture_settled",
        )
        .await
        .unwrap();

    // An explicit completed claim survives the turn without waiting facts.
    let work_item_id = seed_bound_work_item(
        &runtime,
        WorkItemState::Completed,
        Some("finished"),
        Some("all requested changes are done"),
    )
    .await;
    let committed = runtime
        .maybe_commit_turn_end_work_item_transition()
        .await
        .unwrap()
        .unwrap();
    assert_eq!(committed.id, work_item_id);
    assert_eq!(committed.state, WorkItemState::Completed);
    assert!(committed.blocked_by.is_none());

    // An explicit queued claim keeps its agent-authored blocker annotation.
    let work_item_id = seed_bound_work_item(
        &runtime,
        WorkItemState::Open,
        Some("yield the active slot"),
        Some("requeue after this turn"),
    )
    .await;
    let committed = runtime
        .maybe_commit_turn_end_work_item_transition()
        .await
        .unwrap()
        .unwrap();
    assert_eq!(committed.id, work_item_id);
    assert_eq!(committed.state, WorkItemState::Open);
    assert_eq!(
        committed.blocked_by.as_deref(),
        Some("requeue after this turn"),
        "turn-end must preserve the blocker annotation written by the agent"
    );

    // The operator writes the blocker through the explicit update path, then
    // the work item finishes an ordinary turn without any waiting reason.
    let work_item_id = seed_bound_work_item(
        &runtime,
        WorkItemState::Open,
        None,
        Some("waiting for the reviewer verdict"),
    )
    .await;
    let before = runtime
        .latest_work_item(&work_item_id)
        .await
        .unwrap()
        .unwrap();
    let committed = runtime
        .maybe_commit_turn_end_work_item_transition()
        .await
        .unwrap()
        .unwrap();
    assert_eq!(committed.id, work_item_id);
    assert_eq!(committed.state, WorkItemState::Open);
    assert_eq!(
        committed.blocked_by.as_deref(),
        Some("waiting for the reviewer verdict"),
        "turn-end must not clear an operator-authored blocker annotation"
    );
    assert_eq!(
        committed.revision, before.revision,
        "turn-end must not write a snapshot when the plan artifact is unchanged"
    );
}

#[tokio::test]
async fn turn_end_work_item_commit_does_not_overwrite_blocker_while_waiting() {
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

    let work = runtime
        .create_work_item("wait for CI".into(), None, None, Vec::new())
        .await
        .unwrap();
    runtime.pick_work_item(work.id.clone()).await.unwrap();
    runtime
        .register_wait_for(
            "default",
            Some(work.id.clone()),
            WaitForWakeKind::External,
            Some("github:holon-run/holon#4467".into()),
            "CI run completed".into(),
            None,
        )
        .await
        .unwrap();
    runtime
        .update_work_item_fields(
            work.id.clone(),
            None,
            None,
            None,
            None,
            Some(Some("waiting for the CI verdict".into())),
        )
        .await
        .unwrap();
    bind_turn_to_work_item(&runtime, &work.id).await;
    let before = runtime.latest_work_item(&work.id).await.unwrap().unwrap();

    let committed = runtime
        .maybe_commit_turn_end_work_item_transition()
        .await
        .unwrap()
        .unwrap();

    let events = runtime.storage().read_recent_events(50).unwrap();
    let turn_end = events
        .iter()
        .find(|event| event.kind == "work_item_turn_end_committed")
        .expect("turn-end commit should record its closure decision");
    assert_eq!(
        turn_end.data["closure"]["waiting_reason"], "awaiting_external_change",
        "the turn must end on a waiting reason for this regression to be meaningful"
    );
    assert_eq!(
        committed.blocked_by.as_deref(),
        Some("waiting for the CI verdict"),
        "turn-end must not replace the blocker with canned waiting text"
    );
    assert_eq!(
        committed.revision, before.revision,
        "turn-end must not write a snapshot when the plan artifact is unchanged"
    );
    assert!(
        !events.iter().any(|event| {
            event.kind == "work_item_written" && event.data["action"] == "turn_end_committed"
        }),
        "an unchanged plan artifact must not produce a turn_end_committed snapshot"
    );
}

#[tokio::test]
async fn external_trigger_creation_returns_default_ingress_without_waiting_intent() {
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

    let capability = runtime
        .create_external_trigger(
            "wait for external review".into(),
            "github".into(),
            ExternalTriggerScope::Agent,
            CallbackDeliveryMode::WakeHint,
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(capability.delivery_mode, CallbackDeliveryMode::WakeHint);
    assert_eq!(capability.status, ExternalTriggerStatus::Active);
}

#[tokio::test]
async fn agent_scoped_external_trigger_survives_missing_work_item_cleanup() {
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

    let capability = runtime
        .create_external_trigger(
            "Check durable inbox for unread entries".into(),
            "agentinbox".into(),
            ExternalTriggerScope::Agent,
            CallbackDeliveryMode::WakeHint,
            None,
            None,
        )
        .await
        .unwrap();
    assert!(runtime
        .latest_external_triggers()
        .await
        .unwrap()
        .iter()
        .any(
            |record| record.external_trigger_id == capability.external_trigger_id
                && record.status == ExternalTriggerStatus::Active
        ));
    let closure = runtime.current_closure_decision().await.unwrap();
    assert_ne!(
        closure.waiting_reason,
        Some(WaitingReason::AwaitingExternalChange)
    );
}

// #5301 restores the runtime closure combination coverage dropped in #5294
// (#5237 §4). Each `case=` row keeps one closure combination so the
// scheduler-facing contract (outcome, waiting_reason, work_signal shape, and
// evidence strings) fails loudly if `current_closure_decision` reorders its
// combination rules or widens timer scope.
#[derive(Debug, Clone, Copy)]
enum ClosureScenario {
    ContinuableCurrent,
    ContinuableQueuedWithoutActive,
    ExternalWaitKeepsQueuedRunnable,
    IgnoresOtherAgentTimers,
}

/// Expected work signal for a `case=` row. `None` means the decision must
/// carry no work signal, which is itself part of the contract under test.
#[derive(Debug, Clone)]
struct ExpectedSignal {
    state: WorkItemState,
    reactivation_mode: WorkReactivationMode,
}

struct ClosureCase {
    case: &'static str,
    scenario: ClosureScenario,
    outcome: ClosureOutcome,
    waiting_reason: Option<WaitingReason>,
    signal: Option<ExpectedSignal>,
    required_evidence: &'static [&'static str],
    forbidden_evidence: &'static [&'static str],
}

fn closure_cases() -> Vec<ClosureCase> {
    vec![
        ClosureCase {
            case: "continuable_current",
            scenario: ClosureScenario::ContinuableCurrent,
            outcome: ClosureOutcome::Continuable,
            waiting_reason: None,
            signal: Some(ExpectedSignal {
                state: WorkItemState::Open,
                reactivation_mode: WorkReactivationMode::ContinueActive,
            }),
            required_evidence: &[
                "runnable_work_present",
                "work_reactivation_mode=ContinueActive",
            ],
            forbidden_evidence: &["work_reactivation_mode=ActivateQueued"],
        },
        ClosureCase {
            case: "continuable_queued_without_active",
            scenario: ClosureScenario::ContinuableQueuedWithoutActive,
            outcome: ClosureOutcome::Continuable,
            waiting_reason: None,
            signal: Some(ExpectedSignal {
                state: WorkItemState::Open,
                reactivation_mode: WorkReactivationMode::ActivateQueued,
            }),
            required_evidence: &[
                "runnable_work_present",
                "work_reactivation_mode=ActivateQueued",
            ],
            forbidden_evidence: &["work_reactivation_mode=ContinueActive"],
        },
        ClosureCase {
            case: "external_wait_keeps_queued_runnable",
            scenario: ClosureScenario::ExternalWaitKeepsQueuedRunnable,
            outcome: ClosureOutcome::Continuable,
            waiting_reason: None,
            signal: Some(ExpectedSignal {
                state: WorkItemState::Open,
                reactivation_mode: WorkReactivationMode::ActivateQueued,
            }),
            // The external wait on the current item stays visible as evidence
            // while runnable queued work still wins the outcome.
            required_evidence: &[
                "runnable_work_present",
                "work_reactivation_mode=ActivateQueued",
                "work_item_scheduling_state=WaitingExternal",
            ],
            forbidden_evidence: &[],
        },
        ClosureCase {
            case: "ignores_other_agent_timers",
            scenario: ClosureScenario::IgnoresOtherAgentTimers,
            // Another agent's active timer must neither block this agent's
            // closure nor leak into its timer evidence, while the owning
            // agent still observes it as its own wake source.
            outcome: ClosureOutcome::Completed,
            waiting_reason: None,
            signal: None,
            required_evidence: &[],
            forbidden_evidence: &["active_timers=1", "active_timers=2"],
        },
    ]
}

#[tokio::test]
async fn current_closure_decisions_cover_runnable_and_scoped_evidence() {
    for case in closure_cases() {
        let dir = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        let runtime = RuntimeHandle::new(
            "default",
            dir.path().to_path_buf(),
            workspace.path().to_path_buf(),
            "http://127.0.0.1:7878".into(),
            Arc::new(StubProvider::new("tick done")),
            "default".into(),
            context_config(),
        )
        .unwrap();

        // Each `case=` row builds only the state its combination needs.
        let mut foreign_runtime: Option<RuntimeHandle> = None;
        let expected_work_item_id: Option<String> = match case.scenario {
            ClosureScenario::ContinuableCurrent => {
                let active = runtime
                    .create_work_item(
                        "continue active runtime cleanup".into(),
                        Some(WorkItemPlanStatus::Ready),
                        None,
                        Vec::new(),
                    )
                    .await
                    .unwrap();
                let active_id = active.id.clone();
                runtime.pick_work_item(active_id.clone()).await.unwrap();
                Some(active_id)
            }
            ClosureScenario::ContinuableQueuedWithoutActive => {
                let queued = runtime
                    .create_work_item(
                        "surface queued runtime cleanup".into(),
                        Some(WorkItemPlanStatus::Ready),
                        None,
                        Vec::new(),
                    )
                    .await
                    .unwrap();
                Some(queued.id.clone())
            }
            ClosureScenario::ExternalWaitKeepsQueuedRunnable => {
                let current = runtime
                    .create_work_item(
                        "waiting for external review".into(),
                        Some(WorkItemPlanStatus::Ready),
                        None,
                        Vec::new(),
                    )
                    .await
                    .unwrap();
                let current_id = current.id.clone();
                let queued = runtime
                    .create_work_item(
                        "queued follow-up work".into(),
                        Some(WorkItemPlanStatus::Ready),
                        None,
                        Vec::new(),
                    )
                    .await
                    .unwrap();
                runtime.pick_work_item(current_id.clone()).await.unwrap();
                let now = Utc::now();
                publish_fixture_wait(
                    &runtime,
                    WaitConditionRecord {
                        id: "wait-current".into(),
                        agent_id: "default".into(),
                        work_item_id: Some(current_id.clone()),
                        status: WaitConditionStatus::Active,
                        kind: WaitConditionKind::External,
                        source: Some("github".into()),
                        subject_ref: Some("pull_request:1".into()),
                        waiting_for: "wait for current review".into(),
                        wake_sources: vec![WakeSource::ExternalIngress {
                            external_trigger_id: Some("trigger-current".into()),
                        }],
                        continuation: None,
                        created_at: now,
                        updated_at: now,
                        expires_at: None,
                        resolved_at: None,
                        cancelled_at: None,
                        turn_id: None,
                        trigger_message_id: None,
                        triggered_at: None,
                    },
                    true,
                )
                .await;
                Some(queued.id.clone())
            }
            ClosureScenario::IgnoresOtherAgentTimers => {
                // A second runtime on the same root publishes one live timer
                // under its own agent scope. Its own closure must see it, so
                // the shared storage really carries a live Timer row; this
                // agent's scoped reads and closure must stay clean. Note the
                // scoped live coverage holds no foreign key for this agent,
                // so this case guards the scoped read path end to end rather
                // than a raw-row filter.
                let other = RuntimeHandle::new(
                    "other agent with an active timer",
                    dir.path().to_path_buf(),
                    workspace.path().to_path_buf(),
                    "http://127.0.0.1:7878".into(),
                    Arc::new(StubProvider::new("other idle")),
                    "other agent with an active timer".into(),
                    context_config(),
                )
                .unwrap();
                other
                    .schedule_timer(3_600_000, None, Some("other agent wake".into()))
                    .await
                    .unwrap();
                other.agent_state().await.unwrap();
                foreign_runtime = Some(other);
                None
            }
        };

        if matches!(case.scenario, ClosureScenario::IgnoresOtherAgentTimers) {
            // The other agent's scope owns the live timer this case proves
            // invisible; this agent's scope never sees it.
            let other = foreign_runtime
                .as_ref()
                .expect("case=ignores_other_agent_timers: the other agent runtime is built above");
            let other_closure = other.current_closure_decision().await.unwrap();
            assert_eq!(
                other_closure.outcome,
                ClosureOutcome::Waiting,
                "case={}: the owning agent must wait on its own timer",
                case.case
            );
            assert_eq!(
                other_closure.waiting_reason,
                Some(WaitingReason::AwaitingTimer),
                "case={}: the owning agent must report its timer as the reason",
                case.case
            );
            assert!(
                other_closure
                    .evidence
                    .iter()
                    .any(|item| item == "active_timers=1"),
                "case={}: the owning agent must count exactly its one timer in {:?}",
                case.case,
                other_closure.evidence
            );
            let decision = runtime.current_closure_decision().await.unwrap();
            assert_eq!(
                decision.outcome, case.outcome,
                "case={}: unexpected closure outcome",
                case.case
            );
            assert_eq!(
                decision.waiting_reason, case.waiting_reason,
                "case={}: unexpected waiting reason",
                case.case
            );
            assert!(decision.work_signal.is_none());
            for forbidden in case.forbidden_evidence {
                assert!(
                    !decision.evidence.iter().any(|item| item == forbidden),
                    "case={}: unexpected evidence `{forbidden}` in {:?}",
                    case.case,
                    decision.evidence
                );
            }
            continue;
        }
        let closure = runtime.current_closure_decision().await.unwrap();
        assert_eq!(
            closure.outcome, case.outcome,
            "case={}: unexpected closure outcome",
            case.case
        );
        assert_eq!(
            closure.waiting_reason, case.waiting_reason,
            "case={}: unexpected waiting reason",
            case.case
        );

        match case.signal {
            Some(expected) => {
                let signal = closure
                    .work_signal
                    .as_ref()
                    .unwrap_or_else(|| panic!("case={}: work signal should exist", case.case));
                if let Some(expected_id) = expected_work_item_id.as_deref() {
                    assert_eq!(
                        signal.work_item_id, expected_id,
                        "case={}: work signal must target the case work item",
                        case.case
                    );
                }
                assert_eq!(
                    signal.state, expected.state,
                    "case={}: unexpected work signal state",
                    case.case
                );
                assert_eq!(
                    signal.reactivation_mode, expected.reactivation_mode,
                    "case={}: unexpected reactivation mode",
                    case.case
                );
            }
            None => assert!(
                closure.work_signal.is_none(),
                "case={}: closure must not carry a work signal",
                case.case
            ),
        }

        for expected in case.required_evidence {
            assert!(
                closure.evidence.iter().any(|item| item == expected),
                "case={}: missing required evidence `{expected}` in {:?}",
                case.case,
                closure.evidence
            );
        }
        for forbidden in case.forbidden_evidence {
            assert!(
                !closure.evidence.iter().any(|item| item == forbidden),
                "case={}: unexpected evidence `{forbidden}` in {:?}",
                case.case,
                closure.evidence
            );
        }
    }
}

#[tokio::test]
async fn agent_scoped_wake_hint_preserves_external_trigger_provenance() {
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
        guard.state.status = AgentStatus::Asleep;
        guard.persist_state(&runtime.inner.storage).await.unwrap();
    }
    let capability = runtime
        .create_external_trigger(
            "Check AgentInbox for unread items".into(),
            "agentinbox".into(),
            ExternalTriggerScope::Agent,
            CallbackDeliveryMode::WakeHint,
            None,
            None,
        )
        .await
        .unwrap();

    let result = runtime
        .deliver_callback(
            &capability.external_trigger_id,
            CallbackDeliveryPayload {
                body: Some(MessageBody::Json {
                    value: serde_json::json!({
                        "latest_entry_id": "ent_123",
                        "preview": "new inbox item"
                    }),
                }),
                content_type: Some("application/json".into()),
                correlation_id: Some("corr-inbox".into()),
                causation_id: Some("cause-webhook".into()),
            },
        )
        .await
        .unwrap();
    assert_eq!(result.disposition, CallbackIngressDisposition::Triggered);
    assert_eq!(result.scope, ExternalTriggerScope::Agent);

    let messages = runtime.storage().read_recent_messages(10).unwrap();
    let tick = messages
        .iter()
        .find(|message| message.kind == MessageKind::SystemTick)
        .expect("wake hint should emit a system tick");
    let wake_hint = tick
        .metadata
        .as_ref()
        .and_then(|metadata| metadata.get("wake_hint"))
        .expect("wake hint metadata should exist");
    assert_eq!(wake_hint["source"].as_str(), None);
    assert_eq!(wake_hint["scope"].as_str(), Some("agent"));
    assert_eq!(
        wake_hint["external_trigger_id"].as_str(),
        Some(capability.external_trigger_id.as_str())
    );
    assert_eq!(wake_hint["description"].as_str(), None);
    assert_eq!(wake_hint["correlation_id"].as_str(), Some("corr-inbox"));
    assert_eq!(wake_hint["causation_id"].as_str(), Some("cause-webhook"));
    assert_eq!(
        wake_hint["body"]["value"]["latest_entry_id"].as_str(),
        Some("ent_123")
    );
}

#[tokio::test]
async fn agent_scoped_wake_hint_binds_unique_wildcard_external_wait() {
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
        guard.state.status = AgentStatus::Asleep;
        guard.persist_state(&runtime.inner.storage).await.unwrap();
    }
    let work = runtime
        .create_work_item("wait for callback".into(), None, None, Vec::new())
        .await
        .unwrap();
    publish_fixture_wait(
        &runtime,
        WaitConditionRecord {
            id: "wait-any-external".into(),
            agent_id: "default".into(),
            work_item_id: Some(work.id.clone()),
            status: WaitConditionStatus::Active,
            kind: WaitConditionKind::External,
            source: Some("WaitFor".into()),
            subject_ref: Some("callback-resource".into()),
            waiting_for: "callback".into(),
            wake_sources: vec![WakeSource::ExternalIngress {
                external_trigger_id: None,
            }],
            continuation: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            expires_at: None,
            resolved_at: None,
            cancelled_at: None,
            turn_id: None,
            trigger_message_id: None,
            triggered_at: None,
        },
        false,
    )
    .await;
    let capability = runtime
        .create_external_trigger(
            "resume callback wait".into(),
            "test".into(),
            ExternalTriggerScope::Agent,
            CallbackDeliveryMode::WakeHint,
            None,
            None,
        )
        .await
        .unwrap();

    runtime
        .deliver_callback(
            &capability.external_trigger_id,
            CallbackDeliveryPayload {
                body: None,
                content_type: None,
                correlation_id: None,
                causation_id: None,
            },
        )
        .await
        .unwrap();

    let tick = runtime
        .storage()
        .read_recent_messages(10)
        .unwrap()
        .into_iter()
        .find(|message| message.kind == MessageKind::SystemTick)
        .expect("wake hint should emit a system tick");
    assert_eq!(tick.work_item_id.as_deref(), Some(work.id.as_str()));
}

#[tokio::test]
async fn agent_scoped_wake_hint_does_not_bind_ambiguous_wildcard_external_waits() {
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
    for sequence in 1..=2 {
        let work = runtime
            .create_work_item(
                format!("wait for callback {sequence}"),
                None,
                None,
                Vec::new(),
            )
            .await
            .unwrap();
        publish_fixture_wait(
            &runtime,
            WaitConditionRecord {
                id: format!("wait-any-external-{sequence}"),
                agent_id: "default".into(),
                work_item_id: Some(work.id),
                status: WaitConditionStatus::Active,
                kind: WaitConditionKind::External,
                source: Some("WaitFor".into()),
                subject_ref: Some(format!("callback-resource-{sequence}")),
                waiting_for: "callback".into(),
                wake_sources: vec![WakeSource::ExternalIngress {
                    external_trigger_id: None,
                }],
                continuation: None,
                created_at: Utc::now(),
                updated_at: Utc::now(),
                expires_at: None,
                resolved_at: None,
                cancelled_at: None,
                turn_id: None,
                trigger_message_id: None,
                triggered_at: None,
            },
            false,
        )
        .await;
    }

    let read = runtime.capture_scheduler_projection().await.unwrap();
    assert_eq!(
        read.active_waits.len(),
        2,
        "both qualified wildcard waits must be observed"
    );
    drop(read);

    assert_eq!(
        runtime
            .wake_hint_work_item_id(Some("trigger-external"))
            .await
            .unwrap(),
        None
    );
}

#[tokio::test]
async fn default_external_ingress_wakes_without_owning_work_item_wait_state() {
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

    let work = runtime
        .create_work_item("wait for CI".into(), None, None, Vec::new())
        .await
        .unwrap();
    runtime
        .update_work_item_fields(
            work.id.clone(),
            None,
            None,
            None,
            None,
            Some(Some("awaiting CI success".into())),
        )
        .await
        .unwrap();
    runtime.pick_work_item(work.id.clone()).await.unwrap();
    let capability = runtime
        .create_external_trigger(
            "wait for CI".into(),
            "github".into(),
            ExternalTriggerScope::Agent,
            CallbackDeliveryMode::WakeHint,
            Some("CI run completed".into()),
            Some("holon-run/holon#1079".into()),
        )
        .await
        .unwrap();

    let result = runtime
        .deliver_callback(
            &capability.external_trigger_id,
            CallbackDeliveryPayload {
                body: Some(MessageBody::Json {
                    value: serde_json::json!({"check": "Rust", "conclusion": "success"}),
                }),
                content_type: Some("application/json".into()),
                correlation_id: Some("corr-ci".into()),
                causation_id: Some("run-123".into()),
            },
        )
        .await
        .unwrap();
    assert_eq!(result.disposition, CallbackIngressDisposition::Triggered);

    let messages = runtime.storage().read_recent_messages(10).unwrap();
    let tick = messages
        .iter()
        .find(|message| message.kind == MessageKind::SystemTick)
        .expect("wake hint should emit a system tick");
    assert_eq!(tick.work_item_id.as_deref(), None);
    let wake_hint = tick
        .metadata
        .as_ref()
        .and_then(|metadata| metadata.get("wake_hint"))
        .expect("wake hint metadata should exist");
    assert_eq!(wake_hint["scope"].as_str(), Some("agent"));
    assert_eq!(wake_hint["work_item_id"].as_str(), None);

    let repeated = runtime
        .deliver_callback(
            &capability.external_trigger_id,
            CallbackDeliveryPayload {
                body: Some(MessageBody::Json {
                    value: serde_json::json!({"check": "Rust", "conclusion": "success", "attempt": 2})
                }),
                content_type: Some("application/json".into()),
                correlation_id: Some("corr-ci".into()),
                causation_id: Some("run-124".into())
            },
        )
        .await
        .unwrap();
    assert_eq!(repeated.disposition, CallbackIngressDisposition::Coalesced);
    let latest = runtime
        .storage()
        .latest_work_item(&work.id)
        .unwrap()
        .expect("work item should exist");
    assert_eq!(latest.blocked_by.as_deref(), Some("awaiting CI success"));

    let events = runtime.storage().read_recent_events(20).unwrap();
    assert!(events.iter().any(|event| {
        event.kind == "callback_delivered"
            && event.data["work_item_id"].is_null()
            && event.data["external_trigger_id"].as_str()
                == Some(capability.external_trigger_id.as_str())
    }));

    let completed = runtime
        .complete_work_item(work.id.clone(), Vec::new())
        .await
        .unwrap();
    assert_eq!(completed.state, WorkItemState::Completing);
    assert!(completed.blocked_by.is_none());
}

#[tokio::test]
async fn external_wake_records_wait_reconciliation_and_resolves_wait() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("reconciled")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let work = runtime
        .create_work_item("wait for CI".into(), None, None, Vec::new())
        .await
        .unwrap();
    runtime.pick_work_item(work.id.clone()).await.unwrap();
    let trigger_id = runtime
        .create_external_trigger(
            "wait for CI".into(),
            "github".into(),
            ExternalTriggerScope::Agent,
            CallbackDeliveryMode::WakeHint,
            Some("CI run completed".into()),
            Some("holon-run/holon#1292".into()),
        )
        .await
        .unwrap()
        .external_trigger_id;

    let mut wait_message = MessageEnvelope::new(
        "default",
        MessageKind::SystemTick,
        MessageOrigin::System {
            subsystem: "work_queue".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "wait for CI".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::RuntimeSystem,
        AdmissionContext::RuntimeOwned,
    );
    bind_autonomous_work_queue_tick(&mut wait_message, &work, "continue_active");
    wait_message.turn_id = Some("turn-wait-for-ci".into());
    let wait_message = runtime.enqueue(wait_message).await.unwrap();
    let scheduler_executor::RunLoopPoll::Message(wait_scheduled) =
        scheduler_executor::SchedulerDecisionExecutor::new(&runtime)
            .poll()
            .await
            .unwrap()
    else {
        panic!("external wait source must be claimed");
    };
    assert_eq!(wait_scheduled.message.id, wait_message.id);
    runtime
        .begin_dispatch_turn(
            &wait_scheduled.message,
            None,
            None,
            wait_scheduled
                .dispatch_plan
                .execution_admission_provenance
                .clone(),
            &wait_scheduled.dispatch_plan.prior_closure,
        )
        .await
        .unwrap();
    let wait = runtime
        .register_wait_for(
            "default",
            Some(work.id.clone()),
            WaitForWakeKind::External,
            Some("holon-run/holon#1292".into()),
            "checks complete".into(),
            None,
        )
        .await
        .unwrap();
    let wait_condition_id = wait.condition.id.clone();
    assert_eq!(
        wait.condition.wake_sources,
        vec![WakeSource::ExternalIngress {
            external_trigger_id: Some(trigger_id.clone()),
        }],
        "external wait should bind the active default ingress"
    );
    finish_claimed_test_run(&runtime).await;
    let terminal = terminal_transition_from_started_turn(&runtime, &wait_scheduled.message);
    runtime
        .commit_queue_terminal_settlement(
            QueueEntryRecord {
                message_id: wait_message.id.clone(),
                agent_id: wait_message.agent_id.clone(),
                priority: wait_message.priority,
                status: QueueEntryStatus::Processed,
                created_at: wait_message.created_at,
                updated_at: Utc::now(),
            },
            Vec::new(),
            true,
            Some(&terminal),
        )
        .await
        .unwrap();
    drop(wait_scheduled);
    let settled = runtime
        .inner
        .runtime_db
        .transitions()
        .load_execution_protocol_state_if_initialized("default")
        .unwrap()
        .expect("settlement should preserve unified execution authority");
    assert!(matches!(
        &settled.work_items[&work.id].state,
        crate::domain::execution_protocol::WorkItemExecutionState::Waiting { wait, .. }
            if wait.wait_id == wait_condition_id
    ));
    let local_wait = runtime
        .storage()
        .latest_wait_conditions()
        .unwrap()
        .into_iter()
        .find(|condition| condition.id == wait_condition_id)
        .expect("settlement should preserve the local external wait projection");
    assert_eq!(
        local_wait.status,
        WaitConditionStatus::Active,
        "canonical settlement should leave the local external wait active"
    );
    assert_eq!(local_wait.work_item_id.as_deref(), Some(work.id.as_str()));
    assert!(
        runtime
            .storage()
            .active_wait_conditions_for_agent("default")
            .unwrap()
            .iter()
            .any(|condition| condition.id == wait_condition_id),
        "live-scope wait projection should preserve the canonical external wait"
    );
    assert_eq!(
        runtime
            .exact_external_wait_correlation(Some(&trigger_id))
            .await
            .unwrap(),
        Some(wait_condition_id.clone()),
        "callback ingress should resolve one exact active canonical wait"
    );

    runtime
        .deliver_callback(
            &trigger_id,
            CallbackDeliveryPayload {
                body: Some(MessageBody::Json {
                    value: serde_json::json!({"check": "Rust", "conclusion": "success"}),
                }),
                content_type: Some("application/json".into()),
                correlation_id: Some("corr-ci".into()),
                causation_id: Some("run-123".into()),
            },
        )
        .await
        .unwrap();
    let tick = runtime
        .storage()
        .read_recent_messages(10)
        .unwrap()
        .into_iter()
        .find(|message| {
            message.kind == MessageKind::SystemTick
                && message
                    .metadata
                    .as_ref()
                    .and_then(|metadata| metadata.get("wake_hint"))
                    .and_then(|wake_hint| wake_hint.get("external_trigger_id"))
                    .and_then(serde_json::Value::as_str)
                    == Some(trigger_id.as_str())
        })
        .expect("wake hint should enqueue a system tick");
    assert_eq!(
        tick.source_refs.get("wait_id"),
        Some(&wait_condition_id),
        "callback should carry exact canonical wait correlation"
    );
    let poll = scheduler_executor::SchedulerDecisionExecutor::new(&runtime)
        .poll()
        .await
        .unwrap();
    let scheduler_executor::RunLoopPoll::Message(scheduled) = poll else {
        panic!("external wake should consume the canonical wait");
    };
    assert_eq!(scheduled.message.id, tick.id);

    let mut mismatched = scheduled.message.clone();
    mismatched
        .source_refs
        .insert("wait_generation".into(), u64::MAX.to_string());
    runtime
        .record_wait_reconciliation_signals(&mismatched)
        .await
        .unwrap();
    assert!(
        runtime
            .storage()
            .active_wait_conditions_for_work_item("default", &work.id)
            .unwrap()
            .is_empty(),
        "legacy generation must not veto an exact unified wait identity"
    );

    runtime
        .process_message_with_plan(
            scheduled.message,
            scheduled.dispatch_plan,
            &scheduled.scheduler_decision,
        )
        .await
        .unwrap();

    let events = runtime.storage().read_recent_events(100).unwrap();
    assert!(
        events.iter().any(|event| {
            event.kind == "wait_conditions_resolved"
                && event.data["message_id"] == tick.id
                && event.data["reason"] == "execution_admission"
                && event.data["wait_condition_ids"]
                    .as_array()
                    .is_some_and(|ids| ids.iter().any(|id| id == &wait_condition_id))
        }),
        "external wake admission should atomically resolve the exact wait"
    );

    let active = runtime
        .storage()
        .active_wait_conditions_for_work_item("default", &work.id)
        .unwrap();
    assert_eq!(
        active.len(),
        0,
        "wait should be resolved after reconciliation"
    );

    // The WorkItem blocker should be cleared.
    let updated_work = runtime
        .inner
        .runtime_db
        .work_items()
        .latest(&work.id)
        .unwrap()
        .expect("work item should exist");
    assert_eq!(
        updated_work.blocked_by, None,
        "blocked_by should be cleared after wait reconciliation"
    );
}

async fn agent_external_trigger_lifecycle_survives_work_item_transitions() {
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

    // case=create_is_idempotent: creating an agent-scoped trigger twice with
    // the same scope and delivery mode reuses one capability.
    let case = "create_is_idempotent";
    let idempotent_work = runtime
        .create_work_item("replace external condition".into(), None, None, Vec::new())
        .await
        .unwrap();
    runtime
        .pick_work_item(idempotent_work.id.clone())
        .await
        .unwrap();
    let old_capability = runtime
        .create_external_trigger(
            "wait for CI".into(),
            "github".into(),
            ExternalTriggerScope::Agent,
            CallbackDeliveryMode::WakeHint,
            Some("ci pending".into()),
            Some("pull/1217".into()),
        )
        .await
        .unwrap();
    let new_capability = runtime
        .create_external_trigger(
            "wait for review approval".into(),
            "github".into(),
            ExternalTriggerScope::Agent,
            CallbackDeliveryMode::WakeHint,
            Some("review approved".into()),
            Some("pull/1217#review".into()),
        )
        .await
        .unwrap();
    assert_eq!(
        old_capability.external_trigger_id, new_capability.external_trigger_id,
        "case={case}: trigger id must be reused"
    );
    assert_eq!(
        new_capability.status,
        ExternalTriggerStatus::Active,
        "case={case}: reused trigger stays active"
    );
    assert!(
        runtime
            .latest_external_triggers()
            .await
            .unwrap()
            .iter()
            .any(|record| {
                record.external_trigger_id == new_capability.external_trigger_id
                    && record.status == ExternalTriggerStatus::Active
                    && record.scope == ExternalTriggerScope::Agent
            }),
        "case={case}: active agent-scoped descriptor expected"
    );

    // case=pick_new_work_item: switching focus to another work item must not
    // cancel the agent-scoped trigger.
    let case = "pick_new_work_item";
    let old_work = runtime
        .create_work_item("old waiting condition".into(), None, None, Vec::new())
        .await
        .unwrap();
    runtime.pick_work_item(old_work.id.clone()).await.unwrap();
    let old_work_trigger = runtime
        .create_external_trigger(
            "wait for old work event".into(),
            "github".into(),
            ExternalTriggerScope::Agent,
            CallbackDeliveryMode::WakeHint,
            None,
            None,
        )
        .await
        .unwrap();
    let agent_trigger = runtime
        .create_external_trigger(
            "watch durable inbox".into(),
            "agentinbox".into(),
            ExternalTriggerScope::Agent,
            CallbackDeliveryMode::WakeHint,
            None,
            None,
        )
        .await
        .unwrap();
    let new_work = runtime
        .create_work_item("new active condition".into(), None, None, Vec::new())
        .await
        .unwrap();
    runtime.pick_work_item(new_work.id.clone()).await.unwrap();
    assert_eq!(
        old_work_trigger.external_trigger_id, agent_trigger.external_trigger_id,
        "case={case}: agent-scoped trigger is a single capability"
    );
    assert!(
        runtime
            .latest_external_triggers()
            .await
            .unwrap()
            .iter()
            .any(
                |record| record.external_trigger_id == agent_trigger.external_trigger_id
                    && record.status == ExternalTriggerStatus::Active
            ),
        "case={case}: trigger survives pick"
    );

    // case=complete_work_item: completing the focused work item must neither
    // revoke the agent-scoped trigger nor break late callback delivery.
    let case = "complete_work_item";
    let completed = runtime
        .create_work_item("wait for external review".into(), None, None, Vec::new())
        .await
        .unwrap();
    runtime.pick_work_item(completed.id.clone()).await.unwrap();
    let capability = runtime
        .create_external_trigger(
            "wait for review".into(),
            "github".into(),
            ExternalTriggerScope::Agent,
            CallbackDeliveryMode::WakeHint,
            None,
            None,
        )
        .await
        .unwrap();
    runtime
        .complete_work_item(completed.id.clone(), Vec::new())
        .await
        .unwrap();
    let triggers = runtime.latest_external_triggers().await.unwrap();
    let descriptor = triggers
        .into_iter()
        .find(|record| record.external_trigger_id == capability.external_trigger_id)
        .expect("external trigger descriptor should exist");
    assert_eq!(
        descriptor.status,
        ExternalTriggerStatus::Active,
        "case={case}: trigger survives completion"
    );
    let result = runtime
        .deliver_callback(
            &capability.external_trigger_id,
            CallbackDeliveryPayload {
                body: Some(MessageBody::Text {
                    text: "late callback".into(),
                }),
                content_type: Some("text/plain".into()),
                correlation_id: None,
                causation_id: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        result.disposition,
        CallbackIngressDisposition::Triggered,
        "case={case}: late callback still triggers"
    );

    // case=reset_revokes_and_creates: resetting the default ingress revokes
    // the old trigger and creates a new active one with a fresh token.
    let case = "reset_revokes_and_creates";
    let first = runtime
        .ensure_default_external_ingress(CallbackDeliveryMode::WakeHint)
        .await
        .unwrap();
    assert!(
        first.trigger_url.contains("/callbacks/wake/"),
        "case={case}: wake callback url expected"
    );
    let second = runtime.reset_external_trigger().await.unwrap();
    assert_ne!(
        first.external_trigger_id, second.external_trigger_id,
        "case={case}: reset must rotate the trigger"
    );
    assert_eq!(
        second.status,
        ExternalTriggerStatus::Active,
        "case={case}: replacement stays active"
    );
    assert!(
        second.trigger_url.contains("/callbacks/wake/"),
        "case={case}: replacement wake callback url expected"
    );
    let descriptors = runtime.latest_external_triggers().await.unwrap();
    assert!(
        descriptors.iter().any(|r| {
            r.external_trigger_id == first.external_trigger_id
                && r.status == ExternalTriggerStatus::Revoked
        }),
        "case={case}: old trigger revoked"
    );
    assert!(
        descriptors.iter().any(|r| {
            r.external_trigger_id == second.external_trigger_id
                && r.status == ExternalTriggerStatus::Active
                && r.token.is_some()
        }),
        "case={case}: new trigger active with token"
    );
}

#[tokio::test]
async fn default_external_ingress_ignores_legacy_active_trigger_without_url() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    // The SQLite upgrade checkpoint, not a file import, owns this historical row.
    write_original_v81_work_wait_fixture(dir.path(), &[], &[], &AgentState::new("default"));
    let mut connection =
        rusqlite::Connection::open(dir.path().join(".holon/state/runtime.sqlite")).unwrap();
    let tx = connection.transaction().unwrap();
    let now = Utc::now();
    let legacy_trigger_id = "legacy-missing-url-trigger".to_string();
    crate::runtime_db::repositories::upsert_external_trigger_tx(
        &tx,
        &ExternalTriggerRecord {
            external_trigger_id: legacy_trigger_id.clone(),
            target_agent_id: "default".into(),
            scope: ExternalTriggerScope::Agent,
            delivery_mode: CallbackDeliveryMode::WakeHint,
            token: None,
            token_hash: "legacy-token-hash".into(),
            status: ExternalTriggerStatus::Active,
            created_at: now,
            revoked_at: None,
            last_delivered_at: None,
            delivery_count: 0,
        },
    )
    .unwrap();
    tx.commit().unwrap();
    drop(connection);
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

    let capability = runtime
        .ensure_default_external_ingress(CallbackDeliveryMode::WakeHint)
        .await
        .unwrap();

    assert_ne!(capability.external_trigger_id, legacy_trigger_id);
    assert_eq!(capability.status, ExternalTriggerStatus::Active);
    assert!(capability.trigger_url.contains("/callbacks/wake/"));
    let descriptors = runtime.latest_external_triggers().await.unwrap();
    assert!(descriptors.iter().any(|record| {
        record.external_trigger_id == legacy_trigger_id
            && record.status == ExternalTriggerStatus::Revoked
            && record.token.is_none()
    }));
    assert!(descriptors.iter().any(|record| {
        record.external_trigger_id == capability.external_trigger_id
            && record.status == ExternalTriggerStatus::Active
            && record.token.is_some()
    }));
}

#[tokio::test]
async fn needs_input_work_items_wait_for_operator_without_work_signal() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let storage = AppStorage::new_for_test(dir.path()).unwrap();
    super::register_recovered_agent_fixture(&storage, "default");
    let mut queued =
        WorkItemRecord::new("default", "waiting planning candidate", WorkItemState::Open);
    queued.plan_status = WorkItemPlanStatus::NeedsInput;
    storage.append_work_item(&queued).unwrap();

    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("tick done")),
        "default".into(),
        context_config(),
    )
    .unwrap();

    // case=queued_needs_input: a queued needs_input work item is not runnable
    // and must not emit queued_available.
    let closure = runtime.current_closure_decision().await.unwrap();
    assert_eq!(closure.outcome, ClosureOutcome::Completed);
    assert_eq!(closure.waiting_reason, None);
    assert!(closure.work_signal.is_none());
    let emitted = runtime.maybe_emit_pending_system_tick(None).await.unwrap();
    assert!(
        !emitted,
        "queued needs_input work item should not emit queued_available"
    );

    // case=current_needs_input: a focused needs_input work item waits for
    // operator input without producing a work signal or auto-resume tick.
    let active = runtime
        .create_work_item(
            "choose implementation direction".into(),
            Some(WorkItemPlanStatus::NeedsInput),
            None,
            Vec::new(),
        )
        .await
        .unwrap();
    let active_id = active.id.clone();
    runtime.pick_work_item(active_id.clone()).await.unwrap();

    let closure = runtime.current_closure_decision().await.unwrap();
    assert_eq!(closure.outcome, ClosureOutcome::Waiting);
    assert_eq!(
        closure.waiting_reason,
        Some(WaitingReason::AwaitingOperatorInput)
    );
    assert!(closure.work_signal.is_none());
    assert!(closure
        .evidence
        .iter()
        .any(|item| item == "awaiting_operator_input_signal"));
    let emitted = runtime.maybe_emit_pending_system_tick(None).await.unwrap();
    assert!(
        !emitted,
        "needs_input current work item must not auto-resume through work_queue"
    );
}

#[tokio::test]
async fn queued_notification_keeps_working_memory_unfocused_before_pick() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let storage = AppStorage::new_for_test(dir.path()).unwrap();
    super::register_recovered_agent_fixture(&storage, "default");
    let queued = WorkItemRecord::new("default", "queued runtime cleanup", WorkItemState::Open);
    storage.append_work_item(&queued).unwrap();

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
    let runtime_task = tokio::spawn(runtime.clone().run());

    runtime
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
                text: "wrap up current work".into(),
            },
        ))
        .await
        .unwrap();

    tokio::time::sleep(std::time::Duration::from_millis(500)).await;

    let state = runtime.agent_state().await.unwrap();
    assert!(state.current_work_item_id.is_none());
    assert!(state
        .working_memory
        .current_working_memory
        .current_work_item_id
        .is_none());
    assert!(state
        .working_memory
        .active_episode_builder
        .as_ref()
        .and_then(|builder| builder.current_work_item_id.as_deref())
        .is_none());

    runtime_task.abort();
}

#[tokio::test]
async fn editing_current_work_item_description_does_not_release_focus() {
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

    let work = runtime
        .create_work_item("wait for dependency".into(), None, None, Vec::new())
        .await
        .unwrap();
    runtime.pick_work_item(work.id.clone()).await.unwrap();

    let blocked = runtime
        .update_work_item_fields(
            work.id.clone(),
            None,
            None,
            None,
            None,
            Some(Some("blocked on review".into())),
        )
        .await
        .unwrap();

    assert_eq!(blocked.readiness(), WorkItemReadiness::Runnable);
    let state = runtime.agent_state().await.unwrap();
    assert_eq!(
        state.current_work_item_id.as_deref(),
        Some(work.id.as_str())
    );
    let events = runtime.storage().read_recent_events(10).unwrap();
    assert!(!events.iter().any(|event| {
        event.kind == "work_item_focus_released"
            && event.data["reason"] == "work_item_blocked"
            && event.data["work_item_id"].as_str() == Some(work.id.as_str())
    }));

    let unblocked = runtime
        .update_work_item_fields(work.id.clone(), None, None, None, None, Some(None))
        .await
        .unwrap();

    assert_eq!(unblocked.readiness(), WorkItemReadiness::Runnable);
    let state = runtime.agent_state().await.unwrap();
    assert_eq!(
        state.current_work_item_id.as_deref(),
        Some(work.id.as_str())
    );
}

async fn commit_prepared_wait_for(runtime: &RuntimeHandle, result: &crate::tool::ToolResult) {
    let prepared = result
        .runtime_state
        .prepared_wait_for
        .as_ref()
        .expect("WaitFor should prepare canonical settlement");
    let mut mutation = runtime.begin_mutation().await.unwrap();
    let commit = mutation
        .commit_wait_transition(
            crate::ids::audit_event_id(),
            prepared.command.clone(),
            prepared.execution_protocol.clone(),
            prepared.expected_task.clone(),
        )
        .await
        .unwrap();
    drop(mutation);
    runtime.apply_transition_commit(commit).await;
}

#[tokio::test]
async fn wait_for_tool_result_keeps_blocked_focus_current() {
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

    let work = runtime
        .create_work_item("block through tool".into(), None, None, Vec::new())
        .await
        .unwrap();
    runtime.pick_work_item(work.id.clone()).await.unwrap();

    let registry = crate::tool::ToolRegistry::new(runtime.workspace_root());
    let (result, _) = registry
        .execute(
            &runtime,
            "default",
            &AuthorityClass::OperatorInstruction,
            &crate::tool::ToolCall {
                id: "block".into(),
                name: "WaitFor".into(),
                input: serde_json::json!({
                    "wake": "external",
                    "delivery": "silent",
                    "resource": "github:holon-run/holon#1446",
                    "reason": "blocked through tool result"
                }),
            },
        )
        .await
        .unwrap();

    commit_prepared_wait_for(&runtime, &result).await;
    let payload = result.envelope.result.unwrap();
    assert_eq!(payload["work_item"]["readiness"].as_str(), Some("blocked"));
    assert_eq!(payload["work_item"]["is_current"].as_bool(), Some(true));
    assert_eq!(payload["work_item"]["focus"].as_str(), Some("current"));
    let state = runtime.agent_state().await.unwrap();
    assert_eq!(
        state.current_work_item_id.as_deref(),
        Some(work.id.as_str())
    );
    assert!(state.current_turn_work_item_id.is_none());
    let events = runtime.storage().read_recent_events(10).unwrap();
    assert!(events.iter().any(|event| {
        event.kind == "work_item_turn_binding_released"
            && event.data["reason"] == "work_item_waiting"
            && event.data["work_item_id"].as_str() == Some(work.id.as_str())
    }));
}

async fn wait_for_owner_resolution_follows_execution_binding_then_focus_then_turn() {
    // Each scenario needs a fresh runtime because WaitFor owner resolution
    // reads durable agent state that earlier scenarios would contaminate.
    // case=lifecycle_owner: no work item binding and no focus -> the wait is
    // owned by the agent lifecycle.
    {
        let case = "lifecycle_owner";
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
        let _scheduled = start_work_tool_execution_fixture(
            &runtime,
            "message-lifecycle",
            "turn-lifecycle",
            None,
            true,
        )
        .await;
        assert!(
            runtime
                .agent_state()
                .await
                .unwrap()
                .current_work_item_id
                .is_none(),
            "case={case}: no work item focus expected"
        );

        let registry = crate::tool::ToolRegistry::new(runtime.workspace_root());
        let (result, _) = registry
            .execute(
                &runtime,
                "default",
                &AuthorityClass::OperatorInstruction,
                &crate::tool::ToolCall {
                    id: "lifecycle-wait".into(),
                    name: "WaitFor".into(),
                    input: serde_json::json!({
                        "wake": "external",
                        "delivery": "silent",
                        "resource": "github:holon-run/holon#2449",
                        "reason": "lifecycle-owned wait"
                    }),
                },
            )
            .await
            .unwrap();

        commit_prepared_wait_for(&runtime, &result).await;
        let payload = result.envelope.result.unwrap();
        assert_eq!(
            payload["scope"].as_str(),
            Some("agent"),
            "case={case}: scope"
        );
        assert_eq!(
            payload["owner"]["kind"].as_str(),
            Some("agent_lifecycle"),
            "case={case}: owner kind"
        );
        assert_eq!(
            payload["owner"]["agent_id"].as_str(),
            Some("default"),
            "case={case}: owner agent"
        );
        assert!(
            payload.get("work_item_id").is_none(),
            "case={case}: no work_item_id expected"
        );
        let active = runtime
            .storage()
            .raw_active_wait_conditions_for_agent("default")
            .unwrap();
        assert_eq!(active.len(), 1, "case={case}: one active wait");
        assert!(
            active[0].work_item_id.is_none(),
            "case={case}: wait must not bind a work item"
        );
    }

    // case=current_focus_fallback: a focused but not execution-owned work
    // item adopts the wait through current focus.
    {
        let case = "current_focus_fallback";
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
        let work = runtime
            .create_work_item(
                "focused but not execution owner".into(),
                None,
                None,
                Vec::new(),
            )
            .await
            .unwrap();
        runtime.pick_work_item(work.id.clone()).await.unwrap();
        let _scheduled = start_work_tool_execution_fixture(
            &runtime,
            "message-lifecycle",
            "turn-lifecycle",
            None,
            true,
        )
        .await;
        assert!(
            runtime
                .agent_state()
                .await
                .unwrap()
                .current_execution_binding
                .unwrap()
                .work_item_id
                .is_none(),
            "case={case}: execution binding must not own a work item"
        );

        let registry = crate::tool::ToolRegistry::new(runtime.workspace_root());
        let (result, _) = registry
            .execute(
                &runtime,
                "default",
                &AuthorityClass::OperatorInstruction,
                &crate::tool::ToolCall {
                    id: "lifecycle-wait".into(),
                    name: "WaitFor".into(),
                    input: serde_json::json!({
                        "wake": "external",
                        "delivery": "silent",
                        "resource": "github:holon-run/holon#2449",
                        "reason": "lifecycle-owned wait"
                    }),
                },
            )
            .await
            .unwrap();

        commit_prepared_wait_for(&runtime, &result).await;
        let payload = result.envelope.result.unwrap();
        assert_eq!(
            payload["scope"].as_str(),
            Some("work_item"),
            "case={case}: scope"
        );
        assert_eq!(
            payload["owner"]["kind"].as_str(),
            Some("work_item"),
            "case={case}: owner kind"
        );
        assert_eq!(
            payload["owner"]["work_item_id"].as_str(),
            Some(work.id.as_str()),
            "case={case}: owner work item"
        );
        assert_eq!(
            payload["work_item_id"].as_str(),
            Some(work.id.as_str()),
            "case={case}: payload work item"
        );
        let active = runtime
            .storage()
            .raw_active_wait_conditions_for_agent("default")
            .unwrap();
        assert_eq!(active.len(), 1, "case={case}: one active wait");
        assert_eq!(
            active[0].work_item_id.as_deref(),
            Some(work.id.as_str()),
            "case={case}: wait binds focused work item"
        );
        assert_eq!(
            runtime.agent_state().await.unwrap().current_work_item_id,
            Some(work.id),
            "case={case}: focus preserved"
        );
    }

    // case=bound_turn_work_item: an explicitly bound turn work item adopts
    // the wait without durable focus or blocker state.
    {
        let case = "bound_turn_work_item";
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

        let work = runtime
            .create_work_item("bound turn wait".into(), None, None, Vec::new())
            .await
            .unwrap();
        let _scheduled = start_work_tool_execution_fixture(
            &runtime,
            "message-bound-turn-wait",
            "turn-bound-turn-wait",
            Some(&work.id),
            false,
        )
        .await;
        let state = runtime.agent_state().await.unwrap();
        assert!(
            state.current_work_item_id.is_none(),
            "case={case}: no durable focus expected"
        );
        assert_eq!(
            state.current_turn_work_item_id.as_deref(),
            Some(work.id.as_str()),
            "case={case}: turn binding expected"
        );

        let registry = crate::tool::ToolRegistry::new(runtime.workspace_root());
        let (result, _) = registry
            .execute(
                &runtime,
                "default",
                &AuthorityClass::OperatorInstruction,
                &crate::tool::ToolCall {
                    id: "bound-turn-wait".into(),
                    name: "WaitFor".into(),
                    input: serde_json::json!({
                        "wake": "external",
                        "delivery": "silent",
                        "resource": "github:holon-run/holon#bound-turn",
                        "reason": "wait from explicitly bound turn"
                    }),
                },
            )
            .await
            .unwrap();

        commit_prepared_wait_for(&runtime, &result).await;
        let payload = result.envelope.result.unwrap();
        assert_eq!(
            payload["scope"].as_str(),
            Some("work_item"),
            "case={case}: scope"
        );
        assert_eq!(
            payload["work_item_id"].as_str(),
            Some(work.id.as_str()),
            "case={case}: payload work item"
        );
        let waits = runtime
            .storage()
            .active_wait_conditions_for_agent("default")
            .unwrap();
        assert_eq!(waits.len(), 1, "case={case}: one active wait");
        assert_eq!(
            waits[0].work_item_id.as_deref(),
            Some(work.id.as_str()),
            "case={case}: wait binds turn work item"
        );
        assert_eq!(
            waits[0].waiting_for, "wait from explicitly bound turn",
            "case={case}: waiting_for memo"
        );
        let updated = runtime.latest_work_item(&work.id).await.unwrap().unwrap();
        assert!(
            updated.blocked_by.is_none(),
            "case={case}: no blocker expected"
        );
        assert!(
            updated.blocked_by_wait_id.is_none(),
            "case={case}: no blocker wait id expected"
        );
        let state = runtime.agent_state().await.unwrap();
        assert!(
            state.current_work_item_id.is_none(),
            "case={case}: durable focus must stay unset"
        );
        assert!(
            state.current_turn_work_item_id.is_none(),
            "case={case}: turn binding cleared after commit"
        );
    }
}

#[tokio::test]
async fn needs_input_current_work_item_keeps_focus_until_operator_wait() {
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

    let work = runtime
        .create_work_item("ask operator".into(), None, None, Vec::new())
        .await
        .unwrap();
    runtime.pick_work_item(work.id.clone()).await.unwrap();

    let waiting = runtime
        .update_work_item_fields(
            work.id.clone(),
            None,
            Some(WorkItemPlanStatus::NeedsInput),
            None,
            None,
            None,
        )
        .await
        .unwrap();

    assert_eq!(waiting.readiness(), WorkItemReadiness::WaitingForOperator);
    let state = runtime.agent_state().await.unwrap();
    assert_eq!(
        state.current_work_item_id.as_deref(),
        Some(work.id.as_str())
    );
    assert_eq!(
        state.current_turn_work_item_id.as_deref(),
        Some(work.id.as_str())
    );
    let events = runtime.storage().read_recent_events(10).unwrap();
    assert!(!events.iter().any(|event| {
        event.kind == "work_item_focus_released"
            && event.data["work_item_id"].as_str() == Some(work.id.as_str())
    }));
}

#[tokio::test]
async fn operator_input_wait_releases_execution_focus() {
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

    let work = runtime
        .create_work_item("wait for operator".into(), None, None, Vec::new())
        .await
        .unwrap();
    runtime.pick_work_item(work.id.clone()).await.unwrap();
    runtime
        .register_wait_for(
            "default",
            Some(work.id.clone()),
            WaitForWakeKind::OperatorInput,
            None,
            "operator decision".into(),
            None,
        )
        .await
        .unwrap();

    let state = runtime.agent_state().await.unwrap();
    assert!(state.current_work_item_id.is_none());
    assert!(state.current_turn_work_item_id.is_none());
    let projection = runtime.storage().work_queue_prompt_projection().unwrap();
    assert!(projection.current.is_none());
    assert!(projection
        .waiting_for_operator
        .iter()
        .any(|item| item.work_item.id == work.id));
    let events = runtime.storage().read_recent_events(10).unwrap();
    assert!(events.iter().any(|event| {
        event.kind == "work_item_focus_released"
            && event.data["reason"] == "operator_input_wait"
            && event.data["work_item_id"].as_str() == Some(work.id.as_str())
            && event.data["readiness"].as_str() == Some("waiting_for_operator")
    }));
    assert!(events.iter().any(|event| {
        event.kind == "work_item_written"
            && event.data["action"] == "wait_for_blocked"
            && event.data["work_item_id"].as_str() == Some(work.id.as_str())
            && event.data["readiness"].as_str() == Some("waiting_for_operator")
    }));
}

#[tokio::test]
async fn pick_blocked_work_item_reports_inspection_focus() {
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

    let work = runtime
        .create_work_item("inspect blocker".into(), None, None, Vec::new())
        .await
        .unwrap();
    runtime
        .register_wait_for(
            "default",
            Some(work.id.clone()),
            WaitForWakeKind::External,
            Some("test:inspect-blocker".into()),
            "blocked on external signal".into(),
            None,
        )
        .await
        .unwrap();

    let picked = runtime
        .pick_work_item_with_reason(work.id.clone(), Some("inspect blocker details".into()))
        .await
        .unwrap();

    assert_eq!(
        picked.current_work_item.readiness(),
        WorkItemReadiness::Runnable
    );
    assert_eq!(
        picked.transition.current_readiness,
        WorkItemReadiness::Blocked
    );
    assert_eq!(picked.transition.current_focus_mode, "inspection");
    assert!(!picked.transition.blocker_cleared);
    assert!(picked.transition.warnings.is_empty());
    let state = runtime.agent_state().await.unwrap();
    assert_eq!(
        state.current_work_item_id.as_deref(),
        Some(work.id.as_str())
    );

    runtime
        .update_work_item_fields(
            work.id.clone(),
            None,
            None,
            None,
            Some(vec![crate::types::TodoItem {
                text: "inspect blocker evidence".into(),
                state: crate::types::TodoItemState::InProgress,
            }]),
            None,
        )
        .await
        .unwrap();
    let state = runtime.agent_state().await.unwrap();
    assert_eq!(
        state.current_work_item_id.as_deref(),
        Some(work.id.as_str())
    );
}

#[tokio::test]
async fn pick_blocked_work_item_with_clear_blocker_resumes_runnable_focus() {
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

    let work = runtime
        .create_work_item("resume cleared blocker".into(), None, None, Vec::new())
        .await
        .unwrap();
    runtime.pick_work_item(work.id.clone()).await.unwrap();
    let wait = runtime
        .register_wait_for(
            "default",
            Some(work.id.clone()),
            WaitForWakeKind::External,
            Some("github:holon-run/holon#1684".into()),
            "blocked on old external wait".into(),
            Some(60_000),
        )
        .await
        .unwrap();
    assert_eq!(
        wait.work_item.as_ref().unwrap().readiness(),
        WorkItemReadiness::Runnable
    );

    let picked = runtime
        .pick_work_item_with_reason_and_clear_blocker(
            work.id.clone(),
            Some("external wait has been inspected and is resolved".into()),
            true,
        )
        .await
        .unwrap();

    assert_eq!(
        picked.current_work_item.readiness(),
        WorkItemReadiness::Runnable
    );
    assert!(picked.current_work_item.blocked_by.is_none());
    assert!(picked.current_work_item.recheck_at.is_none());
    assert!(picked.current_work_item.recheck_consumed_at.is_none());
    assert_eq!(
        picked.transition.current_readiness,
        WorkItemReadiness::Runnable
    );
    assert_eq!(picked.transition.current_focus_mode, "runnable");
    assert!(picked.transition.blocker_cleared);
    assert!(picked
        .transition
        .cancelled_wait_condition_ids
        .contains(&wait.condition.id));
    assert!(runtime
        .storage()
        .active_wait_conditions_for_work_item("default", &work.id)
        .unwrap()
        .is_empty());
    let execution = runtime
        .inner
        .runtime_db
        .transitions()
        .load_execution_protocol_state_if_initialized("default")
        .unwrap()
        .expect("execution protocol remains initialized");
    let execution_work = execution
        .work_items
        .get(&work.id)
        .expect("clear blocker retains WorkItem execution state");
    assert_eq!(
        execution_work.source_revision,
        picked.current_work_item.revision
    );
    assert!(matches!(
        execution_work.state,
        crate::domain::execution_protocol::WorkItemExecutionState::Runnable { .. }
    ));
}

#[tokio::test]
async fn pick_from_runnable_current_yields_and_complete_resumes_caller() {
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

    let current = runtime
        .create_work_item("current runnable".into(), None, None, Vec::new())
        .await
        .unwrap();
    let next = runtime
        .create_work_item("next runnable".into(), None, None, Vec::new())
        .await
        .unwrap();
    runtime.pick_work_item(current.id.clone()).await.unwrap();

    let picked = runtime
        .pick_work_item_with_reason(next.id.clone(), None)
        .await
        .unwrap();

    assert_eq!(
        picked.transition.previous_work_item_id,
        Some(current.id.clone())
    );
    assert_eq!(
        picked.transition.previous_readiness,
        Some(WorkItemReadiness::Runnable)
    );
    assert_eq!(picked.transition.switch_kind, "yield_current");
    assert!(picked.transition.warnings.is_empty());
    let created = picked
        .continuation_created
        .as_ref()
        .expect("continuation frame should be created");
    assert_eq!(created.suspended_work_item_id.as_str(), current.id.as_str());
    assert_eq!(created.active_work_item_id.as_str(), next.id.as_str());
    let frames = runtime.storage().latest_work_item_continuations().unwrap();
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].state, WorkItemContinuationState::Active);

    let projection = runtime.storage().work_queue_prompt_projection().unwrap();
    let yielded = projection
        .yielded
        .iter()
        .find(|item| item.work_item.id == current.id)
        .expect("current should be yielded after picking next");
    assert_eq!(
        yielded.scheduling_state,
        WorkItemSchedulingState::YieldedToWorkItem
    );
    assert_eq!(yielded.readiness, WorkItemReadiness::Yielded);
    assert!(!projection
        .queued_runnable
        .iter()
        .any(|item| item.work_item.id == current.id));
    assert!(!projection
        .blocked
        .iter()
        .any(|item| item.work_item.id == current.id));
    let registry = crate::tool::ToolRegistry::new(runtime.workspace_root());
    let (yielded_result, _) = registry
        .execute(
            &runtime,
            "default",
            &AuthorityClass::OperatorInstruction,
            &crate::tool::ToolCall {
                id: "yielded".into(),
                name: "ListWorkItems".into(),
                input: serde_json::json!({"filter": "yielded"}),
            },
        )
        .await
        .unwrap();
    let yielded_payload = yielded_result.envelope.result.unwrap();
    assert_eq!(yielded_payload["total_matching"].as_u64(), Some(1));
    assert_eq!(
        yielded_payload["work_items"][0]["id"].as_str(),
        Some(current.id.as_str())
    );
    assert_eq!(
        yielded_payload["work_items"][0]["focus"].as_str(),
        Some("yielded")
    );
    assert_eq!(
        yielded_payload["work_items"][0]["readiness"].as_str(),
        Some("yielded")
    );

    let completing = runtime
        .complete_work_item_with_continuation(next.id.clone(), Vec::new())
        .await
        .unwrap();
    assert_eq!(completing.work_item.state, WorkItemState::Completing);
    assert!(completing.continuation_resumed.is_none());
    let promotion = finalize_completion_with_report(&runtime, &next.id, "next completed").await;
    let resumed = promotion
        .continuation_resumed
        .expect("completion finalization should resume direct caller");
    assert_eq!(resumed.suspended_work_item_id.as_str(), current.id.as_str());
    assert_eq!(resumed.active_work_item_id.as_str(), next.id.as_str());
    let state = runtime.agent_state().await.unwrap();
    assert_eq!(
        state.current_work_item_id.as_deref(),
        Some(current.id.as_str())
    );
    assert_eq!(
        state.current_turn_work_item_id.as_deref(),
        Some(current.id.as_str())
    );
    let frames = runtime.storage().latest_work_item_continuations().unwrap();
    assert_eq!(frames[0].state, WorkItemContinuationState::Resumed);
    let events = wait_for_audit_events(
        &runtime,
        20,
        |events| {
            events.iter().any(|event| {
                event.kind == "work_item_continuation_scheduler_evidence"
                    && event.data["reason"].as_str() == Some("continuation_resumed")
                    && event.data["work_item_id"].as_str() == Some(current.id.as_str())
            })
        },
        "work item continuation scheduler evidence event",
    )
    .await;
    assert!(events.iter().any(|event| {
        event.kind == "work_item_continuation_scheduler_evidence"
            && event.data["reason"].as_str() == Some("continuation_resumed")
            && event.data["work_item_id"].as_str() == Some(current.id.as_str())
    }));
    let continuation_events: Vec<_> = events
        .iter()
        .filter(|event| event.kind.starts_with("work_item_continuation_"))
        .collect();
    assert!(continuation_events
        .iter()
        .any(|event| event.data["continuation"]["frame_id"].as_str()
            == Some(created.frame_id.as_str())));
    assert!(continuation_events
        .iter()
        .any(|event| event.data["continuation"]["frame_id"].as_str()
            == Some(resumed.frame_id.as_str())));
    assert!(continuation_events
        .iter()
        .all(|event| event.data.get("frame").is_none()));
}

#[tokio::test]
async fn work_item_continuation_stack_resumes_nested_callers() {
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

    let track = runtime
        .create_work_item("track".into(), None, None, Vec::new())
        .await
        .unwrap();
    let issue = runtime
        .create_work_item("issue".into(), None, None, Vec::new())
        .await
        .unwrap();
    let review = runtime
        .create_work_item("review".into(), None, None, Vec::new())
        .await
        .unwrap();

    runtime.pick_work_item(track.id.clone()).await.unwrap();
    runtime.pick_work_item(issue.id.clone()).await.unwrap();
    runtime.pick_work_item(review.id.clone()).await.unwrap();

    let active = runtime
        .storage()
        .latest_active_work_item_continuations_for_agent("default")
        .unwrap();
    assert_eq!(active.len(), 2);

    runtime
        .complete_work_item_with_continuation(review.id.clone(), Vec::new())
        .await
        .unwrap();
    finalize_completion_with_report(&runtime, &review.id, "review completed").await;
    let state = runtime.agent_state().await.unwrap();
    assert_eq!(
        state.current_work_item_id.as_deref(),
        Some(issue.id.as_str())
    );
    let active = runtime
        .storage()
        .latest_active_work_item_continuations_for_agent("default")
        .unwrap();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].suspended_work_item_id, track.id);
    assert_eq!(active[0].active_work_item_id, issue.id);

    runtime
        .complete_work_item_with_continuation(issue.id.clone(), Vec::new())
        .await
        .unwrap();
    finalize_completion_with_report(&runtime, &issue.id, "issue completed").await;
    let state = runtime.agent_state().await.unwrap();
    assert_eq!(
        state.current_work_item_id.as_deref(),
        Some(track.id.as_str())
    );
}

#[tokio::test]
async fn explicit_pick_of_yielded_work_item_resolves_frame_without_new_yield() {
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

    let current = runtime
        .create_work_item("current runnable".into(), None, None, Vec::new())
        .await
        .unwrap();
    let next = runtime
        .create_work_item("next runnable".into(), None, None, Vec::new())
        .await
        .unwrap();
    runtime.pick_work_item(current.id.clone()).await.unwrap();
    runtime.pick_work_item(next.id.clone()).await.unwrap();

    let picked = runtime
        .pick_work_item_with_reason(current.id.clone(), None)
        .await
        .unwrap();
    assert_eq!(picked.transition.switch_kind, "explicit_yield_return");
    assert!(picked.continuation_created.is_none());
    assert!(picked.continuation_resolved.is_some());
    let state = runtime.agent_state().await.unwrap();
    assert_eq!(
        state.current_work_item_id.as_deref(),
        Some(current.id.as_str())
    );
    assert!(runtime
        .storage()
        .latest_active_work_item_continuation_for_suspended("default", &current.id)
        .unwrap()
        .is_none());
    let frames = runtime.storage().latest_work_item_continuations().unwrap();
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].state, WorkItemContinuationState::Resumed);
    let execution = runtime
        .inner
        .runtime_db
        .transitions()
        .load_execution_protocol_state_if_initialized("default")
        .unwrap()
        .unwrap();
    assert!(matches!(
        execution.work_items[&current.id].state,
        crate::domain::execution_protocol::WorkItemExecutionState::Runnable { .. }
    ));

    runtime.pick_work_item(next.id.clone()).await.unwrap();
    let execution = runtime
        .inner
        .runtime_db
        .transitions()
        .load_execution_protocol_state_if_initialized("default")
        .unwrap()
        .unwrap();
    assert!(matches!(
        &execution.work_items[&current.id].state,
        crate::domain::execution_protocol::WorkItemExecutionState::Paused { reason, .. }
            if reason == &format!("yielded_to:{}", next.id)
    ));
}

#[tokio::test]
async fn pick_clear_blocker_resumes_yielded_parent_with_retained_operator_wait() {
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

    let parent = runtime
        .create_work_item("yielded parent".into(), None, None, Vec::new())
        .await
        .unwrap();
    let child = runtime
        .create_work_item("active child".into(), None, None, Vec::new())
        .await
        .unwrap();
    runtime.pick_work_item(parent.id.clone()).await.unwrap();
    runtime.pick_work_item(child.id.clone()).await.unwrap();
    let wait = runtime
        .register_wait_for(
            "default",
            Some(parent.id.clone()),
            WaitForWakeKind::OperatorInput,
            None,
            "waiting for the product decision".into(),
            Some(60_000),
        )
        .await
        .unwrap();
    assert_eq!(
        wait.work_item.as_ref().unwrap().readiness(),
        WorkItemReadiness::Runnable
    );
    let execution_before = runtime
        .inner
        .runtime_db
        .transitions()
        .load_execution_protocol_state_if_initialized("default")
        .unwrap()
        .expect("execution protocol initialized");
    let paused_before = execution_before
        .work_items
        .get(&parent.id)
        .cloned()
        .expect("yielded parent keeps canonical execution state");
    assert!(matches!(
        &paused_before.state,
        crate::domain::execution_protocol::WorkItemExecutionState::Paused { reason, .. }
            if reason == &format!("yielded_to:{}", child.id)
    ));

    let picked = runtime
        .pick_work_item_with_reason_and_clear_blocker(
            parent.id.clone(),
            Some("operator approved continuing the yielded work".into()),
            true,
        )
        .await
        .unwrap();

    assert_eq!(
        picked.current_work_item.readiness(),
        WorkItemReadiness::Runnable
    );
    assert!(picked.current_work_item.blocked_by.is_none());
    assert!(picked.current_work_item.recheck_at.is_none());
    assert!(picked.transition.blocker_cleared);
    assert_eq!(picked.transition.switch_kind, "explicit_yield_return");
    assert!(picked
        .transition
        .cancelled_wait_condition_ids
        .contains(&wait.condition.id));
    let state = runtime.agent_state().await.unwrap();
    assert_eq!(
        state.current_work_item_id.as_deref(),
        Some(parent.id.as_str())
    );
    assert!(runtime
        .storage()
        .active_wait_conditions_for_work_item("default", &parent.id)
        .unwrap()
        .is_empty());
    assert!(runtime
        .storage()
        .latest_active_work_item_continuation_for_suspended("default", &parent.id)
        .unwrap()
        .is_none());
    let frames = runtime.storage().latest_work_item_continuations().unwrap();
    assert!(frames.iter().any(|frame| {
        frame.suspended_work_item_id == parent.id
            && frame.state == WorkItemContinuationState::Resumed
    }));
    let execution = runtime
        .inner
        .runtime_db
        .transitions()
        .load_execution_protocol_state_if_initialized("default")
        .unwrap()
        .expect("execution protocol remains initialized");
    let execution_parent = execution
        .work_items
        .get(&parent.id)
        .expect("resumed parent keeps canonical execution state");
    assert_eq!(
        execution_parent.source_revision,
        picked.current_work_item.revision
    );
    let crate::domain::execution_protocol::WorkItemExecutionState::Paused {
        generation: paused_generation,
        ..
    } = paused_before.state
    else {
        panic!("yielded parent must start paused");
    };
    assert!(matches!(
        &execution_parent.state,
        crate::domain::execution_protocol::WorkItemExecutionState::Runnable { generation, .. }
            if *generation == paused_generation + 1
    ));
    assert_eq!(
        execution_parent.source_revision, paused_before.source_revision,
        "cancelling an explicit wait must not rewrite an unchanged WorkItem"
    );

    // The resumed state survives persistence reload.
    let restarted = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("done")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let execution_reloaded = restarted
        .inner
        .runtime_db
        .transitions()
        .load_execution_protocol_state_if_initialized("default")
        .unwrap()
        .expect("execution protocol survives restart");
    assert_eq!(
        execution_reloaded.work_items.get(&parent.id),
        Some(execution_parent)
    );
    assert!(restarted
        .storage()
        .latest_active_work_item_continuation_for_suspended("default", &parent.id)
        .unwrap()
        .is_none());

    // Re-picking the resumed parent is an ordinary same-item pick: no new
    // continuation frame and no duplicate canonical generation advance.
    let repick = restarted
        .pick_work_item_with_reason(parent.id.clone(), None)
        .await
        .unwrap();
    assert_eq!(repick.transition.switch_kind, "same_work_item");
    assert!(repick.continuation_created.is_none());
    assert!(repick.continuation_resolved.is_none());
    let execution_repick = restarted
        .inner
        .runtime_db
        .transitions()
        .load_execution_protocol_state_if_initialized("default")
        .unwrap()
        .unwrap();
    assert_eq!(
        execution_repick.work_items.get(&parent.id),
        Some(execution_parent)
    );
}

#[tokio::test]
async fn explicit_pick_unwinds_nested_continuations_and_canonical_parents() {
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

    let parent = runtime
        .create_work_item("parent".into(), None, None, Vec::new())
        .await
        .unwrap();
    let child = runtime
        .create_work_item("child".into(), None, None, Vec::new())
        .await
        .unwrap();
    let leaf = runtime
        .create_work_item("leaf".into(), None, None, Vec::new())
        .await
        .unwrap();
    runtime.pick_work_item(parent.id.clone()).await.unwrap();
    runtime.pick_work_item(child.id.clone()).await.unwrap();
    runtime.pick_work_item(leaf.id.clone()).await.unwrap();

    runtime.pick_work_item(parent.id.clone()).await.unwrap();

    let active = runtime
        .storage()
        .latest_active_work_item_continuations_for_agent("default")
        .unwrap();
    assert!(active.is_empty());
    let frames = runtime.storage().latest_work_item_continuations().unwrap();
    assert_eq!(frames.len(), 2);
    assert!(frames
        .iter()
        .any(|frame| frame.suspended_work_item_id == parent.id
            && frame.state == WorkItemContinuationState::Resumed));
    assert!(frames
        .iter()
        .any(|frame| frame.suspended_work_item_id == child.id
            && frame.state == WorkItemContinuationState::Cancelled));
    let execution = runtime
        .inner
        .runtime_db
        .transitions()
        .load_execution_protocol_state_if_initialized("default")
        .unwrap()
        .unwrap();
    assert!(matches!(
        execution.work_items[&parent.id].state,
        crate::domain::execution_protocol::WorkItemExecutionState::Runnable { .. }
    ));
    assert!(matches!(
        execution.work_items[&child.id].state,
        crate::domain::execution_protocol::WorkItemExecutionState::Runnable { .. }
    ));
}

/// When `persist_state()` is called between completion preparation and the
/// canonical terminal settlement commit, the published State baseline
/// may diverge from `expected_agent_state` (captured from `guard.state` at
/// preparation time). The rebase must not bail — the committed values are
/// applied unconditionally and the DB-level OCC check catches real conflicts.
#[test]
fn rebase_completion_accepts_diverged_baseline_after_concurrent_persist() {
    let agent_id = "agent-rebase";
    let work_item_id = "work-rebase";
    let run_id = "run-rebase-1";
    let turn_id = "turn-rebase-1";

    // Expected state at completion preparation time: agent focused on the
    // work item with an active execution binding.
    let mut expected = AgentState::new(agent_id);
    expected.current_run_id = Some(run_id.to_string());
    expected.current_work_item_id = Some(work_item_id.to_string());
    expected.current_turn_work_item_id = Some(work_item_id.to_string());
    expected.current_execution_binding = Some(WorkItemExecutionBinding {
        activation_id: None,
        admission_provenance: None,
        source_message_id: "msg-1".to_string(),
        turn_id: turn_id.to_string(),
        owner: None,
        work_item_id: Some(work_item_id.to_string()),
        claimed_work_revision: Some(1),
    });
    expected.status = AgentStatus::AwakeRunning;

    // Committed state after completion: focus released, binding cleared.
    let mut committed = expected.clone();
    committed.current_run_id = None;
    committed.current_work_item_id = None;
    committed.current_turn_work_item_id = None;
    committed.current_execution_binding = None;
    committed.status = AgentStatus::AwakeIdle;

    // Baseline after a concurrent persist_state(): the same focus/binding
    // fields as expected (persist_state writes guard.state which wasn't
    // modified in these fields), but pending_wake_hint is now set.
    let mut baseline = expected.clone();
    baseline.pending_wake_hint = Some(PendingWakeHint {
        reason: "ci_callback".to_string(),
        description: None,
        source: None,
        scope: None,
        external_trigger_id: None,
        resource: None,
        body: None,
        content_type: None,
        correlation_id: None,
        causation_id: None,
        created_at: Utc::now(),
    });

    let record = WorkItemRecord::new(agent_id, "test", WorkItemState::Completed);
    let brief = BriefRecord::new(
        agent_id,
        BriefKind::Result,
        "done",
        Some("msg-1".to_string()),
        None,
    );
    let prepared = PreparedWorkItemCompletion {
        settlement: WorkItemCompletionSettlement::BoundExecution,
        record,
        brief,
        expected_execution_protocol_state: None,
        legacy_work_item_execution: None,
        expected_agent_state: expected,
        committed_agent_state: committed.clone(),
        wait_conditions: Vec::new(),
        continuation_expectations: Vec::new(),
        continuations: Vec::new(),
        continuation_resumed: None,
        continuation_resumes: Default::default(),
        audit_events: Vec::new(),
        index_changes: Vec::new(),
        tool_execution: None,
        transcript_entries: Vec::new(),
        plan_preparation: None,
    };

    let rebased = crate::runtime::rebase_prepared_completion_agent_state(&prepared, &baseline)
        .expect("rebase must not bail on benign baseline divergence");

    // The committed values must be applied on top of the baseline.
    assert_eq!(rebased.status, AgentStatus::AwakeIdle);
    assert!(rebased.current_run_id.is_none());
    assert!(rebased.current_work_item_id.is_none());
    assert!(rebased.current_turn_work_item_id.is_none());
    assert!(rebased.current_execution_binding.is_none());
    // The benign baseline change (pending_wake_hint) must be preserved.
    assert!(rebased.pending_wake_hint.is_some());
}

/// A mismatched agent id must still be rejected.
#[test]
fn rebase_completion_rejects_mismatched_agent_id() {
    let expected = AgentState::new("agent-a");
    let committed = expected.clone();
    let baseline = AgentState::new("agent-b");

    let record = WorkItemRecord::new("agent-a", "test", WorkItemState::Completed);
    let brief = BriefRecord::new(
        "agent-a",
        BriefKind::Result,
        "done",
        Some("msg-1".to_string()),
        None,
    );
    let prepared = PreparedWorkItemCompletion {
        settlement: WorkItemCompletionSettlement::BoundExecution,
        record,
        brief,
        expected_execution_protocol_state: None,
        legacy_work_item_execution: None,
        expected_agent_state: expected,
        committed_agent_state: committed,
        wait_conditions: Vec::new(),
        continuation_expectations: Vec::new(),
        continuations: Vec::new(),
        continuation_resumed: None,
        continuation_resumes: Default::default(),
        audit_events: Vec::new(),
        index_changes: Vec::new(),
        tool_execution: None,
        transcript_entries: Vec::new(),
        plan_preparation: None,
    };

    let result = crate::runtime::rebase_prepared_completion_agent_state(&prepared, &baseline);
    assert!(result.is_err(), "mismatched agent id must be rejected");
}

#[tokio::test]
async fn complete_work_item_completion_brief_binds_transcript_entry_content_source() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("unused")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let work_item = runtime
        .create_work_item(
            "bind completion brief to transcript".into(),
            None,
            None,
            Vec::new(),
        )
        .await
        .unwrap();

    let WorkItemCompletionDispatch::Prepared(prepared) = runtime
        .prepare_work_item_completion_with_report(
            work_item.id.clone(),
            WorkItemCompletionAuthority::Control,
            "All acceptance criteria verified.".into(),
            Vec::new(),
            Some(1),
            Some(1),
            Some("turn-complete-1".into()),
            Some("msg-complete-1".into()),
            Some("transcript-round-1".into()),
            Some("tool-complete-1".into()),
            "same_assistant_round_preceding_text",
            Vec::new(),
        )
        .await
        .unwrap()
    else {
        panic!("expected prepared completion dispatch");
    };

    assert_eq!(
        prepared.brief.finalizes_assistant_round_id.as_deref(),
        Some("transcript-round-1")
    );
    assert_eq!(
        prepared.brief.content_source,
        crate::types::BriefContentSource::TranscriptEntry {
            entry_id: "transcript-round-1".into(),
            relation: crate::types::BriefContentSourceRelation::Finalizes,
        }
    );
}

#[path = "work_result_phase_tests.rs"]
mod work_result_phase_tests;
