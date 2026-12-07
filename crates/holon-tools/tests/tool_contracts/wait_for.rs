use holon_tools::builtins::wait_for::*;
use holon_tools::ToolError;
use serde_json::json;

#[test]
fn wait_for_rejects_unknown_top_level_fields() {
    let error = parse_wait_for_args(&json!({
        "delivery": "silent",
        "summary": "not allowed",
    }))
    .unwrap_err();
    let tool_error = error.downcast_ref::<ToolError>().unwrap();

    assert_eq!(tool_error.kind, "invalid_tool_input");
    assert!(tool_error
        .details
        .as_ref()
        .and_then(|value| value.get("parse_error"))
        .and_then(|value| value.as_str())
        .is_some_and(|error| error.contains("unknown field `summary`")));
}

#[test]
fn wait_for_requires_only_delivery() {
    let args = parse_wait_for_args(&json!({"delivery": "silent"})).unwrap();
    assert_eq!(args.delivery, WaitForDeliveryArg::Silent);
    assert!(args.wake.is_none());
    assert!(args.reason.is_none());
    validate_wait_for_args(&args).unwrap();
    assert!(parse_wait_for_args(&json!({})).is_err());
}

#[test]
fn wait_for_validates_resource_requirement_by_wake_kind() {
    for wake in [WaitForWakeArg::TaskResult, WaitForWakeArg::Timer] {
        let error = validate_resource_for_wake(wake, None).unwrap_err();
        let tool_error = error.downcast_ref::<ToolError>().unwrap();
        assert_eq!(tool_error.kind, "invalid_tool_input", "wake={wake:?}");
        assert_eq!(
            tool_error
                .details
                .as_ref()
                .and_then(|value| value.get("field"))
                .and_then(|value| value.as_str()),
            Some("resource"),
            "wake={wake:?}"
        );
    }

    let final_timer = WaitForArgs {
        reason: None,
        wake: Some(WaitForWakeArg::Timer),
        delivery: WaitForDeliveryArg::Final,
        work_item_id: None,
        resource: None,
        recheck_after_ms: None,
    };
    let error = validate_wait_for_args(&final_timer).unwrap_err();
    let tool_error = error.downcast_ref::<ToolError>().unwrap();
    assert_eq!(tool_error.kind, "invalid_tool_input", "case=final_timer");
    assert_eq!(
        tool_error
            .details
            .as_ref()
            .and_then(|value| value.get("field"))
            .and_then(|value| value.as_str()),
        Some("resource"),
        "case=final_timer"
    );

    for wake in [
        WaitForWakeArg::OperatorInput,
        WaitForWakeArg::External,
        WaitForWakeArg::System,
    ] {
        validate_resource_for_wake(wake, None)
            .unwrap_or_else(|err| panic!("wake={wake:?} should allow omitted resource: {err}"));
    }
}

#[test]
fn wait_for_treats_empty_resource_as_absent() {
    assert_eq!(optional_resource(Some("  ".into())), None);
    assert_eq!(
        optional_resource(Some("  github:repo#1  ".into())),
        Some("github:repo#1".into())
    );
}

#[test]
fn wait_owner_resolution_precedence() {
    let cases = [
        (
            "execution_without_explicit",
            None,
            Some("execution-work"),
            Some("turn-work"),
            Some("current-work"),
            Some("execution-work"),
            WaitForOwnerSelection::ExecutionBinding,
        ),
        (
            // A conflicting explicit request is ignored, not fatal (#3124):
            // the execution binding keeps deciding who waits.
            "execution_beats_conflicting_explicit",
            Some("explicit-work"),
            Some("execution-work"),
            Some("turn-work"),
            Some("current-work"),
            Some("execution-work"),
            WaitForOwnerSelection::ExecutionBinding,
        ),
        (
            "explicit_when_no_execution_binding",
            Some("explicit-work"),
            None,
            Some("turn-work"),
            Some("current-work"),
            Some("explicit-work"),
            WaitForOwnerSelection::ExplicitRequest,
        ),
        (
            "turn_bound_fallback",
            None,
            None,
            Some("turn-work"),
            Some("current-work"),
            Some("turn-work"),
            WaitForOwnerSelection::TurnBound,
        ),
        (
            "current_focus_fallback",
            None,
            None,
            None,
            Some("current-work"),
            Some("current-work"),
            WaitForOwnerSelection::CurrentFocus,
        ),
        (
            "agent_lifecycle_fallback",
            None,
            None,
            None,
            None,
            None,
            WaitForOwnerSelection::AgentLifecycle,
        ),
    ];

    for (case, explicit, execution, turn, current, expected_id, expected_selection) in cases {
        assert_eq!(
            resolve_wait_work_item_id(
                explicit.map(str::to_string),
                execution.map(str::to_string),
                turn.map(str::to_string),
                current.map(str::to_string),
            ),
            (expected_id.map(str::to_string), expected_selection),
            "case={case}"
        );
    }
}

#[test]
fn wait_for_parses_recheck_after_ms() {
    for (case, value, expected) in [
        ("integer", json!(300000), 300000),
        ("integral_decimal_string", json!("900000.0"), 900000),
    ] {
        let args = parse_wait_for_args(&json!({
            "reason": "wait",
            "wake": "external",
            "delivery": "silent",
            "recheck_after_ms": value,
        }))
        .unwrap_or_else(|err| panic!("case={case}: {err}"));

        assert_eq!(args.recheck_after_ms, Some(expected), "case={case}");
    }
}
