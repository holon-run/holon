use super::*;

#[test]
fn list_timer_limit_is_bounded() {
    let args: ListTimersArgs = parse_tool_args(LIST_NAME, &json!({"limit": 0})).unwrap();
    assert_eq!(args.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT), 1);
    let args: ListTimersArgs = parse_tool_args(LIST_NAME, &json!({"limit": 500})).unwrap();
    assert_eq!(args.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT), 100);
}
