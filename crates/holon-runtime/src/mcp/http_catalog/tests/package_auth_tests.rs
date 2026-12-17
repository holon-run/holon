use super::*;
use crate::mcp::packages::{package_dir, PACKAGE_LOCK_FILE};
use holon_config::ConnectorPackageSource;
use sha2::{Digest, Sha256};
use std::fs;

fn install(home: &Path, endpoint: &str, auth: &str) -> anyhow::Result<()> {
    install_auth(home, endpoint, json!({"type":auth}), json!([]))
}

fn install_auth(home: &Path, endpoint: &str, auth: Value, parameters: Value) -> anyhow::Result<()> {
    let dir = package_dir(home, ConnectorPackageSource::Official, "billing", "1.0.0");
    fs::create_dir_all(&dir)?;
    let schema = json!({
        "openapi":"3.0.3","info":{"title":"Fixture","version":"1"},
        "servers":[{"url":endpoint}],
        "paths":{"/read":{"get":{"parameters":parameters,"responses":{"200":{"description":"OK"}}}}}
    })
    .to_string();
    let manifest = json!({"formatVersion":1,"id":"billing","version":"1.0.0",
        "protocol":"openapi3","baseUrl":endpoint,"apiSchema":"openapi.json","auth":auth})
    .to_string();
    let mut files = vec![];
    for (name, data) in [
        ("connector.yaml", manifest.as_str()),
        ("openapi.json", schema.as_str()),
    ] {
        fs::write(dir.join(name), data)?;
        files.push(json!({
            "path":format!("billing/1.0.0/{name}"),"bytes":data.len(),
            "sha256":format!("{:x}", Sha256::digest(data.as_bytes()))
        }));
    }
    let mut lock = json!({
        "schema":1,"source":"official","origin":endpoint,"id":"billing","version":"1.0.0",
        "name":"Billing","summary":"Fixture","protocol":"openapi3","base_url":endpoint,
        "auth_type":auth["type"],"capabilities":["http","openapi3"],"files":files,
        "installed_at":"2026-01-01T00:00:00Z"
    });
    // Keep exercising legacy type-only locks.
    if auth["type"] != "none" && auth["type"] != "bearer" {
        lock["auth"] = auth;
    }
    fs::write(dir.join(PACKAGE_LOCK_FILE), lock.to_string())?;
    Ok(())
}

#[tokio::test]
async fn package_auth_uses_the_verified_mapping_across_targets_or_sends_nothing(
) -> anyhow::Result<()> {
    let (home, host) = crate::runtime::http_test_support::test_host();
    let home = home.path();
    let socket = TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", socket.local_addr()?);
    let (sent, mut requests) = tokio::sync::mpsc::unbounded_channel();
    let app = Router::new().route(
        "/read",
        get(move |headers: HeaderMap| async move {
            sent.send(headers).unwrap();
            Json(json!({"ok":true}))
        }),
    );
    let other = TcpListener::bind("127.0.0.1:0").await?;
    let other_endpoint = format!("http://{}", other.local_addr()?);
    let other_app = app.clone();
    let second = tokio::spawn(async move { axum::serve(other, other_app).await });
    let server = tokio::spawn(async move { axum::serve(socket, app).await });
    let instance = serde_json::from_value(json!({
        "transport":"package","source":"official","id":"billing","version":"1.0.0",
        "credential_profile":PROFILE_ID
    }))?;
    let lock = host.inner.mcp_host.credential_lock.clone();
    let call = || {
        invoke_at(
            home,
            "demo",
            &instance,
            "get:/read",
            json!({}),
            lock.clone(),
        )
    };
    for names in [
        vec!["X-API-Key"],
        vec!["X-Client-Id", "X-Client-Secret"],
        vec!["Authorization", "X-App-Key"],
        vec![],
    ] {
        let mut fields = vec![];
        let mut headers = vec![];
        let mut profile = json!({"kind":"api_key","fields":{},"headers":{}});
        for (i, name) in names.iter().enumerate() {
            let field = format!("key{i}");
            let prefix = if *name == "Authorization" {
                "Bearer "
            } else {
                ""
            };
            let template = format!("{prefix}{{{{{field}}}}}");
            fields.push(json!({"name":field,"sensitive":true}));
            headers.push(json!({"name":name,"template":template}));
            profile["headers"][name.to_ascii_lowercase()] = json!(template);
            profile["fields"][field] = json!(format!("fixture-{i}"));
        }
        let auth = if names.is_empty() {
            profile["username"] = json!("fixture");
            profile["password"] = json!("test");
            json!({"type":"basic"})
        } else {
            json!({"type":"headers","fields":fields,"headers":headers})
        };
        install_auth(home, &endpoint, auth.clone(), json!([]))?;
        profile["http_binding"] = json!({"target":endpoint,"auth":auth});
        let save = |value: Value| -> anyhow::Result<()> {
            write_profile(home, serde_json::from_value(value)?)
        };
        save(profile.clone())?;
        call().await?;
        let actual = requests.try_recv()?;
        if names.is_empty() {
            assert_eq!(actual["authorization"], "Basic Zml4dHVyZTp0ZXN0");
        } else {
            assert_eq!(
                actual.contains_key("authorization"),
                names.contains(&"Authorization")
            );
            for (i, name) in names.iter().enumerate() {
                let prefix = if *name == "Authorization" {
                    "Bearer "
                } else {
                    ""
                };
                assert_eq!(actual[*name], format!("{prefix}fixture-{i}"));
            }
        }
        // Same ID and unchanged legacy store, different actual origin.
        install_auth(home, &other_endpoint, auth.clone(), json!([]))?;
        call().await?;
        let reused = requests.try_recv()?;
        assert_ne!(actual["host"], reused["host"]);
        assert_eq!(actual.get("authorization"), reused.get("authorization"));
        for name in &names {
            assert_eq!(actual[*name], reused[*name]);
        }
        let mut independent = profile.clone();
        independent.as_object_mut().unwrap().remove("http_binding");
        independent.as_object_mut().unwrap().remove("headers");
        save(independent)?;
        call().await?;
        let unbound = requests.try_recv()?;
        assert_eq!(reused.get("authorization"), unbound.get("authorization"));
        for name in &names {
            assert_eq!(reused[*name], unbound[*name]);
        }
        if !names.is_empty() {
            for value in [Value::Null, json!("fixture-private\r\nbad")] {
                let mut invalid = profile.clone();
                if value.is_null() {
                    invalid["fields"].as_object_mut().unwrap().remove("key0");
                } else {
                    invalid["fields"]["key0"] = value;
                }
                save(invalid)?;
                let error = call().await.unwrap_err();
                assert!(!format!("{error:?}").contains("fixture-"));
            }
            save(profile)?;
            let mut changed_auth = auth.clone();
            changed_auth["headers"][0]["name"] = json!("X-Other");
            changed_auth["headers"][0]["template"] = json!("{{key0}}");
            install_auth(home, &endpoint, changed_auth, json!([]))?;
            call().await?;
            let remapped = requests.try_recv()?;
            assert_eq!(remapped["x-other"], "fixture-0");
            assert!(!remapped.contains_key(names[0]));
            install_auth(
                home,
                &endpoint,
                auth,
                json!([{"in":"header","name":names[0].to_ascii_lowercase(),"schema":{"type":"string"}}]),
            )?;
            assert!(call().await.is_err());
        }
        assert!(requests.try_recv().is_err());
    }
    second.abort();
    server.abort();
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn package_header_refresh_preserves_shared_profile_after_rotation() -> anyhow::Result<()> {
    let (home, host) = crate::runtime::http_test_support::test_host();
    let home = home.path();
    let binding = |name| {
        json!({"type":"headers","fields":[{"name":"key","sensitive":true}],
        "headers":[{"name":name,"template":"{{key}}"}]})
    };
    install_auth(
        home,
        "https://billing.example.test",
        binding("X-Package"),
        json!([]),
    )?;
    let instance = serde_json::from_value(json!({
        "transport":"package","source":"official","id":"billing","version":"1.0.0",
        "credential_profile":PROFILE_ID
    }))?;
    let path = holon_config::credential_store_path(home);
    for legacy in [false, true] {
        let mut profile = json!({"kind":"api_key","fields":{"key":"before"}});
        if legacy {
            profile["headers"] = json!({"x-legacy":"{{key}}"});
            profile["http_binding"] = json!({"target":"https://old.example.test",
                "auth":binding("X-Legacy")});
        }
        write_profile(home, serde_json::from_value(profile.clone())?)?;
        let lock = host.inner.mcp_host.credential_lock.clone();
        let (ClientAuth::Managed(credentials), _) =
            schema_http_auth(home, "demo", &instance, lock).await?
        else {
            anyhow::bail!("missing managed package credentials");
        };
        let provider = credentials.provider().expect("lazy package credentials");
        let first = provider.credentials().await?;
        profile["fields"]["key"] = json!("after");
        write_profile(home, serde_json::from_value(profile)?)?;
        let stored = fs::read(&path)?;
        let retry = provider.credentials().await?;
        assert_ne!(first.headers, retry.headers);
        assert_eq!(
            retry.headers,
            [("x-package".to_owned(), "after".to_owned())]
        );
        provider.on_refresh(&retry).await?;
        assert!(fs::read(&path)? == stored);
        assert_eq!(provider.credentials().await?.headers, retry.headers);
    }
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
    profile.http_binding = Some(serde_json::from_value(json!({
        "target":"https://old.example.test","auth":{"type":"bearer"}
    }))?);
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
    let stale = provider.credentials().await?;
    profile.material = "rotated".into();
    write_profile(home, profile.clone())?;
    provider.on_refresh(&stale).await?;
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
