use super::*;

const VALID_CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";

#[test]
fn native_oidc_clients_use_only_fixed_callback_uris() {
    for (client_param, expected) in [
        ("", "run.holon.android://oidc/callback"),
        ("client=android&", "run.holon.android://oidc/callback"),
        ("client=ios&", "run.holon.ios://oidc/callback"),
    ] {
        let query = format!("{client_param}state=abc123&code_challenge={VALID_CHALLENGE}");
        let parsed = parse_native_oidc_start_query(Some(&query)).unwrap();
        assert_eq!(parsed.redirect_uri, expected);
    }
    for client in ["unknown", "", "IOS", "https://example.com/callback"] {
        let query = format!("client={client}&state=abc123&code_challenge={VALID_CHALLENGE}");
        assert_eq!(
            parse_native_oidc_start_query(Some(&query)).unwrap_err().0,
            StatusCode::BAD_REQUEST
        );
    }
}

#[test]
fn cli_native_oidc_start_builds_loopback_uri_and_rejects_bad_params() {
    let valid = format!(
        "client=cli&callback_port=45678&state=state-1&code_challenge={VALID_CHALLENGE}&code_challenge_method=S256"
    );
    let parsed = parse_native_oidc_start_query(Some(&valid)).unwrap();
    assert_eq!(parsed.client, NativeOidcClientKind::Cli(45678));
    assert_eq!(parsed.redirect_uri, "http://127.0.0.1:45678/oidc/callback");

    for invalid_query in [
        // Missing callback_port
        format!("client=cli&state=s1&code_challenge={VALID_CHALLENGE}&code_challenge_method=S256"),
        // Zero port / leading zero / non-decimal / overflow
        format!("client=cli&callback_port=0&state=s1&code_challenge={VALID_CHALLENGE}&code_challenge_method=S256"),
        format!("client=cli&callback_port=08080&state=s1&code_challenge={VALID_CHALLENGE}&code_challenge_method=S256"),
        format!("client=cli&callback_port=70000&state=s1&code_challenge={VALID_CHALLENGE}&code_challenge_method=S256"),
        format!("client=cli&callback_port=abc&state=s1&code_challenge={VALID_CHALLENGE}&code_challenge_method=S256"),
        format!("client=cli&callback_port=+8080&state=s1&code_challenge={VALID_CHALLENGE}&code_challenge_method=S256"),
        // Missing explicit S256 for CLI
        format!("client=cli&callback_port=45678&state=s1&code_challenge={VALID_CHALLENGE}"),
        // Custom URL / unknown param
        format!("client=cli&callback_port=45678&redirect_uri=http://evil.example&state=s1&code_challenge={VALID_CHALLENGE}&code_challenge_method=S256"),
        // Duplicate parameters
        format!("client=cli&client=android&callback_port=45678&state=s1&code_challenge={VALID_CHALLENGE}&code_challenge_method=S256"),
        format!("client=cli&callback_port=45678&callback_port=45679&state=s1&code_challenge={VALID_CHALLENGE}&code_challenge_method=S256"),
        // Mobile cannot override callback with callback_port
        format!("client=android&callback_port=45678&state=s1&code_challenge={VALID_CHALLENGE}&code_challenge_method=S256"),
        format!("client=ios&callback_port=45678&state=s1&code_challenge={VALID_CHALLENGE}&code_challenge_method=S256"),
        format!("callback_port=45678&state=s1&code_challenge={VALID_CHALLENGE}&code_challenge_method=S256"),
    ] {
        assert_eq!(
            parse_native_oidc_start_query(Some(&invalid_query))
                .unwrap_err()
                .0,
            StatusCode::BAD_REQUEST,
            "query should be rejected: {invalid_query}"
        );
    }
}

#[test]
fn native_callback_scope_parser_accepts_only_fixed_mobile_or_loopback_cli() {
    assert_eq!(
        parse_validated_native_callback_scope(
            &Url::parse("run.holon.android://oidc/callback?state=s").unwrap(),
            VALID_CHALLENGE
        )
        .unwrap(),
        format!("native-session:{VALID_CHALLENGE}")
    );
    assert_eq!(
        parse_validated_native_callback_scope(
            &Url::parse("http://127.0.0.1:41234/oidc/callback?state=s").unwrap(),
            VALID_CHALLENGE
        )
        .unwrap(),
        crate::oidc::cli_native_ticket_scope(41234, VALID_CHALLENGE)
    );
    for bad in [
        "http://localhost:41234/oidc/callback",
        "http://[::1]:41234/oidc/callback",
        "http://192.168.1.5:41234/oidc/callback",
        "https://127.0.0.1:41234/oidc/callback",
        "http://127.0.0.1:41234/other",
        "http://127.0.0.1/oidc/callback",
        "http://user@127.0.0.1:41234/oidc/callback",
    ] {
        assert_eq!(
            parse_validated_native_callback_scope(&Url::parse(bad).unwrap(), VALID_CHALLENGE)
                .unwrap_err()
                .0,
            StatusCode::BAD_REQUEST,
            "bad callback should be rejected: {bad}"
        );
    }
}
