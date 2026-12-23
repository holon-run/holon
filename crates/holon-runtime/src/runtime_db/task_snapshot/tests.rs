use super::loader::current_coverage;
use super::*;
use crate::{
    config::StateMemoryLimits,
    domain::execution_protocol::{
        admit_execution, AdmitExecution, AdmittedFences, ExecutionAttempt, ExecutionAttemptState,
        ExecutionBinding, ExecutionOrigin, ExecutionPriority, ExecutionProtocolState,
        ExecutionProvenance, ExecutionSource, ExecutionSourceIdentity, ExecutionTrust,
    },
    runtime::input_evidence_budget::InputEvidenceBudgetLedger,
    runtime_db::{
        evidence::{append_message_tx, upsert_agent_identity_tx, upsert_agent_state_tx},
        migrations::{apply_migration, ensure_migration_table, MIGRATIONS},
        task_result_settlement::{
            upsert_pending_tx, TaskResultSettlementRecord, TaskResultSettlementState,
        },
        RuntimeDb,
    },
    types::{
        AgentIdentityRecord, AgentKind, AgentOwnership, AgentProfilePreset, AgentVisibility,
        AuthorityClass, MessageBody, MessageEnvelope, MessageKind, MessageOrigin, Priority,
        TaskKind, TaskRecord, TaskStatus,
    },
};
use chrono::{DateTime, Duration, Utc};

pub(super) fn at() -> DateTime<Utc> {
    "2026-10-01T00:00:00.123456789Z".parse().unwrap()
}
pub(super) fn scope() -> InputEvidenceScope {
    InputEvidenceScope {
        agent_id: "task-agent".into(),
        identity_incarnation: 1,
    }
}
pub(super) fn identity() -> AgentIdentityRecord {
    AgentIdentityRecord::new(
        "task-agent",
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    )
}
pub(super) fn request() -> TaskDomainLoadRequest {
    TaskDomainLoadRequest {
        recovery_at: None,
        query: Default::default(),
        capture: TaskCaptureRequest::current(),
        record_limit: 4096,
        byte_limit: 4 * 1024 * 1024,
    }
}
pub(super) fn task(id: &str, status: TaskStatus) -> TaskRecord {
    TaskRecord {
        id: id.into(),
        agent_id: "task-agent".into(),
        kind: TaskKind::CommandTask,
        status,
        created_at: at(),
        updated_at: at(),
        parent_message_id: None,
        work_item_id: None,
        summary: Some(id.into()),
        detail: None,
        recovery: None,
    }
}
// Retain the old qualified bodies to test that even a corrupt foreign tail
// cannot be adopted. Business-key-only metadata cannot survive replacement.
pub(super) fn clear_task_snapshot_metadata(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(
        "DELETE FROM task_domain_current WHERE agent_id='task-agent';
         DELETE FROM work_domain_current WHERE agent_id='task-agent';
         DELETE FROM scheduling_domain_current WHERE agent_id='task-agent';
         DELETE FROM runtime_sequences WHERE scope_key='task-agent'
         AND domain IN ('task_birth','input_evidence_birth');",
    )?;
    Ok(())
}

pub(super) fn fresh() -> Result<(tempfile::TempDir, RuntimeDb)> {
    let dir = tempfile::tempdir()?;
    let db = RuntimeDb::open_and_migrate(
        dir.path().join("runtime.sqlite"),
        dir.path().join("runtime.lock"),
    )?;
    db.transaction(|tx| {
        upsert_agent_identity_tx(tx, &identity())?;
        upsert_agent_state_tx(tx, &AgentState::new("task-agent"))?;
        prepare_task_domain_snapshot_tx(tx, &scope(), &request())?.require_current()?;
        Ok(())
    })?;
    Ok((dir, db))
}
pub(super) fn legacy(
    sealed: bool,
    prepare: impl FnOnce(&Transaction<'_>) -> Result<()>,
) -> Result<(tempfile::TempDir, RuntimeDb)> {
    legacy_fixture(sealed, prepare, |_| Ok(()))
}

pub(super) fn legacy_fixture(
    sealed: bool,
    prepare: impl FnOnce(&Transaction<'_>) -> Result<()>,
    finish_fixture: impl FnOnce(&mut Connection) -> Result<()>,
) -> Result<(tempfile::TempDir, RuntimeDb)> {
    let dir = tempfile::tempdir()?;
    let db = open_legacy_fixture(dir.path(), sealed, prepare, finish_fixture)?;
    Ok((dir, db))
}

fn open_legacy_fixture(
    state_dir: &std::path::Path,
    sealed: bool,
    prepare: impl FnOnce(&Transaction<'_>) -> Result<()>,
    finish_fixture: impl FnOnce(&mut Connection) -> Result<()>,
) -> Result<RuntimeDb> {
    let path = state_dir.join("runtime.sqlite");
    let mut conn = Connection::open(&path)?;
    ensure_migration_table(&conn)?;
    for m in MIGRATIONS.iter().filter(|m| m.version <= 89) {
        apply_migration(&mut conn, m)?;
    }
    {
        let tx = conn.transaction()?;
        upsert_agent_identity_tx(&tx, &identity())?;
        upsert_agent_state_tx(&tx, &AgentState::new("task-agent"))?;
        if sealed {
            let _ = at;
        }
        prepare(&tx)?;
        tx.commit()?;
    }
    finish_fixture(&mut conn)?;
    drop(conn);
    RuntimeDb::open_and_migrate(&path, state_dir.join("runtime.lock"))
}
fn write_task(tx: &Transaction<'_>, value: &TaskRecord) -> Result<CommittedTaskFacts> {
    let keys = BTreeSet::from([TaskKey::new(TaskFamily::Task, &value.id)]);
    let proof = prepare_task_write_tx(tx, &scope(), &keys)?;
    repositories::upsert_task_tx(tx, value)?;
    register_task_writes_tx(
        tx,
        &proof,
        &keys,
        &AgentState::new("task-agent"),
        &request(),
    )
}

#[cfg(holon_lib_test_shard = "b")]
#[test]
fn cold_summary_does_not_install_task_child_observers() -> Result<()> {
    let (_home, db) = fresh()?;
    let mut child = task("observer", TaskStatus::Running);
    child.kind = crate::types::TaskKind::WorktreeSubagentTask;
    child.detail = Some(serde_json::json!({"child_agent_id":"observed"}));
    db.transaction(|tx| write_task(tx, &child))?;
    let ledger = InputEvidenceBudgetLedger::new(StateMemoryLimits::default())?;
    let observer = || {
        db.with_read(|conn| Ok(conn.query_row(
        "SELECT task_revision FROM task_status_child_observers WHERE agent_id=?1 AND task_id=?2 AND child_agent_id='observed'",
        params![scope().agent_id,child.id], |r| r.get::<_,u64>(0),
    )?))
    };
    let revision = observer()?;
    db.with_read(|conn| {
        let tx = conn.transaction()?;
        let summary = super::super::cold_summary::load_tx(&tx, &scope(), &ledger)?;
        assert!(summary
            .domains
            .unwrap()
            .tasks
            .coverage
            .status
            .heads
            .contains_key(&child.id));
        Ok(())
    })?;
    assert_eq!(observer()?, revision);
    Ok(())
}

#[cfg(holon_lib_test_shard = "b")]
#[tokio::test]
async fn upgraded_task_domain_reopens_and_prunes_without_retired_tables() -> Result<()> {
    use super::retired_tables_test_support::{
        drop_retired_task_tables, ensure_retired_task_tables_absent,
    };
    use crate::{
        config::AppConfig,
        host::RuntimeHost,
        runtime_db::{
            task_result_settlement::TaskResultSettlementDisposition,
            task_stop::{
                load_task_stop_by_sequence_tx, validate_original_task_stop_receipt_tx,
                TaskStopSignal,
            },
        },
        types::{ChildAgentWorkspaceMode, WaitConditionStatus, WakeSource},
    };
    use std::{sync::Arc, time::Duration};

    let dir = tempfile::tempdir()?;
    let state_dir = dir.path().join("state");
    std::fs::create_dir(&state_dir)?;
    let db = open_legacy_fixture(
        &state_dir,
        true,
        |tx| repositories::upsert_task_tx(tx, &task("old-task", TaskStatus::Completed)).map(|_| ()),
        |_| Ok(()),
    )?;
    let scope = scope();
    let key = TaskKey::new(TaskFamily::Task, "post-upgrade");
    let ledger = InputEvidenceBudgetLedger::new(StateMemoryLimits::default())?;
    db.transaction(|tx| {
        drop_retired_task_tables(tx)?;
        write_task(tx, &task(&key.id, TaskStatus::Running))?;
        assert!(super::super::cold_summary::load_tx(tx, &scope, &ledger)?
            .domains
            .is_some());
        Ok(())
    })?;
    drop(db);
    std::fs::write(
        dir.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )?;
    let mut config = AppConfig::load_with_home(Some(dir.path().to_path_buf()))?;
    config.data_dir = dir.path().to_path_buf();
    config.user_home_dir = None;
    config.default_agent_id = scope.agent_id.clone();
    let provider = Arc::new(UpgradedTaskProvider::default());
    let host = RuntimeHost::new_with_provider(config, provider.clone())?;
    host.runtime_db().transaction(|tx| {
        let current = prepare_task_domain_snapshot_tx(tx, &scope, &request())?.require_current()?;
        assert!(current
            .resident
            .capture(&request().capture)?
            .lookup(&key)?
            .is_some());
        let keys = BTreeSet::from([key.clone()]);
        let proof = prepare_task_write_tx(tx, &scope, &keys)?;
        tx.execute("DELETE FROM tasks WHERE task_id=?1", [&key.id])?;
        register_task_writes_tx(
            tx,
            &proof,
            &keys,
            &AgentState::new(&scope.agent_id),
            &request(),
        )?;
        assert_eq!(
            publication(tx, &scope, &key)?.map(|value| value.availability),
            Some(TaskAvailability::Pruned)
        );
        assert!(prepare_task_write_tx(tx, &scope, &keys).is_err());
        let successor = InputEvidenceScope {
            identity_incarnation: scope.identity_incarnation + 1,
            ..scope.clone()
        };
        // The private point lookup runs after admission; a different
        // incarnation must not receive the current snapshot or a write proof.
        assert!(prepare_task_domain_snapshot_tx(tx, &successor, &request())?
            .require_current()
            .is_err());
        assert!(prepare_task_write_tx(tx, &successor, &keys).is_err());
        assert!(is_pruned_anywhere(tx, &key)?);
        Ok(())
    })?;

    let runtime = host.get_or_create_agent(&scope.agent_id).await?;
    // Keep an actual parent turn open until the child task has a rejoin fence.
    let (parent_entered, release_parent) = provider.hold_next_turn();
    runtime
        .enqueue(
            MessageEnvelope::new(
                &scope.agent_id,
                MessageKind::OperatorPrompt,
                MessageOrigin::Operator {
                    actor_id: None,
                    actor_display_name: None,
                },
                AuthorityClass::OperatorInstruction,
                Priority::Normal,
                MessageBody::Text {
                    text: "Delegate during this turn".into(),
                },
            )
            .with_admission(
                crate::types::MessageDeliverySurface::HttpControlPrompt,
                crate::types::AdmissionContext::ControlAuthenticated,
            ),
        )
        .await?;
    let timeout = Duration::from_secs(15);
    tokio::time::timeout(timeout, parent_entered)
        .await
        .context("parent never entered its model turn")??;
    let (delegated_entered, release_delegated) = provider.hold_next_turn();
    let delegated = runtime
        .schedule_child_agent_task(
            "upgrade delegation".into(),
            "Produce the delegation result".into(),
            AuthorityClass::OperatorInstruction,
            ChildAgentWorkspaceMode::Inherit,
        )
        .await?;
    let fence = delegated.rejoin_fence().map_err(anyhow::Error::msg)?;
    tokio::time::timeout(timeout, delegated_entered)
        .await
        .context("delegated child never entered its model turn")??;
    release_parent
        .send(Some(delegated.id.clone()))
        .map_err(|_| anyhow::anyhow!("parent model turn closed before WaitFor"))?;
    // Ownerless task results need a matching wait to reach the model rather
    // than being reduced without delivery. Commit the wait before child exit.
    let wake = WakeSource::TaskResult {
        task_id: delegated.id.clone(),
    };
    tokio::time::timeout(timeout, async {
        loop {
            if host
                .runtime_db()
                .wait_conditions()
                .latest_for_agent(&scope.agent_id)?
                .iter()
                .any(|wait| {
                    wait.status == WaitConditionStatus::Active && wait.wake_sources.contains(&wake)
                })
            {
                return Ok::<_, anyhow::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .context("parent did not commit WaitFor for the delegated child")??;
    release_delegated
        .send(None)
        .map_err(|_| anyhow::anyhow!("delegated model turn closed before release"))?;

    let settlement = tokio::time::timeout(timeout, async {
        loop {
            let current = runtime
                .task_record(&delegated.id)
                .await?
                .context("delegated task disappeared")?;
            // Running TaskStatus messages also populate parent_message_id.
            if !matches!(current.status, TaskStatus::Queued | TaskStatus::Running) {
                assert_eq!(current.status, TaskStatus::Completed);
                let message_id = current
                    .parent_message_id
                    .as_deref()
                    .context("completed child task lacks a result message")?;
                let record = host
                    .runtime_db()
                    .task_result_settlements()
                    .latest_for_message(message_id)?
                    .context("terminal child result lacks a settlement")?;
                if record.state == TaskResultSettlementState::Settled {
                    break Ok::<_, anyhow::Error>(record);
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .context("delegated task result never settled")??;
    assert_eq!(settlement.task_id, delegated.id);
    assert_eq!(settlement.rejoin_generation, fence.generation);
    assert_eq!(settlement.source, fence.source);
    assert_eq!(
        settlement.disposition,
        Some(TaskResultSettlementDisposition::ModelDelivered)
    );

    // Hold the second child in its provider so Stop, not normal completion, wins.
    let (child_entered, hold_child) = provider.hold_next_turn();
    let cancellable = runtime
        .schedule_child_agent_task(
            "upgrade cancellation".into(),
            "Hold this child until Stop".into(),
            AuthorityClass::OperatorInstruction,
            ChildAgentWorkspaceMode::Inherit,
        )
        .await?;
    tokio::time::timeout(timeout, child_entered)
        .await
        .context("cancellable child never entered its model turn")??;
    let stopped = tokio::time::timeout(
        timeout,
        runtime.stop_task(&cancellable.id, &AuthorityClass::OperatorInstruction),
    )
    .await
    .context("Task Stop did not return")??;
    assert_eq!(stopped.status, TaskStatus::Cancelled);
    drop(hold_child);
    assert_eq!(
        runtime.task_status_snapshot(&cancellable.id).await?.status,
        TaskStatus::Cancelled
    );
    host.runtime_db().transaction(|tx| {
        ensure_retired_task_tables_absent(tx)?;
        let sequence = tx.query_row(
            "SELECT effect_seq FROM task_stop_effects WHERE task_id=?1",
            [&cancellable.id],
            |row| row.get::<_, u64>(0),
        )?;
        let prepared = load_task_stop_by_sequence_tx(tx, &scope, sequence)?;
        let original = prepared
            .records
            .first()
            .context("missing original Stop effect")?;
        assert_eq!(original.intent.signal, TaskStopSignal::Abort);
        validate_original_task_stop_receipt_tx(tx, original)?;
        Ok(())
    })?;
    host.shutdown().await
}

#[cfg(holon_lib_test_shard = "b")]
type UpgradedTaskTurnGate = (
    tokio::sync::oneshot::Sender<()>,
    tokio::sync::oneshot::Receiver<Option<String>>,
);

#[cfg(holon_lib_test_shard = "b")]
#[derive(Default)]
struct UpgradedTaskProvider {
    next_turn: std::sync::Mutex<Option<UpgradedTaskTurnGate>>,
}

#[cfg(holon_lib_test_shard = "b")]
impl UpgradedTaskProvider {
    fn hold_next_turn(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<Option<String>>,
    ) {
        let (entered, observed) = tokio::sync::oneshot::channel();
        let (release, held) = tokio::sync::oneshot::channel();
        assert!(self
            .next_turn
            .lock()
            .unwrap()
            .replace((entered, held))
            .is_none());
        (observed, release)
    }
}

#[cfg(holon_lib_test_shard = "b")]
#[async_trait::async_trait]
impl crate::provider::AgentProvider for UpgradedTaskProvider {
    async fn complete_turn(
        &self,
        request: crate::provider::ProviderTurnRequest,
    ) -> Result<crate::provider::ProviderTurnResponse> {
        use crate::provider::{ModelBlock, ModelToolCallKind};

        let gate = self.next_turn.lock().unwrap().take();
        let task_result_wait = if let Some((entered, held)) = gate {
            let _ = entered.send(());
            held.await.ok().flatten()
        } else {
            None
        };
        if task_result_wait.is_some() {
            assert!(request.tools.iter().any(|tool| tool.name == "WaitFor"));
        }
        let mut response = crate::provider::AgentProvider::complete_turn(
            &crate::provider::StubProvider::new("upgrade result"),
            request,
        )
        .await?;
        if let Some(task_id) = task_result_wait {
            response.blocks = vec![ModelBlock::ToolUse {
                id: "upgrade-wait-for-delegation".into(),
                name: "WaitFor".into(),
                input: serde_json::json!({
                    "wake": "task_result",
                    "resource": task_id,
                    "reason": "Wait for the upgraded delegation to finish",
                    "delivery": "silent",
                }),
                kind: ModelToolCallKind::Function,
                provider_data: None,
            }];
        }
        Ok(response)
    }
}

#[cfg(holon_lib_test_shard = "b")]
#[test]
fn actual_slim_ack_noop_and_selected_arc_survive_without_domain_pin() -> Result<()> {
    let (_dir, db) = fresh()?;
    let before = db
        .transaction(|tx| {
            prepare_task_domain_snapshot_tx(tx, &scope(), &request())?.require_current()
        })?
        .resident;
    let mut value = task("terminal-slim", TaskStatus::Completed);
    value.detail =
        Some(serde_json::json!({"initial_output":"x".repeat(10000),"kept":"y".repeat(3000)}));
    let facts = db.transaction(|tx| write_task(tx, &value))?;
    let ledger = InputEvidenceBudgetLedger::new(StateMemoryLimits::default())?;
    let resident = before
        .with_committed(&facts.delta)?
        .with_budget(ledger.clone())?;
    let capture = resident.capture(&request().capture)?;
    let qualified = capture
        .lookup(&TaskKey::new(TaskFamily::Task, &value.id))?
        .unwrap();
    assert_eq!(
        qualified.fact,
        CanonicalTaskFact::Task(repositories::slim_task_record_for_payload(&value))
    );
    let weak = Arc::downgrade(qualified);
    let noop = db.transaction(|tx| {
        let keys = BTreeSet::from([TaskKey::new(TaskFamily::Task, &value.id)]);
        let proof = prepare_task_write_tx(tx, &scope(), &keys)?;
        register_task_writes_tx(
            tx,
            &proof,
            &keys,
            &AgentState::new("task-agent"),
            &request(),
        )
    })?;
    assert_eq!(noop.delta.base_revision, noop.delta.revision);
    assert!(noop.delta.records.is_empty());
    assert_eq!(
        resident.with_committed(&noop.delta)?.coverage(),
        resident.coverage()
    );
    drop(resident);
    drop(facts);
    drop(before);
    assert!(weak.upgrade().is_some());
    drop(capture);
    assert!(weak.upgrade().is_none());
    Ok(())
}

#[cfg(holon_lib_test_shard = "b")]
#[test]
fn complete_unsettled_frontier_includes_caller_admitted_open_activation() -> Result<()> {
    let (_dir, db) = fresh()?;
    db.transaction(|tx|{
        let mut source=MessageEnvelope::new("task-agent",MessageKind::TaskResult,
            MessageOrigin::Task{task_id:"completed-task".into()},AuthorityClass::RuntimeInstruction,
            Priority::Normal,MessageBody::Text{text:"completed".into()});
        source.id="result-message".into();source.task_id=Some("completed-task".into());source.created_at=at();
        let (source,_)=append_message_tx(tx,&source)?;
        let mut value=task("completed-task",TaskStatus::Completed);
        value.parent_message_id=Some(source.id.clone());
        value.detail=Some(serde_json::json!({"rejoin_obligation_id":value.id,"rejoin_generation":1,"parent_turn_id":"original-parent-turn"}));
        let mut result=TaskResultSettlementRecord::pending(&value,&source,at())?.unwrap();
        result.state=TaskResultSettlementState::CallerAdmitted;
        result.activation_id=Some("original-open-activation".into());result.admitted_at=Some(at());
        let keys=BTreeSet::from([TaskKey::new(TaskFamily::Task,&value.id),TaskKey::new(TaskFamily::ResultSettlement,&result.result_identity)]);
        let proof=prepare_task_write_tx(tx,&scope(),&keys)?;
        repositories::upsert_task_tx(tx,&value)?;upsert_pending_tx(tx,&result)?;
        let sequence=source.message_seq.context("actual source sequence")?;
        let admitted=admit_execution(&ExecutionProtocolState::empty("task-agent"),&AdmitExecution{attempt:ExecutionAttempt{
    input_projection: None,
            attempt_id:"original-open-activation".into(),agent_id:"task-agent".into(),source_message_id:Some(source.id.clone()),
            source:ExecutionSource{identity:ExecutionSourceIdentity::QueueMessage{message_id:source.id.clone()},generation:sequence},
            binding:ExecutionBinding::Conversation{interaction_id:source.id.clone()},
            provenance:ExecutionProvenance{origin:ExecutionOrigin::Task,trust:ExecutionTrust::RuntimeInstruction,priority:ExecutionPriority::Normal,correlation_id:None,causation_id:None},
            admitted_fences:AdmittedFences{source_revision:sequence,work_item_source_revision:None,work_item_generation:None,rejoin:None,agent_control_revision:1,host_registry_revision:1},
            state:ExecutionAttemptState::Open,run_id:None,turn_id:None,recovery_of_attempt_id:None,terminal_outcome_id:None,admitted_at:at().to_rfc3339(),terminal_at:None,
        }}).map_err(anyhow::Error::msg)?;
        crate::runtime_db::transitions::persist_state_tx(tx,&admitted.state)?;
        let state=AgentState::new("task-agent");upsert_agent_state_tx(tx,&state)?;
        let facts=register_task_writes_tx(tx,&proof,&keys,&state,&request())?;
        assert!(facts.delta.coverage.unsettled_complete);
        assert!(facts.delta.coverage.unsettled_result_ids.contains(&result.result_identity));
        assert!(facts.delta.coverage.result_metadata[&result.result_identity].activation_open);
        let loaded=load_task_domain_snapshot_tx(tx,&scope(),&request())?.require_current()?;
        let capture=loaded.resident.capture(&request().capture)?;
        assert_eq!(capture.unsettled_for_owner(None,true)?.len(),1);
        assert!(capture.unsettled_for_owner(None,false)?.is_empty());
        assert_eq!(capture.next_recheck_at()?,None);
        Ok(())
    })
}

#[cfg(holon_lib_test_shard = "b")]
#[test]
fn original_v81_cutover_freezes_terminal128_and_never_adopts_later_or_new_incarnation() -> Result<()>
{
    let (_dir, db) = legacy(true, |tx| {
        repositories::upsert_task_tx(tx, &task("fixed-active", TaskStatus::Running))?;
        for i in 0..130 {
            repositories::upsert_task_tx(
                tx,
                &task(&format!("terminal-{i:03}"), TaskStatus::Completed),
            )?;
        }
        Ok(())
    })?;
    db.transaction(|tx| {
        repositories::upsert_task_tx(tx, &task("late-unqualified", TaskStatus::Completed))?;
        let loaded =
            prepare_task_domain_snapshot_tx(tx, &scope(), &request())?.require_current()?;
        assert_eq!(loaded.resident.coverage().terminal.keys.len(), 128);
        assert!(!loaded.resident.coverage().terminal.is_exhaustive);
        assert!(loaded
            .resident
            .coverage()
            .active_task_ids
            .contains("fixed-active"));
        let mut explicit = request();
        explicit
            .capture
            .required_keys
            .insert(TaskKey::new(TaskFamily::Task, "late-unqualified"));
        assert!(prepare_task_domain_snapshot_tx(tx, &scope(), &explicit).is_err());
        let mut deleting = identity();
        deleting.status = AgentRegistryStatus::Deleting;
        upsert_agent_identity_tx(tx, &deleting)?;
        assert!(matches!(
            prepare_task_domain_snapshot_tx(tx, &scope(), &request())?,
            TaskBootstrapSnapshot::Retired { .. }
        ));
        let keys = BTreeSet::from([TaskKey::new(TaskFamily::Task, "fixed-active")]);
        assert!(prepare_task_write_tx(tx, &scope(), &keys).is_err());
        let proof = prepare_original_task_cleanup_tx(tx, &scope(), &keys)?;
        preflight_task_write_snapshot_tx(tx, &proof, &request())?.require_current()?;
        let mut successor = identity();
        successor.incarnation = 2;
        assert!(upsert_agent_identity_tx(tx, &successor).is_err());
        clear_task_snapshot_metadata(tx)?;
        upsert_agent_identity_tx(tx, &successor)?;
        let next = InputEvidenceScope {
            agent_id: scope().agent_id,
            identity_incarnation: 2,
        };
        assert!(matches!(
            prepare_task_domain_snapshot_tx(tx, &scope(), &request())?,
            TaskBootstrapSnapshot::Retired { .. }
        ));
        let current = prepare_task_domain_snapshot_tx(tx, &next, &request())?.require_current()?;
        assert!(current.resident.coverage().active_task_ids.is_empty());
        assert!(current.resident.coverage().terminal.keys.is_empty());
        assert!(prepare_task_write_tx(tx, &next, &keys).is_err());
        Ok(())
    })
}

#[cfg(holon_lib_test_shard = "b")]
#[test]
fn final_publication_failure_rolls_back_original_task_and_metadata() -> Result<()> {
    let (_dir, db) = fresh()?;
    let birth_floor = |tx: &Transaction<'_>| -> Result<Option<i64>> {
        Ok(tx.query_row(
            "SELECT last_value FROM runtime_sequences WHERE domain='task_birth' AND scope_key=?1",
            [scope().agent_id],
            |r| r.get(0),
        ).optional()?)
    };
    db.transaction(|tx| {
        tx.execute_batch(
            "CREATE TRIGGER fail_task_publication
             BEFORE UPDATE OF task_publication_revision ON tasks
             WHEN NEW.task_id='must-rollback'
             BEGIN SELECT RAISE(ABORT,'task publication fault'); END;",
        )?;
        Ok(())
    })?;
    let before = db.transaction(|tx| Ok((current_coverage(tx, &scope())?, birth_floor(tx)?)))?;
    let error = db
        .transaction(|tx| write_task(tx, &task("must-rollback", TaskStatus::Running)))
        .unwrap_err();
    assert!(format!("{error:#}").contains("task publication fault"));
    db.transaction(|tx| {
        assert_eq!(
            tx.query_row(
                "SELECT COUNT(*) FROM tasks WHERE task_id='must-rollback'",
                [],
                |r| r.get::<_, i64>(0)
            )?,
            0
        );
        assert_eq!((current_coverage(tx, &scope())?, birth_floor(tx)?), before);
        Ok(())
    })
}

#[cfg(holon_lib_test_shard = "b")]
#[test]
fn explicit_absence_is_not_unknown_and_pruned_id_cannot_be_revived() -> Result<()> {
    let (_dir, db) = fresh()?;
    db.transaction(|tx| write_task(tx, &task("prunable", TaskStatus::Completed)))?;
    let before = db
        .transaction(|tx| {
            prepare_task_domain_snapshot_tx(tx, &scope(), &request())?.require_current()
        })?
        .resident;
    let removed = db.transaction(|tx| {
        let keys = BTreeSet::from([TaskKey::new(TaskFamily::Task, "prunable")]);
        let proof = prepare_task_write_tx(tx, &scope(), &keys)?;
        tx.execute("DELETE FROM tasks WHERE task_id='prunable'", [])?;
        let mut explicit = request();
        explicit
            .capture
            .required_keys
            .insert(TaskKey::new(TaskFamily::Task, "prunable"));
        register_task_writes_tx(tx, &proof, &keys, &AgentState::new("task-agent"), &explicit)
    })?;
    let mut policy = request().capture;
    policy
        .required_keys
        .insert(TaskKey::new(TaskFamily::Task, "prunable"));
    let after = before.with_committed(&removed.delta)?;
    assert!(after
        .capture(&policy)?
        .lookup(&TaskKey::new(TaskFamily::Task, "prunable"))?
        .is_none());
    db.transaction(|tx| {
        assert!(prepare_task_write_tx(tx, &scope(), &policy.required_keys).is_err());
        let mut explicit = request();
        explicit
            .capture
            .required_keys
            .insert(TaskKey::new(TaskFamily::Task, "never-existed"));
        let captured = prepare_task_domain_snapshot_tx(tx, &scope(), &explicit)?
            .require_current()?
            .resident
            .capture(&explicit.capture)?;
        assert!(captured
            .lookup(&TaskKey::new(TaskFamily::Task, "never-existed"))?
            .is_none());
        assert!(captured
            .lookup(&TaskKey::new(TaskFamily::Task, "unobserved"))
            .is_err());
        Ok(())
    })
}

#[cfg(holon_lib_test_shard = "b")]
#[test]
fn same_millis_canonical_change_advances_locator_and_fences_stale_writer() -> Result<()> {
    let (_dir, db) = fresh()?;
    let original = task("same-millis", TaskStatus::Running);
    let key = TaskKey::new(TaskFamily::Task, &original.id);
    let keys = BTreeSet::from([key.clone()]);
    let first = db.transaction(|tx| write_task(tx, &original))?;
    let stale = db.transaction(|tx| prepare_task_write_tx(tx, &scope(), &keys))?;
    let old = &first
        .delta
        .records
        .iter()
        .find(|x| x.locator.key == key)
        .unwrap()
        .locator;
    let mut value = original.clone();
    value.summary = Some("changed without changing timestamp".into());
    let next = db.transaction(|tx| write_task(tx, &value))?;
    let actual = &next
        .delta
        .records
        .iter()
        .find(|x| x.locator.key == key)
        .unwrap()
        .locator;
    assert!(actual.revision > old.revision);

    let error = db
        .transaction(|tx| {
            assert!(repositories::upsert_task_tx(tx, &original)?);
            register_task_writes_tx(
                tx,
                &stale,
                &keys,
                &AgentState::new("task-agent"),
                &request(),
            )
        })
        .unwrap_err();
    assert!(format!("{error:#}").contains("Task finalizer base changed"));

    db.transaction(|tx| {
        assert_eq!(
            publication(tx, &scope(), &key)?,
            Some(TaskPublication {
                revision: actual.revision,
                availability: TaskAvailability::Present,
            })
        );
        assert_eq!(
            stored_on(tx, &scope().agent_id, &key)?.unwrap().fact,
            CanonicalTaskFact::Task(value.clone())
        );
        Ok(())
    })
}

#[cfg(holon_lib_test_shard = "b")]
#[test]
fn final_combined_body_metadata_above_legacy_hint_commits_canonical_and_coverage() -> Result<()> {
    let (_dir, db) = fresh()?;
    let scope = scope();
    let before = db.transaction(|tx| Ok(current_coverage(tx, &scope)?.unwrap().revision))?;
    let value = task("above-legacy-hint", TaskStatus::Running);
    let key = TaskKey::new(TaskFamily::Task, &value.id);
    let keys = BTreeSet::from([key.clone()]);
    let facts = db.transaction(|tx| {
        let proof = prepare_task_write_tx(tx, &scope, &keys)?;
        repositories::upsert_task_tx(tx, &value)?;
        let mut tiny = request();
        tiny.byte_limit = 64;
        register_task_writes_tx(tx, &proof, &keys, &AgentState::new("task-agent"), &tiny)
    })?;
    db.transaction(|tx| {
        assert_eq!(
            stored_on(tx, &scope.agent_id, &key)?.unwrap().fact,
            CanonicalTaskFact::Task(value.clone())
        );
        let (owner, incarnation, revision) = tx.query_row(
            "SELECT owner_agent_id, identity_incarnation, task_publication_revision
             FROM tasks WHERE task_id=?1",
            [&value.id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, u64>(1)?,
                    r.get::<_, u64>(2)?,
                ))
            },
        )?;
        assert_eq!(owner.as_str(), scope.agent_id.as_str());
        assert_eq!(incarnation, scope.identity_incarnation);
        assert_eq!(revision, facts.delta.revision);
        assert!(facts.delta.revision > before);
        let coverage = current_coverage(tx, &scope)?.unwrap();
        assert_eq!(coverage.revision, facts.delta.revision);
        assert!(coverage.active_complete);
        assert!(coverage.active_task_ids.contains(&value.id));
        Ok(())
    })
}

#[cfg(holon_lib_test_shard = "b")]
#[test]
fn finalizer_installs_complete_active_body_despite_narrow_prompt_capture() -> Result<()> {
    let (_dir, db) = fresh()?;
    let before = db
        .transaction(|tx| {
            prepare_task_domain_snapshot_tx(tx, &scope(), &request())?.require_current()
        })?
        .resident;
    let value = task("new-running", TaskStatus::Running);
    let keys = BTreeSet::from([TaskKey::new(TaskFamily::Task, &value.id)]);
    let mut narrow = request();
    narrow.capture.include_active = false;
    narrow.capture.include_unsettled = false;
    narrow.capture.terminal_limit = 0;
    let facts = db.transaction(|tx| {
        let proof = prepare_task_write_tx(tx, &scope(), &keys)?;
        repositories::upsert_task_tx(tx, &value)?;
        register_task_writes_tx(tx, &proof, &keys, &AgentState::new("task-agent"), &narrow)
    })?;
    assert!(facts.delta.coverage.active_task_ids.contains(&value.id));
    assert!(facts
        .delta
        .records
        .iter()
        .any(|x| x.locator.key == TaskKey::new(TaskFamily::Task, &value.id)));
    let installed = before.with_committed(&facts.delta)?;
    assert!(installed.capture(&narrow.capture)?.records.is_empty());
    let current = installed.capture(&TaskCaptureRequest::current())?;
    assert!(current
        .records
        .iter()
        .any(|x| x.locator.key == TaskKey::new(TaskFamily::Task, &value.id)));
    Ok(())
}

#[cfg(holon_lib_test_shard = "b")]
#[test]
fn full_task_projection_rejects_sql_only_changes_but_keeps_original_slim_semantics() -> Result<()> {
    let (_dir, db) = fresh()?;
    let mut value = task("long-normalized-detail", TaskStatus::Completed);
    value.detail = Some(serde_json::json!({
        "child_agent_id":"original-child",
        "input_target":"i".repeat(9000),
        "output_path":"p".repeat(9000),
        "output_summary":"s".repeat(9000),
        "exit_status":23,
        "terminal_reentry":true,
    }));
    db.transaction(|tx| write_task(tx, &value))?;
    db.transaction(|tx| {
        let key = TaskKey::new(TaskFamily::Task, &value.id);
        let stored = stored_on(tx, "task-agent", &key)?.unwrap();
        assert_eq!(
            stored.fact,
            CanonicalTaskFact::Task(repositories::slim_task_record_for_payload(&value))
        );
        assert!(validate_task_domain_observation_tx(
            tx,
            &scope(),
            current_coverage(tx, &scope())?.unwrap().revision
        )
        .is_ok());
        tx.execute(
            "UPDATE tasks SET child_agent_id='foreign-child' WHERE task_id=?1",
            [&value.id],
        )?;
        assert!(stored_on(tx, "task-agent", &key).is_err());
        Ok(())
    })
}

#[cfg(holon_lib_test_shard = "b")]
#[test]
fn fixed_task_is_owned_before_first_snapshot_preparation() -> Result<()> {
    let (_dir, db) = legacy(true, |tx| {
        repositories::upsert_task_tx(tx, &task("fixed-task", TaskStatus::Completed))?;
        Ok(())
    })?;
    db.transaction(|tx| {
        let key = TaskKey::new(TaskFamily::Task, "fixed-task");
        let original = publication(tx, &scope(), &key)?.unwrap();
        assert_eq!(original.availability, TaskAvailability::Present);
        let current =
            prepare_task_domain_snapshot_tx(tx, &scope(), &request())?.require_current()?;
        let captured = current.resident.capture(&request().capture)?;
        assert_eq!(
            captured.lookup(&key)?.unwrap().locator.revision,
            original.revision
        );
        Ok(())
    })
}

#[cfg(holon_lib_test_shard = "b")]
#[test]
fn unproven_command_parent_turns_remain_strict_roots() -> Result<()> {
    let (_dir, db) = fresh()?;
    let fenced = |id: &str, parent: &str| {
        let mut value = task(id, TaskStatus::Completed);
        value.detail = Some(serde_json::json!({
            "rejoin_obligation_id": value.id,
            "rejoin_generation": 1,
            "parent_turn_id": parent,
        }));
        value
    };
    let unproven = fenced("unproven-command", "turn:legacy-turnless-hint");
    let real = fenced("real-parent-command", "turn:real-parent");
    let foreign = fenced("foreign-parent-command", "turn:foreign-parent");
    db.transaction(|tx| {
        let keys = BTreeSet::from([
            TaskKey::new(TaskFamily::Task, &unproven.id),
            TaskKey::new(TaskFamily::Task, &real.id),
            TaskKey::new(TaskFamily::Task, &foreign.id),
        ]);
        let proof = prepare_task_write_tx(tx, &scope(), &keys)?;
        repositories::upsert_task_tx(tx, &unproven)?;
        repositories::upsert_task_tx(tx, &real)?;
        repositories::upsert_task_tx(tx, &foreign)?;
        let mut parent = crate::types::TurnRecord::new("task-agent", "turn:real-parent", 1);
        parent.created_at = at();
        repositories::upsert_turn_record_tx(tx, &parent)?;
        let mut foreign_parent =
            crate::types::TurnRecord::new("foreign-agent", "turn:foreign-parent", 1);
        foreign_parent.created_at = at();
        repositories::upsert_turn_record_tx(tx, &foreign_parent)?;
        let state = AgentState::new("task-agent");
        register_task_writes_tx(tx, &proof, &keys, &state, &request())?;
        let snapshot =
            prepare_task_domain_snapshot_tx(tx, &scope(), &request())?.require_current()?;
        let key = |id: &str| InputEvidenceKey::new(InputEvidenceFamily::Turn, id);
        assert!(snapshot
            .input_roots
            .contains(&key("turn:legacy-turnless-hint")));
        assert!(snapshot.input_roots.contains(&key("turn:real-parent")));
        assert!(snapshot.input_roots.contains(&key("turn:foreign-parent")));
        assert!(snapshot.turnless_parent_turns.is_empty());
        Ok(())
    })
}

#[cfg(holon_lib_test_shard = "b")]
#[test]
fn non_command_missing_parent_turn_remains_strict_root() -> Result<()> {
    let (_dir, db) = fresh()?;
    let mut value = task("non-command", TaskStatus::Completed);
    value.kind = TaskKind::ActorInvocation;
    value.detail = Some(serde_json::json!({
        "rejoin_obligation_id": value.id,
        "rejoin_generation": 1,
        "parent_turn_id": "turn:missing-non-command-parent",
    }));
    db.transaction(|tx| {
        write_task(tx, &value)?;
        let snapshot =
            prepare_task_domain_snapshot_tx(tx, &scope(), &request())?.require_current()?;
        assert!(snapshot.input_roots.contains(&InputEvidenceKey::new(
            InputEvidenceFamily::Turn,
            "turn:missing-non-command-parent",
        )));
        assert!(snapshot.turnless_parent_turns.is_empty());
        Ok(())
    })
}

#[cfg(holon_lib_test_shard = "b")]
#[test]
fn qualified_command_result_does_not_prove_turnless_birth() -> Result<()> {
    let (_dir, db) = fresh()?;
    db.transaction(|tx| {
        let mut value = task("bound-command", TaskStatus::Completed);
        value.detail = Some(serde_json::json!({
            "rejoin_obligation_id": value.id,
            "rejoin_generation": 1,
            "parent_turn_id": "turn:missing-bound-command-parent",
        }));
        let mut source = MessageEnvelope::new(
            "task-agent",
            MessageKind::TaskResult,
            MessageOrigin::Task {
                task_id: value.id.clone(),
            },
            AuthorityClass::RuntimeInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "completed".into(),
            },
        );
        source.id = "bound-command-result".into();
        source.task_id = Some(value.id.clone());
        source.turn_id = Some("turn:missing-bound-command-parent".into());
        source.created_at = at();
        let (source, _) = append_message_tx(tx, &source)?;
        value.parent_message_id = Some(source.id.clone());
        let result = TaskResultSettlementRecord::pending(&value, &source, at())?.unwrap();
        let keys = BTreeSet::from([
            TaskKey::new(TaskFamily::Task, &value.id),
            TaskKey::new(TaskFamily::ResultSettlement, &result.result_identity),
        ]);
        let proof = prepare_task_write_tx(tx, &scope(), &keys)?;
        repositories::upsert_task_tx(tx, &value)?;
        upsert_pending_tx(tx, &result)?;
        register_task_writes_tx(
            tx,
            &proof,
            &keys,
            &AgentState::new("task-agent"),
            &request(),
        )?;
        let snapshot =
            prepare_task_domain_snapshot_tx(tx, &scope(), &request())?.require_current()?;
        assert!(matches!(
            snapshot.resident.coverage().result_dependencies[&result.result_identity].relation,
            TaskResultDependencyRelation::QualifiedCurrent { .. }
        ));
        assert!(snapshot.input_roots.contains(&InputEvidenceKey::new(
            InputEvidenceFamily::Turn,
            result.source.parent_turn_id().unwrap(),
        )));
        assert!(snapshot.turnless_parent_turns.is_empty());
        Ok(())
    })
}

#[cfg(holon_lib_test_shard = "b")]
#[path = "read_preparation_tests.rs"]
mod read_preparation;

#[cfg(holon_lib_test_shard = "b")]
#[path = "command_creation_tests.rs"]
mod command_creation_tests;

#[cfg(holon_lib_test_shard = "b")]
#[path = "recovery_sources_tests.rs"]
mod recovery_sources_tests;

#[cfg(holon_lib_test_shard = "b")]
#[path = "maintenance_tests.rs"]
mod maintenance_tests;

#[cfg(holon_lib_test_shard = "b")]
#[path = "original_cleanup_tests.rs"]
mod original_cleanup_tests;

#[cfg(holon_lib_test_shard = "b")]
#[path = "startup_metadata_tests.rs"]
mod startup_metadata_tests;

#[cfg(holon_lib_test_shard = "b")]
#[path = "deletion_maintenance_tests.rs"]
mod deletion_maintenance_tests;

#[cfg(holon_lib_test_shard = "b")]
#[path = "metadata_reads_tests.rs"]
mod metadata_reads;
