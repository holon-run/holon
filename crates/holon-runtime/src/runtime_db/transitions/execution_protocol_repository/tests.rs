use super::*;
use crate::domain::execution_protocol::{ExecutionOutcomeRecord, WaitReference};
use crate::runtime_db::RuntimeDb;
use crate::types::{AgentIdentityRecord, AgentRegistryStatus, AgentState};
use crate::types::{AgentKind, AgentOwnership, AgentProfilePreset, AgentVisibility};
use tempfile::tempdir;

fn setup_agent(db: &RuntimeDb, agent_id: &str) -> Result<()> {
    db.agent_states()
        .upsert_for_fixture(&AgentState::new(agent_id))?;
    let mut identity = AgentIdentityRecord::new(
        agent_id,
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    identity.status = AgentRegistryStatus::Active;
    db.agent_identities().upsert(&identity)?;
    Ok(())
}

fn work_item_claim_fixture(
    db: &RuntimeDb,
    revision: u64,
) -> Result<(
    crate::types::WorkItemRecord,
    ExecutionProtocolState,
    ExecutionAttempt,
)> {
    use crate::domain::execution_protocol::*;

    let agent_id = "agent-model-claim";
    setup_agent(db, agent_id)?;
    let work = crate::types::WorkItemRecord::new(
        agent_id,
        "claim snapshot",
        crate::types::WorkItemState::Open,
    );
    assert!(db.work_items().insert_new(&work)?);
    let mut state = ExecutionProtocolState::empty(agent_id);
    state.work_items.insert(
        work.id.clone(),
        WorkItemExecutionRecord {
            source_revision: revision,
            state: WorkItemExecutionState::Runnable {
                generation: 1,
                recovery_ref: None,
            },
        },
    );
    let fences = db.transitions().load_execution_authority_fences(agent_id)?;
    let attempt = ExecutionAttempt {
        attempt_id: "attempt-model-claim".into(),
        agent_id: agent_id.into(),
        source_message_id: Some("message-model-claim".into()),
        input_projection: None,
        source: ExecutionSource {
            identity: ExecutionSourceIdentity::QueueMessage {
                message_id: "message-model-claim".into(),
            },
            generation: 1,
        },
        binding: ExecutionBinding::WorkItem {
            work_item_id: work.id.clone(),
        },
        provenance: ExecutionProvenance {
            origin: ExecutionOrigin::Operator,
            trust: ExecutionTrust::OperatorInstruction,
            priority: ExecutionPriority::Normal,
            correlation_id: None,
            causation_id: None,
        },
        admitted_fences: AdmittedFences {
            source_revision: 1,
            work_item_source_revision: Some(revision),
            work_item_generation: Some(1),
            rejoin: None,
            agent_control_revision: fences.agent_control_revision,
            host_registry_revision: fences.host_registry_revision,
        },
        state: ExecutionAttemptState::Open,
        run_id: None,
        turn_id: None,
        recovery_of_attempt_id: None,
        terminal_outcome_id: None,
        admitted_at: Utc::now().to_rfc3339(),
        terminal_at: None,
    };
    Ok((work, state, attempt))
}

// #3816: the reconcile repair command is evidence-fenced. It must be
// rejected without per-revision attribution evidence, with a concurrent
// durable mutation, or for an in-flight registration.
#[test]
fn reconcile_work_item_source_revision_requires_full_evidence() -> Result<()> {
    use crate::domain::execution_protocol::{
        ReconcileWorkItemSourceRevision, WorkItemExecutionRecord,
    };

    let home = tempfile::tempdir()?;
    let db = RuntimeDb::open_and_migrate(
        home.path().join("state/runtime.sqlite"),
        home.path().join("state/runtime.lock"),
    )?;
    let agent_id = "agent-reconcile";
    setup_agent(&db, agent_id)?;
    let work = crate::types::WorkItemRecord::new(
        agent_id,
        "reconcile drift",
        crate::types::WorkItemState::Open,
    );
    assert!(db.work_items().insert_new(&work)?);
    let mut drifted = work.clone();
    drifted.revision = 3;
    db.transaction(|tx| {
        tx.execute(
            "UPDATE work_items SET revision = ?1, payload_json = ?2 WHERE work_item_id = ?3",
            rusqlite::params![3, serde_json::to_string(&drifted)?, work.id],
        )?;
        Ok(())
    })?;
    let mut state = ExecutionProtocolState::empty(agent_id);
    state.work_items.insert(
        work.id.clone(),
        WorkItemExecutionRecord {
            source_revision: 1,
            state: WorkItemExecutionState::Waiting {
                generation: 1,
                wait: WaitReference {
                    wait_id: "wait-reconcile".into(),
                },
            },
        },
    );
    db.transaction(|tx| {
        persist_state_tx(tx, &state)?;
        for revision in [2_u64, 3] {
            crate::runtime_db::evidence::append_audit_event_tx(
                tx,
                Some(agent_id),
                &crate::types::AuditEvent::legacy(
                    "work_item_written",
                    serde_json::json!({
                        "work_item_id": work.id,
                        "revision": revision,
                    }),
                ),
            )?;
        }
        Ok(())
    })?;
    let command = ReconcileWorkItemSourceRevision {
        command_id: format!("work_item:reconcile_source_revision:{}:3", work.id),
        work_item_id: work.id.clone(),
        expected_source_revision: 1,
        source_revision: 3,
        evidence_fingerprint: "test-fingerprint".into(),
    };
    db.transaction(|tx| {
        validate_execution_commands_tx(
            tx,
            agent_id,
            None,
            &[ExecutionProtocolCommand::ReconcileWorkItemSourceRevision(
                command.clone(),
            )],
            &[],
            &[],
            &[],
        )
    })?
    .expect("fully attributed reconcile prepares");

    // A drift without per-revision attribution must fail closed.
    let mut unattributed = crate::types::WorkItemRecord::new(
        agent_id,
        "unattributed drift",
        crate::types::WorkItemState::Open,
    );
    unattributed.id = "work-unattributed".into();
    assert!(db.work_items().insert_new(&unattributed)?);
    let mut unattributed_drifted = unattributed.clone();
    unattributed_drifted.revision = 2;
    db.transaction(|tx| {
        tx.execute(
            "UPDATE work_items SET revision = ?1, payload_json = ?2 WHERE work_item_id = ?3",
            rusqlite::params![
                unattributed_drifted.revision,
                serde_json::to_string(&unattributed_drifted)?,
                unattributed.id
            ],
        )?;
        Ok(())
    })?;
    let mut state = ExecutionProtocolState::empty(agent_id);
    state.work_items.insert(
        unattributed.id.clone(),
        WorkItemExecutionRecord {
            source_revision: 1,
            state: WorkItemExecutionState::Runnable {
                generation: 1,
                recovery_ref: None,
            },
        },
    );
    db.transaction(|tx| persist_state_tx(tx, &state))?;
    let unattributed_command = ReconcileWorkItemSourceRevision {
        command_id: format!("work_item:reconcile_source_revision:{}:2", unattributed.id),
        work_item_id: unattributed.id.clone(),
        expected_source_revision: 1,
        source_revision: 2,
        evidence_fingerprint: "test-fingerprint".into(),
    };
    let error = match db.transaction(|tx| {
        validate_execution_commands_tx(
            tx,
            agent_id,
            None,
            &[ExecutionProtocolCommand::ReconcileWorkItemSourceRevision(
                unattributed_command.clone(),
            )],
            &[],
            &[],
            &[],
        )
    }) {
        Ok(prepared) => panic!(
            "unattributed reconcile must fail closed, got {:#?}",
            prepared.is_some()
        ),
        Err(error) => error,
    };
    assert!(error.to_string().contains("attribution evidence"));
    Ok(())
}

#[test]
fn source_revision_advance_requires_same_transaction_revision_chain() -> Result<()> {
    for case in [
        "valid",
        "no_mutation",
        "wrong_base",
        "wrong_owner",
        "already_durable",
    ] {
        let home = tempdir()?;
        let db = RuntimeDb::open_and_migrate(
            home.path().join("state/runtime.sqlite"),
            home.path().join("state/runtime.lock"),
        )?;
        let (work, _, _) = work_item_claim_fixture(&db, 1)?;
        let mut updated = work.clone();
        updated.revision += 1;
        if case == "already_durable" {
            assert!(db.work_items().update_expected(&updated, work.revision)?);
        }
        if case == "wrong_owner" {
            updated.agent_id = "other-agent".into();
        }
        let mutations = if case == "no_mutation" {
            Vec::new()
        } else {
            vec![WorkItemMutation::Update {
                record: updated,
                expected_revision: if case == "wrong_base" {
                    0
                } else {
                    work.revision
                },
            }]
        };
        let advance = execution_protocol::AdvanceWorkItemSourceRevision {
            command_id: "test-advance".into(),
            work_item_id: work.id.clone(),
            expected_source_revision: work.revision,
            source_revision: work.revision + 1,
        };
        let result = db.transaction(|tx| {
            validate_work_item_source_revision_advance(tx, &work.agent_id, &advance, &mutations)
        });
        assert_eq!(result.is_ok(), case == "valid", "{case}: {result:?}");
    }
    Ok(())
}

#[test]
fn model_queue_claim_allows_same_transaction_admit_and_settle() -> Result<()> {
    use crate::domain::execution_protocol::*;

    for initialized in [false, true] {
        for outcome in [
            WorkItemOutcome::Continue,
            WorkItemOutcome::Wait {
                wait: WaitReference {
                    wait_id: "wait-model-claim".into(),
                },
            },
            WorkItemOutcome::Complete {
                completion: "completed without model dispatch".into(),
            },
            WorkItemOutcome::Reentry {
                recovery_ref: "provider_dispatch_rejected:reentry-model-claim".into(),
            },
        ] {
            let home = tempdir()?;
            let db = RuntimeDb::open_and_migrate(
                home.path().join("state/runtime.sqlite"),
                home.path().join("state/runtime.lock"),
            )?;
            let (work, bootstrap, attempt) = work_item_claim_fixture(&db, 1)?;
            if initialized {
                db.transaction(|tx| persist_state_tx(tx, &bootstrap))?;
            }
            let commands = [
                ExecutionProtocolCommand::Admit(Box::new(AdmitExecution {
                    attempt: attempt.clone(),
                })),
                ExecutionProtocolCommand::Settle(SettleExecution {
                    outcome: ExecutionOutcomeRecord {
                        outcome_id: "outcome-model-claim".into(),
                        attempt_id: attempt.attempt_id.clone(),
                        outcome: ExecutionOutcome::WorkItem(outcome.clone()),
                        created_at: Utc::now().to_rfc3339(),
                    },
                }),
            ];
            db.transaction(|tx| {
                let prepared = validate_execution_commands_tx(
                    tx,
                    &work.agent_id,
                    Some(&bootstrap),
                    &commands,
                    &[],
                    &[],
                    &[],
                )?;
                validate_model_queue_claim_tx(
                    tx,
                    &work.agent_id,
                    attempt.source_message_id.as_deref().unwrap(),
                    prepared.as_ref(),
                    &[],
                )?;
                persist_execution_commands_tx(tx, prepared)
            })?;
            let state = db
                .transitions()
                .load_execution_protocol_state_if_initialized(&work.agent_id)?
                .unwrap();
            assert_eq!(
                state.attempts[&attempt.attempt_id].state,
                ExecutionAttemptState::Settled
            );
            assert!(state.open_attempt().is_none());
            let generation = bootstrap.work_items[&work.id].generation() + 1;
            let expected = match outcome {
                WorkItemOutcome::Continue => WorkItemExecutionState::Runnable {
                    generation,
                    recovery_ref: None,
                },
                WorkItemOutcome::Wait { wait } => {
                    WorkItemExecutionState::Waiting { generation, wait }
                }
                WorkItemOutcome::Complete { completion } => WorkItemExecutionState::Terminal {
                    generation,
                    completion,
                },
                WorkItemOutcome::Reentry { recovery_ref } => WorkItemExecutionState::Runnable {
                    generation,
                    recovery_ref: Some(recovery_ref),
                },
                _ => unreachable!(),
            };
            assert_eq!(state.work_items[&work.id].state, expected);
        }
    }
    Ok(())
}

#[test]
fn model_queue_claim_bootstrap_validates_final_mutation_revision() -> Result<()> {
    use crate::domain::execution_protocol::*;

    for admitted_revision in [1, 2, 3] {
        let home = tempdir()?;
        let db = RuntimeDb::open_and_migrate(
            home.path().join("state/runtime.sqlite"),
            home.path().join("state/runtime.lock"),
        )?;
        let (work, bootstrap, attempt) = work_item_claim_fixture(&db, admitted_revision)?;
        let mut updated = work.clone();
        updated.revision = 2;
        let mutations = [WorkItemMutation::Update {
            record: updated.clone(),
            expected_revision: work.revision,
        }];
        let commands = [ExecutionProtocolCommand::Admit(Box::new(AdmitExecution {
            attempt: attempt.clone(),
        }))];
        let result = db.transaction(|tx| {
            let prepared = validate_execution_commands_tx(
                tx,
                &work.agent_id,
                Some(&bootstrap),
                &commands,
                &mutations,
                &[],
                &[],
            )?;
            validate_model_queue_claim_tx(
                tx,
                &work.agent_id,
                attempt.source_message_id.as_deref().unwrap(),
                prepared.as_ref(),
                &mutations,
            )?;
            assert!(
                crate::runtime_db::repositories::update_expected_work_item_tx(
                    tx,
                    &updated,
                    work.revision,
                )?
            );
            persist_execution_commands_tx(tx, prepared)
        });
        if admitted_revision == updated.revision {
            result?;
            let state = db
                .transitions()
                .load_execution_protocol_state_if_initialized(&work.agent_id)?
                .unwrap();
            assert_eq!(state.work_items[&work.id].source_revision, updated.revision);
            assert_eq!(
                db.work_items().latest(&work.id)?.unwrap().revision,
                updated.revision,
            );
            assert!(state.open_attempt().is_some());
        } else {
            assert!(result
                .unwrap_err()
                .to_string()
                // #3816: the uniform final-revision equality assertion
                // now rejects the mismatched admission inside command
                // validation, before the claim-specific snapshot check.
                .contains("does not match committed revision"));
            assert!(db
                .transitions()
                .load_execution_protocol_state_if_initialized(&work.agent_id)?
                .is_none());
            assert_eq!(db.work_items().latest(&work.id)?.unwrap(), work);
        }
    }
    Ok(())
}

#[test]
fn model_queue_claim_checks_initial_work_revision_without_reloading_history() -> Result<()> {
    use crate::domain::execution_protocol::*;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    let home = tempdir()?;
    let db = RuntimeDb::open_and_migrate(
        home.path().join("state/runtime.sqlite"),
        home.path().join("state/runtime.lock"),
    )?;
    let (work, mut state, attempt) = work_item_claim_fixture(&db, 1)?;
    for index in 0..1024 {
        let mut historical = attempt.clone();
        historical.attempt_id = format!("historical-attempt-{index}");
        historical.state = ExecutionAttemptState::Settled;
        let outcome = ExecutionOutcomeRecord {
            outcome_id: format!("historical-outcome-{index}"),
            attempt_id: historical.attempt_id.clone(),
            outcome: ExecutionOutcome::WorkItem(WorkItemOutcome::Continue),
            created_at: historical.admitted_at.clone(),
        };
        historical.terminal_outcome_id = Some(outcome.outcome_id.clone());
        historical.terminal_at = Some(outcome.created_at.clone());
        state
            .attempts
            .insert(historical.attempt_id.clone(), historical);
        state.outcomes.insert(outcome.outcome_id.clone(), outcome);
    }
    db.transaction(|tx| persist_state_tx(tx, &state))?;
    let commands = [ExecutionProtocolCommand::Admit(Box::new(AdmitExecution {
        attempt: attempt.clone(),
    }))];
    let message_id = attempt.source_message_id.as_deref().unwrap();
    db.transaction(|tx| {
        let prepared =
            validate_execution_commands_tx(tx, &work.agent_id, None, &commands, &[], &[], &[])?;
        let ticks = Arc::new(AtomicUsize::new(0));
        tx.progress_handler(
            100,
            Some({
                let ticks = ticks.clone();
                move || {
                    ticks.fetch_add(1, Ordering::Relaxed);
                    false
                }
            }),
        );
        let result =
            validate_model_queue_claim_tx(tx, &work.agent_id, message_id, prepared.as_ref(), &[]);
        tx.progress_handler(0, None::<fn() -> bool>);
        result?;
        assert!(
            ticks.load(Ordering::Relaxed) < 3,
            "claim's initial revision check traversed unrelated history"
        );
        Ok(())
    })?;

    let mut updated = work.clone();
    updated.revision += 1;
    db.transaction(|tx| {
        assert!(
            crate::runtime_db::repositories::update_expected_work_item_tx(
                tx,
                &updated,
                work.revision
            )?
        );
        Ok(())
    })?;
    let error = db
        .transaction(|tx| {
            let prepared =
                validate_execution_commands_tx(tx, &work.agent_id, None, &commands, &[], &[], &[])?;
            validate_model_queue_claim_tx(tx, &work.agent_id, message_id, prepared.as_ref(), &[])
        })
        .unwrap_err();
    assert!(error
        .to_string()
        .contains("requires an aligned initial snapshot"));
    Ok(())
}

#[test]
fn marked_wait_ingress_requires_durable_envelope_evidence() -> Result<()> {
    use crate::domain::execution_protocol::*;
    use crate::types::{
        AdmissionContext, AuthorityClass, MessageBody, MessageDeliverySurface, MessageEnvelope,
        MessageKind, MessageOrigin, Priority,
    };

    for case in [
        "valid_system",
        "valid_task",
        "surface",
        "admission",
        "kind",
        "origin",
        "trust",
        "source",
        "revision",
        "missing",
    ] {
        let home = tempdir()?;
        let db = RuntimeDb::open_and_migrate(
            home.path().join("state/runtime.sqlite"),
            home.path().join("state/runtime.lock"),
        )?;
        let agent_id = "agent-wait-ingress";
        setup_agent(&db, agent_id)?;
        let mut message = MessageEnvelope::new(
            agent_id,
            MessageKind::InternalFollowup,
            MessageOrigin::System {
                subsystem: "agent_message".into(),
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text { text: case.into() },
        );
        message.delivery_surface = Some(MessageDeliverySurface::RuntimeSystem);
        message.admission_context = Some(AdmissionContext::RuntimeOwned);
        match case {
            "valid_task" => {
                message.origin = MessageOrigin::Task {
                    task_id: "peer-task".into(),
                };
            }
            "surface" => message.delivery_surface = None,
            "admission" => message.admission_context = None,
            "kind" => message.kind = MessageKind::OperatorPrompt,
            "origin" => {
                message.origin = MessageOrigin::Operator {
                    actor_id: None,
                    actor_display_name: None,
                };
            }
            _ => {}
        }
        if case != "missing" {
            message = db.messages().append_with_index_changes(&message, &[])?;
        }
        let fences = db.transitions().load_execution_authority_fences(agent_id)?;
        let revision = message.message_seq.unwrap_or(1) + u64::from(case == "revision");
        let commands = [ExecutionProtocolCommand::Admit(Box::new(AdmitExecution {
            attempt: ExecutionAttempt {
                input_projection: None,
                attempt_id: format!("attempt-{case}"),
                agent_id: agent_id.into(),
                source_message_id: Some(if case == "source" {
                    "different-message".into()
                } else {
                    message.id.clone()
                }),
                source: ExecutionSource {
                    identity: ExecutionSourceIdentity::TriggeredWait {
                        wait_id: "peer-wait".into(),
                        trigger_message_id: message.id.clone(),
                        ingress: Some(ExecutionWaitIngress::RuntimeOwnedInternalFollowup),
                    },
                    generation: revision,
                },
                binding: ExecutionBinding::AgentLifecycle {
                    agent_id: agent_id.into(),
                },
                provenance: ExecutionProvenance {
                    origin: if case == "valid_task" {
                        ExecutionOrigin::Task
                    } else {
                        ExecutionOrigin::System
                    },
                    trust: if case == "trust" {
                        ExecutionTrust::RuntimeInstruction
                    } else {
                        ExecutionTrust::OperatorInstruction
                    },
                    priority: ExecutionPriority::Normal,
                    correlation_id: None,
                    causation_id: None,
                },
                admitted_fences: AdmittedFences {
                    source_revision: revision,
                    work_item_source_revision: None,
                    work_item_generation: None,
                    rejoin: None,
                    agent_control_revision: fences.agent_control_revision,
                    host_registry_revision: fences.host_registry_revision,
                },
                state: ExecutionAttemptState::Open,
                run_id: None,
                turn_id: None,
                recovery_of_attempt_id: None,
                terminal_outcome_id: None,
                admitted_at: Utc::now().to_rfc3339(),
                terminal_at: None,
            },
        }))];
        let result = db.transaction(|tx| {
            let prepared = validate_execution_commands_tx(
                tx,
                agent_id,
                Some(&ExecutionProtocolState::empty(agent_id)),
                &commands,
                &[],
                &[],
                &[],
            )?;
            persist_execution_commands_tx(tx, prepared)?;
            Ok(())
        });
        let persisted = db
            .transitions()
            .load_execution_protocol_state_if_initialized(agent_id)?;
        if case.starts_with("valid_") {
            result?;
            assert!(persisted.unwrap().open_attempt().is_some(), "{case}");
        } else {
            let error = result.unwrap_err();
            assert!(
                error.to_string().contains("wait ingress"),
                "{case}: {error}"
            );
            assert!(persisted.is_none(), "{case}");
        }
    }
    Ok(())
}

/// When `control_revision` changes between the fence read (in
/// `plan_execution_protocol_claim`) and validation (inside the commit
/// transaction), the admission must not be rejected. This can happen
/// when a concurrent `persist_state()` call (e.g. wake_hint coalescing)
/// increments `control_revision` in the TOCTOU window.
#[test]
fn admission_accepts_stale_control_revision_after_concurrent_persist() -> Result<()> {
    let temp_dir = tempdir()?;
    let db = RuntimeDb::open_and_migrate(
        temp_dir.path().join("state/runtime.sqlite"),
        temp_dir.path().join("state/runtime.lock"),
    )?;
    let agent_id = "agent-race";
    setup_agent(&db, agent_id)?;

    // Read authority fences (simulates plan_execution_protocol_claim).
    let fences = db.transitions().load_execution_authority_fences(agent_id)?;
    let admitted_revision = fences.agent_control_revision;

    // Simulate a concurrent persist_state() that increments control_revision
    // (e.g. wake_hint coalescing setting pending_wake_hint).
    db.agent_states()
        .upsert_for_fixture(&AgentState::new(agent_id))?;

    // The current control_revision should now differ from the admitted one.
    let current = db.transitions().load_execution_authority_fences(agent_id)?;
    assert_ne!(admitted_revision, current.agent_control_revision);

    // Validation inside the commit transaction must accept the stale
    // control_revision instead of bailing.
    let connection = db.connection()?;
    let tx = Transaction::new_unchecked(&connection, rusqlite::TransactionBehavior::Deferred)?;
    validate_admission_authority_tx(
        &tx,
        agent_id,
        &execution_protocol::AdmittedFences {
            source_revision: 1,
            work_item_source_revision: None,
            work_item_generation: None,
            rejoin: None,
            agent_control_revision: admitted_revision,
            host_registry_revision: fences.host_registry_revision,
        },
    )?;
    tx.commit()?;
    Ok(())
}

/// A stopped agent must still be rejected even when control_revision is relaxed.
#[test]
fn admission_rejects_stopped_agent_regardless_of_control_revision() -> Result<()> {
    let temp_dir = tempdir()?;
    let db = RuntimeDb::open_and_migrate(
        temp_dir.path().join("state/runtime.sqlite"),
        temp_dir.path().join("state/runtime.lock"),
    )?;
    let agent_id = "agent-stopped";
    setup_agent(&db, agent_id)?;

    let fences = db.transitions().load_execution_authority_fences(agent_id)?;

    // Stop the agent.
    let mut stopped = AgentState::new(agent_id);
    stopped.status = crate::types::AgentStatus::Stopped;
    db.agent_states().upsert_for_fixture(&stopped)?;

    let connection = db.connection()?;
    let tx = Transaction::new_unchecked(&connection, rusqlite::TransactionBehavior::Deferred)?;
    let result = validate_admission_authority_tx(
        &tx,
        agent_id,
        &execution_protocol::AdmittedFences {
            source_revision: 1,
            work_item_source_revision: None,
            work_item_generation: None,
            rejoin: None,
            agent_control_revision: fences.agent_control_revision,
            host_registry_revision: fences.host_registry_revision,
        },
    );
    tx.commit()?;
    assert!(
        result.is_err(),
        "admission of a stopped agent must be rejected"
    );
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("stopped"),
        "expected stopped rejection, got: {err}"
    );
    Ok(())
}

// #4270: reading a v113 legacy body is not permission to resume work.
// Retain the pause and original repair identifier at either revision.
#[test]
fn legacy_needs_repair_rows_stay_paused_on_repository_load() -> Result<()> {
    use crate::domain::execution_protocol::{WorkItemExecutionRecord, WorkItemExecutionState};

    let temp_dir = tempdir()?;
    let db = RuntimeDb::open_and_migrate(
        temp_dir.path().join("state/runtime.sqlite"),
        temp_dir.path().join("state/runtime.lock"),
    )?;
    let agent_id = "agent-legacy-needs-repair";
    setup_agent(&db, agent_id)?;
    let work = crate::types::WorkItemRecord::new(
        agent_id,
        "legacy needs_repair load",
        crate::types::WorkItemState::Open,
    );
    assert!(db.work_items().insert_new(&work)?);
    let legacy_payload = serde_json::json!({
        "source_revision": 4,
        "state": {
            "state": "needs_repair",
            "generation": 3,
            "repair_id": "work_item_waits_ambiguous:work-legacy"
        }
    })
    .to_string();
    db.transaction(|tx| {
        tx.execute(
            "UPDATE work_items SET revision = 4 WHERE agent_id = ?1 AND work_item_id = ?2",
            rusqlite::params![agent_id, work.id],
        )?;
        tx.execute(
            "INSERT INTO execution_protocol_partitions (agent_id, updated_at)
             VALUES (?1, ?2)",
            rusqlite::params![agent_id, "2026-11-17T00:00:00Z"],
        )?;
        tx.execute(
            "INSERT INTO execution_protocol_work_items
             (agent_id, work_item_id, source_revision, generation, lifecycle_state, payload_json)
             VALUES (?1, ?2, 4, 3, 'paused', ?3)",
            rusqlite::params![agent_id, work.id, legacy_payload],
        )?;
        Ok(())
    })?;

    // An aligned durable revision is not execution authority.
    let state = db
        .transitions()
        .load_execution_protocol_state_if_initialized(agent_id)?
        .expect("partition is initialized");
    assert_eq!(
        state.work_items.get(&work.id),
        Some(&WorkItemExecutionRecord {
            source_revision: 4,
            state: WorkItemExecutionState::Paused {
                generation: 3,
                reason: "work_item_waits_ambiguous:work-legacy".into(),
            },
        }),
    );

    // A drifted durable revision keeps the record paused, carrying the
    // original repair identifier as the pause reason.
    db.transaction(|tx| {
        tx.execute(
            "UPDATE work_items SET revision = 5 WHERE agent_id = ?1 AND work_item_id = ?2",
            rusqlite::params![agent_id, work.id],
        )?;
        Ok(())
    })?;
    let state = db
        .transitions()
        .load_execution_protocol_state_if_initialized(agent_id)?
        .expect("partition is initialized");
    assert_eq!(
        state.work_items.get(&work.id),
        Some(&WorkItemExecutionRecord {
            source_revision: 4,
            state: WorkItemExecutionState::Paused {
                generation: 3,
                reason: "work_item_waits_ambiguous:work-legacy".into(),
            },
        }),
    );
    Ok(())
}
