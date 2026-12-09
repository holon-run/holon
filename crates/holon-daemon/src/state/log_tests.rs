use std::{cell::Cell, future::ready, time::SystemTime};

use serde_json::{json, Value};

use super::*;
use crate::tests::{service_metadata, test_config};

fn timestamp(second: u32) -> DateTime<Utc> {
    chrono::TimeZone::with_ymd_and_hms(&Utc, 2026, 1, 1, 0, 0, second)
        .single()
        .unwrap()
}

fn live(metadata: &RuntimeServiceMetadata) -> ProbeRuntime {
    let mut payload = serde_json::to_value(metadata).unwrap();
    payload["ok"] = json!(true);
    payload["healthy"] = json!(true);
    ProbeRuntime::Running(Box::new(serde_json::from_value(payload).unwrap()))
}

fn publish(paths: &DaemonPaths, metadata: &RuntimeServiceMetadata) {
    fs::write(&paths.metadata_path, serde_json::to_vec(metadata).unwrap()).unwrap();
}

fn set_modified(path: &Path, time: DateTime<Utc>) {
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(SystemTime::from(time))
        .unwrap();
}

fn health(paths: &DaemonPaths, source: &RuntimeServiceMetadata) {
    let record = json!({
        "degraded": true,
        "dropped_bytes": 17,
        "buffered_bytes": 2,
        "discarded_history_bytes": 0,
        "last_error": null,
        "daemon_pid": source.pid,
        "daemon_started_at": source.started_at,
    });
    let path = paths.log_path.with_file_name("daemon.log.status.json");
    fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
    // A newer sidecar mtime cannot make previous-run counters current.
    set_modified(&path, timestamp(30));
}

fn assert_no_current_log(view: &DaemonLogsView, source: DaemonLogSource) {
    assert!(view.ok);
    assert_eq!(view.log_source, source);
    let json: Value = serde_json::to_value(view).unwrap();
    assert!(json.get("tail").is_none(), "{json}");
    assert!(json.get("log_health").is_none(), "{json}");
}

#[tokio::test]
async fn daemon_logs_use_confirmed_launch_target_across_runs_and_timestamps() {
    let config = test_config();
    let paths = daemon_paths(&config);
    fs::create_dir_all(&paths.run_dir).unwrap();
    fs::write(&paths.log_path, "marker\n").unwrap();
    let mut first = service_metadata(&config, 123);
    first.started_at = timestamp(10);
    first.log_target = Some(DaemonLogTarget::ManagedCanonical);
    publish(&paths, &first);
    health(&paths, &first);

    for (time, source) in [
        (timestamp(9), DaemonLogSource::Stale),
        (timestamp(10), DaemonLogSource::Managed),
        (timestamp(11), DaemonLogSource::Managed),
    ] {
        set_modified(&paths.log_path, time);
        let view = daemon_logs_with_probe(&config, 1, || ready(live(&first)))
            .await
            .unwrap();
        assert_eq!(view.log_source, source);
        if source == DaemonLogSource::Stale {
            assert!(view.tail.is_empty());
        } else {
            assert_eq!(view.tail, ["marker"]);
        }
        assert_eq!(view.log_health.unwrap().dropped_bytes, 17);
    }

    // Even the same PID and a refreshed file are not evidence of ownership.
    let second = RuntimeServiceMetadata {
        started_at: timestamp(20),
        log_target: Some(DaemonLogTarget::InheritedStdio),
        ..first.clone()
    };
    publish(&paths, &second);
    for time in [timestamp(19), timestamp(20), timestamp(21)] {
        set_modified(&paths.log_path, time);
        let view = daemon_logs_with_probe(&config, 1, || ready(live(&second)))
            .await
            .unwrap();
        assert_no_current_log(&view, DaemonLogSource::Unmanaged);
    }

    let next_managed = RuntimeServiceMetadata {
        log_target: Some(DaemonLogTarget::ManagedCanonical),
        ..second
    };
    publish(&paths, &next_managed);
    let view = daemon_logs_with_probe(&config, 1, || ready(live(&next_managed)))
        .await
        .unwrap();
    assert_eq!(view.log_source, DaemonLogSource::Managed);
    assert_eq!(view.tail, ["marker"]);
    assert!(view.log_health.is_none());
    assert!(view
        .message
        .contains("not from the current daemon instance"));

    fs::remove_file(&paths.log_path).unwrap();
    for note in ["missing", "empty"] {
        let view = daemon_logs_with_probe(&config, 1, || ready(live(&next_managed)))
            .await
            .unwrap();
        assert_eq!(view.log_source, DaemonLogSource::Managed);
        assert!(view.message.contains(note));
        assert!(view.tail.is_empty());
        fs::write(&paths.log_path, "").unwrap();
    }
}

#[tokio::test]
async fn daemon_logs_do_not_promote_legacy_missing_corrupt_or_replaced_metadata() {
    let config = test_config();
    let paths = daemon_paths(&config);
    fs::create_dir_all(&paths.run_dir).unwrap();
    fs::write(&paths.log_path, "previous run\n").unwrap();
    let mut current = service_metadata(&config, 123);
    current.started_at = timestamp(10);
    let legacy = serde_json::to_vec(&current).unwrap();
    current.log_target = Some(DaemonLogTarget::ManagedCanonical);
    set_modified(&paths.log_path, timestamp(30));
    health(&paths, &current);

    for bytes in [None, Some(legacy), Some(b"{bad metadata".to_vec())] {
        if let Some(bytes) = bytes {
            fs::write(&paths.metadata_path, bytes).unwrap();
        }
        let view = daemon_logs_with_probe(&config, 1, || ready(live(&current)))
            .await
            .unwrap();
        assert_no_current_log(&view, DaemonLogSource::Unknown);
    }

    publish(&paths, &current);
    let replacement = RuntimeServiceMetadata {
        started_at: timestamp(20),
        ..current.clone()
    };
    let probes = Cell::new(0);
    let view = daemon_logs_with_probe(&config, 1, || async {
        let call = probes.get();
        probes.set(call + 1);
        if call == 0 {
            live(&current)
        } else {
            // Metadata and readiness may not switch at exactly the same time.
            publish(&paths, &replacement);
            live(&replacement)
        }
    })
    .await
    .unwrap();
    assert_eq!(probes.get(), 2);
    assert_no_current_log(&view, DaemonLogSource::Unknown);

    // Only the confirmed-offline case may present the historical tail.
    fs::remove_file(&paths.metadata_path).unwrap();
    let history = daemon_logs_with_probe(&config, 1, || {
        ready(ProbeRuntime::Stopped {
            occupied_socket: false,
        })
    })
    .await
    .unwrap();
    assert_eq!(history.log_source, DaemonLogSource::History);
    assert_eq!(history.tail, ["previous run"]);
}

#[cfg(unix)]
#[tokio::test]
async fn logs_show_history_when_run_files_record_the_caller_pid() {
    // After a container restart the CLI may now occupy the previous daemon's PID 1.
    // Test each run file independently as well as the usual case with both files.
    let pid = std::process::id();
    for (has_metadata, has_pid_file) in [(true, false), (false, true), (true, true)] {
        let config = test_config();
        let paths = daemon_paths(&config);
        fs::create_dir_all(config.run_dir()).unwrap();
        let previous = service_metadata(&config, pid);
        if has_metadata {
            publish(&paths, &previous);
        }
        if has_pid_file {
            fs::write(&paths.pid_path, format!("{pid}\n")).unwrap();
        }
        fs::write(&paths.log_path, "older line\nprevious run\n").unwrap();
        health(&paths, &previous);

        let view = daemon_logs(&config, 1).await.unwrap();
        assert_eq!(
            view.log_source,
            DaemonLogSource::History,
            "metadata={has_metadata}, pid_file={has_pid_file}"
        );
        assert_eq!(view.tail, ["previous run"]);
        assert_eq!(view.log_health.unwrap().dropped_bytes, 17);
    }
}
