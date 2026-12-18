//! Session establishment against a peer that requires `authenticate`, as
//! `agy acp` does on a host without login state (#5555).
//!
//! The peer below has no login state. It advertises `gemini-api-key`, rejects
//! every session method with `-32000`, and activates that method only when the
//! harness process was launched with the API key.

use std::sync::Mutex;

use super::*;

/// What `agy acp` advertises without login state.
const AUTH_METHODS: [(&str, &str); 2] = [
    ("oauth-personal", "Personal OAuth"),
    ("gemini-api-key", "Gemini API key"),
];

/// Variables `agy` reads an API key from.
const API_KEY_ENV: [&str; 2] = ["GEMINI_API_KEY", "GOOGLE_API_KEY"];

#[derive(Default)]
struct AuthPeerLog {
    methods: Vec<String>,
    /// `methodId` of every `authenticate` request, in order.
    authenticate_ids: Vec<String>,
    /// Environment of every harness process this peer stood in for.
    spawn_envs: Vec<std::collections::BTreeMap<String, String>>,
}

async fn run_authenticating_peer(
    stream: tokio::io::DuplexStream,
    log: Arc<Mutex<AuthPeerLog>>,
    activates_api_key: bool,
    launched_with_api_key: bool,
) {
    let (read_half, mut write_half) = tokio::io::split(stream);
    let mut lines = BufReader::new(read_half).lines();
    let mut authenticated = false;

    while let Ok(Some(line)) = lines.next_line().await {
        if line.trim().is_empty() {
            continue;
        }
        let frame = Frame::parse(&line).expect("mock peer frame");
        let Frame::Request { id, method, params } = frame else {
            continue;
        };
        log.lock().unwrap().methods.push(method.clone());
        let reply = match method.as_str() {
            "initialize" => Frame::Response {
                id,
                result: json!({
                    "protocolVersion": 1,
                    "agentCapabilities": {},
                    "authMethods": AUTH_METHODS
                        .iter()
                        .map(|(id, name)| json!({"id": id, "name": name}))
                        .collect::<Vec<_>>(),
                }),
            },
            "authenticate" => {
                let method_id = params
                    .as_ref()
                    .and_then(|params| params.get("methodId"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                log.lock().unwrap().authenticate_ids.push(method_id.clone());
                authenticated =
                    method_id == "gemini-api-key" && activates_api_key && launched_with_api_key;
                let methods = if authenticated {
                    json!([])
                } else {
                    json!([{"id": "oauth-personal"}])
                };
                Frame::Response {
                    id,
                    result: json!({"authenticated": authenticated, "methods": methods}),
                }
            }
            "session/new" | "session/resume" | "session/load" if authenticated => Frame::Response {
                id,
                result: json!({"sessionId": "s1"}),
            },
            // No login state: until a method is activated, sessions stay closed.
            "session/new" | "session/resume" | "session/load" => Frame::Error {
                id,
                error: holon_acp::RpcError {
                    code: holon_acp::AUTHENTICATION_REQUIRED,
                    message: "Authentication required".into(),
                    data: None,
                },
            },
            "session/prompt" => {
                write_peer_frame(
                    &mut write_half,
                    Frame::Notification {
                        method: "session/update".into(),
                        params: Some(json!({
                            "sessionId": param_session_id(&params),
                            "update": {
                                "sessionUpdate": "agent_message_chunk",
                                "content": {"type": "text", "text": "authenticated round"},
                            },
                        })),
                    },
                )
                .await;
                Frame::Response {
                    id,
                    result: json!({"stopReason": "end_turn"}),
                }
            }
            other => Frame::Error {
                id,
                error: holon_acp::RpcError {
                    code: -32601,
                    message: format!("unsupported method {other}"),
                    data: None,
                },
            },
        };
        write_peer_frame(&mut write_half, reply).await;
    }
}

/// Install the peer and record what every harness process received.
async fn install_authenticating_peer(
    runtime: &RuntimeHandle,
    activates_api_key: bool,
) -> Arc<Mutex<AuthPeerLog>> {
    let log = Arc::new(Mutex::new(AuthPeerLog::default()));
    let factory_log = Arc::clone(&log);
    runtime
        .install_acp_test_harness(Arc::new(move |handler, env| {
            let launched_with_api_key = env
                .iter()
                .any(|(name, value)| API_KEY_ENV.contains(&name.as_str()) && !value.is_empty());
            factory_log
                .lock()
                .unwrap()
                .spawn_envs
                .push(env.iter().cloned().collect());
            let (client_io, server_io) = tokio::io::duplex(64 * 1024);
            tokio::spawn(run_authenticating_peer(
                server_io,
                Arc::clone(&factory_log),
                activates_api_key,
                launched_with_api_key,
            ));
            // Same hand-off as `spawn_harness`: the client learns only what
            // the harness process received.
            let client = Arc::new(AcpClient::new(client_io, handler).with_harness_env(env));
            let group = Arc::new(TestProcessGroup::default());
            let process: Arc<tokio::sync::Mutex<Box<dyn RunningProcess>>> =
                Arc::new(tokio::sync::Mutex::new(Box::new(TestHarnessProcess {
                    group: Arc::clone(&group),
                    exited: false,
                })));
            AcpTestHarness {
                client,
                process,
                group: Some(group),
            }
        }))
        .await;
    log
}

/// A profile-level credential, the way an operator configures one.
fn profile_env(entries: &[(&str, &str)]) -> crate::config::AcpConfigFile {
    let overrides = crate::config::AcpHarnessProfileConfigFile {
        env: Some(
            entries
                .iter()
                .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
                .collect(),
        ),
        ..Default::default()
    };
    let mut config = crate::config::AcpConfigFile::default();
    config
        .profiles
        .insert(holon_acp::antigravity::NAME.to_string(), overrides);
    config
}

async fn run_turn(runtime: &RuntimeHandle) -> Result<AcpTurnResult> {
    let root = tempdir().unwrap();
    runtime
        .run_acp_turn(
            "default",
            "hello",
            &[],
            &execution(root.path(), true),
            &antigravity_binding(),
            &acp_turn_metadata(),
            CancellationToken::new(),
        )
        .await
}

/// Remove API keys a developer host may export, so the harness has no
/// credential wherever the test runs. Restores the originals on drop.
struct HostCredentialGuard {
    snapshots: Vec<(String, Option<std::ffi::OsString>)>,
    _lock: std::sync::MutexGuard<'static, ()>,
}

fn without_host_api_keys() -> HostCredentialGuard {
    let lock = crate::test_env::lock_env();
    let mut snapshots = Vec::new();
    for key in API_KEY_ENV {
        snapshots.push((key.to_string(), std::env::var_os(key)));
        std::env::remove_var(key);
    }
    HostCredentialGuard {
        snapshots,
        _lock: lock,
    }
}

impl Drop for HostCredentialGuard {
    fn drop(&mut self) {
        for (key, original) in &self.snapshots {
            match original {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
    }
}

/// #5555: no login state on the host, the key only in the harness environment
/// (here through `runtime.acp.profiles.<name>.env`), and a harness that
/// rejects sessions until `authenticate`.
#[tokio::test]
async fn env_api_key_opens_the_first_session_without_login_state() {
    let (_home, _workspace, runtime) = acp_continuity_runtime();
    let peer = install_authenticating_peer(&runtime, true).await;
    runtime.set_acp_config_for_test(profile_env(&[("GEMINI_API_KEY", "test-key")]));

    let result = run_turn(&runtime)
        .await
        .expect("the turn completes after `authenticate`");

    assert_eq!(result.text, "authenticated round");
    let log = peer.lock().unwrap();
    assert_eq!(log.authenticate_ids, ["gemini-api-key"]);
    assert_eq!(
        log.methods,
        [
            "initialize",
            "session/new",
            "authenticate",
            "session/new",
            "session/prompt",
        ]
    );
    assert_eq!(
        log.spawn_envs[0].get("GEMINI_API_KEY").map(String::as_str),
        Some("test-key"),
        "the credential reached the harness process"
    );
}

#[tokio::test]
async fn without_a_credential_the_turn_settles_as_auth_error_without_authenticate() {
    let _guard = without_host_api_keys();
    let (_home, _workspace, runtime) = acp_continuity_runtime();
    let peer = install_authenticating_peer(&runtime, true).await;

    let error = match run_turn(&runtime).await {
        Ok(_) => panic!("the harness stays unauthenticated"),
        Err(error) => error,
    };

    let descriptor = crate::runtime_error::describe_runtime_error(&error);
    assert_eq!(descriptor.code, "auth_error");
    assert!(!descriptor.retryable);
    assert!(
        descriptor.operator_message.contains("antigravity"),
        "{}",
        descriptor.operator_message
    );
    assert!(descriptor
        .recovery_hint
        .as_deref()
        .is_some_and(|hint| hint.contains("agy acp --login")));
    assert_eq!(
        peer.lock().unwrap().methods,
        ["initialize", "session/new"],
        "no credential means nothing to activate"
    );
}

/// A credential the harness refuses is still an authentication failure: one
/// `authenticate` attempt, then the `-32000` outcome, with no retry of the
/// session call.
///
/// The attempted method is not asserted through `operator_message`: a method
/// id such as `gemini-api-key` is credential-shaped text, and operator-facing
/// error text containing it is redacted as a whole by
/// `sanitize_runtime_error_text`. The method stays named on the `holon-acp`
/// error (`crates/holon-acp/src/client/tests.rs`).
#[tokio::test]
async fn a_rejected_credential_settles_as_auth_error_after_one_attempt() {
    let (_home, _workspace, runtime) = acp_continuity_runtime();
    // The key reaches the harness, but the harness does not accept it.
    let peer = install_authenticating_peer(&runtime, false).await;
    runtime.set_acp_config_for_test(profile_env(&[("GEMINI_API_KEY", "bad-key")]));

    let error = match run_turn(&runtime).await {
        Ok(_) => panic!("a rejected credential is still an authentication failure"),
        Err(error) => error,
    };

    let descriptor = crate::runtime_error::describe_runtime_error(&error);
    assert_eq!(descriptor.code, "auth_error");
    assert!(!descriptor.retryable);
    assert_eq!(
        descriptor.safe_context.get("stage").map(String::as_str),
        Some("acp_authentication")
    );
    assert!(
        descriptor
            .recovery_hint
            .as_deref()
            .is_some_and(|hint| hint.contains("agy acp --login")),
        "the recovery hint survives redaction: {:?}",
        descriptor.recovery_hint
    );
    let log = peer.lock().unwrap();
    assert_eq!(log.authenticate_ids, ["gemini-api-key"]);
    assert_eq!(
        log.methods,
        ["initialize", "session/new", "authenticate"],
        "one attempt, then the failure is reported"
    );
}
