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
        Some(AgentDeletionRequiredInput::RetryQuarantined)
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

    for (kind, expected_input) in [
        (
            AgentDeletionFailureKind::RetryBudgetExhausted,
            AgentDeletionRequiredInput::RetryQuarantined,
        ),
        (
            AgentDeletionFailureKind::TerminalInvariant,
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
        assert_eq!(parked.required_input, Some(expected_input));

        let mut quarantined: AgentDeletionJob = serde_json::from_value(job_json).unwrap();
        quarantined.quarantine_force_delete_with_cleanup_state(
            kind,
            "cleanup stopped".into(),
            now,
            None,
            false,
        );
        assert_eq!(quarantined.required_input, Some(expected_input));
        assert!(!quarantined
            .quarantine
            .as_ref()
            .unwrap()
            .next_action
            .contains("--resolve abandon"));
    }
}
