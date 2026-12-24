use std::sync::Mutex;

use super::*;

struct FailingKeyringBackend;

impl SessionSecretBackend for FailingKeyringBackend {
    fn backend_name(&self) -> &'static str {
        "mock-system-unavailable"
    }

    fn check_available(&self) -> Result<()> {
        Err(SessionStoreError::SystemBackendUnavailable("keyring locked".into()).into())
    }

    fn load_raw(&self, _storage_key: &str) -> Result<Option<String>> {
        Err(SessionStoreError::SystemBackendUnavailable("keyring locked".into()).into())
    }

    fn save_raw(&self, _storage_key: &str, _payload: &str) -> Result<()> {
        Err(SessionStoreError::SystemBackendUnavailable("keyring locked".into()).into())
    }

    fn delete_raw(&self, _storage_key: &str) -> Result<bool> {
        Err(SessionStoreError::SystemBackendUnavailable("keyring locked".into()).into())
    }
}

#[derive(Default)]
struct MemoryBackend {
    entries: Mutex<BTreeMap<String, String>>,
}

impl SessionSecretBackend for MemoryBackend {
    fn backend_name(&self) -> &'static str {
        "memory-test"
    }

    fn check_available(&self) -> Result<()> {
        Ok(())
    }

    fn load_raw(&self, storage_key: &str) -> Result<Option<String>> {
        Ok(self.entries.lock().unwrap().get(storage_key).cloned())
    }

    fn save_raw(&self, storage_key: &str, payload: &str) -> Result<()> {
        self.entries
            .lock()
            .unwrap()
            .insert(storage_key.to_string(), payload.to_string());
        Ok(())
    }

    fn delete_raw(&self, storage_key: &str) -> Result<bool> {
        Ok(self.entries.lock().unwrap().remove(storage_key).is_some())
    }
}

fn sample_session(
    profile: &str,
    origin: &str,
    instance_id: &str,
    secret: &str,
) -> StoredProfileSession {
    StoredProfileSession {
        profile: profile.to_string(),
        origin: origin.to_string(),
        profile_instance_id: instance_id.to_string(),
        credential: secret.to_string(),
        user_id: "control".to_string(),
        display_name: None,
        auth_method: "pairing_ticket".to_string(),
        created_at: Utc::now(),
        expires_at: None,
    }
}

#[test]
fn sessions_isolate_dual_profiles_url_changes_and_recreated_profiles() {
    let dir = tempfile::tempdir().unwrap();
    let store = ProfileSessionStore::open(dir.path(), SessionStoreBackendMode::File);

    let s1 = sample_session("lab1", "https://node.example", "inst-1", "secret-session-1");
    let s2 = sample_session("lab2", "https://node.example", "inst-2", "secret-session-2");
    store.save(&s1).unwrap();
    store.save(&s2).unwrap();

    // Debug output must never leak credentials.
    let debug = format!("{s1:?}");
    assert!(!debug.contains("secret-session-1"));
    assert!(debug.contains("[REDACTED]"));

    // Dual profiles pointing at the same node remain isolated.
    let loaded1 = store
        .load_matching(&SessionLookupKey {
            profile: "lab1".into(),
            origin: "https://node.example".into(),
            profile_instance_id: "inst-1".into(),
        })
        .unwrap()
        .unwrap();
    assert_eq!(loaded1.credential, "secret-session-1");

    // Changing URL yields no session.
    assert!(store
        .load_matching(&SessionLookupKey {
            profile: "lab1".into(),
            origin: "https://other.example".into(),
            profile_instance_id: "inst-1".into(),
        })
        .unwrap()
        .is_none());

    // Recreating profile with same name & URL but new instance_id yields no stale session.
    assert!(store
        .load_matching(&SessionLookupKey {
            profile: "lab1".into(),
            origin: "https://node.example".into(),
            profile_instance_id: "inst-recreated".into(),
        })
        .unwrap()
        .is_none());

    // Deleting lab1 leaves lab2 intact.
    assert!(store.delete("lab1", "https://node.example").unwrap());
    assert!(store
        .load_matching(&SessionLookupKey {
            profile: "lab1".into(),
            origin: "https://node.example".into(),
            profile_instance_id: "inst-1".into(),
        })
        .unwrap()
        .is_none());
    let loaded2 = store
        .load_matching(&SessionLookupKey {
            profile: "lab2".into(),
            origin: "https://node.example".into(),
            profile_instance_id: "inst-2".into(),
        })
        .unwrap()
        .unwrap();
    assert_eq!(loaded2.credential, "secret-session-2");
}

#[cfg(unix)]
#[test]
fn restricted_file_store_enforces_0600_and_rejects_symlinks_or_world_readable() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let store = ProfileSessionStore::open(dir.path(), SessionStoreBackendMode::File);
    let session = sample_session("lab", "http://127.0.0.1:7878", "inst-1", "secret-val");
    store.save(&session).unwrap();

    let path = session_store_file_path(dir.path());
    let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);

    // Broadening permissions must be refused on read and write.
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    let err = store
        .load_matching(&SessionLookupKey {
            profile: "lab".into(),
            origin: "http://127.0.0.1:7878".into(),
            profile_instance_id: "inst-1".into(),
        })
        .unwrap_err();
    assert!(err.to_string().contains("overly broad permissions"));

    // Replacing with a symlink must be refused.
    fs::remove_file(&path).unwrap();
    let target = dir.path().join("other.json");
    fs::write(&target, "{}").unwrap();
    fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
    std::os::unix::fs::symlink(&target, &path).unwrap();
    let err = store.save(&session).unwrap_err();
    assert!(err.to_string().contains("symlink"));
}

#[test]
fn system_backend_failure_does_not_silently_downgrade_to_file() {
    let dir = tempfile::tempdir().unwrap();
    let store = ProfileSessionStore::with_backend(
        dir.path(),
        SessionStoreBackendMode::System,
        Arc::new(FailingKeyringBackend),
    );
    let session = sample_session("lab", "https://node.example", "inst-1", "secret-val");
    let err = store.save(&session).unwrap_err();
    assert!(err.to_string().contains("refusing to silently fall back"));
    assert!(!session_store_file_path(dir.path()).exists());
}

#[test]
fn memory_backend_supports_cross_instance_isolation_and_mode_resolution() {
    let dir = tempfile::tempdir().unwrap();
    let backend = Arc::new(MemoryBackend::default());
    let store =
        ProfileSessionStore::with_backend(dir.path(), SessionStoreBackendMode::System, backend);
    let s = sample_session("lab", "https://node.example", "i1", "tok");
    store.save(&s).unwrap();
    assert!(store
        .load_matching(&SessionLookupKey {
            profile: "lab".into(),
            origin: "https://node.example".into(),
            profile_instance_id: "i1".into(),
        })
        .unwrap()
        .is_some());

    assert_eq!(
        ProfileSessionStore::resolve_mode(SessionStoreBackendMode::System, None).unwrap(),
        SessionStoreBackendMode::System
    );
    assert_eq!(
        ProfileSessionStore::resolve_mode(SessionStoreBackendMode::System, Some("file")).unwrap(),
        SessionStoreBackendMode::File
    );
    assert!(
        ProfileSessionStore::resolve_mode(SessionStoreBackendMode::System, Some("bogus")).is_err()
    );
}
