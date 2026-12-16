use super::*;

#[test]
fn task_transition_indexes_message_evidence_and_rolls_back_atomically() -> Result<()> {
    for fault in [Some(TransitionFaultPoint::AfterCanonicalWrites), None] {
        let (_dir, db) = runtime_db()?;
        db.agent_identities().upsert(&active_agent("agent-a"))?;
        let message = message("message-index-task");
        let command = TaskTransitionCommand {
            agent_id: "agent-a".into(),
            expected_owner_incarnation: 1,
            task: task("task-message-index", TaskStatus::Completed),
            task_result_settlement: None,
            agent_deletion: None,
            queue_entry: None,
            work_items: Vec::new(),
            expected_wait_conditions: Vec::new(),
            wait_conditions: Vec::new(),
            agent_state: None,
            message_evidence: vec![message.clone()],
            audit_events: Vec::new(),
            index_changes: Vec::new(),
            notify_scheduler: false,
            commit_on_idempotent: false,
            fault,
        };

        if fault.is_some() {
            db.transitions().commit_task(&command).unwrap_err();
            assert!(db.messages().by_id(Some("agent-a"), &message.id)?.is_none());
            assert_eq!(
                db.runtime_index_outbox()
                    .high_watermark_for_agent("agent-a")?,
                0
            );
        } else {
            let commit = db.transitions().commit_task(&command)?;
            assert!(commit.applied);
            assert!(commit.effects.notify_memory_index);
            assert_eq!(
                commit.effects.messages,
                vec![db.messages().by_id(Some("agent-a"), &message.id)?.unwrap()]
            );
            assert_eq!(commit.effects.messages[0].message_seq, Some(1));
            assert_eq!(
                db.runtime_index_outbox()
                    .read_after("agent-a", 0, 10)?
                    .len(),
                1
            );
            assert!(!db.transitions().commit_task(&command)?.applied);
        }
    }
    Ok(())
}

#[test]
fn terminal_ephemeral_child_deletion_is_atomic_and_idempotent() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    let mut terminal_task = task("task-terminal-child", TaskStatus::Completed);
    terminal_task.kind = TaskKind::ChildAgentTask;
    terminal_task.detail = Some(serde_json::json!({
        "child_agent_id": "worker-without-name-convention",
    }));
    let parent = AgentIdentityRecord::new(
        "agent-a",
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    db.agent_identities().upsert(&parent)?;
    let child = AgentIdentityRecord::new(
        "worker-without-name-convention",
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some("agent-a".into()),
        Some(terminal_task.id.clone()),
    )
    .with_lineage_parent_agent_id(Some("agent-a".into()));
    let relations = crate::runtime_db::agent_relations::supervised_creation_records(
        &child,
        "agent-a",
        &terminal_task.id,
        None,
    );
    db.agent_identities()
        .create_with_relations(&child, &relations)?;

    let command = |fault| TaskTransitionCommand {
        agent_id: "agent-a".into(),
        expected_owner_incarnation: 1,
        task: terminal_task.clone(),
        agent_deletion: Some(AgentDeletionRequest {
            agent_id: child.agent_id.clone(),
            admission: AgentDeletionAdmission::TerminalEphemeralChild {
                parent_agent_id: "agent-a".into(),
                task_id: terminal_task.id.clone(),
            },
            requested_by: "parent_task_terminal".into(),
            cascade_supervised_children: false,
        }),
        task_result_settlement: None,
        queue_entry: None,
        work_items: Vec::new(),
        expected_wait_conditions: Vec::new(),
        wait_conditions: Vec::new(),
        agent_state: None,
        message_evidence: Vec::new(),
        audit_events: Vec::new(),
        index_changes: Vec::new(),
        notify_scheduler: false,
        commit_on_idempotent: false,
        fault,
    };

    db.transitions()
        .commit_task(&command(Some(TransitionFaultPoint::AfterCanonicalWrites)))
        .unwrap_err();
    assert!(db.tasks().latest(&terminal_task.id)?.is_none());
    assert_eq!(
        db.agent_identities()
            .latest(&child.agent_id)?
            .expect("child identity")
            .status,
        crate::types::AgentRegistryStatus::Active
    );
    assert!(db
        .agent_deletions()
        .latest_for_agent(&child.agent_id)?
        .is_none());

    assert!(db.transitions().commit_task(&command(None))?.applied);
    let first_job = db
        .agent_deletions()
        .latest_for_agent(&child.agent_id)?
        .expect("terminal deletion job");
    assert_eq!(first_job.mode, crate::types::AgentDeletionMode::Delete);
    assert_eq!(
        db.agent_identities()
            .latest(&child.agent_id)?
            .expect("deleting child identity")
            .status,
        crate::types::AgentRegistryStatus::Deleting
    );
    assert!(!db.transitions().commit_task(&command(None))?.applied);
    assert_eq!(
        db.agent_deletions().latest_for_agent(&child.agent_id)?,
        Some(first_job.clone())
    );

    crate::runtime_db::agent_deletion_cleanup::settle_execution(
        &db,
        &child.agent_id,
        child.incarnation,
        Utc::now(),
    )?;
    crate::runtime_db::agent_deletion_cleanup::handoff::transfer_fixture(&db, &first_job)?;
    crate::runtime_db::agent_deletion_cleanup::purge_private_history(
        &db,
        &child.agent_id,
        child.incarnation,
        Utc::now(),
    )?;
    let (_, completed_job) = db.agent_deletions().finalize(&first_job)?;
    assert!(!db.transitions().commit_task(&command(None))?.applied);
    assert_eq!(
        db.agent_deletions().latest_for_agent(&child.agent_id)?,
        Some(completed_job)
    );
    Ok(())
}

#[test]
fn terminal_child_deletion_rejects_non_ephemeral_canonical_relations() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    let mut terminal_task = task("task-retained-child", TaskStatus::Completed);
    terminal_task.kind = TaskKind::ChildAgentTask;
    terminal_task.detail = Some(serde_json::json!({
        "child_agent_id": "retained-child",
    }));
    let parent = AgentIdentityRecord::new(
        "agent-a",
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    db.agent_identities().upsert(&parent)?;
    let child = AgentIdentityRecord::new(
        "retained-child",
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some("agent-a".into()),
        Some(terminal_task.id.clone()),
    )
    .with_lineage_parent_agent_id(Some("agent-a".into()));
    let mut relations = crate::runtime_db::agent_relations::supervised_creation_records(
        &child,
        "agent-a",
        &terminal_task.id,
        None,
    );
    relations
        .durability
        .as_mut()
        .expect("canonical durability")
        .durability = crate::types::AgentCanonicalDurability::Persistent;
    db.agent_identities()
        .create_with_relations(&child, &relations)?;

    let command = TaskTransitionCommand {
        agent_id: "agent-a".into(),
        expected_owner_incarnation: 1,
        task: terminal_task.clone(),
        agent_deletion: Some(AgentDeletionRequest {
            agent_id: child.agent_id.clone(),
            admission: AgentDeletionAdmission::TerminalEphemeralChild {
                parent_agent_id: "agent-a".into(),
                task_id: terminal_task.id.clone(),
            },
            requested_by: "parent_task_terminal".into(),
            cascade_supervised_children: false,
        }),
        task_result_settlement: None,
        queue_entry: None,
        work_items: Vec::new(),
        expected_wait_conditions: Vec::new(),
        wait_conditions: Vec::new(),
        agent_state: None,
        message_evidence: Vec::new(),
        audit_events: Vec::new(),
        index_changes: Vec::new(),
        notify_scheduler: false,
        commit_on_idempotent: false,
        fault: None,
    };

    let error = db
        .transitions()
        .commit_task(&command)
        .expect_err("persistent child must not be deleted");
    assert!(error
        .to_string()
        .contains("canonical relations are not resolved"));
    assert!(db.tasks().latest(&terminal_task.id)?.is_none());
    assert_eq!(
        db.agent_identities()
            .latest(&child.agent_id)?
            .expect("retained child identity")
            .status,
        crate::types::AgentRegistryStatus::Active
    );
    assert!(db
        .agent_deletions()
        .latest_for_agent(&child.agent_id)?
        .is_none());
    Ok(())
}

#[test]
fn terminal_task_wait_release_is_atomic_and_idempotent() -> Result<()> {
    let (_dir, db) = runtime_db()?;
    db.agent_identities().upsert(&active_agent("agent-a"))?;
    let mut initial_work = work_item("work-task");
    initial_work.blocked_by = Some("waiting for task".into());
    db.work_items().insert_new(&initial_work)?;
    let active_wait = wait_condition("wait-task", &initial_work.id, "task-1");
    db.wait_conditions().upsert(&active_wait)?;
    let running = task("task-1", TaskStatus::Running);
    db.tasks().upsert(&running)?;

    let mut terminal = running.clone();
    terminal.status = TaskStatus::Completed;
    terminal.updated_at += chrono::Duration::seconds(1);
    let mut resolved = active_wait.clone();
    resolved.status = WaitConditionStatus::Resolved;
    resolved.updated_at = terminal.updated_at;
    resolved.resolved_at = Some(terminal.updated_at);
    let mut cleared = initial_work.clone();
    cleared.revision = 2;
    cleared.blocked_by = None;
    cleared.updated_at = terminal.updated_at;
    let command = TaskTransitionCommand {
        agent_id: "agent-a".into(),
        expected_owner_incarnation: 1,
        task: terminal.clone(),
        task_result_settlement: None,
        agent_deletion: None,
        queue_entry: None,
        work_items: vec![WorkItemMutation::Update {
            record: cleared.clone(),
            expected_revision: 1,
        }],
        expected_wait_conditions: Vec::new(),
        wait_conditions: vec![resolved],
        agent_state: None,
        message_evidence: Vec::new(),
        audit_events: vec![
            AuditEvent::legacy("task_terminal", serde_json::json!({})),
            AuditEvent::legacy("wait_resolved", serde_json::json!({})),
        ],
        index_changes: vec![
            index_change("task", &terminal.id),
            index_change("work_item", &cleared.id),
        ],
        notify_scheduler: true,
        commit_on_idempotent: false,
        fault: Some(TransitionFaultPoint::AfterCanonicalWrites),
    };
    db.transitions().commit_task(&command).unwrap_err();
    assert_eq!(
        db.tasks().latest(&running.id)?.unwrap().status,
        TaskStatus::Running
    );
    assert_eq!(
        db.work_items().latest(&initial_work.id)?.unwrap(),
        initial_work
    );
    assert_eq!(
        db.wait_conditions().latest_all()?[0].status,
        WaitConditionStatus::Active
    );
    assert!(db.audit_events().recent(Some("agent-a"), 10)?.is_empty());
    assert_eq!(
        db.runtime_index_outbox()
            .high_watermark_for_agent("agent-a")?,
        0
    );

    let command = TaskTransitionCommand {
        fault: None,
        ..command
    };
    assert!(db.transitions().commit_task(&command)?.applied);
    assert!(!db.transitions().commit_task(&command)?.applied);
    assert_eq!(
        db.tasks().latest(&terminal.id)?.unwrap().status,
        TaskStatus::Completed
    );
    assert_eq!(db.work_items().latest(&cleared.id)?.unwrap(), cleared);
    assert_eq!(
        db.wait_conditions().latest_all()?[0].status,
        WaitConditionStatus::Resolved
    );
    assert_eq!(db.audit_events().recent(Some("agent-a"), 10)?.len(), 2);
    assert_eq!(
        db.runtime_index_outbox()
            .read_after("agent-a", 0, 10)?
            .len(),
        2
    );
    Ok(())
}

#[test]
fn terminal_task_wait_release_rolls_back_execution_revision_with_durable_facts() -> Result<()> {
    for fault in [
        TransitionFaultPoint::AfterValidation,
        TransitionFaultPoint::AfterCanonicalWrites,
        TransitionFaultPoint::AfterAuditWrites,
        TransitionFaultPoint::BeforeCommit,
    ] {
        let (_dir, db) = runtime_db()?;
        db.agent_identities().upsert(&active_agent("agent-a"))?;
        let mut initial_work = work_item("work-task");
        initial_work.blocked_by = Some("waiting for task".into());
        db.work_items().insert_new(&initial_work)?;
        let active_wait = wait_condition("wait-task", &initial_work.id, "task-1");
        db.wait_conditions().upsert(&active_wait)?;
        let running = task("task-1", TaskStatus::Running);
        db.tasks().upsert(&running)?;

        let mut execution = ExecutionProtocolState::empty("agent-a");
        execution.work_items.insert(
            initial_work.id.clone(),
            WorkItemExecutionRecord {
                source_revision: initial_work.revision,
                state: WorkItemExecutionState::Waiting {
                    generation: initial_work.revision,
                    wait: WaitReference {
                        wait_id: active_wait.id.clone(),
                    },
                },
            },
        );
        db.transaction(|tx| persist_state_tx(tx, &execution))?;

        let mut terminal = running.clone();
        terminal.status = TaskStatus::Completed;
        terminal.updated_at += chrono::Duration::seconds(1);
        let mut resolved = active_wait.clone();
        resolved.status = WaitConditionStatus::Resolved;
        resolved.updated_at = terminal.updated_at;
        resolved.resolved_at = Some(terminal.updated_at);
        let mut cleared = initial_work.clone();
        cleared.revision += 1;
        cleared.blocked_by = None;
        cleared.updated_at = terminal.updated_at;
        let command = TaskTransitionCommand {
            agent_id: "agent-a".into(),
            expected_owner_incarnation: 1,
            task: terminal,
            task_result_settlement: None,
            agent_deletion: None,
            queue_entry: None,
            work_items: vec![WorkItemMutation::Update {
                record: cleared,
                expected_revision: initial_work.revision,
            }],
            expected_wait_conditions: Vec::new(),
            wait_conditions: vec![resolved],
            agent_state: None,
            message_evidence: Vec::new(),
            audit_events: Vec::new(),
            index_changes: Vec::new(),
            notify_scheduler: true,
            commit_on_idempotent: false,
            fault: Some(fault),
        };

        db.transitions()
            .commit_task_with_execution_protocol(&command, &ExecutionProtocolTransition::default())
            .unwrap_err();

        assert_eq!(
            db.tasks().latest(&running.id)?.unwrap().status,
            TaskStatus::Running
        );
        assert_eq!(
            db.work_items().latest(&initial_work.id)?.unwrap(),
            initial_work
        );
        assert_eq!(
            db.wait_conditions().latest_all()?[0].status,
            WaitConditionStatus::Active
        );
        let persisted = db
            .transitions()
            .load_execution_protocol_state_if_initialized("agent-a")?
            .expect("execution authority");
        assert_eq!(
            persisted.work_items[&initial_work.id].source_revision,
            initial_work.revision
        );
        assert!(matches!(
            persisted.work_items[&initial_work.id].state,
            WorkItemExecutionState::Waiting { .. }
        ));
    }
    Ok(())
}
