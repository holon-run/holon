use super::*;
use crate::profile_auth::OidcLoginCapabilities;
use holon_config::normalize_profile_origin;

#[test]
fn capability_gate_requires_oidc_and_exact_true_capability() {
    let origin = normalize_profile_origin("https://cloud.example.com").unwrap();

    // Only OIDC + true for the exact chosen method is allowed.
    let both = AuthMethodDiscovery {
        result: AuthDiscoveryResult::Oidc,
        capabilities: OidcLoginCapabilities {
            native_oidc_loopback: Some(true),
            device_login: Some(true),
        },
    };
    assert!(
        require_oidc_login_capability(&both, CliOidcLoginMode::NativeLoopback, &origin).is_ok()
    );
    assert!(require_oidc_login_capability(&both, CliOidcLoginMode::Device, &origin).is_ok());

    // Only one capability advertised: other method must fail explicitly (no auto-switch).
    let loopback_only = AuthMethodDiscovery {
        result: AuthDiscoveryResult::Oidc,
        capabilities: OidcLoginCapabilities {
            native_oidc_loopback: Some(true),
            device_login: Some(false),
        },
    };
    assert!(require_oidc_login_capability(
        &loopback_only,
        CliOidcLoginMode::NativeLoopback,
        &origin
    )
    .is_ok());
    assert!(
        require_oidc_login_capability(&loopback_only, CliOidcLoginMode::Device, &origin).is_err()
    );

    let device_only = AuthMethodDiscovery {
        result: AuthDiscoveryResult::Oidc,
        capabilities: OidcLoginCapabilities {
            native_oidc_loopback: Some(false),
            device_login: Some(true),
        },
    };
    assert!(
        require_oidc_login_capability(&device_only, CliOidcLoginMode::NativeLoopback, &origin)
            .is_err()
    );
    assert!(require_oidc_login_capability(&device_only, CliOidcLoginMode::Device, &origin).is_ok());

    // Missing capability fields (older OIDC node), local mode, 404 legacy node, unknown mode all rejected.
    for discovery in [
        AuthMethodDiscovery {
            result: AuthDiscoveryResult::Oidc,
            capabilities: OidcLoginCapabilities {
                native_oidc_loopback: None,
                device_login: None,
            },
        },
        AuthMethodDiscovery {
            result: AuthDiscoveryResult::Local,
            capabilities: OidcLoginCapabilities {
                native_oidc_loopback: Some(true),
                device_login: Some(true),
            },
        },
        AuthMethodDiscovery {
            result: AuthDiscoveryResult::Missing,
            capabilities: OidcLoginCapabilities::default(),
        },
        AuthMethodDiscovery {
            result: AuthDiscoveryResult::Unknown("bad json".into()),
            capabilities: OidcLoginCapabilities::default(),
        },
    ] {
        assert!(require_oidc_login_capability(
            &discovery,
            CliOidcLoginMode::NativeLoopback,
            &origin
        )
        .is_err());
        assert!(
            require_oidc_login_capability(&discovery, CliOidcLoginMode::Device, &origin).is_err()
        );
    }
}

#[test]
fn loopback_callback_validator_checks_host_port_path_state_and_method() {
    let valid = b"GET /oidc/callback?state=st-1&ticket=tk-secret&code_challenge_method=S256 HTTP/1.1\r\nHost: 127.0.0.1:43210\r\n\r\n";
    match validate_loopback_callback_request(valid, 43210, "st-1") {
        LoopbackCallbackDecision::Accepted { ticket } => {
            assert_eq!(ticket.as_str(), "tk-secret");
            assert_eq!(format!("{ticket:?}"), "[REDACTED]");
            assert_eq!(format!("{ticket}"), "[REDACTED]");
        }
        other => panic!("expected accepted callback, got {other:?}"),
    }

    let favicon = b"GET /favicon.ico HTTP/1.1\r\nHost: 127.0.0.1:43210\r\n\r\n";
    assert_eq!(
        validate_loopback_callback_request(favicon, 43210, "st-1"),
        LoopbackCallbackDecision::IgnoreNotFound
    );

    for bad in [
        // Wrong host (localhost / IPv6 / foreign)
        &b"GET /oidc/callback?state=st-1&ticket=tk&code_challenge_method=S256 HTTP/1.1\r\nHost: localhost:43210\r\n\r\n"[..],
        &b"GET /oidc/callback?state=st-1&ticket=tk&code_challenge_method=S256 HTTP/1.1\r\nHost: [::1]:43210\r\n\r\n"[..],
        &b"GET /oidc/callback?state=st-1&ticket=tk&code_challenge_method=S256 HTTP/1.1\r\nHost: 127.0.0.1:43211\r\n\r\n"[..],
        &b"GET /oidc/callback?state=st-1&ticket=tk&code_challenge_method=S256 HTTP/1.1\r\n\r\n"[..],
        // Wrong path
        &b"GET /callback?state=st-1&ticket=tk&code_challenge_method=S256 HTTP/1.1\r\nHost: 127.0.0.1:43210\r\n\r\n"[..],
        // Wrong state
        &b"GET /oidc/callback?state=wrong&ticket=tk&code_challenge_method=S256 HTTP/1.1\r\nHost: 127.0.0.1:43210\r\n\r\n"[..],
        // Missing or wrong code_challenge_method
        &b"GET /oidc/callback?state=st-1&ticket=tk HTTP/1.1\r\nHost: 127.0.0.1:43210\r\n\r\n"[..],
        &b"GET /oidc/callback?state=st-1&ticket=tk&code_challenge_method=plain HTTP/1.1\r\nHost: 127.0.0.1:43210\r\n\r\n"[..],
        // Extra / unexpected parameter (e.g. session or access_token)
        &b"GET /oidc/callback?state=st-1&ticket=tk&code_challenge_method=S256&session=leak HTTP/1.1\r\nHost: 127.0.0.1:43210\r\n\r\n"[..],
        // Duplicate parameter
        &b"GET /oidc/callback?state=st-1&state=st-2&ticket=tk&code_challenge_method=S256 HTTP/1.1\r\nHost: 127.0.0.1:43210\r\n\r\n"[..],
        // Wrong HTTP method
        &b"POST /oidc/callback?state=st-1&ticket=tk&code_challenge_method=S256 HTTP/1.1\r\nHost: 127.0.0.1:43210\r\n\r\n"[..],
    ] {
        assert!(
            matches!(
                validate_loopback_callback_request(bad, 43210, "st-1"),
                LoopbackCallbackDecision::RejectBadRequest(_)
            ),
            "expected rejection for {:?}",
            String::from_utf8_lossy(bad)
        );
    }
}

#[test]
fn device_verification_uri_requires_same_origin_device_path_only() {
    let origin = normalize_profile_origin("https://cloud.example.com").unwrap();
    assert_eq!(
        validate_device_verification_uri("https://cloud.example.com/device", &origin).unwrap(),
        "https://cloud.example.com/device"
    );
    for bad in [
        "https://evil.example.com/device",
        "http://cloud.example.com/device",
        "https://cloud.example.com:8443/device",
        "https://cloud.example.com/device?code=1234",
        "https://cloud.example.com/device#frag",
        "https://cloud.example.com/login",
        "https://user@cloud.example.com/device",
    ] {
        assert!(
            validate_device_verification_uri(bad, &origin).is_err(),
            "expected rejection for {bad}"
        );
    }
}
