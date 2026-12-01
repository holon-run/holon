use crate::types::CallbackDeliveryMode;
use sha2::{Digest, Sha256};
use std::fmt::Write;

pub(crate) fn generate_callback_token() -> String {
    crate::ids::capability_id("cb")
}

pub fn hash_callback_token(token: &str) -> String {
    let digest = Sha256::digest(token.as_bytes());
    let mut encoded = String::with_capacity(digest.len() * 2);
    for byte in digest {
        write!(&mut encoded, "{byte:02x}").expect("writing to String cannot fail");
    }
    encoded
}

pub fn callback_token_hash_matches(token: &str, expected: &str) -> bool {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    if expected.len() != 64 {
        return false;
    }
    Sha256::digest(token.as_bytes())
        .iter()
        .zip(expected.as_bytes().chunks_exact(2))
        .all(|(byte, pair)| {
            pair[0] == HEX[usize::from(byte >> 4)] && pair[1] == HEX[usize::from(byte & 15)]
        })
}

pub fn build_callback_url(
    base_url: &str,
    delivery_mode: &CallbackDeliveryMode,
    token: &str,
) -> String {
    let mode = match delivery_mode {
        CallbackDeliveryMode::EnqueueMessage => "enqueue",
        CallbackDeliveryMode::WakeHint => "wake",
    };
    format!(
        "{}/api/callbacks/{}/{}",
        base_url.trim_end_matches('/'),
        mode,
        token
    )
}

/// Whether the configured callback base URL host is loopback-only
/// (`localhost`, `127.0.0.1`, or `::1`). The flag reports local-only
/// configuration only; it does not establish that any other host is publicly
/// reachable.
pub fn callback_base_url_is_loopback(base_url: &str) -> bool {
    let authority = base_url
        .trim()
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(base_url.trim())
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default();
    if authority == "::1" {
        return true;
    }
    let host = if let Some(bracketed) = authority.strip_prefix('[') {
        bracketed
            .split_once(']')
            .map(|(host, _)| host)
            .unwrap_or_default()
    } else {
        match authority.rsplit_once(':') {
            Some((host, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => {
                host
            }
            _ => authority,
        }
    };
    matches!(host, "localhost" | "127.0.0.1" | "::1")
}

#[cfg(all(test, holon_lib_test_shard = "d"))]
mod loopback_tests {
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
}
