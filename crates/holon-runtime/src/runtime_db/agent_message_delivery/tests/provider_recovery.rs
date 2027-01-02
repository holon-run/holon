use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};
use async_trait::async_trait;
use chrono::Utc;
use rusqlite::params;
use serde_json::json;

use super::*;
use crate::{
    domain::execution_protocol::{
        admit_execution, interrupt_execution, settle_execution, AdmitExecution, AdmittedFences,
        ConversationOutcome, ExecutionAttempt, ExecutionAttemptState, ExecutionBinding,
        ExecutionOrigin, ExecutionOutcome, ExecutionOutcomeRecord, ExecutionPriority,
        ExecutionProtocolState, ExecutionProvenance, ExecutionSource, ExecutionSourceIdentity,
        ExecutionTrust, InterruptExecution, SettleExecution, WorkItemExecutionRecord,
        WorkItemExecutionState, WorkItemOutcome,
    },
    host::RuntimeHost,
    provider::{
        AgentProvider, ConversationMessage, ModelBlock, ProviderTurnRequest, ProviderTurnResponse,
        StubProvider,
    },
    runtime::{tests::support::DeferredFallbackProvider, RuntimeHandle},
    runtime_error::describe_runtime_error,
    types::{
        AgentModelResolution, AgentModelResolutionStatus, CreateAgentRequest, IdleInputBatchItem,
        IdleInputBatchRecord, LiveInputBatchRecord, LiveInputSafePoint, MessageKind,
        TurnReplayProvenance, TurnTerminalKind, TurnTerminalSummary, TurnTriggerSummary,
        WorkItemRecord, WorkItemState,
    },
};

fn build_recovery_directive_message(
    agent_id: &str,
    id: &str,
    root_message_id: &str,
    source_turn_id: &str,
    source_message_id: &str,
    source_terminal_kind: TurnTerminalKind,
    work_item_id: Option<String>,
) -> MessageEnvelope {
    let mut recovery = MessageEnvelope::new(
        agent_id,
        MessageKind::InternalFollowup,
        MessageOrigin::System {
            subsystem: "model_lineage_recovery".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Next,
        MessageBody::Text {
            text: "continue turn after recoverable provider failure".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::RuntimeSystem,
        AdmissionContext::RuntimeOwned,
    );
    recovery.id = id.into();
    recovery.work_item_id = work_item_id;
    recovery.causation_id = Some(source_message_id.into());
    recovery
        .source_refs
        .insert("source_turn_id".into(), source_turn_id.into());
    recovery
        .source_refs
        .insert("source_message_id".into(), source_message_id.into());
    recovery.metadata = Some(json!({
        "provider_recovery": {
            "fallback_model_ref": "anthropic/claude-sonnet-4-6",
            "fallback_attempt": 1,
            "root_message_id": root_message_id,
            "source_turn_id": source_turn_id,
            "source_message_id": source_message_id,
            "source_terminal_kind": source_terminal_kind,
            "source_round": 1,
        }
    }));
    recovery
}

struct RecoveryTurnFixture {
    source_turn: TurnRecord,
    recovery_turn: TurnRecord,
    recovery_message: MessageEnvelope,
    requests: Vec<MessageEnvelope>,
    source_attempt_id: String,
    recovery_attempt_id: String,
}

fn seed_provider_recovered_turn(
    db: &RuntimeDb,
    senders: &[&str],
    stamped_root_ingress: bool,
    terminal_kind: TurnTerminalKind,
) -> Result<RecoveryTurnFixture> {
    seed_target(db, AgentStatus::AwakeIdle)?;
    for sender in senders {
        if *sender != "target-agent" {
            db.agent_identities().upsert(&AgentIdentityRecord::new(
                *sender,
                AgentKind::Named,
                AgentVisibility::Private,
                AgentOwnership::SelfOwned,
                AgentProfilePreset::PublicNamed,
                None,
                None,
            ))?;
            let mut sender_state = AgentState::new(*sender);
            sender_state.status = AgentStatus::AwakeIdle;
            db.agent_states().upsert_for_fixture(&sender_state)?;
        }
    }

    let (mut source_turn, mut requests) = seed_reply_turn(db, senders)?;
    source_turn.owner = Some(TurnOwner::AgentLifecycle {
        agent_id: "caller-agent".into(),
    });
    if !stamped_root_ingress {
        requests[0].turn_id = None;
        db.messages().upsert_many(&requests[..1])?;
    }
    let now = Utc::now();
    // Root anchor settled to Processed / Consumed when source_turn ended with provider failure.
    db.queue_entries().upsert(&QueueEntryRecord {
        message_id: requests[0].id.clone(),
        agent_id: "caller-agent".into(),
        priority: requests[0].priority.clone(),
        status: QueueEntryStatus::Processed,
        created_at: now,
        updated_at: now,
    })?;
    let mut root_delivery = db
        .agent_message_deliveries()
        .latest_for_message(&requests[0].id)?
        .context("root delivery")?;
    root_delivery.state = AgentMessageDeliveryState::Consumed;
    root_delivery.activation_id = Some("routing-activation".into());
    root_delivery.turn_id = stamped_root_ingress.then(|| source_turn.turn_id.clone());
    db.transaction(|tx| replace_delivery_tx(tx, &root_delivery))?;

    if requests.len() > 1 {
        source_turn.idle_input_batch = Some(IdleInputBatchRecord {
            anchor_message_id: requests[0].id.clone(),
            activation_id: Some("routing-activation".into()),
            sender_agent_id: senders[0].into(),
            cutoff: now,
            max_items: 8,
            max_bytes: 24 * 1024,
            rendered_bytes: 4,
            items: requests
                .iter()
                .map(|msg| IdleInputBatchItem {
                    message_id: msg.id.clone(),
                    source_ref: format!("message:{}", msg.id),
                    rendered: "item".into(),
                })
                .collect(),
        });
        for follower in &requests[1..] {
            db.queue_entries().upsert(&QueueEntryRecord {
                message_id: follower.id.clone(),
                agent_id: "caller-agent".into(),
                priority: follower.priority.clone(),
                status: QueueEntryStatus::Interjected,
                created_at: now,
                updated_at: now,
            })?;
            let mut delivery = db
                .agent_message_deliveries()
                .latest_for_message(&follower.id)?
                .context("follower delivery")?;
            delivery.state = AgentMessageDeliveryState::Consumed;
            db.transaction(|tx| replace_delivery_tx(tx, &delivery))?;
        }
    }

    source_turn.terminal = Some(TurnTerminalSummary {
        kind: terminal_kind,
        reason: Some("provider_failed".into()),
        no_brief_reason: None,
        completed_at: now,
        duration_ms: 15,
    });
    db.turn_records().upsert(&source_turn)?;

    let mut protocol = db
        .transitions()
        .load_execution_protocol_state_if_initialized("caller-agent")?
        .context("protocol state")?;
    protocol
        .attempts
        .get_mut("routing-activation")
        .unwrap()
        .turn_id = requests[0].turn_id.clone();
    protocol = settle_execution(
        &protocol,
        &SettleExecution {
            outcome: ExecutionOutcomeRecord {
                outcome_id: "outcome:routing-activation".into(),
                attempt_id: "routing-activation".into(),
                outcome: ExecutionOutcome::Conversation(ConversationOutcome::Replied),
                created_at: now.to_rfc3339(),
            },
        },
    )
    .map_err(anyhow::Error::msg)?
    .state;
    // Persist settled predecessor before admitting a new open attempt so SQLite's
    // one-open-attempt index never sees two open rows during BTreeMap iteration.
    db.transaction(|tx| crate::runtime_db::transitions::persist_state_tx(tx, &protocol))?;

    let recovery_message = build_recovery_directive_message(
        "caller-agent",
        "recovery-msg-1",
        &requests[0].id,
        &source_turn.turn_id,
        &requests[0].id,
        terminal_kind,
        None,
    );
    let recovery_message = db
        .messages()
        .append_with_index_changes(&recovery_message, &[])?;
    db.queue_entries().upsert(&QueueEntryRecord {
        message_id: recovery_message.id.clone(),
        agent_id: "caller-agent".into(),
        priority: recovery_message.priority.clone(),
        status: QueueEntryStatus::Dequeued,
        created_at: now,
        updated_at: now,
    })?;

    let fences = db
        .transitions()
        .load_execution_authority_fences("caller-agent")?;
    let recovery_attempt_id = "recovery-activation-1".to_string();
    let recovery_attempt = ExecutionAttempt {
        input_projection: None,
        attempt_id: recovery_attempt_id.clone(),
        agent_id: "caller-agent".into(),
        source_message_id: Some(recovery_message.id.clone()),
        source: ExecutionSource {
            identity: ExecutionSourceIdentity::RuntimeRecovery {
                recovery_id: recovery_message.id.clone(),
            },
            generation: recovery_message.message_seq.unwrap(),
        },
        binding: ExecutionBinding::AgentLifecycle {
            agent_id: "caller-agent".into(),
        },
        provenance: ExecutionProvenance {
            origin: ExecutionOrigin::RuntimeRecovery,
            trust: ExecutionTrust::RuntimeInstruction,
            priority: ExecutionPriority::Next,
            correlation_id: None,
            causation_id: Some(requests[0].id.clone()),
        },
        admitted_fences: AdmittedFences {
            source_revision: recovery_message.message_seq.unwrap(),
            work_item_source_revision: None,
            work_item_generation: None,
            rejoin: None,
            agent_control_revision: fences.agent_control_revision,
            host_registry_revision: fences.host_registry_revision,
        },
        state: ExecutionAttemptState::Open,
        run_id: None,
        turn_id: None,
        recovery_of_attempt_id: Some("routing-activation".into()),
        terminal_outcome_id: None,
        admitted_at: now.to_rfc3339(),
        terminal_at: None,
    };
    protocol = admit_execution(
        &protocol,
        &AdmitExecution {
            attempt: recovery_attempt,
        },
    )
    .map_err(anyhow::Error::msg)?
    .state;
    db.transaction(|tx| crate::runtime_db::transitions::persist_state_tx(tx, &protocol))?;

    let mut recovery_turn = TurnRecord::new("caller-agent", "recovery-turn-1", 2);
    recovery_turn.owner = Some(TurnOwner::AgentLifecycle {
        agent_id: "caller-agent".into(),
    });
    recovery_turn.trigger = Some(TurnTriggerSummary::from_message(&recovery_message));
    recovery_turn.replay = None;
    recovery_turn.idle_input_batch = None;
    recovery_turn.live_input_batches = Vec::new();
    recovery_turn.input_message_ids = std::iter::once(recovery_message.id.clone())
        .chain(source_turn.input_message_ids.iter().cloned())
        .collect();
    db.turn_records().upsert(&recovery_turn)?;
    seed_reply_binding(
        db,
        &recovery_turn.turn_id,
        &recovery_attempt_id,
        &recovery_message.id,
    )?;

    Ok(RecoveryTurnFixture {
        source_turn,
        recovery_turn,
        recovery_message,
        requests,
        source_attempt_id: "routing-activation".into(),
        recovery_attempt_id,
    })
}

#[test]
fn provider_recovery_turn_restores_authenticated_local_routes_and_preserves_implicit_and_batch_semantics(
) -> Result<()> {
    for (stamped_root_ingress, terminal_kind, inherited_operator_authority) in [
        (true, TurnTerminalKind::DeferredToFallback, false),
        (false, TurnTerminalKind::DeferredToFallback, false),
        (false, TurnTerminalKind::ProviderFailedNeedsRecovery, true),
    ] {
        let (_dir, db) = runtime_db()?;
        let mut fixture = seed_provider_recovered_turn(
            &db,
            &["target-agent"],
            stamped_root_ingress,
            terminal_kind,
        )?;
        let request_id = fixture.requests[0].id.clone();
        if inherited_operator_authority {
            // Preserve #3596 across provider recovery: a genuine agent delivery
            // carrying inherited OperatorInstruction remains an eligible route.
            fixture.requests[0].authority_class = AuthorityClass::OperatorInstruction;
            let mut source_turn = fixture.source_turn.clone();
            source_turn.trigger = Some(TurnTriggerSummary::from_message(&fixture.requests[0]));
            db.turn_records().upsert(&source_turn)?;
            let mut delivery = db
                .agent_message_deliveries()
                .latest_for_message(&request_id)?
                .unwrap();
            delivery.caller.authority_class = AuthorityClass::OperatorInstruction;
            delivery.message_authority_version = None;
            db.messages().upsert_many(&fixture.requests)?;
            db.transaction(|tx| replace_delivery_tx(tx, &delivery))?;
        }

        let source_chain = promote_source_chain(&db, &request_id)?;
        let before_delivery = db
            .agent_message_deliveries()
            .latest_for_message(&request_id)?
            .unwrap();
        let before_message = db
            .messages()
            .by_id(Some("caller-agent"), &request_id)?
            .unwrap();

        // Explicit selector succeeds and preserves route, correlation, reply-to, and chain.
        let explicit = prepare_reply_in_turn(
            &db,
            &fixture.recovery_turn.turn_id,
            "target-agent",
            Some(&request_id),
            false,
            "explicit-recovered-reply",
        )?;
        let implicit = prepare_reply_in_turn(
            &db,
            &fixture.recovery_turn.turn_id,
            "target-agent",
            None,
            false,
            "implicit-recovered-reply",
        )?;
        for candidate in [&explicit, &implicit] {
            let route = candidate.message.routing_context.as_ref().unwrap();
            assert_eq!(route.sender_agent_id.as_deref(), Some("caller-agent"));
            assert_eq!(route.recipient_agent_id, "target-agent");
            assert_eq!(route.reply_to_agent_id.as_deref(), Some("caller-agent"));
            assert_eq!(
                route.in_reply_to_message_id.as_deref(),
                Some(request_id.as_str())
            );
            assert_eq!(route.correlation_id.as_deref(), Some("correlation-0"));
            assert_eq!(
                candidate.message.causation_id.as_deref(),
                Some(request_id.as_str())
            );
        }
        let receipt = admit(&db, &explicit)?;
        assert_eq!(receipt.outcome, AgentMessageDeliveryOutcome::Accepted);
        assert_eq!(
            stored_chain(&db, &receipt.delivery_id)?.as_deref(),
            Some(source_chain.as_str())
        );

        // Unrelated direct send does not inherit reply metadata; forward=true relays original route.
        let direct = prepare_reply_in_turn(
            &db,
            &fixture.recovery_turn.turn_id,
            "unrelated-peer",
            None,
            false,
            "unrelated-direct",
        )?;
        assert_eq!(
            direct
                .message
                .routing_context
                .as_ref()
                .unwrap()
                .in_reply_to_message_id,
            None
        );
        let forwarded = prepare_reply_in_turn(
            &db,
            &fixture.recovery_turn.turn_id,
            "unrelated-peer",
            None,
            true,
            "forwarded-recovered",
        )?;
        let fwd_route = forwarded.message.routing_context.as_ref().unwrap();
        assert_eq!(
            fwd_route.in_reply_to_message_id.as_deref(),
            Some(request_id.as_str())
        );
        assert_eq!(
            fwd_route.original_sender_agent_id.as_deref(),
            Some("target-agent")
        );

        // Recovery trigger R itself is never a reply source.
        let r_err = prepare_reply_in_turn(
            &db,
            &fixture.recovery_turn.turn_id,
            "target-agent",
            Some(&fixture.recovery_message.id),
            false,
            "select-recovery-trigger",
        )
        .err()
        .context("recovery trigger R must not be selectable as reply_context_id")?;
        let r_desc = describe_runtime_error(&r_err);
        assert_eq!(r_desc.code, "agent_reply_context_invalid");
        assert!(
            r_desc
                .operator_message
                .contains("present in the current turn but has no eligible local"),
            "{}",
            r_desc.operator_message
        );
        assert_eq!(
            r_desc.recovery_hint.as_deref(),
            Some(format!("eligible local reply_context_id in this turn: {request_id}").as_str())
        );

        // Original consumed delivery and original ingress message remain untouched.
        let after_delivery = db
            .agent_message_deliveries()
            .latest_for_message(&request_id)?
            .unwrap();
        let after_message = db
            .messages()
            .by_id(Some("caller-agent"), &request_id)?
            .unwrap();
        assert_eq!(after_delivery, before_delivery);
        assert_eq!(after_message, before_message);
    }

    // Multi-route idle batch + newly attached live input in the recovery turn + interrupted replay of R.
    let (_dir, db) = runtime_db()?;
    let mut fixture = seed_provider_recovered_turn(
        &db,
        &["sender-a", "sender-b"],
        false,
        TurnTerminalKind::DeferredToFallback,
    )?;
    // Ambiguous without selector lists both recovered batch routes and never R.
    let ambig = prepare_reply_in_turn(
        &db,
        &fixture.recovery_turn.turn_id,
        "sender-a",
        None,
        false,
        "ambig",
    )
    .err()
    .context("ambiguous multi-route must fail without selector")?;
    let ambig_desc = describe_runtime_error(&ambig);
    assert_eq!(ambig_desc.code, "agent_reply_context_ambiguous");
    assert!(ambig_desc
        .operator_message
        .contains(&fixture.requests[0].id));
    assert!(ambig_desc
        .operator_message
        .contains(&fixture.requests[1].id));
    assert!(!ambig_desc
        .operator_message
        .contains(&fixture.recovery_message.id));

    // Attach a brand-new live input arriving during the recovery turn.
    let mut live_req = request("live-during-recovery", "new live follower");
    live_req.target_agent_id = "caller-agent".into();
    live_req.correlation_id = Some("correlation-live".into());
    let mut live_sender = peer_caller();
    live_sender.caller_principal = "agent:sender-b".into();
    live_sender.caller_agent_id = Some("sender-b".into());
    let mut live_prepared = AgentMessageDeliveryService::prepare(live_req, live_sender)?;
    live_prepared.message.turn_id = Some("provisional-live-ingress".into());
    admit_commit(&db, &live_prepared)?;
    let live_msg = db
        .messages()
        .by_id(Some("caller-agent"), &live_prepared.message.id)?
        .unwrap();
    let mut live_queue = db.queue_entries().latest(&live_msg.id)?.unwrap();
    live_queue.status = QueueEntryStatus::Interjected;
    fixture
        .recovery_turn
        .input_message_ids
        .push(live_msg.id.clone());
    fixture
        .recovery_turn
        .live_input_batches
        .push(LiveInputBatchRecord {
            safe_point: LiveInputSafePoint::new(fixture.recovery_attempt_id.clone(), 2),
            activation_id: fixture.recovery_attempt_id.clone(),
            cutoff: Utc::now(),
            max_items: 8,
            max_bytes: 24 * 1024,
            rendered_bytes: 4,
            result_identities: Vec::new(),
            ordinary_message_ids: vec![live_msg.id.clone()],
            items: vec![IdleInputBatchItem {
                message_id: live_msg.id.clone(),
                source_ref: format!("message:{}", live_msg.id),
                rendered: "item".into(),
            }],
        });
    db.transitions().commit_queue(&QueueTransitionCommand {
        agent_id: "caller-agent".into(),
        operation: QueueOperation::Interject,
        mutation: QueueMutation::Consume(live_queue),
        scheduler_claim_work_item: None,
        agent_state: None,
        message_evidence: Vec::new(),
        transcript_entries: Vec::new(),
        turn_record: Some(fixture.recovery_turn.clone()),
        audit_events: Vec::new(),
        notify_scheduler: false,
        fault: None,
        brief_evidence: Vec::new(),
    })?;

    for (msg_id, target, corr) in [
        (&fixture.requests[0].id, "sender-a", "correlation-0"),
        (&fixture.requests[1].id, "sender-b", "correlation-1"),
        (&live_msg.id, "sender-b", "correlation-live"),
    ] {
        let prepared = prepare_reply_in_turn(
            &db,
            &fixture.recovery_turn.turn_id,
            target,
            Some(msg_id),
            false,
            &format!("reply-{msg_id}"),
        )?;
        assert_eq!(
            prepared
                .message
                .routing_context
                .unwrap()
                .correlation_id
                .as_deref(),
            Some(corr)
        );
    }

    // Interrupt the recovery turn once on R and verify same-message interrupted bridge on R.
    let mut interrupted_recovery = fixture.recovery_turn.clone();
    interrupted_recovery.terminal = Some(TurnTerminalSummary {
        kind: TurnTerminalKind::Interrupted,
        reason: Some("restart".into()),
        no_brief_reason: None,
        completed_at: Utc::now(),
        duration_ms: 5,
    });
    db.turn_records().upsert(&interrupted_recovery)?;
    let protocol = db
        .transitions()
        .load_execution_protocol_state_if_initialized("caller-agent")?
        .unwrap();
    let protocol = interrupt_execution(
        &protocol,
        &InterruptExecution {
            attempt_id: fixture.recovery_attempt_id.clone(),
            outcome_id: "outcome:recovery-interrupted".into(),
            reason: "restart".into(),
            interrupted_at: Utc::now().to_rfc3339(),
        },
    )
    .map_err(anyhow::Error::msg)?
    .state;
    db.transaction(|tx| crate::runtime_db::transitions::persist_state_tx(tx, &protocol))?;
    let mut resumed_attempt = protocol.attempts[&fixture.recovery_attempt_id].clone();
    resumed_attempt.attempt_id = "recovery-activation-1-replayed".into();
    resumed_attempt.state = ExecutionAttemptState::Open;
    resumed_attempt.terminal_outcome_id = None;
    resumed_attempt.terminal_at = None;
    resumed_attempt.recovery_of_attempt_id = Some(fixture.recovery_attempt_id.clone());
    let protocol = admit_execution(
        &protocol,
        &AdmitExecution {
            attempt: resumed_attempt.clone(),
        },
    )
    .map_err(anyhow::Error::msg)?
    .state;
    db.transaction(|tx| crate::runtime_db::transitions::persist_state_tx(tx, &protocol))?;

    let mut replayed_recovery = TurnRecord::new("caller-agent", "recovery-turn-1-replay", 3);
    replayed_recovery.owner = Some(TurnOwner::AgentLifecycle {
        agent_id: "caller-agent".into(),
    });
    replayed_recovery.trigger = fixture.recovery_turn.trigger.clone();
    replayed_recovery.input_message_ids = fixture.recovery_turn.input_message_ids.clone();
    replayed_recovery.replay = Some(TurnReplayProvenance {
        source_message_id: fixture.recovery_message.id.clone(),
        source_turn_id: fixture.recovery_turn.turn_id.clone(),
        reason: "interrupted_queue_claim_reentry".into(),
        prior_terminal: interrupted_recovery.terminal.clone(),
    });
    db.turn_records().upsert(&replayed_recovery)?;
    seed_reply_binding(
        &db,
        &replayed_recovery.turn_id,
        &resumed_attempt.attempt_id,
        &fixture.recovery_message.id,
    )?;

    for (msg_id, target, corr) in [
        (&fixture.requests[0].id, "sender-a", "correlation-0"),
        (&fixture.requests[1].id, "sender-b", "correlation-1"),
        (&live_msg.id, "sender-b", "correlation-live"),
    ] {
        let prepared = prepare_reply_in_turn(
            &db,
            &replayed_recovery.turn_id,
            target,
            Some(msg_id),
            false,
            &format!("replayed-reply-{msg_id}"),
        )?;
        assert_eq!(
            prepared
                .message
                .routing_context
                .unwrap()
                .correlation_id
                .as_deref(),
            Some(corr)
        );
    }
    Ok(())
}

fn overwrite_turn_raw(db: &RuntimeDb, turn: &TurnRecord) -> Result<()> {
    let payload = serde_json::to_string(turn)?;
    db.transaction(|tx| {
        tx.execute(
            "UPDATE turn_records SET payload_json = ?1 WHERE agent_id = ?2 AND turn_id = ?3",
            params![payload, turn.agent_id, turn.turn_id],
        )?;
        Ok(())
    })
}

#[test]
fn provider_recovery_reply_route_rejects_broken_proofs_and_revalidates_at_enqueue() -> Result<()> {
    for defect in [
        "no_open_attempt",
        "terminal_recovery_turn",
        "untrusted_recovery_directive",
        "mismatched_source_refs",
        "mismatched_causation",
        "non_recoverable_completed",
        "non_recoverable_aborted",
        "non_recoverable_interrupted",
        "provider_failure_disguised_as_interrupted_replay",
        "interrupted_attempt_disguised_as_provider_failure",
        "ambiguous_predecessor",
        "missing_recovery_of_attempt_link",
        "wrong_predecessor_attempt",
        "wrong_owner",
        "missing_current_turn_admission",
        "unproven_whole_turn_history_member",
        "unsettled_root_queue_entry",
        "foreign_delivery_activation",
        "copied_routing_metadata_without_delivery",
        "old_source_turn_selector",
        "post_select_stop",
        "post_select_identity_revision",
        "post_select_work_item_generation",
        "post_select_activation_replaced",
        "post_select_turn_terminal",
        "post_select_route_tampered",
    ] {
        let (_dir, db) = runtime_db()?;
        let mut fixture = seed_provider_recovered_turn(
            &db,
            &["target-agent"],
            false,
            TurnTerminalKind::DeferredToFallback,
        )?;
        db.agent_canonical_relations()
            .upsert_message_policy(&AgentMessagePolicyRecord {
                agent_id: "target-agent".into(),
                revision: 1,
                default_effect: AgentPolicyEffect::Allow,
                rules: Vec::new(),
                created_at: Utc::now(),
            })?;

        if defect == "post_select_work_item_generation" {
            let work = WorkItemRecord::new("caller-agent", "work", WorkItemState::Open);
            db.work_items().insert_new_with_index_changes(&work, &[])?;
            let mut protocol = db
                .transitions()
                .load_execution_protocol_state_if_initialized("caller-agent")?
                .unwrap();
            protocol.work_items.insert(
                work.id.clone(),
                WorkItemExecutionRecord {
                    source_revision: work.revision,
                    state: WorkItemExecutionState::Runnable {
                        generation: 1,
                        recovery_ref: None,
                    },
                },
            );
            for id in [&fixture.source_attempt_id, &fixture.recovery_attempt_id] {
                let att = protocol.attempts.get_mut(id).unwrap();
                att.binding = ExecutionBinding::WorkItem {
                    work_item_id: work.id.clone(),
                };
                att.admitted_fences.work_item_generation = Some(1);
                att.admitted_fences.work_item_source_revision = Some(work.revision);
            }
            db.transaction(|tx| crate::runtime_db::transitions::persist_state_tx(tx, &protocol))?;
            fixture.recovery_message.work_item_id = Some(work.id.clone());
            db.messages()
                .upsert_many(std::slice::from_ref(&fixture.recovery_message))?;
            for turn in [&mut fixture.source_turn, &mut fixture.recovery_turn] {
                turn.current_work_item_id = Some(work.id.clone());
                turn.owner = Some(TurnOwner::WorkItem {
                    work_item_id: work.id.clone(),
                });
                overwrite_turn_raw(&db, turn)?;
            }
            let mut state = db.agent_states().latest("caller-agent")?.unwrap();
            let binding = state.current_execution_binding.as_mut().unwrap();
            binding.work_item_id = Some(work.id.clone());
            binding.owner = Some(TurnOwner::WorkItem {
                work_item_id: work.id,
            });
            db.agent_states().upsert_for_fixture(&state)?;
        }

        let mut selected_id = fixture.requests[0].id.clone();
        if defect == "unproven_whole_turn_history_member" {
            // An accepted delivery stuffed into source_turn and recovery_turn
            // without anchor or batch+interjected proof must never be inherited.
            let extra = reply_envelope("unproven-history-msg", "target-agent", "caller-agent");
            let extra = append_input(&db, &extra)?;
            let mut delivery = accepted_reply_delivery(&extra, "target-agent", "unproven-extra")?;
            delivery.state = AgentMessageDeliveryState::Consumed;
            db.transaction(|tx| insert_delivery_tx(tx, &delivery))?;
            fixture.source_turn.input_message_ids.push(extra.id.clone());
            fixture
                .recovery_turn
                .input_message_ids
                .push(extra.id.clone());
            overwrite_turn_raw(&db, &fixture.source_turn)?;
            overwrite_turn_raw(&db, &fixture.recovery_turn)?;
            selected_id = extra.id;
        }

        // Prepare valid selection first so we can also test enqueue-time revalidation.
        let pre_selected = if defect != "unproven_whole_turn_history_member" {
            Some(prepare_reply_in_turn(
                &db,
                &fixture.recovery_turn.turn_id,
                "target-agent",
                Some(&selected_id),
                false,
                &format!("pre-{defect}"),
            )?)
        } else {
            None
        };

        match defect {
            "no_open_attempt" => {
                let protocol = db
                    .transitions()
                    .load_execution_protocol_state_if_initialized("caller-agent")?
                    .unwrap();
                let settled = settle_execution(
                    &protocol,
                    &SettleExecution {
                        outcome: ExecutionOutcomeRecord {
                            outcome_id: "outcome:settled-recovery".into(),
                            attempt_id: fixture.recovery_attempt_id.clone(),
                            outcome: ExecutionOutcome::Conversation(ConversationOutcome::Replied),
                            created_at: Utc::now().to_rfc3339(),
                        },
                    },
                )
                .map_err(anyhow::Error::msg)?
                .state;
                db.transaction(|tx| {
                    crate::runtime_db::transitions::persist_state_tx(tx, &settled)
                })?;
            }
            "terminal_recovery_turn" | "post_select_turn_terminal" => {
                fixture.recovery_turn.terminal = Some(TurnTerminalSummary {
                    kind: TurnTerminalKind::Completed,
                    reason: None,
                    no_brief_reason: None,
                    completed_at: Utc::now(),
                    duration_ms: 1,
                });
                db.turn_records().upsert(&fixture.recovery_turn)?;
            }
            "untrusted_recovery_directive" => {
                fixture.recovery_message.admission_context =
                    Some(AdmissionContext::ControlAuthenticated);
                fixture.recovery_turn.trigger =
                    Some(TurnTriggerSummary::from_message(&fixture.recovery_message));
                db.messages()
                    .upsert_many(std::slice::from_ref(&fixture.recovery_message))?;
                overwrite_turn_raw(&db, &fixture.recovery_turn)?;
            }
            "mismatched_source_refs" => {
                fixture
                    .recovery_message
                    .source_refs
                    .insert("source_turn_id".into(), "other-turn".into());
                db.messages()
                    .upsert_many(std::slice::from_ref(&fixture.recovery_message))?;
            }
            "mismatched_causation" => {
                fixture.recovery_message.causation_id = Some("other-msg".into());
                db.messages()
                    .upsert_many(std::slice::from_ref(&fixture.recovery_message))?;
            }
            "non_recoverable_completed"
            | "non_recoverable_aborted"
            | "non_recoverable_interrupted" => {
                let kind = match defect {
                    "non_recoverable_completed" => TurnTerminalKind::Completed,
                    "non_recoverable_aborted" => TurnTerminalKind::Aborted,
                    _ => TurnTerminalKind::Interrupted,
                };
                fixture.source_turn.terminal.as_mut().unwrap().kind = kind;
                fixture.recovery_message.metadata.as_mut().unwrap()["provider_recovery"]
                    ["source_terminal_kind"] = serde_json::to_value(kind)?;
                overwrite_turn_raw(&db, &fixture.source_turn)?;
                db.messages()
                    .upsert_many(std::slice::from_ref(&fixture.recovery_message))?;
            }
            "provider_failure_disguised_as_interrupted_replay" => {
                // Attempt to disguise a settled provider failure as an Interrupted replay.
                let mut protocol = db
                    .transitions()
                    .load_execution_protocol_state_if_initialized("caller-agent")?
                    .unwrap();
                let att = protocol
                    .attempts
                    .get_mut(&fixture.recovery_attempt_id)
                    .unwrap();
                att.source_message_id = Some(selected_id.clone());
                att.source.identity = ExecutionSourceIdentity::InternalFollowup {
                    message_id: selected_id.clone(),
                };
                db.transaction(|tx| {
                    crate::runtime_db::transitions::persist_state_tx(tx, &protocol)
                })?;
                fixture.recovery_turn.replay = Some(TurnReplayProvenance {
                    source_message_id: selected_id.clone(),
                    source_turn_id: fixture.source_turn.turn_id.clone(),
                    reason: "interrupted_queue_claim_reentry".into(),
                    prior_terminal: fixture.source_turn.terminal.clone(),
                });
                overwrite_turn_raw(&db, &fixture.recovery_turn)?;
                seed_reply_binding(
                    &db,
                    &fixture.recovery_turn.turn_id,
                    &fixture.recovery_attempt_id,
                    &selected_id,
                )?;
            }
            "interrupted_attempt_disguised_as_provider_failure" => {
                db.transaction(|tx| {
                    let payload: String = tx.query_row(
                        "SELECT payload_json FROM execution_protocol_attempts
                         WHERE agent_id = 'caller-agent' AND attempt_id = ?1",
                        [&fixture.source_attempt_id],
                        |row| row.get(0),
                    )?;
                    let mut prior: ExecutionAttempt = serde_json::from_str(&payload)?;
                    prior.state = ExecutionAttemptState::Interrupted;
                    tx.execute(
                        "UPDATE execution_protocol_attempts
                         SET lifecycle_state = 'interrupted', payload_json = ?1
                         WHERE agent_id = 'caller-agent' AND attempt_id = ?2",
                        params![serde_json::to_string(&prior)?, fixture.source_attempt_id],
                    )?;
                    Ok(())
                })?;
            }
            "ambiguous_predecessor" => {
                db.transaction(|tx| {
                    let payload: String = tx.query_row(
                        "SELECT payload_json FROM execution_protocol_attempts
                         WHERE agent_id = 'caller-agent' AND attempt_id = ?1",
                        [&fixture.source_attempt_id],
                        |row| row.get(0),
                    )?;
                    let mut twin: ExecutionAttempt = serde_json::from_str(&payload)?;
                    twin.attempt_id = "ambiguous-second-predecessor".into();
                    twin.terminal_outcome_id = Some("outcome:ambiguous-second".into());
                    let outcome = ExecutionOutcomeRecord {
                        outcome_id: "outcome:ambiguous-second".into(),
                        attempt_id: twin.attempt_id.clone(),
                        outcome: ExecutionOutcome::Conversation(ConversationOutcome::Replied),
                        created_at: Utc::now().to_rfc3339(),
                    };
                    tx.execute(
                        "INSERT INTO execution_protocol_attempts
                         (agent_id, attempt_id, lifecycle_state, source_identity_json,
                          source_generation, recovery_of_attempt_id, terminal_outcome_id, payload_json)
                         VALUES ('caller-agent', ?1, 'settled', ?2, ?3, NULL, ?4, ?5)",
                        params![
                            twin.attempt_id,
                            serde_json::to_string(&twin.source.identity)?,
                            twin.source.generation,
                            twin.terminal_outcome_id,
                            serde_json::to_string(&twin)?,
                        ],
                    )?;
                    tx.execute(
                        "INSERT INTO execution_protocol_outcomes
                         (agent_id, outcome_id, attempt_id, payload_json)
                         VALUES ('caller-agent', ?1, ?2, ?3)",
                        params![
                            outcome.outcome_id,
                            twin.attempt_id,
                            serde_json::to_string(&outcome)?,
                        ],
                    )?;
                    Ok(())
                })?;
            }
            "missing_recovery_of_attempt_link" | "wrong_predecessor_attempt" => {
                let mut protocol = db
                    .transitions()
                    .load_execution_protocol_state_if_initialized("caller-agent")?
                    .unwrap();
                protocol
                    .attempts
                    .get_mut(&fixture.recovery_attempt_id)
                    .unwrap()
                    .recovery_of_attempt_id =
                    (defect == "wrong_predecessor_attempt").then(|| "nonexistent-attempt".into());
                db.transaction(|tx| {
                    crate::runtime_db::transitions::persist_state_tx(tx, &protocol)
                })?;
            }
            "wrong_owner" => {
                fixture.source_turn.owner = Some(TurnOwner::WorkItem {
                    work_item_id: "other-work".into(),
                });
                overwrite_turn_raw(&db, &fixture.source_turn)?;
            }
            "missing_current_turn_admission" => {
                fixture
                    .recovery_turn
                    .input_message_ids
                    .retain(|id| id != &selected_id);
                overwrite_turn_raw(&db, &fixture.recovery_turn)?;
            }
            "unproven_whole_turn_history_member" => {}
            "unsettled_root_queue_entry" => {
                db.transaction(|tx| {
                    tx.execute(
                        "UPDATE queue_entries
                         SET status = 'aborted',
                             payload_json = json_set(payload_json, '$.status', 'aborted')
                         WHERE agent_id = 'caller-agent' AND message_id = ?1",
                        [&selected_id],
                    )?;
                    Ok(())
                })?;
            }
            "foreign_delivery_activation" => {
                let mut delivery = db
                    .agent_message_deliveries()
                    .latest_for_message(&selected_id)?
                    .unwrap();
                delivery.activation_id = Some("foreign-activation".into());
                db.transaction(|tx| replace_delivery_tx(tx, &delivery))?;
            }
            "copied_routing_metadata_without_delivery" => {
                db.transaction(|tx| {
                    tx.execute(
                        "DELETE FROM agent_message_deliveries WHERE message_id = ?1",
                        [&selected_id],
                    )?;
                    Ok(())
                })?;
            }
            "old_source_turn_selector" => {}
            "post_select_stop" => {
                let mut state = db.agent_states().latest("caller-agent")?.unwrap();
                state.status = AgentStatus::Stopped;
                db.agent_states().upsert_for_fixture(&state)?;
            }
            "post_select_identity_revision" => {
                let mut identity = db.agent_identities().latest("caller-agent")?.unwrap();
                identity.revision += 1;
                db.agent_identities().upsert(&identity)?;
            }
            "post_select_work_item_generation" => {
                let stale_work = WorkItemExecutionRecord {
                    source_revision: 1,
                    state: WorkItemExecutionState::Runnable {
                        generation: 2,
                        recovery_ref: None,
                    },
                };
                let stale_payload = serde_json::to_string(&stale_work)?;
                db.transaction(|tx| {
                    tx.execute(
                        "UPDATE execution_protocol_work_items
                         SET payload_json = ?1
                         WHERE agent_id = 'caller-agent'",
                        [&stale_payload],
                    )?;
                    Ok(())
                })?;
            }
            "post_select_activation_replaced" => {
                let protocol = db
                    .transitions()
                    .load_execution_protocol_state_if_initialized("caller-agent")?
                    .unwrap();
                let mut next = interrupt_execution(
                    &protocol,
                    &InterruptExecution {
                        attempt_id: fixture.recovery_attempt_id.clone(),
                        outcome_id: "outcome:replaced".into(),
                        reason: "replace".into(),
                        interrupted_at: Utc::now().to_rfc3339(),
                    },
                )
                .map_err(anyhow::Error::msg)?
                .state;
                db.transaction(|tx| crate::runtime_db::transitions::persist_state_tx(tx, &next))?;
                let mut replacement = protocol.attempts[&fixture.recovery_attempt_id].clone();
                replacement.attempt_id = "replacement-recovery-activation".into();
                replacement.recovery_of_attempt_id = Some(fixture.recovery_attempt_id.clone());
                next.attempts
                    .insert(replacement.attempt_id.clone(), replacement.clone());
                db.transaction(|tx| crate::runtime_db::transitions::persist_state_tx(tx, &next))?;
                seed_reply_binding(
                    &db,
                    &fixture.recovery_turn.turn_id,
                    &replacement.attempt_id,
                    &fixture.recovery_message.id,
                )?;
            }
            "post_select_route_tampered" => {
                fixture.requests[0]
                    .routing_context
                    .as_mut()
                    .unwrap()
                    .correlation_id = Some("tampered".into());
                db.messages().upsert_many(&fixture.requests)?;
            }
            _ => unreachable!("{defect}"),
        }

        let query_turn = if defect == "old_source_turn_selector" {
            &fixture.source_turn.turn_id
        } else {
            &fixture.recovery_turn.turn_id
        };
        if defect != "post_select_activation_replaced" {
            let err = prepare_reply_in_turn(
                &db,
                query_turn,
                "target-agent",
                Some(&selected_id),
                false,
                &format!("after-{defect}"),
            )
            .err()
            .with_context(|| format!("{defect} must reject reply route selection"))?;
            assert_eq!(
                describe_runtime_error(&err).code,
                "agent_reply_context_invalid",
                "{defect}: {err}"
            );
        }

        if let Some(mut pre) = pre_selected {
            if defect == "old_source_turn_selector" {
                pre.record.caller.current_turn_id = Some(fixture.source_turn.turn_id.clone());
            }
            let err = db
                .transitions()
                .commit_delivery_admission(&admission_command(&pre), &pre.record)
                .err()
                .with_context(|| format!("{defect} must fail enqueue revalidation"))?;
            let desc = describe_runtime_error(&err);
            assert_eq!(desc.code, "agent_reply_context_invalid", "{defect}: {err}");
            if defect == "post_select_activation_replaced" {
                // Must not leak eligible IDs of the replacement activation.
                assert!(
                    !desc
                        .recovery_hint
                        .as_deref()
                        .unwrap_or_default()
                        .contains(&selected_id),
                    "replacement activation leaked route ID in hint: {:?}",
                    desc.recovery_hint
                );
            }
            assert!(
                db.agent_message_deliveries()
                    .latest(&pre.record.delivery_id)?
                    .is_none(),
                "{defect} must not persist delivery record"
            );
            assert!(
                db.queue_entries().latest(&pre.message.id)?.is_none(),
                "{defect} must not enqueue message"
            );
        }
    }
    Ok(())
}

#[test]
fn reply_selector_diagnostics_distinguish_execution_membership_and_route_eligibility_without_leaking(
) -> Result<()> {
    let (_dir, db) = runtime_db()?;
    // 1. Seed a turn with:
    //    - local eligible route M0
    //    - remote invocation M_remote (must never leak in local hints)
    //    - current-turn task_result TR (present in turn, ineligible)
    //    - historical accepted local agent message M_hist (not in current turn)
    //    - foreign agent accepted local agent message M_foreign
    let (mut turn, inputs) = seed_reply_turn(&db, &["sender-a", "remote-invoke"])?;
    let local_id = inputs[0].id.clone();
    let remote_id = inputs[1].id.clone();

    let mut task_result = MessageEnvelope::new(
        "caller-agent",
        MessageKind::TaskResult,
        MessageOrigin::Task {
            task_id: "task-1".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "task done".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::TaskRejoin,
        AdmissionContext::RuntimeOwned,
    );
    task_result.id = "current-turn-task-result".into();
    task_result.turn_id = Some(turn.turn_id.clone());
    let task_result = db.messages().append_with_index_changes(&task_result, &[])?;
    turn.input_message_ids.push(task_result.id.clone());
    db.turn_records().upsert(&turn)?;

    let mut hist_msg = reply_envelope("historical-accepted-msg", "sender-a", "caller-agent");
    hist_msg.turn_id = Some("older-turn".into());
    let hist_msg = append_input(&db, &hist_msg)?;
    let hist_delivery = accepted_reply_delivery(&hist_msg, "sender-a", "hist-key")?;
    db.transaction(|tx| insert_delivery_tx(tx, &hist_delivery))?;

    let mut foreign_msg = reply_envelope("foreign-agent-msg", "sender-a", "other-agent");
    foreign_msg.agent_id = "other-agent".into();
    foreign_msg.turn_id = Some("other-agent-turn".into());
    let foreign_msg = append_input(&db, &foreign_msg)?;
    let foreign_delivery = accepted_reply_delivery(&foreign_msg, "sender-a", "foreign-key")?;
    db.transaction(|tx| insert_delivery_tx(tx, &foreign_delivery))?;

    // Not-in-current-turn cases: nonexistent ID, historical accepted ID, and foreign ID
    // must produce the exact same reason & hint (snapshot-only, no historical probing, no remote leak).
    let mut non_member_snapshots = Vec::new();
    for bad_id in [
        "msg_does_not_exist",
        hist_msg.id.as_str(),
        foreign_msg.id.as_str(),
    ] {
        let err = db
            .agent_message_deliveries()
            .resolve_reply_context(
                "caller-agent",
                Some(&turn.turn_id),
                Some(bad_id),
                "sender-a",
                false,
            )
            .err()
            .context("non-member selector must fail")?;
        let desc = describe_runtime_error(&err);
        assert_eq!(desc.code, "agent_reply_context_invalid");
        assert_eq!(
            desc.operator_message,
            "reply_context_id is not in the current turn's admitted inputs"
        );
        assert_eq!(
            desc.recovery_hint.as_deref(),
            Some(format!("eligible local reply_context_id in this turn: {local_id}").as_str())
        );
        assert!(!desc.recovery_hint.as_deref().unwrap().contains(&remote_id));
        assert!(!desc
            .recovery_hint
            .as_deref()
            .unwrap()
            .contains(&task_result.id));
        non_member_snapshots.push((desc.operator_message, desc.recovery_hint));
    }
    assert_eq!(non_member_snapshots[0], non_member_snapshots[1]);
    assert_eq!(non_member_snapshots[1], non_member_snapshots[2]);

    // In-current-turn but ineligible cases: task_result and remote invocation.
    for ineligible_id in [task_result.id.as_str(), remote_id.as_str()] {
        let err = db
            .agent_message_deliveries()
            .resolve_reply_context(
                "caller-agent",
                Some(&turn.turn_id),
                Some(ineligible_id),
                "sender-a",
                false,
            )
            .err()
            .context("ineligible member selector must fail")?;
        let desc = describe_runtime_error(&err);
        assert_eq!(desc.code, "agent_reply_context_invalid");
        assert_eq!(
            desc.operator_message,
            "selected input is present in the current turn but has no eligible local agent-message reply route"
        );
        assert_eq!(
            desc.recovery_hint.as_deref(),
            Some(format!("eligible local reply_context_id in this turn: {local_id}").as_str())
        );
        assert!(!desc.recovery_hint.as_deref().unwrap().contains(&remote_id));
    }

    // No valid live execution case (wrong expected turn or terminal turn).
    let no_exec_err = db
        .agent_message_deliveries()
        .resolve_reply_context(
            "caller-agent",
            Some("nonexistent-turn"),
            Some(&local_id),
            "sender-a",
            false,
        )
        .err()
        .context("missing live execution must fail")?;
    let no_exec_desc = describe_runtime_error(&no_exec_err);
    assert_eq!(no_exec_desc.code, "agent_reply_context_invalid");
    assert_eq!(
        no_exec_desc.operator_message,
        "no live canonical execution is available for agent-message reply routing"
    );
    assert!(
        !no_exec_desc
            .recovery_hint
            .as_deref()
            .unwrap_or_default()
            .contains(&local_id),
        "no-execution diagnostic must not leak route IDs"
    );

    // 2. Pure task_result or operator_prompt anchor, with and without a legitimate live-batched agent request,
    //    verified both in normal turn and after model_lineage_recovery.
    for (anchor_kind, across_recovery) in [
        (MessageKind::TaskResult, false),
        (MessageKind::OperatorPrompt, false),
        (MessageKind::TaskResult, true),
        (MessageKind::OperatorPrompt, true),
    ] {
        let (_dir, db) = runtime_db()?;
        db.agent_identities().upsert(&AgentIdentityRecord::new(
            "caller-agent",
            AgentKind::Named,
            AgentVisibility::Private,
            AgentOwnership::SelfOwned,
            AgentProfilePreset::PublicNamed,
            None,
            None,
        ))?;
        db.agent_states()
            .upsert_for_fixture(&AgentState::new("caller-agent"))?;
        let work = WorkItemRecord::new("caller-agent", "anchor-kind-work", WorkItemState::Open);
        db.work_items().insert_new_with_index_changes(&work, &[])?;

        let mut anchor = match anchor_kind {
            MessageKind::TaskResult => MessageEnvelope::new(
                "caller-agent",
                MessageKind::TaskResult,
                MessageOrigin::Task {
                    task_id: "anchor-task".into(),
                },
                AuthorityClass::RuntimeInstruction,
                Priority::Normal,
                MessageBody::Text {
                    text: "task result anchor".into(),
                },
            )
            .with_admission(
                MessageDeliverySurface::TaskRejoin,
                AdmissionContext::RuntimeOwned,
            ),
            MessageKind::OperatorPrompt => MessageEnvelope::new(
                "caller-agent",
                MessageKind::OperatorPrompt,
                MessageOrigin::Operator {
                    actor_id: None,
                    actor_display_name: None,
                },
                AuthorityClass::OperatorInstruction,
                Priority::Normal,
                MessageBody::Text {
                    text: "operator prompt anchor".into(),
                },
            ),
            _ => unreachable!(),
        };
        anchor.id = "non-agent-anchor".into();
        anchor.work_item_id = Some(work.id.clone());
        anchor.turn_id = Some("anchor-turn-0".into());
        let anchor = db.messages().append_with_index_changes(&anchor, &[])?;

        let fences = db
            .transitions()
            .load_execution_authority_fences("caller-agent")?;
        let attempt0 = ExecutionAttempt {
            input_projection: None,
            attempt_id: "anchor-attempt-0".into(),
            agent_id: "caller-agent".into(),
            source_message_id: Some(anchor.id.clone()),
            source: ExecutionSource {
                identity: ExecutionSourceIdentity::QueueMessage {
                    message_id: anchor.id.clone(),
                },
                generation: anchor.message_seq.unwrap(),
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
                source_revision: anchor.message_seq.unwrap(),
                work_item_source_revision: Some(work.revision),
                work_item_generation: Some(1),
                rejoin: None,
                agent_control_revision: fences.agent_control_revision,
                host_registry_revision: fences.host_registry_revision,
            },
            state: ExecutionAttemptState::Open,
            run_id: None,
            turn_id: anchor.turn_id.clone(),
            recovery_of_attempt_id: None,
            terminal_outcome_id: None,
            admitted_at: Utc::now().to_rfc3339(),
            terminal_at: None,
        };
        let mut protocol = ExecutionProtocolState {
            agent_id: "caller-agent".into(),
            attempts: [(attempt0.attempt_id.clone(), attempt0.clone())].into(),
            work_items: [(
                work.id.clone(),
                WorkItemExecutionRecord {
                    source_revision: work.revision,
                    state: WorkItemExecutionState::Runnable {
                        generation: 1,
                        recovery_ref: None,
                    },
                },
            )]
            .into(),
            outcomes: Default::default(),
        };
        db.transaction(|tx| crate::runtime_db::transitions::persist_state_tx(tx, &protocol))?;

        let mut turn0 = TurnRecord::new("caller-agent", "anchor-turn-0", 1);
        turn0.current_work_item_id = Some(work.id.clone());
        turn0.owner = Some(TurnOwner::WorkItem {
            work_item_id: work.id.clone(),
        });
        turn0.trigger = Some(TurnTriggerSummary::from_message(&anchor));
        turn0.input_message_ids = vec![anchor.id.clone()];
        db.turn_records().upsert(&turn0)?;

        let bind_work_turn = |db: &RuntimeDb,
                              turn_id: &str,
                              activation_id: &str,
                              source_id: &str|
         -> Result<()> {
            let mut state = db.agent_states().latest("caller-agent")?.unwrap();
            state.status = AgentStatus::AwakeRunning;
            state.current_turn_id = Some(turn_id.into());
            state.current_execution_binding = Some(crate::types::WorkItemExecutionBinding {
                    activation_id: Some(activation_id.into()),
                    admission_provenance: Some(
                        crate::types::ExecutionAdmissionProvenance::Canonical {
                            scenario_class: crate::domain::scheduler::SchedulerScenarioClass::WorkItemAutonomousContinuation,
                            activation_id: activation_id.into(),
                        },
                    ),
                    source_message_id: source_id.into(),
                    turn_id: turn_id.into(),
                    owner: Some(TurnOwner::WorkItem {
                        work_item_id: work.id.clone(),
                    }),
                    work_item_id: Some(work.id.clone()),
                    claimed_work_revision: Some(work.revision),
                });
            db.agent_states().upsert_for_fixture(&state)
        };
        bind_work_turn(&db, &turn0.turn_id, &attempt0.attempt_id, &anchor.id)?;

        // Empty-set diagnostic when only the non-agent anchor is present.
        let empty_err = db
            .agent_message_deliveries()
            .resolve_reply_context(
                "caller-agent",
                Some(&turn0.turn_id),
                Some(&anchor.id),
                "peer-sender",
                false,
            )
            .err()
            .context("non-agent anchor must fail")?;
        let empty_desc = describe_runtime_error(&empty_err);
        assert_eq!(empty_desc.code, "agent_reply_context_invalid");
        assert_eq!(
            empty_desc.recovery_hint.as_deref(),
            Some("no eligible local reply_context_id in this turn")
        );

        // Now attach a legitimate live agent request alongside the non-agent anchor.
        let mut peer_req = request("paired-agent-req", "peer question");
        peer_req.target_agent_id = "caller-agent".into();
        peer_req.correlation_id = Some("corr-paired".into());
        let mut sender = peer_caller();
        sender.caller_principal = "agent:peer-sender".into();
        sender.caller_agent_id = Some("peer-sender".into());
        let mut prepared_req = AgentMessageDeliveryService::prepare(peer_req, sender)?;
        prepared_req.message.work_item_id = Some(work.id.clone());
        admit_commit(&db, &prepared_req)?;
        let req_msg = db
            .messages()
            .by_id(Some("caller-agent"), &prepared_req.message.id)?
            .unwrap();
        let mut req_queue = db.queue_entries().latest(&req_msg.id)?.unwrap();
        req_queue.status = QueueEntryStatus::Interjected;
        turn0.input_message_ids.push(req_msg.id.clone());
        turn0.live_input_batches.push(LiveInputBatchRecord {
            safe_point: LiveInputSafePoint::new(attempt0.attempt_id.clone(), 2),
            activation_id: attempt0.attempt_id.clone(),
            cutoff: Utc::now(),
            max_items: 8,
            max_bytes: 24 * 1024,
            rendered_bytes: 4,
            result_identities: Vec::new(),
            ordinary_message_ids: vec![req_msg.id.clone()],
            items: vec![IdleInputBatchItem {
                message_id: req_msg.id.clone(),
                source_ref: format!("message:{}", req_msg.id),
                rendered: "item".into(),
            }],
        });
        db.transitions().commit_queue(&QueueTransitionCommand {
            agent_id: "caller-agent".into(),
            operation: QueueOperation::Interject,
            mutation: QueueMutation::Consume(req_queue),
            scheduler_claim_work_item: None,
            agent_state: None,
            message_evidence: Vec::new(),
            transcript_entries: Vec::new(),
            turn_record: Some(turn0.clone()),
            audit_events: Vec::new(),
            notify_scheduler: false,
            fault: None,
            brief_evidence: Vec::new(),
        })?;

        let active_turn_id = if across_recovery {
            turn0.terminal = Some(TurnTerminalSummary {
                kind: TurnTerminalKind::DeferredToFallback,
                reason: Some("fallback".into()),
                no_brief_reason: None,
                completed_at: Utc::now(),
                duration_ms: 5,
            });
            db.turn_records().upsert(&turn0)?;
            protocol = settle_execution(
                &protocol,
                &SettleExecution {
                    outcome: ExecutionOutcomeRecord {
                        outcome_id: "outcome:anchor-0".into(),
                        attempt_id: attempt0.attempt_id.clone(),
                        outcome: ExecutionOutcome::WorkItem(WorkItemOutcome::Continue),
                        created_at: Utc::now().to_rfc3339(),
                    },
                },
            )
            .map_err(anyhow::Error::msg)?
            .state;
            db.transaction(|tx| crate::runtime_db::transitions::persist_state_tx(tx, &protocol))?;
            let recovery = build_recovery_directive_message(
                "caller-agent",
                "anchor-recovery-1",
                &anchor.id,
                &turn0.turn_id,
                &anchor.id,
                TurnTerminalKind::DeferredToFallback,
                Some(work.id.clone()),
            );
            let recovery = db.messages().append_with_index_changes(&recovery, &[])?;
            let mut attempt1 = attempt0.clone();
            attempt1.attempt_id = "anchor-attempt-1".into();
            attempt1.source_message_id = Some(recovery.id.clone());
            attempt1.source = ExecutionSource {
                identity: ExecutionSourceIdentity::RuntimeRecovery {
                    recovery_id: recovery.id.clone(),
                },
                generation: recovery.message_seq.unwrap(),
            };
            attempt1.admitted_fences.source_revision = recovery.message_seq.unwrap();
            attempt1.turn_id = None;
            attempt1.recovery_of_attempt_id = Some(attempt0.attempt_id.clone());
            protocol.work_items.get_mut(&work.id).unwrap().state =
                WorkItemExecutionState::Runnable {
                    generation: 1,
                    recovery_ref: Some("outcome:anchor-0".into()),
                };
            protocol = admit_execution(
                &protocol,
                &AdmitExecution {
                    attempt: attempt1.clone(),
                },
            )
            .map_err(anyhow::Error::msg)?
            .state;
            db.transaction(|tx| crate::runtime_db::transitions::persist_state_tx(tx, &protocol))?;
            let mut turn1 = TurnRecord::new("caller-agent", "anchor-turn-1", 2);
            turn1.current_work_item_id = Some(work.id.clone());
            turn1.owner = Some(TurnOwner::WorkItem {
                work_item_id: work.id.clone(),
            });
            turn1.trigger = Some(TurnTriggerSummary::from_message(&recovery));
            turn1.input_message_ids =
                vec![recovery.id.clone(), anchor.id.clone(), req_msg.id.clone()];
            db.turn_records().upsert(&turn1)?;
            bind_work_turn(&db, &turn1.turn_id, &attempt1.attempt_id, &recovery.id)?;
            turn1.turn_id
        } else {
            turn0.turn_id
        };

        // Anchor itself remains rejected, and hint points to the paired agent request ID.
        let anchor_err = db
            .agent_message_deliveries()
            .resolve_reply_context(
                "caller-agent",
                Some(&active_turn_id),
                Some(&anchor.id),
                "peer-sender",
                false,
            )
            .err()
            .context("non-agent anchor with paired request must fail")?;
        let anchor_desc = describe_runtime_error(&anchor_err);
        assert_eq!(anchor_desc.code, "agent_reply_context_invalid");
        assert_eq!(
            anchor_desc.operator_message,
            "selected input is present in the current turn but has no eligible local agent-message reply route"
        );
        assert_eq!(
            anchor_desc.recovery_hint.as_deref(),
            Some(
                format!(
                    "eligible local reply_context_id in this turn: {}",
                    req_msg.id
                )
                .as_str()
            )
        );

        // Selecting the paired agent request ID succeeds!
        let resolved = db
            .agent_message_deliveries()
            .resolve_reply_context(
                "caller-agent",
                Some(&active_turn_id),
                Some(&req_msg.id),
                "peer-sender",
                false,
            )?
            .context("paired agent request must be selectable")?;
        assert_eq!(resolved.routing_context.message_id, req_msg.id);
        assert_eq!(
            resolved.routing_context.correlation_id.as_deref(),
            Some("corr-paired")
        );
    }
    Ok(())
}

#[derive(Default)]
struct OfflineRecoveryReplyObservations {
    peer_b_calls: usize,
    peer_b_handle: Option<RuntimeHandle>,
    unrelated_old_message_id: Option<String>,
    request_message_id: Option<String>,
    live_recovery_turn: Option<TurnRecord>,
    second_recovery_message_id: Option<String>,
    invalid_old_tool_output: Option<String>,
    invalid_trigger_tool_output: Option<String>,
    valid_reply_tool_output: Option<String>,
}

#[derive(Clone)]
struct OfflineRecoveryReplyProvider {
    state: Arc<Mutex<OfflineRecoveryReplyObservations>>,
}

#[async_trait]
impl AgentProvider for OfflineRecoveryReplyProvider {
    async fn complete_turn(&self, request: ProviderTurnRequest) -> Result<ProviderTurnResponse> {
        let agent_id = request
            .prompt_frame
            .cache
            .as_ref()
            .map(|cache| cache.agent_id.as_str())
            .unwrap_or("default");
        if agent_id != "peer-b" {
            return StubProvider::new("ack").complete_turn(request).await;
        }

        let (call_index, peer_b, old_id, req_id) = {
            let mut guard = self.state.lock().unwrap();
            guard.peer_b_calls += 1;
            (
                guard.peer_b_calls,
                guard.peer_b_handle.clone(),
                guard.unrelated_old_message_id.clone(),
                guard.request_message_id.clone(),
            )
        };

        match call_index {
            // Turn 1 on peer-b: unrelated request from peer-c settles normally.
            1 => {
                StubProvider::new("handled unrelated request")
                    .complete_turn(request)
                    .await
            }
            // Turn 2 on peer-b (original turn for M from default): provider fails -> R1.
            2 => Err(DeferredFallbackProvider::failure(
                "openai/gpt-5.4",
                "anthropic/claude-sonnet-4-6",
            )),
            // Turn 3 on peer-b (first model_lineage_recovery R1): consecutive provider failure -> R2.
            3 => Err(DeferredFallbackProvider::failure(
                "anthropic/claude-sonnet-4-6",
                "google/gemini-2.5-pro",
            )),
            // Turn 4, round 1 (live second model_lineage_recovery R2): capture live TurnRecord,
            // then test negative selector (old unrelated message ID).
            4 => {
                let peer_b = peer_b.expect("peer-b handle");
                let agent_state = peer_b.agent_state().await?;
                let live_turn_id = agent_state
                    .current_turn_id
                    .as_deref()
                    .context("live recovery turn id")?;
                let live_turn = peer_b
                    .storage()
                    .read_turn_by_id(live_turn_id)?
                    .context("live recovery turn record")?;
                let trigger_id = agent_state
                    .current_execution_binding
                    .as_ref()
                    .context("live execution binding")?
                    .source_message_id
                    .clone();
                {
                    let mut guard = self.state.lock().unwrap();
                    guard.live_recovery_turn = Some(live_turn);
                    guard.second_recovery_message_id = Some(trigger_id);
                }
                Ok(ProviderTurnResponse {
                    normalized_token_usage: None,
                    blocks: vec![ModelBlock::ToolUse {
                        id: "call-invalid-old".into(),
                        name: "SendAgentMessage".into(),
                        kind: Default::default(),
                        provider_data: None,
                        input: json!({
                            "agent_id": "peer-c",
                            "message": "must fail for unrelated old id",
                            "reply_context_id": old_id.expect("old message id"),
                        }),
                    }],
                    stop_reason: Some("tool_use".into()),
                    input_tokens: 10,
                    output_tokens: 5,
                    cache_usage: None,
                    provider_message_id: None,
                    provider_request_id: None,
                    request_diagnostics: None,
                })
            }
            // Turn 4, round 2: capture old-ID rejection, then test selecting recovery trigger R2.
            5 => {
                let tool_output = extract_last_tool_result_text(&request);
                let r2_id = {
                    let mut guard = self.state.lock().unwrap();
                    guard.invalid_old_tool_output = Some(tool_output);
                    guard
                        .second_recovery_message_id
                        .clone()
                        .expect("second recovery message id")
                };
                Ok(ProviderTurnResponse {
                    normalized_token_usage: None,
                    blocks: vec![ModelBlock::ToolUse {
                        id: "call-invalid-trigger".into(),
                        name: "SendAgentMessage".into(),
                        kind: Default::default(),
                        provider_data: None,
                        input: json!({
                            "agent_id": "peer-a",
                            "message": "must fail when selecting R2",
                            "reply_context_id": r2_id,
                        }),
                    }],
                    stop_reason: Some("tool_use".into()),
                    input_tokens: 10,
                    output_tokens: 5,
                    cache_usage: None,
                    provider_message_id: None,
                    provider_request_id: None,
                    request_diagnostics: None,
                })
            }
            // Turn 4, round 3: capture R2 rejection, then reply to default selecting M!
            6 => {
                let tool_output = extract_last_tool_result_text(&request);
                {
                    let mut guard = self.state.lock().unwrap();
                    guard.invalid_trigger_tool_output = Some(tool_output);
                }
                Ok(ProviderTurnResponse {
                    normalized_token_usage: None,
                    blocks: vec![ModelBlock::ToolUse {
                        id: "call-valid-reply".into(),
                        name: "SendAgentMessage".into(),
                        kind: Default::default(),
                        provider_data: None,
                        input: json!({
                            "agent_id": "peer-a",
                            "message": "authenticated reply from recovered turn",
                            "reply_context_id": req_id.expect("request M id"),
                        }),
                    }],
                    stop_reason: Some("tool_use".into()),
                    input_tokens: 10,
                    output_tokens: 5,
                    cache_usage: None,
                    provider_message_id: None,
                    provider_request_id: None,
                    request_diagnostics: None,
                })
            }
            // Turn 4, round 4: capture SendAgentMessage success and finish recovery turn.
            7 => {
                let tool_output = extract_last_tool_result_text(&request);
                {
                    let mut guard = self.state.lock().unwrap();
                    guard.valid_reply_tool_output = Some(tool_output);
                }
                StubProvider::new("provider recovery turn settled")
                    .complete_turn(request)
                    .await
            }
            other => anyhow::bail!("unexpected peer-b provider call #{other}"),
        }
    }

    fn select_model_lineage(
        &self,
        _: &crate::config::ModelRouteRef,
    ) -> Option<Arc<dyn AgentProvider>> {
        Some(Arc::new(self.clone()))
    }
}

fn extract_last_tool_result_text(request: &ProviderTurnRequest) -> String {
    request
        .conversation
        .iter()
        .rev()
        .find_map(|msg| match msg {
            ConversationMessage::UserToolResults(results) => results.last().map(|block| {
                serde_json::to_string(block).unwrap_or_else(|_| block.content.clone())
            }),
            _ => None,
        })
        .unwrap_or_default()
}

async fn wait_until_idle(runtime: &RuntimeHandle) {
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let state = runtime.agent_state().await.unwrap();
            let entries = runtime.storage().latest_queue_entries().unwrap();
            if state.current_run_id.is_none()
                && entries.iter().all(|entry| {
                    !matches!(
                        entry.status,
                        QueueEntryStatus::Queued
                            | QueueEntryStatus::Dequeued
                            | QueueEntryStatus::Interrupted
                    )
                })
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("agent runtime did not settle within timeout");
}

#[tokio::test]
async fn real_offline_provider_recovery_turn_delivers_authenticated_reply_and_isolates_consecutive_recoveries(
) -> Result<()> {
    let home = tempfile::tempdir()?;
    std::fs::write(
        home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )?;
    let mut config = crate::test_env::load_fixture_config(home.path())?;
    config.user_home_dir = Some(home.path().to_path_buf());

    let observations = Arc::new(Mutex::new(OfflineRecoveryReplyObservations::default()));
    let provider = OfflineRecoveryReplyProvider {
        state: observations.clone(),
    };
    let host = RuntimeHost::new_with_provider(config, Arc::new(provider))?;
    let creator = host.default_runtime().await?;
    for peer_id in ["peer-a", "peer-b", "peer-c"] {
        creator
            .agent_creation_service()
            .create(CreateAgentRequest {
                execution_driver: None,
                acp_model: None,
                agent_id: peer_id.into(),
                name: None,
                template: None,
                initial_message: None,
                authority_class: AuthorityClass::OperatorInstruction,
                model_resolution: Some(AgentModelResolution {
                    requested: None,
                    resolved_provider: "openai".into(),
                    resolved_model: "gpt-5.4".into(),
                    resolved_parameters: None,
                    resolution_status: AgentModelResolutionStatus::Inherited,
                    policy_notes: Vec::new(),
                }),
                lineage_parent_agent_id: None,
                inherit_parent_runtime: true,
            })
            .await?;
    }
    let agent_a = host.get_public_agent("peer-a").await?;
    let peer_b = host.get_public_agent("peer-b").await?;
    let peer_c = host.get_public_agent("peer-c").await?;
    observations.lock().unwrap().peer_b_handle = Some(peer_b.clone());

    // Step 1: peer-c sends an earlier unrelated request M_old to peer-b and peer-b finishes it.
    let old_receipt = peer_c
        .agent_messaging_service()
        .send(
            AgentMessageSendRequest {
                target_agent_id: "peer-b".into(),
                content: MessageBody::Text {
                    text: "earlier unrelated request".into(),
                },
                client_idempotency_key: "peer-c-old".into(),
                correlation_id: Some("corr-old-unrelated".into()),
                causation_id: None,
                requested_priority: None,
                forward: false,
                reply_context_id: None,
            },
            AuthorityClass::RuntimeInstruction,
        )
        .await?;
    let old_message_id = old_receipt.message_id.context("old message id")?;
    observations.lock().unwrap().unrelated_old_message_id = Some(old_message_id.clone());
    wait_until_idle(&peer_b).await;

    // Step 2: default (agent-a) sends request M to peer-b.
    // Peer-b fails T0 -> R1 fails T1 -> R2 succeeds on T2 and replies to M BEFORE T2 ends.
    let req_receipt = agent_a
        .agent_messaging_service()
        .send(
            AgentMessageSendRequest {
                target_agent_id: "peer-b".into(),
                content: MessageBody::Text {
                    text: "please answer M".into(),
                },
                client_idempotency_key: "agent-a-request-m".into(),
                correlation_id: Some("corr-6193-live".into()),
                causation_id: None,
                requested_priority: None,
                forward: false,
                reply_context_id: None,
            },
            AuthorityClass::OperatorInstruction,
        )
        .await?;
    assert_eq!(req_receipt.outcome, AgentMessageDeliveryOutcome::Accepted);
    let request_m_id = req_receipt.message_id.context("request M id")?;
    let original_m_envelope = peer_b
        .storage()
        .read_message_by_id(&request_m_id)?
        .context("durable M envelope before execution")?;
    let original_m_delivery = host
        .runtime_db()
        .agent_message_deliveries()
        .latest(&req_receipt.delivery_id)?
        .context("durable M delivery")?;
    let original_chain_id = original_m_delivery
        .message_chain_id
        .clone()
        .context("M chain id")?;
    observations.lock().unwrap().request_message_id = Some(request_m_id.clone());

    wait_until_idle(&peer_b).await;
    wait_until_idle(&agent_a).await;
    wait_until_idle(&peer_c).await;

    let (
        live_turn,
        r2_id,
        invalid_old_output,
        invalid_trigger_output,
        valid_reply_output,
        total_calls,
    ) = {
        let guard = observations.lock().unwrap();
        (
            guard
                .live_recovery_turn
                .clone()
                .context("captured live recovery turn")?,
            guard
                .second_recovery_message_id
                .clone()
                .context("captured R2 id")?,
            guard
                .invalid_old_tool_output
                .clone()
                .context("captured invalid old tool result")?,
            guard
                .invalid_trigger_tool_output
                .clone()
                .context("captured invalid R2 tool result")?,
            guard
                .valid_reply_tool_output
                .clone()
                .context("captured valid reply tool result")?,
            guard.peer_b_calls,
        )
    };
    assert_eq!(total_calls, 7);

    // Verify live vs terminal TurnRecord snapshot on T2:
    let terminal_turn = peer_b
        .storage()
        .read_turn_by_id(&live_turn.turn_id)?
        .context("terminal recovery turn record")?;
    assert!(
        live_turn.terminal.is_none(),
        "SendAgentMessage ran while recovery turn was live and non-terminal"
    );
    assert!(live_turn.replay.is_none());
    assert!(live_turn.idle_input_batch.is_none());
    assert!(live_turn.live_input_batches.is_empty());
    assert!(
        live_turn.input_message_ids.contains(&r2_id)
            && live_turn.input_message_ids.contains(&request_m_id),
        "verified recovery handoff must durably attach M before tool execution: {:?}",
        live_turn.input_message_ids
    );
    assert!(
        !live_turn.input_message_ids.contains(&old_message_id),
        "consecutive recoveries must not leak earlier unrelated turn inputs: {:?}",
        live_turn.input_message_ids
    );
    assert_eq!(
        terminal_turn.terminal.as_ref().map(|t| t.kind),
        Some(TurnTerminalKind::Completed)
    );
    // Live vs terminal difference: input_message_ids are identical (M was NOT backfilled only at terminal);
    // only terminal summary, produced briefs, and tool_execution_ids are populated at settlement.
    assert_eq!(live_turn.input_message_ids, terminal_turn.input_message_ids);
    assert!(live_turn.tool_execution_ids.is_empty());
    assert_eq!(terminal_turn.tool_execution_ids.len(), 3);

    // Verify actual B -> A delivery succeeded with full reply routing, correlation, and chain inheritance:
    let parsed_valid_tool: crate::provider::ToolResultBlock =
        serde_json::from_str(&valid_reply_output).context("parse valid ToolResultBlock")?;
    assert!(
        !parsed_valid_tool.is_error,
        "SendAgentMessage(reply_context_id=M) failed in live recovery turn despite M in live_turn.input_message_ids={:?}: {valid_reply_output}",
        live_turn.input_message_ids
    );
    let parsed_valid_content: serde_json::Value =
        serde_json::from_str(&parsed_valid_tool.content).context("parse SendAgentMessage JSON")?;
    assert_eq!(parsed_valid_content["status"], "success");
    assert_eq!(parsed_valid_content["result"]["outcome"], "accepted");

    // Verify negative live tool diagnostics and zero silent fallback to peer-c:
    assert!(
        invalid_old_output.contains("agent_reply_context_invalid")
            && invalid_old_output.contains("not in the current turn's admitted inputs")
            && invalid_old_output.contains(&format!(
                "eligible local reply_context_id in this turn: {request_m_id}"
            ))
            && !invalid_old_output.contains(&r2_id),
        "unexpected old-ID diagnostic: {invalid_old_output}"
    );
    assert!(
        invalid_trigger_output.contains("agent_reply_context_invalid")
            && invalid_trigger_output
                .contains("present in the current turn but has no eligible local")
            && invalid_trigger_output.contains(&format!(
                "eligible local reply_context_id in this turn: {request_m_id}"
            ))
            && !invalid_trigger_output.contains(&old_message_id),
        "unexpected R2-trigger diagnostic: {invalid_trigger_output}"
    );
    assert!(
        host.runtime_db()
            .agent_message_deliveries()
            .first_accepted_from_sender_after("peer-c", "peer-b", 0)?
            .is_none(),
        "explicit invalid reply_context_id must never silently degrade to a direct send"
    );
    let reply_delivery = host
        .runtime_db()
        .agent_message_deliveries()
        .first_accepted_from_sender_after("peer-a", "peer-b", 0)?
        .context("delivered B -> A reply record")?;
    assert_eq!(
        reply_delivery.outcome,
        AgentMessageDeliveryOutcome::Accepted
    );
    assert_eq!(reply_delivery.target_agent_id, "peer-a");
    assert_eq!(
        reply_delivery.message_chain_id.as_deref(),
        Some(original_chain_id.as_str())
    );
    let reply_route = reply_delivery
        .routing_context
        .as_ref()
        .context("reply routing_context")?;
    assert_eq!(reply_route.sender_agent_id.as_deref(), Some("peer-b"));
    assert_eq!(reply_route.recipient_agent_id, "peer-a");
    assert_eq!(reply_route.reply_to_agent_id.as_deref(), Some("peer-b"));
    assert_eq!(
        reply_route.in_reply_to_message_id.as_deref(),
        Some(request_m_id.as_str())
    );
    assert_eq!(
        reply_route.correlation_id.as_deref(),
        Some("corr-6193-live")
    );
    let delivered_reply_msg = agent_a
        .storage()
        .read_message_by_id(reply_delivery.message_id.as_deref().unwrap())?
        .context("delivered reply envelope on agent-a")?;
    assert_eq!(
        delivered_reply_msg.causation_id.as_deref(),
        Some(request_m_id.as_str())
    );
    assert_eq!(
        delivered_reply_msg.routing_context.as_ref(),
        Some(reply_route)
    );

    // Verify original consumed delivery M was not invalidated or re-consumed and ingress was not rewritten:
    let settled_m_delivery = host
        .runtime_db()
        .agent_message_deliveries()
        .latest(&req_receipt.delivery_id)?
        .context("settled M delivery")?;
    assert_eq!(
        settled_m_delivery.state,
        AgentMessageDeliveryState::Consumed
    );
    assert_eq!(
        peer_b
            .storage()
            .read_message_by_id(&request_m_id)?
            .context("M envelope after recovery")?,
        original_m_envelope
    );

    host.shutdown().await?;
    Ok(())
}

#[test]
fn provider_recovery_mixed_idle_and_live_batches_bind_proof_per_batch_and_revalidate_at_enqueue(
) -> Result<()> {
    for defect in [
        "invalid_idle_activation_with_valid_live_batch",
        "invalid_idle_anchor_with_valid_live_batch",
        "invalid_idle_first_item_with_valid_live_batch",
        "invalid_live_activation_with_valid_idle_batch",
        "idle_member_cannot_borrow_live_delivery_association",
        "invalid_idle_plus_unaccepted_live_duplicate_rejected",
    ] {
        let (_dir, db) = runtime_db()?;
        // Seed root anchor M0 (requests[0]) + idle follower A (requests[1]) on source_turn.
        let mut fixture = seed_provider_recovered_turn(
            &db,
            &["sender-root", "sender-idle"],
            false,
            TurnTerminalKind::DeferredToFallback,
        )?;
        db.agent_identities().upsert(&AgentIdentityRecord::new(
            "sender-live",
            AgentKind::Named,
            AgentVisibility::Private,
            AgentOwnership::SelfOwned,
            AgentProfilePreset::PublicNamed,
            None,
            None,
        ))?;
        let mut live_sender_state = AgentState::new("sender-live");
        live_sender_state.status = AgentStatus::AwakeIdle;
        db.agent_states().upsert_for_fixture(&live_sender_state)?;
        for sender in ["sender-root", "sender-idle", "sender-live"] {
            db.agent_canonical_relations()
                .upsert_message_policy(&AgentMessagePolicyRecord {
                    agent_id: sender.into(),
                    revision: 1,
                    default_effect: AgentPolicyEffect::Allow,
                    rules: Vec::new(),
                    created_at: Utc::now(),
                })?;
        }

        // Also attach a valid live follower B on the SAME source_turn (mixed idle + live batches).
        let mut live_req = request("mixed-live-b", "live follower in source turn");
        live_req.target_agent_id = "caller-agent".into();
        live_req.correlation_id = Some("corr-live-b".into());
        let mut sender_b = peer_caller();
        sender_b.caller_principal = "agent:sender-live".into();
        sender_b.caller_agent_id = Some("sender-live".into());
        let mut prepared_b = AgentMessageDeliveryService::prepare(live_req, sender_b)?;
        prepared_b.message.turn_id = Some("source-live-ingress-b".into());
        admit_commit(&db, &prepared_b)?;
        let msg_b = db
            .messages()
            .by_id(Some("caller-agent"), &prepared_b.message.id)?
            .unwrap();
        let now = Utc::now();
        db.queue_entries().upsert(&QueueEntryRecord {
            message_id: msg_b.id.clone(),
            agent_id: "caller-agent".into(),
            priority: msg_b.priority.clone(),
            status: QueueEntryStatus::Interjected,
            created_at: now,
            updated_at: now,
        })?;
        let mut delivery_b = db
            .agent_message_deliveries()
            .latest_for_message(&msg_b.id)?
            .context("delivery B")?;
        delivery_b.state = AgentMessageDeliveryState::Consumed;
        db.transaction(|tx| replace_delivery_tx(tx, &delivery_b))?;

        fixture.source_turn.input_message_ids.push(msg_b.id.clone());
        fixture
            .source_turn
            .live_input_batches
            .push(LiveInputBatchRecord {
                safe_point: LiveInputSafePoint::new(fixture.source_attempt_id.clone(), 1),
                activation_id: fixture.source_attempt_id.clone(),
                cutoff: now,
                max_items: 8,
                max_bytes: 24 * 1024,
                rendered_bytes: 4,
                result_identities: Vec::new(),
                ordinary_message_ids: vec![msg_b.id.clone()],
                items: vec![IdleInputBatchItem {
                    message_id: msg_b.id.clone(),
                    source_ref: format!("message:{}", msg_b.id),
                    rendered: "live-b".into(),
                }],
            });
        fixture
            .recovery_turn
            .input_message_ids
            .push(msg_b.id.clone());
        overwrite_turn_raw(&db, &fixture.source_turn)?;
        overwrite_turn_raw(&db, &fixture.recovery_turn)?;

        let root_id = fixture.requests[0].id.clone();
        let idle_a_id = fixture.requests[1].id.clone();
        let live_b_id = msg_b.id.clone();

        // Pre-select both A and B while both batches are valid so enqueue-time
        // revalidation is exercised against a previously prepared reply.
        let pre_selected_a = prepare_reply_in_turn(
            &db,
            &fixture.recovery_turn.turn_id,
            "sender-idle",
            Some(&idle_a_id),
            false,
            &format!("pre-a-{defect}"),
        )?;
        let pre_selected_b = prepare_reply_in_turn(
            &db,
            &fixture.recovery_turn.turn_id,
            "sender-live",
            Some(&live_b_id),
            false,
            &format!("pre-b-{defect}"),
        )?;

        let (
            rejected_id,
            rejected_target,
            pre_rejected,
            surviving_id,
            surviving_target,
            surviving_corr,
        ) = match defect {
            "invalid_idle_activation_with_valid_live_batch" => {
                fixture
                    .source_turn
                    .idle_input_batch
                    .as_mut()
                    .unwrap()
                    .activation_id = Some("foreign-activation".into());
                overwrite_turn_raw(&db, &fixture.source_turn)?;
                (
                    idle_a_id.clone(),
                    "sender-idle",
                    pre_selected_a,
                    live_b_id.clone(),
                    "sender-live",
                    "corr-live-b",
                )
            }
            "invalid_idle_anchor_with_valid_live_batch" => {
                fixture
                    .source_turn
                    .idle_input_batch
                    .as_mut()
                    .unwrap()
                    .anchor_message_id = idle_a_id.clone();
                overwrite_turn_raw(&db, &fixture.source_turn)?;
                (
                    idle_a_id.clone(),
                    "sender-idle",
                    pre_selected_a,
                    live_b_id.clone(),
                    "sender-live",
                    "corr-live-b",
                )
            }
            "invalid_idle_first_item_with_valid_live_batch" => {
                fixture
                    .source_turn
                    .idle_input_batch
                    .as_mut()
                    .unwrap()
                    .items
                    .swap(0, 1);
                overwrite_turn_raw(&db, &fixture.source_turn)?;
                (
                    idle_a_id.clone(),
                    "sender-idle",
                    pre_selected_a,
                    live_b_id.clone(),
                    "sender-live",
                    "corr-live-b",
                )
            }
            "invalid_live_activation_with_valid_idle_batch" => {
                fixture.source_turn.live_input_batches[0].activation_id =
                    "foreign-activation".into();
                overwrite_turn_raw(&db, &fixture.source_turn)?;
                (
                    live_b_id.clone(),
                    "sender-live",
                    pre_selected_b,
                    idle_a_id.clone(),
                    "sender-idle",
                    "correlation-1",
                )
            }
            "idle_member_cannot_borrow_live_delivery_association" => {
                // Stamp idle follower A with a non-turn ingress ID and a live-only
                // delivery binding; the sibling live batch for B must not let A pass.
                let mut msg_a = db
                    .messages()
                    .by_id(Some("caller-agent"), &idle_a_id)?
                    .unwrap();
                msg_a.turn_id = Some("idle-provisional-ingress".into());
                db.messages().upsert_many(std::slice::from_ref(&msg_a))?;
                let mut del_a = db
                    .agent_message_deliveries()
                    .latest_for_message(&idle_a_id)?
                    .unwrap();
                del_a.activation_id = Some(fixture.source_attempt_id.clone());
                del_a.turn_id = Some(fixture.source_turn.turn_id.clone());
                db.transaction(|tx| replace_delivery_tx(tx, &del_a))?;
                (
                    idle_a_id.clone(),
                    "sender-idle",
                    pre_selected_a,
                    live_b_id.clone(),
                    "sender-live",
                    "corr-live-b",
                )
            }
            "invalid_idle_plus_unaccepted_live_duplicate_rejected" => {
                // A appears in both an invalid-activation idle batch and a valid-activation
                // live batch, but A's delivery lacks `accepted_at` (illegal for live batches).
                fixture
                    .source_turn
                    .idle_input_batch
                    .as_mut()
                    .unwrap()
                    .activation_id = Some("foreign-activation".into());
                fixture.source_turn.live_input_batches[0]
                    .ordinary_message_ids
                    .push(idle_a_id.clone());
                fixture.source_turn.live_input_batches[0]
                    .items
                    .push(IdleInputBatchItem {
                        message_id: idle_a_id.clone(),
                        source_ref: format!("message:{idle_a_id}"),
                        rendered: "dup-a".into(),
                    });
                overwrite_turn_raw(&db, &fixture.source_turn)?;
                let mut del_a = db
                    .agent_message_deliveries()
                    .latest_for_message(&idle_a_id)?
                    .unwrap();
                del_a.accepted_at = None;
                db.transaction(|tx| replace_delivery_tx(tx, &del_a))?;
                (
                    idle_a_id.clone(),
                    "sender-idle",
                    pre_selected_a,
                    live_b_id.clone(),
                    "sender-live",
                    "corr-live-b",
                )
            }
            _ => unreachable!("{defect}"),
        };

        // 1) Rejected member fails selection and is omitted from recovery_hint.
        let select_err = prepare_reply_in_turn(
            &db,
            &fixture.recovery_turn.turn_id,
            rejected_target,
            Some(&rejected_id),
            false,
            &format!("after-select-{defect}"),
        )
        .err()
        .with_context(|| format!("{defect}: {rejected_id} must be rejected at selection"))?;
        let select_desc = describe_runtime_error(&select_err);
        assert_eq!(select_desc.code, "agent_reply_context_invalid", "{defect}");
        assert_eq!(
            select_desc.operator_message,
            "selected input is present in the current turn but has no eligible local agent-message reply route",
            "{defect}"
        );
        let hint = select_desc.recovery_hint.as_deref().unwrap_or_default();
        assert!(
            !hint.contains(&rejected_id),
            "{defect}: hint leaked rejected member {rejected_id}: {hint}"
        );
        assert!(
            hint.contains(&root_id),
            "{defect}: hint missing root: {hint}"
        );
        assert!(
            hint.contains(&surviving_id),
            "{defect}: hint missing surviving batch member {surviving_id}: {hint}"
        );

        // 2) Previously prepared reply on the invalidated batch member fails enqueue revalidation.
        let enqueue_err = db
            .transitions()
            .commit_delivery_admission(&admission_command(&pre_rejected), &pre_rejected.record)
            .err()
            .with_context(|| format!("{defect}: {rejected_id} must fail enqueue revalidation"))?;
        let enqueue_desc = describe_runtime_error(&enqueue_err);
        assert_eq!(enqueue_desc.code, "agent_reply_context_invalid", "{defect}");
        assert!(
            !enqueue_desc
                .recovery_hint
                .as_deref()
                .unwrap_or_default()
                .contains(&rejected_id),
            "{defect}: enqueue hint leaked rejected member: {:?}",
            enqueue_desc.recovery_hint
        );
        assert!(
            db.agent_message_deliveries()
                .latest(&pre_rejected.record.delivery_id)?
                .is_none(),
            "{defect}: rejected delivery must not persist"
        );
        assert!(
            db.queue_entries()
                .latest(&pre_rejected.message.id)?
                .is_none(),
            "{defect}: rejected message must not enqueue"
        );

        // 3) Surviving sibling batch member in the valid batch still prepares and enqueues cleanly.
        let surviving_prepared = prepare_reply_in_turn(
            &db,
            &fixture.recovery_turn.turn_id,
            surviving_target,
            Some(&surviving_id),
            false,
            &format!("surviving-{defect}"),
        )?;
        let surviving_route = surviving_prepared
            .message
            .routing_context
            .as_ref()
            .context("surviving routing_context")?;
        assert_eq!(
            surviving_route.in_reply_to_message_id.as_deref(),
            Some(surviving_id.as_str()),
            "{defect}"
        );
        assert_eq!(
            surviving_route.correlation_id.as_deref(),
            Some(surviving_corr),
            "{defect}"
        );
        let committed = db.transitions().commit_delivery_admission(
            &admission_command(&surviving_prepared),
            &surviving_prepared.record,
        )?;
        assert_eq!(
            committed
                .delivery_receipt
                .context("surviving receipt")?
                .outcome,
            AgentMessageDeliveryOutcome::Accepted,
            "{defect}"
        );
    }
    Ok(())
}

#[test]
fn targeted_recovery_protocol_source_message_lookup_uses_two_column_expression_index() -> Result<()>
{
    let (_dir, db) = runtime_db()?;
    let _fixture = seed_provider_recovered_turn(
        &db,
        &["target-agent"],
        false,
        TurnTerminalKind::DeferredToFallback,
    )?;
    let explain_sql = format!(
        "EXPLAIN QUERY PLAN {}",
        super::super::provider_recovery_routes::ATTEMPTS_BY_SOURCE_MESSAGE_SQL
    );
    let check_plan = |phase: &str| -> Result<()> {
        let conn = db.connection()?;
        let mut stmt = conn.prepare(&explain_sql)?;
        let details = stmt
            .query_map(params!["caller-agent", "msg-probe"], |row| {
                row.get::<_, String>(3)
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        assert!(
            details.iter().any(|detail| {
                detail.contains("SEARCH execution_protocol_attempts USING INDEX ")
                    && (detail.contains("idx_execution_protocol_source_message")
                        || detail.contains("idx_execution_attempt_source_run"))
                    && detail.contains("(agent_id=? AND <expr>=?)")
            }),
            "{phase}: expected 2-column indexed lookup (agent_id=? AND <expr>=?), got: {details:?}"
        );
        Ok(())
    };
    check_plan("before ANALYZE")?;
    db.connection()?.execute_batch("ANALYZE;")?;
    check_plan("after ANALYZE")?;
    Ok(())
}

#[test]
fn provider_recovery_handles_replayed_predecessors_differing_ingress_hints_and_remote_ambiguity(
) -> Result<()> {
    // 1) Mixed Interrupted -> Replay -> ProviderRecovery sequence with a turn-stamped
    //    batch follower (stamped to the interrupted turn, not the failed replay turn)
    //    and foreign-turn fence preservation.
    {
        let (_dir, db) = runtime_db()?;
        seed_target(&db, AgentStatus::AwakeIdle)?;
        for sender in ["sender-root", "sender-follower"] {
            db.agent_identities().upsert(&AgentIdentityRecord::new(
                sender,
                AgentKind::Named,
                AgentVisibility::Private,
                AgentOwnership::SelfOwned,
                AgentProfilePreset::PublicNamed,
                None,
                None,
            ))?;
            let mut st = AgentState::new(sender);
            st.status = AgentStatus::AwakeIdle;
            db.agent_states().upsert_for_fixture(&st)?;
            db.agent_canonical_relations()
                .upsert_message_policy(&AgentMessagePolicyRecord {
                    agent_id: sender.into(),
                    revision: 1,
                    default_effect: AgentPolicyEffect::Allow,
                    rules: Vec::new(),
                    created_at: Utc::now(),
                })?;
        }

        let (mut interrupted_turn, mut inputs) =
            seed_reply_turn(&db, &["sender-root", "sender-follower"])?;
        let now = Utc::now();
        interrupted_turn.owner = Some(TurnOwner::AgentLifecycle {
            agent_id: "caller-agent".into(),
        });
        // Follower is stamped with the original interrupted turn's ID.
        inputs[1].turn_id = Some(interrupted_turn.turn_id.clone());
        db.messages().upsert_many(&inputs)?;

        // Also seed a third follower stamped with a genuine foreign turn to verify the fence stays intact.
        let mut foreign_follower = reply_envelope(
            "foreign-stamped-follower",
            "sender-follower",
            "caller-agent",
        );
        foreign_follower.turn_id = Some("actual-foreign-turn".into());
        let foreign_follower = append_input(&db, &foreign_follower)?;
        let mut foreign_del =
            accepted_reply_delivery(&foreign_follower, "sender-follower", "foreign-del")?;
        foreign_del.state = AgentMessageDeliveryState::Consumed;
        db.transaction(|tx| insert_delivery_tx(tx, &foreign_del))?;
        db.queue_entries().upsert(&QueueEntryRecord {
            message_id: foreign_follower.id.clone(),
            agent_id: "caller-agent".into(),
            priority: foreign_follower.priority.clone(),
            status: QueueEntryStatus::Interjected,
            created_at: now,
            updated_at: now,
        })?;
        let mut foreign_turn = TurnRecord::new("caller-agent", "actual-foreign-turn", 99);
        foreign_turn.owner = Some(TurnOwner::AgentLifecycle {
            agent_id: "caller-agent".into(),
        });
        db.turn_records().upsert(&foreign_turn)?;

        let all_batch_items: Vec<IdleInputBatchItem> = [&inputs[0], &inputs[1], &foreign_follower]
            .into_iter()
            .map(|m| IdleInputBatchItem {
                message_id: m.id.clone(),
                source_ref: format!("message:{}", m.id),
                rendered: "item".into(),
            })
            .collect();
        interrupted_turn
            .input_message_ids
            .push(foreign_follower.id.clone());
        interrupted_turn.idle_input_batch = Some(IdleInputBatchRecord {
            anchor_message_id: inputs[0].id.clone(),
            activation_id: Some("routing-activation".into()),
            sender_agent_id: "sender-root".into(),
            cutoff: now,
            max_items: 8,
            max_bytes: 24 * 1024,
            rendered_bytes: 4,
            items: all_batch_items,
        });
        interrupted_turn.terminal = Some(TurnTerminalSummary {
            kind: TurnTerminalKind::Interrupted,
            reason: Some("restart".into()),
            no_brief_reason: None,
            completed_at: now,
            duration_ms: 5,
        });
        db.turn_records().upsert(&interrupted_turn)?;

        db.queue_entries().upsert(&QueueEntryRecord {
            message_id: inputs[0].id.clone(),
            agent_id: "caller-agent".into(),
            priority: inputs[0].priority.clone(),
            status: QueueEntryStatus::Processed,
            created_at: now,
            updated_at: now,
        })?;
        db.queue_entries().upsert(&QueueEntryRecord {
            message_id: inputs[1].id.clone(),
            agent_id: "caller-agent".into(),
            priority: inputs[1].priority.clone(),
            status: QueueEntryStatus::Interjected,
            created_at: now,
            updated_at: now,
        })?;
        for (idx, msg) in inputs.iter().enumerate() {
            let mut del = db
                .agent_message_deliveries()
                .latest_for_message(&msg.id)?
                .unwrap();
            del.state = AgentMessageDeliveryState::Consumed;
            if idx == 0 {
                del.activation_id = Some("routing-activation".into());
                del.turn_id = Some(interrupted_turn.turn_id.clone());
            }
            db.transaction(|tx| replace_delivery_tx(tx, &del))?;
        }

        // Interrupt original attempt -> admit replay attempt -> settle replay attempt on provider failure.
        let mut protocol = db
            .transitions()
            .load_execution_protocol_state_if_initialized("caller-agent")?
            .unwrap();
        protocol
            .attempts
            .get_mut("routing-activation")
            .unwrap()
            .turn_id = Some(interrupted_turn.turn_id.clone());
        protocol = interrupt_execution(
            &protocol,
            &InterruptExecution {
                attempt_id: "routing-activation".into(),
                outcome_id: "outcome:int-0".into(),
                reason: "restart".into(),
                interrupted_at: now.to_rfc3339(),
            },
        )
        .map_err(anyhow::Error::msg)?
        .state;
        db.transaction(|tx| crate::runtime_db::transitions::persist_state_tx(tx, &protocol))?;

        let mut replay_attempt = protocol.attempts["routing-activation"].clone();
        replay_attempt.attempt_id = "replay-attempt-1".into();
        replay_attempt.state = ExecutionAttemptState::Open;
        replay_attempt.terminal_outcome_id = None;
        replay_attempt.terminal_at = None;
        replay_attempt.recovery_of_attempt_id = Some("routing-activation".into());
        protocol = admit_execution(
            &protocol,
            &AdmitExecution {
                attempt: replay_attempt.clone(),
            },
        )
        .map_err(anyhow::Error::msg)?
        .state;
        protocol = settle_execution(
            &protocol,
            &SettleExecution {
                outcome: ExecutionOutcomeRecord {
                    outcome_id: "outcome:replay-provider-fail".into(),
                    attempt_id: replay_attempt.attempt_id.clone(),
                    outcome: ExecutionOutcome::Conversation(ConversationOutcome::Replied),
                    created_at: now.to_rfc3339(),
                },
            },
        )
        .map_err(anyhow::Error::msg)?
        .state;
        db.transaction(|tx| crate::runtime_db::transitions::persist_state_tx(tx, &protocol))?;

        // Replayed turn fails with DeferredToFallback without copying idle_input_batch onto itself.
        let mut replay_turn = TurnRecord::new("caller-agent", "replayed-provider-turn-1", 2);
        replay_turn.owner = Some(TurnOwner::AgentLifecycle {
            agent_id: "caller-agent".into(),
        });
        replay_turn.trigger = Some(TurnTriggerSummary::from_message(&inputs[0]));
        replay_turn.input_message_ids = interrupted_turn.input_message_ids.clone();
        replay_turn.replay = Some(TurnReplayProvenance {
            source_message_id: inputs[0].id.clone(),
            source_turn_id: interrupted_turn.turn_id.clone(),
            reason: "interrupted_queue_claim_reentry".into(),
            prior_terminal: interrupted_turn.terminal.clone(),
        });
        replay_turn.terminal = Some(TurnTerminalSummary {
            kind: TurnTerminalKind::DeferredToFallback,
            reason: Some("fallback".into()),
            no_brief_reason: None,
            completed_at: now,
            duration_ms: 10,
        });
        db.turn_records().upsert(&replay_turn)?;

        let rec_msg = build_recovery_directive_message(
            "caller-agent",
            "mixed-rec-msg-2",
            &inputs[0].id,
            &replay_turn.turn_id,
            &inputs[0].id,
            TurnTerminalKind::DeferredToFallback,
            None,
        );
        let rec_msg = db.messages().append_with_index_changes(&rec_msg, &[])?;
        let fences = db
            .transitions()
            .load_execution_authority_fences("caller-agent")?;
        let rec_attempt = ExecutionAttempt {
            input_projection: None,
            attempt_id: "mixed-rec-attempt-2".into(),
            agent_id: "caller-agent".into(),
            source_message_id: Some(rec_msg.id.clone()),
            source: ExecutionSource {
                identity: ExecutionSourceIdentity::RuntimeRecovery {
                    recovery_id: rec_msg.id.clone(),
                },
                generation: rec_msg.message_seq.unwrap(),
            },
            binding: ExecutionBinding::AgentLifecycle {
                agent_id: "caller-agent".into(),
            },
            provenance: ExecutionProvenance {
                origin: ExecutionOrigin::RuntimeRecovery,
                trust: ExecutionTrust::RuntimeInstruction,
                priority: ExecutionPriority::Next,
                correlation_id: None,
                causation_id: Some(inputs[0].id.clone()),
            },
            admitted_fences: AdmittedFences {
                source_revision: rec_msg.message_seq.unwrap(),
                work_item_source_revision: None,
                work_item_generation: None,
                rejoin: None,
                agent_control_revision: fences.agent_control_revision,
                host_registry_revision: fences.host_registry_revision,
            },
            state: ExecutionAttemptState::Open,
            run_id: None,
            turn_id: None,
            recovery_of_attempt_id: Some(replay_attempt.attempt_id.clone()),
            terminal_outcome_id: None,
            admitted_at: now.to_rfc3339(),
            terminal_at: None,
        };
        protocol = admit_execution(
            &protocol,
            &AdmitExecution {
                attempt: rec_attempt.clone(),
            },
        )
        .map_err(anyhow::Error::msg)?
        .state;
        db.transaction(|tx| crate::runtime_db::transitions::persist_state_tx(tx, &protocol))?;

        let mut rec_turn = TurnRecord::new("caller-agent", "mixed-rec-turn-2", 3);
        rec_turn.owner = Some(TurnOwner::AgentLifecycle {
            agent_id: "caller-agent".into(),
        });
        rec_turn.trigger = Some(TurnTriggerSummary::from_message(&rec_msg));
        rec_turn.input_message_ids = std::iter::once(rec_msg.id.clone())
            .chain(replay_turn.input_message_ids.iter().cloned())
            .collect();
        db.turn_records().upsert(&rec_turn)?;
        seed_reply_binding(&db, &rec_turn.turn_id, &rec_attempt.attempt_id, &rec_msg.id)?;

        // Both anchor M0 and turn-stamped follower F from the interrupted turn remain selectable and enqueueable.
        for (id, target, corr) in [
            (&inputs[0].id, "sender-root", "correlation-0"),
            (&inputs[1].id, "sender-follower", "correlation-1"),
        ] {
            let prepared = prepare_reply_in_turn(
                &db,
                &rec_turn.turn_id,
                target,
                Some(id),
                false,
                &format!("mixed-reply-{id}"),
            )?;
            assert_eq!(
                prepared
                    .message
                    .routing_context
                    .as_ref()
                    .unwrap()
                    .correlation_id
                    .as_deref(),
                Some(corr)
            );
            let receipt = db
                .transitions()
                .commit_delivery_admission(&admission_command(&prepared), &prepared.record)?
                .delivery_receipt
                .unwrap();
            assert_eq!(receipt.outcome, AgentMessageDeliveryOutcome::Accepted);
        }

        // Foreign-stamped follower remains rejected by the foreign-turn fence.
        let foreign_err = prepare_reply_in_turn(
            &db,
            &rec_turn.turn_id,
            "sender-follower",
            Some(&foreign_follower.id),
            false,
            "foreign-blocked",
        )
        .err()
        .context("foreign-stamped follower must be rejected")?;
        assert_eq!(
            describe_runtime_error(&foreign_err).code,
            "agent_reply_context_invalid"
        );
    }

    // 2) Legacy preallocation/sender `turn_id` hint on durable root envelope differing from
    //    the settled attempt's `turn_id` (None or actual turn_id), validated through canonical
    //    Message->Turn (`conversation_input_assignments`) and Attempt->Turn evidence.
    for settled_attempt_turn_id in [None, Some("routing-turn")] {
        let (_dir, db) = runtime_db()?;
        let mut fixture = seed_provider_recovered_turn(
            &db,
            &["target-agent"],
            false,
            TurnTerminalKind::DeferredToFallback,
        )?;
        db.agent_canonical_relations()
            .upsert_message_policy(&AgentMessagePolicyRecord {
                agent_id: "target-agent".into(),
                revision: 1,
                default_effect: AgentPolicyEffect::Allow,
                rules: Vec::new(),
                created_at: Utc::now(),
            })?;
        fixture.requests[0].turn_id = Some("legacy-preallocation-hint".into());
        db.messages().upsert_many(&fixture.requests)?;
        db.transaction(|tx| {
            let payload: String = tx.query_row(
                "SELECT payload_json FROM execution_protocol_attempts
                 WHERE agent_id = 'caller-agent' AND attempt_id = ?1",
                [&fixture.source_attempt_id],
                |row| row.get(0),
            )?;
            let mut prior: ExecutionAttempt = serde_json::from_str(&payload)?;
            prior.turn_id = settled_attempt_turn_id.map(str::to_owned);
            tx.execute(
                "UPDATE execution_protocol_attempts SET payload_json = ?1
                 WHERE agent_id = 'caller-agent' AND attempt_id = ?2",
                params![serde_json::to_string(&prior)?, fixture.source_attempt_id],
            )?;
            Ok(())
        })?;

        let root_id = fixture.requests[0].id.clone();
        let prepared = prepare_reply_in_turn(
            &db,
            &fixture.recovery_turn.turn_id,
            "target-agent",
            Some(&root_id),
            false,
            "canonical-assignment-reply",
        )?;
        let receipt = db
            .transitions()
            .commit_delivery_admission(&admission_command(&prepared), &prepared.record)?
            .delivery_receipt
            .unwrap();
        assert_eq!(receipt.outcome, AgentMessageDeliveryOutcome::Accepted);

        // Removing the canonical Message->Turn assignment must reject even if raw hints remain.
        db.transaction(|tx| {
            tx.execute(
                "DELETE FROM conversation_input_assignments WHERE message_id = ?1",
                [&root_id],
            )?;
            Ok(())
        })?;
        let missing_assign_err = prepare_reply_in_turn(
            &db,
            &fixture.recovery_turn.turn_id,
            "target-agent",
            Some(&root_id),
            false,
            "missing-assignment",
        )
        .err()
        .context("missing canonical assignment must fail")?;
        assert_eq!(
            describe_runtime_error(&missing_assign_err).code,
            "agent_reply_context_invalid"
        );
    }

    // 3) Inherited remote invocation alongside a local route preserves local implicit
    //    `agent_reply_context_ambiguous` without leaking the remote ID or altering `reply_remote`.
    {
        let (_dir, db) = runtime_db()?;
        let fixture = seed_provider_recovered_turn(
            &db,
            &["target-agent", "remote-invoke"],
            false,
            TurnTerminalKind::DeferredToFallback,
        )?;
        let local_id = fixture.requests[0].id.clone();
        let remote_id = fixture.requests[1].id.clone();

        // Implicit local reply without selector must stay ambiguous rather than silently picking local_id.
        let ambig_err = prepare_reply_in_turn(
            &db,
            &fixture.recovery_turn.turn_id,
            "target-agent",
            None,
            false,
            "implicit-with-remote",
        )
        .err()
        .context("implicit local reply must be ambiguous when remote invocation is present")?;
        let ambig_desc = describe_runtime_error(&ambig_err);
        assert_eq!(ambig_desc.code, "agent_reply_context_ambiguous");
        assert!(ambig_desc.operator_message.contains(&local_id));
        assert!(
            !ambig_desc.operator_message.contains(&remote_id),
            "ambiguous error must not leak remote invocation ID: {}",
            ambig_desc.operator_message
        );

        // Explicit local reply succeeds; explicit remote ID fails without leaking remote_id in hint;
        // `reply_remote` remains unchanged out of scope.
        let explicit_ok = prepare_reply_in_turn(
            &db,
            &fixture.recovery_turn.turn_id,
            "target-agent",
            Some(&local_id),
            false,
            "explicit-local",
        )?;
        assert_eq!(
            explicit_ok
                .message
                .routing_context
                .unwrap()
                .in_reply_to_message_id
                .as_deref(),
            Some(local_id.as_str())
        );

        let remote_sel_err = prepare_reply_in_turn(
            &db,
            &fixture.recovery_turn.turn_id,
            "target-agent",
            Some(&remote_id),
            false,
            "explicit-remote-as-local",
        )
        .err()
        .context("selecting remote invocation as local reply must fail")?;
        let remote_sel_desc = describe_runtime_error(&remote_sel_err);
        assert_eq!(remote_sel_desc.code, "agent_reply_context_invalid");
        assert_eq!(
            remote_sel_desc.recovery_hint.as_deref(),
            Some(format!("eligible local reply_context_id in this turn: {local_id}").as_str())
        );
        assert!(db
            .agent_message_deliveries()
            .reply_remote(
                "caller-agent",
                &fixture.recovery_turn.turn_id,
                Some(&remote_id),
                "out-of-scope".into(),
            )
            .is_err());
    }
    Ok(())
}
