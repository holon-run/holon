//! Focused unit/contract tests for #5786:
//! Distinguishing peer message-wait receipts from parent-supervised child-task
//! receipts during Index cleanup using immutable admission evidence and
//! consistent typed canonical relations.

use super::*;
use crate::{
    runtime::{
        resident_input_evidence::InputEvidenceScope,
        resident_task::{TaskCaptureRequest, TaskFamily, TaskKey},
        AgentMessageDeliveryService,
    },
    runtime_db::{
        agent_relations::{independent_creation_records, supervised_creation_records},
        evidence::append_message_tx,
        input_mutation_receipts::{
            canonical_command_digest, InputMutationReceipt, InputMutationResult,
            PreparedInputMutation,
        },
        repositories::upsert_task_tx,
        task_snapshot,
        transitions::{
            InputMutationExecution, PreparedInputTransition, PreparedQueueTransition,
            QueueMutation, QueueOperation, QueueTransitionCommand,
        },
    },
    types::{
        AdmissionContext, AgentCanonicalDurability, AgentIdentityLifecycle, AgentKind,
        AgentMessageCallerContext, AgentMessageDeliveryRecord, AgentMessageDeliveryState,
        AgentMessageDerivedGrant, AgentMessagePolicyRecord, AgentMessagePolicyRule,
        AgentMessagePrincipalKind, AgentMessageSendRequest, AgentOwnership, AgentPolicyEffect,
        AgentProfilePreset, AgentVisibility, AuthorityClass, MessageBody, MessageDeliverySurface,
        MessageEnvelope, MessageKind, MessageOrigin, Priority, TaskKind, TaskRecord,
        TaskRecoverySpec, TaskStatus,
    },
};
use serde_json::json;
use std::collections::BTreeSet;

#[derive(Clone, Copy)]
enum TargetShape {
    IndependentNamed,
    IndependentNamedWithLineage,
    IndependentExplicitPolicy,
    SupervisedChildBySupervisor,
    SupervisedChildByNonSupervisorPeer,
    SupervisedChildByDefaultPeer,
}

struct MessageWaitFixture {
    _dir: tempfile::TempDir,
    db: RuntimeDb,
    caller_id: String,
    target_id: String,
    receipt: InputMutationReceipt,
    delivery_id: String,
    task: TaskRecord,
    caller_result: MessageEnvelope,
}

fn write_caller_task(db: &RuntimeDb, task: &TaskRecord) -> Result<()> {
    let scope = InputEvidenceScope {
        agent_id: task.agent_id.clone(),
        identity_incarnation: 1,
    };
    db.transaction(|tx| {
        let keys = BTreeSet::from([TaskKey::new(TaskFamily::Task, &task.id)]);
        let proof = task_snapshot::prepare_task_write_tx(tx, &scope, &keys)?;
        upsert_task_tx(tx, task)?;
        task_snapshot::register_task_writes_tx(
            tx,
            &proof,
            &keys,
            &AgentState::new(&task.agent_id),
            &task_snapshot::TaskDomainLoadRequest {
                recovery_at: None,
                query: Default::default(),
                capture: TaskCaptureRequest::current(),
                byte_limit: 64 * 1024 * 1024,
                record_limit: 65_536,
            },
        )?;
        Ok(())
    })
}

fn build_fixture(shape: TargetShape) -> Result<MessageWaitFixture> {
    let dir = tempfile::tempdir()?;
    let db = RuntimeDb::open_and_migrate(
        dir.path().join("runtime.sqlite"),
        dir.path().join("runtime.lock"),
    )?;
    let now = Utc::now();
    let caller_id = "caller-a".to_string();
    let target_id = "target-b".to_string();

    let caller = AgentIdentityRecord::new(
        &caller_id,
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    db.agent_identities().create_with_relations(
        &caller,
        &independent_creation_records(&caller, None, AgentCanonicalDurability::Persistent),
    )?;
    db.agent_states()
        .upsert_for_fixture(&AgentState::new(&caller_id))?;

    let (principal_kind, route, set_child_detail) = match shape {
        TargetShape::IndependentNamed => {
            let target = AgentIdentityRecord::new(
                &target_id,
                AgentKind::Named,
                AgentVisibility::Public,
                AgentOwnership::SelfOwned,
                AgentProfilePreset::PublicNamed,
                None,
                None,
            );
            db.agent_identities().create_with_relations(
                &target,
                &independent_creation_records(&target, None, AgentCanonicalDurability::Persistent),
            )?;
            (
                AgentMessagePrincipalKind::PeerAgent,
                "agent_invocation",
                false,
            )
        }
        TargetShape::IndependentExplicitPolicy => {
            let target = AgentIdentityRecord::new(
                &target_id,
                AgentKind::Named,
                AgentVisibility::Public,
                AgentOwnership::SelfOwned,
                AgentProfilePreset::PublicNamed,
                None,
                None,
            );
            let mut records =
                independent_creation_records(&target, None, AgentCanonicalDurability::Persistent);
            records.message_policy = Some(AgentMessagePolicyRecord {
                agent_id: target_id.clone(),
                revision: 2,
                default_effect: AgentPolicyEffect::Deny,
                rules: vec![AgentMessagePolicyRule {
                    principal_kind: AgentMessagePrincipalKind::PeerAgent,
                    principal_id: Some(caller_id.clone()),
                    route: Some("agent_invocation".into()),
                    effect: AgentPolicyEffect::Allow,
                }],
                created_at: now,
            });
            db.agent_identities()
                .create_with_relations(&target, &records)?;
            (
                AgentMessagePrincipalKind::PeerAgent,
                "agent_invocation",
                false,
            )
        }
        TargetShape::IndependentNamedWithLineage => {
            let creator = AgentIdentityRecord::new(
                "creator-agent",
                AgentKind::Named,
                AgentVisibility::Public,
                AgentOwnership::SelfOwned,
                AgentProfilePreset::PublicNamed,
                None,
                None,
            );
            db.agent_identities().create_with_relations(
                &creator,
                &independent_creation_records(&creator, None, AgentCanonicalDurability::Persistent),
            )?;
            let target = AgentIdentityRecord::new(
                &target_id,
                AgentKind::Named,
                AgentVisibility::Public,
                AgentOwnership::SelfOwned,
                AgentProfilePreset::PublicNamed,
                None,
                None,
            )
            .with_lineage_parent_agent_id(Some("creator-agent".into()));
            db.agent_identities().create_with_relations(
                &target,
                &independent_creation_records(
                    &target,
                    Some("creator-agent"),
                    AgentCanonicalDurability::Persistent,
                ),
            )?;
            (
                AgentMessagePrincipalKind::PeerAgent,
                "agent_invocation",
                false,
            )
        }
        TargetShape::SupervisedChildBySupervisor => {
            let target = AgentIdentityRecord::new(
                &target_id,
                AgentKind::Child,
                AgentVisibility::Private,
                AgentOwnership::ParentSupervised,
                AgentProfilePreset::PrivateChild,
                Some(caller_id.clone()),
                Some("task-spawn-child".into()),
            )
            .with_lineage_parent_agent_id(Some(caller_id.clone()));
            db.agent_identities().create_with_relations(
                &target,
                &supervised_creation_records(&target, &caller_id, "task-spawn-child", None),
            )?;
            (
                AgentMessagePrincipalKind::SupervisingParent,
                "supervision_follow_up",
                true,
            )
        }
        TargetShape::SupervisedChildByNonSupervisorPeer
        | TargetShape::SupervisedChildByDefaultPeer => {
            let supervisor = AgentIdentityRecord::new(
                "real-supervisor",
                AgentKind::Named,
                AgentVisibility::Public,
                AgentOwnership::SelfOwned,
                AgentProfilePreset::PublicNamed,
                None,
                None,
            );
            db.agent_identities().create_with_relations(
                &supervisor,
                &independent_creation_records(
                    &supervisor,
                    None,
                    AgentCanonicalDurability::Persistent,
                ),
            )?;
            let target = AgentIdentityRecord::new(
                &target_id,
                AgentKind::Child,
                AgentVisibility::Private,
                AgentOwnership::ParentSupervised,
                AgentProfilePreset::PrivateChild,
                Some("real-supervisor".into()),
                Some("task-spawn-child".into()),
            )
            .with_lineage_parent_agent_id(Some("real-supervisor".into()));
            let mut records =
                supervised_creation_records(&target, "real-supervisor", "task-spawn-child", None);
            if matches!(shape, TargetShape::SupervisedChildByNonSupervisorPeer) {
                let policy = records.message_policy.as_mut().unwrap();
                policy.revision += 1;
                policy.rules.push(AgentMessagePolicyRule {
                    principal_kind: AgentMessagePrincipalKind::PeerAgent,
                    principal_id: Some(caller_id.clone()),
                    route: Some("agent_invocation".into()),
                    effect: AgentPolicyEffect::Allow,
                });
            }
            db.agent_identities()
                .create_with_relations(&target, &records)?;
            (
                AgentMessagePrincipalKind::PeerAgent,
                "agent_invocation",
                true,
            )
        }
    };
    db.agent_states()
        .upsert_for_fixture(&AgentState::new(&target_id))?;

    let task_id = "task-wait-1".to_string();
    let initial_task = TaskRecord {
        id: task_id.clone(),
        agent_id: caller_id.clone(),
        kind: TaskKind::AgentMessageWait,
        status: TaskStatus::Queued,
        created_at: now,
        updated_at: now,
        parent_message_id: None,
        work_item_id: None,
        summary: Some("message wait".into()),
        detail: Some(json!({
            "target_agent_id": target_id,
            "business_completion": false,
        })),
        recovery: Some(TaskRecoverySpec::AgentMessageWait {
            summary: "message wait".into(),
            message: "hello".into(),
            target_agent_id: target_id.clone(),
            authority_class: AuthorityClass::OperatorInstruction,
            delivery_id: None,
            after_delivery_rowid: None,
            reply_deadline_at: None,
            requester_incarnation: Some(1),
        }),
    };
    write_caller_task(&db, &initial_task)?;

    let prepared_delivery = AgentMessageDeliveryService::prepare(
        AgentMessageSendRequest {
            target_agent_id: target_id.clone(),
            content: MessageBody::Text {
                text: "message wait request".into(),
            },
            client_idempotency_key: task_id.clone(),
            correlation_id: Some(task_id.clone()),
            causation_id: None,
            requested_priority: Some(Priority::Normal),
            forward: false,
            reply_context_id: None,
        },
        AgentMessageCallerContext {
            caller_principal: format!("agent:{caller_id}"),
            caller_agent_id: Some(caller_id.clone()),
            principal_kind,
            route: route.into(),
            origin: MessageOrigin::Task {
                task_id: task_id.clone(),
            },
            authority_class: AuthorityClass::OperatorInstruction,
            delivery_surface: MessageDeliverySurface::RuntimeSystem,
            admission_context: AdmissionContext::RuntimeOwned,
            current_turn_id: None,
            current_task_id: Some(task_id.clone()),
            current_work_item_id: None,
            inherited_routing_context: None,
            routing_activation_id: None,
        },
    )?;
    let delivery_id = prepared_delivery.record.delivery_id.clone();

    let caller_scope = InputEvidenceScope {
        agent_id: caller_id.clone(),
        identity_incarnation: 1,
    };
    let target_scope = InputEvidenceScope {
        agent_id: target_id.clone(),
        identity_incarnation: 1,
    };
    let mut queue = PreparedQueueTransition::new(QueueTransitionCommand {
        agent_id: target_id.clone(),
        operation: QueueOperation::Admit,
        mutation: QueueMutation::Upsert(QueueEntryRecord {
            message_id: prepared_delivery.message.id.clone(),
            agent_id: target_id.clone(),
            priority: prepared_delivery.message.priority.clone(),
            status: QueueEntryStatus::Queued,
            created_at: prepared_delivery.message.created_at,
            updated_at: prepared_delivery.message.created_at,
        }),
        scheduler_claim_work_item: None,
        agent_state: None,
        message_evidence: vec![prepared_delivery.message.clone()],
        transcript_entries: Vec::new(),
        turn_record: None,
        audit_events: Vec::new(),
        notify_scheduler: true,
        fault: None,
        brief_evidence: Vec::new(),
    });
    queue.delivery = Some(prepared_delivery.record.clone());
    queue.message_wait_scope = Some(caller_scope.clone());
    let prepared = PreparedInputTransition::queue(
        target_scope.clone(),
        "msg-wait-admit-nonce".into(),
        now,
        queue,
    )?
    .with_scope_group(vec![caller_scope, target_scope.clone()])?;

    let InputMutationExecution::Committed { receipt, value } = db
        .transitions_in_scope(&target_scope)
        .commit_prepared_transition(&prepared)?
    else {
        bail!("message wait admission must commit");
    };
    assert!(value.applied);
    assert!(matches!(
        receipt.outcome.result,
        InputMutationResult::Transition
    ));

    // Advance delivery to Consumed and caller wait Task to Completed.
    db.transaction(|tx| {
        let raw: String = tx.query_row(
            "SELECT payload_json FROM agent_message_deliveries WHERE delivery_id = ?1",
            [&delivery_id],
            |r| r.get(0),
        )?;
        let mut delivery: AgentMessageDeliveryRecord = serde_json::from_str(&raw)?;
        assert!(delivery.advance_state(
            AgentMessageDeliveryState::Consumed,
            now + chrono::Duration::seconds(1),
            None,
        ));
        tx.execute(
            "UPDATE agent_message_deliveries SET state = 'consumed', updated_at = ?2, payload_json = ?3
             WHERE delivery_id = ?1",
            params![
                delivery_id,
                delivery.updated_at.to_rfc3339(),
                serde_json::to_string(&delivery)?,
            ],
        )?;
        Ok(())
    })?;

    let mut task = db.tasks().latest(&task_id)?.unwrap();
    if set_child_detail {
        task.detail
            .as_mut()
            .unwrap()
            .as_object_mut()
            .unwrap()
            .insert("child_agent_id".into(), json!(target_id));
    }
    task.status = TaskStatus::Completed;
    task.updated_at = now + chrono::Duration::seconds(2);
    write_caller_task(&db, &task)?;
    let task = db.tasks().latest(&task_id)?.unwrap();

    let mut caller_result = MessageEnvelope::new(
        &caller_id,
        MessageKind::TaskResult,
        MessageOrigin::Task {
            task_id: task.id.clone(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Next,
        MessageBody::Text {
            text: "caller result must survive target purge".into(),
        },
    );
    caller_result.id = format!("message:agent-message-wait:{}", task.id);
    caller_result.task_id = Some(task.id.clone());
    db.transaction(|tx| {
        append_message_tx(tx, &caller_result)?;
        Ok(())
    })?;
    let caller_result = db
        .messages()
        .by_id(Some(&caller_id), &caller_result.id)?
        .unwrap();

    Ok(MessageWaitFixture {
        _dir: dir,
        db,
        caller_id,
        target_id,
        receipt,
        delivery_id,
        task,
        caller_result,
    })
}

fn fence_and_settle(db: &RuntimeDb, agent_id: &str) -> Result<()> {
    let identity = db.agent_identities().latest(agent_id)?.unwrap();
    db.agent_deletions()
        .begin(agent_id, identity.revision, "test", false)?;
    settle_execution(db, agent_id, identity.incarnation, Utc::now())
}

fn rewrite_receipt(db: &RuntimeDb, receipt: &InputMutationReceipt) -> Result<()> {
    let digest = canonical_command_digest(&json!({
        "prepared": receipt.prepared,
        "outcome": receipt.outcome,
        "committed_at": receipt.committed_at,
    }))?;
    db.transaction(|tx| {
        assert_eq!(
            tx.execute(
                "UPDATE input_mutation_receipts
                 SET prepared_json = ?2, scopes_json = ?3, scope_digest = ?4,
                     outcome_json = ?5, result_digest = ?6
                 WHERE command_nonce = ?1",
                params![
                    receipt.prepared.command_nonce(),
                    serde_json::to_string(&receipt.prepared)?,
                    serde_json::to_string(receipt.prepared.scopes())?,
                    receipt.prepared.scope_digest(),
                    serde_json::to_string(&receipt.outcome)?,
                    digest,
                ],
            )?,
            1
        );
        Ok(())
    })
}

fn sync_delivery_from_receipt_ack(db: &RuntimeDb, receipt: &InputMutationReceipt) -> Result<()> {
    let original = receipt.outcome.delivery_receipt.as_ref().unwrap();
    db.transaction(|tx| {
        let raw: String = tx.query_row(
            "SELECT payload_json FROM agent_message_deliveries WHERE delivery_id = ?1",
            [&original.delivery_id],
            |r| r.get(0),
        )?;
        let mut delivery: AgentMessageDeliveryRecord = serde_json::from_str(&raw)?;
        delivery.admission_evidence = original.lifecycle_snapshot.clone();
        delivery.caller.principal_kind = original.lifecycle_snapshot.principal_kind;
        delivery.caller.route = original.lifecycle_snapshot.route.clone();
        tx.execute(
            "UPDATE agent_message_deliveries SET payload_json = ?2 WHERE delivery_id = ?1",
            params![original.delivery_id, serde_json::to_string(&delivery)?],
        )?;
        Ok(())
    })
}

fn private_snapshot(db: &RuntimeDb, agent_id: &str) -> Result<Vec<(String, Vec<String>)>> {
    db.transaction(|tx| {
        let mut rows = Vec::new();
        for (table, predicate) in private_history_selections_tx(tx)? {
            let mut stmt = tx.prepare(&format!(
                "SELECT * FROM {} WHERE {predicate}",
                quoted(table)
            ))?;
            let cols = stmt.column_count();
            let mut vals = stmt
                .query_map([agent_id], |row| {
                    (0..cols)
                        .map(|idx| row.get::<_, rusqlite::types::Value>(idx))
                        .collect::<rusqlite::Result<Vec<_>>>()
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?
                .into_iter()
                .map(|r| format!("{r:?}"))
                .collect::<Vec<_>>();
            vals.sort();
            rows.push((table.to_owned(), vals));
        }
        Ok(rows)
    })
}

fn assert_rejected_without_partial_purge(
    db: &RuntimeDb,
    agent_id: &str,
    expected_incarnation: u64,
    expected_diagnostic_substring: &str,
) -> Result<()> {
    let before = private_snapshot(db, agent_id)?;
    let export_err = format!(
        "{:#}",
        export_private_history(db, agent_id, expected_incarnation).unwrap_err()
    );
    assert!(
        export_err.contains("shared command history")
            && export_err.contains(expected_diagnostic_substring),
        "unexpected export error (expected substring '{expected_diagnostic_substring}'): {export_err}"
    );
    let purge_err = format!(
        "{:#}",
        purge_private_history(db, agent_id, expected_incarnation, Utc::now()).unwrap_err()
    );
    assert!(
        purge_err.contains("shared command history")
            && purge_err.contains(expected_diagnostic_substring),
        "unexpected purge error (expected substring '{expected_diagnostic_substring}'): {purge_err}"
    );
    assert_eq!(
        private_snapshot(db, agent_id)?,
        before,
        "rejection must leave zero partial purge"
    );
    db.transaction(|tx| {
        assert!(!proof_tx(tx, agent_id)?.unwrap().purged);
        Ok(())
    })?;
    Ok(())
}

#[test]
fn message_wait_target_purge_succeeds_for_peer_and_supervised_shapes() -> Result<()> {
    for (label, shape) in [
        ("independent_named", TargetShape::IndependentNamed),
        (
            "independent_named_with_lineage",
            TargetShape::IndependentNamedWithLineage,
        ),
        (
            "independent_explicit_policy",
            TargetShape::IndependentExplicitPolicy,
        ),
        (
            "supervised_child_by_supervisor",
            TargetShape::SupervisedChildBySupervisor,
        ),
        (
            "supervised_child_by_non_supervisor_peer",
            TargetShape::SupervisedChildByNonSupervisorPeer,
        ),
        (
            "supervised_child_by_default_peer",
            TargetShape::SupervisedChildByDefaultPeer,
        ),
        ("legacy_independent", TargetShape::IndependentNamed),
    ] {
        let mut fixture = build_fixture(shape)?;
        if label == "legacy_independent" {
            let ack = fixture.receipt.outcome.delivery_receipt.as_mut().unwrap();
            ack.lifecycle_snapshot.derived_grant =
                Some(AgentMessageDerivedGrant::PersistentIndependentPeerInvocation);
            rewrite_receipt(&fixture.db, &fixture.receipt)?;
            sync_delivery_from_receipt_ack(&fixture.db, &fixture.receipt)?;
        }
        fence_and_settle(&fixture.db, &fixture.target_id)?;

        let export = export_private_history(&fixture.db, &fixture.target_id, 1)
            .with_context(|| format!("export failed for {label}"))?;
        assert!(
            serde_json::to_string(&export)?.contains("msg-wait-admit-nonce"),
            "{label}: export must include target-owned shared receipt"
        );
        purge_private_history(&fixture.db, &fixture.target_id, 1, Utc::now())
            .with_context(|| format!("purge failed for {label}"))?;
        assert_private_history_cleared(&fixture.db, &fixture.target_id)?;

        // Caller's task and result message survive target purge untouched.
        assert_eq!(
            fixture.db.tasks().latest(&fixture.task.id)?,
            Some(fixture.task),
            "{label}: caller task must remain untouched"
        );
        assert_eq!(
            fixture
                .db
                .messages()
                .by_id(Some(&fixture.caller_id), &fixture.caller_result.id)?,
            Some(fixture.caller_result),
            "{label}: caller result message must remain untouched"
        );
        // Shared receipt and target delivery are gone.
        fixture.db.transaction(|tx| {
            assert!(!exists(
                tx,
                "SELECT EXISTS(SELECT 1 FROM input_mutation_receipts WHERE command_nonce = ?1)",
                fixture.receipt.prepared.command_nonce(),
            )?);
            assert!(!exists(
                tx,
                "SELECT EXISTS(SELECT 1 FROM agent_message_deliveries WHERE delivery_id = ?1)",
                &fixture.delivery_id,
            )?);
            Ok(())
        })?;
    }
    Ok(())
}

#[test]
fn message_wait_caller_first_purge_fails_closed_for_peer_and_supervised() -> Result<()> {
    // 1. Independent peer caller-first purge (#6026): caller purges cleanly while
    //    preserving target's immutable shared receipt and delivery record; later
    //    target purge removes the shared receipt cleanly.
    {
        let fixture = build_fixture(TargetShape::IndependentNamed)?;
        fence_and_settle(&fixture.db, &fixture.caller_id)?;

        let export = export_private_history(&fixture.db, &fixture.caller_id, 1)?;
        assert!(
            !serde_json::to_string(&export)?.contains("msg-wait-admit-nonce"),
            "caller export must leave target-owned shared receipt with target"
        );
        purge_private_history(&fixture.db, &fixture.caller_id, 1, Utc::now())?;
        assert_private_history_cleared(&fixture.db, &fixture.caller_id)?;

        // Target delivery and shared receipt survive untouched while target lives.
        fixture.db.transaction(|tx| {
            assert!(exists(
                tx,
                "SELECT EXISTS(SELECT 1 FROM input_mutation_receipts WHERE command_nonce = ?1)",
                fixture.receipt.prepared.command_nonce(),
            )?);
            assert!(exists(
                tx,
                "SELECT EXISTS(SELECT 1 FROM agent_message_deliveries WHERE delivery_id = ?1)",
                &fixture.delivery_id,
            )?);
            Ok(())
        })?;
        assert!(fixture.db.tasks().latest(&fixture.task.id)?.is_none());

        // Subsequent target purge cleans up both the delivery and the shared receipt.
        fence_and_settle(&fixture.db, &fixture.target_id)?;
        purge_private_history(&fixture.db, &fixture.target_id, 1, Utc::now())?;
        assert_private_history_cleared(&fixture.db, &fixture.target_id)?;
        fixture.db.transaction(|tx| {
            assert!(!exists(
                tx,
                "SELECT EXISTS(SELECT 1 FROM input_mutation_receipts WHERE command_nonce = ?1)",
                fixture.receipt.prepared.command_nonce(),
            )?);
            assert!(!exists(
                tx,
                "SELECT EXISTS(SELECT 1 FROM agent_message_deliveries WHERE delivery_id = ?1)",
                &fixture.delivery_id,
            )?);
            Ok(())
        })?;
    }

    // 2. Supervised follow-up while child supervision is still open still fails closed.
    {
        let fixture = build_fixture(TargetShape::SupervisedChildBySupervisor)?;
        fence_and_settle(&fixture.db, &fixture.caller_id)?;
        assert_rejected_without_partial_purge(
            &fixture.db,
            &fixture.caller_id,
            1,
            "cannot purge before supervised child",
        )?;
    }
    Ok(())
}

#[test]
fn message_wait_rejects_incarnation_forged_ack_nonterminal_and_relation_conflicts() -> Result<()> {
    // 1. Target incarnation changed.
    {
        let fixture = build_fixture(TargetShape::IndependentNamed)?;
        fence_and_settle(&fixture.db, &fixture.target_id)?;
        fixture.db.transaction(|tx| {
            let mut target = identity_tx(tx, &fixture.target_id)?;
            target.incarnation = 2;
            tx.execute(
                "UPDATE agent_identities SET payload_json = ?2 WHERE agent_id = ?1",
                params![fixture.target_id, serde_json::to_string(&target)?],
            )?;
            write_proof_tx(tx, &fixture.target_id, 2, false, Utc::now())?;
            Ok(())
        })?;
        assert_rejected_without_partial_purge(
            &fixture.db,
            &fixture.target_id,
            2,
            "target incarnation differs",
        )?;
    }

    // 2. Caller incarnation changed.
    {
        let fixture = build_fixture(TargetShape::IndependentNamed)?;
        fence_and_settle(&fixture.db, &fixture.target_id)?;
        fixture.db.transaction(|tx| {
            let mut caller = identity_tx(tx, &fixture.caller_id)?;
            caller.incarnation = 2;
            tx.execute(
                "UPDATE agent_identities SET payload_json = ?2 WHERE agent_id = ?1",
                params![fixture.caller_id, serde_json::to_string(&caller)?],
            )?;
            Ok(())
        })?;
        assert_rejected_without_partial_purge(
            &fixture.db,
            &fixture.target_id,
            1,
            "caller incarnation differs",
        )?;
    }

    // 3. Forged ACK checksum.
    {
        let fixture = build_fixture(TargetShape::IndependentNamed)?;
        fence_and_settle(&fixture.db, &fixture.target_id)?;
        fixture.db.transaction(|tx| {
            tx.execute(
                "UPDATE input_mutation_receipts SET result_digest = ?1 WHERE command_nonce = ?2",
                params!["0".repeat(64), fixture.receipt.prepared.command_nonce()],
            )?;
            Ok(())
        })?;
        assert_rejected_without_partial_purge(&fixture.db, &fixture.target_id, 1, "checksum")?;
    }

    // 4. Forged ACK principal/route mismatch (route alone cannot grant ownership).
    for (case, principal, route) in [
        (
            "peer_with_supervision_route",
            AgentMessagePrincipalKind::PeerAgent,
            "supervision_follow_up",
        ),
        (
            "supervisor_with_peer_route",
            AgentMessagePrincipalKind::SupervisingParent,
            "agent_invocation",
        ),
        (
            "peer_with_agent_message_route",
            AgentMessagePrincipalKind::PeerAgent,
            "agent_message",
        ),
    ] {
        let mut fixture = build_fixture(TargetShape::IndependentNamed)?;
        let ack = fixture.receipt.outcome.delivery_receipt.as_mut().unwrap();
        ack.lifecycle_snapshot.principal_kind = principal;
        ack.lifecycle_snapshot.route = route.into();
        rewrite_receipt(&fixture.db, &fixture.receipt)?;
        sync_delivery_from_receipt_ack(&fixture.db, &fixture.receipt)?;
        fence_and_settle(&fixture.db, &fixture.target_id)?;
        assert_rejected_without_partial_purge(
            &fixture.db,
            &fixture.target_id,
            1,
            "principal/route",
        )
        .with_context(|| format!("forged principal/route case={case}"))?;
    }

    // 5. Forged ACK missing grant and policy evidence.
    {
        let mut fixture = build_fixture(TargetShape::IndependentNamed)?;
        let ack = fixture.receipt.outcome.delivery_receipt.as_mut().unwrap();
        ack.lifecycle_snapshot.derived_grant = None;
        ack.lifecycle_snapshot.matched_rule_index = None;
        ack.lifecycle_snapshot.message_policy_revision = None;
        rewrite_receipt(&fixture.db, &fixture.receipt)?;
        sync_delivery_from_receipt_ack(&fixture.db, &fixture.receipt)?;
        fence_and_settle(&fixture.db, &fixture.target_id)?;
        assert_rejected_without_partial_purge(
            &fixture.db,
            &fixture.target_id,
            1,
            "lacks valid grant or policy evidence",
        )?;
    }

    // 6. Forged ACK wrong derived grant (PeerMessage grant on agent_invocation route).
    {
        let mut fixture = build_fixture(TargetShape::IndependentNamed)?;
        let ack = fixture.receipt.outcome.delivery_receipt.as_mut().unwrap();
        ack.lifecycle_snapshot.derived_grant =
            Some(AgentMessageDerivedGrant::PersistentIndependentPeerMessage);
        rewrite_receipt(&fixture.db, &fixture.receipt)?;
        sync_delivery_from_receipt_ack(&fixture.db, &fixture.receipt)?;
        fence_and_settle(&fixture.db, &fixture.target_id)?;
        assert_rejected_without_partial_purge(
            &fixture.db,
            &fixture.target_id,
            1,
            "lacks valid grant or policy evidence",
        )?;
    }

    // 7. Forged ACK inactive target status or mismatched principal_id.
    {
        let mut fixture = build_fixture(TargetShape::IndependentNamed)?;
        let ack = fixture.receipt.outcome.delivery_receipt.as_mut().unwrap();
        ack.lifecycle_snapshot.identity_status = Some(AgentIdentityLifecycle::Deleting);
        rewrite_receipt(&fixture.db, &fixture.receipt)?;
        sync_delivery_from_receipt_ack(&fixture.db, &fixture.receipt)?;
        fence_and_settle(&fixture.db, &fixture.target_id)?;
        assert_rejected_without_partial_purge(
            &fixture.db,
            &fixture.target_id,
            1,
            "active target identity",
        )?;
    }
    {
        let mut fixture = build_fixture(TargetShape::IndependentNamed)?;
        let ack = fixture.receipt.outcome.delivery_receipt.as_mut().unwrap();
        ack.lifecycle_snapshot.principal_id = Some("impostor".into());
        rewrite_receipt(&fixture.db, &fixture.receipt)?;
        sync_delivery_from_receipt_ack(&fixture.db, &fixture.receipt)?;
        fence_and_settle(&fixture.db, &fixture.target_id)?;
        assert_rejected_without_partial_purge(
            &fixture.db,
            &fixture.target_id,
            1,
            "principal does not match caller scope",
        )?;
    }

    // 8. Peer admission conflicting with active supervision by caller.
    {
        let mut fixture = build_fixture(TargetShape::SupervisedChildBySupervisor)?;
        let ack = fixture.receipt.outcome.delivery_receipt.as_mut().unwrap();
        ack.lifecycle_snapshot.principal_kind = AgentMessagePrincipalKind::PeerAgent;
        ack.lifecycle_snapshot.route = "agent_invocation".into();
        rewrite_receipt(&fixture.db, &fixture.receipt)?;
        sync_delivery_from_receipt_ack(&fixture.db, &fixture.receipt)?;
        fence_and_settle(&fixture.db, &fixture.target_id)?;
        assert_rejected_without_partial_purge(
            &fixture.db,
            &fixture.target_id,
            1,
            "conflicts with active supervision by caller",
        )?;
    }

    // Neither an explicit rule and a grant together nor a send grant can prove a wait.
    for (shape, grant) in [
        (
            TargetShape::SupervisedChildByNonSupervisorPeer,
            AgentMessageDerivedGrant::LocalPeerInvocation,
        ),
        (
            TargetShape::SupervisedChildByDefaultPeer,
            AgentMessageDerivedGrant::LocalPeerMessage,
        ),
    ] {
        let mut fixture = build_fixture(shape)?;
        let ack = fixture.receipt.outcome.delivery_receipt.as_mut().unwrap();
        ack.lifecycle_snapshot.derived_grant = Some(grant);
        rewrite_receipt(&fixture.db, &fixture.receipt)?;
        sync_delivery_from_receipt_ack(&fixture.db, &fixture.receipt)?;
        fence_and_settle(&fixture.db, &fixture.target_id)?;
        assert_rejected_without_partial_purge(
            &fixture.db,
            &fixture.target_id,
            1,
            "lacks valid grant or policy evidence",
        )?;
    }

    // 9. Persistent independent derived grant on a supervision-attached ephemeral target.
    {
        let mut fixture = build_fixture(TargetShape::SupervisedChildByNonSupervisorPeer)?;
        let ack = fixture.receipt.outcome.delivery_receipt.as_mut().unwrap();
        ack.lifecycle_snapshot.matched_rule_index = None;
        ack.lifecycle_snapshot.derived_grant =
            Some(AgentMessageDerivedGrant::PersistentIndependentPeerInvocation);
        rewrite_receipt(&fixture.db, &fixture.receipt)?;
        sync_delivery_from_receipt_ack(&fixture.db, &fixture.receipt)?;
        fence_and_settle(&fixture.db, &fixture.target_id)?;
        assert_rejected_without_partial_purge(
            &fixture.db,
            &fixture.target_id,
            1,
            "derived grant is invalid for supervision-attached target",
        )?;
    }

    // 10. Supervised admission on an independent target fails closed (no downgrade).
    {
        let mut fixture = build_fixture(TargetShape::IndependentNamed)?;
        let ack = fixture.receipt.outcome.delivery_receipt.as_mut().unwrap();
        ack.lifecycle_snapshot.principal_kind = AgentMessagePrincipalKind::SupervisingParent;
        ack.lifecycle_snapshot.route = "supervision_follow_up".into();
        ack.lifecycle_snapshot.derived_grant = None;
        ack.lifecycle_snapshot.message_policy_revision = Some(1);
        rewrite_receipt(&fixture.db, &fixture.receipt)?;
        sync_delivery_from_receipt_ack(&fixture.db, &fixture.receipt)?;
        fence_and_settle(&fixture.db, &fixture.target_id)?;
        assert_rejected_without_partial_purge(
            &fixture.db,
            &fixture.target_id,
            1,
            "message wait child lineage differs from the original scope group",
        )?;
    }

    // 11. Real lineage conflict on supervised target (contradictory canonical relations).
    {
        let fixture = build_fixture(TargetShape::SupervisedChildBySupervisor)?;
        let other_parent = AgentIdentityRecord::new(
            "other-parent",
            AgentKind::Named,
            AgentVisibility::Public,
            AgentOwnership::SelfOwned,
            AgentProfilePreset::PublicNamed,
            None,
            None,
        );
        fixture.db.agent_identities().upsert(&other_parent)?;
        fixture.db.transaction(|tx| {
            tx.execute(
                "UPDATE agent_lineages SET parent_agent_id = 'other-parent',
                 payload_json = json_set(payload_json, '$.parent_agent_id', 'other-parent')
                 WHERE child_agent_id = ?1",
                [&fixture.target_id],
            )?;
            Ok(())
        })?;
        fence_and_settle(&fixture.db, &fixture.target_id)?;
        assert_rejected_without_partial_purge(
            &fixture.db,
            &fixture.target_id,
            1,
            "canonical relations are unresolved",
        )?;
    }

    // 12. Real relation conflict on independent target (SelfOwned with delegated_from_task_id).
    {
        let fixture = build_fixture(TargetShape::IndependentNamed)?;
        fixture.db.transaction(|tx| {
            let mut target = identity_tx(tx, &fixture.target_id)?;
            target.delegated_from_task_id = Some("rogue-delegated-task".into());
            tx.execute(
                "UPDATE agent_identities SET payload_json = ?2 WHERE agent_id = ?1",
                params![fixture.target_id, serde_json::to_string(&target)?],
            )?;
            Ok(())
        })?;
        fence_and_settle(&fixture.db, &fixture.target_id)?;
        assert_rejected_without_partial_purge(
            &fixture.db,
            &fixture.target_id,
            1,
            "canonical relations are unresolved",
        )?;
    }

    // 13. Non-terminal delivery (dispatched) fails closed before purge.
    {
        let fixture = build_fixture(TargetShape::IndependentNamed)?;
        fence_and_settle(&fixture.db, &fixture.target_id)?;
        fixture.db.transaction(|tx| {
            let raw: String = tx.query_row(
                "SELECT payload_json FROM agent_message_deliveries WHERE delivery_id = ?1",
                [&fixture.delivery_id],
                |r| r.get(0),
            )?;
            let mut delivery: AgentMessageDeliveryRecord = serde_json::from_str(&raw)?;
            delivery.state = AgentMessageDeliveryState::Dispatched;
            delivery.terminal_at = None;
            // Keep column 'consumed' so assert_no_live_resources_tx passes and
            // assert_message_wait_receipt_owner_tx's payload terminal check is exercised.
            tx.execute(
                "UPDATE agent_message_deliveries SET payload_json = ?2 WHERE delivery_id = ?1",
                params![fixture.delivery_id, serde_json::to_string(&delivery)?],
            )?;
            Ok(())
        })?;
        assert_rejected_without_partial_purge(
            &fixture.db,
            &fixture.target_id,
            1,
            "terminal=false",
        )?;
    }

    // 14. Non-terminal caller wait task fails closed.
    {
        let fixture = build_fixture(TargetShape::IndependentNamed)?;
        fence_and_settle(&fixture.db, &fixture.target_id)?;
        fixture.db.transaction(|tx| {
            let mut task = fixture.task.clone();
            task.status = TaskStatus::Running;
            tx.execute(
                "UPDATE tasks SET status = 'running', payload_json = ?2 WHERE task_id = ?1",
                params![task.id, serde_json::to_string(&task)?],
            )?;
            Ok(())
        })?;
        assert_rejected_without_partial_purge(
            &fixture.db,
            &fixture.target_id,
            1,
            "Task is not terminal",
        )?;
    }

    // 15. Missing delivery evidence fails closed.
    {
        let fixture = build_fixture(TargetShape::IndependentNamed)?;
        fence_and_settle(&fixture.db, &fixture.target_id)?;
        fixture.db.transaction(|tx| {
            tx.execute(
                "DELETE FROM agent_message_deliveries WHERE delivery_id = ?1",
                [&fixture.delivery_id],
            )?;
            Ok(())
        })?;
        assert_rejected_without_partial_purge(
            &fixture.db,
            &fixture.target_id,
            1,
            "delivery record is missing",
        )?;
    }

    // 16. Missing task evidence fails closed.
    {
        let fixture = build_fixture(TargetShape::IndependentNamed)?;
        fence_and_settle(&fixture.db, &fixture.target_id)?;
        fixture.db.transaction(|tx| {
            tx.execute("DELETE FROM tasks WHERE task_id = ?1", [&fixture.task.id])?;
            Ok(())
        })?;
        assert_rejected_without_partial_purge(
            &fixture.db,
            &fixture.target_id,
            1,
            "Task record is missing",
        )?;
    }

    // 17. Non-child peer task unexpectedly setting child_agent_id fails closed.
    {
        let fixture = build_fixture(TargetShape::IndependentNamed)?;
        fence_and_settle(&fixture.db, &fixture.target_id)?;
        fixture.db.transaction(|tx| {
            let mut task = fixture.task.clone();
            task.detail
                .as_mut()
                .unwrap()
                .as_object_mut()
                .unwrap()
                .insert("child_agent_id".into(), json!(fixture.target_id));
            tx.execute(
                "UPDATE tasks SET child_agent_id = ?2, payload_json = ?3 WHERE task_id = ?1",
                params![task.id, fixture.target_id, serde_json::to_string(&task)?],
            )?;
            Ok(())
        })?;
        assert_rejected_without_partial_purge(
            &fixture.db,
            &fixture.target_id,
            1,
            "non-child target unexpectedly sets child_agent_id",
        )?;
    }

    // 18. Caller ACK with extra unrelated task key fails closed.
    {
        let mut fixture = build_fixture(TargetShape::IndependentNamed)?;
        fixture
            .receipt
            .outcome
            .scopes
            .iter_mut()
            .find(|s| s.scope.agent_id == fixture.caller_id)
            .unwrap()
            .install_keys
            .tasks
            .insert("unrelated-task".into());
        rewrite_receipt(&fixture.db, &fixture.receipt)?;
        fence_and_settle(&fixture.db, &fixture.target_id)?;
        assert_rejected_without_partial_purge(
            &fixture.db,
            &fixture.target_id,
            1,
            "caller ACK includes unrelated history",
        )?;
    }

    Ok(())
}

fn build_rejected_stopped_message_wait_fixture() -> Result<MessageWaitFixture> {
    let dir = tempfile::tempdir()?;
    let db = RuntimeDb::open_and_migrate(
        dir.path().join("runtime.sqlite"),
        dir.path().join("runtime.lock"),
    )?;
    let now = Utc::now();
    let caller_id = "holon-dev-manager".to_string();
    let target_id = "subagent_ea6d40f83e25fba".to_string();

    let caller = AgentIdentityRecord::new(
        &caller_id,
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    db.agent_identities().create_with_relations(
        &caller,
        &independent_creation_records(&caller, None, AgentCanonicalDurability::Persistent),
    )?;
    db.agent_states()
        .upsert_for_fixture(&AgentState::new(&caller_id))?;

    let target = AgentIdentityRecord::new(
        &target_id,
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some(caller_id.clone()),
        Some("task-spawn-ea6d".into()),
    )
    .with_lineage_parent_agent_id(Some(caller_id.clone()));
    db.agent_identities().create_with_relations(
        &target,
        &supervised_creation_records(&target, &caller_id, "task-spawn-ea6d", None),
    )?;
    let mut stopped_target_state = AgentState::new(&target_id);
    stopped_target_state.status = AgentStatus::Stopped;
    db.agent_states()
        .upsert_for_fixture(&stopped_target_state)?;

    let task_id = "task_e9b3f22ed500ce2".to_string();
    let initial_task = TaskRecord {
        id: task_id.clone(),
        agent_id: caller_id.clone(),
        kind: TaskKind::AgentMessageWait,
        status: TaskStatus::Queued,
        created_at: now,
        updated_at: now,
        parent_message_id: None,
        work_item_id: None,
        summary: Some("follow-up to stopped child".into()),
        detail: Some(json!({
            "target_agent_id": target_id,
            "business_completion": false,
        })),
        recovery: Some(TaskRecoverySpec::AgentMessageWait {
            summary: "follow-up to stopped child".into(),
            message: "ping".into(),
            target_agent_id: target_id.clone(),
            authority_class: AuthorityClass::OperatorInstruction,
            delivery_id: None,
            after_delivery_rowid: None,
            reply_deadline_at: None,
            requester_incarnation: Some(1),
        }),
    };
    write_caller_task(&db, &initial_task)?;

    let prepared_delivery = AgentMessageDeliveryService::prepare(
        AgentMessageSendRequest {
            target_agent_id: target_id.clone(),
            content: MessageBody::Text {
                text: "ping stopped child".into(),
            },
            client_idempotency_key: task_id.clone(),
            correlation_id: Some(task_id.clone()),
            causation_id: None,
            requested_priority: Some(Priority::Normal),
            forward: false,
            reply_context_id: None,
        },
        AgentMessageCallerContext {
            caller_principal: format!("agent:{caller_id}"),
            caller_agent_id: Some(caller_id.clone()),
            principal_kind: AgentMessagePrincipalKind::SupervisingParent,
            route: "supervision_follow_up".into(),
            origin: MessageOrigin::Task {
                task_id: task_id.clone(),
            },
            authority_class: AuthorityClass::OperatorInstruction,
            delivery_surface: MessageDeliverySurface::RuntimeSystem,
            admission_context: AdmissionContext::RuntimeOwned,
            current_turn_id: None,
            current_task_id: Some(task_id.clone()),
            current_work_item_id: None,
            inherited_routing_context: None,
            routing_activation_id: None,
        },
    )?;
    let delivery_id = prepared_delivery.record.delivery_id.clone();

    let caller_scope = InputEvidenceScope {
        agent_id: caller_id.clone(),
        identity_incarnation: 1,
    };
    let target_scope = InputEvidenceScope {
        agent_id: target_id.clone(),
        identity_incarnation: 1,
    };
    let mut queue = PreparedQueueTransition::new(QueueTransitionCommand {
        agent_id: target_id.clone(),
        operation: QueueOperation::Admit,
        mutation: QueueMutation::Upsert(QueueEntryRecord {
            message_id: prepared_delivery.message.id.clone(),
            agent_id: target_id.clone(),
            priority: prepared_delivery.message.priority.clone(),
            status: QueueEntryStatus::Queued,
            created_at: prepared_delivery.message.created_at,
            updated_at: prepared_delivery.message.created_at,
        }),
        scheduler_claim_work_item: None,
        agent_state: None,
        message_evidence: vec![prepared_delivery.message.clone()],
        transcript_entries: Vec::new(),
        turn_record: None,
        audit_events: Vec::new(),
        notify_scheduler: true,
        fault: None,
        brief_evidence: Vec::new(),
    });
    queue.delivery = Some(prepared_delivery.record);
    queue.message_wait_scope = Some(caller_scope.clone());
    let prepared = PreparedInputTransition::queue(
        target_scope.clone(),
        "msg-wait-rejected-stopped-nonce".into(),
        now,
        queue,
    )?
    .with_scope_group(vec![caller_scope, target_scope.clone()])?;

    let InputMutationExecution::Committed { receipt, value } = db
        .transitions_in_scope(&target_scope)
        .commit_prepared_transition(&prepared)?
    else {
        bail!("rejected message wait transition must commit its rejection receipt");
    };
    assert!(value.applied);
    let ack = receipt.outcome.delivery_receipt.as_ref().unwrap();
    assert_eq!(
        ack.outcome,
        crate::types::AgentMessageDeliveryOutcome::Rejected
    );
    assert_eq!(ack.state, AgentMessageDeliveryState::Rejected);
    assert!(ack.message_id.is_none());

    // Caller immediately fails its unbound wait task (`request_delivery_id` stays unset).
    let mut failed_task = db.tasks().latest(&task_id)?.unwrap();
    failed_task.status = TaskStatus::Failed;
    failed_task.updated_at = now + chrono::Duration::milliseconds(5);
    write_caller_task(&db, &failed_task)?;
    let failed_task = db.tasks().latest(&task_id)?.unwrap();

    let mut caller_result = MessageEnvelope::new(
        &caller_id,
        MessageKind::TaskResult,
        MessageOrigin::Task {
            task_id: failed_task.id.clone(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Next,
        MessageBody::Text {
            text: "delivery rejected: target agent is stopped".into(),
        },
    );
    caller_result.id = format!("message:agent-message-wait:{}", failed_task.id);
    caller_result.task_id = Some(failed_task.id.clone());
    db.transaction(|tx| {
        append_message_tx(tx, &caller_result)?;
        Ok(())
    })?;
    let caller_result = db
        .messages()
        .by_id(Some(&caller_id), &caller_result.id)?
        .unwrap();

    Ok(MessageWaitFixture {
        _dir: dir,
        db,
        caller_id,
        target_id,
        receipt,
        delivery_id,
        task: failed_task,
        caller_result,
    })
}

#[test]
fn rejected_two_scope_message_wait_receipt_converges_in_both_deletion_orders_and_rejects_tampering(
) -> Result<()> {
    // 1. Target-first deletion while caller (`holon-dev-manager`) stays Active (36a32b exact case):
    //    Archive export and Index purge both succeed; caller's terminal task survives untouched;
    //    subsequent caller deletion also succeeds cleanly.
    {
        let fixture = build_rejected_stopped_message_wait_fixture()?;
        fence_and_settle(&fixture.db, &fixture.target_id)?;

        let export = export_private_history(&fixture.db, &fixture.target_id, 1)?;
        assert!(serde_json::to_string(&export)?.contains("msg-wait-rejected-stopped-nonce"));

        purge_private_history(&fixture.db, &fixture.target_id, 1, Utc::now())?;
        assert_private_history_cleared(&fixture.db, &fixture.target_id)?;

        assert_eq!(
            fixture.db.tasks().latest(&fixture.task.id)?,
            Some(fixture.task.clone())
        );
        assert_eq!(
            fixture
                .db
                .messages()
                .by_id(Some(&fixture.caller_id), &fixture.caller_result.id)?,
            Some(fixture.caller_result.clone())
        );

        // Close supervision as finalize does, then verify caller can also purge later.
        fixture.db.transaction(|tx| {
            tx.execute(
                "UPDATE agent_supervisions SET state = 'closed' WHERE child_agent_id = ?1",
                [&fixture.target_id],
            )?;
            Ok(())
        })?;
        fence_and_settle(&fixture.db, &fixture.caller_id)?;
        purge_private_history(&fixture.db, &fixture.caller_id, 1, Utc::now())?;
        assert_private_history_cleared(&fixture.db, &fixture.caller_id)?;
    }

    // 2. Caller-first deletion while target stays Active (once supervision is closed / peer shape):
    //    caller purges cleanly while leaving target's rejected delivery + shared receipt intact,
    //    and subsequent target deletion purges both cleanly.
    {
        let fixture = build_rejected_stopped_message_wait_fixture()?;
        fixture.db.transaction(|tx| {
            tx.execute(
                "UPDATE agent_supervisions SET state = 'closed' WHERE child_agent_id = ?1",
                [&fixture.target_id],
            )?;
            Ok(())
        })?;
        fence_and_settle(&fixture.db, &fixture.caller_id)?;
        purge_private_history(&fixture.db, &fixture.caller_id, 1, Utc::now())?;
        assert_private_history_cleared(&fixture.db, &fixture.caller_id)?;

        fixture.db.transaction(|tx| {
            assert!(exists(
                tx,
                "SELECT EXISTS(SELECT 1 FROM input_mutation_receipts WHERE command_nonce = ?1)",
                fixture.receipt.prepared.command_nonce(),
            )?);
            assert!(exists(
                tx,
                "SELECT EXISTS(SELECT 1 FROM agent_message_deliveries WHERE delivery_id = ?1)",
                &fixture.delivery_id,
            )?);
            Ok(())
        })?;

        fence_and_settle(&fixture.db, &fixture.target_id)?;
        purge_private_history(&fixture.db, &fixture.target_id, 1, Utc::now())?;
        assert_private_history_cleared(&fixture.db, &fixture.target_id)?;
    }

    // 3. Forged rejected receipt carrying non-empty scope mutation keys fails closed.
    {
        let mut fixture = build_rejected_stopped_message_wait_fixture()?;
        fixture.receipt.outcome.scopes[0]
            .install_keys
            .tasks
            .insert("forged-task".into());
        rewrite_receipt(&fixture.db, &fixture.receipt)?;
        fence_and_settle(&fixture.db, &fixture.target_id)?;
        assert_rejected_without_partial_purge(
            &fixture.db,
            &fixture.target_id,
            1,
            "unexpectedly mutated scope history",
        )?;
    }

    Ok(())
}
