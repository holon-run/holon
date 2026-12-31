use super::*;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use tokio::{io::AsyncWriteExt, net::TcpListener, process::Command};

const PROXY_PROBE_MODE_ENV: &str = "HOLON_TEST_OAUTH_PROXY_PROBE_MODE";
const PROXY_PROBE_URL: &str = "https://open.weibo-proxy-test.example:1/cli/api/oauth/device/code";

async fn spawn_mock_proxy() -> (String, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let accept_hits = hits.clone();
    let handle = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            accept_hits.fetch_add(1, Ordering::SeqCst);
            let _ = stream
                .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n")
                .await;
            let _ = stream.shutdown().await;
        }
    });
    (format!("http://{addr}"), hits, handle)
}

async fn run_proxy_probe_subprocess(mode: &str, proxy_url: &str) {
    let exe = std::env::current_exe().expect("test executable path");
    let output = Command::new(exe)
        .args([
            "--exact",
            "mcp::oauth::tests::public_https_client_proxy_probe_child",
            "--ignored",
            "--nocapture",
        ])
        .env(PROXY_PROBE_MODE_ENV, mode)
        .env("HTTPS_PROXY", proxy_url)
        .env("https_proxy", proxy_url)
        .env("ALL_PROXY", proxy_url)
        .env("all_proxy", proxy_url)
        .env("NO_PROXY", "")
        .env("no_proxy", "")
        .output()
        .await
        .expect("spawn isolated proxy probe subprocess");
    assert!(
        output.status.success(),
        "proxy probe subprocess ({mode}) failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}

#[tokio::test]
#[ignore = "invoked in isolated subprocess by public_https_client_ignores_environment_proxy_in_isolated_subprocess"]
async fn public_https_client_proxy_probe_child() {
    let Ok(mode) = std::env::var(PROXY_PROBE_MODE_ENV) else {
        return;
    };
    let url = Url::parse(PROXY_PROBE_URL).expect("valid probe URL");
    // Pin the hostname to a globally routable public IP (RFC 2606 example.com)
    // without registering any loopback allowlist so public_https_client_for_url
    // always runs the exact production builder path.
    let _dns_guard = TestDnsOverrideGuard::new(
        "open.weibo-proxy-test.example",
        vec![IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34))],
    );
    let client = match mode.as_str() {
        "public_https" => public_https_client_for_url(&url)
            .await
            .expect("build pinned public HTTPS client"),
        "default_http" => http_client().expect("build default OAuth client"),
        other => panic!("unexpected probe mode: {other}"),
    };
    let _ = tokio::time::timeout(Duration::from_millis(600), client.post(url).send()).await;
}

#[tokio::test]
async fn public_https_client_ignores_environment_proxy_in_isolated_subprocess() {
    let (proxy_url, proxy_hits, proxy_handle) = spawn_mock_proxy().await;

    // 1. Dedicated fallback client disables system/environment proxies so CONNECT
    //    cannot bypass local DNS validation and IP pinning.
    run_proxy_probe_subprocess("public_https", &proxy_url).await;
    assert_eq!(
        proxy_hits.load(Ordering::SeqCst),
        0,
        "public_https_client_for_url must never dial an environment proxy"
    );

    // 2. Positive control: the standard OAuth client keeps existing proxy behavior,
    //    proving the isolated subprocess proxy environment actually intercepts reqwest.
    run_proxy_probe_subprocess("default_http", &proxy_url).await;
    assert!(
        proxy_hits.load(Ordering::SeqCst) >= 1,
        "default OAuth http_client should continue honoring environment proxies"
    );

    proxy_handle.abort();
}

#[test]
fn remote_oauth_redirect_uri_enforces_fixed_non_loopback_https_and_callback_path() {
    use super::session::{resolve_remote_oauth_redirect_uri, OAuthAuthCodeError};

    assert_eq!(
        resolve_remote_oauth_redirect_uri("https://holon.example.com")
            .unwrap()
            .as_str(),
        "https://holon.example.com/oauth/callback"
    );
    assert_eq!(
        resolve_remote_oauth_redirect_uri("https://holon.example.com/")
            .unwrap()
            .as_str(),
        "https://holon.example.com/oauth/callback"
    );
    assert_eq!(
        resolve_remote_oauth_redirect_uri("https://holon.example.com:8443/prefix/")
            .unwrap()
            .as_str(),
        "https://holon.example.com:8443/prefix/oauth/callback"
    );

    for loopback in [
        "http://127.0.0.1:7878",
        "https://127.0.0.1:8443",
        "https://127.0.0.2:8443",
        "http://localhost:7878",
        "https://localhost:8443",
        "https://sub.localhost:8443",
        "http://[::1]:7878",
        "https://[::1]:8443",
    ] {
        assert!(
            matches!(
                resolve_remote_oauth_redirect_uri(loopback),
                Err(OAuthAuthCodeError::CallbackBaseUrlLoopback)
            ),
            "expected loopback rejection for {loopback}"
        );
    }

    for non_https in [
        "",
        "   ",
        "not-a-url",
        "http://holon.example.com",
        "http://192.168.1.10:7878",
        "https://user:pass@holon.example.com",
        "https://holon.example.com?foo=bar",
        "https://holon.example.com#frag",
    ] {
        assert!(
            matches!(
                resolve_remote_oauth_redirect_uri(non_https),
                Err(OAuthAuthCodeError::CallbackBaseUrlHttpsRequired)
            ),
            "expected https-required rejection for {non_https:?}"
        );
    }
}
