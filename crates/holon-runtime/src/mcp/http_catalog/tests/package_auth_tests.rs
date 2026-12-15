use super::*;
use crate::mcp::packages::{package_dir, PACKAGE_LOCK_FILE};
use holon_config::ConnectorPackageSource;
use sha2::{Digest, Sha256};
use std::fs;

fn install(home: &Path, endpoint: &str, auth: &str) -> anyhow::Result<()> {
    let dir = package_dir(home, ConnectorPackageSource::Official, "billing", "1.0.0");
    fs::create_dir_all(&dir)?;
    let schema = json!({
        "openapi":"3.0.3","info":{"title":"Fixture","version":"1"},
        "paths":{"/read":{"get":{"responses":{"200":{"description":"OK"}}}}}
    })
    .to_string();
    let mut files = vec![];
    for (name, data) in [
        ("connector.yaml", "apiSchema: openapi.json"),
        ("openapi.json", schema.as_str()),
    ] {
        fs::write(dir.join(name), data)?;
        files.push(json!({
            "path":format!("billing/1.0.0/{name}"),"bytes":data.len(),
            "sha256":format!("{:x}", Sha256::digest(data.as_bytes()))
        }));
    }
    let lock = json!({
        "schema":1,"source":"official","origin":endpoint,"id":"billing","version":"1.0.0",
        "name":"Billing","summary":"Fixture","protocol":"openapi3","base_url":endpoint,
        "auth_type":auth,"capabilities":["http","openapi3"],"files":files,
        "installed_at":"2026-01-01T00:00:00Z"
    });
    fs::write(dir.join(PACKAGE_LOCK_FILE), lock.to_string())?;
    Ok(())
}

#[tokio::test]
async fn package_credentials_reject_mismatches_before_requests_and_follow_rotation(
) -> anyhow::Result<()> {
    let (home, host) = crate::runtime::http_test_support::test_host();
    let home = home.path();
    let socket = TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", socket.local_addr()?);
    let reads = Arc::new(AtomicUsize::new(0));
    let app = Router::new().route(
        "/read",
        get({
            let reads = reads.clone();
            move |headers: HeaderMap| async move {
                reads.fetch_add(1, Ordering::SeqCst);
                Json(
                    json!({"auth":headers.get(header::AUTHORIZATION).map(|h| h.to_str().unwrap())}),
                )
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(socket, app).await });
    install(home, &endpoint, "bearer")?;
    let anonymous: ConnectorInstanceConfigFile = serde_json::from_value(json!({
        "transport":"package","source":"official","id":"billing","version":"1.0.0"
    }))?;
    let mut bound = anonymous.clone();
    bound.credential_profile = Some(PROFILE_ID.into());
    let lock = host.inner.mcp_host.credential_lock.clone();
    let call = |instance| {
        invoke_at(
            home,
            "demo",
            instance,
            "get:/read",
            json!({}),
            Arc::clone(&lock),
        )
    };
    for instance in [&anonymous, &bound] {
        assert!(discover_at(home, "demo", instance, lock.clone())
            .await
            .is_err());
        assert!(call(instance).await.is_err());
    }
    // Overwrite a private store so the rejections test profiles, not the umask.
    write_profile(home, bearer_profile())?;
    for invalid in [
        json!({"kind":"api_key","username":"u","password":"p"}),
        json!({"kind":"bearer_token","material":"fixture-token","username":"u","password":"p"}),
        json!({"kind":"bearer_token","material":"fixture-token","headers":{"X-Test":"fixture-header"}}),
        json!({"kind":"bearer_token","material":"fixture-token","http_binding":{"target":endpoint,"auth":{"type":"bearer"}}}),
        json!({"kind":"api_key","material":"fixture-token"}),
        json!({"kind":"bearer_token","material":"fixture-token","fields":{"another":"fixture"}}),
        json!({"kind":"bearer_token","material":"fixture-token","oauth":{"access_token":"other"}}),
        json!({"kind":"bearer_token","material":"  "}),
    ] {
        fs::write(
            holon_config::credential_store_path(home),
            json!({"profiles":{(PROFILE_ID):invalid}}).to_string(),
        )?;
        assert!(discover_at(home, "demo", &bound, lock.clone())
            .await
            .is_err());
        assert!(call(&bound).await.is_err());
    }
    assert_eq!(reads.load(Ordering::SeqCst), 0);
    let mut profile = bearer_profile();
    write_profile(home, profile.clone())?;
    discover_at(home, "demo", &bound, lock.clone()).await?;
    assert_eq!(call(&bound).await?["data"]["auth"], "Bearer fixture-token");
    // Rotate after preflight but before this provider materializes credentials.
    let (ClientAuth::Managed(credentials), _) =
        schema_http_auth(home, "demo", &bound, lock.clone()).await?
    else {
        anyhow::bail!("missing managed package credentials");
    };
    let provider = credentials.provider().expect("lazy package credentials");
    profile.material = "rotated".into();
    write_profile(home, profile.clone())?;
    assert_eq!(
        provider.credentials().await?.token.as_deref(),
        Some("rotated")
    );
    assert_eq!(call(&bound).await?["data"]["auth"], "Bearer rotated");
    profile.username = Some("u".into());
    write_profile(home, profile.clone())?;
    assert!(provider.credentials().await.is_err());
    assert!(call(&bound).await.is_err());
    write_profile(home, bearer_profile())?;
    // Keep the previous bearer pending by forcing a runtime reload failure.
    let config = home.join("config.json");
    let original = fs::read(&config)?;
    fs::write(&config, "{")?;
    host.update_runtime_credential(PROFILE_ID, Some(profile.clone()))
        .await?;
    assert!(lock.lock().await.contains_key(PROFILE_ID));
    assert!(provider.credentials().await.is_err());
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while host.config_reload_status().state != crate::host::ConfigReloadState::Failed {
            tokio::task::yield_now().await;
        }
    })
    .await?;
    assert!(provider.credentials().await.is_err());
    assert!(call(&bound).await.is_err());
    assert_eq!(reads.load(Ordering::SeqCst), 2);
    fs::write(config, original)?;
    profile.username = None;
    profile.material = "replacement".into();
    let (_, generation) = host
        .update_runtime_credential(PROFILE_ID, Some(profile))
        .await?;
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while host.config_reload_status().completed_generation < generation {
            tokio::task::yield_now().await;
        }
    })
    .await?;
    assert_eq!(call(&bound).await?["data"]["auth"], "Bearer replacement");
    install(home, &endpoint, "none")?;
    write_profile(home, bearer_profile())?;
    assert!(call(&bound).await.is_err());
    assert_eq!(reads.load(Ordering::SeqCst), 3);
    assert_eq!(call(&anonymous).await?["data"]["auth"], Value::Null);
    assert_eq!(reads.load(Ordering::SeqCst), 4);
    server.abort();
    host.shutdown().await?;
    Ok(())
}
