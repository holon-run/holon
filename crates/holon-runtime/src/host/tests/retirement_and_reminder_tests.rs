fn register_deletion_worktree_fixture(
    host: &RuntimeHost,
    child: &AgentIdentityRecord,
    repo: &std::path::Path,
    checkout: &std::path::Path,
) -> crate::types::ExecutionRootEntry {
    use crate::types::{ExecutionRootEntry, WorkspaceEntry, WorktreeArtifactMetadata};

    let git_text = |args: &[&str]| -> String {
        let output = std::process::Command::new("git")
            .args(args)
            .current_dir(checkout)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    let git_path = |key| std::path::PathBuf::from(git_text(&["rev-parse", "--path-format=absolute", key]));
    let git_dir = git_path("--git-dir");
    let git_common_dir = git_path("--git-common-dir");
    let branch_ref = git_text(&["symbolic-ref", "--quiet", "HEAD"]);
    let filesystem_path = checkout.canonicalize().unwrap();
    let generation = crate::runtime::worktree_evidence::capture_generation(
        &filesystem_path,
        &git_common_dir,
        &git_dir,
    )
    .unwrap();
    let workspace = WorkspaceEntry::new("deletion fixture", repo.canonicalize().unwrap(), None);
    host.runtime_db().workspace_entries().upsert(&workspace).unwrap();
    if child.status == AgentRegistryStatus::Active {
        let db = host.runtime_db();
        if let Ok(Some(mut state)) = db.agent_states().latest(&child.agent_id) {
            if !state.attached_workspaces.contains(&workspace.workspace_id) {
                state.attached_workspaces.push(workspace.workspace_id.clone());
                db.agent_states().upsert_for_fixture(&state).unwrap();
            }
        }
    }
    ExecutionRootEntry {
        execution_root_id: format!("root-{}", child.agent_id),
        workspace_id: workspace.workspace_id,
        filesystem_path,
        root_kind: crate::system::WorkspaceProjectionKind::GitWorktreeRoot,
        worktree: Some(WorktreeArtifactMetadata {
            provenance: crate::types::WorktreeProvenance::RuntimeCreated,
            registered_by_agent_id: Some(child.agent_id.clone()),
            registered_by_incarnation: Some(child.incarnation),
            authorized_agent_ids: vec![child.agent_id.clone()],
            branch: Some(branch_ref.strip_prefix("refs/heads/").unwrap().into()),
            branch_ref: Some(branch_ref),
            head_commit: None,
            detached: false,
            requested_base_ref: None,
            resolved_base_commit: None,
            git_common_dir: Some(git_common_dir),
            git_dir: Some(git_dir),
            generation: Some(generation),
            removal_intent: None,
            last_cleanup: None,
            availability: None,
        }),
        created_at: Utc::now(),
        removed_at: None,
    }
}

fn retained_cleanup_fixture(host: &RuntimeHost, child_id: &str) -> AgentIdentityRecord {
    let parent_id = host.config().default_agent_id.clone();
    let task_id = format!("task-{child_id}");
    let child = AgentIdentityRecord::new(
        child_id,
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some(parent_id.clone()),
        Some(task_id.clone()),
    );
    let relations = supervised_creation_records(&child, &parent_id, &task_id, None);
    host.runtime_db()
        .agent_identities()
        .create_with_relations(&child, &relations)
        .unwrap();
    host.cache_agent_identity(&child).unwrap();
    let mut state = AgentState::new(child_id.to_string());
    state.status = AgentStatus::AwakeIdle;
    host.runtime_db()
        .agent_states()
        .upsert_for_fixture(&state)
        .unwrap();
    child
}

async fn completed_retained_child(
    host: &RuntimeHost,
) -> (RuntimeHandle, crate::types::AgentInvocationReceipt) {
    let parent = host.default_runtime().await.unwrap();
    let created = parent
        .agent_invocation_service()
        .invoke(InvokeAgentRequest {
            target: InvokeAgentTarget::NewSubagent {
                template: None,
                name: None,
                workspace_mode: ChildAgentWorkspaceMode::Inherit,
                model_resolution: Some(inherited_model_resolution("openai", "gpt-5.4")),
            },
            message: "retirement fixture".into(),
            authority_class: AuthorityClass::OperatorInstruction,
        })
        .await
        .unwrap();
    wait_for_terminal_task(&parent, &created.task_handle.task_id).await;
    (parent, created)
}

async fn observe_idle_candidate(host: &RuntimeHost, agent_id: &str) -> u64 {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let mut cursor = None;
            let candidates = host
                .scan_idle_runtime_candidates(&mut cursor, 16, Duration::ZERO, true)
                .await
                .unwrap();
            if let Some((_, generation)) = candidates.into_iter().find(|(id, _)| id == agent_id) {
                break generation;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap_or_else(|error| {
        let state = host.runtime_db().agent_states().latest(agent_id).unwrap();
        let events = host
            .agent_storage_read_only(agent_id)
            .unwrap()
            .read_recent_events(100)
            .unwrap();
        panic!("idle candidate did not appear: {error:?}, state={state:?}, events={events:?}")
    })
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn resource_revision_loaded_ready_child_idle_retirement_and_parent_cleanup() {
    let (_home, host) = test_host();
    let parent = host.default_runtime().await.unwrap();
    for cleanup in [false, true] {
        let child = retained_cleanup_fixture(
            &host,
            if cleanup {
                "resource-parent-cleanup"
            } else {
                "resource-idle-retirement"
            },
        );
        let runtime = host.get_or_create_agent(&child.agent_id).await.unwrap();
        runtime.wait_for_bootstrap().await.unwrap();
        runtime
            .preview_prompt(
                "Ready before cleanup".into(),
                AuthorityClass::OperatorInstruction,
            )
            .await
            .unwrap();
        if cleanup {
            let job = host
                .begin_parent_agent_deletion(&parent, &child.agent_id, child.incarnation)
                .await
                .unwrap();
            assert_eq!(job.mode, AgentDeletionMode::ParentCleanup);
        } else {
            let generation = observe_idle_candidate(&host, &child.agent_id).await;
            tokio::time::timeout(
                Duration::from_secs(5),
                host.try_retire_idle_runtime(&child.agent_id, generation),
            )
            .await
            .unwrap()
            .unwrap();
            assert!(host.try_get_loaded_runtime(&child.agent_id).await.is_none());
        }
        assert!(!runtime.accepts_execution_admission());
    }
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn resource_revision_cleanup_refuses_physical_refresh_then_exits_after_completion() {
    let (_home, host) = test_host();
    let parent = host.default_runtime().await.unwrap();
    for cleanup in [false, true] {
        let child = retained_cleanup_fixture(
            &host,
            if cleanup {
                "resource-paused-cleanup"
            } else {
                "resource-paused-retirement"
            },
        );
        let runtime = host.get_or_create_agent(&child.agent_id).await.unwrap();
        runtime.wait_for_bootstrap().await.unwrap();
        runtime
            .preview_prompt(
                "Ready before physical I/O".into(),
                AuthorityClass::OperatorInstruction,
            )
            .await
            .unwrap();
        let generation = observe_idle_candidate(&host, &child.agent_id).await;
        let pause = runtime.pause_next_resource_refresh();
        let refresh = tokio::spawn({
            let runtime = runtime.clone();
            async move { runtime.refresh_context_resources().await }
        });
        tokio::time::timeout(Duration::from_secs(5), pause.wait())
            .await
            .unwrap();
        let error = if cleanup {
            host.begin_parent_agent_deletion(&parent, &child.agent_id, child.incarnation)
                .await
                .unwrap_err()
        } else {
            host.try_retire_idle_runtime(&child.agent_id, generation)
                .await
                .unwrap_err()
        };
        assert!(error.to_string().contains("exit_pending"), "{error:#}");
        assert!(runtime.accepts_execution_admission());
        assert!(host.try_get_loaded_runtime(&child.agent_id).await.is_some());
        assert!(!refresh.is_finished());
        assert!(host
            .scan_idle_runtime_candidates(&mut None, 16, Duration::ZERO, true)
            .await
            .unwrap()
            .iter()
            .all(|(agent_id, _)| agent_id != &child.agent_id));
        pause.release();
        refresh.await.unwrap().unwrap();
        if cleanup {
            host.begin_parent_agent_deletion(&parent, &child.agent_id, child.incarnation)
                .await
                .unwrap();
        } else {
            let generation = observe_idle_candidate(&host, &child.agent_id).await;
            host.try_retire_idle_runtime(&child.agent_id, generation)
                .await
                .unwrap();
            assert!(host.try_get_loaded_runtime(&child.agent_id).await.is_none());
        }
    }
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn resource_revision_failed_cleanup_admission_keeps_refresh_available() {
    let (_home, host) = test_host();
    let child = retained_cleanup_fixture(&host, "resource-cleanup-rollback");
    let runtime = host.get_or_create_agent(&child.agent_id).await.unwrap();
    runtime.wait_for_bootstrap().await.unwrap();
    runtime
        .preview_prompt(
            "Ready before rejected cleanup".into(),
            AuthorityClass::OperatorInstruction,
        )
        .await
        .unwrap();
    let error = runtime
        .admit_idle_cleanup::<()>(|| anyhow::bail!("resource_test_admission_rejected"))
        .await
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("resource_test_admission_rejected"),
        "{error:#}"
    );
    assert!(runtime.accepts_execution_admission());
    runtime.refresh_context_resources().await.unwrap();
    runtime
        .preview_prompt(
            "Ready after rejected cleanup".into(),
            AuthorityClass::OperatorInstruction,
        )
        .await
        .unwrap();
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn idle_retirement_preserves_identity_and_reloads_one_new_generation() {
    let (_home, host) = test_host();
    let (parent, child) = completed_retained_child(&host).await;
    let old = host.try_get_loaded_runtime(&child.agent_id).await.unwrap();
    let identity = host
        .agent_identity_record(&child.agent_id)
        .unwrap()
        .unwrap();
    let before = host
        .agent_storage_read_only(&child.agent_id)
        .unwrap()
        .count_messages()
        .unwrap();
    let generation = observe_idle_candidate(&host, &child.agent_id).await;
    host.try_retire_idle_runtime(&child.agent_id, generation)
        .await
        .unwrap();
    assert!(!host
        .inner
        .runtimes
        .read()
        .await
        .agents
        .contains_key(&child.agent_id));
    assert_eq!(
        host.agent_identity_record(&child.agent_id)
            .unwrap()
            .unwrap(),
        identity
    );
    assert!(host.agent_data_dir(&child.agent_id).exists());
    assert!(host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(&child.agent_id)
        .unwrap()
        .is_none());
    assert!(old.execution_admission_lease().is_err());
    parent.agent_summary_for(&child.agent_id).await.unwrap();
    assert!(
        !host
            .inner
            .runtimes
            .read()
            .await
            .agents
            .contains_key(&child.agent_id),
        "durable inspection must not activate"
    );
    assert_eq!(
        host.agent_storage_read_only(&child.agent_id)
            .unwrap()
            .count_messages()
            .unwrap(),
        before
    );
    let new = host.get_or_create_agent(&child.agent_id).await.unwrap();
    new.wait_for_bootstrap().await.unwrap();
    assert!(new.execution_admission_lease().is_ok());
    let current_generation = host.inner.runtimes.read().await.agents[&child.agent_id].generation;
    assert!(current_generation > generation);
    host.try_retire_idle_runtime(&child.agent_id, generation)
        .await
        .unwrap();
    assert_eq!(
        host.inner.runtimes.read().await.agents[&child.agent_id].generation,
        current_generation,
        "stale retirement must not remove a replacement"
    );
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn idle_retirement_cannot_overtake_an_admitted_operation() {
    let (_home, host) = test_host();
    let (_parent, child) = completed_retained_child(&host).await;
    let old = host.try_get_loaded_runtime(&child.agent_id).await.unwrap();
    let generation = observe_idle_candidate(&host, &child.agent_id).await;
    let lease = old.execution_admission_lease().unwrap();
    assert!(host
        .try_retire_idle_runtime(&child.agent_id, generation)
        .await
        .unwrap_err()
        .to_string()
        .contains("in_flight_admission"));
    assert!(old.accepts_execution_admission());
    drop(lease);
    host.try_retire_idle_runtime(&child.agent_id, generation)
        .await
        .unwrap();
    assert!(!old.accepts_execution_admission());
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn subagent_reminder_observation_is_durable_bounded_and_read_only() {
    let (_home, host) = test_host();
    let parent = host.default_runtime().await.unwrap();
    let child = retained_cleanup_fixture(&host, "reminder-child");
    let db = host.runtime_db();
    // Keep the simulated 7-day due point before the runtime wall clock so
    // admission-time revalidation (`RuntimeHandle::enqueue`) accepts the staged
    // reminder. A future-dated scan fixture would look stale against `self.now()`
    // even though no candidate fact changed.
    let now = Utc::now() - chrono::Duration::days(8);
    let seven_days = chrono::Duration::days(7);
    let first = db.scan_subagent_reminder_round(16, now, true).unwrap();
    assert!(first.ran);
    assert_eq!(first.changed, 1);
    assert!(
        db.pending_subagent_reminders(None, 16).unwrap().is_empty(),
        "legacy age is not an expiry"
    );
    assert_eq!(
        ready_observer(|| parent.list_subagents(None, None, false))
            .await
            .subagents[0]
            .agent_id,
        child.agent_id
    );
    let cleanup = crate::tool::tools::execute_builtin_tool(
        &parent,
        parent.instance_agent_id(),
        &AuthorityClass::OperatorInstruction,
        &crate::tool::ToolCall {
            id: "list-cleanup".into(),
            name: "ListSubagentCleanup".into(),
            input: json!({"include_cleanup": true}),
        },
    )
    .await
    .unwrap();
    let candidates = ready_observer(|| parent.list_subagents(None, None, true)).await;
    assert_eq!(
        cleanup.envelope.result.unwrap()["subagents"],
        json!(candidates.subagents)
    );
    assert!(host.try_get_loaded_runtime(&child.agent_id).await.is_none());
    // 600 seconds and 6 days are both below the 7×24h continuous idle threshold.
    assert!(
        !db.scan_subagent_reminder_round(16, now + chrono::Duration::seconds(600), true)
            .unwrap()
            .ran
    );
    let day6 = db
        .scan_subagent_reminder_round(16, now + chrono::Duration::days(6), true)
        .unwrap();
    assert!(day6.ran);
    assert_eq!(day6.changed, 0);
    assert!(db.pending_subagent_reminders(None, 16).unwrap().is_empty());

    let day7 = now + seven_days;
    let again = db.scan_subagent_reminder_round(16, day7, true).unwrap();
    assert!(again.ran);
    assert_eq!(
        again.changed, 0,
        "scanning must not refresh activity or rewrite unchanged observations"
    );
    let pending = db.pending_subagent_reminders(None, 16).unwrap();
    assert_eq!(pending.len(), 1);
    let message = &pending[0];
    assert!(message.work_item_id.is_none());
    assert!(message.task_id.is_none());
    assert_eq!(
        message.admission_context,
        Some(AdmissionContext::RuntimeOwned)
    );
    assert!(db.subagent_reminder_is_current(message, day7).unwrap());
    // Simulate a crash after enqueue and before the outbox acknowledgement.
    parent.enqueue(message.clone()).await.unwrap();
    parent.enqueue(message.clone()).await.unwrap();
    assert!(db.queue_entries().latest(&message.id).unwrap().is_some());
    db.acknowledge_subagent_reminder(&message.id, day7).unwrap();
    assert!(db.pending_subagent_reminders(None, 16).unwrap().is_empty());
    db.scan_subagent_reminder_round(16, day7 + chrono::Duration::days(1), true)
        .unwrap();
    assert!(
        db.pending_subagent_reminders(None, 16).unwrap().is_empty(),
        "same subagent must not repeat before 7 days after successful delivery"
    );
    assert!(db
        .agent_deletions()
        .latest_for_agent(&child.agent_id)
        .unwrap()
        .is_none());
    let config = host.config().as_ref().clone();
    host.shutdown().await.unwrap();
    let reopened =
        RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done"))).unwrap();
    assert_eq!(
        reopened
            .runtime_db()
            .subagent_cleanup_candidates(&message.agent_id, 16)
            .unwrap()[0]
            .observed_since
            .as_deref(),
        Some(crate::runtime_db::migrations::timestamp(now).as_str())
    );
    assert!(reopened
        .runtime_db()
        .pending_subagent_reminders(None, 16)
        .unwrap()
        .is_empty());
    reopened.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn subagent_reminder_defers_stopped_and_exhausted_parent_without_losing_outbox() {
    let (_home, host) = test_host();
    let parent = host.default_runtime().await.unwrap();
    let child = retained_cleanup_fixture(&host, "reminder-stopped");
    let now = Utc::now();
    let day7 = now + chrono::Duration::days(7);
    host.runtime_db()
        .scan_subagent_reminder_round(16, now, true)
        .unwrap();
    host.runtime_db()
        .scan_subagent_reminder_round(16, day7, true)
        .unwrap();
    let message = host
        .runtime_db()
        .pending_subagent_reminders(None, 16)
        .unwrap()
        .pop()
        .unwrap();
    parent
        .control(crate::types::ControlAction::Stop)
        .await
        .unwrap();
    assert!(!host
        .runtime_db()
        .subagent_reminder_is_current(&message, day7)
        .unwrap());
    assert!(parent
        .enqueue(message.clone())
        .await
        .unwrap_err()
        .to_string()
        .contains("parent_stopped"));
    assert!(host
        .runtime_db()
        .queue_entries()
        .latest(&message.id)
        .unwrap()
        .is_none());
    assert_eq!(
        host.runtime_db()
            .pending_subagent_reminders(None, 16)
            .unwrap()[0]
            .id,
        message.id
    );
    let mut state = parent.agent_state().await.unwrap();
    state.status = AgentStatus::AwakeIdle;
    state.turn_budget = Some(crate::types::TurnBudget {
        max_turns: 0,
        run_start_turn_index: state.turn_index,
    });
    host.runtime_db()
        .agent_states()
        .upsert_for_fixture(&state)
        .unwrap();
    assert!(!host
        .runtime_db()
        .subagent_reminder_is_current(&message, day7)
        .unwrap());
    assert!(host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(&child.agent_id)
        .unwrap()
        .is_none());
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn subagent_reminder_revalidates_activity_and_scans_beyond_first_batch() {
    let (_home, host) = test_host();
    let _parent = host.default_runtime().await.unwrap();
    for n in 0..19 {
        retained_cleanup_fixture(&host, &format!("reminder-page-{n:02}"));
    }
    let now = Utc::now();
    let first = host
        .runtime_db()
        .scan_subagent_reminder_page(16, now, true)
        .unwrap();
    assert!(first.ran);
    assert_eq!(first.observed, 16);
    assert!(first.has_more);
    let last = host
        .runtime_db()
        .scan_subagent_reminder_page(16, now, true)
        .unwrap();
    assert!(last.ran);
    assert_eq!(last.observed, 3);
    assert!(!last.has_more);
    assert!(last.cursor.is_none());

    let day7 = now + chrono::Duration::days(7);
    let due_round = host
        .runtime_db()
        .scan_subagent_reminder_round(16, day7, true)
        .unwrap();
    assert!(due_round.ran);
    assert_eq!(due_round.observed, 19);
    let message = host
        .runtime_db()
        .pending_subagent_reminders(None, 16)
        .unwrap()
        .pop()
        .unwrap();
    let activity = MessageEnvelope::new(
        "reminder-page-00",
        MessageKind::InternalFollowup,
        MessageOrigin::System {
            subsystem: "reclamation-test".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "new activity without a queue entry".into(),
        },
    );
    host.agent_storage("reminder-page-00")
        .unwrap()
        .append_message(&activity)
        .unwrap();
    assert!(
        !host
            .runtime_db()
            .subagent_reminder_is_current(&message, day7)
            .unwrap(),
        "fresh activity invalidates stale idle evidence"
    );
    assert!(host
        .runtime_db()
        .pending_subagent_reminders(None, 16)
        .unwrap()
        .is_empty());
    assert!(host
        .runtime_db()
        .agent_deletions()
        .due_jobs(day7, 32)
        .unwrap()
        .is_empty());
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn subagent_reminder_orphan_notice_retries_same_brief_without_activation() {
    let (_home, host) = test_host();
    let parent = host.default_runtime().await.unwrap();
    let child = retained_cleanup_fixture(&host, "reminder-orphan");
    let mut parent_identity = host
        .runtime_db()
        .agent_identities()
        .latest(&host.config().default_agent_id)
        .unwrap()
        .unwrap();
    parent_identity.status = AgentRegistryStatus::Deleted;
    host.runtime_db()
        .agent_identities()
        .upsert(&parent_identity)
        .unwrap();
    let now = Utc::now();
    host.runtime_db()
        .scan_orphaned_subagent_supervisions(None, 16, now)
        .unwrap();
    assert_eq!(
        host.runtime_db()
            .agent_canonical_relations()
            .latest(&child.agent_id)
            .unwrap()
            .unwrap()
            .supervision
            .unwrap()
            .state,
        AgentSupervisionState::CleanupRequired
    );
    let brief = host
        .runtime_db()
        .orphan_cleanup_notice(&parent_identity.agent_id, 16)
        .unwrap()
        .unwrap();
    let replay = host
        .runtime_db()
        .orphan_cleanup_notice(&parent_identity.agent_id, 16)
        .unwrap()
        .unwrap();
    assert_eq!(brief.id, replay.id);
    let storage = host.agent_storage(&parent_identity.agent_id).unwrap();
    let event = crate::types::brief_created_event_for(&brief).unwrap();
    storage
        .append_brief_with_created_event(&brief, &event)
        .unwrap();
    storage
        .append_brief_with_created_event(&brief, &event)
        .unwrap();
    host.runtime_db()
        .acknowledge_subagent_reminder(&brief.id, now)
        .unwrap();
    assert!(host
        .runtime_db()
        .orphan_cleanup_notice(&parent_identity.agent_id, 16)
        .unwrap()
        .is_none());
    assert!(host.try_get_loaded_runtime(&child.agent_id).await.is_none());
    assert_eq!(
        host.runtime_db()
            .agent_identities()
            .latest(&child.agent_id)
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Active
    );
    drop(parent);
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn deleted_holder_worktree_resolution_resumes_multiple_legacy_stops() {
    let (_home, host) = test_host();
    let db = host.runtime_db();
    let child = retained_cleanup_fixture(&host, "deleted-legacy-holder");
    let dir = tempdir().unwrap();
    let workspace = host.ensure_workspace_entry(dir.path().canonicalize().unwrap()).unwrap();
    for id in ["legacy-a", "legacy-b"] {
        db.execution_root_entries().upsert(&crate::types::ExecutionRootEntry {
            execution_root_id: id.into(),
            workspace_id: workspace.workspace_id.clone(),
            filesystem_path: workspace.workspace_anchor.join(id),
            root_kind: crate::system::WorkspaceProjectionKind::GitWorktreeRoot,
            worktree: None,
            created_at: Utc::now(),
            removed_at: None,
        }).unwrap();
        db.workspace_occupancies().upsert(&crate::types::WorkspaceOccupancyRecord {
            occupancy_id: format!("occ-{id}"),
            execution_root_id: id.into(),
            workspace_id: workspace.workspace_id.clone(),
            holder_agent_id: child.agent_id.clone(),
            access_mode: crate::system::WorkspaceAccessMode::ExclusiveWrite,
            acquired_at: Utc::now(),
            released_at: None,
        }).unwrap();
    }
    let mut deleted = child.clone();
    deleted.status = AgentRegistryStatus::Deleted;
    deleted.deleted_at = Some(Utc::now());
    db.agent_identities().upsert(&deleted).unwrap();
    host.cache_agent_identity(&deleted).unwrap();
    let (_, mut job, _) = db.agent_deletions().begin(
        &child.agent_id, deleted.revision, "legacy_residue_scanner", false
    ).unwrap();
    let deletion_id = job.deletion_id.clone();
    for _ in 0..2 {
        let _ = host.execute_deletion_job(job).await;
        let stopped = db.agent_deletions().latest_for_agent(&child.agent_id).unwrap().unwrap();
        assert_eq!(stopped.status, AgentDeletionStatus::NeedsAttention, "{stopped:?}");
        assert_eq!(stopped.phase, AgentDeletionPhase::Workspace, "{stopped:?}");
        assert!(
            !stopped.cleanup_deferred.iter().any(|r| r == "worktree_retained"),
            "non-force CleanupRepair must not auto-retain unresolved legacy worktrees: {stopped:?}"
        );
        let error = stopped.last_error.as_deref().unwrap();
        assert!(error.contains("worktree_identity_missing"), "{error}");
        let id = ["legacy-a", "legacy-b"].into_iter().find(|id| error.contains(id)).unwrap();
        assert!(db.execution_root_entries().get(id).unwrap().unwrap().removed_at.is_none());
        let (identity, resumed, _) = host.resolve_agent_deletion(
            &child.agent_id,
            crate::types::AgentDeletionResolution::QuarantineWorktree { execution_root_id: id.into() },
            "fixture-operator",
        ).await.unwrap();
        assert_eq!(identity.status, AgentRegistryStatus::Deleted);
        assert_eq!(resumed.deletion_id, deletion_id);
        assert!(db.execution_root_entries().get(id).unwrap().unwrap().removed_at.is_some());
        job = resumed;
    }
    host.execute_deletion_job(job).await.unwrap();
    assert_eq!(db.agent_deletions().latest_for_agent(&child.agent_id).unwrap().unwrap().status,
        AgentDeletionStatus::Completed);

    // Explicit `--force` takeover of a stopped `CleanupRepair` job still auto-retains
    // the unresolved legacy worktree and converges to `Completed` (#6037).
    let force_child = retained_cleanup_fixture(&host, "deleted-legacy-force-takeover");
    db.execution_root_entries().upsert(&crate::types::ExecutionRootEntry {
        execution_root_id: "legacy-force".into(),
        workspace_id: workspace.workspace_id.clone(),
        filesystem_path: workspace.workspace_anchor.join("legacy-force"),
        root_kind: crate::system::WorkspaceProjectionKind::GitWorktreeRoot,
        worktree: None,
        created_at: Utc::now(),
        removed_at: None,
    }).unwrap();
    db.workspace_occupancies().upsert(&crate::types::WorkspaceOccupancyRecord {
        occupancy_id: "occ-legacy-force".into(),
        execution_root_id: "legacy-force".into(),
        workspace_id: workspace.workspace_id.clone(),
        holder_agent_id: force_child.agent_id.clone(),
        access_mode: crate::system::WorkspaceAccessMode::ExclusiveWrite,
        acquired_at: Utc::now(),
        released_at: None,
    }).unwrap();
    let mut force_deleted = force_child.clone();
    force_deleted.status = AgentRegistryStatus::Deleted;
    force_deleted.deleted_at = Some(Utc::now());
    db.agent_identities().upsert(&force_deleted).unwrap();
    host.cache_agent_identity(&force_deleted).unwrap();
    let (_, repair_job, _) = db.agent_deletions().begin(
        &force_child.agent_id, force_deleted.revision, "legacy_residue_scanner", false
    ).unwrap();
    let repair_deletion_id = repair_job.deletion_id.clone();
    assert!(host.execute_deletion_job(repair_job).await.is_err());
    let parked = db.agent_deletions().latest_for_agent(&force_child.agent_id).unwrap().unwrap();
    assert_eq!(parked.status, AgentDeletionStatus::NeedsAttention, "{parked:?}");
    assert!(parked.last_error.as_deref().unwrap().contains("worktree_identity_missing"));

    let (_, takeover_job, _) = host.begin_force_delete_agent(
        &force_child.agent_id,
        crate::host::ForceDeleteSubmitOptions {
            expected_incarnation: force_deleted.incarnation,
            reason: "converge legacy cleanup repair via force takeover".into(),
            confirm: true,
            cascade_supervised_children: false,
            archive: false,
            confirmation_token: None,
            control_principal: "trusted_local_operator".into(),
            declared_caller_agent_id: None,
        },
    ).await.unwrap();
    assert_eq!(takeover_job.deletion_id, repair_deletion_id);
    assert_eq!(takeover_job.mode, AgentDeletionMode::CleanupRepair);
    assert!(takeover_job.force_delete_audit.is_some());
    host.execute_deletion_job(takeover_job).await.unwrap();
    let converged = db.agent_deletions().latest_for_agent(&force_child.agent_id).unwrap().unwrap();
    assert_eq!(converged.status, AgentDeletionStatus::Completed);
    assert!(converged.cleanup_deferred.iter().any(|r| r == "worktree_retained"), "{converged:?}");
}

#[cfg(holon_lib_test_shard = "d")]
fn use_legacy_deletion_policy(host: &RuntimeHost, deletion_id: &str) {
    // Historical residue fixtures must predate revocation and its admission fence.
    host.runtime_db().transaction(|tx| {
        assert_eq!(tx.execute("DELETE FROM deletion_handoffs WHERE deletion_id=?1", [deletion_id])?, 1);
        Ok(())
    }).unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn deleted_holder_worktree_resolution_releases_then_quarantines_renamed_checkout() {
    let (_home, host) = test_host();
    let db = host.runtime_db();
    let child = retained_cleanup_fixture(&host, "deleted-holder-recovery");
    let other = retained_cleanup_fixture(&host, "deleted-holder-peer");
    let dir = tempdir().unwrap();
    let repo = dir.path().join("repo");
    let checkout = dir.path().join("checkout");
    let git = |path: &std::path::Path, args: &[&str]| {
        assert!(std::process::Command::new("git")
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
            .args(args).current_dir(path).status().unwrap().success());
    };
    git(dir.path(), &["init", "-q", repo.to_str().unwrap()]);
    git(&repo, &["commit", "--allow-empty", "-q", "-m", "base"]);
    git(&repo, &["worktree", "add", "-q", "-b", "task-original", checkout.to_str().unwrap()]);
    let root = register_deletion_worktree_fixture(&host, &child, &repo, &checkout);
    let occupancy = crate::types::WorkspaceOccupancyRecord {
        occupancy_id: "occ-orphan".into(),
        execution_root_id: root.execution_root_id.clone(),
        workspace_id: root.workspace_id.clone(),
        holder_agent_id: child.agent_id.clone(),
        access_mode: crate::system::WorkspaceAccessMode::ExclusiveWrite,
        acquired_at: Utc::now(),
        released_at: None,
    };
    let (_, job, _) = host.begin_public_agent_deletion(&child.agent_id, false, "operator").await.unwrap();
    use_legacy_deletion_policy(&host, &job.deletion_id);
    host.execute_deletion_job(job.clone()).await.unwrap();
    let (_, peer_job, _) = host.begin_public_agent_deletion(&other.agent_id, false, "operator").await.unwrap();
    use_legacy_deletion_policy(&host, &peer_job.deletion_id);
    host.execute_deletion_job(peer_job).await.unwrap();
    // Historical residue with a real, completed deletion and no live agent.
    db.execution_root_entries().upsert(&root).unwrap();
    let peer = crate::types::WorkspaceOccupancyRecord {
        occupancy_id: "occ-peer".into(),
        holder_agent_id: other.agent_id.clone(),
        ..occupancy.clone()
    };
    db.transaction(|tx| {
        for occ in [&occupancy, &peer] {
            tx.execute("INSERT INTO workspace_occupancies
                (occupancy_id, execution_root_id, workspace_id, holder_agent_id, access_mode, acquired_at, payload_json)
                VALUES (?1, ?2, ?3, ?4, 'exclusive_write', ?5, ?6)",
                rusqlite::params![occ.occupancy_id, occ.execution_root_id,
                    occ.workspace_id, occ.holder_agent_id,
                    holon_storage::codec::timestamp(occ.acquired_at), serde_json::to_string(occ)?])?;
        }
        Ok(())
    }).unwrap();
    let resolve = || host.resolve_agent_deletion(&child.agent_id,
        crate::types::AgentDeletionResolution::QuarantineWorktree {execution_root_id: root.execution_root_id.clone()},
        "fixture-operator");
    git(&checkout, &["commit", "--allow-empty", "-q", "-m", "advance HEAD"]);
    git(&checkout, &["branch", "-m", "changed"]);
    assert!(resolve().await.is_err(), "another holder blocks tombstoning");
    git(&checkout, &["branch", "-m", "task-original"]);
    let (identity, completed, _) = resolve().await.unwrap();
    assert_eq!(identity.status, AgentRegistryStatus::Deleted);
    assert_eq!(completed.status, AgentDeletionStatus::Completed);
    assert!(db.workspace_occupancies().latest_all().unwrap().iter().all(|o| o.occupancy_id != occupancy.occupancy_id || o.released_at.is_some()));
    assert!(db.workspace_occupancies().latest_all().unwrap().iter().any(|o| o.occupancy_id == peer.occupancy_id && o.released_at.is_none()));
    assert_eq!(db.execution_root_entries().get(&root.execution_root_id).unwrap().as_ref(), Some(&root));
    assert!(resolve().await.is_err());
    host.resolve_agent_deletion(&other.agent_id,
        crate::types::AgentDeletionResolution::QuarantineWorktree {execution_root_id: root.execution_root_id.clone()},
        "fixture-operator").await.unwrap();
    git(&checkout, &["branch", "-m", "renamed"]);
    let report = host.reconcile_workspace_roots(root.workspace_id.clone(), true, "fixture-operator".into()).await.unwrap();
    assert!(report.roots[0].evidence.contains("checkout_identity_mismatch"));
    resolve().await.unwrap();
    assert!(db.execution_root_entries().get(&root.execution_root_id).unwrap().unwrap().removed_at.is_some());
    assert!(checkout.join(".git").exists());
    let events = serde_json::to_string(&db.audit_events().recent(None, 20).unwrap()).unwrap();
    for evidence in [&job.deletion_id, &root.execution_root_id, "fixture-operator", "resolved_at",
        "occ-orphan", "refs/heads/task-original", "refs/heads/renamed", "quarantined"] {
        assert!(events.contains(evidence), "{evidence}");
    }
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn deleted_holder_worktree_resolution_distinguishes_replacement_and_unavailable_evidence() {
    let (_home, host) = test_host();
    let db = host.runtime_db();
    let child = retained_cleanup_fixture(&host, "deleted-holder-replaced");
    let dir = tempdir().unwrap();
    let repo = dir.path().join("repo");
    let checkout = dir.path().join("checkout");
    let git = |args: &[&str]| {
        assert!(std::process::Command::new("git")
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
            .args(args).current_dir(&repo).status().unwrap().success());
    };
    std::fs::create_dir(&repo).unwrap();
    git(&["init", "-q"]);
    git(&["commit", "--allow-empty", "-q", "-m", "base"]);
    let path = checkout.to_str().unwrap();
    git(&["worktree", "add", "-q", "-b", "feature", path]);
    let root = register_deletion_worktree_fixture(&host, &child, &repo, &checkout);
    let (_, job, _) = host.begin_public_agent_deletion(&child.agent_id, false, "operator").await.unwrap();
    use_legacy_deletion_policy(&host, &job.deletion_id);
    host.execute_deletion_job(job).await.unwrap();
    db.execution_root_entries().upsert(&root).unwrap();
    let resolve = || host.resolve_agent_deletion(&child.agent_id,
        crate::types::AgentDeletionResolution::QuarantineWorktree {execution_root_id: root.execution_root_id.clone()},
        "fixture-operator");
    git(&["worktree", "remove", path]);
    git(&["worktree", "add", "-q", path, "feature"]);
    let report = host.reconcile_workspace_roots(root.workspace_id.clone(), true, "fixture-operator".into()).await.unwrap();
    assert!(report.roots[0].evidence.contains("checkout_birth"));
    resolve().await.unwrap();
    assert!(db.execution_root_entries().get(&root.execution_root_id).unwrap().unwrap().removed_at.is_some());
    assert!(checkout.join(".git").exists());

    // A surviving directory no longer present in Git isn't proof of replacement.
    git(&["worktree", "remove", path]);
    std::fs::create_dir(&checkout).unwrap();
    let mut legacy = root.clone();
    legacy.execution_root_id = "legacy-unlisted".into();
    db.execution_root_entries().upsert(&legacy).unwrap();
    let resolve_legacy = || host.resolve_agent_deletion(&child.agent_id,
        crate::types::AgentDeletionResolution::QuarantineWorktree {execution_root_id: legacy.execution_root_id.clone()},
        "fixture-operator");
    assert!(resolve_legacy().await.is_err());
    legacy.worktree.as_mut().unwrap().generation = None;
    db.execution_root_entries().upsert(&legacy).unwrap();
    resolve_legacy().await.unwrap();
    assert!(db.execution_root_entries().get(&legacy.execution_root_id).unwrap().unwrap().removed_at.is_some());
    assert!(checkout.exists());
    let events = serde_json::to_string(&db.audit_events().recent(None, 20).unwrap()).unwrap();
    assert!(events.contains("registered checkout missing from Git inventory"));
    assert!(events.contains("worktree_identity_missing"));
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn both_deletion_policies_preserve_unsafe_worktrees() {
    let (_home, host) = test_host();
    let parent = host.default_runtime().await.unwrap();
    for case in ["dirty", "shared", "occupied", "foreign", "git-refusal"] {
        for (parent_cleanup, legacy) in [(true, false), (false, false), (false, true)] {
            let child = retained_cleanup_fixture(
                &host,
                &format!("cleanup-worktree-{case}-{parent_cleanup}-{legacy}"),
            );
            let dir = tempdir().unwrap();
            let repo = dir.path().join("repo");
            let checkout = dir.path().join("checkout");
            let git = |cwd: &std::path::Path, args: &[&str]| {
                let output = std::process::Command::new("git")
                    .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
                    .args(args)
                    .current_dir(cwd)
                    .output()
                    .unwrap();
                assert!(
                    output.status.success(),
                    "{}",
                    String::from_utf8_lossy(&output.stderr)
                );
            };
            git(dir.path(), &["init", "--quiet", repo.to_str().unwrap()]);
            git(&repo, &["commit", "--allow-empty", "--quiet", "-m", "fixture"]);
            if case == "git-refusal" {
                // Git refuses non-forced removal of a linked worktree with
                // an initialized submodule even when both checkouts are clean.
                let module = dir.path().join("module-source");
                git(dir.path(), &["init", "--quiet", module.to_str().unwrap()]);
                std::fs::write(module.join("valuable.txt"), "keep").unwrap();
                git(&module, &["add", "valuable.txt"]);
                git(&module, &["commit", "--quiet", "-m", "submodule fixture"]);
                git(&repo, &[
                    "-c", "protocol.file.allow=always", "submodule", "add",
                    "--quiet", module.to_str().unwrap(), "module",
                ]);
                git(&repo, &["commit", "--quiet", "-m", "record submodule"]);
            }
            git(&repo, &[
                "worktree", "add", "--quiet", "-b", "cleanup-fixture", checkout.to_str().unwrap(),
            ]);
            let artifact = if case == "git-refusal" {
                git(&checkout, &[
                    "-c", "protocol.file.allow=always", "submodule", "update", "--quiet", "--init",
                ]);
                checkout.join("module/valuable.txt")
            } else if case == "dirty" {
                let artifact = checkout.join("valuable.txt");
                std::fs::write(&artifact, "keep").unwrap();
                artifact
            } else {
                // Store the sentinel in the checkout but keep it out of Git status.
                let artifact = checkout.join("valuable.txt");
                std::fs::write(&artifact, "keep").unwrap();
                std::fs::write(repo.join(".git/info/exclude"), "/valuable.txt\n").unwrap();
                artifact
            };
            let mut root = register_deletion_worktree_fixture(&host, &child, &repo, &checkout);
            let metadata = root.worktree.as_mut().unwrap();
            if case == "foreign" {
                metadata.registered_by_agent_id = Some("peer".into());
            }
            if case == "shared" {
                metadata.authorized_agent_ids.push("peer".into());
            }
            host.runtime_db()
                .execution_root_entries()
                .upsert(&root)
                .unwrap();
            // V2 checks live checkout admission fences, not legacy occupancy rows.
            let _peer_admission = (!legacy && case == "occupied").then(|| {
                host.inner
                    .registry
                    .enter_checkout_admission(
                        &crate::host_registry::CheckoutFenceTarget::from_root_id(
                            &root.execution_root_id,
                        ),
                    )
                    .unwrap()
            });
            if !legacy && case == "foreign" {
                // Historical authorization alone does not associate a peer root with this job.
                let states = host.runtime_db().agent_states();
                let mut state = states.latest(&child.agent_id).unwrap().unwrap();
                state.active_workspace_entry = Some(crate::types::ActiveWorkspaceEntry {
                    workspace_id: root.workspace_id.clone(),
                    workspace_anchor: repo.canonicalize().unwrap(),
                    execution_root_id: root.execution_root_id.clone(),
                    execution_root: root.filesystem_path.clone(),
                    projection_kind: root.root_kind,
                    access_mode: crate::system::WorkspaceAccessMode::SharedRead,
                    cwd: root.filesystem_path.clone(),
                    occupancy_id: None,
                    projection_metadata: None,
                });
                states.upsert_for_fixture(&state).unwrap();
            } else if legacy && case == "occupied" {
                host.runtime_db()
                    .workspace_occupancies()
                    .upsert(&crate::types::WorkspaceOccupancyRecord {
                        occupancy_id: format!("occupancy-{}", child.agent_id),
                        execution_root_id: root.execution_root_id.clone(),
                        workspace_id: root.workspace_id.clone(),
                        holder_agent_id: "peer".into(),
                        access_mode: crate::system::WorkspaceAccessMode::SharedRead,
                        acquired_at: Utc::now(),
                        released_at: None,
                    })
                    .unwrap();
            }
            let result = if parent_cleanup {
                host.begin_parent_agent_deletion(&parent, &child.agent_id, child.incarnation)
                    .await
            } else {
                Ok(host
                    .begin_public_agent_deletion(&child.agent_id, false, "operator")
                    .await
                    .unwrap()
                    .1)
            };
            let job = result.unwrap();
            if !legacy {
                let id = job.deletion_id.clone();
                host.execute_deletion_job(job).await.unwrap();
                assert_eq!(
                    host.agent_identity_record(&child.agent_id).unwrap().unwrap().status,
                    AgentRegistryStatus::Deleted
                );
                let rows = settled_deletion_resources(&host, &id, child.incarnation).await;
                let expected = match case {
                    "dirty" => "dirty",
                    "shared" => "shared",
                    "foreign" => "ownership_unproven",
                    "git-refusal" => "git_failed",
                    _ => "in_use",
                };
                assert_eq!(rows.len(), 1);
                assert_eq!(rows[0].status, "retained");
                assert_eq!(rows[0].reason.as_deref(), Some(expected), "{case}");
                assert_eq!(rows[0].retryable, case != "foreign", "{case}");
                if case == "git-refusal" {
                    assert_eq!(
                        rows[0].evidence_basis.as_deref(),
                        Some("git_removal_refused_checkout_verified_intact")
                    );
                }
                assert_eq!(std::fs::read_to_string(&artifact).unwrap(), "keep");
                let saved = host.runtime_db().execution_root_entries()
                    .get(&root.execution_root_id).unwrap().unwrap().worktree.unwrap();
                assert!(!saved.authorized_agent_ids.contains(&child.agent_id));
                assert_eq!(saved.authorized_agent_ids.contains(&"peer".into()), case == "shared");
                continue;
            }
            // Simulate an operator job admitted before the policy migration.
            use_legacy_deletion_policy(&host, &job.deletion_id);
            let error = host.execute_deletion_job(job).await.unwrap_err();
            let expected = match case {
                "dirty" => "dirty_or_unknown_worktree",
                "shared" => "shared_worktree",
                "foreign" => "foreign_or_unowned_worktree",
                "git-refusal" => "git refused safe worktree removal",
                _ => "active occupancy",
            };
            assert!(error.to_string().contains(expected), "{case}: {error:#}");
            assert_eq!(
                host.runtime_db()
                    .agent_identities()
                    .latest(&child.agent_id)
                    .unwrap()
                    .unwrap()
                    .status,
                AgentRegistryStatus::Deleting
            );
            assert_eq!(std::fs::read_to_string(&artifact).unwrap(), "keep");
            let job = host
                .runtime_db()
                .agent_deletions()
                .latest_for_agent(&child.agent_id)
                .unwrap();
            if case == "git-refusal" {
                assert_eq!(
                    job.expect("retryable job should remain").status,
                    AgentDeletionStatus::RetryableFailed
                );
            } else {
                let job = job.expect("terminal job should remain");
                assert_eq!(job.status, AgentDeletionStatus::NeedsAttention);
                assert_eq!(
                    job.failure_kind,
                    Some(crate::types::AgentDeletionFailureKind::TerminalInvariant)
                );
                assert!(job.next_attempt_at.is_none());
                let resolution = host.resolve_agent_deletion(
                    &child.agent_id,
                    crate::types::AgentDeletionResolution::QuarantineWorktree {
                        execution_root_id: root.execution_root_id.clone(),
                    },
                    "fixture-operator",
                ).await;
                if case == "foreign" {
                    let (_, resumed, _) = resolution.unwrap();
                    assert_eq!(resumed.deletion_id, job.deletion_id);
                    assert_eq!(resumed.status, AgentDeletionStatus::Pending);
                    host.execute_deletion_job(resumed).await.unwrap();
                    assert_eq!(host.agent_identity_record(&child.agent_id).unwrap().unwrap().status, AgentRegistryStatus::Deleted);
                    assert!(host.runtime_db().execution_root_entries().get(&root.execution_root_id).unwrap().unwrap().removed_at.is_some());
                    assert_eq!(std::fs::read_to_string(&artifact).unwrap(), "keep");
                } else {
                    assert!(resolution.is_err(), "{case}");
                }
            }
        }
    }
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn idle_retirement_reloads_through_callback_and_blocks_old_process_start() {
    let (_home, host) = test_host();
    let (_parent, child) = completed_retained_child(&host).await;
    let old = host.try_get_loaded_runtime(&child.agent_id).await.unwrap();
    let capability = old
        .default_external_trigger(crate::types::CallbackDeliveryMode::WakeHint)
        .await
        .unwrap();
    let trigger = host
        .runtime_db()
        .external_triggers()
        .latest(&capability.external_trigger_id)
        .unwrap()
        .unwrap();
    let generation = observe_idle_candidate(&host, &child.agent_id).await;
    host.try_retire_idle_runtime(&child.agent_id, generation)
        .await
        .unwrap();
    let marker = host
        .agent_data_dir(&child.agent_id)
        .join("old-handle-started");
    let error = old
        .schedule_command_task(
            "must not start".into(),
            crate::types::CommandTaskSpec {
                cmd: format!("touch '{}'", marker.display()),
                workdir: None,
                shell: None,
                login: false,
                tty: false,
                yield_time_ms: 100,
                max_output_tokens: None,
                accepts_input: false,
                terminal_reentry: false,
            },
            AuthorityClass::RuntimeInstruction,
        )
        .await
        .unwrap_err();
    assert_eq!(
        describe_runtime_error(&error).code,
        "runtime_instance_retiring"
    );
    assert!(!marker.exists());
    let (target, descriptor) = host
        .resolve_external_trigger_record(trigger.token.as_ref().unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(target, child.agent_id);
    assert!(
        host.try_get_loaded_runtime(&child.agent_id).await.is_none(),
        "token lookup is read-only"
    );
    host.deliver_external_callback(
        &target,
        host.active_agent_identity(&target).unwrap().incarnation,
        &descriptor.external_trigger_id,
        crate::types::CallbackDeliveryPayload {
            body: None,
            content_type: None,
            correlation_id: None,
            causation_id: None,
        },
    )
    .await
    .unwrap();
    assert!(host.inner.runtimes.read().await.agents[&child.agent_id].generation > generation);
    assert_eq!(
        host.runtime_db()
            .external_triggers()
            .latest(&descriptor.external_trigger_id)
            .unwrap()
            .unwrap()
            .delivery_count,
        1
    );
    assert_eq!(
        host.runtime_db()
            .agent_identities()
            .latest(&child.agent_id)
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Active
    );
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn parent_cleanup_follows_transferred_supervision_not_lineage() {
    let (_home, host) = test_host();
    let parent = host.default_runtime().await.unwrap();
    let child = retained_cleanup_fixture(&host, "cleanup-transferred");
    let peer = AgentIdentityRecord::new(
        "new-supervisor",
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    let records = independent_creation_records(&peer, None, AgentCanonicalDurability::Persistent);
    host.runtime_db()
        .agent_identities()
        .create_with_relations(&peer, &records)
        .unwrap();
    let mut edge = host
        .runtime_db()
        .agent_canonical_relations()
        .latest(&child.agent_id)
        .unwrap()
        .unwrap()
        .supervision
        .unwrap();
    edge.supervisor_agent_id = peer.agent_id.clone();
    edge.delegated_from_task_id = None;
    edge.revision += 1;
    // The existing transfer contract also updates legacy current-owner
    // fields while keeping the creation lineage explicit.
    let mut transferred = child
        .clone()
        .with_lineage_parent_agent_id(child.parent_agent_id.clone());
    transferred.parent_agent_id = Some(peer.agent_id.clone());
    transferred.delegated_from_task_id = None;
    transferred.revision += 1;
    host.runtime_db()
        .agent_identities()
        .upsert(&transferred)
        .unwrap();
    host.runtime_db()
        .agent_canonical_relations()
        .upsert_supervision(&edge)
        .unwrap();
    // Explicit safe cleanup is decoupled from supervision (#5526): both the
    // historical lineage parent (with AgentCreation) and the transferred
    // supervisor share the same target validation and idempotent deletion job,
    // while historical lineage stays unchanged.
    let job_from_lineage_parent = host
        .begin_parent_agent_deletion(&parent, &child.agent_id, child.incarnation)
        .await
        .unwrap();
    assert_eq!(job_from_lineage_parent.mode, AgentDeletionMode::ParentCleanup);
    let (_, job, created) = host
        .runtime_db()
        .agent_deletions()
        .begin_parent_cleanup(&child.agent_id, &peer.agent_id, child.incarnation, 1)
        .unwrap();
    assert!(!created);
    assert_eq!(job.deletion_id, job_from_lineage_parent.deletion_id);
    assert_eq!(job.mode, AgentDeletionMode::ParentCleanup);
    assert_eq!(
        host.runtime_db()
            .agent_identities()
            .latest(&child.agent_id)
            .unwrap()
            .unwrap()
            .lineage_parent_agent_id,
        Some(host.config().default_agent_id.clone()),
        "lineage stays historical"
    );
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn subagent_reminder_repeated_cleanup_failure_notifies_only_changed_reason() {
    let (_home, host) = test_host();
    let parent = host.default_runtime().await.unwrap();
    let child = retained_cleanup_fixture(&host, "cleanup-repeated-failure");
    let mut job = host
        .begin_parent_agent_deletion(&parent, &child.agent_id, child.incarnation)
        .await
        .unwrap();
    job.status = AgentDeletionStatus::RetryableFailed;
    job.attempts = 3;
    job.last_error = Some("protected resource unavailable".into());
    host.runtime_db().agent_deletions().update(&job).unwrap();
    let brief = host
        .runtime_db()
        .orphan_cleanup_notice(&host.config().default_agent_id, 16)
        .unwrap()
        .unwrap();
    assert!(brief.text.contains(&child.agent_id));
    host.runtime_db()
        .acknowledge_subagent_reminder(&brief.id, Utc::now())
        .unwrap();
    job.attempts += 1;
    host.runtime_db().agent_deletions().update(&job).unwrap();
    assert!(host
        .runtime_db()
        .orphan_cleanup_notice(&host.config().default_agent_id, 16)
        .unwrap()
        .is_none());
    job.last_error = Some("different protected resource".into());
    host.runtime_db().agent_deletions().update(&job).unwrap();
    assert_ne!(
        host.runtime_db()
            .orphan_cleanup_notice(&host.config().default_agent_id, 16)
            .unwrap()
            .unwrap()
            .id,
        brief.id
    );
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn daily_reminder_gate_does_not_block_deletion_orphan_notices_or_failure_notices() {
    let (_home, host) = test_host();
    let parent = host.default_runtime().await.unwrap();
    let now = Utc::now();

    // Complete today's daily reminder round so ordinary reminder discovery is NOT due for 24h.
    let round = host
        .run_due_subagent_reminder_scan_round_at(16, now)
        .await
        .unwrap();
    assert!(round.ran);
    let one_minute_later = now + chrono::Duration::minutes(1);
    assert!(!host
        .runtime_db()
        .subagent_reminder_scan_is_due(one_minute_later)
        .unwrap());

    // 1. Deletion job still executes promptly while daily reminder gate is closed.
    let deleting_child = retained_cleanup_fixture(&host, "fast-delete-child");
    let job = host
        .begin_parent_agent_deletion(&parent, &deleting_child.agent_id, deleting_child.incarnation)
        .await
        .unwrap();
    host.execute_deletion_job(job).await.unwrap();
    assert_eq!(
        host.runtime_db()
            .agent_deletions()
            .latest_for_agent(&deleting_child.agent_id)
            .unwrap()
            .unwrap()
            .status,
        AgentDeletionStatus::Completed
    );

    // 2. Repeated parent cleanup failure still publishes an operator notice even while
    //    daily reminder scan is not due AND even if ordinary reminders are explicitly disabled.
    let failing_child = retained_cleanup_fixture(&host, "fast-failure-notice-child");
    let mut failing_job = host
        .begin_parent_agent_deletion(&parent, &failing_child.agent_id, failing_child.incarnation)
        .await
        .unwrap();
    failing_job.status = AgentDeletionStatus::RetryableFailed;
    failing_job.attempts = 3;
    failing_job.last_error = Some("persistent cleanup failure".into());
    host.runtime_db()
        .agent_deletions()
        .update(&failing_job)
        .unwrap();

    // 3. Seed an orphaned supervised child while daily gate is closed.
    let orphan_parent = AgentIdentityRecord::new(
        "deleted-supervisor",
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    let orphan_parent_rels = crate::runtime_db::agent_relations::independent_creation_records(
        &orphan_parent,
        None,
        AgentCanonicalDurability::Persistent,
    );
    host.runtime_db()
        .agent_identities()
        .create_with_relations(&orphan_parent, &orphan_parent_rels)
        .unwrap();
    let orphan_child = AgentIdentityRecord::new(
        "fast-orphan-child",
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some(orphan_parent.agent_id.clone()),
        Some("task-fast-orphan".into()),
    );
    let orphan_child_rels = supervised_creation_records(
        &orphan_child,
        &orphan_parent.agent_id,
        "task-fast-orphan",
        None,
    );
    host.runtime_db()
        .agent_identities()
        .create_with_relations(&orphan_child, &orphan_child_rels)
        .unwrap();
    let mut orphan_child_state = AgentState::new(&orphan_child.agent_id);
    orphan_child_state.status = AgentStatus::AwakeIdle;
    host.runtime_db()
        .agent_states()
        .upsert_for_fixture(&orphan_child_state)
        .unwrap();
    let mut dead_parent = orphan_parent;
    dead_parent.status = AgentRegistryStatus::Deleted;
    host.runtime_db()
        .agent_identities()
        .upsert(&dead_parent)
        .unwrap();

    // Reopen host with `reminders_enabled = false` to prove operator notices still run
    // immediately while ordinary parent reminders are disabled and daily gate is closed.
    let mut disabled_config = host.config().as_ref().clone();
    disabled_config.stored_config.runtime.reclamation.reminders_enabled = Some(false);
    host.shutdown().await.unwrap();
    let host = RuntimeHost::new_with_provider(disabled_config, Arc::new(StubProvider::new("done")))
        .unwrap();

    let orphan_scan = host
        .runtime_db()
        .scan_orphaned_subagent_supervisions(None, 16, one_minute_later)
        .unwrap();
    assert_eq!(orphan_scan.observed, 1);
    assert_eq!(orphan_scan.changed, 1);
    host.process_subagent_reminder_batch_at(None, one_minute_later)
        .await
        .unwrap();
    let operator_briefs = host
        .runtime_db()
        .evidence()
        .recent_briefs(&host.config().default_agent_id, 16)
        .unwrap();
    assert!(
        operator_briefs
            .iter()
            .any(|b| b.text.contains("fast-failure-notice-child")),
        "repeated cleanup failure notice must not be blocked by daily gate or reminders_enabled=false"
    );
    assert!(
        operator_briefs
            .iter()
            .any(|b| b.text.contains("fast-orphan-child")),
        "orphan supervision notice must not be blocked by daily gate or reminders_enabled=false"
    );

    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn idle_grace_seconds_is_decoupled_from_seven_day_reminder_threshold_and_never_auto_deletes()
{
    let (_home, host) = test_host();
    let _parent = host.default_runtime().await.unwrap();
    let child = retained_cleanup_fixture(&host, "decoupled-grace-child");
    assert_eq!(
        host.config()
            .stored_config
            .runtime
            .reclamation
            .idle_retirement_enabled
            .unwrap_or(false),
        false,
        "idle instance retirement must stay disabled by default"
    );

    // Setting a tiny idle_grace_seconds (5s) must NOT lower the 7-day reminder threshold.
    let mut short_grace = host.config().as_ref().clone();
    short_grace.stored_config.runtime.reclamation.idle_grace_seconds = Some(5);
    host.shutdown().await.unwrap();
    let host =
        RuntimeHost::new_with_provider(short_grace, Arc::new(StubProvider::new("done"))).unwrap();

    let now = Utc::now();
    host.run_due_subagent_reminder_scan_round_at(16, now)
        .await
        .unwrap();
    host.run_due_subagent_reminder_scan_round_at(16, now + chrono::Duration::days(1))
        .await
        .unwrap();
    assert!(
        host.runtime_db()
            .pending_subagent_reminders(None, 16)
            .unwrap()
            .is_empty(),
        "short idle_grace_seconds must not trigger reminders before 7 days"
    );

    // Setting a huge idle_grace_seconds (30 days) must NOT delay the 7-day reminder threshold.
    let mut long_grace = host.config().as_ref().clone();
    long_grace.stored_config.runtime.reclamation.idle_grace_seconds = Some(30 * 86_400);
    host.shutdown().await.unwrap();
    let host =
        RuntimeHost::new_with_provider(long_grace, Arc::new(StubProvider::new("done"))).unwrap();

    let day7 = now + chrono::Duration::days(7);
    let round7 = host
        .run_due_subagent_reminder_scan_round_at(16, day7)
        .await
        .unwrap();
    assert_eq!(round7.staged_outbox, 1);
    host.process_subagent_reminder_batch_at(None, day7)
        .await
        .unwrap();
    assert!(
        host.runtime_db()
            .pending_subagent_reminders(None, 16)
            .unwrap()
            .is_empty(),
        "staged reminder should be delivered into parent queue at day 7"
    );
    assert!(
        host.runtime_db()
            .agent_deletions()
            .latest_for_agent(&child.agent_id)
            .unwrap()
            .is_none(),
        "reminders must never trigger automatic deletion"
    );
    host.shutdown().await.unwrap();
}
