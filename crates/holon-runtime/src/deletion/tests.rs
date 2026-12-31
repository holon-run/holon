use super::*;

#[cfg(holon_lib_test_shard = "c")]
#[tokio::test]
async fn deletion_response_resource_counts_lock_window_preserves_context_and_recreation() {
    use crate::runtime_error::describe_runtime_error;

    let (_home, mut host) = metadata_test_host();
    host.configure_reader_pool_for_tests(1, std::time::Duration::from_millis(100))
        .unwrap();
    let agent_id = "deletion-response-lock-window";
    host.create_named_agent(agent_id, None).await.unwrap();

    // Submit the deletion first, matching the HTTP response path, then let the
    // coordinator establish the handoff row that the response reads. Keep the
    // reader connection out of the pool so the writer lock is visible to a
    // newly opened read connection.
    let (_, job, created) = host
        .begin_public_agent_deletion(agent_id, false, "operator")
        .await
        .unwrap();
    assert!(created);
    host.execute_deletion_job(job.clone()).await.unwrap();
    let blocker = host.runtime_db().connection().unwrap();
    blocker
        .execute_batch("PRAGMA busy_timeout=0;")
        .expect("disable blocker busy timeout");
    blocker
        .execute_batch("BEGIN EXCLUSIVE;")
        .expect("begin blocker exclusive transaction");
    blocker
        .execute(
            "UPDATE deletion_handoffs SET handed_off_at = handed_off_at WHERE deletion_id = ?1",
            [&job.deletion_id],
        )
        .unwrap();
    assert!(!blocker.is_autocommit());
    host.runtime_db()
        .set_reader_pool_test_before_open_hook(Some(std::sync::Arc::new(|| {
            Err(anyhow::Error::new(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error {
                    code: rusqlite::ffi::ErrorCode::DatabaseBusy,
                    extended_code: rusqlite::ffi::SQLITE_BUSY,
                },
                Some("controlled deletion response lock window".into()),
            )))
        })))
        .unwrap();
    host.runtime_db()
        .clear_reader_pool_connections_for_tests()
        .unwrap();

    let result = host.runtime_db().deletion_resource_counts_labeled(
        "deletion_response.resource_counts",
        "read_after_submit",
        &job.deletion_id,
    );
    eprintln!("resource count read under write lock: {result:?}");
    let error = result.expect_err("the response read must observe the controlled lock window");
    let descriptor = describe_runtime_error(&error);
    assert_eq!(
        descriptor.safe_context["operation"],
        "deletion_response.resource_counts"
    );
    assert_eq!(descriptor.safe_context["phase"], "read_after_submit");
    assert_eq!(
        descriptor
            .safe_context
            .get("sqlite_code")
            .map(String::as_str),
        Some("5")
    );
    assert!(
        descriptor.safe_context.contains_key("sqlite_extended_code"),
        "SQLite extended code must be retained: {:?}",
        descriptor.safe_context
    );
    assert!(
        matches!(
            descriptor.code.as_str(),
            "runtime_db_locked" | "runtime_db_busy"
        ),
        "controlled transient lock must not degrade to generic storage error: {descriptor:?}"
    );
    if descriptor.code == "runtime_db_busy" {
        assert!(descriptor.retryable);
        assert_eq!(
            descriptor.safe_context["persistence_certainty"],
            "definitely_not_committed"
        );
    } else {
        assert!(!descriptor.retryable);
        assert_eq!(
            descriptor.safe_context["missing_evidence"],
            "no_transaction_marker"
        );
    }
    host.runtime_db()
        .set_reader_pool_test_before_open_hook(None)
        .unwrap();
    host.runtime_db()
        .clear_reader_pool_connections_for_tests()
        .unwrap();
    drop(blocker);

    let recreated = host
        .create_public_named_agent(agent_id, None, None, None)
        .await
        .unwrap();
    assert_eq!(
        recreated.identity.incarnation, 2,
        "same-name recreation must advance the incarnation after the failed response read"
    );

    host.shutdown().await.unwrap();
}

pub(super) fn metadata_test_host() -> (tempfile::TempDir, RuntimeHost) {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )
    .unwrap();
    let config = crate::test_env::load_fixture_config(home.path()).unwrap();
    let host = RuntimeHost::new_with_provider(
        config,
        Arc::new(crate::provider::StubProvider::new("unused")),
    )
    .unwrap();
    (home, host)
}

pub(super) fn metadata_identity(host: &RuntimeHost, agent_id: &str) -> AgentIdentityRecord {
    let identity = AgentIdentityRecord::new(
        agent_id,
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    host.runtime_db()
        .agent_identities()
        .upsert(&identity)
        .unwrap();
    let mut state = AgentState::new(agent_id);
    state.status = AgentStatus::Stopped;
    state.total_input_tokens = 37;
    host.runtime_db()
        .agent_states()
        .upsert_for_fixture(&state)
        .unwrap();
    identity
}

async fn metadata_finalization_fixture(
    host: &RuntimeHost,
    identity: &AgentIdentityRecord,
) -> (
    AgentDeletionJob,
    crate::runtime::mutation_owner::MutationOwner,
) {
    // Real cleanup leaves an explicit absent-State ACK for the cold owner.
    let owner = host
        .bridge()
        .mutation_owner_for(&identity.agent_id, identity.incarnation)
        .unwrap();
    let agent_id = identity.agent_id.clone();
    let revision = identity.revision;
    let (_, job, _) = host
        .commit_deletion_identity_metadata(
            agent_id.clone(),
            Some(identity.incarnation),
            Vec::new(),
            move |host| {
                let result = host
                    .runtime_db()
                    .agent_deletions()
                    .begin(&agent_id, revision, "fixture", false)?;
                Ok((result.clone(), result.0))
            },
        )
        .await
        .unwrap();
    crate::runtime_db::agent_deletion_cleanup::settle_execution(
        host.runtime_db(),
        &identity.agent_id,
        identity.incarnation,
        Utc::now(),
    )
    .unwrap();
    crate::runtime_db::agent_deletion_cleanup::handoff::transfer_fixture(host.runtime_db(), &job)
        .unwrap();
    crate::runtime_db::agent_deletion_cleanup::purge_private_history(
        host.runtime_db(),
        &identity.agent_id,
        identity.incarnation,
        Utc::now(),
    )
    .unwrap();
    crate::runtime_db::agent_deletion_cleanup::assert_private_history_cleared(
        host.runtime_db(),
        &identity.agent_id,
    )
    .unwrap();
    (job, owner)
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn deletion_finalize_known_publication_fault_restores_exact_ack() {
    let (_home, host) = metadata_test_host();
    let identity = metadata_identity(&host, "finalize-known");
    let (mut job, owner) = metadata_finalization_fixture(&host, &identity).await;
    assert!(
        host.runtime_db()
            .agent_states()
            .latest(&identity.agent_id)
            .unwrap()
            .is_none(),
        "real purge must clear State before finalization"
    );
    job.phase = AgentDeletionPhase::Finalize;
    job.status = AgentDeletionStatus::Running;
    host.runtime_db().agent_deletions().update(&job).unwrap();
    host.fail_next_external_mutation_publication();
    let completed = host.deletion_phase_finalize(&job).await.unwrap();
    assert_eq!(completed.status, AgentDeletionStatus::Completed);
    assert_eq!(
        host.runtime_db()
            .agent_deletions()
            .latest_for_agent(&identity.agent_id)
            .unwrap()
            .unwrap(),
        completed
    );
    let durable = host
        .runtime_db()
        .agent_identities()
        .latest(&identity.agent_id)
        .unwrap()
        .unwrap();
    assert_eq!(durable.status, AgentRegistryStatus::Deleted);
    assert_eq!(durable.revision, identity.revision + 2);
    assert_eq!(
        host.agent_identity_record(&identity.agent_id)
            .unwrap()
            .unwrap(),
        durable
    );
    assert!(
        host.runtime_db()
            .agent_states()
            .latest(&identity.agent_id)
            .unwrap()
            .is_none(),
        "finalization must not recreate purged State"
    );
    assert!(
        owner.capture().unwrap().is_none(),
        "exact metadata ACK must retain State absence after publication recovery"
    );
    assert!(
        owner.try_reserve().is_ok(),
        "finalize must release its short reservation"
    );
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn deletion_fence_reconciles_the_original_admission_ack() -> Result<()> {
    let (_home, host) = metadata_test_host();
    let identity = metadata_identity(&host, "pending-deletion-fence");
    host.cache_agent_identity(&identity)?;
    let mut reservations = host
        .reserve_mutation_scopes(&[(identity.agent_id.clone(), identity.incarnation)])
        .await?;
    let mut facts = host.external_identity_facts(&reservations)?;
    host.acknowledge_external_metadata(&mut reservations, crate::ids::audit_event_id(), || {
        let (deleting, _, _) = host.runtime_db().agent_deletions().begin(
            &identity.agent_id,
            identity.revision,
            "fixture",
            false,
        )?;
        facts[0].identity = Some(Arc::new(deleting));
        Ok(((), facts))
    })?;
    assert_eq!(
        host.agent_identity_record(&identity.agent_id)?
            .unwrap()
            .status,
        AgentRegistryStatus::Active
    );

    let mut fence = Box::pin(
        host.deletion_phase_fence(&identity.agent_id, AgentDeletionPolicy::DeleteAgentData),
    );
    assert!(futures_util::poll!(fence.as_mut()).is_pending());
    drop(reservations);
    fence.await?;
    assert_eq!(
        host.agent_identity_record(&identity.agent_id)?
            .unwrap()
            .status,
        AgentRegistryStatus::Deleting
    );
    host.shutdown().await?;
    Ok(())
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn deletion_metadata_known_fault_does_not_replay_original_sql() {
    let (_home, host) = metadata_test_host();
    let identity = metadata_identity(&host, "known-once");
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let persisted_calls = calls.clone();
    host.fail_next_external_mutation_publication();
    let (_, job, created) = host
        .commit_deletion_identity_metadata(
            identity.agent_id.clone(),
            Some(identity.incarnation),
            Vec::new(),
            move |host| {
                persisted_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let result = host.runtime_db().agent_deletions().begin(
                    &identity.agent_id,
                    identity.revision,
                    "fixture",
                    false,
                )?;
                Ok((result.clone(), result.0))
            },
        )
        .await
        .unwrap();
    assert!(created);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(
        host.runtime_db()
            .agent_deletions()
            .latest_for_agent("known-once")
            .unwrap()
            .unwrap(),
        job
    );
    let owner = host.bridge().mutation_owner_for("known-once", 1).unwrap();
    assert!(owner.capture().is_ok());
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn deletion_metadata_unknown_fences_whole_group_without_replay() {
    let (_home, host) = metadata_test_host();
    metadata_identity(&host, "a-parent");
    let child = metadata_identity(&host, "z-child");
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let persisted_calls = calls.clone();
    let result: Result<()> = host
        .commit_deletion_identity_metadata(
            child.agent_id.clone(),
            Some(child.incarnation),
            vec!["a-parent".into()],
            move |host| {
                persisted_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                host.runtime_db().agent_deletions().begin(
                    &child.agent_id,
                    child.revision,
                    "fixture",
                    false,
                )?;
                Err(crate::runtime_db::persistence::mark_persistence_failure(
                    anyhow!("fixture lost SQL acknowledgment"),
                    crate::runtime_db::PersistenceCertainty::Indeterminate,
                    crate::runtime_db::persistence::PersistenceFailurePhase::Commit,
                    None,
                ))
            },
        )
        .await;
    let error = result.unwrap_err();
    assert!(error.downcast_ref::<DeletionMetadataPending>().is_some());
    assert_eq!(
        crate::runtime_db::persistence_certainty(&error),
        Some(crate::runtime_db::PersistenceCertainty::Indeterminate)
    );
    let mut operation_id = None;
    for agent_id in ["a-parent", "z-child"] {
        let owner = host.bridge().mutation_owner_for(agent_id, 1).unwrap();
        let key = match owner.capture().unwrap_err() {
            crate::runtime::mutation_owner::MutationOwnerError::NeedsReconcile(key) => key,
            other => panic!("unknown metadata must stay fenced: {other:?}"),
        };
        if let Some(expected) = &operation_id {
            assert_eq!(&key.operation_id, expected);
        } else {
            operation_id = Some(key.operation_id);
        }
        let reservation = owner.reserve().await.unwrap();
        assert!(reservation.recovery().unwrap().unwrap().known.is_none());
    }
    let replayed_calls = calls.clone();
    let result = host
        .commit_deletion_identity_metadata(
            "z-child".into(),
            Some(1),
            vec!["a-parent".into()],
            move |host| {
                replayed_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok((
                    (),
                    host.runtime_db()
                        .agent_identities()
                        .latest("z-child")?
                        .unwrap(),
                ))
            },
        )
        .await;
    assert!(result.is_err());
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(
        host.runtime_db()
            .agent_deletions()
            .latest_for_agent("z-child")
            .unwrap()
            .unwrap()
            .status,
        AgentDeletionStatus::Pending
    );
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn deletion_metadata_pending_requeues_exact_running_checkpoint_without_ack() {
    let (_home, host) = metadata_test_host();
    let identity = metadata_identity(&host, "pending-running-checkpoint");
    let (mut job, owner) = metadata_finalization_fixture(&host, &identity).await;
    job.phase = AgentDeletionPhase::Finalize;
    host.runtime_db().agent_deletions().update(&job).unwrap();
    let bootstrap = host.agent_bootstrap_lock(&identity.agent_id);
    let blocked = bootstrap.lock().await;
    let mut execution = Box::pin(host.execute_deletion_job(job));
    assert!(futures_util::poll!(execution.as_mut()).is_pending());
    let running = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(&identity.agent_id)
        .unwrap()
        .unwrap();
    assert_eq!(running.status, AgentDeletionStatus::Running);
    let mut reservation = owner.reserve().await.unwrap();
    let key = reservation
        .begin("fixture-unacknowledged-finalize".into())
        .unwrap();
    drop(reservation);
    drop(blocked);
    let error = execution.await.unwrap_err();
    assert!(error.downcast_ref::<DeletionMetadataPending>().is_some());
    let retry = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(&identity.agent_id)
        .unwrap()
        .unwrap();
    assert_eq!(retry.status, AgentDeletionStatus::RetryableFailed);
    assert_eq!(retry.deletion_id, running.deletion_id);
    assert_eq!(retry.phase, running.phase);
    assert_eq!(retry.attempts, running.attempts);
    assert!(retry.next_attempt_at.is_some());
    assert!(matches!(owner.capture(),
        Err(crate::runtime::mutation_owner::MutationOwnerError::NeedsReconcile(current)) if current == key));
    assert!(owner
        .reserve()
        .await
        .unwrap()
        .recovery()
        .unwrap()
        .unwrap()
        .known
        .is_none());
    assert_eq!(
        host.runtime_db()
            .agent_identities()
            .latest(&identity.agent_id)
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Deleting
    );
    host.shutdown().await.unwrap();
}

/// #4711: the metadata-pending requeue path obeys the same retry budget
/// as the settle path. An exhausted checkpoint parks in `needs_attention`
/// with its diagnostics, stops `due` scheduling, and is never
/// misreported as completed.
#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn deletion_metadata_pending_parks_after_retry_budget_exhaustion() {
    let (_home, host) = metadata_test_host();
    let identity = metadata_identity(&host, "pending-budget-park");
    let (mut job, owner) = metadata_finalization_fixture(&host, &identity).await;
    // Preset the budget so the attempt claimed by this execution
    // exhausts it.
    job.phase = AgentDeletionPhase::Finalize;
    job.attempts = DELETION_MAX_ATTEMPTS - 1;
    host.runtime_db().agent_deletions().update(&job).unwrap();
    let bootstrap = host.agent_bootstrap_lock(&identity.agent_id);
    let blocked = bootstrap.lock().await;
    let mut execution = Box::pin(host.execute_deletion_job(job));
    assert!(futures_util::poll!(execution.as_mut()).is_pending());
    let running = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(&identity.agent_id)
        .unwrap()
        .unwrap();
    assert_eq!(running.status, AgentDeletionStatus::Running);
    assert_eq!(running.attempts, DELETION_MAX_ATTEMPTS);
    let mut reservation = owner.reserve().await.unwrap();
    let _key = reservation
        .begin("fixture-unacknowledged-finalize".into())
        .unwrap();
    drop(reservation);
    drop(blocked);
    let error = execution.await.unwrap_err();
    assert!(error.downcast_ref::<DeletionMetadataPending>().is_some());
    let parked = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(&identity.agent_id)
        .unwrap()
        .unwrap();
    assert_eq!(parked.status, AgentDeletionStatus::NeedsAttention);
    assert_eq!(
        parked.failure_kind,
        Some(AgentDeletionFailureKind::RetryBudgetExhausted)
    );
    assert!(parked.phase.is_irreversible_cleanup_started());
    assert_ne!(
        parked.required_input,
        Some(AgentDeletionRequiredInput::AbandonDecision),
        "irreversible cleanup phases must never return AbandonDecision"
    );
    assert_ne!(
        parked.required_input,
        Some(AgentDeletionRequiredInput::RetryQuarantined),
        "non-force NeedsAttention jobs must never return force-only RetryQuarantined"
    );
    assert_eq!(
        parked.required_input,
        Some(AgentDeletionRequiredInput::RepairReconcile)
    );
    assert!(parked.next_attempt_at.is_none());
    let message = parked.last_error.as_deref().unwrap_or_default();
    assert!(!message.is_empty(), "diagnostics must be preserved");
    // Parked jobs are invisible to the due scheduler.
    let due = host
        .runtime_db()
        .agent_deletions()
        .due_jobs(Utc::now(), 10)
        .unwrap();
    assert!(due.iter().all(|job| job.agent_id != identity.agent_id));
    host.shutdown().await.unwrap();
}

/// #4711: the budget park keeps the requeue CAS contract. A checkpoint
/// that is not exactly the persisted Running job is never parked, and a
/// non-Running expectation is rejected outright.
#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn park_metadata_pending_exhausted_preserves_advanced_checkpoint() {
    let (_home, host) = metadata_test_host();
    let identity = metadata_identity(&host, "park-advanced-checkpoint");
    let (mut job, _owner) = metadata_finalization_fixture(&host, &identity).await;
    // Finalize already ACKed Completed on disk.
    job.status = AgentDeletionStatus::Completed;
    job.completed_at = Some(Utc::now());
    host.runtime_db().agent_deletions().update(&job).unwrap();

    let mut stale = job.clone();
    stale.status = AgentDeletionStatus::Running;
    let changed = host
        .runtime_db()
        .agent_deletions()
        .park_metadata_pending_exhausted(&stale, "fixture exhausted", Utc::now())
        .unwrap();
    assert!(!changed, "the stale Running checkpoint must not be parked");
    let persisted = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(&identity.agent_id)
        .unwrap()
        .unwrap();
    assert_eq!(persisted.status, AgentDeletionStatus::Completed);
    assert!(persisted.residue_verified_at.is_none());

    // A non-Running expectation is a contract violation, not a silent
    // no-op.
    let rejected = host
        .runtime_db()
        .agent_deletions()
        .park_metadata_pending_exhausted(&job, "fixture exhausted", Utc::now());
    assert!(rejected.is_err());
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn deletion_requeued_known_metadata_checkpoint_can_resume_finalization() {
    let (_home, host) = metadata_test_host();
    let identity = metadata_identity(&host, "known-requeued-checkpoint");
    let (mut job, _owner) = metadata_finalization_fixture(&host, &identity).await;
    job.phase = AgentDeletionPhase::Finalize;
    job.status = AgentDeletionStatus::Running;
    host.runtime_db().agent_deletions().update(&job).unwrap();
    let mut reservations = host
        .reserve_agent_mutations(&[identity.agent_id.clone()])
        .await
        .unwrap();
    let facts = host.external_identity_facts(&reservations).unwrap();
    // A real acknowledged metadata transaction is retained before install.
    host.acknowledge_external_metadata(
        &mut reservations,
        "fixture-known-checkpoint".into(),
        || {
            host.runtime_db().transaction(|_| Ok(()))?;
            Ok(((), facts))
        },
    )
    .unwrap();
    let now = Utc::now();
    assert!(host
        .runtime_db()
        .agent_deletions()
        .requeue_metadata_pending(&job, "known metadata pending", now, now)
        .unwrap());
    drop(reservations);
    let retry = host
        .runtime_db()
        .agent_deletions()
        .due_jobs(Utc::now(), 10)
        .unwrap()
        .into_iter()
        .find(|retry| retry.deletion_id == job.deletion_id)
        .expect("requeued checkpoint is discoverable");
    host.execute_deletion_job(retry).await.unwrap();
    let completed = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(&identity.agent_id)
        .unwrap()
        .unwrap();
    assert_eq!(completed.status, AgentDeletionStatus::Completed);
    assert_eq!(completed.attempts, job.attempts + 1);
    let durable = host
        .runtime_db()
        .agent_identities()
        .latest(&identity.agent_id)
        .unwrap()
        .unwrap();
    assert_eq!(durable.status, AgentRegistryStatus::Deleted);
    assert_eq!(durable.revision, identity.revision + 2);
    assert!(host
        .bridge()
        .mutation_owner_for(&identity.agent_id, identity.incarnation)
        .unwrap()
        .capture()
        .is_ok());
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn deletion_metadata_pending_does_not_requeue_an_advanced_checkpoint() {
    let (_home, host) = metadata_test_host();
    let identity = metadata_identity(&host, "advanced-checkpoint");
    let (_, mut expected, _) = host
        .runtime_db()
        .agent_deletions()
        .begin(&identity.agent_id, identity.revision, "fixture", false)
        .unwrap();
    expected.status = AgentDeletionStatus::Running;
    host.runtime_db()
        .agent_deletions()
        .update(&expected)
        .unwrap();
    let mut advanced = expected.clone();
    advanced.phase = AgentDeletionPhase::Quiesce;
    advanced.updated_at += chrono::Duration::nanoseconds(1);
    host.runtime_db()
        .agent_deletions()
        .update(&advanced)
        .unwrap();
    let now = Utc::now();
    assert!(!host
        .runtime_db()
        .agent_deletions()
        .requeue_metadata_pending(&expected, "stale phase failure", now, now)
        .unwrap());
    assert_eq!(
        host.runtime_db()
            .agent_deletions()
            .latest_for_agent(&identity.agent_id)
            .unwrap()
            .unwrap(),
        advanced
    );
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn deletion_finalize_existing_unknown_preserves_completed_checkpoint() {
    let (_home, host) = metadata_test_host();
    let identity = metadata_identity(&host, "finalize-existing-unknown");
    let (mut job, owner) = metadata_finalization_fixture(&host, &identity).await;
    job.phase = AgentDeletionPhase::Finalize;
    host.runtime_db().agent_deletions().update(&job).unwrap();
    let bootstrap = host.agent_bootstrap_lock(&identity.agent_id);
    let blocked = bootstrap.lock().await;
    let mut execution = Box::pin(host.execute_deletion_job(job));
    // Claim the due job, then stop its short metadata worker before reserve.
    assert!(futures_util::poll!(execution.as_mut()).is_pending());
    let running = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(&identity.agent_id)
        .unwrap()
        .unwrap();
    assert_eq!(running.status, AgentDeletionStatus::Running);
    let mut reservation = owner.reserve().await.unwrap();
    let key = reservation
        .begin("fixture-unknown-finalize".into())
        .unwrap();
    // The prior finalize did commit, but its ACK is unavailable to the owner.
    let (_, completed) = host
        .runtime_db()
        .agent_deletions()
        .finalize(&running)
        .unwrap();
    drop(reservation);
    drop(blocked);
    let error = execution.await.unwrap_err();
    assert!(error.downcast_ref::<DeletionMetadataPending>().is_some());
    assert!(matches!(owner.capture(),
        Err(crate::runtime::mutation_owner::MutationOwnerError::NeedsReconcile(current))
            if current == key));
    assert_eq!(
        host.runtime_db()
            .agent_deletions()
            .latest_for_agent(&identity.agent_id)
            .unwrap()
            .unwrap(),
        completed
    );
    assert_eq!(completed.status, AgentDeletionStatus::Completed);
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn deletion_metadata_cancelled_caller_keeps_owned_short_commit() {
    let (_home, host) = metadata_test_host();
    let identity = metadata_identity(&host, "cancelled-metadata");
    let bootstrap = host.agent_bootstrap_lock(&identity.agent_id);
    let blocked = bootstrap.lock().await;
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let persisted_calls = calls.clone();
    let mut request = Box::pin(host.commit_deletion_identity_metadata(
        identity.agent_id.clone(),
        Some(identity.incarnation),
        Vec::new(),
        move |host| {
            persisted_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let result = host.runtime_db().agent_deletions().begin(
                &identity.agent_id,
                identity.revision,
                "fixture",
                false,
            )?;
            Ok((result.clone(), result.0))
        },
    ));
    assert!(futures_util::poll!(request.as_mut()).is_pending());
    drop(request);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    drop(blocked);
    tokio::time::timeout(Duration::from_secs(5), host.shutdown())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(
        host.runtime_db()
            .agent_identities()
            .latest("cancelled-metadata")
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Deleting
    );
    assert!(host
        .bridge()
        .mutation_owner_for("cancelled-metadata", 1)
        .unwrap()
        .capture()
        .is_ok());
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn deletion_metadata_opposite_scope_orders_release_all_owners() {
    let (_home, host) = metadata_test_host();
    let parent = metadata_identity(&host, "a-parent");
    let child = metadata_identity(&host, "z-child");
    let parent_host = host.clone();
    let child_host = host.clone();
    let parent_id = parent.agent_id.clone();
    let child_id = child.agent_id.clone();
    let operations = async {
        tokio::try_join!(
            parent_host.commit_deletion_identity_metadata(
                parent_id.clone(),
                Some(1),
                vec![child_id.clone(), parent_id.clone()],
                move |host| {
                    host.runtime_db().transaction(|_| Ok(()))?;
                    Ok(((), parent))
                },
            ),
            child_host.commit_deletion_identity_metadata(
                child_id.clone(),
                Some(1),
                vec![parent_id.clone(), child_id.clone()],
                move |host| {
                    host.runtime_db().transaction(|_| Ok(()))?;
                    Ok(((), child))
                },
            ),
        )
    };
    tokio::time::timeout(Duration::from_secs(5), operations)
        .await
        .unwrap()
        .unwrap();
    for agent_id in ["a-parent", "z-child"] {
        let owner = host.bridge().mutation_owner_for(agent_id, 1).unwrap();
        assert!(owner.capture().is_ok());
        assert!(owner.try_reserve().is_ok());
        assert!(host.agent_bootstrap_lock(agent_id).try_lock().is_ok());
    }
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[test]
fn home_resource_policy_classifies_real_runtime_output_and_user_files() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("child");
    for name in [
        ".holon",
        "memory",
        "skills",
        "work-items",
        "tool-artifacts",
        "task-output",
    ] {
        std::fs::create_dir_all(home.join(name)).unwrap();
        std::fs::write(home.join(name).join("state"), "runtime-owned").unwrap();
    }
    std::fs::write(home.join("AGENTS.md"), "configuration").unwrap();
    for policy in [
        AgentDeletionPolicy::PreserveProtectedResources,
        AgentDeletionPolicy::DeleteAgentData,
    ] {
        ensure_agent_home_deletion_safe(&home, root.path(), policy).unwrap();
    }
    for name in ["work", "notes", "tmp", "media", "apps", "report.md"] {
        let artifact = home.join(name);
        std::fs::write(&artifact, "user result").unwrap();
        assert!(ensure_agent_home_deletion_safe(
            &home,
            root.path(),
            AgentDeletionPolicy::PreserveProtectedResources,
        )
        .unwrap_err()
        .to_string()
        .contains("unregistered_home_artifact"));
        ensure_agent_home_deletion_safe(&home, root.path(), AgentDeletionPolicy::DeleteAgentData)
            .unwrap();
        assert_eq!(std::fs::read_to_string(&artifact).unwrap(), "user result");
        std::fs::remove_file(artifact).unwrap();
    }
}

#[cfg(holon_lib_test_shard = "d")]
#[test]
fn home_resource_policy_allows_only_empty_user_directories() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("child");
    for name in ["work", "notes", "media", "apps"] {
        let directory = home.join(name);
        std::fs::create_dir_all(&directory).unwrap();
        for policy in [
            AgentDeletionPolicy::PreserveProtectedResources,
            AgentDeletionPolicy::DeleteAgentData,
        ] {
            ensure_agent_home_deletion_safe(&home, root.path(), policy).unwrap();
        }
        let artifact = directory.join("deliverable");
        std::fs::write(&artifact, "user result").unwrap();
        assert!(ensure_agent_home_deletion_safe(
            &home,
            root.path(),
            AgentDeletionPolicy::PreserveProtectedResources,
        )
        .unwrap_err()
        .to_string()
        .contains("unregistered_home_artifact"));
        ensure_agent_home_deletion_safe(&home, root.path(), AgentDeletionPolicy::DeleteAgentData)
            .unwrap();
        assert_eq!(std::fs::read_to_string(&artifact).unwrap(), "user result");
        std::fs::remove_file(artifact).unwrap();
        ensure_agent_home_deletion_safe(
            &home,
            root.path(),
            AgentDeletionPolicy::PreserveProtectedResources,
        )
        .unwrap();
    }
}

#[cfg(holon_lib_test_shard = "d")]
#[test]
fn home_resource_policy_treats_tmp_directory_as_disposable_scratch() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("child");
    let tmp = home.join("tmp");
    std::fs::create_dir_all(tmp.join("nested")).unwrap();
    std::fs::write(tmp.join("scratch.txt"), "stale").unwrap();
    std::fs::write(tmp.join("nested/.hidden"), "stale").unwrap();
    for policy in [
        AgentDeletionPolicy::PreserveProtectedResources,
        AgentDeletionPolicy::DeleteAgentData,
    ] {
        ensure_agent_home_deletion_safe(&home, root.path(), policy).unwrap();
    }
    // A file named tmp is not disposable scratch space.
    std::fs::remove_dir_all(&tmp).unwrap();
    std::fs::write(&tmp, "impostor").unwrap();
    assert!(ensure_agent_home_deletion_safe(
        &home,
        root.path(),
        AgentDeletionPolicy::PreserveProtectedResources,
    )
    .unwrap_err()
    .to_string()
    .contains("unregistered_home_artifact"));
    std::fs::remove_file(&tmp).unwrap();
    #[cfg(unix)]
    {
        // A symlink named tmp must not be classified as a disposable
        // directory, and classification alone must never touch its target.
        let victim = tempfile::tempdir().unwrap();
        std::fs::write(victim.path().join("sentinel"), "keep").unwrap();
        std::os::unix::fs::symlink(victim.path(), &tmp).unwrap();
        assert!(ensure_agent_home_deletion_safe(
            &home,
            root.path(),
            AgentDeletionPolicy::PreserveProtectedResources,
        )
        .unwrap_err()
        .to_string()
        .contains("unregistered_home_artifact"));
        assert_eq!(
            std::fs::read_to_string(victim.path().join("sentinel")).unwrap(),
            "keep"
        );
    }
}

#[cfg(holon_lib_test_shard = "d")]
#[cfg(unix)]
#[test]
fn both_home_policies_reject_symlinks_and_paths_outside_agents_root() {
    let root = tempfile::tempdir().unwrap();
    let victim = tempfile::tempdir().unwrap();
    std::fs::write(victim.path().join("sentinel"), "keep").unwrap();
    let home = root.path().join("child");
    std::os::unix::fs::symlink(victim.path(), &home).unwrap();
    for policy in [
        AgentDeletionPolicy::PreserveProtectedResources,
        AgentDeletionPolicy::DeleteAgentData,
    ] {
        assert!(ensure_agent_home_deletion_safe(&home, root.path(), policy)
            .unwrap_err()
            .to_string()
            .contains("symlink"));
        assert!(
            ensure_agent_home_deletion_safe(victim.path(), root.path(), policy)
                .unwrap_err()
                .to_string()
                .contains("outside agents root")
        );
        assert!(ensure_agent_home_deletion_safe(root.path(), root.path(), policy).is_err());
    }
    assert_eq!(
        std::fs::read_to_string(victim.path().join("sentinel")).unwrap(),
        "keep"
    );
    std::fs::remove_file(&home).unwrap();
    std::os::unix::fs::symlink(victim.path().join("missing"), &home).unwrap();
    for policy in [
        AgentDeletionPolicy::PreserveProtectedResources,
        AgentDeletionPolicy::DeleteAgentData,
    ] {
        assert!(
            ensure_agent_home_deletion_safe(&home, root.path(), policy).is_err(),
            "a dangling symlink is not a missing home"
        );
    }
}

fn retry_job(attempts: u32) -> AgentDeletionJob {
    let now = chrono::DateTime::parse_from_rfc3339("2026-09-19T07:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    AgentDeletionJob {
        deletion_id: "delete_retry_test".into(),
        agent_id: "retry-agent".into(),
        mode: AgentDeletionMode::Delete,
        status: AgentDeletionStatus::RetryableFailed,
        phase: AgentDeletionPhase::Index,
        requested_by: "test".into(),
        expected_identity_revision: 1,
        cascade_supervised_children: false,
        archive_path: None,
        attempts,
        last_error: Some("database is locked".into()),
        failure_kind: None,
        required_input: None,
        abandon_cleanup: None,
        next_attempt_at: None,
        created_at: now,
        updated_at: now,
        completed_at: None,
        residue_verified_at: None,
        workspace_resume: None,
        workspace_conflict: None,
        workspace_conflict_resolution: None,
        workspace_conflict_resolutions: Vec::new(),
        workspace_reverify: None,
        policy_migration: None,
        force_delete_audit: None,
        cleanup_deferred: Vec::new(),
        execution_blockers: Vec::new(),
        quarantine: None,
    }
}

#[cfg(holon_lib_test_shard = "d")]
#[cfg(unix)]
#[tokio::test]
async fn index_purge_interrupted_recovery_preserves_irreversible_guidance() {
    let (_home, host) = metadata_test_host();
    for (agent_id, force_delete) in [
        ("index-purge-parked", false),
        ("index-purge-quarantined", true),
    ] {
        let identity = metadata_identity(&host, agent_id);
        let (mut job, _owner) = metadata_finalization_fixture(&host, &identity).await;
        job.status = AgentDeletionStatus::Running;
        job.phase = AgentDeletionPhase::Index;
        job.last_error = None;
        job.next_attempt_at = None;
        job.attempts = DELETION_MAX_ATTEMPTS - 1;
        // A failed attempt records the purge proof before settlement so the
        // boundary is visible while the phase remains Index.
        job.status = AgentDeletionStatus::RetryableFailed;
        if force_delete {
            job.force_delete_audit = Some(AgentForceDeleteAudit {
                command_leases: Default::default(),
                event_kind: "agent_force_delete_requested".into(),
                deletion_id: job.deletion_id.clone(),
                control_principal: "test".into(),
                declared_caller_agent_id: None,
                target_agent_id: agent_id.into(),
                target_incarnation: identity.incarnation,
                reason: "test".into(),
                requested_at: job.created_at,
                original_sleeping_until: None,
                cascade_supervised_children: false,
                cascade_descendants: Vec::new(),
                disposition_summary: ForceDeleteDispositionSummary {
                    archive_enabled: false,
                    archive_path: None,
                    pending_timers: 0,
                    pending_timer_wakes: 0,
                    active_waits: 0,
                    queued_inputs: 0,
                    pending_deliveries: 0,
                    open_work_items: 0,
                    unfinished_inbound_tasks: 0,
                    had_pending_wake_hint: false,
                    external_root_ids: Vec::new(),
                },
            });
        }
        host.runtime_db().agent_deletions().update(&job).unwrap();
        let mut claimed = job.clone();
        let now = Utc::now();
        claimed.status = AgentDeletionStatus::Running;
        claimed.attempts = job.attempts.saturating_add(1);
        claimed.last_error = None;
        claimed.failure_kind = None;
        claimed.required_input = None;
        claimed.workspace_conflict = None;
        claimed.next_attempt_at = None;
        claimed.updated_at = now;
        assert!(host
            .runtime_db()
            .agent_deletions()
            .claim_due(&claimed, now)
            .unwrap());
        let started = host
            .runtime_db()
            .transaction(|tx| {
                crate::runtime_db::agent_deletion_cleanup::private_history_cleanup_started_tx(
                    tx, agent_id,
                )
            })
            .unwrap();
        assert!(
            started,
            "fixture must retain the irreversible cleanup proof"
        );
        let error = anyhow::anyhow!("deliberate deletion failure at Index");
        let message = deletion_failure_message(&error);
        let residue_retained = host.observed_quarantine_residue_retained(&job);
        settle_deletion_failure(
            &mut claimed,
            &error,
            message,
            now,
            residue_retained,
            started,
        )
        .unwrap();
        host.runtime_db()
            .agent_deletions()
            .update(&claimed)
            .unwrap();
        let settled = host
            .runtime_db()
            .agent_deletions()
            .latest_for_agent(agent_id)
            .unwrap()
            .unwrap();
        if force_delete {
            assert_eq!(settled.status, AgentDeletionStatus::Quarantined);
            assert_eq!(
                settled.required_input,
                Some(AgentDeletionRequiredInput::RetryQuarantined)
            );
            assert!(!settled
                .quarantine
                .as_ref()
                .unwrap()
                .next_action
                .contains("--resolve abandon"));
        } else {
            assert_eq!(settled.status, AgentDeletionStatus::NeedsAttention);
            assert_eq!(
                settled.required_input,
                Some(AgentDeletionRequiredInput::RepairReconcile)
            );
        }
    }
}

#[cfg(holon_lib_test_shard = "d")]
#[test]
fn deletion_retry_delay_is_deterministic_exponential_and_capped() {
    let first = deletion_retry_delay(&retry_job(1));
    assert!(first >= DELETION_RETRY_BASE);
    assert!(first <= Duration::from_millis(312));
    assert_eq!(first, deletion_retry_delay(&retry_job(1)));

    let second = deletion_retry_delay(&retry_job(2));
    assert!(second >= Duration::from_millis(500));
    assert!(second <= Duration::from_millis(625));
    assert!(second > first);

    assert_eq!(deletion_retry_delay(&retry_job(32)), DELETION_RETRY_CAP);
}

#[cfg(holon_lib_test_shard = "d")]
#[test]
fn index_cleanup_removes_row_map_before_fts_rowid_reuse() -> Result<()> {
    let connection = rusqlite::Connection::open_in_memory()?;
    connection.execute_batch(
        "CREATE TABLE memory_documents (
             document_key TEXT PRIMARY KEY,
             agent_id TEXT NOT NULL
         );
         CREATE VIRTUAL TABLE memory_documents_fts USING fts5(
             document_key UNINDEXED,
             body
         );
         CREATE TABLE memory_documents_fts_rows (
             document_key TEXT PRIMARY KEY,
             fts_rowid INTEGER NOT NULL UNIQUE
         );
         CREATE TABLE memory_index_source_state (
             document_key TEXT PRIMARY KEY,
             agent_id TEXT NOT NULL
         );",
    )?;
    let deleted_key = "deleted-agent:message:old";
    connection.execute(
        "INSERT INTO memory_documents (document_key, agent_id) VALUES (?1, 'deleted-agent')",
        [deleted_key],
    )?;
    connection.execute(
        "INSERT INTO memory_documents_fts (document_key, body) VALUES (?1, 'old')",
        [deleted_key],
    )?;
    let deleted_rowid = connection.last_insert_rowid();
    connection.execute(
        "INSERT INTO memory_documents_fts_rows (document_key, fts_rowid) VALUES (?1, ?2)",
        rusqlite::params![deleted_key, deleted_rowid],
    )?;
    connection.execute(
        "INSERT INTO memory_index_source_state (document_key, agent_id)
         VALUES (?1, 'deleted-agent')",
        [deleted_key],
    )?;

    let tx = connection.unchecked_transaction()?;
    delete_agent_memory_index_projection(&tx, "deleted-agent")?;
    tx.commit()?;

    let replacement_key = "replacement-agent:message:new";
    connection.execute(
        "INSERT INTO memory_documents_fts (rowid, document_key, body)
         VALUES (?1, ?2, 'new')",
        rusqlite::params![deleted_rowid, replacement_key],
    )?;
    connection.execute(
        "INSERT INTO memory_documents_fts_rows (document_key, fts_rowid) VALUES (?1, ?2)",
        rusqlite::params![replacement_key, deleted_rowid],
    )?;

    let mapped_key: String = connection.query_row(
        "SELECT document_key FROM memory_documents_fts_rows WHERE fts_rowid = ?1",
        [deleted_rowid],
        |row| row.get(0),
    )?;
    assert_eq!(mapped_key, replacement_key);
    Ok(())
}

#[cfg(holon_lib_test_shard = "d")]
#[test]
fn deletable_home_accepts_plain_directory_inside_root() {
    let root = tempfile::tempdir().unwrap();
    let agents = root.path().join("agents");
    std::fs::create_dir_all(agents.join("alpha")).unwrap();
    ensure_deletable_agent_home(&agents.join("alpha"), &agents).unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[test]
fn deletable_home_rejects_missing_directory() {
    let root = tempfile::tempdir().unwrap();
    let agents = root.path().join("agents");
    std::fs::create_dir_all(&agents).unwrap();
    let err = ensure_deletable_agent_home(&agents.join("missing"), &agents).unwrap_err();
    assert!(err.to_string().contains("inspecting agent home"));
}

#[cfg(holon_lib_test_shard = "d")]
#[test]
fn deletable_home_rejects_plain_file() {
    let root = tempfile::tempdir().unwrap();
    let agents = root.path().join("agents");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(agents.join("alpha"), "not a dir").unwrap();
    let err = ensure_deletable_agent_home(&agents.join("alpha"), &agents).unwrap_err();
    assert!(err.to_string().contains("is not a directory"));
}

#[cfg(holon_lib_test_shard = "d")]
#[cfg(unix)]
#[test]
fn deletable_home_rejects_symlinks_even_when_the_target_is_inside_agents_root() {
    let root = tempfile::tempdir().unwrap();
    let agents = root.path().join("agents");
    std::fs::create_dir(&agents).unwrap();
    for (case, target) in [
        ("inside", agents.join("real-alpha")),
        ("outside", root.path().join("outside")),
    ] {
        std::fs::create_dir(&target).unwrap();
        let home = agents.join(case);
        std::os::unix::fs::symlink(target, &home).unwrap();
        let err = ensure_deletable_agent_home(&home, &agents).unwrap_err();
        assert!(err.to_string().contains("is a symlink"), "{case}: {err}");
    }
}
