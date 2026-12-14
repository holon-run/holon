//! `GET /agents/{agent_id}/model` regressions: output compatibility with the
//! full summary `.model`, lightweight read evidence, and error parity with the
//! status route.
use super::*;
use crate::types::{AgentIdentityRecord, AgentKind, AgentOwnership, AgentProfilePreset};
use axum::{
    body::{to_bytes, Body},
    http::{header::AUTHORIZATION, Request, StatusCode},
};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};
use tower::ServiceExt;
use tracing_subscriber::prelude::*;

const ID: &str = "model-http-fixture";
const HEAVY: &str = "model-http-fixture-heavy";
const MISSING: &str = "model-http-fixture-missing";

fn named_identity(agent_id: &str) -> AgentIdentityRecord {
    AgentIdentityRecord::new(
        agent_id,
        AgentKind::Named,
        crate::types::AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    )
}

async fn get(app: axum::routing::Router, uri: &str, token: bool) -> (StatusCode, Vec<u8>) {
    let mut builder = Request::builder().uri(uri);
    if token {
        builder = builder.header(AUTHORIZATION, "Bearer secret");
    }
    let response = app
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap()
        .to_vec();
    (status, body)
}

#[tokio::test]
async fn control_acp_model_records_requests_without_activating_agent() -> Result<()> {
    let (_home, host) = super::tests::control_token_test_host();
    let acp = "acp-model-http-fixture";
    let sibling = "acp-model-http-sibling";
    let native = "native-model-http-fixture";
    for (id, acp_driver) in [(acp, true), (sibling, true), (native, false)] {
        host.append_agent_identity(&named_identity(id))?;
        let mut state = override_fixture_state(id);
        if acp_driver {
            state.execution_driver.kind = crate::types::AgentExecutionDriverKind::Acp;
            state.execution_driver.harness_profile = Some("antigravity".into());
        }
        host.runtime_db()
            .agent_states()
            .upsert_for_fixture(&state)?;
    }
    let app = router(AppState::for_tcp(host.clone()));
    let post = |id: &str, request: Value, token: bool| {
        let app = app.clone();
        let mut builder = Request::post(format!("/api/control/agents/{id}/acp-model"))
            .header("content-type", "application/json");
        if token {
            builder = builder.header(AUTHORIZATION, "Bearer secret");
        }
        async move {
            app.oneshot(builder.body(Body::from(request.to_string())).unwrap())
                .await
                .unwrap()
                .status()
        }
    };
    let body = json!({"action": "set", "model_id": "native-harness-id"});
    assert_eq!(
        post(acp, body.clone(), false).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        post(native, body.clone(), true).await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(post(acp, body, true).await, StatusCode::OK);
    assert_eq!(
        post(acp, json!({"action": "set", "model_id": " "}), true).await,
        StatusCode::BAD_REQUEST
    );
    let read = |id: &str| {
        let route = format!("/api/agents/{id}/state");
        let app = app.clone();
        async move {
            let (status, body) = get(app, &route, true).await;
            assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
            serde_json::from_slice::<Value>(&body).unwrap()["agent"]["agent"]["acp_model"].clone()
        }
    };
    assert_eq!(
        read(acp).await,
        json!({
            "requested_model": "native-harness-id", "source": "agent", "attempt": "pending",
            "failure": null, "choices": [], "can_refresh_choices": true,
            "current_model": null, "last_confirmed_model": null
        })
    );
    assert_eq!(read(sibling).await["source"], "harness");
    host.runtime_db().transaction(|tx| {
        tx.execute_batch(
            "CREATE TRIGGER reject_test_acp_model
             BEFORE UPDATE ON acp_model_requests
             BEGIN SELECT RAISE(ABORT, 'fixture write failure'); END;",
        )?;
        Ok(())
    })?;
    assert_eq!(
        post(acp, json!({"action": "clear"}), true).await,
        StatusCode::INTERNAL_SERVER_ERROR
    );
    assert_eq!(read(acp).await["requested_model"], "native-harness-id");
    host.runtime_db().transaction(|tx| {
        tx.execute_batch("DROP TRIGGER reject_test_acp_model")?;
        Ok(())
    })?;
    for _ in 0..2 {
        assert_eq!(
            post(acp, json!({"action": "clear"}), true).await,
            StatusCode::OK
        );
    }
    assert_eq!(read(acp).await["source"], "harness");
    assert_eq!(
        post(
            acp,
            json!({"action": "set", "model_id": "old-incarnation"}),
            true
        )
        .await,
        StatusCode::OK
    );
    let mut recreated = named_identity(acp);
    recreated.incarnation += 1;
    host.append_agent_identity(&recreated)?;
    let mut state = override_fixture_state(acp);
    state.execution_driver.kind = crate::types::AgentExecutionDriverKind::Acp;
    state.execution_driver.harness_profile = Some("antigravity".into());
    host.runtime_db()
        .agent_states()
        .upsert_for_fixture(&state)?;
    assert_eq!(read(acp).await["source"], "harness");
    assert!(host.try_get_loaded_runtime(acp).await.is_none());
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn control_acp_model_refresh_probes_without_activating_or_mutating_agent_and_shares_cache(
) -> Result<()> {
    use crate::{
        config::{AppConfig, ControlAuthMode},
        provider::StubProvider,
    };
    use std::os::unix::fs::PermissionsExt;

    let home = tempfile::tempdir()?;
    let script_path = home.path().join("mock-acp-probe.py");
    let mode_file = home.path().join("probe-mode.txt");
    let count_file = home.path().join("probe-count.txt");
    let pid_file = home.path().join("probe-pid.txt");
    std::fs::write(&mode_file, "ok")?;
    std::fs::write(&count_file, "")?;
    std::fs::write(
        &script_path,
        r#"#!/usr/bin/env python3
import json, os, sys, time

mode_path = os.environ["MOCK_MODE_FILE"]
count_path = os.environ["MOCK_COUNT_FILE"]
pid_path = os.environ["MOCK_PID_FILE"]

with open(count_path, "a") as f:
    f.write("1\n")
with open(pid_path, "w") as f:
    f.write(str(os.getpid()))

mode = open(mode_path).read().strip()
if mode == "hang":
    time.sleep(60)
    sys.exit(0)
if mode == "fail":
    sys.stderr.write("mock auth failure\n")
    sys.exit(1)

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    req_id = msg.get("id")
    method = msg.get("method")
    if method == "initialize":
        resp = {
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": {},
                "agentInfo": {"name": "mock-acp", "version": "0.1.0"},
            },
        }
    elif method == "session/new":
        cwd = (msg.get("params") or {}).get("cwd", "")
        if not os.path.isdir(cwd):
            resp = {"jsonrpc": "2.0", "id": req_id, "error": {"code": -32602, "message": f"cwd does not exist: {cwd}"}}
            sys.stdout.write(json.dumps(resp) + "\n")
            sys.stdout.flush()
            continue
        if mode == "unadvertised":
            resp = {
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "sessionId": "probe-session-1",
                },
            }
            sys.stdout.write(json.dumps(resp) + "\n")
            sys.stdout.flush()
            continue
        if mode == "empty":
            options = []
        else:
            options = [
                {"value": "gemini-4-neon", "name": "Gemini 4 Neon"},
                {"value": "gemini-4-carbon", "name": "Gemini 4 Carbon"},
            ]
        resp = {
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "sessionId": "probe-session-1",
                "configOptions": [
                    {
                        "id": "model",
                        "type": "select",
                        "category": "model",
                        "currentValue": options[0]["value"] if options else "",
                        "options": options,
                    }
                ],
            },
        }
    else:
        resp = {"jsonrpc": "2.0", "id": req_id, "error": {"code": -32601, "message": "unused"}}
    sys.stdout.write(json.dumps(resp) + "\n")
    sys.stdout.flush()
"#,
    )?;
    std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755))?;

    let config_json = json!({
        "model": {"default": "openai/gpt-5.4"},
        "runtime": {
            "acp": {
                "profiles": {
                    "antigravity": {
                        "program": script_path.to_string_lossy(),
                        "env": {
                            "MOCK_MODE_FILE": mode_file.to_string_lossy(),
                            "MOCK_COUNT_FILE": count_file.to_string_lossy(),
                            "MOCK_PID_FILE": pid_file.to_string_lossy(),
                        }
                    }
                }
            }
        }
    });
    std::fs::write(
        home.path().join("config.json"),
        serde_json::to_string(&config_json)?,
    )?;
    let mut config = AppConfig::load_with_home(Some(home.path().to_path_buf()))?;
    config.control_token = Some("secret".into());
    config.control_auth_mode = ControlAuthMode::Required;
    let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done")))?;

    let acp = "acp-refresh-primary";
    let sibling = "acp-refresh-sibling";
    let native = "native-refresh-fixture";
    for (id, acp_driver) in [(acp, true), (sibling, true), (native, false)] {
        host.append_agent_identity(&named_identity(id))?;
        let mut state = override_fixture_state(id);
        if acp_driver {
            state.execution_driver.kind = crate::types::AgentExecutionDriverKind::Acp;
            state.execution_driver.harness_profile = Some("antigravity".into());
        }
        host.runtime_db()
            .agent_states()
            .upsert_for_fixture(&state)?;
    }

    let app = router(AppState::for_tcp(host.clone()));
    let read_acp_model = |id: &str| {
        let route = format!("/api/agents/{id}/state");
        let app = app.clone();
        async move {
            let (status, body) = get(app, &route, true).await;
            assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
            serde_json::from_slice::<Value>(&body).unwrap()["agent"]["agent"]["acp_model"].clone()
        }
    };
    let post_refresh = |id: &str, token: bool| {
        let app = app.clone();
        let mut builder = Request::post(format!("/api/control/agents/{id}/acp-model/refresh"))
            .header("content-type", "application/json");
        if token {
            builder = builder.header(AUTHORIZATION, "Bearer secret");
        }
        async move {
            let response = app
                .oneshot(builder.body(Body::empty()).unwrap())
                .await
                .unwrap();
            let status = response.status();
            let body = to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap()
                .to_vec();
            (status, body)
        }
    };

    // Reading state before refresh never spawns the harness implicitly.
    let initial = read_acp_model(acp).await;
    assert_eq!(initial["choices"], json!([]));
    assert_eq!(initial["can_refresh_choices"], json!(true));
    assert_eq!(std::fs::read_to_string(&count_file)?.lines().count(), 0);

    // Auth, driver, and missing-agent checks.
    assert_eq!(post_refresh(acp, false).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(post_refresh(native, true).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(post_refresh(MISSING, true).await.0, StatusCode::NOT_FOUND);

    // Successful refresh populates cache, shares across sibling, does not activate
    // or mutate agent session state, and leaves no orphan process.
    let (status, body) = post_refresh(acp, true).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let payload: Value = serde_json::from_slice(&body)?;
    assert_eq!(payload["ok"], json!(true));
    assert_eq!(payload["profile"], json!("antigravity"));
    assert_eq!(payload["choices"].as_array().unwrap().len(), 2);
    assert_eq!(std::fs::read_to_string(&count_file)?.lines().count(), 1);
    assert!(host.try_get_loaded_runtime(acp).await.is_none());
    let persisted_state = host.runtime_db().agent_states().latest(acp)?.unwrap();
    assert!(persisted_state.acp_session_state.is_none());

    for id in [acp, sibling] {
        let view = read_acp_model(id).await;
        assert_eq!(view["choices_source"], json!("cached"));
        assert_eq!(view["choices"][0]["id"], json!("gemini-4-neon"));
        assert_eq!(view["choices"][1]["id"], json!("gemini-4-carbon"));
    }

    async fn assert_pid_dead(path: &std::path::Path) {
        let pid: i32 = std::fs::read_to_string(path)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let mut dead = false;
        for _ in 0..80 {
            let alive = std::process::Command::new("kill")
                .args(["-0", &pid.to_string()])
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if !alive {
                dead = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(
            dead,
            "probe pid {pid} should be reaped with zero orphan process"
        );
    }
    assert_pid_dead(&pid_file).await;

    // Failed refresh returns 502 and preserves existing cached choices.
    std::fs::write(&mode_file, "fail")?;
    let (fail_status, _fail_body) = post_refresh(acp, true).await;
    assert_eq!(fail_status, StatusCode::BAD_GATEWAY);
    let preserved = read_acp_model(acp).await;
    assert_eq!(preserved["choices_source"], json!("cached"));
    assert_eq!(preserved["choices"].as_array().unwrap().len(), 2);
    assert_pid_dead(&pid_file).await;

    // Timeout and cancellation both reap the child process cleanly.
    std::fs::write(&mode_file, "hang")?;
    let timeout_err = host
        .refresh_operator_acp_model_choices_with_timeout(acp, std::time::Duration::from_millis(250))
        .await
        .expect_err("hanging probe must time out");
    assert!(
        timeout_err.to_string().contains("timed out"),
        "{timeout_err}"
    );
    assert_pid_dead(&pid_file).await;

    // Cancellation when the last waiter drops also reaps the child process.
    let prev_count = std::fs::read_to_string(&count_file)?.lines().count();
    let _ = tokio::time::timeout(
        std::time::Duration::from_millis(250),
        host.refresh_operator_acp_model_choices_with_timeout(
            acp,
            std::time::Duration::from_secs(10),
        ),
    )
    .await;
    assert!(std::fs::read_to_string(&count_file)?.lines().count() > prev_count);
    assert_pid_dead(&pid_file).await;

    // A probe whose session/new omits model advertisements must preserve existing
    // cached choices rather than treating omission as revocation.
    std::fs::write(&mode_file, "unadvertised")?;
    let (unadv_status, unadv_body) = post_refresh(acp, true).await;
    assert_eq!(
        unadv_status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&unadv_body)
    );
    let unadv_payload: Value = serde_json::from_slice(&unadv_body)?;
    assert_eq!(unadv_payload["choices"].as_array().unwrap().len(), 2);
    let after_unadv = read_acp_model(acp).await;
    assert_eq!(after_unadv["choices_source"], json!("cached"));
    assert_eq!(after_unadv["choices"].as_array().unwrap().len(), 2);
    assert_pid_dead(&pid_file).await;

    // Explicit empty refresh clears stale cached choices so revoked models never resurrect.
    std::fs::write(&mode_file, "empty")?;
    let (empty_status, empty_body) = post_refresh(acp, true).await;
    assert_eq!(
        empty_status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&empty_body)
    );
    let cleared = read_acp_model(acp).await;
    assert_eq!(cleared["choices"], json!([]));
    assert!(cleared.get("choices_source").is_none());
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn workspace_write_acp_agent_list_projects_cached_choices() -> Result<()> {
    use crate::{
        config::{AppConfig, ControlAuthMode},
        provider::StubProvider,
    };
    use std::os::unix::fs::PermissionsExt;

    let home = tempfile::tempdir()?;
    let script_path = home.path().join("mock-acp-sandbox.py");
    std::fs::write(
        &script_path,
        r#"#!/usr/bin/env python3
import json, sys
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    req_id = msg.get("id")
    method = msg.get("method")
    if method == "initialize":
        resp = {"jsonrpc": "2.0", "id": req_id, "result": {"protocolVersion": 1, "agentCapabilities": {}, "agentInfo": {"name": "mock", "version": "0.1"}}}
    elif method == "session/new":
        resp = {
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "sessionId": "probe-sb-1",
                "configOptions": [{
                    "id": "model",
                    "type": "select",
                    "category": "model",
                    "currentValue": "sandbox-model",
                    "options": [{"value": "sandbox-model", "name": "Sandbox Model"}],
                }],
            },
        }
    else:
        resp = {"jsonrpc": "2.0", "id": req_id, "error": {"code": -32601, "message": "unused"}}
    sys.stdout.write(json.dumps(resp) + "\n")
    sys.stdout.flush()
"#,
    )?;
    std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755))?;

    let config_json = json!({
        "model": {"default": "openai/gpt-5.4"},
        "runtime": {
            "acp": {
                "profiles": {
                    "antigravity": {
                        "program": script_path.to_string_lossy(),
                        "sandbox": "workspace_write"
                    }
                }
            }
        }
    });
    std::fs::write(
        home.path().join("config.json"),
        serde_json::to_string(&config_json)?,
    )?;
    let mut config = AppConfig::load_with_home(Some(home.path().to_path_buf()))?;
    config.control_token = Some("secret".into());
    config.control_auth_mode = ControlAuthMode::Required;
    let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done")))?;

    let acp = "acp-sandbox-list-fixture";
    let other = "acp-sandbox-other-fixture";
    for id in [acp, other] {
        let mut state = override_fixture_state(id);
        state.execution_driver.kind = crate::types::AgentExecutionDriverKind::Acp;
        state.execution_driver.harness_profile = Some("antigravity".into());
        host.runtime_db()
            .agent_states()
            .upsert_for_fixture(&state)?;
        host.append_agent_identity(&named_identity(id))?;
    }
    let refreshed = host.refresh_operator_acp_model_choices(acp).await?;
    assert_eq!(refreshed.choices.len(), 1, "refreshed = {refreshed:?}");

    let app = router(AppState::for_tcp(host.clone()));
    let (status, body) = get(app.clone(), "/api/agents/list", true).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let payload: Value = serde_json::from_slice(&body)?;
    let agents = payload.as_array().expect("agents array");
    let acp_entry = agents
        .iter()
        .find(|entry| entry["identity"]["agent_id"] == acp)
        .expect("acp entry in /api/agents/list");
    assert_eq!(
        acp_entry["runtime_model"]["acp"]["choices_source"],
        json!("cached"),
        "acp_entry = {acp_entry}"
    );
    assert_eq!(
        acp_entry["runtime_model"]["acp"]["choices"][0]["id"],
        json!("sandbox-model")
    );
    // A second workspace_write agent with its own execution root must NOT share
    // the sandboxed cache.
    let other_entry = agents
        .iter()
        .find(|entry| entry["identity"]["agent_id"] == other)
        .expect("other entry in /api/agents/list");
    assert_eq!(other_entry["runtime_model"]["acp"]["choices"], json!([]));

    let (status, body) = get(app, "/api/agents/snapshot", true).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let snapshot: Value = serde_json::from_slice(&body)?;
    let snap_agents = snapshot["agents"]
        .as_array()
        .expect("snapshot agents array");
    let acp_snap = snap_agents
        .iter()
        .find(|entry| entry["agent"]["identity"]["agent_id"] == acp)
        .expect("acp entry in /api/agents/snapshot");
    assert_eq!(
        acp_snap["agent"]["runtime_model"]["acp"]["choices_source"],
        json!("cached")
    );
    assert_eq!(
        acp_snap["agent"]["runtime_model"]["acp"]["choices"][0]["id"],
        json!("sandbox-model")
    );
    let other_snap = snap_agents
        .iter()
        .find(|entry| entry["agent"]["identity"]["agent_id"] == other)
        .expect("other entry in /api/agents/snapshot");
    assert_eq!(
        other_snap["agent"]["runtime_model"]["acp"]["choices"],
        json!([])
    );
    Ok(())
}

#[tokio::test]
async fn runtime_model_projected_across_list_snapshot_detail_and_state_without_activating_agent(
) -> Result<()> {
    let (_home, host) = super::tests::control_token_test_host();
    let acp = "acp-runtime-model-fixture";
    let native = "native-runtime-model-fixture";
    for (id, acp_driver) in [(acp, true), (native, false)] {
        let identity = named_identity(id);
        let mut state = override_fixture_state(id);
        if acp_driver {
            state.execution_driver.kind = crate::types::AgentExecutionDriverKind::Acp;
            state.execution_driver.harness_profile = Some("antigravity".into());
            state.acp_session_state = Some(Box::new(crate::types::AcpSessionState {
                acp_profile: "antigravity".into(),
                resume_session_id: "sess-1".into(),
                current_model: Some("claude-sonnet-4-6".into()),
                bound_execution_root: "/tmp/ws".into(),
                bound_additional_dirs: Vec::new(),
                session_grants: Vec::new(),
            }));
        }
        host.runtime_db()
            .agent_states()
            .upsert_for_fixture(&state)?;
        host.append_agent_identity(&identity)?;
    }

    let app = router(AppState::for_tcp(host.clone()));
    let post_req = Request::post(format!("/api/control/agents/{acp}/acp-model"))
        .header("content-type", "application/json")
        .header(AUTHORIZATION, "Bearer secret")
        .body(Body::from(
            json!({"action": "set", "model_id": "gemini-2.5-pro"}).to_string(),
        ))
        .unwrap();
    let post_resp = app.clone().oneshot(post_req).await.unwrap();
    assert_eq!(post_resp.status(), StatusCode::OK);

    // 1. GET /api/agents/snapshot
    let (status, body) = get(app.clone(), "/api/agents/snapshot", true).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let snapshot: Value = serde_json::from_slice(&body)?;
    let agents = snapshot["agents"].as_array().unwrap();
    let acp_snap = agents
        .iter()
        .find(|entry| entry["agent"]["identity"]["agent_id"] == acp)
        .expect("acp agent in roster snapshot");
    assert_eq!(acp_snap["agent"]["execution_driver"]["kind"], "acp");
    assert_eq!(
        acp_snap["agent"]["execution_driver"]["harness_profile"],
        "antigravity"
    );
    assert_eq!(acp_snap["agent"]["runtime_model"]["kind"], "acp");
    assert_eq!(
        acp_snap["agent"]["runtime_model"]["acp"]["requested_model"],
        "gemini-2.5-pro"
    );
    assert_eq!(
        acp_snap["agent"]["runtime_model"]["acp"]["last_confirmed_model"],
        "claude-sonnet-4-6"
    );
    assert!(acp_snap["agent"]["model"]["effective_model"].is_string());

    let native_snap = agents
        .iter()
        .find(|entry| entry["agent"]["identity"]["agent_id"] == native)
        .expect("native agent in roster snapshot");
    assert_eq!(native_snap["agent"]["execution_driver"]["kind"], "native");
    assert_eq!(native_snap["agent"]["runtime_model"]["kind"], "native");
    assert_eq!(
        native_snap["agent"]["runtime_model"]["native"]["effective_model"],
        native_snap["agent"]["model"]["effective_model"]
    );

    // 2. GET /api/agents/list
    let (status, body) = get(app.clone(), "/api/agents/list", true).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let list: Value = serde_json::from_slice(&body)?;
    let list_agents = list.as_array().unwrap();
    let acp_list = list_agents
        .iter()
        .find(|entry| entry["identity"]["agent_id"] == acp)
        .expect("acp agent in list");
    assert_eq!(acp_list["execution_driver"]["kind"], "acp");
    assert_eq!(acp_list["runtime_model"]["kind"], "acp");
    assert_eq!(
        acp_list["runtime_model"]["acp"]["requested_model"],
        "gemini-2.5-pro"
    );
    assert_eq!(
        acp_list["runtime_model"]["acp"]["last_confirmed_model"],
        "claude-sonnet-4-6"
    );

    // 3. GET /api/control/agents/{id}/detail
    let (status, body) = get(
        app.clone(),
        &format!("/api/control/agents/{acp}/detail"),
        true,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let detail: Value = serde_json::from_slice(&body)?;
    assert_eq!(detail["execution_driver"]["kind"], "acp");
    assert_eq!(detail["runtime_model"]["kind"], "acp");
    assert_eq!(
        detail["runtime_model"]["acp"]["requested_model"],
        "gemini-2.5-pro"
    );
    assert_eq!(
        detail["runtime_model"]["acp"]["last_confirmed_model"],
        "claude-sonnet-4-6"
    );

    let (status, body) = get(
        app.clone(),
        &format!("/api/control/agents/{native}/detail"),
        true,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let native_detail: Value = serde_json::from_slice(&body)?;
    assert_eq!(native_detail["execution_driver"]["kind"], "native");
    assert_eq!(native_detail["runtime_model"]["kind"], "native");
    assert!(native_detail["runtime_model"]["native"]["effective_model"].is_string());

    // 4. GET /api/agents/{id}/state
    let (status, body) = get(app.clone(), &format!("/api/agents/{acp}/state"), true).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let state_json: Value = serde_json::from_slice(&body)?;
    assert_eq!(state_json["agent"]["execution_driver"]["kind"], "acp");
    assert_eq!(state_json["agent"]["runtime_model"]["kind"], "acp");
    assert_eq!(
        state_json["agent"]["runtime_model"]["acp"],
        state_json["agent"]["agent"]["acp_model"]
    );
    assert!(state_json["agent"]["model"]["effective_model"].is_string());

    // Cold read paths must never activate either agent.
    assert!(host.try_get_loaded_runtime(acp).await.is_none());
    assert!(host.try_get_loaded_runtime(native).await.is_none());
    Ok(())
}

/// Counts `holon::agent_summary` events, which every full or compact summary
/// build emits. Zero events during a model read is deterministic evidence that
/// no summary builder ran.
#[derive(Clone, Default)]
struct SummaryEvents(Arc<AtomicU64>);

impl<S: tracing::Subscriber> tracing_subscriber::layer::Layer<S> for SummaryEvents {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _context: tracing_subscriber::layer::Context<'_, S>,
    ) {
        if event.metadata().target() == "holon::agent_summary" {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }
}

fn override_fixture_state(agent_id: &str) -> crate::types::AgentState {
    let route = crate::config::ModelRouteRef::parse("openai@default/gpt-5.4").unwrap();
    let mut state = crate::types::AgentState::new(agent_id.to_string());
    state.status = crate::types::AgentStatus::Stopped;
    state.model_override = Some(route.clone());
    state.model_override_reasoning_effort = Some("high".into());
    state.model_override_service_tier = Some(crate::config::ServiceTier::Fast);
    state.last_requested_model = Some(route.clone());
    state.last_active_model = Some(route);
    state
}

#[tokio::test]
async fn cold_model_endpoint_matches_full_summary_model_without_summary_reads() -> Result<()> {
    let (_home, host) = super::tests::control_token_test_host();
    host.append_agent_identity(&named_identity(ID))?;
    host.runtime_db()
        .agent_states()
        .upsert_for_fixture(&override_fixture_state(ID))?;
    assert!(host.try_get_loaded_runtime(ID).await.is_none());
    let app = router(AppState::for_tcp(host.clone()));
    let events = SummaryEvents::default();
    let _subscriber =
        tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));

    // Positive control: the full summary read emits holon::agent_summary events.
    let (code, body) = get(
        app.clone(),
        &format!("/api/agents/{ID}/status?detail=full"),
        true,
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let summary: serde_json::Value = serde_json::from_slice(&body)?;
    assert!(
        events.0.load(Ordering::Relaxed) > 0,
        "full summary read should emit summary events"
    );

    events.0.store(0, Ordering::Relaxed);
    let (code, body) = get(app.clone(), &format!("/api/agents/{ID}/model"), true).await;
    assert_eq!(code, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let model: serde_json::Value = serde_json::from_slice(&body)?;
    assert_eq!(model, summary["model"]);
    assert_eq!(
        events.0.load(Ordering::Relaxed),
        0,
        "model read must not build any summary"
    );
    assert_eq!(model["source"], "agent_override");
    assert_eq!(model["override_model"], "openai@default/gpt-5.4");
    assert!(model["requested_model"].is_string());
    assert!(model["active_model"].is_string());
    assert_eq!(model["override_reasoning_effort"], "high");
    assert!(model["resolved_policy"].is_object());

    // Durable clear must read back as runtime default through both surfaces.
    let cleared_state = crate::types::AgentState::new(ID.to_string());
    host.runtime_db()
        .agent_states()
        .upsert_for_fixture(&cleared_state)?;
    let (code, body) = get(app.clone(), &format!("/api/agents/{ID}/model"), true).await;
    assert_eq!(code, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let cleared: serde_json::Value = serde_json::from_slice(&body)?;
    assert_eq!(cleared["source"], "runtime_default");
    assert!(cleared.get("override_model").is_none());
    // `requested_model` mirrors the summary contract: it is always the
    // effective request, so after the clear it falls back to the default.
    assert!(cleared["requested_model"].is_string());
    assert_eq!(cleared["requested_model"], cleared["effective_model"]);
    assert_eq!(cleared["effective_model"], cleared["runtime_default_model"]);
    assert!(cleared.get("override_reasoning_effort").is_none());
    assert_eq!(
        events.0.load(Ordering::Relaxed),
        0,
        "model reads must stay summary-free across durable mutations"
    );

    // The model read must not have activated a runtime or written anything.
    assert!(host.try_get_loaded_runtime(ID).await.is_none());
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn loaded_model_endpoint_matches_full_summary_model_without_summary_reads() -> Result<()> {
    let (_home, host) = super::tests::control_token_test_host();
    let agent_id = host.config().default_agent_id.clone();
    let runtime = host.default_runtime().await?;
    runtime.wait_for_bootstrap().await?;
    assert!(host.try_get_loaded_runtime(&agent_id).await.is_some());
    let app = router(AppState::for_tcp(host.clone()));
    let events = SummaryEvents::default();
    let _subscriber =
        tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));

    let (code, body) = get(
        app.clone(),
        &format!("/api/agents/{agent_id}/status?detail=full"),
        true,
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let summary: serde_json::Value = serde_json::from_slice(&body)?;
    assert!(events.0.load(Ordering::Relaxed) > 0);

    // Steady-state loaded reads: identical output, no summary builder, and the
    // runtime stays loaded.
    for _ in 0..2 {
        events.0.store(0, Ordering::Relaxed);
        let (code, body) = get(app.clone(), &format!("/api/agents/{agent_id}/model"), true).await;
        assert_eq!(code, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        let model: serde_json::Value = serde_json::from_slice(&body)?;
        assert_eq!(model, summary["model"]);
        assert_eq!(events.0.load(Ordering::Relaxed), 0);
    }
    assert!(host.try_get_loaded_runtime(&agent_id).await.is_some());
    drop(runtime);
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn cold_model_response_is_independent_of_non_model_material() -> Result<()> {
    let (_home, host) = super::tests::control_token_test_host();
    for agent_id in [ID, HEAVY] {
        host.append_agent_identity(&named_identity(agent_id))?;
    }
    let light = override_fixture_state(ID);
    let mut heavy = override_fixture_state(HEAVY);
    heavy.last_wake_reason = Some("非模型材料-汉🦀".repeat(16_384));
    heavy.total_input_tokens = 987_654_321;
    heavy.total_model_rounds = 123_456;
    host.runtime_db()
        .agent_states()
        .upsert_for_fixture(&light)?;
    host.runtime_db()
        .agent_states()
        .upsert_for_fixture(&heavy)?;
    let app = router(AppState::for_tcp(host.clone()));

    let (_, light_model) = get(app.clone(), &format!("/api/agents/{ID}/model"), true).await;
    let (_, heavy_model) = get(app.clone(), &format!("/api/agents/{HEAVY}/model"), true).await;
    assert_eq!(light_model, heavy_model);

    // Control: the full summary response does scale with non-model material.
    let (_, light_summary) = get(
        app.clone(),
        &format!("/api/agents/{ID}/status?detail=full"),
        true,
    )
    .await;
    let (_, heavy_summary) = get(
        app.clone(),
        &format!("/api/agents/{HEAVY}/status?detail=full"),
        true,
    )
    .await;
    assert!(
        heavy_summary.len() > light_summary.len() + 16_384,
        "heavy summary should carry the extra non-model material: {} vs {}",
        heavy_summary.len(),
        light_summary.len()
    );
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn model_endpoint_errors_match_status_and_create_nothing() -> Result<()> {
    let (_home, host) = super::tests::control_token_test_host();
    host.append_agent_identity(&named_identity(ID))?;
    host.runtime_db()
        .agent_states()
        .upsert_for_fixture(&override_fixture_state(ID))?;
    let app = router(AppState::for_tcp(host.clone()));

    // Unknown agent: same mapping as status, and nothing is created.
    let (model_code, model_body) =
        get(app.clone(), &format!("/api/agents/{MISSING}/model"), true).await;
    let (status_code, status_body) = get(
        app.clone(),
        &format!("/api/agents/{MISSING}/status?detail=full"),
        true,
    )
    .await;
    assert_eq!(model_code, status_code);
    let model_error: serde_json::Value = serde_json::from_slice(&model_body)?;
    let status_error: serde_json::Value = serde_json::from_slice(&status_body)?;
    assert_eq!(model_code, StatusCode::NOT_FOUND);
    assert_eq!(model_error["code"], status_error["code"]);
    assert_eq!(model_error["code"], "not_found");
    assert!(host.agent_identity_record(MISSING)?.is_none());
    assert!(host.runtime_db().agent_states().latest(MISSING)?.is_none());
    assert!(host.try_get_loaded_runtime(MISSING).await.is_none());

    // Unauthorized access behaves like the status route.
    let (model_unauthorized, _) = get(app.clone(), &format!("/api/agents/{ID}/model"), false).await;
    let (status_unauthorized, _) = get(
        app.clone(),
        &format!("/api/agents/{ID}/status?detail=full"),
        false,
    )
    .await;
    assert_eq!(model_unauthorized, status_unauthorized);
    assert_eq!(model_unauthorized, StatusCode::UNAUTHORIZED);

    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn control_agent_model_set_rejects_unknown_endpoint_route() -> Result<()> {
    let (_home, host) = super::tests::control_token_test_host();
    let agent = host.config().default_agent_id.clone();
    // Activate the operator runtime so `get_operator_agent` succeeds; the
    // rejection happens before any override is persisted.
    host.default_runtime().await?;
    let app = router(AppState::for_tcp(host));
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/control/agents/{agent}/model"))
                .header(AUTHORIZATION, "Bearer secret")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"model":"openai@nope/gpt-5.4"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let text = String::from_utf8_lossy(&body);
    assert!(text.contains("unknown endpoint"), "{text}");
    assert!(text.contains("openai@nope/gpt-5.4"), "{text}");
    assert!(text.contains("default"), "{text}");
    Ok(())
}
