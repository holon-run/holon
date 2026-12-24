use super::*;

#[test]
fn scheduler_acceptance_gate_requires_explicit_fixture_opt_in() {
    assert!(scheduler_acceptance_fixtures_enabled_from_values(Some("true")).unwrap());
    assert!(!scheduler_acceptance_fixtures_enabled_from_values(None).unwrap());
}

#[test]
fn scheduler_acceptance_gate_rejects_invalid_fixture_configuration() {
    assert!(
        scheduler_acceptance_fixtures_enabled_from_values(Some("sometimes"))
            .unwrap_err()
            .to_string()
            .contains(SCHEDULER_ACCEPTANCE_FIXTURES_ENV)
    );
}
