use super::*;

#[test]
fn operator_notification_summary_uses_first_non_empty_line() {
    assert_eq!(
        operator_notification_summary("\n\n  First useful line  \nsecond"),
        "First useful line"
    );
}

#[test]
fn operator_notification_message_rejects_whitespace_only_input() {
    let error = validate_operator_notification_message(" \n\t ".into()).unwrap_err();
    assert!(error.to_string().contains("must be a non-empty string"));
}
