use super::*;
use crate::host::AgentStateReadProjection;
use crate::runtime::tests::support::{host_backed_test_runtime, LifecycleHarness};
use crate::runtime_db::{RuntimeDbReadScope, RuntimeDbRetryableError};
use crate::types::{ExternalTriggerRecord, TimerRecord};
use std::time::{Duration, Instant};

fn projection_value(projection: &AgentStateReadProjection) -> serde_json::Value {
    let agent = &projection.agent;
    serde_json::json!({
        "source": projection.source.as_str(),
        "agent": agent.agent,
        "identity": agent.identity,
        "posture": agent.scheduling_posture,
        "count": agent.active_task_count,
        "lifecycle": agent.lifecycle,
        "model": agent.model,
        "closure": agent.closure,
        "queue": {
            "current": agent.work_queue.current,
            "queued_blocked": agent.work_queue.queued_blocked,
            "items": agent.work_queue.items,
            "current_runnable": agent.work_queue.current_runnable,
            "triggered_blocked": agent.work_queue.triggered_blocked,
            "queued_runnable": agent.work_queue.queued_runnable,
            "yielded": agent.work_queue.yielded,
            "waiting_for_operator": agent.work_queue.waiting_for_operator,
            "blocked": agent.work_queue.blocked,
            "completing": agent.work_queue.completing,
            "completed_recent": agent.work_queue.completed_recent,
        },
        "tasks": projection.tasks,
        "timers": projection.timers,
        "triggers": projection.external_triggers,
        "waits": projection.waits,
    })
}

async fn clear_current_for_scoped_host_read(runtime: &RuntimeHandle) {
    let root = runtime.inner.mutation_owner.capture().unwrap().unwrap();
    let mut reservation = runtime.inner.mutation_owner.reserve().await.unwrap();
    reservation
        .begin("scoped-host-unprepared-current".into())
        .unwrap();
    reservation
        .committed_prepared_domains(
            root.state.clone(),
            root.episodes.clone(),
            root.scheduler_observer.clone(),
            root.work.clone(),
            root.tasks.clone(),
            root.scheduling.clone(),
            root.queue_posture,
            root.scheduler_events,
        )
        .unwrap();
    let unprepared = reservation.publish(root.state.clone()).unwrap();
    assert!(unprepared.current.is_none());
}

fn child_identity(id: &str, parent: &str) -> crate::types::AgentIdentityRecord {
    crate::types::AgentIdentityRecord::new(
        id,
        crate::types::AgentKind::Child,
        crate::types::AgentVisibility::Private,
        crate::types::AgentOwnership::ParentSupervised,
        crate::types::AgentProfilePreset::PrivateChild,
        Some(parent.to_owned()),
        None,
    )
}

fn child_task(id: &str, owner: &str, status: &str, background: bool) -> TaskRecord {
    serde_json::from_value(serde_json::json!({
        "id": id, "agent_id": owner, "kind": "command_task", "status": status,
        "created_at": Utc::now(), "updated_at": Utc::now(),
        "detail": if background {
            serde_json::json!({"wait_policy": "background"})
        } else {
            serde_json::json!({"wait_policy": "blocking"})
        },
    }))
    .unwrap()
}

fn write_cold_task_fixture(host: &crate::host::RuntimeHost, task: &TaskRecord) {
    use crate::runtime::{
        resident_input_evidence::InputEvidenceScope,
        resident_task::{TaskCaptureRequest, TaskFamily, TaskKey},
    };
    use crate::runtime_db::task_snapshot::{
        prepare_task_write_tx, register_task_writes_tx, TaskDomainLoadRequest,
    };

    let db = host.runtime_db();
    let owner = db
        .agent_identities()
        .latest(&task.agent_id)
        .unwrap()
        .unwrap();
    let state = db.agent_states().latest(&task.agent_id).unwrap().unwrap();
    let scope = InputEvidenceScope {
        agent_id: task.agent_id.clone(),
        identity_incarnation: owner.incarnation,
    };
    let keys = std::collections::BTreeSet::from([TaskKey::new(TaskFamily::Task, &task.id)]);
    // The writer finalizes complete active metadata, not the scoped reader's
    // one-key selection. Use its existing configured allowance.
    let limits = host.bridge().input_evidence_budget().unwrap().limits();
    let (record_limit, byte_limit) = TaskDomainLoadRequest::bounded_material_limits(
        usize::try_from(limits.record_limit).unwrap(),
        8 * 1024 * 1024,
    );
    let request = TaskDomainLoadRequest {
        query: Default::default(),
        capture: TaskCaptureRequest {
            include_active: false,
            include_unsettled: false,
            terminal_limit: 0,
            recovery_source_ids: Default::default(),
            required_keys: keys.clone(),
        },
        recovery_at: None,
        record_limit,
        byte_limit,
    };
    db.transaction(|tx| {
        let proof = prepare_task_write_tx(tx, &scope, &keys)?;
        crate::runtime_db::repositories::upsert_task_tx(tx, task)?;
        register_task_writes_tx(tx, &proof, &keys, &state, &request)?;
        Ok(())
    })
    .unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn explicit_child_summary_does_not_decode_out_of_scope_task_payloads() {
    let (_home, host, parent) = host_backed_test_runtime().await;
    let parent_id = parent.agent_id().await.unwrap();
    let identity = child_identity("payload-isolation-child", &parent_id);
    host.append_agent_identity(&identity).unwrap();
    let child = host.get_or_create_agent(&identity.agent_id).await.unwrap();
    drop(child.operator_state_read_projection(10, 10).await.unwrap());

    // A loaded child uses its prepared publication, not synthetic SQL
    // history belonging to terminal tasks or a different owner.
    for (owner, status) in [
        (identity.agent_id.as_str(), "completed"),
        (identity.agent_id.as_str(), "failed"),
        (identity.agent_id.as_str(), "cancelled"),
        (identity.agent_id.as_str(), "interrupted"),
        ("unrelated-owner", "running"),
    ] {
        let id = format!("{owner}-{status}");
        host.runtime_db()
            .tasks()
            .upsert(&child_task(&id, owner, status, false))
            .unwrap();
        host.runtime_db()
            .connection()
            .unwrap()
            .execute(
                "UPDATE tasks SET payload_json = '{}' WHERE task_id = ?1",
                [&id],
            )
            .unwrap();
    }
    let projection = host.child_agent_summaries(&parent_id).await;
    assert!(
        projection.is_ok(),
        "child summary decoded unrelated or terminal history: {:?}",
        projection.err()
    );
    host.shutdown().await.unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn explicit_cold_child_summary_preserves_active_owner_and_nonblocking_task_semantics() {
    let (_home, host, parent) = host_backed_test_runtime().await;
    let parent_id = parent.agent_id().await.unwrap();
    let mut children = Vec::new();
    for id in ["active-unloaded-child", "other-active-unloaded-child"] {
        let identity = child_identity(id, &parent_id);
        host.append_agent_identity(&identity).unwrap();
        let mut state = AgentState::new(id);
        state.status = AgentStatus::AwakeIdle;
        state.turn_index = 1;
        state.last_turn_terminal = Some(crate::types::TurnTerminalRecord {
            turn_id: format!("{id}-completed-turn"),
            turn_index: 1,
            kind: crate::types::TurnTerminalKind::Completed,
            reason: None,
            last_assistant_message: None,
            no_brief_reason: None,
            checkpoint: None,
            completed_at: Utc::now(),
            duration_ms: 1,
        });
        host.runtime_db()
            .agent_states()
            .upsert_for_fixture(&state)
            .unwrap();
        for index in 0..17 {
            let brief: crate::types::BriefRecord = serde_json::from_value(serde_json::json!({
                "id": format!("{id}-brief-{index}"), "agent_id": id,
                "kind": if index % 2 == 0 { "ack" } else { "failure" },
                "text": format!("brief-{index}"),
                "created_at": Utc::now() + chrono::Duration::milliseconds(index),
            }))
            .unwrap();
            // Cold Summary selects qualified Input facts, not raw history.
            host.runtime_db()
                .evidence()
                .append_brief_in_scope(
                    &resident_input_evidence::InputEvidenceScope {
                        agent_id: id.to_owned(),
                        identity_incarnation: identity.incarnation,
                    },
                    &brief,
                    &[],
                )
                .unwrap();
        }
        // Legacy blocking flags must not override current background-only
        // semantics. This oldest task also guards against history limits.
        write_cold_task_fixture(
            &host,
            &child_task(&format!("{id}-blocker"), id, "queued", false),
        );
        for index in 0..128 {
            write_cold_task_fixture(
                &host,
                &child_task(
                    &format!("{id}-background-{index}"),
                    id,
                    ["queued", "running", "cancelling"][index % 3],
                    true,
                ),
            );
        }
        let mut foreign = child_task(
            &format!("{id}-foreign-link"),
            &parent_id,
            "cancelling",
            false,
        );
        foreign.detail = Some(serde_json::json!({"child_agent_id": id}));
        write_cold_task_fixture(&host, &foreign);
        children.push(id);
    }
    for (status, active) in [
        ("queued", true),
        ("running", true),
        ("cancelling", true),
        ("completed", false),
        ("failed", false),
        ("cancelled", false),
        ("interrupted", false),
    ] {
        for id in &children {
            write_cold_task_fixture(
                &host,
                &child_task(&format!("{id}-status-{status}"), id, status, false),
            );
        }
        let summaries = host.child_agent_summaries(&parent_id).await.unwrap();
        assert_eq!(summaries.len(), 2);
        for child in &summaries {
            assert_eq!(child.observability.blocked_reason, None, "{status}");
            assert_eq!(
                child.observability.phase,
                crate::types::ChildAgentPhase::Waiting
            );
            assert_eq!(child.active_task_count, 129 + usize::from(active));
            assert_eq!(
                child.observability.last_progress_brief.as_deref(),
                Some("brief-16")
            );
            assert_eq!(
                child.observability.last_result_brief.as_deref(),
                Some("brief-15")
            );
        }
        for id in &children {
            assert!(host.try_get_loaded_runtime(id).await.is_none());
        }
        if active {
            for id in &children {
                let mut task = host
                    .runtime_db()
                    .tasks()
                    .latest(&format!("{id}-status-{status}"))
                    .unwrap()
                    .unwrap();
                task.status = child_task("status", id, "completed", false).status;
                write_cold_task_fixture(&host, &task);
            }
        }
    }
    // One old active task behind 128 newer terminal records must still
    // keep a completed child nonterminal; do not read latest N then filter.
    for id in &children {
        for index in 0..128 {
            write_cold_task_fixture(
                &host,
                &child_task(&format!("{id}-background-{index}"), id, "completed", true),
            );
        }
    }
    for status in ["queued", "completed"] {
        for id in &children {
            let mut task = host
                .runtime_db()
                .tasks()
                .latest(&format!("{id}-blocker"))
                .unwrap()
                .unwrap();
            task.status = child_task("status", id, status, false).status;
            write_cold_task_fixture(&host, &task);
        }
        let summaries = host.child_agent_summaries(&parent_id).await.unwrap();
        for child in summaries {
            assert_eq!(child.active_task_count, usize::from(status == "queued"));
            assert_eq!(
                child.observability.phase,
                if status == "queued" {
                    crate::types::ChildAgentPhase::Waiting
                } else {
                    crate::types::ChildAgentPhase::Terminal
                }
            );
        }
    }
    host.shutdown().await.unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn scoped_loaded_projection_uses_resident_cut_not_unpublished_memory_or_sql() {
    let (_home, host, runtime) = host_backed_test_runtime().await;
    // Freeze scheduler writers as well as resource refresh across both reads.
    runtime.wait_for_bootstrap().await.unwrap();
    let run_loop = runtime.inner.run_loop_test_gate.write().await;
    runtime.await_initial_resources().await;
    let refresh = runtime.hold_resource_refresh_for_test().await.unwrap();
    let agent_id = runtime.agent_id().await.unwrap();
    drop(
        runtime
            .operator_state_read_projection(10, 10)
            .await
            .unwrap(),
    );
    runtime.inner.agent.lock().await.state.pending = 123;
    let task: TaskRecord = serde_json::from_value(serde_json::json!({
        "id": "sql-only-task", "agent_id": agent_id,
        "kind": "command_task", "status": "running",
        "created_at": Utc::now(), "updated_at": Utc::now(),
    }))
    .unwrap();
    let timer: TimerRecord = serde_json::from_value(serde_json::json!({
        "id": "sql-only-timer", "agent_id": agent_id,
        "created_at": Utc::now(), "duration_ms": 1000, "repeat": false,
    }))
    .unwrap();
    runtime.inner.storage.append_task(&task).unwrap();
    runtime.inner.storage.append_timer(&timer).unwrap();
    let trigger: ExternalTriggerRecord = serde_json::from_value(serde_json::json!({
        "external_trigger_id": "scoped-trigger", "target_agent_id": agent_id,
        "scope": "agent", "delivery_mode": "wake_hint", "token_hash": "test-only",
        "status": "active", "created_at": Utc::now(), "delivery_count": 0,
    }))
    .unwrap();
    runtime
        .inner
        .storage
        .append_external_trigger(&trigger)
        .unwrap();
    let child = crate::types::AgentIdentityRecord::new(
        "scoped-loaded-child",
        crate::types::AgentKind::Child,
        crate::types::AgentVisibility::Private,
        crate::types::AgentOwnership::ParentSupervised,
        crate::types::AgentProfilePreset::PrivateChild,
        Some(agent_id.clone()),
        Some("scoped-child-task".into()),
    );
    host.append_agent_identity(&child).unwrap();
    let child = host.get_or_create_agent(&child.agent_id).await.unwrap();
    child.wait_for_bootstrap().await.unwrap();
    let child_loop = child.inner.run_loop_test_gate.write().await;
    child.await_initial_resources().await;
    let child_refresh = child.hold_resource_refresh_for_test().await.unwrap();
    drop(child.operator_state_read_projection(10, 10).await.unwrap());
    child.inner.agent.lock().await.state.current_work_item_id =
        Some("memory-only-child-work".into());
    child
        .inner
        .agent
        .lock()
        .await
        .state
        .working_memory
        .current_working_memory
        .current_work_item_id = Some("memory-only-child-work".into());

    let root = runtime.inner.mutation_owner.capture().unwrap().unwrap();
    let scoped_db = host.runtime_db().with_read_scope(RuntimeDbReadScope::new(
        Instant::now() + Duration::from_secs(30),
    ));
    let read_host = host.clone();
    let read_id = agent_id.clone();
    let handle = Handle::current();
    let scoped = tokio::task::spawn_blocking(move || {
        read_host.operator_agent_state_projection_scoped(&read_id, 10, 10, &scoped_db, &handle)
    })
    .await
    .unwrap()
    .unwrap();
    assert!(Arc::ptr_eq(
        &root,
        &runtime.inner.mutation_owner.capture().unwrap().unwrap()
    ));
    assert_ne!(scoped.agent.agent.pending, 123);
    assert!(scoped.tasks.iter().all(|task| task.id != "sql-only-task"));
    assert!(scoped
        .timers
        .iter()
        .all(|timer| timer.id != "sql-only-timer"));
    assert!(scoped
        .external_triggers
        .iter()
        .all(|record| record.external_trigger_id != trigger.external_trigger_id));
    let ordinary = host
        .operator_agent_state_projection(&agent_id, 10, 10)
        .await
        .unwrap();
    assert_eq!(projection_value(&scoped), projection_value(&ordinary));
    drop((refresh, child_refresh, run_loop, child_loop));
    host.shutdown().await.unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn scoped_host_first_loaded_state_does_not_observe_or_publish_children() {
    let (_home, host, runtime) = host_backed_test_runtime().await;
    // Hold execution and refresh while comparing the observer's original cut.
    runtime.wait_for_bootstrap().await.unwrap();
    let run_loop = runtime.inner.run_loop_test_gate.write().await;
    runtime.await_initial_resources().await;
    let refresh = runtime.hold_resource_refresh_for_test().await.unwrap();
    let agent_id = runtime.agent_id().await.unwrap();
    let identity = child_identity("scoped-first-read-child", &agent_id);
    host.append_agent_identity(&identity).unwrap();
    let child = host.get_or_create_agent(&identity.agent_id).await.unwrap();
    child.wait_for_bootstrap().await.unwrap();
    let child_loop = child.inner.run_loop_test_gate.write().await;
    child.await_initial_resources().await;
    let child_refresh = child.hold_resource_refresh_for_test().await.unwrap();
    // Do not warm either runtime through the ordinary test-only State read.
    clear_current_for_scoped_host_read(&runtime).await;
    clear_current_for_scoped_host_read(&child).await;
    let before = runtime.inner.mutation_owner.capture().unwrap().unwrap();
    let child_before = child.inner.mutation_owner.capture().unwrap().unwrap();
    let event_cursors = [&before, &child_before].map(|root| {
        host.runtime_db()
            .transaction(|tx| {
                crate::runtime_db::current_query::event_cursor(
                    tx,
                    &super::resident_input_evidence::InputEvidenceScope {
                        agent_id: root.state.id.clone(),
                        identity_incarnation: root.token.identity_incarnation,
                    },
                )
            })
            .unwrap()
    });

    for _ in 0..2 {
        let db = host.runtime_db().with_read_scope(RuntimeDbReadScope::new(
            Instant::now() + Duration::from_secs(30),
        ));
        let reader = host.clone();
        let read_id = agent_id.clone();
        let handle = Handle::current();
        let projection = tokio::task::spawn_blocking(move || {
            reader.operator_agent_state_projection_scoped(&read_id, 10, 10, &db, &handle)
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!(
            projection.source,
            crate::host::AgentStateProjectionSource::Loaded
        );
        assert_eq!(projection.agent.agent.id, agent_id);
        let after = runtime.inner.mutation_owner.capture().unwrap().unwrap();
        let child_after = child.inner.mutation_owner.capture().unwrap().unwrap();
        for (reader, original, current, event_cursor) in [
            (&runtime, &before, &after, event_cursors[0]),
            (&child, &child_before, &child_after, event_cursors[1]),
        ] {
            assert!(Arc::ptr_eq(original, current));
            assert!(current.current.is_none());
            assert_eq!(original.state, current.state);
            assert!(Arc::ptr_eq(
                original.scheduling.as_ref().unwrap(),
                current.scheduling.as_ref().unwrap()
            ));
            let observed = reader
                .capture_observer_root_async(host.runtime_db())
                .await
                .unwrap();
            let query = observed
                .current
                .as_ref()
                .and_then(|current| current.query.as_ref())
                .unwrap();
            assert_eq!(query.scope.agent_id, current.state.id);
            assert_eq!(query.identity.agent_id, current.state.id);
            assert_eq!(query.event_cursor, event_cursor);
            assert_eq!(
                query.selection,
                crate::runtime_db::current_query::CurrentSelection {
                    events_after: Some(event_cursor),
                    ..Default::default()
                },
            );
        }
    }
    drop((refresh, child_refresh, run_loop, child_loop));
    host.shutdown().await.unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn scoped_host_unprepared_current_ignores_owner_but_honors_cancellation_and_deadline() {
    let (_home, host, runtime) = host_backed_test_runtime().await;
    runtime.await_initial_resources().await;
    let refresh = runtime.hold_resource_refresh_for_test().await.unwrap();
    let agent_id = runtime.agent_id().await.unwrap();
    clear_current_for_scoped_host_read(&runtime).await;
    let unprepared = runtime.inner.mutation_owner.capture().unwrap().unwrap();
    let reservation = runtime.inner.mutation_owner.reserve().await.unwrap();
    for expired in [false, true] {
        let scope = RuntimeDbReadScope::new(if expired {
            Instant::now() - Duration::from_millis(1)
        } else {
            Instant::now() + Duration::from_secs(30)
        });
        if !expired {
            scope.cancel();
        }
        let db = host.runtime_db().with_read_scope(scope.clone());
        let reader = host.clone();
        let read_id = agent_id.clone();
        let handle = Handle::current();
        let worker = tokio::task::spawn_blocking(move || {
            reader
                .operator_agent_state_projection_scoped(&read_id, 10, 10, &db, &handle)
                .map(|_| ())
        });
        let error = tokio::time::timeout(Duration::from_secs(5), worker)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err();
        assert!(
            matches!(error, crate::host::PublicAgentError::Runtime(ref error)
                if error.is::<RuntimeDbRetryableError>()),
            "{error:?}"
        );
        assert!(Arc::ptr_eq(
            &unprepared,
            &runtime.inner.mutation_owner.capture().unwrap().unwrap()
        ));
    }
    let db = host.runtime_db().with_read_scope(RuntimeDbReadScope::new(
        Instant::now() + Duration::from_secs(30),
    ));
    let reader = host.clone();
    let handle = Handle::current();
    let healthy = tokio::task::spawn_blocking(move || {
        reader.operator_agent_state_projection_scoped(&agent_id, 10, 10, &db, &handle)
    });
    tokio::time::timeout(Duration::from_secs(5), healthy)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(Arc::ptr_eq(
        &unprepared,
        &runtime.inner.mutation_owner.capture().unwrap().unwrap()
    ));
    drop(reservation);
    drop(refresh);
    host.shutdown().await.unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn scoped_loaded_captures_leave_unprepared_current_unpublished() {
    let harness = LifecycleHarness::new();
    let runtime = harness.runtime();
    runtime.await_initial_resources().await;
    let _refresh = runtime.hold_resource_refresh_for_test().await.unwrap();
    drop(
        runtime
            .operator_state_read_projection(10, 10)
            .await
            .unwrap(),
    );
    let root = runtime.inner.mutation_owner.capture().unwrap().unwrap();
    let mut reservation = runtime.inner.mutation_owner.reserve().await.unwrap();
    reservation
        .begin("scoped-unprepared-current".into())
        .unwrap();
    reservation
        .committed_prepared_domains(
            root.state.clone(),
            root.episodes.clone(),
            root.scheduler_observer.clone(),
            root.work.clone(),
            root.tasks.clone(),
            root.scheduling.clone(),
            root.queue_posture,
            root.scheduler_events,
        )
        .unwrap();
    let unprepared = reservation.publish(root.state.clone()).unwrap();
    drop(reservation);
    assert!(unprepared.current.is_none());

    for operation in 0..2 {
        let db = runtime
            .runtime_db()
            .with_read_scope(RuntimeDbReadScope::new(
                Instant::now() + Duration::from_secs(30),
            ));
        let reader = runtime.clone();
        let handle = Handle::current();
        let result = tokio::task::spawn_blocking(move || match operation {
            0 => reader
                .operator_state_read_projection_scoped(10, 10, &db, &handle)
                .map(|_| ()),
            _ => reader
                .child_agent_summary_observation_scoped(&db, &handle)
                .map(|_| ()),
        })
        .await
        .unwrap();
        // State needs only published facts; child observability may still
        // use its narrow response-local scalar reads.
        result.unwrap();
        assert!(Arc::ptr_eq(
            &unprepared,
            &runtime.inner.mutation_owner.capture().unwrap().unwrap()
        ));
    }
}

#[tokio::test(flavor = "current_thread")]
async fn scoped_loaded_reads_preserve_pending_reconcile_fence() {
    let harness = LifecycleHarness::new();
    let runtime = harness.runtime();
    runtime.await_initial_resources().await;
    let _refresh = runtime.hold_resource_refresh_for_test().await.unwrap();
    drop(
        runtime
            .operator_state_read_projection(10, 10)
            .await
            .unwrap(),
    );
    let key = {
        let mut reservation = runtime.inner.mutation_owner.reserve().await.unwrap();
        reservation
            .begin("scoped-pending-reconcile".into())
            .unwrap()
    };

    for operation in 0..2 {
        let db = runtime
            .runtime_db()
            .with_read_scope(RuntimeDbReadScope::new(
                Instant::now() + Duration::from_secs(30),
            ));
        let reader = runtime.clone();
        let handle = Handle::current();
        let error = tokio::task::spawn_blocking(move || match operation {
            0 => reader
                .operator_state_read_projection_scoped(10, 10, &db, &handle)
                .map(|_| ()),
            _ => reader
                .child_agent_summary_observation_scoped(&db, &handle)
                .map(|_| ()),
        })
        .await
        .unwrap()
        .unwrap_err();
        assert!(
            matches!(
                error.downcast_ref::<mutation_owner::MutationOwnerError>(),
                Some(mutation_owner::MutationOwnerError::NeedsReconcile(actual))
                    if actual == &key
            ),
            "{error:#}"
        );
        assert!(matches!(
            runtime.inner.mutation_owner.capture(),
            Err(mutation_owner::MutationOwnerError::NeedsReconcile(actual))
                if actual == key
        ));
    }
}

#[tokio::test(flavor = "current_thread")]
async fn scoped_loaded_owner_wait_cancels_or_expires_and_allows_healthy_retry() {
    let (_home, host, runtime) = host_backed_test_runtime().await;
    drop(
        runtime
            .operator_state_read_projection(10, 10)
            .await
            .unwrap(),
    );
    for operation in 0..2 {
        for expired in [false, true] {
            let reservation = runtime.inner.mutation_owner.reserve().await.unwrap();
            let scope = RuntimeDbReadScope::new(
                Instant::now()
                    + if expired {
                        Duration::from_millis(50)
                    } else {
                        Duration::from_secs(30)
                    },
            );
            let db = host.runtime_db().with_read_scope(scope.clone());
            let reader = runtime.clone();
            let handle = Handle::current();
            let (started, running) = tokio::sync::oneshot::channel();
            let worker = tokio::task::spawn_blocking(move || {
                let _ = started.send(());
                match operation {
                    0 => reader
                        .operator_state_read_projection_scoped(10, 10, &db, &handle)
                        .map(|_| ()),
                    _ => reader
                        .child_agent_summary_observation_scoped(&db, &handle)
                        .map(|_| ()),
                }
            });
            running.await.unwrap();
            if !expired {
                scope.cancel();
            }
            let error = tokio::time::timeout(Duration::from_secs(5), worker)
                .await
                .unwrap()
                .unwrap()
                .unwrap_err();
            assert!(error.is::<RuntimeDbRetryableError>(), "{error:#}");
            drop(reservation);
        }
    }
    let db = host.runtime_db().with_read_scope(RuntimeDbReadScope::new(
        Instant::now() + Duration::from_secs(30),
    ));
    let reader = runtime.clone();
    let handle = Handle::current();
    tokio::task::spawn_blocking(move || {
        reader.operator_state_read_projection_scoped(10, 10, &db, &handle)?;
        reader.child_agent_summary_observation_scoped(&db, &handle)?;
        Ok::<(), anyhow::Error>(())
    })
    .await
    .unwrap()
    .unwrap();
    host.shutdown().await.unwrap();
}
