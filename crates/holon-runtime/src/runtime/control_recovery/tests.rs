use super::*;
use crate::{
    runtime::{
        mutation_witness::MutationWitness,
        tests::support::{context_config, tempdir, StubProvider},
    },
    runtime_db::{
        control_transition::ControlFaultPoint, persistence_certainty, PersistenceCertainty,
    },
    types::{
        AgentStatus, AuthorityClass, ControlAction, MessageBody, MessageEnvelope, MessageKind,
        MessageOrigin, Priority, QueueEntryStatus,
    },
};

fn fixture() -> (tempfile::TempDir, RuntimeHandle) {
    let home = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "control-recovery",
        home.path().to_path_buf(),
        None::<crate::types::WorkspaceEntry>,
        String::new(),
        Arc::new(StubProvider::new("unused")),
        "control-recovery".into(),
        context_config(),
    )
    .unwrap();
    (home, runtime)
}
async fn enqueue(runtime: &RuntimeHandle, text: &str) -> MessageEnvelope {
    runtime
        .enqueue(MessageEnvelope::new(
            "control-recovery",
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Next,
            MessageBody::Text { text: text.into() },
        ))
        .await
        .unwrap()
}

#[tokio::test]
async fn lost_ack_recovers_current_exact_queue_and_replay_does_not_stop_a_later_start() {
    let (_home, runtime) = fixture();
    let input = enqueue(&runtime, "before Stop").await;
    let role = runtime
        .register_task_query(super::super::task_queries::TaskQuerySpec {
            birth_after: Some(0),
            reply_message_ids: &["control-recovery-empty-reply"],
            ..Default::default()
        })
        .unwrap();
    let (key, invocation) =
        runtime.freeze_direct_control(ControlAction::Stop, AuthorityClass::OperatorInstruction);
    let mut mutation = runtime.begin_mutation().await.unwrap();
    let mut prepared = runtime
        .prepare_runtime_control(&mutation, key.clone(), invocation.clone())
        .await
        .unwrap();
    prepared.command = prepared
        .command
        .with_fault(ControlFaultPoint::AfterCommitBeforeAck);
    let error = mutation.commit_control(&prepared).await.unwrap_err();
    assert_eq!(
        persistence_certainty(&error),
        Some(PersistenceCertainty::Indeterminate)
    );
    drop(mutation);
    assert!(runtime.inner.mutation_owner.capture().is_err());
    assert_eq!(
        runtime
            .inner
            .runtime_db
            .queue_entries()
            .latest(&input.id)
            .unwrap()
            .unwrap()
            .status,
        QueueEntryStatus::Aborted
    );
    let receipt = runtime
        .inner
        .runtime_db
        .control_receipt(&key, &invocation, None)
        .unwrap()
        .unwrap();
    let restored = runtime.begin_mutation().await.unwrap();
    assert_eq!(restored.state.status, AgentStatus::Stopped);
    assert!(restored.queue.is_empty());
    let tasks = restored
        .capture_tasks(&super::super::resident_task::TaskCaptureRequest::current())
        .unwrap();
    assert_eq!(tasks.coverage.query.birth_after, Some(0));
    assert_eq!(
        tasks
            .coverage
            .query
            .reply_task_ids
            .get("control-recovery-empty-reply"),
        Some(&Default::default())
    );
    assert_eq!(tasks.task_birth_cursor().unwrap(), 0);
    drop((tasks, restored, role));
    runtime.inner.control_cancellations.drain().await.unwrap();
    runtime.control(ControlAction::Start).await.unwrap();
    let later = enqueue(&runtime, "after Start").await;
    let root = runtime.inner.mutation_owner.capture().unwrap().unwrap();
    let admission = runtime.execution_admission_lease().unwrap();
    runtime
        .control_command_admitted(key.clone(), invocation.clone(), admission)
        .await
        .unwrap();
    assert_eq!(
        runtime
            .inner
            .runtime_db
            .control_receipt(&key, &invocation, None)
            .unwrap()
            .unwrap(),
        receipt
    );
    let current = runtime.begin_mutation().await.unwrap();
    assert_ne!(current.state.status, AgentStatus::Stopped);
    assert!(current
        .queue
        .peek_next_matching(|message| message.id == later.id)
        .is_some());
    drop(current);
    assert_eq!(
        runtime
            .inner
            .mutation_owner
            .capture()
            .unwrap()
            .unwrap()
            .token,
        root.token
    );
    runtime.join_owned_mutations().await.unwrap();
    runtime.inner.control_cancellations.drain().await.unwrap();
}

#[tokio::test]
async fn claim_known_publication_failure_retains_its_original_run_until_stop_joins() {
    let (_home, runtime) = fixture();
    let input = enqueue(&runtime, "claim publication failure").await;
    runtime.inject_next_transition_fault(
        crate::runtime_db::transitions::TransitionFaultPoint::BeforeCacheUpdate,
    );
    assert!(
        crate::runtime::scheduler_executor::SchedulerDecisionExecutor::new(&runtime)
            .poll()
            .await
            .is_err()
    );
    assert!(runtime.inner.mutation_owner.capture().is_err());
    let recovered = runtime.begin_mutation().await.unwrap();
    let run_id = recovered.state.current_run_id.clone().unwrap();
    let token = recovered.current_run_abort.as_ref().unwrap().token.clone();
    let lease = runtime
        .inner
        .control_cancellations
        .run_for(&run_id)
        .unwrap();
    // The claim's caller ended before any processing future started.
    assert!(lease.is_complete());
    drop(recovered);
    runtime.control(ControlAction::Stop).await.unwrap();
    runtime.inner.control_cancellations.drain().await.unwrap();
    assert!(token.is_cancelled());
    assert_eq!(
        runtime
            .inner
            .runtime_db
            .queue_entries()
            .latest(&input.id)
            .unwrap()
            .unwrap()
            .status,
        QueueEntryStatus::Aborted
    );
    assert_eq!(
        runtime.agent_state().await.unwrap().status,
        AgentStatus::Stopped
    );
    runtime.join_owned_mutations().await.unwrap();
}

#[tokio::test]
async fn healthy_start_during_claim_before_turn_keeps_the_original_processing_lease() {
    let (_home, runtime) = fixture();
    enqueue(&runtime, "claim before begin Turn").await;
    let crate::runtime::scheduler_executor::RunLoopPoll::Message(scheduled) =
        crate::runtime::scheduler_executor::SchedulerDecisionExecutor::new(&runtime)
            .poll()
            .await
            .unwrap()
    else {
        panic!("expected a canonical claim");
    };
    let before = runtime.agent_state().await.unwrap();
    let run_id = before.current_run_id.as_ref().unwrap();
    let lease = runtime.inner.control_cancellations.run_for(run_id).unwrap();
    assert!(!lease.is_complete());
    runtime.control(ControlAction::Start).await.unwrap();
    let after_start = runtime.agent_state().await.unwrap();
    assert_eq!(after_start.current_run_id, before.current_run_id);
    assert_eq!(after_start.status, AgentStatus::AwakeRunning);
    assert!(!lease.is_complete());
    runtime.control(ControlAction::Stop).await.unwrap();
    assert!(
        !lease.is_complete(),
        "canonical Stop is not physical completion"
    );
    drop(scheduled);
    runtime.inner.control_cancellations.drain().await.unwrap();
    assert!(lease.is_complete());
    runtime.join_owned_mutations().await.unwrap();
}

#[tokio::test]
async fn definite_rollback_keeps_publication_and_accepted_payload_unchanged() {
    let (_home, runtime) = fixture();
    let input = enqueue(&runtime, "rollback must retain this body").await;
    let before = runtime.inner.mutation_owner.capture().unwrap().unwrap();
    let (key, invocation) =
        runtime.freeze_direct_control(ControlAction::Stop, AuthorityClass::OperatorInstruction);
    let mut mutation = runtime.begin_mutation().await.unwrap();
    let mut prepared = runtime
        .prepare_runtime_control(&mutation, key.clone(), invocation.clone())
        .await
        .unwrap();
    prepared.command = prepared
        .command
        .with_fault(ControlFaultPoint::AfterStateWrite);
    let error = mutation.commit_control(&prepared).await.unwrap_err();
    assert_eq!(
        persistence_certainty(&error),
        Some(PersistenceCertainty::DefinitelyNotCommitted)
    );
    drop(mutation);
    let after = runtime.inner.mutation_owner.capture().unwrap().unwrap();
    assert_eq!(after.token, before.token);
    assert_eq!(after.state, before.state);
    assert!(runtime
        .inner
        .runtime_db
        .control_receipt(&key, &invocation, None)
        .unwrap()
        .is_none());
    assert_eq!(
        runtime
            .inner
            .runtime_db
            .queue_entries()
            .latest(&input.id)
            .unwrap()
            .unwrap()
            .status,
        QueueEntryStatus::Queued
    );
    assert_eq!(
        runtime
            .storage()
            .read_message_by_id(&input.id)
            .unwrap()
            .unwrap()
            .body,
        input.body
    );
    runtime.inner.control_cancellations.drain().await.unwrap();
}

#[tokio::test]
async fn unfinished_control_attempt_stays_fenced_and_exact_absence_preserves_the_old_root() {
    let (_home, runtime) = fixture();
    let before = runtime.inner.mutation_owner.capture().unwrap().unwrap();
    let (key, invocation) =
        runtime.freeze_direct_control(ControlAction::Start, AuthorityClass::RuntimeInstruction);
    let mutation = runtime.begin_mutation().await.unwrap();
    let prepared = runtime
        .prepare_runtime_control(&mutation, key.clone(), invocation)
        .await
        .unwrap();
    drop(mutation);
    let witness = MutationWitness::control(
        "unexecuted-control".into(),
        &prepared.command,
        prepared.cancellation.clone(),
        runtime.inner.mutation_owner.owner_epoch(),
    )
    .unwrap();
    let mut reservations =
        crate::runtime::mutation_owner::MutationOwner::reserve_all(vec![runtime
            .inner
            .mutation_owner
            .clone()])
        .await
        .unwrap();
    MutationReservation::begin_all_with_witness(
        &mut reservations,
        "unexecuted-control".into(),
        witness.clone(),
    )
    .unwrap();
    assert!(!resolve_control_recovery(
        &runtime.inner.runtime_db,
        &mut reservations,
        12,
        Some(&runtime),
        &runtime.inner.input_evidence_budget
    )
    .await
    .unwrap());
    assert!(!crate::runtime::episode_recovery::resolve_episode_recovery(
        &runtime.inner.runtime_db,
        &mut reservations,
        12,
        None
    )
    .unwrap());
    assert!(runtime.inner.mutation_owner.capture().is_err());
    witness.finish_original_attempt();
    assert!(resolve_control_recovery(
        &runtime.inner.runtime_db,
        &mut reservations,
        12,
        Some(&runtime),
        &runtime.inner.input_evidence_budget
    )
    .await
    .unwrap());
    assert!(reservations[0].recovery().unwrap().is_none());
    let after = runtime.inner.mutation_owner.capture().unwrap().unwrap();
    assert_eq!(after.token, before.token);
    assert!(Arc::ptr_eq(&after, &before));
}
