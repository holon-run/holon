use super::*;
use crate::mcp::subscriptions::server_host::uxc_adapter::parse_structured_termination;
use serde_json::json;

#[test]
fn only_verified_telegram_and_exact_binding_scoped_expiry_can_reset_offset() {
    use ExclusivePushSourceKind::{Feishu, Telegram};
    let parsed = |code: &str, scope: &str| {
        parse_structured_termination(
            Some(-32000),
            Some(&json!({"code":code, "scope":scope, "retryable":false})),
            Some("CURSOR_EXPIRED"),
        )
    };
    assert!(!permits_rebase(Some(Telegram), None));
    for scope in ["stream", "subscription", "protocol", "host", ""] {
        for code in [
            "INVALID_CURSOR",
            "OUT_OF_WINDOW",
            "AUTHENTICATION_FAILED",
            "INVALID_ARGUMENTS",
            "CURSOR_EXPIRED",
            "UNKNOWN",
        ] {
            let term = parsed(code, scope);
            assert!(!permits_rebase(None, term.as_ref()));
            assert_eq!(
                permits_rebase(Some(Telegram), term.as_ref()),
                matches!(scope, "stream" | "subscription") && code == "CURSOR_EXPIRED"
            );
            assert_eq!(
                permits_rebase(Some(Feishu), term.as_ref()),
                scope == "stream" && matches!(code, "CURSOR_EXPIRED" | "OUT_OF_WINDOW")
            );
        }
    }
}
