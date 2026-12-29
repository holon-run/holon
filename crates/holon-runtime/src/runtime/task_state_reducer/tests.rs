use super::*;
use crate::{
    context::ContextConfig,
    domain::execution_protocol::{
        AdmittedFences, ExecutionAttempt, ExecutionAttemptState, ExecutionBinding, ExecutionOrigin,
        ExecutionPriority, ExecutionProtocolState, ExecutionProvenance, ExecutionSource,
        ExecutionSourceIdentity, ExecutionTrust, WorkItemExecutionRecord, WorkItemExecutionState,
    },
    provider::StubProvider,
    types::{AuthorityClass, MessageKind, MessageOrigin, Priority, WaitConditionKind, WakeSource},
};
use chrono::Utc;
use serde_json::json;
use std::sync::Arc;
use tempfile::{tempdir, TempDir};

fn task_with_kind(id: &str, status: TaskStatus, blocking: bool, kind: TaskKind) -> TaskRecord {
    TaskRecord {
        id: id.into(),
        agent_id: "default".into(),
        kind,
        status,
        created_at: Utc::now(),
        updated_at: Utc::now(),
        parent_message_id: None,
        work_item_id: None,
        summary: Some(format!("task {id}")),
        detail: blocking.then(|| json!({ "wait_policy": "blocking" })),
        recovery: None,
    }
}

fn task(id: &str, status: TaskStatus, blocking: bool) -> TaskRecord {
    task_with_kind(id, status, blocking, TaskKind::ChildAgentTask)
}

fn scheduler_blocking_task(id: &str, status: TaskStatus) -> TaskRecord {
    task_with_kind(id, status, true, TaskKind::SleepJob)
}

struct RuntimeFixture {
    runtime: RuntimeHandle,
    _dir: TempDir,
    _workspace: TempDir,
}

impl std::ops::Deref for RuntimeFixture {
    type Target = RuntimeHandle;

    fn deref(&self) -> &Self::Target {
        &self.runtime
    }
}

fn runtime() -> RuntimeFixture {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("done")),
        "default".into(),
        ContextConfig::default(),
    )
    .unwrap();
    RuntimeFixture {
        runtime,
        _dir: dir,
        _workspace: workspace,
    }
}

fn task_result_message(task_id: &str) -> MessageEnvelope {
    let mut message = MessageEnvelope::new(
        "default",
        MessageKind::TaskResult,
        MessageOrigin::Task {
            task_id: task_id.into(),
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "task finished".into(),
        },
    );
    message.task_id = Some(task_id.into());
    message
}

struct ExactTaskWaitFixture {
    runtime: RuntimeFixture,
    task: TaskRecord,
    message: MessageEnvelope,
    execution: ExecutionProtocolState,
    waits: Vec<WaitConditionRecord>,
    provenance: ExecutionAdmissionProvenance,
}

impl ExactTaskWaitFixture {
    fn new(triggered_wait: bool) -> Self {
        let runtime = runtime();
        let mut task = task_with_kind(
            "task-exact",
            TaskStatus::Completed,
            false,
            TaskKind::CommandTask,
        );
        task.work_item_id = Some("task-owner".into());
        task.detail = Some(json!({"parent_turn_id": "turn-final-wait"}));
        let mut message = task_result_message(&task.id);
        message.work_item_id = task.work_item_id.clone();
        let owner = if triggered_wait {
            "wait-owner"
        } else {
            "task-owner"
        };
        let now = Utc::now();
        let wait = WaitConditionRecord {
            id: "wait-exact".into(),
            agent_id: message.agent_id.clone(),
            work_item_id: Some(owner.into()),
            status: WaitConditionStatus::Resolved,
            kind: WaitConditionKind::Task,
            source: None,
            subject_ref: Some(task.id.clone()),
            waiting_for: "exact command completion".into(),
            wake_sources: vec![WakeSource::TaskResult {
                task_id: task.id.clone(),
            }],
            continuation: Some(json!({"delivery": "final"})),
            created_at: now,
            updated_at: now,
            expires_at: None,
            resolved_at: Some(now),
            cancelled_at: None,
            turn_id: Some("turn-final-wait".into()),
            trigger_message_id: Some(message.id.clone()),
            triggered_at: Some(now),
        };
        let mut execution = ExecutionProtocolState::empty(&message.agent_id);
        execution.work_items.insert(
            owner.into(),
            WorkItemExecutionRecord {
                source_revision: 1,
                state: WorkItemExecutionState::Runnable {
                    generation: 1,
                    recovery_ref: None,
                },
            },
        );
        execution.attempts.insert(
            "activation-exact".into(),
            ExecutionAttempt {
                input_projection: None,
                attempt_id: "activation-exact".into(),
                agent_id: message.agent_id.clone(),
                source_message_id: Some(message.id.clone()),
                source: ExecutionSource {
                    identity: if triggered_wait {
                        ExecutionSourceIdentity::TriggeredWait {
                            wait_id: wait.id.clone(),
                            trigger_message_id: message.id.clone(),
                            ingress: None,
                        }
                    } else {
                        ExecutionSourceIdentity::TaskResult {
                            task_id: task.id.clone(),
                            result_message_id: message.id.clone(),
                        }
                    },
                    generation: 1,
                },
                binding: ExecutionBinding::WorkItem {
                    work_item_id: owner.into(),
                },
                provenance: ExecutionProvenance {
                    origin: ExecutionOrigin::Task,
                    trust: ExecutionTrust::RuntimeInstruction,
                    priority: ExecutionPriority::Normal,
                    correlation_id: None,
                    causation_id: None,
                },
                admitted_fences: AdmittedFences {
                    source_revision: 1,
                    work_item_source_revision: Some(1),
                    work_item_generation: Some(1),
                    rejoin: None,
                    agent_control_revision: 1,
                    host_registry_revision: 1,
                },
                state: ExecutionAttemptState::Open,
                run_id: None,
                turn_id: None,
                recovery_of_attempt_id: None,
                terminal_outcome_id: None,
                admitted_at: now.to_rfc3339(),
                terminal_at: None,
            },
        );
        Self {
            runtime,
            task,
            message,
            execution,
            waits: vec![wait],
            provenance: ExecutionAdmissionProvenance::Canonical {
                scenario_class: if triggered_wait {
                    scheduler::EXACT_WAIT_RESUME_SCENARIO
                } else {
                    scheduler::EXACT_TASK_REJOIN_SCENARIO
                },
                activation_id: "activation-exact".into(),
            },
        }
    }

    fn has_exact_wait(&self) -> bool {
        for wait in &self.waits {
            self.runtime.storage().append_wait_condition(wait).unwrap();
        }
        self.runtime
            .runtime_db()
            .transaction(|tx| crate::runtime_db::transitions::persist_state_tx(tx, &self.execution))
            .unwrap();
        task_result_has_canonical_exact_wait(
            &self.runtime,
            &self.message,
            &self.task,
            Some(&self.provenance),
        )
        .unwrap()
    }
}

#[tokio::test]
async fn same_owner_final_wait_task_result_exempts_delivered_parent_suppression() {
    let fixture = ExactTaskWaitFixture::new(false);
    let mut delivered = BriefRecord::new(
        "default",
        BriefKind::Result,
        "Waiting for the exact command.",
        None,
        None,
    );
    delivered.turn_id = Some("turn-final-wait".into());
    fixture.runtime.storage().append_brief(&delivered).unwrap();
    let mut turn = TurnRecord::new("default", "turn-final-wait", 1);
    turn.produced_brief_ids = vec![delivered.id];
    fixture.runtime.storage().append_turn(&turn).unwrap();

    assert!(
        task_result_parent_turn_already_delivered(fixture.runtime.storage(), &fixture.task)
            .unwrap()
    );
    assert!(fixture.has_exact_wait());
    assert!(!task_result_has_canonical_exact_wait(
        &fixture.runtime,
        &fixture.message,
        &fixture.task,
        None
    )
    .unwrap());
}

#[tokio::test]
async fn cross_owner_triggered_wait_retains_exact_task_exemption() {
    assert!(ExactTaskWaitFixture::new(true).has_exact_wait());
}

#[tokio::test]
async fn canonical_task_wait_exemption_rejects_missing_replaced_and_mismatched_evidence() {
    for case in [
        "no_wait",
        "cancelled_wait",
        "unresolved_wait",
        "sibling_wait",
        "wrong_wait_kind",
        "wrong_trigger",
        "wrong_wake_task",
        "wrong_message_task",
        "wrong_message_origin",
        "wrong_message_kind",
        "wrong_message_owner",
        "wrong_task_owner",
        "wrong_task_agent",
        "missing_activation",
        "wrong_activation_message",
        "wrong_source_task",
        "wrong_source_message",
        "wrong_source_kind",
        "replacement_wait",
    ] {
        let mut fixture = ExactTaskWaitFixture::new(false);
        let attempt = fixture
            .execution
            .attempts
            .get_mut("activation-exact")
            .unwrap();
        match case {
            "no_wait" => fixture.waits.clear(),
            "cancelled_wait" => fixture.waits[0].status = WaitConditionStatus::Cancelled,
            "unresolved_wait" => fixture.waits[0].status = WaitConditionStatus::Triggered,
            "sibling_wait" => fixture.waits[0].work_item_id = Some("sibling".into()),
            "wrong_wait_kind" => fixture.waits[0].kind = WaitConditionKind::External,
            "wrong_trigger" => fixture.waits[0].trigger_message_id = Some("other".into()),
            "wrong_wake_task" => {
                fixture.waits[0].wake_sources = vec![WakeSource::TaskResult {
                    task_id: "other".into(),
                }];
            }
            "wrong_message_task" => fixture.message.task_id = Some("other".into()),
            "wrong_message_origin" => {
                fixture.message.origin = MessageOrigin::Task {
                    task_id: "other".into(),
                };
            }
            "wrong_message_kind" => fixture.message.kind = MessageKind::InternalFollowup,
            "wrong_message_owner" => fixture.message.work_item_id = Some("sibling".into()),
            "wrong_task_owner" => fixture.task.work_item_id = Some("sibling".into()),
            "wrong_task_agent" => fixture.task.agent_id = "other".into(),
            "missing_activation" => {
                fixture.provenance = ExecutionAdmissionProvenance::Canonical {
                    scenario_class: scheduler::EXACT_TASK_REJOIN_SCENARIO,
                    activation_id: "other".into(),
                };
            }
            "wrong_activation_message" => attempt.source_message_id = Some("other".into()),
            "wrong_source_task" => {
                attempt.source.identity = ExecutionSourceIdentity::TaskResult {
                    task_id: "other".into(),
                    result_message_id: fixture.message.id.clone(),
                };
            }
            "wrong_source_message" => {
                attempt.source.identity = ExecutionSourceIdentity::TaskResult {
                    task_id: fixture.task.id.clone(),
                    result_message_id: "other".into(),
                };
            }
            "wrong_source_kind" => {
                attempt.source.identity = ExecutionSourceIdentity::QueueMessage {
                    message_id: fixture.message.id.clone(),
                };
            }
            "replacement_wait" => {
                let mut replacement = fixture.waits[0].clone();
                replacement.id = "wait-replacement".into();
                replacement.status = WaitConditionStatus::Active;
                replacement.trigger_message_id = None;
                replacement.triggered_at = None;
                replacement.resolved_at = None;
                fixture.waits.push(replacement);
            }
            _ => unreachable!(),
        }
        assert!(!fixture.has_exact_wait(), "unexpected exemption: {case}");
    }
}

#[tokio::test]
async fn canonical_task_wait_trigger_cannot_be_duplicated() {
    let fixture = ExactTaskWaitFixture::new(false);
    assert!(fixture.has_exact_wait());
    let mut duplicate = fixture.waits[0].clone();
    duplicate.id = "wait-duplicate".into();
    let error = fixture
        .runtime
        .storage()
        .append_wait_condition(&duplicate)
        .unwrap_err();
    assert!(error.to_string().contains("UNIQUE constraint failed"));
}

#[tokio::test]
async fn triggered_task_wait_exemption_rejects_sibling_and_mismatched_source() {
    for case in ["sibling", "wait_id", "trigger_message"] {
        let mut fixture = ExactTaskWaitFixture::new(true);
        match case {
            "sibling" => fixture.waits[0].work_item_id = Some("sibling".into()),
            "wait_id" => fixture.waits[0].id = "other-wait".into(),
            "trigger_message" => {
                let attempt = fixture
                    .execution
                    .attempts
                    .get_mut("activation-exact")
                    .unwrap();
                attempt.source.identity = ExecutionSourceIdentity::TriggeredWait {
                    wait_id: fixture.waits[0].id.clone(),
                    trigger_message_id: "other".into(),
                    ingress: None,
                };
            }
            _ => unreachable!(),
        }
        assert!(!fixture.has_exact_wait(), "unexpected exemption: {case}");
    }
}

fn authentic_task_result_fixture_source(task: &TaskRecord) -> Result<MessageEnvelope> {
    let mut message = task_result_message(&task.id);
    message.authority_class = AuthorityClass::RuntimeInstruction;
    message.admission_context = Some(crate::types::AdmissionContext::RuntimeOwned);
    message.delivery_surface = Some(crate::types::MessageDeliverySurface::TaskRejoin);
    message.work_item_id = task.effective_work_item_id().map(ToString::to_string);
    message.metadata = Some(
        json!({"task_id":task.id,"task_kind":task.kind,"task_status":task.status,
        "task_summary":task.summary,"work_item_id":message.work_item_id}),
    );
    if let Some(detail) = task.detail.as_ref() {
        message.metadata.as_mut().unwrap()["task_detail"] = detail.clone();
    }
    if let Some(recovery) = task.recovery.as_ref() {
        message.metadata.as_mut().unwrap()["task_recovery"] = serde_json::to_value(recovery)?;
    }
    Ok(message)
}

fn dispatch_task_result_message<'a>(
    runtime: &'a RuntimeHandle,
    task: TaskRecord,
    model_reentry: bool,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + 'a>> {
    dispatch_task_result_with_source_id(runtime, task, model_reentry, None)
}

fn dispatch_task_result_with_source_id<'a>(
    runtime: &'a RuntimeHandle,
    task: TaskRecord,
    model_reentry: bool,
    source_id: Option<String>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + 'a>> {
    Box::pin(async move {
        let mut message = authentic_task_result_fixture_source(&task)?;
        if let Some(id) = source_id {
            message.id = id;
        }
        let admitted = if task.parent_message_id.as_deref() == Some(&message.id) {
            runtime
                .commit_terminal_task_result(&task, "task_completed", &message)
                .await?;
            message
        } else {
            runtime.enqueue(message).await?
        };
        let scheduler_executor::RunLoopPoll::Message(scheduled) =
            scheduler_executor::SchedulerDecisionExecutor::new(runtime)
                .poll()
                .await?
        else {
            bail!("TaskResult fixture must claim its actual queued source");
        };
        assert_eq!(scheduled.message.id, admitted.id);
        assert!(scheduled.message.message_seq.is_some_and(|seq| seq > 0));
        let scheduler_executor::ScheduledMessage {
            message,
            running_state,
            mut dispatch_plan,
            mut scheduler_decision,
            run_completion,
        } = scheduled;
        let original_run = running_state
            .current_run_id
            .as_ref()
            .expect("actual claim owns a run");
        // Keep the explicit kind/status/clocks/reentry inputs while deriving
        // every Source relationship through the real production parser.
        let mut parsed = super::super::tasks::task_from_message(&message, &task.agent_id)?;
        parsed.created_at = task.created_at;
        parsed.updated_at = task.updated_at;
        assert_eq!(parsed.id, task.id);
        assert_eq!(parsed.kind, task.kind);
        assert_eq!(parsed.status, task.status);
        dispatch_plan.task = Ok(Some(parsed));
        scheduler_decision.model_reentry = model_reentry;
        let transition = runtime
            .process_message_with_plan_deferred(message.clone(), dispatch_plan, &scheduler_decision)
            .await?;
        let key = crate::runtime_db::episode_memory::EpisodeMemoryKey {
            agent_id: message.agent_id.clone(),
            identity_incarnation: runtime.inner.identity_incarnation,
            actual_dispatch_turn_id: transition.turn_record.turn_id.clone(),
        };
        let invocation = crate::runtime_db::episode_memory::EpisodeMemoryInvocation {
            message_id: message.id.clone(),
            turn_index: transition.turn_record.turn_index,
        };
        let memory = runtime.runtime_db().transaction(|tx| {
            crate::runtime_db::dispatch_memory::load_dispatch_memory_tx(tx, &key, &invocation)
        })?;
        assert!(
            matches!(
                memory,
                Some(
                    crate::runtime_db::dispatch_memory::DispatchMemoryRecord::Started { .. }
                        | crate::runtime_db::dispatch_memory::DispatchMemoryRecord::Pending { .. }
                )
            ),
            "every reducer branch must preserve its original Start before Finish"
        );
        runtime
            .finish_scheduled_message_processing(
                &message,
                original_run,
                std::time::Instant::now(),
                Ok(transition),
            )
            .await?;
        assert!(matches!(
            runtime.runtime_db().transaction(|tx| {
                crate::runtime_db::dispatch_memory::load_dispatch_memory_tx(tx, &key, &invocation)
            })?,
            Some(crate::runtime_db::dispatch_memory::DispatchMemoryRecord::Done { .. })
        ));
        assert_eq!(
            runtime
                .runtime_db()
                .queue_entries()
                .latest(&message.id)?
                .expect("actual claim has a queue entry")
                .status,
            QueueEntryStatus::Processed,
        );
        // Keep original physical processing owned through Queue/Memory ACK.
        drop(run_completion);
        Ok(())
    })
}

fn persist_delivered_parent_fixture<'a>(
    runtime: &'a RuntimeHandle,
    mut delivered: BriefRecord,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = BriefRecord> + Send + 'a>> {
    Box::pin(async move {
        use crate::runtime_db::prepared_input_evidence::PreparedInputEvidence;
        let mut source = MessageEnvelope::new(
            "default",
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: Some("test".into()),
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "original operator request".into(),
            },
        );
        source.id = "operator-message".into();
        let mut mutation = runtime.begin_mutation().await.unwrap();
        let prepared = PreparedInputEvidence::message(
            mutation.input_evidence_scope(),
            crate::ids::audit_event_id(),
            Utc::now(),
            source,
            Vec::new(),
        )
        .unwrap();
        mutation
            .commit_prepared_evidence(prepared, None)
            .await
            .unwrap();
        let source = runtime
            .storage()
            .read_message_by_id("operator-message")
            .unwrap()
            .unwrap();
        assert!(source.message_seq.is_some_and(|seq| seq > 0));
        let mut parent = TurnRecord::new("default", "turn-parent", 1);
        parent.trigger = Some(crate::types::TurnTriggerSummary::from_message(&source));
        parent.input_message_ids = vec![source.id.clone()];
        let prepared = PreparedInputEvidence::turn(
            mutation.input_evidence_scope(),
            crate::ids::audit_event_id(),
            Utc::now(),
            parent.clone(),
        )
        .unwrap();
        mutation
            .commit_prepared_evidence(prepared, None)
            .await
            .unwrap();
        let event = crate::types::brief_created_event_for(&delivered).unwrap();
        let prepared = PreparedInputEvidence::brief_created(
            mutation.input_evidence_scope(),
            event.id.clone(),
            delivered.created_at,
            delivered.clone(),
            event,
            Vec::new(),
        )
        .unwrap();
        mutation
            .commit_prepared_evidence(prepared, None)
            .await
            .unwrap();
        parent.produced_brief_ids = vec![delivered.id.clone()];
        let prepared = PreparedInputEvidence::turn(
            mutation.input_evidence_scope(),
            crate::ids::audit_event_id(),
            Utc::now(),
            parent,
        )
        .unwrap();
        mutation
            .commit_prepared_evidence(prepared, None)
            .await
            .unwrap();
        drop(mutation);
        delivered = runtime
            .storage()
            .read_brief_by_id(&delivered.id)
            .unwrap()
            .unwrap();
        assert!(delivered.created_event_seq.is_some());
        delivered
    })
}

fn original_v81_concurrent_terminal_boundary(original: &RuntimeFixture) -> Result<RuntimeFixture> {
    use crate::runtime_db::migrations::{apply_migration, ensure_migration_table, MIGRATIONS};
    let dir = tempdir()?;
    let workspace = tempdir()?;
    let path = dir.path().join(".holon/state/runtime.sqlite");
    std::fs::create_dir_all(path.parent().unwrap())?;
    let mut connection = rusqlite::Connection::open(&path)?;
    ensure_migration_table(&connection)?;
    for migration in MIGRATIONS.iter().filter(|m| m.version <= 81) {
        apply_migration(&mut connection, migration)?;
    }
    connection.execute(
        "ATTACH DATABASE ?1 AS original_ack",
        [original
            .runtime_db()
            .path()
            .to_str()
            .context("fixture path is not UTF8")?],
    )?;
    // Copy this tiny quiescent canonical fixture into a genuine v81 DB.
    // Preserve its original events/seqs/State, without any D5 qualification.
    connection.execute_batch("PRAGMA foreign_keys=OFF;")?;
    let tables: Vec<String> = {
        let mut q=connection.prepare("SELECT name FROM pragma_table_list WHERE schema='main' AND type='table' AND name NOT LIKE 'sqlite_%' AND name NOT IN ('schema_migrations','schema_migration_baselines')")?;
        let rows = q
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        rows
    };
    for table in tables {
        anyhow::ensure!(
            table
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_'),
            "fixture table name changed"
        );
        let exists:bool=connection.query_row("SELECT EXISTS(SELECT 1 FROM original_ack.sqlite_master WHERE type='table' AND name=?1)",[&table],|r|r.get(0))?;
        if !exists {
            continue;
        }
        let columns = |db: &str| -> Result<Vec<String>> {
            let mut q = connection.prepare(&format!("PRAGMA {db}.table_info({table})"))?;
            let rows = q
                .query_map([], |r| r.get(1))?
                .collect::<rusqlite::Result<_>>()?;
            Ok(rows)
        };
        let source_columns = columns("original_ack")?;
        let columns: Vec<_> = columns("main")?
            .into_iter()
            .filter(|c| source_columns.contains(c))
            .collect();
        if columns.is_empty() {
            continue;
        }
        anyhow::ensure!(
            columns
                .iter()
                .all(|c| c.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')),
            "fixture column name changed"
        );
        let columns = columns
            .iter()
            .map(|c| format!("\"{c}\""))
            .collect::<Vec<_>>()
            .join(",");
        connection.execute(&format!("DELETE FROM {table}"), [])?;
        // v82/v84 fixed-boundary markers and post-v81 private birth sequence
        // domains did not exist in this actual v81 database. Copying them
        // would suppress migration capture or inject post-v152 sequence keys.
        let before_cutover = if table == "runtime_metadata" {
            " WHERE key NOT IN ('episode_continuity/v1/upgrade_boundary','input_evidence/v1/fixed_upgrade')"
        } else if table == "runtime_sequences" {
            " WHERE domain NOT IN ('task_birth','input_evidence_birth')"
        } else {
            ""
        };
        connection.execute(
            &format!(
                "INSERT INTO {table}({columns}) SELECT {columns} FROM original_ack.{table}{before_cutover}"
            ),
            [],
        )?;
    }
    connection.execute_batch("DETACH DATABASE original_ack;")?;
    // This is the pre-cutover concurrent old writer, not a post-D5 restore.
    connection.execute("UPDATE tasks SET payload_json=json_set(payload_json,'$.detail',json('{\"version\":2}')) WHERE task_id='task-1'",[])?;
    assert_eq!(connection.query_row("SELECT json_extract(payload_json,'$.detail.version') FROM tasks WHERE task_id='task-1'",[],|r|r.get::<_,u64>(0))?,2);
    assert_eq!(
        connection.query_row("SELECT MAX(version) FROM schema_migrations", [], |r| r
            .get::<_, u64>(0))?,
        81
    );
    assert_eq!(connection.query_row(
        "SELECT COUNT(*) FROM runtime_metadata WHERE key IN ('episode_continuity/v1/upgrade_boundary','input_evidence/v1/fixed_upgrade')",
        [],|row|row.get::<_,usize>(0))?,0);
    drop(connection);
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("done")),
        "default".into(),
        ContextConfig::default(),
    )?;
    let binding:usize=runtime.runtime_db().connection()?.query_row(
        "SELECT COUNT(*) FROM agent_episode_continuity WHERE agent_id='default' AND mode='legacy_adopted'",
        [],|row|row.get(0))?;
    assert_eq!(
        binding, 1,
        "actual v82 migration must bind the original namespace"
    );
    let boundaries:usize=runtime.runtime_db().connection()?.query_row(
        "SELECT COUNT(*) FROM runtime_metadata WHERE key IN ('episode_continuity/v1/upgrade_boundary','input_evidence/v1/fixed_upgrade')",
        [],|row|row.get(0))?;
    assert_eq!(
        boundaries, 2,
        "actual fixed upgrades must capture, not reuse future markers"
    );
    Ok(RuntimeFixture {
        runtime,
        _dir: dir,
        _workspace: workspace,
    })
}

#[tokio::test]
async fn concurrent_running_snapshot_cannot_overwrite_cancelling() {
    let runtime = runtime();
    let running = task_with_kind(
        "task-cancel-race",
        TaskStatus::Running,
        false,
        TaskKind::CommandTask,
    );
    runtime
        .persist_task_transition(&running, "task_created")
        .await
        .unwrap();
    let mut cancelling = running.clone();
    cancelling.status = TaskStatus::Cancelling;
    cancelling.updated_at += chrono::Duration::seconds(1);
    cancelling.detail = Some(json!({"cancel_requested": true, "accepts_input": false}));
    let mut late_running = running.clone();
    // The runner can construct its update after stop constructed Cancelling.
    late_running.updated_at = cancelling.updated_at + chrono::Duration::seconds(1);
    assert_eq!(
        runtime.task_record(&running.id).await.unwrap(),
        Some(running.clone())
    );
    let mut mutation = runtime.begin_mutation().await.unwrap();
    let writer = runtime.persist_task_transition(&late_running, "task_status_updated");
    tokio::pin!(writer);
    // The original owner serializes both writers; do not bypass Task ACKs.
    std::future::poll_fn(|cx| {
        assert!(std::future::Future::poll(writer.as_mut(), cx).is_pending());
        std::task::Poll::Ready(())
    })
    .await;
    let (commit, _) = mutation
        .commit_task_transition(
            crate::ids::audit_event_id(),
            crate::runtime_db::transitions::TaskTransitionCommand {
                agent_id: running.agent_id.clone(),
                expected_owner_incarnation: runtime.inner.identity_incarnation,
                task: cancelling.clone(),
                agent_deletion: None,
                task_result_settlement: None,
                queue_entry: None,
                work_items: vec![],
                expected_wait_conditions: vec![],
                wait_conditions: vec![],
                agent_state: None,
                message_evidence: vec![],
                audit_events: vec![],
                index_changes: vec![],
                notify_scheduler: false,
                commit_on_idempotent: false,
                fault: None,
            },
            Default::default(),
            true,
            None,
        )
        .await
        .unwrap();
    drop(mutation);
    runtime.apply_transition_commit(commit).await;
    assert_eq!(
        runtime.task_record(&running.id).await.unwrap(),
        Some(cancelling.clone())
    );
    let event_count = runtime.recent_events(100).await.unwrap().len();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    tokio::time::timeout_at(deadline, writer)
        .await
        .expect("runner must finish after release")
        .unwrap();

    assert_eq!(
        runtime.task_record(&running.id).await.unwrap(),
        Some(cancelling)
    );
    let output = runtime.task_output(&running.id, false, 0).await.unwrap();
    assert_eq!(output.task.status, TaskStatus::Cancelling);
    assert_eq!(
        output.retrieval_status,
        crate::types::TaskOutputRetrievalStatus::NotReady
    );
    assert_eq!(runtime.recent_events(100).await.unwrap().len(), event_count);
}

#[tokio::test]
async fn agent_message_wait_admission_conflict_accepts_terminal_first_writer() {
    let runtime = runtime();
    let wait_task = task_with_kind(
        "task-wait-admission-race",
        TaskStatus::Queued,
        false,
        TaskKind::AgentMessageWait,
    );
    runtime
        .persist_task_transition(&wait_task, "task_created")
        .await
        .unwrap();
    // Mirror the production admission payload: runtime_db's binding guard
    // compares these keys between the terminal record and the admission
    // snapshot before the terminal-conflict check.
    let task_detail = json!({
        "request_delivery_id": "delivery-race",
        "message_wait_after_delivery_rowid": 7,
        "business_completion": false,
    });
    let mut completed = wait_task.clone();
    completed.status = TaskStatus::Completed;
    completed.updated_at += chrono::Duration::seconds(1);
    completed.detail = Some(task_detail.clone());

    let queued_snapshot = wait_task.clone();
    let latest = runtime.task_record(&wait_task.id).await.unwrap();
    assert_eq!(latest, Some(queued_snapshot));
    let task_id = wait_task.id.clone();
    let mut mutation = runtime.begin_mutation().await.unwrap();
    let monitor = runtime.start_agent_message_wait_monitor(
        wait_task,
        AuthorityClass::OperatorInstruction,
        "target-agent".into(),
        "delivery-race".into(),
        7,
        task_detail,
        false,
    );
    tokio::pin!(monitor);
    // The first writer owns the mutation; admission must wait for its ACK.
    std::future::poll_fn(|cx| {
        assert!(std::future::Future::poll(monitor.as_mut(), cx).is_pending());
        std::task::Poll::Ready(())
    })
    .await;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    let (commit, _) = mutation
        .commit_task_transition(
            crate::ids::audit_event_id(),
            crate::runtime_db::transitions::TaskTransitionCommand {
                agent_id: completed.agent_id.clone(),
                expected_owner_incarnation: runtime.inner.identity_incarnation,
                task: completed.clone(),
                agent_deletion: None,
                task_result_settlement: None,
                queue_entry: None,
                work_items: vec![],
                expected_wait_conditions: vec![],
                wait_conditions: vec![],
                agent_state: None,
                message_evidence: vec![],
                audit_events: vec![],
                index_changes: vec![],
                notify_scheduler: false,
                commit_on_idempotent: false,
                fault: None,
            },
            Default::default(),
            true,
            None,
        )
        .await
        .unwrap();
    drop(mutation);
    runtime.apply_transition_commit(commit).await;
    assert_eq!(
        runtime.task_record(&task_id).await.unwrap(),
        Some(completed.clone())
    );
    let event_count = runtime.recent_events(100).await.unwrap().len();

    let admitted = tokio::time::timeout_at(deadline, monitor)
        .await
        .expect("admission must finish after release")
        .unwrap();
    assert_eq!(admitted.status, TaskStatus::Completed);
    assert_eq!(admitted, completed);
    assert_eq!(
        runtime.task_record(&task_id).await.unwrap(),
        Some(completed)
    );
    assert_eq!(runtime.recent_events(100).await.unwrap().len(), event_count);
    assert!(runtime
        .inner
        .task_handles
        .lock()
        .await
        .get(&task_id)
        .is_none());
}

#[test]
fn active_tasks_do_not_block_from_legacy_wait_policy_payloads() {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_test(dir.path()).unwrap();
    storage
        .append_task(&scheduler_blocking_task("blocking", TaskStatus::Running))
        .unwrap();
    storage
        .append_task(&task("background", TaskStatus::Running, false))
        .unwrap();

    let active = storage
        .latest_active_task_records_for_agent("default", usize::MAX)
        .unwrap();
    assert!(active.iter().any(|task| task.id == "blocking"));
    assert!(active.iter().any(|task| task.id == "background"));
    assert!(!active.iter().any(TaskRecord::is_blocking));
}

#[test]
fn active_task_projection_ignores_terminal_latest_records() {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_test(dir.path()).unwrap();
    storage
        .append_task(&task("stale", TaskStatus::Running, true))
        .unwrap();
    storage
        .append_task(&task("stale", TaskStatus::Completed, true))
        .unwrap();

    let active = storage
        .latest_active_task_records_for_agent("default", usize::MAX)
        .unwrap();
    assert!(active.is_empty());
}

#[tokio::test]
async fn non_terminal_task_updates_are_visible_without_scheduler_wait() {
    let runtime = runtime();

    runtime
        .reduce_task_status_message(scheduler_blocking_task("task-1", TaskStatus::Running))
        .await
        .unwrap();

    let active_tasks = runtime.active_tasks(10).await.unwrap();
    assert!(active_tasks.iter().any(|task| task.id == "task-1"));
    let state = runtime.agent_state().await.unwrap();
    assert_eq!(state.status, AgentStatus::AwakeIdle);
}

#[tokio::test]
async fn task_transition_preserves_active_run_id_during_turn() {
    let runtime = runtime();
    {
        let mut guard = runtime.begin_mutation().await.unwrap();
        guard.state.status = AgentStatus::AwakeRunning;
        guard.state.current_run_id = Some("run-1".into());
        guard.persist_state(&runtime.inner.storage).await.unwrap();
    }

    runtime
        .apply_task_transition(TaskTransition::new(
            &task("task-1", TaskStatus::Running, true),
            "task_status_updated",
        ))
        .await
        .unwrap();

    let state = runtime.agent_state().await.unwrap();
    assert_eq!(state.current_run_id.as_deref(), Some("run-1"));
    let active_tasks = runtime.active_tasks(10).await.unwrap();
    assert!(active_tasks.iter().any(|task| task.id == "task-1"));
}

#[tokio::test]
async fn task_transition_without_agent_state_change_preserves_preceding_owned_agent_write() {
    let runtime = runtime();
    {
        let mut guard = runtime.begin_mutation().await.unwrap();
        guard.state.status = AgentStatus::AwakeIdle;
        guard.persist_state(&runtime.inner.storage).await.unwrap();
    }
    runtime.inject_task_transition_conflicts(1);
    runtime
        .inject_task_transition_conflict_if_armed()
        .await
        .unwrap();

    runtime
        .apply_task_transition(TaskTransition::new(
            &task("task-1", TaskStatus::Running, false),
            "task_status_updated",
        ))
        .await
        .unwrap();

    assert!(runtime.task_record("task-1").await.unwrap().is_some());
    let state = runtime.agent_state().await.unwrap();
    assert_eq!(state.status, AgentStatus::AwakeIdle);
    assert_eq!(
        state
            .pending_wake_hint
            .as_ref()
            .map(|hint| hint.reason.as_str()),
        Some("test_conflict")
    );
}

#[tokio::test]
async fn task_transition_recomputes_from_latest_agent_state_after_conflict() {
    let runtime = runtime();
    {
        let mut guard = runtime.begin_mutation().await.unwrap();
        guard.state.status = AgentStatus::Booting;
        guard.persist_state(&runtime.inner.storage).await.unwrap();
    }
    runtime.inject_task_transition_conflicts(1);

    runtime
        .reduce_task_status_message(task("task-1", TaskStatus::Running, false))
        .await
        .unwrap();

    assert!(runtime.task_record("task-1").await.unwrap().is_some());
    assert_eq!(
        runtime
            .storage()
            .read_recent_events(100)
            .unwrap()
            .iter()
            .filter(|event| event.kind == "task_status_updated")
            .count(),
        1
    );
    let state = runtime.agent_state().await.unwrap();
    assert_eq!(state.status, AgentStatus::AwakeIdle);
    assert_eq!(
        state
            .pending_wake_hint
            .as_ref()
            .and_then(|hint| hint.description.as_deref()),
        Some("concurrent task transition test attempt 1")
    );
}

#[tokio::test]
async fn terminal_task_result_retry_releases_agent_lock_before_refresh() {
    let runtime = runtime();
    runtime.inject_terminal_task_transition_conflicts(1);
    let message = task_result_message("task-1");

    tokio::time::timeout(
        std::time::Duration::from_secs(2),
        runtime.commit_terminal_task_result(
            &task("task-1", TaskStatus::Completed, true),
            "task_completed",
            &message,
        ),
    )
    .await
    .expect("terminal task transition retry should not deadlock")
    .unwrap();

    assert_eq!(
        runtime
            .agent_state()
            .await
            .unwrap()
            .pending_wake_hint
            .as_ref()
            .map(|hint| hint.reason.as_str()),
        Some("test_terminal_conflict")
    );
    assert_eq!(
        runtime
            .storage()
            .read_message_by_id(&message.id)
            .unwrap()
            .map(|stored| stored.id),
        Some(message.id)
    );
}

#[tokio::test]
async fn terminal_task_result_conflict_exhaustion_keeps_publication_uncommitted() {
    let runtime = runtime();
    let mut task = task_with_kind("task-1", TaskStatus::Queued, true, TaskKind::CommandTask);
    task.detail = Some(json!({
        "wait_policy": "blocking",
        "rejoin_obligation_id": task.id,
        "rejoin_generation": 1,
    }));
    let creation = Arc::new(
        crate::runtime_db::command_task_creation::OriginalCommandTaskCreation::new(
            crate::runtime::resident_input_evidence::InputEvidenceScope {
                agent_id: task.agent_id.clone(),
                identity_incarnation: runtime.inner.identity_incarnation,
            },
            task,
        )
        .unwrap(),
    );
    runtime
        .apply_task_transition(
            TaskTransition::new(creation.task(), "task_queued")
                .with_original_command_creation(&creation),
        )
        .await
        .unwrap();
    let mut task = creation.task().clone();
    task.status = TaskStatus::Completed;
    let message = task_result_message(&task.id);
    runtime.inject_terminal_task_transition_conflicts(TASK_TRANSITION_MAX_ATTEMPTS);
    let error = runtime
        .commit_terminal_task_result(&task, "task_completed", &message)
        .await
        .unwrap_err();
    assert!(error
        .downcast_ref::<TaskTransitionRetryExhausted>()
        .is_some());
    assert_eq!(
        runtime
            .inner
            .terminal_task_transition_conflicts_remaining
            .load(Ordering::SeqCst),
        0
    );
    assert_eq!(
        runtime.task_record(&task.id).await.unwrap(),
        Some(creation.task().clone()),
        "exhaustion must leave the original queued Task unchanged"
    );
    assert!(runtime
        .storage()
        .read_message_by_id(&message.id)
        .unwrap()
        .is_none());
    assert!(runtime
        .runtime_db()
        .queue_entries()
        .latest(&message.id)
        .unwrap()
        .is_none());
    assert!(runtime
        .runtime_db()
        .task_result_settlements()
        .latest_for_message(&message.id)
        .unwrap()
        .is_none());
    runtime
        .commit_terminal_task_result(&task, "task_completed", &message)
        .await
        .unwrap();
    assert_eq!(
        runtime.task_record(&task.id).await.unwrap().unwrap().status,
        TaskStatus::Completed
    );
    assert!(runtime
        .storage()
        .read_message_by_id(&message.id)
        .unwrap()
        .is_some());
    assert!(runtime
        .runtime_db()
        .task_result_settlements()
        .latest_for_message(&message.id)
        .unwrap()
        .is_some());
}

#[tokio::test]
async fn terminal_publication_is_fenced_by_owner_incarnation() {
    use crate::runtime::tests::support::LifecycleHarness;
    use crate::types::AgentRegistryStatus::{Active, Deleted, Deleting};

    for replacement in [
        None,
        Some((Active, 2)),
        Some((Deleting, 1)),
        Some((Deleting, 2)),
        Some((Deleted, 1)),
    ] {
        let harness = LifecycleHarness::new();
        let runtime = harness.runtime();
        let work = runtime
            .create_work_item("owner fence contract".into(), None, None, Vec::new())
            .await
            .unwrap();
        let mut running = task("owner-fence", TaskStatus::Running, false);
        running.work_item_id = Some(work.id.clone());
        running.detail = Some(json!({
            "parent_turn_id": "parent-turn",
            "rejoin_obligation_id": running.id,
            "rejoin_generation": 1,
        }));
        runtime
            .persist_task_transition(&running, "task_created")
            .await
            .unwrap();
        runtime
            .register_wait_for(
                "default",
                Some(work.id),
                crate::runtime::WaitForWakeKind::TaskResult,
                Some(running.id.clone()),
                "owner fence result".into(),
                None,
            )
            .await
            .unwrap();
        let mut terminal = running.clone();
        terminal.status = TaskStatus::Completed;
        // Reach the owner fence with an authentic runtime Task result.
        let message = authentic_task_result_fixture_source(&terminal).unwrap();
        terminal.parent_message_id = Some(message.id.clone());
        let memory_before = runtime.agent_state().await.unwrap();

        let (snapshots, mut observed) = tokio::sync::mpsc::unbounded_channel();
        let (audit_events, _events) = tokio::sync::mpsc::unbounded_channel();
        let (commits, _commits) = tokio::sync::mpsc::unbounded_channel();
        *runtime.inner.task_transition_snapshot_pause.lock().unwrap() =
            Some(Arc::new(TaskTransitionSnapshotPause {
                task_id: terminal.id.clone(),
                snapshots,
                audit_events,
                commits,
            }));
        let writer = {
            let runtime = runtime.clone();
            let message = message.clone();
            tokio::spawn(async move {
                runtime
                    .commit_terminal_task_result(&terminal, "task_completed", &message)
                    .await
            })
        };
        let (_, _, release) =
            tokio::time::timeout(std::time::Duration::from_secs(10), observed.recv())
                .await
                .expect("publisher must reach the prepared snapshot")
                .unwrap();
        *runtime.inner.task_transition_snapshot_pause.lock().unwrap() = None;
        let db = &runtime.inner.runtime_db;
        let mut owner = db.agent_identities().latest("default").unwrap().unwrap();
        // Fixture the deletion/replacement boundary after the publisher's
        // snapshot. No timing sleeps or live lifecycle operations are needed.
        db.transaction(|tx| {
            // Without the original Task this is ordinary publication,
            // not the terminal cleanup permitted for a Deleting owner.
            tx.execute("DELETE FROM tasks WHERE task_id = ?1", [&running.id])?;
            if replacement.is_none() {
                tx.execute(
                    "DELETE FROM agent_identities WHERE agent_id = 'default'",
                    [],
                )?;
            }
            Ok(())
        })
        .unwrap();
        if let Some((status, incarnation)) = replacement {
            if incarnation != owner.incarnation {
                db.transaction(|tx| {
                    crate::runtime_db::projection_fixture::clear_private_projection_fixture_tx(
                        tx, "default",
                    )
                })
                .unwrap();
            }
            owner.status = status;
            owner.incarnation = incarnation;
            owner.revision += 1;
            owner.updated_at = Utc::now();
            db.agent_identities().upsert(&owner).unwrap();
        }
        let before = harness.snapshot();
        release.send(()).unwrap();
        let error = tokio::time::timeout(std::time::Duration::from_secs(10), writer)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err();
        // Original Input preparation rejects absent/replaced/deleted owners.
        // A current Deleting owner may derive a first terminal Result
        // only from an original qualified Task. Removing the canonical
        // row also removes its publication.
        let expected = if replacement == Some((Deleting, 1)) {
            "Task cleanup has no original qualified Task"
        } else {
            "original input recovery requires its current non-deleted incarnation"
        };
        assert_eq!(error.to_string(), expected, "{replacement:?}: {error:#}");
        harness.assert_unchanged(&before);
        assert_eq!(runtime.agent_state().await.unwrap(), memory_before);
        assert!(db
            .task_result_settlements()
            .latest_for_message(&message.id)
            .unwrap()
            .is_none());
    }
}

#[tokio::test]
async fn enqueue_baseline_refresh_requires_current_owner_incarnation() {
    use crate::types::AgentRegistryStatus::{Active, Deleted, Deleting};

    for (status, incarnation, allowed) in [
        (Active, 1, true),
        (Active, 2, false),
        (Deleting, 1, false),
        (Deleted, 1, false),
    ] {
        let runtime = runtime();
        let before = runtime.agent_state().await.unwrap();
        let db = &runtime.inner.runtime_db;
        let mut owner = db.agent_identities().latest("default").unwrap().unwrap();
        if incarnation != owner.incarnation {
            db.transaction(|tx| {
                crate::runtime_db::projection_fixture::clear_private_projection_fixture_tx(
                    tx, "default",
                )
            })
            .unwrap();
        }
        owner.status = status;
        owner.incarnation = incarnation;
        owner.revision += 1;
        owner.updated_at = Utc::now();
        db.agent_identities().upsert(&owner).unwrap();
        let mut updated = before.clone();
        updated.pending_wake_hint = Some(crate::types::PendingWakeHint {
            reason: "owner_fence_contract".into(),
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
        db.agent_states().upsert_for_fixture(&updated).unwrap();
        let refreshed = runtime
            .refresh_enqueue_agent_state_baseline("default")
            .await;
        if incarnation != 1 || status == Deleted {
            let error = refreshed.unwrap_err();
            assert!(
                error.is::<crate::runtime::state_mutation::RuntimeMutationIdentityRetired>(),
                "{error:#}"
            );
            assert_eq!(
                error.to_string(),
                format!(
                    "agent mutation identity incarnation is no longer current: agent default, expected incarnation 1, actual incarnation {incarnation}, status {status:?}"
                )
            );
        } else {
            assert_eq!(refreshed.unwrap(), allowed);
        }
        assert_eq!(
            runtime.agent_state().await.unwrap(),
            if allowed { updated } else { before }
        );
    }
}

#[tokio::test]
async fn same_owner_terminal_publication_and_cancellation_remain_idempotent() {
    for status in [TaskStatus::Completed, TaskStatus::Cancelled] {
        let runtime = runtime();
        let mut terminal = task("owner-fence-positive", status.clone(), false);
        let message = task_result_message(&terminal.id);
        terminal.parent_message_id = Some(message.id.clone());
        runtime
            .commit_terminal_task_result(&terminal, "task_completed", &message)
            .await
            .unwrap();
        let event_count = runtime.recent_events(100).await.unwrap().len();
        runtime
            .commit_terminal_task_result(&terminal, "task_completed", &message)
            .await
            .unwrap();
        assert_eq!(
            runtime
                .task_record(&terminal.id)
                .await
                .unwrap()
                .unwrap()
                .status,
            status
        );
        assert_eq!(runtime.recent_events(100).await.unwrap().len(), event_count);
        assert_eq!(
            runtime
                .inner
                .runtime_db
                .queue_entries()
                .latest_all()
                .unwrap()
                .len(),
            1
        );
    }
}

#[tokio::test]
async fn terminal_publication_is_linearized_with_target_deletion() {
    use crate::types::{
        AgentIdentityRecord, AgentKind, AgentOwnership, AgentProfilePreset, AgentVisibility,
    };
    for (deletion_wins, proposed_status) in [
        (true, TaskStatus::Completed),
        (true, TaskStatus::Failed),
        (true, TaskStatus::Interrupted),
        (false, TaskStatus::Completed),
    ] {
        let runtime = runtime();
        let identity = AgentIdentityRecord::new(
            "target",
            AgentKind::Named,
            AgentVisibility::Public,
            AgentOwnership::SelfOwned,
            AgentProfilePreset::PublicNamed,
            None,
            None,
        );
        runtime
            .inner
            .runtime_db
            .agent_identities()
            .upsert(&identity)
            .unwrap();
        let mut running = task("deletion-race", TaskStatus::Running, false);
        running.detail = Some(json!({
            "target":{"kind":"child_agent","agent_id":"target","incarnation":1},
            "source_message_id":"original-source",
            "parent_turn_id":"parent-turn", "rejoin_obligation_id":"deletion-race", "rejoin_generation":1,
        }));
        runtime
            .persist_task_transition(&running, "task_created")
            .await
            .unwrap();
        let mut terminal = running.clone();
        terminal.status = proposed_status;
        terminal.updated_at = Utc::now();
        terminal.detail.as_mut().unwrap()["output_summary"] = json!("copied result");
        let message = task_result_message(&running.id);
        terminal.parent_message_id = Some(message.id.clone());
        if !deletion_wins {
            runtime
                .commit_terminal_task_result(&terminal, "task_status_updated", &message)
                .await
                .unwrap();
        }
        runtime
            .inner
            .runtime_db
            .agent_deletions()
            .begin("target", identity.revision, "test", false)
            .unwrap();
        let publication = runtime
            .commit_terminal_task_result(&terminal, "task_status_updated", &message)
            .await;
        publication.unwrap();
        let stored = runtime
            .inner
            .runtime_db
            .tasks()
            .latest(&running.id)
            .unwrap()
            .unwrap();
        assert_eq!(
            stored.status,
            if deletion_wins {
                TaskStatus::Cancelled
            } else {
                TaskStatus::Completed
            }
        );
        // A stale cancellation/stop publisher must converge on a success
        // which committed before the deletion fence, without another result.
        if !deletion_wins {
            let mut losing = running.clone();
            losing.status = TaskStatus::Cancelled;
            losing.detail.as_mut().unwrap()["cancellation_reason"] = json!("agent_deleted");
            let loser_message = task_result_message(&running.id);
            losing.parent_message_id = Some(loser_message.id.clone());
            runtime
                .commit_terminal_task_result(&losing, "task_status_updated", &loser_message)
                .await
                .unwrap();
            assert!(runtime
                .inner
                .storage
                .read_message_by_id(&loser_message.id)
                .unwrap()
                .is_none());
        }
        // Replay the winning durable result, not a losing cached success.
        let winner = runtime
            .inner
            .storage
            .read_message_by_id(stored.parent_message_id.as_deref().unwrap())
            .unwrap()
            .unwrap();
        runtime
            .commit_terminal_task_result(&stored, "task_status_updated", &winner)
            .await
            .unwrap();
        assert_eq!(
            runtime
                .inner
                .runtime_db
                .tasks()
                .latest(&running.id)
                .unwrap(),
            Some(stored)
        );
    }
}

#[tokio::test]
async fn supervised_terminal_publication_is_atomic_and_preserves_settlement() {
    use crate::runtime_db::task_result_settlement::TaskResultSettlementState;
    use crate::runtime_db::transitions::TransitionFaultPoint;

    for fault in [
        TransitionFaultPoint::AfterValidation,
        TransitionFaultPoint::AfterCanonicalWrites,
        TransitionFaultPoint::AfterAuditWrites,
        TransitionFaultPoint::BeforeCommit,
    ] {
        let runtime = runtime();
        let mut running = task("task-source-bound", TaskStatus::Running, false);
        running.detail = Some(json!({
            "source_message_id": "original-source",
            "target_incarnation": 1,
            "parent_turn_id": "parent-turn",
            "rejoin_obligation_id": "task-source-bound",
            "rejoin_generation": 1,
        }));
        runtime
            .persist_task_transition(&running, "task_created")
            .await
            .unwrap();
        let mut terminal = running.clone();
        terminal.status = TaskStatus::Completed;
        terminal.detail.as_mut().unwrap()["activation_id"] = json!("original-attempt");
        terminal.detail.as_mut().unwrap()["turn_id"] = json!("original-turn");
        terminal.detail.as_mut().unwrap()["output_summary"] = json!("original-result");
        let mut message = task_result_message(&running.id);
        message.id = format!("message:child-invocation-result:{}", running.id);
        terminal.parent_message_id = Some(message.id.clone());
        runtime.inject_next_transition_fault(fault);
        assert!(
            runtime
                .commit_terminal_task_result(&terminal, "task_status_updated", &message,)
                .await
                .is_err(),
            "{fault:?}"
        );
        assert_eq!(
            runtime
                .inner
                .storage
                .latest_task_record(&running.id)
                .unwrap()
                .unwrap()
                .status,
            TaskStatus::Running
        );
        assert!(runtime
            .inner
            .storage
            .read_message_by_id(&message.id)
            .unwrap()
            .is_none());
        assert!(runtime
            .inner
            .runtime_db
            .queue_entries()
            .latest(&message.id)
            .unwrap()
            .is_none());
        assert!(runtime
            .inner
            .runtime_db
            .task_result_settlements()
            .latest_for_message(&message.id)
            .unwrap()
            .is_none());
        // Two publishers converge on the same atomic task/result/obligation.
        let (first, second) = tokio::join!(
            runtime.commit_terminal_task_result(&terminal, "task_status_updated", &message),
            runtime.commit_terminal_task_result(&terminal, "task_status_updated", &message),
        );
        first.unwrap();
        second.unwrap();
        let repository = runtime.inner.runtime_db.task_result_settlements();
        let mut settlement = repository.latest_for_message(&message.id).unwrap().unwrap();
        let identity = settlement.result_identity.clone();
        for state in [
            TaskResultSettlementState::PersistedPending,
            TaskResultSettlementState::CallerAdmitted,
            TaskResultSettlementState::Settled,
        ] {
            match state {
                TaskResultSettlementState::PersistedPending => {}
                TaskResultSettlementState::CallerAdmitted => {
                    repository
                        .admit_message("default", &message.id, "parent-attempt", Utc::now())
                        .unwrap()
                        .expect("original result must admit");
                }
                TaskResultSettlementState::Settled => {
                    assert_eq!(repository.settle_activation("default", "parent-attempt",
                        crate::runtime_db::task_result_settlement::TaskResultSettlementDisposition::ModelDelivered,
                        Utc::now()).unwrap(), 1);
                }
            }
            settlement = repository.latest_for_message(&message.id).unwrap().unwrap();
            assert_eq!(settlement.state, state);
            let queue = runtime
                .inner
                .runtime_db
                .queue_entries()
                .latest(&message.id)
                .unwrap();
            runtime
                .commit_terminal_task_result(&terminal, "task_status_updated", &message)
                .await
                .unwrap();
            assert_eq!(
                repository.latest_for_message(&message.id).unwrap(),
                Some(settlement.clone())
            );
            assert_eq!(settlement.result_identity, identity);
            assert_eq!(
                runtime
                    .inner
                    .runtime_db
                    .queue_entries()
                    .latest(&message.id)
                    .unwrap(),
                queue
            );
        }
        for key in [
            "source_message_id",
            "target_incarnation",
            "activation_id",
            "turn_id",
            "completion_ref",
            "output_summary",
        ] {
            let mut conflicting = terminal.clone();
            conflicting.detail.as_mut().unwrap()[key] = json!("different-evidence");
            assert!(
                runtime
                    .commit_terminal_task_result(&conflicting, "task_status_updated", &message,)
                    .await
                    .is_err(),
                "{key}"
            );
        }
        let mut conflicting = terminal.clone();
        conflicting.status = TaskStatus::Failed;
        assert!(runtime
            .commit_terminal_task_result(&conflicting, "task_status_updated", &message,)
            .await
            .is_err());
        assert_eq!(
            repository.latest_for_message(&message.id).unwrap(),
            Some(settlement)
        );
    }
}

#[tokio::test]
async fn exhausted_task_transition_conflicts_only_requeue_task_results() {
    let runtime = runtime();
    {
        let mut guard = runtime.begin_mutation().await.unwrap();
        guard.state.status = AgentStatus::Booting;
        guard.persist_state(&runtime.inner.storage).await.unwrap();
    }
    runtime.inject_task_transition_conflicts(TASK_TRANSITION_MAX_ATTEMPTS);

    let error = runtime
        .apply_task_transition(TaskTransition::new(
            &task("task-1", TaskStatus::Running, false),
            "task_status_updated",
        ))
        .await
        .expect_err("retry budget should be exhausted");
    assert!(error.chain().any(|source| source
        .downcast_ref::<TaskTransitionRetryExhausted>()
        .is_some()));

    assert_eq!(
        runtime_error_queue_settlement(&MessageKind::TaskResult, false, &error),
        (
            QueueEntryStatus::Interrupted,
            "task_transition_retry_exhausted"
        )
    );
    assert_eq!(
        runtime_error_queue_settlement(&MessageKind::OperatorPrompt, false, &error),
        (QueueEntryStatus::Aborted, "runtime_error")
    );
    assert!(runtime.task_record("task-1").await.unwrap().is_none());
}

#[tokio::test]
async fn terminal_result_keeps_scheduler_idle_with_other_running_tasks() {
    let runtime = runtime();
    runtime
        .reduce_task_status_message(scheduler_blocking_task("task-1", TaskStatus::Running))
        .await
        .unwrap();
    runtime
        .reduce_task_status_message(scheduler_blocking_task("task-2", TaskStatus::Running))
        .await
        .unwrap();

    dispatch_task_result_message(
        &runtime,
        scheduler_blocking_task("task-1", TaskStatus::Completed),
        false,
    )
    .await
    .unwrap();
    let state = runtime.agent_state().await.unwrap();
    assert_eq!(state.status, AgentStatus::AwakeIdle);
    let active_tasks = runtime.active_tasks(10).await.unwrap();
    assert!(!active_tasks.iter().any(|task| task.id == "task-1"));
    assert!(active_tasks.iter().any(|task| task.id == "task-2"));

    dispatch_task_result_message(
        &runtime,
        scheduler_blocking_task("task-2", TaskStatus::Completed),
        false,
    )
    .await
    .unwrap();
    let final_state = runtime.agent_state().await.unwrap();
    assert_eq!(final_state.status, AgentStatus::AwakeIdle);
    let final_active_tasks = runtime.active_tasks(10).await.unwrap();
    assert!(!final_active_tasks.iter().any(|task| task.id == "task-2"));
}

#[tokio::test]
async fn non_model_reentry_task_results_emit_a_result_brief_without_reopening_turn() {
    let runtime = runtime();
    runtime
        .reduce_task_status_message(task("task-1", TaskStatus::Running, false))
        .await
        .unwrap();

    dispatch_task_result_message(
        &runtime,
        task("task-1", TaskStatus::Completed, false),
        false,
    )
    .await
    .unwrap();

    let briefs = runtime.storage().read_recent_briefs(10).unwrap();
    assert!(briefs.iter().any(|brief| {
        brief.kind == crate::types::BriefKind::Result
            && brief.related_task_id.as_deref() == Some("task-1")
            && brief.related_message_id.is_some()
            && brief.text.contains("Task task-1 completed")
    }));
    let transcript = runtime.storage().read_recent_transcript(10).unwrap();
    assert!(transcript.is_empty());
}

#[tokio::test(start_paused = true)]
async fn suppressed_child_settles_without_an_activation() {
    use crate::runtime::tests::support::LifecycleHarness;
    use crate::runtime_db::task_result_settlement::{
        TaskResultSettlementDisposition, TaskResultSettlementState,
    };
    let mut harness = LifecycleHarness::new();
    let runtime = harness.runtime();
    let mut delivered = BriefRecord::new(
        "default",
        BriefKind::Result,
        "Done.",
        Some("operator-message".into()),
        None,
    );
    delivered.turn_id = Some("turn-parent".into());
    let delivered = persist_delivered_parent_fixture(runtime, delivered).await;
    let mut legacy = Vec::new();
    for index in 0..3 {
        let id = format!("child-{index}");
        let source = format!("result-{id}");
        let mut child = task_with_kind(&id, TaskStatus::Running, false, TaskKind::ActorInvocation);
        child.detail = Some(json!({"parent_turn_id":"turn-parent", "task_rejoin":true,
        "created_new_subagent":true, "child_agent_id":"new-child"}));
        runtime
            .persist_task_transition(&child, "task_created")
            .await
            .unwrap();
        child.status = TaskStatus::Completed;
        child.parent_message_id = Some(source.clone());
        dispatch_task_result_with_source_id(runtime, child, true, Some(source.clone()))
            .await
            .unwrap();
        let mut result = runtime
            .inner
            .runtime_db
            .task_result_settlements()
            .latest_for_message(&source)
            .unwrap()
            .unwrap();
        assert_eq!(result.activation_id, None);
        assert_eq!(
            result.disposition,
            Some(TaskResultSettlementDisposition::InvalidOrStale)
        );
        assert_eq!(result.next_recheck_at, None);
        // Restore only the pre-fix settlement, preserving authentic turn and source.
        result.state = TaskResultSettlementState::PersistedPending;
        result.disposition = None;
        result.settled_at = None;
        result.next_recheck_at = Some(harness.now());
        legacy.push(result);
    }
    for row in legacy.clone() {
        let identity = row.result_identity.clone();
        crate::runtime::task_result_recovery::budget_tests::owned_settlement_write(
            runtime,
            &identity,
            move |tx| {
                // A repeated terminal observation must leave an already settled
                // source untouched, not report a conflicting message address.
                use crate::runtime_db::task_result_settlement as results;
                let raw: String = tx.query_row(
                    "SELECT payload_json FROM turn_records WHERE trigger_message_id=?1",
                    [&row.message_id],
                    |r| r.get(0),
                )?;
                let turn = serde_json::from_str(&raw)?;
                let limits = results::TaskResultWriteLimits::default();
                let changes = || tx.query_row("SELECT total_changes()", [], |r| r.get::<_, i64>(0));
                let before = changes()?;
                let ack = results::select_suppressed_tx(tx, &turn, limits)?
                    .materialize(limits)?
                    .execute()?;
                assert!(ack.actual_result_ids.is_empty());
                assert_eq!(changes()?, before);
                holon_storage::task_result_settlement::update_tx(tx, &row)?;
                Ok(())
            },
        )
        .await;
    }
    harness.advance(std::time::Duration::from_secs(31)).await;
    assert!(runtime
        .runtime_db()
        .task_result_settlements()
        .recovery_can_converge(&legacy[0], harness.now())
        .unwrap());
    // Prepared Result writes don't use Queue's transition fault hook.
    let fault = |install| {
        crate::runtime::task_result_recovery::budget_tests::owned_settlement_write(
            runtime,
            &legacy[0].result_identity,
            move |tx| {
                tx.execute_batch(if install {
                    "CREATE TRIGGER fail_settlement AFTER UPDATE ON task_result_settlements
                     BEGIN SELECT RAISE(ABORT, 'fixture settlement fault'); END;"
                } else {
                    "DROP TRIGGER fail_settlement;"
                })?;
                Ok(())
            },
        )
    };
    fault(true).await;
    let error = runtime.emit_due_task_result_recovery().await.unwrap_err();
    assert!(
        format!("{error:#}").contains("fixture settlement fault"),
        "{error:#}"
    );
    fault(false).await;
    for row in &legacy {
        assert_eq!(
            runtime
                .runtime_db()
                .task_result_settlements()
                .latest_for_message(&row.message_id)
                .unwrap()
                .as_ref(),
            Some(row)
        );
    }
    let mut settled = Vec::new();
    for cycle in 0..4 {
        if cycle == 1 {
            harness.restart();
        }
        harness.advance(std::time::Duration::from_secs(31)).await;
        let runtime = harness.runtime();
        assert!(!runtime.emit_due_task_result_recovery().await.unwrap());
        for (index, row) in legacy.iter().enumerate() {
            let after = runtime
                .runtime_db()
                .task_result_settlements()
                .latest_for_message(&row.message_id)
                .unwrap()
                .unwrap();
            assert_eq!(
                after.disposition,
                Some(TaskResultSettlementDisposition::InvalidOrStale)
            );
            assert_eq!(after.next_recheck_at, None);
            assert_eq!(after.recovery_attempts, 0);
            if cycle == 0 {
                settled.push(after);
            } else {
                assert_eq!(after, settled[index]);
            }
        }
        assert_eq!(
            runtime.storage().read_recent_briefs(10).unwrap(),
            vec![delivered.clone()]
        );
    }
}

#[tokio::test]
async fn delivered_parent_turn_suppresses_stale_task_result_reentry_and_brief() {
    let runtime = runtime();
    let mut delivered = BriefRecord::new(
        "default",
        BriefKind::Result,
        "Original operator answer.",
        Some("operator-message".into()),
        None,
    );
    delivered.turn_id = Some("turn-parent".into());
    let delivered = persist_delivered_parent_fixture(&runtime, delivered).await;

    let mut stale = task("task-1", TaskStatus::Completed, false);
    stale.detail = Some(json!({"parent_turn_id": "turn-parent"}));
    runtime
        .persist_task_transition(&task("task-1", TaskStatus::Running, false), "task_created")
        .await
        .unwrap();
    dispatch_task_result_message(&runtime, stale, true)
        .await
        .unwrap();

    let briefs = runtime.storage().read_recent_briefs(10).unwrap();
    assert_eq!(briefs, vec![delivered]);
    assert!(runtime
        .recent_events(20)
        .await
        .unwrap()
        .iter()
        .any(|event| event.kind == "stale_task_result_rejoin_suppressed"));
    let terminal = runtime
        .agent_state()
        .await
        .unwrap()
        .last_turn_terminal
        .expect("suppressed TaskResult should still complete its reducer-only turn");
    assert_eq!(terminal.kind, TurnTerminalKind::Completed);
    assert_eq!(
        terminal.reason.as_deref(),
        Some("reducer_only/parent_turn_already_delivered")
    );
    assert!(terminal.last_assistant_message.is_none());
}

#[tokio::test]
async fn accepted_incoming_parent_suppresses_reentry_with_different_existing_task_parent() {
    let runtime = runtime();
    let mut delivered = BriefRecord::new(
        "default",
        BriefKind::Result,
        "Original operator answer.",
        Some("operator-message".into()),
        None,
    );
    delivered.turn_id = Some("turn-parent".into());
    let delivered = persist_delivered_parent_fixture(&runtime, delivered).await;
    let mut existing = task("incoming-parent-task", TaskStatus::Running, false);
    existing.detail = Some(json!({"parent_turn_id":"older-task-parent"}));
    runtime.reduce_task_status_message(existing).await.unwrap();
    let mut incoming = task("incoming-parent-task", TaskStatus::Completed, false);
    incoming.detail = Some(json!({"parent_turn_id":"turn-parent"}));
    dispatch_task_result_message(&runtime, incoming, true)
        .await
        .unwrap();
    assert_eq!(
        runtime.storage().read_recent_briefs(10).unwrap(),
        vec![delivered]
    );
    let terminal = runtime
        .agent_state()
        .await
        .unwrap()
        .last_turn_terminal
        .unwrap();
    assert_eq!(
        terminal.reason.as_deref(),
        Some("reducer_only/parent_turn_already_delivered")
    );
}

#[tokio::test]
async fn repeated_terminal_task_result_skips_transition_but_processes_message() {
    let runtime = runtime();
    let mut recorded = task("task-1", TaskStatus::Completed, false);
    recorded.parent_message_id = Some("original-parent".into());
    recorded.detail = Some(json!({"source": "completion"}));
    runtime
        .reduce_task_status_message(recorded.clone())
        .await
        .unwrap();

    let mut repeated = task("task-1", TaskStatus::Completed, false);
    repeated.parent_message_id = Some("task-result-message".into());
    repeated.detail = Some(json!({
        "source": "message",
        "parent_turn_id": "turn-1",
    }));
    let mut redispatched = repeated.clone();
    redispatched.created_at += chrono::Duration::seconds(1);
    redispatched.updated_at += chrono::Duration::seconds(1);
    dispatch_task_result_message(&runtime, repeated, false)
        .await
        .unwrap();
    dispatch_task_result_message(&runtime, redispatched, false)
        .await
        .unwrap();

    let latest = runtime.task_record("task-1").await.unwrap().unwrap();
    assert_eq!(latest.parent_message_id.as_deref(), Some("original-parent"));
    assert_eq!(latest.detail, recorded.detail);
    let events = runtime.recent_events(100).await.unwrap();
    let result_events = events
        .iter()
        .filter(|event| event.kind == "task_result_received")
        .collect::<Vec<_>>();
    assert_eq!(result_events.len(), 1);
    assert_eq!(result_events[0].created_at, recorded.updated_at);
    let payload =
        serde_json::from_value::<TaskLifecycleAuditEvent>(result_events[0].data.clone()).unwrap();
    assert_eq!(payload, TaskLifecycleAuditEvent::from_task(&recorded));
    let briefs = runtime.storage().read_recent_briefs(10).unwrap();
    assert!(briefs.iter().any(|brief| {
        brief.kind == crate::types::BriefKind::Result
            && brief.text.contains("Task task-1 completed")
    }));
}

#[tokio::test]
async fn terminal_task_result_freezes_task_after_mutation_reservation() -> Result<()> {
    let runtime = runtime();
    let mut running = task("task-reservation-race", TaskStatus::Running, false);
    running.detail = Some(json!({
        "rejoin_obligation_id": running.id,
        "rejoin_generation": 1,
        "parent_turn_id": "original-parent-turn",
    }));
    runtime
        .persist_task_transition(&running, "task_status_updated")
        .await?;
    let mut incoming = running.clone();
    incoming.status = TaskStatus::Completed;
    let message = authentic_task_result_fixture_source(&incoming)?;
    incoming.parent_message_id = Some(message.id.clone());
    let mut winner = incoming.clone();
    winner.updated_at += chrono::Duration::seconds(1);

    let mut mutation = runtime.begin_mutation().await?;
    let competing = runtime.commit_terminal_task_result(&incoming, "task_status_updated", &message);
    tokio::pin!(competing);
    // Freeze the losing attempt's interleaving without sleeps or a raw writer.
    std::future::poll_fn(|cx| {
        assert!(std::future::Future::poll(competing.as_mut(), cx).is_pending());
        std::task::Poll::Ready(())
    })
    .await;
    let (commit, _) = mutation
        .commit_task_transition(
            crate::ids::audit_event_id(),
            crate::runtime_db::transitions::TaskTransitionCommand {
                agent_id: running.agent_id.clone(),
                expected_owner_incarnation: runtime.inner.identity_incarnation,
                task: winner.clone(),
                agent_deletion: None,
                task_result_settlement: None,
                queue_entry: None,
                work_items: vec![],
                expected_wait_conditions: vec![],
                wait_conditions: vec![],
                agent_state: None,
                message_evidence: vec![],
                audit_events: vec![],
                index_changes: vec![],
                notify_scheduler: false,
                commit_on_idempotent: false,
                fault: None,
            },
            Default::default(),
            true,
            None,
        )
        .await?;
    drop(mutation);
    runtime.apply_transition_commit(commit).await;
    competing.await?;
    assert_eq!(
        runtime.runtime_db().tasks().latest(&winner.id)?,
        Some(winner.clone())
    );
    let settlement = runtime
        .runtime_db()
        .task_result_settlements()
        .latest_for_message(&message.id)?
        .expect("original Result ACK");
    assert_eq!(settlement.task_id, winner.id);
    assert_eq!(settlement.rejoin_generation, 1);
    assert_eq!(
        settlement.source.parent_turn_id(),
        Some("original-parent-turn")
    );
    runtime
        .commit_terminal_task_result(&incoming, "task_status_updated", &message)
        .await?;
    assert_eq!(
        runtime.runtime_db().tasks().latest(&winner.id)?,
        Some(winner)
    );
    assert_eq!(
        runtime
            .runtime_db()
            .task_result_settlements()
            .latest_for_message(&message.id)?,
        Some(settlement)
    );
    assert_eq!(
        runtime
            .storage()
            .read_recent_events(100)?
            .iter()
            .filter(|event| event.kind == "task_status_updated")
            .count(),
        2
    );
    assert!(runtime
        .runtime_db()
        .queue_entries()
        .latest(&message.id)?
        .is_some());
    Ok(())
}

#[tokio::test]
async fn repeated_terminal_after_concurrent_update_does_not_emit_conflicting_event() {
    let runtime = runtime();
    let mut original = task("task-1", TaskStatus::Completed, false);
    original.parent_message_id = Some("parent-1".into());
    original.detail = Some(json!({"version": 1}));
    let mut running = original.clone();
    running.status = TaskStatus::Running;
    running.parent_message_id = None;
    runtime
        .persist_task_transition(&running, "task_created")
        .await
        .unwrap();
    dispatch_task_result_with_source_id(
        &runtime,
        original.clone(),
        false,
        original.parent_message_id.clone(),
    )
    .await
    .unwrap();

    // The original legacy writer's changed body is fixed before D5
    // qualification. Post-cutover raw corruption remains a strict error.
    let upgraded = original_v81_concurrent_terminal_boundary(&runtime).unwrap();
    let runtime = &upgraded;

    // Re-dispatch the same task result.  Before the fix this emitted an
    // audit event with the same stable ID but content derived from the
    // concurrently-updated DB record, causing a conflict error.
    dispatch_task_result_message(&runtime, original.clone(), false)
        .await
        .unwrap();

    let events = runtime.recent_events(100).await.unwrap();
    let result_events: Vec<_> = events
        .iter()
        .filter(|e| e.kind == "task_result_received")
        .collect();
    // Only the original emission should exist.
    assert_eq!(result_events.len(), 1);
    let payload =
        serde_json::from_value::<TaskLifecycleAuditEvent>(result_events[0].data.clone()).unwrap();
    assert_eq!(payload, TaskLifecycleAuditEvent::from_task(&original));
}

#[tokio::test]
async fn model_reentry_task_result_requires_canonical_provenance() {
    let runtime = runtime();
    let mut task = task("task-1", TaskStatus::Completed, false);
    task.work_item_id = Some("work-1".into());
    let message = authentic_task_result_fixture_source(&task).unwrap();
    let mut mutation = runtime.begin_mutation().await.unwrap();
    let prepared = crate::runtime_db::prepared_input_evidence::PreparedInputEvidence::message(
        mutation.input_evidence_scope(),
        crate::ids::audit_event_id(),
        Utc::now(),
        message.clone(),
        Vec::new(),
    )
    .unwrap();
    mutation
        .commit_prepared_evidence(prepared, None)
        .await
        .unwrap();
    mutation
        .prepare_owner_task_request(&crate::runtime::resident_task::TaskCaptureRequest {
            required_keys: std::collections::BTreeSet::from([
                crate::runtime::resident_task::TaskKey::new(
                    crate::runtime::resident_task::TaskFamily::Task,
                    &task.id,
                ),
            ]),
            ..crate::runtime::resident_task::TaskCaptureRequest::current()
        })
        .await
        .unwrap();
    mutation
        .prepare_owner_work_request(&crate::runtime::resident_work::WorkCaptureRequest::current())
        .await
        .unwrap();
    drop(mutation);
    let message = runtime
        .storage()
        .read_message_by_id(&message.id)
        .unwrap()
        .unwrap();
    assert!(message.message_seq.is_some_and(|seq| seq > 0));
    let mut parsed = super::super::tasks::task_from_message(&message, &task.agent_id).unwrap();
    parsed.created_at = task.created_at;
    parsed.updated_at = task.updated_at;
    let task = parsed;

    let error = runtime
        .reduce_task_result_message(&message, task, true, None)
        .await
        .unwrap_err();

    assert!(error
        .to_string()
        .contains("model turn requires canonical execution admission provenance"));
}

#[tokio::test]
async fn command_task_results_do_not_emit_result_briefs() {
    let runtime = runtime();
    let mut command_task = task("task-1", TaskStatus::Running, false);
    command_task.kind = TaskKind::CommandTask;
    runtime
        .reduce_task_status_message(command_task.clone())
        .await
        .unwrap();

    command_task.status = TaskStatus::Completed;
    command_task.updated_at = Utc::now();
    dispatch_task_result_message(&runtime, command_task, false)
        .await
        .unwrap();

    let briefs = runtime.storage().read_recent_briefs(10).unwrap();
    assert!(briefs.is_empty());
}

#[tokio::test]
async fn rejected_terminal_child_deletion_still_settles_parent_task() {
    let runtime = runtime();
    let running = task("task-1", TaskStatus::Running, false);
    runtime
        .reduce_task_status_message(running.clone())
        .await
        .unwrap();

    let mut terminal = running;
    terminal.status = TaskStatus::Failed;
    terminal.updated_at = Utc::now();
    let message = task_result_message(&terminal.id);
    let deletion = crate::runtime_db::repositories::AgentDeletionRequest {
        agent_id: "default".into(),
        admission:
            crate::runtime_db::repositories::AgentDeletionAdmission::TerminalEphemeralChild {
                parent_agent_id: "default".into(),
                task_id: terminal.id.clone(),
            },
        requested_by: "parent_task_terminal".into(),
        cascade_supervised_children: false,
    };

    assert!(!runtime
        .commit_terminal_child_task_result(
            &terminal,
            "task_status_updated",
            &message,
            Some(deletion),
        )
        .await
        .unwrap());
    assert_eq!(
        runtime
            .task_record(&terminal.id)
            .await
            .unwrap()
            .expect("terminal task should remain persisted")
            .status,
        TaskStatus::Failed
    );
}
