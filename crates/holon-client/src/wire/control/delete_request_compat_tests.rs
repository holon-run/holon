use super::DeleteAgentRequest;

#[test]
fn delete_agent_request_accepts_legacy_cascade_private_children_alias() {
    let legacy: DeleteAgentRequest =
        serde_json::from_str(r#"{"cascade_private_children": true}"#).unwrap();
    assert!(legacy.cascade_supervised_children);
    assert!(!legacy.archive);
    assert_eq!(legacy.expected_incarnation, None);

    let canonical: DeleteAgentRequest =
        serde_json::from_str(r#"{"cascade_supervised_children": true}"#).unwrap();
    assert!(canonical.cascade_supervised_children);
    let encoded = serde_json::to_value(&canonical).unwrap();
    assert_eq!(encoded["cascade_supervised_children"], true);
    assert!(encoded.get("cascade_private_children").is_none());
}
