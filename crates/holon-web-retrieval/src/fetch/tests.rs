use super::*;
use axum::{
    body::Body,
    extract::Request,
    http::{
        header::{
            ACCEPT as AXUM_ACCEPT, ACCEPT_ENCODING, ACCEPT_LANGUAGE as AXUM_ACCEPT_LANGUAGE,
            CONTENT_ENCODING, CONTENT_TYPE, USER_AGENT as AXUM_USER_AGENT,
        },
        HeaderValue,
    },
    response::Response,
};
use flate2::{write::GzEncoder, Compression};
use std::io::Write;

#[test]
fn html_extraction_removes_tags() {
    let text = extract_html_text("<html><body><h1>Hello</h1><p>A &amp; B</p></body></html>");
    assert_eq!(text, "Hello\nA & B");
    assert!(!text.contains("<h1>"));
}

#[test]
fn html_extraction_skips_non_content_and_preserves_order_and_paragraphs() {
    let html = concat!(
        "<!DOCTYPE html><html><head>",
        "<style>.hidden { color: red; }</style>",
        "<script>const headSecret = 'HEAD_SCRIPT_NOISE';</script>",
        "<noscript>HEAD_NOSCRIPT_NOISE</noscript>",
        "<template><p>TEMPLATE_NOISE</p></template>",
        "</head><body>",
        "<!-- HTML_COMMENT_NOISE -->",
        "<svg><title>SVG_NOISE</title><text>SVG_TEXT_NOISE</text></svg>",
        "<article>",
        "<p>第一段包含 <strong>加粗</strong> 与 <span>连续</span><span>文本</span></p>",
        "<script>window.__DATA__ = 'BODY_SCRIPT_NOISE';</script>",
        "<style>p { margin: 0; }</style>",
        "<p>第二段第一行<br>第二段第二行</p>",
        "</article>",
        "</body></html>"
    );
    let text = extract_html_text(html);
    assert_eq!(
        text,
        "第一段包含 加粗 与 连续文本\n第二段第一行\n第二段第二行"
    );
    for noise in [
        "HEAD_SCRIPT_NOISE",
        "BODY_SCRIPT_NOISE",
        "HEAD_NOSCRIPT_NOISE",
        "TEMPLATE_NOISE",
        "HTML_COMMENT_NOISE",
        "SVG_NOISE",
        "SVG_TEXT_NOISE",
        "color: red",
        "margin: 0",
    ] {
        assert!(
            !text.contains(noise),
            "unexpected non-content noise: {noise}"
        );
    }
}

#[test]
fn extract_content_preserves_non_html_without_new_filtering() {
    let plain =
        "line 1\n<script>literal_script_body</script>\n<style>literal_style</style>\nline 2";
    let json_body = r#"{"snippet":"<script>keep_me()</script>","ok":true}"#;

    for mode in [ExtractMode::Auto, ExtractMode::Text, ExtractMode::Raw] {
        assert_eq!(
            extract_content(plain.as_bytes(), Some("text/plain; charset=utf-8"), mode),
            plain,
            "plain text must stay unfiltered in mode={mode:?}"
        );
        assert_eq!(
            extract_content(json_body.as_bytes(), Some("application/json"), mode),
            json_body,
            "JSON must stay unfiltered in mode={mode:?}"
        );
    }
}

#[test]
fn legacy_web_fetch_response_deserializes_with_optional_truncation_fields_absent() {
    let legacy = serde_json::json!({
        "url": "https://example.com/article",
        "final_url": "https://example.com/article",
        "status": 200,
        "content_type": "text/html; charset=utf-8",
        "bytes_read": 128,
        "truncated": true,
        "sha256": "deadbeef",
        "fetched_at": "2026-12-14T00:00:00Z",
        "source": "local_http",
        "provider_id": null,
        "status_source": "target_http",
        "text": "<external_content source=\"https://example.com/article\">\nhello\n</external_content>",
        "summary_text": "200 https://example.com/article"
    });
    let decoded: WebFetchResponse = serde_json::from_value(legacy).unwrap();
    assert!(decoded.truncated);
    assert_eq!(decoded.response_truncated, None);
    assert_eq!(decoded.output_truncated, None);
    assert_eq!(decoded.effective_max_chars, None);

    // Persisted tool receipts omit `summary_text` after `success_from_value`.
    let legacy_receipt = serde_json::json!({
        "url": "https://example.com/article",
        "final_url": null,
        "status": 200,
        "content_type": "text/markdown",
        "bytes_read": 64,
        "truncated": false,
        "sha256": "cafebabe",
        "fetched_at": "2026-12-14T00:00:00Z",
        "source": "deepseek_remote",
        "provider_id": "deepseek",
        "status_source": "provider_api",
        "text": "<external_content source=\"https://example.com/article\">\nhello\n</external_content>"
    });
    let decoded_receipt: WebFetchResponse = serde_json::from_value(legacy_receipt).unwrap();
    assert!(!decoded_receipt.truncated);
    assert_eq!(decoded_receipt.response_truncated, None);
    assert_eq!(decoded_receipt.output_truncated, None);
    assert_eq!(decoded_receipt.effective_max_chars, None);
    assert!(decoded_receipt.summary_text.is_empty());
}

#[tokio::test]
async fn fetch_skips_large_head_script_and_style_in_text_and_auto_and_keeps_raw_and_plain() {
    let head_script = format!("var payload = \"{}\";", "x".repeat(22_000));
    let head_style = format!(".banner {{ content: \"{}\"; }}", "y".repeat(4_000));
    let article_html = format!(
        "<!DOCTYPE html><html><head><script>{head_script}</script><style>{head_style}</style></head><body><article><p>正文第一段</p><p>正文第二段</p></article></body></html>"
    );
    let plain_page_html =
        "<!DOCTYPE html><html><head><script>var ignoreMe = 1;</script></head><body><h1>普通页面标题</h1><div>第一段普通正文</div><p>第二段普通正文</p></body></html>";
    let non_html_body = "plain line 1\n<script>keep_non_html_script</script>\nplain line 2";

    let article_for_route = article_html.clone();
    let router = axum::Router::new()
        .route(
            "/article",
            axum::routing::get(move || {
                let body = article_for_route.clone();
                async move { html_response(body) }
            }),
        )
        .route(
            "/ordinary",
            axum::routing::get(move || async move { html_response(plain_page_html.to_string()) }),
        )
        .route(
            "/plain",
            axum::routing::get(move || async move { plain_response(non_html_body.to_string()) }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });

    let mut config = WebFetchConfig::default();
    config.allowed_hosts = vec![format!("127.0.0.1:{}", addr.port())];
    assert!(
        article_html.len() < config.max_response_bytes,
        "fixture must fit inside max_response_bytes"
    );

    for mode in [ExtractMode::Text, ExtractMode::Auto] {
        let response = fetch(
            WebFetchRequest {
                url: format!("http://{addr}/article"),
                max_chars: Some(20_000),
                extract_mode: mode,
            },
            &config,
        )
        .await
        .unwrap();
        assert_eq!(response.truncated, false, "mode={mode:?}");
        assert_eq!(response.response_truncated, Some(false), "mode={mode:?}");
        assert_eq!(response.output_truncated, Some(false), "mode={mode:?}");
        assert_eq!(response.effective_max_chars, Some(20_000), "mode={mode:?}");
        assert!(
            response.text.contains("正文第一段\n正文第二段"),
            "mode={mode:?} text={}",
            response.text
        );
        assert!(!response.text.contains("var payload"), "mode={mode:?}");
        assert!(!response.text.contains(".banner"), "mode={mode:?}");

        let ordinary = fetch(
            WebFetchRequest {
                url: format!("http://{addr}/ordinary"),
                max_chars: Some(20_000),
                extract_mode: mode,
            },
            &config,
        )
        .await
        .unwrap();
        assert!(
            ordinary
                .text
                .contains("普通页面标题\n第一段普通正文\n第二段普通正文"),
            "mode={mode:?} ordinary={}",
            ordinary.text
        );
        assert!(!ordinary.text.contains("ignoreMe"), "mode={mode:?}");
    }

    // Raw mode preserves the raw HTML within configured limits.
    let raw = fetch(
        WebFetchRequest {
            url: format!("http://{addr}/article"),
            max_chars: Some(750_000),
            extract_mode: ExtractMode::Raw,
        },
        &config,
    )
    .await
    .unwrap();
    assert!(raw.text.contains("<script>var payload ="));
    assert_eq!(raw.response_truncated, Some(false));
    assert_eq!(raw.output_truncated, Some(true));
    assert!(raw.truncated);
    assert_eq!(raw.effective_max_chars, Some(config.max_chars));

    // Non-HTML control is not filtered in auto, text, or raw.
    for mode in [ExtractMode::Auto, ExtractMode::Text, ExtractMode::Raw] {
        let plain = fetch(
            WebFetchRequest {
                url: format!("http://{addr}/plain"),
                max_chars: None,
                extract_mode: mode,
            },
            &config,
        )
        .await
        .unwrap();
        assert!(
            plain.text.contains(non_html_body),
            "mode={mode:?} plain={}",
            plain.text
        );
        assert_eq!(plain.response_truncated, Some(false));
        assert_eq!(plain.output_truncated, Some(false));
        assert!(!plain.truncated);
    }

    handle.abort();
}

#[tokio::test]
async fn fetch_reports_truncation_matrix_and_effective_max_chars() {
    let exact_zh = "中文测试"; // 4 Unicode chars, 12 UTF-8 bytes
    let five_zh = "中文测试五"; // 5 Unicode chars, 15 UTF-8 bytes
    let long_html = format!(
        "<html><head><script>{}</script></head><body><p>正文</p></body></html>",
        "s".repeat(200)
    );
    let long_zh = "甲乙丙丁戊己庚辛壬癸"; // 10 Unicode chars, 30 UTF-8 bytes

    let long_html_route = long_html.clone();
    let router = axum::Router::new()
        .route(
            "/exact-zh",
            axum::routing::get(move || async move { plain_response(exact_zh.to_string()) }),
        )
        .route(
            "/five-zh",
            axum::routing::get(move || async move { plain_response(five_zh.to_string()) }),
        )
        .route(
            "/long-html",
            axum::routing::get(move || {
                let body = long_html_route.clone();
                async move { html_response(body) }
            }),
        )
        .route(
            "/long-zh",
            axum::routing::get(move || async move { plain_response(long_zh.to_string()) }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });

    // 1. Neither truncated, at exact byte and multi-byte char limit (pre-wrapper).
    let mut config = WebFetchConfig::default();
    config.allowed_hosts = vec![format!("127.0.0.1:{}", addr.port())];
    config.max_response_bytes = exact_zh.len();
    config.max_chars = 4;
    let exact = fetch(
        WebFetchRequest {
            url: format!("http://{addr}/exact-zh"),
            max_chars: None,
            extract_mode: ExtractMode::Auto,
        },
        &config,
    )
    .await
    .unwrap();
    assert_eq!(exact.bytes_read, exact_zh.len());
    assert!(!exact.truncated);
    assert_eq!(exact.response_truncated, Some(false));
    assert_eq!(exact.output_truncated, Some(false));
    assert_eq!(exact.effective_max_chars, Some(4));
    assert!(exact.text.contains(exact_zh));
    assert!(!exact.text.contains("..."));

    // 2. Output char-truncated only (multi-byte Chinese + requested max_chars > config.max_chars).
    config.max_response_bytes = five_zh.len();
    config.max_chars = 4;
    let char_only = fetch(
        WebFetchRequest {
            url: format!("http://{addr}/five-zh"),
            max_chars: Some(999),
            extract_mode: ExtractMode::Auto,
        },
        &config,
    )
    .await
    .unwrap();
    assert_eq!(char_only.bytes_read, five_zh.len());
    assert!(char_only.truncated);
    assert_eq!(char_only.response_truncated, Some(false));
    assert_eq!(char_only.output_truncated, Some(true));
    assert_eq!(char_only.effective_max_chars, Some(4));
    assert!(char_only.text.contains("中文测试..."));
    assert!(!char_only.text.contains('五'));

    // 3. Response byte-truncated only (read capped before body, extracted chars <= effective_max_chars).
    config.max_response_bytes = 64;
    config.max_chars = 100;
    let bytes_only = fetch(
        WebFetchRequest {
            url: format!("http://{addr}/long-html"),
            max_chars: Some(50),
            extract_mode: ExtractMode::Auto,
        },
        &config,
    )
    .await
    .unwrap();
    assert_eq!(bytes_only.bytes_read, 64);
    assert!(bytes_only.truncated);
    assert_eq!(bytes_only.response_truncated, Some(true));
    assert_eq!(bytes_only.output_truncated, Some(false));
    assert_eq!(bytes_only.effective_max_chars, Some(50));

    // 4. Both response byte-truncated and output char-truncated simultaneously.
    config.max_response_bytes = 18; // 6 Chinese chars out of 10
    config.max_chars = 10;
    let both = fetch(
        WebFetchRequest {
            url: format!("http://{addr}/long-zh"),
            max_chars: Some(4),
            extract_mode: ExtractMode::Auto,
        },
        &config,
    )
    .await
    .unwrap();
    assert_eq!(both.bytes_read, 18);
    assert!(both.truncated);
    assert_eq!(both.response_truncated, Some(true));
    assert_eq!(both.output_truncated, Some(true));
    assert_eq!(both.effective_max_chars, Some(4));
    assert!(both.text.contains("甲乙丙丁..."));

    handle.abort();
}

#[test]
fn wrapper_marks_external_content_as_untrusted() {
    let url = Url::parse("https://example.com/").unwrap();
    let wrapped = external_content_wrapper(&url, "hello");
    assert!(wrapped.contains("external_content"));
    assert!(wrapped.contains("untrusted"));
}

#[tokio::test]
async fn fetch_sends_browser_request_headers() {
    let router = axum::Router::new().route(
        "/headers",
        axum::routing::get(|request: Request| async move {
            let headers = request.headers();
            assert_eq!(headers.get(AXUM_USER_AGENT).unwrap(), WEB_FETCH_USER_AGENT);
            assert_eq!(headers.get(AXUM_ACCEPT).unwrap(), WEB_FETCH_ACCEPT);
            assert_eq!(
                headers.get(AXUM_ACCEPT_LANGUAGE).unwrap(),
                WEB_FETCH_ACCEPT_LANGUAGE
            );
            assert_eq!(headers.get(ACCEPT_ENCODING).unwrap(), "gzip");
            "headers received"
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });

    let mut config = WebFetchConfig::default();
    config.allowed_hosts = vec![format!("127.0.0.1:{}", addr.port())];
    let response = fetch(
        WebFetchRequest {
            url: format!("http://{addr}/headers"),
            max_chars: None,
            extract_mode: ExtractMode::Auto,
        },
        &config,
    )
    .await
    .unwrap();

    // The local route carries no provider attribution and reports the
    // target page's own HTTP status.
    assert_eq!(response.provider_id, None);
    assert_eq!(response.status_source, "target_http");
    assert!(response.text.contains("headers received"));
}

#[test]
fn list_fetch_providers_mirrors_route_gating() {
    let mut config = WebConfig::default();
    let listed = list_fetch_providers(&config);
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].provider_id, None);
    assert_eq!(listed[0].kind, "local_http");
    assert_eq!(listed[0].extract_modes, vec!["auto", "text", "raw"]);

    let mut provider = WebProviderConfig {
        kind: WebProviderKind::DeepSeek,
        base_url: None,
        engine_id: None,
        api_key: "fixture-key".into(),
        model_route: None,
        command: None,
        output: None,
        limits: Default::default(),
    };
    config
        .providers
        .insert("deepseek-a".into(), provider.clone());
    // WebFetch resolves named providers by registry lookup with no selector
    // semantics, so reserved words and padded IDs still name routes here.
    config.providers.insert("auto".into(), provider.clone());
    config
        .providers
        .insert(" deepseek-b".into(), provider.clone());
    // Tavily is callable remotely with both documented extract formats.
    let mut tavily = provider.clone();
    tavily.kind = WebProviderKind::Tavily;
    config.providers.insert("tavily-a".into(), tavily);
    // Exa is callable only in auto mode.
    let mut exa = provider.clone();
    exa.kind = WebProviderKind::Exa;
    config.providers.insert("exa-a".into(), exa.clone());
    let mut malformed = exa.clone();
    malformed.base_url = Some("https://exa.example/api?secret=fixture".into());
    config.providers.insert("exa-bad-url".into(), malformed);
    let mut invalid_key = exa.clone();
    invalid_key.api_key = "fixture\nkey".into();
    config
        .providers
        .insert("exa-invalid-key".into(), invalid_key);
    exa.api_key.clear();
    config.providers.insert("exa-no-key".into(), exa);
    // Firecrawl Scrape is callable for auto extraction only and requires a
    // key even though Firecrawl Search works keyless.
    let mut firecrawl = provider.clone();
    firecrawl.kind = WebProviderKind::Firecrawl;
    let mut firecrawl_no_key = firecrawl.clone();
    firecrawl_no_key.api_key.clear();
    config.providers.insert("firecrawl-a".into(), firecrawl);
    config
        .providers
        .insert("firecrawl-no-key".into(), firecrawl_no_key);
    // Search-only kinds and missing credentials stay undiscoverable.
    let mut search_only = provider.clone();
    search_only.kind = WebProviderKind::Brave;
    config.providers.insert("brave-search".into(), search_only);
    provider.api_key.clear();
    config.providers.insert("no-key".into(), provider);

    let listed = list_fetch_providers(&config);
    let remote_ids: Vec<Option<&str>> = listed[1..]
        .iter()
        .map(|info| info.provider_id.as_deref())
        .collect();
    assert_eq!(
        remote_ids,
        vec![
            Some(" deepseek-b"),
            Some("auto"),
            Some("deepseek-a"),
            Some("exa-a"),
            Some("firecrawl-a"),
            Some("tavily-a")
        ]
    );
    assert_eq!(listed[3].kind, "deepseek");
    assert_eq!(listed[3].extract_modes, vec!["auto"]);
    assert_eq!(listed[4].kind, "exa");
    assert_eq!(listed[4].extract_modes, vec!["auto"]);
    assert_eq!(listed[5].kind, "firecrawl");
    assert_eq!(listed[5].extract_modes, vec!["auto"]);
    assert_eq!(listed[6].kind, "tavily");
    assert_eq!(listed[6].extract_modes, vec!["auto", "text"]);

    // The shared preflight rejects every remote request once custom host
    // rules are configured, so discovery must not offer those routes.
    config.fetch.allowed_hosts = vec!["example.com".into()];
    let listed = list_fetch_providers(&config);
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].provider_id, None);

    config.fetch.enabled = false;
    assert!(list_fetch_providers(&config).is_empty());
}

#[test]
fn list_fetch_providers_hides_malformed_tavily_base_url() {
    let mut config = WebConfig::default();
    let provider = WebProviderConfig {
        kind: WebProviderKind::Tavily,
        base_url: Some("not a url".into()),
        engine_id: None,
        api_key: "fixture-key".into(),
        model_route: None,
        command: None,
        output: None,
        limits: Default::default(),
    };
    config
        .providers
        .insert("tavily-bad".into(), provider.clone());
    assert_eq!(list_fetch_providers(&config).len(), 1);

    // The same provider is discoverable once the base URL is a valid endpoint.
    config.providers.insert(
        "tavily-bad".into(),
        WebProviderConfig {
            base_url: Some("https://api.tavily.com".into()),
            engine_id: None,
            ..provider
        },
    );
    let listed = list_fetch_providers(&config);
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[1].provider_id.as_deref(), Some("tavily-bad"));
    assert_eq!(listed[1].extract_modes, vec!["auto", "text"]);
}

#[tokio::test]
async fn unknown_explicit_fetch_provider_reports_available_providers_in_details() {
    let mut config = crate::WebConfig::default();
    config.providers.insert(
        "tavily-live".into(),
        WebProviderConfig {
            kind: WebProviderKind::Tavily,
            base_url: Some("https://api.tavily.com".into()),
            engine_id: None,
            api_key: "fixture-key".into(),
            model_route: None,
            command: None,
            output: None,
            limits: Default::default(),
        },
    );
    let error = fetch_with_provider(
        WebFetchRequest {
            url: "https://example.com/".into(),
            max_chars: Some(200),
            extract_mode: ExtractMode::Auto,
        },
        Some("unknown-fetch"),
        &config,
    )
    .await
    .unwrap_err();
    let tool_error = crate::test_tool_error(&error);
    assert_eq!(tool_error.kind, "provider_unavailable");
    let details = tool_error.details.expect("error details");
    assert_eq!(details["provider"], "unknown-fetch");
    let available = details["available_providers"]
        .as_array()
        .expect("available_providers array");
    assert!(available
        .iter()
        .any(|entry| entry["provider_id"] == "tavily-live"));
    assert!(
        !tool_error
            .recovery_hint
            .unwrap_or_default()
            .contains("ListWebFetchProviders"),
        "recovery_hint must not reference demoted ListWebFetchProviders"
    );
}

#[tokio::test]
async fn fetch_decodes_gzip_response_before_text_extraction() {
    let body = gzip_bytes("compressed fetch body");
    let router = axum::Router::new().route(
        "/page",
        axum::routing::get(move || {
            let body = body.clone();
            async move { gzip_response(body, "text/plain") }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });

    let mut config = WebFetchConfig::default();
    config.allowed_hosts = vec![format!("127.0.0.1:{}", addr.port())];
    let response = fetch(
        WebFetchRequest {
            url: format!("http://{addr}/page"),
            max_chars: None,
            extract_mode: ExtractMode::Auto,
        },
        &config,
    )
    .await
    .unwrap();

    assert!(response.text.contains("compressed fetch body"));
    assert_eq!(response.bytes_read, "compressed fetch body".len());
    assert!(!response.truncated);
}

#[tokio::test]
async fn fetch_revalidates_redirect_targets_before_connecting() {
    let router = axum::Router::new().route(
        "/redirect",
        axum::routing::get(|| async {
            axum::response::Redirect::temporary("http://169.254.169.254/latest/meta-data")
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });

    let mut config = WebFetchConfig::default();
    config.allowed_hosts = vec![format!("127.0.0.1:{}", addr.port())];
    let error = fetch(
        WebFetchRequest {
            url: format!("http://{addr}/redirect"),
            max_chars: None,
            extract_mode: ExtractMode::Auto,
        },
        &config,
    )
    .await
    .unwrap_err();

    let tool_error = crate::test_tool_error(&error);
    assert_eq!(tool_error.kind, "network_denied");
}

#[tokio::test]
#[ignore = "requires public network access"]
async fn fetches_akamai_protected_pdf_with_browser_fingerprint() {
    let response = fetch(
        WebFetchRequest {
            url: "https://www.cn.emb-japan.go.jp/files/100706925.pdf".into(),
            max_chars: Some(100),
            extract_mode: ExtractMode::Raw,
        },
        &WebFetchConfig::default(),
    )
    .await
    .unwrap();

    assert_eq!(response.status, 200);
    assert_eq!(response.content_type.as_deref(), Some("application/pdf"));
    assert!(response.bytes_read > 0);
}

#[tokio::test]
#[ignore = "requires public network access"]
async fn fetches_ordinary_https_site_with_browser_fingerprint() {
    let response = fetch(
        WebFetchRequest {
            url: "https://example.com/".into(),
            max_chars: Some(200),
            extract_mode: ExtractMode::Auto,
        },
        &WebFetchConfig::default(),
    )
    .await
    .unwrap();

    assert_eq!(response.status, 200);
    assert!(response.text.contains("Example Domain"));
}

fn gzip_bytes(text: &str) -> Vec<u8> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(text.as_bytes()).unwrap();
    encoder.finish().unwrap()
}

fn gzip_response(body: Vec<u8>, content_type: &'static str) -> Response {
    let mut response = Response::new(Body::from(body));
    response
        .headers_mut()
        .insert(CONTENT_ENCODING, HeaderValue::from_static("gzip"));
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
    response
}

fn html_response(body: String) -> Response {
    let mut response = Response::new(Body::from(body));
    response.headers_mut().insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    response
}

fn plain_response(body: String) -> Response {
    let mut response = Response::new(Body::from(body));
    response.headers_mut().insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    response
}
