use super::*;

#[test]
fn digest_is_stable_without_exposing_secret() {
    let digest = digest_secret("bootstrap-secret");
    assert_eq!(digest.len(), 64);
    assert_ne!(digest, "bootstrap-secret");
    assert_eq!(digest, digest_secret("bootstrap-secret"));
}
