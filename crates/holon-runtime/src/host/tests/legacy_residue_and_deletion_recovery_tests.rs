#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn legacy_residue_scanner_deletes_terminal_one_shot_child_and_cleans_three_layers() {
    let (_home, host) = test_host();
    let parent_id = host.config().default_agent_id.clone();
    let child_id = "legacy-terminal-one-shot";
    let mut task = test_child_supervision_task(&parent_id, "task-legacy-terminal-one-shot");
    task.status = TaskStatus::Completed;
    task.detail = Some(serde_json::json!({ "child_agent_id": child_id }));
    host.runtime_db().tasks().upsert(&task).unwrap();

    let child = AgentIdentityRecord::new(
        child_id,
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some(parent_id.clone()),
        Some(task.id.clone()),
    )
    .with_lineage_parent_agent_id(Some(parent_id.clone()));
    let relations =
        supervised_creation_records(&child, &parent_id, &task.id, task.effective_work_item_id());
    host.runtime_db()
        .agent_identities()
        .create_with_relations(&child, &relations)
        .unwrap();
    fs::create_dir_all(host.agent_data_dir(child_id)).unwrap();
    host.runtime_db()
        .runtime_index_outbox()
        .append_changes(&[crate::runtime_db::RuntimeIndexChange {
            agent_id: child_id.into(),
            source_kind: "brief".into(),
            source_id: "legacy-source".into(),
            source_ref: "brief:legacy-source".into(),
            operation: crate::runtime_db::RuntimeIndexOperation::Upsert,
            source_updated_at: Some(Utc::now()),
            reason: "legacy_residue_test".into(),
        }])
        .unwrap();
    let default_storage = host.agent_storage(&parent_id).unwrap();
    crate::memory::rebuild_memory_index(&default_storage, None).unwrap();
    let index_path = crate::memory::index::memory_index_path(&default_storage);
    let index = rusqlite::Connection::open(index_path).unwrap();
    index
        .execute(
            "INSERT INTO memory_index_source_state (
                   document_key, source_ref, agent_id, source_kind, source_id,
                   source_updated_at, content_hash, indexed_at,
                   index_schema_version, projection_version
                 ) VALUES (?1, ?2, ?3, 'brief', 'legacy-source', NULL, NULL, ?4, 1, 1)",
            rusqlite::params![
                format!("{child_id}:brief:legacy-source"),
                "brief:legacy-source",
                child_id,
                Utc::now().to_rfc3339(),
            ],
        )
        .unwrap();
    drop(index);

    let outcome = host.scan_legacy_deletion_residue_batch().await.unwrap();
    assert_eq!(outcome.created, 1);
    let job = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(child_id)
        .unwrap()
        .expect("scanner should create deletion job");
    assert_eq!(job.mode, AgentDeletionMode::Delete);
    host.execute_deletion_job(job).await.unwrap();

    assert_eq!(
        host.runtime_db()
            .agent_identities()
            .latest(child_id)
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Deleted
    );
    assert_eq!(
        host.runtime_db()
            .agent_canonical_relations()
            .latest(child_id)
            .unwrap()
            .unwrap()
            .supervision
            .unwrap()
            .state,
        crate::types::AgentSupervisionState::Closed
    );
    assert!(!host.agent_data_dir(child_id).exists());
    assert_eq!(
        host.runtime_db()
            .runtime_index_outbox()
            .pending_count_for_agent(child_id, 0)
            .unwrap(),
        0
    );
    let index =
        rusqlite::Connection::open(crate::memory::index::memory_index_path(&default_storage))
            .unwrap();
    let source_count: i64 = index
        .query_row(
            "SELECT COUNT(*) FROM memory_index_source_state WHERE agent_id = ?1",
            [child_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(source_count, 0);
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn legacy_residue_scanner_preserves_reusable_actor_invocation_child() {
    let (_home, host) = test_host();
    let parent_id = host.config().default_agent_id.clone();
    let child_id = "reusable-actor-invocation-child";
    let mut task = test_child_supervision_task(&parent_id, "task-reusable-actor-invocation");
    task.kind = crate::types::TaskKind::ActorInvocation;
    task.status = TaskStatus::Completed;
    task.detail = Some(serde_json::json!({ "child_agent_id": child_id }));
    task.recovery = Some(TaskRecoverySpec::AgentInvocation {
        summary: "reusable child".into(),
        prompt: "continue later".into(),
        authority_class: AuthorityClass::RuntimeInstruction,
        target_agent_id: Some(child_id.into()),
        created_new_subagent: true,
        workspace_mode: ChildAgentWorkspaceMode::Inherit,
        lifecycle_disposition: AgentLifecycleDisposition::Retain,
    });
    host.runtime_db().tasks().upsert(&task).unwrap();
    let child = AgentIdentityRecord::new(
        child_id,
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some(parent_id.clone()),
        Some(task.id.clone()),
    )
    .with_lineage_parent_agent_id(Some(parent_id.clone()));
    let relations =
        supervised_creation_records(&child, &parent_id, &task.id, task.effective_work_item_id());
    host.runtime_db()
        .agent_identities()
        .create_with_relations(&child, &relations)
        .unwrap();

    let outcome = host.scan_legacy_deletion_residue_batch().await.unwrap();
    assert_eq!(outcome.created, 0);
    assert!(host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(child_id)
        .unwrap()
        .is_none());
    assert_eq!(
        host.runtime_db()
            .agent_identities()
            .latest(child_id)
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Active
    );
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn legacy_residue_scanner_bounds_batches_and_reaches_all_deleted_residue() {
    let (_home, host) = test_host();
    for index in 0..35 {
        let mut identity = AgentIdentityRecord::new(
            format!("legacy-deleted-{index:02}"),
            AgentKind::Child,
            AgentVisibility::Private,
            AgentOwnership::ParentSupervised,
            AgentProfilePreset::PrivateChild,
            Some(host.config().default_agent_id.clone()),
            Some(format!("task-legacy-deleted-{index:02}")),
        );
        identity.status = AgentRegistryStatus::Deleted;
        identity.deleted_at = Some(identity.updated_at);
        host.runtime_db()
            .agent_identities()
            .upsert(&identity)
            .unwrap();
    }

    let mut total_created = 0;
    let mut batches = 0;
    loop {
        let outcome = host.scan_legacy_deletion_residue_batch().await.unwrap();
        assert!(outcome.scanned <= crate::deletion::LEGACY_DELETION_REPAIR_BATCH_LIMIT);
        total_created += outcome.created;
        batches += 1;
        if outcome.cursor.is_none() {
            break;
        }
    }
    assert!(batches >= 3);
    assert_eq!(total_created, 35);
    for index in 0..35 {
        let job = host
            .runtime_db()
            .agent_deletions()
            .latest_for_agent(&format!("legacy-deleted-{index:02}"))
            .unwrap()
            .expect("each residue should receive a repair job");
        assert_eq!(job.mode, AgentDeletionMode::CleanupRepair);
        assert_eq!(job.status, AgentDeletionStatus::Pending);
    }
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn legacy_residue_scanner_retries_failed_batch_after_restart_without_duplicates() {
    let (_home, host) = test_host();
    let config = host.config().as_ref().clone();
    let mut first = AgentIdentityRecord::new(
        "legacy-retry-00",
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some(host.config().default_agent_id.clone()),
        Some("task-legacy-retry-00".into()),
    );
    first.status = AgentRegistryStatus::Deleted;
    first.deleted_at = Some(first.updated_at);
    host.runtime_db().agent_identities().upsert(&first).unwrap();

    let mut second = AgentIdentityRecord::new(
        "legacy-retry-01",
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some(host.config().default_agent_id.clone()),
        Some("task-legacy-retry-01".into()),
    );
    second.status = AgentRegistryStatus::Deleted;
    second.deleted_at = Some(second.updated_at);
    host.runtime_db()
        .agent_identities()
        .upsert(&second)
        .unwrap();
    let (_, second_job, created) = host
        .runtime_db()
        .agent_deletions()
        .begin(
            &second.agent_id,
            second.revision,
            "legacy-retry-test",
            false,
        )
        .unwrap();
    assert!(created);

    let connection = host.runtime_db().connection().unwrap();
    let second_payload: String = connection
        .query_row(
            "SELECT payload_json FROM agent_deletion_jobs WHERE agent_id = ?1",
            [&second.agent_id],
            |row| row.get(0),
        )
        .unwrap();
    connection
        .execute(
            "UPDATE agent_deletion_jobs SET payload_json = '{' WHERE agent_id = ?1",
            [&second.agent_id],
        )
        .unwrap();

    let error = host
        .scan_legacy_deletion_residue_batch()
        .await
        .expect_err("malformed later job must fail the batch");
    assert!(error.chain().any(|cause| {
        cause
            .to_string()
            .contains("decoding agent deletion job payload")
    }));
    let first_job = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(&first.agent_id)
        .unwrap()
        .expect("the first residue side effect should persist");
    assert_eq!(first_job.mode, AgentDeletionMode::CleanupRepair);

    connection
        .execute(
            "UPDATE agent_deletion_jobs SET payload_json = ?1 WHERE agent_id = ?2",
            rusqlite::params![second_payload, second.agent_id],
        )
        .unwrap();
    drop(connection);
    drop(host);

    let restarted =
        RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done"))).unwrap();
    let retried = restarted
        .runtime_db()
        .agent_identities()
        .next_legacy_deletion_scan_batch(crate::deletion::LEGACY_DELETION_REPAIR_BATCH_LIMIT)
        .unwrap();
    assert!(retried
        .identities
        .iter()
        .any(|identity| identity.agent_id == first.agent_id));
    assert!(retried
        .identities
        .iter()
        .any(|identity| identity.agent_id == second.agent_id));

    let outcome = restarted
        .scan_legacy_deletion_residue_batch()
        .await
        .unwrap();
    assert_eq!(outcome.created, 0);
    assert_eq!(
        restarted
            .runtime_db()
            .agent_deletions()
            .latest_for_agent(&first.agent_id)
            .unwrap()
            .expect("first repair job")
            .deletion_id,
        first_job.deletion_id
    );
    assert_eq!(
        restarted
            .runtime_db()
            .agent_deletions()
            .latest_for_agent(&second.agent_id)
            .unwrap()
            .expect("second repair job")
            .deletion_id,
        second_job.deletion_id
    );
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn legacy_residue_scanner_persists_verified_and_admitted_entries_before_corrupted_later_job()
{
    let (_home, host) = test_host();
    let config = host.config().as_ref().clone();

    // 1. Cleanly completed marker-less agent before the corrupted row:
    //    batch verification should still persist `residue_verified_at`.
    let clean_id = "legacy-batch-00";
    let clean = AgentIdentityRecord::new(
        clean_id,
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    host.append_agent_identity(&clean).unwrap();
    host.runtime_db().agent_identities().upsert(&clean).unwrap();
    let (_, clean_job, _) = host
        .begin_public_agent_deletion(clean_id, false, "operator")
        .await
        .unwrap();
    host.execute_deletion_job(clean_job).await.unwrap();
    assert!(host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(clean_id)
        .unwrap()
        .unwrap()
        .residue_verified_at
        .is_none());

    // 2. Deleted agent with no deletion job before the corrupted row:
    //    CleanupRepair admission must persist before the corrupted row fails.
    let mut missing_job_agent = AgentIdentityRecord::new(
        "legacy-batch-01",
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some(host.config().default_agent_id.clone()),
        Some("task-legacy-batch-01".into()),
    );
    missing_job_agent.status = AgentRegistryStatus::Deleted;
    missing_job_agent.deleted_at = Some(missing_job_agent.updated_at);
    host.runtime_db()
        .agent_identities()
        .upsert(&missing_job_agent)
        .unwrap();

    // 3. Corrupted later job in the same scan batch.
    let mut corrupted = AgentIdentityRecord::new(
        "legacy-batch-02",
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some(host.config().default_agent_id.clone()),
        Some("task-legacy-batch-02".into()),
    );
    corrupted.status = AgentRegistryStatus::Deleted;
    corrupted.deleted_at = Some(corrupted.updated_at);
    host.runtime_db()
        .agent_identities()
        .upsert(&corrupted)
        .unwrap();
    let (_, corrupted_job, created) = host
        .runtime_db()
        .agent_deletions()
        .begin(
            &corrupted.agent_id,
            corrupted.revision,
            "legacy-batch-test",
            false,
        )
        .unwrap();
    assert!(created);

    let connection = host.runtime_db().connection().unwrap();
    let saved_payload: String = connection
        .query_row(
            "SELECT payload_json FROM agent_deletion_jobs WHERE agent_id = ?1",
            [&corrupted.agent_id],
            |row| row.get(0),
        )
        .unwrap();
    connection
        .execute(
            "UPDATE agent_deletion_jobs SET payload_json = '{' WHERE agent_id = ?1",
            [&corrupted.agent_id],
        )
        .unwrap();

    let error = host
        .scan_legacy_deletion_residue_batch()
        .await
        .expect_err("corrupted later job must fail the batch");
    assert!(error.chain().any(|cause| {
        cause
            .to_string()
            .contains("decoding agent deletion job payload")
    }));

    assert!(
        host.runtime_db()
            .agent_deletions()
            .latest_for_agent(clean_id)
            .unwrap()
            .unwrap()
            .residue_verified_at
            .is_some(),
        "prior clean completed job must retain its verified marker"
    );
    let admitted = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(&missing_job_agent.agent_id)
        .unwrap()
        .expect("prior missing-job agent must persist CleanupRepair before later decode failure");
    assert_eq!(admitted.mode, AgentDeletionMode::CleanupRepair);

    connection
        .execute(
            "UPDATE agent_deletion_jobs SET payload_json = ?1 WHERE agent_id = ?2",
            rusqlite::params![saved_payload, corrupted.agent_id],
        )
        .unwrap();
    drop(connection);
    drop(host);

    let restarted =
        RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done"))).unwrap();
    let outcome = restarted
        .scan_legacy_deletion_residue_batch()
        .await
        .unwrap();
    assert_eq!(outcome.created, 0);
    assert_eq!(
        restarted
            .runtime_db()
            .agent_deletions()
            .latest_for_agent(&missing_job_agent.agent_id)
            .unwrap()
            .unwrap()
            .deletion_id,
        admitted.deletion_id
    );
    assert_eq!(
        restarted
            .runtime_db()
            .agent_deletions()
            .latest_for_agent(&corrupted.agent_id)
            .unwrap()
            .unwrap()
            .deletion_id,
        corrupted_job.deletion_id
    );
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn legacy_residue_scanner_diagnoses_missing_relations_without_deleting() {
    let (_home, host) = test_host();
    let parent_id = host.config().default_agent_id.clone();
    let child = AgentIdentityRecord::new(
        "legacy-ambiguous-child",
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some(parent_id),
        Some("task-legacy-ambiguous".into()),
    );
    host.runtime_db().agent_identities().upsert(&child).unwrap();

    let first = host.scan_legacy_deletion_residue_batch().await.unwrap();
    assert_eq!(first.ambiguous, 1);
    assert!(host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(&child.agent_id)
        .unwrap()
        .is_none());
    assert_eq!(
        host.runtime_db()
            .agent_identities()
            .latest(&child.agent_id)
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Active
    );

    host.scan_legacy_deletion_residue_batch().await.unwrap();
    let repeated = host.scan_legacy_deletion_residue_batch().await.unwrap();
    assert_eq!(repeated.ambiguous, 0);
    let diagnostics: i64 = host
        .runtime_db()
        .connection()
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM audit_events
                 WHERE agent_id = ?1 AND kind = 'legacy_deletion_repair_ambiguous'",
            [&child.agent_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(diagnostics, 1);
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn deletion_coordinator_terminalizes_open_work_items() {
    let (_home, host) = test_host();
    let agent = AgentIdentityRecord::new(
        "delete-work",
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    host.append_agent_identity(&agent).unwrap();
    host.runtime_db().agent_identities().upsert(&agent).unwrap();
    let mut work_item = WorkItemRecord::new("delete-work", "unfinished work", WorkItemState::Open);
    work_item.blocked_by = Some("operator input".into());
    host.runtime_db()
        .work_items()
        .insert_new(&work_item)
        .unwrap();

    let now = Utc::now();
    let terminal = crate::types::TurnTerminalRecord {
        turn_id: "turn-settled-delete-work".into(),
        turn_index: 1,
        kind: crate::types::TurnTerminalKind::Completed,
        reason: None,
        last_assistant_message: None,
        no_brief_reason: None,
        checkpoint: None,
        completed_at: now,
        duration_ms: 1,
    };
    let mut turn = crate::types::TurnRecord::new("delete-work", "turn-settled-delete-work", 1);
    turn.current_work_item_id = Some(work_item.id.clone());
    turn.terminal = Some(crate::types::TurnTerminalSummary::from_terminal(&terminal));
    host.runtime_db()
        .transaction(|tx| {
            crate::runtime_db::repositories::upsert_turn_record_tx(tx, &turn).map(|_| ())
        })
        .unwrap();

    let mut state = AgentState::new("delete-work");
    state.turn_index = 1;
    state.current_turn_id = Some(terminal.turn_id.clone());
    state.last_turn_terminal = Some(terminal);
    state.current_work_item_id = Some(work_item.id.clone());
    state.current_turn_work_item_id = Some(work_item.id.clone());
    host.runtime_db()
        .agent_states()
        .upsert_for_fixture(&state)
        .unwrap();

    let (_, job, _) = host
        .begin_public_agent_deletion_with_archive("delete-work", false, "operator", true)
        .await
        .unwrap();
    pause_deletion_before_private_purge(&host, job).await;

    let completed = host
        .runtime_db()
        .work_items()
        .latest(&work_item.id)
        .unwrap()
        .unwrap();
    assert_eq!(completed.state, WorkItemState::Completed);
    assert_eq!(completed.blocked_by, None);
    assert_eq!(
        completed.result_summary.as_deref(),
        Some("Agent deleted before work completed")
    );
    let state = host
        .runtime_db()
        .agent_states()
        .latest("delete-work")
        .unwrap()
        .unwrap();
    assert_eq!(state.current_work_item_id, None);
    assert_eq!(state.current_turn_work_item_id, None);
    resume_deletion_after_archive_failure(&host, "delete-work").await;
    assert!(host
        .runtime_db()
        .work_items()
        .latest(&work_item.id)
        .unwrap()
        .is_none());
    assert!(host
        .runtime_db()
        .agent_states()
        .latest("delete-work")
        .unwrap()
        .is_none());
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn deletion_coordinator_reentry_retires_canonical_work_and_attempts() {
    use crate::domain::execution_protocol::{WorkItemExecutionRecord, WorkItemExecutionState};
    use crate::types::{
        CompletionReportRequirement, CompletionReportState, WorkItemCompletionIntent,
        WorkItemContinuationFrame,
    };
    let (_home, host) = test_host();
    let agent_id = "delete-canonical-work";
    host.create_named_agent(agent_id, None).await.unwrap();
    host.unload_runtime(agent_id).await;
    let (focused_id, attempt_id) = seed_startup_consumed_result_attempt(&host, agent_id);
    let mut completing = WorkItemRecord::new(
        agent_id,
        "interrupted completion",
        WorkItemState::Completing,
    );
    let now = Utc::now();
    completing.completion_intent = Some(WorkItemCompletionIntent {
        work_item_id: completing.id.clone(),
        source_activation_id: None,
        source_message_id: None,
        source_turn_id: None,
        expected_work_revision: 1,
        report_requirement: CompletionReportRequirement::Required,
        report_state: CompletionReportState::Pending,
        result_brief_id: None,
        created_at: now,
        updated_at: now,
    });
    let open = WorkItemRecord::new(agent_id, "queued work", WorkItemState::Open);
    for work in [&completing, &open] {
        host.runtime_db().work_items().insert_new(work).unwrap();
    }
    let frame = WorkItemContinuationFrame::new_on_completed(
        agent_id,
        focused_id.clone(),
        open.id.clone(),
        None,
    );
    host.runtime_db()
        .work_item_continuations()
        .upsert(&frame)
        .unwrap();
    let mut execution = host
        .runtime_db()
        .transitions()
        .load_execution_protocol_state_if_initialized(agent_id)
        .unwrap()
        .unwrap();
    for work in [&completing, &open] {
        execution.work_items.insert(
            work.id.clone(),
            WorkItemExecutionRecord {
                source_revision: work.revision,
                state: WorkItemExecutionState::Runnable {
                    generation: 1,
                    recovery_ref: None,
                },
            },
        );
    }
    host.runtime_db()
        .transaction(|tx| crate::runtime_db::transitions::persist_state_tx(tx, &execution))
        .unwrap();
    let (_, mut job, _) = host
        .begin_public_agent_deletion_with_archive(agent_id, false, "operator", true)
        .await
        .unwrap();
    // Reenter at Scheduler after a crash; Fence/unload alone did not settle
    // the persisted execution attempt.
    job.status = AgentDeletionStatus::Running;
    job.phase = AgentDeletionPhase::Scheduler;
    host.runtime_db().agent_deletions().update(&job).unwrap();
    assert_eq!(
        host.runtime_db()
            .agent_deletions()
            .recover_running_jobs(Utc::now())
            .unwrap(),
        1
    );
    pause_deletion_before_private_purge(&host, job.clone()).await;
    assert_eq!(
        host.agent_identity_record(agent_id)
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Deleting
    );
    let records = host
        .runtime_db()
        .work_items()
        .latest_for_agent(agent_id, 10)
        .unwrap();
    assert_eq!(records.len(), 3);
    for work in &records {
        assert_eq!(work.state, WorkItemState::Completed);
        assert!(work.result_brief_id.is_some());
        assert_eq!(
            work.completion_intent.as_ref().unwrap().report_state,
            CompletionReportState::Bound
        );
    }
    let retired = host
        .runtime_db()
        .transitions()
        .load_execution_protocol_state_if_initialized(agent_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        retired.attempts[&attempt_id].state,
        ExecutionAttemptState::Interrupted
    );
    assert_eq!(retired.outcomes.len(), 1);
    for work in &records {
        assert_eq!(retired.work_items[&work.id].source_revision, work.revision);
        assert!(matches!(&retired.work_items[&work.id].state,
                WorkItemExecutionState::Terminal { completion, .. }
                    if Some(completion) == work.result_brief_id.as_ref()));
    }
    assert!(host
        .runtime_db()
        .work_item_continuations()
        .active_for_agent(agent_id)
        .unwrap()
        .is_empty());
    let state = host
        .runtime_db()
        .agent_states()
        .latest(agent_id)
        .unwrap()
        .unwrap();
    assert!(state.current_work_item_id.is_none());
    assert!(state.current_turn_work_item_id.is_none());
    assert!(state.current_execution_binding.is_none());
    let audits = host
        .runtime_db()
        .audit_events()
        .recent(Some(agent_id), 100)
        .unwrap();
    // A replay before the retry deadline cannot duplicate terminalization.
    host.execute_deletion_job(job).await.unwrap();
    assert_eq!(
        host.runtime_db()
            .work_items()
            .latest_for_agent(agent_id, 10)
            .unwrap(),
        records
    );
    assert_eq!(
        host.runtime_db()
            .transitions()
            .load_execution_protocol_state_if_initialized(agent_id)
            .unwrap(),
        Some(retired)
    );
    assert_eq!(
        host.runtime_db()
            .audit_events()
            .recent(Some(agent_id), 100)
            .unwrap(),
        audits
    );
    resume_deletion_after_archive_failure(&host, agent_id).await;
    assert!(host
        .runtime_db()
        .work_items()
        .latest_for_agent(agent_id, 10)
        .unwrap()
        .is_empty());
    assert!(host
        .runtime_db()
        .transitions()
        .load_execution_protocol_state_if_initialized(agent_id)
        .unwrap()
        .is_none());
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn parent_cleanup_retires_work_without_reopening_admission_or_inventing_legacy_briefs() {
    use crate::domain::execution_protocol::{
        ExecutionProtocolState, WorkItemExecutionRecord, WorkItemExecutionState,
    };
    for with_open in [true, false] {
        let (_home, host) = test_host();
        let parent = host.default_runtime().await.unwrap();
        let child = retained_cleanup_fixture(&host, "cleanup-focused-work");
        let agent_id = &child.agent_id;
        let mut execution = ExecutionProtocolState::empty(agent_id);
        let open = WorkItemRecord::new(agent_id, "retained work", WorkItemState::Open);
        if with_open {
            host.runtime_db().work_items().insert_new(&open).unwrap();
            let mut state = AgentState::new(agent_id);
            state.status = AgentStatus::AwakeIdle;
            state.current_work_item_id = Some(open.id.clone());
            host.runtime_db()
                .agent_states()
                .upsert_for_fixture(&state)
                .unwrap();
            execution.work_items.insert(
                open.id.clone(),
                WorkItemExecutionRecord {
                    source_revision: open.revision,
                    state: WorkItemExecutionState::Runnable {
                        generation: 1,
                        recovery_ref: None,
                    },
                },
            );
        }
        let mut legacy = Vec::new();
        for terminal in [true, false] {
            let work = WorkItemRecord::new(agent_id, "legacy completed", WorkItemState::Completed);
            execution.work_items.insert(
                work.id.clone(),
                WorkItemExecutionRecord {
                    source_revision: work.revision,
                    state: if terminal {
                        WorkItemExecutionState::Terminal {
                            generation: 1,
                            completion: "legacy_completion".into(),
                        }
                    } else {
                        WorkItemExecutionState::Runnable {
                            generation: 1,
                            recovery_ref: None,
                        }
                    },
                },
            );
            legacy.push(work);
        }
        for work in &legacy {
            host.runtime_db().work_items().insert_new(work).unwrap();
        }
        host.runtime_db()
            .transaction(|tx| crate::runtime_db::transitions::persist_state_tx(tx, &execution))
            .unwrap();
        let job = host
            .begin_parent_agent_deletion(&parent, agent_id, child.incarnation)
            .await
            .unwrap();
        assert!(host
            .runtime_db()
            .transaction(|tx| { crate::runtime_db::transitions::persist_state_tx(tx, &execution) })
            .unwrap_err()
            .to_string()
            .contains("cleanup_fenced"));
        pause_deletion_before_private_purge(&host, job).await;
        assert_eq!(
            host.agent_identity_record(agent_id)
                .unwrap()
                .unwrap()
                .status,
            AgentRegistryStatus::Deleting
        );
        let retired = host
            .runtime_db()
            .transitions()
            .load_execution_protocol_state_if_initialized(agent_id)
            .unwrap()
            .unwrap();
        assert!(retired
            .work_items
            .values()
            .all(|record| !matches!(record.state, WorkItemExecutionState::Runnable { .. })));
        assert_eq!(
            retired.work_items[&legacy[0].id],
            execution.work_items[&legacy[0].id]
        );
        for work in &legacy {
            assert_eq!(
                host.runtime_db().work_items().latest(&work.id).unwrap(),
                Some(work.clone())
            );
        }
        assert!(host
            .runtime_db()
            .transaction(|tx| { crate::runtime_db::transitions::persist_state_tx(tx, &retired) })
            .unwrap_err()
            .to_string()
            .contains("cleanup_fenced"));
        resume_deletion_after_archive_failure(&host, agent_id).await;
        assert!(host
            .runtime_db()
            .transitions()
            .load_execution_protocol_state_if_initialized(agent_id)
            .unwrap()
            .is_none());
        for work in legacy {
            assert!(host
                .runtime_db()
                .work_items()
                .latest(&work.id)
                .unwrap()
                .is_none());
        }
        host.shutdown().await.unwrap();
    }
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn deletion_coordinator_resumes_from_persisted_phase() {
    let (_home, host) = test_host();

    // Create a public self-owned agent.
    let agent = AgentIdentityRecord::new(
        "resume-me",
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    host.append_agent_identity(&agent).unwrap();
    host.runtime_db().agent_identities().upsert(&agent).unwrap();

    // Begin deletion.
    let (_, job, _) = host
        .begin_public_agent_deletion("resume-me", false, "operator")
        .await
        .unwrap();

    // Simulate a crash after Quiesce by manually advancing the job phase.
    let mut advanced_job = job.clone();
    advanced_job.status = AgentDeletionStatus::Running;
    advanced_job.phase = AgentDeletionPhase::Ingress;
    advanced_job.updated_at = Utc::now();
    host.runtime_db()
        .agent_deletions()
        .update(&advanced_job)
        .unwrap();

    // Startup recovery makes the persisted ownerless Running job due.
    let recovery_at = Utc::now();
    assert_eq!(
        host.runtime_db()
            .agent_deletions()
            .recover_running_jobs(recovery_at)
            .unwrap(),
        1
    );
    let recovered_job = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent("resume-me")
        .unwrap()
        .expect("recovered job should exist");
    assert_eq!(recovered_job.status, AgentDeletionStatus::RetryableFailed);
    assert_eq!(recovered_job.phase, AgentDeletionPhase::Ingress);
    assert_eq!(recovered_job.next_attempt_at, Some(recovery_at));

    // Execute should resume from Ingress after recovery.
    host.execute_deletion_job(recovered_job).await.unwrap();

    // Verify completion.
    let final_job = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent("resume-me")
        .unwrap()
        .expect("job should exist");
    assert_eq!(final_job.status, AgentDeletionStatus::Completed);
    assert_eq!(
        host.agent_identity_record("resume-me")
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Deleted
    );
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn deletion_cascade_supervised_children_respects_canonical_supervision_and_attachment() {
    let (_home, host) = test_host();
    let parent_id = "cascade-parent";

    // Create parent agent with canonical independent relations.
    let parent = AgentIdentityRecord::new(
        parent_id,
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    host.runtime_db()
        .agent_identities()
        .create_with_relations(
            &parent,
            &crate::runtime_db::agent_relations::independent_creation_records(
                &parent,
                None,
                crate::types::AgentCanonicalDurability::Persistent,
            ),
        )
        .unwrap();
    host.cache_agent_identity(&parent).unwrap();

    // 1. Canonical active supervised child -> MUST be cascaded.
    let active_child = AgentIdentityRecord::new(
        "cascade-active-child",
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some(parent_id.to_string()),
        Some("task-active".to_string()),
    );
    host.runtime_db()
        .agent_identities()
        .create_with_relations(
            &active_child,
            &supervised_creation_records(&active_child, parent_id, "task-active", None),
        )
        .unwrap();
    host.cache_agent_identity(&active_child).unwrap();

    // 2. Canonical CleanupRequired supervised child (already Deleted identity,
    //    unresolved cleanup) -> MUST be cascaded with CleanupRepair.
    let mut cleanup_child = AgentIdentityRecord::new(
        "cascade-cleanup-child",
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some(parent_id.to_string()),
        Some("task-cleanup".to_string()),
    );
    cleanup_child.status = AgentRegistryStatus::Deleted;
    cleanup_child.deleted_at = Some(cleanup_child.updated_at);
    let mut cleanup_relations =
        supervised_creation_records(&cleanup_child, parent_id, "task-cleanup", None);
    cleanup_relations.supervision.as_mut().unwrap().state = AgentSupervisionState::CleanupRequired;
    host.runtime_db()
        .agent_identities()
        .create_with_relations(&cleanup_child, &cleanup_relations)
        .unwrap();
    host.cache_agent_identity(&cleanup_child).unwrap();

    // 3. Canonical Closed supervision child -> MUST NOT be cascaded.
    let closed_child = AgentIdentityRecord::new(
        "cascade-closed-child",
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some(parent_id.to_string()),
        Some("task-closed".to_string()),
    );
    let mut closed_relations =
        supervised_creation_records(&closed_child, parent_id, "task-closed", None);
    closed_relations.supervision.as_mut().unwrap().state = AgentSupervisionState::Closed;
    host.runtime_db()
        .agent_identities()
        .create_with_relations(&closed_child, &closed_relations)
        .unwrap();
    host.cache_agent_identity(&closed_child).unwrap();

    // 4. Independent agent with Lineage to parent (even with legacy Private
    //    visibility and parent_agent_id set) -> MUST NEVER be cascaded (#5183).
    let independent_lineage = AgentIdentityRecord::new(
        "cascade-independent-lineage",
        AgentKind::Named,
        AgentVisibility::Private,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        Some(parent_id.to_string()),
        None,
    )
    .with_lineage_parent_agent_id(Some(parent_id.to_string()));
    host.runtime_db()
        .agent_identities()
        .create_with_relations(
            &independent_lineage,
            &crate::runtime_db::agent_relations::independent_creation_records(
                &independent_lineage,
                Some(parent_id),
                crate::types::AgentCanonicalDurability::Persistent,
            ),
        )
        .unwrap();
    host.cache_agent_identity(&independent_lineage).unwrap();

    // 5. Pure pre-migration legacy ParentSupervised child without canonical
    //    rows or task evidence -> still cascaded safely.
    let legacy_child = AgentIdentityRecord::new(
        "cascade-legacy-child",
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some(parent_id.to_string()),
        Some("task-legacy-missing".to_string()),
    );
    host.append_agent_identity(&legacy_child).unwrap();
    host.runtime_db()
        .agent_identities()
        .upsert(&legacy_child)
        .unwrap();

    // Begin deletion with cascade.
    let (_, job, _) = host
        .begin_public_agent_deletion(parent_id, true, "operator")
        .await
        .unwrap();
    assert!(job.cascade_supervised_children);

    match host.execute_deletion_job(job).await {
        Ok(_) => {}
        Err(e) => panic!("deletion failed: {e:#}"),
    }

    // Parent, active supervised child, and legacy supervised child are Deleted.
    for deleted_id in [parent_id, "cascade-active-child", "cascade-legacy-child"] {
        assert_eq!(
            host.agent_identity_record(deleted_id)
                .unwrap()
                .unwrap()
                .status,
            AgentRegistryStatus::Deleted,
            "{deleted_id} should have been cascaded"
        );
    }

    // CleanupRequired child received CleanupRepair and completed.
    let cleanup_job = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent("cascade-cleanup-child")
        .unwrap()
        .expect("cleanup-required child repair job");
    assert_eq!(cleanup_job.mode, AgentDeletionMode::CleanupRepair);
    assert_eq!(cleanup_job.status, AgentDeletionStatus::Completed);

    // Closed supervision child and Independent lineage agent were NOT cascaded.
    for untouched_id in ["cascade-closed-child", "cascade-independent-lineage"] {
        assert_eq!(
            host.agent_identity_record(untouched_id)
                .unwrap()
                .unwrap()
                .status,
            AgentRegistryStatus::Active,
            "{untouched_id} must not be cascaded"
        );
        assert!(
            host.runtime_db()
                .agent_deletions()
                .latest_for_agent(untouched_id)
                .unwrap()
                .is_none(),
            "{untouched_id} must have no deletion job"
        );
    }
}
