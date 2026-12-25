use super::*;

#[test]
fn deletion_job_deserializes_legacy_cascade_private_children_alias() {
    let legacy_json = serde_json::json!({
        "deletion_id": "del-legacy-1",
        "agent_id": "parent-a",
        "status": "pending",
        "phase": "fence",
        "requested_by": "operator",
        "expected_identity_revision": 2,
        "cascade_private_children": true,
        "attempts": 0,
        "created_at": "2026-09-18T00:00:00Z",
        "updated_at": "2026-09-18T00:00:00Z"
    });
    let job: AgentDeletionJob = serde_json::from_value(legacy_json).unwrap();
    assert!(job.cascade_supervised_children);
    let reencoded = serde_json::to_value(&job).unwrap();
    assert_eq!(reencoded["cascade_supervised_children"], true);
    assert_eq!(reencoded["cascade_private_children"], true);

    // Round-trip when both spellings are present together (dual-key JSON).
    let round_tripped: AgentDeletionJob = serde_json::from_value(reencoded).unwrap();
    assert_eq!(round_tripped, job);

    let canonical_json = serde_json::json!({
        "deletion_id": "del-canonical-1",
        "agent_id": "parent-a",
        "status": "pending",
        "phase": "fence",
        "requested_by": "operator",
        "expected_identity_revision": 2,
        "cascade_supervised_children": true,
        "attempts": 0,
        "created_at": "2026-09-18T00:00:00Z",
        "updated_at": "2026-09-18T00:00:00Z"
    });
    let canonical_job: AgentDeletionJob = serde_json::from_value(canonical_json).unwrap();
    assert!(canonical_job.cascade_supervised_children);

    // Contradictory values fail closed.
    let conflicting_json = serde_json::json!({
        "deletion_id": "del-conflict-1",
        "agent_id": "parent-a",
        "status": "pending",
        "phase": "fence",
        "requested_by": "operator",
        "expected_identity_revision": 2,
        "cascade_supervised_children": true,
        "cascade_private_children": false,
        "attempts": 0,
        "created_at": "2026-09-18T00:00:00Z",
        "updated_at": "2026-09-18T00:00:00Z"
    });
    assert!(serde_json::from_value::<AgentDeletionJob>(conflicting_json).is_err());
}

#[test]
fn index_purge_started_uses_irreversible_guidance_for_parked_and_quarantined_jobs() {
    let now = chrono::DateTime::parse_from_rfc3339("2026-12-22T00:00:00Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    let job_json = serde_json::json!({
        "deletion_id": "del-index-purge-started",
        "agent_id": "agent-a",
        "status": "pending",
        "phase": "index",
        "requested_by": "operator",
        "expected_identity_revision": 4,
        "attempts": 2,
        "created_at": now,
        "updated_at": now
    });

    let mut parked: AgentDeletionJob = serde_json::from_value(job_json.clone()).unwrap();
    parked.park_for_attention_with_cleanup_state(
        AgentDeletionFailureKind::RetryBudgetExhausted,
        "purge stopped".into(),
        now,
        true,
    );
    assert_eq!(
        parked.required_input,
        Some(AgentDeletionRequiredInput::RepairReconcile),
        "non-force NeedsAttention jobs past the irreversible boundary must not direct operators to force-only retry_quarantined"
    );

    let mut quarantined: AgentDeletionJob = serde_json::from_value(job_json).unwrap();
    quarantined.quarantine_force_delete_with_cleanup_state(
        AgentDeletionFailureKind::RetryBudgetExhausted,
        "purge stopped".into(),
        now,
        None,
        true,
    );
    assert_eq!(
        quarantined.required_input,
        Some(AgentDeletionRequiredInput::RetryQuarantined)
    );
    assert!(!quarantined
        .quarantine
        .as_ref()
        .unwrap()
        .next_action
        .contains("--resolve abandon"));
}

#[test]
fn phases_after_index_use_irreversible_guidance_for_both_failure_kinds() {
    let now = chrono::DateTime::parse_from_rfc3339("2026-12-22T00:00:00Z")
        .unwrap()
        .with_timezone(&chrono::Utc);

    for (kind, expected_parked, expected_quarantined) in [
        (
            AgentDeletionFailureKind::RetryBudgetExhausted,
            AgentDeletionRequiredInput::RepairReconcile,
            AgentDeletionRequiredInput::RetryQuarantined,
        ),
        (
            AgentDeletionFailureKind::TerminalInvariant,
            AgentDeletionRequiredInput::RepairReconcile,
            AgentDeletionRequiredInput::RepairReconcile,
        ),
    ] {
        let job_json = serde_json::json!({
            "deletion_id": "del-home-failure",
            "agent_id": "agent-a",
            "status": "pending",
            "phase": "home",
            "requested_by": "operator",
            "expected_identity_revision": 4,
            "attempts": 2,
            "created_at": now,
            "updated_at": now
        });

        let mut parked: AgentDeletionJob = serde_json::from_value(job_json.clone()).unwrap();
        parked.park_for_attention_with_cleanup_state(kind, "cleanup stopped".into(), now, false);
        assert_eq!(parked.required_input, Some(expected_parked));

        let mut quarantined: AgentDeletionJob = serde_json::from_value(job_json).unwrap();
        quarantined.quarantine_force_delete_with_cleanup_state(
            kind,
            "cleanup stopped".into(),
            now,
            None,
            false,
        );
        assert_eq!(quarantined.required_input, Some(expected_quarantined));
        assert!(!quarantined
            .quarantine
            .as_ref()
            .unwrap()
            .next_action
            .contains("--resolve abandon"));
    }
}

#[test]
fn parent_cleanup_and_cleanup_repair_required_input_match_control_plane_admission() {
    let now = chrono::DateTime::parse_from_rfc3339("2026-12-24T09:00:00Z")
        .unwrap()
        .with_timezone(&chrono::Utc);

    let parent_cleanup_json = serde_json::json!({
        "deletion_id": "del-parent-cleanup-quiesce",
        "agent_id": "child-a",
        "mode": "parent_cleanup",
        "status": "pending",
        "phase": "quiesce",
        "requested_by": "agent:parent",
        "expected_identity_revision": 3,
        "attempts": 52,
        "created_at": now,
        "updated_at": now
    });

    let mut pre_boundary: AgentDeletionJob =
        serde_json::from_value(parent_cleanup_json.clone()).unwrap();
    pre_boundary.park_for_attention_with_cleanup_state(
        AgentDeletionFailureKind::RetryBudgetExhausted,
        "agent_cleanup_blocked: unknown_runtime_state".into(),
        now,
        false,
    );
    assert_eq!(
        pre_boundary.required_input,
        Some(AgentDeletionRequiredInput::AbandonDecision)
    );

    let mut post_boundary: AgentDeletionJob = serde_json::from_value(parent_cleanup_json).unwrap();
    post_boundary.park_for_attention_with_cleanup_state(
        AgentDeletionFailureKind::RetryBudgetExhausted,
        "agent_cleanup_blocked: unknown_runtime_state".into(),
        now,
        true,
    );
    assert_eq!(
        post_boundary.required_input,
        Some(AgentDeletionRequiredInput::RepairReconcile)
    );
    assert_ne!(
        post_boundary.required_input,
        Some(AgentDeletionRequiredInput::RetryQuarantined)
    );

    let cleanup_repair_finalize_json = serde_json::json!({
        "deletion_id": "del-cleanup-repair-finalize",
        "agent_id": "deleted-child",
        "mode": "cleanup_repair",
        "status": "pending",
        "phase": "finalize",
        "requested_by": "legacy_residue_scanner",
        "expected_identity_revision": 5,
        "attempts": 1,
        "created_at": now,
        "updated_at": now
    });
    let mut finalize_stopped: AgentDeletionJob =
        serde_json::from_value(cleanup_repair_finalize_json).unwrap();
    finalize_stopped.park_for_attention_with_cleanup_state(
        AgentDeletionFailureKind::TerminalInvariant,
        "private history cleanup proof is missing".into(),
        now,
        true,
    );
    assert_eq!(
        finalize_stopped.required_input,
        Some(AgentDeletionRequiredInput::ManualIntervention)
    );

    let cleanup_repair_workspace_json = serde_json::json!({
        "deletion_id": "del-cleanup-repair-workspace",
        "agent_id": "deleted-child-ws",
        "mode": "cleanup_repair",
        "status": "pending",
        "phase": "workspace",
        "requested_by": "legacy_residue_scanner",
        "expected_identity_revision": 5,
        "attempts": 1,
        "created_at": now,
        "updated_at": now
    });
    let mut workspace_invariant: AgentDeletionJob =
        serde_json::from_value(cleanup_repair_workspace_json.clone()).unwrap();
    workspace_invariant.park_for_attention_with_cleanup_state(
        AgentDeletionFailureKind::TerminalInvariant,
        "unowned worktree".into(),
        now,
        false,
    );
    assert_eq!(
        workspace_invariant.required_input,
        Some(AgentDeletionRequiredInput::OwnershipResolution)
    );

    let mut workspace_budget: AgentDeletionJob =
        serde_json::from_value(cleanup_repair_workspace_json).unwrap();
    workspace_budget.park_for_attention_with_cleanup_state(
        AgentDeletionFailureKind::RetryBudgetExhausted,
        "retry budget exhausted".into(),
        now,
        false,
    );
    assert_eq!(
        workspace_budget.required_input,
        Some(AgentDeletionRequiredInput::ManualIntervention)
    );
}
