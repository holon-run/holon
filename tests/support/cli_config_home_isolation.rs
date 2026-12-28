use std::{
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    process::Output,
    sync::{Arc, Mutex},
};

use axum::{
    http::{Method, StatusCode},
    routing::any,
    Json, Router,
};
use holon::{
    client::{
        local_config::LocalConfigClient,
        wire::{RuntimeConfigSurface, RuntimeWebSearchSummary},
        ConnectionConfig,
    },
    http::RuntimeConfigReadResponse,
    onboarding::{RuntimeSetup, RuntimeSetupStatus},
    runtime_db::{RuntimeDb, RuntimeDbLock},
};
use serde_json::{json, Value};
use tokio::{net::TcpListener, task::JoinHandle};

const GET: &[&str] = &["config", "get", "model.default"];
const LIST: &[&str] = &["config", "list"];
const SET: &[&str] = &["config", "set", "model.default", "openai/gpt-4.1"];
const UNSET: &[&str] = &["config", "unset", "model.default"];
const MIGRATE: &[&str] = &["config", "migrate-model-routes"];
const FIXTURE_SECRET: &str = "fake-fixture-bearer";

struct Fixture {
    requests: Arc<Mutex<Vec<Method>>>,
    task: JoinHandle<()>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Fixture {
    fn router(
        get: (StatusCode, Value),
        write_status: StatusCode,
    ) -> (Router, Arc<Mutex<Vec<Method>>>) {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let handler_requests = requests.clone();
        let handler = move |method: Method| {
            let requests = handler_requests.clone();
            let get = get.clone();
            async move {
                requests.lock().unwrap().push(method.clone());
                if method == Method::GET {
                    (get.0, Json(get.1))
                } else {
                    (write_status, Json(json!({"error": FIXTURE_SECRET})))
                }
            }
        };
        let router = Router::new()
            .route("/api/control/runtime/config", any(handler.clone()))
            .route(
                "/api/control/runtime/config/migrate-model-routes",
                any(handler),
            );
        (router, requests)
    }

    async fn tcp(get: (StatusCode, Value), write_status: StatusCode) -> (Self, String) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let (router, requests) = Self::router(get, write_status);
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        (Self { task, requests }, addr)
    }

    #[cfg(unix)]
    fn unix(path: &Path, get: (StatusCode, Value), write_status: StatusCode) -> Self {
        let listener = tokio::net::UnixListener::bind(path).unwrap();
        let (router, requests) = Self::router(get, write_status);
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self { task, requests }
    }

    fn requests(&self) -> Vec<Method> {
        self.requests.lock().unwrap().clone()
    }
}

fn write_config(home: &Path, model: &str) -> PathBuf {
    let path = home.join("config.json");
    fs::write(&path, json!({"model": {"default": model}}).to_string()).unwrap();
    path
}

fn runtime_response(home: &Path) -> (StatusCode, Value) {
    let response = RuntimeConfigReadResponse {
        ok: true,
        config_file_path: home.join("config.json"),
        runtime_surface: RuntimeConfigSurface {
            available_acp_harness_profiles: vec![],
            default_acp_harness_profile: None,
            model_default: "openai@default/gpt-4o".into(),
            model_fallbacks: vec![],
            vision_default: None,
            image_generation_default: None,
            decision: Default::default(),
            model_catalog: vec![],
            unknown_model_fallback_configured: false,
            runtime_max_output_tokens: 1,
            default_tool_output_tokens: 1,
            max_tool_output_tokens: 1,
            command_task_output_retention_bytes: 0,
            command_task_output_quota_bytes: 0,
            command_task_min_free_disk_bytes: 0,
            command_task_min_free_disk_percent: 0,
            disable_provider_fallback: false,
            runtime_db_retention: Default::default(),
            providers: vec![],
            web_search: RuntimeWebSearchSummary {
                enabled: false,
                builtin_provider_enabled: false,
                provider: String::new(),
                mode: String::new(),
                providers: vec![],
                max_results: 0,
                max_provider_attempts: 0,
            },
            available_search_provider_kinds: vec![],
            web_search_providers: vec![],
        },
        reload: Default::default(),
        setup: RuntimeSetup {
            status: RuntimeSetupStatus::Blocked,
            default_model: None,
            provider: None,
            actions: vec![],
        },
    };
    (StatusCode::OK, serde_json::to_value(response).unwrap())
}

async fn cli(home: &Path, args: &[&str], socket: Option<&Path>, http: Option<&str>) -> Output {
    let mut command = tokio::process::Command::new(super::holon_bin());
    command
        .env_clear()
        .env("HOME", home)
        .env("HOLON_HOME", home)
        .current_dir(home)
        .args(args);
    if let Some(socket) = socket {
        command.env("HOLON_SOCKET_PATH", socket);
    }
    if let Some(http) = http {
        command.env("HOLON_HTTP_ADDR", http);
    }
    command.output().await.unwrap()
}

fn success(output: Output) -> (Value, String) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    (
        serde_json::from_slice(&output.stdout).unwrap(),
        stderr.into_owned(),
    )
}

fn failure(output: Output, reason: &str) -> String {
    assert!(!output.status.success(), "CLI unexpectedly succeeded");
    assert!(output.stdout.is_empty(), "failure emitted JSON");
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains(reason), "{stderr}");
    assert!(!stderr.contains(FIXTURE_SECRET));
    assert!(!stderr.contains("applied_via=offline_store"));
    stderr
}

#[tokio::test]
async fn explicit_home_ignores_implicit_default_even_if_reachable() {
    let home = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let outside_config = write_config(outside.path(), "openai/gpt-4o");
    let outside_before = fs::read(&outside_config).unwrap();
    for (response, would_succeed) in [
        (
            (StatusCode::UNAUTHORIZED, json!({"error": FIXTURE_SECRET})),
            false,
        ),
        (runtime_response(outside.path()), true),
    ] {
        let (fake_default, address) = Fixture::tcp(response, StatusCode::OK).await;
        // This is the same probe the CLI calls. Replace only the *resolved
        // default*, without marking it as an explicit HOLON_HTTP_ADDR.
        let config = ConnectionConfig {
            home_dir: home.path().to_path_buf(),
            default_agent_id: "main".into(),
            socket_path: home.path().join("run/holon.sock"),
            control_token: None,
            http_addr: address,
        };
        assert!(LocalConfigClient::probe(config.clone(), true, None)
            .await
            .unwrap()
            .is_none());
        assert!(fake_default.requests().is_empty());

        // Same address without an explicit home: prove the fixture is live
        // and that HOME alone does not prevent normal default discovery.
        let result = LocalConfigClient::probe(config, false, None).await;
        if would_succeed {
            let (_, response) = result.unwrap().unwrap();
            assert_eq!(response.config_file_path, outside_config);
        } else {
            assert!(result.err().unwrap().to_string().contains("HTTP 401"));
        }
        assert_eq!(fake_default.requests(), [Method::GET]);
        assert_eq!(fs::read(&outside_config).unwrap(), outside_before);
    }
}

#[tokio::test]
async fn cli_offline_commands_and_migration_stay_in_home() {
    let home = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let config = write_config(home.path(), "openai/gpt-4o");
    let outside_config = write_config(outside.path(), "openai/gpt-5.4");
    let outside_before = fs::read(&outside_config).unwrap();
    assert_eq!(
        success(cli(home.path(), GET, None, None).await).0,
        json!("openai/gpt-4o")
    );
    assert_eq!(
        success(cli(home.path(), LIST, None, None).await).0["model"]["default"],
        json!("openai/gpt-4o")
    );
    let (value, stderr) = success(cli(home.path(), SET, None, None).await);
    assert_eq!(value, json!("openai@default/gpt-4.1"));
    assert_eq!(stderr, "applied_via=offline_store\n");
    assert_eq!(success(cli(home.path(), GET, None, None).await).0, value);
    let (value, stderr) = success(cli(home.path(), UNSET, None, None).await);
    assert_eq!(value, json!({"key": "model.default", "status": "unset"}));
    assert_eq!(stderr, "applied_via=offline_store\n");

    write_config(home.path(), "openai/gpt-4o");
    let before = fs::read(&config).unwrap();
    let state = home.path().join("state");
    let db_path = state.join("runtime.sqlite");
    let db = RuntimeDb::open_for_cli(&db_path, state.join("runtime.lock")).unwrap();
    // Checkpoint fixture creation before taking the byte snapshot. The writer can
    // finish closing after RuntimeDb is dropped.
    let checkpoint = db.run_wal_checkpoint_pass().unwrap();
    assert!(!checkpoint.busy);
    drop(db);
    let db_before = fs::read(&db_path).unwrap();
    let maintenance = RuntimeDbLock::try_lock(state.join("runtime-maintenance.lock")).unwrap();
    let (report, _) = success(cli(home.path(), MIGRATE, None, None).await);
    assert_eq!(report["write"], false);
    assert_eq!(report["config_file_path"], json!(config));
    assert_eq!(report["runtime_db_path"], json!(db_path));
    failure(
        cli(
            home.path(),
            &["config", "migrate-model-routes", "--write"],
            None,
            None,
        )
        .await,
        "migration write requires holon serve to be stopped",
    );
    drop(maintenance);
    assert_eq!(fs::read(config).unwrap(), before);
    assert_eq!(fs::read(db_path).unwrap(), db_before);
    assert_eq!(fs::read(outside_config).unwrap(), outside_before);
}

#[tokio::test]
async fn selected_http_401_or_403_fails_without_reading_or_writing_offline() {
    let home = tempfile::tempdir().unwrap();
    let config = write_config(home.path(), "openai/gpt-4o");
    let before = fs::read(&config).unwrap();
    for status in [StatusCode::UNAUTHORIZED, StatusCode::FORBIDDEN] {
        let response = (
            status,
            json!({"error": format!("{FIXTURE_SECRET}: Connection refused")}),
        );
        let (http, addr) = Fixture::tcp(response, StatusCode::OK).await;
        for args in [GET, LIST, SET, UNSET] {
            let stderr = failure(
                cli(home.path(), args, None, Some(&addr)).await,
                &format!("HTTP {}", status.as_u16()),
            );
            assert!(
                stderr.contains(&format!("http endpoint={addr}")),
                "{stderr}"
            );
            assert!(
                stderr.contains(&format!("home={:?}", home.path())),
                "{stderr}"
            );
            assert_eq!(fs::read(&config).unwrap(), before);
        }
        assert_eq!(http.requests(), [Method::GET; 4]);
    }
}

#[tokio::test]
async fn explicit_http_probe_404_or_refused_is_absent_but_later_errors_are_not() {
    let home = tempfile::tempdir().unwrap();
    let (not_found, addr_404) = Fixture::tcp(
        (StatusCode::NOT_FOUND, json!({"error": "not found"})),
        StatusCode::OK,
    )
    .await;
    let refused = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let addr_refused = refused.local_addr().unwrap().to_string();
    drop(refused);
    for addr in [addr_404.as_str(), addr_refused.as_str()] {
        let (_, stderr) = success(cli(home.path(), SET, None, Some(addr)).await);
        assert!(stderr.contains("applied_via=offline_store"));
    }
    assert_eq!(not_found.requests(), [Method::GET]);

    let config = home.path().join("config.json");
    let before = fs::read(&config).unwrap();
    let (selected, addr) = Fixture::tcp(runtime_response(home.path()), StatusCode::NOT_FOUND).await;
    failure(
        cli(home.path(), UNSET, None, Some(&addr)).await,
        "update failed",
    );
    failure(
        cli(
            home.path(),
            &["config", "migrate-model-routes", "--write"],
            None,
            Some(&addr),
        )
        .await,
        "migration failed",
    );
    assert_eq!(
        selected.requests(),
        [Method::GET, Method::PATCH, Method::GET, Method::POST]
    );
    assert_eq!(fs::read(config).unwrap(), before);
}

#[cfg(unix)]
#[tokio::test]
async fn cli_socket_selection_prefers_home_or_override_before_http() {
    let home = tempfile::tempdir().unwrap();
    let run = home.path().join("run");
    fs::create_dir(&run).unwrap();
    let home_sock = run.join("holon.sock");
    let override_sock = run.join("override.sock");
    let missing_sock = run.join("missing.sock");
    let response = runtime_response(home.path());
    let derived = Fixture::unix(&home_sock, response.clone(), StatusCode::OK);
    let explicit = Fixture::unix(&override_sock, response.clone(), StatusCode::OK);
    let (tcp, addr) = Fixture::tcp(response, StatusCode::OK).await;
    write_config(home.path(), "openai/gpt-4o");

    // Both sockets are live: an explicit socket replaces the derived path.
    // A missing override makes the explicitly selected TCP address eligible.
    for (socket, http) in [
        (None, None),
        (None, Some(addr.as_str())),
        (Some(override_sock.as_path()), Some(addr.as_str())),
        (Some(missing_sock.as_path()), Some(addr.as_str())),
    ] {
        success(cli(home.path(), GET, socket, http).await);
    }
    assert_eq!(derived.requests(), [Method::GET, Method::GET]);
    assert_eq!(explicit.requests(), [Method::GET]);
    assert_eq!(tcp.requests(), [Method::GET]);

    // A selected HTTP client stays HTTP even if its socket appears later.
    let config = ConnectionConfig {
        home_dir: home.path().to_path_buf(),
        default_agent_id: "main".into(),
        socket_path: missing_sock.clone(),
        control_token: None,
        http_addr: addr.clone(),
    };
    let (pinned, _) = LocalConfigClient::probe(config, true, Some(OsStr::new(&addr)))
        .await
        .unwrap()
        .unwrap();
    let appeared = Fixture::unix(&missing_sock, runtime_response(home.path()), StatusCode::OK);
    let request = holon::http::RuntimeConfigUpdateRequest { updates: vec![] };
    // This stub doesn't implement a successful write body; its PATCH count
    // identifies the transport independently of the response decoder.
    assert!(pinned.update_runtime_config(&request).await.is_err());
    assert_eq!(tcp.requests(), [Method::GET, Method::GET, Method::PATCH]);
    assert!(appeared.requests().is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn selected_unix_404_or_refused_goes_offline_without_trying_http() {
    let home = tempfile::tempdir().unwrap();
    let socket = home.path().join("selected.sock");
    let (alternate, addr) = Fixture::tcp(runtime_response(home.path()), StatusCode::OK).await;
    let not_found = Fixture::unix(
        &socket,
        (StatusCode::NOT_FOUND, json!({"error": "not found"})),
        StatusCode::OK,
    );
    let (_, stderr) = success(cli(home.path(), SET, Some(&socket), Some(&addr)).await);
    assert!(stderr.contains("applied_via=offline_store"));
    assert_eq!(not_found.requests(), [Method::GET]);
    fs::remove_file(&socket).unwrap();
    // Leave a socket file with no listener: this is absent on first probe,
    // not grounds to switch to the other configured endpoint.
    drop(tokio::net::UnixListener::bind(&socket).unwrap());
    let (_, stderr) = success(cli(home.path(), UNSET, Some(&socket), Some(&addr)).await);
    assert!(stderr.contains("applied_via=offline_store"));
    assert!(alternate.requests().is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn unix_probe_failure_never_shifts_to_tcp_and_disappearing_socket_stays_pinned() {
    let home = tempfile::tempdir().unwrap();
    let config_file = write_config(home.path(), "openai/gpt-4o");
    let before = fs::read(&config_file).unwrap();
    let socket = home.path().join("selected.sock");
    let response = runtime_response(home.path());
    let (alternate, addr) = Fixture::tcp(response.clone(), StatusCode::OK).await;
    for status in [StatusCode::UNAUTHORIZED, StatusCode::FORBIDDEN] {
        let selected = Fixture::unix(
            &socket,
            (status, json!({"error": FIXTURE_SECRET})),
            StatusCode::OK,
        );
        for args in [GET, SET] {
            let stderr = failure(
                cli(home.path(), args, Some(&socket), Some(&addr)).await,
                &format!("HTTP {}", status.as_u16()),
            );
            assert!(stderr.contains("unix endpoint="), "{stderr}");
        }
        assert_eq!(selected.requests(), [Method::GET, Method::GET]);
        fs::remove_file(&socket).unwrap();
    }

    let selected = Fixture::unix(&socket, response, StatusCode::OK);
    let config = ConnectionConfig {
        home_dir: home.path().to_path_buf(),
        default_agent_id: "main".into(),
        socket_path: socket.clone(),
        control_token: None,
        http_addr: addr.clone(),
    };
    let (pinned, _) = LocalConfigClient::probe(config, true, Some(OsStr::new(&addr)))
        .await
        .unwrap()
        .unwrap();
    fs::remove_file(socket).unwrap();
    let request = holon::http::RuntimeConfigUpdateRequest { updates: vec![] };
    let error = pinned.update_runtime_config(&request).await.unwrap_err();
    assert!(error.to_string().contains("endpoint not found"), "{error}");
    assert_eq!(selected.requests(), [Method::GET]);
    assert!(alternate.requests().is_empty());
    assert_eq!(fs::read(config_file).unwrap(), before);
}
