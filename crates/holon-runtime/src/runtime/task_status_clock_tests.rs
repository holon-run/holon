use super::*;
use crate::runtime::{resident_task::TaskCaptureRequest, RuntimeHandle};
use crate::types::{
    AuthorityClass, ChildAgentWorkspaceMode, MessageBody, Priority, QueueEntryStatus, TaskStatus,
};
use anyhow::Context;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Semaphore;

fn queued_running(runtime: &RuntimeHandle, task: &str) -> Result<Vec<MessageEnvelope>> {
    let connection = runtime.runtime_db().connection()?;
    let mut statement = connection.prepare(
        "SELECT m.payload_json FROM messages m
        JOIN queue_entries q ON q.message_id=m.evidence_id
        WHERE m.kind='task_status' AND json_extract(m.payload_json,'$.task_id')=?1
        AND q.status='queued' ORDER BY m.message_seq,m.created_at,m.message_id",
    )?;
    let rows = statement.query_map([task], |row| row.get::<_, String>(0))?;
    rows.map(|row| Ok(serde_json::from_str(&row?)?)).collect()
}
async fn wait_queued_running(
    runtime: &RuntimeHandle,
    task: &str,
    count: usize,
) -> Result<Vec<MessageEnvelope>> {
    let result = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let rows = queued_running(runtime, task)?;
            if rows.len() == count {
                return Ok(rows);
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
    match result {
        Ok(result) => result,
        Err(error) => Err(error).with_context(|| {
            format!(
                "actual monitor Running QueueAdmit did not settle: {}",
                clock_monitor_diagnostic(runtime, task)
            )
        }),
    }
}
fn clock_monitor_diagnostic(runtime: &RuntimeHandle, task: &str) -> String {
    let source = runtime
        .inner
        .task_handles
        .try_lock()
        .ok()
        .and_then(|handles| {
            handles
                .get(task)
                .and_then(crate::runtime::command_task::ManagedTaskHandle::control_lease)
        })
        .and_then(|lease| lease.original_child().ok().flatten());
    let source=source.map(|source|serde_json::json!({
        "failure":source.clock_monitor_failure_for_test(),
        "binding":source.monitor_binding_confirmed(),
        "finished":source.is_durable_finished(),
        "stage":source.monitor_stage().map(|stage|serde_json::json!({"task":stage.task,"child":stage.child,"detail":stage.detail})),
        "observed":source.observed_terminal().is_some(),
    }));
    format!(
        "bootstrap={:?}; source={source:?}; task={:?}; events={:?}",
        runtime.inner.bootstrap_result.lock().unwrap(),
        runtime.runtime_db().tasks().latest(task),
        runtime.inner.storage.read_recent_events(12)
    )
}
fn clock_input_projection(path: &std::path::Path, id: &str) -> String {
    let read = || -> Result<serde_json::Value> {
        let db = rusqlite::Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        let source:(Option<String>,Option<i64>,String,i64,Option<String>,String)=db.query_row("SELECT m.content_hash,m.message_seq,m.created_at,length(CAST(m.payload_json AS BLOB)),(SELECT a.turn_id FROM conversation_input_assignments a WHERE a.agent_id=m.agent_id AND a.message_id=m.evidence_id),m.payload_json FROM messages m WHERE m.evidence_id=?1",[id],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?,row.get(5)?)))?;
        let mut query=db.prepare("SELECT capture_phase,fingerprint_json FROM input_evidence_seed_membership WHERE family='message' AND record_id=?1 ORDER BY seed_id,capture_phase")?;
        let seed = query
            .query_map([id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let mut query=db.prepare("SELECT qualification,fingerprint_json FROM input_evidence_current WHERE family='message' AND record_id=?1")?;
        let current = query
            .query_map([id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let mut query=db.prepare("SELECT domain,import_status,canonical_source FROM storage_domains WHERE domain IN ('turn_records','evidence','messages','context_episode_anchors') ORDER BY domain")?;
        let domains = query
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(serde_json::json!({"source":source,"seed":seed,"current":current,"domains":domains}))
    };
    match read() {
        Ok(value) => value.to_string(),
        Err(error) => format!("projection observation failed: {error:#}"),
    }
}
// enqueue returns its normalized admission DTO; the writer allocates the
// canonical sequence in the actual qualified Input fact.
async fn actual_accepted_running_message(
    runtime: &RuntimeHandle,
    id: &str,
) -> Result<MessageEnvelope> {
    let owner = runtime.begin_mutation().await?;
    let inputs = owner.capture_input_evidence()?;
    let key = InputEvidenceKey::new(InputEvidenceFamily::Message, id);
    let qualified = inputs
        .lookup(&key)?
        .context("actual accepted Running Input absent")?;
    let PreparedInputEvidence::Message(message) = &qualified.record else {
        anyhow::bail!("actual Running Input has another family");
    };
    assert_eq!(message.id, id);
    assert!(message.message_seq.is_some_and(|seq| seq > 0));
    Ok(message.clone())
}
async fn wait_terminal(runtime: &RuntimeHandle, task: &str) -> Result<TaskRecord> {
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let read = runtime
                .with_task_publication(|| runtime.capture_current_task_record(task))
                .await?;
            let record = read.record().context("actual monitor Task vanished")?;
            if crate::runtime::task_state_reducer::is_terminal_task_status(&record.status) {
                return Ok(record.clone());
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .with_context(|| {
        format!(
            "actual child monitor did not commit its terminal whole ACK: {}",
            clock_monitor_diagnostic(runtime, task)
        )
    })?
}
fn assert_named_delivery_terminal(
    runtime: &RuntimeHandle,
    task: &TaskRecord,
    child_id: &str,
    delivery_id: &str,
) -> Result<()> {
    let delivery = runtime
        .runtime_db()
        .agent_message_deliveries()
        .latest(delivery_id)?
        .context("original Named invocation delivery missing")?;
    assert_eq!(
        delivery.outcome,
        crate::types::AgentMessageDeliveryOutcome::Accepted
    );
    assert_eq!(delivery.target_agent_id, child_id);
    assert_eq!(
        delivery.caller.caller_agent_id.as_deref(),
        Some(task.agent_id.as_str())
    );
    assert_eq!(
        delivery.caller.current_task_id.as_deref(),
        Some(task.id.as_str())
    );
    assert_eq!(delivery.correlation_id.as_deref(), Some(task.id.as_str()));
    let message_id = delivery
        .message_id
        .as_deref()
        .context("Named delivery has no Message")?;
    let turn_id = delivery
        .turn_id
        .as_deref()
        .context("Named delivery has no actual Turn")?;
    let activation_id = delivery
        .activation_id
        .as_deref()
        .context("Named delivery has no canonical activation")?;
    let detail = task
        .detail
        .as_ref()
        .context("Named terminal Task detail absent")?;
    assert_eq!(detail["delivery_id"], delivery_id);
    assert_eq!(detail["turn_id"], turn_id);
    assert_eq!(detail["activation_id"], activation_id);
    let assigned: usize = runtime.runtime_db().connection()?.query_row(
        "SELECT COUNT(*) FROM conversation_input_assignments
         WHERE agent_id=?1 AND message_id=?2 AND turn_id=?3",
        rusqlite::params![child_id, message_id, turn_id],
        |row| row.get(0),
    )?;
    assert_eq!(
        assigned, 1,
        "only the original delivery's real execution grants an ACK"
    );
    Ok(())
}
// Keep the actual cut's profile/configuration files with its DB. Do not
// follow external links or recreate identities while restoring this fixture.
fn copy_clock_agent_home_tree(from: &std::path::Path, to: &std::path::Path) -> Result<usize> {
    std::fs::create_dir_all(to)?;
    let mut files = 0usize;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let source = entry.path();
        let target = to.join(entry.file_name());
        if kind.is_dir() {
            files = files
                .checked_add(copy_clock_agent_home_tree(&source, &target)?)
                .context("clock AgentHome file count overflow")?;
        } else {
            anyhow::ensure!(
                kind.is_file(),
                "clock AgentHome cut contains a non-regular entry: {}",
                source.display()
            );
            std::fs::copy(&source, &target)?;
            files = files
                .checked_add(1)
                .context("clock AgentHome file count overflow")?;
        }
    }
    Ok(files)
}

#[tokio::test]
async fn accepted_old_running_after_real_restart_preserves_new_original_monitor_birth() -> Result<()>
{
    actual_restart_clock().await
}
fn actual_restart_clock() -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send>>
{
    Box::pin(async {
        let home = tempfile::tempdir()?;
        std::fs::write(
            home.path().join("config.json"),
            r#"{"model":{"default":"openai/gpt-5.4"}}"#,
        )?;
        let mut config = crate::config::AppConfig::load_with_home(Some(home.path().to_path_buf()))?;
        config.default_agent_id = "default".into();
        config.user_home_dir = Some(home.path().to_path_buf());
        let old_host = crate::host::RuntimeHost::new_with_provider(
            config.clone(),
            Arc::new(crate::provider::StubProvider::new("actual child completed")),
        )?;
        let old_gate = Arc::new(Semaphore::new(0));
        old_host.set_clock_recovery_dispatch_gate_for_test("default", old_gate.clone());
        let parent = old_host.default_runtime().await?;
        let target = old_host
            .create_named_agent("clock-restart-target", None)
            .await?;
        let child = old_host.get_public_agent(&target.agent_id).await?;
        let old_child_gate = Arc::new(Semaphore::new(0));
        child.set_clock_recovery_dispatch_gate_for_test(old_child_gate.clone());
        assert_eq!(parent.agent_state().await?.current_turn_id, None);
        let task = parent
            .create_agent_invocation_task(
                "real restart monitor".into(),
                "complete this actual child invocation".into(),
                AuthorityClass::OperatorInstruction,
                Some(target.agent_id.clone()),
                false,
                ChildAgentWorkspaceMode::Inherit,
            )
            .await?;
        let born = task.created_at;
        assert_eq!(
            crate::runtime::tasks::unbound_task_rejoin_generation(&task),
            Some(1)
        );
        assert!(
            task.rejoin_fence().is_err(),
            "actual creator has no parent Turn yet"
        );
        let spawned = old_host
            .bridge()
            .invoke_existing_agent(
                &task,
                &target.agent_id,
                "complete this actual child invocation".into(),
                AuthorityClass::OperatorInstruction,
            )
            .await?;
        let delivery_id = spawned
            .delivery_id
            .clone()
            .context("Named invocation delivery absent")?;
        parent
            .start_agent_invocation_monitor(
                task.clone(),
                AuthorityClass::OperatorInstruction,
                false,
                target.agent_id.clone(),
                spawned.child_turn_baseline,
                Some(delivery_id.clone()),
                spawned.task_detail,
                false,
            )
            .await?;
        let old_running = wait_queued_running(&parent, &task.id, 1).await?.remove(0);
        assert!(old_running.message_seq.is_some_and(|seq| seq > 0));
        assert_eq!(
            parent
                .inner
                .control_cancellations
                .original_child_running_status_clock(&old_running)?,
            Some(born)
        );
        assert_eq!(
            parent
                .runtime_db()
                .queue_entries()
                .latest(&old_running.id)?
                .unwrap()
                .status,
            QueueEntryStatus::Queued
        );
        assert_eq!(parent.agent_state().await?.current_run_id, None);
        let starts: usize = parent.runtime_db().connection()?.query_row(
            "SELECT COUNT(*) FROM dispatch_memory_checkpoints WHERE source_message_id=?1",
            [&old_running.id],
            |row| row.get(0),
        )?;
        assert_eq!(starts, 0, "the durable cut is before any Claim/Start");
        let db_path = old_host.runtime_db().path().to_path_buf();
        // VACUUM INTO produces an integrity-checked, consistent actual DB cut,
        // including all Queue/Input/Task whole ACKs, never reconstructed DTOs.
        let cut = old_host
            .runtime_db()
            .create_verified_backup("running-clock-crash-cut")
            .context("create and integrity-check the actual Running crash cut")?;
        // The target is reusable only with its actual AgentHome as well as its
        // Active identity. Save the same cut before either old Runtime resumes.
        let agent_homes_cut = tempfile::tempdir()?;
        assert!(config.agent_root_dir().join(&target.agent_id).is_dir());
        let original_home_files =
            copy_clock_agent_home_tree(&config.agent_root_dir(), agent_homes_cut.path())?;
        assert!(original_home_files > 0);
        old_gate.add_permits(1024);
        old_child_gate.add_permits(1024);
        let old_terminal = wait_terminal(&parent, &task.id).await?;
        assert_eq!(old_terminal.status, TaskStatus::Completed);
        assert_named_delivery_terminal(&parent, &old_terminal, &target.agent_id, &delivery_id)?;
        old_host.shutdown().await?;
        drop(child);
        drop(parent);
        drop(old_host);
        // The verified image is restored to a distinct inode/home. Even a
        // retained closed writer connection cannot replay its old WAL here.
        let recovered_home = tempfile::tempdir()?;
        std::fs::write(
            recovered_home.path().join("config.json"),
            r#"{"model":{"default":"openai/gpt-5.4"}}"#,
        )?;
        config.data_dir = recovered_home.path().join(".holon");
        config.user_home_dir = Some(recovered_home.path().to_path_buf());
        let restored_home_files =
            copy_clock_agent_home_tree(agent_homes_cut.path(), &config.agent_root_dir())?;
        assert_eq!(restored_home_files, original_home_files);
        assert!(config.agent_root_dir().join(&target.agent_id).is_dir());
        let restored_path = config.runtime_db_path();
        assert_ne!(restored_path, db_path);
        std::fs::create_dir_all(restored_path.parent().unwrap())?;
        let copied = std::fs::copy(&cut, &restored_path)
            .context("restore the verified Running cut into a fresh database path")?;
        assert_eq!(copied, std::fs::metadata(&cut)?.len());
        let host = crate::host::RuntimeHost::new_with_provider(
            config,
            Arc::new(crate::provider::StubProvider::new(
                "actual restarted child completed",
            )),
        )
        .context("open the restored fresh-home Running cut")?;
        let gate = Arc::new(Semaphore::new(0));
        host.set_clock_recovery_dispatch_gate_for_test("default", gate.clone());
        let child_gate = Arc::new(Semaphore::new(0));
        host.set_clock_recovery_dispatch_gate_for_test(&target.agent_id, child_gate.clone());
        assert!(
            host.bridge()
                .reusable_agent_exists(&target.agent_id)
                .await?,
            "actual restored target must satisfy the original reuse predicate"
        );
        let actual_target = host
            .agent_identity_record(&target.agent_id)?
            .context("original cut target identity absent")?;
        assert_eq!(actual_target.incarnation, target.incarnation);
        assert_eq!(actual_target.kind, crate::types::AgentKind::Named);
        assert_eq!(
            actual_target.visibility,
            crate::types::AgentVisibility::Public
        );
        assert_eq!(
            actual_target.ownership(),
            crate::types::AgentOwnership::SelfOwned
        );
        assert_eq!(
            actual_target.status,
            crate::types::AgentRegistryStatus::Active
        );
        host.recover_orphaned_queue_claims_at_startup().await?;
        let parent = host.default_runtime().await?;
        parent.wait_for_bootstrap().await?;
        let statuses = wait_queued_running(&parent, &task.id, 2).await?;
        let old = statuses
            .iter()
            .find(|message| message.id == old_running.id)
            .unwrap();
        let new = statuses
            .iter()
            .find(|message| message.id != old_running.id)
            .unwrap();
        assert_eq!(
            old, &old_running,
            "actual accepted old input survives the restart cut"
        );
        assert_eq!(
            parent
                .inner
                .control_cancellations
                .original_child_running_status_clock(old)?,
            None
        );
        assert_eq!(
            parent
                .inner
                .control_cancellations
                .original_child_running_status_clock(new)?,
            Some(born),
            "only the new original monitor has this transient seal"
        );
        let new_running_id = new.id.clone();
        {
            let owner = parent.begin_mutation().await?;
            let tasks = owner.capture_tasks(&TaskCaptureRequest::current())?;
            let inputs = owner.capture_input_evidence()?;
            let parsed = crate::runtime::tasks::task_from_message(old, "default")?;
            assert_ne!(
                parsed.created_at, born,
                "generic parser alone cannot supply original birth"
            );
            let proof = qualify(&inputs, &tasks, old, &parsed, None)?.unwrap();
            assert_eq!(proof.created_at(), born);
            let mut preserved = parsed.clone();
            proof.preserve_rejoin_shape(&mut preserved);
            assert_eq!(
                crate::runtime::tasks::unbound_task_rejoin_generation(&preserved),
                Some(1)
            );
            for case in [
                "foreign_owner",
                "different_kind",
                "different_work",
                "different_recovery",
                "different_generation",
                "different_parent",
            ] {
                let mut changed = parsed.clone();
                match case {
                    "foreign_owner" => changed.agent_id = "foreign-parent".into(),
                    "different_kind" => changed.kind = TaskKind::ChildAgentTask,
                    "different_work" => changed.work_item_id = Some("foreign-work".into()),
                    "different_recovery" => changed.recovery = None,
                    "different_generation" => {
                        changed.detail.as_mut().unwrap()["rejoin_generation"] = serde_json::json!(2)
                    }
                    "different_parent" => {
                        changed.detail.as_mut().unwrap()["parent_turn_id"] =
                            serde_json::json!("foreign-parent-turn")
                    }
                    _ => unreachable!(),
                }
                assert!(
                    qualify(&inputs, &tasks, old, &changed, None).is_err(),
                    "{case}"
                );
            }
            let mut pruned = owner.capture_input_evidence()?;
            let old_key = InputEvidenceKey::new(InputEvidenceFamily::Message, &old.id);
            pruned
                .records
                .retain(|record| record.locator.key != old_key);
            pruned.unavailable.insert(old_key);
            assert!(
                qualify(&pruned, &tasks, old, &parsed, None).is_err(),
                "unavailable accepted source cannot grant a clock"
            );
            // Neither an arbitrary timestamp/header nor a foreign address can
            // borrow the exact accepted Message locator to mint a clock.
            let mut foreign = old.clone();
            foreign.metadata.as_mut().unwrap()["task_created_at"] =
                serde_json::json!(born - chrono::Duration::days(20));
            assert!(qualify(&inputs, &tasks, &foreign, &parsed, None).is_err());
            foreign.id = crate::ids::message_id();
            assert!(qualify(&inputs, &tasks, &foreign, &parsed, None).is_err());
            let mut incomplete = owner.capture_tasks(&TaskCaptureRequest::current())?;
            incomplete.coverage.active_complete = false;
            assert!(matches!(
                qualify(&inputs, &incomplete, old, &parsed, None)
                    .err()
                    .unwrap()
                    .downcast_ref::<TaskReadError>(),
                Some(TaskReadError::IncompleteActive)
            ));
        }
        gate.add_permits(1);
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                if parent
                    .runtime_db()
                    .queue_entries()
                    .latest(&old_running.id)?
                    .unwrap()
                    .status
                    == QueueEntryStatus::Processed
                {
                    return Ok::<(), anyhow::Error>(());
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .context("old Running did not take the actual Start/common Finish path")??;
        let current = parent.capture_current_task_record(&task.id)?;
        let current_task = current.record().unwrap();
        assert_eq!(current_task.created_at, born);
        assert_eq!(current_task.recovery, task.recovery);
        assert_eq!(current_task.work_item_id, task.work_item_id);
        assert_eq!(current_task.rejoin_fence().ok(), task.rejoin_fence().ok());
        drop(current);
        assert_eq!(
            parent
                .runtime_db()
                .queue_entries()
                .latest(&new_running_id)?
                .unwrap()
                .status,
            QueueEntryStatus::Queued
        );
        // The newly recovered original producer reports a real child Turn
        // before its own new Running status gets any processing permit.
        child_gate.add_permits(1024);
        let terminal = wait_terminal(&parent, &task.id).await?;
        assert_eq!(terminal.status, TaskStatus::Completed);
        assert_eq!(terminal.created_at, born);
        assert_named_delivery_terminal(&parent, &terminal, &target.agent_id, &delivery_id)?;
        assert_eq!(
            parent
                .runtime_db()
                .queue_entries()
                .latest(&new_running_id)?
                .unwrap()
                .status,
            QueueEntryStatus::Queued
        );
        let child_receipts: usize = parent.runtime_db().connection()?.query_row(
            "SELECT COUNT(*) FROM input_mutation_receipts WHERE family='task'
             AND json_extract(outcome_json,'$.result.kind')='child_task_terminal'
             AND json_extract(outcome_json,'$.result.ack.original.admitted.key.id')=?1",
            [&task.id],
            |row| row.get(0),
        )?;
        assert_eq!(
            child_receipts, 1,
            "actual recovered source commits one whole terminal ACK"
        );
        parent.runtime_db().transaction(|tx| {
            let raw: String = tx.query_row("SELECT prepared_json FROM input_mutation_receipts
                WHERE family='task' AND json_extract(outcome_json,'$.result.kind')='child_task_terminal'
                AND json_extract(outcome_json,'$.result.ack.original.admitted.key.id')=?1", [&task.id], |row| row.get(0))?;
            let receipt = crate::runtime_db::input_mutation_receipts::lookup_input_mutation_receipt_tx(tx, &serde_json::from_str(&raw)?)?
                .context("actual recovered monitor whole ACK missing")?;
            assert!(matches!(receipt.outcome.result,
                crate::runtime_db::input_mutation_receipts::InputMutationResult::ChildTaskTerminal { .. }));
            Ok(())
        })?;
        gate.add_permits(1024);
        host.shutdown().await?;
        Ok(())
    })
}

#[tokio::test]
async fn actual_message_wait_running_preserves_original_control_lease_through_public_stop(
) -> Result<()> {
    wait_stop_birth(false).await
}
#[tokio::test]
async fn operator_message_wait_running_keeps_qualified_work_binding() -> Result<()> {
    wait_stop_birth(true).await
}
fn wait_stop_birth(
    work_scoped: bool,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send>> {
    Box::pin(async move {
        struct PendingTarget;
        #[async_trait::async_trait]
        impl crate::provider::AgentProvider for PendingTarget {
            async fn complete_turn(
                &self,
                _request: crate::provider::ProviderTurnRequest,
            ) -> Result<crate::provider::ProviderTurnResponse> {
                std::future::pending().await
            }
        }
        let home = tempfile::tempdir()?;
        std::fs::write(
            home.path().join("config.json"),
            r#"{"model":{"default":"openai/gpt-5.4"}}"#,
        )?;
        let mut config = crate::config::AppConfig::load_with_home(Some(home.path().to_path_buf()))?;
        config.default_agent_id = "default".into();
        config.user_home_dir = Some(home.path().to_path_buf());
        let host = crate::host::RuntimeHost::new_with_provider(config, Arc::new(PendingTarget))?;
        let gate = Arc::new(Semaphore::new(0));
        host.set_clock_recovery_dispatch_gate_for_test("default", gate.clone());
        let parent = host.default_runtime().await?;
        let work = if work_scoped {
            let work = parent
                .create_work_item("original message wait owner".into(), None, None, Vec::new())
                .await?;
            let mut mutation = parent.begin_mutation().await?;
            mutation.state.current_turn_work_item_id = Some(work.id.clone());
            mutation.persist_state(&parent.inner.storage).await?;
            Some(work.id)
        } else {
            None
        };
        let target = host
            .create_named_agent("wait-original-clock-target", None)
            .await?;
        let receipt = parent
            .agent_invocation_service()
            .invoke(crate::types::InvokeAgentRequest {
                target: crate::types::InvokeAgentTarget::ExistingAgent {
                    reply_timeout_ms: None,
                    agent_id: target.agent_id.clone(),
                },
                message: "actual message wait remains waiting until original cancellation".into(),
                authority_class: if work_scoped {
                    AuthorityClass::OperatorInstruction
                } else {
                    AuthorityClass::RuntimeInstruction
                },
            })
            .await?;
        let task_id = receipt.task_handle.task_id;
        let selected = parent.capture_current_task_record(&task_id)?;
        let original = selected
            .record()
            .context("actual Wait registration Task absent")?
            .clone();
        drop(selected);
        assert_eq!(original.kind, TaskKind::AgentMessageWait);
        let lease = parent
            .inner
            .task_handles
            .lock()
            .await
            .get(&task_id)
            .and_then(crate::runtime::command_task::ManagedTaskHandle::control_lease)
            .context("actual Wait monitor did not register its original Control lease")?;
        let original_generation = lease.domain_generation().clone();
        let running = wait_queued_running(&parent, &task_id, 1).await?.remove(0);
        assert_eq!(original.work_item_id, work);
        assert_eq!(running.work_item_id, original.work_item_id, "the original producer must stamp typed Work ownership even with inherited operator authority");
        if work_scoped {
            let owner = parent.begin_mutation().await?;
            let tasks = owner.capture_tasks(&TaskCaptureRequest::current())?;
            let inputs = owner.capture_input_evidence()?;
            let accepted = inputs
                .lookup(&InputEvidenceKey::new(
                    InputEvidenceFamily::Message,
                    &running.id,
                ))?
                .context("accepted Running source missing")?;
            let PreparedInputEvidence::Message(message) = &accepted.record else {
                unreachable!()
            };
            let parsed = crate::runtime::tasks::task_from_message(message, "default")?;
            assert!(qualify(&inputs, &tasks, message, &parsed, None)?.is_some());
        }
        assert_eq!(
            running.metadata.as_ref().unwrap()["task_created_at"],
            serde_json::to_value(original.created_at)?
        );
        if !work_scoped {
            gate.add_permits(1);
            tokio::time::timeout(Duration::from_secs(15), async {
                loop {
                    if parent
                        .runtime_db()
                        .queue_entries()
                        .latest(&running.id)?
                        .unwrap()
                        .status
                        == QueueEntryStatus::Processed
                    {
                        break Ok::<(), anyhow::Error>(());
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .context("real Wait Running did not complete its Start/commonFinish ACK")??;
        }
        let selected = parent
            .with_task_publication(|| parent.capture_current_task_record(&task_id))
            .await?;
        let current = selected.record().unwrap();
        assert_eq!(
            current.status,
            if work_scoped {
                TaskStatus::Queued
            } else {
                TaskStatus::Running
            }
        );
        assert_eq!(current.created_at, original.created_at);
        assert_eq!(current.recovery, original.recovery);
        assert_eq!(
            crate::runtime::tasks::unbound_task_rejoin_generation(current),
            Some(1)
        );
        assert_eq!(lease.domain_generation(), &original_generation);
        drop(selected);
        let stopped = parent
            .stop_task(&task_id, &AuthorityClass::OperatorInstruction)
            .await?;
        assert_eq!(stopped.created_at, original.created_at);
        assert_eq!(stopped.status, TaskStatus::Cancelled);
        assert!(lease.cancellation_requested());
        tokio::time::timeout(Duration::from_secs(15), lease.join())
            .await
            .context("original Wait lease did not physically join")??;
        tokio::time::timeout(Duration::from_secs(15),async {
            loop {
                let joined:bool=parent.runtime_db().connection()?.query_row("SELECT EXISTS(SELECT 1 FROM task_stop_effects WHERE agent_id='default' AND task_id=?1 AND physical_state='monitor_joined')",[&task_id],|row|row.get(0))?;
                if joined { return Ok::<(),anyhow::Error>(()); }
                tokio::task::yield_now().await;
            }
        }).await.context("owned original Stop did not ACK real Wait monitor join")??;
        gate.add_permits(1024);
        host.shutdown().await?;
        Ok(())
    })
}

#[tokio::test]
async fn accepted_running_expected_birth_cannot_borrow_a_later_actual_task_generation() -> Result<()>
{
    use crate::runtime::tests::support::LifecycleHarness;
    use crate::types::{AdmissionContext, MessageDeliverySurface};
    let harness = LifecycleHarness::new();
    let runtime = harness.runtime();
    let original = runtime
        .create_agent_invocation_task(
            "original native birth".into(),
            "actual original request".into(),
            AuthorityClass::RuntimeInstruction,
            None,
            false,
            ChildAgentWorkspaceMode::Inherit,
        )
        .await?;
    let mut message = MessageEnvelope::new(
        "default",
        MessageKind::TaskStatus,
        MessageOrigin::Task {
            task_id: original.id.clone(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Background,
        MessageBody::Text {
            text: "actual accepted native Running".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::TaskRejoin,
        AdmissionContext::RuntimeOwned,
    );
    message.task_id = Some(original.id.clone());
    message.work_item_id = original.work_item_id.clone();
    message.metadata = Some(
        serde_json::json!({"task_id":original.id,"task_created_at":original.created_at,"task_kind":original.kind,"task_status":"running","task_recovery":original.recovery,"task_detail":original.detail}),
    );
    let admitted = runtime.enqueue(message).await?;
    let accepted = actual_accepted_running_message(&runtime, &admitted.id).await?;
    {
        let owner = runtime.begin_mutation().await?;
        let tasks = owner.capture_tasks(&TaskCaptureRequest::current())?;
        let inputs = owner.capture_input_evidence()?;
        let parsed = crate::runtime::tasks::task_from_message(&accepted, "default")?;
        assert_eq!(
            qualify(&inputs, &tasks, &accepted, &parsed, None)?
                .unwrap()
                .created_at(),
            original.created_at
        );
        let mut wrong_binding = parsed;
        wrong_binding.work_item_id = Some("work_wrong_binding".into());
        let error = qualify(&inputs, &tasks, &accepted, &wrong_binding, None)
            .err()
            .context("accepted Running status acquired a mismatched binding")?;
        let descriptor = crate::runtime_error::describe_runtime_error(&error);
        assert_eq!(descriptor.domain, RuntimeErrorDomain::Task);
        assert_eq!(descriptor.code, "task_status_binding_mismatch");
        assert!(!descriptor.retryable);
        assert!(descriptor.recovery_hint.is_some());
    }
    for case in [
        "missing",
        "null",
        "malformed",
        "overprecision",
        "different_birth",
    ] {
        let mut bad = accepted.clone();
        bad.id = crate::ids::runtime_id("unassociated_running");
        bad.message_seq = None;
        let metadata = bad.metadata.as_mut().unwrap().as_object_mut().unwrap();
        match case {
            "missing" => {
                metadata.remove("task_created_at");
            }
            "null" => {
                metadata.insert("task_created_at".into(), serde_json::Value::Null);
            }
            "malformed" => {
                metadata.insert("task_created_at".into(), serde_json::json!("not-a-time"));
            }
            "overprecision" => {
                let expected = original
                    .created_at
                    .to_rfc3339_opts(chrono::SecondsFormat::Nanos, true);
                metadata.insert(
                    "task_created_at".into(),
                    serde_json::json!(format!("{}1Z", expected.strip_suffix('Z').unwrap())),
                );
            }
            "different_birth" => {
                metadata.insert(
                    "task_created_at".into(),
                    serde_json::json!(original.created_at + chrono::Duration::nanoseconds(1)),
                );
            }
            _ => unreachable!(),
        }
        let admitted = runtime.enqueue(bad).await?;
        let actual = actual_accepted_running_message(&runtime, &admitted.id).await?;
        let owner = runtime.begin_mutation().await?;
        let tasks = owner.capture_tasks(&TaskCaptureRequest::current())?;
        let inputs = owner.capture_input_evidence()?;
        let parsed = crate::runtime::tasks::task_from_message(&actual, "default")?;
        let error = qualify(&inputs, &tasks, &actual, &parsed, None)
            .err()
            .with_context(|| format!("actual native {case} header acquired a generation"))?;
        let descriptor = crate::runtime_error::describe_runtime_error(&error);
        assert_eq!(descriptor.domain, RuntimeErrorDomain::Task, "{case}");
        assert_eq!(descriptor.code, "task_status_generation_mismatch", "{case}");
        assert!(!descriptor.retryable, "{case}");
        assert!(descriptor.recovery_hint.is_some(), "{case}");

        // White-box legacy compatibility: today's producers always emit a
        // header, so exercise the fallback with a test-only private seal.
        let seal = OriginalRunningSeal(original.created_at);
        let with_seal = qualify(&inputs, &tasks, &actual, &parsed, Some(&seal));
        if case == "missing" {
            assert_eq!(with_seal?.unwrap().created_at(), original.created_at);
        } else {
            let error = with_seal
                .err()
                .context("a seal overrode a present header")?;
            assert_eq!(
                crate::runtime_error::describe_runtime_error(&error).code,
                GENERATION_MISMATCH,
                "{case}"
            );
        }
    }
    let mut changed = original.clone();
    changed.created_at += chrono::Duration::seconds(1);
    changed.updated_at += chrono::Duration::seconds(2);
    runtime
        .persist_task_transition(&changed, "actual_new_task_birth_ack")
        .await?;
    let owner = runtime.begin_mutation().await?;
    let tasks = owner.capture_tasks(&TaskCaptureRequest::current())?;
    let inputs = owner.capture_input_evidence()?;
    let parsed = crate::runtime::tasks::task_from_message(&accepted, "default")?;
    let error = qualify(&inputs, &tasks, &accepted, &parsed, None)
        .err()
        .context("old accepted Source borrowed new actual Task birth")?;
    let descriptor = crate::runtime_error::describe_runtime_error(&error);
    assert_eq!(descriptor.code, "task_status_generation_mismatch");
    assert!(!descriptor.retryable);
    let CanonicalTaskFact::Task(actual) = &tasks
        .lookup(&TaskKey::new(TaskFamily::Task, &original.id))?
        .unwrap()
        .fact
    else {
        unreachable!()
    };
    assert_eq!(actual.created_at, changed.created_at);
    assert_eq!(
        inputs
            .lookup(&InputEvidenceKey::new(
                InputEvidenceFamily::Message,
                &accepted.id
            ))?
            .unwrap()
            .record,
        PreparedInputEvidence::Message(accepted)
    );
    Ok(())
}

#[tokio::test]
async fn v81_running_without_header_is_dropped_after_shadow_drop_and_recovery_advances(
) -> Result<()> {
    v81_running_restart().await
}
fn v81_running_restart() -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send>>
{
    Box::pin(async {
        use crate::runtime_db::{
            agent_message_delivery, evidence,
            migrations::{apply_migration, ensure_migration_table, MIGRATIONS},
            repositories,
            task_snapshot::retired_tables_test_support::{
                drop_retired_task_tables, ensure_retired_task_tables_absent,
            },
        };
        use crate::types::{
            AdmissionContext, AgentIdentityRecord, AgentKind, AgentLifecycleDisposition,
            AgentMessageCallerContext, AgentMessagePrincipalKind, AgentMessageSendRequest,
            AgentOwnership, AgentProfilePreset, AgentState, AgentVisibility,
            MessageDeliverySurface, QueueEntryRecord, TaskRecoverySpec,
        };
        let home = tempfile::tempdir()?;
        std::fs::write(
            home.path().join("config.json"),
            r#"{"model":{"default":"openai/gpt-5.4"}}"#,
        )?;
        let mut config = crate::config::AppConfig::load_with_home(Some(home.path().to_path_buf()))?;
        config.default_agent_id = "default".into();
        config.user_home_dir = Some(home.path().to_path_buf());
        let (born, child_id, task, running, delivery_id) = {
            std::fs::create_dir_all(config.runtime_db_path().parent().unwrap())?;
            let mut connection = rusqlite::Connection::open(config.runtime_db_path())?;
            ensure_migration_table(&connection)?;
            for migration in MIGRATIONS
                .iter()
                .filter(|migration| migration.version <= 81)
            {
                apply_migration(&mut connection, migration)?;
            }
            let born: DateTime<Utc> = "2026-10-01T00:00:00.123456789Z".parse()?;
            let child_id = "v81-running-target";
            let mut task = TaskRecord {
                id: "v81-noheader-running-task".into(),
                agent_id: "default".into(),
                kind: TaskKind::ActorInvocation,
                status: TaskStatus::Queued,
                created_at: born,
                updated_at: born,
                parent_message_id: None,
                work_item_id: None,
                summary: Some("original v81 pending invocation".into()),
                detail: Some(
                    serde_json::json!({"rejoin_obligation_id":"v81-noheader-running-task","rejoin_generation":1,"target_agent_id":child_id,"target_identity_incarnation":1,"child_turn_baseline":0}),
                ),
                recovery: Some(TaskRecoverySpec::AgentInvocation {
                    summary: "original v81 pending invocation".into(),
                    prompt: "complete original v81 child".into(),
                    authority_class: AuthorityClass::RuntimeInstruction,
                    target_agent_id: Some(child_id.into()),
                    created_new_subagent: false,
                    workspace_mode: ChildAgentWorkspaceMode::Inherit,
                    lifecycle_disposition: AgentLifecycleDisposition::Retain,
                }),
            };
            // Released Host::invoke_existing_agent used this delivery route,
            // not an unrelated OperatorPrompt or a private-child source.
            let mut invocation = crate::runtime::AgentMessageDeliveryService::prepare(
                AgentMessageSendRequest {
                    target_agent_id: child_id.into(),
                    content: MessageBody::Text {
                        text: "complete original v81 child".into(),
                    },
                    client_idempotency_key: task.id.clone(),
                    correlation_id: Some(task.id.clone()),
                    causation_id: task.parent_message_id.clone(),
                    requested_priority: Some(Priority::Normal),
                    forward: false,
                    reply_context_id: None,
                },
                AgentMessageCallerContext {
                    caller_principal: "agent:default".into(),
                    caller_agent_id: Some("default".into()),
                    principal_kind: AgentMessagePrincipalKind::PeerAgent,
                    route: "agent_invocation".into(),
                    origin: MessageOrigin::Task {
                        task_id: task.id.clone(),
                    },
                    authority_class: AuthorityClass::RuntimeInstruction,
                    delivery_surface: MessageDeliverySurface::RuntimeSystem,
                    admission_context: AdmissionContext::RuntimeOwned,
                    current_turn_id: None,
                    current_task_id: Some(task.id.clone()),
                    current_work_item_id: None,
                    inherited_routing_context: None,
                    routing_activation_id: None,
                },
            )?;
            let delivery_id = invocation.record.delivery_id.clone();
            invocation.message.metadata.as_mut().unwrap()["agent_message_reply_expectation"] = serde_json::json!({
                "mode": "required",
                "sender_agent_id": task.agent_id,
                "waiting_task_id": task.id,
                "request_message_id": invocation.message.id,
                "request_delivery_id": delivery_id,
                "completion_policy": "first_followup_durable_message",
            });
            invocation.message.turn_id = Some("turn-v81-named-delivery-hint".into());
            invocation.message.normalize_admission_fields();
            let detail = task.detail.as_mut().unwrap();
            detail["delivery_id"] = serde_json::json!(delivery_id);
            detail["delivery_state"] = serde_json::json!("queued");
            detail["target_agent_kind"] = serde_json::json!(AgentKind::Named);
            detail["target_agent_visibility"] = serde_json::json!(AgentVisibility::Public);
            detail["target_agent_ownership"] = serde_json::json!(AgentOwnership::SelfOwned);
            detail["target_agent_profile_preset"] =
                serde_json::json!(AgentProfilePreset::PublicNamed);
            detail["created_new_subagent"] = serde_json::json!(false);
            let mut running = MessageEnvelope::new(
                "default",
                MessageKind::TaskStatus,
                MessageOrigin::Task {
                    task_id: task.id.clone(),
                },
                AuthorityClass::RuntimeInstruction,
                Priority::Background,
                MessageBody::Text {
                    text: "original v81 monitor running before restart".into(),
                },
            )
            .with_admission(
                MessageDeliverySurface::TaskRejoin,
                AdmissionContext::RuntimeOwned,
            );
            running.id = "v81-noheader-pending-running".into();
            // Released enqueue allocated a hint before any actual Turn/claim.
            running.turn_id = Some("turn-v81-noheader-pending-running".into());
            running.task_id = Some(task.id.clone());
            running.created_at = born + chrono::Duration::seconds(1);
            running.metadata = Some(
                serde_json::json!({"task_id":task.id,"task_kind":task.kind,"task_status":"running","task_summary":task.summary,"task_recovery":task.recovery,"task_detail":task.detail}),
            );
            // The released ingress normalized admission fields before its
            // typed writer, as later legacy import also expects.
            running.normalize_admission_fields();
            // Model the actual released v81 Task/Message/Queue writer transaction.
            // No current-schema alias, receipt, Turn, claim or owner is synthesized.
            let tx = connection.transaction()?;
            // The released v81 Runtime constructor completed these derived
            // imports before accepting a native pending Message. They are
            // empty at that boundary; the allocated hint is not a Turn.
            let empty:(i64,i64)=tx.query_row("SELECT (SELECT COUNT(*) FROM turn_records),(SELECT COUNT(*) FROM conversation_input_assignments)",[],|row|Ok((row.get(0)?,row.get(1)?)))?;
            assert_eq!(empty, (0, 0));
            for domain in ["context_episode_anchors", "turn_records", "evidence"] {
                tx.execute("INSERT INTO storage_domains(domain,schema_version,import_status,canonical_source,updated_at) VALUES(?1,1,'complete','db',?2)",rusqlite::params![domain,repositories::timestamp(born)])?;
            }
            for id in ["default", child_id] {
                // Released Named creation installed its real home before identity.
                let agent_home = config.agent_root_dir().join(id);
                crate::agent_template::ensure_agent_home_layout(&agent_home)?;
                assert!(agent_home.join("memory/self.md").is_file());
                assert!(agent_home.join(".holon/state").is_dir());
                evidence::upsert_agent_identity_tx(
                    &tx,
                    &AgentIdentityRecord::new(
                        id,
                        AgentKind::Named,
                        AgentVisibility::Public,
                        AgentOwnership::SelfOwned,
                        AgentProfilePreset::PublicNamed,
                        None,
                        None,
                    ),
                )?;
                let state = AgentState::new(id);
                evidence::upsert_agent_state_tx(&tx, &state)?;
            }
            // These admission and insert writers already existed at schema 81.
            // Their real policy decision and durable delivery share this native
            // Message/Queue transaction; no current Input receipt is inserted.
            let decision =
                agent_message_delivery::prepare_delivery_admission_tx(&tx, &invocation.record)?;
            let agent_message_delivery::AgentMessageDeliveryAdmissionDecision::Queue {
                record,
                replace_existing: false,
            } = decision
            else {
                anyhow::bail!(
                    "released Named invocation did not receive a fresh delivery admission"
                );
            };
            let current_receipts: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master
                 WHERE type='table' AND name='input_mutation_receipts')",
                [],
                |row| row.get(0),
            )?;
            assert!(
                !current_receipts,
                "schema 81 has no current Input receipt writer"
            );
            running.created_at = Utc::now();
            task.updated_at = running.created_at;
            agent_message_delivery::insert_delivery_tx(&tx, &record)?;
            let (request, _) = evidence::append_message_tx(&tx, &invocation.message)?;
            repositories::upsert_queue_entry_tx(
                &tx,
                &QueueEntryRecord {
                    message_id: request.id.clone(),
                    agent_id: child_id.into(),
                    priority: request.priority,
                    status: QueueEntryStatus::Queued,
                    created_at: request.created_at,
                    updated_at: request.created_at,
                },
            )?;
            repositories::upsert_task_tx(&tx, &task)?;
            let (running, _) = evidence::append_message_tx(&tx, &running)?;
            repositories::upsert_queue_entry_tx(
                &tx,
                &QueueEntryRecord {
                    message_id: running.id.clone(),
                    agent_id: "default".into(),
                    priority: Priority::Background,
                    status: QueueEntryStatus::Queued,
                    created_at: running.created_at,
                    updated_at: running.created_at,
                },
            )?;
            let no_actual_turn:(i64,i64)=tx.query_row("SELECT (SELECT COUNT(*) FROM turn_records),(SELECT COUNT(*) FROM conversation_input_assignments)",[],|row|Ok((row.get(0)?,row.get(1)?)))?;
            assert_eq!(
                no_actual_turn,
                (0, 0),
                "native QueueAdmit must not execute the preallocated hint"
            );
            tx.commit()?;
            let version: i64 =
                connection.query_row("SELECT MAX(version) FROM schema_migrations", [], |row| {
                    row.get(0)
                })?;
            assert_eq!(version, 81);
            assert!(running
                .metadata
                .as_ref()
                .unwrap()
                .get("task_created_at")
                .is_none());
            assert!(running.message_seq.is_some_and(|seq| seq > 0));
            drop(connection);
            (born, child_id, task, running, delivery_id)
        };
        // Upgrade the released database before removing the retired schema.
        // Reopening, startup recovery and both monitors must run without it.
        let clock_db_path = config.runtime_db_path();
        drop(crate::runtime_db::RuntimeDb::open_and_migrate(
            &clock_db_path,
            config.runtime_db_lock_path(),
        )?);
        {
            let mut connection = rusqlite::Connection::open(&clock_db_path)?;
            // These deliberately absent tables reference one another.
            connection.pragma_update(None, "foreign_keys", false)?;
            let tx = connection.transaction()?;
            drop_retired_task_tables(&tx)?;
            tx.commit()?;
        }
        assert!(config
            .agent_root_dir()
            .join(child_id)
            .join("memory/self.md")
            .is_file());
        let host = crate::host::RuntimeHost::new_with_provider(
            config,
            Arc::new(crate::provider::StubProvider::new(
                "real v81 child completed",
            )),
        )
        .with_context(|| {
            format!(
                "v81 Host open: {}",
                clock_input_projection(&clock_db_path, &running.id)
            )
        })?;
        let assignments:i64=host.runtime_db().connection()?.query_row("SELECT COUNT(*) FROM conversation_input_assignments WHERE agent_id='default' AND message_id=?1",[&running.id],|row|row.get(0))?;
        assert_eq!(
            assignments, 0,
            "opening the cut must preserve the unexecuted hint"
        );
        assert!(
            host.bridge().reusable_agent_exists(child_id).await?,
            "the released Named target must satisfy the original Active+Home reuse predicate"
        );
        let target = host
            .agent_identity_record(child_id)?
            .context("v81 target identity absent")?;
        assert_eq!(target.incarnation, 1);
        assert_eq!(target.status, crate::types::AgentRegistryStatus::Active);
        assert_eq!(target.kind, AgentKind::Named);
        assert_eq!(target.visibility, AgentVisibility::Public);
        assert_eq!(target.ownership(), AgentOwnership::SelfOwned);
        let gate = Arc::new(Semaphore::new(0));
        host.set_clock_recovery_dispatch_gate_for_test("default", gate.clone());
        let child_gate = Arc::new(Semaphore::new(0));
        host.set_clock_recovery_dispatch_gate_for_test(child_id, child_gate.clone());
        host.recover_orphaned_queue_claims_at_startup()
            .await
            .with_context(|| {
                format!(
                    "v81 startup recovery: {}",
                    clock_input_projection(&clock_db_path, &running.id)
                )
            })?;
        let before_runtime = clock_input_projection(&clock_db_path, &running.id);
        let parent = host.default_runtime().await.with_context(|| {
            format!(
                "v81 default Runtime: before={before_runtime}; after={}",
                clock_input_projection(&clock_db_path, &running.id)
            )
        })?;
        let statuses = wait_queued_running(&parent, &task.id, 2).await?;
        let old = statuses
            .iter()
            .find(|message| message.id == running.id)
            .context("original v81 Running lost")?;
        let new = statuses
            .iter()
            .find(|message| message.id != running.id)
            .context("actual recovered monitor did not enqueue its own Running")?;
        assert_eq!(old, &running);
        assert_eq!(
            new.metadata.as_ref().unwrap()["task_created_at"],
            serde_json::to_value(born)?
        );
        assert_eq!(
            parent
                .inner
                .control_cancellations
                .original_child_running_status_clock(old)?,
            None
        );
        assert_eq!(
            parent
                .inner
                .control_cancellations
                .original_child_running_status_clock(new)?,
            Some(born)
        );
        {
            let owner = parent.begin_mutation().await?;
            let selected = owner.capture_tasks(&TaskCaptureRequest::current())?;
            let inputs = owner.capture_input_evidence()?;
            let parsed = crate::runtime::tasks::task_from_message(old, "default")?;
            let error = qualify(&inputs, &selected, old, &parsed, None)
                .err()
                .context("legacy Running acquired a birth without a header or seal")?;
            let descriptor = crate::runtime_error::describe_runtime_error(&error);
            assert_eq!(descriptor.code, GENERATION_MISMATCH);
            assert!(!descriptor.retryable);
        }
        let new_id = new.id.clone();
        gate.add_permits(1);
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                let queue = parent.runtime_db().queue_entries();
                if queue.latest(&running.id)?.unwrap().status == QueueEntryStatus::Dropped
                    && queue.latest(&new_id)?.unwrap().status == QueueEntryStatus::Processed
                {
                    return Ok::<(), anyhow::Error>(());
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .context("legacy Running was not dropped or the recovered Running did not advance")??;
        let events = parent.storage().read_recent_events(usize::MAX)?;
        assert_eq!(
            events
                .iter()
                .filter(|event| {
                    event.kind == "scheduler_authority_input_rejected"
                        && event.data["message_id"] == running.id
                        && event.data["reason"] == GENERATION_MISMATCH
                        && event.data["queue_disposition"] == "dropped"
                })
                .count(),
            1,
        );
        let assignments: i64 = parent.runtime_db().connection()?.query_row(
            "SELECT COUNT(*) FROM conversation_input_assignments
             WHERE agent_id='default' AND message_id=?1",
            [&running.id],
            |row| row.get(0),
        )?;
        assert_eq!(assignments, 0, "rejected legacy Running must not Start");
        let selected = parent.capture_current_task_record(&task.id)?;
        assert_eq!(selected.record().unwrap().status, TaskStatus::Running);
        assert_eq!(selected.record().unwrap().created_at, born);
        assert_eq!(selected.record().unwrap().recovery, task.recovery);
        assert_eq!(
            crate::runtime::tasks::unbound_task_rejoin_generation(selected.record().unwrap()),
            Some(1)
        );
        drop(selected);
        child_gate.add_permits(1024);
        let terminal = wait_terminal(&parent, &task.id).await?;
        assert_eq!(terminal.created_at, born);
        assert_eq!(terminal.status, TaskStatus::Completed);
        assert_named_delivery_terminal(&parent, &terminal, child_id, &delivery_id)?;
        let count:usize=parent.runtime_db().connection()?.query_row("SELECT COUNT(*) FROM input_mutation_receipts WHERE family='task' AND json_extract(outcome_json,'$.result.kind')='child_task_terminal' AND json_extract(outcome_json,'$.result.ack.original.admitted.key.id')=?1",[&task.id],|row|row.get(0))?;
        assert_eq!(count, 1);
        parent.runtime_db().transaction(|tx| {
            ensure_retired_task_tables_absent(tx)?;
            let raw:String=tx.query_row("SELECT prepared_json FROM input_mutation_receipts WHERE family='task' AND json_extract(outcome_json,'$.result.kind')='child_task_terminal' AND json_extract(outcome_json,'$.result.ack.original.admitted.key.id')=?1",[&task.id],|row|row.get(0))?;
            assert!(crate::runtime_db::input_mutation_receipts::lookup_input_mutation_receipt_tx(tx,&serde_json::from_str(&raw)?)?.is_some());Ok(())
        })?;
        gate.add_permits(1024);
        host.shutdown().await?;
        Ok(())
    })
}
