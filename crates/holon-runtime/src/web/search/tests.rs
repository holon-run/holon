use super::*;
use serde_json::json;

#[tokio::test]
async fn search_preserves_the_runtime_error_contract() {
    let mut config = WebConfig::default();
    config.search.enabled = true;
    let error = search(
        WebSearchRequest {
            query: "test query".into(),
            max_results: None,
            provider: Some("missing-search-provider".into()),
            language: None,
            region: None,
        },
        &config,
    )
    .await
    .unwrap_err();
    let error = tool_error_from_anyhow(&error);
    assert_eq!(error.kind, "provider_unavailable");
    assert_eq!(
            error.recovery_hint.as_deref(),
            Some("select a provider from details.available_providers, use provider=\"auto\", or omit provider")
        );
    let details = error.details.unwrap();
    assert!(details["available_providers"]
        .as_array()
        .unwrap()
        .contains(&json!("duckduckgo")));
    assert_eq!(
        details["attempted_providers"],
        json!(["missing-search-provider"])
    );
    assert_eq!(
        details["provider_attempts"][0]["error_kind"],
        "provider_unavailable"
    );
    assert!(details["winning_provider"].is_null());
}
