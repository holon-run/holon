use super::*;

#[test]
fn oidc_provider_config_validates_issuer_and_redirect_url_schemes() {
    for (case, issuer_url, redirect_uri, expected_ok) in [
        ("http_issuer_rejected", "http://issuer.example", None, false),
        (
            "ftp_localhost_redirect_rejected",
            "https://issuer.example",
            Some("ftp://localhost/callback"),
            false,
        ),
        (
            "http_localhost_redirect_allowed",
            "https://issuer.example",
            Some("http://localhost/callback"),
            true,
        ),
        (
            "http_ipv4_loopback_redirect_allowed",
            "https://issuer.example",
            Some("http://127.0.0.1:7879/callback"),
            true,
        ),
        (
            "http_ipv6_loopback_redirect_allowed",
            "https://issuer.example",
            Some("http://[::1]:7879/callback"),
            true,
        ),
        (
            "http_non_loopback_ip_redirect_rejected",
            "https://issuer.example",
            Some("http://192.168.1.5:7879/callback"),
            false,
        ),
        (
            "ftp_loopback_ip_redirect_rejected",
            "https://issuer.example",
            Some("ftp://127.0.0.1:7879/callback"),
            false,
        ),
    ] {
        let config = OidcProviderConfig {
            issuer_url: issuer_url.into(),
            client_id: "client".into(),
            client_secret_env: None,
            redirect_uri: redirect_uri.map(Into::into),
        };
        assert_eq!(config.validate().is_ok(), expected_ok, "case={case}");
    }
}

fn oidc_section() -> crate::OidcConfigFile {
    crate::OidcConfigFile {
        issuer_url: "https://issuer.example/realms/holon".into(),
        client_id: "holon".into(),
        client_secret_env: None,
        redirect_uri: Some("http://localhost:7878/api/auth/oidc/callback".into()),
    }
}

#[test]
fn validate_auth_candidate_rejects_partial_local_oidc_states() {
    // Order A of issue #4725: oidc section lands while mode stays local.
    let mut file = crate::AuthConfigFile::default();
    file.oidc = Some(oidc_section());
    let error = validate_auth_candidate(&file).unwrap_err();
    let message = format!("{error:#}");
    assert!(
        message.contains("OIDC configuration is not allowed when auth mode is local"),
        "{message}"
    );
    assert!(
        message.contains("holon config set auth --file"),
        "{message}"
    );

    // Order B: mode flips to oidc before any oidc section exists.
    let mut file = crate::AuthConfigFile::default();
    file.mode = Some(AuthenticationMode::Oidc);
    let error = validate_auth_candidate(&file).unwrap_err();
    let message = format!("{error:#}");
    assert!(
        message.contains("OIDC configuration is required when auth mode is oidc"),
        "{message}"
    );
    assert!(
        message.contains("holon config set auth --file"),
        "{message}"
    );
}

#[test]
fn auth_config_defaults_to_local_and_accepts_complete_section_states() {
    assert_eq!(AuthConfig::default().mode, AuthenticationMode::Local);
    assert!(AuthConfig::default().validate().is_ok());

    let mut file = crate::AuthConfigFile::default();
    assert!(validate_auth_candidate(&file).is_ok());

    file.mode = Some(AuthenticationMode::Oidc);
    file.oidc = Some(oidc_section());
    file.session.idle_ttl_seconds = Some(43200);
    assert!(validate_auth_candidate(&file).is_ok());
}
