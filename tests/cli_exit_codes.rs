//! CLI exit-code contract tests.
//!
//! These tests exercise the compiled binary because the contract includes
//! clap's process exits, stdout/stderr routing, and anyhow's top-level error
//! rendering.

use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::PathBuf,
    process::{Command, Output},
    thread,
    time::{Duration, Instant},
};

fn holon_bin() -> PathBuf {
    std::env::var_os("CARGO_BIN_EXE_holon")
        .map(PathBuf::from)
        .or_else(|| option_env!("CARGO_BIN_EXE_holon").map(PathBuf::from))
        .expect("CARGO_BIN_EXE_holon should be set for integration tests")
}

fn write_json_response(stream: &mut TcpStream, body: &str) {
    write!(
        stream,
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
        body.len(),
        body
    )
    .expect("write mock response");
}

#[test]
fn skills_list_prints_root_level_catalog_only_diagnostic() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock control plane");
    let addr = listener.local_addr().expect("mock control plane address");
    let expected = serde_json::json!({
        "ok": true,
        "agent_id": "worker",
        "skills": [],
        "catalog_only_roots": [{"path": "skills/", "reason": "distribution_library"}]
    });
    let body = expected.to_string();
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept list request");
        let request = read_http_request(&mut stream);
        assert!(request.starts_with("GET /api/agents/worker/skills "));
        write_json_response(&mut stream, &body);
    });

    let (mut command, _home) = isolated_holon_command();
    let output = command
        .env("HOLON_HTTP_ADDR", addr.to_string())
        .args(["skills", "list", "--agent", "worker"])
        .output()
        .expect("run holon");
    handle.join().expect("mock control plane thread");
    let (stdout, stderr) = output_text(&output);
    assert_eq!(output.status.code(), Some(0), "stderr:\n{stderr}");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&stdout).unwrap(),
        expected
    );
}

#[test]
fn skills_update_waits_for_job_and_prints_result() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock control plane");
    let addr = listener.local_addr().expect("mock control plane address");
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept update request");
        let request = read_http_request(&mut stream);
        assert!(request.starts_with("POST /api/skills/catalog/update "));
        let body = r#"{"ok":true,"job":{"id":"job_test","status":"queued"}}"#;
        write_json_response(&mut stream, body);

        let (mut stream, _) = listener.accept().expect("accept job request");
        let request = read_http_request(&mut stream);
        assert!(request.starts_with("GET /api/jobs/job_test "));
        let body = r#"{"ok":true,"job":{"id":"job_test","status":"completed","result":{"statuses":[{"name":"demo","status":"updated"}]}}}"#;
        write_json_response(&mut stream, body);
    });

    let (mut command, _home) = isolated_holon_command();
    let output = command
        .env("HOLON_HTTP_ADDR", addr.to_string())
        .args(["skills", "update"])
        .output()
        .expect("run holon");
    handle.join().expect("mock control plane thread");

    let expected = serde_json::json!({
        "statuses": [{"name": "demo", "status": "updated"}]
    });
    let (stdout, stderr) = output_text(&output);
    assert_eq!(output.status.code(), Some(0), "stderr:\n{stderr}");
    assert!(stderr.is_empty(), "stderr should stay empty: {stderr}");
    assert_eq!(
        stdout,
        format!("{}\n", serde_json::to_string_pretty(&expected).unwrap())
    );
}

#[test]
fn control_plane_post_commands_pretty_print_json_stdout() {
    let cases: &[(&[&str], &str)] = &[
        (
            &["task", "run", "summary", "--cmd", "echo hi"],
            "/api/control/agents/main/tasks",
        ),
        (
            &["agent", "create", "worker"],
            "/api/control/agents/worker/create",
        ),
        (
            &["agent", "abort"],
            "/api/control/agents/main/current-run/abort",
        ),
        (
            &["agent", "timezone", "set", "Asia/Shanghai"],
            "/api/control/agents/main/timezone",
        ),
        (
            &["agent", "timezone", "clear", "worker"],
            "/api/control/agents/worker/timezone/clear",
        ),
        (
            &["skills", "install", "demo"],
            "/api/control/agents/main/skills/install",
        ),
        (
            &["skills", "uninstall", "demo"],
            "/api/control/agents/main/skills/uninstall",
        ),
        (&["skills", "catalog"], "/api/skills/catalog"),
        (
            &[
                "skills",
                "add",
                "holon-run/holon",
                "--remote",
                "--skill",
                "ghx",
            ],
            "/api/skills/catalog/add",
        ),
        (&["skills", "remove", "ghx"], "/api/skills/catalog/remove"),
        (&["skills", "refresh"], "/api/skills/catalog/refresh"),
        (&["skills", "reconcile"], "/api/skills/catalog/reconcile"),
        (&["skills", "check"], "/api/skills/catalog/check"),
        (
            &["skills", "enable", "ghx"],
            "/api/control/agents/main/skills/enable",
        ),
        (
            &["skills", "disable", "ghx"],
            "/api/control/agents/main/skills/disable",
        ),
    ];

    for (args, expected_path) in cases {
        let (output, actual_path, _) = run_with_mock_control_plane(args);
        assert_eq!(actual_path, *expected_path, "args: {args:?}");
        assert_pretty_json_stdout(output, expected_path);
    }
}

#[test]
fn timezone_commands_reject_incomplete_context_before_control_requests() {
    let cases: &[&[&str]] = &[
        &["agent", "timezone", "get"],
        &["agent", "timezone", "set", "Asia/Shanghai", "other-agent"],
        &["agent", "timezone", "clear", "other-agent"],
    ];
    for args in cases {
        for (key, value, expected) in [
            (
                "HOLON_CALLER_SOURCE_TASK_ID",
                "task-test",
                "invalid control caller context",
            ),
            (
                "HOLON_CALLER_AGENT_ID",
                "agent-test",
                "missing HOLON_CALLER_AUTHORITY_CLASS",
            ),
        ] {
            let (mut command, _home) = isolated_holon_command();
            command.env(key, value);
            let output = command.args(*args).output().expect("run isolated holon");
            let (stdout, stderr) = output_text(&output);
            assert_eq!(output.status.code(), Some(1), "args: {args:?}, {stderr}");
            assert!(stdout.is_empty(), "args: {args:?}, {stdout}");
            assert!(stderr.contains(expected), "args: {args:?}, {stderr}");
        }
    }
}

#[test]
fn timer_commands_use_lifecycle_routes_and_pretty_print_records() {
    let cases: &[(&[&str], &str, &str)] = &[
        (
            &["timer", "--after-ms", "1"],
            "/api/control/agents/main/timers",
            "POST",
        ),
        (
            &["timer", "create", "--after-ms", "1"],
            "/api/control/agents/main/timers",
            "POST",
        ),
        (
            &["timer", "cancel", "timer-1"],
            "/api/control/agents/main/timers/timer-1/cancel",
            "POST",
        ),
        (
            &["timer", "list"],
            "/api/agents/main/timers?limit=50",
            "GET",
        ),
    ];

    for (args, expected_path, expected_method) in cases {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock control plane");
        let addr = listener.local_addr().expect("mock control plane address");
        let expected_path = expected_path.to_string();
        let expected_method = expected_method.to_string();
        let list = expected_method == "GET";
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept timer request");
            let request = read_http_request(&mut stream);
            assert!(
                request.starts_with(&format!("{expected_method} {expected_path} ")),
                "unexpected request: {request}"
            );
            let timer = serde_json::json!({
                "id": "timer-1",
                "agent_id": "main",
                "created_at": "2026-08-25T00:00:00Z",
                "duration_ms": 1,
                "interval_ms": null,
                "repeat": false,
                "status": "active",
                "summary": null,
                "next_fire_at": "2026-08-25T00:00:00.001Z",
                "last_fired_at": null,
                "fire_count": 0
            });
            let body = if list {
                serde_json::to_string(&vec![timer]).unwrap()
            } else {
                serde_json::to_string(&timer).unwrap()
            };
            write_json_response(&mut stream, &body);
        });

        let (mut command, _home) = isolated_holon_command();
        let output = command
            .env("HOLON_HTTP_ADDR", addr.to_string())
            .args(*args)
            .output()
            .expect("run holon");
        handle.join().expect("mock timer control plane thread");

        let (stdout, stderr) = output_text(&output);
        assert_eq!(output.status.code(), Some(0), "stderr:\n{stderr}");
        assert!(stderr.is_empty(), "stderr should stay empty: {stderr}");
        assert!(
            stdout.contains("\"id\": \"timer-1\""),
            "stdout should contain timer record: {stdout}"
        );
    }
}

fn isolated_holon_command() -> (Command, tempfile::TempDir) {
    let home = tempfile::tempdir().expect("create isolated HOLON_HOME");
    let mut command = Command::new(holon_bin());
    command
        .env("HOLON_HOME", home.path())
        .env("HOLON_AGENT_ID", "main")
        .env("HOLON_MODEL", "openai/gpt-5.4")
        .env(
            "HOLON_SOCKET_PATH",
            home.path().join("run").join("missing.sock"),
        )
        .env_remove("HOLON_CALLER_AGENT_ID")
        .env_remove("HOLON_CALLER_SOURCE_TASK_ID")
        .env_remove("HOLON_CALLER_SOURCE_TURN_ID")
        .env_remove("HOLON_CALLER_SOURCE_WORK_ITEM_ID")
        .env_remove("HOLON_CALLER_SOURCE_ACTIVATION_ID")
        .env_remove("HOLON_CALLER_AUTHORITY_CLASS")
        .env_remove("HOLON_CONTROL_TOKEN")
        .env_remove("HOLON_CONTROL_AUTH_MODE")
        .env_remove("RUST_LOG");
    (command, home)
}

fn output_text(output: &Output) -> (String, String) {
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

#[test]
fn models_dev_refresh_retains_only_matching_capacity_reviews() {
    use holon::model_catalog::models_dev::{
        coverage::{
            endpoint_associations, generate_coverage, CoverageBaseline, LimitStatus, ReviewedRoute,
            UnknownReview,
        },
        parse_snapshot,
    };

    let report = generate_coverage(
        &parse_snapshot("{}").unwrap(),
        &holon::model_catalog::legacy_builtin_catalog().unwrap(),
        &endpoint_associations().unwrap(),
    )
    .unwrap();
    let row = report
        .routes
        .iter()
        .find(|row| {
            row.effective.context_window_tokens.is_none()
                && row.effective.max_output_tokens_upper_limit.is_none()
        })
        .expect("catalog contains a route with unknown capacities");

    for stale in [false, true] {
        let (mut command, home) = isolated_holon_command();
        let output_dir = home.path().join("models-dev");
        std::fs::create_dir(&output_dir).unwrap();
        let mut reviewed = ReviewedRoute {
            route_ref: row.route_ref.clone(),
            facts: row.effective.clone(),
            inputs: row.reviewed_inputs(),
            context_status: LimitStatus::Dynamic,
            output_status: LimitStatus::NotApplicable,
            review: Some(UnknownReview {
                owner: "catalog-maintainer".into(),
                reviewed_at: "2026-10-25".into(),
                reason: "CLI fixture: reviewed dynamic selector.".into(),
                recheck: "When the selector changes.".into(),
                evidence: vec!["fixture:exact-endpoint".into()],
            }),
        };
        if stale {
            reviewed.facts.prompt_budget_estimated_tokens += 1;
        }
        let review_path = output_dir.join("metadata-review.json");
        let review_json = serde_json::to_string(&CoverageBaseline {
            schema_version: 1,
            routes: vec![reviewed],
        })
        .unwrap();
        std::fs::write(&review_path, &review_json).unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/api.json", listener.local_addr().unwrap());
        listener.set_nonblocking(true).unwrap();
        let server = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(30);
            loop {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream
                            .set_nonblocking(false)
                            .expect("configure mock stream blocking mode");
                        stream
                            .set_read_timeout(Some(Duration::from_secs(10)))
                            .unwrap();
                        assert!(read_http_request(&mut stream).starts_with("GET /api.json "));
                        write_json_response(&mut stream, "{}");
                        break;
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(
                            Instant::now() < deadline,
                            "refresh never fetched its fixture"
                        );
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(err) => panic!("accept refresh fixture: {err}"),
                }
            }
        });
        command
            .args(["models-dev", "refresh", "--url", &url, "--output-dir"])
            .arg(&output_dir);
        let supplement = home.path().join("reviewed-supplement.json");
        command.arg("--supplement-path").arg(&supplement);
        let output = command.output().unwrap();
        server.join().unwrap_or_else(|_| {
            let stderr = String::from_utf8_lossy(&output.stderr);
            panic!("models-dev refresh mock failed: {stderr}");
        });
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(supplement.is_file());
        assert!(
            !output_dir.join("supplemental_catalog.json").exists(),
            "refresh must not write a supplement copy into --output-dir"
        );
        {
            let (mut validate, _home) = isolated_holon_command();
            let validation = validate
                .args(["models-dev", "validate", "--input-dir"])
                .arg(&output_dir)
                .arg("--supplement-path")
                .arg(&supplement)
                .output()
                .unwrap();
            assert!(
                validation.status.success(),
                "{}",
                String::from_utf8_lossy(&validation.stderr)
            );
            assert!(String::from_utf8_lossy(&validation.stdout).contains("Supplement valid"));
        }
        let summary = std::fs::read_to_string(output_dir.join("refresh-summary.md")).unwrap();
        let retained =
            summary.contains("Dynamic | NotApplicable | CLI fixture: reviewed dynamic selector.");
        assert_eq!(retained, !stale);
        assert_eq!(std::fs::read_to_string(review_path).unwrap(), review_json);
    }
}

#[test]
fn models_dev_refresh_fails_closed_without_supplement_target() {
    let (mut command, home) = isolated_holon_command();
    let output_dir = home.path().join("models-dev");
    std::fs::create_dir(&output_dir).unwrap();
    // Run from an isolated cwd so the canonical repo-relative supplement is
    // unavailable and refresh must fail closed instead of deriving a target.
    command.current_dir(home.path()).args([
        "models-dev",
        "refresh",
        "--url",
        "http://127.0.0.1:1/api.json",
        "--output-dir",
    ]);
    command.arg(&output_dir);
    let output = command.output().unwrap();
    let (stdout, stderr) = output_text(&output);
    assert_ne!(output.status.code(), Some(0), "stdout:\n{stdout}");
    assert!(
        stderr.contains("canonical supplement catalog not found"),
        "stderr should name the canonical path: {stderr}"
    );
    assert!(
        stderr.contains("--supplement-path"),
        "stderr should suggest an explicit supplement path: {stderr}"
    );
    assert!(
        !output_dir.join("supplemental_catalog.json").exists(),
        "refresh must not write a supplement copy into --output-dir"
    );
}

#[test]
fn events_tail_resolves_caller_and_operator_targets() {
    for (caller, explicit, default, expected) in [
        (
            Some("caller"),
            None,
            Some("operator-default"),
            Some("caller"),
        ),
        (Some("caller"), Some("caller"), None, Some("caller")),
        (Some("caller"), Some("other"), None, Some("other")),
        (
            None,
            None,
            Some("operator-default"),
            Some("operator-default"),
        ),
        (None, None, None, None),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind target lookup server");
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let server = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(30);
            let mut paths = Vec::new();
            loop {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream
                            .set_nonblocking(false)
                            .expect("configure mock stream blocking mode");
                        stream
                            .set_read_timeout(Some(Duration::from_secs(2)))
                            .unwrap();
                        let request = read_http_request(&mut stream);
                        let path = request
                            .lines()
                            .next()
                            .unwrap()
                            .split_whitespace()
                            .nth(1)
                            .unwrap()
                            .to_owned();
                        let body = if path == "/api" {
                            serde_json::json!({"default_agent": default})
                        } else if path.starts_with("/api/agents/") {
                            serde_json::json!({
                                "events": [], "event_log_epoch": "test", "contract_version": 1,
                                "oldest_seq": null, "newest_seq": null, "cursor_seq": null,
                                "has_older": false, "has_newer": false, "order": "desc", "limit": 1
                            })
                        } else {
                            let body = r#"{"error":"not found"}"#;
                            write!(stream, "HTTP/1.1 404 Not Found\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len()).unwrap();
                            paths.push(path);
                            continue;
                        };
                        write_json_response(&mut stream, &body.to_string());
                        paths.push(path);
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        if done_rx.try_recv().is_ok() {
                            break;
                        }
                        assert!(Instant::now() < deadline, "CLI target lookup timed out");
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(error) => panic!("accept target lookup request: {error}"),
                }
            }
            paths
        });
        let (mut command, _home) = isolated_holon_command();
        command
            .env("HOLON_HTTP_ADDR", addr.to_string())
            .args(["events", "tail", "--limit", "1"]);
        if let Some(caller) = caller {
            // Synthetic child-process context; never mutate the test runner's context.
            command
                .env("HOLON_CALLER_AGENT_ID", caller)
                .env("HOLON_CALLER_SOURCE_TASK_ID", "test-task")
                .env("HOLON_CALLER_SOURCE_TURN_ID", "test-turn")
                .env("HOLON_CALLER_AUTHORITY_CLASS", "external_evidence");
        }
        if let Some(explicit) = explicit {
            command.args(["--agent", explicit]);
        }
        let output = command.output().expect("run events tail CLI");
        let _ = done_tx.send(());
        let (stdout, stderr) = output_text(&output);
        let paths = server
            .join()
            .unwrap_or_else(|_| panic!("events tail mock failed: {stderr}"));
        let mut expected_paths = Vec::new();
        if caller.is_none() && explicit.is_none() {
            expected_paths.push("/api".to_owned());
        }
        if let Some(target) = expected {
            expected_paths.push(format!("/api/agents/{target}/events?limit=1&order=desc"));
            assert_eq!(
                output.status.code(),
                Some(0),
                "stderr: {stderr}; paths: {paths:?}"
            );
            let page: serde_json::Value = serde_json::from_str(&stdout).unwrap();
            assert_eq!(page["events"], serde_json::json!([]));
        } else {
            assert_eq!(output.status.code(), Some(1), "stderr: {stderr}");
            assert!(stdout.is_empty());
            assert!(stderr.contains("no default agent configured"), "{stderr}");
        }
        assert_eq!(
            paths, expected_paths,
            "caller={caller:?}, explicit={explicit:?}"
        );
    }
}

#[test]
fn events_tail_rejects_malformed_context_even_with_explicit_target() {
    for explicit in [false, true] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let (mut command, _home) = isolated_holon_command();
        command
            .env(
                "HOLON_HTTP_ADDR",
                listener.local_addr().unwrap().to_string(),
            )
            .env("HOLON_CALLER_SOURCE_TASK_ID", "test-task")
            .args(["events", "tail", "--limit", "1"]);
        if explicit {
            command.args(["--agent", "other"]);
        }
        let output = command.output().expect("run malformed-context events CLI");
        let (stdout, stderr) = output_text(&output);
        assert_eq!(output.status.code(), Some(1), "{stderr}");
        assert!(stdout.is_empty());
        assert!(
            stderr.contains("HOLON_CALLER_AGENT_ID is required"),
            "{stderr}"
        );
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
}

#[test]
fn agent_create_sends_acp_driver_and_model_to_control_plane() {
    let (output, path, request) = run_with_mock_control_plane(&[
        "agent",
        "create",
        "worker",
        "--template",
        "worker-template",
        "--driver",
        "acp",
        "--harness-profile",
        "coding",
        "--acp-role",
        "Review changes",
        "--acp-model",
        "fast",
    ]);
    assert_eq!(path, "/api/control/agents/worker/create");
    assert_pretty_json_stdout(output, &path);
    assert!(request.starts_with("POST "));
    let (_, body) = request.split_once("\r\n\r\n").unwrap();
    let body: serde_json::Value = serde_json::from_str(body).unwrap();
    assert_eq!(body["authority_class"], "operator_instruction");
    assert_eq!(body["template"], "worker-template");
    assert_eq!(
        body["execution_driver"],
        serde_json::json!({
            "kind": "acp",
            "harness_profile": "coding",
            "role": "Review changes",
        })
    );
    assert_eq!(body["acp_model"], "fast");
}

fn run_with_mock_control_plane(args: &[&str]) -> (Output, String, String) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock control plane");
    let addr = listener.local_addr().expect("mock control plane address");
    let handle = thread::spawn(move || {
        listener
            .set_nonblocking(true)
            .expect("configure mock listener blocking mode");
        let deadline = Instant::now() + Duration::from_secs(30);
        let (mut stream, _) = loop {
            match listener.accept() {
                Ok(accepted) => break accepted,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(
                        Instant::now() < deadline,
                        "timed out waiting for CLI request"
                    );
                    thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("accept CLI request: {error}"),
            }
        };
        stream
            .set_nonblocking(false)
            .expect("configure mock stream blocking mode");
        let request = read_http_request(&mut stream);
        let path = request
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .unwrap_or("<missing-path>")
            .to_string();
        let body = format!(r#"{{"ok":true,"path":"{path}","nested":{{"value":1}}}}"#);
        write!(
            stream,
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
            body.len(),
            body
        )
        .expect("write mock response");
        (path, request)
    });

    let (mut command, _home) = isolated_holon_command();
    let output = command
        .env("HOLON_HTTP_ADDR", addr.to_string())
        .args(args)
        .output()
        .expect("run holon");
    let (path, request) = handle.join().expect("mock control plane thread");
    (output, path, request)
}

fn read_http_request(stream: &mut TcpStream) -> String {
    let mut bytes = Vec::new();
    let mut buffer = [0; 1024];
    loop {
        let n = stream.read(&mut buffer).expect("read CLI request");
        assert_ne!(n, 0, "request ended before headers");
        bytes.extend_from_slice(&buffer[..n]);
        if let Some(header_end) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
            let headers = String::from_utf8_lossy(&bytes[..header_end]).into_owned();
            let content_length = headers
                .lines()
                .filter_map(|line| line.split_once(':'))
                .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                .and_then(|(_, value)| value.trim().parse::<usize>().ok())
                .unwrap_or(0);
            while bytes.len().saturating_sub(header_end + 4) < content_length {
                let n = stream.read(&mut buffer).expect("read CLI request body");
                assert_ne!(n, 0, "request ended before declared body");
                bytes.extend_from_slice(&buffer[..n]);
            }
            return String::from_utf8_lossy(&bytes).into_owned();
        }
    }
}

fn assert_pretty_json_stdout(output: Output, expected_path: &str) {
    let (stdout, stderr) = output_text(&output);
    assert_eq!(output.status.code(), Some(0), "stderr:\n{stderr}");
    assert!(stderr.is_empty(), "stderr should stay empty: {stderr}");
    let expected = serde_json::to_string_pretty(&serde_json::json!({
        "ok": true,
        "path": expected_path,
        "nested": {
            "value": 1
        }
    }))
    .expect("serialize expected JSON");
    assert_eq!(stdout, format!("{expected}\n"));
}

#[test]
fn invalid_arguments_exit_with_clap_usage_code() {
    let (mut command, _home) = isolated_holon_command();
    let output = command
        .arg("--definitely-not-a-holon-flag")
        .output()
        .expect("run holon");

    let (stdout, stderr) = output_text(&output);
    assert_eq!(output.status.code(), Some(2), "stderr:\n{stderr}");
    assert!(stdout.is_empty(), "stdout should stay empty: {stdout}");
    assert!(
        stderr.contains("unexpected argument") || stderr.contains("Usage:"),
        "stderr should be a clap usage error:\n{stderr}"
    );
}

#[cfg(unix)]
#[test]
fn managed_log_guard_drains_clap_help_and_errors_without_changing_exit_codes() {
    for (argument, code, expected) in [
        ("--help", 0, "Usage:"),
        ("--definitely-not-a-holon-flag", 2, "unexpected argument"),
    ] {
        let (mut command, home) = isolated_holon_command();
        let path = home.path().join("daemon.log");
        let output = command
            .env(holon::daemon::logging::DAEMON_LOG_PATH_ENV, &path)
            .arg(argument)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(code), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        let log = std::fs::read_to_string(&path).unwrap();
        assert!(log.contains(expected), "{log}");
        assert!(!log.contains('\u{1b}'), "{log}");
    }
}

#[cfg(unix)]
#[test]
fn managed_log_initialization_failure_is_visible_on_bootstrap_stderr() {
    let (mut command, home) = isolated_holon_command();
    let output = command
        .env(
            holon::daemon::logging::DAEMON_LOG_PATH_ENV,
            home.path().join("missing/daemon.log"),
        )
        .arg("--help")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("failed to initialize bounded log"));
}

#[test]
fn unreachable_control_plane_exits_nonzero_without_machine_stdout() {
    let (mut command, _home) = isolated_holon_command();
    let output = command
        .env("HOLON_HTTP_ADDR", "127.0.0.1:9")
        .arg("agent")
        .arg("status")
        .output()
        .expect("run holon");

    let (stdout, stderr) = output_text(&output);
    assert_eq!(output.status.code(), Some(1), "stderr:\n{stderr}");
    assert!(stdout.is_empty(), "stdout should stay empty: {stdout}");
    assert!(
        stderr.contains("failed to send /agents/main/status")
            || stderr.contains("error sending request"),
        "stderr should explain the failed control-plane request:\n{stderr}"
    );
}

#[test]
fn remote_skill_errors_render_codes_and_recovery_hints_and_exit_one() {
    let cases = [
        (
            429,
            "remote_skill_rate_limited",
            "GitHub API rate limit exceeded",
            "Wait 17 seconds before retrying. For anonymous access, configure daemon-visible GITHUB_TOKEN / GH_TOKEN or authenticated gh.",
        ),
        (
            429,
            "remote_skill_rate_limited",
            "GitHub API rate limit exceeded",
            "Wait until 2026-10-06T12:00:00Z (UTC) before retrying.",
        ),
        (
            400,
            "remote_skill_not_found",
            "remote skill was not found",
            "browse the repository's skills/ directory and install one concrete skill",
        ),
    ];
    for subcommand in ["add", "install"] {
        for (status, code, error, hint) in cases {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let handle = thread::spawn(move || {
                listener.set_nonblocking(true).unwrap();
                let deadline = Instant::now() + Duration::from_secs(30);
                let mut stream = loop {
                    match listener.accept() {
                        Ok((stream, _)) => break stream,
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            assert!(Instant::now() < deadline, "missing CLI request");
                            thread::sleep(Duration::from_millis(5));
                        }
                        Err(error) => panic!("{error}"),
                    }
                };
                stream
                    .set_nonblocking(false)
                    .expect("configure mock stream blocking mode");
                stream
                    .set_read_timeout(Some(Duration::from_secs(10)))
                    .unwrap();
                let request = read_http_request(&mut stream);
                let expected = if subcommand == "add" {
                    "/api/skills/catalog/add"
                } else {
                    "/api/control/agents/main/skills/install"
                };
                assert!(
                    request.starts_with(&format!("POST {expected} ")),
                    "{request}"
                );
                let body = serde_json::json!({
                    "ok": false,
                    "error": error,
                    "code": code,
                    "hint": hint,
                    "retryable": status == 429,
                    "upstream_status": 403
                })
                .to_string();
                write!(
                    stream,
                    "HTTP/1.1 {status} Error\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            });
            let (mut command, _home) = isolated_holon_command();
            let output = command
                .env("HOLON_HTTP_ADDR", addr.to_string())
                .args([
                    "skills",
                    subcommand,
                    "owner/repo",
                    "--remote",
                    "--skill",
                    "demo",
                ])
                .output()
                .unwrap();
            let (stdout, stderr) = output_text(&output);
            handle
                .join()
                .unwrap_or_else(|_| panic!("skills {subcommand} mock failed: {stderr}"));
            assert_eq!(output.status.code(), Some(1), "{subcommand}: {stderr}");
            assert!(stdout.is_empty(), "{stdout}");
            assert!(stderr.contains(code), "{stderr}");
            assert!(stderr.contains(error), "{stderr}");
            assert!(stderr.contains(hint), "{stderr}");
            assert!(!stderr.contains("exit status 403"), "{stderr}");
        }
    }
}

#[test]
fn invalid_provider_configuration_exits_nonzero_without_machine_stdout() {
    let (mut command, _home) = isolated_holon_command();
    let output = command
        .args([
            "config",
            "providers",
            "set",
            "script-test",
            "--transport",
            "openai_responses",
            "--base-url",
            "not-a-url",
        ])
        .output()
        .expect("run holon");

    let (stdout, stderr) = output_text(&output);
    assert_eq!(output.status.code(), Some(1), "stderr:\n{stderr}");
    assert!(stdout.is_empty(), "stdout should stay empty: {stdout}");
    assert!(
        stderr.contains("providers.<id>.base_url") || stderr.contains("not-a-url"),
        "stderr should explain the invalid provider setup:\n{stderr}"
    );
}

#[test]
fn docs_command_serves_embedded_manuals_offline_and_rejects_malformed_context() {
    let (mut index_cmd, _home) = isolated_holon_command();
    let index_out = index_cmd
        .env("HOLON_HTTP_ADDR", "127.0.0.1:9")
        .args(["docs", "--json"])
        .output()
        .expect("run holon docs --json");
    let (stdout, stderr) = output_text(&index_out);
    assert_eq!(index_out.status.code(), Some(0), "stderr:\n{stderr}");
    assert!(stderr.is_empty(), "{stderr}");
    let payload: serde_json::Value = serde_json::from_str(&stdout).expect("docs json");
    let slugs = payload["topics"]
        .as_array()
        .expect("topics array")
        .iter()
        .map(|entry| entry["topic"].as_str().expect("topic slug"))
        .collect::<Vec<_>>();
    assert_eq!(
        slugs,
        vec![
            "cli",
            "skills",
            "apps",
            "agents",
            "workspace",
            "agent-home",
            "models",
        ]
    );

    let (mut topic_cmd, _home) = isolated_holon_command();
    let topic_out = topic_cmd
        .env("HOLON_HTTP_ADDR", "127.0.0.1:9")
        .args(["docs", "agents", "--output", "json"])
        .output()
        .expect("run holon docs agents --output json");
    let (stdout, stderr) = output_text(&topic_out);
    assert_eq!(topic_out.status.code(), Some(0), "stderr:\n{stderr}");
    assert!(stderr.is_empty(), "{stderr}");
    let topic_json: serde_json::Value = serde_json::from_str(&stdout).expect("topic json");
    assert_eq!(topic_json["topic"], "agents");
    assert!(topic_json["content"]
        .as_str()
        .unwrap_or_default()
        .contains("holon tail --agent <agent_id>"));

    let (mut unknown_cmd, _home) = isolated_holon_command();
    let unknown_out = unknown_cmd
        .args(["docs", "missing-topic"])
        .output()
        .expect("run holon docs missing-topic");
    let (stdout, stderr) = output_text(&unknown_out);
    assert_eq!(unknown_out.status.code(), Some(1), "stderr:\n{stderr}");
    assert!(stdout.is_empty(), "{stdout}");
    assert!(
        stderr.contains("unknown docs topic `missing-topic`")
            && stderr.contains("available topics:"),
        "{stderr}"
    );

    let (mut malformed_cmd, _home) = isolated_holon_command();
    let malformed_out = malformed_cmd
        .env("HOLON_CALLER_SOURCE_TASK_ID", "task-only")
        .args(["docs"])
        .output()
        .expect("run malformed-context holon docs");
    let (stdout, stderr) = output_text(&malformed_out);
    assert_eq!(malformed_out.status.code(), Some(1), "stderr:\n{stderr}");
    assert!(stdout.is_empty(), "{stdout}");
    assert!(
        stderr.contains("HOLON_CALLER_AGENT_ID is required"),
        "{stderr}"
    );
}

#[test]
fn skills_disable_and_uninstall_cli_surface_409_source_hint_remaining_warning_and_help() {
    // 1. `--help` documents agent-local scope for both disable and uninstall.
    for subcommand in ["disable", "uninstall"] {
        let (mut cmd, _home) = isolated_holon_command();
        let out = cmd
            .args(["skills", subcommand, "--help"])
            .output()
            .expect("run holon skills --help");
        let (stdout, stderr) = output_text(&out);
        assert_eq!(out.status.code(), Some(0), "stderr:\n{stderr}");
        assert!(
            stdout.contains("agent-local"),
            "`skills {subcommand} --help` should clarify agent-local scope:\n{stdout}"
        );
    }

    // 2. HTTP 409 `skill_not_agent_installed` exits non-zero and prints source + hint.
    for (subcommand, expected_path) in [
        ("disable", "/api/control/agents/main/skills/disable"),
        ("uninstall", "/api/control/agents/main/skills/uninstall"),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock control plane");
        let addr = listener.local_addr().expect("mock addr");
        let expected_path = expected_path.to_string();
        let body = serde_json::json!({
            "ok": false,
            "code": "skill_not_agent_installed",
            "error": "skill 'repo-svc' is not locally installed for agent 'main'; it is currently provided by workspace (/repo/.agents/skills/repo-svc/SKILL.md). No changes were made because `disable` only removes agent-local installations.",
            "hint": "Run `holon skills list --agent main` to inspect active skill sources. Because this skill comes from workspace, it cannot be disabled for only this agent; ask a project maintainer to remove it or restrict usage in this agent's AGENTS.md (note: this does not revoke service access).",
            "effective_scope": "workspace",
            "changed": false,
        })
        .to_string();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept request");
            let request = read_http_request(&mut stream);
            assert!(
                request.starts_with(&format!("POST {expected_path} ")),
                "unexpected request: {request}"
            );
            write!(
                stream,
                "HTTP/1.1 409 Conflict\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                body.len(),
                body
            )
            .expect("write 409 response");
        });

        let (mut cmd, _home) = isolated_holon_command();
        let out = cmd
            .env("HOLON_HTTP_ADDR", addr.to_string())
            .args(["skills", subcommand, "repo-svc"])
            .output()
            .expect("run holon skills disable/uninstall");
        handle.join().expect("mock thread");
        let (stdout, stderr) = output_text(&out);
        assert_eq!(out.status.code(), Some(1), "stderr:\n{stderr}");
        assert!(
            stdout.is_empty(),
            "stdout should be empty on error: {stdout}"
        );
        assert!(stderr.contains("HTTP 409"), "stderr:\n{stderr}");
        assert!(
            stderr.contains("[skill_not_agent_installed]"),
            "stderr:\n{stderr}"
        );
        assert!(stderr.contains("workspace"), "stderr:\n{stderr}");
        assert!(stderr.contains("holon skills list"), "stderr:\n{stderr}");
        assert!(stderr.contains("AGENTS.md"), "stderr:\n{stderr}");
    }

    // 3. HTTP 200 with remaining effective source prints `still_effective` and `warning` JSON.
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock control plane");
    let addr = listener.local_addr().expect("mock addr");
    let expected = serde_json::json!({
        "ok": true,
        "agent_id": "main",
        "skill_name": "shared",
        "removed_path": "/agent/skills/shared",
        "still_effective": true,
        "remaining_effective_source": {
            "scope": "workspace",
            "skill_id": "workspace:abc:shared",
            "name": "shared",
            "skill_dir": "shared",
            "path": "/repo/.agents/skills/shared/SKILL.md"
        },
        "warning": "Removed the agent-local installation of 'shared' for agent 'main', but 'shared' is still effective from workspace (/repo/.agents/skills/shared/SKILL.md) and is not completely disabled."
    });
    let body = expected.to_string();
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept request");
        let request = read_http_request(&mut stream);
        assert!(request.starts_with("POST /api/control/agents/main/skills/disable "));
        write_json_response(&mut stream, &body);
    });
    let (mut cmd, _home) = isolated_holon_command();
    let out = cmd
        .env("HOLON_HTTP_ADDR", addr.to_string())
        .args(["skills", "disable", "shared"])
        .output()
        .expect("run holon skills disable shared");
    handle.join().expect("mock thread");
    let (stdout, stderr) = output_text(&out);
    assert_eq!(out.status.code(), Some(0), "stderr:\n{stderr}");
    assert!(stderr.is_empty(), "stderr:\n{stderr}");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&stdout).unwrap(),
        expected
    );
}
