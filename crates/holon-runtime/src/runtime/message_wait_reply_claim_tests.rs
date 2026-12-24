use super::*;
use crate::runtime::tests::publish_waiting_work_execution;
use crate::runtime::tests::support::LifecycleHarness;
use crate::types::{
    AdmissionContext, AgentMessageCallerContext, AgentMessageDeliveryOutcome,
    AgentMessagePrincipalKind, AgentMessageSendRequest, TaskKind, TaskRecoverySpec, TaskStatus,
};

fn waiting_task(
    runtime: &RuntimeHandle,
    id: &str,
    delivery_id: &str,
    after_delivery_rowid: i64,
) -> TaskRecord {
    let at = runtime.now();
    TaskRecord {
        id: id.into(),
        agent_id: "default".into(),
        kind: TaskKind::AgentMessageWait,
        status: TaskStatus::Running,
        created_at: at,
        updated_at: at,
        parent_message_id: None,
        work_item_id: None,
        summary: Some("accepted reply wait".into()),
        detail: Some(
            serde_json::json!({"target_agent_id":"original-sender","business_completion":false}),
        ),
        recovery: Some(TaskRecoverySpec::AgentMessageWait {
            summary: "accepted reply wait".into(),
            message: "original request".into(),
            target_agent_id: "original-sender".into(),
            authority_class: AuthorityClass::RuntimeInstruction,
            delivery_id: Some(delivery_id.into()),
            after_delivery_rowid: Some(after_delivery_rowid),
            reply_deadline_at: None,
            requester_incarnation: Some(runtime.instance_incarnation()),
        }),
    }
}

async fn accepted_peer_reply(
    runtime: &RuntimeHandle,
    work_item_id: Option<String>,
) -> Result<MessageEnvelope> {
    let mut prepared =
        crate::runtime::agent_message_delivery::AgentMessageDeliveryService::prepare(
            AgentMessageSendRequest {
                target_agent_id: "default".into(),
                content: MessageBody::Text {
                    text: "actual original reply".into(),
                },
                client_idempotency_key: "resident-wait-reply-5858".into(),
                correlation_id: None,
                causation_id: None,
                requested_priority: None,
                forward: false,
                reply_context_id: None,
            },
            AgentMessageCallerContext {
                caller_principal: "agent:original-sender".into(),
                caller_agent_id: Some("original-sender".into()),
                principal_kind: AgentMessagePrincipalKind::PeerAgent,
                route: "agent_message".into(),
                origin: MessageOrigin::System {
                    subsystem: "agent_message".into(),
                },
                authority_class: AuthorityClass::RuntimeInstruction,
                delivery_surface: MessageDeliverySurface::RuntimeSystem,
                admission_context: AdmissionContext::RuntimeOwned,
                current_turn_id: None,
                current_task_id: None,
                current_work_item_id: None,
                inherited_routing_context: None,
                routing_activation_id: None,
            },
        )?;
    prepared.message.work_item_id = work_item_id;
    let receipt = runtime
        .agent_message_delivery_service()
        .deliver(&prepared)
        .await?;
    assert_eq!(receipt.outcome, AgentMessageDeliveryOutcome::Accepted);
    let actual = runtime
        .storage()
        .read_message_by_id(&prepared.message.id)?
        .context("delivered reply message missing")?;
    Ok(actual)
}

#[cfg(holon_lib_test_shard = "a")]
#[tokio::test]
async fn settled_wait_peer_reply_is_claimed_through_the_work_item_wait_fence() -> Result<()> {
    // #5858 regression: a plain peer reply R settles an AgentMessageWait task,
    // the wait's recorded trigger points at the already-processed settlement
    // reference signal instead of R, and R stays queued while the WorkItem
    // execution record is still fenced on the wait. The scheduler must claim
    // R as the durable wait resume instead of deferring it forever.
    let harness = LifecycleHarness::new();
    let runtime = harness.runtime();

    let waiter = runtime
        .create_work_item("peer reply wait".into(), None, None, Vec::new())
        .await?;

    let reply = accepted_peer_reply(&runtime, Some(waiter.id.clone())).await?;

    let delivery_id = runtime
        .runtime_db()
        .agent_message_deliveries()
        .latest_for_message(&reply.id)?
        .context("accepted reply delivery missing")?
        .delivery_id
        .clone();
    let after_delivery_rowid: i64 = runtime.runtime_db().transaction(|tx| {
        Ok(tx.query_row(
            "SELECT rowid FROM agent_message_deliveries WHERE delivery_id = ?1",
            [&delivery_id],
            |row| row.get::<_, i64>(0),
        )?)
    })?;

    let mut wait_task = waiting_task(
        &runtime,
        "message-wait-5858",
        &delivery_id,
        // The wait boundary is exclusive: the accepted reply must land
        // strictly after the recorded rowid, so the fixture records one
        // rowid earlier.
        after_delivery_rowid - 1,
    );
    runtime
        .persist_task_transition(&wait_task, "message_wait_5858_ack")
        .await?;

    let registration = runtime
        .register_wait_for(
            "default",
            Some(waiter.id.clone()),
            crate::runtime::WaitForWakeKind::TaskResult,
            Some(wait_task.id.clone()),
            "waiting for peer reply".into(),
            None,
        )
        .await?;
    let wait_id = registration.condition.id.clone();

    // Reconcile the wait: the accepted peer reply becomes the durable outcome.
    let outcome = runtime
        .runtime_db()
        .agent_message_deliveries()
        .resolve_message_wait(&wait_task.id)?
        .context("message wait outcome missing")?;
    drop(outcome);
    let reply_message_id = runtime
        .runtime_db()
        .agent_message_deliveries()
        .message_wait_reply_message_id(&wait_task.id)?
        .context("explicit reply outcome missing")?;
    assert_eq!(reply_message_id, reply.id);

    // The wait task settles; the settlement reference signal was already
    // processed and recorded as the wait trigger, so R itself no longer
    // matches the wait directly.
    wait_task.status = TaskStatus::Completed;
    wait_task.updated_at += chrono::Duration::seconds(1);
    runtime
        .persist_task_transition(&wait_task, "message_wait_5858_terminal")
        .await?;
    let mut condition = registration.condition.clone();
    condition.status = crate::types::WaitConditionStatus::Resolved;
    condition.trigger_message_id = Some("processed-settlement-signal-5858".into());
    condition.resolved_at = Some(runtime.now());
    runtime.runtime_db().wait_conditions().upsert(&condition)?;

    // Re-read the durable WorkItem: registering the wait may bump its
    // revision, and the execution record must snapshot the current
    // source_revision or the scheduler parks the reply behind a
    // source-revision repair block instead of claiming it.
    let waiter = runtime
        .runtime_db()
        .work_items()
        .latest(&waiter.id)?
        .context("waiter work item missing")?;
    publish_waiting_work_execution(&runtime, &waiter, &wait_id).await;

    let poll = SchedulerDecisionExecutor::new(&runtime).poll().await?;
    let RunLoopPoll::Message(scheduled) = poll else {
        panic!(
            "peer reply must be claimed after its wait settled, got {}",
            poll.outcome_name()
        )
    };
    assert_eq!(scheduled.message.id, reply.id);

    // The claim delivered the reply body to the model turn instead of
    // leaving R queued behind an unresolvable InternalFollowup deferral.
    // Bind the claimed turn like the production dispatch loop does, so the
    // admitted wait is related to the new Turn before its terminal record.
    runtime
        .begin_dispatch_turn(
            &scheduled.message,
            None,
            None,
            scheduled
                .dispatch_plan
                .execution_admission_provenance
                .clone(),
            &scheduled.dispatch_plan.prior_closure,
        )
        .await?;
    let terminal = runtime
        .build_reducer_only_terminal_transition("message_wait_5858_fixture", false)
        .await?;
    let run = scheduled
        .running_state
        .current_run_id
        .as_deref()
        .context("actual claim lost run")?;
    runtime
        .finish_scheduled_message_processing(
            &scheduled.message,
            run,
            std::time::Instant::now(),
            Ok(terminal),
        )
        .await?;
    drop(scheduled);

    assert_eq!(
        runtime
            .runtime_db()
            .queue_entries()
            .latest(&reply.id)?
            .context("reply queue entry missing")?
            .status,
        crate::types::QueueEntryStatus::Processed
    );
    Ok(())
}
