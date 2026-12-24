#[test]
fn detects_loopback_callback_hosts_only() {
    for base in [
        "http://127.0.0.1:8787",
        "http://localhost",
        "https://localhost:443",
        "http://[::1]:9000",
        "http://::1",
    ] {
        assert!(super::callback_base_url_is_loopback(base), "{base}");
    }
    for base in [
        "https://example.com",
        "http://127.0.0.2:8787",
        "http://localhost.example.com",
        "http://[2001:db8::1]:8787",
        "http://user@127.0.0.1",
        "",
        "not a url",
    ] {
        assert!(!super::callback_base_url_is_loopback(base), "{base}");
    }
}
