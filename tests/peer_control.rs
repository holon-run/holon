//! Peer control contract: real CLI + client and direct HTTP against the same isolated router.
mod support;

use anyhow::Result;
use axum::{routing::post, Json, Router};
use holon::{
    host::RuntimeHost,
    memory::rebuild_memory_index,
    types::{
        AuthorityClass, MessageBody, MessageEnvelope, MessageKind, MessageOrigin, Priority,
        HOLON_CALLER_AGENT_ID_ENV, HOLON_CALLER_AGENT_ID_HEADER, HOLON_CALLER_AUTHORITY_CLASS_ENV,
    },
};
use reqwest::{Client, Method, RequestBuilder, StatusCode};
use serde_json::Value;
use support::{spawn_server_with_config, TestConfigBuilder, TestServerHandle};
use tokio::process::Command;

const A: &str = "peer-a";
const B: &str = "peer-b";
const CALLERS: [Option<&str>; 3] = [None, Some(A), Some(B)];
const TOKEN: &str = "peer-test-token";

struct Fixture {
    host: RuntimeHost,
    base: String,
    _server: TestServerHandle,
    home: tempfile::TempDir,
    http: Client,
}

impl Fixture {
    async fn new() -> Result<Self> {
        let mut config = TestConfigBuilder::new()
            .with_control_token(TOKEN)
            .build_retained();
        support::persist_reload_config(&mut config)?;
        let (host, base, server) = spawn_server_with_config(config).await?;
        for id in [A, B] {
            host.create_named_agent(id, None).await?;
        }
        Ok(Self {
            host,
            base,
            _server: server,
            home: tempfile::tempdir()?,
            http: Client::new(),
        })
    }

    fn command(&self, caller: Option<&str>, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_holon"));
        cmd.env_clear()
            .env("HOME", self.home.path())
            .env("HOLON_HOME", self.home.path())
            .env("HOLON_HTTP_ADDR", self.base.trim_start_matches("http://"))
            .env("HOLON_CONTROL_TOKEN", TOKEN)
            .env("HOLON_AGENT_ID", "default")
            .env("HOLON_MODEL", "openai/gpt-5.4")
            .current_dir(self.home.path())
            .kill_on_drop(true)
            .args(args);
        if let Some(id) = caller {
            cmd.env(HOLON_CALLER_AGENT_ID_ENV, id)
                .env(HOLON_CALLER_AUTHORITY_CLASS_ENV, "runtime_instruction");
        }
        cmd
    }

    async fn cli(&self, caller: Option<&str>, args: &[&str]) -> Result<Value> {
        let out = self.command(caller, args).output().await?;
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(serde_json::from_slice(&out.stdout)?)
    }

    fn request(&self, caller: Option<&str>, method: Method, path: &str) -> RequestBuilder {
        let mut request = self
            .http
            .request(method, format!("{}/api/{path}", self.base));
        if let Some(id) = caller {
            request = request.header(HOLON_CALLER_AGENT_ID_HEADER, id);
        }
        request
    }

    async fn get(&self, caller: Option<&str>, path: &str) -> Result<Value> {
        Ok(self
            .request(caller, Method::GET, path)
            .bearer_auth(TOKEN)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    }

    async fn post(&self, caller: Option<&str>, path: &str, body: &Value) -> Result<Value> {
        Ok(self
            .request(caller, Method::POST, path)
            .bearer_auth(TOKEN)
            .json(body)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    }

    async fn post_status(
        &self,
        caller: Option<&str>,
        path: &str,
        body: &Value,
    ) -> Result<(StatusCode, Value)> {
        let response = self
            .request(caller, Method::POST, path)
            .bearer_auth(TOKEN)
            .json(body)
            .send()
            .await?;
        let status = response.status();
        Ok((status, response.json().await?))
    }
}

#[tokio::test]
async fn malformed_declaration_is_not_an_absent_caller() -> Result<()> {
    let f = Fixture::new().await?;
    let out = f
        .command(Some("bad/id"), &["inbox", "status", "--agent", B])
        .output()
        .await?;
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains(HOLON_CALLER_AGENT_ID_ENV));
    let path = "control/agents/peer-b/inbox/status";
    for req in [
        f.request(Some("bad/id"), Method::GET, path),
        f.request(Some(A), Method::GET, path)
            .header(HOLON_CALLER_AGENT_ID_HEADER, B),
    ] {
        assert_eq!(
            req.bearer_auth(TOKEN).send().await?.status(),
            StatusCode::BAD_REQUEST
        );
    }
    for caller in CALLERS {
        assert_eq!(
            f.request(caller, Method::GET, path).send().await?.status(),
            StatusCode::UNAUTHORIZED
        );
    }
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn credential_modes_preserve_admission_across_callers() -> Result<()> {
    use std::{fs, os::unix::fs::PermissionsExt};
    let f = Fixture::new().await?;
    let running = f.host.config().home_dir.clone();
    // The test router skips the CLI serve startup that normally owns this lease.
    let lease = holon::runtime_db::RuntimeDbLock::try_lock(
        f.host.config().runtime_db_maintenance_lock_path(),
    )?;
    f.host.adopt_runtime_db_maintenance_lease(lease).await?;
    let stopped = f.home.path();
    let gh = stopped.join("gh");
    fs::write(
        &gh,
        "#!/bin/sh\nprintf '%s\\n' \"$MOCK_TOKEN\"\nprintf '%s\\n' \"$MOCK_TOKEN\" >&2\n",
    )?;
    fs::set_permissions(gh, fs::Permissions::from_mode(0o700))?;
    let sentinel = "synthetic-credential-marker";
    for offline in [false, true] {
        let mut empty = f.command(None, &["config", "credentials"]);
        if offline {
            empty.arg("--offline");
        }
        let out = empty
            .env("HOLON_HOME", if offline { stopped } else { &running })
            .args(["set", B, "--kind", "bearer_token", "--material", ""])
            .output()
            .await?;
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("non-empty material or fields"));
        let mut malformed = f.command(Some("bad/id"), &["config", "credentials"]);
        if offline {
            malformed.arg("--offline");
        }
        let out = malformed.arg("list").output().await?;
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains(HOLON_CALLER_AGENT_ID_ENV));
        for caller in CALLERS {
            for operation in [
                &["import", "--from", "gh", B][..],
                &["set", B, "--kind", "bearer_token", "--material", sentinel][..],
                &["list"][..],
                &["remove", B][..],
            ] {
                for allow in [false, true] {
                    let mut cmd = f.command(caller, &["config", "credentials"]);
                    let home = if offline && allow { stopped } else { &running };
                    cmd.env("HOLON_HOME", home)
                        .env("RUST_LOG", "debug")
                        .env("PATH", stopped)
                        .env("MOCK_TOKEN", sentinel);
                    if offline {
                        cmd.arg("--offline");
                    } else if !allow {
                        cmd.env("HOLON_CONTROL_TOKEN", "wrong");
                    }
                    let store = home.join("credentials.json");
                    let before = fs::read(&store).ok();
                    let out = cmd.args(operation).output().await?;
                    let stderr = String::from_utf8_lossy(&out.stderr);
                    assert!(!stderr.contains(sentinel));
                    assert!(!String::from_utf8_lossy(&out.stdout).contains(sentinel));
                    assert_eq!(
                        out.status.success(),
                        allow,
                        "offline={offline}, caller={caller:?}, op={}: {stderr}",
                        operation[0]
                    );
                    if !allow {
                        assert!(
                            stderr.contains(if offline {
                                "exclusive ownership"
                            } else {
                                "HTTP 401"
                            }),
                            "{stderr}"
                        );
                        assert!(before == fs::read(store).ok());
                    } else {
                        assert!(stderr.contains(&format!("caller={caller:?}")));
                        let data: Value = serde_json::from_slice(&out.stdout)?;
                        if operation[0] == "list" {
                            assert_eq!(data[0]["profile"], B);
                        } else {
                            assert_eq!(data["credential"]["profile"], B);
                            assert_eq!(data["credential"]["configured"], operation[0] != "remove");
                            assert_eq!(
                                data["applied_via"],
                                if offline {
                                    "offline_store"
                                } else {
                                    "daemon_api"
                                }
                            );
                        }
                    }
                }
            }
        }
    }
    let audit = f
        .host
        .runtime_db()
        .audit_events()
        .range(None, None, None, false, 1000)?;
    assert!(!audit.is_empty());
    assert!(!serde_json::to_string(&audit)?.contains(sentinel));
    Ok(())
}

#[tokio::test]
async fn credential_mutations_do_not_fall_back_or_retry() -> Result<()> {
    use axum::{routing::get, Json, Router};
    use std::sync::{Arc, Mutex};
    let f = Fixture::new().await?;
    let home = f.home.path();
    let store = home.join("credentials.json");
    let sentinel = "synthetic-unknown-outcome";
    let args = [
        "config",
        "credentials",
        "set",
        B,
        "--kind",
        "bearer_token",
        "--material",
        sentinel,
    ];
    let mismatch = f.command(Some(A), &args).output().await?;
    assert!(!mismatch.status.success());
    assert!(String::from_utf8_lossy(&mismatch.stderr).contains("does not match"));
    assert!(!store.exists());
    let mut config = f.get(None, "control/runtime/config").await?;
    config["config_file_path"] = serde_json::to_value(holon::config::persisted_config_path(home))?;
    for (status, diagnostic) in [
        (StatusCode::NOT_FOUND, "HTTP 404"),
        (StatusCode::OK, "commit outcome unknown"),
        (StatusCode::BAD_GATEWAY, "commit outcome unknown"),
    ] {
        let writes = Arc::new(Mutex::new(Vec::new()));
        let seen = writes.clone();
        let probe = config.clone();
        let router = Router::new()
            .route(
                "/api/control/runtime/config",
                get(move || async move { Json(probe) }),
            )
            .fallback(
                move |method: Method, headers: axum::http::HeaderMap| async move {
                    seen.lock()
                        .unwrap()
                        .push((method, headers.get(HOLON_CALLER_AGENT_ID_HEADER).cloned()));
                    (status, sentinel)
                },
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let task = tokio::spawn(async move { axum::serve(listener, router).await });
        let out = f
            .command(Some(A), &args)
            .env("HOLON_HTTP_ADDR", addr.to_string())
            .output()
            .await?;
        task.abort();
        assert!(!out.status.success());
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!stderr.contains(sentinel));
        assert!(out.stdout.is_empty());
        assert!(stderr.contains(diagnostic), "{stderr}");
        assert_eq!(
            *writes.lock().unwrap(),
            vec![(Method::PUT, Some(A.parse()?))]
        );
        assert!(!store.exists());
    }
    Ok(())
}

#[tokio::test]
async fn u1_explicit_views_and_defaults() -> Result<()> {
    let f = Fixture::new().await?;
    for (child, parent) in [("child-a", A), ("child-b", B), ("grandchild-b", "child-b")] {
        f.host
            .create_public_named_agent(child, None, Some(parent), None)
            .await?;
    }
    let before = f.host.workspace_entries()?.len();
    for caller in CALLERS {
        let parent = f.cli(caller, &["agent", "list", "--parent", B]).await?;
        for entries in [parent, f.get(caller, "agents/list?parent=peer-b").await?] {
            let entries = entries.as_array().unwrap();
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0]["identity"]["agent_id"], "child-b");
        }
        let scoped = f.cli(caller, &["workspace", "list", "--agent", B]).await?;
        assert_eq!(scoped["agent_id"], B);
        assert_eq!(
            scoped,
            f.get(caller, "control/workspaces?agent=peer-b").await?
        );
        let all = f.cli(caller, &["workspace", "list", "--all"]).await?;
        assert!(all["agent_id"].is_null());
        assert_eq!(all, f.get(caller, "control/workspaces?all=true").await?);
        for (path, status) in [
            ("control/workspaces?agent=", 400),
            ("control/workspaces?agent=missing", 404),
            ("control/workspaces?all=true&agent=peer-b", 400),
        ] {
            let response = f
                .request(caller, Method::GET, path)
                .bearer_auth(TOKEN)
                .send()
                .await?;
            assert_eq!(response.status(), status);
            assert!(!response.text().await?.contains("workspace_anchor"));
        }
        assert_eq!(
            f.request(caller, Method::GET, "control/workspaces?all=true")
                .bearer_auth("invalid")
                .send()
                .await?
                .status(),
            401
        );
    }
    assert_eq!(f.cli(Some(A), &["workspace", "list"]).await?["agent_id"], A);
    for (caller, child) in [(A, "child-a"), (B, "child-b")] {
        let entries = f
            .cli(Some(caller), &["agent", "list", "--parent", "self"])
            .await?;
        assert_eq!(entries.as_array().unwrap().len(), 1);
        assert_eq!(entries[0]["identity"]["agent_id"], child);
    }
    for args in [
        &["workspace", "list"][..],
        &["agent", "list", "--parent", "self"],
    ] {
        assert!(!f.command(None, args).output().await?.status.success());
    }
    assert_eq!(f.host.workspace_entries()?.len(), before);
    Ok(())
}

#[tokio::test]
async fn u2_timezone_targets_only_b() -> Result<()> {
    let f = Fixture::new().await?;
    let a = "control/agents/peer-a/timezone";
    let b = "control/agents/peer-b/timezone";
    let before = f.get(None, a).await?;
    let original = f.get(None, b).await?;
    for caller in CALLERS {
        assert_eq!(
            f.cli(caller, &["agent", "timezone", "get"]).await?["agent_id"],
            caller.unwrap_or("default")
        );
        assert_eq!(
            f.cli(caller, &["agent", "timezone", "get", B]).await?,
            original
        );
        f.cli(caller, &["agent", "timezone", "set", "Asia/Tokyo", B])
            .await?;
        let changed = f.get(caller, b).await?;
        assert_eq!(changed["effective_timezone"], "Asia/Tokyo");
        for (token, zone, status) in [(TOKEN, "not/a_zone", 400), ("invalid", "UTC", 401)] {
            let response = f
                .request(caller, Method::POST, b)
                .bearer_auth(token)
                .json(&serde_json::json!({"timezone":zone}))
                .send()
                .await?;
            assert_eq!(response.status(), status);
            assert_eq!(f.get(None, b).await?, changed);
        }
        f.cli(caller, &["agent", "timezone", "clear", B]).await?;
        assert_eq!(f.get(None, b).await?, original);
        assert_eq!(f.get(None, a).await?, before);
    }
    Ok(())
}

#[tokio::test]
async fn u3_inbox_ack_scopes_the_shared_event_to_b() -> Result<()> {
    use holon_inbox::{
        BindingKind, BindingScope, BindingSpec, BindingStatus, BusinessKeys, IncomingEvent,
        NotifyPolicy, Receipt, WakeClass,
    };
    use serde_json::json;
    for caller in CALLERS {
        let f = Fixture::new().await?;
        f.host.mount_inbox().await?;
        let (a_id, b_id) = f
            .host
            .with_inbox(|store| {
                let now = chrono::Utc::now();
                let mut first_ids = Vec::new();
                for id in [A, B] {
                    let config = if id == B {
                        json!({"filters": {
                            "receive": {"include": {"event_name": ["notice", "chat"]}},
                            "wake": {"include": {"event_name": ["notice"]}}
                        }})
                    } else {
                        json!({})
                    };
                    let binding = store.upsert_binding(
                        &BindingSpec {
                            binding_id: id.into(),
                            owner_agent_id: id.into(),
                            kind: BindingKind::ExternalTrigger,
                            notify_policy: if id == A {
                                NotifyPolicy::Quiet
                            } else {
                                NotifyPolicy::Coalesced
                            },
                            quiet_window_ms: 0,
                            max_hold_ms: 0,
                            status: BindingStatus::Active,
                            config,
                        },
                        now,
                    )?;
                    for event in ["notice", "excluded", "chat"] {
                        let receipt = store.ingest(
                            BindingScope {
                                owner_agent_id: id,
                                binding_id: id,
                                generation: binding.generation,
                            },
                            IncomingEvent {
                                external_event_id: Some(event),
                                business_keys: BusinessKeys::from_plugin(
                                    Some("v1:github:github.com:42:pr:7"),
                                    None,
                                ),
                                source: "fixture",
                                event_name: event,
                                subject: None,
                                group_key: Some("same"),
                                wake_class: WakeClass::Immediate,
                                summary: "shared",
                                provenance: &json!({}),
                                occurred_at: now,
                                payload: None,
                            },
                            now,
                        )?;
                        if id == B && event == "excluded" {
                            assert_eq!(receipt, Receipt::Filtered);
                        } else {
                            let Receipt::Inserted(entry) = receipt else {
                                panic!("expected {event} for {id}")
                            };
                            if event == "notice" {
                                first_ids.push(entry.entry_id);
                            }
                        }
                    }
                }
                // B's chat is readable, but only the notice can trigger a wake.
                let due = store.list_due_agent_wakes(now)?;
                assert_eq!(due.len(), 1);
                assert_eq!(due[0].owner_agent_id, B);
                assert_eq!(due[0].eligible_wake_position, 1);
                assert_eq!(due[0].through_position, 2);
                let [a, b]: [_; 2] = first_ids.try_into().unwrap();
                Ok((a, b))
            })
            .await?;
        let b = "control/agents/peer-b/inbox";
        assert_eq!(
            f.get(caller, &format!("{b}/status")).await?["unread_count"],
            2
        );
        for path in [
            "entries",
            "context?position=1",
            "lookup?entity_key=v1:github:github.com:42:pr:7",
        ] {
            let value = f.get(caller, &format!("{b}/{path}")).await?;
            let entries = value["entries"].as_array().unwrap();
            assert_eq!(entries.len(), 2, "{path}");
            for (row, event) in entries.iter().zip(["notice", "chat"]) {
                let entry = row.get("latest").unwrap_or(row);
                assert_eq!(entry["owner_agent_id"], B);
                assert_eq!(entry["event_name"], event);
            }
        }
        assert_eq!(
            f.request(caller, Method::GET, &format!("{b}/entries/{a_id}"))
                .bearer_auth(TOKEN)
                .send()
                .await?
                .status(),
            404
        );
        f.cli(caller, &["inbox", "read", &b_id, "--agent", B])
            .await?;
        f.cli(caller, &["inbox", "ack", "--agent", B, "--id", &b_id])
            .await?;
        assert_eq!(
            f.get(None, &format!("{b}/status")).await?["unread_count"],
            1
        );
        f.cli(
            caller,
            &["inbox", "read", "--ack-through", "2", "--agent", B],
        )
        .await?;
        assert_eq!(
            f.get(None, &format!("{b}/status")).await?["unread_count"],
            0
        );
        assert_eq!(
            f.get(None, "control/agents/peer-a/inbox/status").await?["unread_count"],
            3
        );
        for path in [
            "control/agents/peer-b/connectors",
            "control/agents/peer-b/inbox/subscriptions",
        ] {
            assert_eq!(f.get(caller, path).await?, f.get(None, path).await?);
        }
    }
    Ok(())
}

#[tokio::test]
async fn u4_trigger_and_webhook_require_target_policy() -> Result<()> {
    use holon::types::{
        AgentCapabilityFamily, AgentCapabilityPolicyRecord, AgentCapabilityPolicyRule,
        AgentPolicyEffect,
    };
    let f = Fixture::new().await?;
    f.host.mount_inbox().await?;
    let policy = |id: &str, revision, effect| {
        f.host
            .runtime_db()
            .agent_canonical_relations()
            .upsert_capability_policy(&AgentCapabilityPolicyRecord {
                agent_id: id.into(),
                revision,
                rules: vec![AgentCapabilityPolicyRule {
                    family: AgentCapabilityFamily::ExternalTrigger,
                    effect,
                }],
                created_at: chrono::Utc::now(),
            })
    };
    policy(A, 1, AgentPolicyEffect::Deny)?;
    policy(B, 1, AgentPolicyEffect::Allow)?;
    f.host.unload_runtime(B).await;
    let hooks = "control/agents/peer-b/inbox/webhooks";
    f.get(Some(A), hooks).await?;
    assert!(f.host.try_get_loaded_runtime(B).await.is_none());
    let paths = [
        (Method::POST, "reset-callback"),
        (Method::POST, "external-triggers/ensure"),
        (Method::GET, "external-triggers"),
        (Method::POST, "external-triggers/revoke"),
        (Method::POST, "inbox/webhooks/ensure"),
        (Method::GET, "inbox/webhooks"),
        (Method::POST, "inbox/webhooks/rotate"),
        (Method::POST, "inbox/webhooks/revoke"),
    ];
    for allowed in [true, false] {
        if !allowed {
            policy(A, 2, AgentPolicyEffect::Allow)?;
            policy(B, 2, AgentPolicyEffect::Deny)?;
            f.host.unload_runtime(B).await;
            assert!(f.host.try_get_loaded_runtime(B).await.is_none());
        }
        for caller in CALLERS {
            let out = f
                .command(caller, &["agent", "trigger", "status", "--agent", B])
                .output()
                .await?;
            assert_eq!(
                out.status.success(),
                allowed,
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            for (method, path) in &paths {
                let mut req = f
                    .request(
                        caller,
                        method.clone(),
                        &format!("control/agents/peer-b/{path}"),
                    )
                    .bearer_auth(TOKEN);
                if *method == Method::POST {
                    req = req.json(&serde_json::json!({}));
                }
                let response = req.send().await?;
                if allowed {
                    assert_eq!(response.status(), 200, "{path}");
                    if path.ends_with("ensure") {
                        assert_eq!(response.headers()["cache-control"], "no-store");
                    }
                    if *method == Method::GET {
                        assert!(!response.text().await?.contains("_url\":"));
                    }
                } else {
                    assert_eq!(response.status(), 403, "{path}");
                    assert_eq!(response.json::<Value>().await?["code"], "capability_denied");
                    assert!(f.host.try_get_loaded_runtime(B).await.is_none(), "{path}");
                }
            }
        }
    }
    Ok(())
}

#[tokio::test]
async fn u5_paused_target_requires_explicit_authenticated_recovery() -> Result<()> {
    use holon::{
        system::{WorkspaceAccessMode, WorkspaceProjectionKind},
        types::ProjectionRecoveryPause,
    };

    for caller in CALLERS {
        let f = Fixture::new().await?;
        let db = f.host.runtime_db();
        let runtime = f.host.get_operator_agent(B).await?;
        let project = f
            .host
            .ensure_workspace_entry(f.host.config().workspace_dir.clone())?;
        runtime.attach_workspace(&project).await?;
        runtime
            .enter_workspace(
                &project,
                WorkspaceProjectionKind::CanonicalRoot,
                WorkspaceAccessMode::SharedRead,
                Some(f.host.config().workspace_dir.clone()),
                None,
            )
            .await?;
        let old_work = runtime
            .create_work_item("old project".into(), None, None, vec![])
            .await?;
        assert_eq!(old_work.workspace_id, project.workspace_id);
        runtime.exit_workspace().await?;
        drop(runtime);
        f.host.unload_runtime(B).await;

        // Seed the durable AgentHome fallback after losing the project projection.
        let mut state = db.agent_states().latest(B)?.unwrap();
        state.projection_recovery_pause = Some(ProjectionRecoveryPause {
            old_workspace_id: project.workspace_id,
            old_execution_root_id: "missing-worktree".into(),
            reason: "workspace_projection_missing".into(),
            paused_at: chrono::Utc::now(),
            agent_home_confirmed_at: None,
        });
        db.agent_states().upsert_for_fixture(&state)?;

        let exit = |confirm: bool| {
            f.request(caller, Method::POST, "control/agents/peer-b/workspace/exit")
                .json(&serde_json::json!({"confirm_agent_home_recovery":confirm}))
        };
        assert_eq!(
            exit(true).bearer_auth("invalid").send().await?.status(),
            401
        );
        assert_eq!(
            db.agent_states()
                .latest(B)?
                .unwrap()
                .projection_recovery_pause,
            state.projection_recovery_pause
        );
        exit(false)
            .bearer_auth(TOKEN)
            .send()
            .await?
            .error_for_status()?;
        let paused = db.agent_states().latest(B)?.unwrap();
        assert_eq!(
            paused.projection_recovery_pause,
            state.projection_recovery_pause
        );
        let confirmed = exit(true)
            .bearer_auth(TOKEN)
            .send()
            .await?
            .error_for_status()?
            .json::<Value>()
            .await?;
        assert_eq!(confirmed["recovery_status"], "agent_home_confirmed");
        let after = db.agent_states().latest(B)?.unwrap();
        assert!(after
            .projection_recovery_pause
            .unwrap()
            .agent_home_confirmed_at
            .is_some());
        assert_eq!(after.active_workspace_entry, state.active_workspace_entry);
        assert_eq!(after.turn_index, state.turn_index);
        assert!(after.current_run_id.is_none());
        assert_eq!(db.work_items().latest(&old_work.id)?.unwrap(), old_work);
        let events = db.audit_events().range(Some(B), None, None, true, 50)?;
        let mut confirmations = events
            .iter()
            .filter(|e| e.kind == "projection_recovery_agent_home_confirmed");
        assert_eq!(
            confirmations.next().unwrap().data["operator"],
            "static_control_operator"
        );
        assert!(confirmations.next().is_none());
        f.get(caller, "control/agents/peer-b/timezone").await?;
    }
    Ok(())
}

#[tokio::test]
async fn u5_queue_and_recovery_do_not_bypass_admission_or_resource_state() -> Result<()> {
    let f = Fixture::new().await?;
    let path = "control/agents/peer-b/queue/dispositions";
    let before = f.get(None, path).await?;
    for caller in CALLERS {
        assert_eq!(
            f.cli(caller, &["queue", "dispositions", "--agent", B])
                .await?,
            before
        );
        for (resource, body) in [
            (
                "queue/dead-letters/missing/ack",
                serde_json::json!({"identity_incarnation":1}),
            ),
            ("quarantine/retry", serde_json::json!({})),
            (
                "workspace/exit",
                serde_json::json!({"confirm_agent_home_recovery":true}),
            ),
        ] {
            let url = format!("control/agents/peer-b/{resource}");
            let request = || f.request(caller, Method::POST, &url).json(&body);
            assert_eq!(request().bearer_auth("invalid").send().await?.status(), 401);
            let result = request().bearer_auth(TOKEN).send().await?;
            match resource {
                "quarantine/retry" => assert_eq!(
                    result.json::<Value>().await?["code"],
                    "agent_not_constructor_quarantined"
                ),
                "workspace/exit" => assert_eq!(
                    result.error_for_status()?.json::<Value>().await?["recovery_status"],
                    "projection_recovery_not_paused"
                ),
                _ => assert_eq!(result.status(), StatusCode::NOT_FOUND),
            }
        }
        assert_eq!(f.get(None, path).await?, before);
    }
    Ok(())
}

#[tokio::test]
async fn u5_workspace_management_preserves_offline_boundaries() -> Result<()> {
    let f = Fixture::new().await?;
    let dir = tempfile::tempdir()?;
    let ws = f.host.ensure_workspace_entry(dir.path().into())?;
    let running = f.host.config().home_dir.clone();
    // Hold the daemon maintenance lease on the running home so offline apply fails honestly.
    let lease = holon::runtime_db::RuntimeDbLock::try_lock(
        f.host.config().runtime_db_maintenance_lock_path(),
    )?;
    f.host.adopt_runtime_db_maintenance_lease(lease).await?;

    for caller in CALLERS {
        let repair = f
            .cli(
                caller,
                &["workspace", "repair", dir.path().to_str().unwrap()],
            )
            .await?;
        assert_eq!(repair["status"], "unchanged");
        for apply in [false, true] {
            let mut args = vec!["workspace", "reconcile", &ws.workspace_id];
            if apply {
                args.push("--apply");
            }
            let report = f.cli(caller, &args).await?;
            assert_eq!(report["applied"], apply);
            assert_eq!(report["workspace_id"], ws.workspace_id);
        }

        // OAuth commands are not caller-gated and record distinct caller provenance.
        let oauth_out = f
            .command(
                caller,
                &["config", "credentials", "oauth", "logout", "demo"],
            )
            .env("RUST_LOG", "debug")
            .output()
            .await?;
        let oauth_stderr = String::from_utf8_lossy(&oauth_out.stderr);
        assert!(oauth_out.status.success(), "{oauth_stderr}");
        assert!(
            oauth_stderr.contains(&format!("caller={caller:?}")),
            "{oauth_stderr}"
        );
        let oauth_json: Value = serde_json::from_slice(&oauth_out.stdout)?;
        assert_eq!(
            oauth_json,
            serde_json::json!({"profile": "demo", "kind": "oauth", "configured": false})
        );

        // Offline rearm still enforces the daemon maintenance lock across all callers.
        let rearm_locked = f
            .command(
                caller,
                &[
                    "debug",
                    "scheduler-recovery",
                    "--agent",
                    B,
                    "--apply",
                    "--rearm-task-result",
                    "synthetic",
                ],
            )
            .env("HOLON_HOME", &running)
            .output()
            .await?;
        assert!(!rearm_locked.status.success());
        let rearm_stderr = String::from_utf8_lossy(&rearm_locked.stderr);
        assert!(
            rearm_stderr.contains("requires holon serve to be stopped"),
            "{rearm_stderr}"
        );
        assert!(rearm_locked.stdout.is_empty());

        // Online HTTP and --package bindings remain rejected even with --confirm-binding.
        for (args, stdin_payload, expected_err) in [
            (
                &[
                    "config",
                    "credentials",
                    "set",
                    "online-pkg",
                    "--kind",
                    "api_key",
                    "--package",
                    "billing@1.0.0",
                    "--fields-json-stdin",
                    "--confirm-binding",
                ][..],
                r#"{"fields":{"clientId":"id","clientSecret":"sec"}}"#,
                "package binding requires local --offline mode",
            ),
            (
                &[
                    "config",
                    "credentials",
                    "set",
                    "online-http",
                    "--kind",
                    "api_key",
                    "--fields-json-stdin",
                    "--confirm-binding",
                ][..],
                r#"{"fields":{"appKey":"val"},"http_binding":{"target":"https://api.example.test/v1","auth":{"type":"headers","fields":[{"name":"appKey","sensitive":true}],"headers":[{"name":"X-App-Key","template":"{{appKey}}"}]}}}"#,
                "HTTP binding requires local --offline mode",
            ),
        ] {
            use tokio::io::AsyncWriteExt;
            let mut child = f
                .command(caller, args)
                .env("HOLON_HOME", &running)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()?;
            child
                .stdin
                .take()
                .expect("stdin")
                .write_all(stdin_payload.as_bytes())
                .await?;
            let out = child.wait_with_output().await?;
            assert!(!out.status.success());
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(stderr.contains(expected_err), "{stderr}");
            assert!(out.stdout.is_empty());
        }
    }
    Ok(())
}

/// Workspace state, switch, and worktree management commands (#5425).
/// Explicit target B is admitted and behaves identically with no declaration,
/// caller A declared, and caller B declared; malformed declarations fail
/// closed; invalid paths and unmerged branches keep the runtime protections.
#[tokio::test]
async fn u6_workspace_state_switch_and_worktree_commands_preserve_peer_target_semantics(
) -> Result<()> {
    let f = Fixture::new().await?;
    let repo = tempfile::tempdir()?;
    support::init_git_repo(repo.path())?;
    let attach = f
        .cli(
            None,
            &[
                "workspace",
                "attach",
                "--agent",
                B,
                repo.path().to_str().unwrap(),
            ],
        )
        .await?;
    let workspace_id = attach["workspace_id"].as_str().unwrap().to_string();
    assert_eq!(attach["agent_id"], B);

    // HTTP matrix: hold target B, operation, and initial state fixed; the
    // admission decision and business effect are identical for no
    // declaration, caller A, and caller B.
    for caller in CALLERS {
        let state = f
            .get(caller, &format!("control/agents/{B}/workspace/state"))
            .await?;
        assert_eq!(state["agent_id"], B);

        // Malformed input (two selectors) is rejected identically.
        let (status, _) = f
            .post_status(
                caller,
                &format!("control/agents/{B}/workspace/switch"),
                &serde_json::json!({
                    "workspace_id": workspace_id,
                    "path": repo.path().to_str().unwrap(),
                }),
            )
            .await?;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        // Permitted operations share one business effect: return to agent
        // home, then activate the canonical workspace root.
        let home = f
            .post(
                caller,
                &format!("control/agents/{B}/workspace/switch"),
                &serde_json::json!({ "workspace_id": "agent_home" }),
            )
            .await?;
        assert!(home["workspace_id"]
            .as_str()
            .unwrap()
            .starts_with("agent_home"));
        let canonical = f
            .post(
                caller,
                &format!("control/agents/{B}/workspace/switch"),
                &serde_json::json!({ "workspace_id": workspace_id }),
            )
            .await?;
        assert_eq!(canonical["workspace_id"], workspace_id);
        assert_eq!(canonical["projection_kind"], "canonical_root");
    }

    // Typed 4xx classification (review follow-up): known client precondition
    // failures surface as domain-classified errors, never 500 `runtime_error`.
    let (status, body) = f
        .post_status(
            None,
            &format!("control/agents/{B}/workspace/switch"),
            &serde_json::json!({ "workspace_id": "ws_missing" }),
        )
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["code"], "workspace_not_found");
    assert_eq!(body["domain"], "not_found");

    // A workspace attached to another agent is registered but not attached
    // to B: a state conflict instead of an internal error.
    let other_repo = tempfile::tempdir()?;
    support::init_git_repo(other_repo.path())?;
    let attach_other = f
        .cli(
            None,
            &[
                "workspace",
                "attach",
                "--agent",
                A,
                other_repo.path().to_str().unwrap(),
            ],
        )
        .await?;
    let other_workspace_id = attach_other["workspace_id"].as_str().unwrap().to_string();
    for (path, request, expected_status, expected_code) in [
        (
            format!("control/agents/{B}/workspace/switch"),
            serde_json::json!({ "workspace_id": &other_workspace_id }),
            StatusCode::CONFLICT,
            "workspace_not_attached",
        ),
        (
            format!("control/agents/{B}/worktrees"),
            serde_json::json!({
                "workspace_id": &other_workspace_id,
                "branch": "cls-unattached",
                "base_ref": "HEAD",
            }),
            StatusCode::CONFLICT,
            "workspace_not_attached",
        ),
        (
            format!("control/agents/{B}/worktrees"),
            serde_json::json!({
                "workspace_id": &workspace_id,
                "branch": "cls-missing-ref",
                "base_ref": "cls-no-such-ref",
            }),
            StatusCode::BAD_REQUEST,
            "worktree_base_ref_invalid",
        ),
        (
            format!("control/agents/{B}/worktrees/remove"),
            serde_json::json!({ "execution_root_id": "er_missing" }),
            StatusCode::NOT_FOUND,
            "execution_root_not_found",
        ),
    ] {
        let (status, body) = f.post_status(None, &path, &request).await?;
        assert_eq!(status, expected_status, "{path}: {body}");
        assert_eq!(body["code"], expected_code, "{path}: {body}");
    }

    // Unauthenticated requests are rejected before the control handlers.
    // POST routes carry a minimal well-formed body so the request passes
    // body extraction and reaches the auth layer instead of 415.
    for (method, path, body) in [
        (
            Method::GET,
            format!("control/agents/{B}/workspace/state"),
            None,
        ),
        (
            Method::POST,
            format!("control/agents/{B}/workspace/switch"),
            Some(serde_json::json!({ "workspace_id": "ws_missing" })),
        ),
        (
            Method::POST,
            format!("control/agents/{B}/worktrees"),
            Some(serde_json::json!({
                "workspace_id": "ws_missing",
                "branch": "cls-unauth",
                "base_ref": "HEAD",
            })),
        ),
        (
            Method::POST,
            format!("control/agents/{B}/worktrees/remove"),
            Some(serde_json::json!({ "execution_root_id": "er_missing" })),
        ),
    ] {
        let mut request = f.request(None, method, &path);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let status = request.send().await?.status();
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{path}");
    }

    // Omitted `--agent` in agent mode targets the declared caller itself,
    // and the default `--output auto` emits JSON on a non-tty pipe.
    let self_status = f.cli(Some(B), &["workspace", "status"]).await?;
    assert_eq!(self_status["agent_id"], B);

    // CLI end-to-end per caller: status -> worktree create -> list -> remove.
    for (index, caller) in CALLERS.into_iter().enumerate() {
        let status = f
            .cli(
                caller,
                &["workspace", "status", "--agent", B, "--output", "json"],
            )
            .await?;
        assert_eq!(status["agent_id"], B);
        assert_eq!(status["active"]["workspace_id"], workspace_id);

        let branch = format!("peer-ws-{index}");
        let created = f
            .cli(
                caller,
                &[
                    "workspace",
                    "worktree",
                    "create",
                    "--agent",
                    B,
                    "--workspace-id",
                    &workspace_id,
                    "--branch",
                    &branch,
                    "--base-ref",
                    "HEAD",
                ],
            )
            .await?;
        assert_eq!(created["created"], true);
        assert_eq!(created["activated"], true);
        let execution_root_id = created["execution_root_id"].as_str().unwrap().to_string();
        let worktree_path = created["worktree_path"].as_str().unwrap().to_string();

        // Default `workspace status` skips live `git status` (`last_cleanup` omitted),
        // while `--git-status --refresh` reports live clean working-tree evidence.
        let status_live_default = f
            .cli(
                caller,
                &["workspace", "status", "--agent", B, "--output", "json"],
            )
            .await?;
        let default_root = status_live_default["execution_roots"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["execution_root_id"] == execution_root_id)
            .expect("live worktree present in default workspace status");
        assert!(default_root["worktree"]["last_cleanup"].is_null());

        let status_live_git = f
            .cli(
                caller,
                &[
                    "workspace",
                    "status",
                    "--agent",
                    B,
                    "--git-status",
                    "--refresh",
                    "--output",
                    "json",
                ],
            )
            .await?;
        let git_root = status_live_git["execution_roots"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["execution_root_id"] == execution_root_id)
            .expect("live worktree present in --git-status workspace status");
        assert_eq!(git_root["worktree"]["last_cleanup"]["status"], "clean");

        let listed = f
            .cli(
                caller,
                &[
                    "workspace",
                    "worktree",
                    "list",
                    "--agent",
                    B,
                    "--output",
                    "json",
                ],
            )
            .await?;
        assert_eq!(listed["agent_id"], B);
        // `worktree list` reads the read-only worktree task summary route;
        // it summarizes worktree-backed tasks, not the worktree registry.
        let direct = f
            .get(caller, &format!("agents/{B}/worktree-summary"))
            .await?;
        assert_eq!(listed["summary"], direct["summary"]);

        // Unmerged-branch protection: a commit only on the worktree branch is
        // not merged, so delete-if-merged removes the registered worktree
        // while retaining the branch.
        support::git(
            std::path::Path::new(&worktree_path),
            &[
                "-c",
                "user.name=Holon Test",
                "-c",
                "user.email=holon@example.com",
                "commit",
                "--allow-empty",
                "-m",
                "unmerged peer-ws commit",
            ],
        )?;
        let removed = f
            .cli(
                caller,
                &[
                    "workspace",
                    "worktree",
                    "remove",
                    "--agent",
                    B,
                    "--execution-root-id",
                    &execution_root_id,
                    "--return-to",
                    "agent_home",
                    "--branch-policy",
                    "delete-if-merged",
                    "--merged-into",
                    "HEAD",
                ],
            )
            .await?;
        assert_eq!(removed["removed"], true);
        assert_eq!(removed["branch_deleted"], false);
        assert!(removed["branch_retained_reason"].as_str().is_some());

        let after_remove_default = f
            .cli(
                caller,
                &["workspace", "status", "--agent", B, "--output", "json"],
            )
            .await?;
        assert!(
            !after_remove_default["execution_roots"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["execution_root_id"] == execution_root_id),
            "inactive removed worktree tombstone must be omitted by default"
        );
        let after_remove_included = f
            .cli(
                caller,
                &[
                    "workspace",
                    "status",
                    "--agent",
                    B,
                    "--include-removed",
                    "--output",
                    "json",
                ],
            )
            .await?;
        let tombstone_row = after_remove_included["execution_roots"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["execution_root_id"] == execution_root_id)
            .expect("removed worktree tombstone must appear with --include-removed");
        assert!(tombstone_row["removed_at"].is_string());

        // Switch back to the canonical root so the next iteration starts from
        // the same state.
        let switched = f
            .cli(
                caller,
                &[
                    "workspace",
                    "switch",
                    "--agent",
                    B,
                    "--workspace-id",
                    &workspace_id,
                ],
            )
            .await?;
        assert_eq!(switched["workspace_id"], workspace_id);
    }

    // Text mode renders a human summary instead of JSON.
    let status_text = f
        .command(
            None,
            &["workspace", "status", "--agent", B, "--output", "text"],
        )
        .output()
        .await?;
    assert!(status_text.status.success());
    let status_text = String::from_utf8_lossy(&status_text.stdout);
    assert!(
        status_text.contains(&format!("agent {B} active workspace {workspace_id}")),
        "{status_text}"
    );
    let list_text = f
        .command(
            None,
            &[
                "workspace",
                "worktree",
                "list",
                "--agent",
                B,
                "--output",
                "text",
            ],
        )
        .output()
        .await?;
    assert!(list_text.status.success());
    assert!(!String::from_utf8_lossy(&list_text.stdout).trim().is_empty());

    // Invalid-path protections are admission-independent for target B.
    for caller in CALLERS {
        for (path, route) in [
            ("/definitely/not/a/directory", "workspace/switch"),
            ("/definitely/not/a/directory", "worktrees/remove"),
        ] {
            let (status, _) = f
                .post_status(
                    caller,
                    &format!("control/agents/{B}/{route}"),
                    &serde_json::json!({ "path": path }),
                )
                .await?;
            assert_eq!(status, StatusCode::BAD_REQUEST);
        }
    }
    let (relative_status, _) = f
        .post_status(
            None,
            &format!("control/agents/{B}/worktrees"),
            &serde_json::json!({
                "workspace_id": workspace_id,
                "branch": "never-created",
                "base_ref": "HEAD",
                "path": "relative/path",
            }),
        )
        .await?;
    assert_eq!(relative_status, StatusCode::BAD_REQUEST);

    // Real denial: an unknown explicit target is not found for any caller.
    for caller in CALLERS {
        let status = f
            .request(
                caller,
                Method::GET,
                "control/agents/missing-agent/workspace/state",
            )
            .bearer_auth(TOKEN)
            .send()
            .await?
            .status();
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    // Malformed caller context fails closed instead of falling back.
    let bad = f
        .command(Some("bad/id"), &["workspace", "status", "--agent", B])
        .output()
        .await?;
    assert!(!bad.status.success());
    assert!(String::from_utf8_lossy(&bad.stderr).contains(HOLON_CALLER_AGENT_ID_ENV));
    for req in [
        f.request(
            Some("bad/id"),
            Method::GET,
            &format!("control/agents/{B}/workspace/state"),
        ),
        f.request(
            Some(A),
            Method::GET,
            &format!("control/agents/{B}/workspace/state"),
        )
        .header(HOLON_CALLER_AGENT_ID_HEADER, B),
    ] {
        assert_eq!(
            req.bearer_auth(TOKEN).send().await?.status(),
            StatusCode::BAD_REQUEST
        );
    }
    Ok(())
}

#[tokio::test]
async fn offline_scheduler_recovery_rearm_preserves_parity_and_provenance_across_callers(
) -> Result<()> {
    use chrono::Utc;
    use holon::{
        config::AppConfig,
        runtime_db::{RuntimeDb, RuntimeDbLock},
        types::{
            execution_protocol::TaskRejoinSource,
            task_result_settlement::{TaskResultSettlementRecord, TaskResultSettlementState},
        },
    };

    fn seed_task_result_settlement(
        db_path: &std::path::Path,
        record: &TaskResultSettlementRecord,
    ) -> Result<()> {
        let conn = rusqlite::Connection::open(db_path)?;
        let payload = serde_json::to_string(record)?;
        let ts = |dt: chrono::DateTime<Utc>| dt.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true);
        conn.execute(
            "INSERT INTO task_result_settlements (
               result_identity, agent_id, task_id, message_id, work_item_id,
               rejoin_generation, parent_turn_id, state, activation_id, disposition,
               created_at, updated_at, admitted_at, settled_at, deferred_reason,
               deferred_at, next_recheck_at, payload_json, command_creation_id,
               recovery_epoch, recovery_attempts, last_recovery_root_attempt_id,
               last_recovery_admitted_at, recovery_paused_at, recovery_diagnostic_at
             ) VALUES (
               ?1, ?2, ?3, ?4, ?5,
               ?6, ?7, ?8, ?9, ?10,
               ?11, ?12, ?13, ?14, ?15,
               ?16, ?17, ?18, ?19,
               ?20, ?21, ?22,
               ?23, ?24, ?25
             )",
            rusqlite::params![
                record.result_identity,
                record.agent_id,
                record.task_id,
                record.message_id,
                record.work_item_id,
                record.rejoin_generation,
                record.source.parent_turn_id().unwrap_or(""),
                record.state.as_str(),
                record.activation_id,
                Option::<&str>::None,
                ts(record.created_at),
                ts(record.updated_at),
                record.admitted_at.map(ts),
                record.settled_at.map(ts),
                record.deferred_reason,
                record.deferred_at.map(ts),
                record.next_recheck_at.map(ts),
                payload,
                record.source.command_creation_id(),
                record.recovery_epoch,
                record.recovery_attempts,
                record.last_recovery_root_attempt_id,
                record.last_recovery_admitted_at.map(ts),
                record.recovery_paused_at.map(ts),
                record.recovery_diagnostic_at.map(ts),
            ],
        )?;
        Ok(())
    }

    fn make_record(identity: &str, paused: bool) -> TaskResultSettlementRecord {
        let now = Utc::now();
        TaskResultSettlementRecord {
            result_identity: identity.to_string(),
            agent_id: B.to_string(),
            task_id: format!("task-{identity}"),
            message_id: format!("msg-{identity}"),
            work_item_id: Some(format!("work-{identity}")),
            rejoin_generation: 1,
            source: TaskRejoinSource::ParentTurn {
                parent_turn_id: format!("turn-{identity}"),
            },
            task_status: "completed".to_string(),
            state: TaskResultSettlementState::PersistedPending,
            activation_id: None,
            disposition: None,
            created_at: now,
            updated_at: now,
            admitted_at: None,
            settled_at: None,
            deferred_reason: paused.then(|| "recovery_budget_exhausted".to_string()),
            deferred_at: paused.then_some(now),
            next_recheck_at: None,
            recovery_epoch: 0,
            recovery_attempts: if paused { 5 } else { 0 },
            last_recovery_root_attempt_id: paused.then(|| "root-5".to_string()),
            last_recovery_admitted_at: paused.then_some(now),
            recovery_paused_at: paused.then_some(now),
            recovery_diagnostic_at: None,
            source_projection: None,
            reply_projection: None,
        }
    }

    fn cmd_for_home(home: &std::path::Path, caller: Option<&str>, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_holon"));
        cmd.env_clear()
            .env("HOME", home)
            .env("HOLON_HOME", home)
            .env("HOLON_AGENT_ID", "default")
            .env("RUST_LOG", "debug")
            .current_dir(home)
            .kill_on_drop(true)
            .args(args);
        if let Some(id) = caller {
            cmd.env(HOLON_CALLER_AGENT_ID_ENV, id)
                .env(HOLON_CALLER_AUTHORITY_CLASS_ENV, "runtime_instruction");
        }
        cmd
    }

    let paused_id = "paused-result-b";
    let unpaused_id = "unpaused-result-b";

    // Malformed caller context fails closed without touching the database.
    let bad_dir = tempfile::tempdir()?;
    let bad_cfg =
        AppConfig::load_with_home_for_config_inspection(Some(bad_dir.path().to_path_buf()))?;
    let bad_db =
        RuntimeDb::open_and_migrate(bad_cfg.runtime_db_path(), bad_cfg.runtime_db_lock_path())?;
    drop(bad_db);
    seed_task_result_settlement(&bad_cfg.runtime_db_path(), &make_record(paused_id, true))?;
    let bad_out = cmd_for_home(
        bad_dir.path(),
        Some("bad/id"),
        &[
            "debug",
            "scheduler-recovery",
            "--agent",
            B,
            "--apply",
            "--rearm-task-result",
            paused_id,
            "--json",
        ],
    )
    .output()
    .await?;
    assert!(!bad_out.status.success());
    assert!(String::from_utf8_lossy(&bad_out.stderr).contains(HOLON_CALLER_AGENT_ID_ENV));

    for caller in CALLERS {
        let dir = tempfile::tempdir()?;
        let cfg = AppConfig::load_with_home_for_config_inspection(Some(dir.path().to_path_buf()))?;
        let db = RuntimeDb::open_and_migrate(cfg.runtime_db_path(), cfg.runtime_db_lock_path())?;
        drop(db);
        seed_task_result_settlement(&cfg.runtime_db_path(), &make_record(paused_id, true))?;
        seed_task_result_settlement(&cfg.runtime_db_path(), &make_record(unpaused_id, false))?;

        // Preview: omitted --agent defaults to caller in agent mode and default in operator mode.
        let default_preview = cmd_for_home(
            dir.path(),
            caller,
            &["debug", "scheduler-recovery", "--json"],
        )
        .output()
        .await?;
        assert!(
            default_preview.status.success(),
            "{}",
            String::from_utf8_lossy(&default_preview.stderr)
        );
        let default_json: Value = serde_json::from_slice(&default_preview.stdout)?;
        assert_eq!(
            default_json["report"]["agent_id"],
            caller.unwrap_or("default")
        );
        assert!(default_json["apply"].is_null());

        // Explicit --agent B preview is identical across callers.
        let explicit_preview = cmd_for_home(
            dir.path(),
            caller,
            &["debug", "scheduler-recovery", "--agent", B, "--json"],
        )
        .output()
        .await?;
        assert!(explicit_preview.status.success());
        let explicit_json: Value = serde_json::from_slice(&explicit_preview.stdout)?;
        assert_eq!(explicit_json["report"]["agent_id"], B);
        assert!(explicit_json["apply"].is_null());

        // Ineligible cases: missing identity & mismatched owner fail identically across callers.
        for (target, id, expected_err) in [
            (B, "missing-id", "not found"),
            (A, paused_id, "owner mismatch"),
        ] {
            let out = cmd_for_home(
                dir.path(),
                caller,
                &[
                    "debug",
                    "scheduler-recovery",
                    "--agent",
                    target,
                    "--apply",
                    "--no-backup",
                    "--rearm-task-result",
                    id,
                    "--json",
                ],
            )
            .output()
            .await?;
            assert!(!out.status.success());
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(stderr.contains(expected_err), "{stderr}");
        }

        // Unpaused record is not eligible: changed == 0 identically across callers.
        let noop = cmd_for_home(
            dir.path(),
            caller,
            &[
                "debug",
                "scheduler-recovery",
                "--agent",
                B,
                "--apply",
                "--no-backup",
                "--rearm-task-result",
                unpaused_id,
                "--json",
            ],
        )
        .output()
        .await?;
        assert!(
            noop.status.success(),
            "{}",
            String::from_utf8_lossy(&noop.stderr)
        );
        let noop_json: Value = serde_json::from_slice(&noop.stdout)?;
        assert_eq!(noop_json["apply"]["changed"], 0);
        assert_eq!(noop_json["apply"]["backup_created"], false);

        // Busy maintenance lock blocks apply identically across callers.
        {
            let _lock = RuntimeDbLock::try_lock(cfg.runtime_db_maintenance_lock_path())?;
            let busy = cmd_for_home(
                dir.path(),
                caller,
                &[
                    "debug",
                    "scheduler-recovery",
                    "--agent",
                    B,
                    "--apply",
                    "--rearm-task-result",
                    paused_id,
                    "--json",
                ],
            )
            .output()
            .await?;
            assert!(!busy.status.success());
            assert!(String::from_utf8_lossy(&busy.stderr)
                .contains("requires holon serve to be stopped"));
        }

        // Eligible paused record for target B succeeds identically across callers,
        // creates verified backup, updates state, and records distinct provenance.
        let applied = cmd_for_home(
            dir.path(),
            caller,
            &[
                "debug",
                "scheduler-recovery",
                "--agent",
                B,
                "--apply",
                "--rearm-task-result",
                paused_id,
                "--json",
            ],
        )
        .output()
        .await?;
        let stderr = String::from_utf8_lossy(&applied.stderr);
        assert!(applied.status.success(), "{stderr}");
        assert!(stderr.contains(&format!("caller={caller:?}")), "{stderr}");
        let json: Value = serde_json::from_slice(&applied.stdout)?;
        assert_eq!(json["report"]["agent_id"], B);
        assert_eq!(json["apply"]["changed"], 1);
        assert_eq!(json["apply"]["backup_created"], true);
        assert_eq!(json["apply"]["backup_policy"], "required");
        let pending = json["report"]["pending_task_results"]
            .as_array()
            .expect("pending_task_results");
        let rearmed = pending
            .iter()
            .find(|item| item["result_identity"] == paused_id)
            .expect("rearmed record present");
        assert_eq!(rearmed["recovery_epoch"], 1);
        assert_eq!(rearmed["recovery_attempts"], 0);
        assert!(rearmed["recovery_paused_at"].is_null());

        // Audit event records target agent and distinct caller provenance.
        let db = RuntimeDb::open_for_scheduler_recovery(
            cfg.runtime_db_path(),
            cfg.runtime_db_lock_path(),
        )?;
        let events = db.audit_events().range(Some(B), None, None, false, 100)?;
        let rearm_event = events
            .iter()
            .find(|event| event.kind == "task_result_recovery_rearmed")
            .expect("task_result_recovery_rearmed audit event");
        assert_eq!(rearm_event.data["agent_id"], B);
        assert_eq!(rearm_event.data["result_identity"], paused_id);
        assert_eq!(rearm_event.data["recovery_epoch"], 1);
        assert_eq!(
            rearm_event.data["caller"],
            match caller {
                Some(id) => serde_json::json!(id),
                None => Value::Null,
            }
        );
    }
    Ok(())
}

#[tokio::test]
async fn timer_get_preserves_peer_target_across_callers_and_fails_closed() -> Result<()> {
    let f = Fixture::new().await?;
    let created_a = f
        .cli(
            None,
            &[
                "timer",
                "create",
                "--agent",
                A,
                "--after-ms",
                "600000",
                "--title",
                "Timer A",
            ],
        )
        .await?;
    let created_b = f
        .cli(
            None,
            &[
                "timer",
                "create",
                "--agent",
                B,
                "--after-ms",
                "600000",
                "--title",
                "Timer B",
            ],
        )
        .await?;
    let a_id = created_a["id"].as_str().expect("timer A id").to_string();
    let b_id = created_b["id"].as_str().expect("timer B id").to_string();
    let http_a = f.get(None, &format!("agents/{A}/timers/{a_id}")).await?;
    let http_b = f.get(None, &format!("agents/{B}/timers/{b_id}")).await?;
    assert_eq!(http_a["agent_id"], A);
    assert_eq!(http_b["agent_id"], B);

    for caller in CALLERS {
        assert_eq!(
            f.cli(caller, &["timer", "get", &a_id, "--agent", A])
                .await?,
            http_a
        );
        assert_eq!(
            f.cli(caller, &["timer", "get", &b_id, "--agent", B])
                .await?,
            http_b
        );
    }
    assert_eq!(f.cli(Some(A), &["timer", "get", &a_id]).await?, http_a);
    assert_eq!(f.cli(Some(B), &["timer", "get", &b_id]).await?, http_b);
    for output in ["auto", "json"] {
        assert_eq!(
            f.cli(
                Some(A),
                &["timer", "get", &b_id, "--agent", B, "--output", output]
            )
            .await?,
            http_b,
            "output={output}"
        );
    }
    let text = f
        .command(
            Some(A),
            &["timer", "get", &b_id, "--agent", B, "--output", "text"],
        )
        .output()
        .await?;
    assert_eq!(
        text.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&text.stderr)
    );
    assert!(text.stderr.is_empty());
    let text = String::from_utf8_lossy(&text.stdout);
    assert!(text.contains(&format!("id: {b_id}")), "{text}");
    assert!(text.contains(&format!("agent_id: {B}")), "{text}");
    assert!(text.contains("status: active"), "{text}");
    assert!(text.contains("title: Timer B"), "{text}");

    let missing = f
        .command(Some(A), &["timer", "get", "timer-missing", "--agent", B])
        .output()
        .await?;
    assert_eq!(missing.status.code(), Some(1));
    assert!(missing.stdout.is_empty());
    let error: Value = serde_json::from_slice(&missing.stderr)?;
    assert_eq!(error["code"], "timer_not_found");
    assert_eq!(error["retryable"], false);
    assert_eq!(error["details"]["status"], 404);
    assert!(error["message"]
        .as_str()
        .is_some_and(|message| message.contains("timer-missing")));

    for caller in ["bad/id", "", " \t"] {
        let out = f
            .command(Some(caller), &["timer", "get", &a_id, "--agent", B])
            .output()
            .await?;
        assert_eq!(out.status.code(), Some(1), "caller={caller:?}");
        assert!(out.stdout.is_empty());
        let error: Value = serde_json::from_slice(&out.stderr)?;
        assert_eq!(error["code"], "invalid_caller_context", "caller={caller:?}");
        assert_eq!(error["retryable"], false);
        assert!(error["message"]
            .as_str()
            .is_some_and(|message| message.contains("HOLON_CALLER_AGENT_ID")));
    }
    let mut missing_authority = f.command(None, &["timer", "get", &a_id, "--agent", B]);
    missing_authority.env(HOLON_CALLER_AGENT_ID_ENV, A);
    let out = missing_authority.output().await?;
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    let error: Value = serde_json::from_slice(&out.stderr)?;
    assert_eq!(error["code"], "invalid_caller_context");
    Ok(())
}

fn seed_memory_message(agent_id: &str, id: &str, text: &str) -> MessageEnvelope {
    let mut message = MessageEnvelope::new(
        agent_id,
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: Some("operator:test".into()),
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text { text: text.into() },
    );
    message.id = id.into();
    message
}

#[tokio::test]
async fn memory_commands_preserve_peer_scope_and_read_only_contract() -> Result<()> {
    let f = Fixture::new().await?;
    let default_agent = "default";
    f.host.create_named_agent(default_agent, None).await?;
    for agent in [default_agent, A, B] {
        let runtime = f.host.get_or_create_agent(agent).await?;
        runtime.storage().append_message(&seed_memory_message(
            agent,
            &format!("msg-memory-cli-{agent}"),
            &format!("memorycli5424 sentinel owned by {agent}"),
        ))?;
        rebuild_memory_index(runtime.storage(), None)?;
    }
    let sentinel = "memorycli5424";
    let ref_a = format!("message:msg-memory-cli-{A}");
    let ref_b = format!("message:msg-memory-cli-{B}");
    let ref_default = format!("message:msg-memory-cli-{default_agent}");

    // Operator mode without --agent keeps the /api/search default scope.
    let http_operator = f
        .post(None, "search", &serde_json::json!({"query": sentinel}))
        .await?;
    let cli_operator = f.cli(None, &["memory", "search", sentinel]).await?;
    assert_eq!(cli_operator, http_operator);
    assert!(cli_operator["results"]
        .as_array()
        .expect("operator results")
        .iter()
        .all(|result| result["agent_id"] == default_agent));

    // Agent mode defaults to caller-only instead of the configured default.
    let http_caller_a = f
        .post(
            Some(A),
            "search",
            &serde_json::json!({"query": sentinel, "agent_ids": [A]}),
        )
        .await?;
    let cli_caller_a = f.cli(Some(A), &["memory", "search", sentinel]).await?;
    assert_eq!(cli_caller_a, http_caller_a);
    assert_eq!(cli_caller_a["results"][0]["source_ref"], ref_a.as_str());
    assert!(cli_caller_a["results"]
        .as_array()
        .expect("caller results")
        .iter()
        .all(|result| result["agent_id"] == A));

    // Explicit --agent B is identical across operator, caller A, and caller B
    // contexts and never appends the caller to the requested scope.
    let http_explicit_b = f
        .post(
            None,
            "search",
            &serde_json::json!({"query": sentinel, "agent_ids": [B]}),
        )
        .await?;
    for caller in CALLERS {
        let cli = f
            .cli(caller, &["memory", "search", sentinel, "--agent", B])
            .await?;
        assert_eq!(cli, http_explicit_b, "caller={caller:?}");
        let results = cli["results"].as_array().expect("explicit results");
        assert_eq!(results.len(), 1, "caller={caller:?}");
        assert_eq!(
            results[0]["source_ref"],
            ref_b.as_str(),
            "caller={caller:?}"
        );
        assert!(results.iter().all(|result| result["agent_id"] == B));
    }

    // Filters map to the HTTP request fields and preserve the HTTP payload.
    let http_filtered = f
        .post(
            Some(A),
            "search",
            &serde_json::json!({
                "query": sentinel,
                "agent_ids": [B],
                "types": ["message"],
                "limit": 5,
                "include_all_workspaces": true
            }),
        )
        .await?;
    let cli_filtered = f
        .cli(
            Some(A),
            &[
                "memory",
                "search",
                sentinel,
                "--agent",
                B,
                "--type",
                "message",
                "--limit",
                "5",
                "--include-all-workspaces",
                "--output",
                "json",
            ],
        )
        .await?;
    assert_eq!(cli_filtered, http_filtered);
    assert_eq!(cli_filtered["limit"], 5);

    // Repeated --agent selects exactly the listed agents and never appends the
    // declared caller.
    let http_multi = f
        .post(
            Some(A),
            "search",
            &serde_json::json!({"query": sentinel, "agent_ids": [default_agent, B]}),
        )
        .await?;
    let cli_multi = f
        .cli(
            Some(A),
            &[
                "memory",
                "search",
                sentinel,
                "--agent",
                default_agent,
                "--agent",
                B,
            ],
        )
        .await?;
    assert_eq!(cli_multi, http_multi);
    let multi_results = cli_multi["results"].as_array().expect("multi results");
    assert_eq!(multi_results.len(), 2);
    assert!(multi_results
        .iter()
        .all(|result| result["agent_id"] == default_agent || result["agent_id"] == B));
    assert!(!multi_results.iter().any(|result| result["agent_id"] == A));

    // There is no all-agents flag.
    let all_agents = f
        .command(Some(A), &["memory", "search", sentinel, "--all-agents"])
        .output()
        .await?;
    assert_eq!(all_agents.status.code(), Some(2));
    assert!(all_agents.stdout.is_empty());
    assert!(String::from_utf8_lossy(&all_agents.stderr).contains("--all-agents"));

    // Output formats: json/auto match HTTP; text is human-readable and clean.
    let cli_json = f
        .cli(
            Some(A),
            &[
                "memory", "search", sentinel, "--agent", B, "--output", "json",
            ],
        )
        .await?;
    assert_eq!(cli_json, http_explicit_b);
    let text = f
        .command(
            Some(A),
            &[
                "memory", "search", sentinel, "--agent", B, "--output", "text",
            ],
        )
        .output()
        .await?;
    assert_eq!(
        text.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&text.stderr)
    );
    assert!(text.stderr.is_empty());
    let text = String::from_utf8_lossy(&text.stdout);
    assert!(text.contains(&format!("query: {sentinel}")), "{text}");
    assert!(text.contains(&format!("source_ref: {ref_b}")), "{text}");
    assert!(text.contains(&format!("agent_id: {B}")), "{text}");

    // Operator mode without --agent keeps the default-agent get target and
    // preserves the existing no-target HTTP behavior.
    let http_get_default = f
        .post(
            None,
            "memory/get",
            &serde_json::json!({"source_ref": ref_default}),
        )
        .await?;
    let cli_operator_get = f.cli(None, &["memory", "get", &ref_default]).await?;
    assert_eq!(cli_operator_get, http_get_default);
    assert_eq!(http_get_default["source_ref"], ref_default.as_str());
    assert_eq!(http_get_default["agent_id"], default_agent);
    assert!(http_get_default["content"]
        .as_str()
        .is_some_and(|content| content.contains(sentinel)));
    for caller in [Some(A), Some(B)] {
        let http = f
            .post(
                caller,
                "memory/get",
                &serde_json::json!({"source_ref": ref_default}),
            )
            .await?;
        assert_eq!(http, http_get_default, "no-target http caller={caller:?}");
    }

    // Agent mode without --agent reads the declared caller's own source, so a
    // non-default caller can fetch its own memory.
    let mut http_self = Vec::new();
    for (caller, owned_ref) in [(A, &ref_a), (B, &ref_b)] {
        let http = f
            .post(
                Some(caller),
                "memory/get",
                &serde_json::json!({"source_ref": owned_ref, "agent_id": caller}),
            )
            .await?;
        let cli = f.cli(Some(caller), &["memory", "get", owned_ref]).await?;
        assert_eq!(cli, http, "self caller={caller}");
        assert_eq!(cli["agent_id"], caller);
        assert_eq!(cli["source_ref"], owned_ref.as_str());
        http_self.push(http);
    }
    let http_get_a = http_self[0].clone();
    let http_get_b = http_self[1].clone();

    // Explicit --agent B is identical across operator, caller A, and caller B
    // contexts, both through the CLI and through direct HTTP declarations.
    for caller in CALLERS {
        let cli = f
            .cli(caller, &["memory", "get", &ref_b, "--agent", B])
            .await?;
        assert_eq!(cli, http_get_b, "get explicit caller={caller:?}");
        assert_eq!(cli["agent_id"], B, "get explicit caller={caller:?}");
        assert_eq!(
            cli["source_ref"],
            ref_b.as_str(),
            "get explicit caller={caller:?}"
        );
        let http = f
            .post(
                caller,
                "memory/get",
                &serde_json::json!({"source_ref": ref_b, "agent_id": B}),
            )
            .await?;
        assert_eq!(http, http_get_b, "get explicit http caller={caller:?}");
    }

    // Self-agent ownership: a valid target cannot read a source owned by
    // another agent, and the caller-only default cannot read a foreign source.
    for caller in CALLERS {
        let (status, body) = f
            .post_status(
                caller,
                "memory/get",
                &serde_json::json!({"source_ref": ref_a, "agent_id": B}),
            )
            .await?;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "wrong owner caller={caller:?}"
        );
        assert_eq!(body["code"], "not_found", "wrong owner caller={caller:?}");
    }
    let wrong_owner_cli = f
        .command(Some(A), &["memory", "get", &ref_a, "--agent", B])
        .output()
        .await?;
    assert_eq!(wrong_owner_cli.status.code(), Some(1));
    assert!(wrong_owner_cli.stdout.is_empty());
    let error: Value = serde_json::from_slice(&wrong_owner_cli.stderr)?;
    assert_eq!(error["code"], "not_found");
    assert_eq!(error["details"]["status"], 404);
    let caller_default_foreign = f
        .command(Some(A), &["memory", "get", &ref_b])
        .output()
        .await?;
    assert_eq!(caller_default_foreign.status.code(), Some(1));
    let error: Value = serde_json::from_slice(&caller_default_foreign.stderr)?;
    assert_eq!(error["code"], "not_found");
    assert_eq!(error["details"]["status"], 404);

    // Unknown targets error before reading any storage.
    let unknown_agent = "peer-missing-5424";
    let (status, body) = f
        .post_status(
            None,
            "memory/get",
            &serde_json::json!({"source_ref": ref_a, "agent_id": unknown_agent}),
        )
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["code"], "not_found");
    assert!(body["error"]
        .as_str()
        .is_some_and(|message| message.contains(unknown_agent)));
    let unknown_cli = f
        .command(None, &["memory", "get", &ref_a, "--agent", unknown_agent])
        .output()
        .await?;
    assert_eq!(unknown_cli.status.code(), Some(1));
    assert!(unknown_cli.stdout.is_empty());
    let error: Value = serde_json::from_slice(&unknown_cli.stderr)?;
    assert_eq!(error["code"], "not_found");
    assert_eq!(error["details"]["status"], 404);
    assert!(error["message"]
        .as_str()
        .is_some_and(|message| message.contains(unknown_agent)));

    let http_limited = f
        .post(
            None,
            "memory/get",
            &serde_json::json!({"source_ref": ref_b, "agent_id": B, "max_chars": 10}),
        )
        .await?;
    let cli_limited = f
        .cli(
            Some(A),
            &["memory", "get", &ref_b, "--agent", B, "--max-chars", "10"],
        )
        .await?;
    assert_eq!(cli_limited, http_limited);
    assert_eq!(cli_limited["truncated"], true);

    // max-chars boundary values accepted by the CLI map to the HTTP request.
    for max_chars in [1usize, 50_000] {
        let http = f
            .post(
                None,
                "memory/get",
                &serde_json::json!({
                    "source_ref": ref_b,
                    "agent_id": B,
                    "max_chars": max_chars
                }),
            )
            .await?;
        let cli = f
            .cli(
                Some(A),
                &[
                    "memory",
                    "get",
                    &ref_b,
                    "--agent",
                    B,
                    "--max-chars",
                    &max_chars.to_string(),
                ],
            )
            .await?;
        assert_eq!(cli, http, "max_chars={max_chars}");
    }

    let get_text = f
        .command(
            Some(A),
            &["memory", "get", &ref_b, "--agent", B, "--output", "text"],
        )
        .output()
        .await?;
    assert_eq!(
        get_text.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&get_text.stderr)
    );
    assert!(get_text.stderr.is_empty());
    let get_text = String::from_utf8_lossy(&get_text.stdout);
    assert!(
        get_text.contains(&format!("source_ref: {ref_b}")),
        "{get_text}"
    );
    assert!(get_text.contains(&format!("agent_id: {B}")), "{get_text}");
    assert!(get_text.contains(sentinel), "{get_text}");

    // Missing source_ref remains a structured 404 in JSON modes.
    let missing_ref = "message:msg-memory-cli-missing";
    let missing = f
        .command(Some(A), &["memory", "get", missing_ref, "--agent", B])
        .output()
        .await?;
    assert_eq!(missing.status.code(), Some(1));
    assert!(missing.stdout.is_empty());
    let error: Value = serde_json::from_slice(&missing.stderr)?;
    assert_eq!(error["code"], "not_found");
    assert_eq!(error["retryable"], false);
    assert_eq!(error["details"]["status"], 404);
    assert!(error["message"]
        .as_str()
        .is_some_and(|message| message.contains(missing_ref)));
    let missing_text = f
        .command(
            Some(A),
            &[
                "memory",
                "get",
                missing_ref,
                "--agent",
                B,
                "--output",
                "text",
            ],
        )
        .output()
        .await?;
    assert_eq!(missing_text.status.code(), Some(1));
    assert!(missing_text.stdout.is_empty());
    assert!(String::from_utf8_lossy(&missing_text.stderr).contains(missing_ref));

    // Malformed caller context fails closed before any request/activation.
    for args in [
        vec!["memory", "search", sentinel, "--agent", B],
        vec!["memory", "get", ref_default.as_str()],
        vec!["memory", "get", ref_b.as_str(), "--agent", B],
    ] {
        for caller in ["bad/id", "", " \t"] {
            let out = f.command(Some(caller), &args).output().await?;
            assert_eq!(out.status.code(), Some(1), "caller={caller:?}");
            assert!(out.stdout.is_empty(), "caller={caller:?}");
            let error: Value = serde_json::from_slice(&out.stderr)?;
            assert_eq!(error["code"], "invalid_caller_context", "caller={caller:?}");
            assert_eq!(error["retryable"], false, "caller={caller:?}");
            assert!(error["message"]
                .as_str()
                .is_some_and(|message| message.contains("HOLON_CALLER_AGENT_ID")));
        }
    }
    for args in [
        vec!["memory", "search", sentinel, "--agent", B],
        vec!["memory", "get", ref_b.as_str(), "--agent", B],
    ] {
        let mut missing_authority = f.command(None, &args);
        missing_authority.env(HOLON_CALLER_AGENT_ID_ENV, A);
        let out = missing_authority.output().await?;
        assert_eq!(out.status.code(), Some(1), "args={args:?}");
        assert!(out.stdout.is_empty(), "args={args:?}");
        let error: Value = serde_json::from_slice(&out.stderr)?;
        assert_eq!(error["code"], "invalid_caller_context", "args={args:?}");
    }

    // Empty query/source_ref fail closed locally with the HTTP bad_request code.
    for args in [
        vec!["memory", "search", "   "],
        vec!["memory", "get", "   "],
    ] {
        let out = f.command(Some(A), &args).output().await?;
        assert_eq!(out.status.code(), Some(1), "args={args:?}");
        assert!(out.stdout.is_empty(), "args={args:?}");
        let error: Value = serde_json::from_slice(&out.stderr)?;
        assert_eq!(error["code"], "bad_request", "args={args:?}");
    }

    // Read-only CLI calls must not cold-activate unloaded agents.
    for agent in [default_agent, A, B] {
        f.host.unload_runtime(agent).await;
        assert!(f.host.try_get_loaded_runtime(agent).await.is_none());
    }
    let ro_search = f
        .cli(Some(A), &["memory", "search", sentinel, "--agent", B])
        .await?;
    assert_eq!(ro_search, http_explicit_b);
    let ro_get_self = f.cli(Some(A), &["memory", "get", &ref_a]).await?;
    assert_eq!(ro_get_self, http_get_a);
    let ro_get_target = f
        .cli(Some(A), &["memory", "get", &ref_b, "--agent", B])
        .await?;
    assert_eq!(ro_get_target, http_get_b);
    for agent in [default_agent, A, B] {
        assert!(
            f.host.try_get_loaded_runtime(agent).await.is_none(),
            "agent {agent} was cold-activated by a read-only memory command"
        );
    }
    Ok(())
}

async fn spawn_legacy_memory_get_server(body: Value) -> Result<String> {
    let app = Router::new().route(
        "/api/memory/get",
        post(move || {
            let body = body.clone();
            async move { Json(body) }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok(addr.to_string())
}

#[tokio::test]
async fn memory_get_rejects_legacy_daemon_target_mismatch() -> Result<()> {
    let f = Fixture::new().await?;
    let sentinel = "legacy-memory-secret-5424";
    let legacy_body = serde_json::json!({
        "kind": "agent_memory_markdown",
        "source_ref": "agent_memory:self",
        "scope_kind": "agent",
        "agent_id": A,
        "title": "Self Memory",
        "content": sentinel,
        "truncated": false,
        "updated_at": "2026-01-01T00:00:00Z",
        "metadata": {}
    });
    let legacy_addr = spawn_legacy_memory_get_server(legacy_body.clone()).await?;

    // Old daemons ignore `agent_id` and return the default agent's content.
    // Explicit targets must fail closed before printing any response content.
    let mut explicit = f.command(
        Some(A),
        &[
            "memory",
            "get",
            "agent_memory:self",
            "--agent",
            B,
            "--output",
            "json",
        ],
    );
    explicit.env("HOLON_HTTP_ADDR", &legacy_addr);
    let out = explicit.output().await?;
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!stderr.contains(sentinel), "{stderr}");
    let error: Value = serde_json::from_slice(&out.stderr)?;
    assert_eq!(error["code"], "memory_get_target_mismatch");
    assert_eq!(error["retryable"], false);
    assert_eq!(error["details"]["expected_agent_id"], B);
    assert_eq!(error["details"]["actual_agent_id"], A);

    // The declared caller is the default target in agent mode, so the same
    // mismatch must also fail closed without an explicit `--agent`.
    let mut caller_default = f.command(Some(B), &["memory", "get", "agent_memory:self"]);
    caller_default.env("HOLON_HTTP_ADDR", &legacy_addr);
    let out = caller_default.output().await?;
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!stderr.contains(sentinel), "{stderr}");
    let error: Value = serde_json::from_slice(&out.stderr)?;
    assert_eq!(error["code"], "memory_get_target_mismatch");
    assert_eq!(error["details"]["expected_agent_id"], B);
    assert_eq!(error["details"]["actual_agent_id"], A);

    // Text mode is also checked before rendering.
    let mut text = f.command(
        Some(A),
        &[
            "memory",
            "get",
            "agent_memory:self",
            "--agent",
            B,
            "--output",
            "text",
        ],
    );
    text.env("HOLON_HTTP_ADDR", &legacy_addr);
    let out = text.output().await?;
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!stderr.contains(sentinel), "{stderr}");
    assert!(stderr.contains("does not match target"), "{stderr}");

    // Operator mode without a target keeps the existing no-target behavior.
    let mut operator = f.command(None, &["memory", "get", "agent_memory:self"]);
    operator.env("HOLON_HTTP_ADDR", &legacy_addr);
    let out = operator.output().await?;
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.stderr.is_empty());
    let body: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(body, legacy_body);

    // A response that omits `agent_id` is also rejected when a target exists.
    let mut missing_body = legacy_body.clone();
    missing_body
        .as_object_mut()
        .expect("legacy body")
        .remove("agent_id");
    let missing_addr = spawn_legacy_memory_get_server(missing_body).await?;
    let mut missing = f.command(
        Some(B),
        &["memory", "get", "agent_memory:self", "--output", "json"],
    );
    missing.env("HOLON_HTTP_ADDR", &missing_addr);
    let out = missing.output().await?;
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!stderr.contains(sentinel), "{stderr}");
    let error: Value = serde_json::from_slice(&out.stderr)?;
    assert_eq!(error["code"], "memory_get_target_mismatch");
    assert_eq!(error["details"]["expected_agent_id"], B);
    assert!(error["details"]["actual_agent_id"].is_null());

    // Explicit targets are normalized before comparison.
    let matching_body = serde_json::json!({
        "kind": "agent_memory_markdown",
        "source_ref": "agent_memory:self",
        "scope_kind": "agent",
        "agent_id": B,
        "title": "Self Memory",
        "content": sentinel,
        "truncated": false,
        "updated_at": "2026-01-01T00:00:00Z",
        "metadata": {}
    });
    let matching_addr = spawn_legacy_memory_get_server(matching_body.clone()).await?;
    let mut normalized = f.command(
        Some(A),
        &[
            "memory",
            "get",
            "agent_memory:self",
            "--agent",
            &format!(" {B} "),
            "--output",
            "json",
        ],
    );
    normalized.env("HOLON_HTTP_ADDR", &matching_addr);
    let out = normalized.output().await?;
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let body: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(body, matching_body);
    Ok(())
}
