//! A real Host identity exists while the abortable original monitor is gone.
use super::*;
use crate::runtime::{
    command_task::ManagedTaskHandle, control_cancellation::SharedControlTaskHandle,
};
use crate::tool::tools::delete_agent;
use crate::types::*;
use std::time::Duration;

fn run_async_with_large_stack<F, Fut>(name: &str, f: F) -> Result<()>
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: std::future::Future<Output = Result<()>>,
{
    // Multi-scenario spawn, worktree, and deletion tests poll deep nested
    // transition state machines whose unoptimized CI debug frames can approach
    // or exceed libtest's default 2 MiB worker stack.
    let thread = std::thread::Builder::new()
        .name(name.into())
        .stack_size(8 * 1024 * 1024)
        .spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(f())
        })?;
    match thread.join() {
        Ok(result) => result,
        Err(payload) => std::panic::resume_unwind(payload),
    }
}

#[test]
fn registered_host_spawn_keeps_success_and_failure_after_original_monitor_abort() -> Result<()> {
    run_async_with_large_stack(
        "registered-host-spawn-after-monitor-abort",
        registered_host_spawn_keeps_success_and_failure_after_original_monitor_abort_body,
    )
}

async fn registered_host_spawn_keeps_success_and_failure_after_original_monitor_abort_body(
) -> Result<()> {
    for mode in [0, 1, 2, 3] {
        for before_first_poll in [false, true] {
            let fail_worktree = mode > 0;
            let (home, host, runtime) =
                crate::runtime::tests::support::host_backed_test_runtime().await;
            if mode >= 2 {
                let repo = crate::runtime::http_test_support::enter_worktree_spawn_test_project(
                    &home, &host, &runtime,
                )
                .await?;
                fn git(path: &std::path::Path, args: &[&str]) -> Result<()> {
                    let output = std::process::Command::new("git")
                        .args(args)
                        .current_dir(path)
                        .output()?;
                    ensure!(
                        output.status.success(),
                        "owned spawn Git fixture: {}",
                        String::from_utf8_lossy(&output.stderr)
                    );
                    Ok(())
                }
                git(&repo, &["init", "--quiet"])?;
                git(&repo, &["config", "user.email", "owned-spawn@localhost"])?;
                git(&repo, &["config", "user.name", "Owned Spawn"])?;
                std::fs::write(repo.join("tracked"), "original\n")?;
                git(&repo, &["add", "tracked"])?;
                git(&repo, &["commit", "--quiet", "-m", "original"])?;
                if mode == 2 {
                    runtime.runtime_db().transaction(|tx| {tx.execute_batch("CREATE TRIGGER owned_spawn_worktree_audit_fail BEFORE INSERT ON audit_events WHEN NEW.kind='worktree_created_for_task' BEGIN SELECT RAISE(ABORT,'actual created artifact audit failure'); END;")?;Ok(())})?;
                }
            }
            let at = runtime.now();
            let id = crate::ids::task_id();
            let task = TaskRecord {
                id: id.clone(),
                agent_id: runtime.agent_state().await?.id,
                kind: if fail_worktree {
                    TaskKind::WorktreeSubagentTask
                } else {
                    TaskKind::SubagentTask
                },
                status: TaskStatus::Queued,
                created_at: at,
                updated_at: at,
                parent_message_id: None,
                work_item_id: None,
                summary: Some("registered finite Host spawn".into()),
                detail: Some(
                    serde_json::json!({"workspace_mode":if fail_worktree{"worktree"}else{"inherit"},"rejoin_obligation_id":id,"rejoin_generation":1}),
                ),
                recovery: Some(TaskRecoverySpec::ChildAgentTask {
                    summary: "registered finite Host spawn".into(),
                    prompt: "actual accepted child".into(),
                    authority_class: AuthorityClass::OperatorInstruction,
                    workspace_mode: if fail_worktree {
                        ChildAgentWorkspaceMode::Worktree
                    } else {
                        ChildAgentWorkspaceMode::Inherit
                    },
                    lifecycle_disposition: AgentLifecycleDisposition::Retain,
                }),
            };
            runtime
                .persist_task_transition(&task, "owned_spawn_fixture_admitted")
                .await?;
            let (registration, lease, source) = runtime.admit_original_child_monitor(&task).await?;
            let model = runtime.model_state_for(&runtime.agent_state().await?);
            source.retain_original_child_spawn(
                task.clone(),
                "actual accepted child".into(),
                AuthorityClass::OperatorInstruction,
                fail_worktree,
                false,
                AgentLifecycleDisposition::Retain,
                AgentModelResolution {
                    requested: None,
                    resolved_provider: model.effective_model.provider.as_str().into(),
                    resolved_model: model.effective_model.model,
                    resolved_parameters: None,
                    resolution_status: AgentModelResolutionStatus::Inherited,
                    policy_notes: vec![],
                },
                at,
            )?;
            let gate = Arc::new(tokio::sync::Semaphore::new(0));
            source.set_original_spawn_identity_gate_for_test(gate.clone())?;
            if mode == 3 {
                source.set_original_spawn_enqueue_fault_for_test(
                    TransitionFaultPoint::BeforeCacheUpdate,
                )?;
            }
            runtime
                .inner
                .host_bridge
                .as_ref()
                .unwrap()
                .start_original_child_spawn(runtime.clone(), source.clone())
                .await?;
            let monitor = runtime.clone();
            let original = source.clone();
            let (_before_poll_send, before_poll_recv) = tokio::sync::oneshot::channel::<()>();
            lease.attach(tokio::spawn(async move {
                if before_first_poll {
                    let _ = before_poll_recv.await;
                } else {
                    drop(before_poll_recv);
                }
                let _ = monitor.continue_original_child_spawn(original).await;
            }));
            runtime.inner.task_handles.lock().await.insert(
                task.id.clone(),
                ManagedTaskHandle::Async(SharedControlTaskHandle(lease.clone())),
            );
            drop(registration);
            let created = tokio::time::timeout(
                Duration::from_secs(10),
                source.wait_original_spawn_identity_for_test(),
            )
            .await??;
            assert_eq!(created.1, 1);
            let child_dispatch = if mode == 3 {
                let dispatch = Arc::new(tokio::sync::Semaphore::new(0));
                host.set_clock_recovery_dispatch_gate_for_test(&created.0, dispatch.clone());
                Some(dispatch)
            } else {
                None
            };
            let actual:bool=runtime.runtime_db().connection()?.query_row("SELECT EXISTS(SELECT 1 FROM agent_identities WHERE agent_id=?1 AND json_extract(payload_json,'$.parent_agent_id')=?2 AND json_extract(payload_json,'$.delegated_from_task_id')=?3)",rusqlite::params![created.0,task.agent_id,task.id],|r|r.get(0))?;
            assert!(actual);
            assert!(source.monitor_stage().is_none() && source.observed_terminal().is_none());
            lease.cancel();
            lease.join().await?;
            assert!(source.has_terminal_responsibility() && source.original_child_spawn_pending());
            assert!(runtime
                .inner
                .control_cancellations
                .contains_original_child_lease_for_test(&lease));
            // The Host-owned kernel remains registered; abort affected only the
            // observer, and the exact source has not acquired a replacement handle.
            gate.add_permits(1);
            tokio::time::timeout(
                Duration::from_secs(15),
                runtime.continue_original_child_spawn(source.clone()),
            )
            .await??;
            assert!(!source.original_child_spawn_pending());
            if fail_worktree {
                let observed = source
                    .observed_terminal()
                    .context("real Git failure was not retained")?;
                assert_eq!(observed.task.status, TaskStatus::Failed);
                assert_eq!(observed.child_id.as_deref(), Some(created.0.as_str()));
                assert!(source.failed_spawn().is_some());
                let original_scope = source
                    .original_created_spawn_scope()?
                    .context("actual created child incarnation was dropped with spawn capsule")?;
                assert_eq!(original_scope.agent_id, created.0);
                assert_eq!(original_scope.identity_incarnation, created.1);
                assert_eq!(
                    observed.task.detail.as_ref().unwrap()["target_identity_incarnation"],
                    created.1
                );
                if mode == 1 && !before_first_poll {
                    // Adversarial normalized/raw identity drift, not a public
                    // Host recreation path. No new scope proof is minted here.
                    let failure = source.failed_spawn().unwrap();
                    runtime.runtime_db().transaction(|tx| {
                        let original:String=tx.query_row("SELECT payload_json FROM agent_identities WHERE agent_id=?1",[&created.0],|row|row.get(0))?;
                        tx.execute("UPDATE agent_identities SET payload_json=json_set(payload_json,'$.incarnation',?2) WHERE agent_id=?1",rusqlite::params![created.0,created.1+1])?;
                        let error=crate::runtime_db::child_task_terminal::bind_failed_original_child_target_tx(tx,&source,&failure).err().context("failed source adopted a successor incarnation")?;
                        assert!(format!("{error:#}").contains("original created incarnation"));
                        tx.execute("UPDATE agent_identities SET payload_json=?2 WHERE agent_id=?1",rusqlite::params![created.0,original])?;
                        Ok(())
                    })?;
                    assert!(source.source_view()?.target().is_none());
                    assert!(!source.is_durable_finished());
                }
                let artifact_path = if mode >= 2 {
                    let detail = observed.task.detail.as_ref().unwrap();
                    assert_eq!(detail["worktree_setup_confirmed"], true);
                    let path = detail["worktree"]["worktree_path"].as_str().unwrap();
                    assert!(
                        std::path::Path::new(path).exists(),
                        "actual Git result survived its failed audit before terminal cleanup"
                    );
                    assert!(
                        !observed.worktree,
                        "spawn failure cannot mint child exit authority"
                    );
                    assert_eq!(detail["worktree"]["cleanup_status"], "retained");
                    assert_eq!(
                        detail["worktree"]["cleanup_reason"],
                        "original_child_exit_unproven"
                    );
                    Some(std::path::PathBuf::from(path))
                } else {
                    None
                };
                let before_terminal = runtime.runtime_db().tasks().latest(&task.id)?.unwrap();
                let acknowledged_source = if mode == 3 {
                    let bound = before_terminal.detail.as_ref().unwrap();
                    let prompt = runtime
                        .runtime_db()
                        .messages()
                        .by_id(
                            Some(&created.0),
                            bound["source_message_id"].as_str().unwrap(),
                        )?
                        .context("enqueue publication failure lost its committed source")?;
                    assert_eq!(bound["source_turn_id"], serde_json::json!(prompt.turn_id));
                    assert_eq!(bound["child_agent_id"], created.0);
                    assert_eq!(
                        bound["target"],
                        serde_json::json!({
                            "kind": "child_agent",
                            "agent_id": created.0,
                            "incarnation": created.1,
                        })
                    );
                    assert!(runtime
                        .runtime_db()
                        .queue_entries()
                        .latest(&prompt.id)?
                        .is_some());
                    assert!(observed
                        .task
                        .detail
                        .as_ref()
                        .unwrap()
                        .get("source_message_id")
                        .is_none());
                    // The qualified ACK is monotone, not permission to rebind.
                    for key in [
                        "source_message_id",
                        "source_turn_id",
                        "child_agent_id",
                        "target",
                    ] {
                        let mut forged = before_terminal.clone();
                        forged.detail.as_mut().unwrap()[key] = serde_json::json!("forged");
                        let error = crate::runtime_db::repositories::task_transition(
                            &before_terminal,
                            &forged,
                        )
                        .err()
                        .context("committed supervised source binding accepted a conflict")?;
                        assert!(format!("{error:#}").contains(&format!(
                            "supervised_invocation_source_binding_conflict: {key}"
                        )));
                    }
                    Some(prompt)
                } else {
                    None
                };
                let mut expected_task = observed.task.clone();
                let mut expected_message = observed.message.clone();
                expected_task.updated_at = expected_task.updated_at.max(before_terminal.updated_at);
                if let MessageBody::Text { text } = &expected_message.body {
                    expected_task.detail.as_mut().unwrap()["output_summary"] =
                        serde_json::json!(text);
                }
                if let Some(worktree) = expected_task.detail.as_ref().unwrap().get("worktree") {
                    expected_message.metadata.as_mut().unwrap()["worktree"] = worktree.clone();
                }
                if acknowledged_source.is_some() {
                    for key in [
                        "source_message_id",
                        "source_turn_id",
                        "child_agent_id",
                        "target",
                    ] {
                        let value = before_terminal.detail.as_ref().unwrap()[key].clone();
                        expected_task.detail.as_mut().unwrap()[key] = value.clone();
                        expected_message.metadata.as_mut().unwrap()["task_detail"][key] = value;
                    }
                }
                let expected_judgment = runtime.runtime_db().with_read(|conn| {
                    let ctx =
                        crate::runtime_db::initial_input_delivery::InitialInputJudgmentContext {
                            known_child: Some((created.0.clone(), created.1)),
                            spawn_terminated_before_identity: false,
                            spawn_path_terminated: true,
                            evaluating_spawn_failure: true,
                        };
                    crate::runtime_db::initial_input_delivery::evaluate_initial_input_delivery_conn(
                        conn,
                        &expected_task,
                        &ctx,
                    )
                })?;
                if acknowledged_source.is_some() {
                    assert_eq!(expected_judgment.state, InitialInputCommitState::Committed);
                    assert_eq!(
                        expected_judgment.recovery_action,
                        InitialInputRecoveryAction::InspectOriginalExecution
                    );
                } else {
                    assert_eq!(
                        expected_judgment.state,
                        InitialInputCommitState::NotCommitted
                    );
                    assert_eq!(
                        expected_judgment.recovery_action,
                        InitialInputRecoveryAction::SafeToRedispatch
                    );
                }
                assert_eq!(
                    expected_judgment.identity_state,
                    InitialInputIdentityState::Created
                );
                let expected_judgment_json = serde_json::to_value(&expected_judgment)?;
                if expected_judgment.state == InitialInputCommitState::NotCommitted
                    && expected_judgment.identity_state == InitialInputIdentityState::Created
                {
                    expected_task.detail.as_mut().unwrap()["spawn_terminated_before_commit"] =
                        serde_json::json!(true);
                }
                expected_task.detail.as_mut().unwrap()["initial_input_delivery"] =
                    expected_judgment_json.clone();
                expected_message.metadata.as_mut().unwrap()["initial_input_delivery"] =
                    expected_judgment_json;
                // Queue admission adds routing provenance and projects the
                // final Task detail; it must not change the physical result.
                expected_message.normalize_admission_fields();
                expected_message.metadata.as_mut().unwrap()["task_detail"] =
                    serde_json::to_value(&expected_task.detail)?;
                drop(observed);
                runtime
                    .continue_original_child_terminal(source.clone())
                    .await?;
                assert_eq!(
                    runtime
                        .runtime_db()
                        .tasks()
                        .latest(&task.id)?
                        .unwrap()
                        .status,
                    TaskStatus::Failed
                );
                let stored = runtime.runtime_db().tasks().latest(&task.id)?.unwrap();
                assert_eq!(
                    stored, expected_task,
                    "physical failure fields must survive projection"
                );
                let result = runtime
                    .storage()
                    .read_message_by_id(&expected_message.id)?
                    .context("original physical failure Result was not committed")?;
                expected_message.message_seq = result.message_seq;
                assert_eq!(
                    result, expected_message,
                    "Result keeps physical identity, clock, body and the same source binding"
                );
                if let Some(path) = artifact_path {
                    assert!(
                        path.exists(),
                        "parent terminal wholeACK must retain unjoined child artifact"
                    );
                    let stored = runtime.runtime_db().tasks().latest(&task.id)?.unwrap();
                    assert_eq!(
                        stored.detail.as_ref().unwrap()["worktree"]["cleanup_status"],
                        "retained"
                    );
                    if mode == 3 {
                        // The same actual child Queue ACK survived its publication
                        // error. Reconcile that owner, then let the real child run.
                        let child = host
                            .get_agent_for_local_status(&created.0)
                            .await
                            .map_err(anyhow::Error::from)?;
                        assert_eq!(child.instance_incarnation(), created.1);
                        let prompt_id = acknowledged_source.as_ref().unwrap().id.clone();
                        assert!(child.storage().read_message_by_id(&prompt_id)?.is_some());
                        child_dispatch.as_ref().unwrap().add_permits(1024);
                        child.inner.notify.notify_one();
                        tokio::time::timeout(Duration::from_secs(15), async {
                            loop {
                                if runtime
                                    .runtime_db()
                                    .queue_entries()
                                    .latest(&prompt_id)?
                                    .is_some_and(|queue| {
                                        queue.status == QueueEntryStatus::Processed
                                    })
                                {
                                    break Ok::<(), anyhow::Error>(());
                                }
                                tokio::task::yield_now().await;
                            }
                        })
                        .await??;
                        assert!(
                            path.exists(),
                            "committed child prompt still owns its working directory"
                        );
                    }
                }
            } else {
                let stage = source
                    .monitor_stage()
                    .context("actual spawn success lost after abort")?;
                assert_eq!(stage.child, created.0);
                assert_eq!(stage.detail["target_identity_incarnation"], created.1);
                drop(stage);
                assert!(
                    runtime
                        .continue_original_child_monitor_binding(source.clone())
                        .await?
                );
                let stopped = runtime
                    .stop_task(&task.id, &AuthorityClass::OperatorInstruction)
                    .await?;
                assert_eq!(stopped.status, TaskStatus::Cancelled);
                runtime
                    .continue_original_child_terminal(source.clone())
                    .await?;
            }
            assert!(source.is_durable_finished());
            assert!(source.original_created_spawn_scope()?.is_none());
            assert!(!source.has_terminal_responsibility());
            let children:usize=runtime.runtime_db().connection()?.query_row("SELECT COUNT(*) FROM agent_identities WHERE json_extract(payload_json,'$.parent_agent_id')=?1 AND json_extract(payload_json,'$.delegated_from_task_id')=?2",rusqlite::params![task.agent_id,task.id],|r|r.get(0))?;
            assert_eq!(children, 1, "no second physical spawn");
            runtime.join_owned_mutations().await?;
            host.shutdown().await?;
        }
    }
    Ok(())
}

#[tokio::test]
async fn actual_spawn_publishes_original_handle_before_host_kernel_can_start() -> Result<()> {
    let (_home, host, runtime) = crate::runtime::tests::support::host_backed_test_runtime().await;
    let at = runtime.now();
    let id = crate::ids::task_id();
    let task = TaskRecord {
        id: id.clone(),
        agent_id: runtime.instance_agent_id().into(),
        kind: TaskKind::SubagentTask,
        status: TaskStatus::Queued,
        created_at: at,
        updated_at: at,
        parent_message_id: None,
        work_item_id: None,
        summary: Some("original handle publication".into()),
        detail: Some(
            serde_json::json!({"workspace_mode":"inherit","rejoin_obligation_id":id,"rejoin_generation":1}),
        ),
        recovery: Some(TaskRecoverySpec::ChildAgentTask {
            summary: "original handle publication".into(),
            prompt: "original finite spawn".into(),
            authority_class: AuthorityClass::OperatorInstruction,
            workspace_mode: ChildAgentWorkspaceMode::Inherit,
            lifecycle_disposition: AgentLifecycleDisposition::Retain,
        }),
    };
    runtime
        .persist_task_transition(&task, "handle_publication_fixture")
        .await?;
    let handles = runtime.inner.task_handles.lock().await;
    let spawning = runtime.clone();
    let incoming = task.clone();
    let caller = tokio::spawn(async move {
        spawning
            .spawn_child_agent_task(
                incoming,
                "original finite spawn".into(),
                AuthorityClass::OperatorInstruction,
                false,
                false,
            )
            .await
    });
    let (lease, source) = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Some(value) = runtime
                .inner
                .control_cancellations
                .original_child_spawn_for_test(&id)
            {
                break value;
            }
            tokio::task::yield_now().await;
        }
    })
    .await?;
    // The real caller is blocked on the held map. Registration must not precede
    // that publication, even though its exact accepted source already exists.
    assert!(!source.original_child_spawn_registered());
    let count:usize=runtime.runtime_db().connection()?.query_row("SELECT COUNT(*) FROM agent_identities WHERE json_extract(payload_json,'$.parent_agent_id')=?1 AND json_extract(payload_json,'$.delegated_from_task_id')=?2",rusqlite::params![task.agent_id,task.id],|r|r.get(0))?;
    assert_eq!(count, 0);
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    source.set_original_spawn_identity_gate_for_test(gate.clone())?;
    let registration_return = Arc::new(tokio::sync::Semaphore::new(0));
    source.set_original_spawn_registration_return_gate_for_test(registration_return.clone())?;
    drop(handles);
    let created = tokio::time::timeout(
        Duration::from_secs(10),
        source.wait_original_spawn_identity_for_test(),
    )
    .await??;
    caller.abort();
    assert!(
        caller.await.unwrap_err().is_cancelled(),
        "caller must still be suspended after actual Host registration"
    );
    registration_return.add_permits(1024);
    {
        let handles = runtime.inner.task_handles.lock().await;
        let Some(ManagedTaskHandle::Async(handle)) = handles.get(&id) else {
            anyhow::bail!("actual child has no public original handle")
        };
        assert!(Arc::ptr_eq(&handle.0, &lease));
    }
    gate.add_permits(1);
    tokio::time::timeout(
        Duration::from_secs(15),
        runtime.continue_original_child_spawn(source.clone()),
    )
    .await??;
    assert_eq!(
        source
            .monitor_stage()
            .context("same source lost actual child")?
            .child,
        created.0
    );
    assert!(
        runtime
            .continue_original_child_monitor_binding(source.clone())
            .await?
    );
    let stopped = runtime
        .stop_task(&id, &AuthorityClass::OperatorInstruction)
        .await?;
    assert_eq!(stopped.status, TaskStatus::Cancelled);
    runtime
        .continue_original_child_terminal(source.clone())
        .await?;
    assert!(source.is_durable_finished());
    runtime.join_owned_mutations().await?;
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn cancelled_before_handle_publication_hands_unstarted_task_to_original_bootstrap(
) -> Result<()> {
    for legacy in [None, Some(false), Some(true)] {
        let worktree = legacy == Some(true);
        use crate::runtime_db::{
            child_task_terminal::observe_original_child_spawn_no_start_handoff_tx,
            task_snapshot::TaskDomainLoadRequest,
        };
        let (_home, host, runtime) =
            crate::runtime::tests::support::host_backed_test_runtime().await;
        let at = runtime.now();
        let id = crate::ids::task_id();
        let recovery = match legacy {
            None => TaskRecoverySpec::ChildAgentTask {
                summary: "unstarted original monitor".into(),
                prompt: "original unstarted child".into(),
                authority_class: AuthorityClass::OperatorInstruction,
                workspace_mode: ChildAgentWorkspaceMode::Inherit,
                lifecycle_disposition: AgentLifecycleDisposition::Retain,
            },
            Some(false) => TaskRecoverySpec::SubagentTask {
                summary: "unstarted original monitor".into(),
                prompt: "original unstarted child".into(),
                authority_class: AuthorityClass::OperatorInstruction,
            },
            Some(true) => TaskRecoverySpec::WorktreeSubagentTask {
                summary: "unstarted original monitor".into(),
                prompt: "original unstarted child".into(),
                authority_class: AuthorityClass::OperatorInstruction,
            },
        };
        let task = TaskRecord {
            id: id.clone(),
            agent_id: runtime.instance_agent_id().into(),
            kind: if worktree {
                TaskKind::WorktreeSubagentTask
            } else {
                TaskKind::SubagentTask
            },
            status: TaskStatus::Queued,
            created_at: at,
            updated_at: at,
            parent_message_id: None,
            work_item_id: None,
            summary: Some("unstarted original monitor".into()),
            detail: Some(
                serde_json::json!({"workspace_mode":if worktree{"worktree"}else{"inherit"},"rejoin_obligation_id":id,"rejoin_generation":1}),
            ),
            recovery: Some(recovery),
        };
        runtime
            .persist_task_transition(&task, "no_start_original_task")
            .await?;
        let original = runtime
            .runtime_db()
            .tasks()
            .latest(&id)?
            .context("actual original Task ACK missing")?;
        let handles = runtime.inner.task_handles.lock().await;
        let spawn = runtime.clone();
        let incoming = task.clone();
        let caller = tokio::spawn(async move {
            spawn
                .spawn_child_agent_task(
                    incoming,
                    "original unstarted child".into(),
                    AuthorityClass::OperatorInstruction,
                    worktree,
                    false,
                )
                .await
        });
        let (lease, source) = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Some(value) = runtime
                    .inner
                    .control_cancellations
                    .original_child_spawn_for_test(&id)
                {
                    break value;
                }
                tokio::task::yield_now().await;
            }
        })
        .await?;
        assert!(!source.original_child_spawn_registered());
        caller.abort();
        assert!(caller
            .await
            .expect_err("caller must be cancelled at held publication map")
            .is_cancelled());
        drop(handles);
        lease.cancel();
        lease.join().await?;
        assert!(lease.is_finished() && source.has_terminal_responsibility());
        assert!(
            !source.original_child_spawn_registered()
                && source.monitor_stage().is_none()
                && source.observed_terminal().is_none()
        );
        let token = source
            .seal_original_child_spawn_without_start()
            .await?
            .context("actual cancelled unstarted lease must seal")?;
        // The winning seal and the real Host claim share one registration mutex.
        let denied = runtime
            .inner
            .host_bridge
            .as_ref()
            .unwrap()
            .start_original_child_spawn(runtime.clone(), source.clone())
            .await
            .expect_err("sealed no-start cannot register a physical worker");
        assert!(source.original_child_spawn_cancellation_error(&denied));
        let resource_refresh = runtime.hold_resource_refresh_for_test().await?;
        let observation = runtime.runtime_db().transaction(|tx| {
            observe_original_child_spawn_no_start_handoff_tx(tx, &source, &token)
        })?;
        drop(observation);
        drop(resource_refresh);
        assert!(source.has_terminal_responsibility());
        runtime.runtime_db().transaction(|tx| {
        // Same-TX adversarial observations: neither an absent original State nor
        // a retired incarnation may decode the poisoned Task/successor State.
        tx.execute_batch("SAVEPOINT no_start_absent")?;
        tx.execute("DELETE FROM agent_states WHERE agent_id=?1",[&task.agent_id])?;
        tx.execute("UPDATE tasks SET payload_json='bad task body' WHERE task_id=?1",[&id])?;
        assert!(observe_original_child_spawn_no_start_handoff_tx(tx,&source,&token)?.is_none());
        tx.execute_batch("ROLLBACK TO no_start_absent; RELEASE no_start_absent; SAVEPOINT no_start_retired")?;
        tx.execute("UPDATE agent_identities SET payload_json=json_set(payload_json,'$.incarnation',2) WHERE agent_id=?1",[&task.agent_id])?;
        tx.execute("UPDATE agent_states SET payload_json='poison successor State' WHERE agent_id=?1",[&task.agent_id])?;
        tx.execute("UPDATE tasks SET payload_json='bad task body' WHERE task_id=?1",[&id])?;
        assert!(observe_original_child_spawn_no_start_handoff_tx(tx,&source,&token)?.is_none());
        tx.execute_batch("ROLLBACK TO no_start_retired; RELEASE no_start_retired")?;Ok(())
    })?;
        assert_eq!(runtime.runtime_db().tasks().latest(&id)?.unwrap(), original);
        for changed in ["prompt", "authority", "workspace", "recovery_kind"] {
            let mut forged = original.clone();
            forged.recovery = Some(match changed {
                "prompt" => TaskRecoverySpec::SubagentTask {
                    summary: "unstarted original monitor".into(),
                    prompt: "foreign command".into(),
                    authority_class: AuthorityClass::OperatorInstruction,
                },
                "authority" => TaskRecoverySpec::SubagentTask {
                    summary: "unstarted original monitor".into(),
                    prompt: "original unstarted child".into(),
                    authority_class: AuthorityClass::RuntimeInstruction,
                },
                "workspace" => {
                    if worktree {
                        TaskRecoverySpec::SubagentTask {
                            summary: "unstarted original monitor".into(),
                            prompt: "original unstarted child".into(),
                            authority_class: AuthorityClass::OperatorInstruction,
                        }
                    } else {
                        TaskRecoverySpec::WorktreeSubagentTask {
                            summary: "unstarted original monitor".into(),
                            prompt: "original unstarted child".into(),
                            authority_class: AuthorityClass::OperatorInstruction,
                        }
                    }
                }
                _ => TaskRecoverySpec::AgentInvocation {
                    summary: "unstarted original monitor".into(),
                    prompt: "original unstarted child".into(),
                    authority_class: AuthorityClass::OperatorInstruction,
                    target_agent_id: None,
                    created_new_subagent: true,
                    workspace_mode: ChildAgentWorkspaceMode::Inherit,
                    lifecycle_disposition: AgentLifecycleDisposition::Retain,
                },
            });
            assert!(
                token.validate_durable_task(&source, &forged).is_err(),
                "NoStart cannot adopt changed {changed}"
            );
        }
        // Actual original continuation consumes the sealed observation under the
        // Host original-scope owner; it does not fabricate a terminal Task or receipt.
        runtime
            .continue_original_child_terminal(source.clone())
            .await?;
        assert!(source.is_durable_finished() && !source.has_terminal_responsibility());
        assert_eq!(runtime.runtime_db().tasks().latest(&id)?.unwrap(), original);
        let children:usize=runtime.runtime_db().connection()?.query_row("SELECT COUNT(*) FROM agent_identities WHERE json_extract(payload_json,'$.parent_agent_id')=?1 AND json_extract(payload_json,'$.delegated_from_task_id')=?2",rusqlite::params![task.agent_id,id],|row|row.get(0))?;
        let messages:usize=runtime.runtime_db().connection()?.query_row("SELECT COUNT(*) FROM messages WHERE json_extract(payload_json,'$.metadata.task_id')=?1",[&id],|row|row.get(0))?;
        let stops: usize = runtime.runtime_db().connection()?.query_row(
            "SELECT COUNT(*) FROM task_stop_effects WHERE task_id=?1",
            [&id],
            |row| row.get(0),
        )?;
        assert_eq!((children, messages, stops), (0, 0, 0));
        drop(token);
        runtime.join_owned_mutations().await?;
        host.unload_runtime(runtime.instance_agent_id()).await;
        let current = host.default_runtime().await?;
        current.wait_for_bootstrap().await?;
        assert!(current.instance_owner_epoch() > runtime.instance_owner_epoch());
        let interrupted = current
            .runtime_db()
            .tasks()
            .latest(&id)?
            .context("bootstrap must retain original Task")?;
        assert_eq!(interrupted.status, TaskStatus::Interrupted);
        assert_eq!(interrupted.recovery, original.recovery);
        let children:usize=current.runtime_db().connection()?.query_row("SELECT COUNT(*) FROM agent_identities WHERE json_extract(payload_json,'$.parent_agent_id')=?1 AND json_extract(payload_json,'$.delegated_from_task_id')=?2",rusqlite::params![task.agent_id,id],|row|row.get(0))?;
        assert_eq!(
            children, 0,
            "bootstrap disposition must not start an unbound physical child"
        );
        current.join_owned_mutations().await?;
        host.shutdown().await?;
    }
    Ok(())
}

#[tokio::test]
async fn actual_qualified_legacy_child_recovery_keeps_accepted_command_through_unload_reload(
) -> Result<()> {
    for worktree in [false, true] {
        let (home, host, runtime) =
            crate::runtime::tests::support::host_backed_test_runtime().await;
        if worktree {
            let repo = crate::runtime::http_test_support::enter_worktree_spawn_test_project(
                &home, &host, &runtime,
            )
            .await?;
            for args in [
                vec!["init", "--quiet"],
                vec!["config", "user.email", "legacy-spawn@localhost"],
                vec!["config", "user.name", "Legacy Spawn"],
            ] {
                let output = std::process::Command::new("git")
                    .args(args)
                    .current_dir(&repo)
                    .output()?;
                ensure!(
                    output.status.success(),
                    "legacy worktree Git setup: {}",
                    String::from_utf8_lossy(&output.stderr)
                );
            }
            std::fs::write(repo.join("tracked"), "original\n")?;
            for args in [
                vec!["add", "tracked"],
                vec!["commit", "--quiet", "-m", "original"],
            ] {
                let output = std::process::Command::new("git")
                    .args(args)
                    .current_dir(&repo)
                    .output()?;
                ensure!(
                    output.status.success(),
                    "legacy worktree Git setup: {}",
                    String::from_utf8_lossy(&output.stderr)
                );
            }
        }
        let at = runtime.now();
        let id = crate::ids::task_id();
        let recovery = if worktree {
            TaskRecoverySpec::WorktreeSubagentTask {
                summary: "existing legacy recovery".into(),
                prompt: "actual legacy child".into(),
                authority_class: AuthorityClass::OperatorInstruction,
            }
        } else {
            TaskRecoverySpec::SubagentTask {
                summary: "existing legacy recovery".into(),
                prompt: "actual legacy child".into(),
                authority_class: AuthorityClass::OperatorInstruction,
            }
        };
        let task = TaskRecord {
            id: id.clone(),
            agent_id: runtime.instance_agent_id().into(),
            kind: if worktree {
                TaskKind::WorktreeSubagentTask
            } else {
                TaskKind::SubagentTask
            },
            status: TaskStatus::Queued,
            created_at: at,
            updated_at: at,
            parent_message_id: None,
            work_item_id: None,
            summary: Some("existing legacy recovery".into()),
            detail: Some(
                serde_json::json!({"workspace_mode":if worktree{"worktree"}else{"inherit"},"rejoin_obligation_id":id,"rejoin_generation":1}),
            ),
            recovery: Some(recovery),
        };
        runtime
            .persist_task_transition(&task, "actual_legacy_child_task")
            .await?;
        let (registration, lease, source) = runtime.admit_original_child_monitor(&task).await?;
        let model = runtime.model_state_for(&registration.state);
        let model = AgentModelResolution {
            requested: None,
            resolved_provider: model.effective_model.provider.as_str().into(),
            resolved_model: model.effective_model.model,
            resolved_parameters: None,
            resolution_status: AgentModelResolutionStatus::Inherited,
            policy_notes: vec![],
        };
        for mismatch in ["prompt", "authority", "workspace", "lifecycle"] {
            let result = source.retain_original_child_spawn(
                task.clone(),
                if mismatch == "prompt" {
                    "foreign prompt"
                } else {
                    "actual legacy child"
                }
                .into(),
                if mismatch == "authority" {
                    AuthorityClass::RuntimeInstruction
                } else {
                    AuthorityClass::OperatorInstruction
                },
                if mismatch == "workspace" {
                    !worktree
                } else {
                    worktree
                },
                false,
                if mismatch == "lifecycle" {
                    AgentLifecycleDisposition::Retain
                } else {
                    AgentLifecycleDisposition::DeleteOnTerminal
                },
                model.clone(),
                at,
            );
            assert!(
                result.is_err(),
                "legacy accepted command must reject changed {mismatch}"
            );
            assert!(!source.original_child_spawn_pending());
        }
        source.retain_original_child_spawn(
            task.clone(),
            "actual legacy child".into(),
            AuthorityClass::OperatorInstruction,
            worktree,
            false,
            AgentLifecycleDisposition::DeleteOnTerminal,
            model,
            at,
        )?;
        let identity_gate = Arc::new(tokio::sync::Semaphore::new(0));
        source.set_original_spawn_identity_gate_for_test(identity_gate.clone())?;
        // This is an actual original registered observer. Only its wait is
        // cancelled; the Host owns the finite accepted physical kernel.
        let (_send, wait) = tokio::sync::oneshot::channel::<()>();
        lease.attach(tokio::spawn(async move {
            let _ = wait.await;
        }));
        runtime.inner.task_handles.lock().await.insert(
            id.clone(),
            ManagedTaskHandle::Async(SharedControlTaskHandle(lease.clone())),
        );
        drop(registration);
        runtime
            .inner
            .host_bridge
            .as_ref()
            .unwrap()
            .start_original_child_spawn(runtime.clone(), source.clone())
            .await?;
        let child = tokio::time::timeout(
            Duration::from_secs(10),
            source.wait_original_spawn_identity_for_test(),
        )
        .await??;
        let dispatch = Arc::new(tokio::sync::Semaphore::new(0));
        host.set_clock_recovery_dispatch_gate_for_test(&child.0, dispatch.clone());
        identity_gate.add_permits(1);
        tokio::time::timeout(
            Duration::from_secs(15),
            runtime.continue_original_child_spawn(source.clone()),
        )
        .await??;
        let stage = source
            .monitor_stage()
            .context("actual legacy Host kernel must retain its monitor stage")?;
        assert_eq!(stage.worktree, worktree);
        assert_eq!(stage.lifecycle, AgentLifecycleDisposition::DeleteOnTerminal);
        assert!(
            runtime
                .continue_original_child_monitor_binding(source.clone())
                .await?
        );
        let bound = runtime
            .runtime_db()
            .tasks()
            .latest(&id)?
            .context("legacy binding Task missing")?;
        assert_eq!(
            bound.recovery, task.recovery,
            "typed binding must preserve legacy recovery bytes"
        );
        lease.cancel();
        lease.join().await?;
        runtime
            .continue_original_child_terminal(source.clone())
            .await?;
        assert!(
            source.is_durable_finished(),
            "complete original bound legacy Task must own normal recovery"
        );
        host.unload_runtime(runtime.instance_agent_id()).await;
        let current = host.default_runtime().await?;
        assert!(current.instance_owner_epoch() > runtime.instance_owner_epoch());
        // Host bootstrap has actually called recover_supervised_child_tasks;
        // a legacy guard rejection would leave Interrupted and no real lease.
        let recovered = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let source = {
                    let handles = current.inner.task_handles.lock().await;
                    handles
                        .get(&id)
                        .and_then(ManagedTaskHandle::control_lease)
                        .map(|lease| lease.original_child())
                        .transpose()?
                        .flatten()
                };
                if let Some(source) = source {
                    break Ok::<_, anyhow::Error>(source);
                }
                if current
                    .runtime_db()
                    .tasks()
                    .latest(&id)?
                    .is_some_and(|task| task.status == TaskStatus::Interrupted)
                {
                    anyhow::bail!(
                        "qualified legacy Task was incorrectly rejected by original spawn guard"
                    )
                }
                tokio::task::yield_now().await;
            }
        })
        .await??;
        assert_eq!(
            recovered.source_view()?.admitted_task().recovery,
            task.recovery
        );
        assert_eq!(
            current.runtime_db().tasks().latest(&id)?.unwrap().recovery,
            task.recovery
        );
        dispatch.add_permits(1024);
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                if current
                    .runtime_db()
                    .tasks()
                    .latest(&id)?
                    .is_some_and(|task| task.status == TaskStatus::Completed)
                    && recovered.is_durable_finished()
                {
                    break Ok::<(), anyhow::Error>(());
                }
                tokio::task::yield_now().await;
            }
        })
        .await??;
        let terminal = current.runtime_db().tasks().latest(&id)?.unwrap();
        assert_eq!(terminal.created_at, task.created_at);
        assert_eq!(terminal.recovery, task.recovery);
        let children:usize=current.runtime_db().connection()?.query_row("SELECT COUNT(*) FROM agent_identities WHERE json_extract(payload_json,'$.parent_agent_id')=?1 AND json_extract(payload_json,'$.delegated_from_task_id')=?2",rusqlite::params![task.agent_id,id],|row|row.get(0))?;
        assert_eq!(
            children, 1,
            "legacy recovery cannot create a replacement physical child"
        );
        drop(stage);
        current.join_owned_mutations().await?;
        host.shutdown().await?;
    }
    Ok(())
}

fn default_test_model_resolution(
    runtime: &RuntimeHandle,
    state: &AgentState,
) -> AgentModelResolution {
    let model = runtime.model_state_for(state);
    AgentModelResolution {
        requested: None,
        resolved_provider: model.effective_model.provider.as_str().into(),
        resolved_model: model.effective_model.model,
        resolved_parameters: None,
        resolution_status: AgentModelResolutionStatus::Inherited,
        policy_notes: vec![],
    }
}

fn init_git_repo_for_spawn_test(repo: &std::path::Path) -> Result<()> {
    for args in [
        vec!["init", "--quiet"],
        vec!["config", "user.email", "spawn-5350@localhost"],
        vec!["config", "user.name", "Spawn 5350"],
    ] {
        let output = std::process::Command::new("git")
            .args(args)
            .current_dir(repo)
            .output()?;
        ensure!(
            output.status.success(),
            "git setup failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    std::fs::write(repo.join("tracked"), "original\n")?;
    for args in [
        vec!["add", "tracked"],
        vec!["commit", "--quiet", "-m", "original"],
    ] {
        let output = std::process::Command::new("git")
            .args(args)
            .current_dir(repo)
            .output()?;
        ensure!(
            output.status.success(),
            "git commit failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(())
}

#[test]
fn invoke_agent_new_subagent_fault_injection_matrix_and_recovery() -> Result<()> {
    run_async_with_large_stack(
        "invoke-agent-fault-injection-matrix",
        invoke_agent_new_subagent_fault_injection_matrix_and_recovery_body,
    )
}

async fn invoke_agent_new_subagent_fault_injection_matrix_and_recovery_body() -> Result<()> {
    use crate::host::SpawnChildFaultForTest;
    use crate::tool::tool_error_from_anyhow;

    // 1. Failure before child identity creation -> NotCommitted + NotCreated.
    {
        let (_home, host, runtime) =
            crate::runtime::tests::support::host_backed_test_runtime().await;
        let state = runtime.agent_state().await?;
        let model = default_test_model_resolution(&runtime, &state);
        let err = runtime
            .agent_invocation_service()
            .invoke_with_execution_driver(
                InvokeAgentRequest {
                    target: InvokeAgentTarget::NewSubagent {
                        template: Some("nonexistent-template-for-5350".into()),
                        name: None,
                        workspace_mode: ChildAgentWorkspaceMode::Inherit,
                        model_resolution: Some(model),
                    },
                    message: "pre-identity failure".into(),
                    authority_class: AuthorityClass::OperatorInstruction,
                },
                None,
                None,
            )
            .await
            .expect_err("missing template must fail before child identity creation");
        let tool_err = tool_error_from_anyhow(&err);
        assert_eq!(tool_err.kind, "agent_invocation_failed");
        let details = tool_err.details.as_ref().expect("structured details");
        assert_eq!(
            tool_err.recovery_hint.as_deref(),
            details["initial_input_delivery"]["next_step"].as_str()
        );
        let task_id = details["task_id"].as_str().unwrap().to_string();
        assert_eq!(details["task_status"], "failed");
        let receipt_judgment: InitialInputDeliveryJudgment =
            serde_json::from_value(details["initial_input_delivery"].clone())?;
        assert_eq!(
            receipt_judgment.state,
            InitialInputCommitState::NotCommitted
        );
        assert_eq!(
            receipt_judgment.identity_state,
            InitialInputIdentityState::NotCreated
        );
        assert_eq!(
            receipt_judgment.recovery_action,
            InitialInputRecoveryAction::SafeToRedispatch
        );
        assert!(receipt_judgment.child_agent_id.is_none());

        let status = runtime.task_status_read(&task_id).await?.snapshot;
        assert_eq!(status.status, TaskStatus::Failed);
        assert_eq!(
            status.initial_input_delivery.as_ref(),
            Some(&receipt_judgment)
        );

        let children: usize = runtime.runtime_db().connection()?.query_row(
            "SELECT COUNT(*) FROM agent_identities
             WHERE json_extract(payload_json,'$.parent_agent_id')=?1
               AND json_extract(payload_json,'$.delegated_from_task_id')=?2",
            rusqlite::params![&state.id, &task_id],
            |r| r.get(0),
        )?;
        assert_eq!(children, 0);

        // Restart parent runtime: no late delivery, TaskStatus remains NotCommitted + NotCreated.
        runtime.join_owned_mutations().await?;
        host.unload_runtime(&state.id).await;
        let reloaded = host.default_runtime().await?;
        reloaded.wait_for_bootstrap().await?;
        let after_restart = reloaded.task_status_read(&task_id).await?.snapshot;
        assert_eq!(after_restart.status, TaskStatus::Failed);
        assert_eq!(
            after_restart.initial_input_delivery.as_ref(),
            Some(&receipt_judgment)
        );
        reloaded.join_owned_mutations().await?;
        host.shutdown().await?;
    }

    // 2. Failure right after identity creation (before child runtime bootstrap & enqueue).
    {
        let (_home, host, runtime) =
            crate::runtime::tests::support::host_backed_test_runtime().await;
        let state = runtime.agent_state().await?;
        let model = default_test_model_resolution(&runtime, &state);
        *host.inner.spawn_child_fault.lock().unwrap() =
            Some(SpawnChildFaultForTest::AfterIdentityCreated(
                anyhow::anyhow!("injected failure after identity creation"),
            ));
        let err = runtime
            .agent_invocation_service()
            .invoke_with_execution_driver(
                InvokeAgentRequest {
                    target: InvokeAgentTarget::NewSubagent {
                        template: None,
                        name: None,
                        workspace_mode: ChildAgentWorkspaceMode::Inherit,
                        model_resolution: Some(model),
                    },
                    message: "after-identity failure".into(),
                    authority_class: AuthorityClass::OperatorInstruction,
                },
                None,
                None,
            )
            .await
            .expect_err("injected fault after identity creation must fail");
        let tool_err = tool_error_from_anyhow(&err);
        assert_eq!(tool_err.kind, "agent_invocation_failed");
        let details = tool_err.details.as_ref().unwrap();
        let task_id = details["task_id"].as_str().unwrap().to_string();
        assert_eq!(details["task_status"], "failed");
        let receipt_judgment: InitialInputDeliveryJudgment =
            serde_json::from_value(details["initial_input_delivery"].clone())?;
        assert_eq!(
            receipt_judgment.state,
            InitialInputCommitState::NotCommitted
        );
        assert_eq!(
            receipt_judgment.identity_state,
            InitialInputIdentityState::Created
        );
        assert_eq!(
            receipt_judgment.recovery_action,
            InitialInputRecoveryAction::SafeToRedispatch
        );
        let child_id = receipt_judgment
            .child_agent_id
            .clone()
            .expect("created child id recorded");
        assert_eq!(receipt_judgment.child_incarnation, Some(1));

        let status = runtime.task_status_read(&task_id).await?.snapshot;
        assert_eq!(status.status, TaskStatus::Failed);
        assert_eq!(status.child_agent_id.as_deref(), Some(child_id.as_str()));
        assert_eq!(
            status.initial_input_delivery.as_ref(),
            Some(&receipt_judgment)
        );

        // Canonical supervision invariant is preserved because the failed task bound child_agent_id.
        let relations = runtime
            .runtime_db()
            .agent_canonical_relations()
            .latest(&child_id)?
            .expect("child canonical relations");
        assert_eq!(relations.resolution, AgentCanonicalResolution::Resolved);

        // Zero messages or queue entries committed for this child.
        assert!(runtime
            .runtime_db()
            .messages()
            .supervised_invocation_sources(&child_id, &task_id)?
            .is_empty());

        // ListSubagents exposes the retained child with invocation_task status=Failed and
        // unknown_runtime_state blocker (runtime never bootstrapped); DeleteAgent refuses cleanly.
        let page = runtime.list_subagents(Some(20), None, true).await?;
        let entry = page
            .subagents
            .iter()
            .find(|e| e.agent_id == child_id)
            .expect("child visible in ListSubagents");
        assert_eq!(entry.incarnation, 1);
        assert_eq!(entry.runtime_status, None);
        assert_eq!(
            entry
                .invocation_task
                .as_ref()
                .and_then(|t| t.status.clone()),
            Some(TaskStatus::Failed)
        );
        assert_eq!(
            entry.cleanup.as_ref().and_then(|c| c.blocker.as_deref()),
            Some("unknown_runtime_state")
        );
        let delete_err = delete_agent::execute(
            &runtime,
            &serde_json::json!({ "agent_id": child_id, "incarnation": 1 }),
        )
        .await
        .expect_err("unbootstrapped child must block safe deletion");
        let delete_tool_err = tool_error_from_anyhow(&delete_err);
        assert_eq!(delete_tool_err.kind, "agent_cleanup_blocked");
        assert_eq!(
            delete_tool_err.details.as_ref().unwrap()["category"],
            "active_blocker"
        );
        assert_eq!(
            delete_tool_err.details.as_ref().unwrap()["blocker"],
            "unknown_runtime_state"
        );

        // Restart: still NotCommitted and zero late delivery.
        runtime.join_owned_mutations().await?;
        host.unload_runtime(&state.id).await;
        let reloaded = host.default_runtime().await?;
        reloaded.wait_for_bootstrap().await?;
        let after_restart = reloaded.task_status_read(&task_id).await?.snapshot;
        assert_eq!(after_restart.status, TaskStatus::Failed);
        assert_eq!(
            after_restart.initial_input_delivery.as_ref(),
            Some(&receipt_judgment)
        );
        assert!(reloaded
            .runtime_db()
            .messages()
            .supervised_invocation_sources(&child_id, &task_id)?
            .is_empty());
        reloaded.join_owned_mutations().await?;
        host.shutdown().await?;
    }

    // 3. Failure right before initial input commit (after child runtime bootstrapped).
    {
        let (_home, host, runtime) =
            crate::runtime::tests::support::host_backed_test_runtime().await;
        let state = runtime.agent_state().await?;
        let model = default_test_model_resolution(&runtime, &state);
        *host.inner.spawn_child_fault.lock().unwrap() =
            Some(SpawnChildFaultForTest::BeforeInitialInputCommit(
                anyhow::anyhow!("injected failure before initial input commit"),
            ));
        let err = runtime
            .agent_invocation_service()
            .invoke_with_execution_driver(
                InvokeAgentRequest {
                    target: InvokeAgentTarget::NewSubagent {
                        template: None,
                        name: None,
                        workspace_mode: ChildAgentWorkspaceMode::Inherit,
                        model_resolution: Some(model),
                    },
                    message: "before-enqueue failure".into(),
                    authority_class: AuthorityClass::OperatorInstruction,
                },
                None,
                None,
            )
            .await
            .expect_err("injected fault before enqueue must fail");
        let tool_err = tool_error_from_anyhow(&err);
        assert_eq!(tool_err.kind, "agent_invocation_failed");
        let details = tool_err.details.as_ref().unwrap();
        let task_id = details["task_id"].as_str().unwrap().to_string();
        let receipt_judgment: InitialInputDeliveryJudgment =
            serde_json::from_value(details["initial_input_delivery"].clone())?;
        assert_eq!(
            receipt_judgment.state,
            InitialInputCommitState::NotCommitted
        );
        assert_eq!(
            receipt_judgment.identity_state,
            InitialInputIdentityState::Created
        );
        assert_eq!(
            receipt_judgment.recovery_action,
            InitialInputRecoveryAction::SafeToRedispatch
        );
        let child_id = receipt_judgment.child_agent_id.clone().unwrap();
        assert_eq!(receipt_judgment.child_incarnation, Some(1));

        let status = runtime.task_status_read(&task_id).await?.snapshot;
        assert_eq!(status.status, TaskStatus::Failed);
        assert_eq!(
            status.initial_input_delivery.as_ref(),
            Some(&receipt_judgment)
        );
        assert!(runtime
            .runtime_db()
            .messages()
            .supervised_invocation_sources(&child_id, &task_id)?
            .is_empty());

        // ListSubagents shows Failed invocation task and no cleanup blocker; DeleteAgent succeeds!
        let page = runtime.list_subagents(Some(20), None, true).await?;
        let entry = page
            .subagents
            .iter()
            .find(|e| e.agent_id == child_id)
            .expect("child visible");
        assert_eq!(
            entry
                .invocation_task
                .as_ref()
                .and_then(|t| t.status.clone()),
            Some(TaskStatus::Failed)
        );
        assert_eq!(
            entry.cleanup.as_ref().and_then(|c| c.blocker.as_deref()),
            None
        );

        // Restart before cleanup: still NotCommitted, no late delivery.
        runtime.join_owned_mutations().await?;
        host.unload_runtime(&state.id).await;
        let reloaded = host.default_runtime().await?;
        reloaded.wait_for_bootstrap().await?;
        let after_restart = reloaded.task_status_read(&task_id).await?.snapshot;
        assert_eq!(
            after_restart.initial_input_delivery.as_ref(),
            Some(&receipt_judgment)
        );
        assert!(reloaded
            .runtime_db()
            .messages()
            .supervised_invocation_sources(&child_id, &task_id)?
            .is_empty());

        // Authorized parent can now explicitly clean up the unused retained child via DeleteAgent.
        let delete_res = delete_agent::execute(
            &reloaded,
            &serde_json::json!({ "agent_id": child_id, "incarnation": 1 }),
        )
        .await?;
        assert_eq!(
            delete_res.envelope.result.as_ref().unwrap()["deletion"]["agent_id"],
            child_id
        );

        // Even after child deletion, sealed TaskStatus remains NotCommitted.
        let after_delete = reloaded.task_status_read(&task_id).await?.snapshot;
        assert_eq!(
            after_delete
                .initial_input_delivery
                .as_ref()
                .map(|j| j.state),
            Some(InitialInputCommitState::NotCommitted)
        );
        reloaded.join_owned_mutations().await?;
        host.shutdown().await?;
    }

    // 4. Failure AFTER initial input commit, before receipt publication -> Committed,
    //    remains Committed after consumption (empty queue), restart, and identity recreation.
    {
        let (_home, host, runtime) =
            crate::runtime::tests::support::host_backed_test_runtime().await;
        let state = runtime.agent_state().await?;
        let model = default_test_model_resolution(&runtime, &state);
        *host.inner.spawn_child_fault.lock().unwrap() =
            Some(SpawnChildFaultForTest::AfterInitialInputCommitBeforeReceipt);
        let err = runtime
            .agent_invocation_service()
            .invoke_with_execution_driver(
                InvokeAgentRequest {
                    target: InvokeAgentTarget::NewSubagent {
                        template: None,
                        name: None,
                        workspace_mode: ChildAgentWorkspaceMode::Inherit,
                        model_resolution: Some(model),
                    },
                    message: "post-commit publication failure".into(),
                    authority_class: AuthorityClass::OperatorInstruction,
                },
                None,
                None,
            )
            .await
            .expect_err("publication fault after commit must return failure receipt");
        let tool_err = tool_error_from_anyhow(&err);
        assert_eq!(tool_err.kind, "agent_invocation_failed");
        let details = tool_err.details.as_ref().unwrap();
        let task_id = details["task_id"].as_str().unwrap().to_string();
        assert_eq!(details["task_status"], "failed");
        let receipt_judgment: InitialInputDeliveryJudgment =
            serde_json::from_value(details["initial_input_delivery"].clone())?;
        assert_eq!(receipt_judgment.state, InitialInputCommitState::Committed);
        assert_eq!(
            receipt_judgment.identity_state,
            InitialInputIdentityState::Created
        );
        assert_eq!(
            receipt_judgment.recovery_action,
            InitialInputRecoveryAction::InspectOriginalExecution
        );
        let child_id = receipt_judgment.child_agent_id.clone().unwrap();
        assert_eq!(receipt_judgment.child_incarnation, Some(1));
        let source_message_id = receipt_judgment
            .source_message_id
            .clone()
            .expect("committed source_message_id must be reported");

        // TaskStatus keeps status=Failed and reports identical Committed judgment.
        let status = runtime.task_status_read(&task_id).await?.snapshot;
        assert_eq!(status.status, TaskStatus::Failed);
        assert_eq!(
            status.initial_input_delivery.as_ref(),
            Some(&receipt_judgment)
        );

        // Let the real child consume the committed input until queue is Processed (empty).
        let child_runtime = host
            .get_agent_for_local_status(&child_id)
            .await
            .map_err(anyhow::Error::from)?;
        child_runtime.inner.notify.notify_one();
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                if runtime
                    .runtime_db()
                    .queue_entries()
                    .latest(&source_message_id)?
                    .is_some_and(|q| q.status == QueueEntryStatus::Processed)
                {
                    break Ok::<(), anyhow::Error>(());
                }
                tokio::task::yield_now().await;
            }
        })
        .await??;

        // After consumption (queue empty), TaskStatus MUST NOT flip Committed -> NotCommitted.
        let after_consumption = runtime.task_status_read(&task_id).await?.snapshot;
        assert_eq!(after_consumption.status, TaskStatus::Failed);
        assert_eq!(
            after_consumption
                .initial_input_delivery
                .as_ref()
                .map(|j| j.state),
            Some(InitialInputCommitState::Committed)
        );
        assert_eq!(
            after_consumption
                .initial_input_delivery
                .as_ref()
                .and_then(|j| j.source_message_id.as_deref()),
            Some(source_message_id.as_str())
        );

        // Restart: still Committed and zero duplicate messages.
        runtime.join_owned_mutations().await?;
        host.unload_runtime(&state.id).await;
        let reloaded = host.default_runtime().await?;
        reloaded.wait_for_bootstrap().await?;
        let after_restart = reloaded.task_status_read(&task_id).await?.snapshot;
        assert_eq!(
            after_restart
                .initial_input_delivery
                .as_ref()
                .map(|j| j.state),
            Some(InitialInputCommitState::Committed)
        );
        let sources = reloaded
            .runtime_db()
            .messages()
            .supervised_invocation_sources(&child_id, &task_id)?;
        assert_eq!(sources.len(), 1, "no duplicate initial input delivery");

        // Simulate child deletion + same-id recreation at incarnation 2 with empty messages:
        // TaskStatus MUST STILL report Committed (monotone, never flips to NotCommitted).
        reloaded.runtime_db().transaction(|tx| {
            tx.execute("DELETE FROM messages WHERE agent_id = ?1", [&child_id])?;
            tx.execute(
                "UPDATE agent_identities
                 SET payload_json = json_set(payload_json, '$.incarnation', 2)
                 WHERE agent_id = ?1",
                [&child_id],
            )?;
            Ok(())
        })?;
        let after_recreation = reloaded.task_status_read(&task_id).await?.snapshot;
        assert_eq!(
            after_recreation
                .initial_input_delivery
                .as_ref()
                .map(|j| j.state),
            Some(InitialInputCommitState::Committed)
        );
        assert_eq!(
            after_recreation
                .initial_input_delivery
                .as_ref()
                .and_then(|j| j.child_incarnation),
            Some(1)
        );
        reloaded.join_owned_mutations().await?;
        host.shutdown().await?;
    }

    Ok(())
}

#[tokio::test]
async fn initial_input_delivery_handles_unreadable_convergence_legacy_and_conflicts() -> Result<()>
{
    use crate::host::SpawnChildFaultForTest;
    use crate::runtime_db::initial_input_delivery::{
        evaluate_initial_input_delivery, InitialInputJudgmentContext,
    };

    let (_home, host, runtime) = crate::runtime::tests::support::host_backed_test_runtime().await;
    let state = runtime.agent_state().await?;
    let model = default_test_model_resolution(&runtime, &state);

    // Create a real pre-enqueue failed task.
    *host.inner.spawn_child_fault.lock().unwrap() = Some(
        SpawnChildFaultForTest::BeforeInitialInputCommit(anyhow::anyhow!("transient lock")),
    );
    let err = runtime
        .agent_invocation_service()
        .invoke_with_execution_driver(
            InvokeAgentRequest {
                target: InvokeAgentTarget::NewSubagent {
                    template: None,
                    name: None,
                    workspace_mode: ChildAgentWorkspaceMode::Inherit,
                    model_resolution: Some(model),
                },
                message: "convergence test".into(),
                authority_class: AuthorityClass::OperatorInstruction,
            },
            None,
            None,
        )
        .await
        .unwrap_err();
    let task_id = crate::tool::tool_error_from_anyhow(&err).details.unwrap()["task_id"]
        .as_str()
        .unwrap()
        .to_string();

    // 1. Legacy/missing-evidence failed task -> Unknown + Unconfirmed (distinct from NotCreated).
    let at = runtime.now();
    let legacy_id = crate::ids::task_id();
    let legacy_task = TaskRecord {
        id: legacy_id.clone(),
        agent_id: state.id.clone(),
        kind: TaskKind::ActorInvocation,
        status: TaskStatus::Failed,
        created_at: at,
        updated_at: at,
        parent_message_id: None,
        work_item_id: None,
        summary: Some("legacy failed invocation".into()),
        detail: Some(serde_json::json!({
            "created_new_subagent": true,
            "error": "legacy lock error",
        })),
        recovery: Some(TaskRecoverySpec::AgentInvocation {
            summary: "legacy failed invocation".into(),
            prompt: "legacy prompt".into(),
            authority_class: AuthorityClass::OperatorInstruction,
            target_agent_id: None,
            created_new_subagent: true,
            workspace_mode: ChildAgentWorkspaceMode::Inherit,
            lifecycle_disposition: AgentLifecycleDisposition::Retain,
        }),
    };
    runtime
        .persist_task_transition(&legacy_task, "legacy_failed_fixture")
        .await?;
    let legacy_status = runtime.task_status_read(&legacy_id).await?.snapshot;
    let legacy_judgment = legacy_status
        .initial_input_delivery
        .expect("legacy new_subagent task must emit judgment");
    assert_eq!(legacy_judgment.state, InitialInputCommitState::Unknown);
    assert_eq!(
        legacy_judgment.identity_state,
        InitialInputIdentityState::Unconfirmed
    );
    assert_eq!(
        legacy_judgment.recovery_action,
        InitialInputRecoveryAction::HoldAndRecheck
    );

    // 2. Conflicting evidence (spawn_identity_not_created=true alongside a created child_agent_id).
    let mut conflicting = runtime.runtime_db().tasks().latest(&task_id)?.unwrap();
    conflicting.detail.as_mut().unwrap()["spawn_identity_not_created"] = serde_json::json!(true);
    let conflict_judgment = evaluate_initial_input_delivery(
        runtime.runtime_db(),
        &conflicting,
        &InitialInputJudgmentContext::for_task_status(&conflicting),
    );
    assert_eq!(conflict_judgment.state, InitialInputCommitState::Unknown);
    assert_eq!(
        conflict_judgment.identity_state,
        InitialInputIdentityState::Unconfirmed
    );
    assert_eq!(
        conflict_judgment.recovery_action,
        InitialInputRecoveryAction::HoldAndRecheck
    );

    // 3. Transiently unreadable DB on sub-query -> Unknown (NEVER NotCommitted), then converges
    //    back to NotCommitted once readable again.
    let _resource_refresh = runtime.hold_resource_preparation_for_test().await?;
    runtime.runtime_db().transaction(|tx| {
        tx.execute_batch(
            "ALTER TABLE agent_identities RENAME TO agent_identities_temporarily_unavailable;",
        )?;
        Ok(())
    })?;
    let while_unreadable = runtime.task_status_read(&task_id).await?.snapshot;
    let unreadable_judgment = while_unreadable.initial_input_delivery.unwrap();
    assert_eq!(unreadable_judgment.state, InitialInputCommitState::Unknown);
    assert_eq!(
        unreadable_judgment.recovery_action,
        InitialInputRecoveryAction::HoldAndRecheck
    );
    assert_eq!(unreadable_judgment.reason, "transient_storage_unavailable");

    // Restore DB readability -> TaskStatus converges from Unknown to NotCommitted.
    runtime.runtime_db().transaction(|tx| {
        tx.execute_batch(
            "ALTER TABLE agent_identities_temporarily_unavailable RENAME TO agent_identities;",
        )?;
        Ok(())
    })?;
    let converged = runtime.task_status_read(&task_id).await?.snapshot;
    let converged_judgment = converged.initial_input_delivery.unwrap();
    assert_eq!(
        converged_judgment.state,
        InitialInputCommitState::NotCommitted
    );
    assert_eq!(
        converged_judgment.identity_state,
        InitialInputIdentityState::Created
    );
    assert_eq!(
        converged_judgment.recovery_action,
        InitialInputRecoveryAction::SafeToRedispatch
    );

    // 4. Whole TaskStatus query unavailable -> returns original error (never NotCommitted).
    drop(_resource_refresh);
    let missing_prepared_id = crate::ids::task_id();
    let _hold_refresh = runtime.hold_resource_preparation_for_test().await?;
    runtime.runtime_db().transaction(|tx| {
        tx.execute_batch("ALTER TABLE tasks RENAME TO tasks_temporarily_unavailable;")?;
        Ok(())
    })?;
    let query_err = runtime
        .task_status_read(&missing_prepared_id)
        .await
        .err()
        .expect("whole query failure must propagate original error");
    assert!(
        !format!("{query_err:#}").contains("not_committed"),
        "whole query failure must never be treated as not_committed"
    );
    runtime.runtime_db().transaction(|tx| {
        tx.execute_batch("ALTER TABLE tasks_temporarily_unavailable RENAME TO tasks;")?;
        Ok(())
    })?;
    drop(_hold_refresh);

    runtime.join_owned_mutations().await?;
    host.shutdown().await?;
    Ok(())
}

#[test]
fn initial_input_delivery_protects_deleting_pruning_canonical_race_and_bound_lookup() -> Result<()>
{
    run_async_with_large_stack(
        "initial-input-delivery-deleting-pruning",
        initial_input_delivery_protects_deleting_pruning_canonical_race_and_bound_lookup_body,
    )
}

async fn initial_input_delivery_protects_deleting_pruning_canonical_race_and_bound_lookup_body(
) -> Result<()> {
    use crate::host::SpawnChildFaultForTest;
    use crate::runtime_db::initial_input_delivery::{
        evaluate_initial_input_delivery, InitialInputJudgmentContext,
    };

    let (_home, host, runtime) = crate::runtime::tests::support::host_backed_test_runtime().await;
    let state = runtime.agent_state().await?;
    let model = default_test_model_resolution(&runtime, &state);

    // 1. Committed failed task (AfterInitialInputCommitBeforeReceipt) retains Committed when:
    //    (a) bound source message is pruned by turn content deletion while identity stays Active;
    //    (b) child identity enters Deleting with messages purged.
    *host.inner.spawn_child_fault.lock().unwrap() =
        Some(SpawnChildFaultForTest::AfterInitialInputCommitBeforeReceipt);
    let committed_err = runtime
        .agent_invocation_service()
        .invoke_with_execution_driver(
            InvokeAgentRequest {
                target: InvokeAgentTarget::NewSubagent {
                    template: None,
                    name: None,
                    workspace_mode: ChildAgentWorkspaceMode::Inherit,
                    model_resolution: Some(model.clone()),
                },
                message: "committed pruning monotonicity test".into(),
                authority_class: AuthorityClass::OperatorInstruction,
            },
            None,
            None,
        )
        .await
        .unwrap_err();
    let committed_details = crate::tool::tool_error_from_anyhow(&committed_err)
        .details
        .expect("failure receipt details");
    let committed_task_id = committed_details["task_id"].as_str().unwrap().to_string();
    let committed_child_id = committed_details["initial_input_delivery"]["child_agent_id"]
        .as_str()
        .unwrap()
        .to_string();
    let committed_source_turn = committed_details["initial_input_delivery"]["source_turn_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        committed_details["initial_input_delivery"]["state"],
        serde_json::json!("committed")
    );

    // (a) Simulate turn content deletion: delete messages and mark content_deleted_at on turn_records
    // while keeping agent_identities.status = 'active'.
    runtime.runtime_db().transaction(|tx| {
        tx.execute(
            "DELETE FROM messages WHERE agent_id = ?1",
            [&committed_child_id],
        )?;
        tx.execute(
            "INSERT OR REPLACE INTO turn_records (
                turn_id, turn_index, agent_id, created_at, completed_at, payload_json, content_deleted_at
             ) VALUES (?1, 1, ?2, ?3, ?3, '{}', ?3)",
            rusqlite::params![
                &committed_source_turn,
                &committed_child_id,
                runtime.now().to_rfc3339(),
            ],
        )?;
        Ok(())
    })?;
    let after_prune = runtime.task_status_read(&committed_task_id).await?.snapshot;
    let after_prune_judgment = after_prune.initial_input_delivery.unwrap();
    assert_eq!(
        after_prune_judgment.state,
        InitialInputCommitState::Committed,
        "sealed committed judgment must never downgrade when source message is pruned"
    );
    assert_eq!(
        after_prune_judgment.recovery_action,
        InitialInputRecoveryAction::InspectOriginalExecution
    );

    // Also verify a bound source_message_id + source_turn_id WITHOUT sealed prior judgment
    // stays Committed when the source turn is marked content_deleted_at.
    let mut unsealed_committed = runtime
        .runtime_db()
        .tasks()
        .latest(&committed_task_id)?
        .unwrap();
    unsealed_committed
        .detail
        .as_mut()
        .unwrap()
        .as_object_mut()
        .unwrap()
        .remove("initial_input_delivery");
    let pruned_bound_judgment = evaluate_initial_input_delivery(
        runtime.runtime_db(),
        &unsealed_committed,
        &InitialInputJudgmentContext::for_task_status(&unsealed_committed),
    );
    assert_eq!(
        pruned_bound_judgment.state,
        InitialInputCommitState::Committed
    );
    assert_eq!(pruned_bound_judgment.reason, "committed_source_turn_pruned");

    // (b) Child identity enters Deleting (messages already purged): committed task stays Committed.
    runtime.runtime_db().transaction(|tx| {
        tx.execute(
            "UPDATE agent_identities
             SET status = 'deleting',
                 payload_json = json_set(payload_json, '$.status', 'deleting')
             WHERE agent_id = ?1",
            [&committed_child_id],
        )?;
        Ok(())
    })?;
    let while_deleting_committed = runtime.task_status_read(&committed_task_id).await?.snapshot;
    assert_eq!(
        while_deleting_committed
            .initial_input_delivery
            .as_ref()
            .map(|j| j.state),
        Some(InitialInputCommitState::Committed)
    );

    // 2. Unsealed/legacy failed tasks MUST NOT infer NotCommitted from empty messages:
    //    (a) Active child whose executed turn was content-deleted -> Unknown (HoldAndRecheck).
    //    (b) Active child with empty messages & no durable negative-commit seal -> Unknown.
    //    (c) Deleting child with purged messages -> Unknown (original_child_history_unavailable).
    //    (d) Live spawn-failure evaluation against a child that already has turn_records -> Unknown.
    *host.inner.spawn_child_fault.lock().unwrap() = Some(
        SpawnChildFaultForTest::BeforeInitialInputCommit(anyhow::anyhow!("pre-commit fixture")),
    );
    let pre_err = runtime
        .agent_invocation_service()
        .invoke_with_execution_driver(
            InvokeAgentRequest {
                target: InvokeAgentTarget::NewSubagent {
                    template: None,
                    name: None,
                    workspace_mode: ChildAgentWorkspaceMode::Inherit,
                    model_resolution: Some(model.clone()),
                },
                message: "legacy pruning guard test".into(),
                authority_class: AuthorityClass::OperatorInstruction,
            },
            None,
            None,
        )
        .await
        .unwrap_err();
    let pre_details = crate::tool::tool_error_from_anyhow(&pre_err)
        .details
        .expect("pre-commit receipt details");
    let pre_task_id = pre_details["task_id"].as_str().unwrap().to_string();
    let pre_child_id = pre_details["initial_input_delivery"]["child_agent_id"]
        .as_str()
        .unwrap()
        .to_string();

    // Strip sealed negative-commit fields to construct a legacy/unsealed failed task record.
    let mut legacy_unsealed = runtime.runtime_db().tasks().latest(&pre_task_id)?.unwrap();
    if let Some(map) = legacy_unsealed
        .detail
        .as_mut()
        .and_then(serde_json::Value::as_object_mut)
    {
        map.remove("initial_input_delivery");
        map.remove("spawn_terminated_before_commit");
    }

    // (b) Empty messages without durable negative-commit seal -> Unknown (never SafeToRedispatch).
    let unsealed_judgment = evaluate_initial_input_delivery(
        runtime.runtime_db(),
        &legacy_unsealed,
        &InitialInputJudgmentContext::for_task_status(&legacy_unsealed),
    );
    assert_eq!(unsealed_judgment.state, InitialInputCommitState::Unknown);
    assert_eq!(
        unsealed_judgment.recovery_action,
        InitialInputRecoveryAction::HoldAndRecheck
    );

    // (a) Active child with a pruned turn in turn_records -> Unknown (never SafeToRedispatch),
    // and (d) even live spawn-failure evaluation refuses NotCommitted when turn_records exist.
    runtime.runtime_db().transaction(|tx| {
        tx.execute(
            "INSERT INTO turn_records (
                turn_id, turn_index, agent_id, created_at, completed_at, payload_json, content_deleted_at
             ) VALUES ('turn-pruned-legacy', 1, ?1, ?2, ?2, '{}', ?2)",
            rusqlite::params![&pre_child_id, runtime.now().to_rfc3339()],
        )?;
        Ok(())
    })?;
    let pruned_legacy_judgment = evaluate_initial_input_delivery(
        runtime.runtime_db(),
        &legacy_unsealed,
        &InitialInputJudgmentContext::for_task_status(&legacy_unsealed),
    );
    assert_eq!(
        pruned_legacy_judgment.state,
        InitialInputCommitState::Unknown
    );
    assert_eq!(
        pruned_legacy_judgment.recovery_action,
        InitialInputRecoveryAction::HoldAndRecheck
    );
    let live_with_turns = evaluate_initial_input_delivery(
        runtime.runtime_db(),
        &legacy_unsealed,
        &InitialInputJudgmentContext {
            known_child: Some((pre_child_id.clone(), 1)),
            spawn_terminated_before_identity: false,
            spawn_path_terminated: true,
            evaluating_spawn_failure: true,
        },
    );
    assert_eq!(live_with_turns.state, InitialInputCommitState::Unknown);
    assert_eq!(
        live_with_turns.reason,
        "child_turn_history_present_without_commit_evidence"
    );

    // (c) Child enters Deleting -> child_history_intact is false -> Unknown.
    runtime.runtime_db().transaction(|tx| {
        tx.execute(
            "UPDATE agent_identities
             SET status = 'deleting',
                 payload_json = json_set(payload_json, '$.status', 'deleting')
             WHERE agent_id = ?1",
            [&pre_child_id],
        )?;
        Ok(())
    })?;
    let deleting_legacy_judgment = evaluate_initial_input_delivery(
        runtime.runtime_db(),
        &legacy_unsealed,
        &InitialInputJudgmentContext::for_task_status(&legacy_unsealed),
    );
    assert_eq!(
        deleting_legacy_judgment.state,
        InitialInputCommitState::Unknown
    );
    assert_eq!(
        deleting_legacy_judgment.reason,
        "original_child_history_unavailable"
    );

    // 3. Bound TaskStatus reads avoid scanning agent_supervisions / full agent_identities:
    //    renaming agent_supervisions must not break a bound TaskStatus lookup.
    let _hold_refresh = runtime.hold_resource_preparation_for_test().await?;
    runtime.runtime_db().transaction(|tx| {
        tx.execute_batch(
            "ALTER TABLE agent_supervisions RENAME TO agent_supervisions_hidden_for_test;",
        )?;
        Ok(())
    })?;
    let bound_read = runtime.task_status_read(&committed_task_id).await?.snapshot;
    assert_eq!(
        bound_read.initial_input_delivery.as_ref().map(|j| j.state),
        Some(InitialInputCommitState::Committed),
        "bound TaskStatus lookup must use primary key without scanning agent_supervisions"
    );
    runtime.runtime_db().transaction(|tx| {
        tx.execute_batch(
            "ALTER TABLE agent_supervisions_hidden_for_test RENAME TO agent_supervisions;",
        )?;
        Ok(())
    })?;
    drop(_hold_refresh);

    // 4. Canonical transition record on concurrent cancellation race:
    //    persist_task_status_direct_record returns the winning Cancelled record,
    //    and fail_new_subagent_invocation_task derives receipt status from it.
    let raced_task = runtime
        .create_agent_invocation_task(
            "concurrent cancel race".into(),
            "race prompt".into(),
            AuthorityClass::OperatorInstruction,
            None,
            true,
            ChildAgentWorkspaceMode::Inherit,
        )
        .await?;
    let mut cancelled = raced_task.clone();
    cancelled.status = TaskStatus::Cancelled;
    cancelled.updated_at = runtime.now();
    runtime
        .persist_task_transition(&cancelled, "task_cancelled_race_fixture")
        .await?;
    let canonical = runtime
        .persist_task_status_direct_record(
            &crate::runtime::agent_services::failed_invocation_task(
                &raced_task,
                &anyhow::anyhow!("late spawn failure"),
            ),
            "task_agent_invocation_failed",
        )
        .await?;
    assert_eq!(
        canonical.status,
        TaskStatus::Cancelled,
        "persist_task_status_direct_record must return the winning canonical terminal record"
    );
    let (receipt_status, receipt_judgment) = runtime
        .fail_new_subagent_invocation_task(
            &raced_task,
            &anyhow::anyhow!("late spawn failure"),
            None,
            true,
        )
        .await;
    let status_snapshot = runtime.task_status_read(&raced_task.id).await?.snapshot;
    assert_eq!(receipt_status, TaskStatus::Cancelled);
    assert_eq!(status_snapshot.status, TaskStatus::Cancelled);
    assert_eq!(
        Some(receipt_judgment),
        status_snapshot.initial_input_delivery
    );

    runtime.join_owned_mutations().await?;
    host.shutdown().await?;
    Ok(())
}

#[test]
fn list_subagents_and_delete_agent_authorization_blockers_and_non_leaking_denials() -> Result<()> {
    run_async_with_large_stack(
        "list-subagents-and-delete-agent-auth",
        list_subagents_and_delete_agent_authorization_blockers_and_non_leaking_denials_body,
    )
}

#[inline(never)]
fn spawn_idle_child_for_cleanup_test<'a>(
    host: &'a crate::host::RuntimeHost,
    parent: &'a RuntimeHandle,
    model: &'a AgentModelResolution,
    workspace_mode: ChildAgentWorkspaceMode,
) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<(String, String)>> + 'a>> {
    use crate::host::SpawnChildFaultForTest;
    use crate::tool::tool_error_from_anyhow;

    let host = host.clone();
    let parent = parent.clone();
    let model = model.clone();
    Box::pin(async move {
        *host.inner.spawn_child_fault.lock().unwrap() =
            Some(SpawnChildFaultForTest::BeforeInitialInputCommit(
                anyhow::anyhow!("fixture pre-enqueue halt"),
            ));
        let err = parent
            .agent_invocation_service()
            .invoke_with_execution_driver(
                InvokeAgentRequest {
                    target: InvokeAgentTarget::NewSubagent {
                        template: None,
                        name: None,
                        workspace_mode,
                        model_resolution: Some(model),
                    },
                    message: "fixture child".into(),
                    authority_class: AuthorityClass::OperatorInstruction,
                },
                None,
                None,
            )
            .await
            .unwrap_err();
        let details = tool_error_from_anyhow(&err).details.unwrap();
        let task_id = details["task_id"].as_str().unwrap().to_string();
        let child_id = details["initial_input_delivery"]["child_agent_id"]
            .as_str()
            .unwrap()
            .to_string();
        // This fixture must present the same idle posture as a retained
        // child. The child runtime may still be finishing its initial
        // resource capture right after the injected pre-enqueue halt.
        if let Some(child_runtime) = host.try_get_loaded_runtime(&child_id).await {
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    if child_runtime.peek_idle_cleanup_blocker().await.is_none() {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("fixture child runtime settles to idle");
        }
        Ok::<(String, String), anyhow::Error>((task_id, child_id))
    })
}

async fn list_subagents_and_delete_agent_authorization_blockers_and_non_leaking_denials_body(
) -> Result<()> {
    assert_historical_broken_task_link_and_missing_row_cleanup().await?;

    let (home, host, parent) = crate::runtime::tests::support::host_backed_test_runtime().await;
    let parent_state = parent.agent_state().await?;
    let model = default_test_model_resolution(&parent, &parent_state);

    // Create two independent agents:
    // - `cleaner` (C): has AgentCreation capability, does NOT supervise A's children.
    // - `peer`: lacks AgentCreation capability, verifies non-leaking denials.
    let cleaner_identity = AgentIdentityRecord::new(
        "cleaner-authorized-5526",
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    let cleaner_relations = crate::runtime_db::agent_relations::independent_creation_records(
        &cleaner_identity,
        None,
        AgentCanonicalDurability::Persistent,
    );
    parent
        .runtime_db()
        .agent_identities()
        .create_with_relations(&cleaner_identity, &cleaner_relations)?;
    host.cache_agent_identity(&cleaner_identity)?;
    let cleaner = host.get_or_create_agent(&cleaner_identity.agent_id).await?;

    let peer_identity = AgentIdentityRecord::new(
        "peer-unauthorized-5350",
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    let mut peer_relations = crate::runtime_db::agent_relations::independent_creation_records(
        &peer_identity,
        None,
        AgentCanonicalDurability::Persistent,
    );
    peer_relations.capability_policy = Some(AgentCapabilityPolicyRecord {
        agent_id: peer_identity.agent_id.clone(),
        revision: 1,
        rules: vec![AgentCapabilityPolicyRule {
            family: AgentCapabilityFamily::AgentCreation,
            effect: AgentPolicyEffect::Deny,
        }],
        created_at: chrono::Utc::now(),
    });
    parent
        .runtime_db()
        .agent_identities()
        .create_with_relations(&peer_identity, &peer_relations)?;
    host.cache_agent_identity(&peer_identity)?;
    let peer = host.get_or_create_agent(&peer_identity.agent_id).await?;

    let child_id = assert_delete_agent_denials_and_preconditions(
        &host,
        &parent,
        &cleaner,
        &peer,
        &model,
        &parent_state.id,
    )
    .await?;

    assert_worktree_non_blocker_concurrent_recreate_and_busy(
        &home,
        &host,
        &parent,
        &cleaner,
        &peer,
        &model,
        &parent_state.id,
        &child_id,
    )
    .await?;

    parent.join_owned_mutations().await?;
    host.shutdown().await?;
    Ok(())
}

#[inline(never)]
fn assert_historical_broken_task_link_and_missing_row_cleanup(
) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<()>>>> {
    use crate::tool::tool_error_from_anyhow;

    Box::pin(async move {
        // Case 1 (isolated host, #5526 split):
        // (1a) Historical broken task link where fail_agent_invocation_task persisted
        // Failed without binding child_agent_id, while create_child_identity wrote
        // agent_identities + agent_supervisions. Independent evidence proves the
        // initial input was never committed and no other obligations exist, so
        // independent cleanup agent C (not supervising B, and ListSubagents on C
        // does not list B) verifies B via GetAgent, preflights eligible via
        // DeleteAgent(dry_run=true), cleans up B to completion, and replays the
        // same job idempotently.
        // (1b) Missing delegated task row (insufficient evidence) still rejects.
        let (_drift_home, drift_host, drift_parent) =
            crate::runtime::tests::support::host_backed_test_runtime().await;
        let drift_parent_state = drift_parent.agent_state().await?;
        let drift_cleaner_id = AgentIdentityRecord::new(
            "drift-cleaner-c",
            AgentKind::Named,
            AgentVisibility::Public,
            AgentOwnership::SelfOwned,
            AgentProfilePreset::PublicNamed,
            None,
            None,
        );
        let drift_cleaner_rel = crate::runtime_db::agent_relations::independent_creation_records(
            &drift_cleaner_id,
            None,
            AgentCanonicalDurability::Persistent,
        );
        drift_parent
            .runtime_db()
            .agent_identities()
            .create_with_relations(&drift_cleaner_id, &drift_cleaner_rel)?;
        drift_host.cache_agent_identity(&drift_cleaner_id)?;
        let drift_cleaner = drift_host
            .get_or_create_agent(&drift_cleaner_id.agent_id)
            .await?;

        let drift_at = drift_parent.now();
        let drift_task_id = crate::ids::task_id();
        let drift_task = TaskRecord {
            id: drift_task_id.clone(),
            agent_id: drift_parent_state.id.clone(),
            kind: TaskKind::ActorInvocation,
            status: TaskStatus::Failed,
            created_at: drift_at,
            updated_at: drift_at,
            parent_message_id: None,
            work_item_id: None,
            summary: Some("pre-fix failed invocation without child binding".into()),
            detail: Some(serde_json::json!({
                "created_new_subagent": true,
                "error": "database is locked",
            })),
            recovery: Some(TaskRecoverySpec::AgentInvocation {
                summary: "pre-fix failed invocation without child binding".into(),
                prompt: "drift fixture child".into(),
                authority_class: AuthorityClass::OperatorInstruction,
                target_agent_id: None,
                created_new_subagent: true,
                workspace_mode: ChildAgentWorkspaceMode::Inherit,
                lifecycle_disposition: AgentLifecycleDisposition::Retain,
            }),
        };
        drift_parent
            .persist_task_transition(&drift_task, "task_agent_invocation_failed")
            .await?;
        let drift_child_id = crate::ids::runtime_id("subagent");
        let mut drift_child_identity = AgentIdentityRecord::new(
            drift_child_id.clone(),
            AgentKind::Child,
            AgentVisibility::Private,
            AgentOwnership::ParentSupervised,
            AgentProfilePreset::PrivateChild,
            Some(drift_parent_state.id.clone()),
            Some(drift_task_id.clone()),
        )
        .with_lineage_parent_agent_id(Some(drift_parent_state.id.clone()));
        drift_child_identity.durability = Some(AgentDurability::Ephemeral);
        let drift_relations = crate::runtime_db::agent_relations::supervised_creation_records(
            &drift_child_identity,
            &drift_parent_state.id,
            &drift_task_id,
            None,
        );
        drift_parent
            .runtime_db()
            .agent_identities()
            .create_with_relations(&drift_child_identity, &drift_relations)?;
        drift_host.cache_agent_identity(&drift_child_identity)?;
        let _drift_child_runtime = drift_host.get_or_create_agent(&drift_child_id).await?;
        drift_host.unload_runtime(&drift_child_id).await;

        // C's ListSubagents does NOT list A's child B, yet C can verify B's
        // current incarnation via GetAgent without waking B.
        let cleaner_subs = drift_cleaner.list_subagents(Some(50), None, true).await?;
        assert!(cleaner_subs.subagents.is_empty());
        let observed = drift_cleaner
            .agent_status_projection_for(Some(&drift_child_id))
            .await?;
        assert_eq!(observed.identity.incarnation, 1);
        assert!(
            drift_host
                .try_get_loaded_runtime(&drift_child_id)
                .await
                .is_none(),
            "GetAgent read must keep unloaded target unloaded"
        );

        // Read-only preflight from C returns eligible without writing or waking.
        let preflight_res = delete_agent::execute(
            &drift_cleaner,
            &serde_json::json!({
                "agent_id": drift_child_id,
                "incarnation": 1,
                "dry_run": true
            }),
        )
        .await?;
        let preflight = &preflight_res.envelope.result.as_ref().unwrap()["preflight"];
        assert_eq!(preflight["verdict"], "eligible");
        assert_eq!(preflight["safe_to_submit"], true);
        assert!(
            drift_host
                .try_get_loaded_runtime(&drift_child_id)
                .await
                .is_none(),
            "preflight must not wake unloaded target"
        );
        assert_eq!(
            drift_host
                .agent_identity_record(&drift_child_id)?
                .unwrap()
                .status,
            AgentRegistryStatus::Active
        );

        // C submits safe cleanup -> completes to Deleted; replay returns same job.
        let cleaned = delete_agent::execute(
            &drift_cleaner,
            &serde_json::json!({ "agent_id": drift_child_id, "incarnation": 1 }),
        )
        .await?;
        let drift_job: AgentDeletionJob =
            serde_json::from_value(cleaned.envelope.result.as_ref().unwrap()["deletion"].clone())?;
        let replay = delete_agent::execute(
            &drift_parent,
            &serde_json::json!({ "agent_id": drift_child_id, "incarnation": 1 }),
        )
        .await?;
        let replay_job: AgentDeletionJob =
            serde_json::from_value(replay.envelope.result.as_ref().unwrap()["deletion"].clone())?;
        assert_eq!(replay_job.deletion_id, drift_job.deletion_id);

        let preflight_existing = delete_agent::execute(
            &drift_cleaner,
            &serde_json::json!({
                "agent_id": drift_child_id,
                "incarnation": 1,
                "dry_run": true
            }),
        )
        .await?;
        assert_eq!(
            preflight_existing.envelope.result.as_ref().unwrap()["preflight"]["verdict"],
            "existing_job"
        );
        drift_host.execute_deletion_job(drift_job).await?;
        assert_eq!(
            drift_host
                .agent_identity_record(&drift_child_id)?
                .unwrap()
                .status,
            AgentRegistryStatus::Deleted
        );

        // (1b) Supervision anomaly with missing delegated task row (缺行) still rejects.
        let missing_task_child_id = crate::ids::runtime_id("subagent");
        let mut missing_child = AgentIdentityRecord::new(
            missing_task_child_id.clone(),
            AgentKind::Child,
            AgentVisibility::Private,
            AgentOwnership::ParentSupervised,
            AgentProfilePreset::PrivateChild,
            Some(drift_parent_state.id.clone()),
            Some("task-missing-row-5526".into()),
        )
        .with_lineage_parent_agent_id(Some(drift_parent_state.id.clone()));
        missing_child.durability = Some(AgentDurability::Ephemeral);
        let missing_rel = crate::runtime_db::agent_relations::supervised_creation_records(
            &missing_child,
            &drift_parent_state.id,
            "task-missing-row-5526",
            None,
        );
        drift_parent
            .runtime_db()
            .agent_identities()
            .create_with_relations(&missing_child, &missing_rel)?;
        drift_host.cache_agent_identity(&missing_child)?;
        let _missing_rt = drift_host
            .get_or_create_agent(&missing_task_child_id)
            .await?;
        drift_parent.runtime_db().transaction(|tx| {
            tx.execute(
                "DELETE FROM agent_supervisions WHERE child_agent_id = ?1",
                [&missing_task_child_id],
            )?;
            Ok(())
        })?;
        let missing_preflight = delete_agent::execute(
            &drift_cleaner,
            &serde_json::json!({
                "agent_id": missing_task_child_id,
                "incarnation": 1,
                "dry_run": true
            }),
        )
        .await?;
        assert_eq!(
            missing_preflight.envelope.result.as_ref().unwrap()["preflight"]["verdict"],
            "insufficient_evidence"
        );
        let missing_err = delete_agent::execute(
            &drift_cleaner,
            &serde_json::json!({ "agent_id": missing_task_child_id, "incarnation": 1 }),
        )
        .await
        .expect_err("missing delegated task row must reject safe cleanup");
        let missing_tool_err = tool_error_from_anyhow(&missing_err);
        assert_eq!(missing_tool_err.kind, "agent_cleanup_insufficient_evidence");
        assert_eq!(
            drift_host
                .agent_identity_record(&missing_task_child_id)?
                .unwrap()
                .status,
            AgentRegistryStatus::Active
        );

        drift_parent.join_owned_mutations().await?;
        drift_host.shutdown().await?;
        Ok(())
    })
}

#[inline(never)]
fn assert_delete_agent_denials_and_preconditions<'a>(
    host: &'a crate::host::RuntimeHost,
    parent: &'a RuntimeHandle,
    cleaner: &'a RuntimeHandle,
    peer: &'a RuntimeHandle,
    model: &'a AgentModelResolution,
    parent_agent_id: &'a str,
) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<String>> + 'a>> {
    use crate::tool::tool_error_from_anyhow;

    Box::pin(async move {
        // Case 2: Caller lacking AgentCreation capability (`peer`) receives
        // identical generic denial for:
        //   (a) real child with right incarnation, (b) real child with wrong incarnation,
        //   (c) nonexistent target, (d) public named agent, (e) default agent —
        //   for BOTH dry_run=true and dry_run=false — zero leakage!
        let (_ok_task_id, child_id) = spawn_idle_child_for_cleanup_test(
            host,
            parent,
            model,
            ChildAgentWorkspaceMode::Inherit,
        )
        .await?;
        let public_other = AgentIdentityRecord::new(
            "public-other-5350",
            AgentKind::Named,
            AgentVisibility::Public,
            AgentOwnership::SelfOwned,
            AgentProfilePreset::PublicNamed,
            None,
            None,
        );
        let rel = crate::runtime_db::agent_relations::independent_creation_records(
            &public_other,
            None,
            AgentCanonicalDurability::Persistent,
        );
        parent
            .runtime_db()
            .agent_identities()
            .create_with_relations(&public_other, &rel)?;
        host.cache_agent_identity(&public_other)?;

        let mut peer_denials = Vec::new();
        for dry_run in [false, true] {
            for (target_id, inc) in [
                (child_id.as_str(), 1u64),
                (child_id.as_str(), 999u64),
                ("nonexistent-agent-5350", 1u64),
                (public_other.agent_id.as_str(), 1u64),
                (parent_agent_id, 1u64),
            ] {
                let err = delete_agent::execute(
                    peer,
                    &serde_json::json!({
                        "agent_id": target_id,
                        "incarnation": inc,
                        "dry_run": dry_run
                    }),
                )
                .await
                .expect_err("caller lacking AgentCreation must be denied");
                let tool_err = tool_error_from_anyhow(&err);
                assert_eq!(tool_err.kind, "agent_cleanup_capability_denied");
                assert_eq!(
                    tool_err.details,
                    Some(serde_json::json!({
                        "category": "authorization_denied",
                        "unmet_conditions": ["missing_agent_creation_capability"]
                    }))
                );
                assert!(!tool_err.message.contains(target_id));
                assert!(!tool_err.message.contains("incarnation"));
                assert!(!tool_err.message.contains(parent_agent_id));
                peer_denials.push((
                    tool_err.kind,
                    tool_err.message,
                    tool_err.details,
                    tool_err.recovery_hint,
                ));
            }
        }
        for denial in &peer_denials[1..] {
            assert_eq!(
                denial, &peer_denials[0],
                "capability denials must be indistinguishable across targets and dry_run"
            );
        }

        // Case 3: Authorized caller with stale incarnation -> explicit stale_target_incarnation.
        let stale_err = delete_agent::execute(
            cleaner,
            &serde_json::json!({ "agent_id": child_id, "incarnation": 9 }),
        )
        .await
        .expect_err("stale incarnation must reject");
        let stale_tool_err = tool_error_from_anyhow(&stale_err);
        assert_eq!(stale_tool_err.kind, "agent_cleanup_stale_incarnation");
        assert_eq!(
            stale_tool_err.details.as_ref().unwrap()["category"],
            "stale_incarnation"
        );
        assert!(stale_tool_err.details.as_ref().unwrap()["unmet_conditions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "stale_target_incarnation"));

        // Case 4: Durability/attachment mismatch -> rejected with explicit not_applicable.
        let (_dur_task, dur_child) = spawn_idle_child_for_cleanup_test(
            host,
            parent,
            model,
            ChildAgentWorkspaceMode::Inherit,
        )
        .await?;
        parent
            .runtime_db()
            .agent_canonical_relations()
            .upsert_durability(&AgentDurabilityRecord {
                agent_id: dur_child.clone(),
                durability: AgentCanonicalDurability::Persistent,
                revision: 99,
                created_at: chrono::Utc::now(),
            })?;
        parent
            .runtime_db()
            .agent_canonical_relations()
            .upsert_lifecycle_attachment(&AgentLifecycleAttachmentRecord {
                agent_id: dur_child.clone(),
                attachment: AgentLifecycleAttachment::Independent,
                revision: 99,
                created_at: chrono::Utc::now(),
            })?;
        let dur_err = delete_agent::execute(
            cleaner,
            &serde_json::json!({ "agent_id": dur_child, "incarnation": 1 }),
        )
        .await
        .expect_err("persistent/independent child must not be deleted");
        let dur_tool_err = tool_error_from_anyhow(&dur_err);
        assert_eq!(dur_tool_err.kind, "agent_cleanup_not_applicable");
        let unmet = dur_tool_err.details.as_ref().unwrap()["unmet_conditions"]
            .as_array()
            .unwrap();
        assert!(unmet.iter().any(|v| v == "durability_not_ephemeral"));
        assert!(unmet
            .iter()
            .any(|v| v == "lifecycle_not_supervision_attached"));
        assert_eq!(
            host.agent_identity_record(&dur_child)?.unwrap().status,
            AgentRegistryStatus::Active
        );

        // Case 5 (split, #5526): Closed supervision alone neither blocks nor grants
        // authority. With an intact bound failed/uncommitted task (independent
        // evidence sufficient), safe cleanup succeeds; without task evidence it rejects.
        let (_closed_task, closed_child) = spawn_idle_child_for_cleanup_test(
            host,
            parent,
            model,
            ChildAgentWorkspaceMode::Inherit,
        )
        .await?;
        parent.runtime_db().transaction(|tx| {
            crate::runtime_db::agent_relations::transition_supervision_state_tx(
                tx,
                &closed_child,
                AgentSupervisionState::Closed,
                0,
                chrono::Utc::now(),
            )
        })?;
        let closed_preflight = delete_agent::execute(
            cleaner,
            &serde_json::json!({
                "agent_id": closed_child,
                "incarnation": 1,
                "dry_run": true
            }),
        )
        .await?;
        assert_eq!(
            closed_preflight.envelope.result.as_ref().unwrap()["preflight"]["verdict"],
            "eligible"
        );
        let closed_ok = delete_agent::execute(
            cleaner,
            &serde_json::json!({ "agent_id": closed_child, "incarnation": 1 }),
        )
        .await?;
        assert_eq!(
            closed_ok.envelope.result.as_ref().unwrap()["deletion"]["agent_id"],
            closed_child
        );

        // Case 6: Preflight eligible, then new active queued input arrives -> commit
        // atomically rejects with active_blocker and does not delete.
        let (_queued_task, queued_child) = spawn_idle_child_for_cleanup_test(
            host,
            parent,
            model,
            ChildAgentWorkspaceMode::Inherit,
        )
        .await?;
        let preflight_before_queue = delete_agent::execute(
            cleaner,
            &serde_json::json!({
                "agent_id": queued_child,
                "incarnation": 1,
                "dry_run": true
            }),
        )
        .await?;
        assert_eq!(
            preflight_before_queue.envelope.result.as_ref().unwrap()["preflight"]["verdict"],
            "eligible"
        );
        parent.runtime_db().transaction(|tx| {
            let msg = MessageEnvelope::new(
                queued_child.clone(),
                MessageKind::InternalFollowup,
                MessageOrigin::System {
                    subsystem: "test".into(),
                },
                AuthorityClass::RuntimeInstruction,
                Priority::Normal,
                MessageBody::Text {
                    text: "active queued input".into(),
                },
            );
            crate::runtime_db::evidence::append_message_tx(tx, &msg)?;
            crate::runtime_db::repositories::upsert_queue_entry_tx(
                tx,
                &QueueEntryRecord {
                    message_id: msg.id,
                    agent_id: queued_child.clone(),
                    priority: Priority::Normal,
                    status: QueueEntryStatus::Queued,
                    created_at: msg.created_at,
                    updated_at: msg.created_at,
                },
            )?;
            Ok(())
        })?;
        let queued_err = delete_agent::execute(
            cleaner,
            &serde_json::json!({ "agent_id": queued_child, "incarnation": 1 }),
        )
        .await
        .expect_err("active queued input arriving after preflight must block deletion");
        let queued_tool_err = tool_error_from_anyhow(&queued_err);
        assert_eq!(queued_tool_err.kind, "agent_cleanup_blocked");
        assert_eq!(
            queued_tool_err.details.as_ref().unwrap()["category"],
            "active_blocker"
        );
        assert_eq!(
            queued_tool_err.details.as_ref().unwrap()["blocker"],
            "queued_or_claimed_input"
        );
        assert_eq!(
            host.agent_identity_record(&queued_child)?.unwrap().status,
            AgentRegistryStatus::Active
        );
        Ok(child_id)
    })
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn assert_worktree_non_blocker_concurrent_recreate_and_busy<'a>(
    home: &'a tempfile::TempDir,
    host: &'a crate::host::RuntimeHost,
    parent: &'a RuntimeHandle,
    cleaner: &'a RuntimeHandle,
    peer: &'a RuntimeHandle,
    model: &'a AgentModelResolution,
    parent_agent_id: &'a str,
    child_id: &'a str,
) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<()>> + 'a>> {
    use crate::tool::tool_error_from_anyhow;

    Box::pin(async move {
        // Case 7: A shared, dirty managed worktree is not a deletion blocker.
        let repo = crate::runtime::http_test_support::enter_worktree_spawn_test_project(
            home, host, parent,
        )
        .await?;
        init_git_repo_for_spawn_test(&repo)?;
        let (_wt_task, wt_child) = spawn_idle_child_for_cleanup_test(
            host,
            parent,
            model,
            ChildAgentWorkspaceMode::Worktree,
        )
        .await?;
        let wt_child_state = host
            .get_agent_for_local_status(&wt_child)
            .await
            .map_err(anyhow::Error::from)?
            .agent_state()
            .await?;
        let wt_entry = wt_child_state
            .active_workspace_entry
            .as_ref()
            .expect("worktree attached to child")
            .clone();
        std::fs::write(
            std::path::Path::new(&wt_entry.cwd).join("tracked"),
            "dirty edit\n",
        )?;
        // Reading local status can start a resource refresh. Wait for that
        // independent exit gate, but never mask a workspace rejection.
        let delete_idle = |id: String| {
            tokio::time::timeout(std::time::Duration::from_secs(10), async move {
                let args = serde_json::json!({ "agent_id": id, "incarnation": 1 });
                loop {
                    match delete_agent::execute(parent, &args).await {
                        Err(error)
                            if error.to_string().contains("resource_refresh_exit_pending") =>
                        {
                            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                        }
                        result => break result,
                    }
                }
            })
        };
        let accepted = delete_idle(wt_child.clone()).await??;
        assert!(!format!("{accepted:?}").contains(&wt_entry.execution_root_id));
        assert_eq!(
            std::fs::read_to_string(std::path::Path::new(&wt_entry.cwd).join("tracked"))?,
            "dirty edit\n"
        );
        assert_eq!(
            host.agent_identity_record(&wt_child)?.unwrap().status,
            AgentRegistryStatus::Deleting
        );

        // Case 8: Concurrent safe cleanup from A and C -> single durable job;
        // complete deletion + recreate same agent_id as an independent incarnation 2:
        // Replaying inc 1 gets stale_incarnation without current identity details;
        // requesting inc 2 on recreated public agent gets not_applicable;
        // unprivileged peer gets generic capability denial.
        let delete_args = serde_json::json!({ "agent_id": child_id, "incarnation": 1 });
        let (res_a, res_c) = tokio::join!(
            delete_agent::execute(parent, &delete_args),
            delete_agent::execute(cleaner, &delete_args),
        );
        let ok_a = res_a?;
        let ok_c = res_c?;
        let job: AgentDeletionJob =
            serde_json::from_value(ok_a.envelope.result.as_ref().unwrap()["deletion"].clone())?;
        let job_c: AgentDeletionJob =
            serde_json::from_value(ok_c.envelope.result.as_ref().unwrap()["deletion"].clone())?;
        assert_eq!(job.agent_id, child_id);
        assert_eq!(
            job_c.deletion_id, job.deletion_id,
            "concurrent safe cleanup must create at most one durable job"
        );
        host.execute_deletion_job(job).await?;
        host.create_public_named_agent(child_id, None, None, None)
            .await?;
        let stale_after_recreate_err = delete_agent::execute(
            cleaner,
            &serde_json::json!({ "agent_id": child_id, "incarnation": 1 }),
        )
        .await
        .expect_err("stale replay after same-id recreation must reject");
        let stale_after_recreate_tool_err = tool_error_from_anyhow(&stale_after_recreate_err);
        assert_eq!(
            stale_after_recreate_tool_err.kind,
            "agent_cleanup_stale_incarnation"
        );
        assert_eq!(
            stale_after_recreate_tool_err.details,
            Some(serde_json::json!({
                "category": "stale_incarnation",
                "unmet_conditions": ["stale_target_incarnation"],
                "expected_incarnation": 1,
            }))
        );
        assert_eq!(
            stale_after_recreate_tool_err.message,
            "agent_cleanup_stale_incarnation: the requested incarnation was already deleted"
        );
        assert_eq!(
            stale_after_recreate_tool_err.recovery_hint.as_deref(),
            Some("do not retry deletion of this incarnation")
        );
        let new_inc_err = delete_agent::execute(
            cleaner,
            &serde_json::json!({ "agent_id": child_id, "incarnation": 2 }),
        )
        .await
        .expect_err("recreated public named agent is not eligible for safe cleanup");
        let new_inc_tool_err = tool_error_from_anyhow(&new_inc_err);
        assert_eq!(new_inc_tool_err.kind, "agent_cleanup_not_supervised_child");
        assert_eq!(
            new_inc_tool_err.details.as_ref().unwrap()["category"],
            "not_applicable"
        );
        // Unprivileged peer still gets identical generic capability denial on recreated agent.
        for incarnation in [1u64, 2, 3] {
            let err = delete_agent::execute(
                peer,
                &serde_json::json!({ "agent_id": child_id, "incarnation": incarnation }),
            )
            .await
            .expect_err("caller lacking capability must still get generic denial");
            let denial = tool_error_from_anyhow(&err);
            assert_eq!(denial.kind, "agent_cleanup_capability_denied");
        }

        // Case 9: Missing AgentCreation capability on supervising parent -> capability denied.
        let (_cap_task, cap_child) = spawn_idle_child_for_cleanup_test(
            host,
            parent,
            model,
            ChildAgentWorkspaceMode::Inherit,
        )
        .await?;
        parent
            .runtime_db()
            .agent_canonical_relations()
            .upsert_capability_policy(&AgentCapabilityPolicyRecord {
                agent_id: parent_agent_id.to_owned(),
                revision: 99,
                rules: vec![AgentCapabilityPolicyRule {
                    family: AgentCapabilityFamily::AgentCreation,
                    effect: AgentPolicyEffect::Deny,
                }],
                created_at: chrono::Utc::now(),
            })?;
        let cap_err = delete_agent::execute(
            parent,
            &serde_json::json!({ "agent_id": cap_child, "incarnation": 1 }),
        )
        .await
        .expect_err("parent lacking agent_creation capability must be denied");
        let cap_tool_err = tool_error_from_anyhow(&cap_err);
        assert_eq!(cap_tool_err.kind, "agent_cleanup_capability_denied");
        assert_eq!(
            cap_tool_err.details.as_ref().unwrap()["category"],
            "authorization_denied"
        );
        assert!(cap_tool_err.details.as_ref().unwrap()["unmet_conditions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "missing_agent_creation_capability"));
        assert_eq!(
            host.agent_identity_record(&cap_child)?.unwrap().status,
            AgentRegistryStatus::Active
        );

        // Case 10: Transient DB busy classification on DeleteAgent -> transient_unavailable (retryable).
        let busy_err = delete_agent::map_delete_agent_error_for_test(anyhow::Error::new(
            crate::runtime_db::RuntimeDbRetryableError::new(
                "validate_parent_cleanup_tx",
                std::path::Path::new("runtime.sqlite"),
                rusqlite::Error::SqliteFailure(
                    rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
                    Some("database is locked".into()),
                ),
            ),
        ));
        let busy_tool_err = tool_error_from_anyhow(&busy_err);
        assert_eq!(busy_tool_err.kind, "runtime_db_busy");
        assert!(busy_tool_err.retryable);
        assert_eq!(
            busy_tool_err.details.as_ref().unwrap()["category"],
            "transient_unavailable"
        );
        Ok(())
    })
}

/// Regression (#5526 acceptance item 3):
/// Restart interruption after child identity creation (before initial-input
/// enqueue) preserves the known child binding and initial-input evidence on
/// the `Interrupted` task record so canonical relations stay `Resolved`.
#[tokio::test]
async fn restart_interruption_preserves_unbound_new_subagent_binding_and_initial_input_evidence(
) -> Result<()> {
    let (_home, host, parent) = crate::runtime::tests::support::host_backed_test_runtime().await;
    let parent_state = parent.agent_state().await?;

    let interrupted_task = parent
        .create_agent_invocation_task(
            "restart after child identity".into(),
            "prompt".into(),
            AuthorityClass::OperatorInstruction,
            None,
            true,
            ChildAgentWorkspaceMode::Inherit,
        )
        .await?;
    let child_id = crate::ids::runtime_id("subagent");
    let mut child_identity = AgentIdentityRecord::new(
        child_id.clone(),
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some(parent_state.id.clone()),
        Some(interrupted_task.id.clone()),
    )
    .with_lineage_parent_agent_id(Some(parent_state.id.clone()));
    child_identity.durability = Some(AgentDurability::Ephemeral);
    let child_relations = crate::runtime_db::agent_relations::supervised_creation_records(
        &child_identity,
        &parent_state.id,
        &interrupted_task.id,
        None,
    );
    parent
        .runtime_db()
        .agent_identities()
        .create_child_with_active_task_relations(
            &child_identity,
            &child_relations,
            &parent_state.id,
            &interrupted_task.id,
        )?;
    host.cache_agent_identity(&child_identity)?;
    let _child_rt = host.get_or_create_agent(&child_id).await?;

    // Unload and reload parent: real bootstrap recovery interrupts the in-flight
    // task and preserves child_agent_id, target, and initial_input_delivery.
    parent.join_owned_mutations().await?;
    host.unload_runtime(&parent_state.id).await;
    let reloaded = host.default_runtime().await?;
    reloaded.wait_for_bootstrap().await?;

    let persisted = reloaded
        .runtime_db()
        .tasks()
        .latest(&interrupted_task.id)?
        .expect("interrupted task survives restart");
    assert_eq!(persisted.status, TaskStatus::Interrupted);
    assert_eq!(
        persisted
            .detail
            .as_ref()
            .and_then(|d| d.get("child_agent_id"))
            .and_then(serde_json::Value::as_str),
        Some(child_id.as_str()),
        "restart interruption must preserve known child_agent_id binding"
    );
    assert_eq!(
        persisted.target().map(|t| (t.agent_id, t.incarnation)),
        Some((child_id.clone(), Some(1))),
        "restart interruption must preserve typed target binding"
    );
    let relations = reloaded
        .runtime_db()
        .agent_canonical_relations()
        .latest(&child_id)?
        .expect("canonical relations present after restart");
    assert_eq!(
        relations.resolution,
        AgentCanonicalResolution::Resolved,
        "restart interruption must not create Supervision:Contradictory drift: {:?}",
        relations.issues
    );
    let status_snapshot = reloaded
        .task_status_read(&interrupted_task.id)
        .await?
        .snapshot;
    let delivery = status_snapshot
        .initial_input_delivery
        .expect("initial_input_delivery present after restart");
    assert_eq!(delivery.child_agent_id.as_deref(), Some(child_id.as_str()));
    assert_eq!(delivery.child_incarnation, Some(1));

    reloaded.join_owned_mutations().await?;
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn loaded_runtime_peek_idle_cleanup_blocker_matches_refresh_and_admission_guards(
) -> Result<()> {
    let (_home, host, parent) = crate::runtime::tests::support::host_backed_test_runtime().await;
    parent.wait_for_bootstrap().await?;
    // Wait briefly for initial idle settlement before inspecting peek_idle_cleanup_blocker.
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if parent.peek_idle_cleanup_blocker().await.is_none() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("parent runtime settles to idle");

    {
        let _refresh_guard = parent.hold_resource_refresh_for_test().await?;
        assert_eq!(
            parent.peek_idle_cleanup_blocker().await,
            Some("resource_refresh_exit_pending")
        );
    }
    assert_eq!(parent.peek_idle_cleanup_blocker().await, None);

    {
        let _lease = parent.inner.execution_admission.lease()?;
        assert_eq!(
            parent.peek_idle_cleanup_blocker().await,
            Some("in_flight_admission")
        );
    }
    assert_eq!(parent.peek_idle_cleanup_blocker().await, None);

    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn lifecycle_stop_interruption_preserves_binding_and_respects_frozen_source_binding(
) -> Result<()> {
    let (_home, host, parent) = crate::runtime::tests::support::host_backed_test_runtime().await;
    let parent_state = parent.agent_state().await?;

    // Case 1: Unbound new-subagent task interrupted via lifecycle stop preserves
    // child_agent_id, target, and initial_input_delivery.
    let task_unbound = parent
        .create_agent_invocation_task(
            "stop after child identity".into(),
            "prompt".into(),
            AuthorityClass::OperatorInstruction,
            None,
            true,
            ChildAgentWorkspaceMode::Inherit,
        )
        .await?;
    let child_id = crate::ids::runtime_id("subagent");
    let mut child_identity = AgentIdentityRecord::new(
        child_id.clone(),
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some(parent_state.id.clone()),
        Some(task_unbound.id.clone()),
    )
    .with_lineage_parent_agent_id(Some(parent_state.id.clone()));
    child_identity.durability = Some(AgentDurability::Ephemeral);
    let child_relations = crate::runtime_db::agent_relations::supervised_creation_records(
        &child_identity,
        &parent_state.id,
        &task_unbound.id,
        None,
    );
    parent
        .runtime_db()
        .agent_identities()
        .create_child_with_active_task_relations(
            &child_identity,
            &child_relations,
            &parent_state.id,
            &task_unbound.id,
        )?;

    // Case 2: Historical task that already has `target(ChildAgent)` + `source_message_id`
    // while `child_agent_id` is absent must NOT fail storage immutability check on interruption.
    let now = parent.now();
    let task_frozen = TaskRecord {
        id: "task-frozen-source-binding-5526".into(),
        agent_id: parent_state.id.clone(),
        kind: TaskKind::ActorInvocation,
        status: TaskStatus::Running,
        created_at: now,
        updated_at: now,
        parent_message_id: None,
        work_item_id: None,
        summary: Some("frozen source binding".into()),
        detail: Some(serde_json::json!({
            "created_new_subagent": true,
            "source_message_id": "msg-frozen-source-5526",
            "target": { "kind": "child_agent", "agent_id": "child-frozen-5526", "incarnation": 1 }
        })),
        recovery: Some(TaskRecoverySpec::AgentInvocation {
            summary: "frozen source binding".into(),
            prompt: "prompt".into(),
            authority_class: AuthorityClass::OperatorInstruction,
            target_agent_id: None,
            created_new_subagent: true,
            workspace_mode: ChildAgentWorkspaceMode::Inherit,
            lifecycle_disposition: AgentLifecycleDisposition::Retain,
        }),
    };
    crate::runtime::tests::support::persist_task_transition(
        &parent,
        &task_frozen,
        "frozen_source_binding_fixture",
    )
    .await?;

    let interrupted = parent
        .interrupt_active_tasks_for_lifecycle_stop(vec![task_unbound.clone(), task_frozen.clone()])
        .await?;
    assert_eq!(interrupted.len(), 2);

    let persisted_unbound = parent
        .runtime_db()
        .tasks()
        .latest(&task_unbound.id)?
        .expect("unbound task persisted");
    assert_eq!(persisted_unbound.status, TaskStatus::Interrupted);
    assert_eq!(
        persisted_unbound
            .detail
            .as_ref()
            .and_then(|d| d.get("child_agent_id"))
            .and_then(serde_json::Value::as_str),
        Some(child_id.as_str())
    );
    assert!(persisted_unbound
        .detail
        .as_ref()
        .and_then(|d| d.get("initial_input_delivery"))
        .is_some());

    let persisted_frozen = parent
        .runtime_db()
        .tasks()
        .latest(&task_frozen.id)?
        .expect("frozen task persisted without source_binding_conflict");
    assert_eq!(persisted_frozen.status, TaskStatus::Interrupted);
    assert!(
        persisted_frozen
            .detail
            .as_ref()
            .and_then(|d| d.get("child_agent_id"))
            .is_none(),
        "frozen source binding must leave child_agent_id untouched"
    );

    parent.join_owned_mutations().await?;
    host.shutdown().await?;
    Ok(())
}
