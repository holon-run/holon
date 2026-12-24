use super::*;
use crate::{
    domain::execution_protocol::{
        self, AdmitExecution, AdmittedFences, ExecutionBinding, ExecutionOrigin, ExecutionPriority,
        ExecutionProvenance, ExecutionSource, ExecutionTrust, InterruptExecution,
    },
    runtime_db::context_inputs::ContextDurableRead,
    types::{
        AdmissionContext, AgentIdentityRecord, AgentKind, AgentOwnership, AgentProfilePreset,
        AgentVisibility, AuthorityClass, MessageBody, MessageDeliverySurface, MessageKind,
        MessageOrigin, Priority, TurnOwner, TurnTerminalSummary, TurnTriggerSummary,
    },
};

#[test]
fn captured_context_ignores_non_recovery_without_execution_preparation() {
    use crate::runtime::resident_input_evidence::{CapturedInputEvidence, InputEvidenceScope};
    let inputs = CapturedInputEvidence {
        query: None,
        selected_completion_brief_ids: Default::default(),
        completion_source_observations: Default::default(),
        recovery_source_absences: Default::default(),
        execution: Default::default(),
        scope: InputEvidenceScope {
            agent_id: "different-agent".into(),
            identity_incarnation: 1,
        },
        budget: None,
        windows: Vec::new(),
        records: Vec::new(),
        unavailable: Default::default(),
        turn_transcript_keys: Default::default(),
        message_turn_keys: Default::default(),
    };
    let message = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "ordinary input".into(),
        },
    );
    assert!(resolve_for_context_from_captured(&inputs, &message)
        .unwrap()
        .is_none());
}

#[test]
fn unstamped_provider_hop_retains_predecessor_but_an_ordinary_root_cannot() {
    let mut message = MessageEnvelope::new(
        "default",
        MessageKind::InternalFollowup,
        MessageOrigin::System {
            subsystem: "model_lineage_recovery".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Next,
        MessageBody::Text {
            text: "second provider hop".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::RuntimeSystem,
        AdmissionContext::RuntimeOwned,
    );
    let turn = TurnRecord::new("default", "failed-provider-turn", 1);
    let state = ExecutionProtocolState::empty("default");
    let mut attempt = ExecutionAttempt {
        input_projection: None,
        attempt_id: "provider-hop".into(),
        agent_id: "default".into(),
        source_message_id: Some(message.id.clone()),
        source: ExecutionSource {
            identity: ExecutionSourceIdentity::RuntimeRecovery {
                recovery_id: message.id.clone(),
            },
            generation: 1,
        },
        binding: ExecutionBinding::AgentLifecycle {
            agent_id: "default".into(),
        },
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
        state: ExecutionAttemptState::Interrupted,
        run_id: None,
        turn_id: None,
        recovery_of_attempt_id: Some("real-predecessor".into()),
        terminal_outcome_id: Some("provider-failure".into()),
        admitted_at: chrono::Utc::now().to_rfc3339(),
        terminal_at: None,
    };
    let resolve = |message: &MessageEnvelope, attempt: &ExecutionAttempt| {
        initial_source_attempt(
            message,
            message.turn_id.as_deref(),
            &turn,
            attempt,
            RecoveryExecutionLookup::Protocol(&state),
            &mut |_| panic!("an unreplayed input must not read a replay Turn"),
        )
        .unwrap()
        .map(|initial| initial.attempt_id.clone())
    };
    assert_eq!(
        resolve(&message, &attempt),
        Some(attempt.attempt_id.clone())
    );
    attempt.source.identity = ExecutionSourceIdentity::RuntimeRecovery {
        recovery_id: "different-message".into(),
    };
    assert_eq!(resolve(&message, &attempt), None);
    attempt.source.identity = ExecutionSourceIdentity::RuntimeRecovery {
        recovery_id: message.id.clone(),
    };
    message.admission_context = None;
    assert_eq!(resolve(&message, &attempt), None);
    attempt.source.identity = ExecutionSourceIdentity::QueueMessage {
        message_id: message.id.clone(),
    };
    assert_eq!(resolve(&message, &attempt), None);
    attempt.recovery_of_attempt_id = None;
    assert_eq!(
        resolve(&message, &attempt),
        Some(attempt.attempt_id.clone())
    );
}

#[test]
fn assigned_turn_still_validates_claim_only_provider_replay() {
    let message = MessageEnvelope::new(
        "default",
        MessageKind::InternalFollowup,
        MessageOrigin::System {
            subsystem: "model_lineage_recovery".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Next,
        MessageBody::Text {
            text: "continue fallback".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::RuntimeSystem,
        AdmissionContext::RuntimeOwned,
    );
    let prior = ExecutionAttempt {
        input_projection: None,
        attempt_id: "interrupted-claim".into(),
        agent_id: message.agent_id.clone(),
        source_message_id: Some(message.id.clone()),
        source: ExecutionSource {
            identity: ExecutionSourceIdentity::RuntimeRecovery {
                recovery_id: message.id.clone(),
            },
            generation: 11,
        },
        binding: ExecutionBinding::AgentLifecycle {
            agent_id: message.agent_id.clone(),
        },
        provenance: ExecutionProvenance {
            origin: ExecutionOrigin::RuntimeRecovery,
            trust: ExecutionTrust::RuntimeInstruction,
            priority: ExecutionPriority::Next,
            correlation_id: None,
            causation_id: None,
        },
        admitted_fences: AdmittedFences {
            source_revision: 11,
            work_item_source_revision: None,
            work_item_generation: None,
            rejoin: None,
            agent_control_revision: 1,
            host_registry_revision: 1,
        },
        state: ExecutionAttemptState::Interrupted,
        run_id: None,
        turn_id: None,
        recovery_of_attempt_id: Some("original-provider-attempt".into()),
        terminal_outcome_id: Some("claim-interrupted".into()),
        admitted_at: chrono::Utc::now().to_rfc3339(),
        terminal_at: None,
    };
    let attempt = ExecutionAttempt {
        attempt_id: "reentered-claim".into(),
        state: ExecutionAttemptState::Settled,
        recovery_of_attempt_id: Some(prior.attempt_id.clone()),
        ..prior.clone()
    };
    let mut state = ExecutionProtocolState::empty(&message.agent_id);
    state
        .attempts
        .insert(prior.attempt_id.clone(), prior.clone());
    let mut turn = TurnRecord::new(&message.agent_id, "actual-replay-turn", 1);
    turn.input_message_ids.push(message.id.clone());
    turn.replay = Some(crate::types::TurnReplayProvenance {
        source_message_id: message.id.clone(),
        source_turn_id: "unstarted-claim-turn".into(),
        reason: "interrupted_queue_claim_reentry".into(),
        prior_terminal: None,
    });
    let resolve = |turn: &TurnRecord, state: &ExecutionProtocolState| {
        assert!(matches!(
            canonical_source_ingress(&message, turn, Some(&turn.turn_id)).unwrap(),
            SourceIngressTurn::AssignedTurn
        ));
        initial_source_attempt(
            &message,
            Some(&turn.turn_id),
            turn,
            &attempt,
            RecoveryExecutionLookup::Protocol(state),
            &mut |_| Ok(None),
        )
        .unwrap()
        .map(|initial| initial.attempt_id.clone())
    };
    assert_eq!(resolve(&turn, &state), Some(prior.attempt_id.clone()));
    let mut unstarted_claim_turn = turn.clone();
    unstarted_claim_turn.replay = None;
    assert_eq!(
        resolve(&unstarted_claim_turn, &state),
        Some(prior.attempt_id.clone()),
    );
    // The raw context index can contain both claim outcomes. Only the
    // validated resumed claim owns the actual fallback Turn.
    let candidates = [(&prior, &prior), (&attempt, &prior)];
    assert_eq!(
        source_turn_predecessor(&unstarted_claim_turn, &candidates)
            .unwrap()
            .0
            .attempt_id,
        attempt.attempt_id
    );
    let duplicate = ExecutionAttempt {
        attempt_id: "another-resumed-claim".into(),
        ..attempt.clone()
    };
    assert_eq!(
        source_turn_predecessor(
            &unstarted_claim_turn,
            &[(&prior, &prior), (&attempt, &prior), (&duplicate, &prior)],
        )
        .unwrap_err()
        .to_string(),
        "provider recovery predecessor ambiguous"
    );
    assert!(source_turn_predecessor(&turn, &candidates).is_err());
    let mut activated_turn = unstarted_claim_turn.clone();
    activated_turn.idle_input_batch = Some(crate::types::IdleInputBatchRecord {
        anchor_message_id: message.id.clone(),
        activation_id: Some(prior.attempt_id.clone()),
        sender_agent_id: message.agent_id.clone(),
        cutoff: chrono::Utc::now(),
        max_items: 1,
        max_bytes: 1,
        rendered_bytes: 0,
        items: Vec::new(),
    });
    assert_eq!(
        source_turn_predecessor(&activated_turn, &candidates)
            .unwrap_err()
            .to_string(),
        "provider recovery predecessor ambiguous"
    );
    let mut started_successor = attempt.clone();
    started_successor.turn_id = Some(unstarted_claim_turn.turn_id.clone());
    assert!(initial_source_attempt(
        &message,
        Some(&unstarted_claim_turn.turn_id),
        &unstarted_claim_turn,
        &started_successor,
        RecoveryExecutionLookup::Protocol(&state),
        &mut |_| Ok(None),
    )
    .unwrap()
    .is_none());
    for defect in 0..9 {
        let mut invalid_state = state.clone();
        let invalid_prior = invalid_state.attempts.get_mut(&prior.attempt_id).unwrap();
        match defect {
            0 => invalid_prior.state = ExecutionAttemptState::Open,
            1 => invalid_prior.agent_id = "foreign".into(),
            2 => invalid_prior.run_id = Some("started-run".into()),
            3 => invalid_prior.turn_id = Some("started-turn".into()),
            4 => invalid_prior.source.generation += 1,
            5 => {
                invalid_prior.binding = ExecutionBinding::AgentLifecycle {
                    agent_id: "foreign".into(),
                }
            }
            6 => invalid_prior.provenance.trust = ExecutionTrust::ExternalEvidence,
            7 => {
                let ancestor = ExecutionAttempt {
                    attempt_id: "same-message-ancestor".into(),
                    ..prior.clone()
                };
                invalid_prior.recovery_of_attempt_id = Some(ancestor.attempt_id.clone());
                invalid_state
                    .attempts
                    .insert(ancestor.attempt_id.clone(), ancestor);
            }
            8 => {
                invalid_prior.source.identity = ExecutionSourceIdentity::QueueMessage {
                    message_id: message.id.clone(),
                }
            }
            _ => unreachable!(),
        }
        assert_eq!(
            resolve(&unstarted_claim_turn, &invalid_state),
            None,
            "unstarted claim defect {defect}",
        );
    }
    for defect in 0..8 {
        let mut invalid_turn = turn.clone();
        let mut invalid_state = state.clone();
        let invalid_prior = invalid_state.attempts.get_mut(&prior.attempt_id).unwrap();
        match defect {
            0 => invalid_turn.replay.as_mut().unwrap().source_message_id = "foreign".into(),
            1 => invalid_turn.replay.as_mut().unwrap().reason = "unproved-replay".into(),
            2 => {
                invalid_turn.replay.as_mut().unwrap().source_turn_id = invalid_turn.turn_id.clone()
            }
            3 => invalid_prior.state = ExecutionAttemptState::Open,
            4 => invalid_prior.source_message_id = Some("foreign".into()),
            5 => {
                invalid_prior.binding = ExecutionBinding::AgentLifecycle {
                    agent_id: "foreign".into(),
                }
            }
            6 => invalid_prior.provenance.trust = ExecutionTrust::ExternalEvidence,
            7 => {
                let ancestor = ExecutionAttempt {
                    attempt_id: "same-message-ancestor".into(),
                    ..prior.clone()
                };
                invalid_prior.recovery_of_attempt_id = Some(ancestor.attempt_id.clone());
                invalid_state
                    .attempts
                    .insert(ancestor.attempt_id.clone(), ancestor);
            }
            _ => unreachable!(),
        }
        assert_eq!(
            resolve(&invalid_turn, &invalid_state),
            None,
            "defect {defect}"
        );
    }
}

#[test]
fn context_continuity_uses_same_sql_assignment_and_never_falls_back_to_the_message_hint() {
    let directory = tempfile::tempdir().unwrap();
    let storage = AppStorage::new_for_test(directory.path()).unwrap();
    let db = storage.runtime_db().unwrap().unwrap();
    db.agent_identities()
        .upsert(&AgentIdentityRecord::new(
            "default",
            AgentKind::Default,
            AgentVisibility::Public,
            AgentOwnership::SelfOwned,
            AgentProfilePreset::PublicNamed,
            None,
            None,
        ))
        .unwrap();
    let mut source = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "original provider input".into(),
        },
    );
    source.turn_id = Some("unstarted-preallocation-hint".into());
    storage.append_message(&source).unwrap();
    source = storage.read_message_by_id(&source.id).unwrap().unwrap();
    let now = chrono::Utc::now();
    let mut turn = TurnRecord::new("default", "actual-provider-turn", 1);
    turn.owner = Some(TurnOwner::AgentLifecycle {
        agent_id: "default".into(),
    });
    turn.trigger = Some(TurnTriggerSummary::from_message(&source));
    turn.input_message_ids = vec![source.id.clone()];
    turn.terminal = Some(TurnTerminalSummary {
        kind: TurnTerminalKind::DeferredToFallback,
        reason: None,
        no_brief_reason: None,
        completed_at: now,
        duration_ms: 1,
    });
    storage.append_turn(&turn).unwrap();
    let sequence = source.message_seq.unwrap();
    let admitted = execution_protocol::admit_execution(
        &ExecutionProtocolState::empty("default"),
        &AdmitExecution {
            attempt: ExecutionAttempt {
                input_projection: None,
                attempt_id: "original-provider-attempt".into(),
                agent_id: "default".into(),
                source_message_id: Some(source.id.clone()),
                source: ExecutionSource {
                    identity: ExecutionSourceIdentity::QueueMessage {
                        message_id: source.id.clone(),
                    },
                    generation: sequence,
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
                    source_revision: sequence,
                    work_item_source_revision: None,
                    work_item_generation: None,
                    rejoin: None,
                    agent_control_revision: 1,
                    host_registry_revision: 1,
                },
                state: ExecutionAttemptState::Open,
                run_id: None,
                turn_id: Some(turn.turn_id.clone()),
                recovery_of_attempt_id: None,
                terminal_outcome_id: None,
                admitted_at: now.to_rfc3339(),
                terminal_at: None,
            },
        },
    )
    .unwrap()
    .state;
    let protocol = execution_protocol::interrupt_execution(
        &admitted,
        &InterruptExecution {
            attempt_id: "original-provider-attempt".into(),
            outcome_id: "provider-failure-outcome".into(),
            reason: "provider fallback".into(),
            interrupted_at: now.to_rfc3339(),
        },
    )
    .unwrap()
    .state;
    db.transaction(|tx| crate::runtime_db::transitions::persist_state_tx(tx, &protocol))
        .unwrap();
    let mut recovery = MessageEnvelope::new(
        "default",
        MessageKind::InternalFollowup,
        MessageOrigin::System {
            subsystem: "model_lineage_recovery".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Next,
        MessageBody::Text {
            text: "continue original provider input".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::RuntimeSystem,
        AdmissionContext::RuntimeOwned,
    );
    recovery.causation_id = Some(source.id.clone());
    recovery
        .source_refs
        .insert("source_message_id".into(), source.id.clone());
    recovery
        .source_refs
        .insert("source_turn_id".into(), turn.turn_id.clone());
    recovery.metadata = Some(serde_json::json!({"provider_recovery": {
        "fallback_model_ref":"anthropic/claude-sonnet-4-6", "source_message_id": source.id,
        "source_turn_id":turn.turn_id, "source_terminal_kind":"deferred_to_fallback", "source_round":1
    }}));
    let mut connection = db.connection().unwrap();
    let tx = connection.transaction().unwrap();
    let inputs = ContextDurableRead::new(&tx, "default");
    let resolved = resolve_for_context_with_sources(
        &recovery,
        || inputs.execution_protocol_state("default"),
        |id| inputs.message_by_id(id),
        |id| inputs.turn_by_id(id),
        |id| inputs.assigned_turn_for_message(id),
    )
    .unwrap()
    .unwrap();
    assert_eq!(resolved.source_turn().turn_id, turn.turn_id);
    assert_eq!(
        resolved.root_message.turn_id.as_deref(),
        Some("unstarted-preallocation-hint")
    );
    // Check the absent assignment before publication, while the Message
    // fixture can still be edited. Restore it for the captured-path tests.
    tx.execute_batch("SAVEPOINT missing_assignment").unwrap();
    let mut matching_hint = source.clone();
    matching_hint.turn_id = Some(turn.turn_id.clone());
    crate::runtime_db::evidence::upsert_message_tx(&tx, &matching_hint).unwrap();
    tx.execute(
        "DELETE FROM conversation_input_assignments WHERE message_id=?1",
        [&source.id],
    )
    .unwrap();
    assert!(
        resolve_for_context_with_sources(
            &recovery,
            || inputs.execution_protocol_state("default"),
            |id| inputs.message_by_id(id),
            |id| inputs.turn_by_id(id),
            |id| inputs.assigned_turn_for_message(id)
        )
        .is_err(),
        "matching raw hint hid the missing actual assignment"
    );
    tx.execute_batch("ROLLBACK TO missing_assignment; RELEASE missing_assignment")
        .unwrap();
    tx.commit().unwrap();
    // The loaded resolver consumes canonical rows qualified in one SQLite
    // view. The misleading payload hint remains unchanged for display.
    use crate::{
        runtime::resident_input_evidence::{
            InputEvidenceFamily as Family, InputEvidenceKey as Key, InputEvidenceScope,
        },
        runtime_db::input_evidence_snapshot::{
            prepare_input_evidence_snapshot_tx, register_committed_input_evidence_tx,
            CanonicalInputEvidence, InputEvidenceBootstrapSnapshot, InputEvidenceLoadRequest,
        },
    };
    let captured = db
        .transaction(|tx| {
            register_committed_input_evidence_tx(
                tx,
                &InputEvidenceScope {
                    agent_id: "default".into(),
                    identity_incarnation: 1,
                },
                &[
                    CanonicalInputEvidence::Message(source.clone()),
                    CanonicalInputEvidence::Turn(
                        ContextDurableRead::new(tx, "default")
                            .turn_by_id(&turn.turn_id)?
                            .ok_or_else(|| anyhow!("provider fixture canonical Turn missing"))?,
                    ),
                    CanonicalInputEvidence::Attempt(
                        protocol.attempts["original-provider-attempt"].clone(),
                    ),
                    CanonicalInputEvidence::Outcome(
                        protocol.outcomes["provider-failure-outcome"].clone(),
                    ),
                ],
            )?;
            let snapshot = prepare_input_evidence_snapshot_tx(
                tx,
                &InputEvidenceScope {
                    agent_id: "default".into(),
                    identity_incarnation: 1,
                },
                &InputEvidenceLoadRequest {
                    query: None,
                    selected_completion_brief_ids: Default::default(),
                    interrupted_sources: Default::default(),
                    windows: Vec::new(),
                    mandatory_roots: BTreeSet::from([
                        Key::new(Family::Message, &source.id),
                        Key::new(Family::Turn, &turn.turn_id),
                        Key::new(Family::Attempt, "original-provider-attempt"),
                        Key::new(Family::Outcome, "provider-failure-outcome"),
                    ]),
                    record_limit: 64,
                    byte_limit: 256 * 1024,
                },
            )?;
            let InputEvidenceBootstrapSnapshot::Current(snapshot) = snapshot else {
                bail!("provider fixture did not capture its current namespace");
            };
            snapshot.resident.capture()
        })
        .unwrap();
    let captured_protocol = captured.execution_state_if_initialized().unwrap().unwrap();
    let loaded = resolve_from_captured(&captured, &recovery, &captured_protocol).unwrap();
    assert_eq!(loaded.predecessor.attempt_id, "original-provider-attempt");
    assert_eq!(loaded.root_message.turn_id, source.turn_id);
    let borrowed = resolve_for_context_from_captured(&captured, &recovery)
        .unwrap()
        .unwrap();
    assert_eq!(borrowed.predecessor, loaded.predecessor);
    assert_eq!(borrowed.predecessors, loaded.predecessors);
    assert_eq!(borrowed.source_turns, loaded.source_turns);
    assert_eq!(borrowed.root_message, loaded.root_message);
    // Exact execution reads retain the original allocations, not a cloned
    // projection of every Attempt, Outcome and WorkExecution in the capture.
    let lookup = RecoveryExecutionLookup::Captured(&captured);
    for evidence in &captured.records {
        use crate::runtime::resident_input_evidence::PreparedInputEvidence;
        match &evidence.record {
            PreparedInputEvidence::Attempt(attempt) => assert!(std::ptr::eq(
                lookup.attempt(&attempt.attempt_id).unwrap().unwrap(),
                attempt,
            )),
            PreparedInputEvidence::Outcome(outcome) => assert!(std::ptr::eq(
                lookup.outcome(&outcome.outcome_id).unwrap().unwrap(),
                outcome,
            )),
            _ => {}
        }
    }

    let mut incomplete = captured;
    incomplete.scope.agent_id = "different-agent".into();
    assert!(resolve_for_context_from_captured(&incomplete, &recovery).is_err());
    incomplete.scope.agent_id = "default".into();
    incomplete.execution.initialized = false;
    assert!(resolve_for_context_from_captured(&incomplete, &recovery).is_err());
    incomplete.execution.initialized = true;
    let outcome_index = incomplete
        .records
        .iter()
        .position(|record| {
            record.locator.key == Key::new(Family::Outcome, "provider-failure-outcome")
        })
        .unwrap();
    let saved_outcome = incomplete.records.remove(outcome_index);
    let error = resolve_for_context_from_captured(&incomplete, &recovery).unwrap_err();
    assert!(is_preparation_error(&error), "{error:#}");
    incomplete.records.push(saved_outcome);
    let attempt_index = incomplete
        .records
        .iter()
        .position(|record| {
            record.locator.key == Key::new(Family::Attempt, "original-provider-attempt")
        })
        .unwrap();
    let actual_turn = Key::new(Family::Turn, &turn.turn_id);
    assert!(
        std::sync::Arc::make_mut(&mut incomplete.records[attempt_index])
            .attempt_turn_keys
            .as_mut()
            .unwrap()
            .remove(&actual_turn)
    );
    assert!(
        resolve_from_captured(&incomplete, &recovery, &captured_protocol).is_err(),
        "an Attempt without its actual Turn proof supplied a predecessor"
    );
    assert!(resolve_for_context_from_captured(&incomplete, &recovery).is_err());
    std::sync::Arc::make_mut(&mut incomplete.records[attempt_index])
        .attempt_turn_keys
        .as_mut()
        .unwrap()
        .insert(actual_turn);
    let saved_sources = std::mem::take(&mut incomplete.execution.sources);
    let error = resolve_from_captured(&incomplete, &recovery, &captured_protocol).unwrap_err();
    assert!(is_preparation_error(&error), "{error:#}");
    let error = resolve_for_context_from_captured(&incomplete, &recovery).unwrap_err();
    assert!(is_preparation_error(&error), "{error:#}");
    incomplete.execution.sources = saved_sources;
    let saved_attempt = incomplete
        .records
        .iter()
        .position(|record| {
            record.locator.key == Key::new(Family::Attempt, "original-provider-attempt")
        })
        .map(|index| incomplete.records.remove(index))
        .unwrap();
    let error = resolve_from_captured(&incomplete, &recovery, &captured_protocol).unwrap_err();
    assert!(is_preparation_error(&error), "{error:#}");
    let error = resolve_for_context_from_captured(&incomplete, &recovery).unwrap_err();
    assert!(is_preparation_error(&error), "{error:#}");
    incomplete.records.push(saved_attempt);
    std::sync::Arc::make_mut(&mut incomplete.message_turn_keys).remove(&source.id);
    let error = resolve_from_captured(&incomplete, &recovery, &captured_protocol).unwrap_err();
    assert!(is_preparation_error(&error), "{error:#}");
    let error = resolve_for_context_from_captured(&incomplete, &recovery).unwrap_err();
    assert!(is_preparation_error(&error), "{error:#}");
    std::sync::Arc::make_mut(&mut incomplete.message_turn_keys).insert(source.id.clone(), None);
    assert!(resolve_from_captured(&incomplete, &recovery, &captured_protocol).is_err());
    assert!(resolve_for_context_from_captured(&incomplete, &recovery).is_err());

    // Admission compatibility is intentionally unchanged in this context slice.
    assert!(resolve(&storage, &recovery, &protocol).is_err());
}
