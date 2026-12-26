//! Rules behind the automatic `authenticate` recovery.
//!
//! The wire exchange itself is covered by `tests/mock_authenticate_flow.rs`.

use std::collections::BTreeSet;

use serde_json::json;

use super::*;
use crate::error::{RpcError, AUTHENTICATION_REQUIRED};

fn harness_env(names: &[&str]) -> HarnessEnv {
    HarnessEnv::from_launch_env(
        names
            .iter()
            .map(|name| ((*name).to_string(), "set".to_string())),
    )
}

#[tokio::test]
async fn tier_suffix_requires_an_exact_base_and_preserves_verbatim_choices() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let (client_io, server_io) = tokio::io::duplex(16 * 1024);
    let (server_read, mut server_write) = tokio::io::split(server_io);
    let (sent, mut received) = tokio::sync::mpsc::unbounded_channel();
    let server = tokio::spawn(async move {
        let mut lines = BufReader::new(server_read).lines();
        while let Some(line) = lines.next_line().await.unwrap() {
            let req: serde_json::Value = serde_json::from_str(&line).unwrap();
            let result = match req["method"].as_str().unwrap() {
                "initialize" => json!({"protocolVersion": 1, "agentCapabilities": {}}),
                "session/set_config_option" => {
                    sent.send(req["params"]["value"].clone()).unwrap();
                    let current = if req["params"]["sessionId"] == "verbatim" {
                        "gemini-4-carbon-high"
                    } else {
                        "gemini-4-carbon"
                    };
                    let mut options = vec![json!({
                        "id": "model", "type": "select", "currentValue": current
                    })];
                    if req["params"]["sessionId"] != "no-thinking" {
                        options.push(
                            json!({"id": "tier", "category": "thought_level", "type": "select"}),
                        );
                    }
                    json!({"configOptions": options})
                }
                _ => continue,
            };
            let reply = json!({"jsonrpc": "2.0", "id": req["id"], "result": result});
            server_write
                .write_all(format!("{reply}\n").as_bytes())
                .await
                .unwrap();
        }
    });
    let (read, write) = tokio::io::split(client_io);
    let client = AcpClient::from_split(read, write, Arc::new(DenyAllHandler));
    client
        .initialize(InitializeParams::new(Default::default()))
        .await
        .unwrap();

    let base = "gemini-4-carbon";
    let high = "gemini-4-carbon-high";
    for (id, requested, advertised, wire, confirmed) in [
        ("base", high, vec![base], base, true),
        ("low", "gemini-4-carbon-low", vec![base], base, true),
        ("medium", "gemini-4-carbon-medium", vec![base], base, true),
        ("xhigh", "gemini-4-carbon-xhigh", vec![base], base, true),
        ("verbatim", high, vec![base, high], high, true),
        ("verbatim-mismatch", high, vec![base, high], high, false),
        ("echo-only", high, vec![], high, true),
        ("no-thinking", high, vec![], high, false),
        (
            "unknown",
            "gemini-4-carbon-max",
            vec![base],
            "gemini-4-carbon-max",
            false,
        ),
        (
            "mismatch",
            "gemini-4-neon-high",
            vec!["gemini-4-neon"],
            "gemini-4-neon",
            false,
        ),
    ] {
        let mut session: SessionInfo = serde_json::from_value(json!({
            "sessionId": id,
            "configOptions": [{
                "id": "model", "type": "select", "category": "model",
                "options": advertised.iter().map(|value| json!({"value": value})).collect::<Vec<_>>()
            }]
        })).unwrap();
        let result = client.select_session_model(&mut session, requested).await;
        assert_eq!(received.try_recv().unwrap(), wire, "{id}");
        if confirmed {
            assert_eq!(result.unwrap(), SessionModelSelection::Confirmed, "{id}");
        } else {
            assert!(matches!(result, Err(AcpError::Protocol(_))), "{id}");
        }
    }
    server.abort();
}

fn ids(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| value.to_string()).collect()
}

fn choice(id: &str) -> SessionModelChoice {
    SessionModelChoice {
        id: id.to_owned(),
        name: id.to_owned(),
    }
}

fn selection_error(
    requested: &str,
    current: Option<&str>,
    choices: &[SessionModelChoice],
) -> String {
    confirm_model(requested, current, choices)
        .err()
        .expect("mismatch or missing echo fails")
        .to_string()
}

#[test]
fn model_selection_failure_reports_advertised_choices() {
    let error = selection_error(
        "claude-opus-5-5-high",
        Some("claude-opus-5-5"),
        &[choice("claude-opus-5-5"), choice("gemini-x")],
    );
    assert!(
        error.contains("harness still reports model `claude-opus-5-5`"),
        "{error}"
    );
    assert!(
        error.contains("requested `claude-opus-5-5-high`"),
        "{error}"
    );
    assert!(error.contains("`claude-opus-5-5`, `gemini-x`"), "{error}");
}

#[test]
fn model_selection_failure_without_advertisement_keeps_ids_and_suggests_next_steps() {
    let error = selection_error("missing", Some("harness-default"), &[]);
    assert!(
        error.contains("harness still reports model `harness-default`"),
        "{error}"
    );
    assert!(error.contains("requested `missing`"), "{error}");
    assert!(error.contains("advertised no model choices"), "{error}");
    assert!(error.contains("omit `model`"), "{error}");

    let error = selection_error("missing", None, &[]);
    assert!(
        error.contains("harness did not confirm the selected model `missing`"),
        "{error}"
    );
    assert!(error.contains("`acp_model` view"), "{error}");
}

#[test]
fn matching_echo_confirms_without_error() {
    let outcome = confirm_model("m", Some("m"), &[])
        .ok()
        .expect("matching echo confirms");
    assert!(matches!(outcome, SessionModelSelection::Confirmed));
}

#[test]
fn harness_env_keeps_only_names_that_carry_a_value() {
    let env = HarnessEnv::from_launch_env(
        [
            ("GEMINI_API_KEY".to_string(), "secret".to_string()),
            ("GOOGLE_API_KEY".to_string(), String::new()),
            ("HOME".to_string(), "/home/dev".to_string()),
        ]
        .into_iter(),
    );
    assert_eq!(
        env.0,
        BTreeSet::from([env_key("GEMINI_API_KEY"), env_key("HOME")])
    );
    assert!(env.contains("GEMINI_API_KEY"));
    assert!(!env.contains("GOOGLE_API_KEY"));
    assert!(!env.contains("GEMINI_API"));
    // The value never enters the client.
    assert!(!format!("{env:?}").contains("secret"));
}

#[test]
fn selects_the_first_advertised_method_the_harness_env_can_satisfy() {
    // `agy acp` advertises these three; only an API key reached the harness.
    let advertised = ids(&["oauth-personal", "gemini-api-key", "agent-platform"]);
    assert_eq!(
        select_env_auth_method(&advertised, &harness_env(&["GEMINI_API_KEY"])),
        Some("gemini-api-key")
    );
    assert_eq!(
        select_env_auth_method(&advertised, &harness_env(&["GOOGLE_API_KEY"])),
        Some("gemini-api-key")
    );
    // The peer's order decides when more than one credential is present.
    assert_eq!(
        select_env_auth_method(
            &advertised,
            &harness_env(&["GOOGLE_API_KEY", "GOOGLE_CLOUD_PROJECT"])
        ),
        Some("gemini-api-key")
    );
    let adc_first = ids(&["agent-platform", "gemini-api-key"]);
    assert_eq!(
        select_env_auth_method(
            &adc_first,
            &harness_env(&["GOOGLE_API_KEY", "AGY_ADC_AUTH"])
        ),
        Some("agent-platform")
    );
}

#[test]
fn selects_nothing_without_a_matching_credential() {
    // An API key cannot satisfy an interactive login method.
    let login_only = ids(&["oauth-personal", "terminal-login"]);
    assert_eq!(
        select_env_auth_method(&login_only, &harness_env(&["GEMINI_API_KEY"])),
        None
    );
    assert_eq!(
        select_env_auth_method(&login_only, &HarnessEnv::default()),
        None
    );

    // The method is advertised, but its credential never reached the harness.
    let api_key = ids(&["gemini-api-key"]);
    assert_eq!(
        select_env_auth_method(&api_key, &harness_env(&["HOME"])),
        None
    );
    assert_eq!(
        select_env_auth_method(&api_key, &HarnessEnv::default()),
        None
    );

    // An unknown method id is never selected.
    let unknown = ids(&["api-key"]);
    assert_eq!(
        select_env_auth_method(&unknown, &harness_env(&["GEMINI_API_KEY"])),
        None
    );
}

#[test]
fn authenticate_request_carries_only_the_method_id() {
    let request = AuthenticateRequest::new("gemini-api-key");
    assert_eq!(
        serde_json::to_value(&request).unwrap(),
        json!({"methodId": "gemini-api-key"})
    );
}

#[test]
fn authenticate_result_rejects_only_an_explicit_false() {
    // Peers that only acknowledge stay valid: the repeated request decides.
    assert!(parse_authenticate_result(json!({"authenticated": true})).is_ok());
    assert!(parse_authenticate_result(json!({})).is_ok());
    assert!(parse_authenticate_result(json!(null)).is_ok());

    let rejected = parse_authenticate_result(json!({
        "authenticated": false,
        "methods": [{"id": "oauth-personal", "name": "Personal OAuth"}],
    }))
    .unwrap_err();
    match rejected {
        AcpError::AuthenticationRequired { auth_methods, .. } => {
            assert_eq!(auth_methods, ids(&["oauth-personal"]));
        }
        other => panic!("unexpected classification: {other:?}"),
    }

    assert!(matches!(
        parse_authenticate_result(json!("ok")).unwrap_err(),
        AcpError::Protocol(_)
    ));
}

#[test]
fn failed_authenticate_stays_an_authentication_failure() {
    let advertised = ids(&["oauth-personal", "gemini-api-key"]);

    // The peer answered the request with an RPC error of its own.
    let unsupported = authentication_attempt_failure(
        "gemini-api-key",
        &advertised,
        AcpError::from_rpc(RpcError::new(-32601, "Method not found"), None),
    );
    match unsupported {
        AcpError::AuthenticationRequired {
            message,
            auth_methods,
        } => {
            assert!(
                message.contains("`authenticate` with `gemini-api-key` failed: "),
                "{message}"
            );
            assert!(message.contains("-32601"), "{message}");
            assert_eq!(auth_methods, advertised);
        }
        other => panic!("unexpected classification: {other:?}"),
    }

    // The peer rejected the method without naming what remains, so the
    // advertised methods stay in the report.
    let rejected = authentication_attempt_failure(
        "gemini-api-key",
        &advertised,
        AcpError::from_rpc(
            RpcError {
                code: AUTHENTICATION_REQUIRED,
                message: "Authentication required".into(),
                data: None,
            },
            None,
        ),
    );
    match rejected {
        AcpError::AuthenticationRequired {
            message,
            auth_methods,
        } => {
            assert!(
                message.contains("`authenticate` with `gemini-api-key` was rejected: "),
                "{message}"
            );
            assert_eq!(auth_methods, advertised);
        }
        other => panic!("unexpected classification: {other:?}"),
    }

    // A dropped connection or an expired deadline is reported as what it is.
    assert!(matches!(
        authentication_attempt_failure("gemini-api-key", &advertised, AcpError::Closed),
        AcpError::Closed
    ));
    assert!(matches!(
        authentication_attempt_failure(
            "gemini-api-key",
            &advertised,
            AcpError::Timeout {
                method: "authenticate".into()
            }
        ),
        AcpError::Timeout { .. }
    ));
}

fn thinking_choice(value: &str, name: &str) -> SessionThinkingChoice {
    SessionThinkingChoice {
        value: value.to_owned(),
        name: name.to_owned(),
    }
}

#[test]
fn resolves_extra_and_xhigh_thinking_level_aliases() {
    let agy_choices = vec![
        thinking_choice("low", "Low"),
        thinking_choice("medium", "Medium"),
        thinking_choice("high", "High"),
        thinking_choice("xhigh", "Extra"),
    ];
    assert_eq!(
        resolve_thinking_level_wire_value("extra", &agy_choices),
        "xhigh"
    );
    assert_eq!(
        resolve_thinking_level_wire_value("Extra", &agy_choices),
        "xhigh"
    );
    assert_eq!(
        resolve_thinking_level_wire_value("xhigh", &agy_choices),
        "xhigh"
    );
    assert_eq!(
        resolve_thinking_level_wire_value("High", &agy_choices),
        "high"
    );

    let extra_choices = vec![
        thinking_choice("low", "Low"),
        thinking_choice("extra", "Extra"),
    ];
    assert_eq!(
        resolve_thinking_level_wire_value("xhigh", &extra_choices),
        "extra"
    );

    // Three-tier model without xhigh still canonicalizes profile "extra" to wire "xhigh".
    let three_tier = vec![
        thinking_choice("low", "Low"),
        thinking_choice("medium", "Medium"),
        thinking_choice("high", "High"),
    ];
    assert_eq!(
        resolve_thinking_level_wire_value("extra", &three_tier),
        "xhigh"
    );
}

#[test]
fn thinking_level_confirmation_reports_advertised_choices_on_mismatch() {
    let choices = vec![
        thinking_choice("low", "Low"),
        thinking_choice("medium", "Medium"),
        thinking_choice("high", "High"),
    ];
    assert_eq!(
        confirm_thinking_level("high", "high", Some("high"), &choices).unwrap(),
        SessionModelSelection::Confirmed
    );
    let err = confirm_thinking_level("extra", "xhigh", Some("high"), &choices)
        .unwrap_err()
        .to_string();
    assert!(err.contains("thinking level `high`"), "{err}");
    assert!(err.contains("requested `extra` (wire `xhigh`)"), "{err}");
    assert!(err.contains("`low`, `medium`, `high`"), "{err}");

    let missing = confirm_thinking_level("xhigh", "xhigh", None, &[])
        .unwrap_err()
        .to_string();
    assert!(
        missing.contains("did not confirm the selected thinking level `xhigh`"),
        "{missing}"
    );
    assert!(
        missing.contains("advertised no thinking level choices"),
        "{missing}"
    );
}

#[tokio::test]
async fn select_session_thinking_level_sends_set_config_option_and_verifies_echo() {
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let (client_io, server_io) = tokio::io::duplex(16 * 1024);
    let (client_read, client_write) = tokio::io::split(client_io);
    let (server_read, mut server_write) = tokio::io::split(server_io);
    let observed = Arc::new(Mutex::new(Vec::<serde_json::Value>::new()));
    let observed_server = Arc::clone(&observed);

    let server = tokio::spawn(async move {
        let mut lines = BufReader::new(server_read).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let req: serde_json::Value = serde_json::from_str(&line).unwrap();
            let id = req["id"].clone();
            let method = req["method"].as_str().unwrap_or("");
            let result = match method {
                "initialize" => json!({
                    "protocolVersion": 1,
                    "agentCapabilities": {}
                }),
                "session/set_config_option" => {
                    observed_server.lock().unwrap().push(req["params"].clone());
                    let requested_value = req["params"]["value"].as_str().unwrap_or("");
                    if requested_value == "unsupported" {
                        json!({
                            "configOptions": [{
                                "id": "thought_level",
                                "name": "Thinking Level",
                                "category": "thought_level",
                                "type": "select",
                                "currentValue": "xhigh",
                                "options": [
                                    {"value": "low", "name": "Low"},
                                    {"value": "medium", "name": "Medium"},
                                    {"value": "high", "name": "High"},
                                    {"value": "xhigh", "name": "Extra"}
                                ]
                            }]
                        })
                    } else {
                        json!({
                            "configOptions": [{
                                "id": "thought_level",
                                "name": "Thinking Level",
                                "type": "select",
                                "currentValue": requested_value,
                                "options": [
                                    {"value": "low", "name": "Low"},
                                    {"value": "medium", "name": "Medium"},
                                    {"value": "high", "name": "High"},
                                    {"value": "xhigh", "name": "Extra"}
                                ]
                            }]
                        })
                    }
                }
                _ => json!({}),
            };
            let reply = json!({"jsonrpc": "2.0", "id": id, "result": result});
            server_write
                .write_all(format!("{reply}\n").as_bytes())
                .await
                .unwrap();
            server_write.flush().await.unwrap();
        }
    });

    let client = AcpClient::from_split(client_read, client_write, Arc::new(DenyAllHandler));
    client
        .initialize(InitializeParams::new(Default::default()))
        .await
        .unwrap();

    let mut session: SessionInfo = serde_json::from_value(json!({
        "sessionId": "s-think",
        "configOptions": [
            {
                "id": "model",
                "name": "Model",
                "category": "model",
                "type": "select",
                "currentValue": "gemini-4-neon",
                "options": [
                    {"value": "gemini-4-neon", "name": "Gemini 4 Neon"}
                ]
            },
            {
                "id": "thought_level",
                "name": "Thinking Level",
                "category": "thought_level",
                "type": "select",
                "currentValue": "high",
                "options": [
                    {"value": "low", "name": "Low"},
                    {"value": "medium", "name": "Medium"},
                    {"value": "high", "name": "High"},
                    {"value": "xhigh", "name": "Extra"}
                ]
            }
        ]
    }))
    .unwrap();

    // Profile value "extra" maps to wire "xhigh" and confirms echo while preserving model choices
    // even if the peer echoed only the updated `thought_level` option.
    let outcome = client
        .select_session_thinking_level(&mut session, "extra")
        .await
        .unwrap();
    assert_eq!(outcome, SessionModelSelection::Confirmed);
    assert_eq!(session.current_thinking_level(), Some("xhigh"));
    assert_eq!(session.current_model_id(), Some("gemini-4-neon"));
    assert_eq!(session.model_choices().len(), 1);
    assert_eq!(observed.lock().unwrap().len(), 1);
    assert_eq!(
        observed.lock().unwrap()[0],
        json!({"sessionId": "s-think", "configId": "thought_level", "value": "xhigh"})
    );

    // Re-requesting the current level (via either wire value or alias) is an idempotent no-op.
    assert_eq!(
        client
            .select_session_thinking_level(&mut session, "xhigh")
            .await
            .unwrap(),
        SessionModelSelection::Confirmed
    );
    assert_eq!(
        client
            .select_session_thinking_level(&mut session, "extra")
            .await
            .unwrap(),
        SessionModelSelection::Confirmed
    );
    assert_eq!(observed.lock().unwrap().len(), 1);

    // Mismatched echo fails and reports advertised thinking levels.
    let err = client
        .select_session_thinking_level(&mut session, "unsupported")
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("thinking level `xhigh`"), "{err}");
    assert!(err.contains("`low`, `medium`, `high`, `xhigh`"), "{err}");

    // Removing thought_level from configOptions rejects explicit selection cleanly.
    session.apply_config_options(vec![json!({
        "id": "model",
        "category": "model",
        "type": "select",
        "currentValue": "gemini-pro-orchestrator",
        "options": [{"value": "gemini-pro-orchestrator", "name": "Orchestrator"}]
    })]);
    let missing_err = client
        .select_session_thinking_level(&mut session, "high")
        .await
        .unwrap_err()
        .to_string();
    assert!(
        missing_err.contains("does not expose a `thought_level` config option"),
        "{missing_err}"
    );

    drop(client);
    server.abort();
    let _ = server.await;
}
