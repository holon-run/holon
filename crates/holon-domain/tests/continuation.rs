use holon_domain::{
    continuation::{resolve_continuation, ContinuationTrigger},
    AuthorityClass, ClosureDecision, ClosureOutcome, ContinuationClass, ContinuationTriggerKind,
    MessageBody, MessageEnvelope, MessageKind, MessageOrigin, Priority, RuntimePosture,
    TaskResultOutcome, WaitingReason,
};

fn waiting(reason: WaitingReason) -> ClosureDecision {
    ClosureDecision {
        outcome: ClosureOutcome::Waiting,
        waiting_reason: Some(reason),
        work_signal: None,
        runtime_posture: RuntimePosture::Awake,
        evidence: vec![],
    }
}

fn completed(posture: RuntimePosture) -> ClosureDecision {
    ClosureDecision {
        outcome: ClosureOutcome::Completed,
        waiting_reason: None,
        work_signal: None,
        runtime_posture: posture,
        evidence: vec![],
    }
}

fn trigger(kind: ContinuationTriggerKind, contentful: bool) -> ContinuationTrigger {
    ContinuationTrigger {
        kind,
        contentful,
        task_result_outcome: None,
        wake_hint_source: None,
        task_work_item_id: None,
        exact_task_wait: false,
        exact_wait_recheck: false,
    }
}

fn task_result_trigger(
    outcome: Option<TaskResultOutcome>,
    exact_task_wait: bool,
    task_work_item_id: Option<&str>,
) -> ContinuationTrigger {
    ContinuationTrigger {
        task_result_outcome: outcome,
        task_work_item_id: task_work_item_id.map(str::to_owned),
        exact_task_wait,
        ..trigger(ContinuationTriggerKind::TaskResult, true)
    }
}

#[test]
fn resolve_continuation_waiting_closure_matrix() {
    struct Case {
        name: &'static str,
        waiting_reason: WaitingReason,
        trigger: ContinuationTrigger,
        class: ContinuationClass,
        model_reentry: bool,
        matched_waiting_reason: bool,
        required_evidence: &'static [&'static str],
    }

    let cases = [
        Case {
            name: "task_result_without_exact_wait_on_task_wait",
            waiting_reason: WaitingReason::AwaitingTaskResult,
            trigger: task_result_trigger(Some(TaskResultOutcome::Succeeded), false, None),
            class: ContinuationClass::TaskResultReentry,
            model_reentry: true,
            matched_waiting_reason: false,
            required_evidence: &["does_not_satisfy_waiting_reason"],
        },
        Case {
            name: "task_result_with_captured_owner_without_exact_wait",
            waiting_reason: WaitingReason::AwaitingTaskResult,
            trigger: task_result_trigger(
                Some(TaskResultOutcome::Succeeded),
                false,
                Some("other-work"),
            ),
            class: ContinuationClass::TaskResultReentry,
            model_reentry: true,
            matched_waiting_reason: false,
            required_evidence: &["does_not_satisfy_waiting_reason"],
        },
        Case {
            name: "task_result_without_exact_wait_on_external_wait",
            waiting_reason: WaitingReason::AwaitingExternalChange,
            trigger: task_result_trigger(Some(TaskResultOutcome::Succeeded), false, None),
            class: ContinuationClass::TaskResultReentry,
            model_reentry: true,
            matched_waiting_reason: false,
            required_evidence: &["does_not_satisfy_waiting_reason"],
        },
        Case {
            name: "task_result_without_exact_wait_on_operator_wait",
            waiting_reason: WaitingReason::AwaitingOperatorInput,
            trigger: task_result_trigger(Some(TaskResultOutcome::Succeeded), false, None),
            class: ContinuationClass::TaskResultReentry,
            model_reentry: true,
            matched_waiting_reason: false,
            required_evidence: &["does_not_satisfy_waiting_reason"],
        },
        Case {
            name: "exact_task_wait_overrides_polluted_operator_wait",
            waiting_reason: WaitingReason::AwaitingOperatorInput,
            trigger: task_result_trigger(Some(TaskResultOutcome::Succeeded), true, None),
            class: ContinuationClass::ResumeExpectedWait,
            model_reentry: true,
            matched_waiting_reason: true,
            required_evidence: &["exact_task_wait"],
        },
        Case {
            name: "non_terminal_task_result_stays_liveness_only",
            waiting_reason: WaitingReason::AwaitingTaskResult,
            trigger: task_result_trigger(None, false, None),
            class: ContinuationClass::LivenessOnly,
            model_reentry: false,
            matched_waiting_reason: false,
            required_evidence: &["does_not_satisfy_waiting_reason"],
        },
        Case {
            name: "non_contentful_wake_hint_system_tick_is_liveness_only",
            waiting_reason: WaitingReason::AwaitingExternalChange,
            trigger: ContinuationTrigger {
                wake_hint_source: Some("callback".into()),
                ..trigger(ContinuationTriggerKind::SystemTick, false)
            },
            class: ContinuationClass::LivenessOnly,
            model_reentry: false,
            matched_waiting_reason: true,
            required_evidence: &["wake_hint_source=callback"],
        },
        Case {
            name: "contentful_system_tick_resumes_external_wait",
            waiting_reason: WaitingReason::AwaitingExternalChange,
            trigger: trigger(ContinuationTriggerKind::SystemTick, true),
            class: ContinuationClass::ResumeExpectedWait,
            model_reentry: true,
            matched_waiting_reason: true,
            required_evidence: &["matches_waiting_reason"],
        },
        Case {
            name: "operator_input_overrides_waiting_task_result",
            waiting_reason: WaitingReason::AwaitingTaskResult,
            trigger: trigger(ContinuationTriggerKind::OperatorInput, true),
            class: ContinuationClass::ResumeOverride,
            model_reentry: true,
            matched_waiting_reason: false,
            required_evidence: &["resume_authorization=override"],
        },
        Case {
            name: "empty_external_event_on_external_wait_is_liveness_only",
            waiting_reason: WaitingReason::AwaitingExternalChange,
            trigger: trigger(ContinuationTriggerKind::ExternalEvent, false),
            class: ContinuationClass::LivenessOnly,
            model_reentry: false,
            matched_waiting_reason: true,
            required_evidence: &["matches_waiting_reason"],
        },
        Case {
            name: "mismatched_timer_trigger_stays_liveness_only",
            waiting_reason: WaitingReason::AwaitingTaskResult,
            trigger: trigger(ContinuationTriggerKind::TimerFire, true),
            class: ContinuationClass::LivenessOnly,
            model_reentry: false,
            matched_waiting_reason: false,
            required_evidence: &["does_not_satisfy_waiting_reason"],
        },
    ];

    for case in cases {
        let resolution = resolve_continuation(&waiting(case.waiting_reason), &case.trigger);
        assert_eq!(resolution.class, case.class, "case={}", case.name);
        assert_eq!(
            resolution.model_reentry, case.model_reentry,
            "case={}",
            case.name
        );
        assert_eq!(
            resolution.matched_waiting_reason, case.matched_waiting_reason,
            "case={}",
            case.name
        );
        for expected in case.required_evidence {
            assert!(
                resolution.evidence.iter().any(|entry| entry == expected),
                "case={} missing evidence {expected:?} in {:?}",
                case.name,
                resolution.evidence
            );
        }
    }
}

#[test]
fn resolve_continuation_completed_closure_matrix() {
    let empty_external = resolve_continuation(
        &completed(RuntimePosture::Awake),
        &trigger(ContinuationTriggerKind::ExternalEvent, false),
    );
    assert_eq!(empty_external.class, ContinuationClass::LivenessOnly);
    assert!(!empty_external.model_reentry);

    for (case, posture, outcome) in [
        (
            "awake_succeeded",
            RuntimePosture::Awake,
            TaskResultOutcome::Succeeded,
        ),
        (
            "awake_failed",
            RuntimePosture::Awake,
            TaskResultOutcome::Failed,
        ),
        (
            "awake_cancelled",
            RuntimePosture::Awake,
            TaskResultOutcome::Cancelled,
        ),
        (
            "awake_interrupted",
            RuntimePosture::Awake,
            TaskResultOutcome::Interrupted,
        ),
        (
            "sleeping_succeeded",
            RuntimePosture::Sleeping,
            TaskResultOutcome::Succeeded,
        ),
    ] {
        let resolution = resolve_continuation(
            &completed(posture),
            &task_result_trigger(Some(outcome), false, None),
        );
        assert_eq!(
            resolution.class,
            ContinuationClass::TaskResultReentry,
            "case={case}"
        );
        assert!(resolution.model_reentry, "case={case}");
    }
}

fn wake_hint_system_tick(reason: &str, body: Option<serde_json::Value>) -> MessageEnvelope {
    let mut message = MessageEnvelope::new(
        "default",
        MessageKind::SystemTick,
        MessageOrigin::System {
            subsystem: "wake_hint".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Next,
        MessageBody::Text {
            text: format!("wake hint: {reason}"),
        },
    );
    message.metadata = Some(serde_json::json!({
        "wake_hint": {
            "reason": reason,
            "body": body,
        }
    }));
    message
}

#[test]
fn wake_hint_system_tick_contentfulness_uses_reason_when_body_is_absent() {
    for (case, reason, body, expected) in [
        ("reason_only", "scheduler drill system wake", None, true),
        ("empty_reason_without_body", "", None, false),
    ] {
        let message = wake_hint_system_tick(reason, body);
        assert_eq!(
            ContinuationTrigger::from_message(&message, None)
                .unwrap()
                .contentful,
            expected,
            "case={case}"
        );
    }
}
