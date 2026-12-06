use super::super::retired_tables_test_support::{
    drop_retired_task_tables, ensure_retired_task_tables_absent,
};
use super::*;
use crate::{
    domain::execution_protocol::{ExecutionAttempt, ExecutionProtocolCommand},
    runtime_db::{
        input_evidence_snapshot::{
            legacy_recovery::ExclusiveStartupInputRecovery, register_committed_input_evidence_tx,
            CanonicalInputEvidence,
        },
        task_result_settlement::{self as results, TaskResultWriteLimits},
        transitions::{
            AgentStateMutation, ExecutionProtocolTransition, PreparedInputTransition,
            PreparedQueueTransition, QueueMutation, QueueOperation, QueueTransitionCommand,
            StartupInputRecoveryScope,
        },
        RuntimeDbLock,
    },
    types::{
        AdmissionContext, AgentStatus, MessageDeliverySurface, QueueEntryRecord, QueueEntryStatus,
    },
};

fn fresh_without_retired_task_tables() -> Result<(tempfile::TempDir, RuntimeDb)> {
    let (dir, db) = fresh()?;
    db.transaction(|tx| drop_retired_task_tables(tx))?;
    Ok((dir, db))
}

fn seed(
    db: &RuntimeDb,
    ledger: &InputEvidenceBudgetLedger,
) -> Result<(ResidentTaskDomain, String)> {
    seed_with_attempt(db, ledger, "activation:message:startup-task-source")
}

fn seed_with_attempt(
    db: &RuntimeDb,
    ledger: &InputEvidenceBudgetLedger,
    attempt_id: &str,
) -> Result<(ResidentTaskDomain, String)> {
    let mut source = MessageEnvelope::new(
        "task-agent",
        MessageKind::Control,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "original startup source".into(),
        },
    );
    source.id = "startup-task-source".into();
    source.created_at = at();
    let queued = QueueEntryRecord {
        message_id: source.id.clone(),
        agent_id: source.agent_id.clone(),
        priority: source.priority.clone(),
        status: QueueEntryStatus::Queued,
        created_at: at(),
        updated_at: at(),
    };
    let before = db
        .agent_states()
        .latest("task-agent")?
        .context("original State missing")?;
    let mut pending = before.clone();
    pending.pending = 1;
    let queue_command = |mutation, state, evidence| QueueTransitionCommand {
        agent_id: "task-agent".into(),
        operation: QueueOperation::Admit,
        mutation,
        scheduler_claim_work_item: None,
        agent_state: state,
        message_evidence: evidence,
        transcript_entries: vec![],
        turn_record: None,
        audit_events: vec![],
        notify_scheduler: false,
        fault: None,
        brief_evidence: vec![],
    };
    let admit = PreparedInputTransition::queue(
        scope(),
        "startup-source-admit".into(),
        at(),
        PreparedQueueTransition::new(queue_command(
            QueueMutation::Upsert(queued.clone()),
            Some(AgentStateMutation {
                expected: Some(Box::new(before)),
                record: Box::new(pending),
            }),
            vec![source],
        )),
    )?;
    db.transitions_in_scope(&scope())
        .commit_prepared_transition(&admit)?;
    let source = db
        .messages()
        .by_id(Some("task-agent"), "startup-task-source")?
        .context("actual admitted source missing")?;
    let before = db
        .agent_states()
        .latest("task-agent")?
        .context("pending State missing")?;
    let mut running = before.clone();
    running.pending = 0;
    running.status = AgentStatus::AwakeRunning;
    running.current_run_id = Some("startup-task-run".into());
    let control_revision: u64 = db.connection()?.query_row(
        "SELECT control_revision FROM agent_states WHERE agent_id='task-agent'",
        [],
        |r| r.get(0),
    )?;
    let attempt = ExecutionAttempt {
        input_projection: None,
        attempt_id: attempt_id.into(),
        agent_id: "task-agent".into(),
        source_message_id: Some(source.id.clone()),
        source: ExecutionSource {
            identity: ExecutionSourceIdentity::QueueMessage {
                message_id: source.id.clone(),
            },
            generation: source.message_seq.unwrap(),
        },
        binding: ExecutionBinding::Conversation {
            interaction_id: source.id.clone(),
        },
        provenance: ExecutionProvenance {
            origin: ExecutionOrigin::Operator,
            trust: ExecutionTrust::OperatorInstruction,
            priority: ExecutionPriority::Normal,
            correlation_id: None,
            causation_id: None,
        },
        admitted_fences: AdmittedFences {
            source_revision: source.message_seq.unwrap(),
            work_item_source_revision: None,
            work_item_generation: None,
            rejoin: None,
            agent_control_revision: control_revision,
            host_registry_revision: 1,
        },
        state: ExecutionAttemptState::Open,
        run_id: None,
        turn_id: None,
        recovery_of_attempt_id: None,
        terminal_outcome_id: None,
        admitted_at: at().to_rfc3339(),
        terminal_at: None,
    };
    let mut dequeued = queued;
    dequeued.status = QueueEntryStatus::Dequeued;
    let mut claim = PreparedQueueTransition::new(queue_command(
        QueueMutation::Consume(dequeued),
        Some(AgentStateMutation {
            expected: Some(Box::new(before)),
            record: Box::new(running),
        }),
        vec![],
    ));
    claim.command.operation = QueueOperation::Claim;
    claim.execution_protocol = ExecutionProtocolTransition {
        bootstrap: Some(ExecutionProtocolState::empty("task-agent")),
        commands: vec![ExecutionProtocolCommand::Admit(Box::new(AdmitExecution {
            attempt,
        }))],
    };
    let claim =
        PreparedInputTransition::queue(scope(), "startup-source-claim".into(), at(), claim)?;
    db.transitions_in_scope(&scope())
        .commit_prepared_transition(&claim)?;
    db.transaction(|tx| {
        let mut terminal = task("startup-metadata-task", TaskStatus::Completed);
        terminal.parent_message_id = Some("startup-metadata-result".into());
        terminal.detail = Some(serde_json::json!({"rejoin_obligation_id":terminal.id,"rejoin_generation":1,"parent_turn_id":"original-parent"}));
        let mut message = MessageEnvelope::new("task-agent", MessageKind::TaskResult,
            MessageOrigin::Task { task_id: terminal.id.clone() }, AuthorityClass::RuntimeInstruction,
            Priority::Next, MessageBody::Text { text: "completed original Task".into() });
        message = message.with_admission(MessageDeliverySurface::TaskRejoin, AdmissionContext::RuntimeOwned);
        message.id = terminal.parent_message_id.clone().unwrap(); message.task_id = Some(terminal.id.clone()); message.created_at = at();
        let result = TaskResultSettlementRecord::pending(&terminal, &message, at())?.context("pending Result missing")?;
        let keys = BTreeSet::from([TaskKey::new(TaskFamily::Task,&terminal.id), TaskKey::new(TaskFamily::ResultSettlement,&result.result_identity)]);
        let proof = prepare_task_write_tx(tx,&scope(),&keys)?;
        repositories::upsert_task_tx(tx,&terminal)?;
        let (message,_) = append_message_tx(tx,&message)?;
        register_committed_input_evidence_tx(tx,&scope(),&[CanonicalInputEvidence::Message(message.clone())])?;
        results::prepare_upsert_pending_tx(tx,&terminal,&result,TaskResultWriteLimits::default())?.execute()?;
        results::prepare_admit_message_tx(tx,"task-agent",&message.id,attempt_id,at(),TaskResultWriteLimits::default())?.execute()?;
        let actual_state = crate::runtime_db::context_inputs::ContextDurableRead::new(tx,"task-agent").scope_facts()?.state.context("claimed State missing")?;
        register_task_writes_with_budget_tx(tx,&proof,&keys,&actual_state,&request(),ledger)?;
        let domain = prepare_task_domain_snapshot_with_budget_tx(tx,&scope(),&request(),ledger)?.require_current()?.resident;
        Ok((domain,result.result_identity))
    })
}

fn insert_unowned_admitted_result(
    tx: &Transaction<'_>,
    task_id: &str,
    message_id: &str,
    activation_id: &str,
) -> Result<TaskKey> {
    let mut terminal = task(task_id, TaskStatus::Completed);
    terminal.detail = Some(
        serde_json::json!({"rejoin_obligation_id":terminal.id,"rejoin_generation":1,"parent_turn_id":"original-parent"}),
    );
    let mut message = MessageEnvelope::new(
        "task-agent",
        MessageKind::TaskResult,
        MessageOrigin::Task {
            task_id: terminal.id.clone(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Next,
        MessageBody::Text {
            text: "original result".into(),
        },
    );
    message.id = message_id.into();
    message.task_id = Some(terminal.id.clone());
    message.created_at = at();
    terminal.parent_message_id = Some(message.id.clone());
    let (message, _) = append_message_tx(tx, &message)?;
    let mut result = TaskResultSettlementRecord::pending(&terminal, &message, at())?
        .context("pending original Result missing")?;
    result.state = TaskResultSettlementState::CallerAdmitted;
    result.activation_id = Some(activation_id.into());
    result.admitted_at = Some(at());
    repositories::upsert_task_tx(tx, &terminal)?;
    upsert_pending_tx(tx, &result)?;
    Ok(TaskKey::new(
        TaskFamily::ResultSettlement,
        &result.result_identity,
    ))
}

fn recover(
    db: &RuntimeDb,
    lease: &RuntimeDbLock,
    path: &std::path::Path,
    guard: &tokio::sync::MutexGuard<'_, ()>,
    ledger: &InputEvidenceBudgetLedger,
) -> Result<()> {
    let cap = ExclusiveStartupInputRecovery::for_pre_activation_host(db, lease, path, guard)?;
    let scopes = vec![StartupInputRecoveryScope::Current(scope())];
    db.recover_interrupted_runtime_state_at_startup_with_tasks_in_scopes(
        &scopes, &cap, ledger, None,
    )?;
    Ok(())
}

fn attach_terminal_source(db: &RuntimeDb, kind: crate::types::TurnTerminalKind) -> Result<()> {
    use crate::types::{
        LiveInputBatchRecord, LiveInputSafePoint, TurnOwner, TurnRecord, TurnTerminalSummary,
        TurnTriggerSummary,
    };
    db.transaction(|tx| {
        let source = crate::runtime_db::context_inputs::ContextDurableRead::new(tx, "task-agent")
            .message_by_id("startup-task-source")?
            .context("source missing")?;
        let mut turn = TurnRecord::new("task-agent", "startup-terminal-turn", 1);
        turn.owner = Some(TurnOwner::Conversation {
            interaction_id: source.id.clone(),
        });
        turn.trigger = Some(TurnTriggerSummary {
            message_id: Some(source.id.clone()),
            kind: source.kind,
            origin: source.origin,
            authority_class: source.authority_class,
            priority: source.priority,
            trigger_kind: None,
            task_id: None,
        });
        turn.input_message_ids = vec![source.id];
        turn.live_input_batches.push(LiveInputBatchRecord {
            activation_id: "activation:message:startup-task-source".into(),
            safe_point: LiveInputSafePoint::new("activation:message:startup-task-source", 1),
            cutoff: at(),
            max_items: 1,
            max_bytes: 1024,
            rendered_bytes: 0,
            result_identities: vec![],
            ordinary_message_ids: vec![],
            items: vec![],
        });
        turn.terminal = Some(TurnTerminalSummary {
            kind,
            reason: None,
            no_brief_reason: None,
            completed_at: at(),
            duration_ms: 1,
        });
        crate::runtime_db::repositories::upsert_turn_record_tx(tx, &turn)?;
        register_committed_input_evidence_tx(tx, &scope(), &[CanonicalInputEvidence::Turn(turn)])?;
        Ok(())
    })
}

#[test]
fn startup_finalization_registers_original_task_result_version() -> Result<()> {
    for kind in [
        crate::types::TurnTerminalKind::Aborted,
        crate::types::TurnTerminalKind::Completed,
    ] {
        for initially_interrupted in [false, true] {
            for has_coverage in [false, true] {
                let (dir, db) = fresh_without_retired_task_tables()?;
                let ledger = InputEvidenceBudgetLedger::new(StateMemoryLimits::default())?;
                let (_, id) = seed(&db, &ledger)?;
                let path = dir.path().join("startup-maintenance.lock");
                let lease = RuntimeDbLock::try_lock(&path)?;
                let handoff = tokio::sync::Mutex::new(());
                let guard = handoff.try_lock().unwrap();
                if initially_interrupted {
                    recover(&db, &lease, &path, &guard, &ledger)?;
                }
                let key = TaskKey::new(TaskFamily::ResultSettlement, &id);
                if !has_coverage {
                    db.transaction(|tx| {
                        // Model owned facts at the initial revision, with no
                        // persisted coverage row from which to read that revision.
                        tx.execute("DELETE FROM task_domain_current", [])?;
                        tx.execute("UPDATE tasks SET task_publication_revision=1 WHERE identity_incarnation IS NOT NULL", [])?;
                        tx.execute("UPDATE task_result_settlements SET task_publication_revision=1 WHERE identity_incarnation IS NOT NULL", [])?;
                        Ok(())
                    })?;
                }
                let (prior_result, prior_revision) = db.transaction(|tx| {
                    Ok((
                        publication(tx, &scope(), &key)?.context("original Result not owned")?,
                        current_coverage(tx, &scope())?.map_or(1, |coverage| coverage.revision),
                    ))
                })?;
                attach_terminal_source(&db, kind)?;
                recover(&db, &lease, &path, &guard, &ledger)?;
                db.transaction(|tx| {
                    let stored =
                        stored_on(tx, "task-agent", &key)?.context("settled Result missing")?;
                    let CanonicalTaskFact::ResultSettlement(result) = &stored.fact else {
                        unreachable!()
                    };
                    assert_eq!(result.state, TaskResultSettlementState::Settled);
                    let revision = qualification::validate_member(
                        tx,
                        &scope(),
                        binding(tx, &scope())?.as_deref(),
                        &key,
                        &stored,
                    )?;
                    assert_eq!(revision, prior_revision + 1);
                    assert!(revision > prior_result.revision);
                    prepare_task_domain_snapshot_with_budget_tx(tx, &scope(), &request(), &ledger)?
                        .require_current()?;
                    ensure_retired_task_tables_absent(tx)?;
                    Ok(())
                })?;
                recover(&db, &lease, &path, &guard, &ledger)?;
                assert_eq!(
                    db.transaction(|tx| publication(tx, &scope(), &key))?
                        .unwrap()
                        .revision,
                    prior_revision + 1
                );
            }
        }
    }
    Ok(())
}

#[test]
fn startup_finalization_result_ack_failure_rolls_back_original_writes() -> Result<()> {
    let (dir, db) = fresh_without_retired_task_tables()?;
    let ledger = InputEvidenceBudgetLedger::new(StateMemoryLimits::default())?;
    let (_, id) = seed(&db, &ledger)?;
    attach_terminal_source(&db, crate::types::TurnTerminalKind::Aborted)?;
    let key = TaskKey::new(TaskFamily::ResultSettlement, &id);
    let original_queue = current_queue(&db, &ledger)?;
    let original = db.transaction(|tx| {
        Ok((
            stored_on(tx, "task-agent", &key)?,
            publication(tx, &scope(), &key)?,
        ))
    })?;
    db.connection()?.execute_batch(
        "CREATE TRIGGER fail_startup_result_ack BEFORE UPDATE OF task_publication_revision ON task_result_settlements
         WHEN OLD.state='settled' AND NEW.task_publication_revision IS NOT OLD.task_publication_revision
         BEGIN SELECT RAISE(ABORT,'startup Result ACK failed'); END;",
    )?;
    let path = dir.path().join("startup-maintenance.lock");
    let lease = RuntimeDbLock::try_lock(&path)?;
    let handoff = tokio::sync::Mutex::new(());
    let guard = handoff.try_lock().unwrap();
    assert!(format!(
        "{:#}",
        recover(&db, &lease, &path, &guard, &ledger).unwrap_err()
    )
    .contains("startup Result ACK failed"));
    db.transaction(|tx| {
        assert_eq!(
            (stored_on(tx, "task-agent", &key)?, publication(tx, &scope(), &key)?),
            original
        );
        assert_eq!(tx.query_row("SELECT lifecycle_state FROM execution_protocol_attempts WHERE attempt_id='activation:message:startup-task-source'", [], |r| r.get::<_,String>(0))?, "open");
        assert_eq!(tx.query_row("SELECT COUNT(*) FROM audit_events WHERE kind='startup_interrupted_attempt_finalized'", [], |r| r.get::<_,u64>(0))?, 0);
        Ok(())
    })?;
    assert_eq!(original_queue.0, QueueEntryStatus::Dequeued);
    assert_eq!(current_queue(&db, &ledger)?, original_queue);
    db.transaction(|tx| ensure_retired_task_tables_absent(tx))?;
    Ok(())
}

#[test]
fn startup_finalization_does_not_adopt_unqualified_result() -> Result<()> {
    let (dir, db) = fresh_without_retired_task_tables()?;
    let ledger = InputEvidenceBudgetLedger::new(StateMemoryLimits::default())?;
    seed(&db, &ledger)?;
    attach_terminal_source(&db, crate::types::TurnTerminalKind::Aborted)?;
    let key = db.transaction(|tx| {
        insert_unowned_admitted_result(
            tx,
            "late-startup-task",
            "late-startup-result",
            "activation:message:startup-task-source",
        )
    })?;
    let path = dir.path().join("startup-maintenance.lock");
    let lease = RuntimeDbLock::try_lock(&path)?;
    let handoff = tokio::sync::Mutex::new(());
    let guard = handoff.try_lock().unwrap();
    recover(&db, &lease, &path, &guard, &ledger)?;
    db.transaction(|tx| {
        let stored = stored_on(tx, "task-agent", &key)?.context("late Result body missing")?;
        assert!(is_raw_owned_address(tx, "task-agent", &key)?);
        assert_eq!(publication(tx, &scope(), &key)?, None);
        let error = qualification::validate_member(tx, &scope(), None, &key, &stored)
            .expect_err("late Result must stay ineligible");
        assert!(matches!(
            error.downcast_ref::<TaskSnapshotError>(),
            Some(TaskSnapshotError::NeedsPreparation(actual)) if actual == &key
        ));
        ensure_retired_task_tables_absent(tx)?;
        Ok(())
    })
}

#[test]
fn startup_finalization_rejects_inconsistent_canonical_result() -> Result<()> {
    let (dir, db) = fresh()?;
    let ledger = InputEvidenceBudgetLedger::new(StateMemoryLimits::default())?;
    seed(&db, &ledger)?;
    attach_terminal_source(&db, crate::types::TurnTerminalKind::Aborted)?;
    // Keep the accepted payload so the normalized projection contradicts it.
    // An internally consistent offline rewrite is not a publication revision.
    db.transaction(|tx| {
        drop_retired_task_tables(tx)?;
        assert_eq!(
            tx.execute(
                "UPDATE task_result_settlements SET updated_at='2026-10-02T00:00:00.000Z'
                 WHERE activation_id='activation:message:startup-task-source'",
                [],
            )?,
            1
        );
        Ok(())
    })?;
    let path = dir.path().join("startup-maintenance.lock");
    let lease = RuntimeDbLock::try_lock(&path)?;
    let handoff = tokio::sync::Mutex::new(());
    let guard = handoff.try_lock().unwrap();
    assert!(format!(
        "{:#}",
        recover(&db, &lease, &path, &guard, &ledger).unwrap_err()
    )
    .contains("Task normalized/payload projection mismatch"));
    assert_eq!(db.connection()?.query_row("SELECT lifecycle_state FROM execution_protocol_attempts WHERE attempt_id='activation:message:startup-task-source'", [], |r| r.get::<_,String>(0))?, "open");
    Ok(())
}

#[test]
fn startup_finalization_unbound_settles_only_original_result_without_granting_ownership(
) -> Result<()> {
    use crate::runtime_db::input_evidence_snapshot::legacy_recovery::legacy_seed_recovery_scope_tx;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("runtime.sqlite");
    let mut connection = Connection::open(&path)?;
    ensure_migration_table(&connection)?;
    for migration in MIGRATIONS.iter().filter(|m| m.version <= 89) {
        apply_migration(&mut connection, migration)?;
    }
    let (key, unrelated) = {
        let tx = connection.transaction()?;
        upsert_agent_state_tx(&tx, &AgentState::new("task-agent"))?;
        let key = insert_unowned_admitted_result(
            &tx,
            "unbound-startup-task",
            "unbound-startup-result",
            "unbound-original-activation",
        )?;
        let unrelated = insert_unowned_admitted_result(
            &tx,
            "unbound-unrelated-task",
            "unbound-unrelated-result",
            "unbound-unrelated-activation",
        )?;
        tx.execute(
            "INSERT INTO storage_domains(domain,schema_version,import_status,canonical_source,updated_at)
             VALUES('context_episode_anchors',1,'complete','db',?1)",
            [repositories::timestamp(at())],
        )?;
        tx.commit()?;
        (key, unrelated)
    };
    drop(connection);
    let db = RuntimeDb::open_and_migrate(&path, dir.path().join("runtime.lock"))?;
    db.transaction(|tx| drop_retired_task_tables(tx))?;
    let ledger = InputEvidenceBudgetLedger::new(StateMemoryLimits::default())?;
    let lock_path = dir.path().join("startup-maintenance.lock");
    let lease = RuntimeDbLock::try_lock(&lock_path)?;
    let handoff = tokio::sync::Mutex::new(());
    let held = handoff.try_lock().unwrap();
    let cap =
        ExclusiveStartupInputRecovery::for_pre_activation_host(&db, &lease, &lock_path, &held)?;
    db.transaction(|tx| {
        let seed = legacy_seed_recovery_scope_tx(tx, "task-agent")?;
        let original = stored_on(tx, "task-agent", &key)?.context("original Result missing")?;
        let untouched =
            stored_on(tx, "task-agent", &unrelated)?.context("unrelated Result missing")?;
        let CanonicalTaskFact::ResultSettlement(original) = original.fact else {
            unreachable!()
        };
        assert_eq!(original.state, TaskResultSettlementState::CallerAdmitted);
        assert!(is_raw_owned_address(tx, "task-agent", &key)?);
        let settled_at = at() + Duration::seconds(1);
        let disposition = results::TaskResultSettlementDisposition::InterruptedReplaySourceFinal;
        let mut metadata = prepare_exclusive_startup_task_metadata_tx(
            tx,
            &cap,
            &[StartupInputRecoveryScope::Unbound(seed.clone())],
            &ledger,
            Some(&[scope()]),
        )?;
        let before_owned_bytes = ledger.report()?.observed_bytes;
        assert_eq!(
            metadata.settle_finalized_activation(
                tx,
                "task-agent",
                "unbound-original-activation",
                disposition,
                settled_at,
            )?,
            1
        );
        assert_eq!(
            ledger.report()?.observed_bytes,
            before_owned_bytes,
            "temporary Result bodies must release their guards before the next activation"
        );
        metadata.finish(tx, &BTreeMap::new())?;
        let actual = stored_on(tx, "task-agent", &key)?.context("settled Result missing")?;
        let CanonicalTaskFact::ResultSettlement(actual) = actual.fact else {
            unreachable!()
        };
        assert_eq!(actual.state, TaskResultSettlementState::Settled);
        assert_eq!(actual.source, original.source);
        assert_eq!(actual.activation_id, original.activation_id);
        assert_eq!(actual.disposition, Some(disposition));
        assert_eq!(actual.settled_at, Some(settled_at));
        assert_eq!(stored_on(tx, "task-agent", &unrelated)?, Some(untouched));
        for key in [
            key.clone(),
            unrelated.clone(),
            TaskKey::new(TaskFamily::Task, "unbound-startup-task"),
            TaskKey::new(TaskFamily::Task, "unbound-unrelated-task"),
        ] {
            assert!(is_raw_owned_address(tx, "task-agent", &key)?);
            assert_eq!(publication(tx, &scope(), &key)?, None);
        }
        assert_eq!(legacy_seed_recovery_scope_tx(tx, "task-agent")?, seed);
        assert_eq!(
            tx.query_row("SELECT COUNT(*) FROM agent_identities", [], |r| r
                .get::<_, u64>(0))?,
            0
        );
        assert_eq!(
            tx.query_row("SELECT COUNT(*) FROM task_domain_current", [], |r| r
                .get::<_, u64>(0))?,
            0
        );
        ensure_retired_task_tables_absent(tx)?;
        Ok(())
    })
}

#[test]
fn startup_finalization_result_budget_precedes_damaged_body_decode() -> Result<()> {
    let (dir, db) = fresh()?;
    let ledger = InputEvidenceBudgetLedger::new(StateMemoryLimits::default())?;
    seed(&db, &ledger)?;
    attach_terminal_source(&db, crate::types::TurnTerminalKind::Aborted)?;
    db.connection()?.execute("UPDATE task_result_settlements SET payload_json=json_set(payload_json,'$.source_projection',hex(zeroblob(3*1024*1024)))", [])?;
    let path = dir.path().join("startup-maintenance.lock");
    let lease = RuntimeDbLock::try_lock(&path)?;
    let handoff = tokio::sync::Mutex::new(());
    let guard = handoff.try_lock().unwrap();
    let error = recover(&db, &lease, &path, &guard, &ledger).unwrap_err();
    assert!(
        !matches!(
            error.downcast_ref::<TaskSnapshotError>(),
            Some(TaskSnapshotError::ResourceExhausted(_))
        ),
        "{error:#}"
    );
    assert_eq!(db.connection()?.query_row("SELECT lifecycle_state FROM execution_protocol_attempts WHERE attempt_id='activation:message:startup-task-source'", [], |r| r.get::<_,String>(0))?, "open");
    assert_eq!(ledger.report()?.observed_bytes, 0);
    Ok(())
}

fn current_queue(
    db: &RuntimeDb,
    ledger: &InputEvidenceBudgetLedger,
) -> Result<(QueueEntryStatus, u64)> {
    db.transaction(|tx| {
        let selection = crate::runtime_db::current_query::CurrentSelection {
            queue_ids: BTreeSet::from(["startup-task-source".into()]),
            events_after: None,
        };
        let query = crate::runtime_db::current_query::prepare(
            tx,
            &scope(),
            Some(&selection),
            ledger,
            (64 * 1024 * 1024, 65_536),
        )?;
        let body = query
            .queue_record("startup-task-source")?
            .context("startup Current Queue missing")?;
        let crate::runtime_db::current_read_writes::CurrentRecord::Queue(record) = body.record()
        else {
            anyhow::bail!("startup Current family changed");
        };
        Ok((record.status.clone(), query.revision))
    })
}

#[test]
fn exclusive_startup_noncanonical_source_attempt_stays_quarantined() -> Result<()> {
    let (dir, db) = fresh()?;
    let ledger = InputEvidenceBudgetLedger::new(StateMemoryLimits::default())?;
    seed_with_attempt(&db, &ledger, "unproven-startup-attempt")?;
    let path = dir.path().join("startup-maintenance.lock");
    let lease = RuntimeDbLock::try_lock(&path)?;
    let handoff = tokio::sync::Mutex::new(());
    let guard = handoff.try_lock().unwrap();
    recover(&db, &lease, &path, &guard, &ledger)?;
    assert_eq!(
        current_queue(&db, &ledger)?.0,
        QueueEntryStatus::Quarantined
    );
    Ok(())
}

#[test]
fn exclusive_startup_invalidates_only_derived_task_metadata_then_named_prepare_rebuilds(
) -> Result<()> {
    let (dir, db) = fresh_without_retired_task_tables()?;
    let ledger = InputEvidenceBudgetLedger::new(StateMemoryLimits::default())?;
    let (old, id) = seed(&db, &ledger)?;
    assert!(old.coverage().result_metadata[&id].activation_open);
    let original_current = current_queue(&db, &ledger)?;
    assert_eq!(original_current.0, QueueEntryStatus::Dequeued);
    let keys = [
        TaskKey::new(TaskFamily::Task, "startup-metadata-task"),
        TaskKey::new(TaskFamily::ResultSettlement, &id),
    ];
    let original = db.transaction(|tx| {
        keys.iter()
            .map(|key| {
                Ok((
                    publication(tx, &scope(), key)?,
                    stored_on(tx, "task-agent", key)?,
                ))
            })
            .collect::<Result<Vec<_>>>()
    })?;
    let path = dir.path().join("startup-maintenance.lock");
    let lease = RuntimeDbLock::try_lock(&path)?;
    let handoff = tokio::sync::Mutex::new(());
    let guard = handoff.try_lock().unwrap();
    recover(&db, &lease, &path, &guard, &ledger)?;
    let recovered_current = current_queue(&db, &ledger)?;
    assert_eq!(recovered_current.0, QueueEntryStatus::Interrupted);
    assert!(recovered_current.1 > original_current.1);
    db.transaction(|tx| {
        let coverage = current_coverage(tx, &scope())?.context("metadata missing")?;
        assert_eq!(coverage.revision, old.coverage().revision + 1);
        assert!(
            !coverage.active_complete
                && !coverage.unsettled_complete
                && !coverage.stop.pending_complete
        );
        assert!(coverage.observations.is_empty());
        for (key, expected) in keys.iter().zip(&original) {
            assert_eq!(
                &(
                    publication(tx, &scope(), key)?,
                    stored_on(tx, "task-agent", key)?
                ),
                expected
            );
        }
        ensure_retired_task_tables_absent(tx)?;
        assert!(
            load_task_domain_snapshot_tx(tx, &scope(), &request()).is_err(),
            "ordinary capture cannot bootstrap an invalidated view"
        );
        let current =
            prepare_task_domain_snapshot_with_budget_tx(tx, &scope(), &request(), &ledger)?
                .require_current()?
                .resident;
        assert_eq!(current.coverage().revision, coverage.revision);
        assert!(!current.coverage().result_metadata[&id].activation_open);
        Ok(())
    })?;
    assert!(old.coverage().result_metadata[&id].activation_open);
    let before = db
        .transaction(|tx| current_coverage(tx, &scope()))?
        .unwrap()
        .revision;
    recover(&db, &lease, &path, &guard, &ledger)?;
    assert_eq!(current_queue(&db, &ledger)?, recovered_current);
    assert_eq!(
        db.transaction(|tx| current_coverage(tx, &scope()))?
            .unwrap()
            .revision,
        before,
        "no actual Attempt change must not bump again"
    );
    drop(old);
    assert_eq!(ledger.report()?.observed_bytes, 0);
    Ok(())
}

#[test]
fn exclusive_startup_no_state_keeps_sparse_task_none_without_body_or_alias_grant() -> Result<()> {
    let (dir, db) = fresh()?;
    let ledger = InputEvidenceBudgetLedger::new(StateMemoryLimits::default())?;
    let (old, _) = seed(&db, &ledger)?;
    let before = old.coverage().revision;
    drop(old);
    db.connection()?
        .execute("DELETE FROM agent_states WHERE agent_id='task-agent'", [])?;
    let path = dir.path().join("startup-maintenance.lock");
    let lease = RuntimeDbLock::try_lock(&path)?;
    let handoff = tokio::sync::Mutex::new(());
    let guard = handoff.try_lock().unwrap();
    recover(&db, &lease, &path, &guard, &ledger)?;
    db.transaction(|tx| {
        assert_eq!(
            tx.query_row("SELECT COUNT(*) FROM agent_states", [], |r| r
                .get::<_, usize>(0))?,
            0
        );
        let coverage = current_coverage(tx, &scope())?.unwrap();
        assert_eq!(coverage.revision, before + 1);
        assert!(!coverage.active_complete && !coverage.unsettled_complete);
        assert!(matches!(
            prepare_original_task_recovery_snapshot_with_budget_tx(
                tx,
                &scope(),
                &request(),
                &ledger
            )?,
            TaskBootstrapSnapshot::Retired { .. }
        ));
        Ok(())
    })?;
    assert_eq!(ledger.report()?.observed_bytes, 0);
    Ok(())
}

#[test]
fn exclusive_startup_queue_readback_cannot_qualify_a_raw_preimage() -> Result<()> {
    let (dir, db) = fresh()?;
    let ledger = InputEvidenceBudgetLedger::new(StateMemoryLimits::default())?;
    let (old, _) = seed(&db, &ledger)?;
    drop(old);
    db.connection()?.execute(
        "UPDATE queue_entries SET identity_incarnation=NULL,current_read_revision=NULL WHERE message_id='startup-task-source'",
        [],
    )?;
    assert!(current_queue(&db, &ledger).is_err());
    let path = dir.path().join("startup-maintenance.lock");
    let lease = RuntimeDbLock::try_lock(&path)?;
    let handoff = tokio::sync::Mutex::new(());
    let guard = handoff.try_lock().unwrap();
    recover(&db, &lease, &path, &guard, &ledger)?;
    assert!(current_queue(&db, &ledger).is_err());
    assert_eq!(
        db.connection()?.query_row(
            "SELECT identity_incarnation,current_read_revision FROM queue_entries
             WHERE agent_id='task-agent' AND message_id='startup-task-source'",
            [],
            |row| Ok((row.get::<_, Option<i64>>(0)?, row.get::<_, Option<i64>>(1)?)),
        )?,
        (None, None)
    );
    assert_eq!(ledger.report()?.observed_bytes, 0);
    Ok(())
}

#[test]
fn exclusive_startup_task_metadata_fault_rolls_back_original_execution_and_queue() -> Result<()> {
    let (dir, db) = fresh()?;
    let ledger = InputEvidenceBudgetLedger::new(StateMemoryLimits::default())?;
    let (old, _) = seed(&db, &ledger)?;
    let original_current = current_queue(&db, &ledger)?;
    db.connection()?.execute_batch("CREATE TRIGGER fail_startup_task_metadata BEFORE INSERT ON task_domain_current BEGIN SELECT RAISE(ABORT,'startup Task metadata fault'); END;")?;
    let path = dir.path().join("startup-maintenance.lock");
    let lease = RuntimeDbLock::try_lock(&path)?;
    let handoff = tokio::sync::Mutex::new(());
    let guard = handoff.try_lock().unwrap();
    assert!(recover(&db, &lease, &path, &guard, &ledger).is_err());
    assert_eq!(current_queue(&db, &ledger)?, original_current);
    assert_eq!(db.connection()?.query_row("SELECT lifecycle_state FROM execution_protocol_attempts WHERE attempt_id='activation:message:startup-task-source'",[],|r|r.get::<_,String>(0))?,"open");
    assert_eq!(
        db.connection()?.query_row(
            "SELECT status FROM queue_entries WHERE message_id='startup-task-source'",
            [],
            |r| r.get::<_, String>(0)
        )?,
        "dequeued"
    );
    assert_eq!(
        db.transaction(|tx| current_coverage(tx, &scope()))?
            .unwrap()
            .revision,
        old.coverage().revision
    );
    db.connection()?
        .execute_batch("DROP TRIGGER fail_startup_task_metadata")?;
    recover(&db, &lease, &path, &guard, &ledger)?;
    drop(old);
    assert_eq!(ledger.report()?.observed_bytes, 0);
    Ok(())
}

#[test]
fn exclusive_startup_task_tuple_budget_precedes_large_damaged_projection_decode() -> Result<()> {
    let (dir, db) = fresh()?;
    let ledger = InputEvidenceBudgetLedger::new(StateMemoryLimits::default())?;
    let (old, _) = seed(&db, &ledger)?;
    drop(old);
    db.connection()?.execute("UPDATE execution_protocol_attempts SET payload_json=json_set(payload_json,'$.agent_id',hex(zeroblob(9*1024*1024))) WHERE attempt_id='activation:message:startup-task-source'",[])?;
    let path = dir.path().join("startup-maintenance.lock");
    let lease = RuntimeDbLock::try_lock(&path)?;
    let handoff = tokio::sync::Mutex::new(());
    let guard = handoff.try_lock().unwrap();
    let cap = ExclusiveStartupInputRecovery::for_pre_activation_host(&db, &lease, &path, &guard)?;
    let error = db
        .transaction(|tx| {
            prepare_exclusive_startup_task_metadata_tx(
                tx,
                &cap,
                &[StartupInputRecoveryScope::Current(scope())],
                &ledger,
                None,
            )
            .map(|_| ())
        })
        .err()
        .context("large tuple accepted")?;
    assert!(
        !matches!(
            error.downcast_ref::<TaskSnapshotError>(),
            Some(TaskSnapshotError::ResourceExhausted(_))
        ),
        "{error:#}"
    );
    assert_eq!(ledger.report()?.observed_bytes, 0);
    Ok(())
}

#[test]
fn exclusive_startup_current_legacy_identity_defaults_absent_incarnation_to_one() -> Result<()> {
    let (dir, db) = fresh()?;
    let ledger = InputEvidenceBudgetLedger::new(StateMemoryLimits::default())?;
    let (old, id) = seed(&db, &ledger)?;
    db.connection()?.execute("UPDATE agent_identities SET payload_json=json_remove(payload_json,'$.incarnation') WHERE agent_id='task-agent'", [])?;
    let path = dir.path().join("startup-maintenance.lock");
    let lease = RuntimeDbLock::try_lock(&path)?;
    let handoff = tokio::sync::Mutex::new(());
    let guard = handoff.try_lock().unwrap();
    recover(&db, &lease, &path, &guard, &ledger)?;
    let current = db
        .transaction(|tx| {
            prepare_task_domain_snapshot_with_budget_tx(tx, &scope(), &request(), &ledger)
        })?
        .require_current()?
        .resident;
    assert!(!current.coverage().result_metadata[&id].activation_open);
    assert_eq!(current.scope(), &scope());
    drop(current);
    drop(old);
    assert_eq!(ledger.report()?.observed_bytes, 0);
    Ok(())
}

#[test]
fn exclusive_startup_identity_rejects_null_string_zero_and_foreign_incarnation() -> Result<()> {
    for value in ["null", "\"1\"", "0", "2"] {
        let (dir, db) = fresh()?;
        let ledger = InputEvidenceBudgetLedger::new(StateMemoryLimits::default())?;
        let (old, _) = seed(&db, &ledger)?;
        drop(old);
        db.connection()?.execute("UPDATE agent_identities SET payload_json=json_set(payload_json,'$.incarnation',json(?1)) WHERE agent_id='task-agent'", [value])?;
        let path = dir.path().join("startup-maintenance.lock");
        let lease = RuntimeDbLock::try_lock(&path)?;
        let handoff = tokio::sync::Mutex::new(());
        let guard = handoff.try_lock().unwrap();
        let cap =
            ExclusiveStartupInputRecovery::for_pre_activation_host(&db, &lease, &path, &guard)?;
        let error = db
            .transaction(|tx| {
                prepare_exclusive_startup_task_metadata_tx(
                    tx,
                    &cap,
                    &[StartupInputRecoveryScope::Current(scope())],
                    &ledger,
                    None,
                )
                .map(|_| ())
            })
            .err()
            .context("invalid incarnation accepted")?;
        assert!(
            format!("{error:#}").contains("identity/incarnation changed"),
            "{value}: {error:#}"
        );
        assert_eq!(db.connection()?.query_row("SELECT lifecycle_state FROM execution_protocol_attempts WHERE attempt_id='activation:message:startup-task-source'", [], |r|r.get::<_,String>(0))?, "open");
        assert_eq!(ledger.report()?.observed_bytes, 0);
    }
    Ok(())
}
