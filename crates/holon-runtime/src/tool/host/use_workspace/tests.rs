use super::*;

#[test]
fn use_workspace_rejects_both_selectors() {
    let error = parse_tool_args::<UseWorkspaceArgs>(
        NAME,
        &serde_json::json!({
            "path": "/repo",
            "workspace_id": "agent_home"
        }),
    )
    .and_then(|args| {
        let path = normalize_optional_non_empty(args.path);
        let workspace_id = normalize_optional_non_empty(args.workspace_id);
        if path.is_some() == workspace_id.is_some() {
            return Err(invalid_tool_input(
                NAME,
                "UseWorkspace requires exactly one of `path` or `workspace_id`",
                json!({}),
                "call UseWorkspace with either path or workspace_id",
            ));
        }
        Ok(())
    })
    .unwrap_err();
    let tool_error = crate::tool::tool_error_from_anyhow(&error);
    assert_eq!(tool_error.kind, "invalid_tool_input");
}
