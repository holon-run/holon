use super::*;

#[test]
fn oidc_configuration_requires_https() {
    let config = OidcProviderConfig {
        issuer_url: "http://issuer.example".into(),
        client_id: "holon".into(),
        client_secret_env: None,
        redirect_uri: None,
    };
    assert!(config.validate().is_err());
}

#[test]
fn localhost_redirect_must_use_http() {
    let mut config = OidcProviderConfig {
        issuer_url: "https://issuer.example".into(),
        client_id: "client".into(),
        client_secret_env: None,
        redirect_uri: Some("ftp://localhost/callback".into()),
    };
    assert!(config.validate().is_err());

    config.redirect_uri = Some("http://localhost/callback".into());
    assert!(config.validate().is_ok());
}

#[test]
fn loopback_ip_redirect_may_use_http() {
    let mut config = OidcProviderConfig {
        issuer_url: "https://issuer.example".into(),
        client_id: "client".into(),
        client_secret_env: None,
        redirect_uri: Some("http://127.0.0.1:7879/callback".into()),
    };
    assert!(config.validate().is_ok());

    config.redirect_uri = Some("http://[::1]:7879/callback".into());
    assert!(config.validate().is_ok());

    config.redirect_uri = Some("http://192.168.1.5:7879/callback".into());
    assert!(config.validate().is_err());

    config.redirect_uri = Some("ftp://127.0.0.1:7879/callback".into());
    assert!(config.validate().is_err());
}

#[test]
fn local_auth_is_default_and_valid() {
    assert_eq!(AuthConfig::default().mode, AuthenticationMode::Local);
    assert!(AuthConfig::default().validate().is_ok());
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
fn validate_auth_candidate_accepts_whole_section_states() {
    let mut file = crate::AuthConfigFile::default();
    assert!(validate_auth_candidate(&file).is_ok());

    file.mode = Some(AuthenticationMode::Oidc);
    file.oidc = Some(oidc_section());
    file.session.idle_ttl_seconds = Some(43200);
    assert!(validate_auth_candidate(&file).is_ok());
}
