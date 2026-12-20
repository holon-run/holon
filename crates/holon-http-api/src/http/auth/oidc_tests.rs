use super::*;

#[test]
fn oidc_state_cookie_extracts_present_and_rejects_missing() {
    for (case, cookie_header, expected) in [
        (
            "present_browser_state_cookie",
            Some("other=value; holon_oidc_state=opaque-state"),
            Some("opaque-state"),
        ),
        ("missing_cookie_header", None, None),
    ] {
        let mut headers = HeaderMap::new();
        if let Some(value) = cookie_header {
            headers.insert(COOKIE, value.parse().unwrap());
        }
        assert_eq!(oidc_state_cookie(&headers), expected, "case={case}");
    }
}
