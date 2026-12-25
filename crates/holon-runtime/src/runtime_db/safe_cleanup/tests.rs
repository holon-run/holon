use super::*;
use crate::runtime_db::agent_relations::{
    independent_creation_records, supervised_creation_records, transition_supervision_state_tx,
};
use crate::runtime_db::RuntimeDb;
use crate::tool::tool_error_from_anyhow;
use crate::types::{
    AgentCapabilityPolicyRecord, AgentCapabilityPolicyRule, AgentDeletionFailureKind,
    AgentDeletionPhase, AgentLifecycleDisposition, AgentPolicyEffect, AuthorityClass,
    ChildAgentWorkspaceMode, MessageBody, MessageEnvelope, MessageKind, MessageOrigin, Priority,
    QueueEntryRecord, QueueEntryStatus, TaskKind, TaskRecoverySpec,
};
use chrono::Utc;

fn open_db() -> (tempfile::TempDir, RuntimeDb) {
    let dir = tempfile::tempdir().unwrap();
    let db = RuntimeDb::open_and_migrate(
        dir.path().join("runtime.sqlite"),
        dir.path().join("runtime.lock"),
    )
    .unwrap();
    (dir, db)
}

fn create_public_agent(db: &RuntimeDb, agent_id: &str, allow_agent_creation: bool) {
    let identity = AgentIdentityRecord::new(
        agent_id,
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    let mut relations =
        independent_creation_records(&identity, None, AgentCanonicalDurability::Persistent);
    if !allow_agent_creation {
        relations.capability_policy = Some(AgentCapabilityPolicyRecord {
            agent_id: agent_id.into(),
            revision: 1,
            rules: vec![AgentCapabilityPolicyRule {
                family: AgentCapabilityFamily::AgentCreation,
                effect: AgentPolicyEffect::Deny,
            }],
            created_at: Utc::now(),
        });
    }
    db.agent_identities()
        .create_with_relations(&identity, &relations)
        .unwrap();
    let mut state = AgentState::new(agent_id.to_string());
    state.status = crate::types::AgentStatus::AwakeIdle;
    db.agent_states().upsert_for_fixture(&state).unwrap();
}

fn create_child(
    db: &RuntimeDb,
    parent_id: &str,
    child_id: &str,
    task_id: &str,
) -> AgentIdentityRecord {
    let mut child = AgentIdentityRecord::new(
        child_id,
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some(parent_id.to_string()),
        Some(task_id.to_string()),
    )
    .with_lineage_parent_agent_id(Some(parent_id.to_string()));
    child.durability = Some(AgentDurability::Ephemeral);
    let relations = supervised_creation_records(&child, parent_id, task_id, None);
    db.agent_identities()
        .create_with_relations(&child, &relations)
        .unwrap();
    let mut state = AgentState::new(child_id.to_string());
    state.status = crate::types::AgentStatus::AwakeIdle;
    db.agent_states().upsert_for_fixture(&state).unwrap();
    child
}

fn new_subagent_task(
    parent_id: &str,
    task_id: &str,
    status: TaskStatus,
    detail: serde_json::Value,
) -> TaskRecord {
    let now = Utc::now();
    TaskRecord {
        id: task_id.into(),
        agent_id: parent_id.into(),
        kind: TaskKind::ActorInvocation,
        status,
        created_at: now,
        updated_at: now,
        parent_message_id: None,
        work_item_id: None,
        summary: Some("spawn fixture".into()),
        detail: Some(detail),
        recovery: Some(TaskRecoverySpec::AgentInvocation {
            summary: "spawn fixture".into(),
            prompt: "work".into(),
            authority_class: AuthorityClass::OperatorInstruction,
            target_agent_id: None,
            created_new_subagent: true,
            workspace_mode: ChildAgentWorkspaceMode::Inherit,
            lifecycle_disposition: AgentLifecycleDisposition::Retain,
        }),
    }
}

fn eval_preflight(
    db: &RuntimeDb,
    agent_id: &str,
    incarnation: u64,
    default_agent_id: Option<&str>,
    caller_self: Option<&str>,
) -> AgentCleanupPreflight {
    db.with_read(|conn| {
        let tx = conn.unchecked_transaction()?;
        let eval =
            evaluate_safe_cleanup_tx(&tx, agent_id, incarnation, default_agent_id, caller_self)?;
        Ok(eval.into_preflight(agent_id, incarnation))
    })
    .unwrap()
}

#[test]
fn caller_without_agent_creation_receives_identical_non_leaking_denial() {
    let (_dir, db) = open_db();
    create_public_agent(&db, "default", true);
    create_public_agent(&db, "unprivileged", false);
    create_child(&db, "default", "subagent_child", "task-1");

    let mut denials = Vec::new();
    for (target, inc) in [
        ("subagent_child", 1u64),
        ("subagent_child", 99),
        ("nonexistent-target", 1),
        ("default", 1),
        ("unprivileged", 1),
    ] {
        let err = db
            .transaction(|tx| {
                super::super::repositories::validate_parent_cleanup_tx(
                    tx,
                    target,
                    "unprivileged",
                    inc,
                    1,
                )
            })
            .unwrap_err();
        let tool_err = tool_error_from_anyhow(&err);
        assert_eq!(tool_err.kind, "agent_cleanup_capability_denied");
        assert!(!tool_err.message.contains(target));
        assert!(!tool_err.message.contains("incarnation"));
        denials.push((
            tool_err.kind,
            tool_err.message,
            tool_err.details,
            tool_err.recovery_hint,
        ));
    }
    for denial in &denials[1..] {
        assert_eq!(denial, &denials[0]);
    }
}

#[test]
fn historical_broken_link_is_eligible_only_when_uncommitted_proof_holds() {
    let (_dir, db) = open_db();
    create_public_agent(&db, "parent-a", true);
    create_public_agent(&db, "cleaner-c", true);

    // 1. Historical broken link: Failed task without child_agent_id, uniquely
    // attributable to child-ok, zero messages/sequences/turns/queues.
    let task_ok = new_subagent_task(
        "parent-a",
        "task-broken-ok",
        TaskStatus::Failed,
        serde_json::json!({ "created_new_subagent": true, "error": "database is locked" }),
    );
    db.tasks().upsert(&task_ok).unwrap();
    create_child(&db, "parent-a", "child-ok", "task-broken-ok");

    let rel = db
        .agent_canonical_relations()
        .latest("child-ok")
        .unwrap()
        .unwrap();
    assert_eq!(rel.resolution, AgentCanonicalResolution::Contradictory);

    let preflight = eval_preflight(&db, "child-ok", 1, Some("parent-a"), Some("cleaner-c"));
    assert_eq!(preflight.verdict, AgentCleanupPreflightVerdict::Eligible);
    assert!(preflight.safe_to_submit);

    // Both A (supervisor) and C (independent cleaner) pass admission identically.
    db.transaction(|tx| {
        super::super::repositories::validate_parent_cleanup_tx(tx, "child-ok", "parent-a", 1, 1)
    })
    .unwrap();
    db.transaction(|tx| {
        super::super::repositories::validate_parent_cleanup_tx(tx, "child-ok", "cleaner-c", 1, 1)
    })
    .unwrap();
    db.transaction(|tx| {
        super::super::repositories::validate_control_plane_cleanup_tx(tx, "child-ok", 1)
    })
    .unwrap();

    // 2. If runtime_sequences(message, child-ok) > 0 (e.g. a message was once
    // committed and later pruned), refuse to treat as uncommitted.
    db.transaction(|tx| {
        tx.execute(
            "INSERT INTO runtime_sequences(domain, scope_key, last_value) VALUES (?1, ?2, 1)",
            params![MESSAGE_SEQUENCE_DOMAIN, agent_sequence_scope("child-ok")],
        )?;
        Ok(())
    })
    .unwrap();
    let seq_preflight = eval_preflight(&db, "child-ok", 1, Some("parent-a"), Some("cleaner-c"));
    assert_eq!(
        seq_preflight.verdict,
        AgentCleanupPreflightVerdict::InsufficientEvidence
    );
    assert!(!seq_preflight.safe_to_submit);
    assert!(seq_preflight
        .missing_evidence
        .iter()
        .any(|m| m == "initial_input_not_proven_uncommitted"));

    // 3. Explicit pruned turn_record also blocks treating as uncommitted.
    let task_pruned = new_subagent_task(
        "parent-a",
        "task-broken-pruned",
        TaskStatus::Failed,
        serde_json::json!({ "created_new_subagent": true }),
    );
    db.tasks().upsert(&task_pruned).unwrap();
    create_child(&db, "parent-a", "child-pruned", "task-broken-pruned");
    db.transaction(|tx| {
        tx.execute(
            "INSERT INTO turn_records(turn_id, turn_index, agent_id, created_at, completed_at, payload_json, content_deleted_at)
             VALUES ('turn-pruned', 1, 'child-pruned', ?1, ?1, '{}', ?1)",
            [Utc::now().to_rfc3339()],
        )?;
        Ok(())
    })
    .unwrap();
    let pruned_preflight =
        eval_preflight(&db, "child-pruned", 1, Some("parent-a"), Some("cleaner-c"));
    assert_eq!(
        pruned_preflight.verdict,
        AgentCleanupPreflightVerdict::InsufficientEvidence
    );

    // 4. Explicit Unknown initial_input_delivery is NEVER treated as NotCommitted.
    let task_unknown = new_subagent_task(
        "parent-a",
        "task-broken-unknown",
        TaskStatus::Failed,
        serde_json::json!({
            "created_new_subagent": true,
            "initial_input_delivery": {
                "state": "unknown",
                "identity_state": "created",
                "child_agent_id": "child-unknown",
                "child_incarnation": 1,
                "recovery_action": "hold_and_recheck",
                "reason": "transient_storage_unavailable",
                "next_step": "hold"
            }
        }),
    );
    db.tasks().upsert(&task_unknown).unwrap();
    create_child(&db, "parent-a", "child-unknown", "task-broken-unknown");
    let unknown_preflight =
        eval_preflight(&db, "child-unknown", 1, Some("parent-a"), Some("cleaner-c"));
    assert_eq!(
        unknown_preflight.verdict,
        AgentCleanupPreflightVerdict::InsufficientEvidence
    );
}

#[test]
fn supervision_anomaly_rejects_missing_task_conflicts_interrupted_and_active_work() {
    let (_dir, db) = open_db();
    create_public_agent(&db, "parent-a", true);
    create_public_agent(&db, "cleaner-c", true);

    // Unrelated needs_attention job on agent-z must remain completely untouched.
    create_public_agent(&db, "agent-z", true);
    let unrelated_job = AgentDeletionJob {
        deletion_id: "del-unrelated-z".into(),
        agent_id: "agent-z".into(),
        mode: AgentDeletionMode::ParentCleanup,
        status: AgentDeletionStatus::NeedsAttention,
        phase: AgentDeletionPhase::Workspace,
        requested_by: "agent:parent-a".into(),
        expected_identity_revision: 1,
        cascade_supervised_children: false,
        archive_path: None,
        attempts: 1,
        last_error: Some("workspace ownership unresolved".into()),
        failure_kind: Some(AgentDeletionFailureKind::TerminalInvariant),
        required_input: None,
        abandon_cleanup: None,
        next_attempt_at: None,
        created_at: Utc::now(),
        updated_at: Utc::now(),
        completed_at: None,
        residue_verified_at: None,
        workspace_resume: None,
        workspace_conflict: None,
        workspace_conflict_resolution: None,
        workspace_conflict_resolutions: Vec::new(),
        workspace_reverify: None,
        policy_migration: None,
        force_delete_audit: None,
        cleanup_deferred: Vec::new(),
        execution_blockers: Vec::new(),
        quarantine: None,
    };
    db.transaction(|tx| {
        crate::runtime_db::evidence::insert_agent_deletion_job_tx(tx, &unrelated_job)
    })
    .unwrap();

    // Case A: Missing supervision + missing task row (缺行) -> InsufficientEvidence.
    create_child(&db, "parent-a", "child-missing-task", "task-does-not-exist");
    db.transaction(|tx| {
        tx.execute(
            "DELETE FROM agent_supervisions WHERE child_agent_id = 'child-missing-task'",
            [],
        )?;
        Ok(())
    })
    .unwrap();
    let missing_task = eval_preflight(
        &db,
        "child-missing-task",
        1,
        Some("parent-a"),
        Some("cleaner-c"),
    );
    assert_eq!(
        missing_task.verdict,
        AgentCleanupPreflightVerdict::InsufficientEvidence
    );
    assert!(missing_task
        .missing_evidence
        .iter()
        .any(|m| m == "delegated_task_missing"));

    // Case B: Misbound task (task binds another child) -> InsufficientEvidence.
    let task_misbound = new_subagent_task(
        "parent-a",
        "task-misbound",
        TaskStatus::Failed,
        serde_json::json!({
            "created_new_subagent": true,
            "child_agent_id": "other-child-999",
            "target": { "kind": "child_agent", "agent_id": "other-child-999", "incarnation": 1 }
        }),
    );
    db.tasks().upsert(&task_misbound).unwrap();
    create_child(&db, "parent-a", "child-misbound", "task-misbound");
    let misbound = eval_preflight(
        &db,
        "child-misbound",
        1,
        Some("parent-a"),
        Some("cleaner-c"),
    );
    assert_eq!(
        misbound.verdict,
        AgentCleanupPreflightVerdict::InsufficientEvidence
    );
    assert!(misbound
        .missing_evidence
        .iter()
        .any(|m| m == "conflicting_child_task_binding"));

    // Case C: Ambiguous attribution (two children claim the same task).
    let task_shared = new_subagent_task(
        "parent-a",
        "task-shared",
        TaskStatus::Failed,
        serde_json::json!({ "created_new_subagent": true }),
    );
    db.tasks().upsert(&task_shared).unwrap();
    create_child(&db, "parent-a", "child-dup-1", "task-shared");
    create_child(&db, "parent-a", "child-dup-2", "task-shared");
    let dup = eval_preflight(&db, "child-dup-1", 1, Some("parent-a"), Some("cleaner-c"));
    assert_eq!(
        dup.verdict,
        AgentCleanupPreflightVerdict::InsufficientEvidence
    );
    assert!(dup
        .missing_evidence
        .iter()
        .any(|m| m == "ambiguous_delegated_task_attribution"));

    // Case D: Active unbound delegated task blocks cleanup even with NULL child_agent_id.
    let task_running = new_subagent_task(
        "parent-a",
        "task-still-running",
        TaskStatus::Running,
        serde_json::json!({ "created_new_subagent": true }),
    );
    db.tasks().upsert(&task_running).unwrap();
    create_child(&db, "parent-a", "child-running-task", "task-still-running");
    let running = eval_preflight(
        &db,
        "child-running-task",
        1,
        Some("parent-a"),
        Some("cleaner-c"),
    );
    assert_eq!(running.verdict, AgentCleanupPreflightVerdict::Blocked);
    assert_eq!(running.blocker.as_deref(), Some("inbound_invocation"));

    // Case E: Interrupted delegated task -> InsufficientEvidence.
    let task_interrupted = new_subagent_task(
        "parent-a",
        "task-interrupted",
        TaskStatus::Interrupted,
        serde_json::json!({ "created_new_subagent": true }),
    );
    db.tasks().upsert(&task_interrupted).unwrap();
    create_child(&db, "parent-a", "child-interrupted", "task-interrupted");
    let interrupted = eval_preflight(
        &db,
        "child-interrupted",
        1,
        Some("parent-a"),
        Some("cleaner-c"),
    );
    assert_eq!(
        interrupted.verdict,
        AgentCleanupPreflightVerdict::InsufficientEvidence
    );
    assert!(interrupted
        .missing_evidence
        .iter()
        .any(|m| m == "delegated_task_interrupted_unsettled"));

    // Case F: Closed supervision with bound completed task and committed initial input -> Eligible!
    let msg_id = "msg-committed-closed";
    let task_closed_ok = new_subagent_task(
        "parent-a",
        "task-closed-ok",
        TaskStatus::Completed,
        serde_json::json!({
            "created_new_subagent": true,
            "child_agent_id": "child-closed-ok",
            "target": { "kind": "child_agent", "agent_id": "child-closed-ok", "incarnation": 1 },
            "source_message_id": msg_id
        }),
    );
    db.tasks().upsert(&task_closed_ok).unwrap();
    create_child(&db, "parent-a", "child-closed-ok", "task-closed-ok");
    let mut msg = MessageEnvelope::new(
        "child-closed-ok",
        MessageKind::InternalFollowup,
        MessageOrigin::Task {
            task_id: "task-closed-ok".into(),
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "initial".into(),
        },
    );
    msg.id = msg_id.into();
    msg.metadata = Some(serde_json::json!({
        "parent_agent_id": "parent-a",
        "supervision_task_id": "task-closed-ok",
        "child_agent_id": "child-closed-ok",
        "parent_supervised": true,
        "child_incarnation": 1
    }));
    db.transaction(|tx| {
        crate::runtime_db::evidence::append_message_tx(tx, &msg)?;
        transition_supervision_state_tx(
            tx,
            "child-closed-ok",
            AgentSupervisionState::Closed,
            10,
            Utc::now(),
        )
    })
    .unwrap();
    let closed_ok = eval_preflight(
        &db,
        "child-closed-ok",
        1,
        Some("parent-a"),
        Some("cleaner-c"),
    );
    assert_eq!(closed_ok.verdict, AgentCleanupPreflightVerdict::Eligible);

    // Adding a queued input after preflight turns it into Blocked.
    db.transaction(|tx| {
        crate::runtime_db::repositories::upsert_queue_entry_tx(
            tx,
            &QueueEntryRecord {
                message_id: msg_id.into(),
                agent_id: "child-closed-ok".into(),
                priority: Priority::Normal,
                status: QueueEntryStatus::Queued,
                created_at: Utc::now(),
                updated_at: Utc::now(),
            },
        )
    })
    .unwrap();
    let blocked_after = eval_preflight(
        &db,
        "child-closed-ok",
        1,
        Some("parent-a"),
        Some("cleaner-c"),
    );
    assert_eq!(blocked_after.verdict, AgentCleanupPreflightVerdict::Blocked);
    assert_eq!(
        blocked_after.blocker.as_deref(),
        Some("queued_or_claimed_input")
    );

    // Unrelated needs_attention job count and payload are untouched.
    let attention = db.agent_deletions().needs_attention_jobs().unwrap();
    assert_eq!(attention.len(), 1);
    assert_eq!(attention[0].deletion_id, "del-unrelated-z");
}

#[test]
fn bound_failed_task_with_prior_not_committed_rejects_pruned_turns_and_nonzero_message_sequence() {
    let (_dir, db) = open_db();
    create_public_agent(&db, "parent-a", true);
    create_public_agent(&db, "cleaner-c", true);

    let make_prior_not_committed = |child_id: &str| {
        serde_json::json!({
            "created_new_subagent": true,
            "child_agent_id": child_id,
            "target": { "kind": "child_agent", "agent_id": child_id, "incarnation": 1 },
            "initial_input_delivery": {
                "state": "not_committed",
                "identity_state": "created",
                "child_agent_id": child_id,
                "child_incarnation": 1,
                "recovery_action": "safe_to_redispatch",
                "reason": "spawn_terminated_before_commit",
                "next_step": "redispatch"
            }
        })
    };

    // 1. Bound Failed task with prior NotCommitted and truly zero history -> Eligible.
    let task_clean = new_subagent_task(
        "parent-a",
        "task-prior-nc-clean",
        TaskStatus::Failed,
        make_prior_not_committed("child-prior-nc-clean"),
    );
    db.tasks().upsert(&task_clean).unwrap();
    create_child(
        &db,
        "parent-a",
        "child-prior-nc-clean",
        "task-prior-nc-clean",
    );
    db.transaction(|tx| {
        tx.execute(
            "DELETE FROM agent_supervisions WHERE child_agent_id = 'child-prior-nc-clean'",
            [],
        )?;
        Ok(())
    })
    .unwrap();
    let clean = eval_preflight(
        &db,
        "child-prior-nc-clean",
        1,
        Some("parent-a"),
        Some("cleaner-c"),
    );
    assert_eq!(clean.verdict, AgentCleanupPreflightVerdict::Eligible);

    // 2. Prior NotCommitted + pruned turn_record must NOT masquerade as never-committed.
    let task_pruned = new_subagent_task(
        "parent-a",
        "task-prior-nc-pruned",
        TaskStatus::Failed,
        make_prior_not_committed("child-prior-nc-pruned"),
    );
    db.tasks().upsert(&task_pruned).unwrap();
    create_child(
        &db,
        "parent-a",
        "child-prior-nc-pruned",
        "task-prior-nc-pruned",
    );
    db.transaction(|tx| {
        tx.execute(
            "DELETE FROM agent_supervisions WHERE child_agent_id = 'child-prior-nc-pruned'",
            [],
        )?;
        tx.execute(
            "INSERT INTO turn_records(turn_id, turn_index, agent_id, created_at, completed_at, payload_json, content_deleted_at)
             VALUES ('turn-prior-nc-pruned', 1, 'child-prior-nc-pruned', ?1, ?1, '{}', ?1)",
            [Utc::now().to_rfc3339()],
        )?;
        Ok(())
    })
    .unwrap();
    let pruned = eval_preflight(
        &db,
        "child-prior-nc-pruned",
        1,
        Some("parent-a"),
        Some("cleaner-c"),
    );
    assert_eq!(
        pruned.verdict,
        AgentCleanupPreflightVerdict::InsufficientEvidence
    );
    assert!(pruned
        .missing_evidence
        .iter()
        .any(|m| m == "initial_input_not_proven_uncommitted"));

    // 3. Prior NotCommitted + nonzero runtime_sequences(message) must also be rejected.
    let task_seq = new_subagent_task(
        "parent-a",
        "task-prior-nc-seq",
        TaskStatus::Cancelled,
        make_prior_not_committed("child-prior-nc-seq"),
    );
    db.tasks().upsert(&task_seq).unwrap();
    create_child(&db, "parent-a", "child-prior-nc-seq", "task-prior-nc-seq");
    db.transaction(|tx| {
        tx.execute(
            "DELETE FROM agent_supervisions WHERE child_agent_id = 'child-prior-nc-seq'",
            [],
        )?;
        tx.execute(
            "INSERT INTO runtime_sequences(domain, scope_key, last_value) VALUES (?1, ?2, 1)",
            params![
                MESSAGE_SEQUENCE_DOMAIN,
                agent_sequence_scope("child-prior-nc-seq")
            ],
        )?;
        Ok(())
    })
    .unwrap();
    let seq = eval_preflight(
        &db,
        "child-prior-nc-seq",
        1,
        Some("parent-a"),
        Some("cleaner-c"),
    );
    assert_eq!(
        seq.verdict,
        AgentCleanupPreflightVerdict::InsufficientEvidence
    );
    assert!(seq
        .missing_evidence
        .iter()
        .any(|m| m == "initial_input_not_proven_uncommitted"));
}

#[test]
fn bound_failed_task_with_sql_child_id_and_unknown_judgment_excludes_self_task_in_uncommitted_proof(
) {
    let (_dir, db) = open_db();
    create_public_agent(&db, "parent-a", true);
    create_public_agent(&db, "cleaner-c", true);

    // Bound Failed task (SQL tasks.child_agent_id = 'child-bound-unknown') without
    // prior initial_input_delivery judgment -> evaluate_initial_input_delivery_conn
    // returns Unknown("unconfirmed_not_committed_without_durable_evidence").
    // prove_no_initial_input_ever_committed_tx must exclude task.id itself and pass.
    let task = new_subagent_task(
        "parent-a",
        "task-bound-unknown",
        TaskStatus::Failed,
        serde_json::json!({
            "created_new_subagent": true,
            "child_agent_id": "child-bound-unknown",
            "target": { "kind": "child_agent", "agent_id": "child-bound-unknown", "incarnation": 1 }
        }),
    );
    db.tasks().upsert(&task).unwrap();
    create_child(&db, "parent-a", "child-bound-unknown", "task-bound-unknown");
    db.transaction(|tx| {
        tx.execute(
            "DELETE FROM agent_supervisions WHERE child_agent_id = 'child-bound-unknown'",
            [],
        )?;
        Ok(())
    })
    .unwrap();

    // Confirm SQL column tasks.child_agent_id is indeed populated.
    let sql_child: Option<String> = db
        .connection()
        .unwrap()
        .query_row(
            "SELECT child_agent_id FROM tasks WHERE task_id = 'task-bound-unknown'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(sql_child.as_deref(), Some("child-bound-unknown"));

    let eligible = eval_preflight(
        &db,
        "child-bound-unknown",
        1,
        Some("parent-a"),
        Some("cleaner-c"),
    );
    assert_eq!(eligible.verdict, AgentCleanupPreflightVerdict::Eligible);
    assert!(eligible.safe_to_submit);

    // Adding a second distinct task involving this child must cause the proof to fail.
    let other_task = new_subagent_task(
        "parent-a",
        "task-other-for-child",
        TaskStatus::Completed,
        serde_json::json!({
            "created_new_subagent": false,
            "child_agent_id": "child-bound-unknown"
        }),
    );
    db.tasks().upsert(&other_task).unwrap();
    let blocked_by_other = eval_preflight(
        &db,
        "child-bound-unknown",
        1,
        Some("parent-a"),
        Some("cleaner-c"),
    );
    assert_eq!(
        blocked_by_other.verdict,
        AgentCleanupPreflightVerdict::InsufficientEvidence
    );
}

#[test]
fn missing_supervision_with_valid_evidence_and_closed_supervision_preservation() {
    let (_dir, db) = open_db();
    create_public_agent(&db, "parent-a", true);
    create_public_agent(&db, "cleaner-c", true);

    // 1. Missing supervision row + bound Completed task with committed initial input -> Eligible.
    let msg_id = "msg-missing-sup-ok";
    let task = new_subagent_task(
        "parent-a",
        "task-missing-sup-ok",
        TaskStatus::Completed,
        serde_json::json!({
            "created_new_subagent": true,
            "child_agent_id": "child-missing-sup-ok",
            "target": { "kind": "child_agent", "agent_id": "child-missing-sup-ok", "incarnation": 1 },
            "source_message_id": msg_id
        }),
    );
    db.tasks().upsert(&task).unwrap();
    create_child(
        &db,
        "parent-a",
        "child-missing-sup-ok",
        "task-missing-sup-ok",
    );
    let mut msg = MessageEnvelope::new(
        "child-missing-sup-ok",
        MessageKind::InternalFollowup,
        MessageOrigin::Task {
            task_id: "task-missing-sup-ok".into(),
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "initial".into(),
        },
    );
    msg.id = msg_id.into();
    msg.metadata = Some(serde_json::json!({
        "parent_agent_id": "parent-a",
        "supervision_task_id": "task-missing-sup-ok",
        "child_agent_id": "child-missing-sup-ok",
        "parent_supervised": true,
        "child_incarnation": 1
    }));
    db.transaction(|tx| {
        crate::runtime_db::evidence::append_message_tx(tx, &msg)?;
        tx.execute(
            "DELETE FROM agent_supervisions WHERE child_agent_id = 'child-missing-sup-ok'",
            [],
        )?;
        Ok(())
    })
    .unwrap();
    let preflight = eval_preflight(
        &db,
        "child-missing-sup-ok",
        1,
        Some("parent-a"),
        Some("cleaner-c"),
    );
    assert_eq!(preflight.verdict, AgentCleanupPreflightVerdict::Eligible);

    // 2. Active -> Deleting on a child whose supervision is Closed must preserve Closed
    //    (must NOT reopen Closed back to CleanupRequired).
    let closed_msg_id = "msg-keep-closed";
    let closed_task = new_subagent_task(
        "parent-a",
        "task-keep-closed",
        TaskStatus::Completed,
        serde_json::json!({
            "created_new_subagent": true,
            "child_agent_id": "child-keep-closed",
            "target": { "kind": "child_agent", "agent_id": "child-keep-closed", "incarnation": 1 },
            "source_message_id": closed_msg_id
        }),
    );
    db.tasks().upsert(&closed_task).unwrap();
    create_child(&db, "parent-a", "child-keep-closed", "task-keep-closed");
    let mut closed_msg = MessageEnvelope::new(
        "child-keep-closed",
        MessageKind::InternalFollowup,
        MessageOrigin::Task {
            task_id: "task-keep-closed".into(),
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "initial".into(),
        },
    );
    closed_msg.id = closed_msg_id.into();
    closed_msg.metadata = Some(serde_json::json!({
        "parent_agent_id": "parent-a",
        "supervision_task_id": "task-keep-closed",
        "child_agent_id": "child-keep-closed",
        "parent_supervised": true,
        "child_incarnation": 1
    }));
    db.transaction(|tx| {
        crate::runtime_db::evidence::append_message_tx(tx, &closed_msg)?;
        transition_supervision_state_tx(
            tx,
            "child-keep-closed",
            AgentSupervisionState::Closed,
            10,
            Utc::now(),
        )
    })
    .unwrap();

    let (deleting_identity, _job, created) = db
        .agent_deletions()
        .begin_parent_cleanup("child-keep-closed", "cleaner-c", 1, 1)
        .unwrap();
    assert!(created);
    assert_eq!(deleting_identity.status, AgentRegistryStatus::Deleting);
    let supervision_state: String = db
        .connection()
        .unwrap()
        .query_row(
            "SELECT state FROM agent_supervisions WHERE child_agent_id = 'child-keep-closed'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        supervision_state, "closed",
        "Active -> Deleting must not reopen Closed supervision back to CleanupRequired"
    );
}

#[test]
fn anomalous_supervised_grandchild_and_detail_only_active_task_block_cleanup() {
    let (_dir, db) = open_db();
    create_public_agent(&db, "parent-a", true);
    create_public_agent(&db, "cleaner-c", true);

    // 1. Child B has a private supervision-attached grandchild D whose supervision row
    //    was deleted -> must still block B with descendant_responsibility.
    let task_b = new_subagent_task(
        "parent-a",
        "task-b",
        TaskStatus::Completed,
        serde_json::json!({
            "created_new_subagent": true,
            "child_agent_id": "child-b",
            "target": { "kind": "child_agent", "agent_id": "child-b", "incarnation": 1 }
        }),
    );
    db.tasks().upsert(&task_b).unwrap();
    create_child(&db, "parent-a", "child-b", "task-b");
    let task_d = new_subagent_task(
        "child-b",
        "task-d",
        TaskStatus::Failed,
        serde_json::json!({ "created_new_subagent": true }),
    );
    db.tasks().upsert(&task_d).unwrap();
    create_child(&db, "child-b", "grandchild-d", "task-d");
    db.transaction(|tx| {
        tx.execute(
            "DELETE FROM agent_supervisions WHERE child_agent_id = 'grandchild-d'",
            [],
        )?;
        Ok(())
    })
    .unwrap();
    let blocked_grandchild = eval_preflight(&db, "child-b", 1, Some("parent-a"), Some("cleaner-c"));
    assert_eq!(
        blocked_grandchild.verdict,
        AgentCleanupPreflightVerdict::Blocked
    );
    assert_eq!(
        blocked_grandchild.blocker.as_deref(),
        Some("descendant_responsibility")
    );

    // Once grandchild-d is deleted, an independent public named child with lineage to
    // child-b does NOT block safe cleanup of child-b.
    db.transaction(|tx| {
        tx.execute(
            "UPDATE agent_identities SET status = 'deleted' WHERE agent_id = 'grandchild-d'",
            [],
        )?;
        Ok(())
    })
    .unwrap();
    let named_descendant = AgentIdentityRecord::new(
        "named-from-b",
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    )
    .with_lineage_parent_agent_id(Some("child-b".into()));
    let named_relations = independent_creation_records(
        &named_descendant,
        Some("child-b"),
        AgentCanonicalDurability::Persistent,
    );
    db.agent_identities()
        .create_with_relations(&named_descendant, &named_relations)
        .unwrap();
    let unblocked = eval_preflight(&db, "child-b", 1, Some("parent-a"), Some("cleaner-c"));
    assert_eq!(unblocked.verdict, AgentCleanupPreflightVerdict::Eligible);

    // 2. An active task targeting child-b ONLY via detail.target (SQL child_agent_id IS NULL)
    //    must block safe cleanup with inbound_invocation.
    let detail_only_task = new_subagent_task(
        "parent-a",
        "task-detail-only-active",
        TaskStatus::Running,
        serde_json::json!({
            "created_new_subagent": false,
            "target": { "kind": "child_agent", "agent_id": "child-b", "incarnation": 1 }
        }),
    );
    db.tasks().upsert(&detail_only_task).unwrap();
    let blocked_detail_task =
        eval_preflight(&db, "child-b", 1, Some("parent-a"), Some("cleaner-c"));
    assert_eq!(
        blocked_detail_task.verdict,
        AgentCleanupPreflightVerdict::Blocked
    );
    assert_eq!(
        blocked_detail_task.blocker.as_deref(),
        Some("inbound_invocation")
    );
}

#[test]
fn target_forbidden_error_matches_preflight_not_applicable_category() {
    let (_dir, db) = open_db();
    create_public_agent(&db, "parent-a", true);
    let preflight = eval_preflight(&db, "parent-a", 1, Some("parent-a"), Some("parent-a"));
    assert_eq!(
        preflight.verdict,
        AgentCleanupPreflightVerdict::NotApplicable
    );
    assert_eq!(preflight.reason_code, "agent_cleanup_target_forbidden");

    let admission_err = target_forbidden_admission_error(1);
    let tool_err = tool_error_from_anyhow(&admission_err);
    assert_eq!(tool_err.kind, "agent_cleanup_target_forbidden");
    assert_eq!(
        tool_err.details.as_ref().and_then(|d| d.get("category")),
        Some(&serde_json::json!("not_applicable"))
    );
}
