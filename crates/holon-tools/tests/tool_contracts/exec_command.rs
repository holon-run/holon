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
                stdout_total_lines: None,
                stdout_total_chars: None,
                stderr_total_lines: None,
                stderr_total_chars: None,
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
                stdout_total_lines: None,
                stdout_total_chars: None,
                stderr_total_lines: None,
                stderr_total_chars: None,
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

#[test]
fn exec_command_adaptive_head_tail_ratios_and_line_boundaries() {
    use holon_domain::{
        ExecCommandBatchItemResult, ExecCommandBatchItemStatus, ExecCommandBatchResult,
        ToolArtifactRef,
    };
    use holon_tools::builtins::{
        exec_command_batch, render_tool_result_for_model_with_context, semantic_projection,
        ToolModelRenderContext,
    };
    use holon_tools::spec::{ExecCommandStreamCapture, ModelRenderPayload};

    // 400 uniform lines (~22,000 chars, ~5,500 tokens > 1,000 token budget).
    let lines: Vec<String> = (1..=400)
        .map(|i| format!("line-{i:04}: payload_segment_alpha_beta_gamma_delta_epsilon"))
        .collect();
    let full_stdout = lines.join("\n");
    let preview_512: String = full_stdout.chars().take(512).collect();
    let artifact_path = "/tmp/agent-home/tool-artifacts/exec-command-stdout-test.log".to_string();

    let make_outcome = |exit_status: i32| {
        let mut outcome = serialize_success(
            NAME,
            &ExecCommandResult {
                outcome: ExecCommandOutcome::Completed {
                    exit_status: Some(exit_status),
                    stdout_preview: Some(preview_512.clone()),
                    stderr_preview: None,
                    truncated: true,
                    stdout_total_lines: Some(400),
                    stdout_total_chars: Some(full_stdout.chars().count()),
                    stderr_total_lines: None,
                    stderr_total_chars: None,
                    artifacts: vec![ToolArtifactRef {
                        path: artifact_path.clone(),
                    }],
                    stdout_artifact: Some(0),
                    stderr_artifact: None,
                },
                command_diagnostics: None,
                summary_text: Some(format!("command exited with status {exit_status}")),
            },
        )
        .unwrap();
        outcome.model_render_payload =
            Some(ModelRenderPayload::ExecCommand(ExecCommandStreamCapture {
                stdout: Some(full_stdout.clone()),
                stderr: None,
                requested_max_output_tokens: None,
            }));
        outcome
    };

    let ctx = ToolModelRenderContext {
        tool_execution_id: "exec-1",
        tool_output_budget_estimated_tokens: 1_000,
    };

    let parse_ranges = |rendered: &str| -> (usize, usize) {
        let head_part = rendered
            .split_once("stdout head (lines 1-")
            .expect("head range header")
            .1;
        let head_end: usize = head_part
            .split_once(" of 400):")
            .expect("head end")
            .0
            .parse()
            .unwrap();
        let tail_part = rendered
            .split_once("stdout tail (lines ")
            .expect("tail range header")
            .1;
        let tail_start: usize = tail_part
            .split_once("-400 of 400):")
            .expect("tail start")
            .0
            .parse()
            .unwrap();
        (head_end, tail_start)
    };

    // 1. exit == 0 -> Head 70% + Tail 30%
    let rendered_ok = render_tool_result_for_model_with_context(&make_outcome(0), &ctx).unwrap();
    assert!(rendered_ok.contains("Process exited with code 0"));
    assert!(rendered_ok.contains("Output truncated (stdout: 400 lines,"));
    assert!(rendered_ok.contains("Full output saved to artifacts."));
    assert!(rendered_ok.contains(&artifact_path));
    assert!(
        holon_tools::builtins::estimated_tokens(&rendered_ok) <= 1_000,
        "rendered ok must fit within budget"
    );
    let (ok_head_lines, ok_tail_start) = parse_ranges(&rendered_ok);
    let ok_tail_lines = 400 - ok_tail_start + 1;
    assert!(
        ok_head_lines > ok_tail_lines * 2,
        "exit=0 must allocate ~70/30 head/tail (got head={ok_head_lines}, tail={ok_tail_lines})"
    );
    assert!(rendered_ok.contains(&format!(
        "line-{ok_head_lines:04}: payload_segment_alpha_beta_gamma_delta_epsilon"
    )));
    assert!(rendered_ok.contains(&format!(
        "line-{ok_tail_start:04}: payload_segment_alpha_beta_gamma_delta_epsilon"
    )));
    assert!(rendered_ok.contains("line-0400: payload_segment_alpha_beta_gamma_delta_epsilon"));

    // 2. exit != 0 -> Head 25% + Tail 75%
    let rendered_err = render_tool_result_for_model_with_context(&make_outcome(101), &ctx).unwrap();
    assert!(rendered_err.contains("Process exited with code 101"));
    assert!(
        holon_tools::builtins::estimated_tokens(&rendered_err) <= 1_000,
        "rendered err must fit within budget"
    );
    let (err_head_lines, err_tail_start) = parse_ranges(&rendered_err);
    let err_tail_lines = 400 - err_tail_start + 1;
    assert!(
        err_tail_lines > err_head_lines * 2,
        "exit!=0 must allocate ~25/75 head/tail (got head={err_head_lines}, tail={err_tail_lines})"
    );

    // 3. Single ultra-long JSON line -> partial line chars fallback on safe char boundaries
    let single_line_json = format!(
        "{{\"prefix\":\"START_MARKER\",\"items\":[{}],\"error\":\"TAIL_ERROR_MARKER\"}}",
        "\"中文元素\",".repeat(6_000)
    );
    let mut single_line_outcome = serialize_success(
        NAME,
        &ExecCommandResult {
            outcome: ExecCommandOutcome::Completed {
                exit_status: Some(1),
                stdout_preview: Some(single_line_json.chars().take(512).collect()),
                stderr_preview: None,
                truncated: true,
                stdout_total_lines: Some(1),
                stdout_total_chars: Some(single_line_json.chars().count()),
                stderr_total_lines: None,
                stderr_total_chars: None,
                artifacts: vec![ToolArtifactRef {
                    path: artifact_path.clone(),
                }],
                stdout_artifact: Some(0),
                stderr_artifact: None,
            },
            command_diagnostics: None,
            summary_text: Some("command exited with status 1".into()),
        },
    )
    .unwrap();
    single_line_outcome.model_render_payload =
        Some(ModelRenderPayload::ExecCommand(ExecCommandStreamCapture {
            stdout: Some(single_line_json.clone()),
            stderr: None,
            requested_max_output_tokens: None,
        }));
    let rendered_single =
        render_tool_result_for_model_with_context(&single_line_outcome, &ctx).unwrap();
    assert!(
        rendered_single.contains("stdout head (line 1 of 1, partial line chars 0.."),
        "expected head partial line chars header, got:\n{rendered_single}"
    );
    assert!(
        rendered_single.contains("stdout tail (line 1 of 1, partial line chars "),
        "expected tail partial line chars header, got:\n{rendered_single}"
    );
    assert!(rendered_single.contains("START_MARKER"));
    assert!(rendered_single.contains("TAIL_ERROR_MARKER"));
    assert!(
        holon_tools::builtins::estimated_tokens(&rendered_single) <= 1_000,
        "single-line fallback must fit within budget"
    );

    // 4. ExecCommandBatch multi-item adaptive rendering fits budget
    let mut batch_outcome = serialize_success(
        exec_command_batch::NAME,
        &ExecCommandBatchResult {
            item_count: 1,
            completed_count: 0,
            failed_count: 1,
            rejected_count: 0,
            skipped_count: 0,
            stop_on_error: false,
            items: vec![ExecCommandBatchItemResult {
                index: 1,
                cmd: "cargo test".into(),
                status: ExecCommandBatchItemStatus::Failed,
                result: Some(ExecCommandResult {
                    outcome: ExecCommandOutcome::Completed {
                        exit_status: Some(101),
                        stdout_preview: Some(preview_512),
                        stderr_preview: None,
                        truncated: true,
                        stdout_total_lines: Some(400),
                        stdout_total_chars: Some(full_stdout.chars().count()),
                        stderr_total_lines: None,
                        stderr_total_chars: None,
                        artifacts: vec![ToolArtifactRef {
                            path: artifact_path,
                        }],
                        stdout_artifact: Some(0),
                        stderr_artifact: None,
                    },
                    command_diagnostics: None,
                    summary_text: Some("command exited with status 101".into()),
                }),
                error_kind: None,
                error_message: None,
                duration_ms: Some(10),
            }],
            summary_text: Some("ExecCommandBatch completed 0/1 items".into()),
        },
    )
    .unwrap();
    batch_outcome.model_render_payload = Some(ModelRenderPayload::ExecCommandBatch(vec![(
        1,
        ExecCommandStreamCapture {
            stdout: Some(full_stdout),
            stderr: None,
            requested_max_output_tokens: None,
        },
    )]));
    let rendered_batch = render_tool_result_for_model_with_context(&batch_outcome, &ctx).unwrap();
    assert!(rendered_batch.contains("stdout head (lines 1-"));
    assert!(rendered_batch.contains("stdout tail (lines "));
    assert!(rendered_batch.contains("line-0400:"));
    assert!(
        holon_tools::builtins::estimated_tokens(&rendered_batch) <= 1_000,
        "batch render must fit within budget"
    );

    // 5. semantic_projection shrinks smoothly via [budget*4, budget*3, budget*2, 4096, 2048, ...]
    let big_envelope = serialize_success(
        NAME,
        &ExecCommandResult {
            outcome: ExecCommandOutcome::Completed {
                exit_status: Some(0),
                stdout_preview: Some("abcdefghij".repeat(600)),
                stderr_preview: None,
                truncated: false,
                stdout_total_lines: Some(1),
                stdout_total_chars: Some(6_000),
                stderr_total_lines: None,
                stderr_total_chars: None,
                artifacts: Vec::new(),
                stdout_artifact: None,
                stderr_artifact: None,
            },
            command_diagnostics: None,
            summary_text: Some("command exited with status 0".into()),
        },
    )
    .unwrap()
    .envelope;
    let projected =
        semantic_projection::project(&big_envelope, Some("tool_execution:e1:output"), 700)
            .expect("semantic projection should fit 700 tokens");
    let projected_value: serde_json::Value = serde_json::from_str(&projected).unwrap();
    let shown = projected_value["result"]["stdout_preview"]["end_exclusive"]
        .as_u64()
        .unwrap();
    assert!(
        shown >= 2_048,
        "smooth step 2048 should avoid cliff drop to 1024 at 700 token budget (shown={shown})"
    );
    assert_eq!(projected_value["result"]["stdout_total_chars"], 6_000);
}

#[test]
fn persisted_fallback_handles_midline_cut_long_single_line_legacy_totals_and_tiny_budget() {
    use holon_domain::ToolArtifactRef;
    use holon_tools::builtins::{
        render_tool_result_for_model_with_context, ToolModelRenderContext,
    };
    use holon_tools::spec::{ExecCommandStreamCapture, ModelRenderPayload};

    let ctx = ToolModelRenderContext {
        tool_execution_id: "exec-fallback",
        tool_output_budget_estimated_tokens: 1_000,
    };

    // 1. Persisted multi-line preview cut mid-line (24 full lines + partial line 25 without '\n')
    let mut multi_preview = (1..=24)
        .map(|i| format!("line-{i:03}: 1234567890"))
        .collect::<Vec<_>>()
        .join("\n");
    multi_preview.push_str("\nline-025-part");
    let midline_outcome = serialize_success(
        NAME,
        &ExecCommandResult {
            outcome: ExecCommandOutcome::Completed {
                exit_status: Some(0),
                stdout_preview: Some(multi_preview),
                stderr_preview: None,
                truncated: true,
                stdout_total_lines: Some(100),
                stdout_total_chars: Some(2_500),
                stderr_total_lines: None,
                stderr_total_chars: None,
                artifacts: vec![ToolArtifactRef {
                    path: "tool-artifacts/exec-command-stdout-midline.log".into(),
                }],
                stdout_artifact: Some(0),
                stderr_artifact: None,
            },
            command_diagnostics: None,
            summary_text: Some("command exited with status 0".into()),
        },
    )
    .unwrap();
    let rendered_midline =
        render_tool_result_for_model_with_context(&midline_outcome, &ctx).unwrap();
    assert!(
        rendered_midline.contains("stdout head (lines 1-24 of 100):"),
        "mid-line truncated last line must not be labeled as complete line 25:\n{rendered_midline}"
    );
    assert!(!rendered_midline.contains("line-025-part"));

    // 2. Persisted single ultra-long line preview (512 chars of 5000, no '\n')
    let single_line_preview = "a".repeat(512);
    let single_line_outcome = serialize_success(
        NAME,
        &ExecCommandResult {
            outcome: ExecCommandOutcome::Completed {
                exit_status: Some(0),
                stdout_preview: Some(single_line_preview),
                stderr_preview: None,
                truncated: true,
                stdout_total_lines: Some(1),
                stdout_total_chars: Some(5_000),
                stderr_total_lines: None,
                stderr_total_chars: None,
                artifacts: vec![ToolArtifactRef {
                    path: "tool-artifacts/exec-command-stdout-single.log".into(),
                }],
                stdout_artifact: Some(0),
                stderr_artifact: None,
            },
            command_diagnostics: None,
            summary_text: Some("command exited with status 0".into()),
        },
    )
    .unwrap();
    let rendered_single =
        render_tool_result_for_model_with_context(&single_line_outcome, &ctx).unwrap();
    assert!(
        rendered_single.contains("stdout head (line 1 of 1, partial line chars 0..512 of 5000):"),
        "persisted ultra-long single line must annotate partial line chars:\n{rendered_single}"
    );

    // 3. Legacy persisted row without total_lines / total_chars must report unknown totals
    let legacy_outcome = serialize_success(
        NAME,
        &ExecCommandResult {
            outcome: ExecCommandOutcome::Completed {
                exit_status: Some(0),
                stdout_preview: Some("first line\nsecond line\npartial".into()),
                stderr_preview: None,
                truncated: true,
                stdout_total_lines: None,
                stdout_total_chars: None,
                stderr_total_lines: None,
                stderr_total_chars: None,
                artifacts: Vec::new(),
                stdout_artifact: None,
                stderr_artifact: None,
            },
            command_diagnostics: None,
            summary_text: Some("command exited with status 0".into()),
        },
    )
    .unwrap();
    let rendered_legacy = render_tool_result_for_model_with_context(&legacy_outcome, &ctx).unwrap();
    assert!(
        rendered_legacy.contains("stdout: truncated preview (totals unknown)"),
        "legacy row without totals must not report preview size as total:\n{rendered_legacy}"
    );
    assert!(
        rendered_legacy.contains("stdout head (lines 1-2 of unknown):"),
        "legacy row header must report unknown total lines:\n{rendered_legacy}"
    );

    // 4. Tiny/zero stream budget must omit empty 0..0 partial blocks
    let full_stdout = (1..=100)
        .map(|i| format!("line-{i:03}: payload"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut full_outcome = serialize_success(
        NAME,
        &ExecCommandResult {
            outcome: ExecCommandOutcome::Completed {
                exit_status: Some(0),
                stdout_preview: Some(full_stdout.chars().take(512).collect()),
                stderr_preview: None,
                truncated: true,
                stdout_total_lines: Some(100),
                stdout_total_chars: Some(full_stdout.chars().count()),
                stderr_total_lines: None,
                stderr_total_chars: None,
                artifacts: vec![ToolArtifactRef {
                    path: "tool-artifacts/exec-command-stdout-tiny.log".into(),
                }],
                stdout_artifact: Some(0),
                stderr_artifact: None,
            },
            command_diagnostics: None,
            summary_text: Some("command exited with status 0".into()),
        },
    )
    .unwrap();
    full_outcome.model_render_payload =
        Some(ModelRenderPayload::ExecCommand(ExecCommandStreamCapture {
            stdout: Some(full_stdout.clone()),
            stderr: None,
            // Forces tiny stream budget (head_budget=0, tail_budget=1) while allowing the
            // overall receipt headers and Artifacts section to fit in outer context budget.
            requested_max_output_tokens: Some(1),
        }));
    let tiny_stream_ctx = ToolModelRenderContext {
        tool_execution_id: "exec-tiny",
        tool_output_budget_estimated_tokens: 200,
    };
    let rendered_tiny =
        render_tool_result_for_model_with_context(&full_outcome, &tiny_stream_ctx).unwrap();
    assert!(
        !rendered_tiny.contains("partial line chars 0..0"),
        "tiny stream budget must omit empty 0..0 blocks:\n{rendered_tiny}"
    );
    assert!(rendered_tiny.contains("Artifacts:"));

    // Direct ExecCommand renderer with zero available stream budget also omits 0..0 blocks.
    let zero_ctx = ToolModelRenderContext {
        tool_execution_id: "exec-zero",
        tool_output_budget_estimated_tokens: 1,
    };
    let rendered_zero = holon_tools::builtins::exec_command::render_for_model_with_context(
        &full_outcome,
        Some(&zero_ctx),
    )
    .unwrap();
    assert!(
        !rendered_zero.contains("partial line chars 0..0"),
        "zero stream budget must omit empty 0..0 blocks:\n{rendered_zero}"
    );
    assert!(rendered_zero.contains("Output truncated (stdout: 100 lines,"));
    assert!(rendered_zero.contains("Artifacts:"));
}
