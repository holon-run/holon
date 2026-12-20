use super::*;
use axum::{body::to_bytes, http::Request};
use tower::ServiceExt;

fn test_state(home: &tempfile::TempDir) -> AppState {
    std::fs::write(
        home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )
    .unwrap();
    let config = crate::config::AppConfig::load_with_home(Some(home.path().to_path_buf())).unwrap();
    let host = RuntimeHost::new_with_provider(
        config,
        Arc::new(crate::provider::StubProvider::new("unused")),
    )
    .unwrap();
    AppState::for_tcp(host)
}

async fn models_request(
    state: AppState,
    if_none_match: Option<&str>,
) -> (StatusCode, HeaderMap, Bytes) {
    let mut request = Request::builder().method("GET").uri("/api/models");
    if let Some(value) = if_none_match {
        request = request.header(IF_NONE_MATCH, value);
    }
    let response = crate::http::router(state)
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, headers, body)
}

#[tokio::test]
async fn models_handler_serves_conditional_requests_from_one_snapshot() {
    let home = tempfile::tempdir().unwrap();
    let state = test_state(&home);
    let (status, headers, body) = models_request(state.clone(), None).await;
    assert_eq!(status, StatusCode::OK);
    let etag = headers.get(ETAG).cloned().expect("etag header");
    assert_eq!(
        headers
            .get(CACHE_CONTROL)
            .and_then(|value| value.to_str().ok()),
        Some("no-cache")
    );
    let value: Value = serde_json::from_slice(&body).expect("models json");
    assert!(value.get("available_models").is_some());
    assert!(value.get("model_availability").is_some());

    let (status, not_modified_headers, not_modified_body) =
        models_request(state.clone(), Some(etag.to_str().unwrap())).await;
    assert_eq!(status, StatusCode::NOT_MODIFIED);
    assert_eq!(not_modified_headers.get(ETAG), Some(&etag));
    assert!(not_modified_body.is_empty());

    let weak = format!("W/{}", etag.to_str().unwrap());
    let (status, _, _) = models_request(state.clone(), Some(&weak)).await;
    assert_eq!(status, StatusCode::NOT_MODIFIED);
    let (status, _, _) = models_request(state.clone(), Some("*")).await;
    assert_eq!(status, StatusCode::NOT_MODIFIED);

    let (status, _, cached_body) = models_request(state, Some("\"not-current\"")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(cached_body, body);
}

#[tokio::test]
async fn models_cache_reuses_snapshot_until_ttl_expires() {
    let home = tempfile::tempdir().unwrap();
    let state = test_state(&home);
    let first = state.models_cache.snapshot(&state.host).await.unwrap();
    let second = state.models_cache.snapshot(&state.host).await.unwrap();
    assert!(Arc::ptr_eq(&first, &second));

    let mut expired = ModelsResponseCache::new();
    expired.ttl = StdDuration::ZERO;
    let source = state.host.config();
    let snapshot = expired
        .replace(source.clone(), (*source).clone())
        .await
        .unwrap();
    assert!(expired.cached(&source, snapshot.discovery_cache).is_none());
    expired.ttl = MODELS_SNAPSHOT_TTL;
    let cached = expired
        .cached(&source, snapshot.discovery_cache)
        .expect("snapshot within ttl");
    assert!(Arc::ptr_eq(&cached, &snapshot));

    let other_home = tempfile::tempdir().unwrap();
    std::fs::write(
        other_home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )
    .unwrap();
    let other =
        crate::config::AppConfig::load_with_home(Some(other_home.path().to_path_buf())).unwrap();
    assert!(expired
        .cached(&Arc::new(other), snapshot.discovery_cache)
        .is_none());

    std::fs::write(home.path().join("model-discovery-cache.json"), "{}").unwrap();
    assert!(expired
        .cached(&source, discovery_cache_stamp(home.path()))
        .is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn models_cache_coalesces_concurrent_builds() {
    let home = tempfile::tempdir().unwrap();
    let state = test_state(&home);
    let mut handles = Vec::new();
    for _ in 0..8 {
        let cache = state.models_cache.clone();
        let host = state.host.clone();
        handles.push(tokio::spawn(
            async move { cache.snapshot(&host).await.unwrap() },
        ));
    }
    let mut snapshots = Vec::new();
    for handle in handles {
        snapshots.push(handle.await.unwrap());
    }
    assert!(snapshots
        .windows(2)
        .all(|pair| Arc::ptr_eq(&pair[0], &pair[1])));
    assert_eq!(state.models_cache.builds(), 1);
}

#[test]
fn entity_tag_is_stable_and_if_none_match_accepts_validator_forms() {
    let first = entity_tag(b"models");
    assert_eq!(first, entity_tag(b"models"));
    assert_ne!(first, entity_tag(b"models-2"));
    let etag = HeaderValue::from_str(&first).unwrap();

    let mut headers = HeaderMap::new();
    assert!(!if_none_match_matches(&headers, &etag));
    headers.insert(IF_NONE_MATCH, HeaderValue::from_static("\"other\""));
    assert!(!if_none_match_matches(&headers, &etag));
    headers.insert(IF_NONE_MATCH, HeaderValue::from_static("*"));
    assert!(if_none_match_matches(&headers, &etag));
    headers.insert(IF_NONE_MATCH, etag.clone());
    assert!(if_none_match_matches(&headers, &etag));
    let weak = HeaderValue::from_str(&format!("W/{first}")).unwrap();
    headers.insert(IF_NONE_MATCH, weak);
    assert!(if_none_match_matches(&headers, &etag));
}
