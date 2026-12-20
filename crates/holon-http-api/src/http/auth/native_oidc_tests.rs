use super::*;

#[test]
fn native_oidc_clients_use_only_fixed_callback_uris() {
    for (client, expected) in [
        (None, "run.holon.android://oidc/callback"),
        (Some("android"), "run.holon.android://oidc/callback"),
        (Some("ios"), "run.holon.ios://oidc/callback"),
    ] {
        assert_eq!(native_oidc_redirect_uri(client).unwrap(), expected);
    }
    for client in ["unknown", "", "IOS", "https://example.com/callback"] {
        assert_eq!(
            native_oidc_redirect_uri(Some(client)).unwrap_err().0,
            StatusCode::BAD_REQUEST
        );
    }
}
