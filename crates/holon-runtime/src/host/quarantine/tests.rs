use super::*;

#[test]
fn provider_recovery_constructor_quarantine_requires_explicit_retry_and_bootstrap_success() {
    let mut state = AgentQuarantines::default();
    let now = Instant::now();
    let reason = QuarantineReason::CurrentProviderRecoveryEvidenceUnproven;
    state.record(
        "isolated",
        3,
        5,
        QuarantineStage::StorageConstructor,
        reason,
        None,
        now,
    );
    for activation in [
        RuntimeActivationReason::OperatorControl,
        RuntimeActivationReason::ExternalIngress,
        RuntimeActivationReason::StartupRecovery,
        RuntimeActivationReason::SchedulerDispatch,
        RuntimeActivationReason::Wake,
    ] {
        assert!(state.blocks_activation("isolated", 3, activation, now + COOLDOWN));
    }
    assert!(!state.blocks_activation(
        "isolated",
        3,
        RuntimeActivationReason::OperatorQuarantineRetry,
        now
    ));
    assert!(!state.clear_on_install("isolated"));
    assert!(!state.clear_after_bootstrap("isolated", 2));
    assert!(state.clear_after_bootstrap("isolated", 3));
    assert!(!state.contains("isolated", 3));
}

#[test]
fn bounded_cooldown_fences_incarnations_and_resets_on_failure() {
    let demand = RuntimeActivationReason::OperatorControl;
    let mut state = AgentQuarantines::default();
    let start = Instant::now();
    state.record(
        "operator",
        1,
        4,
        QuarantineStage::StorageConstructor,
        QuarantineReason::ProjectionChanged,
        None,
        start,
    );
    assert!(state.blocks_activation("operator", 1, demand, start + Duration::from_millis(14_999)));
    assert!(!state.blocks_activation("operator", 2, demand, start));
    assert!(!state.blocks_activation("operator", 1, demand, start + COOLDOWN));
    for reason in [
        RuntimeActivationReason::StartupRecovery,
        RuntimeActivationReason::AgentLifecycle,
        RuntimeActivationReason::SchedulerDispatch,
        RuntimeActivationReason::Wake,
        RuntimeActivationReason::ChildSupervision,
    ] {
        assert!(state.blocks_activation("operator", 1, reason, start + COOLDOWN));
    }
    assert!(state.contains("operator", 1));
    let retry = start + COOLDOWN;
    state.record(
        "operator",
        1,
        5,
        QuarantineStage::StorageConstructor,
        QuarantineReason::ProjectionChanged,
        None,
        retry,
    );
    assert!(state.blocks_activation("operator", 1, demand, retry));
    assert!(!state.blocks_activation("operator", 1, demand, retry + COOLDOWN));
    assert!(state.clear_on_install("operator"));
    assert!(!state.contains("operator", 1));
}

#[test]
fn startup_recovery_isolation_survives_install_until_bootstrap() {
    let mut state = AgentQuarantines::default();
    let start = Instant::now();
    state.record(
        "recovery",
        7,
        3,
        QuarantineStage::StartupRecovery,
        QuarantineReason::DispatchMemoryMissingStart,
        None,
        start,
    );
    // A retry install must not release admission before bootstrap succeeds.
    assert!(!state.clear_on_install("recovery"));
    assert!(state.contains("recovery", 7));
    // A different incarnation never inherits the old isolation.
    assert!(!state.contains("recovery", 8));
    assert!(!state.clear_after_bootstrap("recovery", 8));
    assert!(state.contains("recovery", 7));
    assert!(state.clear_after_bootstrap("recovery", 7));
    assert!(!state.contains("recovery", 7));
}

#[test]
fn bootstrap_state_inconsistent_shares_explicit_retry_semantics() {
    let mut state = AgentQuarantines::default();
    let now = Instant::now();
    state.record(
        "inconsistent",
        2,
        4,
        QuarantineStage::StorageConstructor,
        QuarantineReason::BootstrapStateInconsistent,
        Some(QuarantineDetailCode::InputEvidenceReferenceMissing),
        now,
    );
    // Like #4962, only an explicit retry may pass; cooldown expiry
    // never releases durable input inconsistency.
    for activation in [
        RuntimeActivationReason::OperatorControl,
        RuntimeActivationReason::ExternalIngress,
        RuntimeActivationReason::StartupRecovery,
        RuntimeActivationReason::SchedulerDispatch,
        RuntimeActivationReason::Wake,
    ] {
        assert!(state.blocks_activation("inconsistent", 2, activation, now + COOLDOWN));
    }
    assert!(!state.blocks_activation(
        "inconsistent",
        2,
        RuntimeActivationReason::OperatorQuarantineRetry,
        now
    ));
    // Install does not clear a durable input inconsistency (#4976).
    assert!(!state.clear_on_install("inconsistent"));
    assert!(state.clear_after_bootstrap("inconsistent", 2));
    assert!(!state.contains("inconsistent", 2));
}

#[test]
fn activity_snapshot_is_sorted_capped_and_explains_omission() {
    let mut state = AgentQuarantines::default();
    let now = Instant::now();
    state.record(
        "agent-b",
        1,
        1,
        QuarantineStage::StorageConstructor,
        QuarantineReason::BootstrapStateInconsistent,
        Some(QuarantineDetailCode::InputEvidenceReferenceMissing),
        now,
    );
    state.record(
        "agent-a",
        1,
        2,
        QuarantineStage::StartupRecovery,
        QuarantineReason::StartupRecoveryTimeout,
        None,
        now,
    );
    let (agents, omitted) = state.activity_wire_snapshot();
    assert_eq!(omitted, 0);
    assert_eq!(
        agents,
        vec![
            RuntimeActivityQuarantinedAgent {
                agent_id: "agent-a".into(),
                stage: RuntimeActivityQuarantineStage::StartupRecovery,
                reason: RuntimeActivityQuarantineReason::StartupRecoveryTimeout,
                detail_code: None,
            },
            RuntimeActivityQuarantinedAgent {
                agent_id: "agent-b".into(),
                stage: RuntimeActivityQuarantineStage::StorageConstructor,
                reason: RuntimeActivityQuarantineReason::BootstrapStateInconsistent,
                detail_code: Some(
                    RuntimeActivityQuarantineDetailCode::InputEvidenceReferenceMissing
                ),
            },
        ]
    );

    // The persisted report's entry cap bounds the live list too, and
    // the omitted remainder keeps the truncation explainable (#4976).
    for index in 0..=MAX_ENTRIES {
        state.record(
            &format!("agent-{index:03}"),
            1,
            index as u64,
            QuarantineStage::StorageConstructor,
            QuarantineReason::ProjectionChanged,
            None,
            now,
        );
    }
    let (capped, omitted) = state.activity_wire_snapshot();
    assert_eq!(capped.len(), MAX_ENTRIES);
    // 35 recorded (agent-a, agent-b, agent-000..=agent-032), 32 shown.
    assert_eq!(omitted, 3);
    assert_eq!(
        capped.last().expect("capped list is full").agent_id,
        format!("agent-{:03}", MAX_ENTRIES - 1)
    );
}
