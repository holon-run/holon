use super::*;
use crate::types::TaskKind;
use chrono::Utc;
fn fact() -> QualifiedTaskFact {
    let at = "2026-10-13T00:00:00Z"
        .parse::<chrono::DateTime<Utc>>()
        .unwrap();
    let task = TaskRecord {
        id: "status-task".into(),
        agent_id: "status-parent".into(),
        kind: TaskKind::ChildAgentTask,
        status: TaskStatus::Cancelled,
        created_at: at,
        updated_at: at,
        parent_message_id: None,
        work_item_id: None,
        summary: None,
        recovery: None,
        detail: Some(
            serde_json::json!({"child_agent_id":"original-child", "worktree":{"path":"/original", "branch":"original"}}),
        ),
    };
    let fact = CanonicalTaskFact::Task(task);
    QualifiedTaskFact {
        locator: TaskFactLocator {
            scope: InputEvidenceScope {
                agent_id: "status-parent".into(),
                identity_incarnation: 1,
            },
            key: TaskKey::new(TaskFamily::Task, "status-task"),
            revision: 1,
            content_digest: "a".repeat(64),
            projection_digest: "b".repeat(64),
        },
        resident_bytes: serde_json::to_vec(&fact).unwrap().len(),
        fact,
    }
}
fn projection(record: &QualifiedTaskFact) -> TaskStatusProjectionObservation {
    TaskStatusProjectionObservation {
        task: record.locator.clone(),
        worktree: TaskWorktreeObservation::Observed {
            fields: BTreeMap::from([
                ("cleanup_status".into(), serde_json::json!("retained")),
                ("changed_files".into(), serde_json::json!(["a", "b"])),
            ]),
        },
        delegation: TaskDelegationObservation::Observed {
            latest: Some(TaskDelegationMetadata {
                child_agent_id: "original-child".into(),
                parent_work_item_id: "parent-work".into(),
                child_work_item_id: "child-work".into(),
                delegation_id: "original-delegation".into(),
            }),
        },
    }
}
#[test]
fn exact_projection_keeps_artifact_and_exposes_original_supervision() -> Result<()> {
    let record = fact();
    let head = projection(&record);
    let task = head.overlay(&record)?;
    assert_eq!(
        task.detail.as_ref().unwrap()["worktree"]["path"],
        "/original"
    );
    assert_eq!(
        task.detail.as_ref().unwrap()["worktree"]["cleanup_status"],
        "retained"
    );
    let child = head.child_supervision(&record)?.unwrap();
    assert_eq!(child.delegation_id.as_deref(), Some("original-delegation"));
    assert_eq!(child.parent_work_item_id.as_deref(), Some("parent-work"));
    let mut later = record.clone();
    later.locator.revision += 1;
    assert!(head.overlay(&later).is_err());
    let mut wrong = head.clone();
    wrong.task.scope.identity_incarnation += 1;
    assert!(wrong.overlay(&record).is_err());
    Ok(())
}
#[test]
fn invalid_projection_never_replaces_artifact_or_foreign_child() {
    let record = fact();
    let mut head = projection(&record);
    let TaskWorktreeObservation::Observed { fields } = &mut head.worktree else {
        unreachable!()
    };
    fields.insert("path".into(), serde_json::json!("/foreign"));
    assert!(head.overlay(&record).is_err());
    let mut head = projection(&record);
    let TaskDelegationObservation::Observed {
        latest: Some(latest),
    } = &mut head.delegation
    else {
        unreachable!()
    };
    latest.child_agent_id = "foreign-child".into();
    assert!(head.child_supervision(&record).is_err());
}
#[test]
fn absent_and_unavailable_are_distinct_and_missing_cleanup_blocks_overlay() -> Result<()> {
    let record = fact();
    let mut head = projection(&record);
    head.delegation = TaskDelegationObservation::Unavailable;
    assert!(head
        .child_supervision(&record)?
        .unwrap()
        .delegation_id
        .is_none());
    let unavailable = serde_json::to_value(&head.delegation)?;
    head.delegation = TaskDelegationObservation::Observed { latest: None };
    assert_ne!(unavailable, serde_json::to_value(&head.delegation)?);
    head.worktree = TaskWorktreeObservation::Unavailable;
    assert!(matches!(
        head.overlay(&record)
            .unwrap_err()
            .downcast_ref::<TaskReadError>(),
        Some(TaskReadError::IncompleteStatusProjection)
    ));
    Ok(())
}
