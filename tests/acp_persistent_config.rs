//! Offline acceptance for persisted ACP configuration (#4768).
#![cfg(unix)]

use std::{
    fs::{self, File},
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    time::{Duration, Instant},
};

use anyhow::{bail, Context, Result};
use axum::{
    body::{to_bytes, Body},
    http::Request,
};
use holon::{
    config::AppConfig,
    host::RuntimeHost,
    http::{router, AppState},
    types::{
        AgentExecutionDriver, AgentExecutionDriverKind, AuthorityClass, ChildAgentWorkspaceMode,
        InvokeAgentRequest, InvokeAgentTarget,
    },
};
use reqwest::{blocking::Client, StatusCode};
use serde_json::{json, Value};
use tower::ServiceExt;

const PROFILE: &str = "runtime.acp.profiles.antigravity";
const TIMEOUT: &str = "runtime.acp.interaction_timeout_ms";
const CONFIG_ROUTE: &str = "/api/control/runtime/config";
const TEST_MARKER: &str = "acp-test-not-a-secret";

struct Fixture(tempfile::TempDir);

impl Fixture {
    fn new() -> Result<Self> {
        let fixture = Self(tempfile::tempdir()?);
        fs::create_dir(fixture.path("bin"))?;
        fs::create_dir(fixture.path("workspace"))?;
        fs::create_dir(fixture.path("run"))?;
        Ok(fixture)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    fn seed(&self, document: Value) -> Result<()> {
        fs::write(self.path("config.json"), serde_json::to_vec(&document)?)?;
        Ok(())
    }

    fn command(&self) -> Command {
        self.isolated_command(env!("CARGO_BIN_EXE_holon"))
    }

    fn isolated_command(&self, program: impl AsRef<Path>) -> Command {
        let mut command = Command::new(program.as_ref());
        command
            .env_clear()
            .env("PATH", self.path("bin"))
            .env("HOME", self.0.path())
            .env("HOLON_HOME", self.0.path())
            .env("HOLON_WORKSPACE_DIR", self.path("workspace"))
            .env("HOLON_SOCKET_PATH", self.path("run/control.sock"))
            // LocalClient falls back to TCP when the Unix socket does not exist.
            .env("HOLON_HTTP_ADDR", "127.0.0.1:0")
            .env("RUST_LOG", "off")
            .current_dir(self.0.path())
            .stdin(Stdio::null());
        command
    }

    fn config(&self, args: &[&str]) -> Result<Output> {
        self.command()
            .arg("config")
            .args(args)
            .output()
            .context("run config CLI")
    }

    fn get(&self, key: &str) -> Result<Value> {
        json_output(self.config(&["get", key])?)
    }
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn json_output(output: Output) -> Result<Value> {
    if !output.status.success() {
        bail!("CLI failed: {}", stderr(&output));
    }
    Ok(serde_json::from_slice(&output.stdout)?)
}

#[test]
fn offline_schema_and_strict_persisted_leaves() -> Result<()> {
    let fixture = Fixture::new()?;
    let legacy = json!({"profiles":{"antigravity":{"env":{"LEGACY":TEST_MARKER}}}});
    fixture.seed(json!({"acp": legacy}))?;

    let schema = fixture.config(&["schema"])?;
    assert!(stderr(&schema).contains("top-level `acp`"));
    assert!(!stderr(&schema).contains(TEST_MARKER));
    let schema = json_output(schema)?;
    let keys = schema.as_array().unwrap();
    assert!(keys.iter().any(|entry| entry["key"] == TIMEOUT));
    for (field, _, _) in profile_examples() {
        assert!(keys
            .iter()
            .any(|entry| entry["key"] == format!("runtime.acp.profiles.<name>.{field}")));
    }
    assert_eq!(fixture.get("runtime.acp")?, json!({}));
    assert_eq!(fixture.get(PROFILE)?, json!({}));
    assert_eq!(fixture.get(&format!("{PROFILE}.env"))?, Value::Null);

    for verb in ["get", "set", "unset"] {
        let mut args = vec![verb, "acp.interaction_timeout_ms"];
        if verb == "set" {
            args.push("10");
        }
        let output = fixture.config(&args)?;
        assert!(!output.status.success());
        let error = stderr(&output);
        assert!(error.contains("use `runtime.acp.interaction_timeout_ms`"));
        assert!(error.contains("top-level `acp`"));
        assert!(!error.contains(TEST_MARKER));
    }
    for key in [
        "runtime.acp",
        PROFILE,
        "runtime.acp.profiles",
        "runtime.acp.profiles.unknown.env",
        "runtime.acp.profiles.antigravity.env.X",
    ] {
        assert!(
            !fixture.config(&["set", key, "{}"])?.status.success(),
            "{key}"
        );
        assert!(!fixture.config(&["unset", key])?.status.success(), "{key}");
    }

    let default = "runtime.acp.default_harness_profile";
    json_output(fixture.config(&["set", default, "antigravity"])?)?;
    let timeout = fixture.config(&["set", TIMEOUT, "1500"])?;
    assert!(stderr(&timeout).contains("offline_store"));
    assert_eq!(json_output(timeout)?, 1500);
    for (field, valid, invalid) in profile_examples() {
        let key = format!("{PROFILE}.{field}");
        json_output(fixture.config(&["set", &key, valid])?)?;
        let before = fs::read(fixture.path("config.json"))?;
        if field != "role" {
            assert!(
                !fixture.config(&["set", &key, invalid])?.status.success(),
                "{key}"
            );
        }
        assert_eq!(before, fs::read(fixture.path("config.json"))?);
    }
    for (key, invalid) in [
        (TIMEOUT, "0"),
        (TIMEOUT, "-1"),
        (TIMEOUT, "1.5"),
        (default, "unknown"),
    ] {
        assert!(
            !fixture.config(&["set", key, invalid])?.status.success(),
            "{key}"
        );
    }
    let env = format!("{PROFILE}.env");
    let args = format!("{PROFILE}.args");
    json_output(fixture.config(&["set", &env, r#"{"NEW":"two"}"#])?)?;
    json_output(fixture.config(&["set", &args, "[]"])?)?;
    assert_eq!(fixture.get(&env)?, json!({"NEW":"two"}));
    assert_eq!(fixture.get(&args)?, json!([]));
    assert_eq!(
        fixture.get("runtime.acp")?["profiles"]["antigravity"],
        fixture.get(PROFILE)?
    );
    json_output(fixture.config(&["set", &env, "{}"])?)?;
    assert_eq!(fixture.get(&env)?, json!({}));

    for (field, _, _) in profile_examples() {
        let key = format!("{PROFILE}.{field}");
        json_output(fixture.config(&["unset", &key])?)?;
        assert_eq!(fixture.get(&key)?, Value::Null);
    }
    for key in [TIMEOUT, default] {
        json_output(fixture.config(&["unset", key])?)?;
        assert_eq!(fixture.get(key)?, Value::Null);
    }
    assert_eq!(fixture.get("runtime.acp")?, json!({}));
    let persisted: Value = serde_json::from_slice(&fs::read(fixture.path("config.json"))?)?;
    assert_eq!(
        persisted["acp"], legacy,
        "legacy section must remain inert and intact"
    );
    assert!(persisted.get("runtime").is_none());
    Ok(())
}

fn profile_examples() -> [(&'static str, &'static str, &'static str); 8] {
    [
        ("program", "/bin/sh", ""),
        ("args", r#"["before"]"#, "[1]"),
        ("sandbox", "read_only", "typo"),
        ("env", r#"{"BEFORE":"one"}"#, r#"{"BAD":false}"#),
        ("role", "fixture role", ""), // the empty role is a valid string
        ("permission_mode", "interactive", "typo"),
        ("disable_telemetry", "false", "0"),
        ("dangerously_skip_permissions", "false", "yes"),
    ]
}

struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn until<T>(reason: &str, mut check: impl FnMut() -> Result<Option<T>>) -> Result<T> {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(value) = check()? {
            return Ok(value);
        }
        if Instant::now() >= deadline {
            bail!("timed out waiting for {reason}");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn client(socket: Option<&Path>) -> Result<Client> {
    let builder = Client::builder().no_proxy().timeout(Duration::from_secs(2));
    Ok(match socket {
        Some(path) => builder.unix_socket(path.to_path_buf()).build()?,
        None => builder.build()?,
    })
}

fn patch(client: &Client, url: &str, updates: Value) -> Result<Value> {
    Ok(client
        .patch(url)
        .json(&json!({"updates": updates}))
        .send()?
        .error_for_status()?
        .json()?)
}

#[test]
fn live_cli_and_patch_share_authorization_and_atomicity() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.seed(json!({"acp":{"profiles":{"antigravity":{"program":"legacy-only-marker"}}}}))?;
    let socket = fixture.path("run/control.sock");
    let address = TcpListener::bind("127.0.0.1:0")?.local_addr()?.to_string();
    let stderr_path = fixture.path("serve.stderr");
    let mut daemon = Daemon(
        fixture
            .command()
            .env("HOLON_CONTROL_AUTH_MODE", "required")
            .env("HOLON_MODEL", "openai/gpt-5.4")
            .env("OPENAI_API_KEY", "offline-fixture-key")
            .env("OPENAI_BASE_URL", "http://127.0.0.1:0/v1")
            .args([
                "serve",
                "--listen",
                &address,
                "--token",
                "offline-fixture-token",
            ])
            .stdout(Stdio::null())
            .stderr(File::create(&stderr_path)?)
            .spawn()?,
    );
    let unix = client(Some(&socket))?;
    let url = format!("http://localhost{CONFIG_ROUTE}");
    until("daemon runtime config API", || {
        if let Some(status) = daemon.0.try_wait()? {
            bail!(
                "fixture daemon exited ({status}): {}",
                fs::read_to_string(&stderr_path)?
            );
        }
        Ok(unix
            .get(&url)
            .send()
            .ok()
            .filter(|response| response.status().is_success())
            .map(|_| ()))
    })?;
    let diagnostics = fs::read_to_string(&stderr_path)?;
    assert!(diagnostics.contains("top-level `acp`"));
    assert!(!diagnostics.contains("legacy-only-marker"));

    let before = fs::read(fixture.path("config.json"))?;
    let unauthorized = client(None)?
        .patch(format!("http://{address}{CONFIG_ROUTE}"))
        .json(&json!({"updates":[{"key":TIMEOUT,"value":77}]}))
        .send()?;
    assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(before, fs::read(fixture.path("config.json"))?);

    let set = fixture.config(&["set", TIMEOUT, "1500"])?;
    assert!(stderr(&set).contains("daemon_api"), "{}", stderr(&set));
    assert_eq!(json_output(set)?, 1500);
    let before = fs::read(fixture.path("config.json"))?;
    let rejected = fixture.config(&["set", TIMEOUT, "0"])?;
    assert!(!rejected.status.success());
    assert!(stderr(&rejected).contains("daemon rejected runtime config update"));
    assert!(!stderr(&rejected).contains("offline_store"));
    assert_eq!(before, fs::read(fixture.path("config.json"))?);
    let unset = fixture.config(&["unset", TIMEOUT])?;
    assert!(stderr(&unset).contains("daemon_api"), "{}", stderr(&unset));
    json_output(unset)?;
    assert_eq!(fixture.get(TIMEOUT)?, Value::Null);

    let env = format!("{PROFILE}.env");
    let program = format!("{PROFILE}.program");
    let ordinary = "local_apps.max_asset_bytes";
    let before = fs::read(fixture.path("config.json"))?;
    let invalid = patch(
        &unix,
        &url,
        json!([
            {"key":ordinary,"value":43210},
            {"key":env,"value":{"BAD":{"marker":TEST_MARKER}}},
            {"key":program,"value":123},
            {"key":format!("{PROFILE}.role"),"value":false}
        ]),
    )?;
    assert_eq!(invalid["changed"], false);
    assert!(invalid["results"]
        .as_array()
        .unwrap()
        .iter()
        .all(|result| result["effect"] == "rejected"));
    assert!(!invalid.to_string().contains(TEST_MARKER));
    assert_eq!(before, fs::read(fixture.path("config.json"))?);

    let accepted = patch(
        &unix,
        &url,
        json!([
            {"key":ordinary,"value":43210},
            {"key":env,"value":{"ACP_TEST_MARKER":TEST_MARKER}},
            {"key":program,"value":"/bin/sh"}
        ]),
    )?;
    assert_eq!(accepted["changed"], true);
    assert!(accepted["results"]
        .as_array()
        .unwrap()
        .iter()
        .all(|result| result["effect"] == "accepted_reload_scheduled"));
    assert!(!accepted.to_string().contains(TEST_MARKER));
    assert_eq!(fixture.get(ordinary)?, 43210);

    let generation = accepted["reload"]["requested_generation"].as_u64().unwrap();
    assert!(generation > 0);
    until("the accepted config generation to reload", || {
        let response: Value = unix.get(&url).send()?.error_for_status()?.json()?;
        assert!(!response.to_string().contains(TEST_MARKER));
        let reload = &response["reload"];
        assert_ne!(reload["state"], "failed", "{reload}");
        Ok((reload["state"] == "completed"
            && reload["completed_generation"]
                .as_u64()
                .is_some_and(|done| done >= generation))
        .then_some(()))
    })?;
    assert!(!fs::read_to_string(stderr_path)?.contains(TEST_MARKER));
    Ok(())
}

#[test]
fn acp_launch_uses_persisted_overrides_after_reload() -> Result<()> {
    // AppConfig loads from the process environment. Run the in-process host
    // in the same sealed environment used by the compiled CLI fixture.
    const ISOLATED: &str = "HOLON_TEST_ACP_LAUNCH_ISOLATED";
    if std::env::var_os(ISOLATED).is_some() {
        return tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(acp_launch_in_isolated_process());
    }
    let fixture = Fixture::new()?;
    let output = fixture
        .isolated_command(std::env::current_exe()?)
        .env(ISOLATED, "1")
        .args([
            "--exact",
            "acp_launch_uses_persisted_overrides_after_reload",
        ])
        .output()?;
    assert!(
        output.status.success(),
        "isolated launch fixture failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        stderr(&output)
    );
    Ok(())
}

async fn acp_launch_in_isolated_process() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.seed(json!({
        "model":{"default":"openai/gpt-5.4","fallbacks":[]},
        "providers":{"openai":{
            "transport":"openai_responses",
            "base_url":"http://127.0.0.1:0/v1",
            "auth":{"source":"none","kind":"none"}
        }},
        "runtime":{"acp":{"profiles":{"antigravity":{"program":fixture.path("absent-program")}}}}
    }))?;
    let probe = fixture.path("fake-acp.sh");
    let evidence = fixture.path("fake-acp-evidence");
    // Record real child process inputs; the fixture never starts an ACP peer.
    fs::write(
        &probe,
        "printf '%s\\n' \"$ACP_TEST_MARKER\" \"$@\" > \"$ACP_TEST_EVIDENCE\"\n",
    )?;

    let mut config = AppConfig::load_with_home(Some(fixture.0.path().to_path_buf()))?;
    config.user_home_dir = Some(fixture.0.path().to_path_buf());
    config.workspace_dir = fixture.path("workspace");
    config.default_agent_id = "fixture-parent".into();
    // Use normal runtime bootstrap, including the config snapshot initialized
    // for a newly spawned child. Its only model endpoint is non-dialable.
    let host = RuntimeHost::new(config)?;
    let parent = host.default_runtime().await?;
    let update = json!({"updates":[
        {"key":"runtime.acp.default_harness_profile","value":"antigravity"},
        {"key":format!("{PROFILE}.program"),"value":"/bin/sh"},
        {"key":format!("{PROFILE}.args"),"value":[probe,"after-reload"]},
        {"key":format!("{PROFILE}.env"),"value":{"ACP_TEST_MARKER":TEST_MARKER,"ACP_TEST_EVIDENCE":evidence}}
    ]});
    let response = router(AppState::for_unix(host.clone()))
        .oneshot(
            Request::patch(CONFIG_ROUTE)
                .header("content-type", "application/json")
                .body(Body::from(update.to_string()))?,
        )
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    let accepted: Value = serde_json::from_slice(&to_bytes(response.into_body(), 65536).await?)?;
    assert_eq!(accepted["changed"], true);
    let generation = accepted["reload"]["requested_generation"].as_u64().unwrap();
    assert!(generation > 0);

    tokio::time::timeout(Duration::from_secs(30), async {
        while host.config_reload_status().completed_generation < generation {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .context("waiting for the ACP config generation to reload")?;

    let resolution = parent
        .resolve_agent_model_request("InvokeAgent", None)
        .await?;
    let child = parent
        .agent_invocation_service()
        .invoke_with_execution_driver(
            InvokeAgentRequest {
                target: InvokeAgentTarget::NewSubagent {
                    template: None,
                    name: None,
                    workspace_mode: ChildAgentWorkspaceMode::Inherit,
                    model_resolution: Some(resolution),
                },
                message: "record the new launch inputs".into(),
                authority_class: AuthorityClass::OperatorInstruction,
            },
            Some(AgentExecutionDriver {
                kind: AgentExecutionDriverKind::Acp,
                harness_profile: None,
                role: None,
            }),
            // The ACP model comes from the reloaded persistent config in this test.
            None,
        )
        .await?;
    let launched = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if let Ok(text) = fs::read_to_string(&evidence) {
                if text.lines().count() >= 3 {
                    break text;
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    let task_status = if launched.is_err() {
        parent
            .task_record(&child.task_handle.task_id)
            .await?
            .map(|task| task.status)
    } else {
        None
    };
    host.shutdown().await?;
    let launched = launched.with_context(|| {
        format!("waiting for the reloaded ACP process to record its launch inputs; task status={task_status:?}")
    })?;
    assert_eq!(
        launched.lines().take(3).collect::<Vec<_>>(),
        [TEST_MARKER, "after-reload", "acp"]
    );
    Ok(())
}

#[tokio::test]
async fn acp_subagent_cli_commands_default_to_own_agent_over_unix_socket() -> Result<()> {
    let fixture = Fixture::new()?;
    let out_dir = fixture.path("cli-out");
    let probe = fixture.path("acp-cli-probe.sh");
    fs::write(
        &probe,
        "set -eu\n\
         mkdir -p \"$ACP_CLI_OUT_DIR\"\n\
         env > \"$ACP_CLI_OUT_DIR/env.txt\"\n\
         \"$ACP_HOLON_BIN\" context > \"$ACP_CLI_OUT_DIR/context.json\"\n\
         \"$ACP_HOLON_BIN\" inbox status > \"$ACP_CLI_OUT_DIR/inbox_status.json\"\n\
         \"$ACP_HOLON_BIN\" connector list > \"$ACP_CLI_OUT_DIR/connector_list.json\"\n\
         touch \"$ACP_CLI_OUT_DIR/done\"\n",
    )?;
    fixture.seed(json!({
        "model":{"default":"openai/gpt-5.4","fallbacks":[]},
        "providers":{"openai":{
            "transport":"openai_responses",
            "base_url":"http://127.0.0.1:0/v1",
            "auth":{"source":"none","kind":"none"}
        }},
        "runtime":{"acp":{"profiles":{"antigravity":{
            "program":"/bin/sh",
            "args":[probe],
            "env":{
                "ACP_HOLON_BIN": env!("CARGO_BIN_EXE_holon"),
                "ACP_CLI_OUT_DIR": out_dir
            }
        }}}}
    }))?;

    let mut config = AppConfig::load_with_home(Some(fixture.0.path().to_path_buf()))?;
    config.user_home_dir = Some(fixture.0.path().to_path_buf());
    config.workspace_dir = fixture.path("workspace");
    config.socket_path = fixture.path("run/holon.sock");
    config.default_agent_id = "fixture-parent".into();
    // Configure a daemon control token to prove the ACP subprocess never
    // receives HOLON_CONTROL_TOKEN yet still reaches the local Unix socket.
    config.control_token = Some("daemon-secret-token".into());

    let expected_home = config.home_dir.to_string_lossy().into_owned();
    let expected_socket = config.socket_path.to_string_lossy().into_owned();
    let host = RuntimeHost::new(config.clone())?;
    let listener = tokio::net::UnixListener::bind(&config.socket_path)?;
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let unix_router = router(AppState::for_unix(host.clone()));
    let server = tokio::spawn(async move {
        let _ = holon::http::serve_unix(listener, unix_router, shutdown_rx).await;
    });

    let parent = host.default_runtime().await?;
    let resolution = parent
        .resolve_agent_model_request("InvokeAgent", None)
        .await?;
    let child = parent
        .agent_invocation_service()
        .invoke_with_execution_driver(
            InvokeAgentRequest {
                target: InvokeAgentTarget::NewSubagent {
                    template: None,
                    name: Some("acp-cli-worker".into()),
                    workspace_mode: ChildAgentWorkspaceMode::Inherit,
                    model_resolution: Some(resolution),
                },
                message: "verify holon cli identity".into(),
                authority_class: AuthorityClass::OperatorInstruction,
            },
            Some(AgentExecutionDriver {
                kind: AgentExecutionDriverKind::Acp,
                harness_profile: Some("antigravity".into()),
                role: None,
            }),
            None,
        )
        .await?;

    let done_marker = out_dir.join("done");
    let finished = tokio::time::timeout(Duration::from_secs(30), async {
        while !done_marker.exists() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;

    let _ = shutdown_tx.send(true);
    let _ = server.await;
    host.shutdown().await?;

    finished.context("waiting for ACP probe script to run holon CLI commands")?;

    let env_map: std::collections::BTreeMap<String, String> =
        fs::read_to_string(out_dir.join("env.txt"))?
            .lines()
            .filter_map(|line| line.split_once('='))
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
    let child_id = child.agent_id.as_str();
    assert_ne!(child_id, "fixture-parent");
    assert_eq!(env_map.get("HOLON_RUNTIME").map(String::as_str), Some("1"));
    assert_eq!(
        env_map.get("HOLON_HOME").map(String::as_str),
        Some(expected_home.as_str())
    );
    assert_eq!(
        env_map.get("HOLON_SOCKET_PATH").map(String::as_str),
        Some(expected_socket.as_str())
    );
    assert_eq!(
        env_map.get("HOLON_AGENT_ID").map(String::as_str),
        Some(child_id)
    );
    assert_eq!(
        env_map.get("HOLON_CALLER_AGENT_ID").map(String::as_str),
        Some(child_id)
    );
    assert_eq!(
        env_map
            .get("HOLON_CALLER_AUTHORITY_CLASS")
            .map(String::as_str),
        Some("operator_instruction")
    );
    assert!(!env_map.contains_key("HOLON_CONTROL_TOKEN"));
    assert!(!env_map.contains_key("HOLON_CONTROL_AUTH_MODE"));
    assert!(!env_map.contains_key("HOLON_EXTERNAL_TRIGGER_URL"));
    assert!(!env_map.contains_key("HOLON_CALLER_SOURCE_TURN_ID"));

    let context_json: Value =
        serde_json::from_str(&fs::read_to_string(out_dir.join("context.json"))?)?;
    assert_eq!(context_json["mode"], "agent");
    assert_eq!(context_json["context"]["caller_agent_id"], child_id);
    assert_eq!(
        context_json["context"]["inherited_authority_class"],
        "operator_instruction"
    );

    let inbox_json: Value =
        serde_json::from_str(&fs::read_to_string(out_dir.join("inbox_status.json"))?)?;
    assert_eq!(inbox_json["head_position"], 0);
    assert_eq!(inbox_json["unread_count"], 0);

    let connector_json: Value =
        serde_json::from_str(&fs::read_to_string(out_dir.join("connector_list.json"))?)?;
    assert_eq!(connector_json["ok"], true);
    assert_eq!(connector_json["agent_id"], child_id);
    Ok(())
}
