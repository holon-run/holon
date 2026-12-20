use super::*;

#[test]
fn quarantine_text_shows_detail_code_only_when_present() {
    let data = serde_json::json!({
        "status": "ok",
        "summary": {
            "current": {
                "omitted_entries": 0,
                "entries": [
                    {
                        "agent_id": "with-detail",
                        "stage": "storage_constructor",
                        "reason": "bootstrap_state_inconsistent",
                        "detail_code": "input_evidence_reference_missing"
                    },
                    {
                        "agent_id": "without-detail",
                        "stage": "startup_recovery",
                        "reason": "startup_recovery_timeout"
                    }
                ]
            }
        }
    });

    assert_eq!(
            human_detail_lines("daemon.quarantine", &data),
            [
                "status: ok",
                "omitted_entries: 0",
                "  with-detail: storage_constructor / bootstrap_state_inconsistent (detail_code: input_evidence_reference_missing)",
                "  without-detail: startup_recovery / startup_recovery_timeout",
            ]
        );
}

#[test]
fn envelope_serializes_contract_fields() {
    let envelope = DaemonEnvelope::ok("daemon.status", serde_json::json!({"state": "running"}));
    let value = serde_json::to_value(&envelope).unwrap();
    assert_eq!(value["schema_version"], 1);
    assert_eq!(value["command"], "daemon.status");
    assert_eq!(value["status"], "ok");
    assert_eq!(value["data"]["state"], "running");
    assert!(value["error"].is_null());
    assert_eq!(envelope.exit_code(), exit_codes::OK);
}

#[test]
fn blocked_error_uses_blocked_exit_code() {
    let envelope = DaemonEnvelope::blocked(
        "daemon.status",
        DaemonError::new(
            DaemonErrorKind::DaemonUnavailable,
            "daemon_not_running",
            "the daemon is not running",
            true,
        ),
    );
    assert_eq!(envelope.exit_code(), exit_codes::BLOCKED);
    assert!(envelope.data.is_none());
}

#[test]
fn domain_failure_uses_domain_exit_code() {
    let envelope = DaemonEnvelope {
        schema_version: SCHEMA_VERSION,
        command: "daemon.status".to_string(),
        status: DaemonStatus::Failed,
        data: None,
        error: Some(DaemonError::new(
            DaemonErrorKind::Domain,
            "invalid_legacy_daemon_metadata",
            "invalid",
            false,
        )),
    };
    assert_eq!(envelope.exit_code(), exit_codes::DOMAIN_FAILURE);
}

#[test]
fn known_error_codes_map_unknown_errors_to_internal() {
    let error = anyhow::anyhow!("totally unexpected failure");
    let classified = classify_error(&error);
    assert_eq!(classified.status, DaemonStatus::Failed);
    assert_eq!(classified.error.kind, DaemonErrorKind::Internal);
    assert_eq!(classified.error.code, "daemon_internal_error");
}

#[test]
fn classification_ignores_context_chains() {
    let error = anyhow::anyhow!("runtime is already running").context("failed to start");
    // `Display` shows only the outermost message, so the pinned prefix table
    // matches the outer context, not the inner cause.
    let classified = classify_error(&error);
    assert_eq!(classified.error.code, "daemon_internal_error");
}

#[test]
fn typed_runtime_db_busy_is_classified_as_retryable_storage() {
    let error: anyhow::Error = anyhow::Error::new(
        holon_runtime::runtime_db::RuntimeDbRetryableError::new(
            "pre-server storage preparation",
            std::path::Path::new("runtime.sqlite"),
            "database is locked: Error code 517",
        ),
    )
    .context(
        "pre-server runtime preparation failed; fix the reported storage domain error and retry",
    );

    let classified = classify_error(&error);
    assert_eq!(classified.status, DaemonStatus::Failed);
    assert_eq!(classified.error.kind, DaemonErrorKind::Storage);
    assert_eq!(classified.error.code, "runtime_db_busy");
    assert!(classified.error.retryable);
    assert_eq!(
        DaemonEnvelope::from_anyhow("daemon.restart", &error).exit_code(),
        exit_codes::DOMAIN_FAILURE
    );
}

#[test]
fn sanitize_collapses_newlines_and_bounds_length() {
    let long = format!("line one\nline two {}", "x".repeat(MAX_MESSAGE_CHARS * 2));
    let sanitized = sanitize_message(&long);
    assert!(!sanitized.contains('\n'));
    assert_eq!(sanitized.chars().count(), MAX_MESSAGE_CHARS);
    assert!(sanitized.ends_with('…'));
}

#[test]
fn sanitize_redacts_url_credentials_and_query() {
    let sanitized = sanitize_message(
        "connect failed for https://user:pass@example.test:8443/path?token=abc123#frag",
    );
    assert!(!sanitized.contains("user:pass"), "{sanitized}");
    assert!(!sanitized.contains("abc123"), "{sanitized}");
    assert!(sanitized.contains("example.test:8443/path"), "{sanitized}");
}

#[test]
fn sanitize_redacts_sensitive_flag_values() {
    let sanitized =
        sanitize_message("invalid value 'sekret' for '--token <TOKEN>' and --password=hunter2");
    assert!(!sanitized.contains("sekret"), "{sanitized}");
    assert!(!sanitized.contains("hunter2"), "{sanitized}");
    assert!(sanitized.contains("--token"), "{sanitized}");
}

#[test]
fn sanitize_redacts_bearer_tokens() {
    let sanitized = sanitize_message("authorization: Bearer abc.def.ghi was rejected");
    assert!(!sanitized.contains("abc.def.ghi"), "{sanitized}");
}

#[test]
fn probe_recovers_daemon_json_invocation() {
    let invocation = probe_daemon_invocation(["holon", "daemon", "--json", "status"]).unwrap();
    assert_eq!(invocation.command_path, "daemon.status");
    assert!(invocation.json_mode);

    let invocation = probe_daemon_invocation(["holon", "daemon", "--json"]).unwrap();
    assert_eq!(invocation.command_path, "daemon");
    assert!(invocation.json_mode);

    let invocation = probe_daemon_invocation(["holon", "daemon", "logs", "--json"]).unwrap();
    assert_eq!(invocation.command_path, "daemon.logs");
    assert!(invocation.json_mode);

    assert_eq!(probe_daemon_invocation(["holon", "status"]), None);
    assert_eq!(probe_daemon_invocation(["holon", "prompt", "daemon"]), None);
}

#[test]
fn human_renderer_starts_with_status_line() {
    let envelope = DaemonEnvelope::ok(
        "daemon.status",
        serde_json::json!({"state": "running", "healthy": true, "pid": 42}),
    );
    let mut rendered = Vec::new();
    write_human(&envelope, &mut rendered).unwrap();
    let text = String::from_utf8(rendered).unwrap();
    assert_eq!(
        text.lines().next().unwrap(),
        "status: ok",
        "unexpected human output: {text}"
    );
    assert!(text.contains("state: running"), "{text}");
    assert!(text.contains("pid: 42"), "{text}");
}

#[test]
fn human_renderer_reports_error_and_next_action() {
    let envelope = DaemonEnvelope::blocked(
        "daemon.status",
        DaemonError::new(
            DaemonErrorKind::DaemonUnavailable,
            "daemon_not_running",
            "the daemon is not running",
            true,
        ),
    );
    let mut rendered = Vec::new();
    write_human(&envelope, &mut rendered).unwrap();
    let text = String::from_utf8(rendered).unwrap();
    assert_eq!(text.lines().next().unwrap(), "status: blocked");
    assert!(text.contains("code: daemon_not_running"), "{text}");
    assert!(text.contains("next: "), "{text}");
}

#[test]
fn human_renderer_marks_a_previous_run_failure() {
    let failure = serde_json::json!({
        "occurred_at": "2026-11-30T09:00:00Z",
        "summary": "daemon failed to start",
        "phase": "startup"
    });
    let envelope = DaemonEnvelope::ok(
        "daemon.status",
        serde_json::json!({
            "state": "running",
            "healthy": true,
            "pid": 42,
            "last_failure": failure,
            "last_failure_from_previous_run": true
        }),
    );
    let mut rendered = Vec::new();
    write_human(&envelope, &mut rendered).unwrap();
    let text = String::from_utf8(rendered).unwrap();
    assert!(
        text.contains("last_failure: daemon failed to start"),
        "{text}"
    );
    assert!(text.contains("(previous run)"), "{text}");

    // A failure produced by this daemon generation carries no marker.
    let envelope = DaemonEnvelope::ok(
        "daemon.status",
        serde_json::json!({
            "state": "running",
            "healthy": true,
            "pid": 42,
            "last_failure": failure,
            "last_failure_from_previous_run": false
        }),
    );
    let mut rendered = Vec::new();
    write_human(&envelope, &mut rendered).unwrap();
    let text = String::from_utf8(rendered).unwrap();
    assert!(
        text.contains("last_failure: daemon failed to start"),
        "{text}"
    );
    assert!(!text.contains("(previous run)"), "{text}");
}
