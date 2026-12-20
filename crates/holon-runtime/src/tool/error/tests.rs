use super::*;

#[test]
fn tool_error_from_anyhow_finds_wrapped_tool_error() {
    let error = anyhow::Error::from(
        ToolError::new(
            "execution_root_violation",
            "requested working directory is outside the current execution root",
        )
        .with_recovery_hint("omit `workdir`"),
    )
    .context("failed to resolve command task");
    let tool_error = crate::tool::tool_error_from_anyhow(&error);

    assert_eq!(tool_error.kind, "execution_root_violation");
    assert_eq!(tool_error.recovery_hint.as_deref(), Some("omit `workdir`"));
    assert!(tool_error
        .source_chain
        .iter()
        .any(|message| message == "failed to resolve command task"));
}

#[test]
fn tool_error_from_anyhow_projects_typed_runtime_error() {
    let error = anyhow::Error::from(
        crate::runtime_error::RuntimeError::not_found("task_not_found", "task task_123 not found")
            .with_safe_context("task_id", "task_123"),
    )
    .context("failed to read task");

    let tool_error = crate::tool::tool_error_from_anyhow(&error);

    assert_eq!(tool_error.kind, "task_not_found");
    assert_eq!(tool_error.domain, Some(RuntimeErrorDomain::NotFound));
    assert_eq!(tool_error.details.as_ref().unwrap()["task_id"], "task_123");
    assert!(tool_error
        .source_chain
        .iter()
        .any(|message| message == "failed to read task"));
}

#[test]
fn tool_error_from_anyhow_preserves_unknown_fallback_code() {
    let tool_error = crate::tool::tool_error_from_anyhow(&anyhow::anyhow!("unclassified failure"));

    assert_eq!(tool_error.kind, "tool_execution_failed");
    assert_eq!(tool_error.domain, Some(RuntimeErrorDomain::Unknown));
    assert!(!tool_error.retryable);
}
