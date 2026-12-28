//! Synthetic isolated acceptance tests for #5786:
//! Index cleanup distinguishing peer message-wait receipts from parent-supervised
//! child-task receipts, plus explicit recovery of parked Index deletion jobs.

use super::*;
use crate::runtime_db::agent_deletion_cleanup::{
    assert_private_history_cleared, handoff, settle_execution,
};
use crate::runtime_db::input_mutation_receipts::{
    lookup_input_mutation_receipt_tx, InputMutationReceipt, InputMutationResult,
    PreparedInputMutation,
};
use crate::types::{
    AgentDeletionFailureKind, AgentDeletionPhase, AgentDeletionRepairNextAction,
    AgentDeletionRepairRequest, AgentDeletionRepairVerdict, AgentDeletionRequiredInput,
    AgentDeletionStatus, AgentIdentityLifecycle, AgentLifecycleAttachment,
    AgentMessageDeliveryOutcome, AgentMessageDeliveryRecord, AgentMessageDeliveryState,
    AgentMessageDerivedGrant, AgentMessagePrincipalKind, TaskRecoverySpec, TaskTargetKind,
};

struct PeerMessageWaitFixture {
    home: tempfile::TempDir,
    host: RuntimeHost,
    caller_id: String,
    target_id: String,
    wait_task: TaskRecord,
    delivery_id: String,
    receipt_nonce: String,
}

async fn setup_independent_peer_message_wait_fixture(
    caller_id: &str,
    target_id: &str,
    target_lineage_parent: Option<&str>,
) -> PeerMessageWaitFixture {
    let (home, host) = test_host();
    let _ = default_runtime_settled(&host).await;
    host.create_public_named_agent(caller_id, None, None, None)
        .await
        .unwrap();
    host.create_public_named_agent(target_id, None, target_lineage_parent, None)
        .await
        .unwrap();
    let caller = host.get_public_agent(caller_id).await.unwrap();
    let target = host.get_public_agent(target_id).await.unwrap();
    wait_for_agent_inputs_settled(&caller).await;
    wait_for_agent_inputs_settled(&target).await;

    let invoked = caller
        .agent_invocation_service()
        .invoke(InvokeAgentRequest {
            target: InvokeAgentTarget::ExistingAgent {
                reply_timeout_ms: None,
                agent_id: target_id.to_string(),
            },
            message: "peer message wait request for deletion ownership test".into(),
            authority_class: AuthorityClass::OperatorInstruction,
        })
        .await
        .unwrap();
    let wait_task = wait_for_terminal_task(&caller, &invoked.task_handle.task_id).await;
    assert_eq!(wait_task.status, TaskStatus::Completed);
    wait_for_agent_inputs_settled(&caller).await;
    wait_for_agent_inputs_settled(&target).await;

    let delivery_id = wait_task
        .detail
        .as_ref()
        .and_then(|d| d.get("request_delivery_id"))
        .and_then(serde_json::Value::as_str)
        .expect("completed peer message wait task must record request_delivery_id")
        .to_string();

    let (receipt, delivery, task_child_col): (
        InputMutationReceipt,
        AgentMessageDeliveryRecord,
        Option<String>,
    ) = host
        .runtime_db()
        .with_read(|conn| {
            let tx = conn.unchecked_transaction()?;
            let prepared_raw: String = tx.query_row(
                "SELECT prepared_json FROM input_mutation_receipts
                 WHERE json_extract(outcome_json, '$.delivery_receipt.delivery_id') = ?1",
                [&delivery_id],
                |row| row.get(0),
            )?;
            let prepared: PreparedInputMutation = serde_json::from_str(&prepared_raw)?;
            let receipt = lookup_input_mutation_receipt_tx(&tx, &prepared)?
                .expect("message wait queue receipt must exist");
            let delivery_raw: String = tx.query_row(
                "SELECT payload_json FROM agent_message_deliveries WHERE delivery_id = ?1",
                [&delivery_id],
                |row| row.get(0),
            )?;
            let delivery: AgentMessageDeliveryRecord = serde_json::from_str(&delivery_raw)?;
            let task_child_col: Option<String> = tx.query_row(
                "SELECT child_agent_id FROM tasks WHERE task_id = ?1",
                [&wait_task.id],
                |row| row.get(0),
            )?;
            Ok((receipt, delivery, task_child_col))
        })
        .unwrap();

    // Confirm the exact real write-path shape produced for independent A -> independent B:
    // 2-scope Queue Transition receipt with PeerAgent/agent_invocation admission,
    // terminal delivery, and AgentMessageWait task without child_agent_id.
    assert_eq!(receipt.prepared.scopes().len(), 2);
    assert!(matches!(
        receipt.outcome.result,
        InputMutationResult::Transition
    ));
    let original_ack = receipt
        .outcome
        .delivery_receipt
        .as_ref()
        .expect("queue transition receipt must carry original delivery ACK");
    assert_eq!(original_ack.target_agent_id, target_id);
    assert_eq!(original_ack.outcome, AgentMessageDeliveryOutcome::Accepted);
    assert_eq!(original_ack.state, AgentMessageDeliveryState::Queued);
    assert_eq!(
        original_ack.correlation_id.as_deref(),
        Some(wait_task.id.as_str())
    );
    assert_eq!(
        original_ack.lifecycle_snapshot.principal_kind,
        AgentMessagePrincipalKind::PeerAgent
    );
    assert_eq!(
        original_ack.lifecycle_snapshot.principal_id.as_deref(),
        Some(caller_id)
    );
    assert_eq!(original_ack.lifecycle_snapshot.route, "agent_invocation");
    assert_eq!(
        original_ack.lifecycle_snapshot.identity_status,
        Some(AgentIdentityLifecycle::Active)
    );
    assert_eq!(
        original_ack.lifecycle_snapshot.derived_grant,
        Some(AgentMessageDerivedGrant::PersistentIndependentPeerInvocation)
    );
    assert!(delivery.state.is_terminal());
    assert_eq!(delivery.caller.caller_agent_id.as_deref(), Some(caller_id));
    assert_eq!(
        delivery.caller.principal_kind,
        AgentMessagePrincipalKind::PeerAgent
    );
    assert_eq!(delivery.caller.route, "agent_invocation");
    assert_eq!(task_child_col, None);
    assert!(wait_task
        .detail
        .as_ref()
        .and_then(|d| d.get("child_agent_id"))
        .is_none());
    let typed_target = wait_task
        .target()
        .expect("peer message wait task must have typed target");
    assert_eq!(typed_target.kind, TaskTargetKind::AgentMessageWait);
    assert_eq!(typed_target.agent_id, target_id);
    assert_eq!(typed_target.incarnation, Some(1));
    assert!(matches!(
        &wait_task.recovery,
        Some(TaskRecoverySpec::AgentMessageWait {
            target_agent_id,
            delivery_id: Some(rec_delivery_id),
            requester_incarnation: Some(1),
            ..
        }) if target_agent_id == target_id && rec_delivery_id == &delivery_id
    ));
    let target_relations = host
        .runtime_db()
        .agent_canonical_relations()
        .latest(target_id)
        .unwrap()
        .expect("target canonical relations must exist");
    assert_eq!(
        target_relations
            .lifecycle_attachment
            .as_ref()
            .map(|r| r.attachment),
        Some(AgentLifecycleAttachment::Independent)
    );
    assert!(target_relations.supervision.is_none());

    let receipt_nonce = receipt.prepared.command_nonce().to_string();
    PeerMessageWaitFixture {
        home,
        host,
        caller_id: caller_id.to_string(),
        target_id: target_id.to_string(),
        wait_task,
        delivery_id,
        receipt_nonce,
    }
}

fn wait_outcomes_for_owner(db: &RuntimeDb, owner_id: &str) -> Vec<(String, String)> {
    db.with_read(|conn| {
        let mut stmt = conn.prepare(
            "SELECT task_id, payload_json FROM agent_message_wait_outcomes
             WHERE owner_agent_id = ?1 ORDER BY task_id",
        )?;
        let rows = stmt
            .query_map([owner_id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
    .unwrap()
}

fn repair_request_from(
    inspect: &crate::types::AgentDeletionRepairResponse,
    apply: bool,
) -> AgentDeletionRepairRequest {
    AgentDeletionRepairRequest {
        expected_incarnation: inspect.diagnostic.expected_incarnation,
        deletion_id: inspect.diagnostic.deletion_id.clone(),
        observed_phase: inspect
            .diagnostic
            .observed_phase
            .expect("observed_phase must be present"),
        identity_revision: inspect.diagnostic.identity_revision,
        job_revision: inspect
            .diagnostic
            .job_revision
            .expect("job_revision must be present"),
        evidence_revision: inspect.diagnostic.evidence_revision,
        evidence_hash: inspect.diagnostic.evidence_hash.clone(),
        confirmation_token: inspect.diagnostic.confirmation_token.clone(),
        apply,
    }
}

#[tokio::test]
async fn independent_peer_message_wait_target_deletes_cleanly_preserving_caller_history() {
    for (caller_id, target_id, target_lineage_parent) in [
        ("peer-alpha", "peer-beta", None),
        ("peer-spawner", "peer-spawned", Some("peer-spawner")),
    ] {
        let fixture = setup_independent_peer_message_wait_fixture(
            caller_id,
            target_id,
            target_lineage_parent,
        )
        .await;
        let db = fixture.host.runtime_db();

        let caller_result_msg_id = format!("message:agent-message-wait:{}", fixture.wait_task.id);
        let caller_result_before = db
            .messages()
            .by_id(Some(&fixture.caller_id), &caller_result_msg_id)
            .unwrap()
            .expect("caller wait task result message must exist before target deletion");
        let caller_outcome_before = wait_outcomes_for_owner(db, &fixture.caller_id);

        let (_, job, _) = fixture
            .host
            .begin_public_agent_deletion(&fixture.target_id, false, "operator")
            .await
            .unwrap();
        fixture
            .host
            .execute_deletion_job(job)
            .await
            .unwrap_or_else(|error| {
                panic!(
                    "independent peer target deletion failed: {error:#}; job={:?}",
                    db.agent_deletions()
                        .latest_for_agent(&fixture.target_id)
                        .unwrap()
                )
            });

        let target_identity = fixture
            .host
            .agent_identity_record(&fixture.target_id)
            .unwrap()
            .expect("tombstone identity must remain");
        assert_eq!(target_identity.status, AgentRegistryStatus::Deleted);
        let final_job = db
            .agent_deletions()
            .latest_for_agent(&fixture.target_id)
            .unwrap()
            .expect("deletion job must remain");
        assert_eq!(final_job.status, AgentDeletionStatus::Completed);
        assert_private_history_cleared(db, &fixture.target_id).unwrap();

        // Shared queue receipt and target delivery are purged with target B.
        db.with_read(|conn| {
            let receipt_exists: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM input_mutation_receipts WHERE command_nonce = ?1)",
                [&fixture.receipt_nonce],
                |r| r.get(0),
            )?;
            assert!(!receipt_exists, "target purge must remove shared receipt");
            let delivery_exists: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM agent_message_deliveries WHERE delivery_id = ?1)",
                [&fixture.delivery_id],
                |r| r.get(0),
            )?;
            assert!(
                !delivery_exists,
                "target purge must remove target's delivery record"
            );
            Ok(())
        })
        .unwrap();

        // Caller A's task, result message, and wait outcomes remain byte-for-byte intact.
        assert_eq!(
            db.tasks().latest(&fixture.wait_task.id).unwrap().unwrap(),
            fixture.wait_task
        );
        assert_eq!(
            db.messages()
                .by_id(Some(&fixture.caller_id), &caller_result_msg_id)
                .unwrap()
                .unwrap(),
            caller_result_before
        );
        assert_eq!(
            wait_outcomes_for_owner(db, &fixture.caller_id),
            caller_outcome_before
        );

        // Once target B has completed deletion, caller A can also be deleted cleanly.
        let (_, caller_job, _) = fixture
            .host
            .begin_public_agent_deletion(&fixture.caller_id, false, "operator")
            .await
            .unwrap();
        fixture.host.execute_deletion_job(caller_job).await.unwrap();
        assert_eq!(
            fixture
                .host
                .agent_identity_record(&fixture.caller_id)
                .unwrap()
                .unwrap()
                .status,
            AgentRegistryStatus::Deleted
        );

        fixture.host.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn explicit_policy_peer_message_wait_target_deletes_cleanly() {
    let (_home, host) = test_host();
    let _ = default_runtime_settled(&host).await;
    host.create_public_named_agent("policy-caller", None, None, None)
        .await
        .unwrap();
    host.create_public_named_agent("policy-target", None, None, None)
        .await
        .unwrap();
    // Grant PeerAgent/agent_invocation via an explicit message_policy Allow rule
    // (producing matched_rule_index = Some(0) and derived_grant = None).
    host.runtime_db()
        .agent_canonical_relations()
        .upsert_message_policy(&crate::types::AgentMessagePolicyRecord {
            agent_id: "policy-target".into(),
            revision: 2,
            default_effect: crate::types::AgentPolicyEffect::Deny,
            rules: vec![crate::types::AgentMessagePolicyRule {
                principal_kind: AgentMessagePrincipalKind::PeerAgent,
                principal_id: Some("policy-caller".into()),
                route: Some("agent_invocation".into()),
                effect: crate::types::AgentPolicyEffect::Allow,
            }],
            created_at: Utc::now(),
        })
        .unwrap();

    let caller = host.get_public_agent("policy-caller").await.unwrap();
    let target = host.get_public_agent("policy-target").await.unwrap();
    wait_for_agent_inputs_settled(&caller).await;
    wait_for_agent_inputs_settled(&target).await;

    let invoked = caller
        .agent_invocation_service()
        .invoke(InvokeAgentRequest {
            target: InvokeAgentTarget::ExistingAgent {
                reply_timeout_ms: None,
                agent_id: "policy-target".into(),
            },
            message: "explicit policy peer message wait".into(),
            authority_class: AuthorityClass::OperatorInstruction,
        })
        .await
        .unwrap();
    let wait_task = wait_for_terminal_task(&caller, &invoked.task_handle.task_id).await;
    assert_eq!(wait_task.status, TaskStatus::Completed);
    wait_for_agent_inputs_settled(&caller).await;
    wait_for_agent_inputs_settled(&target).await;

    let delivery_id = wait_task.detail.as_ref().unwrap()["request_delivery_id"]
        .as_str()
        .unwrap()
        .to_string();
    host.runtime_db()
        .with_read(|conn| {
            let tx = conn.unchecked_transaction()?;
            let prepared_raw: String = tx.query_row(
                "SELECT prepared_json FROM input_mutation_receipts
                 WHERE json_extract(outcome_json, '$.delivery_receipt.delivery_id') = ?1",
                [&delivery_id],
                |r| r.get(0),
            )?;
            let prepared: PreparedInputMutation = serde_json::from_str(&prepared_raw)?;
            let receipt = lookup_input_mutation_receipt_tx(&tx, &prepared)?.unwrap();
            let ack = receipt.outcome.delivery_receipt.as_ref().unwrap();
            assert_eq!(
                ack.lifecycle_snapshot.principal_kind,
                AgentMessagePrincipalKind::PeerAgent
            );
            assert_eq!(ack.lifecycle_snapshot.route, "agent_invocation");
            assert_eq!(ack.lifecycle_snapshot.matched_rule_index, Some(0));
            assert_eq!(ack.lifecycle_snapshot.derived_grant, None);
            assert_eq!(ack.lifecycle_snapshot.message_policy_revision, Some(2));
            Ok(())
        })
        .unwrap();

    let (_, job, _) = host
        .begin_public_agent_deletion("policy-target", false, "operator")
        .await
        .unwrap();
    host.execute_deletion_job(job).await.unwrap();

    assert_eq!(
        host.agent_identity_record("policy-target")
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Deleted
    );
    assert_eq!(
        host.runtime_db()
            .tasks()
            .latest(&wait_task.id)
            .unwrap()
            .unwrap(),
        wait_task
    );
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn peer_message_wait_caller_first_deletion_fails_closed_preserving_target_receipt() {
    let fixture =
        setup_independent_peer_message_wait_fixture("peer-caller-first", "peer-target-alive", None)
            .await;
    let db = fixture.host.runtime_db();

    let (_, job, _) = fixture
        .host
        .begin_public_agent_deletion(&fixture.caller_id, false, "operator")
        .await
        .unwrap();
    fixture
        .host
        .execute_deletion_job(job)
        .await
        .expect("peer caller-first deletion must converge while preserving target receipt (#6026)");

    let completed = db
        .agent_deletions()
        .latest_for_agent(&fixture.caller_id)
        .unwrap()
        .expect("completed caller deletion job must exist");
    assert_eq!(completed.status, AgentDeletionStatus::Completed);
    assert_eq!(
        fixture
            .host
            .agent_identity_record(&fixture.caller_id)
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Deleted
    );

    // Target's shared receipt and delivery record remain intact while caller's private task is purged.
    db.with_read(|conn| {
        let receipt_exists: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM input_mutation_receipts WHERE command_nonce = ?1)",
            [&fixture.receipt_nonce],
            |r| r.get(0),
        )?;
        assert!(
            receipt_exists,
            "caller-first deletion must preserve target's shared receipt"
        );
        let delivery_exists: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM agent_message_deliveries WHERE delivery_id = ?1)",
            [&fixture.delivery_id],
            |r| r.get(0),
        )?;
        assert!(
            delivery_exists,
            "caller-first deletion must preserve target's delivery record"
        );
        Ok(())
    })
    .unwrap();
    assert!(db.tasks().latest(&fixture.wait_task.id).unwrap().is_none());

    // Caller can reincarnate cleanly under the same name while target is still alive.
    let recreated = fixture
        .host
        .create_public_named_agent(&fixture.caller_id, None, None, None)
        .await
        .expect("caller must be reincarnatable after caller-first deletion");
    assert_eq!(recreated.identity.incarnation, 2);

    // Later deleting target also converges and removes the shared receipt cleanly.
    let (_, target_job, _) = fixture
        .host
        .begin_public_agent_deletion(&fixture.target_id, false, "operator")
        .await
        .unwrap();
    fixture
        .host
        .execute_deletion_job(target_job)
        .await
        .expect("subsequent target deletion must converge after caller reincarnation");
    db.with_read(|conn| {
        let receipt_exists: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM input_mutation_receipts WHERE command_nonce = ?1)",
            [&fixture.receipt_nonce],
            |r| r.get(0),
        )?;
        assert!(
            !receipt_exists,
            "shared receipt must be removed once target is deleted"
        );
        Ok(())
    })
    .unwrap();

    fixture.host.shutdown().await.unwrap();
}

#[tokio::test]
async fn supervised_followup_real_lineage_conflict_still_fails_closed() {
    let (_home, host, _parent, _first, second, identity, _job) =
        reused_child_parent_cleanup_fixture().await;
    let db = host.runtime_db();
    settle_execution(db, &identity.agent_id, identity.incarnation, Utc::now()).unwrap();

    // Introduce a real lineage conflict between agent_lineages and agent_identities
    // (referencing a real identity so SQLite FK stays valid while lineage contradicts).
    host.create_public_named_agent("forged-other-parent", None, None, None)
        .await
        .unwrap();
    db.transaction(|tx| {
        tx.execute(
            "UPDATE agent_lineages
             SET parent_agent_id = 'forged-other-parent',
                 payload_json = json_set(payload_json, '$.parent_agent_id', 'forged-other-parent')
             WHERE child_agent_id = ?1",
            [&identity.agent_id],
        )?;
        Ok(())
    })
    .unwrap();

    let err = crate::runtime_db::agent_deletion_cleanup::purge_private_history(
        db,
        &identity.agent_id,
        identity.incarnation,
        Utc::now(),
    )
    .unwrap_err();
    let err_text = format!("{err:#}");
    assert!(
        err_text.contains("shared command history")
            && (err_text.contains("canonical relations are unresolved")
                || err_text.contains("lineage differs")),
        "expected lineage conflict ownership rejection, got: {err_text}"
    );
    // Parent's wait task must remain intact.
    assert_eq!(db.tasks().latest(&second.id).unwrap().unwrap(), second);

    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn parked_index_peer_message_wait_job_stays_parked_on_restart_and_recovers_via_repair() {
    let fixture = setup_independent_peer_message_wait_fixture(
        "peer-repair-caller",
        "peer-repair-target",
        None,
    )
    .await;
    let home = fixture.home;
    let caller_id = fixture.caller_id.clone();
    let target_id = fixture.target_id.clone();
    let wait_task = fixture.wait_task.clone();
    let delivery_id = fixture.delivery_id.clone();
    let receipt_nonce = fixture.receipt_nonce.clone();

    let caller_result_msg_id = format!("message:agent-message-wait:{}", wait_task.id);
    let caller_result_before = fixture
        .host
        .runtime_db()
        .messages()
        .by_id(Some(&caller_id), &caller_result_msg_id)
        .unwrap()
        .expect("caller result message must exist");
    let caller_outcomes_before = wait_outcomes_for_owner(fixture.host.runtime_db(), &caller_id);

    // Begin normal deletion and drive through Workspace handoff, then park the
    // original job at Deleting / Index / NeedsAttention / TerminalInvariant /
    // OwnershipResolution exactly as observed on 0.64.0 a1787bc9ca25 before this fix.
    let (_, job, _) = fixture
        .host
        .begin_public_agent_deletion(&target_id, false, "operator")
        .await
        .unwrap();
    let original_deletion_id = job.deletion_id.clone();

    // Execute up through Workspace by running settle + handoff + parking at Index.
    let target_identity = fixture
        .host
        .agent_identity_record(&target_id)
        .unwrap()
        .unwrap();
    let now = Utc::now();
    // Unload runtime & settle execution, then record settled handoff and park at Index.
    fixture.host.shutdown().await.unwrap();

    // Reopen host (first restart) with parked Index job already persisted.
    let mut config = AppConfig::load_with_home(Some(home.path().to_path_buf())).unwrap();
    config.user_home_dir = Some(home.path().to_path_buf());
    config.default_agent_id = "default".into();
    let host_restarted =
        RuntimeHost::new_with_provider(config.clone(), Arc::new(StubProvider::new("restarted")))
            .unwrap();
    let db = host_restarted.runtime_db();
    settle_execution(db, &target_id, target_identity.incarnation, now).unwrap();
    handoff::transfer_fixture(db, &job).unwrap();
    let parked_job = {
        let mut current = db
            .agent_deletions()
            .latest_for_agent(&target_id)
            .unwrap()
            .unwrap();
        current.status = AgentDeletionStatus::NeedsAttention;
        current.phase = AgentDeletionPhase::Index;
        current.attempts = 1;
        current.last_error = Some(
            "shared command history requires explicit ownership resolution: message wait child lineage differs from the original scope group".into(),
        );
        current.failure_kind = Some(AgentDeletionFailureKind::TerminalInvariant);
        current.required_input = Some(AgentDeletionRequiredInput::OwnershipResolution);
        current.next_attempt_at = None;
        current.updated_at = now;
        current
    };
    db.transaction(|tx| {
        tx.execute(
            "UPDATE agent_deletion_jobs
             SET status = 'needs_attention', phase = 'index', updated_at = ?2, payload_json = ?3
             WHERE deletion_id = ?1",
            rusqlite::params![
                parked_job.deletion_id,
                parked_job.updated_at.to_rfc3339(),
                serde_json::to_string(&parked_job)?,
            ],
        )?;
        Ok(())
    })
    .unwrap();
    let caller_msg_count_before_restart: i64 = db
        .with_read(|conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM messages WHERE agent_id = ?1",
                [&caller_id],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    let total_deliveries_before_restart: i64 = db
        .with_read(|conn| {
            Ok(
                conn.query_row("SELECT COUNT(*) FROM agent_message_deliveries", [], |r| {
                    r.get(0)
                })?,
            )
        })
        .unwrap();
    host_restarted.shutdown().await.unwrap();

    // Restart daemon/host again: parked NeedsAttention job must NOT auto-reopen
    // and historical messages must NOT be replayed.
    let host_after_restart =
        RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("after-restart")))
            .unwrap();
    let db = host_after_restart.runtime_db();
    let recovered_count = db
        .agent_deletions()
        .recover_running_jobs(Utc::now())
        .unwrap();
    assert_eq!(
        recovered_count, 0,
        "NeedsAttention job must not be reset on restart"
    );
    let due_jobs = db.agent_deletions().due_jobs(Utc::now(), 32).unwrap();
    assert!(
        !due_jobs
            .iter()
            .any(|j| j.deletion_id == original_deletion_id),
        "parked Index job must not auto-reopen on restart"
    );
    let still_parked = db
        .agent_deletions()
        .latest_for_agent(&target_id)
        .unwrap()
        .unwrap();
    assert_eq!(still_parked.deletion_id, original_deletion_id);
    assert_eq!(still_parked.status, AgentDeletionStatus::NeedsAttention);
    assert_eq!(still_parked.phase, AgentDeletionPhase::Index);
    let caller_msg_count_after_restart: i64 = db
        .with_read(|conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM messages WHERE agent_id = ?1",
                [&caller_id],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    let total_deliveries_after_restart: i64 = db
        .with_read(|conn| {
            Ok(
                conn.query_row("SELECT COUNT(*) FROM agent_message_deliveries", [], |r| {
                    r.get(0)
                })?,
            )
        })
        .unwrap();
    assert_eq!(
        caller_msg_count_after_restart, caller_msg_count_before_restart,
        "restart must not replay caller historical messages"
    );
    assert_eq!(
        total_deliveries_after_restart, total_deliveries_before_restart,
        "restart must not replay historical deliveries"
    );

    // Explicit #5712 repair preview + dry-run + apply on the original job.
    let inspect = host_after_restart
        .inspect_deletion_repair(&target_id)
        .await
        .unwrap();
    assert!(inspect.diagnostic.safe_to_repair);
    assert_eq!(
        inspect.diagnostic.verdict,
        AgentDeletionRepairVerdict::RepairRequired
    );
    assert_eq!(
        inspect.diagnostic.next_action,
        AgentDeletionRepairNextAction::RepairReconcile
    );
    assert_eq!(
        inspect.diagnostic.deletion_id.as_deref(),
        Some(original_deletion_id.as_str())
    );
    assert_eq!(
        inspect.diagnostic.observed_phase,
        Some(AgentDeletionPhase::Index)
    );
    assert!(inspect.diagnostic.blockers.is_empty());

    let dry_run = host_after_restart
        .apply_deletion_repair(
            &target_id,
            "operator",
            &repair_request_from(&inspect, false),
        )
        .await
        .unwrap();
    assert!(!dry_run.applied);
    assert!(dry_run.dry_run);

    let applied = host_after_restart
        .apply_deletion_repair(&target_id, "operator", &repair_request_from(&inspect, true))
        .await
        .unwrap();
    assert!(applied.applied);
    assert_eq!(
        applied.after.deletion_id.as_deref(),
        Some(original_deletion_id.as_str())
    );
    assert_eq!(
        applied.after.observed_phase,
        Some(AgentDeletionPhase::Index)
    );
    assert_eq!(
        applied.after.deletion_status,
        Some(AgentDeletionStatus::Pending)
    );

    // Execute the repaired original job from Index -> Home -> Finalize.
    let repaired_job = db
        .agent_deletions()
        .latest_for_agent(&target_id)
        .unwrap()
        .unwrap();
    assert_eq!(repaired_job.deletion_id, original_deletion_id);
    assert_eq!(repaired_job.phase, AgentDeletionPhase::Index);
    host_after_restart
        .execute_deletion_job(repaired_job)
        .await
        .unwrap();

    let (final_identity, final_job) = host_after_restart
        .operator_agent_deletion_status(&target_id)
        .unwrap();
    assert_eq!(final_identity.status, AgentRegistryStatus::Deleted);
    let final_job = final_job.unwrap();
    assert_eq!(final_job.deletion_id, original_deletion_id);
    assert_eq!(final_job.status, AgentDeletionStatus::Completed);
    assert_private_history_cleared(db, &target_id).unwrap();

    // Shared receipt & target delivery purged; caller history byte-for-byte preserved.
    db.with_read(|conn| {
        let receipt_exists: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM input_mutation_receipts WHERE command_nonce = ?1)",
            [&receipt_nonce],
            |r| r.get(0),
        )?;
        assert!(!receipt_exists);
        let delivery_exists: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM agent_message_deliveries WHERE delivery_id = ?1)",
            [&delivery_id],
            |r| r.get(0),
        )?;
        assert!(!delivery_exists);
        Ok(())
    })
    .unwrap();
    assert_eq!(
        db.tasks().latest(&wait_task.id).unwrap().unwrap(),
        wait_task
    );
    assert_eq!(
        db.messages()
            .by_id(Some(&caller_id), &caller_result_msg_id)
            .unwrap()
            .unwrap(),
        caller_result_before
    );
    assert_eq!(
        wait_outcomes_for_owner(db, &caller_id),
        caller_outcomes_before
    );

    host_after_restart.shutdown().await.unwrap();
}

#[tokio::test]
async fn parked_index_job_with_residual_interrupted_tasks_still_blocks_repair() {
    let fixture = setup_independent_peer_message_wait_fixture(
        "peer-blocked-caller",
        "peer-blocked-target",
        None,
    )
    .await;
    let db = fixture.host.runtime_db();
    let (_, job, _) = fixture
        .host
        .begin_public_agent_deletion(&fixture.target_id, false, "operator")
        .await
        .unwrap();
    let target_identity = fixture
        .host
        .agent_identity_record(&fixture.target_id)
        .unwrap()
        .unwrap();
    let now = Utc::now();
    settle_execution(db, &fixture.target_id, target_identity.incarnation, now).unwrap();
    handoff::transfer_fixture(db, &job).unwrap();

    // Park at Index with a settled handoff PLUS a residual interrupted task
    // (mirroring the production observation where repair refuses with residual_tasks).
    let mut parked = job.clone();
    parked.status = AgentDeletionStatus::NeedsAttention;
    parked.phase = AgentDeletionPhase::Index;
    parked.attempts = 1;
    parked.failure_kind = Some(AgentDeletionFailureKind::TerminalInvariant);
    parked.required_input = Some(AgentDeletionRequiredInput::OwnershipResolution);
    parked.last_error =
        Some("shared command history requires explicit ownership resolution".into());
    parked.next_attempt_at = None;
    parked.updated_at = now;

    let residual_task = TaskRecord {
        id: "task-residual-interrupted".into(),
        agent_id: fixture.target_id.clone(),
        kind: TaskKind::CommandTask,
        status: TaskStatus::Interrupted,
        created_at: now,
        updated_at: now,
        parent_message_id: None,
        work_item_id: None,
        summary: Some("residual interrupted task".into()),
        detail: None,
        recovery: None,
    };
    db.transaction(|tx| {
        holon_storage::task::write_task_row_tx(tx, &residual_task)?;
        tx.execute(
            "UPDATE agent_deletion_jobs
             SET status = 'needs_attention', phase = 'index', updated_at = ?2, payload_json = ?3
             WHERE deletion_id = ?1",
            rusqlite::params![
                parked.deletion_id,
                parked.updated_at.to_rfc3339(),
                serde_json::to_string(&parked)?,
            ],
        )?;
        Ok(())
    })
    .unwrap();

    let inspect = fixture
        .host
        .inspect_deletion_repair(&fixture.target_id)
        .await
        .unwrap();
    assert!(!inspect.diagnostic.safe_to_repair);
    assert_eq!(
        inspect.diagnostic.verdict,
        AgentDeletionRepairVerdict::ManualIntervention
    );
    assert!(
        inspect
            .diagnostic
            .blockers
            .iter()
            .any(|b| b == "residual_tasks:1"),
        "expected residual_tasks:1 blocker, got {:?}",
        inspect.diagnostic.blockers
    );
    let err = fixture
        .host
        .apply_deletion_repair(
            &fixture.target_id,
            "operator",
            &repair_request_from(&inspect, true),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            crate::host::PublicAgentError::DeletionRepairBlocked { .. }
        ),
        "expected DeletionRepairBlocked, got {err:?}"
    );

    fixture.host.shutdown().await.unwrap();
}
