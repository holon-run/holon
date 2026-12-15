use super::*;
use chrono::Duration;
use holon_domain::SlimAgentRuntimeDto;

fn test_operator_prompt(text: &str, work_item_id: Option<String>) -> MessageEnvelope {
    let mut message = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: Some("control".into()),
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text { text: text.into() },
    )
    .with_admission(
        MessageDeliverySurface::HttpControlPrompt,
        AdmissionContext::ControlAuthenticated,
    );
    message.work_item_id = work_item_id;
    message
}

fn new_isolated_runtime(
    dir: &tempfile::TempDir,
    workspace: &tempfile::TempDir,
    provider: Arc<dyn AgentProvider>,
) -> RuntimeHandle {
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        provider,
        "default".into(),
        ContextConfig {
            prompt_budget_estimated_tokens: 65536,
            compaction_trigger_estimated_tokens: 65536,
            turn_projection_budget_ratio: 1.0,
            ..context_config()
        },
    )
    .unwrap();
    isolate_test_user_home(&runtime);
    runtime
}

async fn seed_prior_brief(
    runtime: &RuntimeHandle,
    created_at: DateTime<Utc>,
    body: &str,
) -> BriefRecord {
    let mut brief = BriefRecord::new("default", BriefKind::Result, body, None, None);
    brief.created_at = created_at;
    runtime.persist_brief(&brief).await.unwrap();
    assert_eq!(
        runtime.agent_state().await.unwrap().last_brief_at,
        Some(created_at)
    );
    brief
}

async fn assert_last_brief_at_projections(
    runtime: &RuntimeHandle,
    expected: Option<DateTime<Utc>>,
) {
    let state = runtime.agent_state().await.unwrap();
    assert_eq!(state.last_brief_at, expected);
    let durable = runtime
        .inner
        .runtime_db
        .agent_states()
        .latest("default")
        .unwrap()
        .expect("durable agent state must exist");
    assert_eq!(durable.last_brief_at, expected);
    let projection = match runtime.lightweight_agent_state_projection().await {
        Ok(projection) => projection,
        Err(error) if error.is::<crate::runtime_db::RuntimeDbRetryableError>() => {
            let _ = runtime.capture_work_query_snapshot().await;
            runtime.lightweight_agent_state_projection().await.unwrap()
        }
        Err(error) => panic!("unexpected lightweight projection error: {error:#}"),
    };
    assert_eq!(projection.agent.last_brief_at, expected);
    // `src/tail.rs` projects conversation `runtime_status.last_brief_at` from
    // the compact `SlimAgentRuntimeDto` wire view of `AgentState`.
    let compact = SlimAgentRuntimeDto::from(&projection.agent);
    assert_eq!(compact.last_brief_at, expected);
}

async fn assert_reopened_last_brief_at(
    dir: &tempfile::TempDir,
    workspace: &tempfile::TempDir,
    expected: Option<DateTime<Utc>>,
) {
    let reopened = new_isolated_runtime(dir, workspace, Arc::new(StubProvider::new("unused")));
    assert_last_brief_at_projections(&reopened, expected).await;
}

struct PreparedFinalWaitFixture {
    message: MessageEnvelope,
    work_item: Option<WorkItemRecord>,
    tool_execution: ToolExecutionRecord,
    brief: BriefRecord,
    transition: turn::TurnTerminalTransition,
    task_result: Option<MessageEnvelope>,
}

async fn prepare_final_wait_fixture(
    runtime: &RuntimeHandle,
    with_work_item: bool,
    ready_task: bool,
    brief_created_at: DateTime<Utc>,
) -> PreparedFinalWaitFixture {
    let work_item = if with_work_item {
        let work_item = runtime
            .create_work_item("bound wait owner".into(), None, None, Vec::new())
            .await
            .unwrap();
        runtime.pick_work_item(work_item.id.clone()).await.unwrap();
        Some(work_item)
    } else {
        None
    };

    let message = runtime
        .enqueue(test_operator_prompt(
            "deliver final wait brief",
            work_item.as_ref().map(|item| item.id.clone()),
        ))
        .await
        .unwrap();
    let scheduled = match scheduler_executor::SchedulerDecisionExecutor::new(runtime)
        .poll()
        .await
        .unwrap()
    {
        scheduler_executor::RunLoopPoll::Message(scheduled) => scheduled,
        _ => panic!("operator message must be claimed"),
    };
    assert_eq!(scheduled.message.id, message.id);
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

    let task_result = if ready_task {
        let task_id = "task-final-wait-ready";
        let parent_turn_id = runtime
            .agent_state()
            .await
            .unwrap()
            .current_turn_id
            .expect("dispatched turn should have canonical turn_id");
        mark_blocking_task(runtime, task_id).await;
        let mut task_result = MessageEnvelope::new(
            "default",
            MessageKind::TaskResult,
            MessageOrigin::Task {
                task_id: task_id.into(),
            },
            AuthorityClass::RuntimeInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "ready task output".into(),
            },
        )
        .with_admission(
            MessageDeliverySurface::TaskRejoin,
            AdmissionContext::RuntimeOwned,
        );
        task_result.task_id = Some(task_id.into());
        commit_wait_dependency(runtime, &task_result, &parent_turn_id).await;
        Some(task_result)
    } else {
        None
    };

    let registry = crate::tool::ToolRegistry::new(runtime.workspace_root());
    let (mut result, mut tool_execution) = registry
        .execute(
            runtime,
            "default",
            &AuthorityClass::OperatorInstruction,
            &crate::tool::ToolCall {
                id: "wait-final-call".into(),
                name: "WaitFor".into(),
                input: serde_json::json!({
                    "wake": if ready_task { "task_result" } else { "external" },
                    "delivery": "silent",
                    "resource": if ready_task {
                        "task-final-wait-ready"
                    } else {
                        "github:holon-run/holon#3860"
                    },
                    "reason": "wait after final report",
                }),
            },
        )
        .await
        .unwrap();
    let state = runtime.agent_state().await.unwrap();
    tool_execution.turn_index = state.turn_index;
    tool_execution.turn_id = state.current_turn_id.clone();

    let mut prepared = result
        .runtime_state
        .prepared_wait_for
        .take()
        .expect("WaitFor should prepare canonical settlement");
    prepared.delivery = crate::tool::tools::wait_for::WaitForDeliveryArg::Final;
    prepared.brief_publication_scope = Some(WaitForBriefPublicationScope {
        existing_brief_ids: Vec::new(),
    });
    prepared.tool_execution = Some(tool_execution.clone());
    let mut brief = brief::make_result("default", &message, "Final wait report body.");
    brief.created_at = brief_created_at;
    brief.turn_id = state.current_turn_id.clone();
    brief.turn_index = Some(state.turn_index);
    brief.work_item_id = work_item.as_ref().map(|item| item.id.clone());
    brief.finalizes_assistant_round_id = Some("assistant-round-wait-final".into());
    prepared.brief = Some(brief.clone());

    let terminal = TurnTerminalRecord {
        turn_id: state.current_turn_id.clone().unwrap(),
        turn_index: state.turn_index,
        kind: TurnTerminalKind::Completed,
        reason: None,
        last_assistant_message: Some(brief.text.clone()),
        no_brief_reason: None,
        checkpoint: None,
        completed_at: Utc::now(),
        duration_ms: 1,
    };
    let mut turn_record = runtime.build_turn_record(&terminal).await.unwrap();
    turn_record.produced_brief_ids.push(brief.id.clone());
    turn_record
        .waiting_condition_ids
        .push(prepared.registration.condition.id.clone());
    turn_record
        .tool_execution_ids
        .push(tool_execution.id.clone());
    turn_record.terminal = Some(crate::types::TurnTerminalSummary::from_terminal(&terminal));

    let transition = turn::TurnTerminalTransition {
        terminal,
        turn_record,
        prepared_work_item_completion: None,
        prepared_wait_for: Some(prepared),
        provider_recovery_message: None,
        terminal_tool_executions: Vec::new(),
    };

    PreparedFinalWaitFixture {
        message,
        work_item,
        tool_execution,
        brief,
        transition,
        task_result,
    }
}

fn processed_queue_entry(message: &MessageEnvelope) -> QueueEntryRecord {
    QueueEntryRecord {
        message_id: message.id.clone(),
        agent_id: message.agent_id.clone(),
        priority: message.priority.clone(),
        status: QueueEntryStatus::Processed,
        created_at: message.created_at,
        updated_at: Utc::now(),
    }
}

async fn wait_until_message_settled(
    runtime: &RuntimeHandle,
    runtime_task: &mut tokio::task::JoinHandle<Result<()>>,
    message_id: &str,
) -> QueueEntryRecord {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            if let Some(entry) = runtime
                .inner
                .runtime_db
                .queue_entries()
                .latest(message_id)
                .unwrap()
            {
                if matches!(
                    entry.status,
                    QueueEntryStatus::Processed
                        | QueueEntryStatus::Aborted
                        | QueueEntryStatus::Interrupted
                ) && runtime
                    .agent_state()
                    .await
                    .unwrap()
                    .current_run_id
                    .is_none()
                {
                    return entry;
                }
            }
            if runtime_task.is_finished() {
                panic!(
                    "runtime exited before settling {message_id}: {:#}",
                    runtime_task
                        .await
                        .expect("runtime task join")
                        .expect_err("runtime exited unexpectedly")
                );
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("timed out waiting for message settlement")
}

#[tokio::test]
async fn wait_for_final_advances_last_brief_at_atomically_across_work_item_and_baseline_cases() {
    let cases = [
        (false, false, false), // no WorkItem, empty initial last_brief_at, regular wait
        (true, true, false),   // bound WorkItem, earlier initial last_brief_at, regular wait
        (false, true, true),   // no WorkItem, earlier initial last_brief_at, ready task_result wait
        (true, false, true), // bound WorkItem, empty initial last_brief_at, ready task_result wait
    ];

    for (with_work_item, seed_earlier, ready_task) in cases {
        let dir = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        let runtime = new_isolated_runtime(&dir, &workspace, Arc::new(StubProvider::new("unused")));
        let base = Utc::now();
        let initial_last_brief_at = if seed_earlier {
            let earlier = base - Duration::seconds(120);
            seed_prior_brief(&runtime, earlier, "prior brief").await;
            Some(earlier)
        } else {
            None
        };
        let brief_created_at = base - Duration::seconds(15);

        let fixture =
            prepare_final_wait_fixture(&runtime, with_work_item, ready_task, brief_created_at)
                .await;
        if !with_work_item && !ready_task {
            assert!(
                fixture
                    .transition
                    .prepared_wait_for
                    .as_ref()
                    .unwrap()
                    .command
                    .agent_state
                    .is_none(),
                "agent-scope non-task wait should have no other agent_state delta"
            );
        }

        // Preparation alone must not advance last_brief_at in memory or storage.
        assert_eq!(
            runtime.agent_state().await.unwrap().last_brief_at,
            initial_last_brief_at
        );
        assert_eq!(
            runtime
                .inner
                .runtime_db
                .agent_states()
                .latest("default")
                .unwrap()
                .unwrap()
                .last_brief_at,
            initial_last_brief_at
        );

        let disposition = runtime
            .commit_queue_terminal_settlement_resilient(
                processed_queue_entry(&fixture.message),
                Vec::new(),
                &fixture.transition,
                None,
                Vec::new(),
                Vec::new(),
                1,
            )
            .await
            .unwrap();
        assert_eq!(disposition, TerminalSettlementDisposition::Intended);

        let briefs = runtime.storage().read_recent_briefs(10).unwrap();
        let matching_briefs: Vec<_> = briefs
            .iter()
            .filter(|brief| brief.id == fixture.brief.id)
            .collect();
        assert_eq!(matching_briefs.len(), 1);
        assert_eq!(matching_briefs[0].kind, BriefKind::Result);
        assert_eq!(matching_briefs[0].created_at, brief_created_at);

        let wait_id = &fixture.transition.turn_record.waiting_condition_ids[0];
        let wait = runtime
            .storage()
            .latest_wait_conditions_for_agent("default")
            .unwrap()
            .into_iter()
            .find(|condition| &condition.id == wait_id)
            .expect("wait condition should commit atomically");
        if ready_task {
            assert_eq!(wait.status, WaitConditionStatus::Triggered);
            assert_eq!(
                wait.trigger_message_id.as_deref(),
                Some(fixture.task_result.as_ref().unwrap().id.as_str())
            );
        } else {
            assert_eq!(wait.status, WaitConditionStatus::Active);
        }

        let tool_exec = runtime
            .storage()
            .read_recent_tool_executions(10)
            .unwrap()
            .into_iter()
            .find(|record| record.id == fixture.tool_execution.id)
            .expect("WaitFor tool execution should commit atomically");
        assert_eq!(tool_exec.status, ToolExecutionStatus::Success);

        let turn = runtime
            .storage()
            .read_turn_by_id(&fixture.transition.terminal.turn_id)
            .unwrap()
            .expect("turn should commit atomically");
        assert_eq!(
            turn.terminal.as_ref().map(|t| t.kind.clone()),
            Some(TurnTerminalKind::Completed)
        );
        assert_eq!(turn.produced_brief_ids, vec![fixture.brief.id.clone()]);
        assert_eq!(
            runtime
                .inner
                .runtime_db
                .queue_entries()
                .latest(&fixture.message.id)
                .unwrap()
                .unwrap()
                .status,
            QueueEntryStatus::Processed
        );

        assert_last_brief_at_projections(&runtime, Some(brief_created_at)).await;
        drop(runtime);
        assert_reopened_last_brief_at(&dir, &workspace, Some(brief_created_at)).await;
    }
}

enum LiveWaitForFinalTarget {
    Timer(String),
    External,
    ReadyTask(String),
}

struct LiveWaitForFinalProvider {
    target: LiveWaitForFinalTarget,
    calls: std::sync::atomic::AtomicUsize,
    round1_reached: tokio::sync::Notify,
    round1_release: tokio::sync::Notify,
    pause_before_round1: bool,
}

#[async_trait::async_trait]
impl AgentProvider for LiveWaitForFinalProvider {
    async fn complete_turn(&self, _request: ProviderTurnRequest) -> Result<ProviderTurnResponse> {
        let round = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let wait_input = match &self.target {
            LiveWaitForFinalTarget::Timer(timer_id) => serde_json::json!({
                "wake": "timer",
                "resource": timer_id,
                "reason": "wait for next daily timer",
                "delivery": "final",
            }),
            LiveWaitForFinalTarget::External => serde_json::json!({
                "wake": "external",
                "resource": "github:holon-run/holon#3860",
                "reason": "wait for external update",
                "delivery": "final",
            }),
            LiveWaitForFinalTarget::ReadyTask(task_id) => serde_json::json!({
                "wake": "task_result",
                "resource": task_id,
                "reason": "wait for ready task result",
                "delivery": "final",
            }),
        };
        let blocks = match round {
            0 => vec![ModelBlock::ToolUse {
                id: "wait-deferred-final".into(),
                name: "WaitFor".into(),
                input: wait_input,
                kind: crate::provider::ModelToolCallKind::Function,
                provider_data: None,
            }],
            1 => {
                if self.pause_before_round1 {
                    self.round1_reached.notify_one();
                    self.round1_release.notified().await;
                }
                vec![ModelBlock::Text {
                    text: "Follow-up final report before waiting.".into(),
                }]
            }
            _ => panic!("unexpected live WaitFor(final) provider round {round}"),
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
async fn wait_for_final_live_turn_paths_advance_last_brief_at_and_survive_reopen() {
    for (case_kind, with_work_item) in [("timer", false), ("external", true), ("ready_task", false)]
    {
        let dir = tempdir().unwrap();
        let workspace = tempdir().unwrap();

        let (target, ready_task_id) = match case_kind {
            "timer" => {
                let seed =
                    new_isolated_runtime(&dir, &workspace, Arc::new(StubProvider::new("unused")));
                let timer = seed
                    .schedule_timer(600_000, None, Some("daily scheduled check".into()))
                    .await
                    .unwrap();
                (LiveWaitForFinalTarget::Timer(timer.id), None)
            }
            "external" => (LiveWaitForFinalTarget::External, None),
            "ready_task" => {
                let task_id = "task-live-final-ready".to_string();
                (
                    LiveWaitForFinalTarget::ReadyTask(task_id.clone()),
                    Some(task_id),
                )
            }
            _ => unreachable!(),
        };

        let provider = Arc::new(LiveWaitForFinalProvider {
            target,
            calls: Default::default(),
            round1_reached: Default::default(),
            round1_release: Default::default(),
            pause_before_round1: ready_task_id.is_some(),
        });
        let runtime = new_isolated_runtime(&dir, &workspace, provider.clone());

        let earlier = Utc::now() - Duration::seconds(180);
        let prior = seed_prior_brief(&runtime, earlier, "previous round brief").await;
        if let Some(task_id) = ready_task_id.as_deref() {
            mark_blocking_task(&runtime, task_id).await;
        }
        let prior_brief_ids: std::collections::BTreeSet<String> = runtime
            .storage()
            .read_recent_briefs(10)
            .unwrap()
            .into_iter()
            .map(|brief| brief.id)
            .collect();
        assert!(prior_brief_ids.contains(&prior.id));

        let work_item_id = if with_work_item {
            let wi = runtime
                .create_work_item("live wait owner".into(), None, None, Vec::new())
                .await
                .unwrap();
            Some(wi.id)
        } else {
            None
        };

        let message = runtime
            .enqueue(test_operator_prompt("run scheduled check", work_item_id))
            .await
            .unwrap();
        let entry = if let Some(task_id) = ready_task_id.as_deref() {
            // Drive exactly this single turn so the follow-up TaskResult turn
            // does not emit a second Brief before we assert the WaitFor(final) boundary.
            let scheduled = match scheduler_executor::SchedulerDecisionExecutor::new(&runtime)
                .poll()
                .await
                .unwrap()
            {
                scheduler_executor::RunLoopPoll::Message(scheduled) => scheduled,
                _ => panic!("operator prompt should be claimed"),
            };
            let runtime_for_turn = runtime.clone();
            let message_for_finish = scheduled.message.clone();
            let original_run_id = scheduled
                .running_state
                .current_run_id
                .clone()
                .expect("scheduled turn should carry current_run_id");
            let turn_task = tokio::spawn(async move {
                let processing_started = std::time::Instant::now();
                let processing_result = runtime_for_turn
                    .process_message_with_plan_deferred(
                        scheduled.message,
                        scheduled.dispatch_plan,
                        &scheduled.scheduler_decision,
                    )
                    .await;
                let settlement = runtime_for_turn
                    .finish_scheduled_message_processing(
                        &message_for_finish,
                        &original_run_id,
                        processing_started,
                        processing_result,
                    )
                    .await;
                drop(scheduled.run_completion);
                settlement
            });

            tokio::time::timeout(
                std::time::Duration::from_secs(10),
                provider.round1_reached.notified(),
            )
            .await
            .expect("provider should reach WaitFor(final) report round");
            let current_turn_id = runtime
                .agent_state()
                .await
                .unwrap()
                .current_turn_id
                .expect("in-flight turn should have canonical turn_id");
            let mut task_result = MessageEnvelope::new(
                "default",
                MessageKind::TaskResult,
                MessageOrigin::Task {
                    task_id: task_id.into(),
                },
                AuthorityClass::RuntimeInstruction,
                Priority::Normal,
                MessageBody::Text {
                    text: "ready task result for live turn".into(),
                },
            )
            .with_admission(
                MessageDeliverySurface::TaskRejoin,
                AdmissionContext::RuntimeOwned,
            );
            task_result.task_id = Some(task_id.into());
            commit_wait_dependency(&runtime, &task_result, &current_turn_id).await;
            provider.round1_release.notify_one();

            turn_task.await.unwrap().unwrap();
            runtime
                .inner
                .runtime_db
                .queue_entries()
                .latest(&message.id)
                .unwrap()
                .expect("queue entry should exist after settlement")
        } else {
            let mut runtime_task = tokio::spawn(runtime.clone().run());
            let entry = wait_until_message_settled(&runtime, &mut runtime_task, &message.id).await;
            runtime_task.abort();
            let _ = runtime_task.await;
            entry
        };

        assert_eq!(entry.status, QueueEntryStatus::Processed);
        let briefs: Vec<_> = runtime
            .storage()
            .read_recent_briefs(10)
            .unwrap()
            .into_iter()
            .filter(|brief| !prior_brief_ids.contains(&brief.id))
            .collect();
        assert_eq!(briefs.len(), 1);
        assert_eq!(briefs[0].kind, BriefKind::Result);
        let expected_at = briefs[0].created_at;
        assert!(expected_at > earlier);

        assert_last_brief_at_projections(&runtime, Some(expected_at)).await;
        drop(runtime);
        assert_reopened_last_brief_at(&dir, &workspace, Some(expected_at)).await;
    }
}

#[tokio::test]
async fn wait_for_final_preserves_newer_or_equal_last_brief_at_and_ignores_retry_wall_clock() {
    // 1. Newer delivery committed after prepare must not regress last_brief_at.
    {
        let dir = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        let runtime = new_isolated_runtime(&dir, &workspace, Arc::new(StubProvider::new("unused")));
        let base = Utc::now();
        let t_prepared = base - Duration::seconds(60);
        let t_newer = base - Duration::seconds(10);

        let fixture = prepare_final_wait_fixture(&runtime, true, false, t_prepared).await;
        seed_prior_brief(&runtime, t_newer, "concurrent newer delivery").await;

        let disposition = runtime
            .commit_queue_terminal_settlement_resilient(
                processed_queue_entry(&fixture.message),
                Vec::new(),
                &fixture.transition,
                None,
                Vec::new(),
                Vec::new(),
                1,
            )
            .await
            .unwrap();
        assert_eq!(disposition, TerminalSettlementDisposition::Intended);
        assert_last_brief_at_projections(&runtime, Some(t_newer)).await;
        drop(runtime);
        assert_reopened_last_brief_at(&dir, &workspace, Some(t_newer)).await;
    }

    // 2. Equal timestamp committed after prepare stays exact without regression.
    {
        let dir = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        let runtime = new_isolated_runtime(&dir, &workspace, Arc::new(StubProvider::new("unused")));
        let t_equal = Utc::now() - Duration::seconds(30);

        let fixture = prepare_final_wait_fixture(&runtime, false, false, t_equal).await;
        seed_prior_brief(&runtime, t_equal, "concurrent equal-timestamp delivery").await;

        let disposition = runtime
            .commit_queue_terminal_settlement_resilient(
                processed_queue_entry(&fixture.message),
                Vec::new(),
                &fixture.transition,
                None,
                Vec::new(),
                Vec::new(),
                1,
            )
            .await
            .unwrap();
        assert_eq!(disposition, TerminalSettlementDisposition::Intended);
        assert_last_brief_at_projections(&runtime, Some(t_equal)).await;
        drop(runtime);
        assert_reopened_last_brief_at(&dir, &workspace, Some(t_equal)).await;
    }

    // 3. Retry after busy rollback and duplicate confirmation after lost commit ack
    //    both preserve the exact original brief.created_at (never retry wall clock)
    //    and never produce duplicate briefs or brief_created audit events.
    for fault in [
        TransitionFaultPoint::TerminalBeginBusy,
        TransitionFaultPoint::TerminalCommitAckLost,
    ] {
        let dir = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        let runtime = new_isolated_runtime(&dir, &workspace, Arc::new(StubProvider::new("unused")));
        let t_brief = Utc::now() - Duration::seconds(45);

        let fixture = prepare_final_wait_fixture(&runtime, false, false, t_brief).await;
        runtime.inject_next_terminal_transition_fault(fault);

        let disposition = runtime
            .commit_queue_terminal_settlement_resilient(
                processed_queue_entry(&fixture.message),
                Vec::new(),
                &fixture.transition,
                None,
                Vec::new(),
                Vec::new(),
                1,
            )
            .await
            .unwrap();
        assert_eq!(disposition, TerminalSettlementDisposition::Intended);

        let briefs = runtime.storage().read_recent_briefs(10).unwrap();
        assert_eq!(briefs.len(), 1);
        assert_eq!(briefs[0].id, fixture.brief.id);
        let brief_created_events = runtime
            .storage()
            .read_recent_events(64)
            .unwrap()
            .into_iter()
            .filter(|event| {
                event.kind == "brief_created"
                    && event.data["brief_id"].as_str() == Some(fixture.brief.id.as_str())
            })
            .count();
        assert_eq!(brief_created_events, 1);

        assert_last_brief_at_projections(&runtime, Some(t_brief)).await;
        drop(runtime);
        assert_reopened_last_brief_at(&dir, &workspace, Some(t_brief)).await;
    }
}

struct CancelledTimerDuringWaitReportProvider {
    timer_id: String,
    calls: std::sync::atomic::AtomicUsize,
    round1_reached: tokio::sync::Notify,
    round1_release: tokio::sync::Notify,
}

#[async_trait::async_trait]
impl AgentProvider for CancelledTimerDuringWaitReportProvider {
    async fn complete_turn(&self, _request: ProviderTurnRequest) -> Result<ProviderTurnResponse> {
        let round = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let blocks = match round {
            0 => vec![ModelBlock::ToolUse {
                id: "wait-cancelled-timer".into(),
                name: "WaitFor".into(),
                input: serde_json::json!({
                    "wake": "timer",
                    "resource": self.timer_id,
                    "reason": "wait for timer that will be cancelled",
                    "delivery": "final",
                }),
                kind: crate::provider::ModelToolCallKind::Function,
                provider_data: None,
            }],
            1 => {
                self.round1_reached.notify_one();
                self.round1_release.notified().await;
                vec![ModelBlock::Text {
                    text: "Prepared report for cancelled timer.".into(),
                }]
            }
            2 => vec![ModelBlock::ToolUse {
                id: "wait-silent-after-timer-cancel".into(),
                name: "WaitFor".into(),
                input: serde_json::json!({
                    "wake": "external",
                    "resource": "github:holon-run/holon#3860-fallback",
                    "reason": "fall back to silent wait after timer cancelled",
                    "delivery": "silent",
                }),
                kind: crate::provider::ModelToolCallKind::Function,
                provider_data: None,
            }],
            _ => panic!("unexpected round {round}"),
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
async fn wait_for_final_failure_paths_do_not_advance_last_brief_at() {
    // 1. Stale WorkItem revision rolls back without partial success or advancing last_brief_at.
    {
        let dir = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        let runtime = new_isolated_runtime(&dir, &workspace, Arc::new(StubProvider::new("unused")));
        let base = Utc::now();
        let t_old = base - Duration::seconds(120);
        let prior = seed_prior_brief(&runtime, t_old, "prior brief").await;

        let fixture =
            prepare_final_wait_fixture(&runtime, true, false, base - Duration::seconds(10)).await;
        let work_item_id = fixture.work_item.as_ref().unwrap().id.clone();
        runtime
            .update_work_item_fields(
                work_item_id,
                Some("advanced revision before settlement".into()),
                None,
                None,
                None,
                None,
            )
            .await
            .unwrap();

        let error = runtime
            .commit_queue_terminal_settlement_resilient(
                processed_queue_entry(&fixture.message),
                Vec::new(),
                &fixture.transition,
                None,
                Vec::new(),
                Vec::new(),
                1,
            )
            .await
            .expect_err("stale WorkItem revision must reject atomic WaitFor settlement");
        assert!(
            error.is::<crate::runtime_db::RuntimeStateTransitionConflict>(),
            "unexpected stale-revision error: {error:#}"
        );

        let briefs = runtime.storage().read_recent_briefs(10).unwrap();
        assert_eq!(briefs.len(), 1);
        assert_eq!(briefs[0].id, prior.id);
        assert!(runtime
            .storage()
            .active_wait_conditions_for_agent("default")
            .unwrap()
            .is_empty());
        assert!(runtime
            .storage()
            .read_recent_tool_executions(10)
            .unwrap()
            .iter()
            .all(|record| record.id != fixture.tool_execution.id));
        assert_eq!(
            runtime
                .inner
                .runtime_db
                .queue_entries()
                .latest(&fixture.message.id)
                .unwrap()
                .unwrap()
                .status,
            QueueEntryStatus::Dequeued
        );
        assert!(runtime
            .storage()
            .read_turn_by_id(&fixture.transition.terminal.turn_id)
            .unwrap()
            .unwrap()
            .terminal
            .is_none());

        assert_last_brief_at_projections(&runtime, Some(t_old)).await;
        drop(runtime);
        assert_reopened_last_brief_at(&dir, &workspace, Some(t_old)).await;
    }

    // 2. Injected fault inside transaction rolls back everything including last_brief_at.
    {
        let dir = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        let runtime = new_isolated_runtime(&dir, &workspace, Arc::new(StubProvider::new("unused")));
        let base = Utc::now();
        let t_old = base - Duration::seconds(120);
        let prior = seed_prior_brief(&runtime, t_old, "prior brief").await;

        let fixture =
            prepare_final_wait_fixture(&runtime, false, false, base - Duration::seconds(10)).await;
        runtime.inject_next_terminal_transition_fault(TransitionFaultPoint::AfterCanonicalWrites);

        let error = runtime
            .commit_queue_terminal_settlement(
                processed_queue_entry(&fixture.message),
                Vec::new(),
                true,
                Some(&fixture.transition),
            )
            .await
            .expect_err("injected fault must roll back atomic WaitFor settlement");
        assert_injected_transition_fault(&error);

        let briefs = runtime.storage().read_recent_briefs(10).unwrap();
        assert_eq!(briefs.len(), 1);
        assert_eq!(briefs[0].id, prior.id);
        assert!(runtime
            .storage()
            .active_wait_conditions_for_agent("default")
            .unwrap()
            .is_empty());
        assert_last_brief_at_projections(&runtime, Some(t_old)).await;
        drop(runtime);
        assert_reopened_last_brief_at(&dir, &workspace, Some(t_old)).await;
    }

    // 3. Timer cancelled before WaitFor(final) settles produces no result brief and leaves last_brief_at unchanged.
    {
        let dir = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        let seed = new_isolated_runtime(&dir, &workspace, Arc::new(StubProvider::new("unused")));
        let timer = seed
            .schedule_timer(600_000, None, Some("cancellable timer".into()))
            .await
            .unwrap();
        drop(seed);

        let provider = Arc::new(CancelledTimerDuringWaitReportProvider {
            timer_id: timer.id.clone(),
            calls: Default::default(),
            round1_reached: Default::default(),
            round1_release: Default::default(),
        });
        let runtime = new_isolated_runtime(&dir, &workspace, provider.clone());
        let t_old = Utc::now() - Duration::seconds(120);
        let prior = seed_prior_brief(&runtime, t_old, "prior brief").await;

        let message = runtime
            .enqueue(test_operator_prompt("wait on timer", None))
            .await
            .unwrap();
        let mut runtime_task = tokio::spawn(runtime.clone().run());

        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            provider.round1_reached.notified(),
        )
        .await
        .expect("provider should reach report round");
        runtime.cancel_timer(&timer.id).await.unwrap();
        provider.round1_release.notify_one();

        let entry = wait_until_message_settled(&runtime, &mut runtime_task, &message.id).await;
        runtime_task.abort();
        let _ = runtime_task.await;

        assert_eq!(entry.status, QueueEntryStatus::Processed);
        let briefs = runtime.storage().read_recent_briefs(10).unwrap();
        assert_eq!(briefs.len(), 1);
        assert_eq!(briefs[0].id, prior.id);
        assert_last_brief_at_projections(&runtime, Some(t_old)).await;
        drop(runtime);
        assert_reopened_last_brief_at(&dir, &workspace, Some(t_old)).await;
    }
}

enum NonFinalWaitScenario {
    Silent,
    AbandonedReport,
    ContinueTurn,
}

struct NonFinalWaitProvider {
    scenario: NonFinalWaitScenario,
    calls: std::sync::atomic::AtomicUsize,
}

#[async_trait::async_trait]
impl AgentProvider for NonFinalWaitProvider {
    async fn complete_turn(&self, _request: ProviderTurnRequest) -> Result<ProviderTurnResponse> {
        let round = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let blocks = match (&self.scenario, round) {
            (NonFinalWaitScenario::Silent, 0) => vec![ModelBlock::ToolUse {
                id: "wait-silent".into(),
                name: "WaitFor".into(),
                input: serde_json::json!({
                    "wake": "external",
                    "resource": "github:holon-run/holon#3860-silent",
                    "reason": "silent wait",
                    "delivery": "silent",
                }),
                kind: crate::provider::ModelToolCallKind::Function,
                provider_data: None,
            }],
            (NonFinalWaitScenario::AbandonedReport, 0) => vec![ModelBlock::ToolUse {
                id: "wait-abandon".into(),
                name: "WaitFor".into(),
                input: serde_json::json!({
                    "wake": "external",
                    "resource": "github:holon-run/holon#3860-abandon",
                    "reason": "abandoned final report",
                    "delivery": "final",
                }),
                kind: crate::provider::ModelToolCallKind::Function,
                provider_data: None,
            }],
            (NonFinalWaitScenario::AbandonedReport, 1 | 2) => Vec::new(),
            (NonFinalWaitScenario::ContinueTurn, 0) => vec![ModelBlock::ToolUse {
                id: "wait-continue-turn".into(),
                name: "WaitFor".into(),
                input: serde_json::json!({
                    "wake": "task_result",
                    "resource": "task-immediate-continuation",
                    "reason": "already settled task result",
                    "delivery": "final",
                }),
                kind: crate::provider::ModelToolCallKind::Function,
                provider_data: None,
            }],
            (NonFinalWaitScenario::ContinueTurn, 1) => vec![ModelBlock::ToolUse {
                id: "wait-continue-turn-silent-end".into(),
                name: "WaitFor".into(),
                input: serde_json::json!({
                    "wake": "external",
                    "resource": "github:holon-run/holon#3860-continue-done",
                    "reason": "finish silently after continue_turn",
                    "delivery": "silent",
                }),
                kind: crate::provider::ModelToolCallKind::Function,
                provider_data: None,
            }],
            _ => panic!("unexpected non-final wait provider round {round}"),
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
async fn wait_for_non_final_or_aborted_attempts_leave_last_brief_at_unchanged() {
    for scenario in [
        NonFinalWaitScenario::Silent,
        NonFinalWaitScenario::AbandonedReport,
        NonFinalWaitScenario::ContinueTurn,
    ] {
        let dir = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        let is_abandoned = matches!(scenario, NonFinalWaitScenario::AbandonedReport);
        let is_continue_turn = matches!(scenario, NonFinalWaitScenario::ContinueTurn);
        let provider = Arc::new(NonFinalWaitProvider {
            scenario,
            calls: Default::default(),
        });
        let runtime = new_isolated_runtime(&dir, &workspace, provider);
        let t_old = Utc::now() - Duration::seconds(120);
        let prior = seed_prior_brief(&runtime, t_old, "prior brief").await;

        if is_continue_turn {
            mark_blocking_task(&runtime, "task-immediate-continuation").await;
            complete_immediate_wait_dependency(&runtime, false).await;
        }

        let message = runtime
            .enqueue(test_operator_prompt(
                "exercise non-final wait attempt",
                None,
            ))
            .await
            .unwrap();
        let mut runtime_task = tokio::spawn(runtime.clone().run());
        let entry = wait_until_message_settled(&runtime, &mut runtime_task, &message.id).await;
        runtime_task.abort();
        let _ = runtime_task.await;

        let result_briefs: Vec<_> = runtime
            .storage()
            .read_recent_briefs(10)
            .unwrap()
            .into_iter()
            .filter(|brief| brief.kind == BriefKind::Result)
            .collect();
        assert_eq!(result_briefs.len(), 1);
        assert_eq!(result_briefs[0].id, prior.id);

        if is_abandoned {
            assert_eq!(entry.status, QueueEntryStatus::Aborted);
            assert!(runtime
                .storage()
                .active_wait_conditions_for_agent("default")
                .unwrap()
                .is_empty());
        } else {
            assert_eq!(entry.status, QueueEntryStatus::Processed);
        }

        assert_last_brief_at_projections(&runtime, Some(t_old)).await;
        drop(runtime);
        assert_reopened_last_brief_at(&dir, &workspace, Some(t_old)).await;
    }
}
