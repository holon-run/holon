use holon_tools::builtins::memory_get::{validate_max_chars, MAX_CHARS_MAX};
use holon_tools::ToolError;

#[test]
fn validate_max_chars_enforces_bounds() {
    for (case, input, expected) in [
        ("omitted", None, None),
        ("min", Some(1), Some(1)),
        ("max", Some(MAX_CHARS_MAX), Some(MAX_CHARS_MAX)),
    ] {
        assert_eq!(validate_max_chars(input).unwrap(), expected, "case={case}");
    }

    for (case, max_chars) in [("zero", 0), ("above_max", MAX_CHARS_MAX + 1)] {
        let error = validate_max_chars(Some(max_chars)).unwrap_err();
        let error = error.downcast_ref::<ToolError>().unwrap();
        assert_eq!(error.kind, "invalid_tool_input", "case={case}");
        assert!(
            error
                .details
                .as_ref()
                .and_then(|details| details.get("maximum"))
                .is_some(),
            "case={case}"
        );
    }
}
