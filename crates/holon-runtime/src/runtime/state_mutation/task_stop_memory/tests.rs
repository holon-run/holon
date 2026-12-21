use super::*;
use crate::runtime_db::transitions::{AgentPostureTransitionCommand, AgentStateMutation};
use crate::types::AgentState;

fn posture(agent_id: &str, incarnation: u64) -> PreparedInputTransition {
    let state = AgentState::new(agent_id);
    PreparedInputTransition::posture(
        crate::runtime::resident_input_evidence::InputEvidenceScope {
            agent_id: agent_id.into(),
            identity_incarnation: incarnation,
        },
        "memory-certification-fixture".into(),
        chrono::Utc::now(),
        AgentPostureTransitionCommand {
            agent_id: agent_id.into(),
            expected_incarnation: Some(incarnation),
            agent_state: AgentStateMutation {
                expected: None,
                record: Box::new(state),
            },
            audit_events: Vec::new(),
            fault: None,
        },
        None,
    )
    .unwrap()
}

#[test]
fn single_scope_missing_start_carries_local_evidence() {
    let prepared = posture("local-agent", 9);
    let error = certify_local_missing_start(
        anyhow::Error::new(DispatchMemoryError::MissingStart),
        &prepared,
    );
    let local = error
        .downcast_ref::<crate::runtime::AgentLocalMissingStart>()
        .expect("missing start must carry its single local scope");
    assert_eq!(local.agent_id, "local-agent");
    assert_eq!(local.incarnation, 9);
    // The original typed error stays downcastable for existing callers.
    assert!(matches!(
        error.downcast_ref::<DispatchMemoryError>(),
        Some(DispatchMemoryError::MissingStart)
    ));
}

#[test]
fn other_dispatch_memory_errors_stay_unclassified() {
    let prepared = posture("local-agent", 9);
    let error = certify_local_missing_start(
        anyhow::Error::new(DispatchMemoryError::Unfinished),
        &prepared,
    );
    assert!(error
        .downcast_ref::<crate::runtime::AgentLocalMissingStart>()
        .is_none());
    let plain = certify_local_missing_start(anyhow::anyhow!("unrelated"), &prepared);
    assert!(plain
        .downcast_ref::<crate::runtime::AgentLocalMissingStart>()
        .is_none());
}
