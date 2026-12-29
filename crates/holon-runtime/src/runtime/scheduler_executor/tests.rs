use super::*;
use crate::domain::work_item::{WorkItemRecord, WorkItemState};
use crate::runtime::tests::support::context_config;
use crate::types::{WaitConditionKind, WakeSource};
use std::sync::Arc;
use tempfile::tempdir;

#[tokio::test]
async fn recovery_admits_verified_agent_home_task_result_for_settlement_only() -> Result<()> {
    use crate::runtime_db::task_result_settlement::TaskResultSettlementState;
    use crate::types::{CommandTaskSpec, ProjectionRecoveryPause, TaskStatus};

    let dir = tempdir()?;
    let workspace = tempdir()?;
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(crate::provider::StubProvider::new("unused")),
        "default".into(),
        context_config(),
    )?;
    let confirmed_at = runtime.now() - chrono::TimeDelta::seconds(1);
    {
        let mut guard = runtime.begin_mutation().await?;
        guard.state.active_workspace_entry = Some(super::workspace_recovery::checked_agent_home(
            dir.path(),
            &guard.state.id,
        )?);
        guard.state.projection_recovery_pause = Some(ProjectionRecoveryPause {
            old_workspace_id: "lost-workspace".into(),
            old_execution_root_id: "lost-root".into(),
            reason: super::workspace_recovery::PROJECTION_RECOVERY_PAUSE_REASON.into(),
            paused_at: confirmed_at,
            agent_home_confirmed_at: Some(confirmed_at),
        });
        guard.persist_state(runtime.storage()).await?;
    }
    let work = runtime
        .create_work_item("New AgentHome work".into(), None, None, vec![])
        .await?;
    runtime.pick_work_item(work.id.clone()).await?;
    // Use the real producer for the creation fence and terminal publication.
    let task = runtime
        .schedule_command_task(
            "AgentHome command".into(),
            CommandTaskSpec {
                cmd: "true".into(),
                workdir: None,
                shell: Some("sh".into()),
                login: false,
                tty: false,
                yield_time_ms: 10,
                max_output_tokens: None,
                accepts_input: false,
                terminal_reentry: false,
            },
            AuthorityClass::RuntimeInstruction,
        )
        .await?;
    assert_eq!(task.work_item_id.as_deref(), Some(work.id.as_str()));
    let result_id = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            if let Some(terminal) = runtime.task_record(&task.id).await? {
                if super::super::task_state_reducer::is_terminal_task_status(&terminal.status)
                    && !runtime
                        .inner
                        .task_handles
                        .lock()
                        .await
                        .contains_key(&task.id)
                {
                    assert_eq!(terminal.status, TaskStatus::Completed);
                    return terminal.parent_message_id.context("missing result message");
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .context("command did not complete terminal publication")??;
    runtime
        .complete_work_item_with_report(
            work.id,
            crate::runtime::WorkItemCompletionAuthority::Control,
            "Work completed before the result was dispatched.".into(),
            vec![],
            None,
            None,
            None,
            None,
            None,
            None,
            vec![],
        )
        .await?;

    let scheduled = match SchedulerDecisionExecutor::new(&runtime).poll().await? {
        RunLoopPoll::Message(scheduled) => scheduled,
        other => panic!(
            "verified AgentHome result was not dispatched: {}",
            other.outcome_name()
        ),
    };
    assert_eq!(scheduled.message.id, result_id);
    assert!(!scheduled.scheduler_decision.model_reentry);
    assert_eq!(
        scheduled.scheduler_decision.kind,
        scheduler::SchedulerDecisionKind::ReduceMessageOnly
    );
    let run = scheduled
        .running_state
        .current_run_id
        .as_deref()
        .context("reducer dispatch lacks run")?;
    let started = std::time::Instant::now();
    let processed = runtime
        .process_message_with_plan_deferred(
            scheduled.message.clone(),
            scheduled.dispatch_plan,
            &scheduled.scheduler_decision,
        )
        .await
        .context("verified AgentHome reducer dispatch failed")?;
    runtime
        .finish_scheduled_message_processing(&scheduled.message, run, started, Ok(processed))
        .await?;
    drop(scheduled.run_completion);
    assert_eq!(
        runtime
            .runtime_db()
            .queue_entries()
            .latest(&result_id)?
            .context("task result lacks a queue entry")?
            .status,
        QueueEntryStatus::Processed
    );
    assert_eq!(
        runtime
            .runtime_db()
            .task_result_settlements()
            .latest_for_message(&result_id)?
            .context("task result lacks a settlement")?
            .state,
        TaskResultSettlementState::Settled
    );
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn stop_after_settled_recovery_planning_preserves_source() {
    use crate::runtime::task_result_recovery::stale_source_tests::settled_recovery;
    use crate::runtime::tests::support::LifecycleHarness;

    let harness = LifecycleHarness::new();
    let runtime = harness.runtime();
    let (_, recovery_id) = settled_recovery(&harness).await;
    let source = runtime
        .storage()
        .read_message_by_id(&recovery_id)
        .unwrap()
        .unwrap();
    assert!(runtime
        .runtime_db()
        .task_result_settlements()
        .settled_recovery_source(&source)
        .unwrap());
    let candidate = {
        let mut guard = runtime.begin_mutation().await.unwrap();
        let candidate = QueueCandidate {
            message: source.clone(),
            selection: None,
            prior_state: guard.state.clone(),
            wait_obligation: false,
            provider_parked: Default::default(),
        };
        guard.state.status = AgentStatus::Stopped;
        guard.persist_state(&runtime.inner.storage).await.unwrap();
        candidate
    };
    let before = harness.snapshot();
    assert!(matches!(
        SchedulerDecisionExecutor::new(runtime)
            .consume_settled_recovery_source(&candidate, &source)
            .await
            .unwrap(),
        PrepareMessageOutcome::Poll(RunLoopPoll::Stopped(..)),
    ));
    harness.assert_unchanged(&before);
    assert_eq!(
        runtime
            .runtime_db()
            .queue_entries()
            .latest(&recovery_id)
            .unwrap()
            .unwrap()
            .status,
        QueueEntryStatus::Queued,
    );
}

fn queued_message(priority: Priority, id: &str) -> MessageEnvelope {
    let mut message = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: Some("test".into()),
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        priority,
        MessageBody::Text { text: id.into() },
    );
    message.id = id.into();
    message
}

#[test]
fn runtime_owned_followup_exact_wait_preserves_provenance() {
    use crate::domain::execution_protocol::*;

    let home = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        home.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(crate::provider::StubProvider::new("unused")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let mut message = queued_message(Priority::Normal, "peer-reply");
    message.kind = MessageKind::InternalFollowup;
    message.origin = MessageOrigin::System {
        subsystem: "agent_message".into(),
    };
    message.delivery_surface = Some(crate::types::MessageDeliverySurface::RuntimeSystem);
    message.admission_context = Some(crate::types::AdmissionContext::RuntimeOwned);
    message.message_seq = Some(1);
    let scenario = scheduler::CanonicalActivationScenario::ExactWaitResume {
        owner: crate::domain::scheduler::SchedulerOwner::AgentLifecycle {
            agent_id: "default".into(),
        },
        wait_id: "wait-peer-reply".into(),
    };
    let planned = SchedulerDecisionExecutor::new(&runtime)
        .plan_execution_protocol_claim_for_fixture(
            &message,
            &scenario,
            "attempt-peer-reply",
            None,
            Some("wait-peer-reply"),
            None,
        )
        .unwrap();
    let ExecutionProtocolCommand::Admit(command) = planned.commands.last().unwrap() else {
        panic!("expected exact-wait admission");
    };
    assert_eq!(command.attempt.provenance.origin, ExecutionOrigin::System);
    assert_eq!(
        command.attempt.provenance.trust,
        ExecutionTrust::OperatorInstruction
    );
    assert_eq!(
        command.attempt.source.identity,
        ExecutionSourceIdentity::TriggeredWait {
            wait_id: "wait-peer-reply".into(),
            trigger_message_id: message.id.clone(),
            ingress: Some(ExecutionWaitIngress::RuntimeOwnedInternalFollowup),
        }
    );
    assert!(execution_attempt_matches_scenario(
        &command.attempt,
        &message,
        &scenario
    ));
    for binding in [
        ExecutionBinding::AgentLifecycle {
            agent_id: "different-agent".into(),
        },
        ExecutionBinding::Conversation {
            interaction_id: "unrelated-interaction".into(),
        },
        ExecutionBinding::Command,
    ] {
        let mut attempt = command.attempt.clone();
        attempt.binding = binding;
        assert!(!execution_attempt_matches_scenario(
            &attempt, &message, &scenario
        ));
        assert!(canonical_lifecycle_scenario_for_attempt(&message, &attempt).is_none());
    }
    let restored: AdmitExecution =
        serde_json::from_value(serde_json::to_value(command).unwrap()).unwrap();
    assert_eq!(&restored, command.as_ref());
    admit_execution(&ExecutionProtocolState::empty("default"), command).unwrap_or_else(|error| {
        panic!(
            "runtime-owned peer reply rejected: {error}; source={:?}; provenance={:?}",
            command.attempt.source.identity, command.attempt.provenance
        )
    });
    let mut legacy = command.as_ref().clone();
    let ExecutionSourceIdentity::TriggeredWait { ingress, .. } =
        &mut legacy.attempt.source.identity
    else {
        panic!("expected exact-wait source");
    };
    *ingress = None;
    assert!(
        admit_execution(&ExecutionProtocolState::empty("default"), &legacy)
            .unwrap_err()
            .contains("provenance")
    );
    legacy.attempt.provenance.trust = ExecutionTrust::RuntimeInstruction;
    let legacy: AdmitExecution =
        serde_json::from_value(serde_json::to_value(&legacy).unwrap()).unwrap();
    admit_execution(&ExecutionProtocolState::empty("default"), &legacy).unwrap();
    let mut legacy_message = message.clone();
    legacy_message.authority_class = AuthorityClass::RuntimeInstruction;
    assert!(execution_attempt_matches_scenario(
        &legacy.attempt,
        &legacy_message,
        &scenario
    ));
    assert!(!execution_attempt_matches_scenario(
        &legacy.attempt,
        &message,
        &scenario
    ));
    for strip_surface in [false, true] {
        let mut unverified = message.clone();
        if strip_surface {
            unverified.delivery_surface = None;
        } else {
            unverified.admission_context = None;
        }
        assert_eq!(execution_wait_ingress(&unverified), None);
        assert!(!execution_attempt_matches_scenario(
            &command.attempt,
            &unverified,
            &scenario
        ));
        let unverified_claim = SchedulerDecisionExecutor::new(&runtime)
            .plan_execution_protocol_claim_for_fixture(
                &unverified,
                &scenario,
                "attempt-unverified",
                None,
                Some("wait-peer-reply"),
                None,
            )
            .unwrap();
        let ExecutionProtocolCommand::Admit(unverified_command) =
            unverified_claim.commands.last().unwrap()
        else {
            panic!("expected unverified wait admission");
        };
        assert!(admit_execution(
            &ExecutionProtocolState::empty("default"),
            unverified_command
        )
        .unwrap_err()
        .contains("provenance"));
    }
}

#[test]
fn legacy_runtime_owned_exact_wait_recovers_after_restart() {
    use crate::domain::execution_protocol::*;
    use crate::runtime_db::{
        evidence::{append_message_tx, upsert_agent_identity_tx, upsert_agent_state_tx},
        migrations::{apply_migration, ensure_migration_table, MIGRATIONS},
        repositories::{upsert_queue_entry_tx, upsert_turn_record_tx},
        transitions::{authority_fences_tx, persist_state_tx},
    };
    use crate::types::{
        AgentIdentityRecord, AgentKind, AgentOwnership, AgentProfilePreset, AgentVisibility,
        TurnNoBriefReason, TurnOwner, TurnRecord, TurnTerminalKind, TurnTerminalSummary,
        TurnTriggerSummary,
    };

    let home = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let path = home.path().join(".holon/state/runtime.sqlite");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut connection = rusqlite::Connection::open(&path).unwrap();
    ensure_migration_table(&connection).unwrap();
    for migration in MIGRATIONS
        .iter()
        .filter(|migration| migration.version <= 81)
    {
        apply_migration(&mut connection, migration).unwrap();
    }
    let mut message = queued_message(Priority::Normal, "legacy-peer-reply");
    message.kind = MessageKind::InternalFollowup;
    message.origin = MessageOrigin::System {
        subsystem: "agent_message".into(),
    };
    message.authority_class = AuthorityClass::RuntimeInstruction;
    message.delivery_surface = Some(crate::types::MessageDeliverySurface::RuntimeSystem);
    message.admission_context = Some(crate::types::AdmissionContext::RuntimeOwned);
    message.turn_id = Some("legacy-peer-turn".into());
    let root_id = canonical_activation_id(&message.id);
    let now = Utc::now();
    let tx = connection.transaction().unwrap();
    let identity = AgentIdentityRecord::new(
        "default",
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    upsert_agent_identity_tx(&tx, &identity).unwrap();
    let mut state = AgentState::new("default");
    state.status = AgentStatus::AwakeIdle;
    state.turn_index = 1;
    state.pending = 1;
    upsert_agent_state_tx(&tx, &state).unwrap();
    let message = append_message_tx(&tx, &message).unwrap().0;
    let source_revision = message.message_seq.expect("actual legacy source sequence");
    let fences = authority_fences_tx(&tx, "default").unwrap();
    let command = AdmitExecution {
        attempt: ExecutionAttempt {
            input_projection: None,
            attempt_id: root_id.clone(),
            agent_id: "default".into(),
            source_message_id: Some(message.id.clone()),
            source: ExecutionSource {
                identity: ExecutionSourceIdentity::TriggeredWait {
                    wait_id: "legacy-peer-wait".into(),
                    trigger_message_id: message.id.clone(),
                    ingress: Some(ExecutionWaitIngress::RuntimeOwnedInternalFollowup),
                },
                generation: source_revision,
            },
            binding: ExecutionBinding::AgentLifecycle {
                agent_id: "default".into(),
            },
            provenance: ExecutionProvenance {
                origin: ExecutionOrigin::System,
                trust: ExecutionTrust::RuntimeInstruction,
                priority: ExecutionPriority::Normal,
                correlation_id: message.correlation_id.clone(),
                causation_id: message.causation_id.clone(),
            },
            admitted_fences: AdmittedFences {
                source_revision,
                work_item_source_revision: None,
                work_item_generation: None,
                rejoin: None,
                agent_control_revision: fences.agent_control_revision,
                host_registry_revision: fences.host_registry_revision,
            },
            state: ExecutionAttemptState::Open,
            run_id: Some("legacy-peer-run".into()),
            turn_id: message.turn_id.clone(),
            recovery_of_attempt_id: None,
            terminal_outcome_id: None,
            admitted_at: now.to_rfc3339(),
            terminal_at: None,
        },
    };
    let mut old_record = serde_json::to_value(command).unwrap();
    old_record["attempt"]["source"]["identity"]
        .as_object_mut()
        .unwrap()
        .remove("ingress");
    let legacy: AdmitExecution = serde_json::from_value(old_record).unwrap();
    let admitted = admit_execution(&ExecutionProtocolState::empty("default"), &legacy).unwrap();
    let interrupted = interrupt_execution(
        &admitted.state,
        &InterruptExecution {
            attempt_id: root_id.clone(),
            outcome_id: "legacy-interruption".into(),
            reason: "restart".into(),
            interrupted_at: now.to_rfc3339(),
        },
    )
    .unwrap();
    persist_state_tx(&tx, &interrupted.state).unwrap();
    let mut turn = TurnRecord::new("default", "legacy-peer-turn", 1);
    turn.run_id = Some("legacy-peer-run".into());
    turn.owner = Some(TurnOwner::AgentLifecycle {
        agent_id: "default".into(),
    });
    turn.trigger = Some(TurnTriggerSummary::from_message(&message));
    turn.input_message_ids = vec![message.id.clone()];
    turn.created_at = now;
    turn.terminal = Some(TurnTerminalSummary {
        kind: TurnTerminalKind::Interrupted,
        reason: Some("restart".into()),
        no_brief_reason: Some(TurnNoBriefReason::Interrupted),
        completed_at: now,
        duration_ms: 0,
    });
    upsert_turn_record_tx(&tx, &turn).unwrap();
    upsert_queue_entry_tx(
        &tx,
        &crate::types::QueueEntryRecord {
            message_id: message.id.clone(),
            agent_id: message.agent_id.clone(),
            priority: message.priority.clone(),
            status: QueueEntryStatus::Interrupted,
            created_at: message.created_at,
            updated_at: now,
        },
    )
    .unwrap();
    let missing_legacy_ingress: bool = tx
        .query_row(
            "SELECT json_type(payload_json, '$.source.identity.ingress') IS NULL
               FROM execution_protocol_attempts WHERE agent_id=?1 AND attempt_id=?2",
            rusqlite::params!["default", root_id],
            |row| row.get(0),
        )
        .unwrap();
    assert!(missing_legacy_ingress);
    let actual_assignment: String = tx
        .query_row(
            "SELECT turn_id FROM conversation_input_assignments WHERE message_id=?1 AND agent_id=?2",
            rusqlite::params![message.id, message.agent_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(actual_assignment, turn.turn_id);
    tx.commit().unwrap();
    drop(connection);

    // The first current Runtime upgrades the real historical rows together.
    let restarted = RuntimeHandle::new(
        "default",
        home.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(crate::provider::StubProvider::new("unused")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let scenario = scheduler::CanonicalActivationScenario::ExactWaitResume {
        owner: crate::domain::scheduler::SchedulerOwner::AgentLifecycle {
            agent_id: "default".into(),
        },
        wait_id: "legacy-peer-wait".into(),
    };
    let recovered = SchedulerDecisionExecutor::new(&restarted)
        .plan_execution_protocol_claim_for_fixture(
            &message,
            &scenario,
            "legacy-recovery",
            None,
            Some("legacy-peer-wait"),
            None,
        )
        .unwrap();
    let ExecutionProtocolCommand::Admit(command) = recovered.commands.last().unwrap() else {
        panic!("expected interrupted exact-wait recovery");
    };
    assert_eq!(
        command.attempt.recovery_of_attempt_id.as_deref(),
        Some(root_id.as_str())
    );
    let recovered = admit_execution(&interrupted.state, command).unwrap();
    assert!(canonical_lifecycle_attempt_lineage_is_valid(
        &recovered.state,
        &message,
        &scenario,
        "legacy-recovery"
    ));
}

#[test]
fn provider_recovery_command_admission_replay_is_message_bound() {
    use crate::domain::execution_protocol::*;

    let mut message = queued_message(Priority::Next, "command-recovery");
    message.kind = MessageKind::InternalFollowup;
    message.origin = MessageOrigin::System {
        subsystem: "model_lineage_recovery".into(),
    };
    message.authority_class = AuthorityClass::RuntimeInstruction;
    let scenario = scheduler::CanonicalActivationScenario::UnboundProviderRecovery {
        agent_id: message.agent_id.clone(),
    };
    let attempt = ExecutionAttempt {
        input_projection: None,
        attempt_id: canonical_activation_id(&message.id),
        agent_id: message.agent_id.clone(),
        source_message_id: Some(message.id.clone()),
        source: ExecutionSource {
            identity: ExecutionSourceIdentity::RuntimeRecovery {
                recovery_id: message.id.clone(),
            },
            generation: 1,
        },
        binding: ExecutionBinding::Command,
        provenance: ExecutionProvenance {
            origin: ExecutionOrigin::RuntimeRecovery,
            trust: ExecutionTrust::RuntimeInstruction,
            priority: ExecutionPriority::Next,
            correlation_id: None,
            causation_id: None,
        },
        admitted_fences: AdmittedFences {
            source_revision: 1,
            work_item_source_revision: None,
            work_item_generation: None,
            rejoin: None,
            agent_control_revision: 1,
            host_registry_revision: 1,
        },
        state: ExecutionAttemptState::Open,
        run_id: None,
        turn_id: None,
        recovery_of_attempt_id: None,
        terminal_outcome_id: None,
        admitted_at: "2026-10-10T00:00:00Z".into(),
        terminal_at: None,
    };
    let command = AdmitExecution {
        attempt: attempt.clone(),
    };
    let admitted =
        admit_execution(&ExecutionProtocolState::empty(&message.agent_id), &command).unwrap();
    for _ in 0..2 {
        assert!(execution_attempt_matches_scenario(
            &admitted.state.attempts[&attempt.attempt_id],
            &message,
            &scenario,
        ));
    }
    assert_eq!(admitted.state.attempts.len(), 1);

    let mut wrong = attempt.clone();
    wrong.source_message_id = Some("different-message".into());
    assert!(!execution_attempt_matches_scenario(
        &wrong, &message, &scenario
    ));
    wrong = attempt.clone();
    wrong.source.identity = ExecutionSourceIdentity::RuntimeRecovery {
        recovery_id: "different-source".into(),
    };
    assert!(!execution_attempt_matches_scenario(
        &wrong, &message, &scenario
    ));
    wrong = attempt.clone();
    wrong.agent_id = "different-agent".into();
    assert!(!execution_attempt_matches_scenario(
        &wrong, &message, &scenario
    ));
    let wrong_scenario = scheduler::CanonicalActivationScenario::UnboundProviderRecovery {
        agent_id: "different-agent".into(),
    };
    assert!(!execution_attempt_matches_scenario(
        &attempt,
        &message,
        &wrong_scenario,
    ));
    let new_command_scenario = scheduler::CanonicalActivationScenario::LifecycleExternalNudge {
        agent_id: message.agent_id.clone(),
    };
    assert!(!execution_attempt_matches_scenario(
        &attempt,
        &message,
        &new_command_scenario,
    ));
}

#[test]
fn select_queue_message_orders_durable_wait_obligations_per_case() {
    fn wait_triggers(ids: &[&str]) -> std::collections::BTreeSet<String> {
        ids.iter().map(|id| id.to_string()).collect()
    }
    fn queue_with(messages: Vec<MessageEnvelope>) -> crate::queue::RuntimeQueue {
        let mut queue = crate::queue::RuntimeQueue::default();
        for message in messages {
            queue.push(message);
        }
        queue
    }
    fn task_rejoin(mut message: MessageEnvelope) -> MessageEnvelope {
        message.delivery_surface = Some(crate::types::MessageDeliverySurface::TaskRejoin);
        message
    }
    let wait_trigger_message_ids = wait_triggers(&["wait-trigger"]);
    let cases = [
        (
            "durable_wait_obligation_overtakes_non_interject_backlog",
            vec![
                queued_message(Priority::Next, "backlog"),
                queued_message(Priority::Normal, "wait-trigger"),
            ],
            Some("wait-trigger"),
            true,
        ),
        (
            "interject_remains_ahead_of_durable_wait_obligation",
            vec![
                queued_message(Priority::Interject, "interject"),
                queued_message(Priority::Next, "wait-trigger"),
            ],
            Some("interject"),
            false,
        ),
        (
            "task_rejoin_remains_ahead_of_durable_wait_obligation",
            vec![
                task_rejoin(queued_message(Priority::Next, "task-rejoin")),
                queued_message(Priority::Normal, "wait-trigger"),
            ],
            Some("task-rejoin"),
            false,
        ),
        (
            "durable_wait_obligation_does_not_cross_non_head_task_rejoin",
            vec![
                queued_message(Priority::Next, "backlog"),
                task_rejoin(queued_message(Priority::Next, "task-rejoin")),
                queued_message(Priority::Normal, "wait-trigger"),
            ],
            Some("backlog"),
            false,
        ),
    ];
    for (case, messages, expected_id, wait_obligation) in cases {
        let queue = queue_with(messages);
        let (selected, obligation) = select_queue_message(&queue, &wait_trigger_message_ids);
        assert_eq!(
            selected.map(|item| item.selection.id.as_str()),
            expected_id,
            "case={case}"
        );
        assert_eq!(obligation, wait_obligation, "case={case}");
    }
}

fn lineage_replay_message(id: &str, root: &str) -> MessageEnvelope {
    let mut message = MessageEnvelope::new(
        "default",
        MessageKind::InternalFollowup,
        MessageOrigin::System {
            subsystem: "model_lineage_recovery".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Next,
        MessageBody::Text {
            text: "Runtime recovery: the previous turn stopped".into(),
        },
    );
    message.id = id.into();
    message.work_item_id = Some("work-a".into());
    message.delivery_surface = Some(crate::types::MessageDeliverySurface::RuntimeSystem);
    message.admission_context = Some(crate::types::AdmissionContext::RuntimeOwned);
    message.metadata = Some(serde_json::json!({
        "provider_recovery": {
            "fallback_model_ref": "stub@default/stub-model",
            "fallback_attempt": 1,
            "root_message_id": root,
            "source_turn_id": "turn-source",
            "source_message_id": root,
            "source_terminal_kind": "deferred_to_fallback",
            "source_round": 1,
        }
    }));
    message
}

fn charged_settlement_fixture(
    charged_root: Option<&str>,
) -> crate::runtime_db::task_result_settlement::TaskResultSettlementRecord {
    let now = Utc::now();
    crate::runtime_db::task_result_settlement::TaskResultSettlementRecord {
        source_projection: None,
        reply_projection: None,
        result_identity: "result-charged".into(),
        agent_id: "default".into(),
        task_id: "task-charged".into(),
        message_id: "message-charged".into(),
        work_item_id: Some("work-a".into()),
        rejoin_generation: 1,
        source: crate::domain::execution_protocol::TaskRejoinSource::ParentTurn {
            parent_turn_id: "turn-parent".into(),
        },
        task_status: "completed".into(),
        state:
            crate::runtime_db::task_result_settlement::TaskResultSettlementState::PersistedPending,
        activation_id: None,
        disposition: None,
        created_at: now,
        updated_at: now,
        admitted_at: None,
        settled_at: None,
        deferred_reason: None,
        deferred_at: None,
        next_recheck_at: Some(now + chrono::Duration::seconds(30)),
        recovery_epoch: 0,
        recovery_attempts: 1,
        last_recovery_root_attempt_id: charged_root
            .map(|root| format!("activation:message:{root}")),
        last_recovery_admitted_at: None,
        recovery_paused_at: None,
        recovery_diagnostic_at: None,
    }
}

fn insert_charged_settlement(runtime: &RuntimeHandle, charged_root: Option<&str>) {
    let record = charged_settlement_fixture(charged_root);
    let now = record.created_at;
    runtime
        .runtime_db()
        .tasks()
        .upsert(&TaskRecord {
            id: record.task_id.clone(),
            agent_id: record.agent_id.clone(),
            kind: TaskKind::CommandTask,
            status: TaskStatus::Completed,
            created_at: now,
            updated_at: now,
            parent_message_id: Some(record.message_id.clone()),
            work_item_id: record.work_item_id.clone(),
            summary: None,
            detail: Some(serde_json::json!({
                "rejoin_obligation_id": record.task_id,
                "rejoin_generation": record.rejoin_generation,
                "parent_turn_id": "turn-parent",
            })),
            recovery: None,
        })
        .unwrap();
    runtime
        .runtime_db()
        .transaction(|tx| {
            crate::runtime_db::task_result_settlement::upsert_pending_tx(tx, &record)?;
            Ok(())
        })
        .unwrap();
}

#[tokio::test(start_paused = true)]
async fn charged_recovery_root_replay_overtakes_older_provider_lineages() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(crate::provider::StubProvider::new("unused")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    insert_charged_settlement(&runtime, Some("msg-charged-root"));
    // Queue selection reads persisted current-read records for every scanned
    // message, so both lineage replays must be admitted before selection.
    let older = runtime
        .enqueue(lineage_replay_message("older-lineage", "msg-old-root"))
        .await
        .unwrap();
    let charged = runtime
        .enqueue(lineage_replay_message("charged-replay", "msg-charged-root"))
        .await
        .unwrap();
    let mut queue = crate::queue::RuntimeQueue::default();
    queue.push(older);
    queue.push(charged);

    let (selected, obligation) = SchedulerDecisionExecutor::new(&runtime)
        .select_runtime_queue_message_from_queue(
            &queue,
            &Default::default(),
            &Default::default(),
            None,
        )
        .unwrap();

    assert_eq!(
        selected.map(|message| message.id.as_str()),
        Some("charged-replay"),
        "the settlement's charged root replay must not be starved by older lineages"
    );
    assert!(obligation);
}

#[tokio::test(start_paused = true)]
async fn uncharged_settlement_keeps_lineage_queue_order() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(crate::provider::StubProvider::new("unused")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    insert_charged_settlement(&runtime, None);
    let older = runtime
        .enqueue(lineage_replay_message("older-lineage", "msg-old-root"))
        .await
        .unwrap();
    let charged = runtime
        .enqueue(lineage_replay_message("charged-replay", "msg-charged-root"))
        .await
        .unwrap();
    let mut queue = crate::queue::RuntimeQueue::default();
    queue.push(older);
    queue.push(charged);

    let (selected, obligation) = SchedulerDecisionExecutor::new(&runtime)
        .select_runtime_queue_message_from_queue(
            &queue,
            &Default::default(),
            &Default::default(),
            None,
        )
        .unwrap();

    assert_eq!(
        selected.map(|message| message.id.as_str()),
        Some("older-lineage"),
        "without a charged root the queue order decides"
    );
    assert!(!obligation);
}

#[tokio::test(start_paused = true)]
async fn charged_recovery_root_replay_does_not_cross_operator_or_interject_input() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(crate::provider::StubProvider::new("unused")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    insert_charged_settlement(&runtime, Some("msg-charged-root"));
    let older = runtime
        .enqueue(lineage_replay_message("older-lineage", "msg-old-root"))
        .await
        .unwrap();
    let charged = runtime
        .enqueue(lineage_replay_message("charged-replay", "msg-charged-root"))
        .await
        .unwrap();
    let mut operator = operator_prompt("operator");
    operator.priority = Priority::Next;
    let operator = runtime.enqueue(operator).await.unwrap();
    let interject = runtime
        .enqueue(queued_message(Priority::Interject, "interject"))
        .await
        .unwrap();
    let select = |messages: &[MessageEnvelope], parked: &[String]| {
        let mut queue = crate::queue::RuntimeQueue::default();
        for message in messages {
            queue.push(message.clone());
        }
        let (selected, obligation) = SchedulerDecisionExecutor::new(&runtime)
            .select_runtime_queue_message_from_queue(
                &queue,
                &Default::default(),
                &parked.iter().cloned().collect(),
                None,
            )
            .unwrap();
        (selected.map(|message| message.id.clone()), obligation)
    };

    // Operator input queued between the selected lineage retry and the
    // charged replay: the boost must refuse instead of crossing it.
    let (selected, obligation) = select(&[older.clone(), operator.clone(), charged.clone()], &[]);
    assert_eq!(selected.as_deref(), Some("older-lineage"));
    assert!(
        !obligation,
        "the charged replay boost must not cross operator input behind the lineage retry"
    );

    // Operator or interject input at the queue head keeps its early return.
    let (selected, obligation) = select(&[operator.clone(), older.clone(), charged.clone()], &[]);
    assert_eq!(selected.as_deref(), Some(operator.id.as_str()));
    assert!(!obligation);
    let (selected, obligation) = select(&[interject.clone(), older.clone(), charged.clone()], &[]);
    assert_eq!(selected.as_deref(), Some(interject.id.as_str()));
    assert!(!obligation);

    // A parked interject ahead of the matched replay stops the boost too,
    // matching the recovery-root boost's parked parity.
    let (selected, obligation) = select(
        &[interject.clone(), older.clone(), charged.clone()],
        &[interject.id.clone()],
    );
    assert_eq!(selected.as_deref(), Some("older-lineage"));
    assert!(
        !obligation,
        "a parked interject must stop the charged replay boost as well"
    );
}

#[test]
fn exact_wait_task_result_overtakes_ordinary_backlog_without_crossing_rejoin() {
    let mut queue = crate::queue::RuntimeQueue::default();
    queue.push(queued_message(Priority::Normal, "backlog"));
    let mut task_rejoin = queued_message(Priority::Normal, "wait-trigger");
    task_rejoin.delivery_surface = Some(crate::types::MessageDeliverySurface::TaskRejoin);
    queue.push(task_rejoin);
    let wait_trigger_message_ids = std::collections::BTreeSet::from(["wait-trigger".to_string()]);

    let (selected, wait_obligation) = select_queue_message(&queue, &wait_trigger_message_ids);

    assert_eq!(
        selected.map(|item| item.selection.id.as_str()),
        Some("wait-trigger")
    );
    assert!(wait_obligation);
}

#[tokio::test]
async fn task_result_recovery_requires_no_active_owner_wait() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(crate::provider::StubProvider::new("unused")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let mut work_item =
        WorkItemRecord::new("default", "task recovery eligibility", WorkItemState::Open);
    work_item.id = "work-a".into();
    runtime
        .runtime_db()
        .work_items()
        .insert_new(&work_item)
        .unwrap();
    let now = Utc::now();
    let task = TaskRecord {
        id: "task-recovery-eligibility".into(),
        agent_id: "default".into(),
        kind: TaskKind::CommandTask,
        status: TaskStatus::Completed,
        created_at: now,
        updated_at: now,
        parent_message_id: Some("task-parent".into()),
        work_item_id: Some("work-a".into()),
        summary: None,
        detail: Some(serde_json::json!({
            "rejoin_obligation_id": "task-recovery-eligibility",
            "rejoin_generation": 1,
            "parent_turn_id": "turn-parent",
        })),
        recovery: None,
    };
    runtime.runtime_db().tasks().upsert(&task).unwrap();
    let mut result_message = MessageEnvelope::new(
        "default",
        MessageKind::TaskResult,
        MessageOrigin::System {
            subsystem: "task".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Background,
        MessageBody::Text {
            text: "completed".into(),
        },
    );
    result_message.id = "task-parent".into();
    result_message.work_item_id = Some("work-a".into());
    runtime.storage().append_message(&result_message).unwrap();
    let record = runtime
        .runtime_db()
        .task_result_settlements()
        .ensure_pending(&task, &result_message, now)
        .unwrap()
        .unwrap();
    let executor = SchedulerDecisionExecutor::new(&runtime);
    assert!(executor
        .task_result_record_is_deliverable("default", &record, None)
        .unwrap());

    runtime
        .runtime_db()
        .wait_conditions()
        .upsert(&WaitConditionRecord {
            id: "wait-recovery-eligibility".into(),
            agent_id: "default".into(),
            work_item_id: Some("work-a".into()),
            status: WaitConditionStatus::Active,
            kind: WaitConditionKind::Task,
            source: Some("test".into()),
            subject_ref: None,
            waiting_for: "task result".into(),
            wake_sources: vec![WakeSource::TaskResult {
                task_id: task.id.clone(),
            }],
            continuation: None,
            created_at: now,
            updated_at: now,
            expires_at: None,
            resolved_at: None,
            cancelled_at: None,
            turn_id: Some("turn-parent".into()),
            trigger_message_id: None,
            triggered_at: None,
        })
        .unwrap();
    assert!(!executor
        .task_result_record_is_deliverable("default", &record, None)
        .unwrap());
}

#[tokio::test(start_paused = true)]
async fn new_task_result_root_selection_preserves_fences_across_restart() {
    use crate::runtime::task_result_recovery::stale_source_tests::queued_recovery;
    use crate::runtime::tests::support::LifecycleHarness;

    let mut harness = LifecycleHarness::new();
    let (result_id, source_id) = queued_recovery(
        harness.runtime(),
        harness.now() - chrono::Duration::seconds(60),
    )
    .await;
    for restart in [false, true] {
        if restart {
            harness.restart();
        }
        let runtime = harness.runtime();
        let executor = SchedulerDecisionExecutor::new(runtime);
        let source = runtime
            .storage()
            .read_message_by_id(&source_id)
            .unwrap()
            .unwrap();
        let retry = MessageEnvelope::new(
            "default",
            MessageKind::InternalFollowup,
            MessageOrigin::System {
                subsystem: "model_lineage_recovery".into(),
            },
            AuthorityClass::RuntimeInstruction,
            Priority::Next,
            MessageBody::Text {
                text: "retained lineage".into(),
            },
        )
        .with_admission(
            MessageDeliverySurface::RuntimeSystem,
            AdmissionContext::RuntimeOwned,
        );
        let retry = runtime.enqueue(retry).await.unwrap();
        {
            let mut guard = runtime.begin_mutation().await.unwrap();
            let scope = guard.input_evidence_scope();
            let budget = super::super::input_evidence_budget::InputEvidenceBudgetLedger::new(
                holon_config::StateMemoryLimits::default(),
            )
            .unwrap();
            let cold = runtime
                .inner
                .runtime_db
                .read_for_preparation(|tx| {
                    crate::runtime_db::bootstrap_inputs::prepare_pending_queue_read_tx(
                        tx, &scope, &budget,
                    )?
                    .read_queue()
                })
                .unwrap();
            let mut pair = crate::queue::RuntimeQueue::default();
            for id in [&retry.id, &source.id] {
                let entry = cold.select(|entry| &entry.id == id).unwrap();
                assert!(entry.envelope().is_none());
                pair.push_selection(entry.selection.clone());
            }
            guard.queue = pair;
            let (selected, obligation) = executor
                .select_runtime_queue_message(&mut guard, &Default::default(), &Default::default())
                .await
                .unwrap();
            assert!(obligation);
            assert_eq!(selected.unwrap().message.id, source.id);
        }
        let recovery = {
            let mut guard = runtime.begin_mutation().await.unwrap();
            guard
                .prepare_scheduler_read(
                    Some(&source),
                    Default::default(),
                    std::collections::BTreeSet::from([source.id.clone()]),
                    runtime.now(),
                )
                .await
                .unwrap()
        };
        let select_from = |captured: &super::super::state_mutation::PreparedSchedulerRead,
                           messages: &[MessageEnvelope],
                           waits: &[String],
                           parked: &[String]| {
            let mut queue = crate::queue::RuntimeQueue::default();
            for message in messages {
                queue.push(message.clone());
            }
            executor
                .select_runtime_queue_message_from_queue(
                    &queue,
                    &waits.iter().cloned().collect(),
                    &parked.iter().cloned().collect(),
                    Some(captured),
                )
                .unwrap()
                .0
                .unwrap()
                .id
                .clone()
        };
        let select = |messages: &[MessageEnvelope], waits: &[String], parked: &[String]| {
            select_from(&recovery, messages, waits, parked)
        };
        let pair = [retry.clone(), source.clone()];
        assert_eq!(select(&pair, &[], &[]), source.id);
        assert_eq!(select(&pair, &[], &[source.id.clone()]), retry.id);

        let mut other_owner = retry.clone();
        other_owner.work_item_id = Some("unrelated-owner".into());
        assert_eq!(
            select(&[other_owner.clone(), source.clone()], &[], &[]),
            other_owner.id
        );
        let mut invalid = source.clone();
        invalid.admission_context = None;
        assert_eq!(select(&[retry.clone(), invalid], &[], &[]), retry.id);
        let mut invalid = source.clone();
        invalid
            .source_refs
            .insert("task_result_owner_key".into(), "wrong-owner".into());
        assert_eq!(select(&[retry.clone(), invalid], &[], &[]), retry.id);

        let interject = runtime
            .enqueue(queued_message(Priority::Interject, "interject"))
            .await
            .unwrap();
        assert_eq!(
            select(
                &[retry.clone(), source.clone(), interject.clone()],
                &[],
                &[]
            ),
            interject.id
        );
        let mut operator = operator_prompt("operator");
        operator.priority = Priority::Next;
        let mut operator = runtime.enqueue(operator).await.unwrap();
        assert_eq!(
            select(&[operator.clone(), retry.clone(), source.clone()], &[], &[]),
            operator.id
        );
        operator.priority = Priority::Normal;
        assert_eq!(
            select(&[retry.clone(), operator.clone(), source.clone()], &[], &[]),
            retry.id,
            "a fresh scanner cannot cross an operator input behind the selected retry"
        );
        let parked = runtime
            .enqueue(
                MessageEnvelope::new(
                    "default",
                    MessageKind::InternalFollowup,
                    MessageOrigin::System {
                        subsystem: "parked_test_input".into(),
                    },
                    AuthorityClass::RuntimeInstruction,
                    Priority::Next,
                    MessageBody::Text {
                        text: "parked-input".into(),
                    },
                )
                .with_admission(
                    MessageDeliverySurface::RuntimeSystem,
                    AdmissionContext::RuntimeOwned,
                ),
            )
            .await
            .unwrap();
        let parked_ids = [parked.id.clone()];
        for legacy in [false, true] {
            let key = if legacy {
                "parked-legacy"
            } else {
                "parked-derived"
            };
            let mut prepared = operator_context_agent_delivery(key);
            if legacy {
                prepared.record.message_authority_version = None;
                prepared.message.authority_class = AuthorityClass::OperatorInstruction;
            }
            let receipt = runtime
                .agent_message_delivery_service()
                .deliver(&prepared)
                .await
                .unwrap();
            let delivery = runtime
                .storage()
                .read_message_by_id(receipt.message_id.as_deref().unwrap())
                .unwrap()
                .unwrap();
            assert!(crate::wake_contract::is_agent_message(&delivery));
            assert!(!crate::wake_contract::has_operator_queue_authority(
                &delivery
            ));
            assert_eq!(
                select(
                    &[
                        parked.clone(),
                        retry.clone(),
                        delivery.clone(),
                        source.clone()
                    ],
                    &[],
                    &parked_ids,
                ),
                source.id,
                "agent delivery is not an operator barrier while another input is parked"
            );
            assert_eq!(
                select(
                    &[
                        parked.clone(),
                        retry.clone(),
                        delivery,
                        operator.clone(),
                        source.clone(),
                    ],
                    &[],
                    &parked_ids,
                ),
                retry.id,
                "direct operator input still bars the scanner while another input is parked"
            );
        }
        let wait = runtime
            .enqueue(queued_message(Priority::Normal, "exact-wait"))
            .await
            .unwrap();
        assert_eq!(
            select(
                &[retry.clone(), source.clone(), wait.clone()],
                &[wait.id.clone()],
                &[],
            ),
            wait.id
        );
        let ordinary = runtime
            .enqueue(queued_message(Priority::Next, "ordinary"))
            .await
            .unwrap();
        assert_eq!(
            select(&[ordinary.clone(), source.clone()], &[], &[]),
            ordinary.id
        );

        let record = runtime
            .runtime_db()
            .task_result_settlements()
            .latest_for_message(&result_id)
            .unwrap()
            .unwrap();
        assert_eq!(record.recovery_attempts, 0, "selection is not an admission");
        let mut task = runtime
            .runtime_db()
            .tasks()
            .latest(&record.task_id)
            .unwrap()
            .unwrap();
        task.detail.as_mut().unwrap()["rejoin_generation"] = serde_json::json!(2);
        assert!(
            runtime.runtime_db().tasks().upsert(&task).is_err(),
            "a terminal task cannot replace its captured generation"
        );
        if restart {
            let at = runtime.now();
            runtime
                .apply_task_result_operation((&result_id, at), || {
                    crate::runtime_db::transitions::TaskResultOperation::SettleOwnerUnavailable {
                        message_id: result_id.clone(),
                        disposition:
                            crate::runtime_db::TaskResultSettlementDisposition::InvalidOrStale,
                        at,
                    }
                })
                .await
                .unwrap()
                .changed()
                .unwrap();
            let settled = {
                let mut guard = runtime.begin_mutation().await.unwrap();
                guard
                    .prepare_scheduler_read(
                        Some(&source),
                        Default::default(),
                        std::collections::BTreeSet::from([source.id.clone()]),
                        runtime.now(),
                    )
                    .await
                    .unwrap()
            };
            assert_eq!(
                select(&pair, &[], &[]),
                source.id,
                "a captured read remains frozen across the canonical settlement"
            );
            assert_eq!(
                select_from(&settled, &pair, &[], &[]),
                retry.id,
                "settled source"
            );
        }
    }
}

fn no_progress_cause(reason: &'static str) -> QueueHeadNoProgressCause {
    use crate::domain::scheduler::SchedulerScenarioClass;

    match reason {
        "explicit_binding_work_item_missing" => QueueHeadNoProgressCause::RetainedAuthority {
            scenario_class: SchedulerScenarioClass::ExplicitlyBoundOperatorInput,
            reason,
        },
        "canonical_activation_scenario_unresolved" => {
            QueueHeadNoProgressCause::HardBlocker(CanonicalClaimHardBlocker {
                scenario_class: SchedulerScenarioClass::ExactWaitResume,
                blocker_code: reason,
            })
        }
        "canonical_claim_replan_exhausted" => QueueHeadNoProgressCause::ReplanExhausted,
        "interrupted_replay_source_invalid" => {
            QueueHeadNoProgressCause::InterruptedReplaySourceInvalid
        }
        "mandatory_tool_execution_evidence_missing" => {
            QueueHeadNoProgressCause::MandatoryToolExecutionEvidenceMissing
        }
        other => panic!("unknown queue-head no-progress test cause: {other}"),
    }
}

fn operator_prompt(text: impl Into<String>) -> MessageEnvelope {
    MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: Some("control".into()),
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text { text: text.into() },
    )
    .with_admission(
        MessageDeliverySurface::HttpControlPrompt,
        AdmissionContext::ControlAuthenticated,
    )
}

async fn runtime_with_abort_handle(
    stopped: bool,
) -> (
    tempfile::TempDir,
    tempfile::TempDir,
    RuntimeHandle,
    CancellationToken,
    Arc<StdMutex<String>>,
) {
    let home = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        home.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(crate::provider::StubProvider::new("unused")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let token = CancellationToken::new();
    let reason = Arc::new(StdMutex::new("operator_aborted".to_string()));
    let mut mutation = runtime.begin_mutation().await.unwrap();
    mutation.state.status = if stopped {
        AgentStatus::Stopped
    } else {
        AgentStatus::AwakeRunning
    };
    mutation.state.current_run_id = (!stopped).then(|| "run-owned".to_string());
    if stopped {
        mutation.state.active_workspace_entry = None;
    }
    mutation.current_run_abort = Some(CurrentRunAbortHandle {
        run_id: "run-owned".into(),
        token: token.clone(),
        reason: reason.clone(),
    });
    mutation
        .persist_state(&runtime.inner.storage)
        .await
        .unwrap();
    drop(mutation);
    (home, workspace, runtime, token, reason)
}

#[tokio::test]
async fn poll_waits_for_normal_commit_installation() {
    let (_home, _workspace, runtime, _token, _reason) = runtime_with_abort_handle(true).await;
    let previous_turn_index = runtime.agent_state().await.unwrap().turn_index;
    let mut mutation = runtime.begin_mutation().await.unwrap();
    mutation.state.turn_index += 1;
    let agent = runtime.inner.agent.lock().await;
    let executor = SchedulerDecisionExecutor::new(&runtime);
    let mut poll = executor.poll();
    // The reader has observed Ready and is first in the agent-lock queue.
    assert!(runtime.inner.mutation_owner.capture().is_ok());
    assert!(futures_util::poll!(poll.as_mut()).is_pending());
    let writer_runtime = runtime.clone();
    let writer =
        tokio::spawn(async move { mutation.persist_state(writer_runtime.storage()).await });
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if matches!(
                runtime.inner.mutation_owner.capture(),
                Err(mutation_owner::MutationOwnerError::NeedsReconcile(_))
            ) && runtime.storage().read_agent().unwrap().unwrap().turn_index
                == previous_turn_index + 1
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();

    // SQL is acknowledged, but the writer cannot install ahead of this reader.
    drop(agent);
    assert!(futures_util::poll!(poll.as_mut()).is_pending());
    writer.await.unwrap().unwrap();
    let RunLoopPoll::Stopped(state, _) = poll.await.unwrap() else {
        panic!("committed stopped state should remain readable after installation");
    };
    assert_eq!(state.turn_index, previous_turn_index + 1);
    assert!(runtime.inner.mutation_owner.capture().is_ok());
}

#[tokio::test]
async fn stop_precommit_failure_does_not_cancel_shared_run_handle() {
    let (_home, _workspace, runtime, token, reason) = runtime_with_abort_handle(false).await;
    let previous = runtime.agent_state().await.unwrap();
    runtime.inject_next_transition_fault(TransitionFaultPoint::BeforeCommit);
    assert!(SchedulerDecisionExecutor::new(&runtime)
        .apply_control(ControlAction::Stop)
        .await
        .is_err());
    assert!(!token.is_cancelled());
    assert_eq!(*reason.lock().unwrap(), "operator_aborted");
    assert_eq!(runtime.agent_state().await.unwrap(), previous);
    assert_eq!(runtime.storage().read_agent().unwrap().unwrap(), previous);
}

#[tokio::test]
async fn stop_known_publication_failure_defers_abort_until_reconciliation() {
    let (_home, _workspace, runtime, token, reason) = runtime_with_abort_handle(false).await;
    runtime.inject_next_transition_fault(TransitionFaultPoint::BeforeCacheUpdate);
    assert!(SchedulerDecisionExecutor::new(&runtime)
        .apply_control(ControlAction::Stop)
        .await
        .is_err());
    assert!(!token.is_cancelled());
    assert_eq!(*reason.lock().unwrap(), "operator_aborted");
    assert!(runtime.inner.mutation_owner.capture().is_err());
    assert_eq!(
        runtime.storage().read_agent().unwrap().unwrap().status,
        AgentStatus::Stopped
    );
    let mutation = runtime.begin_mutation().await.unwrap();
    assert_eq!(mutation.state.status, AgentStatus::Stopped);
    assert!(token.is_cancelled());
    assert_eq!(*reason.lock().unwrap(), "agent_stopped");
}

#[tokio::test]
async fn stop_with_unchanged_durable_state_still_cancels_owned_run() {
    let (_home, _workspace, runtime, token, reason) = runtime_with_abort_handle(true).await;
    let previous = runtime.agent_state().await.unwrap();
    runtime.inject_next_transition_fault(TransitionFaultPoint::BeforeCommit);
    SchedulerDecisionExecutor::new(&runtime)
        .apply_control(ControlAction::Stop)
        .await
        .unwrap();
    assert!(token.is_cancelled());
    assert_eq!(*reason.lock().unwrap(), "agent_stopped");
    assert_eq!(runtime.agent_state().await.unwrap(), previous);
    assert_eq!(
        runtime.take_transition_fault(),
        Some(TransitionFaultPoint::BeforeCommit)
    );
}

#[tokio::test]
async fn poll_recovers_stale_running_projection_before_claiming_queued_input() {
    use crate::runtime::tests::support::{
        context_config, isolate_test_user_home, CountingProvider,
    };
    use tempfile::tempdir;

    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(CountingProvider {
            calls: Mutex::new(0),
            reply: "unused",
        }),
        "default".into(),
        context_config(),
    )
    .unwrap();
    isolate_test_user_home(&runtime);
    let (_births, current_session) = runtime.begin_task_birth_session().await.unwrap();
    let queued = runtime
        .enqueue(operator_prompt("queued input"))
        .await
        .unwrap();
    {
        let mut guard = runtime.begin_mutation().await.unwrap();
        guard.state.status = AgentStatus::AwakeRunning;
        guard.state.current_run_id = Some("run-stale".into());
        guard.persist_state(&runtime.inner.storage).await.unwrap();
    }

    let RunLoopPoll::Message(scheduled) = SchedulerDecisionExecutor::new(&runtime)
        .poll()
        .await
        .unwrap()
    else {
        panic!("stale running projection should not suppress queued input");
    };
    assert_eq!(scheduled.message.id, queued.id);
    assert_ne!(
        scheduled.running_state.current_run_id.as_deref(),
        Some("run-stale")
    );
    let current = runtime.capture_run_once(&current_session).unwrap();
    assert!(current
        .events()
        .any(|event| event.kind == "scheduler_stale_run_projection_recovered"));
    assert!(runtime
        .storage()
        .read_recent_events(20)
        .unwrap()
        .iter()
        .any(|event| {
            event.kind == "scheduler_stale_run_projection_recovered"
                && event.data["boundary"] == "run_loop_poll"
        }));
}

#[tokio::test]
async fn cancelled_matching_run_handle_retains_abort_authority() {
    use crate::runtime::tests::support::{context_config, CountingProvider};
    use tempfile::tempdir;

    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(CountingProvider {
            calls: Mutex::new(0),
            reply: "unused",
        }),
        "default".into(),
        context_config(),
    )
    .unwrap();
    {
        let mut guard = runtime.inner.agent.lock().await;
        let token = CancellationToken::new();
        token.cancel();
        guard.state.status = AgentStatus::AwakeRunning;
        guard.state.current_run_id = Some("run-cancelled".into());
        guard.current_run_abort = Some(CurrentRunAbortHandle {
            run_id: "run-cancelled".into(),
            token,
            reason: Arc::new(StdMutex::new("operator_aborted".into())),
        });
        guard.persist_state(&runtime.inner.storage).unwrap();
    }

    let outcome = SchedulerDecisionExecutor::new(&runtime)
        .reconcile_stale_run_projection(StaleRunProjectionBoundary::RunLoopPoll)
        .await
        .unwrap();
    assert_eq!(outcome, StaleRunProjectionReconciliation::NoChange);

    let guard = runtime.inner.agent.lock().await;
    assert_eq!(guard.state.status, AgentStatus::AwakeRunning);
    assert_eq!(guard.state.current_run_id.as_deref(), Some("run-cancelled"));
    assert!(guard.current_run_abort.is_some());
    drop(guard);

    let snapshot = runtime
        .current_run_abort_token()
        .await
        .expect("cancelled run must retain its abort handle until execution exits");
    assert_eq!(snapshot.run_id, "run-cancelled");
    assert!(snapshot.token.is_cancelled());
}

#[tokio::test]
async fn stale_run_recovery_precommit_failure_keeps_projection_unchanged() {
    use crate::runtime::tests::support::{context_config, CountingProvider};
    use tempfile::tempdir;

    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(CountingProvider {
            calls: Mutex::new(0),
            reply: "unused",
        }),
        "default".into(),
        context_config(),
    )
    .unwrap();
    {
        let mut guard = runtime.begin_mutation().await.unwrap();
        guard.state.status = AgentStatus::AwakeRunning;
        guard.state.current_run_id = Some("run-stale".into());
        guard.persist_state(&runtime.inner.storage).await.unwrap();
    }
    let (_births, current_session) = runtime.begin_task_birth_session().await.unwrap();
    runtime.inject_next_transition_fault(TransitionFaultPoint::BeforeCommit);

    let error = SchedulerDecisionExecutor::new(&runtime)
        .reconcile_stale_run_projection(StaleRunProjectionBoundary::RunLoopPoll)
        .await
        .expect_err("pre-commit failure must abort recovery");
    assert!(error
        .to_string()
        .contains("injected runtime transition fault at BeforeCommit"));

    let guard = runtime.inner.agent.lock().await;
    assert_eq!(guard.state.status, AgentStatus::AwakeRunning);
    assert_eq!(guard.state.current_run_id.as_deref(), Some("run-stale"));
    assert_eq!(
        runtime
            .inner
            .runtime_db
            .agent_states()
            .latest("default")
            .unwrap()
            .unwrap(),
        guard.state
    );
    drop(guard);
    assert!(!runtime
        .storage()
        .read_recent_events(20)
        .unwrap()
        .iter()
        .any(|event| event.kind == "scheduler_stale_run_projection_recovered"));
    let current = runtime.capture_run_once(&current_session).unwrap();
    assert!(!current
        .events()
        .any(|event| event.kind == "scheduler_stale_run_projection_recovered"));
}

#[tokio::test]
async fn stale_run_recovery_occ_conflict_keeps_projection_unchanged() {
    use crate::runtime::tests::support::{context_config, CountingProvider};
    use tempfile::tempdir;

    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(CountingProvider {
            calls: Mutex::new(0),
            reply: "unused",
        }),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let previous_state = {
        let mut guard = runtime.begin_mutation().await.unwrap();
        guard.state.status = AgentStatus::AwakeRunning;
        guard.state.current_run_id = Some("run-stale".into());
        guard.persist_state(&runtime.inner.storage).await.unwrap();
        guard.state.clone()
    };
    let mut concurrent_state = previous_state.clone();
    concurrent_state.total_input_tokens = 41;
    runtime
        .storage()
        .write_agent_for_fixture(&concurrent_state)
        .unwrap();

    let error = SchedulerDecisionExecutor::new(&runtime)
        .reconcile_stale_run_projection(StaleRunProjectionBoundary::RunLoopPoll)
        .await
        .expect_err("concurrent agent-state mutation must abort recovery");
    let conflict = error
        .downcast_ref::<crate::runtime_db::RuntimeStateTransitionConflict>()
        .expect("stale state should remain an OCC conflict");
    assert_eq!(conflict.domain(), "agent_state");

    let guard = runtime.inner.agent.lock().await;
    assert_eq!(guard.state, previous_state);
    assert_eq!(
        runtime
            .inner
            .mutation_owner
            .capture()
            .unwrap()
            .unwrap()
            .state
            .as_ref(),
        &previous_state
    );
    assert_eq!(
        runtime
            .inner
            .runtime_db
            .agent_states()
            .latest("default")
            .unwrap()
            .unwrap(),
        concurrent_state
    );
    drop(guard);
    assert!(!runtime
        .storage()
        .read_recent_events(20)
        .unwrap()
        .iter()
        .any(|event| event.kind == "scheduler_stale_run_projection_recovered"));
}

#[test]
fn unbound_trusted_operator_prompt_uses_stable_conversation_owner() {
    let first = operator_prompt("first");
    let second = operator_prompt("second");
    let first_binding = unbound_execution_binding(&first, None);
    let second_binding = unbound_execution_binding(&second, None);
    assert!(matches!(first_binding, ExecutionBinding::Agent { .. }));
    assert!(first_binding.interaction_id().is_some());
    assert_eq!(
        first_binding.interaction_id(),
        second_binding.interaction_id()
    );
}

#[tokio::test]
async fn conversation_replay_lineage_requires_exact_trusted_source_and_owner() {
    use crate::domain::execution_protocol::*;

    let home = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        home.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(crate::provider::StubProvider::new("unused")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let mut message = runtime
        .enqueue(operator_prompt("retained conversation"))
        .await
        .unwrap();
    message = runtime
        .storage()
        .read_message_by_id(&message.id)
        .unwrap()
        .unwrap();
    let scenario = scheduler::CanonicalActivationScenario::LifecycleExternalNudge {
        agent_id: message.agent_id.clone(),
    };
    let root_id = canonical_activation_id(&message.id);
    let executor = SchedulerDecisionExecutor::new(&runtime);
    let mut guard = runtime.begin_mutation().await.unwrap();
    let read = guard
        .prepare_scheduler_read(
            Some(&message),
            executor.planner_preparation_roots(&message).unwrap(),
            std::collections::BTreeSet::from([message.id.clone()]),
            runtime.now(),
        )
        .await
        .unwrap();
    let inputs = &read.inputs;
    let planned = executor
        .plan_execution_protocol_claim_from_captured(
            inputs,
            &read.tasks,
            &message,
            &scenario,
            &root_id,
            None,
            None,
            None,
        )
        .unwrap();
    let ExecutionProtocolCommand::Admit(command) = planned.commands.last().unwrap() else {
        panic!("expected conversation admission");
    };
    let admitted =
        admit_execution(&ExecutionProtocolState::empty("default"), command.as_ref()).unwrap();
    assert!(canonical_lifecycle_attempt_lineage_is_valid(
        &admitted.state,
        &message,
        &scenario,
        &root_id,
    ));
    for case in ["owner", "agent", "message", "source", "trust"] {
        let mut state = admitted.state.clone();
        let attempt = state.attempts.get_mut(&root_id).unwrap();
        match case {
            "owner" => {
                attempt.binding = ExecutionBinding::Conversation {
                    interaction_id: "foreign-conversation".into(),
                }
            }
            "agent" => attempt.agent_id = "foreign-agent".into(),
            "message" => attempt.source_message_id = Some("foreign-message".into()),
            "source" => {
                attempt.source.identity = ExecutionSourceIdentity::QueueMessage {
                    message_id: "foreign-message".into(),
                }
            }
            "trust" => attempt.provenance.trust = ExecutionTrust::ExternalEvidence,
            _ => unreachable!(),
        }
        assert!(
            !canonical_lifecycle_attempt_lineage_is_valid(&state, &message, &scenario, &root_id,),
            "{case}",
        );
    }
    message.authority_class = AuthorityClass::ExternalEvidence;
    assert!(!canonical_lifecycle_attempt_lineage_is_valid(
        &admitted.state,
        &message,
        &scenario,
        &root_id,
    ));
}

#[test]
fn exact_wait_and_untrusted_input_do_not_use_conversation_owner() {
    let trusted = operator_prompt("wait resume");
    assert_eq!(
        unbound_execution_binding(&trusted, Some("wait-1")),
        ExecutionBinding::agent_lifecycle(&trusted.agent_id),
    );

    let mut untrusted = operator_prompt("forged interaction");
    untrusted.authority_class = AuthorityClass::ExternalEvidence;
    untrusted.admission_context = Some(AdmissionContext::PublicUnauthenticated);
    untrusted
        .source_refs
        .insert("interaction_id".into(), "forged".into());
    assert_eq!(
        unbound_execution_binding(&untrusted, None),
        ExecutionBinding::agent_lifecycle(&untrusted.agent_id),
    );
}

async fn queue_candidate(runtime: &RuntimeHandle) -> QueueCandidate {
    let mut guard = runtime.begin_mutation().await.unwrap();
    let (source, wait_obligation) = SchedulerDecisionExecutor::new(runtime)
        .select_runtime_queue_message(&mut guard, &Default::default(), &Default::default())
        .await
        .unwrap();
    let source = source.expect("queued test message");
    QueueCandidate {
        message: *source.message,
        selection: Some(source.selection),
        prior_state: guard.state.clone(),
        wait_obligation,
        provider_parked: Default::default(),
    }
}

fn operator_context_agent_delivery(
    key: &str,
) -> super::super::agent_message_delivery::PreparedAgentMessageDelivery {
    use crate::types::{
        AgentMessageCallerContext, AgentMessagePrincipalKind, AgentMessageSendRequest,
    };
    super::super::agent_message_delivery::AgentMessageDeliveryService::prepare(
        AgentMessageSendRequest {
            target_agent_id: "default".into(),
            content: MessageBody::Text {
                text: "agent input".into(),
            },
            client_idempotency_key: key.into(),
            correlation_id: None,
            causation_id: None,
            requested_priority: None,
            forward: false,
            reply_context_id: None,
        },
        AgentMessageCallerContext {
            caller_principal: "agent:fixture".into(),
            caller_agent_id: Some("fixture".into()),
            principal_kind: AgentMessagePrincipalKind::PeerAgent,
            route: "agent_message".into(),
            origin: MessageOrigin::System {
                subsystem: "agent_message".into(),
            },
            authority_class: AuthorityClass::OperatorInstruction,
            delivery_surface: MessageDeliverySurface::RuntimeSystem,
            admission_context: AdmissionContext::RuntimeOwned,
            current_turn_id: None,
            current_task_id: None,
            current_work_item_id: None,
            inherited_routing_context: None,
            routing_activation_id: None,
        },
    )
    .unwrap()
}

#[tokio::test]
async fn agent_delivery_authority_is_durable_and_legacy_envelopes_still_run() -> Result<()> {
    use crate::domain::execution_protocol::ExecutionTrust;
    use crate::runtime::tests::support::LifecycleHarness;

    for legacy in [false, true] {
        let harness = LifecycleHarness::new();
        let runtime = harness.runtime();
        let mut prepared = operator_context_agent_delivery("agent-authority-test");
        if legacy {
            prepared.record.message_authority_version = None;
            prepared.message.authority_class = AuthorityClass::OperatorInstruction;
        }
        let id = &prepared.message.id;
        let receipt = runtime
            .agent_message_delivery_service()
            .deliver(&prepared)
            .await?;
        assert_eq!(
            receipt.outcome,
            crate::types::AgentMessageDeliveryOutcome::Accepted
        );
        let stored = runtime
            .storage()
            .read_message_by_id(id)?
            .expect("durable message");
        let delivery = runtime
            .runtime_db()
            .agent_message_deliveries()
            .latest_for_message(id)?
            .expect("durable delivery");
        assert_eq!(
            delivery.caller.authority_class,
            AuthorityClass::OperatorInstruction
        );
        assert_eq!(delivery.message_authority_version.is_none(), legacy);
        assert_eq!(
            stored.authority_class,
            if legacy {
                AuthorityClass::OperatorInstruction
            } else {
                AuthorityClass::RuntimeInstruction
            }
        );
        assert!(delivery.authenticates_agent_message(&stored));
        let mut mismatched = stored.clone();
        mismatched.authority_class = if legacy {
            AuthorityClass::RuntimeInstruction
        } else {
            AuthorityClass::OperatorInstruction
        };
        assert!(!delivery.authenticates_agent_message(&mismatched));

        let RunLoopPoll::Message(scheduled) =
            SchedulerDecisionExecutor::new(runtime).poll().await?
        else {
            bail!("expected agent delivery to be scheduled");
        };
        assert_eq!(&scheduled.message.id, id);
        let execution = runtime
            .runtime_db()
            .transitions()
            .load_execution_protocol_state_if_initialized("default")?
            .expect("execution state");
        assert_eq!(
            execution.open_attempt().unwrap().provenance.trust,
            ExecutionTrust::RuntimeInstruction
        );
        assert_eq!(
            runtime
                .storage()
                .read_message_by_id(id)?
                .unwrap()
                .authority_class,
            stored.authority_class
        );
    }
    Ok(())
}

#[tokio::test]
async fn provider_parking_claims_the_selected_non_head_message() {
    use crate::runtime::tests::support::LifecycleHarness;

    let harness = LifecycleHarness::new();
    let runtime = harness.runtime();
    let parked = runtime.enqueue(operator_prompt("parked")).await.unwrap();
    let selected = runtime.enqueue(operator_prompt("selected")).await.unwrap();
    let executor = SchedulerDecisionExecutor::new(runtime);
    let mut claimed = None;
    // Context preparation can replan; retain the same bound as poll_inner.
    for _ in 0..super::super::ENQUEUE_AGENT_STATE_MAX_ATTEMPTS {
        // The resident envelope includes the committed message_seq.
        let mut candidate = {
            let guard = runtime.inner.agent.lock().await;
            QueueCandidate {
                message: guard
                    .queue
                    .peek_next_matching(|message| message.id == selected.id)
                    .cloned()
                    .expect("selected queued test message"),
                selection: None,
                prior_state: guard.state.clone(),
                wait_obligation: false,
                provider_parked: Default::default(),
            }
        };
        candidate.provider_parked.insert(parked.id.clone());
        match executor.prepare_message(candidate).await.unwrap() {
            PrepareMessageOutcome::Poll(RunLoopPoll::Message(message)) => {
                claimed = Some(message);
                break;
            }
            PrepareMessageOutcome::Replan => {}
            PrepareMessageOutcome::Poll(poll) => {
                panic!("selected non-head claim returned {}", poll.outcome_name());
            }
            PrepareMessageOutcome::ProviderParked(_) => {
                panic!("selected non-head message was unexpectedly provider parked");
            }
            PrepareMessageOutcome::DeferredUntilRunnable
            | PrepareMessageOutcome::ProjectionRecoveryHeld
            | PrepareMessageOutcome::WaitingReply => {
                panic!("selected non-head message was unexpectedly deferred");
            }
        }
    }
    let claimed = claimed.expect("the selected non-head message must be claimed");
    assert_eq!(claimed.message.id, selected.id);
    let guard = runtime.inner.agent.lock().await;
    assert_eq!(guard.queue.len(), 1);
    assert_eq!(guard.queue.peek().unwrap().id, parked.id);
    assert_eq!(guard.state.pending, 1);
    assert_eq!(
        runtime
            .runtime_db()
            .queue_entries()
            .latest(&selected.id)
            .unwrap()
            .unwrap()
            .status,
        QueueEntryStatus::Dequeued,
    );
}

#[tokio::test]
async fn provider_parking_successor_rejection_and_quarantine_dequeue_only_selected_source() {
    use crate::runtime::tests::support::LifecycleHarness;

    for reject in [true, false] {
        let harness = LifecycleHarness::new();
        let runtime = harness.runtime();
        let parked = runtime.enqueue(operator_prompt("parked")).await.unwrap();
        let successor = runtime.enqueue(operator_prompt("invalid")).await.unwrap();
        let mut candidate = queue_candidate(runtime).await;
        candidate.message = successor.clone();
        candidate.provider_parked.insert(parked.id.clone());
        let executor = SchedulerDecisionExecutor::new(runtime);
        if reject {
            executor
                .terminalize_rejected_queue_head(
                    &candidate,
                    &successor,
                    crate::domain::scheduler::SchedulerScenarioClass::ExplicitlyBoundOperatorInput,
                    "explicit_binding_work_item_missing",
                    &CanonicalClaimObservation::default(),
                )
                .await
                .unwrap();
        } else {
            for _ in 0..QUEUE_HEAD_NO_PROGRESS_MAX_ATTEMPTS {
                executor
                    .defer_or_quarantine_queue_head(
                        &candidate,
                        QueueHeadNoProgressCause::ReplanExhausted,
                    )
                    .await
                    .unwrap();
            }
        }
        let guard = runtime.inner.agent.lock().await;
        assert_eq!(guard.queue.len(), 1);
        assert_eq!(guard.queue.peek().unwrap().id, parked.id);
        assert_eq!(guard.state.pending, 1);
        assert_eq!(
            runtime
                .runtime_db()
                .queue_entries()
                .latest(&parked.id)
                .unwrap()
                .unwrap()
                .status,
            QueueEntryStatus::Queued,
        );
        assert_eq!(
            runtime
                .runtime_db()
                .queue_entries()
                .latest(&successor.id)
                .unwrap()
                .unwrap()
                .status,
            if reject {
                QueueEntryStatus::Dropped
            } else {
                QueueEntryStatus::Quarantined
            },
        );
    }
}

#[tokio::test]
async fn provider_parking_does_not_authorize_dequeue_after_selection_changes() {
    use crate::runtime::tests::support::LifecycleHarness;

    let harness = LifecycleHarness::new();
    let runtime = harness.runtime();
    let parked = runtime.enqueue(operator_prompt("parked")).await.unwrap();
    let successor = runtime.enqueue(operator_prompt("invalid")).await.unwrap();
    let mut candidate = queue_candidate(runtime).await;
    candidate.message = successor.clone();
    candidate.provider_parked.insert(parked.id);
    let mut interjection = operator_prompt("new interjection");
    interjection.priority = Priority::Interject;
    runtime.enqueue(interjection).await.unwrap();
    let executor = SchedulerDecisionExecutor::new(runtime);
    executor
        .terminalize_rejected_queue_head(
            &candidate,
            &successor,
            crate::domain::scheduler::SchedulerScenarioClass::ExplicitlyBoundOperatorInput,
            "explicit_binding_work_item_missing",
            &CanonicalClaimObservation::default(),
        )
        .await
        .unwrap();
    assert!(matches!(
        executor
            .defer_or_quarantine_queue_head(&candidate, QueueHeadNoProgressCause::ReplanExhausted)
            .await
            .unwrap(),
        RunLoopPoll::Idle,
    ));
    assert_eq!(runtime.inner.agent.lock().await.queue.len(), 3);
    assert_eq!(
        runtime
            .runtime_db()
            .queue_entries()
            .latest(&successor.id)
            .unwrap()
            .unwrap()
            .status,
        QueueEntryStatus::Queued,
    );
}

#[tokio::test(start_paused = true)]
async fn provider_parking_settled_recovery_successor_is_consumed_once() {
    use crate::runtime::{
        task_result_recovery::stale_source_tests::settled_recovery,
        tests::support::LifecycleHarness,
    };

    let harness = LifecycleHarness::new();
    let runtime = harness.runtime();
    let (_, recovery_id) = settled_recovery(&harness).await;
    let source = runtime
        .storage()
        .read_message_by_id(&recovery_id)
        .unwrap()
        .unwrap();
    let mut parked = operator_prompt("parked");
    parked.priority = Priority::Interject;
    let parked = runtime.enqueue(parked).await.unwrap();
    let executor = SchedulerDecisionExecutor::new(runtime);
    let mut candidate = queue_candidate(runtime).await;
    candidate.message = source.clone();
    candidate.provider_parked.insert(parked.id.clone());
    let guard = runtime.inner.agent.lock().await;
    let (selected, obligation) = executor
        .select_runtime_queue_message_from_queue(
            &guard.queue,
            &Default::default(),
            &candidate.provider_parked,
            None,
        )
        .unwrap();
    assert_eq!(selected.unwrap().id, recovery_id);
    candidate.wait_obligation = obligation;
    drop(guard);
    assert!(matches!(
        executor
            .consume_settled_recovery_source(&candidate, &source)
            .await
            .unwrap(),
        PrepareMessageOutcome::Poll(RunLoopPoll::Idle),
    ));
    let guard = runtime.inner.agent.lock().await;
    assert_eq!(guard.queue.len(), 1);
    assert_eq!(guard.queue.peek().unwrap().id, parked.id);
    assert_eq!(guard.state.pending, 1);
    assert_eq!(
        runtime
            .runtime_db()
            .queue_entries()
            .latest(&recovery_id)
            .unwrap()
            .unwrap()
            .status,
        QueueEntryStatus::Processed,
    );
}

#[test]
fn queue_head_no_progress_causes_have_total_diagnostic_mapping() {
    use crate::domain::scheduler::SchedulerScenarioClass;

    let cases = [
        (
            QueueHeadNoProgressCause::RetainedAuthority {
                scenario_class: SchedulerScenarioClass::ExplicitlyBoundOperatorInput,
                reason: "explicit_binding_work_item_missing",
            },
            Some(SchedulerScenarioClass::ExplicitlyBoundOperatorInput),
            "explicit_binding_work_item_missing",
        ),
        (
            QueueHeadNoProgressCause::HardBlocker(CanonicalClaimHardBlocker {
                scenario_class: SchedulerScenarioClass::ExactWaitResume,
                blocker_code: "canonical_activation_scenario_unresolved",
            }),
            Some(SchedulerScenarioClass::ExactWaitResume),
            "canonical_activation_scenario_unresolved",
        ),
        (
            QueueHeadNoProgressCause::ReplanExhausted,
            None,
            "canonical_claim_replan_exhausted",
        ),
    ];

    for (cause, scenario_class, reason) in cases {
        assert_eq!(cause.scenario_class(), scenario_class);
        assert_eq!(cause.reason(), reason);
    }
}

#[tokio::test]
async fn queued_legacy_cross_agent_delivery_isolated_before_target_turn() {
    use crate::{
        runtime::tests::support::{context_config, CountingProvider},
        types::{AgentMessageCallerContext, AgentMessagePrincipalKind, AgentMessageSendRequest},
    };
    use tempfile::tempdir;

    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(CountingProvider {
            calls: Mutex::new(0),
            reply: "unused",
        }),
        "default".into(),
        context_config(),
    )
    .unwrap();
    // This foreign Work must really exist: a missing ID used to hide the
    // scheduler's attempt to adopt a raw caller hint into the target scope.
    let mut foreign_work =
        WorkItemRecord::new("caller-agent", "foreign caller Work", WorkItemState::Open);
    foreign_work.id = "work-caller".into();
    assert!(runtime
        .inner
        .runtime_db
        .work_items()
        .insert_new(&foreign_work)
        .unwrap());
    let caller = AgentMessageCallerContext {
        caller_principal: "runtime:agent-invocation".into(),
        caller_agent_id: Some("caller-agent".into()),
        principal_kind: AgentMessagePrincipalKind::RuntimeCapability,
        route: "agent_invocation".into(),
        origin: MessageOrigin::Task {
            task_id: "task-caller".into(),
        },
        authority_class: AuthorityClass::RuntimeInstruction,
        delivery_surface: MessageDeliverySurface::RuntimeSystem,
        admission_context: AdmissionContext::RuntimeOwned,
        current_turn_id: Some("turn-caller".into()),
        current_task_id: Some("task-caller".into()),
        current_work_item_id: Some("work-caller".into()),
        inherited_routing_context: None,
        routing_activation_id: None,
    };
    let mut prepared = AgentMessageDeliveryService::prepare(
        AgentMessageSendRequest {
            target_agent_id: "default".into(),
            content: MessageBody::Text {
                text: "legacy queued invocation".into(),
            },
            client_idempotency_key: "legacy-cross-agent-bindings".into(),
            correlation_id: None,
            causation_id: None,
            requested_priority: None,
            forward: false,
            reply_context_id: None,
        },
        caller.clone(),
    )
    .unwrap();
    prepared.message.turn_id.clone_from(&caller.current_turn_id);
    prepared.message.task_id.clone_from(&caller.current_task_id);
    prepared
        .message
        .work_item_id
        .clone_from(&caller.current_work_item_id);
    runtime
        .agent_message_delivery_service()
        .deliver(&prepared)
        .await
        .unwrap();
    let message_id = prepared.message.id.clone();
    drop(runtime);

    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(CountingProvider {
            calls: Mutex::new(0),
            reply: "unused",
        }),
        "default".into(),
        context_config(),
    )
    .unwrap();
    crate::runtime::tests::support::isolate_test_user_home(&runtime);
    let RunLoopPoll::Message(scheduled) = SchedulerDecisionExecutor::new(&runtime)
        .poll()
        .await
        .unwrap()
    else {
        panic!("legacy queued delivery should remain executable");
    };
    assert_eq!(scheduled.message.turn_id, None);
    assert_eq!(scheduled.message.task_id, None);
    assert_eq!(scheduled.message.work_item_id, None);
    let stored = runtime
        .inner
        .storage
        .read_message_by_id(&message_id)
        .unwrap()
        .expect("claimed message remains durable");
    assert_eq!(stored.turn_id.as_deref(), Some("turn-caller"));
    assert_eq!(stored.task_id.as_deref(), Some("task-caller"));
    assert_eq!(stored.work_item_id.as_deref(), Some("work-caller"));
    let execution = runtime
        .inner
        .runtime_db
        .transitions()
        .load_execution_protocol_state_if_initialized("default")
        .unwrap()
        .unwrap();
    let attempt = execution.open_attempt().unwrap();
    assert_ne!(attempt.binding.work_item_id(), Some("work-caller"));
    crate::runtime::input_consumption::projection::validate_projection(
        &stored,
        attempt.input_projection.as_ref().unwrap(),
    )
    .unwrap();
    let delivery = runtime
        .inner
        .runtime_db
        .agent_message_deliveries()
        .latest_for_message(&message_id)
        .unwrap()
        .expect("delivery provenance remains durable");
    assert_eq!(delivery.caller, caller);
    assert_eq!(
        runtime
            .inner
            .runtime_db
            .work_items()
            .latest(&foreign_work.id)
            .unwrap(),
        Some(foreign_work.clone()),
    );
    let mutation = runtime.begin_mutation().await.unwrap();
    let work = mutation
        .capture_work(&super::super::work_reads::live_work_request())
        .unwrap();
    assert!(work
        .live_work_items()
        .unwrap()
        .iter()
        .all(|item| item.id != foreign_work.id));
    drop(mutation);

    runtime
        .begin_interactive_turn(Some(&scheduled.message), None, None)
        .await
        .unwrap();
    assert_ne!(
        runtime
            .agent_state()
            .await
            .unwrap()
            .current_turn_id
            .as_deref(),
        Some("turn-caller")
    );
}

#[tokio::test]
async fn unproven_task_result_protocol_dead_letters_only_the_selected_source() -> Result<()> {
    use crate::domain::execution_protocol::WorkItemExecutionState;
    use crate::runtime::tests::publish_waiting_work_execution;

    let dir = tempdir()?;
    let workspace = tempdir()?;
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(crate::provider::StubProvider::new("unused")),
        "default".into(),
        context_config(),
    )?;
    let waiter = runtime
        .create_work_item("independent waiter".into(), None, None, Vec::new())
        .await?;
    let registration = runtime
        .register_wait_for(
            "default",
            Some(waiter.id.clone()),
            crate::runtime::WaitForWakeKind::External,
            Some("independent-signal".into()),
            "wait for unrelated ingress".into(),
            None,
        )
        .await?;
    let wait_id = registration.condition.id;
    let waiter = runtime.latest_work_item(&waiter.id).await?.unwrap();
    publish_waiting_work_execution(&runtime, &waiter, &wait_id).await;
    let mut orphan = MessageEnvelope::new(
        "default",
        MessageKind::TaskResult,
        MessageOrigin::Task {
            task_id: "missing-task".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "must not be dispatched".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::TaskRejoin,
        AdmissionContext::RuntimeOwned,
    );
    orphan.task_id = Some("missing-task".into());
    let orphan = runtime.enqueue(orphan).await?;
    let tail = runtime.enqueue(operator_prompt("valid tail")).await?;

    let poll = SchedulerDecisionExecutor::new(&runtime).poll().await?;
    let RunLoopPoll::Message(scheduled) = poll else {
        panic!("valid tail should be admitted after dead-lettering the orphan");
    };
    assert_eq!(scheduled.message.id, tail.id);
    let db = runtime.runtime_db();
    assert_eq!(
        db.queue_entries().latest(&orphan.id)?.unwrap().status,
        QueueEntryStatus::Quarantined
    );
    let page = db
        .queue_dispositions("default", &Default::default())?
        .unwrap();
    assert_eq!(page.entries.len(), 1);
    assert_eq!(page.entries[0].decision.message_id, orphan.id);
    assert_eq!(
        page.entries[0].decision.reason_code,
        holon_domain::QueueDispositionReason::RequiredProtocolUnproven
    );
    assert_eq!(
        page.entries[0].decision.original_kind,
        Some(MessageKind::TaskResult)
    );
    assert!(db
        .task_result_settlements()
        .latest_for_message(&orphan.id)?
        .is_none());
    let wait = db
        .wait_conditions()
        .latest_for_agent("default")?
        .into_iter()
        .find(|wait| wait.id == wait_id)
        .unwrap();
    assert_eq!(wait.status, crate::types::WaitConditionStatus::Active);
    let protocol = db
        .transitions()
        .load_execution_protocol_state_if_initialized("default")?
        .unwrap();
    assert!(matches!(
        &protocol.work_items[&waiter.id].state,
        WorkItemExecutionState::Waiting { wait, .. } if wait.wait_id == wait_id
    ));
    Ok(())
}

#[tokio::test]
async fn queue_head_no_progress_matrix_quarantines_across_restart_and_advances_valid_next() {
    use crate::runtime::tests::support::{context_config, CountingProvider};
    use tempfile::tempdir;

    for reason in [
        "explicit_binding_work_item_missing",
        "canonical_activation_scenario_unresolved",
        "canonical_claim_replan_exhausted",
        "interrupted_replay_source_invalid",
        "mandatory_tool_execution_evidence_missing",
    ] {
        let dir = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        let runtime = RuntimeHandle::new(
            "default",
            dir.path().to_path_buf(),
            workspace.path().to_path_buf(),
            "http://127.0.0.1:7878".into(),
            Arc::new(CountingProvider {
                calls: Mutex::new(0),
                reply: "unused",
            }),
            "default".into(),
            context_config(),
        )
        .unwrap();
        let blocked = runtime
            .enqueue(operator_prompt(format!("blocked by {reason}")))
            .await
            .unwrap();
        let valid = runtime
            .enqueue(operator_prompt(format!("valid after {reason}")))
            .await
            .unwrap();
        let candidate = queue_candidate(&runtime).await;
        assert_eq!(candidate.message.id, blocked.id);
        assert!(matches!(
            SchedulerDecisionExecutor::new(&runtime)
                .defer_or_quarantine_queue_head(&candidate, no_progress_cause(reason))
                .await
                .unwrap(),
            RunLoopPoll::AuthorityBlocked
        ));
        drop(runtime);

        let reopened = RuntimeHandle::new(
            "default",
            dir.path().to_path_buf(),
            workspace.path().to_path_buf(),
            "http://127.0.0.1:7878".into(),
            Arc::new(CountingProvider {
                calls: Mutex::new(0),
                reply: "unused",
            }),
            "default".into(),
            context_config(),
        )
        .unwrap();
        crate::runtime::tests::support::isolate_test_user_home(&reopened);
        let candidate = queue_candidate(&reopened).await;
        assert!(matches!(
            SchedulerDecisionExecutor::new(&reopened)
                .defer_or_quarantine_queue_head(&candidate, no_progress_cause(reason))
                .await
                .unwrap(),
            RunLoopPoll::AuthorityBlocked
        ));
        assert!(matches!(
            SchedulerDecisionExecutor::new(&reopened)
                .defer_or_quarantine_queue_head(&candidate, no_progress_cause(reason))
                .await
                .unwrap(),
            RunLoopPoll::Idle
        ));
        assert_eq!(
            reopened
                .inner
                .runtime_db
                .queue_entries()
                .latest(&blocked.id)
                .unwrap()
                .map(|entry| entry.status),
            Some(QueueEntryStatus::Quarantined),
            "cause {reason}"
        );

        let poll = SchedulerDecisionExecutor::new(&reopened)
            .poll()
            .await
            .unwrap();
        let RunLoopPoll::Message(scheduled) = poll else {
            panic!("valid input should advance after quarantining {reason}");
        };
        assert_eq!(scheduled.message.id, valid.id, "cause {reason}");
        assert!(reopened
            .storage()
            .read_recent_events(usize::MAX)
            .unwrap()
            .iter()
            .any(|event| {
                event.kind == "scheduler_queue_head_quarantined"
                    && event.data["message_id"] == blocked.id
                    && event.data["reason"] == reason
                    && event.data["attempt"] == QUEUE_HEAD_NO_PROGRESS_MAX_ATTEMPTS
            }));
    }
}

fn bootstrap_state(status: AgentStatus) -> AgentState {
    let mut state = AgentState::new("default");
    state.status = status;
    state
}

fn bootstrap_pending_wake_hint() -> crate::types::PendingWakeHint {
    crate::types::PendingWakeHint {
        reason: "external".into(),
        description: None,
        source: None,
        scope: None,
        external_trigger_id: None,
        resource: None,
        body: None,
        content_type: None,
        correlation_id: None,
        causation_id: None,
        created_at: chrono::Utc::now(),
    }
}

#[test]
fn bootstrap_recovery_table_matches_hand_computed_transitions() {
    // (case, status, current_run_id, pending_wake_hint, queued_messages,
    //  applied, expected_status, expected_current_run_id)
    let cases = [
        (
            "queued_messages_become_runnable_idle",
            AgentStatus::Asleep,
            None,
            false,
            1,
            true,
            AgentStatus::AwakeIdle,
            None,
        ),
        (
            "without_runnable_facts_becomes_idle",
            AgentStatus::Booting,
            None,
            false,
            0,
            true,
            AgentStatus::AwakeIdle,
            None,
        ),
        (
            "preserves_stopped_gate",
            AgentStatus::Stopped,
            Some("run-1"),
            false,
            1,
            false,
            AgentStatus::Stopped,
            Some("run-1"),
        ),
        (
            "clears_non_durable_current_run",
            AgentStatus::AwakeRunning,
            Some("run-1"),
            false,
            0,
            true,
            AgentStatus::AwakeIdle,
            None,
        ),
        (
            "pending_wake_hint_becomes_idle",
            AgentStatus::Asleep,
            None,
            true,
            0,
            true,
            AgentStatus::AwakeIdle,
            None,
        ),
        (
            "awaiting_task_transitions_to_idle",
            AgentStatus::AwaitingTask,
            Some("run-task"),
            false,
            0,
            true,
            AgentStatus::AwakeIdle,
            None,
        ),
        (
            "already_idle_clears_run_id",
            AgentStatus::AwakeIdle,
            Some("stale-run"),
            false,
            0,
            true,
            AgentStatus::AwakeIdle,
            None,
        ),
        (
            "no_change_when_already_idle_without_pending",
            AgentStatus::AwakeIdle,
            None,
            false,
            0,
            false,
            AgentStatus::AwakeIdle,
            None,
        ),
    ];
    for (case, status, run_id, wake_hint, queued, applied, expected_status, expected_run_id) in
        cases
    {
        let mut state = bootstrap_state(status);
        state.current_run_id = run_id.map(str::to_owned);
        if wake_hint {
            state.pending_wake_hint = Some(bootstrap_pending_wake_hint());
        }
        let changed = apply_bootstrap_recovered_projection(
            &mut state,
            BootstrapRecoveryFacts {
                queued_messages: queued,
            },
        );
        assert_eq!(changed, applied, "case={case}");
        assert_eq!(state.status, expected_status, "case={case}");
        assert_eq!(
            state.current_run_id.as_deref(),
            expected_run_id,
            "case={case}"
        );
    }
}

#[tokio::test]
async fn idle_recheck_preserves_unowned_explicit_deadline() {
    use crate::runtime::tests::support::LifecycleHarness;

    let harness = LifecycleHarness::new();
    let runtime = harness.runtime();
    let executor = SchedulerDecisionExecutor::new(runtime);
    let waiting = WaitingReplyQueue::default();
    let explicit = chrono::Utc::now() + chrono::Duration::hours(2);
    {
        let mut guard = runtime.begin_mutation().await.unwrap();
        guard.state.status = AgentStatus::Asleep;
        guard.state.sleeping_until = Some(explicit);
        guard.persist_state(&runtime.inner.storage).await.unwrap();
    }
    let mut idle_recheck = None;
    // A fresh idle loop cannot extend or drop an explicit sleep deadline.
    let transition = executor
        .publish_idle_recheck(
            Some(explicit + chrono::Duration::hours(1)),
            &waiting,
            &mut idle_recheck,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(transition.state.sleeping_until, Some(explicit));
    assert!(idle_recheck.is_none(), "must not adopt an unowned deadline");
    let transition = executor
        .publish_idle_recheck(None, &waiting, &mut idle_recheck)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(transition.state.sleeping_until, Some(explicit));
    assert!(idle_recheck.is_none());
}

#[tokio::test]
async fn idle_recheck_replaces_and_cancels_only_its_own_publication() {
    use crate::runtime::tests::support::LifecycleHarness;

    let harness = LifecycleHarness::new();
    let runtime = harness.runtime();
    let executor = SchedulerDecisionExecutor::new(runtime);
    let waiting = WaitingReplyQueue::default();
    let first = chrono::Utc::now() + chrono::Duration::minutes(5);
    let second = first + chrono::Duration::minutes(5);
    let mut idle_recheck = None;
    let transition = executor
        .publish_idle_recheck(Some(first), &waiting, &mut idle_recheck)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(transition.state.sleeping_until, Some(first));
    assert!(idle_recheck.is_some());
    let transition = executor
        .publish_idle_recheck(Some(second), &waiting, &mut idle_recheck)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(transition.state.sleeping_until, Some(second));
    // Owning the token also means the loop can retire its own recheck.
    let transition = executor
        .publish_idle_recheck(None, &waiting, &mut idle_recheck)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(transition.state.sleeping_until, None);
    assert!(idle_recheck.is_none());

    executor
        .publish_idle_recheck(Some(first), &waiting, &mut idle_recheck)
        .await
        .unwrap()
        .unwrap();
    executor
        .transition_to_sleep(Some(first), SleepTransitionBoundary::LifecycleSleep)
        .await
        .unwrap()
        .unwrap();
    let transition = executor
        .publish_idle_recheck(None, &waiting, &mut idle_recheck)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(transition.state.sleeping_until, Some(first));
    assert!(idle_recheck.is_none());
}

#[tokio::test]
async fn source_invalid_rejection_replans_if_sources_arrive_before_terminalization() -> Result<()> {
    source_invalid_rejection_race_fixture().await
}

fn source_invalid_rejection_race_fixture(
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send>> {
    Box::pin(async move {
        use crate::domain::execution_protocol::*;
        use crate::runtime_db::{
            evidence::{append_message_tx, upsert_agent_state_tx},
            input_evidence_snapshot::{
                register_committed_input_evidence_tx, CanonicalInputEvidence as Fact,
            },
            repositories::{committed_turn_record_tx, upsert_turn_record_tx},
            transitions::{
                execution_protocol_repository, AgentStateMutation, PostCommitEffects,
                TransitionCommit,
            },
        };
        let home = tempdir()?;
        let workspace = tempdir()?;
        let runtime = RuntimeHandle::new(
            "default",
            home.path().into(),
            workspace.path().to_path_buf(),
            "http://127.0.0.1:7878".into(),
            Arc::new(crate::provider::StubProvider::new("unused")),
            "default".into(),
            context_config(),
        )?;
        let mut incoming = MessageEnvelope::new(
            "default",
            MessageKind::InternalFollowup,
            MessageOrigin::System {
                subsystem: "model_lineage_recovery".into(),
            },
            AuthorityClass::RuntimeInstruction,
            Priority::Next,
            MessageBody::Text {
                text: "recover".into(),
            },
        )
        .with_admission(
            MessageDeliverySurface::RuntimeSystem,
            AdmissionContext::RuntimeOwned,
        );
        incoming.causation_id = Some("race-source".into());
        incoming
            .source_refs
            .insert("source_message_id".into(), "race-source".into());
        incoming
            .source_refs
            .insert("source_turn_id".into(), "race-turn".into());
        incoming.metadata = Some(serde_json::json!({"provider_recovery": {
        "fallback_model_ref":"anthropic/claude-sonnet-4-6", "source_message_id":"race-source",
        "source_turn_id":"race-turn", "source_terminal_kind":"deferred_to_fallback", "source_round":1 }}));
        let incoming = runtime.enqueue(incoming).await?;
        let executor = SchedulerDecisionExecutor::new(&runtime);
        let candidate = QueueCandidate {
            provider_parked: std::collections::BTreeSet::new(),
            message: incoming.clone(),
            selection: None,
            prior_state: runtime.agent_state().await?,
            wait_obligation: false,
        };
        {
            let original = runtime.begin_mutation().await?;
            let captured = original.capture_scoped_input_roots_read(
                "test.scheduler_executor.provider_recovery",
                executor.planner_preparation_roots(&incoming)?,
                std::collections::BTreeSet::from([incoming.id.clone()]),
                true,
                None,
                None,
            )?;
            assert!(
                crate::runtime::provider_recovery::invalid_source_reason_from_captured(
                    &captured, &incoming
                )?
                .is_some()
            );
        }
        // This writer wins the reservation after the first reject plan, before
        // terminalization reacquires it. All facts qualify in its original TX.
        let mut mutation = runtime.begin_mutation().await?;
        let before = mutation.state.clone();
        mutation
            .commit_transition(crate::ids::audit_event_id(), |scope| {
                runtime.inner.runtime_db.transaction(|tx| {
                    let mut source = operator_prompt("previous provider input");
                    source.id = "race-source".into();
                    source.turn_id = Some("race-turn".into());
                    let source = append_message_tx(tx, &source)?.0;
                    let now = runtime.now();
                    let mut turn = crate::types::TurnRecord::new(
                        "default",
                        "race-turn",
                        before.turn_index + 1,
                    );
                    turn.owner = Some(crate::types::TurnOwner::AgentLifecycle {
                        agent_id: "default".into(),
                    });
                    turn.trigger = Some(crate::types::TurnTriggerSummary::from_message(&source));
                    turn.input_message_ids = vec![source.id.clone()];
                    turn.terminal = Some(crate::types::TurnTerminalSummary {
                        kind: crate::types::TurnTerminalKind::DeferredToFallback,
                        reason: None,
                        no_brief_reason: None,
                        completed_at: now,
                        duration_ms: 1,
                    });
                    upsert_turn_record_tx(tx, &turn)?;
                    let turn = committed_turn_record_tx(tx, "default", "race-turn")?.record;
                    let attempt = ExecutionAttempt {
                        input_projection: None,
                        attempt_id: "race-attempt".into(),
                        agent_id: "default".into(),
                        source_message_id: Some(source.id.clone()),
                        source: ExecutionSource {
                            identity: ExecutionSourceIdentity::QueueMessage {
                                message_id: source.id.clone(),
                            },
                            generation: source.message_seq.unwrap(),
                        },
                        binding: ExecutionBinding::AgentLifecycle {
                            agent_id: "default".into(),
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
                            agent_control_revision: 1,
                            host_registry_revision: 1,
                        },
                        state: ExecutionAttemptState::Interrupted,
                        run_id: None,
                        turn_id: Some(turn.turn_id.clone()),
                        recovery_of_attempt_id: None,
                        terminal_outcome_id: Some("race-outcome".into()),
                        admitted_at: now.to_rfc3339(),
                        terminal_at: Some(now.to_rfc3339()),
                    };
                    let outcome = ExecutionOutcomeRecord {
                        outcome_id: "race-outcome".into(),
                        attempt_id: attempt.attempt_id.clone(),
                        outcome: ExecutionOutcome::Conversation(ConversationOutcome::Interrupted {
                            reason: "provider failed".into(),
                        }),
                        created_at: now.to_rfc3339(),
                    };
                    let previous =
                        execution_protocol_repository::load_state_unchecked_tx(tx, "default")?;
                    let mut execution = previous.clone();
                    execution
                        .attempts
                        .insert(attempt.attempt_id.clone(), attempt.clone());
                    execution
                        .outcomes
                        .insert(outcome.outcome_id.clone(), outcome.clone());
                    execution_protocol_repository::persist_repaired_state_tx(
                        tx, &previous, &execution,
                    )?;
                    let execution = execution_protocol_repository::load_state_tx(tx, "default")?;
                    let mut state = before.clone();
                    state.turn_index = turn.turn_index;
                    upsert_agent_state_tx(tx, &state)?;
                    let input_evidence_delta = register_committed_input_evidence_tx(
                        tx,
                        scope,
                        &[
                            Fact::Message(source.clone()),
                            Fact::Turn(turn.clone()),
                            Fact::Attempt(attempt),
                            Fact::Outcome(outcome),
                        ],
                    )?;
                    Ok(TransitionCommit {
                        applied: true,
                        effects: Box::new(PostCommitEffects {
                            agent_state: Some(AgentStateMutation {
                                expected: Some(Box::new(before.clone())),
                                record: Box::new(state),
                            }),
                            messages: vec![source],
                            turns: vec![turn],
                            execution_protocol: Some(execution),
                            input_evidence_delta,
                            ..Default::default()
                        }),
                        ..Default::default()
                    })
                })
            })
            .await?;
        drop(mutation);
        assert!(
            !executor
                .terminalize_rejected_queue_head(
                    &candidate,
                    &incoming,
                    crate::domain::scheduler::SchedulerScenarioClass::Delivery,
                    "canonical_provider_recovery_source_invalid",
                    &CanonicalClaimObservation::default(),
                )
                .await?
        );
        assert_eq!(
            runtime
                .inner
                .runtime_db
                .queue_entries()
                .latest(&incoming.id)?
                .unwrap()
                .status,
            QueueEntryStatus::Queued
        );
        assert!(!runtime
            .storage()
            .read_recent_events(usize::MAX)?
            .iter()
            .any(|event| event.kind == "scheduler_authority_input_rejected"
                && event.data["message_id"] == incoming.id));
        Ok(())
    })
}

#[tokio::test]
async fn bootstrap_recovered_waits_for_concurrent_committing_mutation() -> Result<()> {
    use crate::runtime::http_test_support::queue_mutation_witness;
    use crate::runtime::mutation_owner::{
        MutationOwner, MutationReservation, WitnessUnknownResolution,
    };
    use crate::runtime::resident_input_evidence::InputEvidenceScope;
    use crate::runtime::tests::support::LifecycleHarness;

    let harness = LifecycleHarness::new();
    let runtime = harness.runtime().clone();
    let owner = runtime.inner.mutation_owner.clone();
    let scope = InputEvidenceScope {
        agent_id: owner.agent_id().to_owned(),
        identity_incarnation: runtime.inner.identity_incarnation,
    };
    let witness = queue_mutation_witness("concurrent-commit-bootstrap", scope, runtime.now())?;
    let mut reservations = MutationOwner::reserve_all(vec![owner]).await?;
    let key = MutationReservation::begin_all_with_witness(
        &mut reservations,
        "concurrent-commit-bootstrap".into(),
        witness.clone(),
    )?
    .remove(0);

    let releaser = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(60)).await;
        witness.finish_original_attempt();
        let resolution =
            MutationReservation::resolve_input_unknown(&mut reservations, &key, &witness, None)
                .expect("resolve uncommitted witness");
        assert_eq!(resolution, WitnessUnknownResolution::NotCommitted);
        drop(reservations);
    });

    let recovered = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        SchedulerDecisionExecutor::new(&runtime).bootstrap_recovered(),
    )
    .await
    .expect("bootstrap_recovered timed out")?;
    releaser.await?;
    assert_eq!(recovered.id, "default");
    assert!(recovered.last_runtime_failure.is_none());
    Ok(())
}

#[tokio::test]
async fn bootstrap_recovered_times_out_while_concurrent_committing_mutation_holds_reservation(
) -> Result<()> {
    use crate::runtime::http_test_support::queue_mutation_witness;
    use crate::runtime::mutation_owner::{
        MutationOwner, MutationOwnerError, MutationReservation, WitnessUnknownResolution,
    };
    use crate::runtime::resident_input_evidence::InputEvidenceScope;
    use crate::runtime::tests::support::LifecycleHarness;

    let harness = LifecycleHarness::new();
    let runtime = harness.runtime().clone();
    runtime
        .set_bootstrap_reconcile_wait_timeout_for_test(Some(std::time::Duration::from_millis(80)));
    let owner = runtime.inner.mutation_owner.clone();
    let scope = InputEvidenceScope {
        agent_id: owner.agent_id().to_owned(),
        identity_incarnation: runtime.inner.identity_incarnation,
    };
    let witness = queue_mutation_witness("held-commit-bootstrap-timeout", scope, runtime.now())?;
    let mut reservations = MutationOwner::reserve_all(vec![owner]).await?;
    let key = MutationReservation::begin_all_with_witness(
        &mut reservations,
        "held-commit-bootstrap-timeout".into(),
        witness.clone(),
    )?
    .remove(0);

    // Keep holding the reservation continuously while bootstrap_recovered waits.
    let started = std::time::Instant::now();
    let bootstrap_error = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        SchedulerDecisionExecutor::new(&runtime).bootstrap_recovered(),
    )
    .await
    .expect("bootstrap_recovered must respect the 80ms deadline while reservation is held")
    .expect_err("held committing reservation must time out bootstrap_recovered");
    assert!(
        started.elapsed() >= std::time::Duration::from_millis(60),
        "expected bounded wait before timing out, elapsed={:?}",
        started.elapsed()
    );
    assert!(
        matches!(
            bootstrap_error.downcast_ref::<MutationOwnerError>(),
            Some(MutationOwnerError::NeedsReconcile(pending)) if pending == &key
        ),
        "expected NeedsReconcile({key:?}), got: {bootstrap_error:#}"
    );

    // Direct `begin_mutation_until` must also respect the shared deadline while
    // the reservation remains held (covering the post-capture queueing window).
    let begin_deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(80);
    let begin_started = std::time::Instant::now();
    let begin_error = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        runtime.begin_mutation_until(begin_deadline),
    )
    .await
    .expect("begin_mutation_until must respect deadline while reservation is held")
    .map(|_| ())
    .expect_err("held committing reservation must time out begin_mutation_until");
    assert!(
        begin_started.elapsed() >= std::time::Duration::from_millis(60),
        "expected bounded wait on begin_mutation_until, elapsed={:?}",
        begin_started.elapsed()
    );
    assert!(
        matches!(
            begin_error.downcast_ref::<MutationOwnerError>(),
            Some(MutationOwnerError::NeedsReconcile(pending)) if pending == &key
        ),
        "expected NeedsReconcile({key:?}) from begin_mutation_until, got: {begin_error:#}"
    );

    // Release the held reservation cleanly after timeout verification.
    witness.finish_original_attempt();
    let resolution =
        MutationReservation::resolve_input_unknown(&mut reservations, &key, &witness, None)?;
    assert_eq!(resolution, WitnessUnknownResolution::NotCommitted);
    drop(reservations);

    // Once released, bootstrap_recovered completes cleanly.
    let recovered = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        SchedulerDecisionExecutor::new(&runtime).bootstrap_recovered(),
    )
    .await
    .expect("bootstrap_recovered after release timed out")?;
    assert_eq!(recovered.id, "default");
    Ok(())
}
