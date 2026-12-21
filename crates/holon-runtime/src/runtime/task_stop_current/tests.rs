use super::*;
use crate::provider::StubProvider;

#[tokio::test]
async fn original_owned_stop_completes_real_monitor_and_lost_initial_ack_without_a_second_result(
) -> Result<()> {
    for (fault, no_handle) in [
        (None, false),
        (Some(TransitionFaultPoint::BeforeCommit), false),
        (Some(TransitionFaultPoint::BeforeCacheUpdate), false),
        (Some(TransitionFaultPoint::BeforeCacheUpdate), true),
    ] {
        let home = tempfile::tempdir()?;
        let runtime = RuntimeHandle::new(
            "default",
            home.path().into(),
            None::<crate::types::WorkspaceEntry>,
            String::new(),
            Arc::new(StubProvider::new("unused")),
            "default".into(),
            crate::context::ContextConfig::default(),
        )?;
        let at = runtime.now();
        let task = TaskRecord {
            id: "task:original-owned-complete".into(),
            agent_id: "default".into(),
            kind: if no_handle {
                TaskKind::CommandTask
            } else {
                TaskKind::ActorInvocation
            },
            status: TaskStatus::Running,
            created_at: at,
            updated_at: at,
            parent_message_id: None,
            work_item_id: None,
            summary: None,
            detail: Some(serde_json::json!({"cancel_requested":false})),
            recovery: None,
        };
        runtime
            .persist_task_transition(&task, "original_owned_complete_seed")
            .await?;
        if !no_handle {
            let lease = runtime.inner.control_cancellations.task(&task);
            lease.attach(tokio::spawn(std::future::pending::<()>()));
            runtime.inner.task_handles.lock().await.insert(
                task.id.clone(),
                command_task::ManagedTaskHandle::Async(
                    control_cancellation::SharedControlTaskHandle(lease),
                ),
            );
        }
        if let Some(fault) = fault {
            runtime.inject_next_transition_fault(fault);
        }
        let answer = runtime
            .stop_task(&task.id, &AuthorityClass::OperatorInstruction)
            .await;
        assert_eq!(answer.is_err(), fault.is_some());
        if fault == Some(TransitionFaultPoint::BeforeCommit) {
            let (stops, messages): (u64, u64) = runtime.runtime_db().connection()?.query_row(
                    "SELECT (SELECT COUNT(*) FROM task_stop_effects),(SELECT COUNT(*) FROM messages WHERE kind='task_result')",
                    [], |row| Ok((row.get(0)?, row.get(1)?)),
                )?;
            assert_eq!((stops, messages), (0, 0));
            let handles = runtime.inner.task_handles.lock().await;
            assert!(
                !handles[&task.id].control_lease().unwrap().is_finished(),
                "proven rollback cannot abort the original monitor"
            );
            drop(handles);
            let retry = runtime
                .stop_task(&task.id, &AuthorityClass::OperatorInstruction)
                .await?;
            assert_eq!(retry.status, TaskStatus::Cancelled);
        }
        runtime.join_owned_mutations().await?;
        // This is the already-owned Host retry path, after original
        // admission closes. It must not recreate a Stop descriptor.
        runtime.continue_retained_task_stop_plans_owned().await?;
        runtime.continue_retained_task_stop_plans_owned().await?;
        let (stops,messages,physical,result):(u64,u64,String,String)=runtime.runtime_db().connection()?.query_row(
                "SELECT (SELECT COUNT(*) FROM task_stop_effects),(SELECT COUNT(*) FROM messages WHERE kind='task_result'),physical_state,result_state FROM task_stop_effects WHERE task_id=?1",
                [&task.id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))?;
        assert_eq!(stops, 1);
        assert_eq!(messages, if no_handle { 0 } else { 1 });
        assert!(
            !runtime
                .inner
                .task_handles
                .lock()
                .await
                .contains_key(&task.id),
            "actual original monitor join must release only its exact handle"
        );
        assert_eq!(
            physical,
            if no_handle {
                "missing_proof"
            } else {
                "monitor_joined"
            }
        );
        assert_eq!(
            result,
            if no_handle {
                "not_required"
            } else {
                "completed"
            }
        );
        let plans = runtime.inner.task_stop_effects.retained_plans()?;
        assert!(
            plans.is_empty(),
            "positive terminal whole ACK must release only its original local plan"
        );
    }
    Ok(())
}
