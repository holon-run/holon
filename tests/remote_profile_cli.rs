//! Two-node integration tests for `--profile <NAME>` remote CLI execution (#5820):
//! reads, mutations, streaming disconnect/reconnect, messaging provenance & audit,
//! old-daemon compatibility guard, static/local-only boundaries, and TUI send parity.
mod support;

use std::{
    path::Path,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use anyhow::Result;
use axum::{
    body::Body,
    extract::State,
    http::{HeaderMap, Request, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use holon::{
    client::{
        profile_auth::redeem_pairing_ticket_native,
        session_store::{ProfileSessionStore, StoredProfileSession},
        transport_security::SystemHostResolver,
        TUI_REMOTE_NETWORK_POLICY,
    },
    config::{
        normalize_profile_origin, parse_pairing_link, profiles_config_path,
        write_credential_profile_at, ConnectionProfileEntry, CredentialKind, CredentialProfileFile,
        ProfilesConfigFile, ProfilesConfigTransaction, SessionStoreBackendMode,
    },
    daemon::RuntimeServiceHandle,
    host::RuntimeHost,
    http::{self, AppState},
    provider::StubProvider,
    types::{
        AuthorityClass, MessageBody, MessageKind, MessageOrigin,
        ENQUEUE_DECLARED_CALLER_AGENT_ID_METADATA_KEY, ENQUEUE_SOURCE_TURN_ID_METADATA_KEY,
        ENQUEUE_SURFACE_CONTROL_PLANE, ENQUEUE_SURFACE_METADATA_KEY, HOLON_CALLER_AGENT_ID_ENV,
        HOLON_CALLER_AUTHORITY_CLASS_ENV, HOLON_CALLER_SOURCE_ACTIVATION_ID_ENV,
        HOLON_CALLER_SOURCE_TASK_ID_ENV, HOLON_CALLER_SOURCE_TURN_ID_ENV,
        HOLON_CALLER_SOURCE_WORK_ITEM_ID_ENV, TOOL_ENQUEUE_SUBSYSTEM,
    },
};
use serde_json::{json, Value};
use support::TestConfigBuilder;
use tokio::{net::TcpListener, process::Command, task::JoinHandle};

struct AbortOnDrop(JoinHandle<Result<()>>);
impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

const A: &str = "peer-a";
const B: &str = "peer-b";
const C: &str = "peer-c";
const CALLERS: [Option<&str>; 3] = [None, Some(A), Some(B)];
const LOCAL_TOKEN: &str = "local-node-token";
const REMOTE_TOKEN: &str = "remote-node-token";

struct NodeFixture {
    host: RuntimeHost,
    base: String,
    _server: AbortOnDrop,
    request_count: Arc<AtomicUsize>,
    prompt_posts: Arc<AtomicUsize>,
    _runtime_service: RuntimeServiceHandle,
}

impl NodeFixture {
    async fn spawn(token: &str) -> Result<Self> {
        let config = TestConfigBuilder::new()
            .with_control_token(token)
            .build_retained();
        std::fs::create_dir_all(&config.workspace_dir)?;
        let host =
            RuntimeHost::new_with_provider(config.clone(), Arc::new(StubProvider::new("ok")))?;
        let runtime_service = RuntimeServiceHandle::new(&config)?;
        runtime_service.mark_healthy();
        let request_count = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&request_count);
        let prompt_posts = Arc::new(AtomicUsize::new(0));
        let writes = Arc::clone(&prompt_posts);
        let router = http::router(AppState::for_tcp_with_runtime_service(
            host.clone(),
            Some(runtime_service.clone()),
        ))
        .layer(middleware::from_fn(
            move |mut req: Request<Body>, next: Next| {
                let status_read = req.uri().path() == "/api/control/runtime/status";
                if status_read {
                    // The fixture edits the uncompressed status JSON below.
                    req.headers_mut()
                        .remove(axum::http::header::ACCEPT_ENCODING);
                }
                if req.method() == "POST" && req.uri().path().ends_with("/prompt") {
                    writes.fetch_add(1, Ordering::SeqCst);
                }
                let counter = Arc::clone(&counter);
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    let response = next.run(req).await;
                    if status_read && response.status().is_success() {
                        // Keep real authentication and status checks, but don't
                        // depend on a developer's working tree being clean.
                        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                            .await
                            .unwrap();
                        let mut status: Value = serde_json::from_slice(&body).unwrap();
                        status["product_version"] = json!("0.66.0");
                        return Json(status).into_response();
                    }
                    response
                }
            },
        ));
        let listener = TcpListener::bind(&config.http_addr).await?;
        let addr = listener.local_addr()?;
        let server = tokio::spawn(async move {
            axum::serve(listener, router).await?;
            Ok(())
        });
        for id in ["default", A, B, C] {
            host.create_named_agent(id, None).await?;
        }
        Ok(Self {
            host,
            base: format!("http://127.0.0.1:{}", addr.port()),
            _server: AbortOnDrop(server),
            request_count,
            prompt_posts,
            _runtime_service: runtime_service,
        })
    }

    fn requests(&self) -> usize {
        self.request_count.load(Ordering::SeqCst)
    }

    fn reset_requests(&self) {
        self.request_count.store(0, Ordering::SeqCst);
    }
}

struct CliHome {
    dir: tempfile::TempDir,
    local_addr: String,
    local_token: String,
}

impl CliHome {
    fn new(local_base: &str, local_token: &str) -> Result<Self> {
        let dir = tempfile::tempdir()?;
        std::fs::write(
            dir.path().join("config.json"),
            r#"{"model":{"default":"openai/gpt-5.4"}}"#,
        )?;
        Ok(Self {
            dir,
            local_addr: local_base.trim_start_matches("http://").to_string(),
            local_token: local_token.to_string(),
        })
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn add_token_profile(
        &self,
        profile: &str,
        base_url: &str,
        cred_name: &str,
        token: &str,
    ) -> Result<()> {
        let cred_path = holon::config::credential_store_path(self.path());
        write_credential_profile_at(
            &cred_path,
            cred_name,
            CredentialProfileFile {
                kind: CredentialKind::BearerToken,
                material: token.to_string(),
                username: None,
                password: None,
                fields: Default::default(),
                headers: Default::default(),
                http_binding: None,
                oauth: None,
            },
        )?;
        let origin = normalize_profile_origin(base_url)?;
        let profiles_path = profiles_config_path(self.path());
        let tx = ProfilesConfigTransaction::begin(&profiles_path)?;
        let mut doc = tx.load().unwrap_or_else(|_| ProfilesConfigFile::default());
        doc.profiles.insert(
            profile.to_string(),
            ConnectionProfileEntry::new(&origin, Some(cred_name.to_string()), false)?,
        );
        tx.save(&doc)?;
        Ok(())
    }

    async fn add_paired_session_profile(
        &self,
        profile: &str,
        remote_base: &str,
        remote_control_token: &str,
    ) -> Result<(String, String)> {
        let http = reqwest::Client::new();
        let issued: Value = http
            .post(format!("{remote_base}/api/auth/pairing/issue"))
            .bearer_auth(remote_control_token)
            .json(&json!({}))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let ticket = issued["ticket"]
            .as_str()
            .expect("pairing ticket")
            .to_string();
        let parsed = parse_pairing_link(&format!("{remote_base}/login#pair={ticket}"))?;
        let session = redeem_pairing_ticket_native(
            &parsed.origin,
            &parsed.ticket,
            false,
            &SystemHostResolver,
            TUI_REMOTE_NETWORK_POLICY,
            None,
        )
        .await?;

        let profiles_path = profiles_config_path(self.path());
        let tx = ProfilesConfigTransaction::begin(&profiles_path)?;
        let mut doc = tx.load().unwrap_or_else(|_| ProfilesConfigFile::default());
        doc.session_store.backend = SessionStoreBackendMode::File;
        let entry = ConnectionProfileEntry::new(&parsed.origin, None, false)?;
        let instance_id = entry.instance_id.clone();
        doc.profiles.insert(profile.to_string(), entry);
        tx.save(&doc)?;

        let store =
            ProfileSessionStore::open(self.path().to_path_buf(), SessionStoreBackendMode::File);
        store.save(&StoredProfileSession {
            profile: profile.to_string(),
            origin: parsed.origin.canonical,
            profile_instance_id: instance_id,
            credential: session.credential.clone(),
            user_id: session.user_id.clone(),
            display_name: None,
            auth_method: "pairing".to_string(),
            created_at: chrono::Utc::now(),
            expires_at: session.expires_at,
        })?;
        Ok((session.user_id, session.credential))
    }

    fn command(&self, caller: Option<&str>, authority: &str, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_holon"));
        cmd.env_clear()
            .env("HOME", self.path())
            .env("HOLON_HOME", self.path())
            .env("HOLON_HTTP_ADDR", &self.local_addr)
            .env("HOLON_CONTROL_TOKEN", &self.local_token)
            .env("HOLON_AGENT_ID", B)
            .env("HOLON_MODEL", "openai/gpt-5.4")
            .env("HOLON_SESSION_STORE", "file")
            .current_dir(self.path())
            .kill_on_drop(true)
            .args(args);
        if let Some(id) = caller {
            cmd.env(HOLON_CALLER_AGENT_ID_ENV, id)
                .env(HOLON_CALLER_AUTHORITY_CLASS_ENV, authority)
                .env(HOLON_CALLER_SOURCE_TASK_ID_ENV, "local_task_999")
                .env(HOLON_CALLER_SOURCE_TURN_ID_ENV, "local_turn_999")
                .env(HOLON_CALLER_SOURCE_WORK_ITEM_ID_ENV, "local_wi_999")
                .env(HOLON_CALLER_SOURCE_ACTIVATION_ID_ENV, "local_act_999");
        }
        cmd
    }

    async fn cli_json(
        &self,
        caller: Option<&str>,
        authority: &str,
        args: &[&str],
    ) -> Result<Value> {
        let out = self.command(caller, authority, args).output().await?;
        assert!(
            out.status.success(),
            "args={args:?} exit={:?} stdout={} stderr={}",
            out.status.code(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(serde_json::from_slice(&out.stdout)?)
    }
}

#[tokio::test]
async fn two_node_reads_writes_and_caller_matrix_never_cross_nodes() -> Result<()> {
    let local = NodeFixture::spawn(LOCAL_TOKEN).await?;
    let remote = NodeFixture::spawn(REMOTE_TOKEN).await?;

    // Give identically named `peer-b` distinct data on local vs remote nodes.
    let local_b = local.host.get_operator_agent(B).await?;
    let remote_b = remote.host.get_operator_agent(B).await?;
    let local_wi = local_b
        .create_work_item("LOCAL-ONLY-OBJECTIVE".into(), None, None, vec![])
        .await?;
    let remote_wi = remote_b
        .create_work_item("REMOTE-ONLY-OBJECTIVE".into(), None, None, vec![])
        .await?;
    remote
        .host
        .create_named_agent("remote-only-agent", None)
        .await?;

    let home = CliHome::new(&local.base, LOCAL_TOKEN)?;
    home.add_token_profile("remote", &remote.base, "remote-tok", REMOTE_TOKEN)?;
    let (paired_user_id, _) = home
        .add_paired_session_profile("remote-paired", &remote.base, REMOTE_TOKEN)
        .await?;
    assert!(!paired_user_id.is_empty());

    // 1. Default local reads hit local only.
    local.reset_requests();
    remote.reset_requests();
    let local_list = home
        .cli_json(
            None,
            "operator_instruction",
            &["agent", "list", "--output", "json"],
        )
        .await?;
    let local_ids: Vec<&str> = local_list
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["identity"]["agent_id"].as_str())
        .collect();
    assert!(!local_ids.contains(&"remote-only-agent"));
    assert!(local.requests() > 0);
    assert_eq!(remote.requests(), 0);

    // 2. Remote reads hit remote only across (no caller, caller A, caller B) for both Token & Paired Session.
    for profile in ["remote", "remote-paired"] {
        for caller in CALLERS {
            local.reset_requests();
            remote.reset_requests();

            let list = home
                .cli_json(
                    caller,
                    "runtime_instruction",
                    &["--profile", profile, "agent", "list", "--output", "json"],
                )
                .await?;
            let ids: Vec<&str> = list
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|e| e["identity"]["agent_id"].as_str())
                .collect();
            assert!(
                ids.contains(&"remote-only-agent"),
                "profile={profile} caller={caller:?}"
            );

            let wis = home
                .cli_json(
                    caller,
                    "runtime_instruction",
                    &[
                        "--profile",
                        profile,
                        "work-item",
                        "list",
                        "--agent",
                        B,
                        "--output",
                        "json",
                    ],
                )
                .await?;
            let wi_json = wis.to_string();
            assert!(wi_json.contains("REMOTE-ONLY-OBJECTIVE"));
            assert!(!wi_json.contains("LOCAL-ONLY-OBJECTIVE"));

            let wi_get = home
                .cli_json(
                    caller,
                    "runtime_instruction",
                    &[
                        "--profile",
                        profile,
                        "work-item",
                        "get",
                        &remote_wi.id,
                        "--agent",
                        B,
                    ],
                )
                .await?;
            assert_eq!(wi_get["objective"], "REMOTE-ONLY-OBJECTIVE");

            let status = home
                .cli_json(
                    caller,
                    "runtime_instruction",
                    &["--profile", profile, "agent", "get", B],
                )
                .await?;
            assert_eq!(status["agent"]["id"], B);

            let daemon_status = home
                .cli_json(
                    caller,
                    "runtime_instruction",
                    &["--profile", profile, "--json", "daemon", "status"],
                )
                .await?;
            assert_eq!(daemon_status["status"], "ok");
            assert_eq!(daemon_status["data"]["ok"], true);
            assert_eq!(daemon_status["command"], "daemon.status");

            let perf = home
                .cli_json(
                    caller,
                    "runtime_instruction",
                    &["--profile", profile, "--json", "debug", "performance"],
                )
                .await?;
            assert!(perf.get("process_uptime_ms").is_some());

            let providers = home
                .cli_json(
                    caller,
                    "runtime_instruction",
                    &["--profile", profile, "config", "providers", "list"],
                )
                .await?;
            assert!(providers.is_array());

            let queue_page = home
                .cli_json(
                    caller,
                    "runtime_instruction",
                    &["--profile", profile, "queue", "messages", "--agent", B],
                )
                .await?;
            assert_eq!(queue_page["agent_id"], B);
            assert!(queue_page["entries"].is_array());

            assert_eq!(
                local.requests(),
                0,
                "remote reads must never contact local node (profile={profile}, caller={caller:?})"
            );
            assert!(remote.requests() > 0);
        }
    }

    // 3. Remote mutations (create, timer create/pause/resume/cancel, delete dry-run & delete)
    // affect ONLY remote node; identical local `peer-b` and local agent list stay untouched.
    local.reset_requests();
    remote.reset_requests();
    for (idx, caller) in CALLERS.iter().enumerate() {
        let timer = home
            .cli_json(
                *caller,
                "runtime_instruction",
                &[
                    "--profile",
                    "remote",
                    "timer",
                    "create",
                    "--agent",
                    B,
                    "--after-ms",
                    "60000",
                    "--instruction",
                    &format!("remote-timer-{idx}"),
                ],
            )
            .await?;
        let timer_id = timer["id"].as_str().unwrap().to_string();
        let paused = home
            .cli_json(
                *caller,
                "runtime_instruction",
                &[
                    "--profile",
                    "remote",
                    "timer",
                    "pause",
                    &timer_id,
                    "--agent",
                    B,
                ],
            )
            .await?;
        assert_eq!(paused["status"], "paused");
        let cancelled = home
            .cli_json(
                *caller,
                "runtime_instruction",
                &[
                    "--profile",
                    "remote",
                    "timer",
                    "cancel",
                    &timer_id,
                    "--agent",
                    B,
                ],
            )
            .await?;
        assert_eq!(cancelled["status"], "cancelled");
    }
    // Local `peer-b` must have 0 timers and unchanged work item.
    assert!(local.host.runtime_db().timers().recent(20)?.is_empty());
    let local_wi_after = local
        .host
        .runtime_db()
        .work_items()
        .latest(&local_wi.id)?
        .expect("local work item still present");
    assert_eq!(local_wi_after.objective, "LOCAL-ONLY-OBJECTIVE");
    assert_eq!(local.requests(), 0);

    // Disposable remote agent create -> dry-run preflight -> delete.
    let created = home
        .cli_json(
            Some(A),
            "runtime_instruction",
            &[
                "--profile",
                "remote-paired",
                "agent",
                "create",
                "disposable-r1",
            ],
        )
        .await?;
    assert_eq!(created["identity"]["agent_id"], "disposable-r1");
    let preflight = home
        .cli_json(
            Some(A),
            "runtime_instruction",
            &[
                "--profile",
                "remote-paired",
                "--json",
                "agent",
                "delete",
                "disposable-r1",
                "--dry-run",
            ],
        )
        .await?;
    assert_eq!(preflight["preflight"]["agent_id"], "disposable-r1");
    let deleted = home
        .cli_json(
            Some(A),
            "runtime_instruction",
            &[
                "--profile",
                "remote-paired",
                "--json",
                "agent",
                "delete",
                "disposable-r1",
                "--yes",
            ],
        )
        .await?;
    assert!(deleted.get("job").is_some());

    // Server lifecycle guard (cannot delete default agent) is preserved on remote.
    let delete_default = home
        .command(
            Some(A),
            "runtime_instruction",
            &[
                "--profile",
                "remote-paired",
                "agent",
                "delete",
                "default",
                "--yes",
            ],
        )
        .output()
        .await?;
    assert!(!delete_default.status.success());
    assert!(
        String::from_utf8_lossy(&delete_default.stderr).contains("agent_delete_forbidden"),
        "expected server deletion guard, got: {}",
        String::from_utf8_lossy(&delete_default.stderr)
    );
    assert_eq!(local.requests(), 0);

    // 4. Static outputs stay local without contacting EITHER node; local-only modes exit 2 with zero requests.
    local.reset_requests();
    remote.reset_requests();
    let cmds_out = home
        .command(
            None,
            "operator_instruction",
            &["--profile", "remote", "commands"],
        )
        .output()
        .await?;
    assert!(cmds_out.status.success());
    let docs_out = home
        .command(
            None,
            "operator_instruction",
            &["--profile", "remote", "docs"],
        )
        .output()
        .await?;
    assert!(docs_out.status.success());
    assert_eq!(local.requests(), 0);
    assert_eq!(remote.requests(), 0);

    for local_only in [
        vec![
            "--profile",
            "remote",
            "events",
            "tail",
            "--agent",
            B,
            "--offline",
        ],
        vec!["--profile", "remote", "daemon", "start"],
        vec!["--profile", "remote", "serve"],
        vec!["--profile", "remote", "memory-index", "rebuild"],
        vec!["--profile", "remote", "config", "get", "model.default"],
        vec![
            "--profile",
            "remote",
            "debug",
            "prompt",
            "--agent",
            B,
            "--offline",
            "hello",
        ],
        vec![
            "--profile",
            "remote",
            "workspace",
            "attach",
            "--agent",
            B,
            "./relative",
        ],
    ] {
        let out = home
            .command(Some(A), "runtime_instruction", &local_only)
            .output()
            .await?;
        assert_eq!(out.status.code(), Some(2), "args={local_only:?}");
        assert!(out.stdout.is_empty(), "args={local_only:?}");
    }
    assert_eq!(local.requests(), 0);
    assert_eq!(remote.requests(), 0);

    // 4b. Online remote `debug prompt --agent <ID> <TEXT>` stays supported and
    // is served by the remote daemon's control endpoint.
    remote.reset_requests();
    let debug_prompt = home
        .command(
            Some(A),
            "runtime_instruction",
            &[
                "--profile",
                "remote",
                "debug",
                "prompt",
                "--manifest",
                "--agent",
                B,
                "hello",
            ],
        )
        .output()
        .await?;
    assert!(
        debug_prompt.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&debug_prompt.stdout),
        String::from_utf8_lossy(&debug_prompt.stderr)
    );
    let debug_manifest: Value = serde_json::from_slice(&debug_prompt.stdout)
        .expect("remote debug prompt --manifest prints pure JSON on stdout");
    assert!(debug_manifest.is_object());
    assert!(remote.requests() >= 1);
    assert_eq!(local.requests(), 0);
    remote.reset_requests();

    // 4c. Local default `debug prompt` routes through the local daemon, never
    // in-process, and `--offline` is rejected on remote profiles only.
    local.reset_requests();
    let local_prompt = home
        .command(
            None,
            "operator_instruction",
            &["debug", "prompt", "--manifest", "--agent", B, "hello"],
        )
        .output()
        .await?;
    assert!(
        local_prompt.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&local_prompt.stdout),
        String::from_utf8_lossy(&local_prompt.stderr)
    );
    let local_manifest: Value = serde_json::from_slice(&local_prompt.stdout)
        .expect("local debug prompt --manifest prints pure JSON on stdout");
    assert!(local_manifest.is_object());
    assert!(local.requests() >= 1, "local default must call the daemon");
    assert_eq!(remote.requests(), 0, "local default never crosses nodes");
    local.reset_requests();

    // 5. Unknown target returns remote error without falling back to local.
    let unknown = home
        .command(
            None,
            "operator_instruction",
            &["--profile", "remote", "agent", "get", "does-not-exist"],
        )
        .output()
        .await?;
    assert!(!unknown.status.success());
    assert_eq!(local.requests(), 0);

    Ok(())
}

/// #6138: default local `debug prompt` calls the control API on the running
/// daemon and fails fast (hinting `--offline`) when no daemon listens; only the
/// explicit `--offline` mode opens local disk state in-process.
#[tokio::test]
async fn local_debug_prompt_routes_through_daemon_and_offline_is_explicit() -> Result<()> {
    let local = NodeFixture::spawn(LOCAL_TOKEN).await?;
    let mut home = CliHome::new(&local.base, LOCAL_TOKEN)?;

    // Default mode hits the local daemon over HTTP.
    local.reset_requests();
    let online = home
        .command(
            None,
            "operator_instruction",
            &["debug", "prompt", "--agent", B, "hello"],
        )
        .output()
        .await?;
    assert!(
        online.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&online.stderr)
    );
    assert!(!String::from_utf8_lossy(&online.stdout).is_empty());
    assert!(local.requests() >= 1);
    assert!(
        !home.path().join("state").join("runtime.sqlite").exists(),
        "default mode must not open runtime.sqlite in-process"
    );

    // A business error from a reachable daemon (unknown agent) keeps its own
    // message; the `--offline` hint is reserved for connection failures.
    let unknown = home
        .command(
            None,
            "operator_instruction",
            &["debug", "prompt", "--agent", "missing-agent", "hello"],
        )
        .output()
        .await?;
    assert!(!unknown.status.success());
    let stderr = String::from_utf8_lossy(&unknown.stderr);
    assert!(!stderr.contains("--offline"), "stderr={stderr}");

    // No daemon listening: fail fast with an `--offline` hint, no fallback.
    home.local_addr = "127.0.0.1:1".to_string();
    let stopped = home
        .command(
            None,
            "operator_instruction",
            &["debug", "prompt", "--agent", B, "hello"],
        )
        .output()
        .await?;
    assert!(!stopped.status.success());
    assert!(stopped.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&stopped.stderr);
    assert!(stderr.contains("--offline"), "stderr={stderr}");
    assert!(
        !home.path().join("state").join("runtime.sqlite").exists(),
        "unreachable daemon must not trigger an in-process runtime fallback"
    );

    // Explicit `--offline` previews in-process and keeps stdout pure JSON. The
    // in-process runtime reads this home's own disk state (not the daemon's),
    // so seed agent B there first; it still resolves the configured model
    // chain, so it needs a placeholder provider key like the daemon fixtures.
    let mut offline_config = TestConfigBuilder::new()
        .with_data_dir(home.path().to_path_buf())
        .build_retained();
    offline_config.default_agent_id = B.to_string();
    let offline_host =
        RuntimeHost::new_with_provider(offline_config, Arc::new(StubProvider::new("ok")))?;
    offline_host.create_named_agent(B, None).await?;
    drop(offline_host);
    let mut offline_cmd = home.command(
        None,
        "operator_instruction",
        &[
            "debug",
            "prompt",
            "--offline",
            "--manifest",
            "--agent",
            B,
            "hello",
        ],
    );
    offline_cmd.env("OPENAI_API_KEY", "offline-debug-prompt-test-key");
    let offline = offline_cmd.output().await?;
    assert!(
        offline.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&offline.stdout),
        String::from_utf8_lossy(&offline.stderr)
    );
    let manifest: Value = serde_json::from_slice(&offline.stdout)
        .expect("--offline --manifest prints pure ProjectionManifest JSON on stdout");
    assert!(manifest.is_object());
    assert!(home.path().join("state").join("runtime.sqlite").exists());

    Ok(())
}

#[tokio::test]
async fn remote_messaging_provenance_audit_tui_and_compat_guard() -> Result<()> {
    let local = NodeFixture::spawn(LOCAL_TOKEN).await?;
    let remote = NodeFixture::spawn(REMOTE_TOKEN).await?;
    let home = CliHome::new(&local.base, LOCAL_TOKEN)?;
    home.add_token_profile("remote", &remote.base, "remote-tok", REMOTE_TOKEN)?;
    let (paired_user_id, credential) = home
        .add_paired_session_profile("remote-paired", &remote.base, REMOTE_TOKEN)
        .await?;

    // 1. Local sender rules and malformed remote inputs still fail before networking.
    local.reset_requests();
    remote.reset_requests();
    let prompt = ["--profile", "remote", "prompt", "--agent", B, "hello"];
    for (caller, authority) in [(A, "bogus"), ("bad/id", "runtime_instruction"), (A, "")] {
        let out = home
            .command(Some(caller), authority, &prompt)
            .output()
            .await?;
        assert_eq!(out.status.code(), Some(2));
        assert!(out.stdout.is_empty());
    }
    for prefix in [&[][..], &["--profile", "local"][..]] {
        let mut args = prefix.to_vec();
        args.extend(["agent", "send", C, "hi"]);
        let out = home
            .command(None, "operator_instruction", &args)
            .output()
            .await?;
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("--from"));
    }
    assert_eq!(local.requests(), 0);
    assert_eq!(remote.requests(), 0);

    // 2. Invalid remote roles, targets or missing `--agent` on remote enqueue,
    // and malformed/partial caller env -> exit 2, empty stdout, ZERO requests.
    for bad in [
        vec!["--profile", "remote", "prompt", "hi"],
        vec![
            "--profile",
            "remote",
            "prompt",
            "--agent",
            "../worker",
            "hi",
        ],
        vec![
            "--profile",
            "remote",
            "agent",
            "send",
            "--from",
            "self",
            B,
            "hi",
        ],
        vec![
            "--profile",
            "remote",
            "agent",
            "invoke",
            "--from",
            "self",
            "--agent",
            B,
            "hi",
        ],
        vec!["--profile", "remote", "agent", "invocation", "../invalid"],
        vec![
            "--profile",
            "remote",
            "agent",
            "invoke",
            "--new-subagent",
            "hi",
        ],
        vec!["--profile", "remote", "agent", "enqueue", "hi"],
    ] {
        let out = home
            .command(Some(A), "runtime_instruction", &bad)
            .output()
            .await?;
        assert_eq!(out.status.code(), Some(2), "bad={bad:?}");
        assert!(out.stdout.is_empty(), "bad={bad:?}");
        if bad.contains(&"send") || bad.contains(&"invoke") {
            let err = String::from_utf8_lossy(&out.stderr);
            assert!(
                err.contains("--from") && err.contains("prompt --agent"),
                "{err}"
            );
        }
    }
    // Partial caller env (agent ID without authority class) -> exit 2, empty stdout, zero requests.
    let mut partial = Command::new(env!("CARGO_BIN_EXE_holon"));
    partial
        .env_clear()
        .env("HOME", home.path())
        .env("HOLON_HOME", home.path())
        .env("HOLON_SESSION_STORE", "file")
        .env(HOLON_CALLER_AGENT_ID_ENV, A)
        .args(prompt);
    let partial_out = partial.output().await?;
    assert_eq!(partial_out.status.code(), Some(2));
    assert!(partial_out.stdout.is_empty());
    assert_eq!(local.requests(), 0);
    assert_eq!(remote.requests(), 0);

    // Only the authenticated profile owns an invocation. Even a local namesake
    // cannot turn this message into a peer route or inherit operator authority.
    let args = [
        "--profile",
        "remote-paired",
        "agent",
        "invoke",
        "--agent",
        B,
        "concurrent",
    ];
    let (first, second) = tokio::try_join!(
        home.cli_json(Some(A), "runtime_instruction", &args),
        home.cli_json(Some(A), "runtime_instruction", &args),
    )?;
    assert_ne!(first["invocation_id"], second["invocation_id"]);
    assert_ne!(first["message_id"], second["message_id"]);
    let id = first["invocation_id"].as_str().unwrap();
    for target in ["does-not-exist", "bad/id"] {
        let out = home
            .command(
                Some(A),
                "runtime_instruction",
                &[
                    "--profile",
                    "remote-paired",
                    "agent",
                    "send",
                    target,
                    "denied",
                ],
            )
            .output()
            .await?;
        assert!(!out.status.success());
        assert!(out.stdout.is_empty());
    }
    for caller in [None, Some(A), Some(B), Some("absent-peer")] {
        for invoke in [false, true] {
            let args = if invoke {
                vec![
                    "--profile",
                    "remote-paired",
                    "agent",
                    "invoke",
                    "--agent",
                    B,
                    "cross-node",
                ]
            } else {
                vec![
                    "--profile",
                    "remote-paired",
                    "agent",
                    "send",
                    B,
                    "cross-node",
                ]
            };
            let accepted = home.cli_json(caller, "operator_instruction", &args).await?;
            let messages = remote.host.runtime_db().messages().recent(Some(B), 20)?;
            let msg = messages
                .iter()
                .find(|m| accepted["message_id"] == m.id)
                .unwrap();
            assert_eq!(msg.authority_class, AuthorityClass::RuntimeInstruction);
            assert!(msg.routing_context.is_none());
            assert_eq!(
                msg.source_refs["remote_source"],
                if caller.is_some() {
                    "remote_agent"
                } else {
                    "remote_client"
                }
            );
            assert_eq!(
                msg.source_refs
                    .get("declared_caller_agent_id")
                    .map(String::as_str),
                caller
            );
            assert_eq!(
                msg.metadata.as_ref().unwrap()["agent_message_delivery"]["caller_principal"],
                format!("user:{paired_user_id}")
            );
            assert_eq!(accepted.get("invocation_id").is_some(), invoke);
            let id = accepted["delivery_id"].as_str().unwrap();
            if invoke {
                assert_eq!(accepted["invocation_id"], id);
                for wait in ["10", "0"] {
                    let result = home
                        .cli_json(
                            None,
                            "operator_instruction",
                            &[
                                "--profile",
                                "remote-paired",
                                "agent",
                                "invocation",
                                id,
                                "--wait-ms",
                                wait,
                            ],
                        )
                        .await?;
                    assert_eq!(result["message_id"], msg.id);
                    assert_eq!(result["status"], "pending");
                }
            }
            let denied = home
                .command(
                    caller,
                    "runtime_instruction",
                    &[
                        "--profile",
                        if invoke { "remote" } else { "remote-paired" },
                        "agent",
                        "invocation",
                        id,
                    ],
                )
                .output()
                .await?;
            assert!(!denied.status.success());
            assert!(denied.stdout.is_empty());
        }
    }
    assert!(remote
        .host
        .runtime_db()
        .messages()
        .recent(Some(A), 1)?
        .is_empty());
    assert_eq!(local.requests(), 0);

    // 3. A terminal, Holon and external processes share each login. Neither
    // process markers nor inherited authority determine operator identity.
    for (profile, principal) in [
        ("remote", "static_control_operator".to_string()),
        ("remote-paired", format!("user:{paired_user_id}")),
    ] {
        for (caller, codex) in [
            (None, false),
            (Some(A), false),
            (Some(B), false),
            (None, true),
            (Some(A), true),
        ] {
            let text = format!("prompt-{profile}-{caller:?}-{codex}");
            let mut command = home.command(
                caller,
                if codex {
                    "external_evidence"
                } else {
                    "runtime_instruction"
                },
                &["--profile", profile, "prompt", "--agent", B, &text],
            );
            if codex {
                command.env("CODEX_THREAD_ID", "local-thread");
            }
            let before = remote.prompt_posts.load(Ordering::SeqCst);
            let out = command.output().await?;
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            assert_eq!(remote.prompt_posts.load(Ordering::SeqCst), before + 1);
            let receipt: Value = serde_json::from_slice(&out.stdout)?;
            assert_eq!(receipt["ok"], true);
            assert_eq!(receipt["agent_id"], B);
            let messages = remote.host.runtime_db().messages().recent(Some(B), 50)?;
            let mut matching = messages
                .iter()
                .filter(|m| m.body == MessageBody::Text { text: text.clone() });
            let msg = matching.next().expect("prompt on remote B");
            assert!(matching.next().is_none());
            assert_eq!(receipt["message_id"], msg.id);
            assert_eq!(msg.agent_id, B);
            assert_eq!(msg.kind, MessageKind::OperatorPrompt);
            assert_eq!(msg.authority_class, AuthorityClass::OperatorInstruction);
            assert!(matches!(msg.origin, MessageOrigin::Operator { .. }));
            let meta = msg.metadata.as_ref().unwrap();
            assert_eq!(meta["operator_principal"], principal);
            assert_eq!(
                meta.get("declared_caller_agent_id").and_then(Value::as_str),
                caller
            );
            let audit = meta.to_string();
            for forbidden in [
                LOCAL_TOKEN,
                REMOTE_TOKEN,
                "local_",
                "local-thread",
                "source_",
                "sender_agent_id",
                "human",
            ] {
                assert!(!audit.contains(forbidden));
            }
            assert_eq!(local.requests(), 0);
        }
    }

    // 4. `agent send --from B C`, `agent invoke --from B --agent C / --new-subagent`,
    // and `agent enqueue --agent B` across (None, Some(A), Some(B)):
    // verify remote state, audit `control_principal`, stripped local `source_*`, and non-self rendering!
    for (profile, expected_principal) in [
        ("remote", "static_control_operator".to_string()),
        ("remote-paired", format!("user:{paired_user_id}")),
    ] {
        for caller in CALLERS {
            local.reset_requests();
            let send_receipt = home
                .cli_json(
                    caller,
                    "runtime_instruction",
                    &[
                        "--profile",
                        profile,
                        "agent",
                        "send",
                        "--from",
                        B,
                        C,
                        &format!("msg-{profile}-{caller:?}"),
                    ],
                )
                .await?;
            assert_eq!(send_receipt["target_agent_id"], C);
            let delivery_id = send_receipt["delivery_id"].as_str().unwrap().to_string();

            // Verify audit event on remote B records real principal & strips local source_* bindings.
            let b_events =
                remote
                    .host
                    .runtime_db()
                    .audit_events()
                    .range(Some(B), None, None, true, 50)?;
            let send_audit = b_events
                .iter()
                .find(|e| {
                    e.kind == "control_agent_send_message" && e.data["delivery_id"] == delivery_id
                })
                .expect("remote control_agent_send_message audit");
            assert_eq!(send_audit.data["control_principal"], expected_principal);
            assert_eq!(send_audit.data["sender_agent_id"], B);
            assert_eq!(send_audit.data["declared_caller"], json!(caller));
            if caller.is_some() {
                assert!(send_audit.data["invocation_context"]["source_turn_id"].is_null());
                assert!(send_audit.data["invocation_context"]["source_task_id"].is_null());
                assert!(send_audit.data["invocation_context"]["source_work_item_id"].is_null());
            }

            // `agent invoke --from B --new-subagent`: child created on REMOTE only, never local.
            let invoke_receipt = home
                .cli_json(
                    caller,
                    "runtime_instruction",
                    &[
                        "--profile",
                        profile,
                        "agent",
                        "invoke",
                        "--from",
                        B,
                        "--new-subagent",
                        &format!("sub-{profile}-{caller:?}"),
                    ],
                )
                .await?;
            assert_eq!(invoke_receipt["created"], true);
            let child_id = invoke_receipt["agent_id"].as_str().unwrap().to_string();
            assert!(
                remote.host.get_operator_agent(&child_id).await.is_ok(),
                "child must exist on remote"
            );
            assert!(
                local.host.get_operator_agent(&child_id).await.is_err(),
                "child must not exist on local"
            );

            // `agent enqueue --agent B`: verified against remote status, metadata marks control_plane,
            // strips local source_turn_id, and NEVER claims self-generated even when caller == B!
            let enqueue_text = format!("followup-{profile}-{caller:?}");
            let enq = home
                .cli_json(
                    caller,
                    "external_evidence",
                    &[
                        "--profile",
                        profile,
                        "agent",
                        "enqueue",
                        "--agent",
                        B,
                        &enqueue_text,
                    ],
                )
                .await?;
            assert_eq!(enq["enqueued"], true);
            let target_msg = remote
                .host
                .runtime_db()
                .messages()
                .recent(Some(B), 50)?
                .into_iter()
                .find(|m| {
                    m.body
                        == MessageBody::Text {
                            text: enqueue_text.clone(),
                        }
                })
                .expect("enqueued message on remote B");
            assert_eq!(target_msg.kind, MessageKind::InternalFollowup);
            assert_eq!(
                target_msg.origin,
                MessageOrigin::System {
                    subsystem: TOOL_ENQUEUE_SUBSYSTEM.into()
                }
            );
            let expected_auth = if caller.is_some() {
                AuthorityClass::ExternalEvidence
            } else {
                AuthorityClass::RuntimeInstruction
            };
            assert_eq!(target_msg.authority_class, expected_auth);
            let meta = target_msg.metadata.as_ref().expect("enqueue metadata");
            assert_eq!(
                meta.get(ENQUEUE_SURFACE_METADATA_KEY)
                    .and_then(Value::as_str),
                Some(ENQUEUE_SURFACE_CONTROL_PLANE)
            );
            assert_eq!(
                meta.get(ENQUEUE_DECLARED_CALLER_AGENT_ID_METADATA_KEY)
                    .and_then(Value::as_str),
                caller
            );
            assert!(
                meta.get(ENQUEUE_SOURCE_TURN_ID_METADATA_KEY).is_none(),
                "local source_turn_id must never leak into remote enqueue metadata"
            );
            assert_eq!(local.requests(), 0);
        }
    }

    // 5. TUI existing send path (`LocalClient::control_prompt` via remote profile client)
    // targets remote `peer-b` cleanly without touching local.
    local.reset_requests();
    let cfg = holon::config::AppConfig::load_with_home_for_config_inspection(Some(
        home.path().to_path_buf(),
    ))?;
    let tui_client = holon::profile_cli::build_remote_profile_client(&cfg, "remote-paired").await?;
    let tui_prompt = tui_client
        .control_prompt(B, "tui remote prompt message")
        .await?;
    assert!(tui_prompt.ok);
    assert_eq!(tui_prompt.agent_id, B);
    assert_eq!(local.requests(), 0);

    // Revoke only on the server: the profile still has a stored credential.
    reqwest::Client::new()
        .post(format!("{}/api/auth/session/logout", remote.base))
        .bearer_auth(&credential)
        .send()
        .await?
        .error_for_status()?;
    let before = remote.prompt_posts.load(Ordering::SeqCst);
    {
        let tx = ProfilesConfigTransaction::begin(&profiles_config_path(home.path()))?;
        let mut doc = tx.load()?;
        let origin = normalize_profile_origin(&remote.base)?;
        doc.profiles.insert(
            "signed-out".into(),
            ConnectionProfileEntry::new(&origin, None, false)?,
        );
        tx.save(&doc)?;
    }
    for profile in ["unknown-profile", "signed-out", "remote-paired"] {
        for args in [
            vec!["--profile", profile, "agent", "invocation", id],
            vec!["--profile", profile, "agent", "send", B, "denied"],
        ] {
            let denied = home
                .command(Some(A), "runtime_instruction", &args)
                .output()
                .await?;
            assert!(!denied.status.success());
            assert!(denied.stdout.is_empty());
            assert!(!String::from_utf8_lossy(&denied.stderr).contains(&credential));
        }
        let out = home
            .command(
                Some(A),
                "operator_instruction",
                &["--profile", profile, "prompt", "--agent", B, "denied"],
            )
            .output()
            .await?;
        assert!(!out.status.success());
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains("profile") && !err.contains(&credential));
        assert_eq!(remote.prompt_posts.load(Ordering::SeqCst), before);
        assert_eq!(local.requests(), 0);
    }
    let out = home
        .command(
            Some(A),
            "runtime_instruction",
            &[
                "--profile",
                "remote",
                "prompt",
                "--agent",
                "missing-agent",
                "denied",
            ],
        )
        .output()
        .await?;
    assert!(!out.status.success());
    assert_eq!(remote.prompt_posts.load(Ordering::SeqCst), before + 1);
    assert!(remote
        .host
        .runtime_db()
        .messages()
        .recent(Some("missing-agent"), 1)?
        .is_empty());

    // 6. Older daemons cannot retain declared prompt or enqueue provenance.
    let dirty_version = match env!("HOLON_VERSION") {
        version if version.ends_with("-dirty)") => version,
        _ => "0.65.0 (abc1234-dirty)",
    };
    for (label, old_version, proto_ver) in [
        ("dirty", dirty_version, 1u32),
        ("old-beta", "0.64.0-beta.20261223 (oldsha)", 1u32),
        ("indistinguishable-064", "0.64.0 (0000000)", 1u32),
        ("missing-version", "", 1u32),
        ("zero-proto", "0.64.0-beta.20261224", 0u32),
    ] {
        let enqueue_posts = Arc::new(AtomicUsize::new(0));
        let posts_ref = Arc::clone(&enqueue_posts);
        let prompt_posts = Arc::new(AtomicUsize::new(0));
        let prompt_counter = Arc::clone(&prompt_posts);
        let status_reads = Arc::new(AtomicUsize::new(0));
        let status_counter = Arc::clone(&status_reads);
        let ver_str = old_version.to_string();
        let app = Router::new()
            .route(
                "/api/auth/method",
                get(|| async { Json(json!({"mode": "local"})) }),
            )
            .route(
                "/api/handshake",
                get(|| async {
                    Json(json!({
                        "ok": true,
                        "protocol": {"name": "holon-control", "version": 1},
                        "auth": {"mode": "bearer", "required": true},
                        "capabilities": ["agents.list", "agents.state", "tui.remote"],
                        "runtime": {
                            "default_agent": "default",
                            "workspace_dir": "/tmp",
                            "home_dir": "/tmp",
                            "listen": "127.0.0.1:7878",
                            "advertise_url": null
                        }
                    }))
                }),
            )
            .route(
                "/api/control/runtime/status",
                get(move || {
                    status_counter.fetch_add(1, Ordering::SeqCst);
                    let ver = ver_str.clone();
                    async move {
                        Json(json!({
                            "ok": true,
                            "healthy": true,
                            "pid": 123,
                            "home_dir": "/tmp",
                            "socket_path": "/tmp/s",
                            "http_addr": "127.0.0.1:7878",
                            "started_at": "2026-12-24T00:00:00Z",
                            "config_fingerprint": "fp",
                            "product_version": ver,
                            "control_protocol_version": proto_ver
                        }))
                    }
                }),
            )
            .route(
                "/api/control/agents/{agent_id}/prompt",
                post(move || {
                    prompt_counter.fetch_add(1, Ordering::SeqCst);
                    async { StatusCode::BAD_GATEWAY }
                }),
            )
            .route(
                "/api/control/agents/{agent_id}/enqueue",
                post(move || {
                    let posts_ref = Arc::clone(&posts_ref);
                    async move {
                        posts_ref.fetch_add(1, Ordering::SeqCst);
                        Json(json!({"enqueued": true}))
                    }
                }),
            );
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let prof_name = format!("old-{label}");
        home.add_token_profile(
            &prof_name,
            &format!("http://127.0.0.1:{}", addr.port()),
            &format!("tok-{label}"),
            "t",
        )?;
        for args in [
            vec!["--profile", &prof_name, "agent", "send", B, "no fallback"],
            vec![
                "--profile",
                &prof_name,
                "agent",
                "invoke",
                "--agent",
                B,
                "no fallback",
            ],
        ] {
            let out = home
                .command(None, "operator_instruction", &args)
                .output()
                .await?;
            assert!(!out.status.success());
            assert!(out.stdout.is_empty());
            assert!(String::from_utf8_lossy(&out.stderr).contains("cross-node"));
        }
        let args = ["--profile", &prof_name, "prompt", "--agent", B, "hi"];
        let refused = home
            .command(Some(A), "runtime_instruction", &args)
            .output()
            .await?;
        assert!(!refused.status.success());
        assert!(String::from_utf8_lossy(&refused.stderr).contains("upgrade"));
        assert_eq!(status_reads.load(Ordering::SeqCst), 1);
        assert_eq!(prompt_posts.load(Ordering::SeqCst), 0);
        // Without a declaration an older server is usable. Never retry a
        // write after a gateway error with an unknown delivery outcome.
        let uncertain = home
            .command(None, "operator_instruction", &args)
            .output()
            .await?;
        assert!(!uncertain.status.success());
        assert!(String::from_utf8_lossy(&uncertain.stderr).contains("uncertain"));
        assert_eq!(status_reads.load(Ordering::SeqCst), 1);
        assert_eq!(prompt_posts.load(Ordering::SeqCst), 1);
        if label == "dirty" {
            // Enqueue has its own, earlier compatibility baseline.
            server.abort();
            continue;
        }
        let out = home
            .command(
                None,
                "operator_instruction",
                &[
                    "--profile",
                    &prof_name,
                    "agent",
                    "enqueue",
                    "--agent",
                    B,
                    "should not send",
                ],
            )
            .output()
            .await?;
        server.abort();
        assert!(
            !out.status.success(),
            "old daemon `{label}` must reject remote agent enqueue"
        );
        assert_eq!(
            enqueue_posts.load(Ordering::SeqCst),
            0,
            "old daemon `{label}` must receive ZERO enqueue POSTs"
        );
        let err_msg = String::from_utf8_lossy(&out.stderr);
        assert!(
            err_msg.contains("v0.64.0-beta.20261224"),
            "expected upgrade guidance for `{label}`, got: {err_msg}"
        );
    }

    Ok(())
}

#[tokio::test]
async fn remote_events_stream_and_tail_reconnect_resume_strictly_and_never_cross_nodes(
) -> Result<()> {
    let local = NodeFixture::spawn(LOCAL_TOKEN).await?;
    let home = CliHome::new(&local.base, LOCAL_TOKEN)?;

    #[derive(Clone)]
    struct MockSseState {
        event_calls: Arc<Mutex<Vec<String>>>,
        conv_calls: Arc<Mutex<Vec<String>>>,
        write_calls: Arc<AtomicUsize>,
        epoch_flip: bool,
    }

    async fn events_sse(
        State(state): State<MockSseState>,
        headers: HeaderMap,
        req: Request<Body>,
    ) -> Response {
        assert_eq!(
            headers.get("authorization").and_then(|v| v.to_str().ok()),
            Some("Bearer stream-token")
        );
        let query = req.uri().query().unwrap_or("").to_string();
        let attempt = {
            let mut calls = state.event_calls.lock().unwrap();
            calls.push(query);
            calls.len()
        };
        let (seq, epoch, text) = if attempt == 1 {
            (1u64, "epoch-1", "first")
        } else if state.epoch_flip {
            (2u64, "epoch-2", "mismatched")
        } else {
            (2u64, "epoch-1", "second")
        };
        let payload = json!({
            "id": format!("ev_{seq}"),
            "event_seq": seq,
            "event_log_epoch": epoch,
            "ts": "2026-12-25T00:00:00Z",
            "agent_id": B,
            "type": "test_event",
            "payload": {"step": text}
        });
        let body = format!("id: {seq}\nevent: test_event\ndata: {payload}\n\n");
        Response::builder()
            .status(StatusCode::OK)
            .header("content-type", "text/event-stream")
            .header(
                holon::types::runtime_event::EVENT_CONTRACT_VERSION_HEADER,
                holon::types::runtime_event::RUNTIME_EVENT_CONTRACT_VERSION.to_string(),
            )
            .body(Body::from(body))
            .unwrap()
    }

    async fn conv_sse(State(state): State<MockSseState>, req: Request<Body>) -> Response {
        let query = req.uri().query().unwrap_or("").to_string();
        let attempt = {
            let mut calls = state.conv_calls.lock().unwrap();
            calls.push(query);
            calls.len()
        };
        let body = if attempt == 1 {
            // Emit batch 1 cleanly (checkpoint cp-1), then start batch 2 WITHOUT checkpoint and drop!
            let b1_begin = json!({
                "type": "batch_begin", "batch_id": "b1", "through_seq": 10,
                "schema_version": holon::domain::conversation::CONVERSATION_SCHEMA_VERSION,
                "query_version": holon::domain::conversation::CONVERSATION_QUERY_VERSION,
                "runtime_id": "rt-remote", "event_log_epoch": "epoch-1", "visibility_scope_id": "vis-1"
            });
            let b1_act = json!({
                "type": "activity_upsert", "turn_id": "t1",
                "activity": {
                    "kind": "assistant", "id": "a1", "revision": 1, "summary": "chunk-1",
                    "key": {"event_seq": 10, "activity_id": "a1"}
                }
            });
            let b1_cp = json!({
                "type": "checkpoint", "batch_id": "b1", "through_seq": 10,
                "event_log_epoch": "epoch-1", "visibility_scope_id": "vis-1", "checkpoint": "cp-1"
            });
            let partial_begin = json!({
                "type": "batch_begin", "batch_id": "b2-partial", "through_seq": 11,
                "schema_version": holon::domain::conversation::CONVERSATION_SCHEMA_VERSION,
                "query_version": holon::domain::conversation::CONVERSATION_QUERY_VERSION,
                "runtime_id": "rt-remote", "event_log_epoch": "epoch-1", "visibility_scope_id": "vis-1"
            });
            let partial_act = json!({
                "type": "activity_upsert", "turn_id": "t1",
                "activity": {
                    "kind": "assistant", "id": "a-partial", "revision": 1, "summary": "SHOULD-NOT-COMMIT",
                    "key": {"event_seq": 11, "activity_id": "a-partial"}
                }
            });
            format!(
                "data: {b1_begin}\n\ndata: {b1_act}\n\ndata: {b1_cp}\n\ndata: {partial_begin}\n\ndata: {partial_act}\n\n"
            )
        } else {
            // After reconnect with `after=cp-1`, emit clean batch 2 with checkpoint cp-2.
            let b2_begin = json!({
                "type": "batch_begin", "batch_id": "b2", "through_seq": 12,
                "schema_version": holon::domain::conversation::CONVERSATION_SCHEMA_VERSION,
                "query_version": holon::domain::conversation::CONVERSATION_QUERY_VERSION,
                "runtime_id": "rt-remote", "event_log_epoch": "epoch-1", "visibility_scope_id": "vis-1"
            });
            let b2_act = json!({
                "type": "activity_upsert", "turn_id": "t1",
                "activity": {
                    "kind": "assistant", "id": "a2", "revision": 1, "summary": "chunk-2",
                    "key": {"event_seq": 12, "activity_id": "a2"}
                }
            });
            let b2_cp = json!({
                "type": "checkpoint", "batch_id": "b2", "through_seq": 12,
                "event_log_epoch": "epoch-1", "visibility_scope_id": "vis-1", "checkpoint": "cp-2"
            });
            format!("data: {b2_begin}\n\ndata: {b2_act}\n\ndata: {b2_cp}\n\n")
        };
        Response::builder()
            .status(StatusCode::OK)
            .header("content-type", "text/event-stream")
            .body(Body::from(body))
            .unwrap()
    }

    let compact_agent_json: Value = reqwest::Client::new()
        .get(format!("{}/api/agents/{B}?detail=compact", local.base))
        .bearer_auth(LOCAL_TOKEN)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;

    let spawn_mock = |epoch_flip: bool, compact_agent: Value| async move {
        let state = MockSseState {
            event_calls: Arc::new(Mutex::new(Vec::new())),
            conv_calls: Arc::new(Mutex::new(Vec::new())),
            write_calls: Arc::new(AtomicUsize::new(0)),
            epoch_flip,
        };
        let app = Router::new()
            .route("/api/auth/method", get(|| async { Json(json!({"mode": "local"})) }))
            .route(
                "/api/handshake",
                get(|| async {
                    Json(json!({
                        "ok": true,
                        "protocol": {"name": "holon-control", "version": 1},
                        "auth": {"mode": "bearer", "required": true},
                        "capabilities": ["agents.list", "agents.state", "tui.remote", "agents.conversation-read.v1"],
                        "runtime": {
                            "default_agent": "default",
                            "workspace_dir": "/tmp",
                            "home_dir": "/tmp",
                            "listen": "127.0.0.1:7878",
                            "advertise_url": null
                        }
                    }))
                }),
            )
            .route(
                "/api/agents/{id}",
                get(move || {
                    let payload = compact_agent.clone();
                    async move { Json(payload) }
                }),
            )
            .route(
                "/api/agents/{id}/briefs",
                get(|| async { Json(json!([])) }),
            )
            .route(
                "/api/agents/{id}/conversation",
                get(|| async {
                    Json(json!({
                        "schema_version": holon::domain::conversation::CONVERSATION_SCHEMA_VERSION,
                        "query_version": holon::domain::conversation::CONVERSATION_QUERY_VERSION,
                        "runtime_id": "rt-remote",
                        "event_log_epoch": "epoch-1",
                        "visibility_scope_id": "vis-1",
                        "snapshot_cursor": "cp-0",
                        "turns": [],
                        "active_turns": [],
                        "has_more": false
                    }))
                }),
            )
            .route("/api/agents/{id}/conversation/stream", get(conv_sse))
            .route("/api/agents/{id}/events/stream", get(events_sse))
            .route(
                "/api/control/agents/{id}/create",
                post(|State(s): State<MockSseState>| async move {
                    s.write_calls.fetch_add(1, Ordering::SeqCst);
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({"ok": false, "error": "ambiguous backend failure"})),
                    )
                        .into_response()
                }),
            )
            .with_state(state.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://127.0.0.1:{}", addr.port()), state, handle)
    };

    // 1. Clean SSE reconnect for `events stream` + `tail --follow`, and no retry on ambiguous write!
    let (mock_url, mock_state, mock_handle) = spawn_mock(false, compact_agent_json.clone()).await;
    home.add_token_profile("sse-node", &mock_url, "sse-tok", "stream-token")?;
    local.reset_requests();

    let ev_out = home
        .command(
            None,
            "operator_instruction",
            &[
                "--profile",
                "sse-node",
                "events",
                "stream",
                "--agent",
                B,
                "--max-events",
                "2",
            ],
        )
        .output()
        .await?;
    assert!(
        ev_out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&ev_out.stderr)
    );
    let lines: Vec<Value> = String::from_utf8_lossy(&ev_out.stdout)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["event_seq"], 1);
    assert_eq!(lines[1]["event_seq"], 2);
    let calls = mock_state.event_calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 2);
    assert!(
        calls[1].contains("after_seq=1"),
        "expected reconnect with after_seq=1, got {:?}",
        calls
    );
    assert_eq!(local.requests(), 0);

    // `tail --include-progress --follow --max-events 2`: drops partial batch on disconnect,
    // reconnects from `after=cp-1`, emits chunk-1 + chunk-2 and end cursor cp-2.
    let tail_out = home
        .command(
            None,
            "operator_instruction",
            &[
                "--profile",
                "sse-node",
                "tail",
                "--agent",
                B,
                "--include-progress",
                "--follow",
                "--max-events",
                "2",
                "--timeout-ms",
                "5000",
            ],
        )
        .output()
        .await?;
    assert!(
        tail_out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&tail_out.stderr)
    );
    let tail_stdout = String::from_utf8_lossy(&tail_out.stdout);
    assert!(tail_stdout.contains("chunk-1"));
    assert!(tail_stdout.contains("chunk-2"));
    assert!(!tail_stdout.contains("SHOULD-NOT-COMMIT"));
    assert!(tail_stdout.contains("\"cursor\":\"cp-2\""));
    let conv_calls = mock_state.conv_calls.lock().unwrap().clone();
    assert!(
        conv_calls.iter().any(|q| q.contains("after=cp-1")),
        "expected tail reconnect from cp-1, got {:?}",
        conv_calls
    );
    assert_eq!(local.requests(), 0);

    // Non-idempotent write failure does NOT auto-retry (request count == 1) and advises inspection.
    let write_fail = home
        .command(
            None,
            "operator_instruction",
            &["--profile", "sse-node", "agent", "create", "w1"],
        )
        .output()
        .await?;
    assert!(!write_fail.status.success());
    assert_eq!(mock_state.write_calls.load(Ordering::SeqCst), 1);
    let write_err = String::from_utf8_lossy(&write_fail.stderr);
    assert!(
        write_err.contains("do not blindly retry"),
        "expected non-retry guidance, got: {write_err}"
    );
    mock_handle.abort();

    // 2. Epoch mismatch across reconnect MUST fail explicitly (never silently restart/skip).
    let (flip_url, _flip_state, flip_handle) = spawn_mock(true, compact_agent_json).await;
    home.add_token_profile("sse-flip", &flip_url, "sse-flip-tok", "stream-token")?;
    let flip_out = home
        .command(
            None,
            "operator_instruction",
            &[
                "--profile",
                "sse-flip",
                "events",
                "stream",
                "--agent",
                B,
                "--max-events",
                "2",
            ],
        )
        .output()
        .await?;
    flip_handle.abort();
    assert!(!flip_out.status.success());
    let flip_err = String::from_utf8_lossy(&flip_out.stderr);
    assert!(
        flip_err.contains("epoch changed"),
        "expected epoch mismatch diagnostic, got: {flip_err}"
    );

    // Brief yield to ensure clean shutdown of spawned tasks.
    tokio::time::sleep(Duration::from_millis(10)).await;
    Ok(())
}
