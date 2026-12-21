use super::*;
use crate::{domain::execution_protocol::*, runtime_db::RuntimeDb, types::*};

#[test]
fn canonical_turn_membership_excludes_foreign_incarnations() -> Result<()> {
    let mut connection = rusqlite::Connection::open_in_memory()?;
    let tx = connection.transaction()?;
    tx.execute_batch(
            "CREATE TABLE turn_records(agent_id TEXT,turn_id TEXT,identity_incarnation INTEGER,input_evidence_revision INTEGER);
             CREATE TABLE input_evidence_prune_tombstones(agent_id TEXT,identity_incarnation INTEGER,family TEXT,record_id TEXT,prune_revision INTEGER);
             INSERT INTO turn_records VALUES('agent','turn',1,5);
             INSERT INTO input_evidence_prune_tombstones
               (agent_id,identity_incarnation,family,record_id,prune_revision)
             VALUES('agent',1,'turn','pruned',6);",
        )?;
    let first = InputEvidenceScope {
        agent_id: "agent".into(),
        identity_incarnation: 1,
    };
    let second = InputEvidenceScope {
        identity_incarnation: 2,
        ..first.clone()
    };
    for id in ["turn", "pruned"] {
        assert!(observed_turn(&tx, Some(&first), "agent", id)?);
        assert!(!observed_turn(&tx, Some(&second), "agent", id)?);
    }
    assert!(!observed_turn(&tx, Some(&first), "agent", "hint")?);
    Ok(())
}

#[test]
fn input_claim_only_isolation_requires_the_exact_dispatched_delivery() -> Result<()> {
    for variant in [
        "exact",
        "missing",
        "activation",
        "queued",
        "caller",
        "bindings",
    ] {
        let dir = tempfile::tempdir()?;
        let db = RuntimeDb::open_and_migrate(
            dir.path().join("runtime.sqlite"),
            dir.path().join("runtime.lock"),
        )?;
        db.transaction(|tx| {
                let caller = AgentMessageCallerContext {
                    caller_principal: "runtime:agent-invocation".into(),
                    caller_agent_id: Some("caller".into()),
                    principal_kind: AgentMessagePrincipalKind::RuntimeCapability,
                    route: "agent_invocation".into(),
                    origin: MessageOrigin::Task { task_id: "caller-task".into() },
                    authority_class: AuthorityClass::RuntimeInstruction,
                    delivery_surface: MessageDeliverySurface::RuntimeSystem,
                    admission_context: AdmissionContext::RuntimeOwned,
                    current_turn_id: Some("caller-turn".into()),
                    current_task_id: Some("caller-task".into()),
                    current_work_item_id: Some("caller-work".into()),
                    inherited_routing_context: None, routing_activation_id: None,
                };
                let mut prepared = crate::runtime::AgentMessageDeliveryService::prepare(
                    AgentMessageSendRequest {
                        target_agent_id: "target".into(),
                        content: MessageBody::Text { text: "legacy invocation".into() },
                        client_idempotency_key: "legacy".into(), correlation_id: None,
                        causation_id: None, requested_priority: None, forward: false, reply_context_id: None,
                    }, caller.clone(),
                )?;
                prepared.message.turn_id.clone_from(&caller.current_turn_id);
                prepared.message.task_id.clone_from(&caller.current_task_id);
                prepared.message.work_item_id.clone_from(&caller.current_work_item_id);
                let message = crate::runtime_db::evidence::append_message_tx(tx, &prepared.message)?.0;
                let mut state = AgentState::new("target");
                state.status = AgentStatus::AwakeRunning;
                state.current_run_id = Some("original-claim-run".into());
                crate::runtime_db::evidence::upsert_agent_state_tx(tx, &state)?;
                crate::runtime_db::repositories::upsert_queue_entry_tx(tx, &QueueEntryRecord {
                    message_id: message.id.clone(), agent_id: "target".into(),
                    priority: message.priority.clone(), status: QueueEntryStatus::Dequeued,
                    created_at: message.created_at, updated_at: message.created_at,
                })?;
                let attempt = ExecutionAttempt {
    input_projection: None,
                    attempt_id: "original-claim".into(), agent_id: "target".into(),
                    source_message_id: Some(message.id.clone()),
                    source: ExecutionSource {
                        identity: ExecutionSourceIdentity::QueueMessage { message_id: message.id.clone() },
                        generation: message.message_seq.unwrap(),
                    },
                    binding: crate::domain::execution_protocol::ExecutionBinding::AgentLifecycle {
                        agent_id: "target".into(),
                    },
                    provenance: ExecutionProvenance {
                        origin: ExecutionOrigin::Task, trust: ExecutionTrust::RuntimeInstruction,
                        priority: ExecutionPriority::Normal, correlation_id: None, causation_id: None,
                    },
                    admitted_fences: AdmittedFences {
                        source_revision: message.message_seq.unwrap(), work_item_source_revision: None,
                        work_item_generation: None, rejoin: None, agent_control_revision: 1,
                        host_registry_revision: 1,
                    },
                    state: ExecutionAttemptState::Open, run_id: None, turn_id: None,
                    recovery_of_attempt_id: None, terminal_outcome_id: None,
                    admitted_at: message.created_at.to_rfc3339(), terminal_at: None,
                };
                let mut execution = ExecutionProtocolState::empty("target");
                execution.attempts.insert(attempt.attempt_id.clone(), attempt.clone());
                crate::runtime_db::transitions::persist_state_tx(tx, &execution)?;
                let mut delivery = prepared.record;
                delivery.outcome = AgentMessageDeliveryOutcome::Accepted;
                delivery.state = AgentMessageDeliveryState::Dispatched;
                delivery.activation_id = Some(attempt.attempt_id.clone());
                match variant {
                    "activation" => delivery.activation_id = Some("different-claim".into()),
                    "queued" => delivery.state = AgentMessageDeliveryState::Queued,
                    "caller" => delivery.caller.caller_agent_id = Some("target".into()),
                    "bindings" => delivery.caller.current_turn_id = Some("different-turn".into()),
                    _ => {},
                }
                if variant != "missing" {
                    crate::runtime_db::agent_message_delivery::insert_delivery_tx(tx, &delivery)?;
                }
                let actual = crate::runtime_db::transitions::execution_protocol_repository::load_state_unchecked_tx(tx, "target")?;
                let proof = observe(tx, None, &actual.attempts[&attempt.attempt_id], None);
                if variant == "exact" {
                    assert!(proof?.turn_keys.is_empty());
                } else {
                    assert!(proof.is_err(), "{variant} must not grant claim-only isolation");
                }
                let stored: String = tx.query_row("SELECT payload_json FROM messages WHERE message_id=?1", [&message.id], |row| row.get(0))?;
                assert_eq!(serde_json::from_str::<MessageEnvelope>(&stored)?.turn_id, caller.current_turn_id);
                Ok(())
            })?;
    }
    Ok(())
}
