use super::*;
fn source() -> ExecutionSourceCoverage {
    ExecutionSourceCoverage {
        source_message_id: "input".into(),
        revision: 1,
        allocation_highwater: 4,
        attempts: BTreeMap::from([(
            "activation:message:input:attempt:4".into(),
            SourceAttemptObservation {
                attempt_id: "activation:message:input:attempt:4".into(),
                allocation_ordinal: 4,
                admitted_at: "now".into(),
                state: ExecutionAttemptState::Settled,
                turn_id_hint: Some("turn".into()),
                terminal_outcome_id: Some("outcome".into()),
                pruned: true,
            },
        )]),
    }
}
#[test]
fn prune_tombstone_never_reuses_attempt_allocation_id() {
    let value = source();
    assert!(value.latest().is_none());
    assert_eq!(
        value.next_attempt_id().unwrap(),
        "activation:message:input:attempt:5"
    );
    assert_eq!(
        ExecutionSourceCoverage {
            source_message_id: "new".into(),
            revision: 1,
            allocation_highwater: 0,
            attempts: BTreeMap::new()
        }
        .next_attempt_id()
        .unwrap(),
        "activation:message:new"
    );
}
#[test]
fn missing_source_is_not_an_empty_or_first_attempt_proof() {
    let coverage = ExecutionInputCoverage::default();
    assert!(coverage
        .source("input")
        .unwrap_err()
        .downcast_ref::<InputEvidenceReadError>()
        .is_some());
}
#[test]
fn stale_source_or_discarded_tombstone_is_rejected() {
    let original = source();
    let mut coverage = ExecutionInputCoverage {
        sources: BTreeMap::from([("input".into(), original.clone())]),
        ..Default::default()
    };
    let mut stale = original.clone();
    stale.revision = 0;
    assert!(coverage
        .apply(&ExecutionInputDelta {
            sources: BTreeMap::from([("input".into(), stale)]),
            ..Default::default()
        })
        .is_err());
    let mut lost = original;
    lost.revision = 2;
    lost.attempts.clear();
    assert!(coverage
        .apply(&ExecutionInputDelta {
            sources: BTreeMap::from([("input".into(), lost)]),
            ..Default::default()
        })
        .is_err());
}
