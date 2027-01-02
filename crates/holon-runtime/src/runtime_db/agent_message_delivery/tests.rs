use super::*;
use crate::{
    domain::execution_protocol::ExecutionBinding,
    runtime::AgentMessageDeliveryService,
    runtime_db::{
        transitions::{QueueMutation, QueueOperation, QueueTransitionCommand},
        RuntimeDb,
    },
    types::{
        AdmissionContext, AgentCanonicalDurability, AgentDurabilityRecord, AgentKind,
        AgentLifecycleAttachment, AgentLifecycleAttachmentRecord, AgentMessageCallerContext,
        AgentMessageDeliveryError, AgentMessageDeliveryOutcome, AgentMessageDeliveryRejectionCode,
        AgentMessageDerivedGrant, AgentMessagePolicyRecord, AgentMessagePolicyRule,
        AgentMessagePrincipalKind, AgentMessageRoutingContext, AgentMessageSendRequest,
        AgentOwnership, AgentPolicyEffect, AgentProfilePreset, AgentState, AgentStatus,
        AgentVisibility, AuthorityClass, MessageBody, MessageDeliverySurface, MessageEnvelope,
        MessageOrigin, Priority, QueueEntryRecord, QueueEntryStatus, TurnOwner,
    },
};
use holon_storage::codec::timestamp;
use tempfile::TempDir;

mod provider_recovery;

fn runtime_db() -> Result<(TempDir, RuntimeDb)> {
    let dir = tempfile::tempdir()?;
    let db = RuntimeDb::open_and_migrate(
        dir.path().join("state/runtime.sqlite"),
        dir.path().join("state/runtime.lock"),
    )?;
    Ok((dir, db))
}

fn seed_target(db: &RuntimeDb, status: AgentStatus) -> Result<()> {
    db.agent_identities().upsert(&AgentIdentityRecord::new(
        "target-agent",
        AgentKind::Named,
        AgentVisibility::Private,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    ))?;
    let mut state = AgentState::new("target-agent");
    state.status = status;
    db.agent_states().upsert_for_fixture(&state)
}

fn caller() -> AgentMessageCallerContext {
    AgentMessageCallerContext {
        caller_principal: "runtime:agent-invocation".into(),
        caller_agent_id: Some("caller-agent".into()),
        principal_kind: AgentMessagePrincipalKind::RuntimeCapability,
        route: "agent_invocation".into(),
        origin: MessageOrigin::Task {
            task_id: "task-delivery".into(),
        },
        authority_class: AuthorityClass::RuntimeInstruction,
        delivery_surface: MessageDeliverySurface::RuntimeSystem,
        admission_context: AdmissionContext::RuntimeOwned,
        current_turn_id: Some("turn-delivery".into()),
        current_task_id: Some("task-delivery".into()),
        current_work_item_id: Some("work-delivery".into()),
        inherited_routing_context: None,
        routing_activation_id: None,
    }
}

fn peer_caller() -> AgentMessageCallerContext {
    AgentMessageCallerContext {
        caller_principal: "agent:caller-agent".into(),
        caller_agent_id: Some("caller-agent".into()),
        principal_kind: AgentMessagePrincipalKind::PeerAgent,
        route: "agent_invocation".into(),
        origin: MessageOrigin::Task {
            task_id: "task-peer-delivery".into(),
        },
        authority_class: AuthorityClass::ExternalEvidence,
        delivery_surface: MessageDeliverySurface::RuntimeSystem,
        admission_context: AdmissionContext::RuntimeOwned,
        current_turn_id: Some("turn-peer-delivery".into()),
        current_task_id: Some("task-peer-delivery".into()),
        current_work_item_id: Some("work-peer-delivery".into()),
        inherited_routing_context: None,
        routing_activation_id: None,
    }
}

fn request(key: &str, text: &str) -> AgentMessageSendRequest {
    AgentMessageSendRequest {
        target_agent_id: "target-agent".into(),
        content: MessageBody::Text { text: text.into() },
        client_idempotency_key: key.into(),
        correlation_id: Some("correlation-delivery".into()),
        causation_id: Some("message-parent".into()),
        requested_priority: Some(Priority::Normal),
        forward: false,
        reply_context_id: None,
    }
}

fn routed_caller() -> AgentMessageCallerContext {
    let mut caller = caller();
    caller.inherited_routing_context = Some(AgentMessageRoutingContext {
        message_id: "incoming-message".into(),
        sender_agent_id: Some("origin-agent".into()),
        recipient_agent_id: "caller-agent".into(),
        reply_to_agent_id: Some("origin-agent".into()),
        correlation_id: Some("correlation-incoming".into()),
        in_reply_to_message_id: None,
        original_sender_agent_id: None,
        original_reply_to_agent_id: None,
    });
    caller
}

fn prepare(key: &str, text: &str) -> Result<crate::runtime::PreparedAgentMessageDelivery> {
    AgentMessageDeliveryService::prepare(request(key, text), caller())
}

fn prepare_from_peer(
    key: &str,
    text: &str,
) -> Result<crate::runtime::PreparedAgentMessageDelivery> {
    AgentMessageDeliveryService::prepare(request(key, text), peer_caller())
}

fn accepted_reply_delivery(
    message: &MessageEnvelope,
    sender: &str,
    key: &str,
) -> Result<AgentMessageDeliveryRecord> {
    let mut source = peer_caller();
    source.caller_principal = format!("agent:{sender}");
    source.caller_agent_id = Some(sender.into());
    source.origin = message.origin.clone();
    source.authority_class = message.authority_class;
    let mut input = request(key, "reply source");
    input.target_agent_id = message.agent_id.clone();
    let mut delivery = AgentMessageDeliveryService::prepare(input, source)?.record;
    // This fixture takes historical envelopes whose label came from the caller.
    delivery.message_authority_version = None;
    delivery.message_id = Some(message.id.clone());
    delivery.routing_context = message.routing_context.clone();
    delivery.outcome = AgentMessageDeliveryOutcome::Accepted;
    delivery.state = AgentMessageDeliveryState::Queued;
    delivery.accepted_at = Some(Utc::now());
    Ok(delivery)
}

fn seed_reply_binding(
    db: &RuntimeDb,
    turn_id: &str,
    activation_id: &str,
    source_id: &str,
) -> Result<()> {
    let mut state = db.agent_states().latest("caller-agent")?.unwrap();
    state.status = AgentStatus::AwakeRunning;
    state.current_turn_id = Some(turn_id.into());
    state.current_execution_binding = Some(crate::types::WorkItemExecutionBinding {
        activation_id: Some(activation_id.into()),
        admission_provenance: Some(crate::types::ExecutionAdmissionProvenance::Canonical {
            scenario_class:
                crate::domain::scheduler::SchedulerScenarioClass::WorkItemAutonomousContinuation,
            activation_id: activation_id.into(),
        }),
        source_message_id: source_id.into(),
        turn_id: turn_id.into(),
        owner: Some(TurnOwner::AgentLifecycle {
            agent_id: "caller-agent".into(),
        }),
        work_item_id: None,
        claimed_work_revision: None,
    });
    db.agent_states().upsert_for_fixture(&state)
}

fn seed_reply_turn(db: &RuntimeDb, senders: &[&str]) -> Result<(TurnRecord, Vec<MessageEnvelope>)> {
    seed_reply_turn_with_trigger(db, senders, 0)
}

fn seed_reply_turn_with_trigger(
    db: &RuntimeDb,
    senders: &[&str],
    trigger_index: usize,
) -> Result<(TurnRecord, Vec<MessageEnvelope>)> {
    seed_reply_turn_with_config(db, senders, trigger_index, |_| {})
}

fn seed_reply_turn_with_config(
    db: &RuntimeDb,
    senders: &[&str],
    trigger_index: usize,
    configure: impl FnOnce(&mut TurnRecord),
) -> Result<(TurnRecord, Vec<MessageEnvelope>)> {
    use crate::domain::execution_protocol::{
        AdmittedFences, ExecutionOrigin, ExecutionPriority, ExecutionProtocolState,
        ExecutionProvenance, ExecutionSource, ExecutionSourceIdentity, ExecutionTrust,
    };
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
    let mut inputs = Vec::new();
    for (index, sender) in senders.iter().enumerate() {
        if matches!(*sender, "remote-invoke" | "remote-send") {
            let identity = db.agent_identities().latest("caller-agent")?.unwrap();
            let mut prepared = crate::host::RuntimeHost::prepare_remote_message(
                "user:owner".into(),
                identity.agent_id,
                identity.incarnation,
                format!("request {index}"),
                Some("caller-agent".into()),
                *sender == "remote-invoke",
            )?;
            prepared.message.turn_id = Some("routing-turn".into());
            prepared.record.message_id = Some(prepared.message.id.clone());
            prepared.record.outcome = AgentMessageDeliveryOutcome::Accepted;
            prepared.record.state = AgentMessageDeliveryState::Queued;
            prepared.record.accepted_at = Some(Utc::now());
            db.transaction(|tx| insert_delivery_tx(tx, &prepared.record))?;
            inputs.push(
                db.messages()
                    .append_with_index_changes(&prepared.message, &[])?,
            );
            continue;
        }
        let mut message = MessageEnvelope::new(
            "caller-agent",
            MessageKind::InternalFollowup,
            MessageOrigin::Task {
                task_id: format!("invoke-{index}"),
            },
            AuthorityClass::ExternalEvidence,
            Priority::Normal,
            MessageBody::Text {
                text: format!("request {index}"),
            },
        )
        .with_admission(
            MessageDeliverySurface::RuntimeSystem,
            AdmissionContext::RuntimeOwned,
        );
        message.turn_id = Some("routing-turn".into());
        message.routing_context = Some(AgentMessageRoutingContext {
            message_id: message.id.clone(),
            sender_agent_id: Some((*sender).into()),
            recipient_agent_id: message.agent_id.clone(),
            reply_to_agent_id: Some((*sender).into()),
            correlation_id: Some(format!("correlation-{index}")),
            in_reply_to_message_id: None,
            original_sender_agent_id: None,
            original_reply_to_agent_id: None,
        });
        let delivery = accepted_reply_delivery(&message, sender, &format!("source-{index}"))?;
        db.transaction(|tx| insert_delivery_tx(tx, &delivery))?;
        inputs.push(db.messages().append_with_index_changes(&message, &[])?);
    }
    let mut turn = TurnRecord::new("caller-agent", "routing-turn", 1);
    turn.trigger = Some(crate::types::TurnTriggerSummary::from_message(
        &inputs[trigger_index],
    ));
    turn.input_message_ids = inputs.iter().map(|message| message.id.clone()).collect();
    configure(&mut turn);
    db.turn_records().upsert(&turn)?;
    let fences = db
        .transitions()
        .load_execution_authority_fences("caller-agent")?;
    let source = &inputs[0];
    let revision = source.message_seq.unwrap();
    let attempt = ExecutionAttempt {
        input_projection: None,
        attempt_id: "routing-activation".into(),
        agent_id: "caller-agent".into(),
        source_message_id: Some(source.id.clone()),
        source: ExecutionSource {
            identity: ExecutionSourceIdentity::InternalFollowup {
                message_id: source.id.clone(),
            },
            generation: revision,
        },
        binding: ExecutionBinding::AgentLifecycle {
            agent_id: "caller-agent".into(),
        },
        provenance: ExecutionProvenance {
            origin: ExecutionOrigin::Task,
            trust: ExecutionTrust::ExternalEvidence,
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
        // Production admission precedes the live turn binding.
        turn_id: None,
        recovery_of_attempt_id: None,
        terminal_outcome_id: None,
        admitted_at: Utc::now().to_rfc3339(),
        terminal_at: None,
    };
    let state = ExecutionProtocolState {
        agent_id: "caller-agent".into(),
        attempts: [(attempt.attempt_id.clone(), attempt)].into(),
        work_items: Default::default(),
        outcomes: Default::default(),
    };
    db.transaction(|tx| crate::runtime_db::transitions::persist_state_tx(tx, &state))?;
    seed_reply_binding(db, &turn.turn_id, "routing-activation", &inputs[0].id)?;
    Ok((turn, inputs))
}

#[test]
fn remote_invocations_settle_only_selected_live_inputs_and_survive_restart() -> Result<()> {
    let (dir, db) = runtime_db()?;
    let (turn, inputs) = seed_reply_turn(
        &db,
        &[
            "remote-invoke",
            "remote-send",
            "remote-invoke",
            "other-peer",
        ],
    )?;
    let handle = |i: usize| {
        inputs[i].metadata.as_ref().unwrap()["agent_message_delivery"]["delivery_id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let repo = db.agent_message_deliveries();
    let reply = |selector: Option<&str>, text: &str| {
        repo.reply_remote("caller-agent", &turn.turn_id, selector, text.into())
    };
    assert!(repo.remote_invocation("user:other", &handle(0))?.is_none());
    assert!(repo.remote_invocation("user:owner", &handle(1))?.is_none());
    assert!(reply(None, "ambiguous").is_err());
    for invalid in [&handle(0), &inputs[1].id, &inputs[3].id] {
        assert!(reply(Some(invalid), "invalid").is_err());
    }
    assert!(repo
        .reply_remote(
            "caller-agent",
            "foreign",
            Some(&inputs[0].id),
            "stale".into()
        )
        .is_err());
    reply(Some(&inputs[2].id), "second")?;
    assert!(reply(Some(&inputs[2].id), "duplicate").is_err());
    assert_eq!(
        repo.remote_invocation("user:owner", &handle(0))?.unwrap()["status"],
        "pending"
    );
    reply(Some(&inputs[0].id), "first")?;
    drop(db);
    let db = RuntimeDb::open_and_migrate(
        dir.path().join("state/runtime.sqlite"),
        dir.path().join("state/runtime.lock"),
    )?;
    let repo = db.agent_message_deliveries();
    for (i, expected) in [(0, "first"), (2, "second")] {
        let result = repo.remote_invocation("user:owner", &handle(i))?.unwrap();
        assert_eq!(result["status"], "replied");
        assert_eq!(result["reply"], expected);
        assert_eq!(result["message_id"], inputs[i].id);
    }
    let mut identity = db.agent_identities().latest("caller-agent")?.unwrap();
    identity.incarnation += 1;
    identity.revision += 1;
    db.agent_identities().upsert(&identity)?;
    assert!(repo.remote_invocation("user:owner", &handle(0))?.is_none());
    Ok(())
}

#[test]
fn remote_invocation_singleton_ignores_one_way_send() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    let (turn, inputs) = seed_reply_turn(&db, &["remote-invoke", "remote-send"])?;
    let result = db.agent_message_deliveries().reply_remote(
        "caller-agent",
        &turn.turn_id,
        None,
        "answer".into(),
    )?;
    assert_eq!(result["reply_context_id"], inputs[0].id);
    let id = inputs[0].metadata.as_ref().unwrap()["agent_message_delivery"]["delivery_id"]
        .as_str()
        .unwrap();
    let repo = db.agent_message_deliveries();
    assert!(repo.remote_invocation("user:owner", id)?.is_some());
    db.agent_canonical_relations()
        .upsert_message_policy(&AgentMessagePolicyRecord {
            agent_id: "caller-agent".into(),
            revision: 2,
            default_effect: AgentPolicyEffect::Deny,
            rules: vec![],
            created_at: Utc::now(),
        })?;
    assert!(repo.remote_invocation("user:owner", id)?.is_none());
    Ok(())
}

#[test]
fn remote_invocation_is_purged_with_target_history() -> Result<()> {
    use crate::runtime_db::agent_deletion_cleanup::{purge_private_history, settle_execution};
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
    let identity = db.agent_identities().latest("caller-agent")?.unwrap();
    let mut delivery = crate::host::RuntimeHost::prepare_remote_message(
        "user:owner".into(),
        identity.agent_id.clone(),
        identity.incarnation,
        "request".into(),
        None,
        true,
    )?;
    delivery.record.message_id = Some(delivery.message.id.clone());
    delivery.record.outcome = AgentMessageDeliveryOutcome::Accepted;
    delivery.record.state = AgentMessageDeliveryState::Queued;
    delivery.record.accepted_at = Some(Utc::now());
    db.transaction(|tx| insert_delivery_tx(tx, &delivery.record))?;
    db.messages()
        .append_with_index_changes(&delivery.message, &[])?;
    let id = &delivery.record.delivery_id;
    assert!(db
        .agent_message_deliveries()
        .remote_invocation("user:owner", id)?
        .is_some());
    db.agent_deletions()
        .begin("caller-agent", identity.revision, "test", false)?;
    settle_execution(&db, "caller-agent", identity.incarnation, Utc::now())?;
    purge_private_history(&db, "caller-agent", identity.incarnation, Utc::now())?;
    db.transaction(|tx| {
        assert!(delivery_by_id(tx, id)?.is_none());
        Ok(())
    })?;
    Ok(())
}

fn prepare_reply(
    db: &RuntimeDb,
    target: &str,
    selector: Option<&str>,
    forward: bool,
    key: &str,
) -> Result<crate::runtime::PreparedAgentMessageDelivery> {
    prepare_reply_in_turn(db, "routing-turn", target, selector, forward, key)
}

fn prepare_reply_in_turn(
    db: &RuntimeDb,
    turn_id: &str,
    target: &str,
    selector: Option<&str>,
    forward: bool,
    key: &str,
) -> Result<crate::runtime::PreparedAgentMessageDelivery> {
    let context = db.agent_message_deliveries().resolve_reply_context(
        "caller-agent",
        Some(turn_id),
        selector,
        target,
        forward,
    )?;
    let mut caller = peer_caller();
    caller.route = "agent_message".into();
    caller.current_turn_id = Some(turn_id.into());
    caller.current_task_id = None;
    caller.current_work_item_id = None;
    caller.inherited_routing_context = context
        .as_ref()
        .map(|context| context.routing_context.clone());
    caller.routing_activation_id = context.map(|context| context.activation_id);
    let mut request = request(key, "answer");
    request.target_agent_id = target.into();
    request.reply_context_id = selector.map(str::to_string);
    request.forward = forward;
    request.correlation_id = None;
    request.causation_id = None;
    AgentMessageDeliveryService::prepare(request, caller)
}

#[test]
fn reply_selector_disambiguates_senders_and_correlations_without_inheriting_direct_sends(
) -> Result<()> {
    for senders in [["sender-a", "sender-b"], ["sender-a", "sender-a"]] {
        let (_dir, db) = runtime_db()?;
        let (_, inputs) = seed_reply_turn(&db, &senders)?;
        for forward in [false, true] {
            let error = prepare_reply(&db, "sender-a", None, forward, "ambiguous")
                .err()
                .expect("multiple routes must reject implicit selection");
            assert_eq!(
                crate::runtime_error::describe_runtime_error(&error).code,
                "agent_reply_context_ambiguous"
            );
            for input in &inputs {
                assert!(error.to_string().contains(&input.id));
            }
        }
        for (index, input) in inputs.iter().enumerate() {
            let prepared = prepare_reply(&db, senders[index], Some(&input.id), false, "reply")?;
            let route = prepared.message.routing_context.unwrap();
            assert_eq!(
                route.in_reply_to_message_id.as_deref(),
                Some(input.id.as_str())
            );
            assert_eq!(route.correlation_id, Some(format!("correlation-{index}")));
            assert_eq!(route.reply_to_agent_id.as_deref(), Some("caller-agent"));
            assert_eq!(
                prepared.message.authority_class,
                AuthorityClass::RuntimeInstruction
            );
            assert_eq!(
                prepared.record.caller.authority_class,
                AuthorityClass::ExternalEvidence
            );
            assert_eq!(
                prepared.message.causation_id.as_deref(),
                Some(input.id.as_str())
            );
        }
        for selector in [None, Some(inputs[0].id.as_str())] {
            let prepared = prepare_reply(&db, "unrelated-agent", selector, false, "direct")?;
            let route = prepared.message.routing_context.unwrap();
            assert_eq!(route.in_reply_to_message_id, None);
            assert_eq!(route.correlation_id, None);
            assert_eq!(route.original_sender_agent_id, None);
        }
        let prepared = prepare_reply(&db, "relay-recipient", Some(&inputs[1].id), true, "relay")?;
        let route = prepared.message.routing_context.unwrap();
        assert_eq!(route.sender_agent_id.as_deref(), Some("caller-agent"));
        assert_eq!(route.reply_to_agent_id.as_deref(), Some(senders[1]));
        assert_eq!(route.original_sender_agent_id.as_deref(), Some(senders[1]));
        assert_eq!(
            route.original_reply_to_agent_id.as_deref(),
            Some(senders[1])
        );
    }
    Ok(())
}

#[test]
fn reply_selector_single_route_compatibility_and_unrouted_inputs() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    let (mut turn, mut inputs) = seed_reply_turn(&db, &["sender-a"])?;
    let id = inputs[0].id.clone();
    let implicit = prepare_reply(&db, "sender-a", None, false, "implicit")?;
    let explicit = prepare_reply(&db, "sender-a", Some(&id), false, "explicit")?;
    assert_eq!(
        implicit
            .message
            .routing_context
            .as_ref()
            .unwrap()
            .in_reply_to_message_id,
        explicit
            .message
            .routing_context
            .as_ref()
            .unwrap()
            .in_reply_to_message_id
    );
    assert!(prepare_reply(&db, "other", None, true, "unique-forward").is_ok());
    let mut newer = inputs[0].clone();
    newer.id = "unrouted-task-result".into();
    newer.kind = MessageKind::TaskResult;
    newer.message_seq = None;
    // A task-result payload cannot mint an agent-message route, even with route-shaped metadata.
    newer.routing_context.as_mut().unwrap().message_id = newer.id.clone();
    let newer = db.messages().append_with_index_changes(&newer, &[])?;
    turn.input_message_ids.push(newer.id.clone());
    db.turn_records().upsert(&turn)?;
    assert!(prepare_reply(&db, "sender-a", None, false, "no-implicit")?
        .message
        .routing_context
        .unwrap()
        .in_reply_to_message_id
        .is_none());
    assert!(prepare_reply(&db, "sender-a", Some(&id), false, "explicit-older").is_ok());
    assert!(prepare_reply(&db, "other", None, true, "no-forward").is_err());
    assert!(prepare_reply(&db, "sender-a", Some(&newer.id), false, "not-agent").is_err());
    inputs[0].routing_context.as_mut().unwrap().message_id = "spoofed".into();
    db.messages().upsert_many(&inputs)?;
    assert!(prepare_reply(&db, "sender-a", Some(&id), false, "invalid-route").is_err());
    Ok(())
}

#[test]
fn reply_selector_requires_matching_accepted_agent_delivery() -> Result<()> {
    for defect in [
        "missing_delivery",
        "rejected",
        "not_accepted",
        "message_id",
        "target",
        "route",
        "sender",
        "principal",
        "missing_agent",
        "empty_agent",
        "operator_principal",
        "capability_principal",
        "external_principal",
        "authority",
        "origin",
        "surface",
        "admission",
        "operator_prompt",
        "task_result",
        "operator_origin",
    ] {
        let (_dir, db) = runtime_db()?;
        seed_target(&db, AgentStatus::AwakeIdle)?;
        let (_, mut inputs) = seed_reply_turn(&db, &["target-agent"])?;
        let input = &mut inputs[0];
        input.authority_class = AuthorityClass::OperatorInstruction;
        let mut delivery = db
            .agent_message_deliveries()
            .latest_for_message(&input.id)?
            .unwrap();
        delivery.caller.authority_class = input.authority_class;
        delivery.message_authority_version = None;
        db.messages().upsert_many(&inputs)?;
        db.transaction(|tx| replace_delivery_tx(tx, &delivery))?;
        let id = inputs[0].id.clone();
        let prepared = prepare_reply(&db, "target-agent", Some(&id), false, "reply")?;
        assert!(delivery.authenticates_agent_message(&inputs[0]), "{defect}");

        match defect {
            "missing_delivery" => {}
            "rejected" => delivery.outcome = AgentMessageDeliveryOutcome::Rejected,
            "not_accepted" => delivery.accepted_at = None,
            "message_id" => delivery.message_id = Some("other-message".into()),
            "target" => delivery.target_agent_id = "other-agent".into(),
            "route" => {
                delivery.routing_context.as_mut().unwrap().correlation_id =
                    Some("other-correlation".into());
            }
            "sender" => delivery.caller.caller_agent_id = Some("other-sender".into()),
            "principal" => delivery.caller.caller_principal = "agent:other-sender".into(),
            "missing_agent" => delivery.caller.caller_agent_id = None,
            "empty_agent" => delivery.caller.caller_agent_id = Some(String::new()),
            "operator_principal" => {
                delivery.caller.principal_kind = AgentMessagePrincipalKind::Operator;
            }
            "capability_principal" => {
                delivery.caller.principal_kind = AgentMessagePrincipalKind::RuntimeCapability;
            }
            "external_principal" => {
                delivery.caller.principal_kind = AgentMessagePrincipalKind::ExternalIngress;
            }
            "authority" => delivery.caller.authority_class = AuthorityClass::ExternalEvidence,
            "origin" => {
                delivery.caller.origin = MessageOrigin::System {
                    subsystem: "other-origin".into(),
                };
            }
            "surface" => {
                delivery.caller.delivery_surface = MessageDeliverySurface::HttpControlPrompt;
            }
            "admission" => {
                delivery.caller.admission_context = AdmissionContext::ControlAuthenticated;
            }
            "operator_prompt" => inputs[0].kind = MessageKind::OperatorPrompt,
            "task_result" => inputs[0].kind = MessageKind::TaskResult,
            "operator_origin" => {
                let origin = MessageOrigin::Operator {
                    actor_id: None,
                    actor_display_name: None,
                };
                inputs[0].origin = origin.clone();
                delivery.caller.origin = origin;
            }
            _ => unreachable!(),
        }
        db.messages().upsert_many(&inputs)?;
        db.transaction(|tx| {
            if defect == "missing_delivery" {
                tx.execute(
                    "DELETE FROM agent_message_deliveries WHERE delivery_id = ?1",
                    [&delivery.delivery_id],
                )?;
                Ok(())
            } else {
                replace_delivery_tx(tx, &delivery)
            }
        })?;
        assert!(
            prepare_reply(&db, "target-agent", Some(&id), false, "invalid").is_err(),
            "{defect}"
        );
        let error = db
            .transitions()
            .commit_delivery_admission(&admission_command(&prepared), &prepared.record)
            .err()
            .with_context(|| format!("{defect} must fail transaction revalidation"))?;
        assert!(
            error.to_string().contains("selected route"),
            "{defect}: {error}"
        );
        assert!(db
            .agent_message_deliveries()
            .latest(&prepared.record.delivery_id)?
            .is_none());
    }
    Ok(())
}

#[test]
fn reply_selector_rejects_unknown_foreign_and_unadmitted_sources() -> Result<()> {
    for defect in [
        "unknown",
        "not_admitted",
        "foreign_agent",
        "foreign_turn",
        "recipient",
        "surface",
        "admission",
        "origin",
        "expected_turn",
    ] {
        let (_dir, db) = runtime_db()?;
        let (mut turn, inputs) = seed_reply_turn(&db, &["sender-a"])?;
        let mut candidate = inputs[0].clone();
        candidate.id = format!("selector-proof-{defect}");
        candidate.message_seq = None;
        let route = candidate.routing_context.as_mut().unwrap();
        route.message_id = candidate.id.clone();
        route.sender_agent_id = Some("sender-b".into());
        route.reply_to_agent_id = Some("sender-b".into());
        let delivery = accepted_reply_delivery(&candidate, "sender-b", defect)?;
        db.transaction(|tx| insert_delivery_tx(tx, &delivery))?;
        let route = candidate.routing_context.as_mut().unwrap();
        match defect {
            "foreign_agent" => {
                candidate.agent_id = "foreign-agent".into();
                candidate.turn_id = Some("foreign-turn".into());
                route.recipient_agent_id = "foreign-agent".into();
            }
            "foreign_turn" => candidate.turn_id = Some("foreign-turn".into()),
            "recipient" => route.recipient_agent_id = "other".into(),
            "surface" => candidate.delivery_surface = None,
            "admission" => candidate.admission_context = None,
            "origin" => {
                candidate.origin = MessageOrigin::Operator {
                    actor_id: None,
                    actor_display_name: None,
                }
            }
            "unknown" | "not_admitted" | "expected_turn" => {}
            _ => unreachable!(),
        }
        let candidate = db.messages().append_with_index_changes(&candidate, &[])?;
        if defect != "not_admitted" && defect != "foreign_agent" {
            turn.input_message_ids.push(candidate.id.clone());
            db.turn_records().upsert(&turn)?;
        }
        let result = db.agent_message_deliveries().resolve_reply_context(
            "caller-agent",
            Some(if defect == "expected_turn" {
                "other-turn"
            } else {
                "routing-turn"
            }),
            Some(if defect == "unknown" {
                "unknown"
            } else {
                &candidate.id
            }),
            "sender-b",
            false,
        );
        assert!(result.is_err(), "{defect}");
    }
    Ok(())
}

#[test]
fn reply_selector_recovers_from_durable_inputs_and_revalidates_terminal_at_delivery() -> Result<()>
{
    let (dir, db) = runtime_db()?;
    seed_target(&db, AgentStatus::AwakeIdle)?;
    let (mut turn, inputs) = seed_reply_turn(&db, &["target-agent", "target-agent"])?;
    db.agent_canonical_relations()
        .upsert_message_policy(&AgentMessagePolicyRecord {
            agent_id: "target-agent".into(),
            revision: 1,
            default_effect: AgentPolicyEffect::Allow,
            rules: Vec::new(),
            created_at: Utc::now(),
        })?;
    let selected_id = inputs[0].id.clone();
    let prepared = prepare_reply(
        &db,
        "target-agent",
        Some(&selected_id),
        false,
        "restart-reply",
    )?;
    drop(db);
    let db = RuntimeDb::open_and_migrate(
        dir.path().join("state/runtime.sqlite"),
        dir.path().join("state/runtime.lock"),
    )?;
    let recovered = prepare_reply(
        &db,
        "target-agent",
        Some(&selected_id),
        false,
        "restart-reply",
    )?;
    assert_eq!(
        prepared.record.request_digest,
        recovered.record.request_digest
    );
    let committed = db
        .transitions()
        .commit_delivery_admission(&admission_command(&recovered), &recovered.record)?;
    assert_eq!(
        committed.delivery_receipt.unwrap().outcome,
        AgentMessageDeliveryOutcome::Accepted
    );
    let pending = prepare_reply(
        &db,
        "target-agent",
        Some(&selected_id),
        false,
        "terminal-reply",
    )?;
    turn.terminal = Some(crate::types::TurnTerminalSummary {
        kind: crate::types::TurnTerminalKind::Completed,
        reason: None,
        no_brief_reason: None,
        completed_at: Utc::now(),
        duration_ms: 1,
    });
    db.turn_records().upsert(&turn)?;
    assert!(prepare_reply(
        &db,
        "target-agent",
        Some(&selected_id),
        false,
        "terminal-selector"
    )
    .is_err());
    assert!(db
        .transitions()
        .commit_delivery_admission(&admission_command(&pending), &pending.record)
        .is_err());
    assert!(db
        .agent_message_deliveries()
        .latest(&pending.record.delivery_id)?
        .is_none());
    // Even idempotent replays cannot reuse a now-terminal selection.
    assert!(db
        .transitions()
        .commit_delivery_admission(&admission_command(&recovered), &recovered.record)
        .is_err());
    Ok(())
}

fn admission_command(
    prepared: &crate::runtime::PreparedAgentMessageDelivery,
) -> QueueTransitionCommand {
    let now = Utc::now();
    QueueTransitionCommand {
        agent_id: prepared.message.agent_id.clone(),
        operation: QueueOperation::Admit,
        mutation: QueueMutation::Upsert(QueueEntryRecord {
            message_id: prepared.message.id.clone(),
            agent_id: prepared.message.agent_id.clone(),
            priority: prepared.message.priority.clone(),
            status: QueueEntryStatus::Queued,
            created_at: now,
            updated_at: now,
        }),
        scheduler_claim_work_item: None,
        agent_state: None,
        message_evidence: vec![prepared.message.clone()],
        transcript_entries: Vec::new(),
        turn_record: None,
        audit_events: Vec::new(),
        notify_scheduler: true,
        fault: None,
        brief_evidence: Vec::new(),
    }
}

fn queue_transition(
    db: &RuntimeDb,
    current: &QueueEntryRecord,
    operation: QueueOperation,
    status: QueueEntryStatus,
) -> Result<()> {
    let mut next = current.clone();
    next.status = status;
    next.updated_at = Utc::now();
    let mutation = match operation {
        QueueOperation::Claim | QueueOperation::Interject => QueueMutation::Consume(next),
        QueueOperation::Settle | QueueOperation::RepairDrop | QueueOperation::Discard => {
            QueueMutation::Upsert(next)
        }
        QueueOperation::Admit | QueueOperation::Requeue => {
            unreachable!("test helper only advances admitted deliveries")
        }
    };
    db.transitions().commit_queue(&QueueTransitionCommand {
        agent_id: current.agent_id.clone(),
        operation,
        mutation,
        scheduler_claim_work_item: None,
        agent_state: None,
        message_evidence: Vec::new(),
        transcript_entries: Vec::new(),
        turn_record: None,
        audit_events: Vec::new(),
        notify_scheduler: false,
        fault: None,
        brief_evidence: Vec::new(),
    })?;
    Ok(())
}

fn recovery_transition(
    db: &RuntimeDb,
    current: &QueueEntryRecord,
    status: QueueEntryStatus,
) -> Result<()> {
    let mut next = current.clone();
    next.status = status;
    next.updated_at = Utc::now();
    db.transitions().commit_scheduler_recovery(
        &QueueTransitionCommand {
            agent_id: current.agent_id.clone(),
            operation: QueueOperation::Settle,
            mutation: QueueMutation::Upsert(next),
            scheduler_claim_work_item: None,
            agent_state: None,
            message_evidence: Vec::new(),
            transcript_entries: Vec::new(),
            turn_record: None,
            audit_events: Vec::new(),
            notify_scheduler: false,
            fault: None,
            brief_evidence: Vec::new(),
        },
        &crate::runtime_db::transitions::ExecutionProtocolTransition::default(),
    )?;
    Ok(())
}

#[test]
fn delivery_incarnation_fence_rechecks_identity_before_queue_and_replay() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    seed_target(&db, AgentStatus::AwakeIdle)?;
    let mut identity = db.agent_identities().latest("target-agent")?.unwrap();
    let mut prepared = prepare("incarnation-key", "hello")?;
    prepared.record.expected_incarnation = Some(identity.incarnation);
    db.transitions()
        .commit_delivery_admission(&admission_command(&prepared), &prepared.record)?;

    // Simulate replacement after preparation, including an accepted keyed retry.
    identity.incarnation += 1;
    identity.revision += 1;
    db.agent_identities().upsert(&identity)?;
    for key in ["incarnation-key", "new-incarnation-key"] {
        let mut candidate = prepare(key, "hello")?;
        candidate.record.expected_incarnation = prepared.record.expected_incarnation;
        let error = db
            .transitions()
            .commit_delivery_admission(&admission_command(&candidate), &candidate.record)
            .unwrap_err();
        assert!(matches!(
            error.downcast_ref::<AgentMessageDeliveryError>(),
            Some(AgentMessageDeliveryError::StaleIncarnation { .. })
        ));
        assert!(db
            .agent_message_deliveries()
            .latest_for_message(&candidate.message.id)?
            .is_none());
    }
    Ok(())
}

#[test]
fn delivery_incarnation_and_reply_route_fences_compose() -> Result<()> {
    for defect in ["none", "target_incarnation", "reply_source"] {
        let (_dir, db) = runtime_db()?;
        seed_target(&db, AgentStatus::AwakeIdle)?;
        let (_, mut inputs) = seed_reply_turn(&db, &["target-agent"])?;
        let mut identity = db.agent_identities().latest("target-agent")?.unwrap();
        let mut prepared =
            prepare_reply(&db, "target-agent", Some(&inputs[0].id), false, "fenced")?;
        prepared.record.expected_incarnation = Some(identity.incarnation);
        match defect {
            "target_incarnation" => {
                identity.incarnation += 1;
                identity.revision += 1;
                db.agent_identities().upsert(&identity)?;
            }
            "reply_source" => {
                inputs[0].routing_context.as_mut().unwrap().correlation_id = Some("changed".into());
                db.messages().upsert_many(&inputs)?;
            }
            _ => {}
        }
        let result = db
            .transitions()
            .commit_delivery_admission(&admission_command(&prepared), &prepared.record);
        if defect == "none" {
            assert_eq!(
                result?.delivery_receipt.unwrap().outcome,
                AgentMessageDeliveryOutcome::Accepted
            );
        } else {
            let error = result.unwrap_err();
            if defect == "target_incarnation" {
                assert!(matches!(
                    error.downcast_ref::<AgentMessageDeliveryError>(),
                    Some(AgentMessageDeliveryError::StaleIncarnation { .. })
                ));
            }
            assert!(db
                .agent_message_deliveries()
                .latest(&prepared.record.delivery_id)?
                .is_none());
            assert!(db.queue_entries().latest(&prepared.message.id)?.is_none());
        }
    }
    Ok(())
}

#[test]
fn reply_selector_revalidates_identity_owner_and_activation_fences() -> Result<()> {
    use crate::domain::execution_protocol::{interrupt_execution, InterruptExecution};
    for defect in ["stop", "identity", "owner", "activation", "source"] {
        let (_dir, db) = runtime_db()?;
        let (_, mut inputs) = seed_reply_turn(&db, &["target-agent"])?;
        let id = inputs[0].id.clone();
        let prepared = prepare_reply(&db, "target-agent", Some(&id), false, "stale")?;
        let direct = prepare_reply(&db, "unrelated-agent", Some(&id), false, "stale-direct")?;
        match defect {
            "stop" => {
                let mut state = db.agent_states().latest("caller-agent")?.unwrap();
                state.status = AgentStatus::Stopped;
                db.agent_states().upsert_for_fixture(&state)?;
            }
            "identity" => {
                let mut identity = db.agent_identities().latest("caller-agent")?.unwrap();
                identity.revision += 1;
                db.agent_identities().upsert(&identity)?;
            }
            "owner" => {
                let mut state = db.agent_states().latest("caller-agent")?.unwrap();
                state.current_execution_binding.as_mut().unwrap().owner =
                    Some(TurnOwner::WorkItem {
                        work_item_id: "other-work".into(),
                    });
                db.agent_states().upsert_for_fixture(&state)?;
            }
            "source" => {
                inputs[0].routing_context.as_mut().unwrap().correlation_id = Some("changed".into());
                db.messages().upsert_many(&inputs)?;
            }
            "activation" => {
                let state = db
                    .transitions()
                    .load_execution_protocol_state_if_initialized("caller-agent")?
                    .unwrap();
                let mut next = interrupt_execution(
                    &state,
                    &InterruptExecution {
                        attempt_id: "routing-activation".into(),
                        outcome_id: "interrupted-route".into(),
                        reason: "replace activation".into(),
                        interrupted_at: Utc::now().to_rfc3339(),
                    },
                )
                .map_err(anyhow::Error::msg)?
                .state;
                db.transaction(|tx| crate::runtime_db::transitions::persist_state_tx(tx, &next))?;
                let mut replacement = state.attempts["routing-activation"].clone();
                replacement.attempt_id = "replacement-activation".into();
                replacement.recovery_of_attempt_id = Some("routing-activation".into());
                next.attempts
                    .insert(replacement.attempt_id.clone(), replacement);
                db.transaction(|tx| crate::runtime_db::transitions::persist_state_tx(tx, &next))?;
                seed_reply_binding(&db, "routing-turn", "replacement-activation", &id)?;
            }
            _ => unreachable!(),
        }
        for candidate in [&prepared, &direct] {
            assert!(
                db.transitions()
                    .commit_delivery_admission(&admission_command(candidate), &candidate.record,)
                    .is_err(),
                "{defect}"
            );
            assert!(db
                .agent_message_deliveries()
                .latest(&candidate.record.delivery_id)?
                .is_none());
        }
    }
    Ok(())
}

#[test]
fn reply_selector_interrupted_replay_requires_canonical_and_readmission_evidence() -> Result<()> {
    use crate::domain::execution_protocol::{interrupt_execution, InterruptExecution};
    for defect in [
        "none",
        "bound_prior",
        "unbound_prior_without_batch",
        "wrong_prior_turn",
        "wrong_batch_anchor",
        "wrong_source_trigger",
        "no_recovery",
        "no_replay",
        "not_readmitted",
        "wrong_source_turn",
        "source_turn_from_other_attempt",
    ] {
        let (_dir, db) = runtime_db()?;
        let (mut source_turn, inputs) = seed_reply_turn_with_trigger(
            &db,
            &["sender-a", "sender-b"],
            usize::from(defect == "wrong_source_trigger"),
        )?;
        let mut state = db
            .transitions()
            .load_execution_protocol_state_if_initialized("caller-agent")?
            .unwrap();
        assert!(state.attempts["routing-activation"].turn_id.is_none());
        if defect != "unbound_prior_without_batch" {
            let source_activation = if defect == "source_turn_from_other_attempt" {
                "other-activation"
            } else {
                "routing-activation"
            };
            source_turn.idle_input_batch = Some(crate::types::IdleInputBatchRecord {
                anchor_message_id: if defect == "wrong_batch_anchor" {
                    inputs[1].id.clone()
                } else {
                    inputs[0].id.clone()
                },
                activation_id: Some(source_activation.into()),
                sender_agent_id: "sender-a".into(),
                cutoff: Utc::now(),
                max_items: 8,
                max_bytes: 24 * 1024,
                rendered_bytes: 2,
                items: inputs
                    .iter()
                    .map(|message| crate::types::IdleInputBatchItem {
                        message_id: message.id.clone(),
                        source_ref: format!("message:{}", message.id),
                        rendered: "input".into(),
                    })
                    .collect(),
            });
            db.turn_records().upsert(&source_turn)?;
        }
        if matches!(defect, "bound_prior" | "wrong_prior_turn") {
            state
                .attempts
                .get_mut("routing-activation")
                .unwrap()
                .turn_id = Some(if defect == "wrong_prior_turn" {
                "other-turn".into()
            } else {
                source_turn.turn_id.clone()
            });
        }
        let mut recovered = interrupt_execution(
            &state,
            &InterruptExecution {
                attempt_id: "routing-activation".into(),
                outcome_id: "interrupted-route".into(),
                reason: "restart".into(),
                interrupted_at: Utc::now().to_rfc3339(),
            },
        )
        .map_err(anyhow::Error::msg)?
        .state;
        if !matches!(defect, "bound_prior" | "wrong_prior_turn") {
            assert!(recovered.attempts["routing-activation"].turn_id.is_none());
        }
        if defect == "source_turn_from_other_attempt" {
            let mut other = state.attempts["routing-activation"].clone();
            other.attempt_id = "other-activation".into();
            other.turn_id = Some(source_turn.turn_id.clone());
            recovered.attempts.insert(other.attempt_id.clone(), other);
            recovered = interrupt_execution(
                &recovered,
                &InterruptExecution {
                    attempt_id: "other-activation".into(),
                    outcome_id: "other-interruption".into(),
                    reason: "restart".into(),
                    interrupted_at: Utc::now().to_rfc3339(),
                },
            )
            .map_err(anyhow::Error::msg)?
            .state;
        }
        db.transaction(|tx| crate::runtime_db::transitions::persist_state_tx(tx, &recovered))?;
        let mut attempt = state.attempts["routing-activation"].clone();
        attempt.attempt_id = "recovered-activation".into();
        assert_eq!(
            attempt.turn_id.is_none(),
            !matches!(defect, "bound_prior" | "wrong_prior_turn")
        );
        attempt.recovery_of_attempt_id =
            (defect != "no_recovery").then(|| "routing-activation".into());
        recovered
            .attempts
            .insert(attempt.attempt_id.clone(), attempt);
        db.transaction(|tx| crate::runtime_db::transitions::persist_state_tx(tx, &recovered))?;
        let mut replay = TurnRecord::new("caller-agent", "recovered-turn", 2);
        replay.input_message_ids = source_turn.input_message_ids.clone();
        if defect == "not_readmitted" {
            replay.input_message_ids.pop();
        }
        if defect != "no_replay" {
            replay.replay = Some(crate::types::TurnReplayProvenance {
                source_message_id: inputs[0].id.clone(),
                source_turn_id: if defect == "wrong_source_turn" {
                    "foreign-turn".into()
                } else {
                    source_turn.turn_id
                },
                reason: "interrupted_queue_claim_reentry".into(),
                prior_terminal: None,
            });
        }
        db.turn_records().upsert(&replay)?;
        seed_reply_binding(&db, "recovered-turn", "recovered-activation", &inputs[0].id)?;
        let result = db.agent_message_deliveries().resolve_reply_context(
            "caller-agent",
            Some("recovered-turn"),
            Some(&inputs[1].id),
            "sender-b",
            false,
        );
        if matches!(defect, "none" | "bound_prior") {
            let selected = result?.context("recovered route")?;
            assert_eq!(selected.activation_id, "recovered-activation");
            assert_eq!(
                selected.routing_context.correlation_id.as_deref(),
                Some("correlation-1")
            );
        } else {
            assert!(result.is_err(), "{defect}");
        }
    }
    Ok(())
}

#[test]
fn reply_selector_retains_ingress_routes_across_two_interrupted_replays() -> Result<()> {
    use crate::domain::execution_protocol::{
        admit_execution, interrupt_execution, AdmitExecution, InterruptExecution,
    };
    use crate::types::{
        IdleInputBatchItem, IdleInputBatchRecord, LiveInputBatchRecord, TurnReplayProvenance,
    };

    for defect in [
        "none",
        "wrong_prior_turn",
        "wrong_batch_activation",
        "wrong_batch_anchor",
        "wrong_batch_first_item",
        "wrong_source_trigger",
        "wrong_source_ref",
        "missing_source_batch",
        "no_recovery",
        "no_replay",
        "wrong_source_turn",
        "not_readmitted",
        "missing_claim",
        "foreign_bound_turn",
        "foreign_bound_attempt",
        "live_none",
        "live_new",
        "live_wrong_activation",
        "live_wrong_ref",
        "live_closed_predecessor",
        "live_missing_predecessor",
    ] {
        let (_dir, db) = runtime_db()?;
        let (mut source_turn, mut inputs) = seed_reply_turn(&db, &["sender-a"])?;
        for index in 0..2 {
            let mut input = request(&format!("replay-input-{index}"), "batched input");
            input.target_agent_id = "caller-agent".into();
            input.correlation_id = Some(format!("replay-correlation-{index}"));
            let mut sender_context = peer_caller();
            sender_context.caller_principal = "agent:sender-a".into();
            sender_context.caller_agent_id = Some("sender-a".into());
            sender_context.origin = inputs[0].origin.clone();
            let mut prepared = AgentMessageDeliveryService::prepare(input, sender_context)?;
            prepared.message.turn_id = Some(format!("follower-ingress-{index}"));
            let admitted = db
                .transitions()
                .commit_delivery_admission(&admission_command(&prepared), &prepared.record)?;
            assert_eq!(
                admitted.delivery_receipt.unwrap().outcome,
                AgentMessageDeliveryOutcome::Accepted
            );
            inputs.push(
                db.messages()
                    .by_id(Some("caller-agent"), &prepared.message.id)?
                    .unwrap(),
            );
        }
        source_turn.input_message_ids = inputs.iter().map(|input| input.id.clone()).collect();
        source_turn.idle_input_batch = Some(IdleInputBatchRecord {
            anchor_message_id: inputs[0].id.clone(),
            activation_id: Some("routing-activation".into()),
            sender_agent_id: "sender-a".into(),
            cutoff: Utc::now(),
            max_items: 8,
            max_bytes: 24 * 1024,
            rendered_bytes: 3,
            items: inputs
                .iter()
                .map(|input| IdleInputBatchItem {
                    message_id: input.id.clone(),
                    source_ref: format!("message:{}", input.id),
                    rendered: "input".into(),
                })
                .collect(),
        });
        if defect.starts_with("live_") {
            let idle = source_turn.idle_input_batch.take().unwrap();
            source_turn.live_input_batches.push(LiveInputBatchRecord {
                safe_point: crate::types::LiveInputSafePoint::new(
                    idle.activation_id.as_ref().unwrap().clone(),
                    1,
                ),
                activation_id: idle.activation_id.unwrap(),
                cutoff: idle.cutoff,
                max_items: idle.max_items,
                max_bytes: idle.max_bytes,
                rendered_bytes: idle.rendered_bytes,
                result_identities: Vec::new(),
                ordinary_message_ids: idle
                    .items
                    .iter()
                    .map(|item| item.message_id.clone())
                    .collect(),
                items: idle.items,
            });
        }
        for input in &inputs[1..] {
            let mut claimed = db.queue_entries().latest(&input.id)?.unwrap();
            claimed.status = QueueEntryStatus::Interjected;
            db.transitions().commit_queue(&QueueTransitionCommand {
                agent_id: "caller-agent".into(),
                operation: QueueOperation::Interject,
                mutation: QueueMutation::Consume(claimed),
                scheduler_claim_work_item: None,
                agent_state: None,
                message_evidence: Vec::new(),
                transcript_entries: Vec::new(),
                turn_record: Some(source_turn.clone()),
                audit_events: Vec::new(),
                notify_scheduler: false,
                fault: None,
                brief_evidence: Vec::new(),
            })?;
        }
        let mut execution = db
            .transitions()
            .load_execution_protocol_state_if_initialized("caller-agent")?
            .unwrap();
        let mut template = execution.attempts.remove("routing-activation").unwrap();
        // Scheduler admission copies the durable anchor's ingress stamp.
        template.turn_id = inputs[0].turn_id.clone();
        execution = admit_execution(
            &execution,
            &AdmitExecution {
                attempt: template.clone(),
            },
        )
        .map_err(anyhow::Error::msg)?
        .state;
        for replay_index in 1..=2 {
            let prior_id = source_turn
                .idle_input_batch
                .as_ref()
                .and_then(|batch| batch.activation_id.clone())
                .or_else(|| {
                    source_turn
                        .live_input_batches
                        .first()
                        .map(|batch| batch.activation_id.clone())
                })
                .unwrap();
            execution = interrupt_execution(
                &execution,
                &InterruptExecution {
                    attempt_id: prior_id.clone(),
                    outcome_id: format!("interrupted-route-{replay_index}"),
                    reason: "restart".into(),
                    interrupted_at: Utc::now().to_rfc3339(),
                },
            )
            .map_err(anyhow::Error::msg)?
            .state;
            // Restart persists interruption before scheduler readmission.
            db.transaction(|tx| crate::runtime_db::transitions::persist_state_tx(tx, &execution))?;
            let mut attempt = template.clone();
            attempt.attempt_id = format!("recovered-activation-{replay_index}");
            attempt.recovery_of_attempt_id = Some(prior_id.clone());
            execution = admit_execution(
                &execution,
                &AdmitExecution {
                    attempt: attempt.clone(),
                },
            )
            .map_err(anyhow::Error::msg)?
            .state;
            assert_eq!(execution.attempts[&prior_id].turn_id, inputs[0].turn_id);
            assert_eq!(attempt.turn_id, inputs[0].turn_id);
            if replay_index == 2 {
                assert_ne!(
                    execution.attempts[&prior_id].turn_id.as_deref(),
                    Some(source_turn.turn_id.as_str())
                );
            }
            let mut replay = TurnRecord::new(
                "caller-agent",
                format!("recovered-turn-{replay_index}"),
                replay_index + 1,
            );
            replay.trigger = source_turn.trigger.clone();
            // A turn's trigger is immutable after its first persistence.
            if replay_index == 1 && defect == "wrong_source_trigger" {
                replay.trigger = Some(crate::types::TurnTriggerSummary::from_message(&inputs[1]));
            }
            replay.input_message_ids = source_turn.input_message_ids.clone();
            replay.idle_input_batch = source_turn.idle_input_batch.clone();
            if let Some(batch) = replay.idle_input_batch.as_mut() {
                batch.activation_id = Some(attempt.attempt_id.clone());
            }
            replay.live_input_batches = source_turn.live_input_batches.clone();
            for batch in &mut replay.live_input_batches {
                batch.activation_id = attempt.attempt_id.clone();
            }
            replay.replay = Some(TurnReplayProvenance {
                source_message_id: inputs[0].id.clone(),
                source_turn_id: source_turn.turn_id.clone(),
                reason: "interrupted_queue_claim_reentry".into(),
                prior_terminal: None,
            });
            if defect == "live_new" && replay_index == 1 {
                let mut input = request("new-after-recovery", "new live input");
                input.target_agent_id = "caller-agent".into();
                input.correlation_id = Some("replay-correlation-2".into());
                let mut sender = peer_caller();
                sender.caller_principal = "agent:sender-a".into();
                sender.caller_agent_id = Some("sender-a".into());
                sender.origin = inputs[0].origin.clone();
                let mut prepared = AgentMessageDeliveryService::prepare(input, sender)?;
                prepared.message.turn_id = Some("new-after-recovery-ingress".into());
                let admitted = db
                    .transitions()
                    .commit_delivery_admission(&admission_command(&prepared), &prepared.record)?;
                assert_eq!(
                    admitted.delivery_receipt.unwrap().outcome,
                    AgentMessageDeliveryOutcome::Accepted
                );
                let input = db
                    .messages()
                    .by_id(Some("caller-agent"), &prepared.message.id)?
                    .unwrap();
                replay.input_message_ids.push(input.id.clone());
                replay.live_input_batches.push(LiveInputBatchRecord {
                    activation_id: attempt.attempt_id.clone(),
                    safe_point: crate::types::LiveInputSafePoint::new(
                        attempt.attempt_id.clone(),
                        2,
                    ),
                    cutoff: Utc::now(),
                    max_items: 8,
                    max_bytes: 24 * 1024,
                    rendered_bytes: 5,
                    result_identities: Vec::new(),
                    ordinary_message_ids: vec![input.id.clone()],
                    items: vec![IdleInputBatchItem {
                        message_id: input.id.clone(),
                        source_ref: format!("message:{}", input.id),
                        rendered: "input".into(),
                    }],
                });
                let mut queue = db.queue_entries().latest(&input.id)?.unwrap();
                queue.status = QueueEntryStatus::Interjected;
                db.transitions().commit_queue(&QueueTransitionCommand {
                    agent_id: "caller-agent".into(),
                    operation: QueueOperation::Interject,
                    mutation: QueueMutation::Consume(queue),
                    scheduler_claim_work_item: None,
                    agent_state: None,
                    message_evidence: Vec::new(),
                    transcript_entries: Vec::new(),
                    turn_record: Some(replay.clone()),
                    audit_events: Vec::new(),
                    notify_scheduler: false,
                    fault: None,
                    brief_evidence: Vec::new(),
                })?;
                inputs.push(input);
            }
            if replay_index == 2 {
                match defect {
                    "live_wrong_activation" => {
                        source_turn.live_input_batches[0].activation_id =
                            "foreign-activation".into();
                    }
                    "live_wrong_ref" => {
                        source_turn.live_input_batches[0].items[2].source_ref =
                            "message:foreign".into();
                    }
                    "live_closed_predecessor" => {
                        execution.attempts.get_mut(&prior_id).unwrap().state =
                            ExecutionAttemptState::Settled;
                    }
                    "wrong_prior_turn" => {
                        execution.attempts.get_mut(&prior_id).unwrap().turn_id =
                            Some("foreign-turn".into());
                    }
                    "wrong_batch_activation" => {
                        source_turn.idle_input_batch.as_mut().unwrap().activation_id =
                            Some("foreign-activation".into());
                    }
                    "wrong_batch_anchor" => {
                        source_turn
                            .idle_input_batch
                            .as_mut()
                            .unwrap()
                            .anchor_message_id = inputs[1].id.clone();
                    }
                    "wrong_batch_first_item" => {
                        source_turn
                            .idle_input_batch
                            .as_mut()
                            .unwrap()
                            .items
                            .swap(0, 1);
                    }
                    "wrong_source_ref" => {
                        source_turn.idle_input_batch.as_mut().unwrap().items[2].source_ref =
                            "message:foreign".into();
                    }
                    "missing_source_batch" => source_turn.idle_input_batch = None,
                    "no_recovery" => {
                        execution
                            .attempts
                            .get_mut(&attempt.attempt_id)
                            .unwrap()
                            .recovery_of_attempt_id = None;
                    }
                    "no_replay" => replay.replay = None,
                    "wrong_source_turn" => {
                        replay.replay.as_mut().unwrap().source_turn_id = "routing-turn".into();
                    }
                    "not_readmitted" => {
                        replay.input_message_ids.pop();
                    }
                    "missing_claim" => {
                        let mut queue = db.queue_entries().latest(&inputs[2].id)?.unwrap();
                        queue.status = QueueEntryStatus::Queued;
                        db.queue_entries().upsert(&queue)?;
                    }
                    "foreign_bound_turn" => {
                        db.turn_records().upsert(&TurnRecord::new(
                            "caller-agent",
                            inputs[2].turn_id.as_deref().unwrap(),
                            4,
                        ))?;
                    }
                    "foreign_bound_attempt" => {
                        let mut foreign = template.clone();
                        foreign.attempt_id = "foreign-activation".into();
                        foreign.turn_id = inputs[2].turn_id.clone();
                        let foreign_state = admit_execution(
                            &crate::domain::execution_protocol::ExecutionProtocolState::empty(
                                "caller-agent",
                            ),
                            &AdmitExecution { attempt: foreign },
                        )
                        .map_err(anyhow::Error::msg)?
                        .state;
                        let foreign_state = interrupt_execution(
                            &foreign_state,
                            &InterruptExecution {
                                attempt_id: "foreign-activation".into(),
                                outcome_id: "foreign-interruption".into(),
                                reason: "restart".into(),
                                interrupted_at: Utc::now().to_rfc3339(),
                            },
                        )
                        .map_err(anyhow::Error::msg)?
                        .state;
                        execution.attempts.extend(foreign_state.attempts);
                        execution.outcomes.extend(foreign_state.outcomes);
                    }
                    _ => {}
                }
            }
            db.transaction(|tx| {
                crate::runtime_db::transitions::persist_state_tx(tx, &execution)?;
                if replay_index == 2 && defect == "live_missing_predecessor" {
                    // State persistence upserts; explicitly remove both reciprocal records.
                    assert_eq!(
                        tx.execute(
                            "DELETE FROM execution_protocol_outcomes
                             WHERE agent_id = ?1 AND attempt_id = ?2",
                            params!["caller-agent", prior_id],
                        )?,
                        1
                    );
                    assert_eq!(
                        tx.execute(
                            "DELETE FROM execution_protocol_attempts
                             WHERE agent_id = ?1 AND attempt_id = ?2",
                            params!["caller-agent", prior_id],
                        )?,
                        1
                    );
                }
                Ok(())
            })?;
            db.turn_records().upsert(&source_turn)?;
            db.turn_records().upsert(&replay)?;
            seed_reply_binding(&db, &replay.turn_id, &attempt.attempt_id, &inputs[0].id)?;
            for (index, input) in inputs[1..].iter().enumerate() {
                let route = prepare_reply_in_turn(
                    &db,
                    &replay.turn_id,
                    "sender-a",
                    Some(&input.id),
                    false,
                    "recovered-reply",
                );
                if replay_index == 2 && !matches!(defect, "none" | "live_none" | "live_new") {
                    if index == 1 {
                        let error = route.err().expect(defect);
                        assert_eq!(
                            crate::runtime_error::describe_runtime_error(&error).code,
                            "agent_reply_context_invalid",
                            "{defect}"
                        );
                    }
                    continue;
                }
                let prepared = route?;
                assert_eq!(
                    prepared.record.caller.routing_activation_id,
                    Some(attempt.attempt_id.clone())
                );
                let route = prepared.message.routing_context.unwrap();
                assert_eq!(
                    route.in_reply_to_message_id.as_deref(),
                    Some(input.id.as_str())
                );
                assert_eq!(
                    route.correlation_id,
                    Some(format!("replay-correlation-{index}"))
                );
                assert_eq!(route.reply_to_agent_id.as_deref(), Some("caller-agent"));
                assert_eq!(
                    prepared.message.causation_id.as_deref(),
                    Some(input.id.as_str())
                );
            }
            source_turn = replay;
        }
    }
    Ok(())
}

#[test]
fn reply_selector_survives_benign_control_state_persistence() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    let (_, inputs) = seed_reply_turn(&db, &["sender-a"])?;
    let id = inputs[0].id.clone();
    let mut state = db.agent_states().latest("caller-agent")?.unwrap();
    state.pending += 1;
    db.agent_states().upsert_for_fixture(&state)?;
    assert!(prepare_reply(&db, "sender-a", Some(&id), false, "after-persist").is_ok());
    Ok(())
}

#[test]
fn reply_selector_uses_atomic_batch_attachment_not_foreign_ingress_turn_ids() -> Result<()> {
    use crate::domain::execution_protocol::{interrupt_execution, InterruptExecution};
    use crate::types::{IdleInputBatchItem, IdleInputBatchRecord};
    for defect in [
        "none",
        "current_turn",
        "accepted_unbound_ingress",
        "missing_claim",
        "wrong_anchor",
        "wrong_ref",
        "foreign_turn",
        "foreign_bound_turn",
        "foreign_bound_attempt",
    ] {
        let (_dir, db) = runtime_db()?;
        let (mut turn, inputs) = seed_reply_turn(&db, &["sender-a"])?;
        let mut follower = inputs[0].clone();
        follower.id = format!("batched-source-{defect}");
        follower.turn_id = match defect {
            "current_turn" => Some(turn.turn_id.clone()),
            "foreign_turn"
            | "accepted_unbound_ingress"
            | "foreign_bound_turn"
            | "foreign_bound_attempt" => Some("foreign-turn".into()),
            _ => None,
        };
        follower.message_seq = None;
        let route = follower.routing_context.as_mut().unwrap();
        route.message_id = follower.id.clone();
        route.correlation_id = Some("batched-correlation".into());
        let follower = db.messages().append_with_index_changes(&follower, &[])?;
        if defect != "foreign_turn" {
            let delivery = accepted_reply_delivery(&follower, "sender-a", defect)?;
            db.transaction(|tx| insert_delivery_tx(tx, &delivery))?;
        }
        if defect == "foreign_bound_turn" {
            db.turn_records()
                .upsert(&TurnRecord::new("caller-agent", "foreign-turn", 2))?;
        } else if defect == "foreign_bound_attempt" {
            let mut state = db
                .transitions()
                .load_execution_protocol_state_if_initialized("caller-agent")?
                .unwrap();
            let mut foreign = state.attempts["routing-activation"].clone();
            foreign.attempt_id = "foreign-activation".into();
            foreign.turn_id = Some("foreign-turn".into());
            let mut foreign_state = state.clone();
            foreign_state.attempts = [(foreign.attempt_id.clone(), foreign)].into();
            let foreign_state = interrupt_execution(
                &foreign_state,
                &InterruptExecution {
                    attempt_id: "foreign-activation".into(),
                    outcome_id: "foreign-interruption".into(),
                    reason: "restart".into(),
                    interrupted_at: Utc::now().to_rfc3339(),
                },
            )
            .map_err(anyhow::Error::msg)?
            .state;
            state.attempts.extend(foreign_state.attempts);
            state.outcomes.extend(foreign_state.outcomes);
            db.transaction(|tx| crate::runtime_db::transitions::persist_state_tx(tx, &state))?;
        }
        let queued = QueueEntryRecord {
            message_id: follower.id.clone(),
            agent_id: follower.agent_id.clone(),
            priority: Priority::Normal,
            status: QueueEntryStatus::Queued,
            created_at: follower.created_at,
            updated_at: Utc::now(),
        };
        db.queue_entries().upsert(&queued)?;
        turn.input_message_ids.push(follower.id.clone());
        turn.idle_input_batch = Some(IdleInputBatchRecord {
            anchor_message_id: if defect == "wrong_anchor" {
                "other-source".into()
            } else {
                inputs[0].id.clone()
            },
            activation_id: Some("routing-activation".into()),
            sender_agent_id: "sender-a".into(),
            cutoff: Utc::now(),
            max_items: 8,
            max_bytes: 24 * 1024,
            rendered_bytes: 2,
            items: [&inputs[0], &follower]
                .into_iter()
                .map(|message| IdleInputBatchItem {
                    message_id: message.id.clone(),
                    source_ref: if defect == "wrong_ref" {
                        "message:other".into()
                    } else {
                        format!("message:{}", message.id)
                    },
                    rendered: "input".into(),
                })
                .collect(),
        });
        if defect == "missing_claim" {
            db.turn_records().upsert(&turn)?;
        } else {
            let mut consumed = queued;
            consumed.status = QueueEntryStatus::Interjected;
            db.transitions().commit_queue(&QueueTransitionCommand {
                agent_id: "caller-agent".into(),
                operation: QueueOperation::Interject,
                mutation: QueueMutation::Consume(consumed),
                scheduler_claim_work_item: None,
                agent_state: None,
                message_evidence: Vec::new(),
                transcript_entries: Vec::new(),
                turn_record: Some(turn),
                audit_events: Vec::new(),
                notify_scheduler: false,
                fault: None,
                brief_evidence: Vec::new(),
            })?;
        }
        let result = prepare_reply(&db, "sender-a", Some(&follower.id), false, "batched-reply");
        if matches!(defect, "none" | "current_turn" | "accepted_unbound_ingress") {
            let route = result?.message.routing_context.unwrap();
            assert_eq!(route.correlation_id.as_deref(), Some("batched-correlation"));
            assert_eq!(
                route.in_reply_to_message_id.as_deref(),
                Some(follower.id.as_str())
            );
        } else {
            assert!(result.is_err(), "{defect}");
        }
    }
    Ok(())
}

#[test]
fn live_reply_routes_require_canonical_batch_and_accepted_ingress() -> Result<()> {
    use crate::types::{IdleInputBatchItem, LiveInputBatchRecord};

    for defect in [
        "none",
        "bound_current",
        "admitted_operator",
        "admitted_operator_parent",
        "missing_delivery",
        "rejected_delivery",
        "bound_foreign",
        "wrong_route",
        "wrong_activation",
        "wrong_ref",
        "missing_claim",
        "foreign_turn",
        "copied_replay",
        "pure_task_result",
        "authority_mismatch",
        "external_admission",
    ] {
        let (_dir, db) = runtime_db()?;
        let (mut turn, inputs) = seed_reply_turn_with_config(&db, &["sender-a"], 0, |turn| {
            if defect == "copied_replay" {
                turn.replay = Some(crate::types::TurnReplayProvenance {
                    source_message_id: turn.input_message_ids[0].clone(),
                    source_turn_id: "unproven-source-turn".into(),
                    reason: "interrupted_queue_claim_reentry".into(),
                    prior_terminal: None,
                });
            }
        })?;
        let mut follower = inputs[0].clone();
        follower.id = format!("live-source-{defect}");
        follower.turn_id = Some("live-ingress-turn".into());
        follower.message_seq = None;
        follower.routing_context.as_mut().unwrap().message_id = follower.id.clone();
        if defect == "pure_task_result" {
            follower.kind = MessageKind::TaskResult;
        } else if matches!(
            defect,
            "authority_mismatch" | "admitted_operator" | "admitted_operator_parent"
        ) {
            follower.authority_class = AuthorityClass::OperatorInstruction;
        } else if defect == "external_admission" {
            follower.admission_context = Some(AdmissionContext::ExternalTriggerCapability);
        }
        let follower = db.messages().append_with_index_changes(&follower, &[])?;
        if defect != "missing_delivery" {
            let mut delivery = accepted_reply_delivery(&follower, "sender-a", defect)?;
            if defect == "authority_mismatch" {
                // Changing only the envelope cannot inherit operator authority.
                delivery.caller.authority_class = AuthorityClass::ExternalEvidence;
            } else if defect == "admitted_operator_parent" {
                delivery.caller.principal_kind = AgentMessagePrincipalKind::SupervisingParent;
            }
            if defect == "rejected_delivery" {
                delivery.outcome = AgentMessageDeliveryOutcome::Rejected;
                delivery.accepted_at = None;
            } else if defect == "bound_current" {
                delivery.activation_id = Some("routing-activation".into());
                delivery.turn_id = Some(turn.turn_id.clone());
            } else if defect == "bound_foreign" {
                delivery.activation_id = Some("foreign-activation".into());
                delivery.turn_id = Some("foreign-turn".into());
            } else if defect == "wrong_route" {
                delivery.routing_context.as_mut().unwrap().correlation_id =
                    Some("other-correlation".into());
            }
            db.transaction(|tx| insert_delivery_tx(tx, &delivery))?;
        }
        if defect == "foreign_turn" {
            db.turn_records()
                .upsert(&TurnRecord::new("caller-agent", "live-ingress-turn", 2))?;
        }
        db.queue_entries().upsert(&QueueEntryRecord {
            message_id: follower.id.clone(),
            agent_id: follower.agent_id.clone(),
            priority: follower.priority,
            status: if defect == "missing_claim" {
                QueueEntryStatus::Queued
            } else {
                QueueEntryStatus::Interjected
            },
            created_at: follower.created_at,
            updated_at: Utc::now(),
        })?;
        turn.input_message_ids.push(follower.id.clone());
        turn.live_input_batches.push(LiveInputBatchRecord {
            activation_id: if defect == "wrong_activation" {
                "foreign-activation".into()
            } else {
                "routing-activation".into()
            },
            safe_point: crate::types::LiveInputSafePoint::new("routing-activation", 1),
            cutoff: Utc::now(),
            max_items: 8,
            max_bytes: 24 * 1024,
            rendered_bytes: 0,
            result_identities: Vec::new(),
            ordinary_message_ids: vec![follower.id.clone()],
            items: vec![IdleInputBatchItem {
                message_id: follower.id.clone(),
                source_ref: if defect == "wrong_ref" {
                    "message:other".into()
                } else {
                    format!("message:{}", follower.id)
                },
                rendered: "live follower".into(),
            }],
        });
        db.turn_records().upsert(&turn)?;
        let result = prepare_reply(&db, "sender-a", Some(&follower.id), false, "live-reply");
        if matches!(
            defect,
            "none" | "bound_current" | "admitted_operator" | "admitted_operator_parent"
        ) {
            assert_eq!(
                result?
                    .message
                    .routing_context
                    .unwrap()
                    .in_reply_to_message_id
                    .as_deref(),
                Some(follower.id.as_str()),
                "{defect}"
            );
        } else {
            assert!(result.is_err(), "{defect}");
        }
    }
    Ok(())
}

fn seed_message_wait_task(
    db: &RuntimeDb,
) -> Result<(crate::types::TaskRecord, InputEvidenceScope)> {
    seed_message_wait_task_for(db, "caller-agent")
}

fn seed_message_wait_task_for(
    db: &RuntimeDb,
    owner: &str,
) -> Result<(crate::types::TaskRecord, InputEvidenceScope)> {
    use crate::types::{TaskKind, TaskRecord, TaskRecoverySpec, TaskStatus};
    let task = TaskRecord {
        id: "task-delivery".into(),
        agent_id: owner.into(),
        kind: TaskKind::AgentMessageWait,
        status: TaskStatus::Queued,
        created_at: Utc::now(),
        updated_at: Utc::now(),
        parent_message_id: None,
        work_item_id: None,
        summary: Some("wait".into()),
        detail: Some(serde_json::json!({"target_agent_id":"target-agent"})),
        recovery: Some(TaskRecoverySpec::AgentMessageWait {
            summary: "wait".into(),
            message: "request".into(),
            target_agent_id: "target-agent".into(),
            authority_class: AuthorityClass::RuntimeInstruction,
            delivery_id: None,
            after_delivery_rowid: None,
            reply_deadline_at: None,
            requester_incarnation: None,
        }),
    };
    let identity = if let Some(identity) = db.agent_identities().latest(owner)? {
        identity
    } else {
        let identity = AgentIdentityRecord::new(
            owner,
            AgentKind::Named,
            AgentVisibility::Public,
            AgentOwnership::SelfOwned,
            AgentProfilePreset::PublicNamed,
            None,
            None,
        );
        db.agent_identities().upsert(&identity)?;
        identity
    };
    let state = db
        .agent_states()
        .latest(owner)?
        .unwrap_or_else(|| AgentState::new(owner));
    let scope = InputEvidenceScope {
        agent_id: identity.agent_id,
        identity_incarnation: identity.incarnation,
    };
    db.transaction(|tx| {
        super::super::evidence::upsert_agent_state_tx(tx, &state)?;
        let keys = BTreeSet::from([TaskKey::new(TaskFamily::Task, &task.id)]);
        let proof = tasks::prepare_task_write_tx(tx, &scope, &keys)?;
        super::super::repositories::upsert_task_tx(tx, &task)?;
        tasks::register_task_writes_tx(
            tx,
            &proof,
            &keys,
            &state,
            &tasks::TaskDomainLoadRequest {
                recovery_at: None,
                query: Default::default(),
                capture: TaskCaptureRequest::current(),
                byte_limit: 64 * 1024 * 1024,
                record_limit: 65_536,
            },
        )?;
        Ok(())
    })?;
    Ok((task, scope))
}

#[test]
fn message_wait_binding_commits_atomically_with_delivery_and_survives_purge() -> Result<()> {
    use crate::types::TaskRecoverySpec;
    let (dir, db) = runtime_db()?;
    seed_target(&db, AgentStatus::AwakeIdle)?;
    let (task, _) = seed_message_wait_task(&db)?;
    let prepared = prepare("atomic-wait", "request")?;
    let mut command = admission_command(&prepared);
    command.fault =
        Some(crate::runtime_db::transitions::TransitionFaultPoint::AfterCanonicalWrites);
    assert!(db
        .transitions()
        .commit_delivery_admission(&command, &prepared.record)
        .is_err());
    assert_eq!(db.tasks().latest(&task.id)?, Some(task.clone()));
    assert!(db
        .agent_message_deliveries()
        .latest(&prepared.record.delivery_id)?
        .is_none());
    command.fault = None;
    db.transitions()
        .commit_delivery_admission(&command, &prepared.record)?;
    let accepted = db.tasks().latest(&task.id)?.unwrap();
    let mut stale = task.clone();
    stale.updated_at = Utc::now();
    assert!(
        db.tasks().upsert(&stale).is_err(),
        "late status cannot erase an accepted binding"
    );
    assert_eq!(db.tasks().latest(&task.id)?, Some(accepted.clone()));
    assert_eq!(accepted.target().unwrap().incarnation, Some(1));
    let Some(TaskRecoverySpec::AgentMessageWait {
        delivery_id: Some(delivery),
        after_delivery_rowid: Some(cursor),
        ..
    }) = accepted.recovery.as_ref()
    else {
        panic!("acceptance lost parent-owned wait binding");
    };
    assert_eq!(delivery, &prepared.record.delivery_id);
    assert!(*cursor > 0);
    // A crash before monitor setup followed by target ledger purge cannot
    // erase the caller's generation or cause the request to be resent.
    db.transaction(|tx| {
        tx.execute(
            "DELETE FROM agent_message_deliveries WHERE target_agent_id='target-agent'",
            [],
        )?;
        Ok(())
    })?;
    drop(db);
    let reopened = RuntimeDb::open_and_migrate(
        dir.path().join("state/runtime.sqlite"),
        dir.path().join("state/runtime.lock"),
    )?;
    assert_eq!(reopened.tasks().latest(&task.id)?, Some(accepted));
    Ok(())
}

#[test]
fn message_wait_binding_advances_canonical_publication_and_keeps_strict_reads() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    seed_target(&db, AgentStatus::AwakeIdle)?;
    let (task, scope) = seed_message_wait_task(&db)?;
    let mut capture = TaskCaptureRequest::current();
    capture
        .required_keys
        .insert(TaskKey::new(TaskFamily::Task, &task.id));
    let request = tasks::TaskDomainLoadRequest {
        recovery_at: None,
        query: Default::default(),
        capture,
        byte_limit: 64 * 1024 * 1024,
        record_limit: 65_536,
    };
    let revision = db.transaction(|tx| {
        // The fixture registered current coverage without this named selector.
        let error = tasks::load_task_domain_snapshot_tx(tx, &scope, &request).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("Task coverage needs explicit preparation at unchanged revision"),
            "{error:#}"
        );
        Ok(
            tasks::prepare_task_domain_snapshot_tx(tx, &scope, &request)?
                .require_current()?
                .resident
                .coverage()
                .revision,
        )
    })?;
    let prepared = prepare("qualified-wait", "request")?;
    let command = admission_command(&prepared);
    let commit = db
        .transitions()
        .commit_delivery_admission(&command, &prepared.record)?;
    let [delta] = commit.effects.related_task_deltas.as_slice() else {
        anyhow::bail!("binding omitted the caller's canonical Task delta");
    };
    assert!(commit.effects.task_write_keys.is_empty());
    assert_eq!(delta.scope, scope);
    assert_eq!(delta.base_revision, revision);
    assert!(delta.revision > revision);
    db.transaction(|tx| {
        let snapshot =
            tasks::load_task_domain_snapshot_tx(tx, &scope, &request)?.require_current()?;
        assert_eq!(snapshot.resident.coverage().revision, delta.revision);
        let proof = tasks::prepare_task_write_tx(
            tx,
            &scope,
            &BTreeSet::from([TaskKey::new(TaskFamily::Task, &task.id)]),
        )?;
        assert_eq!(
            proof.task_before(&task.id)?.detail.as_ref().unwrap()["request_delivery_id"],
            prepared.record.delivery_id,
        );
        Ok(())
    })?;
    let replay = db
        .transitions()
        .commit_delivery_admission(&command, &prepared.record)?;
    assert!(replay.effects.related_task_deltas.is_empty());
    db.transaction(|tx| {
        tx.execute_batch("SAVEPOINT inconsistent_task")?;
        assert_eq!(
            tx.execute(
                "UPDATE tasks SET summary = 'raw drift' WHERE task_id = ?1",
                [&task.id],
            )?,
            1
        );
        let error = tasks::prepare_task_write_tx(
            tx,
            &scope,
            &BTreeSet::from([TaskKey::new(TaskFamily::Task, &task.id)]),
        )
        .err()
        .unwrap();
        assert!(
            error
                .to_string()
                .contains("Task normalized/payload projection mismatch"),
            "{error:#}"
        );
        tx.execute_batch("ROLLBACK TO inconsistent_task; RELEASE inconsistent_task")?;
        tasks::load_task_domain_snapshot_tx(tx, &scope, &request)?.require_current()?;
        Ok(())
    })?;
    Ok(())
}

#[test]
fn message_wait_binding_for_same_owner_uses_primary_task_delta_and_replays_once() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    seed_target(&db, AgentStatus::AwakeIdle)?;
    let (task, scope) = seed_message_wait_task_for(&db, "target-agent")?;
    let mut source = caller();
    source.caller_agent_id = Some(task.agent_id.clone());
    let prepared =
        AgentMessageDeliveryService::prepare(request("same-owner-wait", "request"), source)?;
    let command = admission_command(&prepared);
    let mut capture = TaskCaptureRequest::current();
    let key = TaskKey::new(TaskFamily::Task, &task.id);
    capture.required_keys.insert(key.clone());
    let request = tasks::TaskDomainLoadRequest {
        recovery_at: None,
        query: Default::default(),
        capture,
        byte_limit: 64 * 1024 * 1024,
        record_limit: 65_536,
    };
    let before = db.transaction(|tx| {
        // Adding required_keys is explicit preparation, not a strict read.
        Ok(
            tasks::prepare_task_domain_snapshot_tx(tx, &scope, &request)?
                .require_current()?
                .resident,
        )
    })?;
    let commit = db
        .transitions()
        .commit_delivery_admission(&command, &prepared.record)?;
    assert!(commit.effects.related_task_deltas.is_empty());
    assert!(commit.effects.task_delta_requires_prepared_domain);
    assert_eq!(
        commit.effects.task_write_keys,
        BTreeSet::from([key.clone()])
    );
    let delta = commit.effects.task_delta.as_ref().unwrap();
    assert_eq!(delta.scope, scope);
    assert_eq!(delta.base_revision, before.coverage().revision);
    assert!(delta.revision > delta.base_revision);
    assert!(delta.records.iter().any(|record| record.locator.key == key));
    let installed = before.with_committed(delta)?;
    db.transaction(|tx| {
        let current =
            tasks::load_task_domain_snapshot_tx(tx, &scope, &request)?.require_current()?;
        assert_eq!(
            current.resident.coverage().revision,
            installed.coverage().revision
        );
        let proof = tasks::prepare_task_write_tx(tx, &scope, &BTreeSet::from([key.clone()]))?;
        assert_eq!(
            proof.task_before(&task.id)?.detail.as_ref().unwrap()["request_delivery_id"],
            prepared.record.delivery_id,
        );
        Ok(())
    })?;
    let replay = db
        .transitions()
        .commit_delivery_admission(&command, &prepared.record)?;
    assert!(replay.effects.task_delta.is_none());
    assert!(replay.effects.related_task_deltas.is_empty());
    assert!(replay.effects.task_write_keys.is_empty());
    Ok(())
}

#[test]
fn message_wait_binding_requires_original_owner_but_ignores_legacy_size_hints() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    seed_target(&db, AgentStatus::AwakeIdle)?;
    let (task, scope) = seed_message_wait_task(&db)?;
    let prepared = prepare("budgeted-wait", "request")?;
    let ledger = InputEvidenceBudgetLedger::new(crate::config::StateMemoryLimits::default())?;
    let request = tasks::TaskDomainLoadRequest {
        recovery_at: None,
        query: Default::default(),
        capture: TaskCaptureRequest::current(),
        byte_limit: 1,
        record_limit: 1,
    };
    db.transaction(|tx| {
        let decision = prepare_delivery_admission_tx(tx, &prepared.record)?;
        assert!(prepare_message_wait_task_write_tx(tx, Some(&decision), None).is_err());
        let mut budget = MessageWaitTaskWriteBudget {
            owner_scope: Some(scope.clone()),
            request: &request,
            ledger: &ledger,
            memory: None,
        };
        assert!(prepare_message_wait_task_write_tx(tx, Some(&decision), Some(&mut budget)).is_ok());
        Ok(())
    })?;
    assert_eq!(db.tasks().latest(&task.id)?, Some(task));
    assert!(db
        .agent_message_deliveries()
        .latest(&prepared.record.delivery_id)?
        .is_none());
    Ok(())
}

#[test]
fn accepted_delivery_is_idempotent_and_survives_restart() -> Result<()> {
    let (dir, db) = runtime_db()?;
    seed_target(&db, AgentStatus::AwakeIdle)?;
    let prepared = prepare("stable-key", "hello")?;
    assert_eq!(prepared.message.turn_id, None);
    assert_eq!(prepared.message.task_id, None);
    assert_eq!(prepared.message.work_item_id, None);
    assert!(db
        .queue_entries()
        .latest_for_preparation(&prepared.message.id)?
        .is_none());
    assert!(db
        .agent_message_deliveries()
        .latest_for_message_preparation(&prepared.message.id)?
        .is_none());
    let first = db
        .transitions()
        .commit_delivery_admission(&admission_command(&prepared), &prepared.record)?;
    let first = first.delivery_receipt.context("missing delivery receipt")?;
    assert_eq!(first.outcome, AgentMessageDeliveryOutcome::Accepted);
    assert_eq!(first.state, AgentMessageDeliveryState::Queued);
    assert!(!first.idempotent_replay);

    let replay = prepare("stable-key", "hello")?;
    let replay = db
        .transitions()
        .commit_delivery_admission(&admission_command(&replay), &replay.record)?;
    let replay = replay.delivery_receipt.context("missing replay receipt")?;
    assert_eq!(replay.delivery_id, first.delivery_id);
    assert!(replay.idempotent_replay);
    assert_eq!(db.queue_entries().latest_all()?.len(), 1);
    assert_eq!(
        serde_json::to_value(
            db.queue_entries()
                .latest_for_preparation(&prepared.message.id)?
        )?,
        serde_json::to_value(db.queue_entries().latest(&prepared.message.id)?)?
    );
    assert_eq!(
        serde_json::to_value(
            db.agent_message_deliveries()
                .latest_for_message_preparation(&prepared.message.id)?
        )?,
        serde_json::to_value(
            db.agent_message_deliveries()
                .latest_for_message(&prepared.message.id)?
        )?
    );

    let stored = db
        .agent_message_deliveries()
        .latest(&first.delivery_id)?
        .context("missing delivery ledger record")?;
    assert_eq!(
        stored.admission_evidence.principal_id.as_deref(),
        Some("runtime:agent-invocation")
    );
    assert_eq!(stored.admission_evidence.matched_rule_index, Some(1));
    assert_eq!(
        stored.caller.caller_agent_id.as_deref(),
        Some("caller-agent")
    );
    assert_eq!(
        stored.caller.current_turn_id.as_deref(),
        Some("turn-delivery")
    );
    assert_eq!(
        stored.caller.current_task_id.as_deref(),
        Some("task-delivery")
    );
    assert_eq!(
        stored.caller.current_work_item_id.as_deref(),
        Some("work-delivery")
    );

    let database_path = dir.path().join("state/runtime.sqlite");
    let lock_path = dir.path().join("state/runtime.lock");
    drop(db);
    let reopened = RuntimeDb::open_and_migrate(database_path, lock_path)?;
    let receipt = reopened
        .agent_message_deliveries()
        .receipt(&first.delivery_id)?
        .context("delivery receipt did not survive restart")?;
    assert_eq!(receipt.state, AgentMessageDeliveryState::Queued);
    assert_eq!(
        receipt.correlation_id.as_deref(),
        Some("correlation-delivery")
    );
    Ok(())
}

#[test]
fn persistent_independent_peer_invocation_uses_auditable_derived_grant() -> Result<()> {
    let (dir, db) = runtime_db()?;
    seed_target(&db, AgentStatus::AwakeIdle)?;
    let prepared = prepare_from_peer("peer-default", "delegate work")?;
    let accepted = db
        .transitions()
        .commit_delivery_admission(&admission_command(&prepared), &prepared.record)?;
    let delivery_id = accepted
        .delivery_receipt
        .context("missing accepted peer receipt")?
        .delivery_id;
    let stored = db
        .agent_message_deliveries()
        .latest(&delivery_id)?
        .context("missing peer delivery")?;
    assert_eq!(stored.outcome, AgentMessageDeliveryOutcome::Accepted);
    assert_eq!(stored.admission_evidence.matched_rule_index, None);
    assert_eq!(
        stored.admission_evidence.derived_grant,
        Some(AgentMessageDerivedGrant::LocalPeerInvocation)
    );

    let database_path = dir.path().join("state/runtime.sqlite");
    let lock_path = dir.path().join("state/runtime.lock");
    drop(db);
    let reopened = RuntimeDb::open_and_migrate(database_path, lock_path)?;
    assert_eq!(
        reopened
            .agent_message_deliveries()
            .latest(&delivery_id)?
            .context("peer delivery did not survive restart")?
            .admission_evidence
            .derived_grant,
        Some(AgentMessageDerivedGrant::LocalPeerInvocation)
    );
    Ok(())
}

#[test]
fn routed_message_round_trips_through_message_repository_and_legacy_decode() -> Result<()> {
    let (dir, db) = runtime_db()?;
    seed_target(&db, AgentStatus::AwakeIdle)?;
    seed_routed_source_delivery(&db)?;
    let mut request = request("routing-roundtrip", "forwarded payload");
    request.forward = true;
    let prepared = AgentMessageDeliveryService::prepare(request, routed_caller())?;
    let expected = prepared
        .message
        .routing_context
        .clone()
        .context("prepared routing context missing")?;

    db.transitions()
        .commit_delivery_admission(&admission_command(&prepared), &prepared.record)?;
    let stored = db
        .messages()
        .recent(Some("target-agent"), 10)?
        .into_iter()
        .find(|message| message.id == prepared.message.id)
        .context("message repository did not persist routed message")?;
    assert_eq!(stored.routing_context, Some(expected.clone()));

    let database_path = dir.path().join("state/runtime.sqlite");
    let lock_path = dir.path().join("state/runtime.lock");
    drop(db);
    let reopened = RuntimeDb::open_and_migrate(database_path, lock_path)?;
    let replayed = reopened
        .messages()
        .recent(Some("target-agent"), 10)?
        .into_iter()
        .find(|message| message.id == prepared.message.id)
        .context("routed message did not survive restart")?;
    assert_eq!(replayed.routing_context, Some(expected));

    let mut legacy = serde_json::to_value(&replayed)?;
    legacy
        .as_object_mut()
        .expect("message payload must be an object")
        .remove("routing_context");
    let decoded: MessageEnvelope = serde_json::from_value(legacy)?;
    assert_eq!(decoded.routing_context, None);
    Ok(())
}

/// A pre-upgrade accepted source delivery: no chain id was recorded, so the
/// source delivery id becomes the compatibility chain anchor.
fn seed_routed_source_delivery(db: &RuntimeDb) -> Result<()> {
    let route = routed_caller()
        .inherited_routing_context
        .context("routed caller is missing its route")?;
    let mut message = MessageEnvelope::new(
        "caller-agent",
        MessageKind::InternalFollowup,
        MessageOrigin::Task {
            task_id: "incoming-task".into(),
        },
        AuthorityClass::ExternalEvidence,
        Priority::Normal,
        MessageBody::Text {
            text: "incoming request".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::RuntimeSystem,
        AdmissionContext::RuntimeOwned,
    );
    message.id = route.message_id.clone();
    message.routing_context = Some(route);
    let delivery = accepted_reply_delivery(&message, "origin-agent", "incoming-source")?;
    db.transaction(|tx| insert_delivery_tx(tx, &delivery))
}

#[test]
fn local_peer_default_excludes_declarations_and_non_runtime_sources() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    seed_target(&db, AgentStatus::Asleep)?;
    db.agent_canonical_relations()
        .upsert_message_policy(&AgentMessagePolicyRecord {
            agent_id: "target-agent".into(),
            revision: 1,
            default_effect: AgentPolicyEffect::Deny,
            rules: vec![],
            created_at: Utc::now(),
        })?;
    for declared in [None, Some("caller-agent"), Some("target-agent")] {
        for invoke in [false, true] {
            let remote = crate::host::RuntimeHost::prepare_remote_message(
                "remote".into(),
                "target-agent".into(),
                1,
                "agent:caller-agent".into(),
                declared.map(str::to_string),
                invoke,
            )?;
            let denied = db
                .agent_message_deliveries()
                .admit_without_queue(&remote.record)?;
            assert_eq!(
                denied.rejection_code,
                Some(AgentMessageDeliveryRejectionCode::MessageNotAuthorized)
            );
            assert_eq!(denied.lifecycle_snapshot.derived_grant, None);
            assert!(db.queue_entries().latest(&remote.message.id)?.is_none());
        }
    }
    for route in ["agent_invocation", "agent_message"] {
        let mut peer = peer_caller();
        peer.route = route.into();
        peer.admission_context = AdmissionContext::ExternalTriggerCapability;
        let external =
            AgentMessageDeliveryService::prepare(request(route, "claimed local caller"), peer)?;
        let denied = db
            .agent_message_deliveries()
            .admit_without_queue(&external.record)?;
        assert_eq!(
            denied.rejection_code,
            Some(AgentMessageDeliveryRejectionCode::MessageNotAuthorized)
        );
        assert!(db.queue_entries().latest(&external.message.id)?.is_none());
    }
    Ok(())
}

#[test]
fn explicit_peer_deny_overrides_the_derived_grant() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    seed_target(&db, AgentStatus::AwakeIdle)?;
    let identity = db
        .agent_identities()
        .latest("target-agent")?
        .context("missing target identity")?;
    db.agent_canonical_relations()
        .upsert_message_policy(&AgentMessagePolicyRecord {
            agent_id: identity.agent_id,
            revision: 1,
            default_effect: AgentPolicyEffect::Deny,
            rules: vec![AgentMessagePolicyRule {
                principal_kind: AgentMessagePrincipalKind::PeerAgent,
                principal_id: Some("caller-agent".into()),
                route: None,
                effect: AgentPolicyEffect::Deny,
            }],
            created_at: identity.created_at,
        })?;

    for route in ["agent_invocation", "agent_message"] {
        let mut peer = peer_caller();
        peer.route = route.into();
        let prepared = AgentMessageDeliveryService::prepare(request(route, "delegate work"), peer)?;
        let rejected = db
            .agent_message_deliveries()
            .admit_without_queue(&prepared.record)?;
        assert_eq!(
            rejected.rejection_code,
            Some(AgentMessageDeliveryRejectionCode::MessageNotAuthorized)
        );
        let stored = db
            .agent_message_deliveries()
            .latest(&rejected.delivery_id)?
            .context("missing rejected peer delivery")?;
        assert_eq!(stored.admission_evidence.matched_rule_index, Some(0));
        assert_eq!(stored.admission_evidence.derived_grant, None);
        assert!(db.queue_entries().latest(&prepared.message.id)?.is_none());
    }
    Ok(())
}

#[test]
fn ephemeral_independent_target_accepts_local_peer_invocation() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    seed_target(&db, AgentStatus::AwakeIdle)?;
    let identity = db
        .agent_identities()
        .latest("target-agent")?
        .context("missing target identity")?;
    db.agent_canonical_relations()
        .upsert_durability(&AgentDurabilityRecord {
            agent_id: identity.agent_id.clone(),
            durability: AgentCanonicalDurability::Ephemeral,
            revision: 1,
            created_at: identity.created_at,
        })?;
    db.agent_canonical_relations().upsert_lifecycle_attachment(
        &AgentLifecycleAttachmentRecord {
            agent_id: identity.agent_id,
            attachment: AgentLifecycleAttachment::Independent,
            revision: 1,
            created_at: identity.created_at,
        },
    )?;

    let prepared = prepare_from_peer("peer-ephemeral", "delegate work")?;
    let accepted = db
        .transitions()
        .commit_delivery_admission(&admission_command(&prepared), &prepared.record)?
        .delivery_receipt
        .context("missing ephemeral peer receipt")?;
    assert_eq!(accepted.outcome, AgentMessageDeliveryOutcome::Accepted);
    assert_eq!(
        accepted.lifecycle_snapshot.derived_grant,
        Some(AgentMessageDerivedGrant::LocalPeerInvocation)
    );
    Ok(())
}

#[test]
fn idempotency_conflict_is_typed_and_does_not_admit_twice() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    seed_target(&db, AgentStatus::AwakeIdle)?;
    let first = prepare("conflict-key", "first")?;
    db.transitions()
        .commit_delivery_admission(&admission_command(&first), &first.record)?;

    let conflicting = prepare("conflict-key", "different")?;
    let error = db
        .transitions()
        .commit_delivery_admission(&admission_command(&conflicting), &conflicting.record)
        .unwrap_err();
    assert!(error.downcast_ref::<AgentMessageDeliveryError>().is_some());
    assert_eq!(db.queue_entries().latest_all()?.len(), 1);
    Ok(())
}

#[test]
fn retryable_rejection_can_succeed_with_the_same_key() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    seed_target(&db, AgentStatus::Stopped)?;
    let rejected = prepare("retry-key", "retry me")?;
    let rejected = db
        .agent_message_deliveries()
        .admit_without_queue(&rejected.record)?;
    assert_eq!(rejected.outcome, AgentMessageDeliveryOutcome::Rejected);
    assert_eq!(
        rejected.rejection_code,
        Some(AgentMessageDeliveryRejectionCode::AgentStopped)
    );
    assert!(rejected.retryable);

    let mut state = db
        .agent_states()
        .latest("target-agent")?
        .context("missing target state")?;
    state.status = AgentStatus::AwakeIdle;
    db.agent_states().upsert_for_fixture(&state)?;
    let retry = prepare("retry-key", "retry me")?;
    let accepted = db
        .transitions()
        .commit_delivery_admission(&admission_command(&retry), &retry.record)?;
    let accepted = accepted
        .delivery_receipt
        .context("missing accepted retry receipt")?;
    assert_eq!(accepted.delivery_id, rejected.delivery_id);
    assert_eq!(accepted.outcome, AgentMessageDeliveryOutcome::Accepted);
    assert_eq!(accepted.state, AgentMessageDeliveryState::Queued);
    assert!(!accepted.idempotent_replay);
    Ok(())
}

#[test]
fn queue_lifecycle_and_deletion_fence_are_linearized() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    seed_target(&db, AgentStatus::AwakeIdle)?;
    let prepared = prepare("delete-race", "race")?;
    let accepted = db
        .transitions()
        .commit_delivery_admission(&admission_command(&prepared), &prepared.record)?;
    let delivery_id = accepted
        .delivery_receipt
        .context("missing delivery receipt")?
        .delivery_id;
    let queued = db
        .queue_entries()
        .latest(&prepared.message.id)?
        .context("missing queue entry")?;
    queue_transition(
        &db,
        &queued,
        QueueOperation::Claim,
        QueueEntryStatus::Dequeued,
    )?;
    assert_eq!(
        db.agent_message_deliveries()
            .latest(&delivery_id)?
            .context("missing dispatched delivery")?
            .state,
        AgentMessageDeliveryState::Dispatched
    );

    let identity = db
        .agent_identities()
        .latest("target-agent")?
        .context("missing target identity")?;
    db.agent_deletions()
        .begin("target-agent", identity.revision, "test", false)?;
    let cancelled = db
        .agent_message_deliveries()
        .latest(&delivery_id)?
        .context("missing cancelled delivery")?;
    assert_eq!(
        cancelled.state,
        AgentMessageDeliveryState::CancelledByDeletion
    );
    assert!(cancelled.terminal_at.is_some());

    let deleting = prepare("after-fence", "late")?;
    let rejected = db
        .agent_message_deliveries()
        .admit_without_queue(&deleting.record)?;
    assert_eq!(
        rejected.rejection_code,
        Some(AgentMessageDeliveryRejectionCode::AgentDeleting)
    );
    assert!(!rejected.retryable);

    let dequeued = db
        .queue_entries()
        .latest(&prepared.message.id)?
        .context("missing dequeued entry")?;
    queue_transition(
        &db,
        &dequeued,
        QueueOperation::Settle,
        QueueEntryStatus::Processed,
    )?;
    assert_eq!(
        db.agent_message_deliveries()
            .latest(&delivery_id)?
            .context("missing terminal delivery")?
            .state,
        AgentMessageDeliveryState::CancelledByDeletion
    );
    Ok(())
}

#[test]
fn scheduler_recovery_advances_delivery_projection_when_available() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    seed_target(&db, AgentStatus::AwakeIdle)?;
    let prepared = prepare("recovery-delivery", "recover")?;
    let accepted = db
        .transitions()
        .commit_delivery_admission(&admission_command(&prepared), &prepared.record)?;
    let delivery_id = accepted
        .delivery_receipt
        .context("missing delivery receipt")?
        .delivery_id;
    let queued = db
        .queue_entries()
        .latest(&prepared.message.id)?
        .context("missing queue entry")?;
    queue_transition(
        &db,
        &queued,
        QueueOperation::Claim,
        QueueEntryStatus::Dequeued,
    )?;
    let dequeued = db
        .queue_entries()
        .latest(&prepared.message.id)?
        .context("missing dequeued entry")?;

    recovery_transition(&db, &dequeued, QueueEntryStatus::Processed)?;

    assert_eq!(
        db.agent_message_deliveries()
            .latest(&delivery_id)?
            .context("missing recovered delivery")?
            .state,
        AgentMessageDeliveryState::Consumed
    );
    Ok(())
}

// ---------------------------------------------------------------------
// Shared message-chain delivery budgets
// ---------------------------------------------------------------------

fn chain_budget(db: &RuntimeDb, chain_id: &str) -> Result<Option<(i64, i64)>> {
    Ok(db
        .connection()?
        .query_row(
            "SELECT max_deliveries, accepted_count
             FROM agent_message_chain_budgets WHERE chain_id = ?1",
            [chain_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?)
}

fn chain_row_count(db: &RuntimeDb) -> Result<i64> {
    Ok(db.connection()?.query_row(
        "SELECT COUNT(*) FROM agent_message_chain_budgets",
        [],
        |row| row.get(0),
    )?)
}

fn stored_chain(db: &RuntimeDb, delivery_id: &str) -> Result<Option<String>> {
    Ok(db
        .agent_message_deliveries()
        .latest(delivery_id)?
        .context("missing accepted delivery")?
        .message_chain_id)
}

/// Mirror the post-upgrade first delivery of a seeded source: the chain is
/// that delivery id and already counts one delivery.
fn promote_source_chain(db: &RuntimeDb, source_message_id: &str) -> Result<String> {
    let mut delivery = db
        .agent_message_deliveries()
        .latest_for_message(source_message_id)?
        .context("seeded source delivery is missing")?;
    let chain_id = delivery.delivery_id.clone();
    delivery.message_chain_id = Some(chain_id.clone());
    db.transaction(|tx| {
        replace_delivery_tx(tx, &delivery)?;
        tx.execute(
            "INSERT INTO agent_message_chain_budgets
               (chain_id, max_deliveries, accepted_count, created_at)
             VALUES (?1, ?2, 1, ?3)",
            params![
                chain_id,
                holon_storage::agent_message_delivery::MESSAGE_CHAIN_MAX_DELIVERIES,
                timestamp(Utc::now())
            ],
        )?;
        Ok(())
    })?;
    Ok(chain_id)
}

fn prepare_send_in_turn(
    _db: &RuntimeDb,
    turn_id: &str,
    target: &str,
    key: &str,
) -> Result<crate::runtime::PreparedAgentMessageDelivery> {
    let mut sender = caller();
    sender.current_turn_id = Some(turn_id.to_owned());
    let mut send = request(key, "chain follow-up");
    send.target_agent_id = target.to_owned();
    send.correlation_id = None;
    send.causation_id = None;
    AgentMessageDeliveryService::prepare(send, sender)
}

fn admit_commit(
    db: &RuntimeDb,
    prepared: &crate::runtime::PreparedAgentMessageDelivery,
) -> Result<crate::runtime_db::transitions::TransitionCommit> {
    db.transitions()
        .commit_delivery_admission(&admission_command(prepared), &prepared.record)
}

fn admit(
    db: &RuntimeDb,
    prepared: &crate::runtime::PreparedAgentMessageDelivery,
) -> Result<AgentMessageDeliveryReceipt> {
    admit_commit(db, prepared)?
        .delivery_receipt
        .context("missing delivery receipt")
}

fn admit_concurrently(
    db: &RuntimeDb,
    pair: [crate::runtime::PreparedAgentMessageDelivery; 2],
) -> Result<Vec<AgentMessageDeliveryReceipt>> {
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let workers = pair.map(|prepared| {
        let db = db.clone();
        let barrier = barrier.clone();
        std::thread::spawn(move || {
            barrier.wait();
            admit(&db, &prepared)
        })
    });
    workers
        .into_iter()
        .map(|worker| worker.join().expect("chain race worker panicked"))
        .collect()
}

fn set_turn_inputs(db: &RuntimeDb, turn_id: &str, message_ids: &[String]) -> Result<()> {
    let mut turn = db
        .turn_records()
        .by_id(Some("caller-agent"), turn_id)?
        .context("seeded turn is missing")?;
    turn.input_message_ids = message_ids.to_vec();
    db.turn_records().upsert(&turn)
}

/// Re-anchor the live activation on another admitted input.
fn anchor_turn_on_message(db: &RuntimeDb, message_id: &str) -> Result<()> {
    db.transaction(|tx| {
        let payload: String = tx.query_row(
            "SELECT payload_json FROM execution_protocol_attempts
             WHERE agent_id = 'caller-agent' AND lifecycle_state = 'open'",
            [],
            |row| row.get(0),
        )?;
        let mut attempt: ExecutionAttempt = serde_json::from_str(&payload)?;
        attempt.source_message_id = Some(message_id.to_owned());
        tx.execute(
            "UPDATE execution_protocol_attempts SET payload_json = ?1
             WHERE agent_id = 'caller-agent' AND attempt_id = ?2",
            params![serde_json::to_string(&attempt)?, attempt.attempt_id],
        )?;
        Ok(())
    })?;
    let mut state = db
        .agent_states()
        .latest("caller-agent")?
        .context("seeded caller state is missing")?;
    state
        .current_execution_binding
        .as_mut()
        .context("seeded caller binding is missing")?
        .source_message_id = message_id.to_owned();
    db.agent_states().upsert_for_fixture(&state)
}

fn append_input(db: &RuntimeDb, message: &MessageEnvelope) -> Result<MessageEnvelope> {
    db.messages().append_with_index_changes(message, &[])
}

fn reply_envelope(id: &str, sender: &str, reply_to: &str) -> MessageEnvelope {
    let mut message = MessageEnvelope::new(
        "caller-agent",
        MessageKind::InternalFollowup,
        MessageOrigin::Task {
            task_id: format!("task-{id}"),
        },
        AuthorityClass::ExternalEvidence,
        Priority::Normal,
        MessageBody::Text {
            text: format!("request {id}"),
        },
    )
    .with_admission(
        MessageDeliverySurface::RuntimeSystem,
        AdmissionContext::RuntimeOwned,
    );
    message.id = id.to_owned();
    message.routing_context = Some(AgentMessageRoutingContext {
        message_id: id.to_owned(),
        sender_agent_id: Some(sender.to_owned()),
        recipient_agent_id: "caller-agent".into(),
        reply_to_agent_id: Some(reply_to.to_owned()),
        correlation_id: None,
        in_reply_to_message_id: None,
        original_sender_agent_id: None,
        original_reply_to_agent_id: None,
    });
    message
}

fn prepare_reply_on_source(
    db: &RuntimeDb,
    source_message_id: &str,
    target: &str,
    key: &str,
) -> Result<crate::runtime::PreparedAgentMessageDelivery> {
    let source = db
        .messages()
        .recent(Some("caller-agent"), 64)?
        .into_iter()
        .find(|message| message.id == source_message_id)
        .context("seeded source message is missing")?;
    let mut sender = caller();
    sender.inherited_routing_context = source.routing_context.clone();
    let mut send = request(key, "reply");
    send.target_agent_id = target.to_owned();
    send.correlation_id = None;
    send.causation_id = None;
    AgentMessageDeliveryService::prepare(send, sender)
}

#[test]
fn chain_budget_bounds_one_shared_chain_and_isolates_other_chains() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    seed_target(&db, AgentStatus::AwakeIdle)?;
    let (_turn, inputs) = seed_reply_turn(&db, &["sender-a"])?;
    let chain = promote_source_chain(&db, &inputs[0].id)?;

    // The chain allows 16 deliveries in total, and this source is one of them.
    for index in 1..=15 {
        let prepared = prepare_send_in_turn(
            &db,
            "routing-turn",
            "target-agent",
            &format!("chain-{index}"),
        )?;
        let receipt = admit(&db, &prepared)?;
        assert_eq!(receipt.outcome, AgentMessageDeliveryOutcome::Accepted);
        assert_eq!(
            stored_chain(&db, &receipt.delivery_id)?.as_deref(),
            Some(chain.as_str())
        );
    }
    assert_eq!(chain_budget(&db, &chain)?, Some((16, 16)));

    let refused = prepare_send_in_turn(&db, "routing-turn", "target-agent", "chain-16")?;
    let commit = admit_commit(&db, &refused)?;
    let receipt = commit
        .delivery_receipt
        .clone()
        .context("missing delivery receipt")?;
    assert_eq!(receipt.outcome, AgentMessageDeliveryOutcome::Rejected);
    assert_eq!(
        receipt.rejection_code,
        Some(AgentMessageDeliveryRejectionCode::MessageChainBudgetExhausted)
    );
    assert!(!receipt.retryable);
    assert_eq!(commit.effects.audit_events.len(), 1);
    assert_eq!(
        commit.effects.audit_events[0].kind,
        "agent_message_chain_budget_exhausted"
    );
    assert!(db.queue_entries().latest(&refused.message.id)?.is_none());
    assert!(db
        .messages()
        .recent(Some("target-agent"), 64)?
        .iter()
        .all(|message| message.id != refused.message.id));
    assert_eq!(chain_budget(&db, &chain)?, Some((16, 16)));

    // An unrelated send opens its own chain and keeps working.
    let mut fresh = caller();
    fresh.current_turn_id = Some("turn-without-live-activation".into());
    let mut send = request("independent-chain", "independent");
    send.target_agent_id = "target-agent".into();
    let prepared = AgentMessageDeliveryService::prepare(send, fresh)?;
    let receipt = admit(&db, &prepared)?;
    assert_eq!(receipt.outcome, AgentMessageDeliveryOutcome::Accepted);
    assert_eq!(
        stored_chain(&db, &receipt.delivery_id)?.as_deref(),
        Some(receipt.delivery_id.as_str())
    );
    assert_eq!(chain_budget(&db, &receipt.delivery_id)?, Some((16, 1)));
    Ok(())
}

#[test]
fn unrelated_sends_and_selected_replies_bind_deterministic_chains() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    seed_target(&db, AgentStatus::AwakeIdle)?;
    let (_turn, inputs) = seed_reply_turn(&db, &["sender-a", "sender-b"])?;
    let chain_a = promote_source_chain(&db, &inputs[0].id)?;
    let secondary_chain = promote_source_chain(&db, &inputs[1].id)?;
    assert_ne!(chain_a, secondary_chain);
    // A second replyable source whose selected route points at the target.
    let source_b = append_input(&db, &reply_envelope("source-b", "sender-b", "target-agent"))?;
    let delivery = accepted_reply_delivery(&source_b, "sender-b", "source-b-delivery")?;
    db.transaction(|tx| insert_delivery_tx(tx, &delivery))?;
    let chain_b = promote_source_chain(&db, &source_b.id)?;
    assert_ne!(chain_a, chain_b);

    // Unrelated sends share the activation's main-input chain.
    for key in ["main-input-one", "main-input-two"] {
        let prepared = prepare_send_in_turn(&db, "routing-turn", "target-agent", key)?;
        let receipt = admit(&db, &prepared)?;
        assert_eq!(
            stored_chain(&db, &receipt.delivery_id)?.as_deref(),
            Some(chain_a.as_str())
        );
    }
    assert_eq!(chain_budget(&db, &chain_a)?, Some((16, 3)));

    // Selecting a route does not make a direct send a reply.
    let direct = prepare_reply(
        &db,
        "target-agent",
        Some(&inputs[1].id),
        false,
        "selected-direct",
    )?;
    let receipt = admit(&db, &direct)?;
    assert_eq!(receipt.outcome, AgentMessageDeliveryOutcome::Accepted);
    assert_eq!(
        stored_chain(&db, &receipt.delivery_id)?.as_deref(),
        Some(chain_a.as_str())
    );
    assert_eq!(chain_budget(&db, &chain_a)?, Some((16, 4)));
    assert_eq!(chain_budget(&db, &secondary_chain)?, Some((16, 1)));

    // A selected reply binds the selected source instead.
    let reply = prepare_reply_on_source(&db, &source_b.id, "target-agent", "selected-reply")?;
    assert_eq!(
        reply
            .message
            .routing_context
            .as_ref()
            .and_then(|route| route.in_reply_to_message_id.as_deref()),
        Some(source_b.id.as_str())
    );
    let receipt = admit(&db, &reply)?;
    assert_eq!(receipt.outcome, AgentMessageDeliveryOutcome::Accepted);
    assert_eq!(
        stored_chain(&db, &receipt.delivery_id)?.as_deref(),
        Some(chain_b.as_str())
    );
    assert_eq!(chain_budget(&db, &chain_b)?, Some((16, 2)));
    assert_eq!(chain_budget(&db, &chain_a)?, Some((16, 4)));
    Ok(())
}

#[test]
fn concurrent_last_allowance_has_exactly_one_winner() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    seed_target(&db, AgentStatus::AwakeIdle)?;
    let (_turn, inputs) = seed_reply_turn(&db, &["sender-a"])?;
    let chain = promote_source_chain(&db, &inputs[0].id)?;
    for index in 1..=14 {
        let prepared = prepare_send_in_turn(
            &db,
            "routing-turn",
            "target-agent",
            &format!("fill-{index}"),
        )?;
        admit(&db, &prepared)?;
    }
    assert_eq!(chain_budget(&db, &chain)?, Some((16, 15)));

    let left = prepare_send_in_turn(&db, "routing-turn", "target-agent", "race-left")?;
    let right = prepare_send_in_turn(&db, "routing-turn", "target-agent", "race-right")?;
    let mut accepted = 0;
    let mut refused = 0;
    for receipt in admit_concurrently(&db, [left, right])? {
        match receipt.outcome {
            AgentMessageDeliveryOutcome::Accepted => accepted += 1,
            AgentMessageDeliveryOutcome::Rejected => {
                assert_eq!(
                    receipt.rejection_code,
                    Some(AgentMessageDeliveryRejectionCode::MessageChainBudgetExhausted)
                );
                refused += 1;
            }
        }
    }
    assert_eq!((accepted, refused), (1, 1));
    assert_eq!(chain_budget(&db, &chain)?, Some((16, 16)));
    Ok(())
}

#[test]
fn activation_anchor_skips_a_non_chainable_main_input() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    seed_target(&db, AgentStatus::AwakeIdle)?;
    let (_turn, inputs) = seed_reply_turn(&db, &["sender-a"])?;
    let chain = promote_source_chain(&db, &inputs[0].id)?;

    // A runtime-owned follow-up that carries no chainable source stays first
    // in admission order without becoming the anchor.
    let mut refill = MessageEnvelope::new(
        "caller-agent",
        MessageKind::InternalFollowup,
        MessageOrigin::System {
            subsystem: "scheduler_refill".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Background,
        MessageBody::Text {
            text: "continue".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::RuntimeSystem,
        AdmissionContext::RuntimeOwned,
    );
    refill.turn_id = Some("routing-turn".into());
    let refill = append_input(&db, &refill)?;
    set_turn_inputs(
        &db,
        "routing-turn",
        &[refill.id.clone(), inputs[0].id.clone()],
    )?;
    anchor_turn_on_message(&db, &refill.id)?;

    let prepared = prepare_send_in_turn(&db, "routing-turn", "target-agent", "after-refill")?;
    let receipt = admit(&db, &prepared)?;
    assert_eq!(
        stored_chain(&db, &receipt.delivery_id)?.as_deref(),
        Some(chain.as_str())
    );
    assert_eq!(chain_budget(&db, &chain)?, Some((16, 2)));
    Ok(())
}

/// Seed the parent-side request delivery of an existing-agent invocation.
fn seed_invocation_request_delivery(db: &RuntimeDb) -> Result<AgentMessageDeliveryRecord> {
    let mut sender = caller();
    sender.current_task_id = Some("invoke-task".into());
    let mut send = request("invocation-request", "please answer");
    send.target_agent_id = "target-agent".into();
    send.correlation_id = Some("invoke-task".into());
    send.causation_id = None;
    let mut delivery = AgentMessageDeliveryService::prepare(send, sender)?.record;
    delivery.outcome = AgentMessageDeliveryOutcome::Accepted;
    delivery.state = AgentMessageDeliveryState::Queued;
    delivery.accepted_at = Some(Utc::now());
    let task = crate::types::TaskRecord {
        id: "invoke-task".into(),
        agent_id: "caller-agent".into(),
        kind: crate::types::TaskKind::AgentMessageWait,
        status: crate::types::TaskStatus::Running,
        created_at: Utc::now(),
        updated_at: Utc::now(),
        parent_message_id: None,
        work_item_id: None,
        summary: None,
        detail: Some(serde_json::json!({
            "request_delivery_id": delivery.delivery_id.clone(),
            "target_agent_id": "target-agent",
        })),
        recovery: None,
    };
    db.tasks().upsert(&task)?;
    db.transaction(|tx| insert_delivery_tx(tx, &delivery))?;
    Ok(delivery)
}

fn seed_task_result_settlement(
    db: &RuntimeDb,
    result_message_id: &str,
    activation_id: &str,
) -> Result<()> {
    let now = Utc::now();
    let record = crate::runtime_db::task_result_settlement::TaskResultSettlementRecord {
        result_identity: format!("task_result_{result_message_id}"),
        agent_id: "caller-agent".into(),
        task_id: "invoke-task".into(),
        message_id: result_message_id.into(),
        work_item_id: None,
        rejoin_generation: 1,
        source: crate::domain::execution_protocol::TaskRejoinSource::ParentTurn {
            parent_turn_id: "routing-turn".into(),
        },
        task_status: "completed".into(),
        state: crate::runtime_db::task_result_settlement::TaskResultSettlementState::CallerAdmitted,
        activation_id: Some(activation_id.into()),
        disposition: None,
        created_at: now,
        updated_at: now,
        admitted_at: Some(now),
        settled_at: None,
        deferred_reason: None,
        deferred_at: None,
        next_recheck_at: None,
        recovery_epoch: 0,
        recovery_attempts: 0,
        last_recovery_root_attempt_id: None,
        last_recovery_admitted_at: None,
        recovery_paused_at: None,
        recovery_diagnostic_at: None,
        source_projection: None,
        reply_projection: None,
    };
    db.transaction(|tx| {
        tx.execute(
            "INSERT INTO task_result_settlements (
               result_identity, agent_id, task_id, message_id, rejoin_generation,
               parent_turn_id, state, activation_id, created_at, updated_at,
               admitted_at, payload_json
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                record.result_identity,
                record.agent_id,
                record.task_id,
                record.message_id,
                record.rejoin_generation as i64,
                "routing-turn",
                "caller_admitted",
                activation_id,
                timestamp(now),
                timestamp(now),
                timestamp(now),
                serde_json::to_string(&record)?,
            ],
        )?;
        Ok(())
    })
}

fn seed_task_result_input(db: &RuntimeDb, result_message_id: &str) -> Result<MessageEnvelope> {
    let mut message = MessageEnvelope::new(
        "caller-agent",
        MessageKind::InternalFollowup,
        MessageOrigin::System {
            subsystem: "task_result_recovery".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Background,
        MessageBody::Text {
            text: "Handle the pending task result.".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::RuntimeSystem,
        AdmissionContext::RuntimeOwned,
    );
    message.turn_id = Some("routing-turn".into());
    message
        .source_refs
        .insert("task_result_message_id".into(), result_message_id.into());
    message.source_refs.insert(
        "task_result_identity".into(),
        format!("task_result_{result_message_id}"),
    );
    message
        .source_refs
        .insert("task_result_rejoin_generation".into(), "1".into());
    message
        .source_refs
        .insert("task_result_parent_turn_id".into(), "routing-turn".into());
    append_input(db, &message)
}

#[test]
fn admitted_task_rejoin_main_input_outranks_other_agent_messages() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    seed_target(&db, AgentStatus::AwakeIdle)?;
    let (_turn, inputs) = seed_reply_turn(&db, &["sender-a"])?;
    let request = seed_invocation_request_delivery(&db)?;
    let mut result = MessageEnvelope::new(
        "caller-agent",
        MessageKind::TaskResult,
        MessageOrigin::Task {
            task_id: "invoke-task".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Next,
        MessageBody::Text {
            text: "A final brief was accepted.".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::TaskRejoin,
        AdmissionContext::RuntimeOwned,
    );
    result.task_id = Some("invoke-task".into());
    let input = append_input(&db, &result)?;
    seed_task_result_settlement(&db, &input.id, "routing-activation")?;
    set_turn_inputs(
        &db,
        "routing-turn",
        &[inputs[0].id.clone(), input.id.clone()],
    )?;
    anchor_turn_on_message(&db, &input.id)?;
    assert_eq!(chain_row_count(&db)?, 0);

    let prepared = prepare_send_in_turn(&db, "routing-turn", "target-agent", "after-rejoin")?;
    let receipt = admit(&db, &prepared)?;
    assert_eq!(
        stored_chain(&db, &receipt.delivery_id)?.as_deref(),
        Some(request.delivery_id.as_str())
    );
    assert_eq!(chain_budget(&db, &request.delivery_id)?, Some((16, 2)));
    Ok(())
}

#[test]
fn existing_agent_task_result_continuation_keeps_the_request_chain() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    seed_target(&db, AgentStatus::AwakeIdle)?;
    seed_reply_turn(&db, &["sender-a"])?;
    let request = seed_invocation_request_delivery(&db)?;
    seed_task_result_settlement(&db, "result-precise", "routing-activation")?;
    let input = seed_task_result_input(&db, "result-precise")?;
    set_turn_inputs(&db, "routing-turn", &[input.id.clone()])?;
    anchor_turn_on_message(&db, &input.id)?;

    let prepared = prepare_send_in_turn(&db, "routing-turn", "target-agent", "after-result")?;
    let receipt = admit(&db, &prepared)?;
    assert_eq!(receipt.outcome, AgentMessageDeliveryOutcome::Accepted);
    assert_eq!(
        stored_chain(&db, &receipt.delivery_id)?.as_deref(),
        Some(request.delivery_id.as_str())
    );
    // The pre-upgrade request delivery is the compatibility anchor, so this
    // continuation is the second delivery of the chain.
    assert_eq!(chain_budget(&db, &request.delivery_id)?, Some((16, 2)));

    // A result that this activation did not admit is not a chain source.
    let (_dir, unadmitted) = runtime_db()?;
    seed_target(&unadmitted, AgentStatus::AwakeIdle)?;
    seed_reply_turn(&unadmitted, &["sender-a"])?;
    seed_invocation_request_delivery(&unadmitted)?;
    seed_task_result_settlement(&unadmitted, "result-historical", "another-activation")?;
    let input = seed_task_result_input(&unadmitted, "result-historical")?;
    set_turn_inputs(&unadmitted, "routing-turn", &[input.id.clone()])?;
    anchor_turn_on_message(&unadmitted, &input.id)?;
    let prepared = prepare_send_in_turn(&unadmitted, "routing-turn", "target-agent", "unrelated")?;
    let receipt = admit(&unadmitted, &prepared)?;
    assert_eq!(receipt.outcome, AgentMessageDeliveryOutcome::Accepted);
    assert_eq!(
        stored_chain(&unadmitted, &receipt.delivery_id)?.as_deref(),
        Some(receipt.delivery_id.as_str())
    );
    Ok(())
}

#[test]
fn chain_budget_survives_restart_and_replays_terminal_receipts() -> Result<()> {
    let (dir, db) = runtime_db()?;
    seed_target(&db, AgentStatus::AwakeIdle)?;
    let (_turn, inputs) = seed_reply_turn(&db, &["sender-a"])?;
    let chain = promote_source_chain(&db, &inputs[0].id)?;
    let mut last_accepted = None;
    for index in 1..=15 {
        let prepared = prepare_send_in_turn(
            &db,
            "routing-turn",
            "target-agent",
            &format!("restart-{index}"),
        )?;
        last_accepted = Some(admit(&db, &prepared)?.delivery_id);
    }
    let refused = prepare_send_in_turn(&db, "routing-turn", "target-agent", "restart-16")?;
    let rejected = admit(&db, &refused)?.delivery_id;
    assert_eq!(chain_budget(&db, &chain)?, Some((16, 16)));

    let database_path = dir.path().join("state/runtime.sqlite");
    let lock_path = dir.path().join("state/runtime.lock");
    drop(db);
    let reopened = RuntimeDb::open_and_migrate(database_path, lock_path)?;
    assert_eq!(chain_budget(&reopened, &chain)?, Some((16, 16)));

    // A replay of the last accepted delivery returns its original receipt
    // without consuming another allowance.
    let replay = prepare_send_in_turn(&reopened, "routing-turn", "target-agent", "restart-15")?;
    let receipt = admit(&reopened, &replay)?;
    assert_eq!(
        receipt.delivery_id,
        last_accepted.context("no accepted delivery")?
    );
    assert!(receipt.idempotent_replay);
    assert_eq!(chain_budget(&reopened, &chain)?, Some((16, 16)));

    // A replay of the rejection returns the same durable rejection.
    let replay = prepare_send_in_turn(&reopened, "routing-turn", "target-agent", "restart-16")?;
    let commit = admit_commit(&reopened, &replay)?;
    let receipt = commit
        .delivery_receipt
        .context("missing rejection receipt")?;
    assert_eq!(receipt.delivery_id, rejected);
    assert_eq!(
        receipt.rejection_code,
        Some(AgentMessageDeliveryRejectionCode::MessageChainBudgetExhausted)
    );
    assert!(receipt.idempotent_replay);
    assert!(commit.effects.audit_events.is_empty());
    let count: i64 = reopened.connection()?.query_row(
        "SELECT COUNT(*) FROM audit_events
         WHERE kind = 'agent_message_chain_budget_exhausted'
           AND json_extract(data_json, '$.data.delivery_id') = ?1",
        [&rejected],
        |row| row.get(0),
    )?;
    assert_eq!(count, 1);
    assert_eq!(chain_budget(&reopened, &chain)?, Some((16, 16)));
    Ok(())
}

#[test]
fn chain_budget_is_not_consumed_by_rejections_or_unapplied_transitions() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    seed_target(&db, AgentStatus::AwakeIdle)?;

    // A target-policy rejection never reaches the chain ledger.
    db.agent_identities().upsert(&AgentIdentityRecord::new(
        "stopped-agent",
        AgentKind::Named,
        AgentVisibility::Private,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    ))?;
    let mut stopped = AgentState::new("stopped-agent");
    stopped.status = AgentStatus::Stopped;
    db.agent_states().upsert_for_fixture(&stopped)?;
    let mut denied_request = request("stopped-denied", "denied");
    denied_request.target_agent_id = "stopped-agent".into();
    let denied = AgentMessageDeliveryService::prepare(denied_request, caller())?;
    let receipt = admit(&db, &denied)?;
    assert_eq!(receipt.outcome, AgentMessageDeliveryOutcome::Rejected);
    assert_eq!(
        receipt.rejection_code,
        Some(AgentMessageDeliveryRejectionCode::AgentStopped)
    );
    assert_eq!(chain_row_count(&db)?, 0);

    let (_turn, inputs) = seed_reply_turn(&db, &["sender-a"])?;
    let chain = promote_source_chain(&db, &inputs[0].id)?;

    // A queue transition whose CAS does not apply releases its charge.
    let prepared = prepare_send_in_turn(&db, "routing-turn", "target-agent", "unapplied")?;
    let now = Utc::now();
    let entry = QueueEntryRecord {
        message_id: prepared.message.id.clone(),
        agent_id: "target-agent".into(),
        priority: Priority::Normal,
        status: QueueEntryStatus::Dequeued,
        created_at: now,
        updated_at: now,
    };
    let mut next = entry.clone();
    next.status = QueueEntryStatus::Queued;
    next.updated_at = now;
    let mut command = admission_command(&prepared);
    command.operation = QueueOperation::Requeue;
    command.mutation = QueueMutation::CompareAndSet {
        expected: entry,
        record: next,
    };
    command.notify_scheduler = false;
    let commit = db
        .transitions()
        .commit_delivery_admission(&command, &prepared.record)?;
    assert!(!commit.applied);
    assert_eq!(chain_budget(&db, &chain)?, Some((16, 1)));
    assert!(db
        .agent_message_deliveries()
        .latest(&prepared.record.delivery_id)?
        .is_none());

    // Cancelling an accepted delivery does not return its allowance.
    let prepared = prepare_send_in_turn(&db, "routing-turn", "target-agent", "cancel-me")?;
    admit(&db, &prepared)?;
    assert_eq!(chain_budget(&db, &chain)?, Some((16, 2)));
    let entry = db
        .queue_entries()
        .latest(&prepared.message.id)?
        .context("accepted delivery was not queued")?;
    queue_transition(
        &db,
        &entry,
        QueueOperation::Discard,
        QueueEntryStatus::Aborted,
    )?;
    assert_eq!(chain_budget(&db, &chain)?, Some((16, 2)));
    Ok(())
}

#[test]
fn chain_budget_migration_keeps_legacy_anchors_and_rejects_missing_rows() -> Result<()> {
    let (dir, db) = runtime_db()?;
    seed_target(&db, AgentStatus::AwakeIdle)?;
    assert_eq!(chain_row_count(&db)?, 0);
    let (_turn, inputs) = seed_reply_turn(&db, &["sender-a"])?;
    let legacy = db
        .agent_message_deliveries()
        .latest_for_message(&inputs[0].id)?
        .context("seeded source delivery is missing")?;
    assert!(legacy.message_chain_id.is_none());
    assert_eq!(chain_row_count(&db)?, 0);

    // The fixture contains only legacy deliveries. Rewind to a contiguous
    // ledger before chain budgets, including every newer schema step.
    db.transaction(|tx| {
        crate::runtime_db::migrations::rewind_post_v126_schema_for_test(tx)?;
        crate::runtime_db::migrations::rewind_canonical_work_schema_for_test(tx)?;
        tx.execute_batch(
            "DROP TABLE operator_inbox_causes;
             DROP TABLE operator_inbox_recent;
             DROP TABLE operator_inbox_work_owners;
             DROP TABLE agent_message_chain_budgets;
             DELETE FROM schema_migrations WHERE version >= 117;",
        )?;
        Ok(())
    })?;
    drop(db);
    let db = RuntimeDb::open_and_migrate(
        dir.path().join("state/runtime.sqlite"),
        dir.path().join("state/runtime.lock"),
    )?;
    assert_eq!(chain_row_count(&db)?, 0);
    assert!(stored_chain(&db, &legacy.delivery_id)?.is_none());

    // The first two continuations race to share one compatibility row,
    // which counts the pre-upgrade anchor as its first delivery.
    let first = prepare_send_in_turn(&db, "routing-turn", "target-agent", "legacy-one")?;
    let second = prepare_send_in_turn(&db, "routing-turn", "target-agent", "legacy-two")?;
    for receipt in admit_concurrently(&db, [first, second])? {
        assert_eq!(receipt.outcome, AgentMessageDeliveryOutcome::Accepted);
        assert_eq!(
            stored_chain(&db, &receipt.delivery_id)?.as_deref(),
            Some(legacy.delivery_id.as_str())
        );
    }
    assert_eq!(chain_row_count(&db)?, 1);
    assert_eq!(chain_budget(&db, &legacy.delivery_id)?, Some((16, 3)));

    // A recorded chain id without its budget row is an internal error.
    let source = reply_envelope("broken-source", "sender-a", "target-agent");
    let source = append_input(&db, &source)?;
    let delivery = accepted_reply_delivery(&source, "sender-a", "broken-source")?;
    db.transaction(|tx| insert_delivery_tx(tx, &delivery))?;
    let broken_chain = promote_source_chain(&db, &source.id)?;
    db.transaction(|tx| {
        tx.execute(
            "DELETE FROM agent_message_chain_budgets WHERE chain_id = ?1",
            [&broken_chain],
        )?;
        Ok(())
    })?;
    let reply = prepare_reply_on_source(&db, &source.id, "target-agent", "broken")?;
    let error = admit(&db, &reply)
        .err()
        .context("a recorded chain without its ledger row must fail")?;
    assert!(
        error.to_string().contains("without its budget row"),
        "{error}"
    );
    Ok(())
}
