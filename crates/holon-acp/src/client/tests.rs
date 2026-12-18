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
