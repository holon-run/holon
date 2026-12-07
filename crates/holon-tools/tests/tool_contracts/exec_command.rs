use super::serialize_success;
use holon_domain::{
    ExecCommandDuplicatePolicy, ExecCommandOutcome, ExecCommandResult, TaskHandle, TaskStatus,
};
use holon_tools::builtins::{exec_command::*, render_tool_result_for_model};
use holon_tools::helpers::parse_tool_args;
use holon_tools::spec::ToolInputCoercion;
use holon_tools::ToolError;
use serde_json::json;

#[test]
fn exec_command_completed_renders_text_receipt() {
    let result = serialize_success(
        NAME,
        &ExecCommandResult {
            outcome: ExecCommandOutcome::Completed {
                exit_status: Some(0),
                stdout_preview: Some("line one\nline two".into()),
                stderr_preview: None,
                truncated: false,
                artifacts: Vec::new(),
                stdout_artifact: None,
                stderr_artifact: None,
            },
            command_diagnostics: None,
            summary_text: Some("command exited with status 0".into()),
        },
    )
    .unwrap();

    let rendered = render_for_model(&result).unwrap();
    assert!(rendered.contains("Process exited with code 0"));
    assert!(rendered.contains("stdout:"));
    assert!(rendered.contains("line one"));
}

#[test]
fn exec_command_model_receipt_reports_input_envelope_recovery_without_values() {
    let mut result = serialize_success(
        NAME,
        &ExecCommandResult {
            outcome: ExecCommandOutcome::Completed {
                exit_status: Some(0),
                stdout_preview: None,
                stderr_preview: None,
                truncated: false,
                artifacts: Vec::new(),
                stdout_artifact: None,
                stderr_artifact: None,
            },
            command_diagnostics: None,
            summary_text: Some("command exited with status 0".into()),
        },
    )
    .unwrap();
    result.envelope.input_coercion = Some(ToolInputCoercion::UnwrapToolInputEnvelope {
        envelope_key: "arguments".into(),
        outer_keys: vec!["arguments".into(), "max_output_tokens".into()],
        inner_keys: vec!["cmd".into()],
    });

    let rendered = render_tool_result_for_model(&result).unwrap();

    assert!(rendered.contains("unwrapped top-level `arguments`"));
    assert!(rendered.contains("outer keys: arguments, max_output_tokens"));
    assert!(rendered.contains("inner keys: cmd"));
    assert!(!rendered.contains("SECRET_MARKER"));
}

#[test]
fn exec_command_rejects_disallowed_and_legacy_input_fields() {
    let cases = [
        (
            "continue_on_result",
            json!({"cmd": "echo ok", "continue_on_result": true}),
            &["continue_on_result"][..],
        ),
        (
            "command_instead_of_cmd",
            json!({"command": "git status"}),
            &["command", "cmd", "missing field"][..],
        ),
        (
            "task_status_metadata",
            json!({"cmd": "git status", "status": "running"}),
            &["status"][..],
        ),
    ];

    for (case, payload, expected_parse_error_any) in cases {
        let error = parse_tool_args::<ExecCommandArgs>(NAME, &payload).unwrap_err();
        let tool_error = error.downcast_ref::<ToolError>().unwrap();

        assert_eq!(tool_error.kind, "invalid_tool_input", "case={case}");
        assert!(
            tool_error.recovery_hint.as_deref().is_some_and(|hint| hint
                .contains("provide input for ExecCommand that matches the published tool schema")),
            "case={case}"
        );
        assert!(
            tool_error
                .details
                .as_ref()
                .and_then(|value| value.get("parse_error"))
                .and_then(|value| value.as_str())
                .is_some_and(|message| expected_parse_error_any
                    .iter()
                    .any(|needle| message.contains(needle))),
            "case={case}"
        );
    }
}

#[test]
fn exec_command_promoted_renders_task_receipt_with_and_without_initial_output() {
    for (case, initial_output_preview, expected_fragments) in [
        (
            "with_initial_output",
            Some("booting".into()),
            &[
                "Command promoted to background task",
                "Task: task_123",
                "Initial output:",
                "booting",
            ][..],
        ),
        (
            "without_initial_output",
            None,
            &[
                "Command promoted to background task",
                "Task: task_123",
                "Initial output:",
                "(none captured before promotion)",
            ][..],
        ),
    ] {
        let result = serialize_success(
            NAME,
            &ExecCommandResult {
                outcome: ExecCommandOutcome::PromotedToTask {
                    task_handle: TaskHandle {
                        task_id: "task_123".into(),
                        task_kind: "command_task".into(),
                        status: TaskStatus::Running,
                        initial_output: None,
                    },
                    initial_output_preview,
                    initial_output_truncated: false,
                },
                command_diagnostics: None,
                summary_text: Some("command promoted to a managed task".into()),
            },
        )
        .unwrap();

        let rendered = render_for_model(&result).unwrap();
        for fragment in expected_fragments {
            assert!(
                rendered.contains(fragment),
                "case={case}: missing {fragment:?} in {rendered:?}"
            );
        }
    }
}

#[test]
fn exec_command_parses_duplicate_policy_default_and_explicit() {
    for (case, payload, expected) in [
        (
            "default_reuse_running",
            json!({"cmd": "printf ok"}),
            ExecCommandDuplicatePolicy::ReuseRunning,
        ),
        (
            "explicit_start_new",
            json!({"cmd": "printf ok", "duplicate_policy": "start_new"}),
            ExecCommandDuplicatePolicy::StartNew,
        ),
    ] {
        let args = serde_json::from_value::<ExecCommandArgs>(payload)
            .unwrap_or_else(|err| panic!("case={case}: {err}"));
        assert_eq!(args.duplicate_policy, expected, "case={case}");
    }
}
