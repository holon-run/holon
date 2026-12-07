use chrono::{Duration, Utc};
use holon_domain::{
    closure::{self, runtime_error_active, ClosureFacts},
    AuditEvent, BriefKind, BriefRecord, ClosureDecision, ClosureOutcome, RuntimePosture,
    TurnTerminalKind, WaitingReason, WorkItemState, WorkReactivationMode, WorkReactivationSignal,
};

fn derive_closure_decision(facts: ClosureFacts) -> anyhow::Result<ClosureDecision> {
    closure::derive_closure_decision(facts, |evidence, value| {
        evidence.push(value.to_string());
        Ok(())
    })
}

fn facts() -> ClosureFacts {
    ClosureFacts::default()
}

fn active_work_signal() -> WorkReactivationSignal {
    WorkReactivationSignal {
        work_item_id: "work-1".into(),
        state: WorkItemState::Open,
        reactivation_mode: WorkReactivationMode::ContinueActive,
    }
}

#[test]
fn derive_closure_decision_precedence_mapping_and_posture() {
    struct Case {
        name: &'static str,
        facts: ClosureFacts,
        outcome: ClosureOutcome,
        waiting_reason: Option<WaitingReason>,
        work_signal: Option<WorkReactivationSignal>,
        runtime_posture: RuntimePosture,
        required_evidence: &'static [&'static str],
    }

    let cases = [
        Case {
            name: "runtime_error_overrides_all_waiting_conditions",
            facts: ClosureFacts {
                runtime_error: true,
                awaiting_operator_input: true,
                active_blocking_tasks: 1,
                active_waiting_intents: 1,
                active_timers: 1,
                turn_in_progress: true,
                runtime_posture: Some(RuntimePosture::Sleeping),
                ..facts()
            },
            outcome: ClosureOutcome::Failed,
            waiting_reason: None,
            work_signal: None,
            runtime_posture: RuntimePosture::Sleeping,
            required_evidence: &["runtime_error", "runtime_sleeping"],
        },
        Case {
            name: "awaiting_operator_input_outranks_other_waiting_conditions",
            facts: ClosureFacts {
                awaiting_operator_input: true,
                active_blocking_tasks: 1,
                active_waiting_intents: 1,
                active_timers: 1,
                ..facts()
            },
            outcome: ClosureOutcome::Waiting,
            waiting_reason: Some(WaitingReason::AwaitingOperatorInput),
            work_signal: None,
            runtime_posture: RuntimePosture::Awake,
            required_evidence: &[],
        },
        Case {
            name: "blocking_tasks_are_metadata_not_waiting_reason",
            facts: ClosureFacts {
                active_blocking_tasks: 2,
                ..facts()
            },
            outcome: ClosureOutcome::Completed,
            waiting_reason: None,
            work_signal: None,
            runtime_posture: RuntimePosture::Awake,
            required_evidence: &["active_blocking_tasks=2"],
        },
        Case {
            name: "agent_waiting_intents_map_to_external_change",
            facts: ClosureFacts {
                active_waiting_intents: 1,
                active_agent_waiting_intents: 1,
                ..facts()
            },
            outcome: ClosureOutcome::Waiting,
            waiting_reason: Some(WaitingReason::AwaitingExternalChange),
            work_signal: None,
            runtime_posture: RuntimePosture::Awake,
            required_evidence: &[],
        },
        Case {
            name: "active_timers_map_to_awaiting_timer",
            facts: ClosureFacts {
                active_timers: 1,
                ..facts()
            },
            outcome: ClosureOutcome::Waiting,
            waiting_reason: Some(WaitingReason::AwaitingTimer),
            work_signal: None,
            runtime_posture: RuntimePosture::Awake,
            required_evidence: &[],
        },
        Case {
            name: "sleeping_posture_preserved_on_waiting",
            facts: ClosureFacts {
                active_timers: 1,
                runtime_posture: Some(RuntimePosture::Sleeping),
                ..facts()
            },
            outcome: ClosureOutcome::Waiting,
            waiting_reason: Some(WaitingReason::AwaitingTimer),
            work_signal: None,
            runtime_posture: RuntimePosture::Sleeping,
            required_evidence: &["runtime_sleeping"],
        },
        Case {
            name: "sleeping_posture_preserved_on_completed",
            facts: ClosureFacts {
                turn_terminal_kind: Some(TurnTerminalKind::Completed),
                runtime_posture: Some(RuntimePosture::Sleeping),
                ..facts()
            },
            outcome: ClosureOutcome::Completed,
            waiting_reason: None,
            work_signal: None,
            runtime_posture: RuntimePosture::Sleeping,
            required_evidence: &["turn_terminal_completed", "runtime_sleeping"],
        },
        Case {
            name: "aborted_turn_maps_to_failed",
            facts: ClosureFacts {
                turn_terminal_kind: Some(TurnTerminalKind::Aborted),
                ..facts()
            },
            outcome: ClosureOutcome::Failed,
            waiting_reason: None,
            work_signal: None,
            runtime_posture: RuntimePosture::Awake,
            required_evidence: &["turn_terminal_aborted"],
        },
        Case {
            name: "baseline_over_budget_turn_maps_to_failed",
            facts: ClosureFacts {
                turn_terminal_kind: Some(TurnTerminalKind::BaselineOverBudget),
                ..facts()
            },
            outcome: ClosureOutcome::Failed,
            waiting_reason: None,
            work_signal: None,
            runtime_posture: RuntimePosture::Awake,
            required_evidence: &["turn_terminal_baseline_over_budget"],
        },
        Case {
            name: "completed_turn_with_no_waiting_conditions",
            facts: ClosureFacts {
                turn_terminal_kind: Some(TurnTerminalKind::Completed),
                ..facts()
            },
            outcome: ClosureOutcome::Completed,
            waiting_reason: None,
            work_signal: None,
            runtime_posture: RuntimePosture::Awake,
            required_evidence: &["turn_terminal_completed"],
        },
        Case {
            name: "started_turn_without_terminal_maps_to_waiting",
            facts: ClosureFacts {
                turn_started: true,
                turn_terminal_kind: None,
                ..facts()
            },
            outcome: ClosureOutcome::Waiting,
            waiting_reason: Some(WaitingReason::AwaitingExternalChange),
            work_signal: None,
            runtime_posture: RuntimePosture::Awake,
            required_evidence: &["turn_terminal_missing"],
        },
        Case {
            name: "runnable_work_maps_to_continuable",
            facts: ClosureFacts {
                work_signal: Some(active_work_signal()),
                turn_terminal_kind: Some(TurnTerminalKind::Completed),
                ..facts()
            },
            outcome: ClosureOutcome::Continuable,
            waiting_reason: None,
            work_signal: Some(active_work_signal()),
            runtime_posture: RuntimePosture::Awake,
            required_evidence: &["runnable_work_present"],
        },
        Case {
            name: "runnable_work_overrides_agent_waiting_intent",
            facts: ClosureFacts {
                active_waiting_intents: 1,
                active_agent_waiting_intents: 1,
                work_signal: Some(active_work_signal()),
                ..facts()
            },
            outcome: ClosureOutcome::Continuable,
            waiting_reason: None,
            work_signal: Some(active_work_signal()),
            runtime_posture: RuntimePosture::Awake,
            required_evidence: &["runnable_work_present"],
        },
        Case {
            name: "blocking_tasks_do_not_override_runnable_work",
            facts: ClosureFacts {
                active_blocking_tasks: 1,
                work_signal: Some(active_work_signal()),
                ..facts()
            },
            outcome: ClosureOutcome::Continuable,
            waiting_reason: None,
            work_signal: Some(active_work_signal()),
            runtime_posture: RuntimePosture::Awake,
            required_evidence: &["active_blocking_tasks=1", "runnable_work_present"],
        },
    ];

    for case in cases {
        let decision = derive_closure_decision(case.facts).unwrap();
        assert_eq!(decision.outcome, case.outcome, "case={}", case.name);
        assert_eq!(
            decision.waiting_reason, case.waiting_reason,
            "case={}",
            case.name
        );
        assert_eq!(decision.work_signal, case.work_signal, "case={}", case.name);
        assert_eq!(
            decision.runtime_posture, case.runtime_posture,
            "case={}",
            case.name
        );
        for expected in case.required_evidence {
            assert!(
                decision.evidence.iter().any(|item| item == expected),
                "case={} missing evidence {expected:?} in {:?}",
                case.name,
                decision.evidence
            );
        }
    }
}

#[test]
fn runtime_error_active_clears_only_after_later_success_brief() {
    let base = Utc::now();
    let older_error = AuditEvent {
        created_at: base,
        ..AuditEvent::legacy("runtime_error", serde_json::json!({}))
    };
    assert!(runtime_error_active(
        std::slice::from_ref(&older_error),
        &[]
    ));

    let newer_success = BriefRecord {
        created_at: base + Duration::milliseconds(1),
        work_item_id: None,
        ..BriefRecord::new("default", BriefKind::Result, "done", None, None)
    };
    assert!(!runtime_error_active(&[older_error], &[newer_success]));
}
