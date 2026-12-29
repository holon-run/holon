//! Deterministic acceptance tests for #5575 (explicit control-plane force
//! delete for currently supervised private ephemeral children) and joint
//! #5575 + #5574 Workspace handoff conflict & recovery scenarios.

use super::*;
use crate::deletion::DELETION_MAX_ATTEMPTS;
use crate::host::ForceDeleteSubmitOptions;
use crate::types::{
    AgentDeletionFailureKind, AgentDeletionMode, AgentDeletionPhase, AgentDeletionRequiredInput,
    AgentDeletionResolution, AgentDeletionStatus, AgentDurability, ExecutionRootEntry,
    WorktreeArtifactMetadata, WorktreeProvenance,
};

fn git(path: &Path, args: &[&str]) {
    let output = std::process::Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(args)
        .current_dir(path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn force_opts(
    incarnation: u64,
    reason: &str,
    cascade: bool,
    token: Option<String>,
) -> ForceDeleteSubmitOptions {
    ForceDeleteSubmitOptions {
        expected_incarnation: incarnation,
        reason: reason.into(),
        confirm: true,
        cascade_supervised_children: cascade,
        archive: true,
        confirmation_token: token,
        control_principal: "trusted_local_operator".into(),
        declared_caller_agent_id: Some("operator-peer".into()),
    }
}

#[tokio::test]
async fn force_delete_and_ordinary_race_admit_only_one_policy() {
    let (_home, host) = test_host();
    let child = retained_cleanup_fixture(&host, "policy-race");
    let id = &child.agent_id;
    let (ordinary, force) = tokio::join!(
        host.begin_control_plane_agent_cleanup(
            id,
            child.incarnation,
            "authenticated_operator_control",
            None
        ),
        host.begin_force_delete_agent(
            id,
            force_opts(child.incarnation, "policy race", false, None)
        )
    );
    let job = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(id)
        .unwrap()
        .unwrap();
    assert_ne!(ordinary.is_ok(), force.is_ok(), "{ordinary:?} / {force:?}");
    assert_eq!(job.force_delete_audit.is_some(), force.is_ok());
    assert_eq!(
        host.agent_identity_record(id).unwrap().unwrap().revision,
        child.revision + 1
    );
}

#[cfg(unix)]
#[tokio::test]
async fn force_delete_defers_protected_and_unsafe_home_without_following_links() {
    for unsafe_home in [false, true] {
        let (_home, host) = test_host();
        let child = seed_supervised_child(&host, &host.config().default_agent_id, "defer-home");
        let id = &child.agent_id;
        let home = host.agent_data_dir(id);
        let external = tempfile::tempdir().unwrap();
        fs::create_dir_all(home.parent().unwrap()).unwrap();
        if unsafe_home {
            std::os::unix::fs::symlink(external.path(), &home).unwrap();
        } else {
            fs::create_dir_all(&home).unwrap();
        }
        fs::write(home.join("keep.txt"), "deliverable").unwrap();
        let (_, job, _) = host
            .begin_force_delete_agent(id, force_opts(child.incarnation, "defer home", false, None))
            .await
            .unwrap();
        host.execute_deletion_job(job).await.unwrap();
        let done = host
            .runtime_db()
            .agent_deletions()
            .latest_for_agent(id)
            .unwrap()
            .unwrap();
        assert_eq!(
            done.cleanup_deferred,
            [if unsafe_home {
                "unsafe_home"
            } else {
                "protected_artifact"
            }]
        );
        assert_eq!(
            host.agent_identity_record(id).unwrap().unwrap().status,
            AgentRegistryStatus::Deleted
        );
        assert_eq!(
            fs::read_to_string(home.join("keep.txt")).unwrap(),
            "deliverable"
        );
    }
}

async fn seed_force_delete_terminal_projection(host: &RuntimeHost, id: &str) {
    let runtime = host.get_operator_agent(id).await.unwrap();
    runtime.wait_for_bootstrap().await.unwrap();
    runtime
        .enqueue(MessageEnvelope::new(
            id,
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "finish this turn".into(),
            },
        ))
        .await
        .unwrap();
    wait_for_brief_count(&runtime, 1).await;
    let db = host.runtime_db();
    let mut state = tokio::time::timeout(std::time::Duration::from_secs(8), async {
        loop {
            let state = db.agent_states().latest(id).unwrap().unwrap();
            if state.last_turn_terminal.is_some()
                && state.current_turn_id.is_none()
                && state.status != AgentStatus::AwakeRunning
            {
                break state;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    host.unload_runtime(id).await;
    // Simulate the legacy residual active projection, retaining the real terminal.
    state.current_turn_id = Some(state.last_turn_terminal.as_ref().unwrap().turn_id.clone());
    db.agent_states().upsert_for_fixture(&state).unwrap();
}

#[tokio::test]
async fn force_delete_cascade_unknown_execution_with_stale_projection() {
    let (_home, host) = test_host();
    let target = retained_cleanup_fixture(&host, "cascade-stale");
    seed_force_delete_terminal_projection(&host, &target.agent_id).await;
    let child = seed_supervised_child(&host, &target.agent_id, "cascade-unknown");
    let states = host.runtime_db().agent_states();
    let mut state = states.latest(&child.agent_id).unwrap().unwrap();
    state.status = AgentStatus::AwakeRunning;
    state.current_run_id = Some("run-without-exit".into());
    states.upsert_for_fixture(&state).unwrap();

    let preview = host
        .preview_force_delete_agent(&target.agent_id, Some(target.incarnation), true, true)
        .await
        .unwrap();
    assert!(
        preview.eligible,
        "unloaded unknown_execution on descendant must be force-settleable: {preview:?}"
    );
    assert!(preview.confirmation_token.is_some());
    assert!(preview
        .execution_blockers
        .iter()
        .any(|b| b.agent_id == target.agent_id && b.kind == "stale_projection"));
    assert!(preview
        .execution_blockers
        .iter()
        .any(|b| b.agent_id == child.agent_id && b.kind == "unknown_execution"));

    let (_, target_job, _) = host
        .begin_force_delete_agent(
            &target.agent_id,
            force_opts(
                target.incarnation,
                "cascade force settle unknown execution",
                true,
                preview.confirmation_token,
            ),
        )
        .await
        .unwrap();
    let child_job = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(&child.agent_id)
        .unwrap()
        .unwrap();
    host.execute_deletion_job(child_job).await.unwrap();
    host.execute_deletion_job(target_job).await.unwrap();
    assert_eq!(
        host.agent_identity_record(&child.agent_id)
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Deleted
    );
    assert_eq!(
        host.agent_identity_record(&target.agent_id)
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Deleted
    );
}

#[tokio::test]
async fn force_delete_and_ordinary_after_terminal_runtime_reload() {
    for force in [false, true] {
        let (_home, host) = test_host();
        let child = retained_cleanup_fixture(&host, "terminal-reload");
        let id = &child.agent_id;
        seed_force_delete_terminal_projection(&host, id).await;
        let db = host.runtime_db();
        let reloaded = host.get_operator_agent(id).await.unwrap();
        reloaded.wait_for_bootstrap().await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(8), async {
            while reloaded.resource_refresh_pending() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let job = if force {
            let preview = host
                .preview_force_delete_agent(id, Some(child.incarnation), false, true)
                .await
                .unwrap();
            assert!(preview.eligible, "{preview:?}");
            host.begin_force_delete_agent(
                id,
                force_opts(
                    child.incarnation,
                    "after terminal",
                    false,
                    preview.confirmation_token,
                ),
            )
            .await
            .unwrap()
            .1
        } else {
            host.begin_control_plane_agent_cleanup(
                id,
                child.incarnation,
                "authenticated_operator_control",
                None,
            )
            .await
            .unwrap()
            .1
        };
        assert!(db
            .agent_states()
            .latest(id)
            .unwrap()
            .unwrap()
            .current_turn_id
            .is_none());
        assert!(db.with_read(|conn| Ok(conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM audit_events WHERE kind='agent_deletion_projection_reconciled' AND agent_id IS NULL)",
            [],|r|r.get::<_,bool>(0))?)).unwrap());
        host.execute_deletion_job(job).await.unwrap();
        assert_eq!(
            host.agent_identity_record(id).unwrap().unwrap().status,
            AgentRegistryStatus::Deleted
        );
    }
}

#[tokio::test]
async fn force_delete_owned_command_requires_original_exit() {
    for lose_monitor in [false, true] {
        let (_home, host) = test_host();
        let child = retained_cleanup_fixture(&host, "owned-command");
        let id = &child.agent_id;
        let runtime = host.get_operator_agent(id).await.unwrap();
        runtime.wait_for_bootstrap().await.unwrap();
        let task = runtime
            .schedule_command_task(
                "command to stop".into(),
                crate::types::CommandTaskSpec {
                    cmd: "exec sleep 30".into(),
                    workdir: None,
                    shell: Some("sh".into()),
                    login: false,
                    tty: false,
                    yield_time_ms: 10,
                    max_output_tokens: None,
                    accepts_input: false,
                    terminal_reentry: false,
                },
                crate::types::AuthorityClass::OperatorInstruction,
            )
            .await
            .unwrap();
        let preview = tokio::time::timeout(std::time::Duration::from_secs(8), async {
            loop {
                let preview = host
                    .preview_force_delete_agent(id, Some(child.incarnation), false, true)
                    .await
                    .unwrap();
                if !preview.message.contains("resource_refresh_exit_pending") {
                    break preview;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert!(preview.eligible, "{preview:?}");
        let (identity, job, created) = host
            .begin_force_delete_agent(
                id,
                force_opts(
                    child.incarnation,
                    "retire command",
                    false,
                    preview.confirmation_token,
                ),
            )
            .await
            .unwrap();
        assert!(created);
        assert_eq!(identity.status, AgentRegistryStatus::Deleting);
        let lease = &job.force_delete_audit.as_ref().unwrap().command_leases[&task.id];
        if lose_monitor {
            host.inner.deletion_commands.lock().unwrap().clear();
            let err = host.execute_deletion_job(job).await.unwrap_err();
            assert!(err.to_string().contains("unknown_execution"), "{err}");
            let blocked = host.operator_agent_deletion_status(id).unwrap().1.unwrap();
            assert_eq!(blocked.execution_blockers[0].kind, "unknown_execution");
            assert_eq!(
                blocked.execution_blockers[0].task_id.as_ref(),
                Some(&task.id)
            );
            assert_eq!(
                host.agent_identity_record(id).unwrap().unwrap().status,
                AgentRegistryStatus::Deleting
            );
        } else {
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                while !host.inner.deletion_commands.lock().unwrap()[lease].exited(
                    id,
                    child.incarnation,
                    &task.id,
                ) {
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
            host.execute_deletion_job(job).await.unwrap();
            assert_eq!(
                host.agent_identity_record(id).unwrap().unwrap().status,
                AgentRegistryStatus::Deleted
            );
        }
    }
}

fn seed_supervised_child(
    host: &RuntimeHost,
    parent_id: &str,
    child_id: &str,
) -> AgentIdentityRecord {
    let now = Utc::now();
    let mut identity = AgentIdentityRecord::new(
        child_id,
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some(parent_id.into()),
        Some(format!("task:spawn:{child_id}")),
    );
    identity.durability = Some(AgentDurability::Ephemeral);
    identity.created_at = now - chrono::Duration::seconds(30);
    identity.updated_at = identity.created_at;
    let task_id = format!("task:spawn:{child_id}");
    let records = supervised_creation_records(&identity, parent_id, &task_id, None);
    host.runtime_db()
        .transaction(|tx| {
            crate::runtime_db::evidence::upsert_agent_identity_tx(tx, &identity)?;
            crate::runtime_db::agent_relations::upsert_canonical_record_set_tx(tx, &records)?;
            let mut state = AgentState::new(child_id);
            state.status = AgentStatus::AwakeIdle;
            crate::runtime_db::evidence::upsert_agent_state_tx(tx, &state)?;
            Ok(())
        })
        .unwrap();
    host.cache_agent_identity(&identity).unwrap();
    identity
}

#[tokio::test]
async fn force_delete_recovers_expired_sleep_internal_followup_while_ordinary_paths_stay_strict() {
    let (_home, host) = test_host();
    let child = retained_cleanup_fixture(&host, "expired-sleep-followup");
    let db = host.runtime_db();

    // Construct the exact #5575 regression shape:
    // internal_followup last turn, NO SystemTick message, expired sleeping_until.
    let expired_deadline = Utc::now() - chrono::Duration::days(60);
    let mut state = db.agent_states().latest(&child.agent_id).unwrap().unwrap();
    state.status = AgentStatus::Asleep;
    state.sleeping_until = Some(expired_deadline);
    state.last_turn_terminal = Some(TurnTerminalRecord {
        turn_id: "turn-followup-1".into(),
        turn_index: 1,
        kind: TurnTerminalKind::Completed,
        reason: Some("internal_followup".into()),
        last_assistant_message: Some("done".into()),
        no_brief_reason: None,
        checkpoint: None,
        completed_at: Utc::now() - chrono::Duration::days(59),
        duration_ms: 10,
    });
    db.agent_states().upsert_for_fixture(&state).unwrap();

    // 1. Ordinary safe cleanup preflight & submit MUST STILL reject (fail-closed not relaxed).
    let preflight = host
        .preflight_control_plane_agent_cleanup(&child.agent_id, child.incarnation)
        .await
        .unwrap();
    assert!(!preflight.safe_to_submit);
    assert_eq!(
        preflight.blocker.as_deref(),
        Some("runtime_execution_or_wake")
    );
    assert!(host
        .begin_control_plane_agent_cleanup(
            &child.agent_id,
            child.incarnation,
            "authenticated_operator_control",
            None,
        )
        .await
        .is_err());

    // 2. Bootstrap recovery MUST NOT wrongly clear sleeping_until (no matching SystemTick).
    let loaded = host.get_operator_agent(&child.agent_id).await.unwrap();
    loaded.wait_for_bootstrap().await.unwrap();
    assert_eq!(
        loaded.agent_state().await.unwrap().sleeping_until,
        Some(expired_deadline),
        "bootstrap must not clear sleeping_until without matching SystemTick evidence"
    );

    // 3. Force delete preview is read-only and eligible; force delete completes cleanly.
    let preview = host
        .preview_force_delete_agent(&child.agent_id, Some(child.incarnation), false, true)
        .await
        .unwrap();
    assert!(preview.eligible, "{preview:?}");
    assert_eq!(preview.pending_work.sleeping_until, Some(expired_deadline));
    assert!(preview.pending_work.sleep_expired);
    assert!(preview.confirmation_token.is_some());

    let (deleting, job, created) = host
        .begin_force_delete_agent(
            &child.agent_id,
            force_opts(
                child.incarnation,
                "recover expired sleep without SystemTick",
                false,
                preview.confirmation_token,
            ),
        )
        .await
        .unwrap();
    assert!(created);
    assert_eq!(deleting.status, AgentRegistryStatus::Deleting);
    assert_eq!(job.mode, AgentDeletionMode::Delete);

    host.execute_deletion_job(job.clone()).await.unwrap();
    let (final_id, final_job) = host
        .operator_agent_deletion_status(&child.agent_id)
        .unwrap();
    assert_eq!(final_id.status, AgentRegistryStatus::Deleted);
    assert_eq!(final_job.unwrap().status, AgentDeletionStatus::Completed);

    // Durable audit survives and records original_sleeping_until.
    let record = host
        .operator_agent_deletion_record(&job.deletion_id)
        .unwrap()
        .expect("durable force-delete audit record");
    let audit = record.force_delete_audit.expect("force delete audit");
    assert_eq!(audit.event_kind, "agent_force_delete_requested");
    assert_eq!(audit.original_sleeping_until, Some(expired_deadline));
    assert_eq!(record.status, AgentDeletionStatus::Completed);
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn force_delete_cancels_unexpired_sleep_timers_wakes_waits_queues_and_settles_parent_once() {
    let (_home, host) = test_host();
    let child = retained_cleanup_fixture(&host, "busy-sleeping-child");
    let parent_id = host.config().default_agent_id.clone();
    let db = host.runtime_db();
    let now = Utc::now();

    // Seed unexpired sleep + pending wake hint.
    let future_sleep = now + chrono::Duration::hours(6);
    let mut state = db.agent_states().latest(&child.agent_id).unwrap().unwrap();
    state.status = AgentStatus::Asleep;
    state.sleeping_until = Some(future_sleep);
    state.pending_wake_hint = Some(crate::types::PendingWakeHint {
        reason: "scheduled_followup".into(),
        description: Some("sensitive user prompt should not leak".into()),
        source: None,
        scope: None,
        external_trigger_id: None,
        resource: None,
        body: Some(MessageBody::Text {
            text: "SECRET_MESSAGE_BODY_DO_NOT_COPY".into(),
        }),
        content_type: None,
        correlation_id: None,
        causation_id: None,
        created_at: now,
    });
    db.agent_states().upsert_for_fixture(&state).unwrap();

    // Seed active timer, active wait, queued input, and open work item on the child.
    let timer = TimerRecord {
        id: "timer-child-1".into(),
        agent_id: child.agent_id.clone(),
        created_at: now,
        duration_ms: 7_200_000,
        interval_ms: None,
        repeat: false,
        status: TimerStatus::Active,
        content: crate::types::TimerContent {
            title: Some("future reminder".into()),
            instruction: Some("check later".into()),
        },
        next_fire_at: Some(now + chrono::Duration::hours(2)),
        last_fired_at: None,
        fire_count: 0,
        paused_remaining_ms: None,
        schedule_generation: 0,
        calendar: None,
    };
    db.timers().upsert(&timer).unwrap();
    db.wait_conditions()
        .upsert(&WaitConditionRecord {
            id: "wait-child-1".into(),
            agent_id: child.agent_id.clone(),
            work_item_id: None,
            status: WaitConditionStatus::Active,
            kind: WaitConditionKind::Task,
            source: None,
            subject_ref: Some("ext-dep".into()),
            waiting_for: "external dependency".into(),
            wake_sources: vec![WakeSource::TaskResult {
                task_id: "ext-dep".into(),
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
    db.queue_entries()
        .upsert(&QueueEntryRecord {
            message_id: "msg-queued-child-1".into(),
            agent_id: child.agent_id.clone(),
            priority: Priority::Normal,
            status: QueueEntryStatus::Queued,
            created_at: now,
            updated_at: now,
        })
        .unwrap();
    db.work_items()
        .insert_new(&WorkItemRecord::new(
            &child.agent_id,
            "pending child work",
            WorkItemState::Open,
        ))
        .unwrap();

    // Seed BOTH an unfinished parent task AND an already-terminal parent task referencing this child.
    let unfinished_task = TaskRecord {
        id: "task-parent-unfinished".into(),
        agent_id: parent_id.clone(),
        kind: TaskKind::ChildAgentTask,
        status: TaskStatus::Running,
        created_at: now,
        updated_at: now,
        parent_message_id: None,
        work_item_id: None,
        summary: Some("waiting on child".into()),
        detail: Some(serde_json::json!({
            "child_agent_id": child.agent_id,
            "target": { "kind": "child_agent", "agent_id": child.agent_id, "incarnation": child.incarnation }
        })),
        recovery: Some(TaskRecoverySpec::ChildAgentTask {
            summary: "waiting on child".into(),
            prompt: "do not resend".into(),
            authority_class: AuthorityClass::OperatorInstruction,
            workspace_mode: ChildAgentWorkspaceMode::Inherit,
            lifecycle_disposition: AgentLifecycleDisposition::Retain,
        }),
    };
    let terminal_task = TaskRecord {
        id: "task-parent-completed".into(),
        agent_id: parent_id.clone(),
        kind: TaskKind::ChildAgentTask,
        status: TaskStatus::Completed,
        created_at: now - chrono::Duration::seconds(10),
        updated_at: now - chrono::Duration::seconds(5),
        parent_message_id: None,
        work_item_id: None,
        summary: Some("already done".into()),
        detail: Some(serde_json::json!({
            "child_agent_id": child.agent_id,
            "target": { "kind": "child_agent", "agent_id": child.agent_id, "incarnation": child.incarnation }
        })),
        recovery: None,
    };
    db.tasks().upsert(&unfinished_task).unwrap();
    db.tasks().upsert(&terminal_task).unwrap();

    let preview = host
        .preview_force_delete_agent(&child.agent_id, Some(child.incarnation), false, true)
        .await
        .unwrap();
    assert!(preview.eligible);
    assert!(!preview.pending_work.sleep_expired);
    assert_eq!(preview.pending_work.active_timers, 1);
    assert_eq!(preview.pending_work.active_waits, 1);
    assert_eq!(preview.pending_work.queued_inputs, 1);
    assert_eq!(preview.pending_work.open_work_items, 1);
    assert_eq!(preview.pending_work.unfinished_inbound_tasks, 1);

    let (_, job, _) = host
        .begin_force_delete_agent(
            &child.agent_id,
            force_opts(
                child.incarnation,
                "cancel unexpired sleep and pending work",
                false,
                preview.confirmation_token,
            ),
        )
        .await
        .unwrap();
    host.execute_deletion_job(job.clone()).await.unwrap();

    // Zero orphan timers, waits, queues, work items, or active state remain for child.
    let orphans: (i64, i64, i64, i64) = db
        .with_read(|conn| {
            Ok((
                conn.query_row(
                    "SELECT COUNT(*) FROM timers WHERE agent_id = ?1",
                    [&child.agent_id],
                    |r| r.get(0),
                )?,
                conn.query_row(
                    "SELECT COUNT(*) FROM wait_conditions WHERE agent_id = ?1",
                    [&child.agent_id],
                    |r| r.get(0),
                )?,
                conn.query_row(
                    "SELECT COUNT(*) FROM queue_entries WHERE agent_id = ?1",
                    [&child.agent_id],
                    |r| r.get(0),
                )?,
                conn.query_row(
                    "SELECT COUNT(*) FROM work_items WHERE agent_id = ?1",
                    [&child.agent_id],
                    |r| r.get(0),
                )?,
            ))
        })
        .unwrap();
    assert_eq!(orphans, (0, 0, 0, 0));

    // Unfinished parent task resolves via durable fence to Cancelled (agent_deleted),
    // and already-terminal parent task is NEVER overwritten.
    let cancelled = host
        .deleted_target_result(&child.agent_id, Some(child.incarnation))
        .unwrap()
        .expect("fenced child produces cancellation result for waiting parent");
    assert_eq!(cancelled.status, TaskStatus::Cancelled);
    assert_eq!(
        cancelled.task_detail.as_ref().unwrap()["cancellation_reason"],
        "agent_deleted"
    );
    assert_eq!(
        db.tasks()
            .latest(&terminal_task.id)
            .unwrap()
            .unwrap()
            .status,
        TaskStatus::Completed
    );

    // Durable audit must NOT copy sensitive message bodies!
    let record = host
        .operator_agent_deletion_record(&job.deletion_id)
        .unwrap()
        .unwrap();
    let json_text = serde_json::to_string(&record).unwrap();
    assert!(!json_text.contains("SECRET_MESSAGE_BODY_DO_NOT_COPY"));
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn force_delete_cascade_scope_binding_and_promoted_isolation() {
    let (_home, host) = test_host();
    let child = retained_cleanup_fixture(&host, "parent-child");
    let grandchild = seed_supervised_child(&host, &child.agent_id, "grandchild-supervised");

    // Also create a promoted/independent agent that retains creation lineage to `child`
    // (must NOT block non-cascade and must NOT be deleted by cascade!).
    let mut promoted = AgentIdentityRecord::new(
        "promoted-independent",
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    promoted.lineage_parent_agent_id = Some(child.agent_id.clone());
    host.runtime_db()
        .transaction(|tx| {
            crate::runtime_db::evidence::upsert_agent_identity_tx(tx, &promoted)?;
            let mut state = AgentState::new(&promoted.agent_id);
            state.status = AgentStatus::AwakeIdle;
            crate::runtime_db::evidence::upsert_agent_state_tx(tx, &state)?;
            Ok(())
        })
        .unwrap();
    host.cache_agent_identity(&promoted).unwrap();
    // Independent persistent identities are directly deletable, but never
    // inherit cascade membership through historical lineage.
    let independent = host
        .preview_force_delete_agent(&promoted.agent_id, Some(promoted.incarnation), false, true)
        .await
        .unwrap();
    assert!(independent.eligible, "{independent:?}");

    // 1. Without --cascade-supervised-children: blocked by supervised grandchild (not promoted).
    let preview_no_cascade = host
        .preview_force_delete_agent(&child.agent_id, Some(child.incarnation), false, true)
        .await
        .unwrap();
    assert!(!preview_no_cascade.eligible);
    assert_eq!(preview_no_cascade.verdict, "blocked_descendants");
    assert_eq!(preview_no_cascade.descendants.blocking_descendants.len(), 1);
    assert_eq!(
        preview_no_cascade.descendants.blocking_descendants[0].agent_id,
        grandchild.agent_id
    );
    assert!(host
        .begin_force_delete_agent(
            &child.agent_id,
            force_opts(child.incarnation, "no cascade", false, None),
        )
        .await
        .is_err());

    // 2. Preview WITH cascade -> gets confirmation_token bound to [grandchild].
    let preview_cascade = host
        .preview_force_delete_agent(&child.agent_id, Some(child.incarnation), true, true)
        .await
        .unwrap();
    assert!(preview_cascade.eligible);
    assert_eq!(preview_cascade.descendants.affected_descendants.len(), 1);
    let old_token = preview_cascade
        .confirmation_token
        .clone()
        .expect("scope token");

    // 3. Add a second supervised descendant AFTER preview -> old confirmation_token MUST reject!
    let grandchild_2 = seed_supervised_child(&host, &child.agent_id, "grandchild-new");
    let scope_err = host
        .begin_force_delete_agent(
            &child.agent_id,
            force_opts(child.incarnation, "stale scope", true, Some(old_token)),
        )
        .await
        .expect_err("newly added descendant must invalidate preview confirmation_token");
    assert!(
        scope_err.to_string().contains("force_delete_scope_changed"),
        "{scope_err}"
    );
    // Zero partial fencing on scope rejection.
    assert_eq!(
        host.agent_identity_record(&child.agent_id)
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Active
    );

    // 4. Re-preview & submit with updated token -> deletes child + both supervised grandchildren,
    //    leaves promoted independent agent Active and untouched!
    let fresh_preview = host
        .preview_force_delete_agent(&child.agent_id, Some(child.incarnation), true, true)
        .await
        .unwrap();
    assert!(fresh_preview.eligible);
    assert_eq!(fresh_preview.descendants.affected_descendants.len(), 2);

    let (_, job, _) = host
        .begin_force_delete_agent(
            &child.agent_id,
            force_opts(
                child.incarnation,
                "confirmed cascade",
                true,
                fresh_preview.confirmation_token,
            ),
        )
        .await
        .unwrap();
    host.execute_deletion_job(job.clone()).await.unwrap();

    assert_eq!(
        host.agent_identity_record(&child.agent_id)
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Deleted
    );
    assert_eq!(
        host.agent_identity_record(&grandchild.agent_id)
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Deleted
    );
    assert_eq!(
        host.agent_identity_record(&grandchild_2.agent_id)
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Deleted
    );
    assert_eq!(
        host.agent_identity_record(&promoted.agent_id)
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Active,
        "promoted independent agent with creation lineage must never be cascaded"
    );

    // Independent agents require their own explicit deletion request.
    let promoted_preview = host
        .preview_force_delete_agent(&promoted.agent_id, Some(promoted.incarnation), false, true)
        .await
        .unwrap();
    assert!(promoted_preview.eligible);
    let (_, direct_job, _) = host
        .begin_force_delete_agent(
            &promoted.agent_id,
            force_opts(
                promoted.incarnation,
                "direct independent request",
                false,
                None,
            ),
        )
        .await
        .unwrap();
    host.execute_deletion_job(direct_job).await.unwrap();
    assert_eq!(
        host.agent_identity_record(&promoted.agent_id)
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Deleted
    );
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn force_delete_defers_foreign_workspace_and_preserves_occupancy() {
    let (_home, host) = test_host();
    let child = retained_cleanup_fixture(&host, "shared-owner");
    let peer = retained_cleanup_fixture(&host, "shared-peer");
    let dir = tempdir().unwrap();
    let repo = dir.path().join("repo");
    let checkout = dir.path().join("shared");
    git(dir.path(), &["init", "-q", "repo"]);
    git(&repo, &["commit", "--allow-empty", "-q", "-m", "init"]);
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-b",
            "shared",
            checkout.to_str().unwrap(),
        ],
    );
    let mut root = register_deletion_worktree_fixture(&host, &child, &repo, &checkout);
    root.worktree
        .as_mut()
        .unwrap()
        .authorized_agent_ids
        .push(peer.agent_id.clone());
    host.runtime_db()
        .execution_root_entries()
        .upsert(&root)
        .unwrap();
    let occupancy = crate::types::WorkspaceOccupancyRecord {
        occupancy_id: "peer-occupancy".into(),
        execution_root_id: root.execution_root_id.clone(),
        workspace_id: root.workspace_id.clone(),
        holder_agent_id: peer.agent_id,
        access_mode: WorkspaceAccessMode::ExclusiveWrite,
        acquired_at: Utc::now(),
        released_at: None,
    };
    host.runtime_db()
        .workspace_occupancies()
        .upsert(&occupancy)
        .unwrap();
    let (_, job, _) = host
        .begin_force_delete_agent(
            &child.agent_id,
            force_opts(child.incarnation, "preserve foreign occupancy", false, None),
        )
        .await
        .unwrap();
    host.execute_deletion_job(job).await.unwrap();
    let (identity, completed) = host
        .operator_agent_deletion_status(&child.agent_id)
        .unwrap();
    assert_eq!(identity.status, AgentRegistryStatus::Deleted);
    assert_eq!(completed.unwrap().cleanup_deferred, ["foreign_workspace"]);
    assert!(host
        .runtime_db()
        .workspace_occupancies()
        .latest_all()
        .unwrap()
        .contains(&occupancy));
    assert!(checkout.join(".git").exists());
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn force_delete_default_archive_failure_recovery_and_dirty_worktree_preservation() {
    let (_home, host) = test_host();
    let child = retained_cleanup_fixture(&host, "deliverable-and-dirty");

    // 1. Place a user deliverable inside AgentHome/work/.
    let deliverable = host.agent_data_dir(&child.agent_id).join("work/report.md");
    fs::create_dir_all(deliverable.parent().unwrap()).unwrap();
    fs::write(&deliverable, "important user deliverable\n").unwrap();

    // 2. Attach a real dirty Git worktree owned by child.
    let git_dir = tempdir().unwrap();
    let repo = git_dir.path().join("repo");
    let checkout = git_dir.path().join("dirty-wt");
    git(git_dir.path(), &["init", "-q", "repo"]);
    git(&repo, &["commit", "--allow-empty", "-q", "-m", "init"]);
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-b",
            "dirty-branch",
            checkout.to_str().unwrap(),
        ],
    );
    fs::write(checkout.join("uncommitted.txt"), "do not lose me").unwrap();
    let root = register_deletion_worktree_fixture(&host, &child, &repo, &checkout);
    host.runtime_db()
        .execution_root_entries()
        .upsert(&root)
        .unwrap();

    let preview = host
        .preview_force_delete_agent(&child.agent_id, Some(child.incarnation), false, true)
        .await
        .unwrap();
    assert!(preview.eligible);
    assert!(preview.archive.enabled);
    assert!(preview.archive.has_user_deliverables);
    assert!(preview
        .external_resources
        .execution_root_ids
        .contains(&root.execution_root_id));

    let (_, job, _) = host
        .begin_force_delete_agent(
            &child.agent_id,
            force_opts(
                child.incarnation,
                "archive deliverables and preserve dirty worktree",
                false,
                preview.confirmation_token,
            ),
        )
        .await
        .unwrap();
    let archive_path = job.archive_path.clone().expect("default archive enabled");

    // Simulate an archive failure by placing a corrupt file at archive_path first.
    fs::create_dir_all(archive_path.parent().unwrap()).unwrap();
    fs::write(&archive_path, b"corrupt-partial-archive").unwrap();
    assert!(
        host.execute_deletion_job(job.clone()).await.is_err(),
        "corrupt archive must fail Archive phase before destructive Index/Home"
    );
    // Source deliverable MUST still exist untouched!
    assert_eq!(
        fs::read_to_string(&deliverable).unwrap(),
        "important user deliverable\n"
    );
    let stopped = host
        .operator_agent_deletion_status(&child.agent_id)
        .unwrap()
        .1
        .unwrap();
    assert_eq!(stopped.phase, AgentDeletionPhase::Archive);

    // Fix the corrupt target and retry via explicit `--resolve retry-archive`.
    fs::remove_file(&archive_path).unwrap();
    let (_, retried, _) = host
        .resolve_agent_deletion(
            &child.agent_id,
            AgentDeletionResolution::RetryArchive {
                incarnation: child.incarnation,
                deletion_id: job.deletion_id.clone(),
            },
            "trusted_local_operator",
        )
        .await
        .unwrap();
    assert_eq!(retried.status, AgentDeletionStatus::Pending);
    // Identical retry-archive replay is idempotent.
    let (_, retried_again, _) = host
        .resolve_agent_deletion(
            &child.agent_id,
            AgentDeletionResolution::RetryArchive {
                incarnation: child.incarnation,
                deletion_id: job.deletion_id.clone(),
            },
            "trusted_local_operator",
        )
        .await
        .unwrap();
    assert_eq!(retried_again.deletion_id, retried.deletion_id);
    // Audit disposition summary stores only the logical archive artifact name,
    // never a host absolute filesystem path.
    let audit_archive = retried
        .force_delete_audit
        .as_ref()
        .and_then(|a| a.disposition_summary.archive_path.as_ref())
        .expect("archive artifact name in audit");
    assert!(
        !audit_archive.is_absolute(),
        "audit must not expose host absolute path: {audit_archive:?}"
    );
    host.execute_deletion_job(retried).await.unwrap();

    // An archive is not permission to remove protected user artifacts.
    assert!(archive_path.is_file());
    assert!(deliverable.exists());
    let (identity, completed) = host
        .operator_agent_deletion_status(&child.agent_id)
        .unwrap();
    assert_eq!(identity.status, AgentRegistryStatus::Deleted);
    assert_eq!(completed.unwrap().cleanup_deferred, ["protected_artifact"]);
    assert!(
        checkout.join("uncommitted.txt").is_file(),
        "dirty worktree must remain on disk and never be deleted with private home"
    );

    // Wait briefly for the one-shot resource worker to settle the dirty root as retained.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    let settled_root = loop {
        let rows = host
            .operator_deletion_resources(Some((&job.deletion_id, child.incarnation)))
            .unwrap();
        if let Some(entry) = rows
            .into_iter()
            .find(|r| r.execution_root_id == root.execution_root_id && r.status == "retained")
        {
            break entry;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for dirty root settlement"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    };
    assert_eq!(settled_root.reason.as_deref(), Some("dirty"));
    assert!(settled_root.retryable);
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn force_delete_quarantine_retry_and_abandon_recover_the_same_job() {
    let (_home, host) = test_host();
    let parent_id = host.config().default_agent_id.clone();
    let child = retained_cleanup_fixture(&host, "quarantine-retry-abandon");
    let now = Utc::now().to_rfc3339();
    host.runtime_db()
        .transaction(|tx| {
            tx.execute(
                "INSERT INTO agents (agent_id, status, visibility, ownership, profile_preset, created_at, updated_at, payload_json)
                 VALUES (?1, 'active', 'private', 'parent_supervised', 'private_child', ?2, ?2, '{}')",
                rusqlite::params![&child.agent_id, &now],
            )?;
            Ok(())
        })
        .unwrap();
    let deliverable = host.agent_data_dir(&child.agent_id).join("work/report.md");
    fs::create_dir_all(deliverable.parent().unwrap()).unwrap();
    fs::write(&deliverable, "important user deliverable\n").unwrap();
    let preview = host
        .preview_force_delete_agent(&child.agent_id, Some(child.incarnation), false, true)
        .await
        .unwrap();
    assert!(preview.eligible);
    let (_, job, _) = host
        .begin_force_delete_agent(
            &child.agent_id,
            force_opts(
                child.incarnation,
                "quarantine retry/abandon coverage",
                false,
                preview.confirmation_token,
            ),
        )
        .await
        .unwrap();
    let archive_path = job.archive_path.clone().expect("default archive enabled");

    // Exhaust the retry budget on the Archive phase so the forced delete
    // quarantines instead of silently parking.
    let mut budgeted = job.clone();
    budgeted.attempts = DELETION_MAX_ATTEMPTS - 1;
    host.runtime_db()
        .agent_deletions()
        .update(&budgeted)
        .unwrap();
    fs::create_dir_all(archive_path.parent().unwrap()).unwrap();
    fs::write(&archive_path, b"corrupt-partial-archive").unwrap();
    assert!(host.execute_deletion_job(budgeted).await.is_err());
    let quarantined = host
        .operator_agent_deletion_status(&child.agent_id)
        .unwrap()
        .1
        .unwrap();
    assert_eq!(quarantined.status, AgentDeletionStatus::Quarantined);
    let evidence = quarantined
        .quarantine
        .clone()
        .expect("quarantine evidence recorded");
    assert_eq!(evidence.phase, AgentDeletionPhase::Archive);
    // The Workspace handoff completes before Archive runs, so `Some(false)`
    // records that all handed-off resources were observed without residue.
    assert_eq!(
        evidence.residue_retained,
        Some(false),
        "archive quarantine must record the post-handoff residue observation: {evidence:?}"
    );
    assert_ne!(
        child.incarnation, quarantined.expected_identity_revision,
        "regression fixture must distinguish incarnation from identity revision"
    );
    assert_eq!(
        evidence.next_action,
        format!(
            "retry quarantined deletion with `holon agent delete {} --resolve retry-quarantined --expected-incarnation {} --deletion-id {}` or abandon with `holon agent delete {} --resolve abandon --expected-incarnation {} --deletion-id {}`; inspect with `holon agent status {}`",
            child.agent_id,
            child.incarnation,
            quarantined.deletion_id,
            child.agent_id,
            child.incarnation,
            quarantined.deletion_id,
            child.agent_id,
        )
    );

    // Quarantined jobs are discoverable by the triage query.
    let visible = host
        .runtime_db()
        .agent_deletions()
        .needs_attention_jobs()
        .unwrap();
    assert!(
        visible
            .iter()
            .any(|candidate| candidate.deletion_id == job.deletion_id),
        "quarantined force-delete must be listed for triage"
    );

    // Explicit retry resumes the original job without creating a new identity.
    fs::remove_file(&archive_path).unwrap();
    let (_, retried, _) = host
        .resolve_agent_deletion(
            &child.agent_id,
            AgentDeletionResolution::RetryQuarantined {
                incarnation: child.incarnation,
                deletion_id: job.deletion_id.clone(),
            },
            "trusted_local_operator",
        )
        .await
        .unwrap();
    assert_eq!(retried.status, AgentDeletionStatus::Pending);
    assert_eq!(retried.deletion_id, job.deletion_id);
    assert_eq!(retried.attempts, 0);

    // A second quarantine followed by explicit abandon returns the identity
    // to Active and leaves the job Abandoned.
    let mut failed_again = retried.clone();
    failed_again.phase = AgentDeletionPhase::Archive;
    failed_again.attempts = DELETION_MAX_ATTEMPTS - 1;
    failed_again.status = AgentDeletionStatus::Pending;
    host.runtime_db()
        .agent_deletions()
        .update(&failed_again)
        .unwrap();
    fs::create_dir_all(archive_path.parent().unwrap()).unwrap();
    fs::write(&archive_path, b"corrupt-partial-archive").unwrap();
    assert!(host.execute_deletion_job(failed_again).await.is_err());
    let requarantined = host
        .operator_agent_deletion_status(&child.agent_id)
        .unwrap()
        .1
        .unwrap();
    assert_eq!(requarantined.status, AgentDeletionStatus::Quarantined);
    let (identity, abandoned, cleanup) = host
        .resolve_agent_deletion(
            &child.agent_id,
            AgentDeletionResolution::Abandon,
            "trusted_local_operator",
        )
        .await
        .unwrap();
    // AC1: safe-prefix abandon keeps job, identity, supervision, runtime
    // registration, and `agents` projection consistent.
    assert_eq!(identity.status, AgentRegistryStatus::Active);
    assert_eq!(abandoned.status, AgentDeletionStatus::Abandoned);
    assert_eq!(abandoned.deletion_id, job.deletion_id);
    assert!(abandoned.completed_at.is_some());
    assert!(abandoned.required_input.is_none());
    assert!(abandoned.abandon_cleanup.is_some());
    assert!(cleanup.residual_artifacts);

    let (persisted_id, persisted_job) = host
        .operator_agent_deletion_status(&child.agent_id)
        .unwrap();
    assert_eq!(persisted_id.status, AgentRegistryStatus::Active);
    assert_eq!(persisted_id.revision, identity.revision);
    let persisted_job = persisted_job.expect("abandoned deletion job remains recorded");
    assert_eq!(persisted_job.status, AgentDeletionStatus::Abandoned);
    assert_eq!(persisted_job.deletion_id, job.deletion_id);

    let cached_id = host
        .agent_identity_record(&child.agent_id)
        .unwrap()
        .expect("abandoned identity stays registered");
    assert_eq!(cached_id.status, AgentRegistryStatus::Active);
    assert_eq!(cached_id.revision, identity.revision);

    let (supervision_state, agents_projection_count): (String, i64) = host
        .runtime_db()
        .connection()
        .unwrap()
        .query_row(
            "SELECT
                (SELECT state FROM agent_supervisions WHERE child_agent_id = ?1 ORDER BY updated_at DESC LIMIT 1),
                (SELECT COUNT(*) FROM agents WHERE agent_id = ?1)",
            [&child.agent_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(
        supervision_state, "active",
        "safe-prefix abandon must restore supervision state to Active"
    );
    assert_eq!(
        agents_projection_count, 1,
        "safe-prefix abandon before Index must preserve the agents projection row"
    );
    assert!(
        host.runtime_db()
            .agent_states()
            .latest(&child.agent_id)
            .unwrap()
            .is_some(),
        "safe-prefix abandon must preserve agent_states projection"
    );

    let detail = host.operator_agent_detail(&child.agent_id).unwrap();
    assert_eq!(detail.identity.status, AgentRegistryStatus::Active);
    assert!(
        detail.history_limbo.is_none(),
        "safe-prefix abandoned agent must not report history_limbo"
    );
    let subagents = host
        .runtime_db()
        .list_subagents(&parent_id, 16, None, true)
        .unwrap();
    let subagent_entry = subagents
        .subagents
        .iter()
        .find(|entry| entry.agent_id == child.agent_id)
        .expect("safe-prefix abandoned child must remain visible in parent subagent projection");
    assert_eq!(
        subagent_entry.identity_status,
        crate::types::AgentIdentityLifecycle::Active
    );
    assert_eq!(
        subagent_entry.supervision_state,
        crate::types::AgentSupervisionState::Active
    );

    // Runtime registration & admission reservation are consistent after safe-prefix abandon:
    // reservation stays active (not retired), identity is active for operator access,
    // and the agent can be opened without Deleting/Deleted fencing.
    let reservation_state: String = host
        .runtime_db()
        .connection()
        .unwrap()
        .query_row(
            "SELECT reservation_state FROM agent_identity_reservations WHERE agent_id = ?1",
            [&child.agent_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(reservation_state, "active");
    let loaded = host.get_operator_agent(&child.agent_id).await.unwrap();
    assert_eq!(loaded.instance_incarnation(), child.incarnation);
    assert!(
        host.runtime_db()
            .transaction(|tx| {
                crate::runtime_db::reclamation::ensure_work_admission_tx(tx, &child.agent_id)
            })
            .is_ok(),
        "safe-prefix abandoned agent must pass runtime DB work admission again"
    );
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn force_delete_abandon_rejected_after_irreversible_home_phase() {
    let (_home, host) = test_host();
    let child = retained_cleanup_fixture(&host, "abandon-after-home");
    let now = Utc::now().to_rfc3339();
    host.runtime_db()
        .transaction(|tx| {
            tx.execute(
                "INSERT INTO agents (agent_id, status, visibility, ownership, profile_preset, created_at, updated_at, payload_json)
                 VALUES (?1, 'active', 'private', 'parent_supervised', 'private_child', ?2, ?2, '{}')",
                rusqlite::params![&child.agent_id, &now],
            )?;
            Ok(())
        })
        .unwrap();

    let mut opts = force_opts(
        child.incarnation,
        "irreversible Home phase abandon rejection coverage",
        false,
        None,
    );
    opts.archive = false;
    let (_, job, _) = host
        .begin_force_delete_agent(&child.agent_id, opts)
        .await
        .unwrap();

    // An unsafe home is deferred. Obstruct the trash rename instead so Home
    // still fails after the irreversible Index purge.
    let home_dir = host.agent_data_dir(&child.agent_id);
    fs::create_dir_all(&home_dir).unwrap();
    fs::write(
        home_dir.with_file_name(format!("{}.deleting_trash", child.agent_id)),
        b"not-a-directory",
    )
    .unwrap();

    let mut budgeted = job.clone();
    budgeted.attempts = DELETION_MAX_ATTEMPTS - 1;
    host.runtime_db()
        .agent_deletions()
        .update(&budgeted)
        .unwrap();
    assert!(host.execute_deletion_job(budgeted).await.is_err());

    let (deleting_id, quarantined_job) = host
        .operator_agent_deletion_status(&child.agent_id)
        .unwrap();
    assert_eq!(deleting_id.status, AgentRegistryStatus::Deleting);
    let quarantined_job = quarantined_job.expect("quarantined Home-phase job");
    assert_eq!(quarantined_job.status, AgentDeletionStatus::Quarantined);
    assert_eq!(quarantined_job.phase, AgentDeletionPhase::Home);
    let evidence = quarantined_job
        .quarantine
        .as_ref()
        .expect("Home quarantine evidence recorded");
    assert_eq!(evidence.phase, AgentDeletionPhase::Home);
    assert_ne!(
        evidence.required_input,
        Some(AgentDeletionRequiredInput::AbandonDecision),
        "Home quarantine past the irreversible boundary must not offer AbandonDecision"
    );
    assert!(
        !evidence.next_action.contains("--resolve abandon"),
        "Home quarantine next_action must not suggest abandon: {}",
        evidence.next_action
    );

    let agents_projection_count: i64 = host
        .runtime_db()
        .connection()
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM agents WHERE agent_id = ?1",
            [&child.agent_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        agents_projection_count, 0,
        "Index purge must have cleared the agents projection before Home"
    );

    // AC2: abandon past the irreversible boundary is explicitly rejected with
    // IrreversibleCleanupStarted and never restores the identity to Active.
    let err = host
        .resolve_agent_deletion(
            &child.agent_id,
            AgentDeletionResolution::Abandon,
            "trusted_local_operator",
        )
        .await
        .expect_err("abandon after Index/Home cleanup must be rejected");
    match err {
        crate::host::PublicAgentError::IrreversibleCleanupStarted {
            agent_id,
            deletion_id,
            phase,
        } => {
            assert_eq!(agent_id, child.agent_id);
            assert_eq!(deletion_id, job.deletion_id);
            assert_eq!(phase, AgentDeletionPhase::Home);
        }
        other => panic!("expected IrreversibleCleanupStarted, got {other:?}"),
    }

    let (after_id, after_job) = host
        .operator_agent_deletion_status(&child.agent_id)
        .unwrap();
    assert_eq!(
        after_id.status,
        AgentRegistryStatus::Deleting,
        "rejected abandon must never restore identity to Active"
    );
    let after_job = after_job.expect("quarantined job preserved after rejected abandon");
    assert_eq!(after_job.status, AgentDeletionStatus::Quarantined);
    assert_eq!(after_job.phase, AgentDeletionPhase::Home);

    let agents_projection_after: i64 = host
        .runtime_db()
        .connection()
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM agents WHERE agent_id = ?1",
            [&child.agent_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(agents_projection_after, 0);
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn force_delete_quarantined_archive_rejects_bypass_and_allows_retry_archive() {
    let (_home, host) = test_host();
    let child = retained_cleanup_fixture(&host, "quarantined-archive-retry");
    let deliverable = host.agent_data_dir(&child.agent_id).join("work/output.txt");
    fs::create_dir_all(deliverable.parent().unwrap()).unwrap();
    fs::write(&deliverable, "deliverable to archive\n").unwrap();

    let (_, job, _) = host
        .begin_force_delete_agent(
            &child.agent_id,
            force_opts(
                child.incarnation,
                "archive quarantine recovery",
                false,
                None,
            ),
        )
        .await
        .unwrap();
    let archive_path = job.archive_path.clone().expect("default archive enabled");
    let mut budgeted = job.clone();
    budgeted.attempts = DELETION_MAX_ATTEMPTS - 1;
    host.runtime_db()
        .agent_deletions()
        .update(&budgeted)
        .unwrap();
    fs::create_dir_all(archive_path.parent().unwrap()).unwrap();
    fs::write(&archive_path, b"corrupt-partial-archive").unwrap();
    assert!(host.execute_deletion_job(budgeted).await.is_err());

    let quarantined = host
        .operator_agent_deletion_status(&child.agent_id)
        .unwrap()
        .1
        .unwrap();
    assert_eq!(quarantined.status, AgentDeletionStatus::Quarantined);
    assert_eq!(quarantined.phase, AgentDeletionPhase::Archive);

    // Quarantined archive job must stay hidden from normal agent list and reject force-delete bypass.
    let listed = host.list_agents().await.unwrap();
    assert!(!listed.iter().any(|a| a.identity.agent_id == child.agent_id));
    let bypass_err = host
        .begin_force_delete_agent(
            &child.agent_id,
            force_opts(child.incarnation, "attempt archive bypass", false, None),
        )
        .await
        .expect_err("force delete must not silently replay quarantined archive job");
    assert!(
        bypass_err
            .to_string()
            .contains("force_delete_existing_job_conflict"),
        "{bypass_err}"
    );

    // Explicit `--resolve retry-archive` recovers the quarantined job and completes deletion.
    fs::remove_file(&archive_path).unwrap();
    let (_, retried, _) = host
        .resolve_agent_deletion(
            &child.agent_id,
            AgentDeletionResolution::RetryArchive {
                incarnation: child.incarnation,
                deletion_id: job.deletion_id.clone(),
            },
            "trusted_local_operator",
        )
        .await
        .unwrap();
    assert_eq!(retried.status, AgentDeletionStatus::Pending);
    host.execute_deletion_job(retried).await.unwrap();

    let record = host
        .operator_agent_deletion_record(&job.deletion_id)
        .unwrap()
        .unwrap();
    assert_eq!(record.status, AgentDeletionStatus::Completed);
    assert!(archive_path.is_file());
    assert!(record
        .recovery_decisions
        .iter()
        .any(|d| d.decision == "retry_archive"));
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn force_delete_refuses_active_command_and_stale_run_without_partial_deletion_and_retries_after_exit(
) {
    let (_home, host) = test_host();
    let child = retained_cleanup_fixture(&host, "active-exec-child");
    let descendant = seed_supervised_child(&host, &child.agent_id, "active-exec-grandchild");
    let db = host.runtime_db();
    let now = Utc::now();

    // 1. Orphaned/unloaded CommandTask on descendant + stale persisted running state on child:
    //    preview surfaces execution diagnostics while marking force delete eligible, and
    //    Held live resource-refresh mutex still blocks preview & commit symmetrically!
    let cmd_task = TaskRecord {
        id: "cmd-running-1".into(),
        agent_id: descendant.agent_id.clone(),
        kind: TaskKind::CommandTask,
        status: TaskStatus::Running,
        created_at: now,
        updated_at: now,
        parent_message_id: None,
        work_item_id: None,
        summary: Some("long shell command".into()),
        detail: None,
        recovery: None,
    };
    db.tasks().upsert(&cmd_task).unwrap();

    let mut stale_state = db.agent_states().latest(&child.agent_id).unwrap().unwrap();
    stale_state.status = AgentStatus::AwakeRunning;
    stale_state.current_run_id = Some("run-stale-42".into());
    db.agent_states().upsert_for_fixture(&stale_state).unwrap();

    let preview_stale = host
        .preview_force_delete_agent(&child.agent_id, Some(child.incarnation), true, true)
        .await
        .unwrap();
    assert!(
        preview_stale.eligible,
        "unloaded stale running markers and orphaned DB tasks must be force-settleable: {preview_stale:?}"
    );
    assert!(preview_stale
        .execution_blockers
        .iter()
        .any(|b| b.task_id.as_deref() == Some("cmd-running-1")));
    assert!(preview_stale
        .execution_blockers
        .iter()
        .any(|b| b.run_id.as_deref() == Some("run-stale-42")));

    // Verify preview/commit parity on live resource refresh busy!
    stale_state.status = AgentStatus::Asleep;
    stale_state.current_run_id = None;
    db.agent_states().upsert_for_fixture(&stale_state).unwrap();
    {
        let loaded = host.get_operator_agent(&child.agent_id).await.unwrap();
        loaded.wait_for_bootstrap().await.unwrap();
        let _refresh_guard = loaded.hold_resource_refresh_for_test().await.unwrap();
        let preview_busy = host
            .preview_force_delete_agent(&child.agent_id, Some(child.incarnation), true, true)
            .await
            .unwrap();
        assert!(
            !preview_busy.eligible,
            "preview must report resource_refresh_exit_pending consistently with commit"
        );
        assert_eq!(preview_busy.verdict, "blocked_active_execution");
        let commit_busy = host
            .begin_force_delete_agent(
                &child.agent_id,
                force_opts(child.incarnation, "blocked by resource refresh", true, None),
            )
            .await
            .expect_err("commit must also block while resource refresh is held");
        assert!(
            commit_busy
                .to_string()
                .contains("resource_refresh_exit_pending")
                || commit_busy
                    .to_string()
                    .contains("force_delete_active_execution"),
            "{commit_busy}"
        );
    }

    // Re-seed stale running marker on unloaded state and verify force delete settles both
    // the stale run marker and the orphaned command task and drives both agents to Deleted!
    host.unload_runtime(&child.agent_id).await;
    stale_state.status = AgentStatus::AwakeRunning;
    stale_state.current_run_id = Some("run-stale-42".into());
    db.agent_states().upsert_for_fixture(&stale_state).unwrap();

    let preview_ready = host
        .preview_force_delete_agent(&child.agent_id, Some(child.incarnation), true, true)
        .await
        .unwrap();
    assert!(preview_ready.eligible);
    let (_, job, _) = host
        .begin_force_delete_agent(
            &child.agent_id,
            force_opts(
                child.incarnation,
                "force settle stale run and orphaned task",
                true,
                preview_ready.confirmation_token,
            ),
        )
        .await
        .unwrap();
    let desc_job = db
        .agent_deletions()
        .latest_for_agent(&descendant.agent_id)
        .unwrap()
        .unwrap();
    host.execute_deletion_job(desc_job).await.unwrap();
    host.execute_deletion_job(job).await.unwrap();
    assert_eq!(
        host.agent_identity_record(&child.agent_id)
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Deleted
    );
    assert_eq!(
        host.agent_identity_record(&descendant.agent_id)
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Deleted
    );
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn force_delete_atomic_audit_rollback_replay_restart_policy_conflict_and_gc_independent_audit(
) {
    let (home, host) = test_host();
    let child = retained_cleanup_fixture(&host, "atomic-audit-child");
    let db = host.runtime_db();

    // 1. Inject audit persistence failure -> entire transaction rolls back atomically!
    host.fail_next_force_delete_audit_for_test();
    let err = host
        .begin_force_delete_agent(
            &child.agent_id,
            force_opts(
                child.incarnation,
                "audit failure rollback test",
                false,
                None,
            ),
        )
        .await
        .expect_err("injected audit failure must fail admission");
    assert!(
        err.to_string()
            .contains("injected_force_delete_audit_failure"),
        "{err}"
    );
    assert_eq!(
        host.agent_identity_record(&child.agent_id)
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Active,
        "identity must roll back to Active"
    );
    assert!(db
        .agent_deletions()
        .latest_for_agent(&child.agent_id)
        .unwrap()
        .is_none());
    let audit_count: i64 = db
        .with_read(|c| {
            Ok(
                c.query_row("SELECT COUNT(*) FROM agent_force_delete_audits", [], |r| {
                    r.get(0)
                })?,
            )
        })
        .unwrap();
    assert_eq!(audit_count, 0);

    // 2. Existing different-policy job (ParentCleanup) must NOT be upgraded or duplicated by force delete.
    let other_child = retained_cleanup_fixture(&host, "different-policy-child");
    let (_, safe_job, _, _) = host
        .begin_control_plane_agent_cleanup(
            &other_child.agent_id,
            other_child.incarnation,
            "authenticated_operator_control",
            None,
        )
        .await
        .unwrap();
    assert_eq!(safe_job.mode, AgentDeletionMode::ParentCleanup);
    let conflict_err = host
        .begin_force_delete_agent(
            &other_child.agent_id,
            force_opts(
                other_child.incarnation,
                "do not upgrade safe job",
                false,
                None,
            ),
        )
        .await
        .expect_err("must not upgrade ParentCleanup job to force delete");
    assert!(
        conflict_err
            .to_string()
            .contains("force_delete_existing_job_conflict"),
        "{conflict_err}"
    );
    assert_eq!(
        db.agent_deletions()
            .latest_for_agent(&other_child.agent_id)
            .unwrap()
            .unwrap()
            .deletion_id,
        safe_job.deletion_id
    );

    // 3. Preview + Normal force delete succeeds, and identical replay returns the SAME job idempotently.
    let preview_inc1 = host
        .preview_force_delete_agent(&child.agent_id, Some(child.incarnation), false, true)
        .await
        .unwrap();
    assert!(preview_inc1.eligible);
    let old_inc1_token = preview_inc1
        .confirmation_token
        .clone()
        .expect("incarnation 1 confirmation token");
    let (_, job_1, created_1) = host
        .begin_force_delete_agent(
            &child.agent_id,
            force_opts(
                child.incarnation,
                "legit force delete",
                false,
                Some(old_inc1_token.clone()),
            ),
        )
        .await
        .unwrap();
    assert!(created_1);
    let (_, job_2, created_2) = host
        .begin_force_delete_agent(
            &child.agent_id,
            force_opts(
                child.incarnation,
                "legit force delete",
                false,
                Some(old_inc1_token.clone()),
            ),
        )
        .await
        .unwrap();
    assert!(!created_2);
    assert_eq!(job_2.deletion_id, job_1.deletion_id);

    // 4. Restart spawns the real daemon deletion coordinator and automatically drives
    //    the incomplete job to completion without manual execute_deletion_job calls.
    let config = (*host.config()).clone();
    host.shutdown().await.unwrap();
    let restarted =
        RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done"))).unwrap();
    restarted.spawn_daemon_deletion_coordinator();
    for _ in 0..100 {
        if restarted
            .operator_agent_deletion_record(&job_1.deletion_id)
            .unwrap()
            .is_some_and(|r| r.status == AgentDeletionStatus::Completed)
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(
        restarted
            .agent_identity_record(&child.agent_id)
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Deleted
    );

    // 5. Purge ALL audit_events (simulating runtime-history retention GC) and verify
    //    durable force-delete audit is STILL queryable by deletion_id!
    restarted
        .runtime_db()
        .transaction(|tx| {
            tx.execute("DELETE FROM audit_events", [])?;
            Ok(())
        })
        .unwrap();
    let record = restarted
        .operator_agent_deletion_record(&job_1.deletion_id)
        .unwrap()
        .expect("force-delete audit must survive AgentHome removal and audit_events GC");
    assert_eq!(record.status, AgentDeletionStatus::Completed);
    let audit = record.force_delete_audit.unwrap();
    assert_eq!(audit.control_principal, "trusted_local_operator");
    assert_eq!(
        audit.declared_caller_agent_id.as_deref(),
        Some("operator-peer")
    );
    assert_eq!(audit.target_agent_id, child.agent_id);
    assert_eq!(audit.target_incarnation, child.incarnation);
    assert_eq!(audit.reason, "legit force delete");

    // 6. Recreating same agent ID (incarnation 2) must reject old incarnation 1 confirmation!
    restarted
        .runtime_db()
        .agent_identities()
        .reincarnate_with_bootstrap_and_relations(
            &child.agent_id,
            "recreate-test",
            &restarted.inner.input_evidence_budget,
            |old| {
                let mut fresh = old.clone();
                fresh.incarnation = old.incarnation + 1;
                fresh.revision = old.revision + 1;
                fresh.status = AgentRegistryStatus::Active;
                fresh.deleted_at = None;
                fresh.delegated_from_task_id = Some("task:recreated".into());
                fresh.created_at = Utc::now();
                fresh.updated_at = fresh.created_at;
                let bootstrap = crate::types::AgentBootstrapRecord::new(
                    &child.agent_id,
                    crate::types::AgentBootstrapDesiredState {
                        execution_driver: None,
                        acp_model: None,
                        template: None,
                        catalog_agent_home: None,
                        workspace: None,
                        model_resolution: None,
                        initial_message: None,
                        default_initial_message: false,
                        initial_response_language: None,
                    },
                );
                let relations = supervised_creation_records(
                    &fresh,
                    &restarted.config().default_agent_id,
                    "task:recreated",
                    None,
                );
                (fresh, bootstrap, relations)
            },
        )
        .unwrap();
    let stale_err = restarted
        .begin_force_delete_agent(
            &child.agent_id,
            force_opts(1, "stale confirmation from incarnation 1", false, None),
        )
        .await
        .expect_err("recreated incarnation 2 must reject incarnation 1 confirmation");
    assert!(
        stale_err
            .to_string()
            .contains("force_delete_stale_incarnation"),
        "{stale_err}"
    );
    // Passing incarnation 1's confirmation_token even with expected_incarnation=2 MUST also fail!
    let stale_token_err = restarted
        .begin_force_delete_agent(
            &child.agent_id,
            force_opts(
                2,
                "reuse old token on incarnation 2",
                false,
                Some(old_inc1_token),
            ),
        )
        .await
        .expect_err("recreated incarnation 2 must reject incarnation 1 confirmation_token");
    assert!(
        stale_token_err
            .to_string()
            .contains("force_delete_scope_changed")
            || stale_token_err
                .to_string()
                .contains("force_delete_stale_incarnation"),
        "{stale_token_err}"
    );
    restarted.shutdown().await.unwrap();
    drop(home);
}

#[tokio::test]
async fn force_delete_joint_workspace_handoff_5574_unrelated_and_conflict_recovery() {
    let (_home, host) = test_host();
    let db = host.runtime_db();
    let now_ts = Utc::now().to_rfc3339();

    // Case 1: Force delete enters Workspace with an UNRELATED anomalous row -> skips untouched & completes!
    let clean_child = retained_cleanup_fixture(&host, "force-joint-unrelated");
    let unrelated_entry = ExecutionRootEntry {
        execution_root_id: "unrelated-force-root".into(),
        workspace_id: "ws-other".into(),
        filesystem_path: PathBuf::from("/tmp/unrelated-force-wt"),
        root_kind: WorkspaceProjectionKind::GitWorktreeRoot,
        created_at: Utc::now() - chrono::Duration::seconds(10),
        removed_at: None,
        worktree: Some(WorktreeArtifactMetadata {
            git_common_dir: None,
            git_dir: None,
            branch: None,
            branch_ref: None,
            head_commit: None,
            detached: false,
            requested_base_ref: None,
            resolved_base_commit: None,
            registered_by_agent_id: Some("other-agent".into()),
            registered_by_incarnation: Some(1),
            provenance: WorktreeProvenance::RuntimeCreated,
            authorized_agent_ids: vec!["other-agent".into()],
            generation: None,
            removal_intent: None,
            last_cleanup: None,
            availability: None,
        }),
    };
    db.transaction(|tx| {
        tx.execute(
            "INSERT INTO execution_root_entries
             (execution_root_id, workspace_id, filesystem_path, root_kind, created_at, removed_at, payload_json)
             VALUES (?1, ?2, ?3, 'git_worktree_root', ?4, ?5, ?6)",
            rusqlite::params![
                "unrelated-force-root",
                "ws-other",
                "/tmp/unrelated-force-wt",
                unrelated_entry.created_at.to_rfc3339(),
                &now_ts,
                serde_json::to_string(&unrelated_entry)?,
            ],
        )?;
        Ok(())
    })
    .unwrap();

    let (_, clean_job, _) = host
        .begin_force_delete_agent(
            &clean_child.agent_id,
            force_opts(
                clean_child.incarnation,
                "force with unrelated anomaly",
                false,
                None,
            ),
        )
        .await
        .unwrap();
    host.execute_deletion_job(clean_job).await.unwrap();
    assert_eq!(
        host.agent_identity_record(&clean_child.agent_id)
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Deleted
    );

    // Case 2: Force delete enters Workspace with an ASSOCIATED conflict -> parks on 1st attempt per #5574,
    //         re-running force delete CANNOT bypass, and `retain_conflicting_root` safely recovers & records decision!
    let conflict_child = retained_cleanup_fixture(&host, "force-joint-conflict");
    let conflict_entry = ExecutionRootEntry {
        execution_root_id: "assoc-force-conflict-root".into(),
        workspace_id: "ws-assoc".into(),
        filesystem_path: PathBuf::from("/tmp/assoc-force-wt"),
        root_kind: WorkspaceProjectionKind::GitWorktreeRoot,
        created_at: Utc::now() - chrono::Duration::seconds(10),
        removed_at: None,
        worktree: Some(WorktreeArtifactMetadata {
            git_common_dir: None,
            git_dir: None,
            branch: None,
            branch_ref: None,
            head_commit: None,
            detached: false,
            requested_base_ref: None,
            resolved_base_commit: None,
            registered_by_agent_id: Some(conflict_child.agent_id.clone()),
            registered_by_incarnation: Some(conflict_child.incarnation),
            provenance: WorktreeProvenance::RuntimeCreated,
            authorized_agent_ids: vec![conflict_child.agent_id.clone()],
            generation: None,
            removal_intent: None,
            last_cleanup: None,
            availability: None,
        }),
    };
    db.transaction(|tx| {
        tx.execute(
            "INSERT INTO execution_root_entries
             (execution_root_id, workspace_id, filesystem_path, root_kind, created_at, removed_at, payload_json)
             VALUES (?1, ?2, ?3, 'git_worktree_root', ?4, ?5, ?6)",
            rusqlite::params![
                "assoc-force-conflict-root",
                "ws-assoc",
                "/tmp/assoc-force-wt",
                conflict_entry.created_at.to_rfc3339(),
                &now_ts,
                serde_json::to_string(&conflict_entry)?,
            ],
        )?;
        let mut state = db
            .agent_states()
            .latest(&conflict_child.agent_id)?
            .unwrap_or_else(|| crate::types::AgentState::new(conflict_child.agent_id.clone()));
        state.attached_workspaces.push("ws-assoc".into());
        crate::runtime_db::evidence::upsert_agent_state_tx(tx, &state)?;
        Ok(())
    })
    .unwrap();

    let (_, conflict_job, _) = host
        .begin_force_delete_agent(
            &conflict_child.agent_id,
            force_opts(
                conflict_child.incarnation,
                "force hitting 5574 conflict",
                false,
                None,
            ),
        )
        .await
        .unwrap();
    host.execute_deletion_job(conflict_job.clone())
        .await
        .expect(
            "force delete must automatically isolate conflicting root as retained and complete",
        );

    let record = host
        .operator_agent_deletion_record(&conflict_job.deletion_id)
        .unwrap()
        .unwrap();
    assert_eq!(record.status, AgentDeletionStatus::Completed);
    assert_eq!(
        host.agent_identity_record(&conflict_child.agent_id)
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Deleted
    );
    assert_eq!(record.recovery_decisions.len(), 1);
    assert_eq!(
        record.recovery_decisions[0].decision,
        "retain_conflicting_root"
    );
    assert_eq!(
        record.recovery_decisions[0].execution_root_id.as_deref(),
        Some("assoc-force-conflict-root")
    );
    assert_eq!(
        record.resources.as_ref().map(|r| r.retained),
        Some(1),
        "conflicting root must be recorded as retained in deletion_resources"
    );
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn force_delete_and_concurrent_wake_race_allows_only_one_winner() {
    let (_home, host) = test_host();
    let child = retained_cleanup_fixture(&host, "race-wake-child");
    let loaded = host.get_operator_agent(&child.agent_id).await.unwrap();
    loaded.wait_for_bootstrap().await.unwrap();

    // Part 1: Deterministic check — when a wake/run holds an execution admission
    // lease on the runtime, force delete MUST refuse with zero partial fencing.
    {
        let _lease = loaded
            .execution_admission_lease()
            .expect("runtime open before force delete");
        let err = host
            .begin_force_delete_agent(
                &child.agent_id,
                force_opts(
                    child.incarnation,
                    "blocked while wake lease held",
                    false,
                    None,
                ),
            )
            .await
            .expect_err("force delete must refuse while execution admission lease is held");
        assert!(
            err.to_string().contains("force_delete_active_execution"),
            "{err}"
        );
        assert_eq!(
            host.agent_identity_record(&child.agent_id)
                .unwrap()
                .unwrap()
                .status,
            AgentRegistryStatus::Active
        );
    }

    // Part 2: Real concurrent race on the runtime's execution admission gate —
    // wake holds its lease until force delete returns, so strictly ONE side wins
    // (never (Ok, Ok)!).
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();
    let host_del = host.clone();
    let id_del = child.agent_id.clone();
    let b_del = barrier.clone();
    let del_task = tokio::spawn(async move {
        b_del.wait().await;
        let res = host_del
            .begin_force_delete_agent(
                &id_del,
                force_opts(child.incarnation, "concurrent wake race", false, None),
            )
            .await;
        let _ = done_tx.send(());
        res
    });

    let loaded_wake = loaded.clone();
    let b_wake = barrier.clone();
    let wake_task = tokio::spawn(async move {
        b_wake.wait().await;
        let lease = loaded_wake.execution_admission_lease();
        // Hold any acquired lease until force delete has finished its admission check!
        let _ = done_rx.await;
        lease.is_ok()
    });

    let (del_res, wake_won) = tokio::join!(del_task, wake_task);
    let del_res = del_res.unwrap();
    let wake_won = wake_won.unwrap();

    assert!(
        del_res.is_ok() ^ wake_won,
        "strictly one side may win the execution admission race: del_ok={} wake_won={wake_won}",
        del_res.is_ok()
    );

    match (del_res, wake_won) {
        (Ok((_, job, _)), false) => {
            // Force delete won: runtime admission is closed and DB work admission is fenced.
            assert!(loaded.execution_admission_lease().is_err());
            assert!(host
                .runtime_db()
                .transaction(|tx| {
                    crate::runtime_db::reclamation::ensure_work_admission_tx(tx, &child.agent_id)
                })
                .is_err());
            host.execute_deletion_job(job).await.unwrap();
            assert_eq!(
                host.agent_identity_record(&child.agent_id)
                    .unwrap()
                    .unwrap()
                    .status,
                AgentRegistryStatus::Deleted
            );
        }
        (Err(_), true) => {
            // Wake won: force delete refused with zero partial fencing.
            assert_eq!(
                host.agent_identity_record(&child.agent_id)
                    .unwrap()
                    .unwrap()
                    .status,
                AgentRegistryStatus::Active
            );
            assert!(host
                .runtime_db()
                .agent_deletions()
                .latest_for_agent(&child.agent_id)
                .unwrap()
                .is_none());
        }
        _ => unreachable!("asserted strict XOR above"),
    }
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn force_delete_takes_over_stuck_index_job_and_quarantines_linked_checkout_home_on_reincarnation(
) {
    let (_home, host) = test_host();

    // Part A: Non-force public deletion parks at NeedsAttention / Index on open
    // foreign work_item_delegations; `--force` takes over the exact deletion_id
    // in-place (with default archive enabled), detaches the delegation with host
    // audit, and converges to Deleted + Completed.
    let stuck = host
        .create_public_named_agent("stuck-index-takeover", None, None, None)
        .await
        .unwrap()
        .identity;
    host.unload_runtime(&stuck.agent_id).await;
    let (_, orig_job, created) = host
        .begin_public_agent_deletion(&stuck.agent_id, false, "operator")
        .await
        .unwrap();
    assert!(created);
    let now_ts = Utc::now().to_rfc3339();
    host.runtime_db()
        .transaction(|tx| {
            tx.execute(
                "INSERT INTO work_item_delegations
                     (delegation_id, parent_agent_id, parent_work_item_id,
                      child_agent_id, child_work_item_id, state,
                      created_at, updated_at, payload_json)
                 VALUES ('del-stuck-1', 'foreign-parent', 'wi-p1',
                         ?1, 'wi-c1', 'open', ?2, ?2, '{}')",
                rusqlite::params![&stuck.agent_id, &now_ts],
            )?;
            Ok(())
        })
        .unwrap();
    assert!(host.execute_deletion_job(orig_job.clone()).await.is_err());
    let parked = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(&stuck.agent_id)
        .unwrap()
        .unwrap();
    assert_eq!(parked.status, AgentDeletionStatus::NeedsAttention);
    assert_eq!(parked.phase, AgentDeletionPhase::Index);

    let takeover_preview = host
        .preview_force_delete_agent(&stuck.agent_id, Some(stuck.incarnation), false, true)
        .await
        .unwrap();
    assert!(takeover_preview.eligible, "{takeover_preview:?}");
    assert_eq!(takeover_preview.reason_code, "eligible");
    let (_, takeover_job, takeover_created) = host
        .begin_force_delete_agent(
            &stuck.agent_id,
            force_opts(
                stuck.incarnation,
                "take over stuck index job",
                false,
                takeover_preview.confirmation_token,
            ),
        )
        .await
        .unwrap();
    assert!(takeover_created);
    assert_eq!(
        takeover_job.deletion_id, orig_job.deletion_id,
        "in-place takeover must preserve the original deletion_id"
    );
    host.execute_deletion_job(takeover_job).await.unwrap();
    let (done_id, done_job) = host
        .operator_agent_deletion_status(&stuck.agent_id)
        .unwrap();
    let done_job = done_job.unwrap();
    assert_eq!(done_id.status, AgentRegistryStatus::Deleted);
    assert_eq!(done_job.deletion_id, orig_job.deletion_id);
    assert_eq!(done_job.status, AgentDeletionStatus::Completed);
    assert!(done_job
        .archive_path
        .as_ref()
        .is_some_and(|path| path.exists()));
    let durable_record = host
        .runtime_db()
        .agent_deletions()
        .record_by_deletion_id(&orig_job.deletion_id)
        .unwrap()
        .unwrap();
    assert!(durable_record
        .recovery_decisions
        .iter()
        .any(|d| d.decision == "force_delete_takeover"));
    let remaining_delegations: i64 = host
        .runtime_db()
        .with_read(|conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM work_item_delegations WHERE child_agent_id = ?1",
                [&stuck.agent_id],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(remaining_delegations, 0);
    assert!(host
        .runtime_db()
        .with_read(|conn| {
            Ok(conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM audit_events WHERE agent_id IS NULL AND kind = 'agent_force_delete_shared_records_detached')",
                [],
                |r| r.get::<_, bool>(0),
            )?)
        })
        .unwrap());

    // Part B: Missing canonical_relations + linked Git checkout inside AgentHome ->
    // `--force` completes with cleanup_deferred=["linked_checkout"] preserving `.git`,
    // and same-name reincarnation moves the leftover home into `agents_quarantine/`
    // with zero observer_sync reservation drift.
    let mut named = AgentIdentityRecord::new(
        "broken-relations-checkout",
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    named.incarnation = 1;
    named.status = AgentRegistryStatus::Active;
    host.append_agent_identity(&named).unwrap();
    let home_dir = host.agent_data_dir(&named.agent_id);
    let nested_checkout = home_dir.join("tmp").join("nested-checkout");
    fs::create_dir_all(&nested_checkout).unwrap();
    let embedded_git = nested_checkout.join(".git");
    fs::write(&embedded_git, "gitdir: /tmp/external-gitdir\n").unwrap();

    // Configured default agent remains strictly forbidden.
    let default_preview = host
        .preview_force_delete_agent(&host.config().default_agent_id, None, false, false)
        .await
        .unwrap();
    assert!(!default_preview.eligible);
    assert_eq!(default_preview.reason_code, "force_delete_target_forbidden");

    let broken_preview = host
        .preview_force_delete_agent(&named.agent_id, Some(named.incarnation), false, false)
        .await
        .unwrap();
    assert!(broken_preview.eligible, "{broken_preview:?}");
    let mut no_archive_opts = force_opts(
        named.incarnation,
        "force delete missing relations with linked checkout",
        false,
        broken_preview.confirmation_token,
    );
    no_archive_opts.archive = false;
    let (_, broken_job, _) = host
        .begin_force_delete_agent(&named.agent_id, no_archive_opts)
        .await
        .unwrap();
    host.execute_deletion_job(broken_job).await.unwrap();
    let (_, completed_broken) = host
        .operator_agent_deletion_status(&named.agent_id)
        .unwrap();
    let completed_broken = completed_broken.unwrap();
    assert_eq!(completed_broken.status, AgentDeletionStatus::Completed);
    assert!(completed_broken
        .cleanup_deferred
        .iter()
        .any(|d| d == "linked_checkout"));
    assert!(
        embedded_git.exists(),
        "linked checkout inside retained AgentHome must remain untouched before reincarnation"
    );

    let recreated = host
        .create_public_named_agent(&named.agent_id, None, None, None)
        .await
        .unwrap();
    assert_eq!(recreated.identity.incarnation, named.incarnation + 1);
    assert!(
        !embedded_git.exists(),
        "recreated incarnation must receive a clean AgentHome without the old linked checkout"
    );
    let quarantine_root = host.config().data_dir.join("agents_quarantine");
    let quarantined_entries: Vec<_> = fs::read_dir(&quarantine_root)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(quarantined_entries.len(), 1);
    assert!(
        quarantined_entries[0]
            .join("tmp")
            .join("nested-checkout")
            .join(".git")
            .is_file(),
        "quarantined home must preserve the user's linked checkout intact"
    );
    assert!(host
        .runtime_db()
        .with_read(|conn| {
            Ok(conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM audit_events WHERE agent_id IS NULL AND kind = 'agent_home_quarantined_for_reincarnation')",
                [],
                |r| r.get::<_, bool>(0),
            )?)
        })
        .unwrap());

    let reservation_drift: i64 = host
        .runtime_db()
        .with_read(|conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*)
                 FROM agent_identities i
                 JOIN agent_identity_reservations r USING(agent_id)
                 WHERE (i.status IN ('deleted','archived')) != (r.reservation_state = 'retired')",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(reservation_drift, 0);

    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn force_delete_rejections_preserve_live_runs_and_confirmed_scope_aborts_cleanly() {
    struct GatedTurnProvider {
        entered: std::sync::Mutex<std::collections::BTreeSet<String>>,
        entered_notify: Notify,
        release: tokio::sync::watch::Receiver<bool>,
    }

    #[async_trait]
    impl AgentProvider for GatedTurnProvider {
        async fn complete_turn(
            &self,
            request: ProviderTurnRequest,
        ) -> Result<ProviderTurnResponse> {
            let agent_id = request
                .prompt_frame
                .cache
                .as_ref()
                .unwrap()
                .agent_id
                .clone();
            self.entered.lock().unwrap().insert(agent_id);
            self.entered_notify.notify_waiters();
            let mut rx = self.release.clone();
            while !*rx.borrow() {
                if rx.changed().await.is_err() {
                    break;
                }
            }
            StubProvider::new("turn completed undisturbed")
                .complete_turn(request)
                .await
        }
    }

    let (release_tx, release_rx) = tokio::sync::watch::channel(false);
    let provider = Arc::new(GatedTurnProvider {
        entered: std::sync::Mutex::new(std::collections::BTreeSet::new()),
        entered_notify: Notify::new(),
        release: release_rx,
    });
    let (_home, host) = test_host_with_provider(provider.clone());

    let parent = retained_cleanup_fixture(&host, "live-abort-gate-parent");
    let child_1 = seed_supervised_child(&host, &parent.agent_id, "live-abort-gate-child-1");

    // Mint a confirmation token before child_2 exists.
    let stale_preview = host
        .preview_force_delete_agent(&parent.agent_id, Some(parent.incarnation), true, false)
        .await
        .unwrap();
    assert!(stale_preview.eligible, "{stale_preview:?}");
    let stale_token = stale_preview
        .confirmation_token
        .clone()
        .expect("preview token");

    // Add a new supervised child after preview so `stale_token` is out-of-scope.
    let child_2 = seed_supervised_child(&host, &parent.agent_id, "live-abort-gate-child-2");

    let parent_rt = host.get_operator_agent(&parent.agent_id).await.unwrap();
    parent_rt.wait_for_bootstrap().await.unwrap();
    let child_2_rt = host.get_operator_agent(&child_2.agent_id).await.unwrap();
    child_2_rt.wait_for_bootstrap().await.unwrap();

    for (id, rt) in [
        (&parent.agent_id, &parent_rt),
        (&child_2.agent_id, &child_2_rt),
    ] {
        rt.enqueue(MessageEnvelope::new(
            id,
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "keep running unless force delete is admitted".into(),
            },
        ))
        .await
        .unwrap();
    }

    // Wait until BOTH parent and child_2 are actively executing inside complete_turn.
    tokio::time::timeout(std::time::Duration::from_secs(8), async {
        loop {
            let notified = provider.entered_notify.notified();
            {
                let entered = provider.entered.lock().unwrap();
                if entered.contains(&parent.agent_id) && entered.contains(&child_2.agent_id) {
                    break;
                }
            }
            notified.await;
        }
    })
    .await
    .expect("both parent and child_2 turns must enter complete_turn");

    // 1. Omitting `--cascade-supervised-children` rejects with `force_delete_blocked_descendants`
    //    WITHOUT aborting parent's active run.
    let mut no_cascade_opts = force_opts(parent.incarnation, "missing cascade", false, None);
    no_cascade_opts.archive = false;
    let err_no_cascade = host
        .begin_force_delete_agent(&parent.agent_id, no_cascade_opts)
        .await
        .expect_err("must reject missing cascade");
    assert!(
        err_no_cascade
            .to_string()
            .contains("force_delete_blocked_descendants"),
        "{err_no_cascade}"
    );

    // 2. Submitting `--cascade-supervised-children` with `stale_token` rejects with
    //    `force_delete_scope_changed` WITHOUT aborting parent or newly added child_2!
    let mut stale_token_opts =
        force_opts(parent.incarnation, "stale token", true, Some(stale_token));
    stale_token_opts.archive = false;
    let err_stale_token = host
        .begin_force_delete_agent(&parent.agent_id, stale_token_opts)
        .await
        .expect_err("must reject stale confirmation token");
    assert!(
        err_stale_token
            .to_string()
            .contains("force_delete_scope_changed"),
        "{err_stale_token}"
    );

    // 3. Stale incarnation also rejects before any abort.
    let mut bad_inc_opts = force_opts(parent.incarnation + 1, "bad incarnation", true, None);
    bad_inc_opts.archive = false;
    let err_bad_inc = host
        .begin_force_delete_agent(&parent.agent_id, bad_inc_opts)
        .await
        .expect_err("must reject stale incarnation");
    assert!(
        err_bad_inc
            .to_string()
            .contains("force_delete_stale_incarnation"),
        "{err_bad_inc}"
    );

    // Release the provider gate: both parent and child_2 must finish their original
    // live turns uninterrupted and publish their Briefs!
    release_tx.send(true).unwrap();
    wait_for_brief_count(&parent_rt, 1).await;
    wait_for_brief_count(&child_2_rt, 1).await;
    assert_eq!(
        host.agent_identity_record(&parent.agent_id)
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Active
    );
    assert_eq!(
        host.agent_identity_record(&child_2.agent_id)
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Active
    );

    // 4. Now hold the gate closed again, start a second live turn on parent & child_2,
    //    preview the full current scope, and confirm that an admitted force delete
    //    aborts the confirmed live runs and converges all 3 identities to Deleted.
    release_tx.send(false).unwrap();
    provider.entered.lock().unwrap().clear();
    for (id, rt) in [
        (&parent.agent_id, &parent_rt),
        (&child_2.agent_id, &child_2_rt),
    ] {
        rt.enqueue(MessageEnvelope::new(
            id,
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "second live turn to be aborted on confirmed force delete".into(),
            },
        ))
        .await
        .unwrap();
    }
    tokio::time::timeout(std::time::Duration::from_secs(8), async {
        loop {
            let notified = provider.entered_notify.notified();
            {
                let entered = provider.entered.lock().unwrap();
                if entered.contains(&parent.agent_id) && entered.contains(&child_2.agent_id) {
                    break;
                }
            }
            notified.await;
        }
    })
    .await
    .expect("second live turns must enter complete_turn");

    let fresh_preview = host
        .preview_force_delete_agent(&parent.agent_id, Some(parent.incarnation), true, false)
        .await
        .unwrap();
    assert!(fresh_preview.eligible, "{fresh_preview:?}");
    let mut valid_opts = force_opts(
        parent.incarnation,
        "confirmed cascade abort",
        true,
        fresh_preview.confirmation_token,
    );
    valid_opts.archive = false;
    let (_, parent_job, created) = host
        .begin_force_delete_agent(&parent.agent_id, valid_opts)
        .await
        .unwrap();
    assert!(created);

    for desc_id in [&child_1.agent_id, &child_2.agent_id] {
        let cjob = host
            .runtime_db()
            .agent_deletions()
            .latest_for_agent(desc_id)
            .unwrap()
            .unwrap();
        host.execute_deletion_job(cjob).await.unwrap();
    }
    host.execute_deletion_job(parent_job).await.unwrap();
    for id in [&parent.agent_id, &child_1.agent_id, &child_2.agent_id] {
        assert_eq!(
            host.agent_identity_record(id).unwrap().unwrap().status,
            AgentRegistryStatus::Deleted
        );
    }

    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn force_delete_cascade_protects_descendant_in_flight_policy_and_archive_quarantine() {
    let (_home, host) = test_host();

    // Part 1: Child has an in-flight (`Running`) archive-enabled force-delete job.
    // - Conflicting parent `--force --cascade-supervised-children --no-archive`
    //   must reject with `force_delete_existing_job_conflict` leaving child's
    //   Running status, archive_path, and audit completely unchanged.
    // - Matching parent `--force --cascade-supervised-children` (archive=true)
    //   must succeed on parent while preserving child's Running job, archive_path,
    //   and original audit untouched (never resetting Running -> Pending).
    let parent = retained_cleanup_fixture(&host, "cascade-inflight-parent");
    let child = seed_supervised_child(&host, &parent.agent_id, "cascade-inflight-child");

    let (_, mut child_job, _) = host
        .begin_force_delete_agent(
            &child.agent_id,
            force_opts(
                child.incarnation,
                "child original archive force delete",
                false,
                None,
            ),
        )
        .await
        .unwrap();
    assert!(child_job.archive_path.is_some());
    child_job.status = AgentDeletionStatus::Running;
    child_job.phase = AgentDeletionPhase::Workspace;
    host.runtime_db()
        .agent_deletions()
        .update(&child_job)
        .unwrap();
    let child_job_before = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(&child.agent_id)
        .unwrap()
        .unwrap();
    let child_record_before = host
        .operator_agent_deletion_record(&child_job.deletion_id)
        .unwrap()
        .unwrap();
    assert_eq!(child_job_before.status, AgentDeletionStatus::Running);

    let conflict_preview = host
        .preview_force_delete_agent(&parent.agent_id, Some(parent.incarnation), true, false)
        .await
        .unwrap();
    assert!(!conflict_preview.eligible, "{conflict_preview:?}");
    assert_eq!(
        conflict_preview.reason_code,
        "force_delete_existing_job_conflict"
    );

    let mut conflict_opts = force_opts(
        parent.incarnation,
        "parent no-archive against child archive Running job",
        true,
        None,
    );
    conflict_opts.archive = false;
    let conflict_err = host
        .begin_force_delete_agent(&parent.agent_id, conflict_opts)
        .await
        .expect_err("must reject conflicting --no-archive cascade against Running archive child");
    assert!(
        conflict_err
            .to_string()
            .contains("force_delete_existing_job_conflict"),
        "{conflict_err}"
    );
    assert_eq!(
        host.agent_identity_record(&parent.agent_id)
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Active
    );
    let child_job_after_reject = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(&child.agent_id)
        .unwrap()
        .unwrap();
    let child_record_after_reject = host
        .operator_agent_deletion_record(&child_job.deletion_id)
        .unwrap()
        .unwrap();
    assert_eq!(child_job_after_reject.status, AgentDeletionStatus::Running);
    assert_eq!(
        child_job_after_reject.archive_path,
        child_job_before.archive_path
    );
    assert_eq!(
        child_job_after_reject.updated_at,
        child_job_before.updated_at
    );
    assert_eq!(
        child_record_after_reject.force_delete_audit,
        child_record_before.force_delete_audit
    );
    assert_eq!(
        child_record_after_reject.recovery_decisions,
        child_record_before.recovery_decisions
    );

    // Matching policy (archive = true) preserves child's Running job, archive_path, and audit!
    let matching_preview = host
        .preview_force_delete_agent(&parent.agent_id, Some(parent.incarnation), true, true)
        .await
        .unwrap();
    assert!(matching_preview.eligible, "{matching_preview:?}");
    let (_, parent_job, parent_created) = host
        .begin_force_delete_agent(
            &parent.agent_id,
            force_opts(
                parent.incarnation,
                "parent matching archive cascade",
                true,
                matching_preview.confirmation_token,
            ),
        )
        .await
        .unwrap();
    assert!(parent_created);
    assert_eq!(parent_job.status, AgentDeletionStatus::Pending);

    let child_job_after_match = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(&child.agent_id)
        .unwrap()
        .unwrap();
    let child_record_after_match = host
        .operator_agent_deletion_record(&child_job.deletion_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        child_job_after_match.deletion_id,
        child_job_before.deletion_id
    );
    assert_eq!(
        child_job_after_match.status,
        AgentDeletionStatus::Running,
        "matching in-flight child job must not be reset to Pending"
    );
    assert_eq!(
        child_job_after_match.archive_path,
        child_job_before.archive_path
    );
    assert_eq!(
        child_record_after_match.force_delete_audit,
        child_record_before.force_delete_audit
    );
    assert!(child_record_after_match.recovery_decisions.is_empty());

    // Part 2: Child parked in `Quarantined / Archive` must reject parent cascade
    // bypass under BOTH archive=true AND archive=false (`--no-archive`), keeping
    // child's Quarantined status, archive_path, and audit unchanged.
    let parent_q = retained_cleanup_fixture(&host, "cascade-q-archive-parent");
    let child_q = seed_supervised_child(&host, &parent_q.agent_id, "cascade-q-archive-child");
    let (_, mut q_job, _) = host
        .begin_force_delete_agent(
            &child_q.agent_id,
            force_opts(child_q.incarnation, "child archive quarantine", false, None),
        )
        .await
        .unwrap();
    let q_archive_path = q_job.archive_path.clone().expect("archive path");
    q_job.attempts = DELETION_MAX_ATTEMPTS - 1;
    host.runtime_db().agent_deletions().update(&q_job).unwrap();
    fs::create_dir_all(q_archive_path.parent().unwrap()).unwrap();
    fs::write(&q_archive_path, b"corrupt-partial-archive").unwrap();
    assert!(host.execute_deletion_job(q_job.clone()).await.is_err());

    let q_before = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(&child_q.agent_id)
        .unwrap()
        .unwrap();
    assert_eq!(q_before.status, AgentDeletionStatus::Quarantined);
    assert_eq!(q_before.phase, AgentDeletionPhase::Archive);
    let q_record_before = host
        .operator_agent_deletion_record(&q_before.deletion_id)
        .unwrap()
        .unwrap();

    for archive_flag in [true, false] {
        let p = host
            .preview_force_delete_agent(
                &parent_q.agent_id,
                Some(parent_q.incarnation),
                true,
                archive_flag,
            )
            .await
            .unwrap();
        assert!(!p.eligible, "archive={archive_flag}: {p:?}");
        assert_eq!(p.reason_code, "force_delete_existing_job_conflict");

        let mut opts = force_opts(
            parent_q.incarnation,
            "attempt cascade bypass of child Archive quarantine",
            true,
            None,
        );
        opts.archive = archive_flag;
        let err = host
            .begin_force_delete_agent(&parent_q.agent_id, opts)
            .await
            .expect_err("must reject cascade bypass of child Archive quarantine");
        assert!(
            err.to_string()
                .contains("force_delete_existing_job_conflict"),
            "archive={archive_flag}: {err}"
        );
    }

    let q_after = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(&child_q.agent_id)
        .unwrap()
        .unwrap();
    let q_record_after = host
        .operator_agent_deletion_record(&q_before.deletion_id)
        .unwrap()
        .unwrap();
    assert_eq!(q_after.status, AgentDeletionStatus::Quarantined);
    assert_eq!(q_after.phase, AgentDeletionPhase::Archive);
    assert_eq!(q_after.archive_path, q_before.archive_path);
    assert_eq!(
        q_record_after.force_delete_audit,
        q_record_before.force_delete_audit
    );

    host.shutdown().await.unwrap();
}
