use super::*;
use holon_server::origin::desktop_origin_allowed;

#[test]
fn desktop_requires_same_origin_without_restricting_host_location() {
    for host in [
        "localhost:7878",
        "127.0.0.1:7878",
        "[::1]:7878",
        "192.0.2.5:7878",
        "host.tailnet.ts.net",
    ] {
        let mut headers = HeaderMap::new();
        headers.insert("host", host.parse().unwrap());
        assert!(desktop_origin_allowed(&headers, false, true));
        assert!(!desktop_origin_allowed(&headers, true, true));
        headers.insert("origin", format!("http://{host}").parse().unwrap());
        assert!(desktop_origin_allowed(&headers, true, true));
        headers.insert("sec-fetch-site", "cross-site".parse().unwrap());
        assert!(!desktop_origin_allowed(&headers, true, true));
    }
    for (host, origin) in [
        ("host.tailnet.ts.net", "https://evil.test"),
        ("localhost:7878", "http://evil.test"),
        ("localhost:7878", "http://localhost:9999"),
        ("localhost:7878", "null"),
        ("localhost:7878", "http://localhost:7878/path"),
    ] {
        let mut headers = HeaderMap::new();
        headers.insert("host", host.parse().unwrap());
        headers.insert("origin", origin.parse().unwrap());
        assert!(!desktop_origin_allowed(&headers, true, true));
    }
}

#[test]
fn unauthenticated_local_mode_rejects_dns_rebinding() {
    for (host, allowed) in [
        ("localhost:7878", true),
        ("127.0.0.1:7878", true),
        ("[::1]:7878", true),
        ("[::ffff:7f00:1]:7878", true),
        ("[::ffff:127.0.0.1]:7878", false),
        ("evil.test:7878", false),
        ("192.0.2.5:7878", false),
        ("host.tailnet.ts.net", false),
    ] {
        let mut headers = HeaderMap::new();
        headers.insert("host", host.parse().unwrap());
        headers.insert("origin", format!("http://{host}").parse().unwrap());
        assert_eq!(
            desktop_origin_allowed(&headers, true, false),
            allowed,
            "{host}"
        );
    }
}
