use super::{sanitize, DIAGNOSTIC_SEPARATOR, MAX_ERROR_MESSAGE_CHARS, TRUNCATION_MARKER};
use crate::mcp::subscriptions::server_host::uxc_adapter::{
    parse_structured_termination, sanitized_termination_summary,
};
use crate::mcp::subscriptions::{server_host::StructuredStreamErrorCode, MAX_LAST_ERROR_CHARS};
use serde_json::json;

const ISSUE_EXAMPLE: &str = "WeCom authentication failed: errcode=853000, invalid bot_id or secret";

fn snippet(raw: &str) -> String {
    sanitize(Some(raw), MAX_ERROR_MESSAGE_CHARS).expect("legible diagnostic")
}

#[test]
fn keeps_short_business_hints_visible() {
    assert_eq!(snippet(ISSUE_EXAMPLE), ISSUE_EXAMPLE);
    assert_eq!(snippet("upstream conflict"), "upstream conflict");
}

#[test]
fn missing_or_blank_messages_produce_no_diagnostic() {
    assert_eq!(sanitize(None, MAX_ERROR_MESSAGE_CHARS), None);
    for raw in ["", "   \n\t", "\u{0}\u{1b}\u{200b}\u{202e}"] {
        assert_eq!(
            sanitize(Some(raw), MAX_ERROR_MESSAGE_CHARS),
            None,
            "{raw:?}"
        );
    }
}

#[test]
fn collapses_control_characters_into_a_single_line() {
    let raw = "line one\n\r\tline two\u{0}three\u{1b}[31m\u{7f}four \u{a0}five";
    assert_eq!(snippet(raw), "line one line two three [31m four five");
}

#[test]
fn drops_invisible_format_characters() {
    let raw = "auth\u{200b}entication failed \u{202e}: tru\u{feff}sted";
    assert_eq!(snippet(raw), "authentication failed : trusted");
}

#[test]
fn masks_bearer_tokens() {
    for (raw, expected) in [
        (
            "request rejected for Bearer AbC.123-xYz!",
            "request rejected for Bearer [REDACTED]",
        ),
        ("bearer\tshorttok\nnext", "bearer [REDACTED] next"),
        ("forbearers and bearer", "forbearers and bearer"),
    ] {
        assert_eq!(snippet(raw), expected, "{raw}");
    }
}

#[test]
fn masks_credentials_assigned_to_sensitive_keys() {
    for (raw, expected) in [
        ("token=abc123", "token=[REDACTED]"),
        ("api_key: short", "api_key: [REDACTED]"),
        (
            "{\"password\": \"p a s s\", \"user\": \"bob\"}",
            "{\"password\": \"[REDACTED]\", \"user\": \"bob\"}",
        ),
        (
            "client_secret='s3cr3t'; scope=host",
            "client_secret='[REDACTED]'; scope=host",
        ),
        ("X-API-KEY=x", "X-API-KEY=[REDACTED]"),
        ("api key: sk-abc", "api key: [REDACTED]"),
        ("PASSWORD = pw", "PASSWORD = [REDACTED]"),
        ("authorization: Bearer abc.def", "authorization: [REDACTED]"),
        ("Authorization: Bearer abc.def", "Authorization: [REDACTED]"),
    ] {
        assert_eq!(snippet(raw), expected, "{raw}");
    }
}

#[test]
fn leaves_non_credential_assignments_visible() {
    for raw in [
        "scope=host, errcode: 853000",
        "GET https://api.example.com/v1/events?since=1700",
    ] {
        assert_eq!(snippet(raw), raw, "{raw}");
    }
}

#[test]
fn masks_sensitive_url_query_parameters_and_userinfo() {
    for (raw, expected) in [
        (
            "GET https://api.example.com/v1/events?access_token=abc&sig=def&key=ghi&since=1700",
            "GET https://api.example.com/v1/events?access_token=[REDACTED]&sig=[REDACTED]&key=[REDACTED]&since=1700",
        ),
        (
            "db postgres://app:s3cret@db.example.com:5432/x failed",
            "db postgres://[REDACTED]@db.example.com:5432/x failed",
        ),
        (
            "redis://:onlypass@cache.internal:6379",
            "redis://[REDACTED]@cache.internal:6379",
        ),
    ] {
        assert_eq!(snippet(raw), expected, "{raw}");
    }
}

#[test]
fn truncates_on_character_boundaries_with_marker() {
    let exact = "字".repeat(MAX_ERROR_MESSAGE_CHARS);
    assert_eq!(snippet(&exact), exact);

    let long = "字".repeat(MAX_ERROR_MESSAGE_CHARS + 50);
    let expected = format!(
        "{}{TRUNCATION_MARKER}",
        "字".repeat(MAX_ERROR_MESSAGE_CHARS - TRUNCATION_MARKER.chars().count())
    );
    assert_eq!(snippet(&long), expected);

    // Mixed widths are counted per character, not per byte.
    let mixed = format!("{}x", "é".repeat(MAX_ERROR_MESSAGE_CHARS - 1));
    assert_eq!(snippet(&mixed), mixed);
    let mixed_long = format!("{}xy", "é".repeat(MAX_ERROR_MESSAGE_CHARS - 1));
    let expected = format!(
        "{}{TRUNCATION_MARKER}",
        "é".repeat(MAX_ERROR_MESSAGE_CHARS - TRUNCATION_MARKER.chars().count())
    );
    assert_eq!(snippet(&mixed_long), expected);
}

#[test]
fn masks_short_credentials_and_credentials_spanning_the_cut() {
    // A short value sits right at the truncation point.
    let raw = format!("{} token=x", "a".repeat(MAX_ERROR_MESSAGE_CHARS - 10));
    let out = snippet(&raw);
    assert!(!out.contains("token=x"), "{out}");
    assert!(out.ends_with("token=..."), "{out}");

    // The credential scheme starts before the cut and its value after it.
    let raw = format!(
        "{} Bearer SHORT_SECRET",
        "b".repeat(MAX_ERROR_MESSAGE_CHARS - 4)
    );
    let out = snippet(&raw);
    assert!(!out.contains("SHORT_SECRET"), "{out}");
    assert!(out.chars().count() <= MAX_ERROR_MESSAGE_CHARS);

    // A redaction marker is never split by the cut.
    let raw = format!(
        "{}token=verysecretvalue",
        "c".repeat(MAX_ERROR_MESSAGE_CHARS - 10)
    );
    let out = snippet(&raw);
    assert!(!out.contains("verysecretvalue"), "{out}");
    assert!(out.ends_with("token=..."), "{out}");
    assert!(!out.contains("[RE..."), "{out}");
}

#[test]
fn redacts_before_truncating_even_when_masking_grows_the_text() {
    // Masking replaces a 3-character secret with a 10-character marker; the
    // order redact -> truncate keeps the result within the cap.
    let raw = format!("{}token=abc", "d".repeat(MAX_ERROR_MESSAGE_CHARS - 3));
    let out = snippet(&raw);
    assert_eq!(out.chars().count(), MAX_ERROR_MESSAGE_CHARS, "{out}");
    assert!(out.ends_with("..."), "{out}");
}

#[test]
fn composed_summary_keeps_fixed_fields_and_stays_within_record_bound() {
    let long = "提示".repeat(200);
    let term = parse_structured_termination(
        Some(-32000),
        Some(&json!({"code": "AUTHENTICATION_FAILED", "scope": "host"})),
        Some(&long),
    )
    .expect("structured termination");
    let summary = sanitized_termination_summary("events/stream", &term);
    assert!(summary.starts_with(
        "MCP events/stream rejected (JSON-RPC -32000): code=AUTHENTICATION_FAILED, scope=host, message="
    ));
    assert!(summary.ends_with(TRUNCATION_MARKER), "{summary}");
    assert!(
        summary.chars().count() <= MAX_LAST_ERROR_CHARS,
        "{}: {summary}",
        summary.chars().count()
    );

    // The issue example is shown in full after the fixed summary.
    let term = parse_structured_termination(
        Some(-32000),
        Some(&json!({"code": "AUTHENTICATION_FAILED", "scope": "host"})),
        Some(ISSUE_EXAMPLE),
    )
    .expect("structured termination");
    assert_eq!(
        sanitized_termination_summary("events/stream", &term),
        format!(
            "MCP events/stream rejected (JSON-RPC -32000): code=AUTHENTICATION_FAILED, scope=host{DIAGNOSTIC_SEPARATOR}{ISSUE_EXAMPLE}"
        )
    );

    // Without a message the fixed summary is unchanged.
    let term = parse_structured_termination(
        Some(-32000),
        Some(&json!({"code": "AUTHENTICATION_FAILED", "scope": "host"})),
        None,
    )
    .expect("structured termination");
    assert_eq!(
        sanitized_termination_summary("events/stream", &term),
        "MCP events/stream rejected (JSON-RPC -32000): code=AUTHENTICATION_FAILED, scope=host"
    );
    assert_eq!(term.code, StructuredStreamErrorCode::AuthenticationFailed);
}

#[test]
fn unknown_code_rejections_still_surface_a_redacted_diagnostic() {
    let term = parse_structured_termination(
        Some(-32000),
        Some(&json!({"code": "NOT_A_KNOWN_CODE", "secret": "DATA_MUST_NOT_APPEAR"})),
        Some("cursor outside window; api_key=UNTRUSTED_OOW_KEY"),
    )
    .expect("structured termination");
    let summary = sanitized_termination_summary("events/stream", &term);
    assert!(
        summary.contains("code=UNKNOWN, message=cursor outside window; api_key=[REDACTED]"),
        "{summary}"
    );
    assert!(!summary.contains("UNTRUSTED_OOW_KEY"), "{summary}");
    assert!(!summary.contains("DATA_MUST_NOT_APPEAR"), "{summary}");
}
