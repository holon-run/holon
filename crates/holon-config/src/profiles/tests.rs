use super::*;

#[test]
fn profile_names_validate_and_protect_builtin_local() {
    assert_eq!(normalize_profile_name("local").unwrap(), "local");
    assert_eq!(normalize_profile_name(" LOCAL ").unwrap(), "local");
    assert_eq!(
        normalize_profile_name("lab-1_a.test").unwrap(),
        "lab-1_a.test"
    );

    assert!(validate_mutable_profile_name("local").is_err());
    assert!(validate_mutable_profile_name("LOCAL").is_err());
    assert!(normalize_profile_name("").is_err());
    assert!(normalize_profile_name("   ").is_err());
    assert!(normalize_profile_name("-bad").is_err());
    assert!(normalize_profile_name("a/b").is_err());
    assert!(normalize_profile_name("a..b").is_err());
    assert!(normalize_profile_name("a b").is_err());
}

#[test]
fn origin_normalization_accepts_origins_and_rejects_prefixes_credentials_queries_fragments() {
    let https = normalize_profile_origin("HTTPS://Server.Example.COM:443/").unwrap();
    assert_eq!(https.canonical, "https://server.example.com");
    assert_eq!(https.port, None);
    assert_eq!(https.effective_port, 443);

    let custom_port = normalize_profile_origin("http://192.168.1.10:7878").unwrap();
    assert_eq!(custom_port.canonical, "http://192.168.1.10:7878");
    assert_eq!(custom_port.port, Some(7878));

    let http_default = normalize_profile_origin("http://127.0.0.1:80/").unwrap();
    assert_eq!(http_default.canonical, "http://127.0.0.1");
    assert_eq!(http_default.port, None);

    let ipv6 = normalize_profile_origin("http://[::1]:7878").unwrap();
    assert_eq!(ipv6.canonical, "http://[::1]:7878");
    assert_eq!(ipv6.host_for_dial(), "::1");

    for invalid in [
        "",
        "ftp://example.com",
        "https://example.com/api",
        "https://example.com/holon",
        "https://example.com//",
        "https://user:pass@example.com",
        "https://user@example.com",
        "https://@example.com",
        "https://example.com?foo=bar",
        "https://example.com?",
        "https://example.com#frag",
        "https://example.com#",
        "http://0.0.0.0:7878",
        "http://[::]:7878",
    ] {
        assert!(
            normalize_profile_origin(invalid).is_err(),
            "expected invalid origin to be rejected: {invalid:?}"
        );
    }
}

#[test]
fn pairing_link_parses_valid_links_and_redacts_secrets_in_errors_and_debug() {
    let ticket = "a1b2c3d4".repeat(8);
    let link = format!("https://Lab.Example.COM:443/login#pair={ticket}");
    let parsed = parse_pairing_link(&link).unwrap();
    assert_eq!(parsed.origin.canonical, "https://lab.example.com");
    assert_eq!(parsed.ticket.as_str(), ticket);
    let debug = format!("{parsed:?}");
    assert!(!debug.contains(&ticket));
    assert!(debug.contains("[REDACTED]"));

    let lan_link = format!("http://100.64.0.1:7878/login#pair={ticket}");
    let parsed_lan = parse_pairing_link(&lan_link).unwrap();
    assert_eq!(parsed_lan.origin.canonical, "http://100.64.0.1:7878");

    for bad in [
        format!("https://lab.example/holon/login#pair={ticket}"),
        format!("https://lab.example/other#pair={ticket}"),
        format!("https://lab.example/login?x=1#pair={ticket}"),
        format!("https://user@lab.example/login#pair={ticket}"),
        "https://lab.example/login#pair=short".to_string(),
        format!("https://lab.example/login#pair={ticket}&extra=1"),
        format!("ftp://lab.example/login#pair={ticket}"),
        format!("http://0.0.0.0:7878/login#pair={ticket}"),
    ] {
        let err = parse_pairing_link(&bad).unwrap_err().to_string();
        assert!(
            !err.contains(&ticket),
            "error must not leak pairing ticket: {err}"
        );
    }
}

#[test]
fn profiles_toml_roundtrip_forbids_local_override_and_unknown_secret_fields() {
    let dir = tempfile::tempdir().unwrap();
    let path = profiles_config_path(dir.path());

    let origin = normalize_profile_origin("http://192.168.1.10:7878").unwrap();
    let mut cfg = ProfilesConfigFile::default();
    cfg.profiles.insert(
        "lab".to_string(),
        ConnectionProfileEntry::new(&origin, Some("server-token".to_string()), true).unwrap(),
    );
    let tx = ProfilesConfigTransaction::begin(&path).unwrap();
    tx.save(&cfg).unwrap();
    drop(tx);

    let loaded = load_profiles_config_at(&path).unwrap();
    let entry = loaded.profiles.get("lab").unwrap();
    assert_eq!(entry.url, "http://192.168.1.10:7878");
    assert_eq!(entry.credential.as_deref(), Some("server-token"));
    assert!(entry.is_lan_http_confirmed_for_current_url());

    // Changing URL invalidates confirmation for the old address.
    let mut moved = entry.clone();
    moved.url = "http://192.168.1.11:7878".to_string();
    assert!(!moved.is_lan_http_confirmed_for_current_url());

    // Manual override of built-in `local` must fail on load.
    fs::write(&path, "[profiles.local]\nurl = \"http://127.0.0.1:7878\"\n").unwrap();
    assert!(load_profiles_config_at(&path).is_err());

    // Unknown secret fields in profiles.toml must fail on load.
    fs::write(
        &path,
        "[profiles.bad]\nurl = \"https://example.com\"\ntoken = \"secret-value\"\n",
    )
    .unwrap();
    assert!(load_profiles_config_at(&path).is_err());
}
