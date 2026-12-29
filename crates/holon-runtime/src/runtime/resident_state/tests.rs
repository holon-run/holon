use super::*;
use crate::types::EpisodeBoundaryReason;

fn episode(id: &str, second: i64) -> ContextEpisodeRecord {
    let timestamp = chrono::DateTime::from_timestamp(second, 0).unwrap();
    ContextEpisodeRecord {
        id: id.into(),
        agent_id: "agent-a".into(),
        workspace_id: "agent-home".into(),
        created_at: timestamp,
        finalized_at: timestamp,
        start_turn_index: 1,
        end_turn_index: 1,
        start_message_count: Some(1),
        end_message_count: Some(1),
        boundary_reason: EpisodeBoundaryReason::HardTurnCap,
        current_work_item_id: None,
        objective: None,
        work_summary: None,
        scope_hints: Vec::new(),
        source_turn_ids: Vec::new(),
        source_refs: Vec::new(),
        generated_by: None,
        working_set_files: Vec::new(),
        decisions: Vec::new(),
        carry_forward: Vec::new(),
        waiting_on: Vec::new(),
    }
}

#[test]
fn selected_record_outlives_root_without_pinning_other_records() {
    let root = ResidentEpisodes::bootstrap(
        "agent-a",
        2,
        2,
        true,
        vec![episode("a", 1), episode("b", 2)],
    )
    .unwrap();
    let other = Arc::downgrade(&root.get("a").unwrap());
    let selected = root.selected(1).unwrap();
    drop(root);
    assert!(other.upgrade().is_none());
    assert_eq!(selected[0].id, "b");
}

#[test]
fn captured_context_does_not_retain_root_or_unselected_domain_allocations() {
    let episodes = Arc::new(
        ResidentEpisodes::bootstrap(
            "agent-a",
            2,
            2,
            true,
            vec![episode("a", 1), episode("b", 2)],
        )
        .unwrap(),
    );
    let old_record = Arc::downgrade(&episodes.get("a").unwrap());
    let domain = Arc::downgrade(&episodes);
    let root = Arc::new(AgentSnapshot {
        scheduler_observer: None,
        work: None,
        tasks: None,
        scheduling: None,
        current: None,
        queue_posture: None,
        scheduler_events: None,
        token: PublicationToken {
            identity_incarnation: 2,
            owner_epoch: 1,
            generation: 1,
        },
        state: Arc::new(AgentState::new("agent-a")),
        identity: None,
        episodes: Some(episodes),
    });
    let old_root = Arc::downgrade(&root);
    let captured = root.capture_context(1).unwrap();
    drop(root);
    assert!(old_root.upgrade().is_none());
    assert!(domain.upgrade().is_none());
    assert!(old_record.upgrade().is_none());
    assert_eq!(captured.episode_candidate_limit, 1);
    assert_eq!(captured.episodes[0].id, "b");
}

#[test]
fn committed_window_shares_unchanged_records_and_rejects_conflicts() {
    let original = ResidentEpisodes::bootstrap(
        "agent-a",
        2,
        2,
        true,
        vec![episode("a", 1), episode("b", 2)],
    )
    .unwrap();
    let next = original
        .with_committed(2, &[episode("c", 3)], &[])
        .unwrap()
        .unwrap();
    assert!(Arc::ptr_eq(
        &original.get("b").unwrap(),
        &next.get("b").unwrap()
    ));
    assert!(original.get("a").is_some());
    assert!(next.get("a").is_none());
    assert!(next.with_committed(2, &[episode("b", 4)], &[]).is_err());
    assert!(next.with_committed(3, &[], &[]).is_err());
    assert!(next.selected(3).is_err());
    assert_eq!(
        next.selected(2)
            .unwrap()
            .iter()
            .map(|record| record.id.as_str())
            .collect::<Vec<_>>(),
        vec!["b", "c"]
    );
    assert!(next
        .with_committed(2, &[], &["c".into()])
        .unwrap()
        .is_none());
}
