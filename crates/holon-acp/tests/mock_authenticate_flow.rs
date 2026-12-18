//! The `authenticate` handshake step against an in-process mock ACP server.
//!
//! The mock has no login state, like `agy acp` on a clean host: it advertises
//! its auth methods, rejects every session method with `-32000`, and accepts
//! sessions only after `authenticate` activated one of them.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use holon_acp::jsonrpc::{Frame, RpcId};
use holon_acp::{
    AcpClient, AcpError, ClientCapabilities, InitializeParams, RpcError, SessionLoadParams,
    SessionNewParams, SessionResumeParams,
};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream};

/// What `agy acp` advertises on a clean host.
const AGY_METHODS: [&str; 3] = ["oauth-personal", "gemini-api-key", "agent-platform"];

const API_KEY_ENV: [(&str, &str); 1] = [("GEMINI_API_KEY", "test-key")];

/// How the peer answers `authenticate`.
#[derive(Clone, Copy, Debug)]
enum AuthenticateReply {
    /// `authenticated: true`; session methods work from then on.
    Activated,
    /// `authenticated: false`, naming the method that is still required.
    Rejected,
    /// Acknowledged, but the credential did not work and sessions stay rejected.
    StillRequired,
    /// The peer does not implement `authenticate`.
    Unsupported,
}

#[derive(Clone, Copy, Debug)]
struct Peer {
    /// `authMethods` in the `initialize` result.
    advertised: &'static [&'static str],
    /// `authMethods` repeated inside the `-32000` rejection, if any.
    rejection_lists: &'static [&'static str],
    authenticate: AuthenticateReply,
}

impl Peer {
    fn new(advertised: &'static [&'static str], authenticate: AuthenticateReply) -> Self {
        Self {
            advertised,
            rejection_lists: &[],
            authenticate,
        }
    }
}

#[derive(Default)]
struct PeerLog {
    methods: Vec<String>,
    /// `methodId` of every `authenticate` request, in order.
    authenticate_ids: Vec<String>,
}

async fn write_frame(writer: &mut (impl AsyncWriteExt + Unpin), frame: Frame) {
    let mut line = frame.to_line().unwrap();
    line.push('\n');
    writer.write_all(line.as_bytes()).await.unwrap();
    writer.flush().await.unwrap();
}

async fn run_peer(stream: DuplexStream, peer: Peer, log: Arc<Mutex<PeerLog>>) {
    let (read_half, mut write_half) = tokio::io::split(stream);
    let mut lines = BufReader::new(read_half).lines();
    let mut authenticated = false;

    while let Some(line) = lines.next_line().await.unwrap() {
        if line.trim().is_empty() {
            continue;
        }
        let frame = Frame::parse(&line).unwrap();
        let Frame::Request { id, method, params } = frame else {
            continue;
        };
        {
            let mut log = log.lock().unwrap();
            log.methods.push(method.clone());
            if method == "authenticate" {
                log.authenticate_ids.push(
                    params
                        .as_ref()
                        .and_then(|params| params.get("methodId"))
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                );
            }
        }
        let rejection = |id: RpcId| Frame::Error {
            id,
            error: RpcError {
                code: -32000,
                message: "Authentication required".into(),
                data: if peer.rejection_lists.is_empty() {
                    None
                } else {
                    Some(json!({ "authMethods": peer.rejection_lists }))
                },
            },
        };
        let reply = match method.as_str() {
            "initialize" => Frame::Response {
                id,
                result: json!({
                    "protocolVersion": 1,
                    "agentCapabilities": {
                        "loadSession": true,
                        "sessionCapabilities": {"resume": {}},
                    },
                    "authMethods": peer
                        .advertised
                        .iter()
                        .map(|id| json!({"id": id, "name": id}))
                        .collect::<Vec<_>>(),
                }),
            },
            "authenticate" => match peer.authenticate {
                AuthenticateReply::Activated => {
                    authenticated = true;
                    Frame::Response {
                        id,
                        result: json!({"authenticated": true}),
                    }
                }
                AuthenticateReply::Rejected => Frame::Response {
                    id,
                    result: json!({
                        "authenticated": false,
                        "methods": [{"id": "oauth-personal"}],
                    }),
                },
                AuthenticateReply::StillRequired => Frame::Response {
                    id,
                    result: Value::Null,
                },
                AuthenticateReply::Unsupported => Frame::Error {
                    id,
                    error: RpcError::new(-32601, "Method not found"),
                },
            },
            "session/new" if authenticated => Frame::Response {
                id,
                result: json!({"sessionId": "s1"}),
            },
            "session/resume" | "session/load" if authenticated => Frame::Response {
                id,
                result: Value::Null,
            },
            // Until a method is activated, every session method is rejected.
            "session/new" | "session/resume" | "session/load" => rejection(id),
            other => Frame::Error {
                id,
                error: RpcError::new(-32601, format!("unsupported method {other}")),
            },
        };
        write_frame(&mut write_half, reply).await;
    }
}

/// Start a client whose harness process was launched with exactly `env`.
async fn start(peer: Peer, env: &[(&str, &str)]) -> (AcpClient, Arc<Mutex<PeerLog>>) {
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let log = Arc::new(Mutex::new(PeerLog::default()));
    tokio::spawn(run_peer(server_io, peer, Arc::clone(&log)));
    let client = AcpClient::with_deny_all(client_io)
        .with_request_timeout(Duration::from_secs(5))
        .with_harness_env(
            env.iter()
                .map(|(name, value)| ((*name).to_string(), (*value).to_string())),
        );
    (client, log)
}

/// Start a client and complete `initialize`, as the runtime always does first.
async fn initialized(peer: Peer, env: &[(&str, &str)]) -> (AcpClient, Arc<Mutex<PeerLog>>) {
    let (client, log) = start(peer, env).await;
    client
        .initialize(InitializeParams::new(ClientCapabilities::trimmed()))
        .await
        .unwrap();
    let handshake = client.handshake().await.unwrap();
    assert_eq!(handshake.auth_method_ids(), peer.advertised);
    (client, log)
}

fn methods(log: &Arc<Mutex<PeerLog>>) -> Vec<String> {
    log.lock().unwrap().methods.clone()
}

fn authenticate_ids(log: &Arc<Mutex<PeerLog>>) -> Vec<String> {
    log.lock().unwrap().authenticate_ids.clone()
}

fn authentication_failure(error: AcpError) -> (String, Vec<String>) {
    match error {
        AcpError::AuthenticationRequired {
            message,
            auth_methods,
        } => (message, auth_methods),
        other => panic!("expected an authentication failure, got {other:?}"),
    }
}

async fn new_session(client: &AcpClient) -> Result<holon_acp::SessionInfo, AcpError> {
    client
        .new_session(SessionNewParams::new("/work/repo"))
        .await
}

/// Acceptance for #5555: no host login state, only `GEMINI_API_KEY` in the
/// harness environment, and a peer that requires `authenticate`.
#[tokio::test]
async fn env_api_key_opens_a_session_on_a_peer_without_login_state() {
    let (client, log) = initialized(
        Peer::new(&AGY_METHODS, AuthenticateReply::Activated),
        &[
            ("HOME", "/home/clean"),
            ("PATH", "/usr/bin"),
            ("GEMINI_API_KEY", "test-key"),
        ],
    )
    .await;

    let session = new_session(&client).await.unwrap();

    assert_eq!(session.session_id, "s1");
    assert_eq!(
        methods(&log),
        ["initialize", "session/new", "authenticate", "session/new"]
    );
    assert_eq!(authenticate_ids(&log), ["gemini-api-key"]);
}

#[tokio::test]
async fn a_rejection_without_a_usable_credential_is_returned_unchanged() {
    let (client, log) =
        initialized(Peer::new(&AGY_METHODS, AuthenticateReply::Activated), &[]).await;

    let (message, auth_methods) = authentication_failure(new_session(&client).await.unwrap_err());

    assert_eq!(message, "Authentication required");
    assert!(
        auth_methods.is_empty(),
        "the peer's rejection carried no list: {auth_methods:?}"
    );
    assert_eq!(methods(&log), ["initialize", "session/new"]);
}

#[tokio::test]
async fn a_credential_no_advertised_method_uses_is_never_sent() {
    // The peer only offers interactive logins, so the API key is not a way in.
    let (client, log) = initialized(
        Peer::new(
            &["oauth-personal", "terminal-login"],
            AuthenticateReply::Activated,
        ),
        &API_KEY_ENV,
    )
    .await;

    authentication_failure(new_session(&client).await.unwrap_err());

    assert_eq!(methods(&log), ["initialize", "session/new"]);
}

#[tokio::test]
async fn methods_repeated_in_the_rejection_also_select_the_credential() {
    // The handshake advertised nothing; the rejection itself names the method.
    let peer = Peer {
        advertised: &[],
        rejection_lists: &["gemini-api-key"],
        authenticate: AuthenticateReply::Activated,
    };
    let (client, log) = initialized(peer, &API_KEY_ENV).await;

    new_session(&client).await.unwrap();

    assert_eq!(authenticate_ids(&log), ["gemini-api-key"]);
}

#[tokio::test]
async fn a_rejected_authenticate_reports_the_method_tried() {
    let (client, log) = initialized(
        Peer::new(&AGY_METHODS, AuthenticateReply::Rejected),
        &API_KEY_ENV,
    )
    .await;

    let (message, auth_methods) = authentication_failure(new_session(&client).await.unwrap_err());

    assert!(
        message.contains("`authenticate` with `gemini-api-key` was rejected"),
        "{message}"
    );
    assert_eq!(auth_methods, ["oauth-personal"]);
    assert_eq!(methods(&log), ["initialize", "session/new", "authenticate"]);
}

#[tokio::test]
async fn a_session_still_rejected_after_authenticate_does_not_loop() {
    let (client, log) = initialized(
        Peer::new(&AGY_METHODS, AuthenticateReply::StillRequired),
        &API_KEY_ENV,
    )
    .await;

    let (message, _) = authentication_failure(new_session(&client).await.unwrap_err());
    assert!(
        message.contains("still required after `authenticate` with `gemini-api-key`"),
        "{message}"
    );
    assert_eq!(
        methods(&log),
        ["initialize", "session/new", "authenticate", "session/new"]
    );

    // The one attempt is spent for this connection.
    authentication_failure(new_session(&client).await.unwrap_err());
    assert_eq!(
        methods(&log),
        [
            "initialize",
            "session/new",
            "authenticate",
            "session/new",
            "session/new",
        ]
    );
}

#[tokio::test]
async fn a_peer_without_authenticate_still_fails_as_unauthenticated() {
    let (client, _log) = initialized(
        Peer::new(&AGY_METHODS, AuthenticateReply::Unsupported),
        &API_KEY_ENV,
    )
    .await;

    let (message, auth_methods) = authentication_failure(new_session(&client).await.unwrap_err());

    assert!(
        message.contains("`authenticate` with `gemini-api-key` failed")
            && message.contains("-32601"),
        "{message}"
    );
    assert_eq!(auth_methods, AGY_METHODS);
}

#[tokio::test]
async fn resume_and_load_share_the_one_authenticate_attempt() {
    let (client, log) = initialized(
        Peer::new(&AGY_METHODS, AuthenticateReply::Activated),
        &API_KEY_ENV,
    )
    .await;

    let resumed = client
        .resume_session(SessionResumeParams::new("s1"))
        .await
        .unwrap();
    let loaded = client
        .load_session(SessionLoadParams::new("s1"))
        .await
        .unwrap();

    assert_eq!(
        (resumed.session_id.as_str(), loaded.session_id.as_str()),
        ("s1", "s1")
    );
    assert_eq!(
        methods(&log),
        [
            "initialize",
            "session/resume",
            "authenticate",
            "session/resume",
            "session/load",
        ]
    );
    assert_eq!(authenticate_ids(&log), ["gemini-api-key"]);
}

#[tokio::test]
async fn adc_credentials_activate_the_agent_platform_method() {
    let (client, log) = initialized(
        Peer::new(&AGY_METHODS, AuthenticateReply::Activated),
        &[("GOOGLE_CLOUD_PROJECT", "project"), ("AGY_ADC_AUTH", "1")],
    )
    .await;

    new_session(&client).await.unwrap();

    assert_eq!(authenticate_ids(&log), ["agent-platform"]);
}
