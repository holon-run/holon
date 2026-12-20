use super::*;

#[test]
fn request_validation_rejects_empty_candidates() {
    let request = DecisionRequest {
        request_id: "req-1".into(),
        input: "input",
        candidates: Vec::<&str>::new(),
        schema: "test".into(),
        schema_version: "1".into(),
        metadata: BTreeMap::new(),
        deadline_ms: None,
    };
    assert!(matches!(
        request.validate(),
        Err(DecisionError::InvalidRequest(message)) if message.contains("candidates")
    ));
}

#[test]
fn response_validation_checks_confidence_and_provenance() {
    fn response(provenance: Provenance, confidence: Option<f32>) -> DecisionResponse<()> {
        DecisionResponse {
            schema_version: "1".into(),
            outcome: DecisionOutcome::Abstain {
                reason: "uncertain".into(),
            },
            confidence,
            evidence: vec![],
            provenance,
            elapsed_ms: None,
        }
    }

    assert!(matches!(
        response(Provenance::new("test", None), Some(1.5)).validate("1"),
        Err(DecisionError::InvalidResponse(message)) if message.contains("confidence")
    ));

    assert!(matches!(
        response(Provenance::new("", None), None).validate("1"),
        Err(DecisionError::InvalidResponse(message)) if message.contains("provenance")
    ));

    assert!(matches!(
        response(Provenance::new("test", None), None).validate("2"),
        Err(DecisionError::InvalidResponse(message)) if message.contains("schema version")
    ));
}

#[test]
fn cancellation_is_explicit() {
    let context = DecisionContext::new();
    context.cancellation_token().cancel();
    assert!(matches!(context.check(), Err(DecisionError::Cancelled)));
}

#[cfg(feature = "serde")]
#[test]
fn outcome_round_trips_as_tagged_json() {
    let outcome = DecisionOutcome::Select { value: "candidate" };
    let json = serde_json::to_string(&outcome).expect("serialize");
    assert_eq!(json, r#"{"kind":"select","value":"candidate"}"#);
    let round_tripped: DecisionOutcome<&str> = serde_json::from_str(&json).expect("deserialize");
    assert!(matches!(
        round_tripped,
        DecisionOutcome::Select { value } if value == "candidate"
    ));
}
