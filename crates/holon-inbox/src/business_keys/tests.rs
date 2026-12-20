use super::*;

#[test]
fn invalid_plugin_keys_degrade_without_discarding_a_valid_entity() {
    let entity = "v1:github:github.com:42:pr:7";
    let operation = "v1:github:github.com:42:pr:7:opened:1";
    for invalid in [
        "v2:github:github.com:42:pr:7",
        "v1:github:GitHub.com:42:pr:7",
        "v1:github:github.com%3A443:42:pr:7",
        "v1:github:github.com:042:pr:7",
        "v1:github:github.com:42:pr:07",
        "v1:telegram:telegram.org:bot-9%3achat-100:message:21",
        "v1:telegram:telegram.org:bot-9%253Achat-100:message:21",
        "v1:telegram:telegram.org:chat-%00:message:21",
        "v1:telegram:telegram.org:chat-%FF:message:21",
        "v1:telegram:telegram.org::message:21",
        "v1:telegram:telegram.org:chat-%41:message:21",
    ] {
        let keys = BusinessKeys::from_plugin(Some(invalid), Some(operation));
        assert_eq!(keys.entity(), None, "{invalid}");
        assert_eq!(keys.operation(), None, "{invalid}");
    }
    for invalid in [
        "v1:github:github.com:42:pr:70:opened:1",
        "v1:github:github.com:42:pr:7:edited:",
    ] {
        let keys = BusinessKeys::from_plugin(Some(entity), Some(invalid));
        assert_eq!(keys.entity(), Some(entity), "{invalid}");
        assert_eq!(keys.operation(), None, "{invalid}");
    }
    assert_eq!(
        BusinessKeys::from_plugin(Some(entity), Some(operation)).operation(),
        Some(operation)
    );
    assert_eq!(
        BusinessKeys::from_plugin(None, Some(operation)).operation(),
        None
    );
}

#[test]
fn lengths_apply_independently_to_canonical_encoded_bytes() {
    let entity = "v1:orders:demo:store-1:order:%C3%A9%25%3A";
    let prefix = format!("{entity}:updated:");
    let at_limit = format!("{prefix}{}", "x".repeat(512 - prefix.len()));
    assert_eq!(
        BusinessKeys::from_plugin(Some(entity), Some(&at_limit)).operation(),
        Some(at_limit.as_str())
    );
    let over_limit = format!("{at_limit}x");
    let keys = BusinessKeys::from_plugin(Some(entity), Some(&over_limit));
    assert_eq!(keys.entity(), Some(entity));
    assert_eq!(keys.operation(), None);
}
