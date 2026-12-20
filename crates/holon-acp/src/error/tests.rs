use super::*;
use serde_json::json;

#[test]
fn classifies_authentication_error_with_methods() {
    let error = AcpError::from_rpc(
        RpcError {
            code: AUTHENTICATION_REQUIRED,
            message: "Authentication required".into(),
            data: Some(json!({ "authMethods": ["oauth-personal", "gemini-api-key"] })),
        },
        None,
    );
    match error {
        AcpError::AuthenticationRequired { auth_methods, .. } => {
            assert_eq!(auth_methods, vec!["oauth-personal", "gemini-api-key"]);
        }
        other => panic!("unexpected classification: {other:?}"),
    }
}

#[test]
fn classifies_session_not_found() {
    let error = AcpError::from_rpc(
        RpcError::new(SESSION_NOT_FOUND, "unknown session"),
        Some("session-1"),
    );
    assert!(error.is_session_not_found());
    assert!(error.to_string().contains("session-1"));
}

#[test]
fn passes_through_other_rpc_codes() {
    let error = AcpError::from_rpc(RpcError::new(-32603, "boom"), None);
    match error {
        AcpError::Rpc { code, .. } => assert_eq!(code, -32603),
        other => panic!("unexpected classification: {other:?}"),
    }
}
