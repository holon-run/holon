use super::*;

#[test]
fn legacy_single_material_profile_round_trips_unchanged() {
    let legacy_json = r#"{"profiles":{"openai":{"kind":"api_key","material":"sk-test"}}}"#;
    let store: CredentialStoreFile = serde_json::from_str(legacy_json).expect("parse legacy");
    let profile = store.profiles.get("openai").expect("profile");
    assert_eq!(profile.kind, CredentialKind::ApiKey);
    assert_eq!(profile.material, "sk-test");
    assert!(profile.is_configured());
    assert_eq!(profile.primary_secret(), Some("sk-test"));

    let serialized = serde_json::to_value(&store).expect("serialize");
    let profile_obj = serialized["profiles"]["openai"]
        .as_object()
        .expect("object");
    assert_eq!(profile_obj.len(), 2);
    assert_eq!(profile_obj["kind"], "api_key");
    assert_eq!(profile_obj["material"], "sk-test");
}

#[test]
fn multi_field_and_oauth_profile_resolves_fields_and_saves_atomically() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("credentials.json");
    let mut profile = CredentialProfileFile::new(CredentialKind::OAuth, String::new());
    profile.fields.insert("app_id".into(), "cli_123".into());
    profile
        .headers
        .insert("X-App-Id".into(), "{{app_id}}".into());
    profile.oauth = Some(OAuthCredentialState {
        token_endpoint: Some("https://auth.example/token".into()),
        client_id: Some("cid".into()),
        access_token: Some("tok-1".into()),
        refresh_token: Some("ref-1".into()),
        expires_at: Some(1_900_000_000),
        ..Default::default()
    });

    let mut store = CredentialStoreFile::default();
    store.profiles.insert("feishu-work".into(), profile);
    save_credential_store_at(&path, &store).expect("save");

    let loaded = load_credential_store_at(&path).expect("load");
    let loaded_profile = loaded.profiles.get("feishu-work").expect("loaded");
    assert!(loaded_profile.is_configured());
    assert_eq!(loaded_profile.primary_secret(), Some("tok-1"));
    assert_eq!(loaded_profile.resolve_field("secret"), Some("tok-1"));
    assert_eq!(loaded_profile.resolve_field("app_id"), Some("cli_123"));
    assert_eq!(loaded_profile.resolve_field("refresh_token"), Some("ref-1"));
}

#[test]
fn credential_store_lock_excludes_concurrent_holders_until_drop() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store_path = dir.path().join("credentials.json");
    let lock = CredentialStoreLock::try_acquire(&store_path)
        .expect("try acquire")
        .expect("first acquire");
    assert!(CredentialStoreLock::try_acquire(&store_path)
        .expect("contended acquire")
        .is_none());
    drop(lock);
    assert!(CredentialStoreLock::try_acquire(&store_path)
        .expect("reacquire after drop")
        .is_some());
}
