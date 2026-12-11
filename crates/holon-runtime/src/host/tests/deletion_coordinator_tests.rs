#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn deletion_coordinator_drives_job_to_completed() {
    let (_home, host) = test_host();

    // Create a public self-owned agent to delete.
    let agent = AgentIdentityRecord::new(
        "delete-me",
        AgentKind::Default,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    host.append_agent_identity(&agent).unwrap();
    host.runtime_db().agent_identities().upsert(&agent).unwrap();

    // Begin deletion.
    let (identity, job, created) = host
        .begin_public_agent_deletion("delete-me", false, "operator")
        .await
        .unwrap();
    assert!(created);
    assert_eq!(identity.status, AgentRegistryStatus::Deleting);
    assert_eq!(job.status, AgentDeletionStatus::Pending);

    // Execute the deletion job.
    match host.execute_deletion_job(job).await {
        Ok(_) => {}
        Err(e) => panic!("deletion failed: {e:#}"),
    }

    // Verify identity is Deleted.
    let final_identity = host
        .agent_identity_record("delete-me")
        .unwrap()
        .expect("identity should still exist");
    assert_eq!(final_identity.status, AgentRegistryStatus::Deleted);
    assert!(final_identity.deleted_at.is_some());

    // Verify job is Completed.
    let final_job = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent("delete-me")
        .unwrap()
        .expect("job should exist");
    assert_eq!(final_job.status, AgentDeletionStatus::Completed);
    assert!(final_job.completed_at.is_some());

    // Agent home should be removed.
    assert!(!host.agent_data_dir("delete-me").exists());
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn deletion_job_removes_leftover_trash_when_home_already_renamed() {
    let (_home, host) = test_host();

    let agent = AgentIdentityRecord::new(
        "trash-leftover",
        AgentKind::Default,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    host.append_agent_identity(&agent).unwrap();
    host.runtime_db().agent_identities().upsert(&agent).unwrap();

    // Simulate a previous attempt that renamed the home to trash and then
    // failed to remove it: the home itself is already gone.
    let trash_dir = host
        .agent_data_dir(&agent.agent_id)
        .with_extension("deleting_trash");
    std::fs::create_dir_all(&trash_dir).unwrap();
    std::fs::write(trash_dir.join("residual.txt"), "leftover").unwrap();

    let (_identity, job, _created) = host
        .begin_public_agent_deletion(&agent.agent_id, false, "operator")
        .await
        .unwrap();
    host.execute_deletion_job(job).await.unwrap();

    let final_job = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(&agent.agent_id)
        .unwrap()
        .expect("job should exist");
    assert_eq!(final_job.status, AgentDeletionStatus::Completed);
    // The retry must finish removing the trash instead of completing
    // the job while leaking the directory.
    assert!(!trash_dir.exists());
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn orphan_agent_home_trash_sweep_removes_stale_directories() {
    let (_home, host) = test_host();
    let agents_root = host.config().data_dir.join("agents");
    std::fs::create_dir_all(agents_root.join("stale.deleting_trash/nested")).unwrap();
    std::fs::write(
        agents_root.join("stale.deleting_trash/nested/file.txt"),
        "leftover",
    )
    .unwrap();
    let live_home = agents_root.join("live-agent");
    std::fs::create_dir_all(&live_home).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink("/etc", agents_root.join("linked.deleting_trash")).unwrap();

    let removed = host.sweep_orphan_agent_home_trash().await.unwrap();

    assert_eq!(removed, 1);
    assert!(!agents_root.join("stale.deleting_trash").exists());
    assert!(live_home.exists());
    // Suspicious entries are skipped, not deleted.
    #[cfg(unix)]
    assert!(agents_root.join("linked.deleting_trash").exists());
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn orphan_agent_home_trash_sweep_spares_live_home_with_trash_suffix_id() {
    let (_home, host) = test_host();
    let agents_root = host.config().data_dir.join("agents");
    // Legacy agent id that collides with the reserved trash suffix,
    // predating suffix validation; its home must never be swept.
    let agent = AgentIdentityRecord::new(
        "live.deleting_trash",
        AgentKind::Default,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    host.append_agent_identity(&agent).unwrap();
    host.runtime_db().agent_identities().upsert(&agent).unwrap();
    let live_home = agents_root.join("live.deleting_trash");
    std::fs::create_dir_all(live_home.join("nested")).unwrap();
    std::fs::write(live_home.join("nested/file.txt"), "live").unwrap();
    std::fs::create_dir_all(agents_root.join("stale.deleting_trash")).unwrap();

    let removed = host.sweep_orphan_agent_home_trash().await.unwrap();

    assert_eq!(removed, 1);
    assert!(live_home.join("nested/file.txt").exists());
    assert!(!agents_root.join("stale.deleting_trash").exists());
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn orphan_trash_sweep_rechecks_ownership_after_enumeration() {
    let (_home, host) = test_host();
    let parent = host.default_runtime().await.unwrap();
    let parent_id = host.config().default_agent_id.clone();
    for legacy in [false, true] {
        let fence = host.inner.agent_home_cleanup_lock.lock().await;
        let child = retained_cleanup_fixture(&host, &format!("sweep-late-owner-{legacy}.child"));
        let home = host.agent_data_dir(&child.agent_id);
        let trash = if legacy {
            home.with_extension("deleting_trash")
        } else {
            home.with_file_name(format!("{}.deleting_trash", child.agent_id))
        };
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&trash).unwrap();
        let candidate = fs::read_dir(home.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| path == &trash)
            .unwrap();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let sweep_host = host.clone();
        let sweep = tokio::spawn(async move {
            started_tx.send(()).unwrap();
            sweep_host.remove_orphan_agent_home_trash(&candidate).await
        });
        started_rx.await.unwrap();
        assert!(!sweep.is_finished());
        // Commit admission and a failed Home attempt while the stale
        // enumerated candidate is waiting for the shared ownership fence.
        let (deleting, mut job, _) = host
            .runtime_db()
            .agent_deletions()
            .begin_parent_cleanup(
                &child.agent_id,
                &parent_id,
                child.incarnation,
                parent.instance_incarnation(),
            )
            .unwrap();
        host.cache_agent_identity(&deleting).unwrap();
        job.phase = AgentDeletionPhase::Home;
        host.runtime_db().agent_deletions().update(&job).unwrap();
        fs::remove_dir(&trash).unwrap();
        fs::rename(&home, &trash).unwrap();
        fs::create_dir_all(trash.join("work")).unwrap();
        fs::write(trash.join("work/report.md"), "protected result").unwrap();
        drop(fence);
        assert!(!sweep.await.unwrap().unwrap());
        let error = host.execute_deletion_job(job).await.unwrap_err();
        assert!(
            error.to_string().contains("unregistered_home_artifact"),
            "{error:#}"
        );
        assert_eq!(host.sweep_orphan_agent_home_trash().await.unwrap(), 0);
        assert_eq!(
            fs::read_to_string(trash.join("work/report.md")).unwrap(),
            "protected result"
        );
    }
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn deletion_phase_home_refuses_live_home_colliding_with_trash_name() {
    let (_home, host) = test_host();
    let agents_root = host.config().data_dir.join("agents");
    // Legacy live agent whose id equals the trash name of "customer".
    let colliding = AgentIdentityRecord::new(
        "customer.deleting_trash",
        AgentKind::Default,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    host.append_agent_identity(&colliding).unwrap();
    host.runtime_db()
        .agent_identities()
        .upsert(&colliding)
        .unwrap();
    let colliding_home = agents_root.join("customer.deleting_trash");
    std::fs::create_dir_all(colliding_home.join("nested")).unwrap();
    std::fs::write(colliding_home.join("nested/file.txt"), "live").unwrap();

    let customer = AgentIdentityRecord::new(
        "customer",
        AgentKind::Default,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    host.append_agent_identity(&customer).unwrap();
    host.runtime_db()
        .agent_identities()
        .upsert(&customer)
        .unwrap();
    std::fs::create_dir_all(agents_root.join("customer")).unwrap();

    let (_identity, job, _created) = host
        .begin_public_agent_deletion("customer", false, "operator")
        .await
        .unwrap();
    let result = host.execute_deletion_job(job.clone()).await;

    // The job must fail rather than remove the colliding live home.
    assert!(result.is_err());
    assert!(colliding_home.join("nested/file.txt").exists());
    // A missing home does not relinquish the registered identity's claim.
    std::fs::remove_dir_all(&colliding_home).unwrap();
    let retry = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(&job.agent_id)
        .unwrap()
        .unwrap();
    let wait_for = (retry.next_attempt_at.unwrap() - Utc::now())
        .to_std()
        .unwrap_or_default()
        + Duration::from_millis(100);
    tokio::time::sleep(wait_for).await;
    let error = host.execute_deletion_job(retry).await.unwrap_err();
    assert!(error.to_string().contains("live home"));
    assert!(agents_root.join("customer").exists());
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn daemon_deletion_coordinator_is_singleton_and_admission_wakes_it() {
    let (_home, host) = test_host();
    host.spawn_daemon_deletion_coordinator();
    let first_handle_id = host
        .inner
        .daemon_deletion_handle
        .lock()
        .unwrap()
        .as_ref()
        .expect("coordinator handle")
        .id();
    host.spawn_daemon_deletion_coordinator();
    let second_handle_id = host
        .inner
        .daemon_deletion_handle
        .lock()
        .unwrap()
        .as_ref()
        .expect("same coordinator handle")
        .id();
    assert_eq!(first_handle_id, second_handle_id);

    let agent = AgentIdentityRecord::new(
        "delete-daemon-wake",
        AgentKind::Default,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    host.append_agent_identity(&agent).unwrap();
    host.runtime_db().agent_identities().upsert(&agent).unwrap();
    let (_, job, created) = host
        .begin_public_agent_deletion("delete-daemon-wake", false, "operator")
        .await
        .unwrap();
    assert!(created);
    assert_eq!(job.status, AgentDeletionStatus::Pending);

    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let job = host
                .runtime_db()
                .agent_deletions()
                .latest_for_agent("delete-daemon-wake")
                .unwrap()
                .expect("deletion job");
            if job.status == AgentDeletionStatus::Completed {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("coalesced admission wake should complete deletion");

    host.shutdown_daemon_deletion_coordinator().await;
    assert!(host.inner.daemon_deletion_handle.lock().unwrap().is_none());
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn deletion_retry_deadline_bounds_real_index_lock_retries() {
    let (_home, host) = test_host();
    let default_storage = host.agent_storage(&host.config().default_agent_id).unwrap();
    crate::memory::rebuild_memory_index(&default_storage, None).unwrap();
    let index_path = crate::memory::index::memory_index_path(&default_storage);
    let blocker = rusqlite::Connection::open(index_path).unwrap();
    blocker.execute_batch("BEGIN IMMEDIATE").unwrap();

    let agent = AgentIdentityRecord::new(
        "delete-locked",
        AgentKind::Default,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    host.append_agent_identity(&agent).unwrap();
    host.runtime_db().agent_identities().upsert(&agent).unwrap();
    let (_, job, created) = host
        .begin_public_agent_deletion("delete-locked", false, "operator")
        .await
        .unwrap();
    assert!(created);

    let error = host
        .execute_deletion_job(job)
        .await
        .expect_err("index lock should schedule a retry");
    assert!(
        error.to_string().contains("exhausted retry deadline"),
        "unexpected deletion error: {error:#}"
    );
    let mut failed = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent("delete-locked")
        .unwrap()
        .expect("failed job should exist");
    assert_eq!(failed.status, AgentDeletionStatus::RetryableFailed);
    assert_eq!(failed.phase, AgentDeletionPhase::Index);
    assert_eq!(failed.attempts, 1);
    assert!(failed
        .next_attempt_at
        .is_some_and(|at| at > failed.updated_at));

    let read_started = std::time::Instant::now();
    assert!(host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent("delete-locked")
        .unwrap()
        .is_some());
    assert!(read_started.elapsed() < Duration::from_secs(1));

    // Keep the not-due checks independent of wall-clock progress under load.
    failed.next_attempt_at = Some(Utc::now() + chrono::Duration::days(1));
    host.runtime_db().agent_deletions().update(&failed).unwrap();
    for _ in 0..32 {
        host.notify_deletion_coordinator();
        host.execute_deletion_job(failed.clone()).await.unwrap();
    }
    let mut still_waiting = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent("delete-locked")
        .unwrap()
        .expect("retry job should remain");
    assert_eq!(still_waiting.attempts, 1);
    assert_eq!(still_waiting.next_attempt_at, failed.next_attempt_at);

    blocker.execute_batch("ROLLBACK").unwrap();
    drop(blocker);
    still_waiting.next_attempt_at = Some(Utc::now() - chrono::Duration::days(1));
    host.runtime_db()
        .agent_deletions()
        .update(&still_waiting)
        .unwrap();
    host.execute_deletion_job(still_waiting).await.unwrap();
    let completed = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent("delete-locked")
        .unwrap()
        .expect("completed job should exist");
    assert_eq!(completed.status, AgentDeletionStatus::Completed);
    assert_eq!(completed.attempts, 2);
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn data_condition_invariant_stops_deletion_in_needs_attention() {
    let (_home, host) = test_host();
    let agent = AgentIdentityRecord::new(
        "delete-needs-attention",
        AgentKind::Default,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    host.append_agent_identity(&agent).unwrap();
    host.runtime_db().agent_identities().upsert(&agent).unwrap();
    let (_, job, created) = host
        .begin_public_agent_deletion("delete-needs-attention", false, "operator")
        .await
        .unwrap();
    assert!(created);

    // A joint delegation record makes purge ownership ambiguous. Retrying
    // cannot resolve it, so the job must stop instead of rescheduling.
    host.runtime_db()
        .transaction(|tx| {
            tx.execute(
                "INSERT INTO work_item_delegations
                     (delegation_id, parent_agent_id, parent_work_item_id,
                      child_agent_id, child_work_item_id, state,
                      created_at, updated_at, payload_json)
                     VALUES ('delegation-needs-attention', 'foreign-parent', 'work-1',
                             ?1, 'work-2', 'open', ?2, ?2, '{}')",
                rusqlite::params![job.agent_id, Utc::now().to_rfc3339()],
            )?;
            Ok(())
        })
        .unwrap();

    let error = host.execute_deletion_job(job).await.unwrap_err();
    assert!(
        format!("{error:#}").contains("shared history requires explicit ownership resolution"),
        "unexpected deletion error: {error:#}"
    );

    let stopped = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent("delete-needs-attention")
        .unwrap()
        .expect("failed job should exist");
    assert_eq!(stopped.status, AgentDeletionStatus::NeedsAttention);
    assert_eq!(
        stopped.failure_kind,
        Some(crate::types::AgentDeletionFailureKind::TerminalInvariant)
    );
    assert_eq!(
        stopped.required_input,
        Some(crate::types::AgentDeletionRequiredInput::OwnershipResolution)
    );
    assert!(stopped.next_attempt_at.is_none());
    assert_eq!(stopped.attempts, 1);
    // F6: one actionable layer plus the root cause, never a repeated prefix.
    let last_error = stopped.last_error.clone().expect("last_error");
    assert_eq!(
        last_error
            .matches("shared history requires explicit ownership resolution")
            .count(),
        1,
        "{last_error}"
    );

    // F1: ten scheduling cycles must not pick the terminal job up again.
    for _ in 0..10 {
        let due = host
            .runtime_db()
            .agent_deletions()
            .due_jobs(Utc::now(), 16)
            .unwrap();
        assert!(
            due.iter()
                .all(|candidate| candidate.agent_id != stopped.agent_id),
            "terminal job must not be due"
        );
        host.execute_deletion_job(stopped.clone()).await.unwrap();
    }
    let after = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent("delete-needs-attention")
        .unwrap()
        .expect("terminal job should remain");
    assert_eq!(after.status, AgentDeletionStatus::NeedsAttention);
    assert_eq!(after.attempts, 1);
    assert!(after.next_attempt_at.is_none());
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn retry_budget_exhaustion_turns_deletion_terminal() {
    let (_home, host) = test_host();
    let default_storage = host.agent_storage(&host.config().default_agent_id).unwrap();
    crate::memory::rebuild_memory_index(&default_storage, None).unwrap();
    let index_path = crate::memory::index::memory_index_path(&default_storage);
    let blocker = rusqlite::Connection::open(index_path).unwrap();
    blocker.execute_batch("BEGIN IMMEDIATE").unwrap();

    let agent = AgentIdentityRecord::new(
        "delete-exhausted",
        AgentKind::Default,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    host.append_agent_identity(&agent).unwrap();
    host.runtime_db().agent_identities().upsert(&agent).unwrap();
    let (_, mut job, created) = host
        .begin_public_agent_deletion("delete-exhausted", false, "operator")
        .await
        .unwrap();
    assert!(created);
    job.attempts = crate::deletion::DELETION_MAX_ATTEMPTS - 1;
    host.runtime_db().agent_deletions().update(&job).unwrap();

    let error = host
        .execute_deletion_job(job)
        .await
        .expect_err("a held index lock must stay retryable");
    assert!(
        format!("{error:#}").contains("exhausted retry deadline"),
        "unexpected deletion error: {error:#}"
    );

    let stopped = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent("delete-exhausted")
        .unwrap()
        .expect("failed job should exist");
    assert_eq!(stopped.status, AgentDeletionStatus::NeedsAttention);
    assert_eq!(
        stopped.failure_kind,
        Some(crate::types::AgentDeletionFailureKind::RetryBudgetExhausted)
    );
    assert_eq!(
        stopped.required_input,
        Some(crate::types::AgentDeletionRequiredInput::AbandonDecision)
    );
    assert!(stopped.next_attempt_at.is_none());
    assert_eq!(stopped.attempts, crate::deletion::DELETION_MAX_ATTEMPTS);

    let before = stopped.attempts;
    host.execute_deletion_job(stopped).await.unwrap();
    let after = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent("delete-exhausted")
        .unwrap()
        .expect("terminal job should remain");
    assert_eq!(after.attempts, before);
    assert_eq!(after.status, AgentDeletionStatus::NeedsAttention);

    blocker.execute_batch("ROLLBACK").unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn operator_abandon_resolves_needs_attention_and_admits_fresh_delete() {
    let (_home, host) = test_host();
    let agent = AgentIdentityRecord::new(
        "delete-abandon",
        AgentKind::Default,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    host.append_agent_identity(&agent).unwrap();
    host.runtime_db().agent_identities().upsert(&agent).unwrap();
    let (fenced, job, created) = host
        .begin_public_agent_deletion("delete-abandon", false, "operator")
        .await
        .unwrap();
    assert!(created);

    // Ambiguous shared-history ownership makes another attempt pointless.
    host.runtime_db()
        .transaction(|tx| {
            tx.execute(
                "INSERT INTO work_item_delegations
                     (delegation_id, parent_agent_id, parent_work_item_id,
                      child_agent_id, child_work_item_id, state,
                      created_at, updated_at, payload_json)
                     VALUES ('delegation-abandon', 'foreign-parent', 'work-1',
                             ?1, 'work-2', 'open', ?2, ?2, '{}')",
                rusqlite::params![job.agent_id, Utc::now().to_rfc3339()],
            )?;
            Ok(())
        })
        .unwrap();
    host.execute_deletion_job(job).await.unwrap_err();
    let stopped = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent("delete-abandon")
        .unwrap()
        .expect("stopped job should exist");
    assert_eq!(stopped.status, AgentDeletionStatus::NeedsAttention);
    assert_eq!(
        stopped.required_input,
        Some(crate::types::AgentDeletionRequiredInput::OwnershipResolution)
    );

    let (identity, abandoned, cleanup) = host
        .resolve_agent_deletion(
            "delete-abandon",
            crate::types::AgentDeletionResolution::Abandon,
            "operator",
        )
        .await
        .unwrap();
    assert_eq!(identity.status, AgentRegistryStatus::Active);
    assert_eq!(identity.revision, fenced.revision.saturating_add(1));
    assert_eq!(abandoned.status, AgentDeletionStatus::Abandoned);
    assert_eq!(abandoned.deletion_id, stopped.deletion_id);
    assert!(abandoned.required_input.is_none());
    assert!(abandoned.next_attempt_at.is_none());
    assert_eq!(abandoned.abandon_cleanup.as_ref(), Some(&cleanup));
    assert!(cleanup.residual_artifacts);

    // The terminal abandoned row must not block a fresh admission.
    let visible = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent("delete-abandon")
        .unwrap()
        .expect("abandoned job should stay observable");
    assert!(visible.status.is_terminal());
    assert!(!AgentDeletionStatus::NeedsAttention.is_terminal());
    let (refenced, fresh, created) = host
        .begin_public_agent_deletion("delete-abandon", false, "operator")
        .await
        .unwrap();
    assert!(created, "a terminal abandoned job must not block re-delete");
    assert_ne!(fresh.deletion_id, stopped.deletion_id);
    assert_eq!(fresh.attempts, 0);
    assert_eq!(fresh.status, AgentDeletionStatus::Pending);
    assert_eq!(refenced.status, AgentRegistryStatus::Deleting);
    assert_eq!(refenced.revision, identity.revision.saturating_add(1));
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn transient_sqlite_busy_stays_retryable_and_completes_on_retry() {
    let (_home, host) = test_host();
    let default_storage = host.agent_storage(&host.config().default_agent_id).unwrap();
    crate::memory::rebuild_memory_index(&default_storage, None).unwrap();
    let index_path = crate::memory::index::memory_index_path(&default_storage);
    let blocker = rusqlite::Connection::open(index_path).unwrap();
    blocker.execute_batch("BEGIN IMMEDIATE").unwrap();

    let agent = AgentIdentityRecord::new(
        "delete-transient-busy",
        AgentKind::Default,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    host.append_agent_identity(&agent).unwrap();
    host.runtime_db().agent_identities().upsert(&agent).unwrap();
    let (_, job, created) = host
        .begin_public_agent_deletion("delete-transient-busy", false, "operator")
        .await
        .unwrap();
    assert!(created);

    host.execute_deletion_job(job)
        .await
        .expect_err("a held index lock must fail the attempt");

    // F2: a transient storage failure keeps the existing retry contract.
    let paused = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent("delete-transient-busy")
        .unwrap()
        .expect("failed job should exist");
    assert_eq!(paused.status, AgentDeletionStatus::RetryableFailed);
    assert_eq!(paused.failure_kind, None);
    assert!(paused.next_attempt_at.is_some());
    assert_eq!(paused.attempts, 1);

    blocker.execute_batch("ROLLBACK").unwrap();

    let mut due = paused;
    due.next_attempt_at = Some(Utc::now());
    host.runtime_db().agent_deletions().update(&due).unwrap();
    assert!(host
        .runtime_db()
        .agent_deletions()
        .due_jobs(Utc::now(), 16)
        .unwrap()
        .iter()
        .any(|candidate| candidate.agent_id == due.agent_id));
    host.execute_deletion_job(due).await.unwrap();

    let completed = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent("delete-transient-busy")
        .unwrap()
        .expect("completed job should remain");
    assert_eq!(completed.status, AgentDeletionStatus::Completed);
    assert_eq!(completed.attempts, 2);
}
