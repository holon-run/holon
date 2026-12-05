use chrono::Utc;
use holon_domain::{
    merge_work_refs, WorkItemRef, WorkItemRefKind, WorkItemRefStatus, MAX_ACTIVE_WORK_REFS,
};

#[test]
fn merge_work_refs_deduplicates_and_limits_active_refs() {
    let now = Utc::now();
    let existing = vec![WorkItemRef {
        kind: WorkItemRefKind::File,
        ref_id: "src/lib.rs".into(),
        title: Some("old".into()),
        reason: "old reason".into(),
        status: WorkItemRefStatus::Active,
        last_seen_at: now,
        source_ref: None,
        metadata: serde_json::Map::new(),
    }];
    let additions = vec![WorkItemRef {
        kind: WorkItemRefKind::File,
        ref_id: "src/lib.rs".into(),
        title: Some("new".into()),
        reason: "new reason".into(),
        status: WorkItemRefStatus::Active,
        last_seen_at: now + chrono::Duration::seconds(1),
        source_ref: None,
        metadata: serde_json::Map::new(),
    }];

    let merged = merge_work_refs(&existing, additions);
    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0].title.as_deref(), Some("new"));
    assert_eq!(merged[0].reason, "new reason");

    let active = (0..=MAX_ACTIVE_WORK_REFS).map(|index| WorkItemRef {
        ref_id: format!("src/file-{index:02}.rs"),
        ..merged[0].clone()
    });
    let stale = WorkItemRef {
        ref_id: "src/stale.rs".into(),
        status: WorkItemRefStatus::Stale,
        ..merged[0].clone()
    };
    let capped = merge_work_refs(&[], active.chain([stale.clone()]).collect());
    assert_eq!(capped.len(), MAX_ACTIVE_WORK_REFS + 1);
    assert_eq!(capped.last(), Some(&stale));
    let excluded = format!("src/file-{MAX_ACTIVE_WORK_REFS:02}.rs");
    assert!(capped.iter().all(|reference| reference.ref_id != excluded));
}

#[test]
fn merge_work_refs_ignores_last_seen_only_changes() {
    let now = Utc::now();
    let existing = vec![WorkItemRef {
        kind: WorkItemRefKind::File,
        ref_id: "src/lib.rs".into(),
        title: Some("same".into()),
        reason: "same reason".into(),
        status: WorkItemRefStatus::Active,
        last_seen_at: now,
        source_ref: Some("turn:old".into()),
        metadata: serde_json::Map::new(),
    }];
    let additions = vec![WorkItemRef {
        kind: WorkItemRefKind::File,
        ref_id: "src/lib.rs".into(),
        title: Some("same".into()),
        reason: "same reason".into(),
        status: WorkItemRefStatus::Active,
        last_seen_at: now + chrono::Duration::seconds(1),
        source_ref: Some("turn:old".into()),
        metadata: serde_json::Map::new(),
    }];

    let merged = merge_work_refs(&existing, additions);
    assert_eq!(merged, existing);
}
