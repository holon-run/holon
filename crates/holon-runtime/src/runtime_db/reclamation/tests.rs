use super::*;
use crate::runtime_db::RuntimeDb;
use crate::types::{
    AgentState, AgentStatus, PendingWakeHint, QueueEntryRecord, QueueEntryStatus,
    RuntimeFailurePhase, RuntimeFailureSummary, TaskKind, TaskRecord, TaskStatus, TurnTerminalKind,
    TurnTerminalRecord, WorkItemRecord, WorkItemState,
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

fn failure(summary: &str) -> RuntimeFailureSummary {
    RuntimeFailureSummary {
        occurred_at: Utc::now(),
        summary: summary.to_string(),
        phase: RuntimeFailurePhase::RuntimeTurn,
        detail_hint: Some("historical diagnostic".into()),
        failure_artifact: None,
        daemon_pid: None,
    }
}

fn terminal_record(kind: TurnTerminalKind) -> TurnTerminalRecord {
    TurnTerminalRecord {
        turn_id: "turn-1".into(),
        turn_index: 1,
        kind,
        reason: Some("fixture".into()),
        last_assistant_message: None,
        no_brief_reason: None,
        checkpoint: None,
        completed_at: Utc::now(),
        duration_ms: 1,
    }
}

fn settled(agent_id: &str, status: AgentStatus, kind: TurnTerminalKind) -> AgentState {
    let mut state = AgentState::new(agent_id);
    state.status = status;
    state.last_turn_terminal = Some(terminal_record(kind));
    state.last_runtime_failure = Some(failure("provider_dispatch_rejected"));
    state
}

fn blockers(db: &RuntimeDb, agent_id: &str) -> (Option<String>, Option<String>, Option<String>) {
    db.transaction(|tx| {
        Ok((
            execution_blocker_tx(tx, agent_id)?,
            idle_blocker_tx(tx, agent_id)?,
            parent_cleanup_blocker_tx(tx, agent_id)?,
        ))
    })
    .unwrap()
}

#[test]
fn idle_evidence_tracks_new_messages_without_a_state_update() -> Result<()> {
    use crate::types::{
        AgentIdentityRecord, AgentKind, AgentOwnership, AgentProfilePreset, AgentVisibility,
        AuthorityClass, MessageBody, MessageEnvelope, MessageKind, MessageOrigin, Priority,
    };

    let (_dir, db) = open_db();
    let agent_id = "message-activity";
    let state = settled(
        agent_id,
        AgentStatus::AwakeIdle,
        TurnTerminalKind::Completed,
    );
    db.transaction(|tx| {
        super::super::evidence::upsert_agent_identity_tx(
            tx,
            &AgentIdentityRecord::new(
                agent_id,
                AgentKind::Named,
                AgentVisibility::Public,
                AgentOwnership::SelfOwned,
                AgentProfilePreset::PublicNamed,
                None,
                None,
            ),
        )?;
        super::super::evidence::upsert_agent_state_tx(tx, &state)
    })?;
    let evidence = || db.transaction(|tx| idle_evidence_tx(tx, agent_id));
    let before = evidence()?;
    let message = MessageEnvelope::new(
        agent_id,
        MessageKind::InternalFollowup,
        MessageOrigin::System {
            subsystem: "fixture".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "new activity".into(),
        },
    );
    let stored = db.messages().append_with_index_changes(&message, &[])?;
    assert_eq!(stored.message_seq, Some(1));
    let after = evidence()?;
    assert_ne!(before, after);
    assert_eq!(db.agent_states().latest(agent_id)?, Some(state));

    let replay = db.messages().append_with_index_changes(&message, &[])?;
    assert_eq!(replay.message_seq, stored.message_seq);
    assert_eq!(evidence()?, after);
    Ok(())
}

#[test]
fn historical_failure_is_not_an_execution_obligation() {
    let (_dir, db) = open_db();
    assert_eq!(
        blockers(&db, "missing").0.as_deref(),
        Some("unknown_runtime_state")
    );

    for (agent_id, status, kind) in [
        (
            "failed-then-ok",
            AgentStatus::AwakeIdle,
            TurnTerminalKind::Completed,
        ),
        (
            "last-failed-idle",
            AgentStatus::AwakeIdle,
            TurnTerminalKind::Aborted,
        ),
        (
            "last-failed-asleep",
            AgentStatus::Asleep,
            TurnTerminalKind::ProviderFailedNeedsRecovery,
        ),
        (
            "last-failed-stopped",
            AgentStatus::Stopped,
            TurnTerminalKind::Interrupted,
        ),
    ] {
        let state = settled(agent_id, status, kind);
        let diagnostic = state.last_runtime_failure.clone();
        db.agent_states().upsert_for_fixture(&state).unwrap();
        assert_eq!(blockers(&db, agent_id), (None, None, None), "{agent_id}");
        assert_eq!(
            db.agent_states()
                .latest(agent_id)
                .unwrap()
                .unwrap()
                .last_runtime_failure,
            diagnostic,
            "diagnostic must survive admission"
        );
    }

    let mut running = settled(
        "running",
        AgentStatus::AwakeRunning,
        TurnTerminalKind::Aborted,
    );
    db.agent_states().upsert_for_fixture(&running).unwrap();
    assert_eq!(
        blockers(&db, "running").0.as_deref(),
        Some("runtime_execution_or_wake")
    );

    running.id = "run-id".into();
    running.status = AgentStatus::AwakeIdle;
    running.current_run_id = Some("run-1".into());
    db.agent_states().upsert_for_fixture(&running).unwrap();
    assert_eq!(
        blockers(&db, "run-id").0.as_deref(),
        Some("runtime_execution_or_wake")
    );

    let mut sleeping = settled("sleeping", AgentStatus::Stopped, TurnTerminalKind::Aborted);
    sleeping.sleeping_until = Some(Utc::now());
    db.agent_states().upsert_for_fixture(&sleeping).unwrap();
    assert_eq!(
        blockers(&db, "sleeping").0.as_deref(),
        Some("runtime_execution_or_wake")
    );

    let mut hinted = settled("hinted", AgentStatus::AwakeIdle, TurnTerminalKind::Aborted);
    hinted.pending_wake_hint = Some(PendingWakeHint {
        reason: "external".into(),
        description: None,
        source: None,
        scope: None,
        external_trigger_id: None,
        resource: None,
        body: None,
        content_type: None,
        correlation_id: None,
        causation_id: None,
        created_at: Utc::now(),
    });
    db.agent_states().upsert_for_fixture(&hinted).unwrap();
    assert_eq!(
        blockers(&db, "hinted").0.as_deref(),
        Some("runtime_execution_or_wake")
    );

    let retained = settled(
        "retained",
        AgentStatus::AwakeIdle,
        TurnTerminalKind::Aborted,
    );
    db.agent_states().upsert_for_fixture(&retained).unwrap();
    db.work_items()
        .insert_new(&WorkItemRecord::new(
            "retained",
            "still open",
            WorkItemState::Open,
        ))
        .unwrap();
    let (execution, idle, cleanup) = blockers(&db, "retained");
    assert_eq!(execution, None);
    assert_eq!(idle.as_deref(), Some("open_work_item"));
    assert_eq!(cleanup, None);

    let live = settled(
        "live-task",
        AgentStatus::AwakeIdle,
        TurnTerminalKind::Aborted,
    );
    db.agent_states().upsert_for_fixture(&live).unwrap();
    let now = Utc::now();
    let task = TaskRecord {
        id: "live-task-1".into(),
        agent_id: "live-task".into(),
        kind: TaskKind::ChildAgentTask,
        status: TaskStatus::Running,
        created_at: now,
        updated_at: now,
        parent_message_id: None,
        work_item_id: None,
        summary: None,
        detail: None,
        recovery: None,
    };
    db.tasks().upsert(&task).unwrap();
    assert_eq!(blockers(&db, "live-task").0.as_deref(), Some("active_task"));
    assert_eq!(
        db.tasks().latest(&task.id).unwrap().unwrap().status,
        TaskStatus::Running
    );

    for (agent_id, status) in [
        ("queued", QueueEntryStatus::Queued),
        ("claimed", QueueEntryStatus::Dequeued),
        ("interrupted", QueueEntryStatus::Interrupted),
    ] {
        let agent = settled(agent_id, AgentStatus::Asleep, TurnTerminalKind::Aborted);
        db.agent_states().upsert_for_fixture(&agent).unwrap();
        let entry = QueueEntryRecord {
            message_id: format!("{agent_id}-1"),
            agent_id: agent_id.into(),
            priority: crate::types::Priority::Normal,
            status,
            created_at: now,
            updated_at: now,
        };
        db.queue_entries().upsert(&entry).unwrap();
        let (execution, idle, cleanup) = blockers(&db, agent_id);
        for blocker in [execution, idle, cleanup] {
            assert_eq!(blocker.as_deref(), Some("queued_or_claimed_input"));
        }
        assert_eq!(
            db.queue_entries().latest(&entry.message_id).unwrap(),
            Some(entry)
        );
    }
}
