use super::*;

#[test]
fn wait_transition_rolls_back_work_item_wait_audit_and_outbox_together() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    let initial = work_item("work-wait");
    db.work_items().insert_new(&initial)?;
    let mut blocked = initial.clone();
    blocked.revision = 2;
    blocked.blocked_by = Some("waiting for task".into());
    blocked.updated_at = Utc::now();
    let wait = wait_condition("wait-1", &initial.id, "task-1");

    db.transitions()
        .commit_wait(&WaitTransitionCommand {
            task_result_admission: None,
            agent_id: "agent-a".into(),
            work_items: vec![WorkItemMutation::Update {
                record: blocked,
                expected_revision: 1,
            }],
            expected_wait_conditions: Vec::new(),
            wait_conditions: vec![wait],
            timer_wake: None,
            agent_state: None,
            audit_events: vec![AuditEvent::legacy("wait_registered", serde_json::json!({}))],
            index_changes: vec![index_change("work_item", &initial.id)],
            notify_scheduler: true,
            fault: Some(TransitionFaultPoint::AfterAuditWrites),
        })
        .unwrap_err();

    assert_eq!(db.work_items().latest(&initial.id)?.unwrap(), initial);
    assert!(db.wait_conditions().latest_all()?.is_empty());
    assert!(db.audit_events().recent(Some("agent-a"), 10)?.is_empty());
    assert_eq!(
        db.runtime_index_outbox()
            .high_watermark_for_agent("agent-a")?,
        0
    );
    Ok(())
}
