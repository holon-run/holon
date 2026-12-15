use super::*;
use holon_config::{
    CredentialKind, CredentialProfileFile, HttpConnectorAuth, HttpCredentialBinding,
};

fn bound(target: &str, names: &[&str]) -> CredentialProfileFile {
    let mut profile = CredentialProfileFile::new(CredentialKind::ApiKey, String::new());
    let mut fields = vec![];
    let mut headers = vec![];
    for (i, &name) in names.iter().enumerate() {
        let key = format!("field{i}");
        profile
            .fields
            .insert(key.clone(), format!("fixture-private-{i}"));
        let prefix = if name == "Authorization" {
            "Bearer "
        } else {
            ""
        };
        let template = format!("{prefix}{{{{{key}}}}}");
        fields.push(json!({"name":key,"sensitive":true}));
        headers.push(json!({"name":name,"template":template}));
        profile.headers.insert(name.to_ascii_lowercase(), template);
    }
    profile.http_binding = Some(HttpCredentialBinding {
        target: target.into(),
        auth: serde_json::from_value(json!({"type":"headers","fields":fields,"headers":headers}))
            .unwrap(),
    });
    profile
}

fn installation(endpoint: &str) -> ConnectorInstanceConfigFile {
    serde_json::from_value(json!({
        "transport":"openapi", "url":endpoint, "schema_url":format!("{endpoint}/schema"),
        "headers":{"X-Static":"public"}, "credential_profile":PROFILE_ID,
    }))
    .unwrap()
}

#[tokio::test]
async fn confirmed_headers_only_reach_the_checked_operation() -> anyhow::Result<()> {
    let home = tempfile::tempdir()?;
    let socket = TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", socket.local_addr()?);
    let sink = TcpListener::bind("127.0.0.1:0").await?;
    let redirect = format!("http://{}/leak", sink.local_addr()?);
    let config = installation(&endpoint);
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let app = Router::new()
        .route("/schema", get(|headers: HeaderMap| async move {
            for name in ["authorization","x-api-key","x-client-id","x-client-secret","x-app-key","x-static"] {
                assert!(!headers.contains_key(name));
            }
            Json(json!({
                "openapi":"3.0.3","info":{"title":"fixture","version":"1"},
                "paths":{
                    "/read":{"get":{"responses":{"200":{"description":"OK"}}}},
                    "/move":{"get":{"responses":{"307":{"description":"Moved"}}}},
                    "/fail":{"get":{"responses":{"400":{"description":"Bad"}}}},
                    "/conflict":{"get":{"parameters":[{"in":"header","name":"X-APP-KEY","schema":{"type":"string"}}]}}
                }
            }))
        }))
        .route("/read", get(move |headers: HeaderMap| async move {
            tx.send(headers).await.unwrap();
            Json(json!({"ok":true}))
        }))
        .route("/fail", get(|| async { (StatusCode::BAD_REQUEST,"fixture-private-0 fixture-private-1") }))
        .route("/move", get(move || async move { axum::response::Redirect::temporary(&redirect) }));
    let server = tokio::spawn(async move { axum::serve(socket, app).await });
    let call = |tool| {
        invoke_at(
            home.path(),
            "demo",
            &config,
            tool,
            json!({}),
            Arc::default(),
        )
    };
    for (auth, expected) in [
        (HttpConnectorAuth::Bearer {}, "Bearer fixture-private"),
        (HttpConnectorAuth::Basic {}, "Basic dXNlcjpwYXNz"),
    ] {
        let mut profile = CredentialProfileFile::new(CredentialKind::ApiKey, String::new());
        if matches!(auth, HttpConnectorAuth::Basic {}) {
            profile.username = Some("user".into());
            profile.password = Some("pass".into());
        } else {
            profile.material = "fixture-private".into();
        }
        profile.http_binding = Some(HttpCredentialBinding {
            target: endpoint.clone(),
            auth,
        });
        write_profile(home.path(), profile)?;
        assert_eq!(call("get:/read").await?["data"]["ok"], true);
        let received = rx.try_recv()?;
        assert_eq!(received.get_all("authorization").iter().count(), 1);
        assert_eq!(received["authorization"], expected);
    }
    for names in [
        &["X-API-Key"][..],
        &["X-Client-Id", "X-Client-Secret"],
        &["Authorization", "X-App-Key"],
    ] {
        write_profile(home.path(), bound(&endpoint, names))?;
        assert_eq!(call("get:/read").await?["data"]["ok"], true);
        let received = rx.try_recv()?;
        assert_eq!(received["x-static"], "public");
        for (i, &name) in names.iter().enumerate() {
            let prefix = if name == "Authorization" {
                "Bearer "
            } else {
                ""
            };
            assert_eq!(received.get_all(name).iter().count(), 1);
            assert_eq!(received[name], format!("{prefix}fixture-private-{i}"));
        }
        assert_eq!(
            received.contains_key("authorization"),
            names.contains(&"Authorization")
        );
    }
    let discovered = discover_at(home.path(), "demo", &config, Arc::default()).await?;
    assert!(discovered.skipped_operations.contains_key("get:/conflict"));
    for operation in ["get:/conflict", "get:/move", "get:/fail"] {
        let err = call(operation).await.unwrap_err();
        assert!(!format!("{err:?} {err}").contains("fixture-private"));
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(50), sink.accept())
            .await
            .is_err()
    );
    server.abort();
    Ok(())
}

#[tokio::test]
async fn invalid_group_sends_nothing_even_to_schema() -> anyhow::Result<()> {
    let home = tempfile::tempdir()?;
    let socket = TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", socket.local_addr()?);
    let config = installation(&endpoint);
    let valid = bound(&endpoint, &["X-Id", "X-Key"]);
    let mut missing = valid.clone();
    missing.fields.remove("field1");
    let mut invalid = valid.clone();
    invalid
        .fields
        .insert("field1".into(), "fixture-private\r\nfoo".into());
    let mut remapped = valid.clone();
    remapped.headers.insert("x-key".into(), "{{field0}}".into());
    let mut mixed = valid.clone();
    mixed.material = "fixture-private".into();
    for profile in [
        missing,
        invalid,
        remapped,
        mixed,
        bound(&format!("{endpoint}/different"), &["X-Key"]),
        bound(&endpoint, &["x-STATIC"]),
        bound(&endpoint, &["X-Key", "x-key"]),
        bound(&endpoint, &["Connection"]),
        bound(&endpoint, &["Bad Name"]),
    ] {
        write_profile(home.path(), profile)?;
        let err = tokio::time::timeout(
            Duration::from_secs(1),
            invoke_at(
                home.path(),
                "demo",
                &config,
                "get:/read",
                json!({}),
                Arc::default(),
            ),
        )
        .await?
        .unwrap_err();
        assert!(!format!("{err:?} {err}").contains("fixture-private"));
        assert_managed_auth_refused(err);
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(50), socket.accept())
            .await
            .is_err()
    );
    Ok(())
}
