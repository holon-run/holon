use super::*;
use crate::{
    runtime::{tasks::prepare_lifecycle_stop_task_result, tests::support::context_config},
    runtime_db::control_transition::{
        prepare_control, ControlCommit, ControlInvocation, ControlPlanInput, ControlSource,
    },
    types::{AuthorityClass, ControlAction},
};
use tempfile::{tempdir, TempDir};

struct Fixture {
    _home: TempDir,
    _workspace: TempDir,
    runtime: RuntimeHandle,
    task: TaskRecord,
    key: ControlKey,
    target: ControlCancellationTarget,
    ledger: ControlRegistrationLedger,
    time: DateTime<Utc>,
}
impl Fixture {
    fn before_stop(kind: TaskKind) -> Self {
        let home = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        let runtime = RuntimeHandle::new(
            "default",
            home.path().into(),
            workspace.path().to_path_buf(),
            "http://127.0.0.1:7878".into(),
            Arc::new(crate::provider::StubProvider::new("unused")),
            "default".into(),
            context_config(),
        )
        .unwrap();
        let time = runtime.now();
        let task = TaskRecord {
            id: "original-task".into(),
            agent_id: "default".into(),
            kind,
            status: TaskStatus::Running,
            created_at: time,
            updated_at: time,
            parent_message_id: None,
            work_item_id: None,
            summary: None,
            detail: Some(if kind == TaskKind::WorktreeSubagentTask {
                json!({"child_agent_id":"original-child","worktree":{"worktree_path":"/original/task-tree","worktree_branch":"original-branch"}})
            } else {
                json!({})
            }),
            recovery: None,
        };
        let ledger = ControlRegistrationLedger::default();
        let key = ControlKey {
            agent_id: "default".into(),
            identity_incarnation: runtime.inner.identity_incarnation,
            command_id: "original-stop".into(),
        };
        let target = ControlCancellationTarget {
            obligation_id: "original-task-obligation".into(),
            target_kind: ControlCancellationKind::Task,
            target_identity: task.id.clone(),
            target_generation: json!({"created_at":task.created_at,"rejoin":task.rejoin_fence().ok(),"owner_epoch":1,"runtime_lease_id":null}),
            target: json!({"kind":task.kind,"recovery":task.recovery,"work_item_id":task.effective_work_item_id()}),
        };
        Self {
            _home: home,
            _workspace: workspace,
            runtime,
            task,
            key,
            target,
            ledger,
            time,
        }
    }
    fn stop_command(&self) -> crate::runtime_db::control_transition::PreparedControl {
        let mut cancellation_targets = vec![self.target.clone()];
        if self.task.is_worktree_child_agent_task() {
            let mut generation = self.target.target_generation.clone();
            generation["artifact"] = self.task.detail.as_ref().unwrap()["worktree"].clone();
            cancellation_targets.push(ControlCancellationTarget {
                obligation_id: "original-worktree-obligation".into(),
                target_kind: ControlCancellationKind::Worktree,
                target_identity: self.task.id.clone(),
                target_generation: generation,
                target: json!({"reason":"agent_lifecycle_stop"}),
            });
        }
        let snapshot = self
            .runtime
            .inner
            .runtime_db
            .load_control_snapshot(&self.key)
            .unwrap();
        prepare_control(ControlPlanInput {
            key: self.key.clone(),
            invocation: ControlInvocation {
                action: ControlAction::Stop,
                source: ControlSource::DirectApi,
                authority_class: AuthorityClass::OperatorInstruction,
            },
            snapshot,
            prepared_at: self.time,
            task_results: vec![prepare_lifecycle_stop_task_result(&self.task, self.time).unwrap()],
            healthy_running: None,
            protected_control_attempt: None,
            protected_control_run_id: None,
            cancellation_targets,
            audit_events: vec![],
            index_changes: vec![],
        })
        .unwrap()
    }
    fn stop(kind: TaskKind) -> Self {
        let fixture = Self::before_stop(kind);
        let registration = fixture.ledger.before_active_task_sql(
            &fixture.task,
            fixture.runtime.inner.identity_incarnation,
            1,
        );
        fixture.db().tasks().upsert(&fixture.task).unwrap();
        drop(registration);
        let command = fixture.stop_command();
        assert!(matches!(
            fixture.db().commit_control(&command).unwrap(),
            ControlCommit::Applied { .. }
        ));
        fixture
    }
    async fn stop_published(kind: TaskKind) -> Self {
        let fixture = Self::before_stop(kind);
        fixture
            .runtime
            .persist_task_transition(&fixture.task, "original_overlay_task_fixture")
            .await
            .unwrap();
        let mut mutation = fixture.runtime.begin_mutation().await.unwrap();
        let command = fixture.stop_command();
        let work_request = mutation.owner_work_load_request().unwrap();
        let (task_request, _selectors) = mutation.owner_task_load_request().unwrap();
        let db = fixture.db().clone();
        let ledger = fixture.runtime.inner.input_evidence_budget.clone();
        // This storage/publication fixture supplies a retained observation;
        // no actual cancellation or Git worker is registered by its setup.
        let commit = mutation
            .commit_transition(
                "original-stop-publication-fixture".into(),
                move |_| match db.commit_control_with_domain_requests(
                    &command,
                    &work_request,
                    &task_request,
                    &ledger,
                )? {
                    ControlCommit::Applied { delta, .. } => Ok(delta.transition),
                    ControlCommit::Replayed { .. } => {
                        anyhow::bail!("first fixture Stop unexpectedly replayed")
                    }
                },
            )
            .await
            .unwrap();
        fixture.runtime.apply_transition_commit(commit).await;
        drop(mutation);
        fixture
    }
    fn db(&self) -> &RuntimeDb {
        &self.runtime.inner.runtime_db
    }
}

#[tokio::test]
async fn explicit_never_spawned_registration_and_exact_terminal_task_complete_original_only() {
    let f = Fixture::stop(TaskKind::AgentMessageWait);
    let record = f.ledger.for_task(&f.task).unwrap();
    let proof = record.proof(&f.key, &f.target).await.unwrap();
    assert!(proof.is_some());
    let before = f.db().agent_states().latest(&f.key.agent_id).unwrap();
    assert_eq!(
        settle_proven_target(f.db(), &f.key, &f.target, proof, f.time).unwrap(),
        ControlCanonicalDisposition::Completed
    );
    assert_eq!(
        f.db().agent_states().latest(&f.key.agent_id).unwrap(),
        before
    );
}
#[tokio::test]
async fn missing_lease_is_durable_attention_not_joined() {
    let f = Fixture::stop(TaskKind::AgentMessageWait);
    assert_eq!(
        settle_proven_target(f.db(), &f.key, &f.target, None, f.time).unwrap(),
        ControlCanonicalDisposition::DurablyHandedOff
    );
    let saved = f
        .db()
        .control_obligation(&f.key, &f.target)
        .unwrap()
        .unwrap();
    assert_eq!(saved.state, ControlObligationState::NeedsAttention);
    assert_eq!(
        saved.completion_evidence.as_ref().unwrap()["physical_completion_proven"],
        false
    );
    assert_eq!(
        settle_proven_target(f.db(), &f.key, &f.target, None, f.time).unwrap(),
        ControlCanonicalDisposition::DurablyHandedOff
    );
    assert_eq!(
        f.db().control_obligation(&f.key, &f.target).unwrap(),
        Some(saved)
    );
}
#[tokio::test]
async fn same_id_replacement_cannot_use_old_registration_proof() {
    let f = Fixture::stop(TaskKind::AgentMessageWait);
    let record = f.ledger.for_task(&f.task).unwrap();
    let mut replacement = f.task.clone();
    replacement.created_at += chrono::Duration::seconds(1);
    replacement.updated_at = replacement.created_at;
    // Deliberately replace the generation as a corruption fixture; the
    // production repository correctly rejects Interrupted -> Running.
    f.db().connection().unwrap().execute(
        "UPDATE tasks SET status='running', revision=revision+1, created_at=?1, updated_at=?1, completed_at=NULL, payload_json=?2 WHERE task_id=?3",
        rusqlite::params![replacement.created_at.to_rfc3339(), serde_json::to_string(&crate::runtime_db::repositories::slim_task_record_for_payload(&replacement)).unwrap(), replacement.id],
    ).unwrap();
    assert_eq!(
        settle_proven_target(
            f.db(),
            &f.key,
            &f.target,
            record.proof(&f.key, &f.target).await.unwrap(),
            f.time
        )
        .unwrap(),
        ControlCanonicalDisposition::DurablyHandedOff
    );
    assert_eq!(
        f.db().tasks().latest(&f.task.id).unwrap(),
        Some(replacement)
    );
}
#[tokio::test]
async fn preparing_registration_is_not_missing_and_cannot_be_joined_early() {
    let f = Fixture::stop(TaskKind::AgentMessageWait);
    let ledger = ControlRegistrationLedger::default();
    let ticket = ledger.before_active_task_sql(&f.task, f.key.identity_incarnation, 1);
    let record = ledger.for_task(&f.task).unwrap();
    let mut proof = Box::pin(record.proof(&f.key, &f.target));
    assert!(futures_util::poll!(proof.as_mut()).is_pending());
    drop(ticket);
    assert!(proof.await.unwrap().is_some());
}
#[tokio::test]
async fn startup_process_proof_does_not_claim_an_unknown_command_os_process_joined() {
    let f = Fixture::stop(TaskKind::CommandTask);
    let lock = RuntimeDbLock::try_lock(f._home.path().join("serve.lock")).unwrap();
    let handoff = tokio::sync::Mutex::new(());
    let guard = handoff.lock().await;
    let proof =
        ControlStartupProof::for_pre_activation_host(f.db(), &lock, lock.path(), &guard).unwrap();
    let observed = reconcile_control_scope_at_startup(
        f.db(),
        &f.key.agent_id,
        f.key.identity_incarnation,
        &proof,
        f.time,
    )
    .unwrap();
    assert_eq!(observed[0].2, ControlCanonicalDisposition::DurablyHandedOff);
    assert_eq!(
        f.db()
            .control_obligation(&f.key, &f.target)
            .unwrap()
            .unwrap()
            .state,
        ControlObligationState::NeedsAttention
    );
}
#[tokio::test]
async fn startup_process_proof_can_settle_an_original_pure_runtime_monitor() {
    let f = Fixture::stop(TaskKind::AgentMessageWait);
    let lock = RuntimeDbLock::try_lock(f._home.path().join("serve.lock")).unwrap();
    let handoff = tokio::sync::Mutex::new(());
    let guard = handoff.lock().await;
    let proof =
        ControlStartupProof::for_pre_activation_host(f.db(), &lock, lock.path(), &guard).unwrap();
    let before = f.db().tasks().latest(&f.task.id).unwrap();
    let observed = reconcile_control_scope_at_startup(
        f.db(),
        &f.key.agent_id,
        f.key.identity_incarnation,
        &proof,
        f.time,
    )
    .unwrap();
    assert_eq!(observed[0].2, ControlCanonicalDisposition::Completed);
    assert_eq!(f.db().tasks().latest(&f.task.id).unwrap(), before);
}
#[tokio::test]
async fn retired_original_scope_can_handoff_without_installing_state() {
    let f = Fixture::stop(TaskKind::CommandTask);
    let before_state = f.db().agent_states().latest("default").unwrap();
    let identity = f
        .db()
        .agent_identities()
        .tombstone_with_closed_supervision("default")
        .unwrap();
    let mut reservations = super::super::mutation_owner::MutationOwner::reserve_all(vec![f
        .runtime
        .inner
        .mutation_owner
        .clone()])
    .await
    .unwrap();
    super::super::mutation_owner::MutationReservation::begin_all(
        &mut reservations,
        "retired-metadata-publication".into(),
    )
    .unwrap();
    super::super::mutation_owner::MutationReservation::committed_all(
        &mut reservations,
        vec![super::super::mutation_owner::KnownCommit::Metadata(
            Arc::new(super::super::mutation_owner::IdentityMutationFacts {
                identity: Some(Arc::new(identity.clone())),
                state: None,
            }),
        )],
    )
    .unwrap();
    super::super::mutation_owner::MutationReservation::publish_all_known(&mut reservations)
        .unwrap();
    drop(reservations);
    assert!(f.runtime.inner.mutation_owner.capture().unwrap().is_none());
    assert!(f.runtime.begin_mutation().await.is_err());
    assert_eq!(
        f.runtime
            .reconcile_absent_control_target(&f.key, &f.target, None)
            .await
            .unwrap(),
        ControlCanonicalDisposition::DurablyHandedOff
    );
    assert!(f.runtime.inner.mutation_owner.capture().unwrap().is_none());
    assert_eq!(
        f.db().agent_states().latest("default").unwrap(),
        before_state
    );
    assert_eq!(
        f.db().agent_identities().latest("default").unwrap(),
        Some(identity)
    );
    assert_eq!(
        f.db()
            .control_obligation(&f.key, &f.target)
            .unwrap()
            .unwrap()
            .state,
        ControlObligationState::NeedsAttention
    );
}

#[tokio::test]
async fn original_obligation_cas_does_not_open_an_unknown_owner() {
    let f = Fixture::stop(TaskKind::CommandTask);
    let mut reservation = f.runtime.inner.mutation_owner.reserve().await.unwrap();
    let original = reservation
        .begin("unresolved-later-state-operation".into())
        .unwrap();
    drop(reservation);
    assert!(f
        .runtime
        .reconcile_absent_control_target(&f.key, &f.target, None)
        .await
        .is_err());
    assert_eq!(
        f.db()
            .control_obligation(&f.key, &f.target)
            .unwrap()
            .unwrap()
            .state,
        ControlObligationState::Pending
    );
    assert!(matches!(f.runtime.inner.mutation_owner.capture(),
        Err(super::super::mutation_owner::MutationOwnerError::NeedsReconcile(key)) if key == original));
}

#[tokio::test]
async fn loaded_without_original_plan_hands_off_exact_targets_without_replaying_state() {
    let f = Fixture::stop(TaskKind::CommandTask);
    let durable = f.db().agent_states().latest("default").unwrap();
    let live = f.runtime.inner.agent.lock().await.state.clone();
    let task = f.db().tasks().latest(&f.task.id).unwrap();
    let receipt = f.db().control_receipt_for_recovery(&f.key).unwrap();
    f.runtime
        .reconcile_loaded_control_obligations()
        .await
        .unwrap();
    let saved = f
        .db()
        .control_obligation(&f.key, &f.target)
        .unwrap()
        .unwrap();
    assert_eq!(saved.state, ControlObligationState::NeedsAttention);
    assert_eq!(
        saved.completion_evidence.as_ref().unwrap()["physical_completion_proven"],
        false
    );
    assert_eq!(f.db().agent_states().latest("default").unwrap(), durable);
    assert_eq!(f.runtime.inner.agent.lock().await.state, live);
    assert_eq!(f.db().tasks().latest(&f.task.id).unwrap(), task);
    assert_eq!(
        f.db().control_receipt_for_recovery(&f.key).unwrap(),
        receipt
    );
    f.runtime
        .reconcile_loaded_control_obligations()
        .await
        .unwrap();
    assert_eq!(
        f.db().control_obligation(&f.key, &f.target).unwrap(),
        Some(saved)
    );
}

#[tokio::test]
async fn loaded_recovery_resumes_the_original_run_plan_instead_of_claiming_absence() {
    let home = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        home.path().into(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(crate::provider::StubProvider::new("unused")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    runtime
        .enqueue(crate::types::MessageEnvelope::new(
            "default",
            crate::types::MessageKind::OperatorPrompt,
            crate::types::MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            crate::types::Priority::Normal,
            crate::types::MessageBody::Text {
                text: "original run".into(),
            },
        ))
        .await
        .unwrap();
    let super::super::scheduler_executor::RunLoopPoll::Message(scheduled) =
        super::super::scheduler_executor::SchedulerDecisionExecutor::new(&runtime)
            .poll()
            .await
            .unwrap()
    else {
        panic!("expected original canonical claim")
    };
    let (key, invocation) =
        runtime.freeze_direct_control(ControlAction::Stop, AuthorityClass::OperatorInstruction);
    let mut mutation = runtime.begin_mutation().await.unwrap();
    let prepared = runtime
        .prepare_runtime_control(&mutation, key.clone(), invocation)
        .await
        .unwrap();
    let target = prepared
        .command
        .cancellation_targets()
        .iter()
        .find(|target| target.target_kind == ControlCancellationKind::Run)
        .unwrap()
        .clone();
    let digest = prepared.command.command_digest().to_string();
    mutation.commit_control(&prepared).await.unwrap();
    drop(mutation);
    let original = runtime
        .inner
        .control_cancellations
        .prepared_for_receipt(&key, &digest)
        .unwrap()
        .unwrap();
    tokio::time::timeout(
        std::time::Duration::from_secs(2),
        runtime.reconcile_loaded_control_obligations(),
    )
    .await
    .unwrap()
    .unwrap();
    let resumed = runtime
        .inner
        .control_cancellations
        .prepared_for_receipt(&key, &digest)
        .unwrap()
        .unwrap();
    assert_eq!(original.0, resumed.0);
    assert!(Arc::ptr_eq(&original.1, &resumed.1));
    let pending = runtime
        .inner
        .runtime_db
        .control_obligation(&key, &target)
        .unwrap()
        .unwrap();
    assert_eq!(pending.state, ControlObligationState::Pending);
    assert!(pending.completion_evidence.is_none());
    // Actual processing completion, not clearing State.current_run_id,
    // is the original Run lease's completion proof.
    drop(scheduled);
    tokio::time::timeout(
        std::time::Duration::from_secs(2),
        runtime.inner.control_cancellations.drain(),
    )
    .await
    .unwrap()
    .unwrap();
    let completed = runtime
        .inner
        .runtime_db
        .control_obligation(&key, &target)
        .unwrap()
        .unwrap();
    assert_eq!(completed.state, ControlObligationState::Completed);
    assert_eq!(
        completed.completion_evidence.as_ref().unwrap()["joined"],
        true
    );
}

#[tokio::test]
async fn loaded_obligation_recovery_keeps_an_unrelated_unknown_attempt_fenced() {
    let f = Fixture::stop(TaskKind::CommandTask);
    let mut reservation = f.runtime.inner.mutation_owner.reserve().await.unwrap();
    let original = reservation
        .begin("later-unknown-before-loaded-recovery".into())
        .unwrap();
    drop(reservation);
    assert!(f
        .runtime
        .reconcile_loaded_control_obligations()
        .await
        .is_err());
    assert_eq!(
        f.db()
            .control_obligation(&f.key, &f.target)
            .unwrap()
            .unwrap()
            .state,
        ControlObligationState::Pending
    );
    assert!(matches!(f.runtime.inner.mutation_owner.capture(),
        Err(super::super::mutation_owner::MutationOwnerError::NeedsReconcile(key)) if key == original));
}

#[tokio::test]
async fn worktree_cleanup_evidence_overlays_only_the_exact_current_terminal_generation() {
    let f = Fixture::stop_published(TaskKind::WorktreeSubagentTask).await;
    let target = f
        .db()
        .pending_control_obligations(&f.key.agent_id, f.key.identity_incarnation)
        .unwrap()
        .into_iter()
        .find(|(_, target)| target.target_kind == ControlCancellationKind::Worktree)
        .unwrap()
        .1;
    let terminal = f.db().tasks().latest(&f.task.id).unwrap().unwrap();
    let mut detail = terminal.detail.clone().unwrap();
    detail["worktree"]["cleanup_status"] = json!("retained");
    detail["worktree"]["retained_for_review"] = json!(true);
    // This is exact completed cleanup evidence, not a synthetic Task write.
    let ledger = &f.runtime.inner.input_evidence_budget;
    let limits = ledger.limits();
    let request = crate::runtime_db::task_snapshot::TaskDomainLoadRequest {
        recovery_at: None,
        query: Default::default(),
        capture: crate::runtime::resident_task::TaskCaptureRequest::current(),
        record_limit: usize::try_from(limits.record_limit).unwrap().min(65_536),
        byte_limit: usize::try_from(
            limits
                .history_per_agent_bytes
                .checked_add(limits.pending_per_agent_bytes)
                .unwrap(),
        )
        .unwrap()
        .min(64 * 1024 * 1024),
    };
    let scope = super::super::resident_input_evidence::InputEvidenceScope {
        agent_id: f.key.agent_id.clone(),
        identity_incarnation: f.key.identity_incarnation,
    };
    let mut capsule = super::super::task_status_metadata::OriginalControlMetadataCapsule::completed(
        scope,
        &f.key,
        &target,
        json!({"cleanup":"retained","detail":detail}),
        f.time,
    );
    f.runtime
        .commit_control_worktree_metadata(&mut capsule, &request)
        .await
        .unwrap();
    let overlay =
        overlay_control_worktree_evidence(f.db(), &terminal, f.key.identity_incarnation).unwrap();
    assert_eq!(
        overlay.detail.as_ref().unwrap()["worktree"]["cleanup_status"],
        "retained"
    );
    assert_eq!(
        f.db().tasks().latest(&f.task.id).unwrap(),
        Some(terminal.clone())
    );
    let status = f.runtime.task_status_snapshot(&f.task.id).await.unwrap();
    assert_eq!(
        status.child_supervision.unwrap().cleanup_status.as_deref(),
        Some("retained")
    );
    let output = f.runtime.task_output(&f.task.id, false, 0).await.unwrap();
    assert_eq!(
        output
            .task
            .child_supervision
            .unwrap()
            .cleanup_status
            .as_deref(),
        Some("retained")
    );
    assert_eq!(
        f.runtime.task_record(&f.task.id).await.unwrap(),
        Some(terminal.clone())
    );
    let mut successor = terminal.clone();
    successor.created_at += chrono::Duration::seconds(1);
    assert_eq!(
        overlay_control_worktree_evidence(f.db(), &successor, f.key.identity_incarnation).unwrap(),
        successor
    );
    let mut active = terminal;
    active.status = TaskStatus::Running;
    assert_eq!(
        overlay_control_worktree_evidence(f.db(), &active, f.key.identity_incarnation).unwrap(),
        active
    );
}

#[tokio::test]
async fn original_worktree_completion_exposes_only_cleanup_fields_and_replay_preserves_them() {
    let f = Fixture::stop_published(TaskKind::WorktreeSubagentTask).await;
    let target = f
        .db()
        .pending_control_obligations(&f.key.agent_id, f.key.identity_incarnation)
        .unwrap()
        .into_iter()
        .find(|(_, target)| target.target_kind == ControlCancellationKind::Worktree)
        .unwrap()
        .1;
    let original = f.db().tasks().latest(&f.task.id).unwrap().unwrap();
    let evidence = json!({"detail":{"worktree":{"path":"/cannot-overlay","branch":"cannot-overlay",
        "cleanup_status":"retained","retained_for_review":true,"auto_cleaned_up":false,
        "changed_files":["src/a.rs"],"cleanup_error":null}}});
    f.db()
        .complete_control_obligation(&f.key, &target, f.time, evidence.clone())
        .unwrap();
    let read = || f.db().control_obligation(&f.key, &target).unwrap().unwrap();
    let saved = read();
    assert_eq!(saved.target, target);
    assert_eq!(saved.state, ControlObligationState::Completed);
    assert_eq!(saved.completion_evidence, Some(evidence));

    let mut expected = original.clone();
    let worktree = expected.detail.as_mut().unwrap()["worktree"]
        .as_object_mut()
        .unwrap();
    worktree.extend(
        json!({"cleanup_status":"retained","retained_for_review":true,
            "auto_cleaned_up":false,"changed_files":["src/a.rs"],"cleanup_error":null})
        .as_object()
        .unwrap()
        .clone(),
    );
    let overlay = || {
        overlay_control_worktree_evidence(f.db(), &original, f.key.identity_incarnation).unwrap()
    };
    assert_eq!(overlay(), expected);
    f.db()
        .complete_control_obligation(
            &f.key,
            &target,
            f.time + chrono::Duration::seconds(1),
            json!({"detail":{"worktree":{"cleanup_status":"replacement"}}}),
        )
        .unwrap();
    assert_eq!(
        read(),
        saved,
        "completed replay cannot replace accepted original cleanup evidence"
    );
    assert_eq!(overlay(), expected);
    let completed: u64 = f
        .db()
        .connection()
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM control_cancellation_obligations
             WHERE target_kind='worktree' AND state='completed'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(completed, 1);
    assert_eq!(
        f.db().tasks().latest(&f.task.id).unwrap().unwrap(),
        original
    );
}

#[tokio::test]
async fn cleanup_observation_failure_rolls_back_the_actual_control_completion() {
    let f = Fixture::stop(TaskKind::WorktreeSubagentTask);
    let target = f
        .db()
        .pending_control_obligations(&f.key.agent_id, f.key.identity_incarnation)
        .unwrap()
        .into_iter()
        .find(|(_, target)| target.target_kind == ControlCancellationKind::Worktree)
        .unwrap()
        .1;
    let before = f.db().control_obligation(&f.key, &target).unwrap().unwrap();
    assert_eq!(before.state, ControlObligationState::Pending);
    assert!(before.completion_evidence.is_none());
    // Let the real CAS succeed, then perturb its observation so the
    // post-write check fails and both writes must roll back together.
    f.db()
        .connection()
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER hide_completed_worktree AFTER UPDATE ON control_cancellation_obligations
             WHEN OLD.state='pending' AND NEW.state='completed' AND NEW.target_kind='worktree'
             BEGIN
                 UPDATE control_cancellation_obligations SET state='needs_attention'
                 WHERE agent_id=NEW.agent_id AND identity_incarnation=NEW.identity_incarnation
                   AND command_id=NEW.command_id AND obligation_id=NEW.obligation_id;
             END;",
        )
        .unwrap();
    let error = f
        .db()
        .complete_control_obligation(
            &f.key,
            &target,
            f.time + chrono::Duration::seconds(1),
            json!({"detail":{"worktree":{"cleanup_status":"retained"}}}),
        )
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "Control completion omitted its actual cleanup metadata"
    );
    assert_eq!(
        f.db().control_obligation(&f.key, &target).unwrap(),
        Some(before)
    );
}
