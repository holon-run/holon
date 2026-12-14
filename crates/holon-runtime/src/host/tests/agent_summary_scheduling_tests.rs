use super::*;
use crate::types::CallbackDeliveryMode;

#[tokio::test]
async fn cold_summary_owned_queue_preserves_rich_closure_posture_and_last_holder() -> Result<()> {
    use crate::types::{
        TodoItem, TodoItemState, WorkItemPlanStatus, WorkItemRecord, WorkItemState,
    };

    for current in [Some("ready"), Some("blocked"), None] {
        let (_home, host) = test_host();
        let identity = host.ensure_default_agent_identity()?;
        let mut state = AgentState::new(&identity.agent_id);
        state.status = AgentStatus::AwakeIdle;
        state.turn_index = 7;
        state.working_memory.current_working_memory.recent_decisions =
            vec!["summary State 汉🦀".repeat(31)];
        host.runtime_db()
            .agent_states()
            .initialize_cold_for_fixture(&state, identity.incarnation)?;
        let mut records = Vec::new();
        for id in ["ready", "queued", "blocked", "completed"] {
            let mut item = WorkItemRecord::new(
                &identity.agent_id,
                "summary queue 汉🦀 \"{}[],:\\ ".repeat(53),
                if id == "completed" {
                    WorkItemState::Completed
                } else {
                    WorkItemState::Open
                },
            );
            item.id = id.into();
            item.plan_status = WorkItemPlanStatus::Ready;
            item.todo_list = vec![TodoItem {
                text: "nested Todo 汉🦀".repeat(47),
                state: TodoItemState::InProgress,
            }];
            if id == "blocked" {
                item.blocked_by = Some("outside dependency 汉🦀".repeat(29));
            }
            assert!(host
                .runtime_db()
                .work_items()
                .insert_new_qualified_for_fixture(&item, identity.incarnation)?);
            if id == "blocked" {
                host.runtime_db()
                    .wait_conditions()
                    .upsert_qualified_for_fixture(
                        &crate::storage::test_system_work_wait(&item),
                        identity.incarnation,
                    )?;
            }
            records.push(item);
        }
        // Set focus only after every target has been written and qualified.
        state.current_work_item_id = current.map(str::to_owned);
        host.runtime_db()
            .agent_states()
            .upsert_for_fixture(&state)?;
        let storage = host
            .agent_storage_read_only(&identity.agent_id)
            .map_err(|error| anyhow!("{error:?}"))?;
        // Preserve the former owning-clone input as the behavioral oracle.
        let queue = storage.work_queue_with_observed_scheduling(&state, &[])?;
        assert_eq!(queue.current.as_ref().map(|item| item.id.as_str()), current);
        assert!(!queue.queued_runnable.is_empty());
        assert!(!queue.blocked.is_empty());
        assert_eq!(queue.completed_recent.len(), 1);
        assert_eq!(queue.items.len(), records.len());
        for projected in &queue.items {
            assert_eq!(
                &projected.work_item,
                records
                    .iter()
                    .find(|item| item.id == projected.work_item.id)
                    .unwrap()
            );
        }
        let posture = storage.agent_posture_projection_with_work_queue(&state, &queue)?;
        let scheduler =
            crate::runtime::SchedulerProjection::from_snapshot_with_queue_len_and_work_queue_at(
                &storage,
                crate::runtime::SchedulerAgentSnapshot::from_state(&state),
                state.pending,
                queue.clone(),
                Utc::now(),
            )?;
        let closure = RuntimeHandle::closure_decision_from_projection(&state, &scheduler, None)?;
        let summary = host
            .local_agent_summary(&identity.agent_id)
            .await
            .map_err(|error| anyhow!("{error:?}"))?;
        assert_eq!(summary.agent, state);
        assert_eq!(summary.scheduling_posture, posture);
        assert_eq!(summary.closure, closure);
        assert_eq!(summary.active_task_count, 0);
        assert!(summary.active_external_triggers.is_empty());
        assert_eq!(summary.active_wait_conditions.len(), 1);
        assert_eq!(summary.active_wait_conditions[0].id, "wait-system-blocked");
        let expected_wire = serde_json::to_value(&*summary)?;
        let wire_bytes = summary.into_json_bytes()?;
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&wire_bytes)?,
            expected_wire
        );
        assert!(host.inner.runtimes.read().await.agents.is_empty());
        assert_eq!(
            host.runtime_db()
                .agent_states()
                .latest(&identity.agent_id)?,
            Some(state)
        );
        for record in records {
            assert_eq!(
                host.runtime_db().work_items().latest(&record.id)?,
                Some(record)
            );
        }
        host.shutdown().await?;
    }
    Ok(())
}

#[tokio::test]
async fn cold_summary_and_lightweight_owned_queue_keep_empty_fallback_and_rejection() -> Result<()>
{
    let (_home, host) = test_host();
    let identity = host.ensure_default_agent_identity()?;
    for full in [true, false] {
        let case = if full {
            "full_summary"
        } else {
            "lightweight_projection"
        };
        if full {
            let summary = host
                .local_agent_summary(&identity.agent_id)
                .await
                .map_err(|error| anyhow!("case={case}: {error:?}"))?;
            assert_eq!(
                summary.agent,
                stopped_unloaded_agent(&identity.agent_id),
                "case={case}"
            );
            assert!(!summary.lifecycle.accepts_external_messages, "case={case}");
        } else {
            let projection = host
                .local_agent_lightweight_projection(&identity.agent_id)
                .await
                .map_err(|error| anyhow!("case={case}: {error:?}"))?;
            assert_eq!(
                projection.agent,
                stopped_unloaded_agent(&identity.agent_id),
                "case={case}"
            );
            assert!(
                !projection.lifecycle.accepts_external_messages,
                "case={case}"
            );
        }
    }
    let timer = TimerRecord {
        paused_remaining_ms: None,
        schedule_generation: 0,
        calendar: None,
        id: "raw-summary-queue-timer".into(),
        agent_id: identity.agent_id.clone(),
        created_at: Utc::now(),
        duration_ms: 3_600_000,
        interval_ms: None,
        repeat: false,
        status: TimerStatus::Active,
        content: holon_domain::TimerContent::default(),
        next_fire_at: None,
        last_fired_at: None,
        fire_count: 0,
    };
    host.runtime_db().transaction(|tx| {
        crate::runtime_db::repositories::upsert_timer_tx(tx, &timer)?;
        Ok(())
    })?;
    for full in [true, false] {
        let case = if full {
            "full_summary"
        } else {
            "lightweight_projection"
        };
        let error = if full {
            host.local_agent_summary(&identity.agent_id)
                .await
                .err()
                .context(
                    "case=full_summary: unqualified Scheduling must not become empty summary",
                )?
        } else {
            host.local_agent_lightweight_projection(&identity.agent_id)
                .await
                .err()
                .context("case=lightweight_projection: unqualified Scheduling must not become empty State")?
        };
        assert!(
            matches!(error, PublicAgentError::Runtime(ref error)
            if matches!(
                error.downcast_ref::<crate::runtime::resident_scheduling::SchedulingReadError>(),
                Some(crate::runtime::resident_scheduling::SchedulingReadError::IncompleteLive)
            )),
            "case={case}: {error:?}"
        );
    }
    assert!(host.inner.runtimes.read().await.agents.is_empty());
    assert!(host
        .runtime_db()
        .agent_states()
        .latest(&identity.agent_id)?
        .is_none());
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn cold_summary_no_state_pruned_timer_is_typed_and_never_becomes_empty_ready() -> Result<()> {
    let (_home, host) = test_host();
    let identity = host.ensure_default_agent_identity()?;
    host.runtime_db().transaction(|tx| {
        tx.execute(
            "INSERT INTO scheduling_prune_tombstones
             (agent_id,identity_incarnation,family,record_id,prune_revision)
             VALUES(?1,?2,'timer','summary-pruned',1)",
            rusqlite::params![identity.agent_id, identity.incarnation],
        )?;
        Ok(())
    })?;
    for full in [true, false] {
        let error = if full {
            host.local_agent_summary(&identity.agent_id).await.err()
        } else {
            host.local_agent_lightweight_projection(&identity.agent_id)
                .await
                .err()
        }
        .context("known NoState Scheduling cannot display empty")?;
        assert!(
            matches!(error,PublicAgentError::Runtime(ref error)
            if matches!(error.downcast_ref::<crate::runtime::resident_scheduling::SchedulingReadError>(),
                Some(crate::runtime::resident_scheduling::SchedulingReadError::IncompleteLive))),
            "{error:?}"
        );
    }
    assert!(host
        .runtime_db()
        .agent_states()
        .latest(&identity.agent_id)?
        .is_none());
    assert!(host.inner.runtimes.read().await.agents.is_empty());
    let current: usize = host.runtime_db().connection()?.query_row(
        "SELECT COUNT(*) FROM scheduling_domain_current WHERE agent_id=?1",
        [&identity.agent_id],
        |row| row.get(0),
    )?;
    assert_eq!(current, 0);
    host.shutdown().await?;
    Ok(())
}
