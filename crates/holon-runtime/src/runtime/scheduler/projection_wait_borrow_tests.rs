use super::*;

fn wait(
    kind: WaitConditionKind,
    status: WaitConditionStatus,
    work_item_id: Option<&str>,
    now: DateTime<Utc>,
) -> WaitConditionRecord {
    serde_json::from_value(serde_json::json!({
        "id": "duplicate-wait",
        "agent_id": "agent",
        "work_item_id": work_item_id,
        "kind": kind,
        "status": status,
        "source": "source 汉🦀".repeat(13),
        "subject_ref": "subject 汉🦀".repeat(17),
        "waiting_for": "nested wait body 汉🦀".repeat(71),
        "wake_sources": [
            {"kind": "task_result", "task_id": "task 汉🦀".repeat(19)},
            {"kind": "operator_input"}
        ],
        "continuation": {"nested": [{"text": "continuation 汉🦀".repeat(47)}]},
        "created_at": now,
        "updated_at": now,
        "turn_id": "turn 汉🦀".repeat(23),
        "trigger_message_id": "message 汉🦀".repeat(29)
    }))
    .unwrap()
}

fn observations(waits: &[WaitConditionRecord]) -> SchedulerObservations<'_> {
    SchedulerObservations {
        active_tasks: Vec::new(),
        has_interrupted_replay: true,
        active_wait_conditions: waits,
        activation_waits: Vec::new(),
        execution_snapshot: None,
        active_timers: 7,
        runtime_error: true,
    }
}

fn counts(projection: &SchedulerProjection) -> (usize, usize, usize) {
    (
        projection.active_waiting_intents,
        projection.active_work_item_waiting_intents,
        projection.active_agent_waiting_intents,
    )
}

#[test]
fn wait_intent_counts_follow_hand_computed_selection_rules() {
    let state = AgentState::new("agent");
    let queue = WorkQueueReadModel::default();
    let now = Utc::now();
    let waits = vec![
        wait(
            WaitConditionKind::Task,
            WaitConditionStatus::Active,
            Some("work-1"),
            now,
        ),
        wait(
            WaitConditionKind::External,
            WaitConditionStatus::Triggered,
            Some("work-1"),
            now,
        ),
        wait(
            WaitConditionKind::Operator,
            WaitConditionStatus::Active,
            None,
            now,
        ),
        wait(
            WaitConditionKind::Timer,
            WaitConditionStatus::Resolved,
            None,
            now,
        ),
        wait(
            WaitConditionKind::System,
            WaitConditionStatus::Active,
            None,
            now,
        ),
        // Unowned task waits never count as agent-level waiting intents.
        wait(
            WaitConditionKind::Task,
            WaitConditionStatus::Active,
            None,
            now,
        ),
    ];
    let borrowed = SchedulerProjection::from_borrowed_observations(
        SchedulerAgentSnapshot::from_state(&state),
        19,
        &queue,
        observations(&waits),
        now,
    );
    // Hand-computed: 6 total; 2 work-owned; 3 agent-level (Operator + Timer + System),
    // with the unowned Task wait excluded from agent intents.
    assert_eq!(counts(&borrowed), (6, 2, 3));

    // Duplicate records are still counted, not deduplicated.
    let mut duplicated = waits.clone();
    duplicated.push(waits[0].clone());
    let duplicated = SchedulerProjection::from_borrowed_observations(
        SchedulerAgentSnapshot::from_state(&state),
        19,
        &queue,
        observations(&duplicated),
        now,
    );
    assert_eq!(counts(&duplicated), (7, 3, 3));

    // The owned adapter reaches the same counts for the same observations.
    let owned = SchedulerProjection::from_observations(
        SchedulerAgentSnapshot::from_state(&state),
        19,
        queue.clone(),
        observations(&waits),
        now,
    );
    assert_eq!(owned, borrowed);

    // Empty observations keep zero counts for both adapters.
    let empty_borrowed = SchedulerProjection::from_borrowed_observations(
        SchedulerAgentSnapshot::from_state(&state),
        0,
        &queue,
        observations(&[]),
        now,
    );
    let empty_owned = SchedulerProjection::from_observations(
        SchedulerAgentSnapshot::from_state(&state),
        0,
        queue,
        observations(&[]),
        now,
    );
    assert_eq!(counts(&empty_borrowed), (0, 0, 0));
    assert_eq!(empty_owned, empty_borrowed);
}
