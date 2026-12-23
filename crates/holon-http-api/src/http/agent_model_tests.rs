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
    crate::runtime::http_test_support::clear_private_projection_fixture(&host, acp)?;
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
                current_thinking_level: None,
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

#[tokio::test]
async fn detail_degrades_only_on_native_model_summary_error_and_preserves_other_errors(
) -> Result<()> {
    let (_home, host) = super::tests::control_token_test_host();
    let native_ok = "detail-native-ok";
    let native_unlisted = "detail-native-unlisted";
    let private_sub = "detail-private-sub";
    let corrupt_state = "detail-corrupt-state";

    host.runtime_db()
        .agent_states()
        .upsert_for_fixture(&override_fixture_state(native_ok))?;
    host.append_agent_identity(&named_identity(native_ok))?;

    // Uncataloged model route: try_route_service_tier returns Ok(None), which is
    // a normal path and must NOT trigger degradation.
    let mut unlisted_state = override_fixture_state(native_unlisted);
    let unlisted_route = crate::config::ModelRouteRef::parse("custom@missing/unlisted-model")?;
    unlisted_state.model_override = Some(unlisted_route.clone());
    unlisted_state.last_requested_model = Some(unlisted_route.clone());
    unlisted_state.last_active_model = Some(unlisted_route);
    host.runtime_db()
        .agent_states()
        .upsert_for_fixture(&unlisted_state)?;
    host.append_agent_identity(&named_identity(native_unlisted))?;

    let private_identity = AgentIdentityRecord::new(
        private_sub,
        AgentKind::Child,
        crate::types::AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some(native_ok.to_string()),
        None,
    );
    host.runtime_db()
        .agent_states()
        .upsert_for_fixture(&override_fixture_state(private_sub))?;
    host.append_agent_identity(&private_identity)?;

    host.runtime_db()
        .agent_states()
        .upsert_for_fixture(&override_fixture_state(corrupt_state))?;
    host.append_agent_identity(&named_identity(corrupt_state))?;
    {
        let conn = rusqlite::Connection::open(host.runtime_db().path())?;
        conn.execute(
            "UPDATE agent_states SET payload_json = '{invalid-json' WHERE agent_id = ?1",
            [corrupt_state],
        )?;
    }

    let app = router(AppState::for_tcp(host.clone()));

    // 1. Normal native summary success on both shared detail APIs and HTTP control endpoint.
    let pub_ok = host.public_agent_detail(native_ok)?;
    let op_ok = host.operator_agent_detail(native_ok)?;
    assert_eq!(pub_ok.runtime_model, op_ok.runtime_model);
    assert_eq!(
        op_ok.runtime_model.as_ref().map(|rm| rm.kind.as_str()),
        Some("native")
    );
    let (status, body) = get(
        app.clone(),
        &format!("/api/control/agents/{native_ok}/detail"),
        true,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let ok_json: Value = serde_json::from_slice(&body)?;
    assert_eq!(ok_json["runtime_model"]["kind"], "native");
    assert_eq!(
        ok_json["runtime_model"]["native"]["effective_model"],
        "openai@default/gpt-5.4"
    );

    // 2. Normal catalog route miss (Ok(None)) still returns full native runtime_model.
    let (status, body) = get(
        app.clone(),
        &format!("/api/control/agents/{native_unlisted}/detail"),
        true,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let unlisted_json: Value = serde_json::from_slice(&body)?;
    assert_eq!(unlisted_json["runtime_model"]["kind"], "native");
    assert_eq!(
        unlisted_json["runtime_model"]["native"]["effective_model"],
        "custom@missing/unlisted-model"
    );

    // 3. Controlled fault in native summary degrades detail to 200 with omitted runtime_model.
    host.set_detail_native_model_summary_fault(Some("injected native summary failure".into()));

    let degraded_pub = host.public_agent_detail(native_ok)?;
    assert_eq!(degraded_pub.identity.agent_id, native_ok);
    assert_eq!(
        degraded_pub
            .execution_driver
            .as_ref()
            .map(|driver| driver.kind),
        Some(crate::types::AgentExecutionDriverKind::Native)
    );
    assert!(degraded_pub.runtime_model.is_none());

    let degraded_op = host.operator_agent_detail(native_ok)?;
    assert!(degraded_op.runtime_model.is_none());

    let (status, body) = get(
        app.clone(),
        &format!("/api/control/agents/{native_ok}/detail"),
        true,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let degraded_json: Value = serde_json::from_slice(&body)?;
    assert_eq!(degraded_json["identity"]["agent_id"], native_ok);
    assert_eq!(degraded_json["canonical_relations"]["agent_id"], native_ok);
    assert_eq!(degraded_json["execution_driver"]["kind"], "native");
    assert!(
        degraded_json.get("runtime_model").is_none(),
        "degraded detail must omit runtime_model instead of returning a fake model: {degraded_json}"
    );

    // 4. Other errors must NOT degrade even while the native summary fault is armed.
    let (unauth_status, _) = get(
        app.clone(),
        &format!("/api/control/agents/{native_ok}/detail"),
        false,
    )
    .await;
    assert_eq!(unauth_status, StatusCode::UNAUTHORIZED);

    let (missing_status, _) = get(
        app.clone(),
        "/api/control/agents/missing-agent/detail",
        true,
    )
    .await;
    assert_eq!(missing_status, StatusCode::NOT_FOUND);

    assert!(matches!(
        host.public_agent_detail(private_sub),
        Err(crate::host::PublicAgentError::Private { .. })
    ));

    assert!(matches!(
        host.operator_agent_detail(corrupt_state),
        Err(crate::host::PublicAgentError::Runtime(_))
    ));
    let (corrupt_status, _) = get(
        app.clone(),
        &format!("/api/control/agents/{corrupt_state}/detail"),
        true,
    )
    .await;
    assert_eq!(corrupt_status, StatusCode::INTERNAL_SERVER_ERROR);

    // Clearing the fault restores runtime_model on detail.
    host.set_detail_native_model_summary_fault(None);
    let restored = host.operator_agent_detail(native_ok)?;
    assert_eq!(
        restored.runtime_model.as_ref().map(|rm| rm.kind.as_str()),
        Some("native")
    );
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn runtime_model_covers_tree_live_overlay_profile_default_no_acp_and_multi_profile_isolation(
) -> Result<()> {
    use crate::{
        config::{AppConfig, ControlAuthMode},
        provider::StubProvider,
    };
    use std::os::unix::fs::PermissionsExt;

    let write_mock_script = |dir: &std::path::Path,
                             name: &str,
                             model_id: &str,
                             model_label: &str|
     -> Result<std::path::PathBuf> {
        let script_path = dir.join(name);
        std::fs::write(
            &script_path,
            format!(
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
        resp = {{"jsonrpc": "2.0", "id": req_id, "result": {{"protocolVersion": 1, "agentCapabilities": {{}}, "agentInfo": {{"name": "mock", "version": "0.1"}}}}}}
    elif method == "session/new":
        resp = {{
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {{
                "sessionId": "probe-1",
                "configOptions": [{{
                    "id": "model",
                    "type": "select",
                    "category": "model",
                    "currentValue": "{model_id}",
                    "options": [{{"value": "{model_id}", "name": "{model_label}"}}],
                }}],
            }},
        }}
    else:
        resp = {{"jsonrpc": "2.0", "id": req_id, "error": {{"code": -32601, "message": "unused"}}}}
    sys.stdout.write(json.dumps(resp) + "\n")
    sys.stdout.flush()
"#
            ),
        )?;
        std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755))?;
        Ok(script_path)
    };

    let home = tempfile::tempdir()?;
    let agy_script = write_mock_script(home.path(), "mock-agy.py", "agy-cached-1", "AGY Cached 1")?;
    let config_json = json!({
        "model": {"default": "openai/gpt-5.4"},
        "runtime": {
            "acp": {
                "profiles": {
                    "antigravity": {
                        "program": agy_script.to_string_lossy(),
                        "model": "agy-profile-default"
                    },
                    "custom-profile": {
                        "model": "custom-profile-default"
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

    let acp_agy = "multi-acp-agy";
    let acp_custom = "multi-acp-custom";
    let acp_unconfigured = "multi-acp-unconfigured";
    let native_dual = "multi-native-dual";

    let mut agy_state = override_fixture_state(acp_agy);
    agy_state.status = crate::types::AgentStatus::AwakeIdle;
    agy_state.execution_driver.kind = crate::types::AgentExecutionDriverKind::Acp;
    agy_state.execution_driver.harness_profile = Some("antigravity".into());
    host.runtime_db()
        .agent_states()
        .upsert_for_fixture(&agy_state)?;
    host.append_agent_identity(&named_identity(acp_agy))?;

    let mut custom_state = override_fixture_state(acp_custom);
    custom_state.execution_driver.kind = crate::types::AgentExecutionDriverKind::Acp;
    custom_state.execution_driver.harness_profile = Some("custom-profile".into());
    host.runtime_db()
        .agent_states()
        .upsert_for_fixture(&custom_state)?;
    host.append_agent_identity(&named_identity(acp_custom))?;

    let mut uncfg_state = override_fixture_state(acp_unconfigured);
    uncfg_state.execution_driver.kind = crate::types::AgentExecutionDriverKind::Acp;
    uncfg_state.execution_driver.harness_profile = None;
    host.runtime_db()
        .agent_states()
        .upsert_for_fixture(&uncfg_state)?;
    host.append_agent_identity(&named_identity(acp_unconfigured))?;

    host.runtime_db()
        .agent_states()
        .upsert_for_fixture(&override_fixture_state(native_dual))?;
    host.append_agent_identity(&named_identity(native_dual))?;

    // Populate profile-scoped cache for the builtin antigravity profile.
    host.refresh_operator_acp_model_choices(acp_agy).await?;

    let app_state = AppState::for_tcp(host.clone());
    let app = router(app_state.clone());
    let assert_native_dual_write_consistent =
        |surface: &str, legacy_model: &Value, runtime_native: &Value| {
            for field in [
                "source",
                "effective_model",
                "runtime_default_model",
                "requested_model",
                "active_model",
                "effective_fallback_models",
                "fallback_active",
                "override_reasoning_effort",
                "override_service_tier",
                "effective_service_tier",
            ] {
                assert_eq!(
                runtime_native.get(field),
                legacy_model.get(field),
                "native dual-write mismatch on {surface} field `{field}`: runtime_model.native={runtime_native} vs model={legacy_model}"
            );
            }
        };
    let find_tree_agent = |tree: &Value, agent_id: &str| -> Value {
        fn visit(nodes: &[Value], target: &str) -> Option<Value> {
            for node in nodes {
                if node["agent"]["identity"]["agent_id"] == target {
                    return Some(node["agent"].clone());
                }
                if let Some(children) = node.get("children").and_then(Value::as_array) {
                    if let Some(found) = visit(children, target) {
                        return Some(found);
                    }
                }
            }
            None
        }
        visit(
            tree["roots"].as_array().expect("tree roots array"),
            agent_id,
        )
        .unwrap_or_else(|| panic!("agent {agent_id} missing from /api/control/agents/tree"))
    };

    // --- Cold checks across /list, /snapshot, /tree, /detail, /state ---
    let (status, body) = get(app.clone(), "/api/agents/list", true).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let list: Value = serde_json::from_slice(&body)?;
    let list_agents = list.as_array().unwrap();

    let (status, body) = get(app.clone(), "/api/agents/snapshot", true).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let snapshot: Value = serde_json::from_slice(&body)?;
    let snap_agents = snapshot["agents"].as_array().unwrap();

    let (status, body) = get(app.clone(), "/api/control/agents/tree", true).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let tree: Value = serde_json::from_slice(&body)?;

    // Native dual-write consistency across list, snapshot, tree, and state.
    let native_list = list_agents
        .iter()
        .find(|entry| entry["identity"]["agent_id"] == native_dual)
        .expect("native in list");
    assert_native_dual_write_consistent(
        "list",
        &native_list["model"],
        &native_list["runtime_model"]["native"],
    );
    let native_snap = snap_agents
        .iter()
        .find(|entry| entry["agent"]["identity"]["agent_id"] == native_dual)
        .expect("native in snapshot");
    assert_native_dual_write_consistent(
        "snapshot",
        &native_snap["agent"]["model"],
        &native_snap["agent"]["runtime_model"]["native"],
    );
    let native_tree = find_tree_agent(&tree, native_dual);
    assert_native_dual_write_consistent(
        "tree",
        &native_tree["model"],
        &native_tree["runtime_model"]["native"],
    );
    let (status, body) = get(
        app.clone(),
        &format!("/api/agents/{native_dual}/state"),
        true,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let native_state: Value = serde_json::from_slice(&body)?;
    assert_native_dual_write_consistent(
        "state",
        &native_state["agent"]["model"],
        &native_state["agent"]["runtime_model"]["native"],
    );

    // Profile default + multi-profile cache isolation on cold /tree, /list, /snapshot, /detail, /state.
    for (agent_id, expected_default, expected_choice_id) in [
        (acp_agy, "agy-profile-default", Some("agy-cached-1")),
        (acp_custom, "custom-profile-default", None),
    ] {
        let tree_entry = find_tree_agent(&tree, agent_id);
        let list_entry = list_agents
            .iter()
            .find(|entry| entry["identity"]["agent_id"] == agent_id)
            .unwrap();
        let snap_entry = snap_agents
            .iter()
            .find(|entry| entry["agent"]["identity"]["agent_id"] == agent_id)
            .unwrap();
        let (status, body) = get(
            app.clone(),
            &format!("/api/control/agents/{agent_id}/detail"),
            true,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        let detail: Value = serde_json::from_slice(&body)?;
        let (status, body) = get(app.clone(), &format!("/api/agents/{agent_id}/state"), true).await;
        assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        let state_json: Value = serde_json::from_slice(&body)?;

        for (surface, acp_view) in [
            ("tree", &tree_entry["runtime_model"]["acp"]),
            ("list", &list_entry["runtime_model"]["acp"]),
            ("snapshot", &snap_entry["agent"]["runtime_model"]["acp"]),
            ("detail", &detail["runtime_model"]["acp"]),
            ("state", &state_json["agent"]["runtime_model"]["acp"]),
        ] {
            assert_eq!(acp_view["source"], json!("profile"), "{surface}:{agent_id}");
            assert_eq!(
                acp_view["requested_model"],
                json!(expected_default),
                "{surface}:{agent_id}"
            );
            if let Some(choice_id) = expected_choice_id {
                assert_eq!(
                    acp_view["choices_source"],
                    json!("cached"),
                    "{surface}:{agent_id}"
                );
                assert_eq!(
                    acp_view["choices"][0]["id"],
                    json!(choice_id),
                    "{surface}:{agent_id}"
                );
            } else {
                assert!(
                    acp_view.get("choices_source").is_none(),
                    "{surface}:{agent_id} must not inherit another profile's cache"
                );
                assert_eq!(acp_view["choices"], json!([]), "{surface}:{agent_id}");
            }
        }
    }

    // Unconfigured ACP agent (missing profile) stays clean across /tree, /list, /detail, /state.
    let uncfg_tree = find_tree_agent(&tree, acp_unconfigured);
    assert_eq!(uncfg_tree["runtime_model"]["kind"], "acp");
    assert_eq!(uncfg_tree["runtime_model"]["acp"]["source"], "harness");
    assert!(uncfg_tree["runtime_model"]["acp"]["requested_model"].is_null());
    assert_eq!(uncfg_tree["runtime_model"]["acp"]["choices"], json!([]));
    assert!(uncfg_tree["runtime_model"]["acp"]
        .get("choices_source")
        .is_none());

    // --- Loaded live overlay across /list, /snapshot, /tree, /detail, /state ---
    let loaded_agy = host.get_or_create_agent(acp_agy).await?;
    loaded_agy.wait_for_bootstrap().await?;
    assert!(host.try_get_loaded_runtime(acp_agy).await.is_some());
    loaded_agy.set_acp_live_model_for_test(
        Some("live-gemini-4".into()),
        vec![crate::types::AcpModelChoice {
            id: "live-gemini-4".into(),
            name: "Live Gemini 4".into(),
        }],
    );
    app_state.projection_gate.invalidate_agent(acp_agy);

    let (status, body) = get(app.clone(), "/api/agents/list", true).await;
    assert_eq!(status, StatusCode::OK);
    let list_live: Value = serde_json::from_slice(&body)?;
    let agy_list_live = list_live
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["identity"]["agent_id"] == acp_agy)
        .unwrap();

    let (status, body) = get(app.clone(), "/api/agents/snapshot", true).await;
    assert_eq!(status, StatusCode::OK);
    let snap_live: Value = serde_json::from_slice(&body)?;
    let agy_snap_live = snap_live["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["agent"]["identity"]["agent_id"] == acp_agy)
        .unwrap();

    let (status, body) = get(app.clone(), "/api/control/agents/tree", true).await;
    assert_eq!(status, StatusCode::OK);
    let tree_live: Value = serde_json::from_slice(&body)?;
    let agy_tree_live = find_tree_agent(&tree_live, acp_agy);
    let custom_tree_still_cold = find_tree_agent(&tree_live, acp_custom);

    let (status, body) = get(
        app.clone(),
        &format!("/api/control/agents/{acp_agy}/detail"),
        true,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let agy_detail_live: Value = serde_json::from_slice(&body)?;

    let (status, body) = get(app.clone(), &format!("/api/agents/{acp_agy}/state"), true).await;
    assert_eq!(status, StatusCode::OK);
    let agy_state_live: Value = serde_json::from_slice(&body)?;

    for (surface, acp_view) in [
        ("list", &agy_list_live["runtime_model"]["acp"]),
        ("snapshot", &agy_snap_live["agent"]["runtime_model"]["acp"]),
        ("tree", &agy_tree_live["runtime_model"]["acp"]),
        ("detail", &agy_detail_live["runtime_model"]["acp"]),
        ("state", &agy_state_live["agent"]["runtime_model"]["acp"]),
    ] {
        assert_eq!(
            acp_view["current_model"],
            json!("live-gemini-4"),
            "live overlay missing on {surface}"
        );
        assert_eq!(
            acp_view["choices_source"],
            json!("live"),
            "live choices_source missing on {surface}"
        );
        assert_eq!(
            acp_view["choices"][0]["id"],
            json!("live-gemini-4"),
            "live choices missing on {surface}"
        );
    }

    // Sibling ACP profile remains cold and isolated from antigravity's live overlay.
    assert_eq!(
        custom_tree_still_cold["runtime_model"]["acp"]["source"],
        json!("profile")
    );
    assert_eq!(
        custom_tree_still_cold["runtime_model"]["acp"]["requested_model"],
        json!("custom-profile-default")
    );
    assert_eq!(
        custom_tree_still_cold["runtime_model"]["acp"]["choices"],
        json!([])
    );
    assert!(host.try_get_loaded_runtime(acp_custom).await.is_none());

    // --- No ACP configuration at all in host config ---
    let (_no_acp_home, no_acp_host) = super::tests::control_token_test_host();
    let no_acp_agent = "acp-without-host-config";
    let mut no_acp_state = override_fixture_state(no_acp_agent);
    no_acp_state.execution_driver.kind = crate::types::AgentExecutionDriverKind::Acp;
    no_acp_state.execution_driver.harness_profile = Some("unknown-profile".into());
    no_acp_host
        .runtime_db()
        .agent_states()
        .upsert_for_fixture(&no_acp_state)?;
    no_acp_host.append_agent_identity(&named_identity(no_acp_agent))?;
    let no_acp_app = router(AppState::for_tcp(no_acp_host.clone()));
    for route in [
        "/api/agents/list".to_string(),
        "/api/agents/snapshot".to_string(),
        "/api/control/agents/tree".to_string(),
        format!("/api/control/agents/{no_acp_agent}/detail"),
        format!("/api/agents/{no_acp_agent}/state"),
    ] {
        let (status, body) = get(no_acp_app.clone(), &route, true).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "route {route} failed without ACP config: {}",
            String::from_utf8_lossy(&body)
        );
    }
    let (status, body) = get(
        no_acp_app,
        &format!("/api/control/agents/{no_acp_agent}/detail"),
        true,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let no_acp_detail: Value = serde_json::from_slice(&body)?;
    assert_eq!(no_acp_detail["runtime_model"]["kind"], "acp");
    assert_eq!(no_acp_detail["runtime_model"]["acp"]["source"], "harness");
    assert!(no_acp_detail["runtime_model"]["acp"]["requested_model"].is_null());
    assert_eq!(no_acp_detail["runtime_model"]["acp"]["choices"], json!([]));
    assert!(no_acp_detail["runtime_model"]["acp"]
        .get("choices_source")
        .is_none());

    drop(loaded_agy);
    host.shutdown().await?;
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

#[cfg(unix)]
#[tokio::test]
async fn control_acp_thinking_level_preselect_refresh_auto_clear_and_peer_matrix() -> Result<()> {
    use crate::{
        config::{AppConfig, ControlAuthMode},
        provider::StubProvider,
    };
    use std::os::unix::fs::PermissionsExt;

    let home = tempfile::tempdir()?;
    let script_path = home.path().join("fake-agy-thinking.sh");
    let script = r#"#!/usr/bin/env bash
set -euo pipefail
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([^,}]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":1,"agentCapabilities":{}}}\n' "$id"
      ;;
    *'"method":"session/new"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"sessionId":"probe-think","configOptions":[{"category":"model","type":"select","id":"model","currentValue":"gemini-4-neon","options":[{"value":"gemini-4-neon","name":"Gemini 4 Neon"},{"value":"claude-opus-5-5","name":"Claude Opus 5.5"},{"value":"gemini-pro-orchestrator","name":"Orchestrator"},{"value":"unprobed-model","name":"Unprobed Model"}]},{"category":"thought_level","type":"select","id":"thought_level","name":"Thinking Level","currentValue":"high","options":[{"value":"low","name":"Low"},{"value":"medium","name":"Medium"},{"value":"high","name":"High"},{"value":"xhigh","name":"Extra"}]}]}}\n' "$id"
      ;;
    *'"method":"session/set_config_option"'*'"value":"claude-opus-5-5"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"configOptions":[{"category":"model","type":"select","id":"model","currentValue":"claude-opus-5-5","options":[{"value":"gemini-4-neon","name":"Gemini 4 Neon"},{"value":"claude-opus-5-5","name":"Claude Opus 5.5"},{"value":"gemini-pro-orchestrator","name":"Orchestrator"},{"value":"unprobed-model","name":"Unprobed Model"}]},{"category":"thought_level","type":"select","id":"thought_level","name":"Thinking Level","currentValue":"medium","options":[{"value":"low","name":"Low"},{"value":"medium","name":"Medium"},{"value":"high","name":"High"}]}]}}\n' "$id"
      ;;
    *'"method":"session/set_config_option"'*'"value":"gemini-pro-orchestrator"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"configOptions":[{"category":"model","type":"select","id":"model","currentValue":"gemini-pro-orchestrator","options":[{"value":"gemini-4-neon","name":"Gemini 4 Neon"},{"value":"claude-opus-5-5","name":"Claude Opus 5.5"},{"value":"gemini-pro-orchestrator","name":"Orchestrator"},{"value":"unprobed-model","name":"Unprobed Model"}]}]}}\n' "$id"
      ;;
    *'"method":"session/set_config_option"'*'"value":"unprobed-model"'*)
      printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32001,"message":"temporarily unavailable"}}\n' "$id"
      ;;
    *)
      printf '{"jsonrpc":"2.0","id":%s,"result":{}}\n' "$id"
      ;;
  esac
done
"#;
    std::fs::write(&script_path, script)?;
    let mut perms = std::fs::metadata(&script_path)?.permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script_path, perms)?;

    let config_json = json!({
        "model": {"default": "openai/gpt-5.4"},
        "runtime": {
            "acp": {
                "profiles": {
                    "antigravity": {
                        "program": script_path.to_string_lossy(),
                        "args": []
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
    let target_b = "acp-thinking-target-b";
    let caller_a = "acp-thinking-caller-a";
    let native = "native-thinking-agent";
    for (id, is_acp) in [(target_b, true), (caller_a, true), (native, false)] {
        host.append_agent_identity(&named_identity(id))?;
        let mut state = override_fixture_state(id);
        if is_acp {
            state.execution_driver.kind = crate::types::AgentExecutionDriverKind::Acp;
            state.execution_driver.harness_profile = Some("antigravity".into());
        }
        host.runtime_db()
            .agent_states()
            .upsert_for_fixture(&state)?;
    }

    let app = router(AppState::for_tcp(host.clone()));
    let post_acp = |id: &str, request: Value, token: bool, caller: Option<&str>| {
        let app = app.clone();
        let mut builder = Request::post(format!("/api/control/agents/{id}/acp-model"))
            .header("content-type", "application/json");
        if token {
            builder = builder.header(AUTHORIZATION, "Bearer secret");
        }
        if let Some(caller) = caller {
            builder = builder.header("x-holon-caller-agent-id", caller);
        }
        async move {
            let response = app
                .oneshot(builder.body(Body::from(request.to_string())).unwrap())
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
    let read_view = |id: &str| {
        let route = format!("/api/agents/{id}/state");
        let app = app.clone();
        async move {
            let (status, body) = get(app, &route, true).await;
            assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
            serde_json::from_slice::<Value>(&body).unwrap()["agent"]["agent"]["acp_model"].clone()
        }
    };

    // 1. Cold-start refresh probes and caches thinking_choices without activating target_b.
    let refresh_resp = app
        .clone()
        .oneshot(
            Request::post(format!("/api/control/agents/{target_b}/acp-model/refresh"))
                .header(AUTHORIZATION, "Bearer secret")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(refresh_resp.status(), StatusCode::OK);
    let refresh_payload: Value = serde_json::from_slice(
        &to_bytes(refresh_resp.into_body(), usize::MAX)
            .await
            .unwrap(),
    )?;
    assert_eq!(
        refresh_payload["thinking_choices"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
    assert_eq!(refresh_payload["thinking_choices"][3]["value"], "xhigh");
    assert_eq!(refresh_payload["thinking_choices"][3]["name"], "Extra");
    assert!(host.try_get_loaded_runtime(target_b).await.is_none());

    let after_refresh = read_view(target_b).await;
    assert_eq!(after_refresh["choices_source"], "cached");
    assert_eq!(after_refresh["thinking_source"], "harness");
    assert_eq!(
        after_refresh["thinking_choices"].as_array().unwrap().len(),
        4
    );

    // 2. Peer control-plane access matrix for explicit target B:
    //    no declaration, caller A, and caller B must all behave identically,
    //    while unauthorized requests still fail 401 and native agents still fail 400.
    assert_eq!(
        post_acp(
            target_b,
            json!({"action": "set", "thinking_level": "xhigh"}),
            false,
            Some(caller_a),
        )
        .await
        .0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        post_acp(
            native,
            json!({"action": "set", "thinking_level": "xhigh"}),
            true,
            Some(caller_a),
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        post_acp(target_b, json!({"action": "set"}), true, None)
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        post_acp(
            target_b,
            json!({"action": "set", "thinking_level": " "}),
            true,
            None,
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );

    for (caller, level) in [
        (None, "low"),
        (Some(caller_a), "xhigh"),
        (Some(target_b), "medium"),
    ] {
        let (status, body) = post_acp(
            target_b,
            json!({"action": "set", "thinking_level": level}),
            true,
            caller,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        let view = read_view(target_b).await;
        assert_eq!(view["requested_thinking_level"], level);
        assert_eq!(view["thinking_source"], "agent");
        assert_eq!(view["thinking_attempt"], "pending");
    }
    assert!(
        host.try_get_loaded_runtime(target_b).await.is_none(),
        "pre-selecting thinking_level must not activate the agent"
    );

    // 3. Joint set + targeted clear (clear only thinking_level keeps model_id; clear only model keeps thinking_level).
    assert_eq!(
        post_acp(
            target_b,
            json!({"action": "set", "model_id": "gemini-4-neon", "thinking_level": "xhigh"}),
            true,
            None,
        )
        .await
        .0,
        StatusCode::OK
    );
    let joint = read_view(target_b).await;
    assert_eq!(joint["requested_model"], "gemini-4-neon");
    assert_eq!(joint["requested_thinking_level"], "xhigh");

    assert_eq!(
        post_acp(
            target_b,
            json!({"action": "clear", "target": "thinking_level"}),
            true,
            Some(caller_a),
        )
        .await
        .0,
        StatusCode::OK
    );
    let cleared_thinking = read_view(target_b).await;
    assert_eq!(cleared_thinking["requested_model"], "gemini-4-neon");
    assert!(cleared_thinking.get("requested_thinking_level").is_none());
    assert_eq!(cleared_thinking["thinking_source"], "harness");

    // 4. Cross-model auto-clear & write-time validation backed by file cache (acp-model-cache.json).
    // Verify the probe persisted to <home_dir>/acp-model-cache.json and left the retired SQLite table empty.
    assert!(
        home.path().join("acp-model-cache.json").is_file(),
        "ACP model discovery cache must be stored in acp-model-cache.json"
    );
    let legacy_sql_rows: i64 = rusqlite::Connection::open(host.config().runtime_db_path())?
        .query_row(
            "SELECT COUNT(*) FROM acp_profile_model_choices",
            [],
            |row| row.get(0),
        )?;
    assert_eq!(
        legacy_sql_rows, 0,
        "retired acp_profile_model_choices SQLite table must no longer be written"
    );

    assert_eq!(
        post_acp(
            target_b,
            json!({"action": "set", "model_id": "gemini-4-neon", "thinking_level": "xhigh"}),
            true,
            None,
        )
        .await
        .0,
        StatusCode::OK
    );

    // Setting unsupported thinking_level directly for a known 3-tier or 0-tier model is rejected with 400.
    let (reject_3tier_status, reject_3tier_body) = post_acp(
        target_b,
        json!({"action": "set", "model_id": "claude-opus-5-5", "thinking_level": "xhigh"}),
        true,
        None,
    )
    .await;
    assert_eq!(
        reject_3tier_status,
        StatusCode::BAD_REQUEST,
        "{}",
        String::from_utf8_lossy(&reject_3tier_body)
    );
    let (reject_orch_status, reject_orch_body) = post_acp(
        target_b,
        json!({"action": "set", "model_id": "gemini-pro-orchestrator", "thinking_level": "high"}),
        true,
        None,
    )
    .await;
    assert_eq!(
        reject_orch_status,
        StatusCode::BAD_REQUEST,
        "{}",
        String::from_utf8_lossy(&reject_orch_body)
    );

    // Switching to claude-opus-5-5 without specifying thinking_level auto-clears incompatible "xhigh".
    assert_eq!(
        post_acp(
            target_b,
            json!({"action": "set", "model_id": "claude-opus-5-5"}),
            true,
            None,
        )
        .await
        .0,
        StatusCode::OK
    );
    let switched_3tier = read_view(target_b).await;
    assert_eq!(switched_3tier["requested_model"], "claude-opus-5-5");
    assert!(
        switched_3tier.get("requested_thinking_level").is_none(),
        "incompatible Agent thinking_level `xhigh` must auto-clear on switch to 3-tier model"
    );
    assert_eq!(
        switched_3tier["thinking_choices"].as_array().unwrap().len(),
        3
    );
    // Once on claude-opus-5-5, setting unsupported `xhigh` alone is also rejected with 400.
    assert_eq!(
        post_acp(
            target_b,
            json!({"action": "set", "thinking_level": "xhigh"}),
            true,
            None,
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );

    // Switching to Orchestrator returns empty thinking_choices (no fallback to 4-tier default).
    assert_eq!(
        post_acp(
            target_b,
            json!({"action": "set", "model_id": "gemini-pro-orchestrator"}),
            true,
            None,
        )
        .await
        .0,
        StatusCode::OK
    );
    let switched_orch = read_view(target_b).await;
    assert_eq!(switched_orch["requested_model"], "gemini-pro-orchestrator");
    assert!(switched_orch.get("thinking_choices").is_none());

    // Switching to an unprobed model MUST NOT borrow Neon's 4-tier default_choices.
    assert_eq!(
        post_acp(
            target_b,
            json!({"action": "set", "model_id": "unprobed-model"}),
            true,
            None,
        )
        .await
        .0,
        StatusCode::OK
    );
    let switched_unprobed = read_view(target_b).await;
    assert_eq!(switched_unprobed["requested_model"], "unprobed-model");
    assert!(
        switched_unprobed.get("thinking_choices").is_none(),
        "unprobed model must not inherit default model's thinking tiers: {switched_unprobed}"
    );

    // Live-mismatch check: when live session is resident on gemini-4-neon (4 tiers)
    // and operator switches requested_model to claude-opus-5-5 (3 tiers) or orchestrator (0 tiers),
    // projection must show the requested model's tiers, NEVER Neon's 4 tiers.
    let mut live_state = host.runtime_db().agent_states().latest(target_b)?.unwrap();
    live_state.status = crate::types::AgentStatus::AwakeIdle;
    host.runtime_db()
        .agent_states()
        .upsert_for_fixture(&live_state)?;
    let loaded_b = host.get_or_create_agent(target_b).await?;
    loaded_b.wait_for_bootstrap().await?;
    loaded_b.set_acp_live_model_and_thinking_for_test(
        Some("gemini-4-neon".into()),
        vec![
            crate::types::AcpModelChoice {
                id: "gemini-4-neon".into(),
                name: "Gemini 4 Neon".into(),
            },
            crate::types::AcpModelChoice {
                id: "claude-opus-5-5".into(),
                name: "Claude Opus 5.5".into(),
            },
            crate::types::AcpModelChoice {
                id: "gemini-pro-orchestrator".into(),
                name: "Orchestrator".into(),
            },
        ],
        Some("high".into()),
        vec![
            crate::types::AcpThinkingChoice {
                value: "low".into(),
                name: "Low".into(),
            },
            crate::types::AcpThinkingChoice {
                value: "medium".into(),
                name: "Medium".into(),
            },
            crate::types::AcpThinkingChoice {
                value: "high".into(),
                name: "High".into(),
            },
            crate::types::AcpThinkingChoice {
                value: "xhigh".into(),
                name: "Extra".into(),
            },
        ],
    );
    assert_eq!(
        post_acp(
            target_b,
            json!({"action": "set", "model_id": "claude-opus-5-5"}),
            true,
            None,
        )
        .await
        .0,
        StatusCode::OK
    );
    let live_switched_3tier = read_view(target_b).await;
    assert_eq!(live_switched_3tier["current_model"], "gemini-4-neon");
    assert_eq!(live_switched_3tier["requested_model"], "claude-opus-5-5");
    assert_eq!(
        live_switched_3tier["thinking_choices"]
            .as_array()
            .unwrap()
            .len(),
        3,
        "live Neon session must not leak xhigh onto requested claude-opus-5-5: {live_switched_3tier}"
    );
    assert_eq!(
        post_acp(
            target_b,
            json!({"action": "set", "model_id": "gemini-pro-orchestrator"}),
            true,
            None,
        )
        .await
        .0,
        StatusCode::OK
    );
    let live_switched_orch = read_view(target_b).await;
    assert!(
        live_switched_orch.get("thinking_choices").is_none(),
        "live Neon session must not leak thinking choices onto requested orchestrator: {live_switched_orch}"
    );
    drop(loaded_b);

    // 5. Refresh preserves previously learned per-model choices for models still advertised.
    let refresh_again = app
        .clone()
        .oneshot(
            Request::post(format!("/api/control/agents/{target_b}/acp-model/refresh"))
                .header(AUTHORIZATION, "Bearer secret")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(refresh_again.status(), StatusCode::OK);
    let refresh_again_payload: Value = serde_json::from_slice(
        &to_bytes(refresh_again.into_body(), usize::MAX)
            .await
            .unwrap(),
    )?;
    assert_eq!(
        refresh_again_payload["thinking_choices"],
        json!([]),
        "refresh response must match target_b's orchestrator model (no thinking tiers)"
    );
    let orch_after_refresh = read_view(target_b).await;
    assert!(
        orch_after_refresh.get("thinking_choices").is_none(),
        "refresh must preserve learned empty thinking_choices for Orchestrator"
    );

    // 6. Bare `{"action": "clear"}` clears only model (preserving backward-compat with origin/main),
    //    while explicit `{"action": "clear", "target": "all"}` clears both.
    assert_eq!(
        post_acp(
            target_b,
            json!({"action": "set", "model_id": "gemini-4-neon", "thinking_level": "xhigh"}),
            true,
            None,
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        post_acp(target_b, json!({"action": "clear"}), true, None)
            .await
            .0,
        StatusCode::OK
    );
    let after_bare_clear = read_view(target_b).await;
    assert_eq!(after_bare_clear["requested_model"], Value::Null);
    assert_eq!(after_bare_clear["requested_thinking_level"], "xhigh");
    assert_eq!(
        post_acp(
            target_b,
            json!({"action": "clear", "target": "all"}),
            true,
            None,
        )
        .await
        .0,
        StatusCode::OK
    );
    let after_clear_all = read_view(target_b).await;
    assert_eq!(after_clear_all["requested_model"], Value::Null);
    assert!(after_clear_all.get("requested_thinking_level").is_none());

    // 7. Legacy harness (loaded runtime without thinking advertisement) re-selecting its
    //    current model must NOT silently clear the user's saved thinking_level.
    let legacy_agent = "acp-legacy-thinking-preserve";
    host.append_agent_identity(&named_identity(legacy_agent))?;
    let mut legacy_state = override_fixture_state(legacy_agent);
    legacy_state.execution_driver.kind = crate::types::AgentExecutionDriverKind::Acp;
    legacy_state.execution_driver.harness_profile = Some("antigravity".into());
    host.runtime_db()
        .agent_states()
        .upsert_for_fixture(&legacy_state)?;
    let legacy_runtime = host.get_operator_agent(legacy_agent).await?;
    legacy_runtime.set_acp_live_model_for_test(
        Some("legacy-model".into()),
        vec![holon_domain::AcpModelChoice {
            id: "legacy-model".into(),
            name: "Legacy Model".into(),
        }],
    );
    assert_eq!(
        post_acp(
            legacy_agent,
            json!({"action": "set", "thinking_level": "high"}),
            true,
            None,
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        post_acp(
            legacy_agent,
            json!({"action": "set", "model_id": "legacy-model"}),
            true,
            None,
        )
        .await
        .0,
        StatusCode::OK
    );
    let legacy_view = read_view(legacy_agent).await;
    assert_eq!(legacy_view["requested_model"], "legacy-model");
    assert_eq!(
        legacy_view["requested_thinking_level"], "high",
        "re-selecting current model on a legacy harness without configOptions must keep thinking_level"
    );

    host.shutdown().await?;
    Ok(())
}
