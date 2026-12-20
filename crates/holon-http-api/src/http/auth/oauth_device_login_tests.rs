use super::*;

#[test]
fn oauth_device_login_config_resolves_profiles_and_rejects_unsupported_providers() {
    for (case, provider, profile, client_id, expected_client_id, expected_profile) in [
        (
            "copilot_custom",
            "github-copilot",
            Some("copilot-work"),
            Some("own-oauth-app"),
            Some("own-oauth-app"),
            Some("copilot-work"),
        ),
        (
            "copilot_client_only",
            "github-copilot",
            None,
            Some("own-oauth-app"),
            Some("own-oauth-app"),
            None,
        ),
        (
            "copilot_default",
            "github-copilot",
            None,
            None,
            None,
            Some("github-copilot"),
        ),
        (
            "codex_custom",
            "openai-codex",
            Some("codex-work"),
            None,
            None,
            Some("codex-work"),
        ),
        ("codex_default", "openai-codex", None, None, None, None),
    ] {
        let auth =
            (profile.is_some() || client_id.is_some()).then(|| crate::config::ProviderAuthConfig {
                profile: profile.map(str::to_string),
                client_id: client_id.map(str::to_string),
                ..Default::default()
            });
        let (config, resolved_profile) = oauth_device_login_config(provider, auth.as_ref())
            .unwrap_or_else(|err| panic!("case={case}: unexpected error: {err}"));
        assert!(!config.client_id.is_empty(), "case={case}");
        if let Some(expected) = expected_client_id {
            assert_eq!(config.client_id, expected, "case={case}");
        }
        assert_eq!(
            resolved_profile,
            expected_profile.unwrap_or(config.profile_name),
            "case={case}"
        );
    }

    let err = oauth_device_login_config("anthropic", None)
        .expect_err("case=unsupported_provider: expected rejection");
    assert!(
        err.to_string()
            .contains("does not support OAuth device login"),
        "case=unsupported_provider: {err}"
    );
}

#[test]
fn resolved_default_endpoint_auth_is_used_for_device_login() {
    for provider in ["github-copilot", "openai-codex"] {
        for root_override in [false, true] {
            let mut stored = crate::config::HolonConfigFile::default();
            crate::config::set_config_key(
                &mut stored,
                &format!("providers.{provider}.auth.client_id"),
                "root-client",
            )
            .unwrap();
            let id = crate::config::ProviderId::parse(provider).unwrap();
            let configured = stored.providers.get_mut(&id).unwrap();
            if root_override {
                configured.auth.profile = Some("root-profile".into());
            } else {
                configured.auth.client_id = None;
            }
            let mut endpoint_auth = configured.auth.clone();
            endpoint_auth.client_id = Some("endpoint-client".into());
            endpoint_auth.profile = Some("endpoint-profile".into());
            configured.endpoints.insert(
                crate::config::ProviderEndpointId::default_endpoint(),
                crate::config::ProviderEndpointConfigFile {
                    auth: Some(endpoint_auth),
                    ..Default::default()
                },
            );
            let registry = crate::config::resolve_provider_registry(
                &stored,
                &HashMap::new(),
                &crate::config::CredentialStoreFile::default(),
            )
            .unwrap();
            let (config, profile) =
                oauth_device_login_config(provider, Some(&registry[&id].auth)).unwrap();
            assert_eq!(profile, "endpoint-profile");
            if provider == "github-copilot" {
                assert_eq!(config.client_id, "endpoint-client");
            }
        }
    }
}
