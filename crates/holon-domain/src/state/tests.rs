use super::*;
use chrono::{Duration, TimeZone};

fn failure(daemon_pid: Option<u32>, occurred_at: DateTime<Utc>) -> RuntimeFailureSummary {
    RuntimeFailureSummary {
        occurred_at,
        summary: "provider dispatch failed".into(),
        phase: RuntimeFailurePhase::RuntimeTurn,
        detail_hint: None,
        failure_artifact: None,
        daemon_pid,
    }
}

fn started_at() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 1, 10, 0, 0).unwrap()
}

#[test]
fn is_from_previous_daemon_run_classifies_pid_and_timestamp_cases() {
    let start = started_at();
    for (case, daemon_pid, occurred_at, current_pid, current_started_at, expected) in [
        (
            "current_generation_pid",
            Some(4242),
            start + Duration::seconds(30),
            Some(4242),
            Some(start),
            false,
        ),
        (
            "other_daemon_pid",
            Some(1111),
            start - Duration::seconds(30),
            Some(4242),
            Some(start),
            true,
        ),
        (
            "legacy_without_pid_before_start",
            None,
            start - Duration::seconds(1),
            Some(4242),
            Some(start),
            true,
        ),
        (
            "legacy_without_pid_after_start",
            None,
            start + Duration::seconds(1),
            Some(4242),
            Some(start),
            false,
        ),
        (
            "no_daemon_running",
            Some(4242),
            start + Duration::seconds(30),
            None,
            None,
            true,
        ),
    ] {
        let summary = failure(daemon_pid, occurred_at);
        assert_eq!(
            summary.is_from_previous_daemon_run(current_pid, current_started_at),
            expected,
            "case={case}"
        );
    }
}

#[test]
fn legacy_failure_json_without_daemon_pid_still_deserializes() {
    let raw = r#"{"occurred_at":"2026-11-30T09:00:00Z","summary":"daemon failed to start","phase":"startup"}"#;
    let summary: RuntimeFailureSummary = serde_json::from_str(raw).unwrap();
    assert_eq!(summary.daemon_pid, None);
    assert_eq!(summary.phase, RuntimeFailurePhase::Startup);
}
