use super::*;
use crate::domain::execution_protocol::{
    ExecutionProtocolState, WaitReference, WorkItemExecutionRecord,
};
use crate::types::WorkItemState;
use std::collections::BTreeMap;

pub(super) fn execution() -> ExecutionProtocolState {
    let mut states = vec![
        WorkItemExecutionState::Runnable {
            generation: u64::MAX,
            recovery_ref: Some("discarded recovery 汉🦀".repeat(23)),
        },
        WorkItemExecutionState::Waiting {
            generation: 19,
            wait: WaitReference {
                wait_id: "retained wait 汉🦀".repeat(47),
            },
        },
        WorkItemExecutionState::Paused {
            generation: 3,
            reason: "discarded pause".into(),
        },
        WorkItemExecutionState::Terminal {
            generation: 5,
            completion: "discarded completion".into(),
        },
        WorkItemExecutionState::Waiting {
            generation: 0,
            wait: WaitReference {
                wait_id: String::new(),
            },
        },
    ];
    let work_items = states
        .drain(..)
        .enumerate()
        .map(|(index, state)| {
            let mut key = if index == 0 {
                String::new()
            } else {
                format!("{index}-canonical key 汉🦀").repeat(31)
            };
            key.reserve(257);
            (
                key,
                WorkItemExecutionRecord {
                    source_revision: u64::MAX - index as u64,
                    state,
                },
            )
        })
        .collect();
    ExecutionProtocolState {
        agent_id: "snapshot identity is not the projection identity".into(),
        attempts: BTreeMap::new(),
        work_items,
        outcomes: BTreeMap::new(),
    }
}

pub(super) fn observations(
    execution_snapshot: Option<ExecutionProtocolState>,
) -> SchedulerObservations<'static> {
    SchedulerObservations {
        active_tasks: Vec::new(),
        has_interrupted_replay: true,
        active_wait_conditions: &[],
        activation_waits: Vec::new(),
        execution_snapshot,
        active_timers: 7,
        runtime_error: true,
    }
}

#[cfg(holon_lib_test_shard = "a")]
#[test]
fn canonical_transfer_maps_hand_computed_execution_states_and_fail_closed_empty() {
    let state = AgentState::new("agent");
    let execution = execution();
    let keys: Vec<String> = (1..=4)
        .map(|index| format!("{index}-canonical key 汉🦀").repeat(31))
        .collect();
    let projection = SchedulerProjection::from_observations(
        SchedulerAgentSnapshot::from_state(&state),
        0,
        WorkQueueReadModel::default(),
        observations(Some(execution.clone())),
        Utc::now(),
    );
    let states = projection.canonical_work_states.as_ref().unwrap();
    // Hand-computed mapping for the five fixture records.
    let expected: HashMap<String, CanonicalWorkExecutionState> = HashMap::from([
        (
            String::new(),
            CanonicalWorkExecutionState::Runnable {
                source_revision: u64::MAX,
                generation: u64::MAX,
            },
        ),
        (
            keys[0].clone(),
            CanonicalWorkExecutionState::Waiting {
                wait_id: "retained wait 汉🦀".repeat(47),
            },
        ),
        (keys[1].clone(), CanonicalWorkExecutionState::Other),
        (keys[2].clone(), CanonicalWorkExecutionState::Other),
        (
            keys[3].clone(),
            CanonicalWorkExecutionState::Waiting {
                wait_id: String::new(),
            },
        ),
    ]);
    assert_eq!(states.len(), 5);
    for (key, expected_state) in &expected {
        assert_eq!(
            states.get_key_value(key).unwrap().1,
            expected_state,
            "key {key}"
        );
    }

    // Without canonical records the projection fails closed to an empty map.
    let mut empty = execution.clone();
    empty.work_items.clear();
    for snapshot in [None, Some(empty)] {
        let projection = SchedulerProjection::from_observations(
            SchedulerAgentSnapshot::from_state(&state),
            0,
            WorkQueueReadModel::default(),
            observations(snapshot),
            Utc::now(),
        );
        assert!(projection
            .canonical_work_states
            .as_ref()
            .unwrap()
            .is_empty());
    }
}

#[cfg(holon_lib_test_shard = "a")]
#[test]
fn canonical_transfer_preserves_revision_generation_and_fail_closed_authority() {
    let mut item = WorkItemRecord::new("agent", "authority", WorkItemState::Open);
    item.id = String::new();
    item.revision = u64::MAX;
    let state = AgentState::new("agent");
    let mut empty = execution();
    empty.work_items.clear();
    for snapshot in [None, Some(empty), Some(execution())] {
        let has_runnable = snapshot
            .as_ref()
            .is_some_and(|snapshot| !snapshot.work_items.is_empty());
        let projection = SchedulerProjection::from_observations(
            SchedulerAgentSnapshot::from_state(&state),
            0,
            WorkQueueReadModel::default(),
            observations(snapshot.clone()),
            Utc::now(),
        );
        assert_eq!(
            projection.execution_authorizes_autonomous(&item),
            has_runnable
        );
        assert_eq!(
            projection.autonomous_execution_generation(&item),
            has_runnable.then_some(u64::MAX)
        );
        let mut stale = item.clone();
        stale.revision -= 1;
        assert!(!projection.execution_authorizes_autonomous(&stale));
        assert_eq!(projection.autonomous_execution_generation(&stale), None);
        let mut absent = item.clone();
        absent.id = "absent canonical key".into();
        assert!(!projection.execution_authorizes_autonomous(&absent));
        assert_eq!(projection.autonomous_execution_generation(&absent), None);
        for (id, state) in projection.canonical_work_states.as_ref().unwrap() {
            if !matches!(state, CanonicalWorkExecutionState::Runnable { .. }) {
                let mut not_runnable = item.clone();
                not_runnable.id = id.clone();
                assert!(!projection.execution_authorizes_autonomous(&not_runnable));
                assert_eq!(
                    projection.autonomous_execution_generation(&not_runnable),
                    None
                );
            }
        }
    }
}
