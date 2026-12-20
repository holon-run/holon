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
