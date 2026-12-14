use super::serialize_success;
use crate::runtime::RuntimeHandle;
use crate::tool::helpers::parse_tool_args;
use crate::tool::helpers::validate_non_empty;
use crate::types::AuthorityClass;
use crate::web::fetch::fetch_with_provider;
use crate::web::fetch::WebFetchRequest;
use anyhow::Result;
use serde_json::Value;

pub(crate) use holon_tools::builtins::web_fetch::*;

pub(crate) async fn execute(
    runtime: &RuntimeHandle,
    _agent_id: &str,
    _authority_class: &AuthorityClass,
    input: &Value,
) -> Result<crate::tool::ToolResult> {
    let args: WebFetchArgs = parse_tool_args(NAME, input)?;
    let url = validate_non_empty(args.url, NAME, "url")?;
    let web_config = runtime.web_config();
    let result = fetch_with_provider(
        WebFetchRequest {
            url,
            max_chars: args.max_chars,
            extract_mode: args.extract_mode,
        },
        args.provider.as_deref(),
        &web_config,
    )
    .await?;
    serialize_success(NAME, &result)
}

pub(crate) async fn list_providers(
    runtime: &RuntimeHandle,
    input: &Value,
) -> Result<crate::tool::ToolResult> {
    use holon_tools::builtins::list_web_fetch_providers as tool;

    let _: tool::ListWebFetchProvidersArgs = parse_tool_args(tool::NAME, input)?;
    let providers = holon_web_retrieval::fetch::list_fetch_providers(&runtime.web_config())
        .into_iter()
        .map(|info| tool::WebFetchProviderSummary {
            provider_id: info.provider_id,
            kind: info.kind.to_string(),
            extract_modes: info.extract_modes.into_iter().map(str::to_string).collect(),
        })
        .collect();
    serialize_success(tool::NAME, &tool::ListWebFetchProvidersResult { providers })
}

#[cfg(holon_lib_test_shard = "c")]
#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::{
        body::Body,
        http::{header::CONTENT_TYPE, HeaderValue},
        response::Response,
        routing::get,
        Router,
    };
    use serde_json::{json, Value};
    use tempfile::tempdir;

    use super::*;
    use crate::{context::ContextConfig, provider::StubProvider};

    async fn test_runtime(
        allowed_host: String,
        max_response_bytes: usize,
        max_chars: usize,
    ) -> (tempfile::TempDir, tempfile::TempDir, RuntimeHandle) {
        let dir = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        let runtime = RuntimeHandle::new(
            "default",
            dir.path().to_path_buf(),
            workspace.path().to_path_buf(),
            "http://127.0.0.1:7878".into(),
            Arc::new(StubProvider::new("done")),
            "default".into(),
            ContextConfig::default(),
        )
        .unwrap();
        let mut config = crate::config::AppConfig::load_with_home_for_config_inspection(Some(
            dir.path().to_path_buf(),
        ))
        .unwrap();
        config.user_home_dir = None;
        config
            .providers
            .get_mut(&crate::config::ProviderId::openai())
            .unwrap()
            .credential = Some("fixture-only-key".into());
        config.web_config.fetch.enabled = true;
        config.web_config.fetch.allowed_hosts = vec![allowed_host];
        config.web_config.fetch.max_response_bytes = max_response_bytes;
        config.web_config.fetch.max_chars = max_chars;
        runtime.reload_config(&config).await.unwrap();
        (dir, workspace, runtime)
    }

    fn text_response(content_type: &'static str, body: String) -> Response {
        let mut response = Response::new(Body::from(body));
        response
            .headers_mut()
            .insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
        response
    }

    #[tokio::test]
    async fn web_fetch_tool_receipt_distinguishes_truncation_causes_and_effective_limit() {
        let exact_zh = "中文测试"; // 4 chars, 12 bytes
        let over_zh = "中文测试五"; // 5 chars, 15 bytes
        let long_zh = "甲乙丙丁戊己庚辛壬癸"; // 10 chars, 30 bytes
        let html_article = format!(
            "<!DOCTYPE html><html><head><script>{}</script><style>{}</style></head><body><article><p>正文第一段</p><p>正文第二段</p></article></body></html>",
            "var js = 1;".repeat(2_000),
            ".s{color:red}".repeat(400),
        );

        let html_route = html_article.clone();
        let router = Router::new()
            .route(
                "/exact-zh",
                get(move || async move {
                    text_response("text/plain; charset=utf-8", exact_zh.to_string())
                }),
            )
            .route(
                "/over-zh",
                get(move || async move {
                    text_response("text/plain; charset=utf-8", over_zh.to_string())
                }),
            )
            .route(
                "/long-zh",
                get(move || async move {
                    text_response("text/plain; charset=utf-8", long_zh.to_string())
                }),
            )
            .route(
                "/article",
                get(move || {
                    let body = html_route.clone();
                    async move { text_response("text/html; charset=utf-8", body) }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        let allowed_host = format!("127.0.0.1:{}", addr.port());

        // 1. Not truncated at exact byte and multi-byte char boundaries (pre-wrapper).
        let (_dir1, _ws1, runtime) = test_runtime(allowed_host.clone(), exact_zh.len(), 4).await;
        let result = execute(
            &runtime,
            "default",
            &AuthorityClass::OperatorInstruction,
            &json!({ "url": format!("http://{addr}/exact-zh") }),
        )
        .await
        .unwrap();
        let receipt = result.envelope.result.as_ref().unwrap();
        assert_eq!(receipt["truncated"], false);
        assert_eq!(receipt["response_truncated"], false);
        assert_eq!(receipt["output_truncated"], false);
        assert_eq!(receipt["effective_max_chars"], 4);
        assert!(receipt["text"].as_str().unwrap().contains(exact_zh));
        let rendered: Value =
            serde_json::from_str(&super::super::render_tool_result_for_model(&result).unwrap())
                .unwrap();
        assert_eq!(rendered["result"]["truncated"], false);
        assert_eq!(rendered["result"]["response_truncated"], false);
        assert_eq!(rendered["result"]["output_truncated"], false);
        assert_eq!(rendered["result"]["effective_max_chars"], 4);

        // 2. Output char-truncated only, with requested max_chars clamped to config limit.
        let (_dir2, _ws2, runtime) = test_runtime(allowed_host.clone(), over_zh.len(), 4).await;
        let result = execute(
            &runtime,
            "default",
            &AuthorityClass::OperatorInstruction,
            &json!({
                "url": format!("http://{addr}/over-zh"),
                "max_chars": 750_000
            }),
        )
        .await
        .unwrap();
        let receipt = result.envelope.result.as_ref().unwrap();
        assert_eq!(receipt["truncated"], true);
        assert_eq!(receipt["response_truncated"], false);
        assert_eq!(receipt["output_truncated"], true);
        assert_eq!(receipt["effective_max_chars"], 4);
        assert!(receipt["text"].as_str().unwrap().contains("中文测试..."));
        assert!(!receipt["text"].as_str().unwrap().contains('五'));

        // 3. Response byte-truncated only (bytes exceed limit; extracted chars <= effective_max_chars).
        let (_dir3, _ws3, runtime) = test_runtime(allowed_host.clone(), 12, 10).await;
        let result = execute(
            &runtime,
            "default",
            &AuthorityClass::OperatorInstruction,
            &json!({
                "url": format!("http://{addr}/long-zh"),
                "max_chars": 4
            }),
        )
        .await
        .unwrap();
        let receipt = result.envelope.result.as_ref().unwrap();
        assert_eq!(receipt["bytes_read"], 12);
        assert_eq!(receipt["truncated"], true);
        assert_eq!(receipt["response_truncated"], true);
        assert_eq!(receipt["output_truncated"], false);
        assert_eq!(receipt["effective_max_chars"], 4);
        assert!(receipt["text"].as_str().unwrap().contains("甲乙丙丁"));
        assert!(!receipt["text"].as_str().unwrap().contains("..."));

        // 4. Both response byte-truncated and output char-truncated simultaneously.
        let (_dir4, _ws4, runtime) = test_runtime(allowed_host.clone(), 18, 10).await;
        let result = execute(
            &runtime,
            "default",
            &AuthorityClass::OperatorInstruction,
            &json!({
                "url": format!("http://{addr}/long-zh"),
                "max_chars": 4
            }),
        )
        .await
        .unwrap();
        let receipt = result.envelope.result.as_ref().unwrap();
        assert_eq!(receipt["bytes_read"], 18);
        assert_eq!(receipt["truncated"], true);
        assert_eq!(receipt["response_truncated"], true);
        assert_eq!(receipt["output_truncated"], true);
        assert_eq!(receipt["effective_max_chars"], 4);
        assert!(receipt["text"].as_str().unwrap().contains("甲乙丙丁..."));

        // 5. HTML with >20k head script/style yields ordered paragraphs without script/style noise.
        let (_dir5, _ws5, runtime) = test_runtime(allowed_host, 750_000, 20_000).await;
        for mode in ["text", "auto"] {
            let result = execute(
                &runtime,
                "default",
                &AuthorityClass::OperatorInstruction,
                &json!({
                    "url": format!("http://{addr}/article"),
                    "extract_mode": mode,
                    "max_chars": 20_000
                }),
            )
            .await
            .unwrap();
            let receipt = result.envelope.result.as_ref().unwrap();
            assert_eq!(receipt["truncated"], false, "mode={mode}");
            assert_eq!(receipt["response_truncated"], false, "mode={mode}");
            assert_eq!(receipt["output_truncated"], false, "mode={mode}");
            assert_eq!(receipt["effective_max_chars"], 20_000, "mode={mode}");
            let text = receipt["text"].as_str().unwrap();
            assert!(text.contains("正文第一段\n正文第二段"), "mode={mode}");
            assert!(!text.contains("var js = 1"), "mode={mode}");
            assert!(!text.contains("color:red"), "mode={mode}");
        }

        handle.abort();
    }
}
