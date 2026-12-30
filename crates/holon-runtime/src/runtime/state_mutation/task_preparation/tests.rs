use super::*;
use crate::runtime::{
    resident_task::{TaskFamily, TaskKey},
    tests::support::{context_config, tempdir, StubProvider},
};

#[test]
fn task_preparation_commit_retry_bounds_busy_and_keeps_stale_budget() {
    use crate::runtime_db::RuntimeDbRetryableError;
    use std::time::Duration;

    // Injected busy: a rolled-back definitely-not-committed locked error,
    // the same shape `transaction_once` surfaces on SQLITE_BUSY.
    let busy = anyhow::Error::new(RuntimeDbRetryableError::new(
        "task preparation commit",
        std::path::Path::new("runtime.sqlite"),
        "database is locked",
    ));
    let mut busy_retry = crate::runtime_error::StorageBusyRetry::new();
    let stale_attempts = 1;

    // Three attempts total: two retries with doubling backoff.
    match task_preparation_commit_retry(&busy, stale_attempts, &mut busy_retry) {
        TaskPreparationCommitRetry::BusyBackoff(backoff) => {
            assert_eq!(backoff, Duration::from_millis(50));
        }
        other => panic!("first busy commit must back off, got {other:?}"),
    }
    match task_preparation_commit_retry(&busy, stale_attempts, &mut busy_retry) {
        TaskPreparationCommitRetry::BusyBackoff(backoff) => {
            assert_eq!(backoff, Duration::from_millis(100));
        }
        other => panic!("second busy commit must back off, got {other:?}"),
    }
    // The third busy commit exhausts the budget and propagates.
    assert!(matches!(
        task_preparation_commit_retry(&busy, stale_attempts, &mut busy_retry),
        TaskPreparationCommitRetry::Exhausted
    ));

    // Candidate staleness re-reads up to three reads and never consumes
    // the busy backoff budget.
    let stale = anyhow::Error::new(task_snapshot::TaskPreparationCandidateStale(
        "base revision",
    ));
    let mut busy_retry = crate::runtime_error::StorageBusyRetry::new();
    assert!(matches!(
        task_preparation_commit_retry(&stale, 1, &mut busy_retry),
        TaskPreparationCommitRetry::StaleReRead
    ));
    assert!(matches!(
        task_preparation_commit_retry(&stale, 2, &mut busy_retry),
        TaskPreparationCommitRetry::StaleReRead
    ));
    assert!(matches!(
        task_preparation_commit_retry(&stale, 3, &mut busy_retry),
        TaskPreparationCommitRetry::Exhausted
    ));
    assert_eq!(busy_retry.attempts(), 0);

    // Unrelated errors never retry.
    let unrelated = anyhow::Error::msg("commit rejected");
    let mut busy_retry = crate::runtime_error::StorageBusyRetry::new();
    assert!(matches!(
        task_preparation_commit_retry(&unrelated, 1, &mut busy_retry),
        TaskPreparationCommitRetry::Exhausted
    ));
}

#[tokio::test]
async fn dispatch_prepare_commits_after_transient_busy_retries() -> Result<()> {
    let home = tempdir()?;
    let runtime = RuntimeHandle::new(
        "busy-retry-task-owner",
        home.path().into(),
        None::<crate::types::WorkspaceEntry>,
        String::new(),
        Arc::new(StubProvider::new("unused")),
        "busy-retry-task-owner".into(),
        context_config(),
    )?;
    let source = runtime
        .enqueue(MessageEnvelope::new(
            "busy-retry-task-owner",
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "survives transient busy".into(),
            },
        ))
        .await?;
    let mut mutation = runtime.begin_mutation().await?;
    let request = TaskCaptureRequest {
        recovery_source_ids: std::collections::BTreeSet::from([source.id]),
        ..TaskCaptureRequest::current()
    };
    let at = runtime.now();
    let db_path = runtime.inner.runtime_db.path().to_path_buf();
    busy_injection::arm(&db_path, 2);
    mutation.prepare_dispatch_tasks(&request, Some(at)).await?;
    // Two injected busy commits were absorbed by the bounded retry loop
    // (two retries, exponential backoff) and the third attempt committed.
    assert_eq!(busy_injection::commit_attempts(&db_path), 3);
    busy_injection::arm(&db_path, 0);
    let prepared = mutation.capture_published_root()?;
    assert!(prepared.tasks.is_some());
    Ok(())
}

#[tokio::test]
async fn dispatch_prepare_aborts_when_busy_retries_exhaust() -> Result<()> {
    let home = tempdir()?;
    let runtime = RuntimeHandle::new(
        "busy-exhausted-task-owner",
        home.path().into(),
        None::<crate::types::WorkspaceEntry>,
        String::new(),
        Arc::new(StubProvider::new("unused")),
        "busy-exhausted-task-owner".into(),
        context_config(),
    )?;
    let source = runtime
        .enqueue(MessageEnvelope::new(
            "busy-exhausted-task-owner",
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "aborts after exhausted busy".into(),
            },
        ))
        .await?;
    let mut mutation = runtime.begin_mutation().await?;
    let request = TaskCaptureRequest {
        recovery_source_ids: std::collections::BTreeSet::from([source.id]),
        ..TaskCaptureRequest::current()
    };
    let at = runtime.now();
    // More busy commits than the shared retry budget: exactly three
    // attempts run, then the loop propagates the busy error (aborted).
    let db_path = runtime.inner.runtime_db.path().to_path_buf();
    busy_injection::arm(&db_path, 9);
    let error = mutation
        .prepare_dispatch_tasks(&request, Some(at))
        .await
        .unwrap_err();
    assert_eq!(busy_injection::commit_attempts(&db_path), 3);
    busy_injection::arm(&db_path, 0);
    assert!(
        error
            .chain()
            .any(|cause| cause.is::<crate::runtime_db::RuntimeDbRetryableError>()),
        "exhausted busy must propagate the retryable storage error: {error:#}"
    );
    let descriptor = crate::runtime_error::describe_runtime_error(&error);
    assert_eq!(descriptor.code, "runtime_db_busy");
    assert!(descriptor.retryable);
    assert_eq!(
        descriptor.domain,
        crate::runtime_error::RuntimeErrorDomain::Storage
    );
    assert!(descriptor.recovery_hint.is_some());
    // The write context supplies the operation; the injected busy error
    // carries no phase evidence, so the default phase applies.
    assert!(descriptor.safe_context.contains_key("operation"));
    assert!(descriptor.safe_context.contains_key("phase"));
    assert_eq!(
        descriptor.safe_context["persistence_certainty"],
        "definitely_not_committed"
    );
    Ok(())
}

#[tokio::test]
async fn dispatch_reuses_recovery_sources_after_clock_advance_without_loading_tasks() -> Result<()>
{
    let home = tempdir()?;
    let runtime = RuntimeHandle::new(
        "clock-task-owner",
        home.path().into(),
        None::<crate::types::WorkspaceEntry>,
        String::new(),
        Arc::new(StubProvider::new("unused")),
        "clock-task-owner".into(),
        context_config(),
    )?;
    let source = runtime
        .enqueue(MessageEnvelope::new(
            "clock-task-owner",
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "unchanged recovery source".into(),
            },
        ))
        .await?;
    let mut mutation = runtime.begin_mutation().await?;
    let request = TaskCaptureRequest {
        recovery_source_ids: std::collections::BTreeSet::from([source.id]),
        ..TaskCaptureRequest::current()
    };
    let at = runtime.now();
    mutation.prepare_dispatch_tasks(&request, Some(at)).await?;
    let prepared = mutation.capture_published_root()?;
    let coverage = prepared.tasks.as_ref().unwrap().coverage();
    let observation = &coverage.recovery_sources[request.recovery_source_ids.first().unwrap()];
    assert!(observation.time_independent);
    let mut mixed = coverage.clone();
    for anchor in [serde_json::Value::Null, serde_json::json!("legacy-anchor")] {
        let mut legacy = serde_json::to_value(observation)?;
        legacy.as_object_mut().unwrap().remove("time_independent");
        legacy["paused_replays"] = serde_json::json!({
            "legacy-result": {
                "recovery_epoch": 1, "root_is_charged": true,
                "interrupted_anchor": anchor
            }
        });
        mixed
            .recovery_sources
            .insert("legacy".into(), serde_json::from_value(legacy)?);
        let sources = mixed.recovery_sources.keys().cloned().collect();
        mixed.recovery_sources_prepared_at(&sources, Some(at))?;
        let error = mixed
            .recovery_sources_prepared_at(&sources, Some(at + chrono::Duration::seconds(1)))
            .unwrap_err();
        assert!(matches!(
            error.downcast_ref::<TaskReadError>(),
            Some(TaskReadError::RecoveryTimeNotPrepared(_))
        ));
    }
    let mut malformed = mixed.recovery_sources["legacy"].clone();
    malformed.time_independent = true;
    mixed.recovery_sources.insert("legacy".into(), malformed);
    assert!(mixed
        .recovery_sources_prepared_at(
            &std::collections::BTreeSet::from(["legacy".into()]),
            Some(at)
        )
        .is_err());
    let error = coverage
        .recovery_sources_prepared_at(
            &std::collections::BTreeSet::from(["missing".into()]),
            Some(at),
        )
        .unwrap_err();
    assert!(matches!(
        error.downcast_ref::<TaskReadError>(),
        Some(TaskReadError::IncompleteRecoverySource(id)) if id == "missing"
    ));
    runtime.inner.runtime_db.transaction(|tx| {
        tx.execute_batch("ALTER TABLE tasks RENAME TO tasks_capture_forbidden")?;
        Ok(())
    })?;
    for later in [
        at + chrono::Duration::milliseconds(1),
        at + chrono::Duration::days(1),
    ] {
        mutation
            .prepare_dispatch_tasks(&request, Some(later))
            .await?;
        let reused = mutation.capture_published_root()?;
        assert_eq!(prepared.token, reused.token);
        assert_eq!(
            reused.tasks.as_ref().unwrap().coverage().recovery_at,
            Some(at)
        );
        assert!(Arc::ptr_eq(
            prepared.tasks.as_ref().unwrap(),
            reused.tasks.as_ref().unwrap()
        ));
        mutation.capture_tasks(&request)?;
    }
    Ok(())
}

#[tokio::test]
async fn named_task_prepare_publishes_once_and_pure_capture_never_queries_tasks() -> Result<()> {
    let home = tempdir()?;
    let runtime = RuntimeHandle::new(
        "task-owner",
        home.path().into(),
        None::<crate::types::WorkspaceEntry>,
        String::new(),
        Arc::new(StubProvider::new("unused")),
        "task-owner".into(),
        context_config(),
    )?;
    // A state-only acknowledgement explicitly leaves this domain unprepared.
    let root = runtime.inner.mutation_owner.capture()?.unwrap();
    let mut reservation = runtime.inner.mutation_owner.reserve().await?;
    reservation.begin(crate::ids::audit_event_id())?;
    reservation.committed_prepared_with_domains(
        root.state.clone(),
        root.episodes.clone(),
        root.scheduler_observer.clone(),
        root.work.clone(),
        None,
    )?;
    reservation.publish(root.state.clone())?;
    drop(reservation);
    let mut mutation = runtime.begin_mutation().await?;
    assert!(mutation
        .capture_tasks(&TaskCaptureRequest::current())
        .is_err());
    mutation
        .prepare_owner_task_request(&TaskCaptureRequest::current())
        .await?;
    let prepared = mutation.capture_published_root()?;
    assert!(prepared.tasks.is_some());
    mutation
        .prepare_owner_task_request(&TaskCaptureRequest::current())
        .await?;
    assert_eq!(prepared.token, mutation.capture_published_root()?.token);
    runtime.inner.runtime_db.transaction(|tx| {
        tx.execute_batch("ALTER TABLE tasks RENAME TO tasks_capture_forbidden")?;
        Ok(())
    })?;
    let captured = mutation.capture_tasks(&TaskCaptureRequest::current())?;
    assert!(captured.records.is_empty());
    assert!(captured
        .lookup(&TaskKey::new(TaskFamily::Task, "never-observed"))
        .is_err());
    Ok(())
}

#[tokio::test]
async fn dispatch_task_preparation_omits_unrequested_history_and_preserves_published_window(
) -> Result<()> {
    use crate::types::{TaskKind, TaskRecord, TaskStatus};

    let home = tempdir()?;
    let runtime = RuntimeHandle::new(
        "dispatch-task-owner",
        home.path().into(),
        None::<crate::types::WorkspaceEntry>,
        String::new(),
        Arc::new(StubProvider::new("unused")),
        "dispatch-task-owner".into(),
        context_config(),
    )?;
    let at = chrono::Utc::now();
    let active = TaskRecord {
        id: "dispatch-active".into(),
        agent_id: "dispatch-task-owner".into(),
        kind: TaskKind::CommandTask,
        status: TaskStatus::Queued,
        created_at: at,
        updated_at: at,
        parent_message_id: None,
        work_item_id: None,
        summary: None,
        detail: None,
        recovery: None,
    };
    let terminal = TaskRecord {
        id: "dispatch-terminal".into(),
        status: TaskStatus::Cancelled,
        ..active.clone()
    };
    runtime
        .persist_task_transition(&active, "task_queued")
        .await?;
    runtime
        .persist_task_transition(&terminal, "task_cancelled")
        .await?;

    let root = runtime.inner.mutation_owner.capture()?.unwrap();
    let mut reservation = runtime.inner.mutation_owner.reserve().await?;
    reservation.begin(crate::ids::audit_event_id())?;
    reservation.committed_prepared_with_domains(
        root.state.clone(),
        root.episodes.clone(),
        root.scheduler_observer.clone(),
        root.work.clone(),
        None,
    )?;
    reservation.publish(root.state.clone())?;
    drop(reservation);

    let lease = runtime.register_task_query(super::super::super::task_queries::TaskQuerySpec {
        output_task_ids: &["dispatch-missing"],
        ..Default::default()
    })?;
    let missing = TaskKey::new(TaskFamily::Task, "dispatch-missing");
    let terminal_key = TaskKey::new(TaskFamily::Task, &terminal.id);
    let request = super::super::super::task_reads::active_task_request();
    let mut mutation = runtime.begin_mutation().await?;
    mutation.prepare_dispatch_tasks(&request, None).await?;
    let prepared = mutation.capture_published_root()?;
    let tasks = prepared.tasks.as_ref().unwrap();
    assert!(tasks.coverage().active_task_ids.contains(&active.id));
    assert!(tasks.coverage().unsettled_complete);
    assert!(tasks.coverage().unsettled_result_ids.is_empty());
    assert_eq!(tasks.coverage().terminal.limit, 0);
    assert!(!tasks.coverage().terminal.is_exhaustive);
    assert!(!tasks.coverage().observations.contains_key(&terminal_key));
    assert!(tasks
        .capture_query(lease.selection())?
        .lookup(&missing)?
        .is_none());
    mutation.prepare_dispatch_tasks(&request, None).await?;
    assert_eq!(prepared.token, mutation.capture_published_root()?.token);

    let unrelated =
        runtime.register_task_query(super::super::super::task_queries::TaskQuerySpec {
            reply_message_ids: &["unprepared-reply"],
            ..Default::default()
        })?;
    assert!(tasks.capture_query(unrelated.selection()).is_err());
    mutation.prepare_context_tasks(&request).await?;
    assert_eq!(prepared.token, mutation.capture_published_root()?.token);
    drop(unrelated);

    let history = TaskCaptureRequest::current();
    mutation.prepare_dispatch_tasks(&history, None).await?;
    let mut requested = request;
    requested
        .required_keys
        .insert(TaskKey::new(TaskFamily::Task, "new-exact-observation"));
    mutation.prepare_dispatch_tasks(&requested, None).await?;
    let published = mutation.capture_published_root()?;
    let tasks = published.tasks.as_ref().unwrap();
    assert_eq!(tasks.coverage().terminal.limit, history.terminal_limit);
    assert!(tasks.capture(&history)?.lookup(&terminal_key)?.is_some());
    assert!(tasks
        .capture_query(lease.selection())?
        .lookup(&missing)?
        .is_none());
    Ok(())
}

#[tokio::test]
async fn live_query_request_drops_prior_coverage_role_at_the_next_actual_task_ack() -> Result<()> {
    let home = tempdir()?;
    let runtime = RuntimeHandle::new(
        "task-query-owner",
        home.path().into(),
        None::<crate::types::WorkspaceEntry>,
        String::new(),
        Arc::new(StubProvider::new("unused")),
        "task-query-owner".into(),
        context_config(),
    )?;
    let lease = runtime.register_task_query(super::super::super::task_queries::TaskQuerySpec {
        output_task_ids: &["original-exact-query"],
        ..Default::default()
    })?;
    let mut mutation = runtime.begin_mutation().await?;
    mutation.prepare_owner_task_query(&lease).await?;
    let key = TaskKey::new(TaskFamily::Task, "original-exact-query");
    assert!(mutation
        .tasks
        .as_ref()
        .unwrap()
        .coverage()
        .required_keys
        .contains(&key));
    let (request, material) = mutation.owner_task_load_request()?;
    assert!(request.capture.required_keys.contains(&key));
    drop((request, material, mutation, lease));
    let mutation = runtime.begin_mutation().await?;
    assert!(
        mutation
            .tasks
            .as_ref()
            .unwrap()
            .coverage()
            .required_keys
            .contains(&key),
        "old published observation remains until an actual writer replaces it"
    );
    let (request, material) = mutation.owner_task_load_request()?;
    assert!(
        !request.capture.required_keys.contains(&key),
        "an old coverage selector is not current query authority"
    );
    drop((request, material, mutation));
    let at = chrono::Utc::now();
    let actual = crate::types::TaskRecord {
        id: "actual-next-task".into(),
        agent_id: "task-query-owner".into(),
        kind: crate::types::TaskKind::CommandTask,
        status: crate::types::TaskStatus::Queued,
        created_at: at,
        updated_at: at,
        parent_message_id: None,
        work_item_id: None,
        summary: None,
        detail: None,
        recovery: None,
    };
    runtime
        .persist_task_transition(&actual, "task_queued")
        .await?;
    let root = runtime.inner.mutation_owner.capture()?.unwrap();
    assert!(!root
        .tasks
        .as_ref()
        .unwrap()
        .coverage()
        .required_keys
        .contains(&key));
    assert!(runtime
        .capture_current_task_record("actual-next-task")?
        .record()
        .is_some());
    Ok(())
}

#[tokio::test]
async fn task_query_lease_cannot_prepare_another_runtime_owner() -> Result<()> {
    let first = tempdir()?;
    let second = tempdir()?;
    let build = |home: &std::path::Path, id: &str| {
        RuntimeHandle::new(
            id,
            home.into(),
            None::<crate::types::WorkspaceEntry>,
            String::new(),
            Arc::new(StubProvider::new("unused")),
            id.into(),
            context_config(),
        )
    };
    let original = build(first.path(), "original-query-owner")?;
    let other = build(second.path(), "other-query-owner")?;
    let lease = original.register_task_query(super::super::super::task_queries::TaskQuerySpec {
        output_task_ids: &["exact-task"],
        ..Default::default()
    })?;
    let mut mutation = other.begin_mutation().await?;
    let before = mutation.capture_published_root()?.token;
    let error = mutation
        .prepare_owner_task_query(&lease)
        .await
        .err()
        .context("another owner accepted a foreign query lease")?;
    assert!(error.to_string().contains("another runtime scope or owner"));
    assert_eq!(mutation.capture_published_root()?.token, before);
    Ok(())
}
