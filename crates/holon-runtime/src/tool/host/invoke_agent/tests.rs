use super::*;

#[test]
fn new_subagent_name_can_be_omitted() {
    assert_eq!(validate_new_subagent_name(None).unwrap(), None);
}

#[test]
fn new_subagent_name_is_trimmed_and_kept() {
    assert_eq!(
        validate_new_subagent_name(Some("  feat/research: helper\\notes  ".into())).unwrap(),
        Some("feat/research: helper\\notes".into())
    );
}

#[test]
fn new_subagent_name_rejects_invalid_values_with_typed_error() {
    for (case, name) in [
        ("empty", String::new()),
        ("whitespace", "   ".to_string()),
        ("control_character", "research\u{1}helper".to_string()),
        ("too_long", "x".repeat(65)),
    ] {
        let error = validate_new_subagent_name(Some(name)).expect_err(case);
        let tool_error = error.downcast_ref::<ToolError>().expect("typed tool error");
        assert_eq!(tool_error.kind, "invalid_tool_input", "case={case}");
        let details = tool_error.details.clone().unwrap_or_default();
        assert_eq!(details["field"], "target.name", "case={case}");
    }
}
