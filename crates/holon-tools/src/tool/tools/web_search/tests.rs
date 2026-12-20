use super::*;
use crate::tool::{helpers::parse_tool_args, ToolError};
use serde_json::json;

#[test]
fn web_search_parses_optional_hints_and_rejects_unknown_fields() {
    let args: WebSearchArgs = parse_tool_args(
        NAME,
        &json!({
            "query": "fixture",
            "provider": "aggregate",
            "language": "zh",
            "region": "cn"
        }),
    )
    .expect("provider, language, and region are accepted search arguments");
    assert_eq!(args.provider.as_deref(), Some("aggregate"));
    assert_eq!(args.language.as_deref(), Some("zh"));
    assert_eq!(args.region.as_deref(), Some("cn"));

    let error = parse_tool_args::<WebSearchArgs>(
        NAME,
        &json!({"query": "fixture", "provider": "aggregate", "mode": "aggregate"}),
    )
    .err()
    .expect("unknown fields must be rejected");
    assert_eq!(
        error.downcast_ref::<ToolError>().unwrap().kind,
        "invalid_tool_input"
    );
}
